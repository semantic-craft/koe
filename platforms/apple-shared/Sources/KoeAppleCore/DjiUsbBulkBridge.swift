import Foundation

public enum DjiUsbMatching {
    public static func matches(vendorID: UInt16, productID: UInt16, interfaceNumber: UInt8) -> Bool {
        vendorID == 0x2CA3 && (productID == 0x4015 || productID == 0x4115) && interfaceNumber == 4
    }
}

/// Retains the IOCFPlugIn handle for the lifetime of an open USB interface so
/// tearing down the plugin does not invalidate the active IOUSBHost connection,
/// then releases resources strictly in close -> release -> destroyPlugin order.
struct DjiUsbInterfaceLifecycle {
    private var active = false
    private var onClose: (() -> Void)?
    private var onRelease: (() -> Void)?
    private var onDestroyPlugin: (() -> Void)?

    var isActive: Bool { active }

    mutating func activate(
        onClose: @escaping () -> Void,
        onRelease: @escaping () -> Void,
        onDestroyPlugin: @escaping () -> Void
    ) {
        close()
        self.onClose = onClose
        self.onRelease = onRelease
        self.onDestroyPlugin = onDestroyPlugin
        active = true
    }

    mutating func close() {
        guard active else { return }
        active = false
        let close = onClose
        let release = onRelease
        let destroy = onDestroyPlugin
        onClose = nil
        onRelease = nil
        onDestroyPlugin = nil
        close?()
        release?()
        destroy?()
    }
}

#if os(macOS)
import IOKit.usb.IOUSBLib

public final class DjiUsbBulkBridge: @unchecked Sendable {
    private typealias USBInterface = UnsafeMutablePointer<UnsafeMutablePointer<IOUSBInterfaceInterface300>?>
    private let queue = DispatchQueue(label: "koe.dji.usb")
    private let onConnected: @Sendable (UInt16) -> Void
    private let onDisconnected: @Sendable () -> Void
    private let onPacketHex: @Sendable (String) -> Void
    private let onOutboundAck: @Sendable (UInt64) -> Void
    private var port: IONotificationPortRef?
    private var iterators: [io_iterator_t] = []
    private var interface: USBInterface?
    private var lifecycle = DjiUsbInterfaceLifecycle()
    private var registryID: UInt64?
    private var readPipe: UInt8 = 0
    private var writePipe: UInt8 = 0
    private var lastWritten: UInt64?
    private var connectionGeneration: UInt64 = 0

    public init(
        onConnected: @escaping @Sendable (UInt16) -> Void,
        onDisconnected: @escaping @Sendable () -> Void,
        onPacketHex: @escaping @Sendable (String) -> Void,
        onOutboundAck: @escaping @Sendable (UInt64) -> Void
    ) {
        self.onConnected = onConnected
        self.onDisconnected = onDisconnected
        self.onPacketHex = onPacketHex
        self.onOutboundAck = onOutboundAck
    }

    public func start() {
        queue.async { [weak self] in self?.registerNotifications() }
    }

    public func stop() {
        queue.sync {
            closeInterface()
            iterators.forEach { IOObjectRelease($0) }
            iterators.removeAll()
            if let port {
                IONotificationPortSetDispatchQueue(port, nil)
                IONotificationPortDestroy(port)
            }
            port = nil
        }
    }

    private func registerNotifications() {
        guard port == nil, let newPort = IONotificationPortCreate(kIOMainPortDefault) else { return }
        port = newPort
        IONotificationPortSetDispatchQueue(newPort, queue)
        for product in [0x4015, 0x4115] {
            register(product: product, added: false, port: newPort)
            register(product: product, added: true, port: newPort)
        }
    }

    private func register(product: Int, added: Bool, port: IONotificationPortRef) {
        guard let matching = IOServiceMatching("IOUSBHostInterface") as? [String: Any] else { return }
        var filter = matching
        filter[kIOPropertyMatchKey] = ["idVendor": 0x2CA3, "idProduct": product, "bInterfaceNumber": 4]
        let callback: IOServiceMatchingCallback = added ? { context, iterator in
            guard let context else { return }
            Unmanaged<DjiUsbBulkBridge>.fromOpaque(context).takeUnretainedValue().drain(iterator, added: true)
        } : { context, iterator in
            guard let context else { return }
            Unmanaged<DjiUsbBulkBridge>.fromOpaque(context).takeUnretainedValue().drain(iterator, added: false)
        }
        var iterator: io_iterator_t = 0
        let result = IOServiceAddMatchingNotification(port, added ? kIOFirstMatchNotification : kIOTerminatedNotification,
                                                      filter as CFDictionary, callback, Unmanaged.passUnretained(self).toOpaque(), &iterator)
        guard result == kIOReturnSuccess else { return }
        iterators.append(iterator)
        drain(iterator, added: added)
    }

    private func drain(_ iterator: io_iterator_t, added: Bool) {
        guard iterators.contains(iterator) else { return }
        while true {
            let service = IOIteratorNext(iterator)
            guard service != 0 else { break }
            defer { IOObjectRelease(service) }
            var id: UInt64 = 0
            guard IORegistryEntryGetRegistryEntryID(service, &id) == kIOReturnSuccess else { continue }
            if added {
                if interface == nil { openInterface(service, registryID: id) }
            } else if registryID == id {
                closeInterface()
            }
        }
    }

    private static func uuid(_ value: String) -> CFUUID {
        CFUUIDCreateFromString(nil, value as CFString)
    }

    private func openInterface(_ service: io_service_t, registryID: UInt64) {
        // IOUSBInterfaceUserClientTypeID and IOCFPlugInInterfaceID (IOUSBLib.h / IOCFPlugIn.h).
        let userClient = Self.uuid("2D9786C6-9EF3-11D4-AD51-000A27052861")
        let pluginID = Self.uuid("C244E858-109C-11D4-91D4-0050E4C6426F")
        var plugin: UnsafeMutablePointer<UnsafeMutablePointer<IOCFPlugInInterface>?>?
        var score: Int32 = 0
        guard IOCreatePlugInInterfaceForService(service, userClient, pluginID, &plugin, &score) == kIOReturnSuccess,
              let plugin else { return }
        var retain = false
        var opened = false
        var usb: USBInterface?
        defer {
            if !retain {
                if opened, let usb, let api = usb.pointee?.pointee {
                    _ = api.USBInterfaceClose(usb)
                }
                if let usb, let api = usb.pointee?.pointee {
                    _ = api.Release(usb)
                }
                _ = IODestroyPlugInInterface(plugin)
            }
        }
        guard let methods = plugin.pointee?.pointee else { return }

        var rawInterface: UnsafeMutableRawPointer?
        let interfaceID = Self.uuid("BCEAADDC-884D-4F27-8340-36D69FAB90F6") // IOUSBInterfaceInterfaceID300
        guard methods.QueryInterface(plugin, CFUUIDGetUUIDBytes(interfaceID), &rawInterface) == 0,
              let rawInterface else { return }
        let acquired = rawInterface.assumingMemoryBound(to: UnsafeMutablePointer<IOUSBInterfaceInterface300>?.self)
        usb = acquired
        guard let api = acquired.pointee?.pointee else { return }
        var vendor: UInt16 = 0, product: UInt16 = 0
        var number: UInt8 = 0
        guard api.GetDeviceVendor(acquired, &vendor) == kIOReturnSuccess,
              api.GetDeviceProduct(acquired, &product) == kIOReturnSuccess,
              api.GetInterfaceNumber(acquired, &number) == kIOReturnSuccess,
              DjiUsbMatching.matches(vendorID: vendor, productID: product, interfaceNumber: number),
              api.USBInterfaceOpen(acquired) == kIOReturnSuccess else { return }
        opened = true
        guard api.SetAlternateInterface(acquired, 1) == kIOReturnSuccess,
              let pipes = findBulkPipes(acquired, api: api) else { return }
        retain = true
        interface = acquired
        lifecycle.activate(
            onClose: {
                if let api = acquired.pointee?.pointee { _ = api.USBInterfaceClose(acquired) }
            },
            onRelease: {
                if let api = acquired.pointee?.pointee { _ = api.Release(acquired) }
            },
            onDestroyPlugin: {
                _ = IODestroyPlugInInterface(plugin)
            }
        )
        self.registryID = registryID
        readPipe = pipes.input
        writePipe = pipes.output
        lastWritten = nil
        connectionGeneration &+= 1
        onConnected(product)
        scheduleRead(generation: connectionGeneration)
    }

    private func findBulkPipes(_ usb: USBInterface, api: IOUSBInterfaceInterface300) -> (input: UInt8, output: UInt8)? {
        var count: UInt8 = 0
        guard api.GetNumEndpoints(usb, &count) == kIOReturnSuccess, count > 0 else { return nil }
        var input: UInt8?, output: UInt8?
        for pipe in 1...count {
            var direction: UInt8 = 0, number: UInt8 = 0, transfer: UInt8 = 0, interval: UInt8 = 0
            var maxPacket: UInt16 = 0
            guard api.GetPipeProperties(usb, pipe, &direction, &number, &transfer, &maxPacket, &interval) == kIOReturnSuccess,
                  number == 4, transfer == 2 else { continue }
            if direction == 1 { input = pipe } // endpoint 0x84
            if direction == 0 { output = pipe } // endpoint 0x04
        }
        guard let input, let output else { return nil }
        return (input, output)
    }

    private func scheduleRead(generation: UInt64) {
        queue.async { [weak self] in self?.readOnce(generation: generation) }
    }

    private func readOnce(generation: UInt64) {
        guard generation == connectionGeneration, let usb = interface, let api = usb.pointee?.pointee else { return }
        // The host event contract accepts at most 1024 raw bytes per dispatch.
        var bytes = [UInt8](repeating: 0, count: 1024)
        var size = UInt32(bytes.count)
        let result = api.ReadPipeTO(usb, readPipe, &bytes, &size, 100, 200)
        if result == kIOReturnSuccess {
            if size > 0, size <= bytes.count {
                onPacketHex(bytes.prefix(Int(size)).map { String(format: "%02x", $0) }.joined())
            }
        // kIOUSBTransactionTimeout is a C macro not imported by Swift (USB.h).
        } else if result != IOReturn(bitPattern: 0xe0004051) && result != kIOReturnTimeout {
            closeInterface()
            return
        }
        scheduleRead(generation: generation)
    }

    public func sendOutbound(packets: [DjiOutboundPacket]) {
        queue.async { [weak self] in self?.write(packets) }
    }

    private func write(_ packets: [DjiOutboundPacket]) {
        guard let usb = interface, let api = usb.pointee?.pointee else { return }
        for packet in packets.sorted(by: { $0.seq < $1.seq }) {
            if let lastWritten, packet.seq <= lastWritten { continue }
            let hex = Array(packet.hex.utf8)
            guard hex.count.isMultiple(of: 2) else { return }
            var bytes: [UInt8] = []
            for offset in stride(from: 0, to: hex.count, by: 2) {
                guard let pair = String(bytes: hex[offset...offset + 1], encoding: .utf8),
                      let byte = UInt8(pair, radix: 16) else { return }
                bytes.append(byte)
            }
            guard !bytes.isEmpty,
                  api.WritePipeTO(usb, writePipe, &bytes, UInt32(bytes.count), 100, 200) == kIOReturnSuccess else { return }
            lastWritten = packet.seq
            onOutboundAck(packet.seq)
        }
    }

    private func closeInterface() {
        guard interface != nil else { return }
        connectionGeneration &+= 1
        interface = nil
        registryID = nil
        lastWritten = nil
        lifecycle.close()
        onDisconnected()
    }
}
#endif
