package com.semanticcraft.koe.platform

import com.semanticcraft.koe.core.KoeLogger
import java.util.concurrent.atomic.AtomicBoolean
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.withTimeoutOrNull
import kotlinx.coroutines.yield

data class WakeupScheduleState(
    val foregroundActive: Boolean,
    val keepAwake: Boolean,
    val streamingActive: Boolean,
    val rustDelayMs: Long,
) {
    val canRunTick: Boolean
        get() = streamingActive || foregroundActive || keepAwake
}

class AndroidWakeupScheduler(
    activeIntervalMs: Long = DEFAULT_ACTIVE_INTERVAL_MS,
    dispatcher: CoroutineDispatcher = Dispatchers.IO,
    private val stateProvider: () -> WakeupScheduleState,
    private val onTick: () -> Unit,
    private val onEnteringIdle: () -> Unit = {},
    canRunTickProvider: (() -> Boolean)? = null,
) : AutoCloseable {
    private val canRunTickProvider = canRunTickProvider ?: { readStateSafe().canRunTick }
    private val safeActiveIntervalMs = activeIntervalMs.coerceAtLeast(1L)
    private val lifecycleLock = Any()
    private val scope = CoroutineScope(SupervisorJob() + dispatcher)
    private val wakeChannel = Channel<Unit>(Channel.CONFLATED)
    private val closed = AtomicBoolean(false)
    private var loopJob: Job? = null

    fun start() {
        synchronized(lifecycleLock) {
            if (closed.get() || loopJob != null) return
            loopJob = scope.launch { runLoop() }
        }
    }

    fun signalWakeup() {
        if (closed.get()) return
        wakeChannel.trySend(Unit)
    }

    override fun close() {
        val jobToCancel: Job?
        synchronized(lifecycleLock) {
            if (!closed.compareAndSet(false, true)) return
            jobToCancel = loopJob
            loopJob = null
        }
        jobToCancel?.cancel()
        wakeChannel.close()
        scope.cancel()
    }

    private suspend fun runLoop() {
        while (scope.isActive && !closed.get()) {
            val state = readStateSafe()
            val delayMs = computeNextDelayMs(state, safeActiveIntervalMs)
            when {
                delayMs == WAIT_INDEFINITELY -> {
                    onEnteringIdle()
                    val received = wakeChannel.receiveCatching()
                    if (received.isClosed) return
                }
                delayMs == 0L -> {
                    wakeChannel.tryReceive()
                    yield()
                }
                else -> {
                    if (delayMs >= LONG_IDLE_DELAY_THRESHOLD_MS) {
                        onEnteringIdle()
                    }
                    val waitMs = delayMs.coerceAtMost(MAX_TIMEOUT_MS)
                    withTimeoutOrNull(waitMs) {
                        wakeChannel.receiveCatching()
                    }
                }
            }
            if (!scope.isActive || closed.get()) return
            if (!readCanRunTickSafe()) continue
            runTickSafe()
        }
    }

    private fun readStateSafe(): WakeupScheduleState =
        try {
            stateProvider()
        } catch (cancelled: CancellationException) {
            throw cancelled
        } catch (error: Throwable) {
            KoeLogger.e("KoeHost", "wakeup_state", "schedule state query failed", error.javaClass.simpleName, error)
            WakeupScheduleState(
                foregroundActive = false,
                keepAwake = false,
                streamingActive = false,
                rustDelayMs = WAIT_INDEFINITELY,
            )
        }

    private fun readCanRunTickSafe(): Boolean =
        try {
            canRunTickProvider()
        } catch (cancelled: CancellationException) {
            throw cancelled
        } catch (error: Throwable) {
            KoeLogger.e("KoeHost", "wakeup_state", "tick eligibility query failed", error.javaClass.simpleName, error)
            false
        }

    private fun runTickSafe() {
        try {
            onTick()
        } catch (cancelled: CancellationException) {
            throw cancelled
        } catch (error: Throwable) {
            KoeLogger.e("KoeHost", "tick", "wakeup tick failed", error.javaClass.simpleName, error)
        }
    }

    companion object {
        const val DEFAULT_ACTIVE_INTERVAL_MS = 250L
        const val WAIT_INDEFINITELY = -1L
        internal const val LONG_IDLE_DELAY_THRESHOLD_MS = 60_000L
        private const val MAX_TIMEOUT_MS = 86_400_000L

        internal fun computeNextDelayMs(
            state: WakeupScheduleState,
            activeIntervalMs: Long = DEFAULT_ACTIVE_INTERVAL_MS,
        ): Long {
            val cappedActive = activeIntervalMs.coerceAtLeast(1L)
            return when {
                state.streamingActive -> {
                    if (state.rustDelayMs >= 0L) minOf(state.rustDelayMs, cappedActive) else cappedActive
                }
                !state.foregroundActive && !state.keepAwake -> WAIT_INDEFINITELY
                state.rustDelayMs >= 0L -> state.rustDelayMs
                else -> WAIT_INDEFINITELY
            }
        }
    }
}
