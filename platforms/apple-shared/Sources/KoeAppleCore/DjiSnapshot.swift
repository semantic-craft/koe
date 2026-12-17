import Foundation

public typealias HostDjiVolumeDescriptor = DjiVolumeDescriptor
public typealias DjiOutboundPacket = DjiOutboundSnapshot

public struct DjiVolumeDescriptor: Encodable, Equatable, Sendable {
    public let volumeId: String
    public let label: String
    public let mountPath: String
    public let isRemovable: Bool
    public let stagedReadOnly: Bool
    public let relativeWavPaths: [String]

    public init(
        volumeId: String, label: String, mountPath: String, isRemovable: Bool,
        relativeWavPaths: [String], stagedReadOnly: Bool = false
    ) {
        self.volumeId = volumeId
        self.label = label
        self.mountPath = mountPath
        self.isRemovable = isRemovable
        self.stagedReadOnly = stagedReadOnly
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
    public let micLedOff: Bool
    public let noiseCancellation: String
    public let autoRecordMode: String
    public let lowBatteryAutoRecord: Bool
    public let recordingTimeRemainingTenths: UInt16?
    public let inputLevel: UInt8?

    public init(
        slot: Int,
        connected: Bool,
        batteryLevel: UInt8?,
        charging: Bool,
        internalRecording: Bool,
        float32Recording: Bool,
        micLedOff: Bool = false,
        noiseCancellation: String = "off",
        autoRecordMode: String = "off",
        lowBatteryAutoRecord: Bool = false,
        recordingTimeRemainingTenths: UInt16?,
        inputLevel: UInt8?
    ) {
        self.slot = slot
        self.connected = connected
        self.batteryLevel = batteryLevel
        self.charging = charging
        self.internalRecording = internalRecording
        self.float32Recording = float32Recording
        self.micLedOff = micLedOff
        self.noiseCancellation = noiseCancellation
        self.autoRecordMode = autoRecordMode
        self.lowBatteryAutoRecord = lowBatteryAutoRecord
        self.recordingTimeRemainingTenths = recordingTimeRemainingTenths
        self.inputLevel = inputLevel
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        slot = try c.decode(Int.self, forKey: .slot)
        connected = try c.decode(Bool.self, forKey: .connected)
        batteryLevel = try c.decodeIfPresent(UInt8.self, forKey: .batteryLevel)
        charging = try c.decodeIfPresent(Bool.self, forKey: .charging) ?? false
        internalRecording = try c.decodeIfPresent(Bool.self, forKey: .internalRecording) ?? false
        float32Recording = try c.decodeIfPresent(Bool.self, forKey: .float32Recording) ?? false
        micLedOff = try c.decodeIfPresent(Bool.self, forKey: .micLedOff) ?? false
        noiseCancellation = try c.decodeIfPresent(String.self, forKey: .noiseCancellation) ?? "off"
        autoRecordMode = try c.decodeIfPresent(String.self, forKey: .autoRecordMode) ?? "off"
        lowBatteryAutoRecord = try c.decodeIfPresent(Bool.self, forKey: .lowBatteryAutoRecord) ?? false
        recordingTimeRemainingTenths = try c.decodeIfPresent(UInt16.self, forKey: .recordingTimeRemainingTenths)
        inputLevel = try c.decodeIfPresent(UInt8.self, forKey: .inputLevel)
    }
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
    public let lastCleanedCount: Int
    public let stagedReadOnly: Bool
    public let cleanConfirmToken: String?

    public init(
        volumeId: String,
        label: String,
        mountPath: String,
        remembered: Bool,
        wavCount: Int,
        lastImportedCount: Int,
        lastSkippedCount: Int,
        importedCount: Int,
        pendingCount: Int,
        lastFailedCount: Int,
        importing: Bool,
        lastCleanedCount: Int = 0,
        cleanConfirmToken: String? = nil,
        stagedReadOnly: Bool = false
    ) {
        self.volumeId = volumeId
        self.label = label
        self.mountPath = mountPath
        self.remembered = remembered
        self.wavCount = wavCount
        self.lastImportedCount = lastImportedCount
        self.lastSkippedCount = lastSkippedCount
        self.importedCount = importedCount
        self.pendingCount = pendingCount
        self.lastFailedCount = lastFailedCount
        self.importing = importing
        self.lastCleanedCount = lastCleanedCount
        self.stagedReadOnly = stagedReadOnly
        self.cleanConfirmToken = cleanConfirmToken
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        volumeId = try c.decode(String.self, forKey: .volumeId)
        label = try c.decode(String.self, forKey: .label)
        mountPath = try c.decode(String.self, forKey: .mountPath)
        remembered = try c.decode(Bool.self, forKey: .remembered)
        wavCount = try c.decode(Int.self, forKey: .wavCount)
        lastImportedCount = try c.decode(Int.self, forKey: .lastImportedCount)
        lastSkippedCount = try c.decode(Int.self, forKey: .lastSkippedCount)
        importedCount = try c.decode(Int.self, forKey: .importedCount)
        pendingCount = try c.decode(Int.self, forKey: .pendingCount)
        lastFailedCount = try c.decode(Int.self, forKey: .lastFailedCount)
        importing = try c.decodeIfPresent(Bool.self, forKey: .importing) ?? false
        lastCleanedCount = try c.decodeIfPresent(Int.self, forKey: .lastCleanedCount) ?? 0
        stagedReadOnly = try c.decodeIfPresent(Bool.self, forKey: .stagedReadOnly) ?? false
        cleanConfirmToken = try c.decodeIfPresent(String.self, forKey: .cleanConfirmToken)
    }

    // Transient identities are valid only for the current mount.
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
    public let rxChannelMode: String?
    public let rxSafetyTrack: Bool
    public let micLedOff: Bool
    public let noiseCancellation: String
    public let audioReady: Bool
    public let statusHint: String?
    public let autoImportEnabled: Bool
    public let autoStereoOnDualTx: Bool
    public let txQuickNoteSyncEnabled: Bool
    public let primaryTxSlot: Int
    public let transmitters: [DjiTransmitterSnapshot]
    public let volumes: [DjiVolumeSnapshot]
    public let pendingOutbound: [DjiOutboundSnapshot]

    public init(
        connected: Bool,
        productId: UInt16?,
        deviceName: String?,
        firmwareVersion: String?,
        rxBatteryLevel: UInt8?,
        rxCharging: Bool,
        rxChannelMode: String? = nil,
        rxSafetyTrack: Bool = false,
        micLedOff: Bool = false,
        noiseCancellation: String = "off",
        audioReady: Bool,
        statusHint: String?,
        autoImportEnabled: Bool,
        autoStereoOnDualTx: Bool = true,
        txQuickNoteSyncEnabled: Bool = true,
        primaryTxSlot: Int = 1,
        transmitters: [DjiTransmitterSnapshot],
        volumes: [DjiVolumeSnapshot],
        pendingOutbound: [DjiOutboundSnapshot]
    ) {
        self.connected = connected
        self.productId = productId
        self.deviceName = deviceName
        self.firmwareVersion = firmwareVersion
        self.rxBatteryLevel = rxBatteryLevel
        self.rxCharging = rxCharging
        self.rxChannelMode = rxChannelMode
        self.rxSafetyTrack = rxSafetyTrack
        self.micLedOff = micLedOff
        self.noiseCancellation = noiseCancellation
        self.audioReady = audioReady
        self.statusHint = statusHint
        self.autoImportEnabled = autoImportEnabled
        self.autoStereoOnDualTx = autoStereoOnDualTx
        self.txQuickNoteSyncEnabled = txQuickNoteSyncEnabled
        self.primaryTxSlot = primaryTxSlot
        self.transmitters = transmitters
        self.volumes = volumes
        self.pendingOutbound = pendingOutbound
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        connected = try c.decodeIfPresent(Bool.self, forKey: .connected) ?? false
        productId = try c.decodeIfPresent(UInt16.self, forKey: .productId)
        deviceName = try c.decodeIfPresent(String.self, forKey: .deviceName)
        firmwareVersion = try c.decodeIfPresent(String.self, forKey: .firmwareVersion)
        rxBatteryLevel = try c.decodeIfPresent(UInt8.self, forKey: .rxBatteryLevel)
        rxCharging = try c.decodeIfPresent(Bool.self, forKey: .rxCharging) ?? false
        rxChannelMode = try c.decodeIfPresent(String.self, forKey: .rxChannelMode)
        rxSafetyTrack = try c.decodeIfPresent(Bool.self, forKey: .rxSafetyTrack) ?? false
        micLedOff = try c.decodeIfPresent(Bool.self, forKey: .micLedOff) ?? false
        noiseCancellation = try c.decodeIfPresent(String.self, forKey: .noiseCancellation) ?? "off"
        audioReady = try c.decodeIfPresent(Bool.self, forKey: .audioReady) ?? false
        statusHint = try c.decodeIfPresent(String.self, forKey: .statusHint)
        autoImportEnabled = try c.decodeIfPresent(Bool.self, forKey: .autoImportEnabled) ?? true
        autoStereoOnDualTx = try c.decodeIfPresent(Bool.self, forKey: .autoStereoOnDualTx) ?? true
        txQuickNoteSyncEnabled = try c.decodeIfPresent(Bool.self, forKey: .txQuickNoteSyncEnabled) ?? true
        primaryTxSlot = try c.decodeIfPresent(Int.self, forKey: .primaryTxSlot) ?? 1
        transmitters = try c.decodeIfPresent([DjiTransmitterSnapshot].self, forKey: .transmitters) ?? []
        volumes = try c.decodeIfPresent([DjiVolumeSnapshot].self, forKey: .volumes) ?? []
        pendingOutbound = try c.decodeIfPresent([DjiOutboundSnapshot].self, forKey: .pendingOutbound) ?? []
    }

    public static let empty = DjiSnapshot(
        connected: false, productId: nil, deviceName: nil, firmwareVersion: nil,
        rxBatteryLevel: nil, rxCharging: false, rxChannelMode: nil, rxSafetyTrack: false,
        micLedOff: false, noiseCancellation: "off", audioReady: false, statusHint: nil,
        autoImportEnabled: true, txQuickNoteSyncEnabled: true, transmitters: [], volumes: [], pendingOutbound: []
    )
}
