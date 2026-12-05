import Foundation

public typealias HostDjiVolumeDescriptor = DjiVolumeDescriptor
public typealias DjiOutboundPacket = DjiOutboundSnapshot

public struct DjiVolumeDescriptor: Encodable, Equatable, Sendable {
    public let volumeId: String
    public let label: String
    public let mountPath: String
    public let isRemovable: Bool
    public let relativeWavPaths: [String]

    public init(volumeId: String, label: String, mountPath: String, isRemovable: Bool, relativeWavPaths: [String]) {
        self.volumeId = volumeId
        self.label = label
        self.mountPath = mountPath
        self.isRemovable = isRemovable
        self.relativeWavPaths = relativeWavPaths
    }
}

public struct DjiVolumeBatch: Encodable, Equatable, Sendable {
    let index: Int
    let last: Bool
}

public struct DjiTransmitterSnapshot: Codable, Equatable, Sendable {
    public let slot: Int
    public let connected: Bool
    public let batteryLevel: UInt8?
    public let charging: Bool
    public let internalRecording: Bool
    public let float32Recording: Bool
    public let recordingTimeRemainingTenths: UInt16?
    public let inputLevel: UInt8?
}

public struct DjiVolumeSnapshot: Codable, Equatable, Sendable {
    public let volumeId: String
    public let label: String
    public let mountPath: String
    public let remembered: Bool
    public let wavCount: Int
    public let lastImportedCount: Int
    public let lastSkippedCount: Int
    public let importedCount: Int
    public let pendingCount: Int
    public let lastFailedCount: Int
    public let importing: Bool

    // Without a stable volume identity the host can support only a manual import.
    public var canRemember: Bool { !volumeId.hasPrefix("transient:") }
}

public struct DjiOutboundSnapshot: Codable, Equatable, Sendable {
    public let seq: UInt64
    public let hex: String
}

public struct DjiSnapshot: Codable, Equatable, Sendable {
    public let connected: Bool
    public let productId: UInt16?
    public let deviceName: String?
    public let firmwareVersion: String?
    public let rxBatteryLevel: UInt8?
    public let rxCharging: Bool
    public let audioReady: Bool
    public let statusHint: String?
    public let autoImportEnabled: Bool
    public let transmitters: [DjiTransmitterSnapshot]
    public let volumes: [DjiVolumeSnapshot]
    public let pendingOutbound: [DjiOutboundSnapshot]

    public static let empty = DjiSnapshot(
        connected: false, productId: nil, deviceName: nil, firmwareVersion: nil,
        rxBatteryLevel: nil, rxCharging: false, audioReady: false, statusHint: nil,
        autoImportEnabled: true, transmitters: [], volumes: [], pendingOutbound: []
    )
}
