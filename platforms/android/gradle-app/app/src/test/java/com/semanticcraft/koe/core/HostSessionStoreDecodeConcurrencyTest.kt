package com.semanticcraft.koe.core

import com.semanticcraft.koe.bridge.KoeNativeBridge
import java.util.Collections
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicReference
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class HostSessionStoreDecodeConcurrencyTest {
    private class ConcurrencyBridgeClient(
        initialSnapshotJson: String,
        private val dispatchResponseJson: String? = null,
        private val pcmReceipt: PcmIngestReceipt = PcmIngestReceipt(
            generation = 0L,
            prevGeneration = 0L,
            nextSequence = 0L,
            durationMs = 0L,
            nowEpochSec = 0L,
            level = 0.0,
            status = PcmIngestStatus.REJECTED,
            needsFullSnapshot = true,
        ),
    ) : HostBridgeClient {
        @Volatile var snapshotJson: String = initialSnapshotJson

        override fun apiVersion(): Int = HostSessionStore.EXPECTED_ABI_VERSION
        override fun sessionCreate(directory: String): Long = 2001L
        override fun sessionCreateWithCredentials(
            directory: String,
            credentialBridge: KoeNativeBridge.CredentialBridge,
            isolated: Boolean,
        ): Long = 2001L
        override fun sessionDestroy(handle: Long): Boolean = true
        override fun sessionGeneration(handle: Long): Long = 0L
        override fun sessionSnapshotJson(handle: Long, nowEpochSec: Long): String = snapshotJson
        override fun sessionDispatchJson(handle: Long, commandJson: String, nowEpochSec: Long): String? =
            dispatchResponseJson ?: snapshotJson
        override fun sessionIngestBle(handle: Long, bytes: ByteArray, nowEpochSec: Long): Long = 0L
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
        ): PcmIngestReceipt = pcmReceipt
        override fun sessionReportPlaybackProgress(
            handle: Long,
            recordId: String,
            requestId: Long,
            positionMs: Long,
            isPlaying: Boolean,
            lastProjectedNowSec: Long,
            nowEpochSec: Long,
        ): PlaybackProgressReceipt = PlaybackProgressReceipt(0L, 0L, 0L, nowEpochSec, false, false, false)
        override fun sessionDrainBleTx(handle: Long): ByteArray = ByteArray(0)
        override fun sessionDrainLocalAsr(handle: Long): ByteArray = ByteArray(0)
        override fun sessionPollTimers(handle: Long, elapsedMs: Long, nowEpochSec: Long): Long = 0L
    }

    private fun encodeSnapshot(snapshot: HostSnapshot): String =
        HostJson.json.encodeToString(HostSnapshot.serializer(), snapshot)

    private fun decodeDefault(json: String): HostSnapshot =
        HostJson.json.decodeFromString(HostSnapshot.serializer(), json)

    @Test
    fun blockingSnapshotDecodeDoesNotBlockConcurrentPcmIngest() {
        val initialSnapshot = HostSnapshot.empty.copy(
            generation = 10L,
            microphone = MicrophoneSnapshot(
                recordId = "rec-1",
                sessionId = "sess-1",
                lane = "microphone",
                inputId = "builtin-mic",
                phase = "recording",
                nextSequence = 0L,
                epoch = 1L,
                lanes = mapOf(
                    "microphone" to CaptureLaneSnapshot(
                        nextSequence = 0L,
                        sampleRate = 16_000,
                        started = true,
                    ),
                ),
            ),
            activeCapture = ActiveCaptureSnapshot(
                mode = CaptureMode.QUICK_NOTE,
                phase = "recording",
                sourceLabel = "Android 麦克风",
                durationMs = 0L,
                level = 0.0,
            ),
        )
        val bridge = ConcurrencyBridgeClient(
            initialSnapshotJson = encodeSnapshot(initialSnapshot),
            pcmReceipt = PcmIngestReceipt(
                generation = 11L,
                prevGeneration = 10L,
                nextSequence = 1L,
                durationMs = 20L,
                nowEpochSec = 1_800_000_000L,
                level = 0.42,
                status = PcmIngestStatus.ACCEPTED,
                needsFullSnapshot = false,
            ),
        )
        val blockNextDecode = AtomicBoolean(false)
        val decodeEntered = CountDownLatch(1)
        val releaseDecode = CountDownLatch(1)
        val decodeFinished = CountDownLatch(1)
        val decodeError = AtomicReference<Throwable?>(null)
        val store = HostSessionStore(
            workspacePath = "/tmp/koe-decode-pcm",
            bridge = bridge,
            snapshotDecoder = { json ->
                if (blockNextDecode.compareAndSet(true, false)) {
                    decodeEntered.countDown()
                    releaseDecode.await(5, TimeUnit.SECONDS)
                }
                decodeDefault(json)
            },
        )
        assertEquals(10L, store.currentGeneration)

        blockNextDecode.set(true)
        val decodeThread = Thread(
            {
                try {
                    store.refreshSnapshot(nowEpochSec = 1_800_000_000L)
                } catch (error: Throwable) {
                    decodeError.set(error)
                } finally {
                    decodeFinished.countDown()
                }
            },
            "koe-test-slow-decode",
        )
        var pcmThread: Thread? = null
        try {
            decodeThread.start()
            assertTrue("expected refreshSnapshot to enter snapshotDecoder", decodeEntered.await(5, TimeUnit.SECONDS))

            val pcmFinished = CountDownLatch(1)
            val pcmReceiptRef = AtomicReference<PcmIngestReceipt?>(null)
            val pcmError = AtomicReference<Throwable?>(null)
            val captureThread = Thread(
                {
                    try {
                        val receipt = store.ingestMicrophonePcm(
                            recordId = "rec-1",
                            sessionId = "sess-1",
                            lane = "microphone",
                            sequence = 0L,
                            epoch = 1L,
                            capturedStartNs = 1_000L,
                            samples = ShortArray(320),
                            nowEpochSec = 1_800_000_000L,
                        )
                        pcmReceiptRef.set(receipt)
                    } catch (error: Throwable) {
                        pcmError.set(error)
                    } finally {
                        pcmFinished.countDown()
                    }
                },
                "koe-capture-work",
            )
            pcmThread = captureThread
            captureThread.start()

            assertTrue("ingestMicrophonePcm must not block while JSON decode runs", pcmFinished.await(2, TimeUnit.SECONDS))
            assertNull(pcmError.get())
            val receipt = pcmReceiptRef.get()
            assertNotNull(receipt)
            assertEquals(PcmIngestStatus.ACCEPTED, receipt?.status)
            assertEquals(11L, receipt?.generation)
            assertEquals(11L, store.currentGeneration)
            assertEquals(20L, store.activeCapture.value?.durationMs)
            assertEquals(1L, decodeFinished.count)

            releaseDecode.countDown()
            assertTrue("expected slow decode thread to exit cleanly", decodeFinished.await(5, TimeUnit.SECONDS))
            assertNull(decodeError.get())
            assertEquals(11L, store.currentGeneration)
            assertEquals(20L, store.activeCapture.value?.durationMs)
        } finally {
            releaseDecode.countDown()
            decodeThread.join(2_000L)
            pcmThread?.join(2_000L)
            store.shutdown()
        }
    }

    @Test
    fun slowOlderDecodeIsRejectedAfterConcurrentNewerUpdate() {
        val bridge = ConcurrencyBridgeClient(
            initialSnapshotJson = encodeSnapshot(HostSnapshot.empty.copy(generation = 10L, section = "today")),
        )
        val decodeEntered = CountDownLatch(1)
        val releaseDecode = CountDownLatch(1)
        val decodeFinished = CountDownLatch(1)
        val decodeError = AtomicReference<Throwable?>(null)
        val publishedGenerations = Collections.synchronizedList(mutableListOf<Long>())
        val store = HostSessionStore(
            workspacePath = "/tmp/koe-decode-monotonic",
            bridge = bridge,
            snapshotDecoder = { json ->
                val decoded = decodeDefault(json)
                if (decoded.generation == 11L) {
                    decodeEntered.countDown()
                    releaseDecode.await(5, TimeUnit.SECONDS)
                }
                decoded
            },
        )
        assertEquals(10L, store.currentGeneration)
        store.onSnapshotChanged = { snap -> publishedGenerations.add(snap.generation) }

        bridge.snapshotJson = encodeSnapshot(HostSnapshot.empty.copy(generation = 11L, section = "records"))
        val slowThread = Thread(
            {
                try {
                    store.refreshSnapshot()
                } catch (error: Throwable) {
                    decodeError.set(error)
                } finally {
                    decodeFinished.countDown()
                }
            },
            "koe-test-stale-decode",
        )
        try {
            slowThread.start()
            assertTrue("expected generation 11 decode to pause", decodeEntered.await(5, TimeUnit.SECONDS))

            val newerJson = encodeSnapshot(HostSnapshot.empty.copy(generation = 12L, section = "ask"))
            assertTrue(store.applySnapshotJson(newerJson))
            assertEquals(12L, store.currentGeneration)
            assertEquals("ask", store.navigation.value.section)

            releaseDecode.countDown()
            assertTrue("expected slow decode thread to finish", decodeFinished.await(5, TimeUnit.SECONDS))
            assertNull(decodeError.get())
            assertEquals(12L, store.currentGeneration)
            assertEquals("ask", store.navigation.value.section)
            assertEquals(listOf(12L), publishedGenerations)
        } finally {
            releaseDecode.countDown()
            slowThread.join(2_000L)
            store.shutdown()
        }
    }

    @Test
    fun shutdownDuringInFlightDecodeDiscardsLateSnapshotWithoutMutatingSlices() {
        val bridge = ConcurrencyBridgeClient(
            initialSnapshotJson = encodeSnapshot(HostSnapshot.empty.copy(generation = 10L, section = "today")),
        )
        val decodeEntered = CountDownLatch(1)
        val releaseDecode = CountDownLatch(1)
        val decodeFinished = CountDownLatch(1)
        val decodeError = AtomicReference<Throwable?>(null)
        val isShutdown = AtomicBoolean(false)
        val publishedAfterShutdown = AtomicInteger(0)
        val store = HostSessionStore(
            workspacePath = "/tmp/koe-decode-shutdown",
            bridge = bridge,
            snapshotDecoder = { json ->
                val decoded = decodeDefault(json)
                if (decoded.generation == 15L) {
                    decodeEntered.countDown()
                    releaseDecode.await(5, TimeUnit.SECONDS)
                }
                decoded
            },
        )
        assertEquals(10L, store.currentGeneration)
        store.onSnapshotChanged = {
            if (isShutdown.get()) publishedAfterShutdown.incrementAndGet()
        }

        bridge.snapshotJson = encodeSnapshot(
            HostSnapshot.empty.copy(generation = 15L, section = "ask", notice = "late-after-shutdown"),
        )
        val decodeThread = Thread(
            {
                try {
                    store.refreshSnapshot()
                } catch (error: Throwable) {
                    decodeError.set(error)
                } finally {
                    decodeFinished.countDown()
                }
            },
            "koe-test-shutdown-decode",
        )
        try {
            decodeThread.start()
            assertTrue("expected generation 15 decode to pause", decodeEntered.await(5, TimeUnit.SECONDS))

            store.shutdown()
            isShutdown.set(true)
            assertEquals(0L, store.handle)

            releaseDecode.countDown()
            assertTrue("expected late decode thread to exit without throwing", decodeFinished.await(5, TimeUnit.SECONDS))
            assertNull(decodeError.get())
            assertEquals(10L, store.currentGeneration)
            assertEquals("today", store.navigation.value.section)
            assertNull(store.navigation.value.notice)
            assertNull(store.nativeError)
            assertEquals(0, publishedAfterShutdown.get())
        } finally {
            releaseDecode.countDown()
            decodeThread.join(2_000L)
            store.shutdown()
        }
    }

    @Test
    fun shutdownDuringInFlightDispatchDecodeDiscardsMalformedResponseWithoutMutatingError() {
        val malformed = """{"version":2,"generation":"broken"}"""
        val bridge = ConcurrencyBridgeClient(
            initialSnapshotJson = encodeSnapshot(HostSnapshot.empty.copy(generation = 10L, section = "today")),
            dispatchResponseJson = malformed,
        )
        val decodeEntered = CountDownLatch(1)
        val releaseDecode = CountDownLatch(1)
        val dispatchFinished = CountDownLatch(1)
        val dispatchReturn = AtomicReference<String?>(null)
        val dispatchError = AtomicReference<Throwable?>(null)
        val store = HostSessionStore(
            workspacePath = "/tmp/koe-dispatch-shutdown",
            bridge = bridge,
            snapshotDecoder = { json ->
                if (json == malformed) {
                    decodeEntered.countDown()
                    releaseDecode.await(5, TimeUnit.SECONDS)
                }
                decodeDefault(json)
            },
        )
        assertEquals(10L, store.currentGeneration)

        val dispatchThread = Thread(
            {
                try {
                    dispatchReturn.set(store.sendReturningError(HostCommand.Navigate("ask")))
                } catch (error: Throwable) {
                    dispatchError.set(error)
                } finally {
                    dispatchFinished.countDown()
                }
            },
            "koe-test-dispatch-decode",
        )
        try {
            dispatchThread.start()
            assertTrue("expected dispatch decode to pause", decodeEntered.await(5, TimeUnit.SECONDS))

            store.shutdown()
            assertEquals(0L, store.handle)

            releaseDecode.countDown()
            assertTrue("expected dispatch thread to exit cleanly", dispatchFinished.await(5, TimeUnit.SECONDS))
            assertNull(dispatchError.get())
            assertNull(dispatchReturn.get())
            assertNull(store.nativeError)
            assertNull(store.navigation.value.effectiveError)
            assertEquals(10L, store.currentGeneration)
            assertEquals("today", store.navigation.value.section)
        } finally {
            releaseDecode.countDown()
            dispatchThread.join(2_000L)
            store.shutdown()
        }
    }
}
