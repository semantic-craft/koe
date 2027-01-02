package com.semanticcraft.koe.core

import com.semanticcraft.koe.bridge.KoeNativeBridge
import java.io.File
import java.util.concurrent.Executor
import java.util.concurrent.RejectedExecutionException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.flow.StateFlow

class HostSessionStore(
    val workspacePath: String,
    internal val bridge: HostBridgeClient = JniHostBridgeClient(),
    private val credentials: KoeNativeBridge.CredentialBridge? = null,
    private val isolatedCredentials: Boolean = true,
    private val allowDebugFixture: Boolean = false,
    private val clockEpochSec: () -> Long = { System.currentTimeMillis() / 1_000L },
    private val clockEpochMs: () -> Long = { System.currentTimeMillis() },
    autoOpen: Boolean = true,
    private val verificationTrace: Boolean = false,
    private val commandExecutor: Executor? = null,
    private val snapshotDecoder: (String) -> HostSnapshot = { HostJson.json.decodeFromString(HostSnapshot.serializer(), it) },
) {
    internal val stateLock = Any()
    private var currentSnapshot: HostSnapshot = HostSnapshot.empty
    private var cachedLiveSegmentsRef: List<SegmentSnapshot>? = null
    private var cachedLiveMaxEndMs = 0L
    private var publishSequence: Long = 0L
    private var sessionEpoch: Long = 0L
    private var lastProjectedNowSec: Long = 0L
    private var requestGate = ViewRequestGeneration()
    private var resumeLiveOnCommand = false
    private val traceBuffer = HostTraceRingBuffer(if (verificationTrace) 2048 else HostTraceRingBuffer.DEFAULT_CAPACITY)
    internal val slices = HostSessionSliceFlows()

    var handle: Long = 0L
        private set
    var nativeError: String? = null
        private set
    @Volatile var bridgeActions: HostBridgeActions = HostBridgeActions()
    @Volatile var onSnapshotChanged: ((HostSnapshot) -> Unit)? = null
    @Volatile internal var onSnapshotPublished: ((HostSnapshot, Long) -> Unit)? = null
    @Volatile var onStateMutated: (() -> Unit)? = null
    @Volatile var onTraceUpdated: (() -> Unit)? = null
    @Volatile internal var registeredWakeupCallback: (() -> Unit)? = null

    val platform: StateFlow<HostPlatformSnapshot> = slices.platform
    val navigation: StateFlow<NavigationChromeSlice> = slices.navigation
    val today: StateFlow<TodaySlice> = slices.today
    val quickNoteWorkspace: StateFlow<QuickNoteWorkspaceSnapshot> = slices.quickNoteWorkspace
    val allDayWorkspace: StateFlow<AllDayWorkspaceSnapshot> = slices.allDayWorkspace
    val liveMinutesWorkspace: StateFlow<LiveMinutesWorkspaceSnapshot> = slices.liveMinutesWorkspace
    val liveMinutesCoverage: StateFlow<MeetingCoverageSnapshot?> = slices.liveMinutesCoverage
    val recordDetail: StateFlow<RecordDetailSlice> = slices.recordDetail
    val records: StateFlow<List<RecordSnapshot>> = slices.records
    val tasks: StateFlow<List<TaskSnapshot>> = slices.tasks
    val memories: StateFlow<List<MemorySnapshot>> = slices.memories
    val trashRecords: StateFlow<List<TrashRecordSnapshot>> = slices.trashRecords
    val ask: StateFlow<AskSnapshot> = slices.ask
    val captureStudio: StateFlow<CaptureStudioSlice> = slices.captureStudio
    val device: StateFlow<DeviceSnapshot> = slices.device
    val settings: StateFlow<SettingsSlice> = slices.settings
    val playback: StateFlow<PlaybackSnapshot> = slices.playback
    val keepAwake: StateFlow<Boolean> = slices.keepAwake
    val activeCapture: StateFlow<ActiveCaptureSnapshot?> = slices.activeCapture
    val liveCaption: StateFlow<LiveCaptionSnapshot?> = slices.liveCaption

    val currentGeneration: Long get() = synchronized(stateLock) { currentSnapshot.generation }

    fun currentLifecycle(): LifecycleSnapshot? = synchronized(stateLock) { currentSnapshot.lifecycle }

    internal fun currentDji(): DjiSnapshot = synchronized(stateLock) { currentSnapshot.dji }

    fun currentMicrophone(): MicrophoneSnapshot? = synchronized(stateLock) { currentSnapshot.microphone }

    init { if (autoOpen) openSession() }

    fun openSession(): Boolean = openSession(refreshInitialSnapshot = true)

    internal fun openSession(refreshInitialSnapshot: Boolean): Boolean {
        var pendingLog: KoeLogger.PendingError? = null
        val opened = synchronized(stateLock) {
            if (handle != 0L) return true
            val actualVersion = bridge.apiVersion()
            if (actualVersion != EXPECTED_ABI_VERSION) {
                pendingLog = KoeLogger.PendingError("KoeSession", "open_session", "expected=$EXPECTED_ABI_VERSION actual=$actualVersion", "abi_mismatch")
                setNativeErrorLocked("应用与数据引擎版本不一致，请重新构建应用。")
                false
            } else {
                val created = credentials?.let {
                    bridge.sessionCreateWithCredentials(workspacePath, it, isolatedCredentials)
                } ?: bridge.sessionCreate(workspacePath)
                if (created == 0L) {
                    pendingLog = KoeLogger.PendingError("KoeSession", "open_session", "isolated=$isolatedCredentials returned 0", "session_open_failed")
                    setNativeErrorLocked("无法打开工作区，请检查文件夹的访问权限。")
                    false
                } else {
                    handle = created
                    sessionEpoch += 1L
                    registeredWakeupCallback?.let { bridge.sessionSetWakeupCallback(created, it) }
                    true
                }
            }
        }
        pendingLog?.emit()
        if (!opened) return false
        if (refreshInitialSnapshot) {
            refreshSnapshot()
            onStateMutated?.invoke()
        }
        return true
    }

    fun shutdown() {
        synchronized(stateLock) {
            sessionEpoch += 1L
            registeredWakeupCallback = null
            if (handle == 0L) return
            bridge.sessionSetWakeupCallback(handle, null)
            bridge.sessionDestroy(handle)
            handle = 0L
        }
    }

    fun reportNativeError(message: String) {
        synchronized(stateLock) { setNativeErrorLocked(message) }
    }

    fun clearError() {
        enqueueOrRun {
            synchronized(stateLock) { setNativeErrorLocked(null) }
            sendReturningError(HostCommand.ClearError)
        }
    }

    fun recentTraceEntries(): List<HostTraceEntry> = traceBuffer.snapshot()

    fun exportTraceJson(): String = traceBuffer.exportJson()

    fun exportRustDiagnosticsJson(nowEpochSec: Long = 0L): String? = synchronized(stateLock) {
        if (handle == 0L) null else bridge.sessionExportDiagnosticsJson(handle, resolveNowEpochSec(nowEpochSec))
    }

    fun writeTraceAtomically(outputFile: File): Boolean = traceBuffer.writeAtomically(outputFile)

    fun send(command: HostCommand, nowEpochSec: Long = 0L, afterDispatch: (() -> Unit)? = null) {
        enqueueOrRun {
            sendReturningError(command, nowEpochSec)
            afterDispatch?.invoke()
        }
    }

    suspend fun sendReturningErrorAsync(command: HostCommand, nowEpochSec: Long = 0L): String? =
        sendAndCaptureAsync(command, nowEpochSec, "工作区正在关闭。") { it }

    internal data class HighlightOpenOutcome(
        val error: String?,
        val expectedPlaybackRequestId: Long,
        val canAutoPlay: Boolean,
    )

    internal suspend fun openHighlightSourceAsync(
        recordId: String, segmentId: String, nowEpochSec: Long = 0L,
        detailId: String = recordId, voice: HostCommand.OpenVoiceSource? = null,
    ): HighlightOpenOutcome = sendAndCaptureAsync(
        voice ?: HostCommand.OpenSource(recordId, segmentId), nowEpochSec,
        HighlightOpenOutcome(error = "工作区正在关闭。", expectedPlaybackRequestId = 0L, canAutoPlay = false),
    ) { error ->
        val currentPlayback = playback.value
        HighlightOpenOutcome(
            error = error,
            expectedPlaybackRequestId = currentPlayback.requestId,
            canAutoPlay = error == null && recordDetail.value.detail?.id == detailId &&
                currentPlayback.recordId == recordId && currentPlayback.canRequestPlayback && !currentPlayback.isPlaying,
        )
    }

    internal fun playRecordIfPaused(
        expectedRecordId: String, expectedRequestId: Long, nowEpochSec: Long = 0L,
        detailId: String = expectedRecordId, voice: HostCommand.OpenVoiceSource? = null,
        isStillValid: () -> Boolean = { true },
    ) {
        enqueueOrRun {
            if (!isStillValid()) return@enqueueOrRun
            val command = HostCommand.Playback(true)
            encodeAndDispatch("command", command.commandType, nowEpochSec, command::toJsonString) {
                // Rust may have advanced while another thread is decoding its snapshot outside the lock.
                val currentPlayback = currentSnapshot.playback
                isStillValid() &&
                    bridge.sessionGeneration(handle) == currentSnapshot.generation &&
                    currentSnapshot.detail?.id == detailId &&
                    (voice == null && detailId == expectedRecordId ||
                        voice != null && voice.recordId == expectedRecordId &&
                        currentSnapshot.focusSegmentId?.let { currentSnapshot.detail?.voiceSource(it)?.open() } == voice) &&
                    currentPlayback.recordId == expectedRecordId &&
                    currentPlayback.requestId == expectedRequestId &&
                    currentPlayback.canRequestPlayback &&
                    !currentPlayback.isPlaying
            }
        }
    }

    // Capture the command's snapshot before the executor can advance to the next command.
    private suspend fun <T> sendAndCaptureAsync(
        command: HostCommand, nowEpochSec: Long, rejected: T, capture: (String?) -> T,
    ): T {
        fun dispatch() = capture(sendReturningError(command, nowEpochSec))
        val executor = commandExecutor ?: return dispatch()
        val result = CompletableDeferred<T>()
        try {
            executor.execute {
                try {
                    result.complete(dispatch())
                } catch (error: Throwable) {
                    result.completeExceptionally(error)
                }
            }
        } catch (error: RejectedExecutionException) {
            KoeLogger.w("KoeSession", "send_command_async", "command=${command.commandType}", "executor_rejected", error)
            result.complete(rejected)
        }
        return result.await()
    }

    fun sendReturningError(command: HostCommand, nowEpochSec: Long = 0L): String? =
        encodeAndDispatch("command", command.commandType, nowEpochSec, command::toJsonString)?.error

    fun send(event: HostAdapterEvent, nowEpochSec: Long = 0L, afterDispatch: (() -> Unit)? = null) {
        enqueueOrRun {
            sendEventSync(event, nowEpochSec)
            afterDispatch?.invoke()
        }
    }

    fun sendEventSync(event: HostAdapterEvent, nowEpochSec: Long = 0L) {
        encodeAndDispatch("event", event.eventType, nowEpochSec, event::toJsonString)
    }

    internal fun sendInitialEventOrRefreshSync(event: HostAdapterEvent, nowEpochSec: Long = 0L) {
        val result = encodeAndDispatch("event", event.eventType, nowEpochSec, event::toJsonString, notifyMutated = false)
        if (result?.accepted != true) refreshSnapshot(nowEpochSec)
        onStateMutated?.invoke()
    }

    private fun encodeAndDispatch(
        traceKind: String, name: String, nowEpochSec: Long, encode: () -> String,
        notifyMutated: Boolean = true,
        canDispatchLocked: () -> Boolean = { true },
    ): ApplySnapshotResult? {
        val json = try {
            encode()
        } catch (error: Exception) {
            val detail = KoeLogger.e("KoeSession", "encode_$traceKind", "$traceKind=$name", "encode_failed", error)
            val message = "无法发送这次操作，请重试。"
            synchronized(stateLock) {
                setNativeErrorLocked(message)
                recordTraceLocked(kind = traceKind, name = name, errorDetail = detail)
            }
            onTraceUpdated?.invoke()
            return ApplySnapshotResult(false, error = message)
        }
        return dispatchEncodedJson(json, traceKind, name, nowEpochSec, notifyMutated, canDispatchLocked)
    }

    val canReleaseToPhone: Boolean get() = today.value.picker?.canReleaseToPhone ?: (device.value.transferPhase != "pulling_offline")

    fun startCapture(mode: CaptureMode, stayOnPage: Boolean = false) {
        enqueueOrRun {
            sendReturningError(HostCommand.StartCaptureMode(mode = mode, stayOnPage = stayOnPage))
            bridgeActions.flushBleOutbound()
        }
    }

    fun toggleModeSession(card: ModePickerCardSnapshot) {
        if (card.isSessionActive) performCaptureAction(CaptureAction.END)
        else CaptureMode.fromRaw(card.mode)?.let { startCapture(it, stayOnPage = true) }
    }

    fun performCaptureAction(action: CaptureAction) {
        enqueueOrRun {
            if (action == CaptureAction.RESUME && (currentMicrophone() != null || captureStudio.value.studio.activeSource != "bean")) {
                bridgeActions.resumeMicrophone()
            } else {
                sendReturningError(HostCommand.CaptureActionCommand(action = action))
                bridgeActions.flushBleOutbound()
            }
        }
    }

    private fun enqueueOrRun(task: () -> Unit) {
        val executor = commandExecutor
        if (executor == null) {
            task()
        } else {
            try {
                executor.execute(task)
            } catch (error: RejectedExecutionException) {
                KoeLogger.w("KoeSession", "enqueue_command", "executor rejected task", "executor_rejected", error)
            }
        }
    }

    fun refreshSnapshot(nowEpochSec: Long = 0L) {
        var nullFailure: ApplySnapshotResult? = null
        val pending = synchronized(stateLock) {
            if (handle == 0L) return
            val effectiveNow = resolveNowEpochSec(nowEpochSec)
            val raw = try {
                bridge.sessionSnapshotJson(handle, effectiveNow)
            } catch (error: Throwable) {
                recordTraceLocked(kind = "snapshot", name = "snapshot", errorDetail = null)
                throw error
            }
            if (raw == null) {
                val diag = KoeLogger.PendingError("KoeSession", "refresh_snapshot", "bridge returned null", "snapshot_null")
                nullFailure = snapshotFailureLocked("无法读取工作区状态。", diag).also {
                    recordTraceLocked(kind = "snapshot", name = "snapshot", errorDetail = it.diagnostic?.detail)
                }
                null
            } else {
                PendingSnapshotDecode(json = raw, sessionEpoch = sessionEpoch, projectedNowSec = effectiveNow)
            }
        }
        if (pending == null) {
            nullFailure?.let { finishApplyResult(it, notifyTrace = true) }
            return
        }
        decodeAndCommitTraced(pending, traceKind = "snapshot", traceName = "snapshot", notifyMutated = false)
    }

    fun refreshSnapshotIfNeeded(minGeneration: Long, nowEpochSec: Long = 0L) {
        val needsRefresh = synchronized(stateLock) { minGeneration > currentSnapshot.generation }
        if (needsRefresh) refreshSnapshot(nowEpochSec)
    }

    fun ingestMicrophonePcm(
        recordId: String, sessionId: String, lane: String, sequence: Long, epoch: Long,
        capturedStartNs: Long?, samples: ShortArray, sampleCount: Int = samples.size, nowEpochSec: Long = 0L,
    ): PcmIngestReceipt {
        var changedSnapshot: HostSnapshot? = null
        var publishedSeq = 0L
        val receipt = synchronized(stateLock) {
            if (handle == 0L) return PcmIngestReceipt(0L, 0L, PcmIngestStatus.REJECTED)
            setNativeErrorLocked(null)
            val raw = bridge.sessionIngestPcm(
                handle, recordId, sessionId, lane, sequence, epoch,
                capturedStartNs, samples, sampleCount, lastProjectedNowSec, nowEpochSec,
            )
            if (raw.status == PcmIngestStatus.ACCEPTED && !raw.needsFullSnapshot &&
                raw.prevGeneration == currentSnapshot.generation && requestGate.acceptRustGeneration(raw.generation)
            ) {
                val segments = currentSnapshot.workspaces?.liveMinutes?.segments
                if (segments !== cachedLiveSegmentsRef) {
                    cachedLiveMaxEndMs = segments?.maxOfOrNull { it.endMs } ?: 0L
                    cachedLiveSegmentsRef = segments
                }
                val next = currentSnapshot.updatingMicrophoneProgress(
                    raw.generation, lane, raw.nextSequence, raw.durationMs, raw.level, sampleCount,
                    precomputedMaxSegmentEndMs = cachedLiveMaxEndMs,
                )
                publishedSeq = commitFastPathLocked(next, raw.nowEpochSec)
                slices.updateMicrophoneProgress(next.activeCapture, next.workspaces?.liveMinutes?.coverage)
                changedSnapshot = next
            }
            raw
        }
        notifySnapshotPublished(changedSnapshot, publishedSeq)
        onStateMutated?.invoke()
        return receipt
    }

    fun reportPlaybackProgress(
        recordId: String, requestId: Long, positionMs: Long, isPlaying: Boolean, nowEpochSec: Long = 0L,
    ) {
        var needsFullRefresh = false
        var minRefreshGeneration: Long? = null
        var changedSnapshot: HostSnapshot? = null
        var publishedSeq = 0L
        synchronized(stateLock) {
            if (handle == 0L) return
            val receipt = bridge.sessionReportPlaybackProgress(
                handle, recordId, requestId, positionMs, isPlaying, lastProjectedNowSec, nowEpochSec,
            )
            when {
                receipt.needsFullSnapshot -> needsFullRefresh = true
                !receipt.applied -> minRefreshGeneration = receipt.generation
                receipt.prevGeneration != currentSnapshot.generation ||
                    !requestGate.acceptRustGeneration(receipt.generation) -> needsFullRefresh = true
                else -> {
                    val next = currentSnapshot.updatingPlayback(receipt.generation, receipt.positionMs, receipt.isPlaying)
                    publishedSeq = commitFastPathLocked(next, receipt.nowEpochSec)
                    slices.updatePlayback(next.playback)
                    changedSnapshot = next
                }
            }
        }
        notifySnapshotPublished(changedSnapshot, publishedSeq)
        if (needsFullRefresh) {
            refreshSnapshot(nowEpochSec)
        } else if (minRefreshGeneration != null) {
            refreshSnapshotIfNeeded(minRefreshGeneration, nowEpochSec)
        }
        onStateMutated?.invoke()
    }

    private fun commitFastPathLocked(next: HostSnapshot, projectedNowSec: Long): Long {
        currentSnapshot = next
        publishSequence += 1L
        if (projectedNowSec > 0L) lastProjectedNowSec = projectedNowSec
        return publishSequence
    }

    fun ingestBleChunk(bytes: ByteArray, nowEpochSec: Long = 0L) {
        val nextGeneration = synchronized(stateLock) {
            if (handle == 0L) return
            bridge.sessionIngestBle(handle, bytes, nowEpochSec)
        }
        refreshSnapshotIfNeeded(nextGeneration, nowEpochSec)
        onStateMutated?.invoke()
    }

    fun pollTimers(elapsedMs: Long, nowEpochSec: Long = 0L) {
        val nextGeneration = synchronized(stateLock) {
            if (handle == 0L) return
            bridge.sessionPollTimers(handle, elapsedMs, nowEpochSec)
        }
        refreshSnapshotIfNeeded(nextGeneration, nowEpochSec)
        onStateMutated?.invoke()
    }

    fun drainOutboundBleFrames(): List<ByteArray> {
        var invalidBytes: Int? = null
        val frames = synchronized(stateLock) {
            if (handle == 0L) return emptyList()
            val raw = bridge.sessionDrainBleTx(handle) ?: return emptyList()
            parseLengthPrefixedBleFrames(raw) ?: run {
                invalidBytes = raw.size
                setNativeErrorLocked("无法读取设备发送队列。")
                emptyList()
            }
        }
        invalidBytes?.let { KoeLogger.e("KoeBle", "drain_tx", "invalid framing bytes=$it", "ble_tx_framing") }
        return frames
    }

    fun drainLocalAsrEffects(): ByteArray = synchronized(stateLock) {
        if (handle == 0L) return ByteArray(0)
        bridge.sessionDrainLocalAsr(handle) ?: ByteArray(0)
    }

    fun loadDebugSnapshotFixtureJson(json: String, resumeLiveOnCommand: Boolean = false): Boolean {
        if (!allowDebugFixture) return false
        val outcome = decodeSnapshotJson(json, isFixture = true, decoder = snapshotDecoder)
        val result = synchronized(stateLock) {
            sessionEpoch += 1L
            commitDecodedSnapshotLocked(outcome, expectedSessionEpoch = null, projectedNowSec = 0L, resetGate = true).also {
                this.resumeLiveOnCommand = it.accepted && resumeLiveOnCommand
                recordTraceLocked(kind = "fixture", name = "fixture", errorDetail = it.diagnostic?.detail)
            }
        }
        return finishApplyResult(result, notifyTrace = true).accepted
    }

    internal fun applySnapshotJson(json: String, projectedNowSec: Long = 0L): Boolean {
        val capturedEpoch = synchronized(stateLock) { sessionEpoch }
        val outcome = decodeSnapshotJson(json, isFixture = false, decoder = snapshotDecoder)
        val result = synchronized(stateLock) {
            commitDecodedSnapshotLocked(outcome, capturedEpoch, projectedNowSec, resetGate = false)
        }
        return finishApplyResult(result).accepted
    }

    private fun dispatchEncodedJson(
        json: String, traceKind: String, commandType: String, nowEpochSec: Long,
        notifyMutated: Boolean, canDispatchLocked: () -> Boolean,
    ): ApplySnapshotResult? {
        var nullFailure: ApplySnapshotResult? = null
        val pending = synchronized(stateLock) {
            if (handle == 0L) return ApplySnapshotResult(false, error = "工作区未打开。")
            if (!canDispatchLocked()) return null
            if (resumeLiveOnCommand && traceKind == "command") {
                requestGate.reset(0)
                resumeLiveOnCommand = false
            }
            if (!preservesNativeErrorForCommand(commandType)) setNativeErrorLocked(null)
            val effectiveNow = resolveNowEpochSec(nowEpochSec)
            val response = bridge.sessionDispatchJson(handle, json, effectiveNow)
            if (response == null) {
                val diag = KoeLogger.PendingError("KoeSession", "dispatch_json", "$traceKind=$commandType returned null", "dispatch_null")
                nullFailure = snapshotFailureLocked("操作未能完成，请重试。工作区数据仍然保留。", diag).also {
                    recordTraceLocked(kind = traceKind, name = commandType, errorDetail = it.diagnostic?.detail)
                }
                null
            } else {
                PendingSnapshotDecode(json = response, sessionEpoch = sessionEpoch, projectedNowSec = effectiveNow)
            }
        }
        if (pending == null) return nullFailure?.let { finishApplyResult(it, notifyMutated, notifyTrace = true) }
        return decodeAndCommitTraced(pending, traceKind, commandType, notifyMutated)
    }

    private fun decodeAndCommitTraced(
        pending: PendingSnapshotDecode, traceKind: String, traceName: String, notifyMutated: Boolean,
    ): ApplySnapshotResult? {
        val outcome = decodeSnapshotJson(pending.json, isFixture = false, decoder = snapshotDecoder)
        val applied = synchronized(stateLock) {
            if (sessionEpoch != pending.sessionEpoch) null else commitDecodedSnapshotLocked(
                outcome, pending.sessionEpoch, pending.projectedNowSec, resetGate = false,
            ).also { recordTraceLocked(kind = traceKind, name = traceName, errorDetail = it.diagnostic?.detail) }
        } ?: return null
        return finishApplyResult(applied, notifyMutated = notifyMutated, notifyTrace = true)
    }

    private fun finishApplyResult(
        result: ApplySnapshotResult, notifyMutated: Boolean = false, notifyTrace: Boolean = false,
    ): ApplySnapshotResult {
        result.diagnostic?.emit()
        notifySnapshotPublished(result.changed, result.publishSequence)
        if (notifyMutated) onStateMutated?.invoke()
        if (notifyTrace) onTraceUpdated?.invoke()
        return result
    }

    private fun notifySnapshotPublished(snapshot: HostSnapshot?, sequence: Long) {
        if (snapshot == null) return
        onSnapshotPublished?.invoke(snapshot, sequence)
        onSnapshotChanged?.invoke(snapshot)
    }

    private fun snapshotFailureLocked(message: String, diagnostic: KoeLogger.PendingError? = null): ApplySnapshotResult {
        setNativeErrorLocked(message)
        return ApplySnapshotResult(false, error = message, diagnostic = diagnostic)
    }

    private fun commitDecodedSnapshotLocked(
        outcome: DecodedSnapshotOutcome, expectedSessionEpoch: Long?, projectedNowSec: Long, resetGate: Boolean,
    ): ApplySnapshotResult {
        if (!resetGate && expectedSessionEpoch != null && sessionEpoch != expectedSessionEpoch) return ApplySnapshotResult(false)
        val decoded = when (outcome) {
            is DecodedSnapshotOutcome.Failed -> return snapshotFailureLocked(outcome.message, outcome.diagnostic)
            is DecodedSnapshotOutcome.Valid -> outcome.snapshot
        }
        if (resetGate) {
            nativeError = null
            requestGate.reset(decoded.generation)
        } else if (!requestGate.acceptRustGeneration(decoded.generation)) {
            return ApplySnapshotResult(false, error = decoded.error)
        }
        if (projectedNowSec > 0L) lastProjectedNowSec = projectedNowSec
        if (decoded != currentSnapshot || resetGate) {
            // Release the previous transcript even if capture stops before the next PCM block.
            if (decoded.workspaces?.liveMinutes?.segments !== cachedLiveSegmentsRef) {
                cachedLiveSegmentsRef = null
                cachedLiveMaxEndMs = 0L
            }
            currentSnapshot = decoded
            publishSequence += 1L
            slices.reconcile(decoded, nativeError)
            return ApplySnapshotResult(accepted = true, changed = decoded, publishSequence = publishSequence, error = decoded.error)
        }
        return ApplySnapshotResult(accepted = true, error = decoded.error)
    }

    private fun setNativeErrorLocked(message: String?) {
        if (nativeError == message) return
        nativeError = message
        slices.updateNavigation(currentSnapshot, nativeError)
    }

    private fun recordTraceLocked(kind: String, name: String, errorDetail: String? = null) {
        if (verificationTrace && kind == "snapshot" && nativeError == null && currentSnapshot.error == null) return
        traceBuffer.append(buildHostTraceEntry(kind, name, currentSnapshot, nativeError, clockEpochMs(), errorDetail))
    }

    internal fun resolveNowEpochSec(requested: Long): Long =
        if (requested > 0L) requested else clockEpochSec().coerceAtLeast(0L)

    companion object {
        const val EXPECTED_ABI_VERSION = 2
    }
}
