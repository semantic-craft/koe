package com.semanticcraft.koe.core

import kotlinx.serialization.Serializable

@Serializable
data class DjiVolumeDescriptor(
    val volumeId: String,
    val label: String,
    val mountPath: String,
    val isRemovable: Boolean,
    val relativeWavPaths: List<String>,
    val stagedReadOnly: Boolean = false,
)

@Serializable
data class DjiVolumeBatch(val index: Int, val last: Boolean)

@Serializable
data class DjiTransmitterSnapshot(
    val slot: Int,
    val connected: Boolean,
    val batteryLevel: Int? = null,
    val charging: Boolean,
    val internalRecording: Boolean,
    val float32Recording: Boolean,
    val micLedOff: Boolean = false,
    val noiseCancellation: String = "off",
    val autoRecordMode: String = "off",
    val lowBatteryAutoRecord: Boolean = false,
    val recordingTimeRemainingTenths: Int? = null,
    val inputLevel: Int? = null,
)

@Serializable
data class DjiVolumeSnapshot(
    val volumeId: String,
    val label: String,
    val mountPath: String,
    val remembered: Boolean,
    val wavCount: Int,
    val lastImportedCount: Int,
    val lastSkippedCount: Int,
    val importedCount: Int,
    val pendingCount: Int,
    val lastFailedCount: Int,
    val importing: Boolean = false,
    val lastCleanedCount: Int = 0,
    val cleanConfirmToken: String? = null,
    val stagedReadOnly: Boolean = false,
)

@Serializable
data class DjiOutboundSnapshot(val seq: Long, val hex: String)

@Serializable
data class DjiSnapshot(
    val connected: Boolean = false,
    val productId: Int? = null,
    val deviceName: String? = null,
    val firmwareVersion: String? = null,
    val rxBatteryLevel: Int? = null,
    val rxCharging: Boolean = false,
    val rxChannelMode: String? = null,
    val rxSafetyTrack: Boolean = false,
    val micLedOff: Boolean = false,
    val noiseCancellation: String = "off",
    val audioReady: Boolean = false,
    val statusHint: String? = null,
    val autoStereoOnDualTx: Boolean = true,
    val autoImportEnabled: Boolean = true,
    val txQuickNoteSyncEnabled: Boolean = true,
    val primaryTxSlot: Int = 1,
    val transmitters: List<DjiTransmitterSnapshot> = emptyList(),
    val volumes: List<DjiVolumeSnapshot> = emptyList(),
    val pendingOutbound: List<DjiOutboundSnapshot> = emptyList(),
)
