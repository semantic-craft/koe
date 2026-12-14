package com.semanticcraft.koe.platform.ble

import android.bluetooth.BluetoothAdapter
import android.bluetooth.BluetoothManager
import android.bluetooth.le.BluetoothLeScanner
import android.bluetooth.le.ScanCallback
import android.bluetooth.le.ScanFilter
import android.bluetooth.le.ScanSettings
import android.content.Context
import android.os.ParcelUuid
import android.os.PowerManager
import androidx.test.core.app.ApplicationProvider
import com.semanticcraft.koe.bridge.KoeNativeBridge
import com.semanticcraft.koe.core.HostBridgeClient
import com.semanticcraft.koe.core.HostCommand
import com.semanticcraft.koe.core.HostJson
import com.semanticcraft.koe.core.HostSessionStore
import com.semanticcraft.koe.core.HostSnapshot
import com.semanticcraft.koe.core.PcmIngestReceipt
import com.semanticcraft.koe.core.PcmIngestStatus
import com.semanticcraft.koe.core.PlaybackProgressReceipt
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.boolean
import kotlinx.serialization.json.jsonPrimitive
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.Shadows
import org.robolectric.annotation.Config
import org.robolectric.annotation.Implementation
import org.robolectric.annotation.Implements
import org.robolectric.shadows.ShadowBluetoothLeScanner

@Implements(BluetoothLeScanner::class)
class CapturingBluetoothLeScannerShadow : ShadowBluetoothLeScanner() {
    data class CapturedScan(
        val filters: List<ScanFilter>?,
        val settings: ScanSettings?,
        val callback: ScanCallback?,
    )

    @Implementation
    override fun startScan(
        filters: MutableList<ScanFilter>?,
        settings: ScanSettings?,
        callback: ScanCallback?,
    ) {
        startedScans.add(CapturedScan(filters?.toList(), settings, callback))
        super.startScan(filters, settings, callback)
    }

    @Implementation
    override fun stopScan(callback: ScanCallback?) {
        stoppedCallbacks.add(callback)
        super.stopScan(callback)
    }

    companion object {
        val startedScans = mutableListOf<CapturedScan>()
        val stoppedCallbacks = mutableListOf<ScanCallback?>()

        fun reset() {
            startedScans.clear()
            stoppedCallbacks.clear()
        }
    }
}

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35], shadows = [CapturingBluetoothLeScannerShadow::class])
class AndroidBleScanFilterAndReconnectTest {
    private val expectedServiceUuid = ParcelUuid.fromString("020CF5DA-0000-1000-8000-00805F9B34FB")
    private val expectedShortServiceUuid = ParcelUuid.fromString("0000F5DA-0000-1000-8000-00805F9B34FB")

    private class VirtualScheduler(var nowMs: Long = 1_000L) {
        data class Entry(
            val fireAtMs: Long,
            val delayMs: Long,
            val action: () -> Unit,
            var cancelled: Boolean = false,
        )

        val entries = mutableListOf<Entry>()

        fun schedule(delayMs: Long, action: () -> Unit): AutoCloseable {
            val entry = Entry(nowMs + delayMs, delayMs, action)
            entries.add(entry)
            return AutoCloseable { entry.cancelled = true }
        }

        fun activeEntries(): List<Entry> = entries.filter { !it.cancelled }.sortedBy { it.fireAtMs }

        fun advanceTo(targetMs: Long) {
            while (true) {
                val next = entries
                    .filter { !it.cancelled && it.fireAtMs <= targetMs }
                    .minByOrNull { it.fireAtMs } ?: break
                entries.remove(next)
                nowMs = maxOf(nowMs, next.fireAtMs)
                next.action()
            }
            nowMs = maxOf(nowMs, targetMs)
        }
    }

    private class RecordingScanModeTransport : AndroidBleTransport {
        var activeListener: BleTransportListener? = null
        val scans = mutableListOf<Pair<String?, BleScanMode>>()
        var stopScanCount = 0
        val connects = mutableListOf<Pair<String, String>>()
        var disconnectCount = 0

        override fun setListener(listener: BleTransportListener?) {
            activeListener = listener
        }

        override fun adapterState(): BleAdapterState = BleAdapterState.SUPPORTED_READY

        override fun startScan(savedAddress: String?) {
            scans.add(savedAddress to BleScanMode.FOREGROUND)
        }

        override fun startScan(savedAddress: String?, scanMode: BleScanMode) {
            scans.add(savedAddress to scanMode)
        }

        override fun stopScan() {
            stopScanCount += 1
        }

        override fun connect(address: String, displayName: String) {
            connects.add(address to displayName)
        }

        override fun writeCharacteristic(data: ByteArray): Boolean = true

        override fun disconnect() {
            disconnectCount += 1
        }
    }

    private class MemoryAddressStore(var saved: String? = null) : BleAddressStore {
        override fun read(): String? = saved
        override fun write(address: String) { saved = address }
        override fun clear() { saved = null }
    }

    private class ReconnectBridgeClient : HostBridgeClient {
        var snapshot: HostSnapshot = HostSnapshot.empty.copy(generation = 1L)
        val events = mutableListOf<JsonObject>()

        override fun apiVersion(): Int = 2
        override fun sessionCreate(directory: String): Long = 901L
        override fun sessionCreateWithCredentials(
            directory: String,
            credentialBridge: KoeNativeBridge.CredentialBridge,
            isolated: Boolean,
        ): Long = 901L

        override fun sessionDestroy(handle: Long): Boolean = true
        override fun sessionGeneration(handle: Long): Long = snapshot.generation
        override fun sessionSnapshotJson(handle: Long, nowEpochSec: Long): String =
            HostJson.json.encodeToString(HostSnapshot.serializer(), snapshot)

        override fun sessionDispatchJson(handle: Long, commandJson: String, nowEpochSec: Long): String {
            val obj = HostJson.json.parseToJsonElement(commandJson) as JsonObject
            events.add(obj)
            when (obj["type"]?.jsonPrimitive?.content) {
                "device_event" -> {
                    val event = obj["event"]?.jsonPrimitive?.content
                    val updated = when (event) {
                        "scanning" -> snapshot.device.copy(phase = "scanning", connected = false)
                        "connecting" -> snapshot.device.copy(phase = "connecting", connected = false)
                        "ready" -> snapshot.device.copy(phase = "connected", connected = true)
                        "disconnected" -> snapshot.device.copy(phase = "disconnected", connected = false)
                        else -> snapshot.device
                    }
                    snapshot = snapshot.copy(generation = snapshot.generation + 1L, device = updated)
                }
                "device_disconnect" -> {
                    snapshot = snapshot.copy(
                        generation = snapshot.generation + 1L,
                        device = snapshot.device.copy(phase = "disconnected", connected = false),
                    )
                }
                "set_ble_auto_connect" -> {
                    val enabled = obj["enabled"]?.jsonPrimitive?.boolean ?: true
                    snapshot = snapshot.copy(
                        generation = snapshot.generation + 1L,
                        device = snapshot.device.copy(autoConnect = enabled),
                    )
                }
            }
            return sessionSnapshotJson(handle, nowEpochSec)
        }

        override fun sessionIngestBle(handle: Long, bytes: ByteArray, nowEpochSec: Long): Long = snapshot.generation
        override fun sessionIngestPcm(
            handle: Long, recordId: String, sessionId: String, lane: String,
            sequence: Long, epoch: Long, capturedStartNs: Long?,
            samples: ShortArray, sampleCount: Int, lastProjectedNowSec: Long, nowEpochSec: Long,
        ): PcmIngestReceipt = PcmIngestReceipt(snapshot.generation, 0L, PcmIngestStatus.REJECTED)

        override fun sessionReportPlaybackProgress(
            handle: Long, recordId: String, requestId: Long, positionMs: Long,
            isPlaying: Boolean, lastProjectedNowSec: Long, nowEpochSec: Long,
        ): PlaybackProgressReceipt = PlaybackProgressReceipt(
            snapshot.generation, snapshot.generation, positionMs, nowEpochSec, isPlaying, true, false,
        )

        override fun sessionDrainBleTx(handle: Long): ByteArray = ByteArray(0)
        override fun sessionDrainLocalAsr(handle: Long): ByteArray = ByteArray(0)
        override fun sessionPollTimers(handle: Long, elapsedMs: Long, nowEpochSec: Long): Long = snapshot.generation
    }

    @Before
    fun setUp() {
        CapturingBluetoothLeScannerShadow.reset()
    }

    @After
    fun tearDown() {
        CapturingBluetoothLeScannerShadow.reset()
    }

    @Test
    fun foregroundUnpairedDiscoveryStaysUnfilteredWhilePairedScanAttachesDualUuidHardwareFilters() {
        val context = ApplicationProvider.getApplicationContext<Context>()
        val manager = context.getSystemService(BluetoothManager::class.java)
        Shadows.shadowOf(manager.adapter).setState(BluetoothAdapter.STATE_ON)
        Shadows.shadowOf(context.getSystemService(PowerManager::class.java)).turnScreenOn(true)

        val transport = SystemAndroidBleTransport(context, hasPermissions = { true })
        transport.startScan(null)

        assertEquals(1, CapturingBluetoothLeScannerShadow.startedScans.size)
        val unpairedForeground = CapturingBluetoothLeScannerShadow.startedScans.last()
        assertEquals(null, unpairedForeground.filters)
        assertEquals(ScanSettings.SCAN_MODE_LOW_LATENCY, unpairedForeground.settings?.scanMode)

        transport.startScan("aa:bb:cc:dd:ee:ff", BleScanMode.FOREGROUND)
        assertEquals(2, CapturingBluetoothLeScannerShadow.startedScans.size)
        val pairedCall = CapturingBluetoothLeScannerShadow.startedScans.last()
        val savedFilters = pairedCall.filters.orEmpty()
        assertTrue(savedFilters.any { it.serviceUuid == expectedServiceUuid })
        assertTrue(savedFilters.any { it.serviceUuid == expectedShortServiceUuid })
        assertTrue(savedFilters.any { it.deviceAddress == "AA:BB:CC:DD:EE:FF" })
        assertEquals(ScanSettings.SCAN_MODE_LOW_LATENCY, pairedCall.settings?.scanMode)

        transport.startScan("not-a-mac", BleScanMode.FOREGROUND)
        val invalidAddressFilters = CapturingBluetoothLeScannerShadow.startedScans.last().filters.orEmpty()
        assertEquals(2, invalidAddressFilters.size)
        assertTrue(invalidAddressFilters.any { it.serviceUuid == expectedServiceUuid })
        assertTrue(invalidAddressFilters.any { it.serviceUuid == expectedShortServiceUuid })
    }

    @Test
    fun screenOffAndBackgroundReconnectScansUseCompliantBalancedModeWithDualUuidHardwareFilters() {
        val context = ApplicationProvider.getApplicationContext<Context>()
        val manager = context.getSystemService(BluetoothManager::class.java)
        Shadows.shadowOf(manager.adapter).setState(BluetoothAdapter.STATE_ON)
        Shadows.shadowOf(context.getSystemService(PowerManager::class.java)).turnScreenOn(false)

        val transport = SystemAndroidBleTransport(context, hasPermissions = { true })
        transport.startScan(null)

        assertEquals(1, CapturingBluetoothLeScannerShadow.startedScans.size)
        val screenOffUnpaired = CapturingBluetoothLeScannerShadow.startedScans.last()
        assertFalse(screenOffUnpaired.filters.orEmpty().isEmpty())
        assertTrue(screenOffUnpaired.filters.orEmpty().any { it.serviceUuid == expectedServiceUuid })
        assertTrue(screenOffUnpaired.filters.orEmpty().any { it.serviceUuid == expectedShortServiceUuid })
        assertEquals(ScanSettings.SCAN_MODE_BALANCED, screenOffUnpaired.settings?.scanMode)

        transport.startScan("AA:BB:CC:DD:EE:FF")
        val screenOffPaired = CapturingBluetoothLeScannerShadow.startedScans.last()
        assertTrue(screenOffPaired.filters.orEmpty().any { it.serviceUuid == expectedServiceUuid })
        assertTrue(screenOffPaired.filters.orEmpty().any { it.serviceUuid == expectedShortServiceUuid })
        assertTrue(screenOffPaired.filters.orEmpty().any { it.deviceAddress == "AA:BB:CC:DD:EE:FF" })
        assertEquals(ScanSettings.SCAN_MODE_BALANCED, screenOffPaired.settings?.scanMode)

        Shadows.shadowOf(context.getSystemService(PowerManager::class.java)).turnScreenOn(true)
        transport.startScan(null, BleScanMode.BACKGROUND_RECONNECT)
        val backgroundReconnectUnpaired = CapturingBluetoothLeScannerShadow.startedScans.last()
        assertTrue(backgroundReconnectUnpaired.filters.orEmpty().any { it.serviceUuid == expectedServiceUuid })
        assertTrue(backgroundReconnectUnpaired.filters.orEmpty().any { it.serviceUuid == expectedShortServiceUuid })
        assertEquals(ScanSettings.SCAN_MODE_BALANCED, backgroundReconnectUnpaired.settings?.scanMode)

        transport.startScan("AA:BB:CC:DD:EE:FF", BleScanMode.BACKGROUND_RECONNECT)
        val backgroundReconnectPaired = CapturingBluetoothLeScannerShadow.startedScans.last()
        assertTrue(backgroundReconnectPaired.filters.orEmpty().any { it.serviceUuid == expectedServiceUuid })
        assertTrue(backgroundReconnectPaired.filters.orEmpty().any { it.serviceUuid == expectedShortServiceUuid })
        assertTrue(backgroundReconnectPaired.filters.orEmpty().any { it.deviceAddress == "AA:BB:CC:DD:EE:FF" })
        assertEquals(ScanSettings.SCAN_MODE_BALANCED, backgroundReconnectPaired.settings?.scanMode)
    }

    @Test
    fun unexpectedDisconnectTransitionsThroughFilteredBackgroundScanToReconnectWithoutDuplicates() {
        val scheduler = VirtualScheduler()
        val bridge = ReconnectBridgeClient()
        val store = HostSessionStore("/tmp/koe-ble-bg-reconnect", bridge = bridge)
        val transport = RecordingScanModeTransport()
        val addressStore = MemoryAddressStore()
        val coordinator = AndroidBleCoordinator(
            transport = transport,
            addressStore = addressStore,
            requestBlePermission = { cb -> cb(true) },
            clockMs = { scheduler.nowMs },
            scheduleDelayed = scheduler::schedule,
        )
        coordinator.onSessionBound(store)

        coordinator.requestScan()
        assertEquals(listOf(null to BleScanMode.FOREGROUND), transport.scans)
        transport.activeListener!!.onCandidateDiscovered("AA:BB:CC:DD:EE:FF", "soundcore Work")
        transport.activeListener!!.onLinkReady("AA:BB:CC:DD:EE:FF", "soundcore Work", payloadMtu = 244)
        assertEquals("AA:BB:CC:DD:EE:FF", addressStore.read())
        assertTrue(scheduler.activeEntries().isEmpty())

        transport.activeListener!!.onDisconnected(null)
        assertEquals("disconnected", store.device.value.phase)
        assertEquals(1, transport.scans.size)
        assertEquals(1, scheduler.activeEntries().size)
        assertEquals(AndroidBleCoordinator.RECONNECT_INITIAL_DELAY_MS, scheduler.activeEntries().single().delayMs)

        scheduler.advanceTo(scheduler.nowMs + AndroidBleCoordinator.RECONNECT_INITIAL_DELAY_MS - 1L)
        assertEquals(1, transport.scans.size)

        scheduler.advanceTo(scheduler.nowMs + 1L)
        assertEquals(2, transport.scans.size)
        assertEquals("AA:BB:CC:DD:EE:FF" to BleScanMode.BACKGROUND_RECONNECT, transport.scans.last())
        assertEquals("scanning", store.device.value.phase)

        coordinator.requestScan()
        assertEquals(2, transport.scans.size)

        transport.activeListener!!.onCandidateDiscovered("AA:BB:CC:DD:EE:FF", "soundcore Work")
        assertEquals(2, transport.stopScanCount)
        transport.activeListener!!.onDisconnected("连接失败")
        assertEquals(1, scheduler.activeEntries().size)
        assertEquals(AndroidBleCoordinator.RECONNECT_INITIAL_DELAY_MS * 2L, scheduler.activeEntries().single().delayMs)

        scheduler.advanceTo(scheduler.nowMs + AndroidBleCoordinator.RECONNECT_INITIAL_DELAY_MS * 2L)
        assertEquals(3, transport.scans.size)
        assertEquals("AA:BB:CC:DD:EE:FF" to BleScanMode.BACKGROUND_RECONNECT, transport.scans.last())

        transport.activeListener!!.onCandidateDiscovered("AA:BB:CC:DD:EE:FF", "soundcore Work")
        transport.activeListener!!.onLinkReady("AA:BB:CC:DD:EE:FF", "soundcore Work", payloadMtu = 244)
        assertEquals("connected", store.device.value.phase)
        assertTrue(scheduler.activeEntries().isEmpty())

        transport.activeListener!!.onDisconnected(null)
        assertEquals(1, scheduler.activeEntries().size)
        assertEquals(AndroidBleCoordinator.RECONNECT_INITIAL_DELAY_MS, scheduler.activeEntries().single().delayMs)

        store.send(HostCommand.SetBleAutoConnect(enabled = false))
        coordinator.onSnapshotChanged(bridge.snapshot)
        assertTrue(scheduler.activeEntries().isEmpty())
        scheduler.advanceTo(scheduler.nowMs + AndroidBleCoordinator.RECONNECT_MAX_DELAY_MS)
        assertEquals(3, transport.scans.size)
    }

    @Test
    fun manualScanOrDisconnectCancelsPendingBackgroundReconnectWithoutDuplicateScan() {
        val scheduler = VirtualScheduler()
        val bridge = ReconnectBridgeClient()
        val store = HostSessionStore("/tmp/koe-ble-bg-cancel", bridge = bridge)
        val transport = RecordingScanModeTransport()
        val coordinator = AndroidBleCoordinator(
            transport = transport,
            addressStore = MemoryAddressStore(saved = "AA:BB:CC:DD:EE:FF"),
            requestBlePermission = { cb -> cb(true) },
            clockMs = { scheduler.nowMs },
            scheduleDelayed = scheduler::schedule,
        )
        coordinator.onSessionBound(store)
        assertEquals(listOf("AA:BB:CC:DD:EE:FF" to BleScanMode.BACKGROUND_RECONNECT), transport.scans)

        transport.activeListener!!.onCandidateDiscovered("AA:BB:CC:DD:EE:FF", "soundcore Work")
        transport.activeListener!!.onLinkReady("AA:BB:CC:DD:EE:FF", "soundcore Work", payloadMtu = 244)

        transport.activeListener!!.onDisconnected(null)
        assertEquals(1, scheduler.activeEntries().size)

        coordinator.requestScan()
        assertTrue(scheduler.activeEntries().isEmpty())
        assertEquals(2, transport.scans.size)
        assertEquals("AA:BB:CC:DD:EE:FF" to BleScanMode.FOREGROUND, transport.scans.last())

        scheduler.advanceTo(scheduler.nowMs + AndroidBleCoordinator.RECONNECT_MAX_DELAY_MS)
        assertEquals(2, transport.scans.size)

        transport.activeListener!!.onCandidateDiscovered("AA:BB:CC:DD:EE:FF", "soundcore Work")
        transport.activeListener!!.onLinkReady("AA:BB:CC:DD:EE:FF", "soundcore Work", payloadMtu = 244)
        transport.activeListener!!.onDisconnected(null)
        assertEquals(1, scheduler.activeEntries().size)

        coordinator.disconnect()
        assertTrue(scheduler.activeEntries().isEmpty())
        scheduler.advanceTo(scheduler.nowMs + AndroidBleCoordinator.RECONNECT_MAX_DELAY_MS)
        assertEquals(2, transport.scans.size)
    }
}
