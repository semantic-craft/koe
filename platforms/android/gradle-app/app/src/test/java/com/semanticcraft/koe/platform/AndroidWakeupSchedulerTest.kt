package com.semanticcraft.koe.platform

import com.semanticcraft.koe.bridge.KoeNativeBridge
import com.semanticcraft.koe.core.HostBridgeClient
import com.semanticcraft.koe.core.HostJson
import com.semanticcraft.koe.core.HostSessionStore
import com.semanticcraft.koe.core.HostSnapshot
import com.semanticcraft.koe.core.PcmIngestReceipt
import com.semanticcraft.koe.core.PcmIngestStatus
import com.semanticcraft.koe.core.PlaybackProgressReceipt
import java.util.concurrent.CountDownLatch
import java.util.concurrent.Executor
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicLong
import java.util.concurrent.atomic.AtomicReference
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class AndroidWakeupSchedulerTest {
    private class WakeupRecordingBridgeClient(
        var snapshot: HostSnapshot = HostSnapshot.empty.copy(generation = 1L),
    ) : HostBridgeClient {
        val nextDelayMs = AtomicLong(AndroidWakeupScheduler.WAIT_INDEFINITELY)
        val pollCount = AtomicInteger(0)
        val delayQueries = AtomicInteger(0)
        val setWakeupCallCount = AtomicInteger(0)
        val wakeupCallback = AtomicReference<(() -> Unit)?>(null)
        val onPollHook = AtomicReference<((Long) -> Unit)?>(null)

        fun fireRustWakeup() {
            wakeupCallback.get()?.invoke()
        }

        override fun apiVersion(): Int = 2
        override fun sessionCreate(directory: String): Long = 701L
        override fun sessionCreateWithCredentials(
            directory: String,
            credentialBridge: KoeNativeBridge.CredentialBridge,
            isolated: Boolean,
        ): Long = 701L
        override fun sessionDestroy(handle: Long): Boolean = true
        override fun sessionGeneration(handle: Long): Long = snapshot.generation
        override fun sessionSnapshotJson(handle: Long, nowEpochSec: Long): String =
            HostJson.json.encodeToString(HostSnapshot.serializer(), snapshot)
        override fun sessionDispatchJson(handle: Long, commandJson: String, nowEpochSec: Long): String =
            sessionSnapshotJson(handle, nowEpochSec)
        override fun sessionIngestBle(handle: Long, bytes: ByteArray, nowEpochSec: Long): Long = snapshot.generation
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
        ): PcmIngestReceipt = PcmIngestReceipt(snapshot.generation, sequence + 1L, PcmIngestStatus.ACCEPTED)
        override fun sessionReportPlaybackProgress(
            handle: Long,
            recordId: String,
            requestId: Long,
            positionMs: Long,
            isPlaying: Boolean,
            lastProjectedNowSec: Long,
            nowEpochSec: Long,
        ): PlaybackProgressReceipt = PlaybackProgressReceipt(
            generation = snapshot.generation,
            prevGeneration = snapshot.generation,
            positionMs = positionMs,
            nowEpochSec = nowEpochSec,
            isPlaying = isPlaying,
            applied = true,
            needsFullSnapshot = false,
        )
        override fun sessionDrainBleTx(handle: Long): ByteArray = ByteArray(0)
        override fun sessionDrainLocalAsr(handle: Long): ByteArray = ByteArray(0)
        override fun sessionPollTimers(handle: Long, elapsedMs: Long, nowEpochSec: Long): Long {
            pollCount.incrementAndGet()
            onPollHook.get()?.invoke(elapsedMs)
            return snapshot.generation
        }
        override fun sessionSetWakeupCallback(handle: Long, onWakeup: (() -> Unit)?): Boolean {
            setWakeupCallCount.incrementAndGet()
            wakeupCallback.set(onWakeup)
            return true
        }
        override fun sessionNextTimerDelayMs(handle: Long, nowEpochSec: Long): Long {
            delayQueries.incrementAndGet()
            return nextDelayMs.get()
        }
    }

    @Test
    fun wakeupQueriesRustOnlyWhenSchedulingNextWaitAndSkipsInactiveTicks() {
        val bridge = WakeupRecordingBridgeClient()
        val store = HostSessionStore("/tmp/koe-wakeup-queries", bridge)
        val coordinator = AndroidHostCoordinator(
            clockElapsedMs = { 100L },
            callbackExecutor = Executor(Runnable::run),
            wakeupDispatcher = Dispatchers.Unconfined,
        )
        try {
            coordinator.bind(store)
            coordinator.setForegroundActive(true)
            val beforePoll = bridge.pollCount.get()
            val beforeDelay = bridge.delayQueries.get()
            bridge.fireRustWakeup()
            assertEquals(beforePoll + 1, bridge.pollCount.get())
            assertEquals(beforeDelay + 1, bridge.delayQueries.get())
            coordinator.setForegroundActive(false)
            bridge.fireRustWakeup()
            assertEquals(beforePoll + 1, bridge.pollCount.get())
            assertEquals(beforeDelay + 1, bridge.delayQueries.get())
        } finally {
            coordinator.shutdown()
            store.shutdown()
        }
    }

    @Test
    fun tickEligibilityFailureSkipsOneWakeupButCancellationEndsTheLoop() {
        var checks = 0
        var ticks = 0
        val scheduler = AndroidWakeupScheduler(
            dispatcher = Dispatchers.Unconfined,
            stateProvider = { WakeupScheduleState(true, false, false, -1L) },
            canRunTickProvider = {
                when (++checks) {
                    1 -> error("cannot read eligibility")
                    3 -> throw CancellationException()
                    else -> true
                }
            },
            onTick = { ticks++ },
        )
        scheduler.use {
            it.start()
            it.signalWakeup()
            assertEquals(0, ticks)
            it.signalWakeup()
            assertEquals(1, ticks)
            it.signalWakeup()
            it.signalWakeup()
            assertEquals(3, checks)
            assertEquals(1, ticks)
        }
    }

    @Test
    fun computeNextDelayMsMatchesStreamingForegroundKeepAwakeAndRustDelayRules() {
        assertEquals(
            AndroidWakeupScheduler.WAIT_INDEFINITELY,
            AndroidWakeupScheduler.computeNextDelayMs(
                WakeupScheduleState(foregroundActive = true, keepAwake = false, streamingActive = false, rustDelayMs = -1L),
            ),
        )
        assertEquals(
            AndroidWakeupScheduler.WAIT_INDEFINITELY,
            AndroidWakeupScheduler.computeNextDelayMs(
                WakeupScheduleState(foregroundActive = false, keepAwake = false, streamingActive = false, rustDelayMs = 50L),
            ),
        )
        assertEquals(
            8_000L,
            AndroidWakeupScheduler.computeNextDelayMs(
                WakeupScheduleState(foregroundActive = true, keepAwake = false, streamingActive = false, rustDelayMs = 8_000L),
            ),
        )
        assertEquals(
            0L,
            AndroidWakeupScheduler.computeNextDelayMs(
                WakeupScheduleState(foregroundActive = true, keepAwake = false, streamingActive = false, rustDelayMs = 0L),
            ),
        )
        assertEquals(
            5_000L,
            AndroidWakeupScheduler.computeNextDelayMs(
                WakeupScheduleState(foregroundActive = false, keepAwake = true, streamingActive = false, rustDelayMs = 5_000L),
            ),
        )
        assertEquals(
            AndroidWakeupScheduler.WAIT_INDEFINITELY,
            AndroidWakeupScheduler.computeNextDelayMs(
                WakeupScheduleState(foregroundActive = false, keepAwake = true, streamingActive = false, rustDelayMs = -1L),
            ),
        )
        assertEquals(
            250L,
            AndroidWakeupScheduler.computeNextDelayMs(
                WakeupScheduleState(foregroundActive = true, keepAwake = false, streamingActive = true, rustDelayMs = -1L),
            ),
        )
        assertEquals(
            250L,
            AndroidWakeupScheduler.computeNextDelayMs(
                WakeupScheduleState(foregroundActive = false, keepAwake = false, streamingActive = true, rustDelayMs = 5_000L),
            ),
        )
        assertEquals(
            80L,
            AndroidWakeupScheduler.computeNextDelayMs(
                WakeupScheduleState(foregroundActive = true, keepAwake = false, streamingActive = true, rustDelayMs = 80L),
            ),
        )
    }

    @Test
    fun idleForegroundAndBackgroundSuspendWithZeroWakeups() {
        val state = AtomicReference(
            WakeupScheduleState(foregroundActive = true, keepAwake = false, streamingActive = false, rustDelayMs = -1L),
        )
        val ticks = AtomicInteger(0)
        val enteredIdle = CountDownLatch(1)
        val scheduler = AndroidWakeupScheduler(
            activeIntervalMs = 20L,
            stateProvider = state::get,
            onTick = { ticks.incrementAndGet() },
            onEnteringIdle = { enteredIdle.countDown() },
        )
        try {
            scheduler.start()
            assertTrue("expected scheduler to enter idle state", enteredIdle.await(2, TimeUnit.SECONDS))
            Thread.sleep(90L)
            assertEquals("foreground idle must produce 0 wakeups", 0, ticks.get())

            state.set(
                WakeupScheduleState(
                    foregroundActive = false,
                    keepAwake = false,
                    streamingActive = false,
                    rustDelayMs = 15L,
                ),
            )
            scheduler.signalWakeup()
            Thread.sleep(90L)
            assertEquals("background non-keepAwake must produce 0 wakeups", 0, ticks.get())
        } finally {
            scheduler.close()
        }
    }

    @Test
    fun coalescesBurstWakeupsIntoSingleFollowUpTick() {
        val state = WakeupScheduleState(
            foregroundActive = true,
            keepAwake = false,
            streamingActive = false,
            rustDelayMs = -1L,
        )
        val ticks = AtomicInteger(0)
        val enteredFirst = CountDownLatch(1)
        val releaseFirst = CountDownLatch(1)
        val twoTicks = CountDownLatch(2)
        val enteredIdle = CountDownLatch(1)
        val scheduler = AndroidWakeupScheduler(
            activeIntervalMs = 25L,
            stateProvider = { state },
            onTick = {
                val n = ticks.incrementAndGet()
                if (n == 1) {
                    enteredFirst.countDown()
                    releaseFirst.await(2, TimeUnit.SECONDS)
                }
                twoTicks.countDown()
            },
            onEnteringIdle = { enteredIdle.countDown() },
        )
        try {
            scheduler.start()
            assertTrue(enteredIdle.await(2, TimeUnit.SECONDS))

            scheduler.signalWakeup()
            assertTrue("expected first wakeup tick", enteredFirst.await(2, TimeUnit.SECONDS))
            repeat(50) { scheduler.signalWakeup() }
            releaseFirst.countDown()

            assertTrue("expected coalesced follow-up tick", twoTicks.await(2, TimeUnit.SECONDS))
            Thread.sleep(80L)
            assertEquals("burst of 50 wakeups during tick must coalesce to 1 follow-up tick", 2, ticks.get())
        } finally {
            releaseFirst.countDown()
            scheduler.close()
        }
    }

    @Test
    fun wakesAtRustDeadlineAndReturnsToIdleSuspend() {
        val state = AtomicReference(
            WakeupScheduleState(foregroundActive = true, keepAwake = false, streamingActive = false, rustDelayMs = 35L),
        )
        val ticks = AtomicInteger(0)
        val firstTick = CountDownLatch(1)
        val scheduler = AndroidWakeupScheduler(
            activeIntervalMs = 250L,
            stateProvider = state::get,
            onTick = {
                ticks.incrementAndGet()
                state.set(
                    WakeupScheduleState(
                        foregroundActive = true,
                        keepAwake = false,
                        streamingActive = false,
                        rustDelayMs = -1L,
                    ),
                )
                firstTick.countDown()
            },
        )
        try {
            scheduler.start()
            assertTrue("expected timer deadline wakeup", firstTick.await(2, TimeUnit.SECONDS))
            Thread.sleep(90L)
            assertEquals("scheduler must return to idle suspend after deadline completes", 1, ticks.get())
        } finally {
            scheduler.close()
        }
    }

    @Test
    fun activeStreamingCapsDelayToActiveIntervalAndStopsWhenCleared() {
        val state = AtomicReference(
            WakeupScheduleState(
                foregroundActive = true,
                keepAwake = false,
                streamingActive = true,
                rustDelayMs = 10_000L,
            ),
        )
        val ticks = AtomicInteger(0)
        val threeTicks = CountDownLatch(3)
        val scheduler = AndroidWakeupScheduler(
            activeIntervalMs = 25L,
            stateProvider = state::get,
            onTick = {
                ticks.incrementAndGet()
                threeTicks.countDown()
            },
        )
        try {
            scheduler.start()
            assertTrue("expected >= 3 streaming ticks under 25ms cap", threeTicks.await(2, TimeUnit.SECONDS))
            state.set(
                WakeupScheduleState(
                    foregroundActive = true,
                    keepAwake = false,
                    streamingActive = false,
                    rustDelayMs = -1L,
                ),
            )
            scheduler.signalWakeup()
            Thread.sleep(70L)
            val countAfterIdle = ticks.get()
            Thread.sleep(80L)
            assertEquals("streaming ticks must stop once idle", countAfterIdle, ticks.get())
        } finally {
            scheduler.close()
        }
    }

    @Test
    fun coordinatorDefaultWakeupSchedulerRegistersWakeupCallbackAndWakesOnRustSignal() {
        val bridge = WakeupRecordingBridgeClient()
        val store = HostSessionStore(workspacePath = "/tmp/koe-wakeup-coord", bridge = bridge)
        var nowMs = 1_000L
        val coordinator = AndroidHostCoordinator(
            tickIntervalMs = 30L,
            clockElapsedMs = { nowMs },
            callbackExecutor = Executor { it.run() },
        )
        try {
            coordinator.bind(store)
            assertEquals(1, bridge.setWakeupCallCount.get())
            assertNotNull("bind must register Rust wakeup callback", bridge.wakeupCallback.get())

            val fgTick = CountDownLatch(1)
            bridge.onPollHook.set { fgTick.countDown() }
            coordinator.setForegroundActive(true)
            assertTrue("foreground transition must run initial poll", fgTick.await(2, TimeUnit.SECONDS))
            Thread.sleep(80L)
            val pollsAfterFg = bridge.pollCount.get()
            Thread.sleep(80L)
            assertEquals("foreground idle coordinator must not poll periodically", pollsAfterFg, bridge.pollCount.get())

            val wakeupTick = CountDownLatch(1)
            bridge.onPollHook.set { wakeupTick.countDown() }
            nowMs += 500L
            bridge.fireRustWakeup()
            assertTrue("Rust wakeup signal must trigger pollTimers", wakeupTick.await(2, TimeUnit.SECONDS))

            coordinator.shutdown()
            assertEquals(2, bridge.setWakeupCallCount.get())
            assertNull("shutdown must clear Rust wakeup callback", bridge.wakeupCallback.get())
        } finally {
            coordinator.shutdown()
            store.shutdown()
        }
    }

    @Test
    fun onEnteringIdleFiresForIndefiniteAndLongWallClockDelaysButNotShortDelays() {
        val state = AtomicReference(
            WakeupScheduleState(
                foregroundActive = true,
                keepAwake = false,
                streamingActive = false,
                rustDelayMs = 60_000L,
            ),
        )
        val idleCount = AtomicInteger(0)
        val longIdleLatch = CountDownLatch(1)
        val shortTransitionTick = CountDownLatch(1)
        val indefiniteIdleLatch = CountDownLatch(1)
        val scheduler = AndroidWakeupScheduler(
            activeIntervalMs = 250L,
            stateProvider = state::get,
            onTick = { shortTransitionTick.countDown() },
            onEnteringIdle = {
                val n = idleCount.incrementAndGet()
                if (n == 1) longIdleLatch.countDown()
                if (n == 2) indefiniteIdleLatch.countDown()
            },
        )
        try {
            scheduler.start()
            assertTrue(
                "expected onEnteringIdle before >= 60_000ms wall-clock wait",
                longIdleLatch.await(2, TimeUnit.SECONDS),
            )

            state.set(
                WakeupScheduleState(
                    foregroundActive = true,
                    keepAwake = false,
                    streamingActive = false,
                    rustDelayMs = 5_000L,
                ),
            )
            scheduler.signalWakeup()
            assertTrue(
                "expected wakeup tick before short wait",
                shortTransitionTick.await(2, TimeUnit.SECONDS),
            )
            Thread.sleep(40L)
            assertEquals("short < 60_000ms delay must not trigger onEnteringIdle", 1, idleCount.get())

            state.set(
                WakeupScheduleState(
                    foregroundActive = true,
                    keepAwake = false,
                    streamingActive = false,
                    rustDelayMs = AndroidWakeupScheduler.WAIT_INDEFINITELY,
                ),
            )
            scheduler.signalWakeup()
            assertTrue(
                "expected onEnteringIdle for WAIT_INDEFINITELY",
                indefiniteIdleLatch.await(2, TimeUnit.SECONDS),
            )
            assertEquals(2, idleCount.get())
        } finally {
            scheduler.close()
        }
    }

    @Test
    fun coordinatorBindResetsTickClockOnRebind() {
        val bridge1 = WakeupRecordingBridgeClient()
        val bridge2 = WakeupRecordingBridgeClient()
        val store1 = HostSessionStore(workspacePath = "/tmp/koe-wakeup-rebind-1", bridge = bridge1)
        val store2 = HostSessionStore(workspacePath = "/tmp/koe-wakeup-rebind-2", bridge = bridge2)
        val observedElapsed = mutableListOf<Long>()
        bridge2.onPollHook.set { observedElapsed.add(it) }
        var nowMs = 1_000L
        val coordinator = AndroidHostCoordinator(
            tickIntervalMs = 250L,
            scheduler = TickScheduler { _, _ -> AutoCloseable {} },
            clockElapsedMs = { nowMs },
            callbackExecutor = Executor { it.run() },
        )
        try {
            coordinator.bind(store1)
            coordinator.tickOnce()
            nowMs += 60_000L
            coordinator.bind(store2)
            coordinator.tickOnce()
            assertEquals(listOf(0L), observedElapsed)
        } finally {
            coordinator.shutdown()
            store1.shutdown()
            store2.shutdown()
        }
    }
}
