import Foundation
import KoeMacUI

@MainActor
final class DjiHardwareHost {
    private let store: @MainActor () -> HostSessionStore?
    private var active = false
    private lazy var usb = DjiUsbBulkBridge(
        onConnected: { [weak self] product in DispatchQueue.main.async { [weak self] in self?.forward { $0.djiUsbConnected(productID: product) } } },
        onDisconnected: { [weak self] in DispatchQueue.main.async { [weak self] in self?.forward { $0.djiUsbDisconnected() } } },
        onPacketData: { [weak self] data in DispatchQueue.main.async { [weak self] in self?.forward { $0.ingestDjiUsbPacket(data) } } },
        onOutboundAck: { [weak self] seq in DispatchQueue.main.async { [weak self] in self?.forward { $0.djiOutboundAck(upToSeq: seq) } } }
    )
    private lazy var volumes = DjiVolumeMonitor { [weak self] descriptors in
        DispatchQueue.main.async { [weak self] in self?.forward { $0.djiVolumesChanged(descriptors) } }
    }

    init(store: @escaping @MainActor () -> HostSessionStore?) {
        self.store = store
    }

    func start() {
        guard !active else { return }
        active = true
        usb.start()
        volumes.start()
    }

    func stop() {
        guard active else { return }
        active = false
        usb.stop()
        volumes.stop()
    }

    func willSleep() { if active { usb.stop() } }
    func didWake() { if active { usb.start() } }

    func rescanVolumes(completion: @escaping @MainActor @Sendable () -> Void) {
        guard active, let requestStore = store() else { return }
        volumes.rescan { [weak self, weak requestStore] in
            DispatchQueue.main.async { [weak self, weak requestStore] in
                guard let self, self.active, let requestStore, self.store() === requestStore else { return }
                completion()
            }
        }
    }

    func flush(_ packets: [DjiOutboundPacket]) {
        if active { usb.sendOutbound(packets: packets) }
    }

    private func forward(_ body: (HostSessionStore) -> Void) {
        guard active, let store = store() else { return }
        body(store)
    }
}

extension KoeAppDelegate {
    func handleHostSleep() {
        bluetoothBridge.handleHostWillSleep()
        djiHardware.willSleep()
    }

    func handleHostWake() {
        bluetoothBridge.handleHostWake()
        djiHardware.didWake()
        if isWakeupSchedulerActive {
            tick()
        }
    }
}
