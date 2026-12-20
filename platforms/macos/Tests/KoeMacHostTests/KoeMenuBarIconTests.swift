import AppKit
import Foundation
@testable import Koe
@testable import KoeAppleCore
import Testing

extension SerializedMacHostSuites {
@Suite("macOS Dayring menu bar icon state, vector rendering, and status item wiring", .serialized)
struct KoeMenuBarIconTests {
    private static let utcCalendar: Calendar = {
        var calendar = Calendar(identifier: .gregorian)
        calendar.timeZone = TimeZone(secondsFromGMT: 0) ?? .current
        return calendar
    }()

    private func makeUTCDate(hour: Int, minute: Int) throws -> Date {
        let components = DateComponents(
            timeZone: TimeZone(secondsFromGMT: 0),
            year: 2026,
            month: 12,
            day: 10,
            hour: hour,
            minute: minute
        )
        return try #require(Self.utcCalendar.date(from: components))
    }

    private func makeDevice(
        recording: Bool = false,
        transferPhase: String = "idle",
        files: [DeviceFileSnapshot] = []
    ) -> DeviceSnapshot {
        DeviceSnapshot(
            phase: recording ? "recording" : "connected",
            state: recording ? "录音中" : "已连接",
            statusDetail: "",
            connected: true,
            busy: false,
            recording: recording,
            stopping: false,
            deviceName: "Soundcore Work",
            batteryPercent: 80,
            charging: false,
            boxBatteryPercent: nil,
            boxCharging: false,
            serialNumber: "SN",
            firmwareVersion: "1.0",
            storageLabel: "10%",
            storageUsedRatio: 0.1,
            files: files,
            progress: 0,
            guide: nil,
            transferPhase: transferPhase,
            liveDurationMs: 0,
            liveBytes: 0,
            liveRecordId: nil,
            autoConnect: true,
            teardownStopFramesHex: []
        )
    }

    private func makeDji(importingVolume: Bool) -> DjiSnapshot {
        let volumes = importingVolume
            ? [
                DjiVolumeSnapshot(
                    volumeId: "dji-1",
                    label: "DJI MIC",
                    mountPath: "/Volumes/DJI",
                    remembered: true,
                    wavCount: 3,
                    lastImportedCount: 0,
                    lastSkippedCount: 0,
                    importedCount: 1,
                    pendingCount: 2,
                    lastFailedCount: 0,
                    importing: true
                )
            ]
            : []
        return DjiSnapshot(
            connected: true,
            productId: nil,
            deviceName: "DJI Mic Mini 2S",
            firmwareVersion: nil,
            rxBatteryLevel: 90,
            rxCharging: false,
            audioReady: true,
            statusHint: nil,
            autoImportEnabled: true,
            transmitters: [],
            volumes: volumes,
            pendingOutbound: []
        )
    }

    private func makeSnapshot(
        activeCapture: ActiveCaptureSnapshot? = nil,
        device: DeviceSnapshot = .empty,
        dji: DjiSnapshot = .empty
    ) -> HostSnapshot {
        HostSnapshot(
            dji: dji,
            activeCapture: activeCapture,
            version: 2,
            generation: 1,
            section: "today",
            canGoBack: false,
            selectedRecordId: nil,
            focusSegmentId: nil,
            records: [],
            trashRecords: [],
            undoTrash: nil,
            detail: nil,
            tasks: [],
            memories: [],
            ask: HostSnapshot.empty.ask,
            device: device,
            provider: .empty,
            playback: HostSnapshot.empty.playback,
            error: nil,
            notice: nil
        )
    }

    private func makeActiveCapture(mode: CaptureMode, phase: String) -> ActiveCaptureSnapshot {
        ActiveCaptureSnapshot(
            mode: mode,
            phase: phase,
            sourceLabel: "Mac 麦克风",
            durationMs: 12_000,
            actions: [.end],
            error: nil,
            level: 0.25
        )
    }

    private struct PixelSample {
        let x: Int
        let y: Int
        let r: CGFloat
        let g: CGFloat
        let b: CGFloat
        let a: CGFloat
    }

    @MainActor
    private func renderPixels(
        for state: KoeMenuBarIconState,
        appearanceName: NSAppearance.Name
    ) throws -> [PixelSample] {
        let image = KoeMenuBarIconRenderer.makeImage(for: state)
        let rawBitmap = try #require(
            NSBitmapImageRep(
                bitmapDataPlanes: nil,
                pixelsWide: 36,
                pixelsHigh: 36,
                bitsPerSample: 8,
                samplesPerPixel: 4,
                hasAlpha: true,
                isPlanar: false,
                colorSpaceName: .deviceRGB,
                bitmapFormat: [],
                bytesPerRow: 0,
                bitsPerPixel: 0
            )
        )
        let bitmap = try #require(rawBitmap.retagging(with: .sRGB))
        bitmap.size = NSSize(width: 18, height: 18)

        let context = try #require(NSGraphicsContext(bitmapImageRep: bitmap))
        let appearance = try #require(NSAppearance(named: appearanceName))
        NSGraphicsContext.saveGraphicsState()
        NSGraphicsContext.current = context
        appearance.performAsCurrentDrawingAppearance {
            NSColor.clear.setFill()
            NSRect(x: 0, y: 0, width: 18, height: 18).fill()
            image.draw(in: NSRect(x: 0, y: 0, width: 18, height: 18))
        }
        context.flushGraphics()
        NSGraphicsContext.restoreGraphicsState()

        var samples: [PixelSample] = []
        samples.reserveCapacity(36 * 36)
        for y in 0..<36 {
            for x in 0..<36 {
                if let color = bitmap.colorAt(x: x, y: y)?.usingColorSpace(.sRGB) {
                    samples.append(
                        PixelSample(
                            x: x,
                            y: y,
                            r: color.redComponent,
                            g: color.greenComponent,
                            b: color.blueComponent,
                            a: color.alphaComponent
                        )
                    )
                }
            }
        }
        return samples
    }

    private func isWarmVermilion(_ p: PixelSample) -> Bool {
        p.a > 0.7 && p.r > 0.85 && p.g >= 0.25 && p.g <= 0.50 && p.b < 0.35
    }

    @Test("State resolution enforces priority across paused, allDay, recording, syncing, and idle")
    func stateResolutionPriority() throws {
        let noon = try makeUTCDate(hour: 12, minute: 0)

        #expect(KoeMenuBarIconState.resolve(from: nil, now: noon, calendar: Self.utcCalendar) == .idle)
        #expect(KoeMenuBarIconState.resolve(from: makeSnapshot(), now: noon, calendar: Self.utcCalendar) == .idle)

        let pausedOverSyncing = makeSnapshot(
            activeCapture: makeActiveCapture(mode: .meeting, phase: "paused"),
            device: makeDevice(recording: true, transferPhase: "pulling_offline"),
            dji: makeDji(importingVolume: true)
        )
        #expect(KoeMenuBarIconState.resolve(from: pausedOverSyncing, now: noon, calendar: Self.utcCalendar) == .paused)

        let allDayRecording = makeSnapshot(
            activeCapture: makeActiveCapture(mode: .allDay, phase: "recording"),
            device: makeDevice(recording: true)
        )
        #expect(
            KoeMenuBarIconState.resolve(from: allDayRecording, now: noon, calendar: Self.utcCalendar)
                == .allDay(progressStep: 4)
        )

        let allDayStarting = makeSnapshot(
            activeCapture: makeActiveCapture(mode: .allDay, phase: "starting")
        )
        #expect(
            KoeMenuBarIconState.resolve(from: allDayStarting, now: noon, calendar: Self.utcCalendar)
                == .allDay(progressStep: 4)
        )

        let meetingRecording = makeSnapshot(
            activeCapture: makeActiveCapture(mode: .meeting, phase: "recording"),
            dji: makeDji(importingVolume: true)
        )
        #expect(KoeMenuBarIconState.resolve(from: meetingRecording, now: noon, calendar: Self.utcCalendar) == .recording)

        let quickNoteStarting = makeSnapshot(
            activeCapture: makeActiveCapture(mode: .quickNote, phase: "starting")
        )
        #expect(KoeMenuBarIconState.resolve(from: quickNoteStarting, now: noon, calendar: Self.utcCalendar) == .recording)

        let beanRecording = makeSnapshot(device: makeDevice(recording: true))
        #expect(KoeMenuBarIconState.resolve(from: beanRecording, now: noon, calendar: Self.utcCalendar) == .recording)

        let beanRealtimeStream = makeSnapshot(device: makeDevice(transferPhase: "streaming_realtime"))
        #expect(KoeMenuBarIconState.resolve(from: beanRealtimeStream, now: noon, calendar: Self.utcCalendar) == .recording)

        let djiImporting = makeSnapshot(dji: makeDji(importingVolume: true))
        #expect(KoeMenuBarIconState.resolve(from: djiImporting, now: noon, calendar: Self.utcCalendar) == .syncing)

        let pullingOffline = makeSnapshot(device: makeDevice(transferPhase: "pulling_offline"))
        #expect(KoeMenuBarIconState.resolve(from: pullingOffline, now: noon, calendar: Self.utcCalendar) == .syncing)

        let reconnecting = makeSnapshot(device: makeDevice(transferPhase: "reconnecting"))
        #expect(KoeMenuBarIconState.resolve(from: reconnecting) == .syncing)

        let queued = DeviceFileSnapshot(id: 2, title: "next", durationMs: 4_000, queued: true)
        #expect(KoeMenuBarIconState.resolve(from: makeSnapshot(device: makeDevice(files: [queued]))) == .syncing)

        let downloadingFile = makeSnapshot(
            device: makeDevice(
                files: [DeviceFileSnapshot(id: 1, title: "clip", durationMs: 4_000, synced: false, downloading: true)]
            )
        )
        #expect(KoeMenuBarIconState.resolve(from: downloadingFile, now: noon, calendar: Self.utcCalendar) == .syncing)
    }

    @Test("All-day progress step quantizes deterministically across 0...8 through the day")
    func allDayProgressStepQuantization() throws {
        let midnight = try makeUTCDate(hour: 0, minute: 0)
        let morning = try makeUTCDate(hour: 6, minute: 0)
        let noon = try makeUTCDate(hour: 12, minute: 0)
        let evening = try makeUTCDate(hour: 18, minute: 0)
        let endOfDay = try makeUTCDate(hour: 23, minute: 59)

        let step0 = KoeMenuBarIconState.dayProgressStep(now: midnight, calendar: Self.utcCalendar)
        let stepMorning = KoeMenuBarIconState.dayProgressStep(now: morning, calendar: Self.utcCalendar)
        let stepNoon = KoeMenuBarIconState.dayProgressStep(now: noon, calendar: Self.utcCalendar)
        let stepEvening = KoeMenuBarIconState.dayProgressStep(now: evening, calendar: Self.utcCalendar)
        let stepEnd = KoeMenuBarIconState.dayProgressStep(now: endOfDay, calendar: Self.utcCalendar)

        #expect(step0 == 0)
        #expect(stepNoon == 4)
        #expect(stepEnd == 8)
        #expect(step0 <= stepMorning && stepMorning <= stepNoon && stepNoon <= stepEvening && stepEvening <= stepEnd)
        #expect(stepMorning > step0 && stepEvening > stepNoon)
    }

    @Test("Vector renderer obeys 18x18 pt sizing, template flags, paused dimming, vermilion bead, and appearance ink")
    @MainActor
    func vectorRenderingContract() throws {
        let allStates: [KoeMenuBarIconState] = [
            .idle,
            .allDay(progressStep: 4),
            .recording,
            .syncing,
            .paused
        ]

        for state in allStates {
            let image = KoeMenuBarIconRenderer.makeImage(for: state)
            #expect(image.size == NSSize(width: 18, height: 18))
            if state == .recording {
                #expect(!image.isTemplate)
            } else {
                #expect(image.isTemplate)
            }
        }

        for state in [KoeMenuBarIconState.idle, .allDay(progressStep: 5), .syncing] {
            for appearance in [NSAppearance.Name.aqua, .darkAqua] {
                let pixels = try renderPixels(for: state, appearanceName: appearance)
                let visible = pixels.filter { $0.a > 0.1 }
                #expect(visible.count > 80)
                #expect(pixels.allSatisfy { !isWarmVermilion($0) })
            }
        }

        for appearance in [NSAppearance.Name.aqua, .darkAqua] {
            let pausedPixels = try renderPixels(for: .paused, appearanceName: appearance)
            let maxAlpha = pausedPixels.map(\.a).max() ?? 0
            #expect(maxAlpha > 0.20 && maxAlpha <= 0.42)
            #expect(pausedPixels.allSatisfy { !isWarmVermilion($0) })
        }

        let recordingLight = try renderPixels(for: .recording, appearanceName: .aqua)
        let recordingDark = try renderPixels(for: .recording, appearanceName: .darkAqua)

        let lightBead = recordingLight.filter { isWarmVermilion($0) && $0.x >= 22 && $0.y <= 19 }
        let darkBead = recordingDark.filter { isWarmVermilion($0) && $0.x >= 22 && $0.y <= 19 }
        #expect(lightBead.count >= 12)
        #expect(darkBead.count >= 12)

        let lightInk = recordingLight.filter { $0.a > 0.7 && !isWarmVermilion($0) && $0.x <= 22 }
        let darkInk = recordingDark.filter { $0.a > 0.7 && !isWarmVermilion($0) && $0.x <= 22 }
        #expect(lightInk.count > 80)
        #expect(darkInk.count > 80)

        let meanLightLuma = lightInk.map { ($0.r + $0.g + $0.b) / 3.0 }.reduce(0, +) / CGFloat(lightInk.count)
        let meanDarkLuma = darkInk.map { ($0.r + $0.g + $0.b) / 3.0 }.reduce(0, +) / CGFloat(darkInk.count)
        #expect(meanLightLuma < 0.25)
        #expect(meanDarkLuma > 0.75)

        let step1Opaque = try renderPixels(for: .allDay(progressStep: 1), appearanceName: .aqua).filter { $0.a > 0.85 }.count
        let step7Opaque = try renderPixels(for: .allDay(progressStep: 7), appearanceName: .aqua).filter { $0.a > 0.85 }.count
        #expect(step7Opaque > step1Opaque + 40)
    }

    @Test("Status button renderer and KoeAppDelegate wiring replace legacy text and cache identical states")
    @MainActor
    func statusButtonIntegrationAndStateCaching() throws {
        _ = NSApplication.shared
        let item = NSStatusBar.system.statusItem(withLength: NSStatusItem.squareLength)
        defer { NSStatusBar.system.removeStatusItem(item) }
        let button = try #require(item.button)

        button.title = "Koe"
        KoeMenuBarIconRenderer.apply(.idle, to: button)
        #expect(button.title.isEmpty)
        #expect(button.image != nil)
        #expect(button.imagePosition == .imageOnly)
        #expect(button.toolTip == KoeMenuBarIconState.idle.toolTip)
        #expect(button.accessibilityTitle() == KoeMenuBarIconState.idle.accessibilityTitle)
        #expect(!(button.toolTip?.isEmpty ?? true))
        #expect(!(button.accessibilityTitle()?.isEmpty ?? true))

        let distinctTooltips = Set(
            [
                KoeMenuBarIconState.idle,
                .allDay(progressStep: 4),
                .recording,
                .syncing,
                .paused
            ].map(\.toolTip)
        )
        #expect(distinctTooltips.count == 5)

        let delegate = KoeAppDelegate()
        delegate.statusItem = item
        delegate.renderedStatusIconState = nil
        button.title = "Koe"
        button.image = nil

        let noon = try makeUTCDate(hour: 12, minute: 0)
        delegate.syncStatusItemIcon(snapshot: makeSnapshot(), now: noon, calendar: Self.utcCalendar)
        let idleImage = try #require(button.image)
        #expect(button.title.isEmpty)
        #expect(delegate.renderedStatusIconState == .idle)

        delegate.syncStatusItemIcon(snapshot: makeSnapshot(), now: noon, calendar: Self.utcCalendar)
        #expect(button.image === idleImage)

        let recordingSnapshot = makeSnapshot(
            activeCapture: makeActiveCapture(mode: .meeting, phase: "recording")
        )
        delegate.syncStatusItemIcon(snapshot: recordingSnapshot, now: noon, calendar: Self.utcCalendar)
        let recordingImage = try #require(button.image)
        #expect(recordingImage !== idleImage)
        #expect(!recordingImage.isTemplate)
        #expect(delegate.renderedStatusIconState == .recording)
        #expect(button.toolTip == KoeMenuBarIconState.recording.toolTip)

        delegate.syncStatusItemIcon(snapshot: recordingSnapshot, now: noon, calendar: Self.utcCalendar)
        #expect(button.image === recordingImage)

        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: directory) }
        let store = HostSessionStore(workspacePath: directory.path)
        defer { store.shutdown() }
        delegate.store = store
        #expect(delegate.renderedStatusIconState == .idle)
        #expect(button.title.isEmpty)
        #expect(button.image?.isTemplate == true)

        store.send(.startCaptureMode(mode: .quickNote, stayOnPage: true))
        #expect(delegate.renderedStatusIconState == .recording)
        #expect(button.image?.isTemplate == false)

        delegate.store = nil
        #expect(delegate.renderedStatusIconState == .idle)
        #expect(button.image?.isTemplate == true)
    }
}
}
