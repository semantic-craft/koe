import AppKit
import Foundation
import KoeMacUI
import SwiftUI
import Testing
@testable import Koe

extension SerializedMacHostSuites {
@Suite("Adaptive Light and Dark modal and popover appearance", .serialized)
@MainActor
struct LightModalAppearanceTests {
    @Test("ConnectGuideSheet adapts cleanly to both aqua and darkAqua windows")
    func connectGuideSheetAdaptsToLightAndDark() throws {
        let dir = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: dir) }
        let store = HostSessionStore(workspacePath: dir.path)
        defer { store.shutdown() }
        store.send(.deviceOpenGuide)

        let view = ConnectGuideSheet(store: store)
        let light = try renderOffscreen(view, fallbackSize: CGSize(width: 520, height: 520), appearance: .aqua, snapshotName: "connect-guide-light.png")
        let lightCorners = sampleCornerLuminances(in: light.bitmap, inset: 14)
        #expect(lightCorners.allSatisfy { $0 > 0.85 }, "Light ConnectGuideSheet corner luminances \(lightCorners) should stay > 0.85")

        let dark = try renderOffscreen(view, fallbackSize: CGSize(width: 520, height: 520), appearance: .darkAqua, snapshotName: "connect-guide-dark.png")
        let darkCorners = sampleCornerLuminances(in: dark.bitmap, inset: 14)
        #expect(darkCorners.allSatisfy { $0 < 0.12 }, "Dark ConnectGuideSheet corner luminances \(darkCorners) should stay < 0.12")
    }

    @Test("ItemEditor task and memory sheets adapt cleanly including TextEditor interior in Light and Dark")
    func itemEditorSheetsAdaptToLightAndDark() throws {
        let dir = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: dir) }
        let store = HostSessionStore(workspacePath: dir.path)
        defer { store.shutdown() }

        for (isTask, slug) in [(true, "item-editor-task"), (false, "item-editor-memory")] {
            let view = ItemEditor(
                store: store,
                id: isTask ? "task-1" : "memory-1",
                initialText: isTask ? "验证待办编辑" : "验证记忆编辑",
                initialDue: nil,
                isTask: isTask
            )

            let light = try renderOffscreen(view, fallbackSize: CGSize(width: 470, height: 280), appearance: .aqua, snapshotName: "\(slug)-light.png")
            let lightCorners = sampleCornerLuminances(in: light.bitmap, inset: 14)
            #expect(lightCorners.allSatisfy { $0 > 0.85 }, "Light ItemEditor(isTask=\(isTask)) corners \(lightCorners) should be > 0.85")
            let lightEditorLum = try sampleTextEditorLuminance(in: light)
            #expect(lightEditorLum > 0.85, "Light ItemEditor(isTask=\(isTask)) editor luminance \(lightEditorLum) should be > 0.85")

            let dark = try renderOffscreen(view, fallbackSize: CGSize(width: 470, height: 280), appearance: .darkAqua, snapshotName: "\(slug)-dark.png")
            let darkCorners = sampleCornerLuminances(in: dark.bitmap, inset: 14)
            #expect(darkCorners.allSatisfy { $0 < 0.12 }, "Dark ItemEditor(isTask=\(isTask)) corners \(darkCorners) should be < 0.12")
            let darkEditorLum = try sampleTextEditorLuminance(in: dark)
            #expect(darkEditorLum < 0.12, "Dark ItemEditor(isTask=\(isTask)) editor luminance \(darkEditorLum) should be < 0.12")
        }
    }

    @Test("DjiDevicePopoverView and BeanDevicePopoverView render high-contrast surfaces in Light and Dark")
    func devicePopoversAdaptWithReadableContrast() throws {
        let dir = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: dir) }
        let store = HostSessionStore(workspacePath: dir.path)
        defer { store.shutdown() }

        let djiLight = try renderOffscreen(DjiDevicePopoverView(store: store), fallbackSize: CGSize(width: 360, height: 320), appearance: .aqua, snapshotName: "dji-popover-light.png")
        let djiDark = try renderOffscreen(DjiDevicePopoverView(store: store), fallbackSize: CGSize(width: 360, height: 320), appearance: .darkAqua, snapshotName: "dji-popover-dark.png")
        #expect(sampleCornerLuminances(in: djiLight.bitmap, inset: 10).allSatisfy { $0 > 0.85 })
        #expect(sampleCornerLuminances(in: djiDark.bitmap, inset: 10).allSatisfy { $0 < 0.12 })
        // Verify dark DJI popover header actually renders bright legible text (not white-on-white or invisible).
        let darkHeaderRange = sampleRegionLuminanceRange(in: djiDark.bitmap, xRange: 14..<220, yRange: 14..<48)
        #expect(darkHeaderRange.max > 0.55, "Dark DJI popover header text peak luminance \(darkHeaderRange.max) must exceed 0.55 on dark surface")
        #expect(darkHeaderRange.min < 0.12, "Dark DJI popover header background min luminance \(darkHeaderRange.min) must be < 0.12")

        let beanLight = try renderOffscreen(BeanDevicePopoverView(store: store), fallbackSize: CGSize(width: 344, height: 240), appearance: .aqua, snapshotName: "bean-popover-light.png")
        let beanDark = try renderOffscreen(BeanDevicePopoverView(store: store), fallbackSize: CGSize(width: 344, height: 240), appearance: .darkAqua, snapshotName: "bean-popover-dark.png")
        #expect(sampleCornerLuminances(in: beanLight.bitmap, inset: 10).allSatisfy { $0 > 0.85 })
        #expect(sampleCornerLuminances(in: beanDark.bitmap, inset: 10).allSatisfy { $0 < 0.12 })
    }

    @Test("NativeQuitPanel follows system aqua and darkAqua appearance natively")
    func nativeQuitPanelFollowsSystemAppearance() throws {
        let app = NSApplication.shared
        let priorAppearance = app.appearance
        defer { app.appearance = priorAppearance }

        for (targetName, expectLight) in [(NSAppearance.Name.aqua, true), (NSAppearance.Name.darkAqua, false)] {
            app.appearance = NSAppearance(named: targetName)
            let quitPanel = NativeQuitPanel(cancel: {})
            defer { quitPanel.close() }
            quitPanel.update(LifecycleSnapshot(keepAwake: true, quitPhase: "draining", message: "正在保存，完成后将自动退出。"))

            let resolvedMatch = quitPanel.panel.effectiveAppearance.bestMatch(from: [.aqua, .darkAqua])
            #expect(resolvedMatch == targetName, "NativeQuitPanel effectiveAppearance should resolve to \(targetName.rawValue)")

            var panelBgLuminance = 0.0
            quitPanel.panel.effectiveAppearance.performAsCurrentDrawingAppearance {
                if let srgb = quitPanel.panel.backgroundColor.usingColorSpace(.sRGB) {
                    panelBgLuminance = relativeLuminance(red: srgb.redComponent, green: srgb.greenComponent, blue: srgb.blueComponent)
                }
            }
            if expectLight {
                #expect(panelBgLuminance > 0.75, "Light NativeQuitPanel background luminance \(panelBgLuminance) should be > 0.75")
            } else {
                #expect(panelBgLuminance < 0.25, "Dark NativeQuitPanel background luminance \(panelBgLuminance) should be < 0.25")
            }
        }
    }

    private struct RenderedView {
        let window: NSWindow
        let hostingView: NSView
        let bitmap: NSBitmapImageRep
    }

    private func sampleTextEditorLuminance(in rendered: RenderedView) throws -> Double {
        let editorView = try #require(
            findFirstSubview(in: rendered.hostingView, matching: { $0 is NSTextView || $0 is NSScrollView }),
            "Expected TextEditor backing view inside ItemEditor"
        )
        let editorRect = rendered.hostingView.convert(editorView.bounds, from: editorView)
        let editorSampleX = editorRect.minX + editorRect.width * 0.78
        let editorSampleY = editorRect.minY + editorRect.height * 0.65
        return try sampleLuminance(
            in: rendered.bitmap,
            viewPoint: CGPoint(x: editorSampleX, y: editorSampleY),
            viewSize: rendered.hostingView.bounds.size,
            isFlipped: rendered.hostingView.isFlipped
        )
    }

    private func renderOffscreen<V: View>(
        _ view: V,
        fallbackSize: CGSize,
        appearance: NSAppearance.Name,
        snapshotName: String
    ) throws -> RenderedView {
        let app = NSApplication.shared
        let priorAppAppearance = app.appearance
        app.appearance = NSAppearance(named: appearance)
        defer { app.appearance = priorAppAppearance }

        let hostingView = NSHostingView(rootView: view)
        let fitting = hostingView.fittingSize
        let size = CGSize(
            width: max(fitting.width, fallbackSize.width),
            height: max(fitting.height, fallbackSize.height)
        )
        let window = NSWindow(
            contentRect: NSRect(origin: .zero, size: size),
            styleMask: [.titled],
            backing: .buffered,
            defer: false
        )
        let backdrop: NSColor = appearance == .darkAqua ? .black : .white
        window.appearance = NSAppearance(named: appearance)
        window.backgroundColor = backdrop
        window.contentView = hostingView
        hostingView.frame = NSRect(origin: .zero, size: size)
        hostingView.layoutSubtreeIfNeeded()
        RunLoop.main.run(until: Date(timeIntervalSinceNow: 0.08))
        hostingView.layoutSubtreeIfNeeded()

        let bitmap = try captureViewBitmap(hostingView, backdropColor: backdrop)
        try saveSnapshotIfEnabled(bitmap, fileName: snapshotName)
        return RenderedView(window: window, hostingView: hostingView, bitmap: bitmap)
    }

    private func captureViewBitmap(_ view: NSView, backdropColor: NSColor) throws -> NSBitmapImageRep {
        let bounds = view.bounds
        let rawRep = try #require(view.bitmapImageRepForCachingDisplay(in: bounds))
        view.cacheDisplay(in: bounds, to: rawRep)

        let width = max(Int(bounds.width), 1)
        let height = max(Int(bounds.height), 1)
        let composited = try #require(
            NSBitmapImageRep(
                bitmapDataPlanes: nil,
                pixelsWide: width,
                pixelsHigh: height,
                bitsPerSample: 8,
                samplesPerPixel: 4,
                hasAlpha: true,
                isPlanar: false,
                colorSpaceName: .deviceRGB,
                bytesPerRow: 0,
                bitsPerPixel: 0
            )
        )
        composited.size = bounds.size

        NSGraphicsContext.saveGraphicsState()
        let context = try #require(NSGraphicsContext(bitmapImageRep: composited))
        NSGraphicsContext.current = context
        backdropColor.setFill()
        NSBezierPath(rect: NSRect(origin: .zero, size: bounds.size)).fill()
        rawRep.draw(
            in: NSRect(origin: .zero, size: bounds.size),
            from: .zero,
            operation: .sourceOver,
            fraction: 1.0,
            respectFlipped: false,
            hints: nil
        )
        context.flushGraphics()
        NSGraphicsContext.restoreGraphicsState()

        return composited
    }

    private func saveSnapshotIfEnabled(_ bitmap: NSBitmapImageRep, fileName: String) throws {
        guard let dirPath = ProcessInfo.processInfo.environment["KOE_MODAL_SNAPSHOT_DIR"], !dirPath.isEmpty else {
            return
        }
        let dirURL = URL(fileURLWithPath: dirPath, isDirectory: true)
        try FileManager.default.createDirectory(at: dirURL, withIntermediateDirectories: true)
        let data = try #require(bitmap.representation(using: .png, properties: [:]))
        try data.write(to: dirURL.appendingPathComponent(fileName))
    }

    private func sampleCornerLuminances(in bitmap: NSBitmapImageRep, inset: CGFloat) -> [Double] {
        let w = CGFloat(bitmap.pixelsWide)
        let h = CGFloat(bitmap.pixelsHigh)
        let points = [
            (Int(inset), Int(inset)),
            (Int(max(w - inset - 1, 0)), Int(inset)),
            (Int(inset), Int(max(h - inset - 1, 0))),
            (Int(max(w - inset - 1, 0)), Int(max(h - inset - 1, 0)))
        ]
        return points.compactMap { point in
            pixelLuminance(in: bitmap, pixelX: point.0, pixelY: point.1)
        }
    }

    private func sampleRegionLuminanceRange(
        in bitmap: NSBitmapImageRep,
        xRange: Range<Int>,
        yRange: Range<Int>
    ) -> (min: Double, max: Double) {
        var low = 1.0
        var high = 0.0
        for y in yRange where y >= 0 && y < bitmap.pixelsHigh {
            for x in xRange where x >= 0 && x < bitmap.pixelsWide {
                if let lum = pixelLuminance(in: bitmap, pixelX: x, pixelY: y) {
                    low = min(low, lum)
                    high = max(high, lum)
                }
            }
        }
        return (low, high)
    }

    private func sampleLuminance(in bitmap: NSBitmapImageRep, viewPoint: CGPoint, viewSize: CGSize, isFlipped: Bool) throws -> Double {
        let scaleX = CGFloat(bitmap.pixelsWide) / max(viewSize.width, 1)
        let scaleY = CGFloat(bitmap.pixelsHigh) / max(viewSize.height, 1)
        let px = min(max(Int(viewPoint.x * scaleX), 0), bitmap.pixelsWide - 1)
        let normalizedY = isFlipped ? viewPoint.y : (viewSize.height - viewPoint.y)
        let py = min(max(Int(normalizedY * scaleY), 0), bitmap.pixelsHigh - 1)
        return try #require(pixelLuminance(in: bitmap, pixelX: px, pixelY: py))
    }

    private func pixelLuminance(in bitmap: NSBitmapImageRep, pixelX: Int, pixelY: Int) -> Double? {
        guard let color = bitmap.colorAt(x: pixelX, y: pixelY)?.usingColorSpace(.sRGB) else {
            return nil
        }
        return relativeLuminance(red: color.redComponent, green: color.greenComponent, blue: color.blueComponent)
    }

    private func relativeLuminance(red: CGFloat, green: CGFloat, blue: CGFloat) -> Double {
        func linearize(_ channel: CGFloat) -> Double {
            let clamped = min(max(Double(channel), 0.0), 1.0)
            return clamped <= 0.03928 ? clamped / 12.92 : pow((clamped + 0.055) / 1.055, 2.4)
        }
        return 0.2126 * linearize(red) + 0.7152 * linearize(green) + 0.0722 * linearize(blue)
    }

    private func findFirstSubview(in root: NSView, matching predicate: (NSView) -> Bool) -> NSView? {
        if predicate(root) { return root }
        for child in root.subviews {
            if let hit = findFirstSubview(in: child, matching: predicate) {
                return hit
            }
        }
        return nil
    }
}
}
