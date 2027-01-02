package com.semanticcraft.koe.core

import com.semanticcraft.koe.bridge.KoeNativeBridge
import java.nio.charset.StandardCharsets

interface HostBridgeClient {
    fun apiVersion(): Int

    fun sessionCreate(directory: String): Long

    fun sessionCreateWithCredentials(
        directory: String,
        credentialBridge: KoeNativeBridge.CredentialBridge,
        isolated: Boolean,
    ): Long

    fun sessionDestroy(handle: Long): Boolean

    fun sessionGeneration(handle: Long): Long

    fun sessionSnapshotJson(handle: Long, nowEpochSec: Long): String?

    fun sessionDispatchJson(handle: Long, commandJson: String, nowEpochSec: Long): String?

    fun sessionIngestBle(handle: Long, bytes: ByteArray, nowEpochSec: Long): Long

    fun sessionIngestDjiUsb(handle: Long, bytes: ByteArray, nowEpochSec: Long): Long = 0L

    fun sessionIngestPcm(
        handle: Long,
        recordId: String,
        sessionId: String,
        lane: String,
        sequence: Long,
        epoch: Long,
        capturedStartNs: Long?,
        samples: ShortArray,
        sampleCount: Int,
        lastProjectedNowSec: Long,
        nowEpochSec: Long,
    ): PcmIngestReceipt

    fun sessionReportPlaybackProgress(
        handle: Long,
        recordId: String,
        requestId: Long,
        positionMs: Long,
        isPlaying: Boolean,
        lastProjectedNowSec: Long,
        nowEpochSec: Long,
    ): PlaybackProgressReceipt

    fun sessionDrainBleTx(handle: Long): ByteArray?

    fun sessionDrainLocalAsr(handle: Long): ByteArray?

    fun sessionPollTimers(handle: Long, elapsedMs: Long, nowEpochSec: Long): Long

    fun sessionSetWakeupCallback(handle: Long, onWakeup: (() -> Unit)?): Boolean = false

    fun sessionNextTimerDelayMs(handle: Long, nowEpochSec: Long): Long = -1L

    fun sessionExportDiagnosticsJson(handle: Long, nowEpochSec: Long): String? = null
}

internal fun unpackPcmReceipt(values: LongArray?, nowEpochSec: Long): PcmIngestReceipt {
    if (values == null || values.size < 8) {
        return PcmIngestReceipt(0L, 0L, 0L, 0L, nowEpochSec, 0.0, PcmIngestStatus.REJECTED, true)
    }
    return PcmIngestReceipt(
        generation = values[0],
        prevGeneration = values[1],
        nextSequence = values[2],
        durationMs = values[3],
        nowEpochSec = values[4],
        level = values[5].toDouble() / 1_000.0,
        status = PcmIngestStatus.fromCode(values[6].toInt()),
        needsFullSnapshot = values[7] != 0L,
    )
}

internal fun unpackPlaybackReceipt(values: LongArray?, nowEpochSec: Long): PlaybackProgressReceipt {
    if (values == null || values.size < 7) {
        return PlaybackProgressReceipt(0L, 0L, 0L, nowEpochSec, false, false, true)
    }
    return PlaybackProgressReceipt(
        generation = values[0],
        prevGeneration = values[1],
        positionMs = values[2],
        nowEpochSec = values[3],
        isPlaying = values[4] != 0L,
        applied = values[5] != 0L,
        needsFullSnapshot = values[6] != 0L,
    )
}

class JniHostBridgeClient : HostBridgeClient {
    private class CachedUtf8(val key: String, val bytes: ByteArray)

    private class Utf8Slot {
        @Volatile private var cached: CachedUtf8? = null

        fun encode(key: String): ByteArray {
            if (key.length > 256) return key.toByteArray(StandardCharsets.UTF_8)
            val current = cached
            if (current != null && current.key == key) return current.bytes
            val bytes = key.toByteArray(StandardCharsets.UTF_8)
            cached = CachedUtf8(key, bytes)
            return bytes
        }
    }

    private val recordIds = Utf8Slot()
    private val sessionIds = Utf8Slot()
    private val lanes = Utf8Slot()
    private val pcmReceipts = ThreadLocal.withInitial { LongArray(8) }
    private val playbackReceipts = ThreadLocal.withInitial { LongArray(7) }

    override fun apiVersion(): Int {
        ensureLibrariesLoaded()
        return KoeNativeBridge.nativeApiVersion()
    }

    override fun sessionCreate(directory: String): Long {
        ensureLibrariesLoaded()
        return KoeNativeBridge.nativeSessionCreate(directory.toByteArray(StandardCharsets.UTF_8))
    }

    override fun sessionCreateWithCredentials(
        directory: String,
        credentialBridge: KoeNativeBridge.CredentialBridge,
        isolated: Boolean,
    ): Long {
        ensureLibrariesLoaded()
        return KoeNativeBridge.nativeSessionCreateWithCredentials(
            directory.toByteArray(StandardCharsets.UTF_8),
            credentialBridge,
            isolated,
        )
    }

    override fun sessionDestroy(handle: Long): Boolean {
        ensureLibrariesLoaded()
        return KoeNativeBridge.nativeSessionDestroy(handle)
    }

    override fun sessionGeneration(handle: Long): Long {
        ensureLibrariesLoaded()
        return KoeNativeBridge.nativeSessionGeneration(handle)
    }

    override fun sessionSnapshotJson(handle: Long, nowEpochSec: Long): String? {
        ensureLibrariesLoaded()
        val raw = KoeNativeBridge.nativeSessionSnapshotJson(handle, nowEpochSec) ?: return null
        return String(raw, StandardCharsets.UTF_8)
    }

    override fun sessionDispatchJson(handle: Long, commandJson: String, nowEpochSec: Long): String? {
        ensureLibrariesLoaded()
        val raw = KoeNativeBridge.nativeSessionDispatchJson(
            handle,
            commandJson.toByteArray(StandardCharsets.UTF_8),
            nowEpochSec,
        ) ?: return null
        return String(raw, StandardCharsets.UTF_8)
    }

    override fun sessionIngestBle(handle: Long, bytes: ByteArray, nowEpochSec: Long): Long {
        ensureLibrariesLoaded()
        return KoeNativeBridge.nativeSessionIngestBle(handle, bytes, nowEpochSec)
    }

    override fun sessionIngestDjiUsb(handle: Long, bytes: ByteArray, nowEpochSec: Long): Long {
        ensureLibrariesLoaded()
        return KoeNativeBridge.nativeSessionIngestDjiUsb(handle, bytes, nowEpochSec)
    }

    override fun sessionIngestPcm(
        handle: Long,
        recordId: String,
        sessionId: String,
        lane: String,
        sequence: Long,
        epoch: Long,
        capturedStartNs: Long?,
        samples: ShortArray,
        sampleCount: Int,
        lastProjectedNowSec: Long,
        nowEpochSec: Long,
    ): PcmIngestReceipt {
        ensureLibrariesLoaded()
        val raw = pcmReceipts.get()
        val written = KoeNativeBridge.nativeSessionIngestPcmInto(
            handle,
            recordIds.encode(recordId),
            sessionIds.encode(sessionId),
            lanes.encode(lane),
            sequence,
            epoch,
            capturedStartNs ?: 0L,
            capturedStartNs != null,
            samples,
            sampleCount,
            lastProjectedNowSec,
            nowEpochSec,
            raw,
        )
        return unpackPcmReceipt(if (written) raw else null, nowEpochSec)
    }

    override fun sessionReportPlaybackProgress(
        handle: Long,
        recordId: String,
        requestId: Long,
        positionMs: Long,
        isPlaying: Boolean,
        lastProjectedNowSec: Long,
        nowEpochSec: Long,
    ): PlaybackProgressReceipt {
        ensureLibrariesLoaded()
        val raw = playbackReceipts.get()
        val written = KoeNativeBridge.nativeSessionReportPlaybackProgressInto(
            handle,
            recordIds.encode(recordId),
            requestId,
            positionMs,
            isPlaying,
            lastProjectedNowSec,
            nowEpochSec,
            raw,
        )
        return unpackPlaybackReceipt(if (written) raw else null, nowEpochSec)
    }

    override fun sessionDrainBleTx(handle: Long): ByteArray? {
        ensureLibrariesLoaded()
        return KoeNativeBridge.nativeSessionDrainBleTx(handle)
    }

    override fun sessionDrainLocalAsr(handle: Long): ByteArray? {
        ensureLibrariesLoaded()
        return KoeNativeBridge.nativeSessionDrainLocalAsr(handle)
    }

    override fun sessionPollTimers(handle: Long, elapsedMs: Long, nowEpochSec: Long): Long {
        ensureLibrariesLoaded()
        return KoeNativeBridge.nativeSessionPollTimers(handle, elapsedMs, nowEpochSec)
    }

    override fun sessionSetWakeupCallback(handle: Long, onWakeup: (() -> Unit)?): Boolean {
        ensureLibrariesLoaded()
        val bridge = onWakeup?.let { callback -> KoeNativeBridge.WakeupBridge { callback() } }
        return KoeNativeBridge.nativeSessionSetWakeupCallback(handle, bridge)
    }

    override fun sessionNextTimerDelayMs(handle: Long, nowEpochSec: Long): Long {
        ensureLibrariesLoaded()
        return KoeNativeBridge.nativeSessionNextTimerDelayMs(handle, nowEpochSec)
    }

    override fun sessionExportDiagnosticsJson(handle: Long, nowEpochSec: Long): String? {
        ensureLibrariesLoaded()
        val raw = KoeNativeBridge.nativeSessionExportDiagnosticsJson(handle, nowEpochSec) ?: return null
        return String(raw, StandardCharsets.UTF_8)
    }

    companion object {
        private val loadLock = Any()

        @Volatile
        private var loaded = false

        fun ensureLibrariesLoaded() {
            if (loaded) return
            synchronized(loadLock) {
                if (loaded) return
                // Explicit dependency order keeps dlopen deterministic on API 29-36.
                KoeNativeBridge.loadLibrary("c++_shared")
                KoeNativeBridge.loadLibrary("koe_host_api")
                KoeNativeBridge.loadLibrary("koe_android")
                loaded = true
            }
        }
    }
}
