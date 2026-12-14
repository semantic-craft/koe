import AppKit
import CoreGraphics
import Foundation
import KoeAppleCore
import KoeMacUI

public enum KoeMenuBarIconState: Equatable, Sendable {
    case idle
    case allDay(progressStep: Int)
    case recording
    case syncing
    case paused

    public static func dayProgressStep(now: Date = Date(), calendar: Calendar = .current) -> Int {
        let components = calendar.dateComponents([.hour, .minute], from: now)
        let hour = max(0, min(23, components.hour ?? 0))
        let minute = max(0, min(59, components.minute ?? 0))
        let minutesOfDay = hour * 60 + minute
        return min(8, max(0, (minutesOfDay * 9) / 1_440))
    }

    public static func resolve(
        from snapshot: HostSnapshot?,
        now: Date = Date(),
        calendar: Calendar = .current
    ) -> KoeMenuBarIconState {
        guard let snapshot else { return .idle }
        return resolve(
            activeCapture: snapshot.activeCapture,
            device: snapshot.device,
            dji: snapshot.dji,
            now: now,
            calendar: calendar
        )
    }

    public static func resolve(
        activeCapture: ActiveCaptureSnapshot?,
        device: DeviceSnapshot,
        dji: DjiSnapshot,
        now: Date = Date(),
        calendar: Calendar = .current
    ) -> KoeMenuBarIconState {
        if activeCapture?.phase == "paused" {
            return .paused
        }
        if let activeCapture,
           activeCapture.phase == "recording" || activeCapture.phase == "starting" {
            if activeCapture.mode == .allDay {
                return .allDay(progressStep: dayProgressStep(now: now, calendar: calendar))
            }
            return .recording
        }
        if device.recording || device.transferPhase == "streaming_realtime" {
            return .recording
        }
        if dji.volumes.contains(where: \.importing)
            || device.transferPhase == "pulling_offline"
            || device.files.contains(where: \.downloading) {
            return .syncing
        }
        return .idle
    }

    public var accessibilityTitle: String {
        switch self {
        case .idle: "Koe（待命）"
        case .allDay: "Koe（全天听记中）"
        case .recording: "Koe（录音中）"
        case .syncing: "Koe（正在同步硬件录音）"
        case .paused: "Koe（录音已暂停）"
        }
    }

    public var accessibilityStateValue: String {
        switch self {
        case .idle: "idle"
        case .allDay: "all_day"
        case .recording: "recording"
        case .syncing: "syncing"
        case .paused: "paused"
        }
    }

    public var toolTip: String {
        switch self {
        case .idle: "Koe — 待命"
        case .allDay: "Koe — 全天听记中"
        case .recording: "Koe — 录音中"
        case .syncing: "Koe — 正在同步硬件录音"
        case .paused: "Koe — 录音已暂停"
        }
    }
}

public enum KoeMenuBarIconRenderer {
    public static let iconSize = NSSize(width: 18, height: 18)

    private static let center = CGPoint(x: 9.0, y: 9.0)
    private static let orbitRadius: CGFloat = 6.4
    private static let arcLineWidth: CGFloat = 1.5
    private static let beadAngleDeg: CGFloat = 344.0
    private static let pillWidth: CGFloat = 1.5
    private static let pillRadius: CGFloat = 0.75
    private static let pillXPositions: [CGFloat] = [6.0, 8.25, 10.5]
    private static let idlePillHeights: [CGFloat] = [3.2, 6.0, 4.0]
    private static let activePillHeights: [CGFloat] = [4.4, 7.4, 5.4]

    public static func makeImage(for state: KoeMenuBarIconState) -> NSImage {
        let image = NSImage(size: iconSize, flipped: true) { _ in
            guard let context = NSGraphicsContext.current?.cgContext else { return false }
            drawGlyph(for: state, in: context)
            return true
        }
        image.isTemplate = state != .recording
        image.accessibilityDescription = state.accessibilityTitle
        return image
    }

    @MainActor
    public static func apply(_ state: KoeMenuBarIconState, to button: NSStatusBarButton) {
        button.title = ""
        button.image = makeImage(for: state)
        button.imagePosition = .imageOnly
        button.toolTip = state.toolTip
        button.setAccessibilityIdentifier(KoeAccessibilityID.MenuBar.statusButton)
        button.setAccessibilityTitle(state.accessibilityTitle)
        button.setAccessibilityValue(state.accessibilityStateValue)
    }

    private static func drawGlyph(for state: KoeMenuBarIconState, in context: CGContext) {
        context.saveGState()
        context.setAllowsAntialiasing(true)
        context.setShouldAntialias(true)
        context.setLineWidth(arcLineWidth)
        context.setLineCap(.round)

        switch state {
        case .idle:
            let ink = NSColor.black.cgColor
            strokeArc(from: 36, to: 146, color: ink, alpha: 0.38, in: context)
            strokeArc(from: 174, to: 296, color: ink, alpha: 1.0, in: context)
            fillPills(heights: idlePillHeights, color: ink, alpha: 1.0, in: context)
            fillBead(radius: 1.15, color: ink, alpha: 0.45, in: context)

        case let .allDay(progressStep):
            let ink = NSColor.black.cgColor
            let clamped = min(8, max(0, progressStep))
            let sweepDeg = 60.0 + (256.0 - 60.0) * CGFloat(clamped) / 8.0
            strokeArc(from: 36, to: 296, color: ink, alpha: 0.30, in: context)
            strokeArc(from: 296 - sweepDeg, to: 296, color: ink, alpha: 1.0, in: context)
            fillPills(heights: activePillHeights, color: ink, alpha: 1.0, in: context)
            fillBead(radius: 1.35, color: ink, alpha: 1.0, in: context)

        case .recording:
            let ink = NSColor.labelColor.cgColor
            let vermilion = NSColor(srgbRed: 1.0, green: 0.353, blue: 0.212, alpha: 1.0).cgColor
            strokeArc(from: 36, to: 146, color: ink, alpha: 0.65, in: context)
            strokeArc(from: 174, to: 296, color: ink, alpha: 1.0, in: context)
            fillPills(heights: activePillHeights, color: ink, alpha: 1.0, in: context)
            fillBead(radius: 1.65, color: vermilion, alpha: 1.0, in: context)

        case .syncing:
            let ink = NSColor.black.cgColor
            strokeArc(from: 195, to: 325, color: ink, alpha: 1.0, in: context)
            strokeArc(from: 15, to: 145, color: ink, alpha: 0.45, in: context)
            fillPills(heights: idlePillHeights, color: ink, alpha: 1.0, in: context)

        case .paused:
            let ink = NSColor.black.cgColor
            context.setAlpha(0.35)
            context.beginTransparencyLayer(auxiliaryInfo: nil)
            strokeArc(from: 36, to: 146, color: ink, alpha: 1.0, in: context)
            strokeArc(from: 174, to: 296, color: ink, alpha: 1.0, in: context)
            fillPills(heights: idlePillHeights, color: ink, alpha: 1.0, in: context)
            fillBead(radius: 1.15, color: ink, alpha: 1.0, in: context)
            context.endTransparencyLayer()
        }

        context.restoreGState()
    }

    private static func strokeArc(
        from startDeg: CGFloat,
        to endDeg: CGFloat,
        color: CGColor,
        alpha: CGFloat,
        in context: CGContext
    ) {
        let path = CGMutablePath()
        // In a flipped AppKit canvas (y downward), CGPath's clockwise: false sweeps increasing angles visually clockwise.
        path.addArc(
            center: center,
            radius: orbitRadius,
            startAngle: startDeg * .pi / 180.0,
            endAngle: endDeg * .pi / 180.0,
            clockwise: false
        )
        context.saveGState()
        context.setAlpha(alpha)
        context.setStrokeColor(color)
        context.addPath(path)
        context.strokePath()
        context.restoreGState()
    }

    private static func fillPills(
        heights: [CGFloat],
        color: CGColor,
        alpha: CGFloat,
        in context: CGContext
    ) {
        context.saveGState()
        context.setAlpha(alpha)
        context.setFillColor(color)
        for (x, height) in zip(pillXPositions, heights) {
            let rect = CGRect(
                x: x,
                y: center.y - height / 2.0,
                width: pillWidth,
                height: height
            )
            let pill = CGPath(
                roundedRect: rect,
                cornerWidth: pillRadius,
                cornerHeight: pillRadius,
                transform: nil
            )
            context.addPath(pill)
            context.fillPath()
        }
        context.restoreGState()
    }

    private static func fillBead(
        radius: CGFloat,
        color: CGColor,
        alpha: CGFloat,
        in context: CGContext
    ) {
        let radians = beadAngleDeg * .pi / 180.0
        let beadCenter = CGPoint(
            x: center.x + orbitRadius * cos(radians),
            y: center.y + orbitRadius * sin(radians)
        )
        let rect = CGRect(
            x: beadCenter.x - radius,
            y: beadCenter.y - radius,
            width: radius * 2.0,
            height: radius * 2.0
        )
        context.saveGState()
        context.setAlpha(alpha)
        context.setFillColor(color)
        context.fillEllipse(in: rect)
        context.restoreGState()
    }
}

extension KoeAppDelegate {
    func syncStatusItemIcon(
        snapshot: HostSnapshot?,
        now: Date = Date(),
        calendar: Calendar = .current
    ) {
        let state = KoeMenuBarIconState.resolve(from: snapshot, now: now, calendar: calendar)
        applyStatusItemIconStateIfNeeded(state)
    }

    func syncStatusItemIconFromStore(now: Date = Date(), calendar: Calendar = .current) {
        guard let store else {
            applyStatusItemIconStateIfNeeded(.idle)
            return
        }
        store.reconcileMenuSlicesIfNeeded()
        let state = KoeMenuBarIconState.resolve(
            activeCapture: store.activeCapture,
            device: store.device,
            dji: store.djiSlice,
            now: now,
            calendar: calendar
        )
        applyStatusItemIconStateIfNeeded(state)
    }

    private func applyStatusItemIconStateIfNeeded(_ state: KoeMenuBarIconState) {
        guard let button = statusItem?.button else {
            renderedStatusIconState = nil
            return
        }
        guard renderedStatusIconState != state || button.image == nil else {
            return
        }
        KoeMenuBarIconRenderer.apply(state, to: button)
        renderedStatusIconState = state
    }
}
