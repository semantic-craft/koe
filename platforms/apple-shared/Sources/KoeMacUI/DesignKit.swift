import AppKit
import SwiftUI

public enum AppColors {
    public static let accent = adaptive(light: 0x1A1B1F, dark: 0xF2F3F6)
    public static let onAccent = adaptive(light: 0xFFFFFF, dark: 0x131417)
    public static let accentSoft = adaptive(light: 0xE6E7EC, dark: 0x2B2D36)
    public static let brandLive = Color(hex: 0xFF5A36)
    public static let brandAccent = adaptive(light: 0xCE3617, dark: 0xFF5A36)
    public static let surface0 = adaptive(light: 0xF5F5F7, dark: 0x131417)
    public static let surface1 = adaptive(light: 0xFFFFFF, dark: 0x1C1D22)
    public static let surfaceElevated = adaptive(light: 0xFFFFFF, dark: 0x22232A)
    public static let bgPanel = adaptive(light: 0xEFEFF3, dark: 0x18191E)
    public static let bgSubtle = adaptive(light: 0xEAEAF0, dark: 0x252730)
    public static let hoverFill = adaptive(light: 0xE4E5EC, dark: 0x2C2E38)
    public static let border = adaptive(light: 0xDCDCE3, dark: 0x2E303A)
    public static let textPrimary = adaptive(light: 0x1A1B1F, dark: 0xF2F3F6)
    public static let textSecondary = adaptive(light: 0x4E5058, dark: 0xB2B5C0)
    public static let textMuted = adaptive(light: 0x646670, dark: 0x8E919E)
    public static let disabledBg = adaptive(light: 0xE8E8EE, dark: 0x22242C)
    public static let disabledText = adaptive(light: 0x72747E, dark: 0x848896)
    public static let success = adaptive(light: 0x1F6E43, dark: 0x4ADE80)
    public static let warning = adaptive(light: 0x8F570C, dark: 0xFBBF24)
    public static let danger = adaptive(light: 0xB8343A, dark: 0xF87171)
    public static let info = adaptive(light: 0x2B5EA8, dark: 0x60A5FA)

    private static func adaptive(light: UInt32, dark: UInt32) -> Color {
        Color(nsColor: NSColor(name: nil) { appearance in
            let isDark = appearance.bestMatch(from: [.darkAqua, .aqua]) == .darkAqua
            return nsRGB(isDark ? dark : light)
        })
    }

    private static func nsRGB(_ hex: UInt32) -> NSColor {
        NSColor(
            srgbRed: CGFloat((hex >> 16) & 0xFF) / 255.0,
            green: CGFloat((hex >> 8) & 0xFF) / 255.0,
            blue: CGFloat(hex & 0xFF) / 255.0,
            alpha: 1.0
        )
    }
}

extension Color {
    init(hex: UInt32) {
        self.init(
            red: Double((hex >> 16) & 255) / 255,
            green: Double((hex >> 8) & 255) / 255,
            blue: Double(hex & 255) / 255
        )
    }
}

public enum AppFontSizes {
    public static let xs: CGFloat = 12
    public static let sm: CGFloat = 14
    public static let md: CGFloat = 16
    public static let lg: CGFloat = 22
}

public enum AppRadii {
    public static let control: CGFloat = 6
    public static let cardInner: CGFloat = 8
    public static let cardOuter: CGFloat = 12
}

public enum AppSpacing {
    public static let xs: CGFloat = 4
    public static let sm: CGFloat = 8
    public static let md: CGFloat = 12
    public static let lg: CGFloat = 16
    public static let xl: CGFloat = 20
    public static let page: CGFloat = 24
}

public struct KoeDayringMark: View {
    public let size: CGFloat

    public init(size: CGFloat = 28) {
        self.size = size
    }

    public var body: some View {
        Canvas { context, canvasSize in
            let s = min(canvasSize.width, canvasSize.height)
            let center = CGPoint(x: s / 2.0, y: s / 2.0)
            let radius = s * 0.31
            let strokeWidth = max(1.5, s * 0.082)

            let bgRect = CGRect(origin: .zero, size: canvasSize)
            let bgPath = Path(roundedRect: bgRect, cornerRadius: s * 0.25)
            context.fill(bgPath, with: .color(Color(hex: 0x1A1B1F)))

            var upperArc = Path()
            upperArc.addArc(
                center: center,
                radius: radius,
                startAngle: .degrees(170),
                endAngle: .degrees(298),
                clockwise: false
            )
            context.stroke(
                upperArc,
                with: .color(.white.opacity(0.95)),
                style: StrokeStyle(lineWidth: strokeWidth, lineCap: .round)
            )

            var lowerArc = Path()
            lowerArc.addArc(
                center: center,
                radius: radius,
                startAngle: .degrees(34),
                endAngle: .degrees(144),
                clockwise: false
            )
            context.stroke(
                lowerArc,
                with: .color(.white.opacity(0.42)),
                style: StrokeStyle(lineWidth: strokeWidth, lineCap: .round)
            )

            let pillW = max(1.5, s * 0.082)
            let pillR = pillW / 2.0
            let offsets: [(CGFloat, CGFloat)] = [
                (-s * 0.125, s * 0.19),
                (0, s * 0.34),
                (s * 0.125, s * 0.24),
            ]
            for (dx, height) in offsets {
                let rect = CGRect(
                    x: center.x + dx - pillW / 2.0,
                    y: center.y - height / 2.0,
                    width: pillW,
                    height: height
                )
                context.fill(
                    Path(roundedRect: rect, cornerRadius: pillR),
                    with: .color(.white.opacity(0.96))
                )
            }

            let beadAngle = CGFloat(344.0) * .pi / 180.0
            let beadCenter = CGPoint(
                x: center.x + radius * cos(beadAngle),
                y: center.y + radius * sin(beadAngle)
            )
            let beadRadius = max(1.6, s * 0.088)
            let beadRect = CGRect(
                x: beadCenter.x - beadRadius,
                y: beadCenter.y - beadRadius,
                width: beadRadius * 2.0,
                height: beadRadius * 2.0
            )
            context.fill(Path(ellipseIn: beadRect), with: .color(AppColors.brandLive))
        }
        .frame(width: size, height: size)
        .accessibilityHidden(true)
    }
}

public struct KoeActionButton: View {
    @Environment(\.isEnabled) private var isEnabled
    @State private var isHovered = false
    private let title: String
    private let icon: String?
    private let primary: Bool
    private let destructive: Bool
    private let action: () -> Void

    public init(
        _ title: String,
        systemImage: String? = nil,
        isPrimary: Bool = false,
        isDestructive: Bool = false,
        action: @escaping () -> Void
    ) {
        self.title = title
        icon = systemImage
        primary = isPrimary
        destructive = isDestructive
        self.action = action
    }

    private var foregroundColor: Color {
        guard isEnabled else { return AppColors.disabledText }
        if primary { return AppColors.onAccent }
        if destructive { return AppColors.danger }
        return AppColors.textPrimary
    }

    private var backgroundColor: Color {
        guard isEnabled else { return AppColors.disabledBg }
        if primary { return isHovered ? AppColors.accent.opacity(0.88) : AppColors.accent }
        if destructive { return isHovered ? AppColors.danger.opacity(0.14) : AppColors.danger.opacity(0.08) }
        return isHovered ? AppColors.hoverFill : AppColors.bgSubtle
    }

    private var borderColor: Color {
        guard isEnabled else { return AppColors.border }
        if primary { return AppColors.accent }
        if destructive { return AppColors.danger.opacity(0.35) }
        return AppColors.border
    }

    public var body: some View {
        Button(action: action) {
            HStack(spacing: 6) {
                if let icon { Image(systemName: icon) }
                Text(title)
                    .lineLimit(1)
            }
            .font(.system(size: AppFontSizes.xs, weight: .medium))
            .foregroundStyle(foregroundColor)
            .fixedSize(horizontal: true, vertical: false)
            .padding(.horizontal, 12)
            .frame(minHeight: 32)
            .background(backgroundColor, in: RoundedRectangle(cornerRadius: AppRadii.control))
            .overlay(RoundedRectangle(cornerRadius: AppRadii.control).stroke(borderColor))
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .onHover { hovering in isHovered = hovering }
        .accessibilityLabel(title)
    }
}

public struct KoeCard<Content: View>: View {
    private let content: Content
    public init(@ViewBuilder content: () -> Content) { self.content = content() }
    public var body: some View {
        content
            .padding(AppSpacing.lg)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(AppColors.surface1, in: RoundedRectangle(cornerRadius: AppRadii.cardOuter))
            .overlay(RoundedRectangle(cornerRadius: AppRadii.cardOuter).stroke(AppColors.border))
    }
}

struct KoeBadge: View {
    @Environment(\.colorScheme) private var colorScheme
    let text: String
    var tint: Color = AppColors.accent
    init(_ text: String, tint: Color = AppColors.accent) { self.text = text; self.tint = tint }
    var body: some View {
        Text(text)
            .font(.system(size: AppFontSizes.xs, weight: .medium))
            .monospacedDigit()
            .lineLimit(1)
            .fixedSize(horizontal: true, vertical: false)
            .foregroundStyle(tint)
            .padding(.horizontal, 8)
            .padding(.vertical, 3)
            .background(
                tint.opacity(colorScheme == .dark ? 0.16 : 0.10),
                in: RoundedRectangle(cornerRadius: AppRadii.control)
            )
    }
}

struct KoeInlineActionButton: View {
    @Environment(\.isEnabled) private var isEnabled
    @State private var isHovered = false
    let title: String
    var icon: String?
    var trailingIcon: String?
    var tint: Color = AppColors.textPrimary
    let action: () -> Void

    var body: some View {
        Button(action: action) {
            HStack(spacing: 4) {
                if let icon { Image(systemName: icon) }
                Text(title).lineLimit(1)
                if let trailingIcon { Image(systemName: trailingIcon) }
            }
            .font(.system(size: AppFontSizes.xs, weight: .medium))
            .foregroundStyle(isEnabled ? tint : AppColors.disabledText)
            .fixedSize(horizontal: true, vertical: false)
            .padding(.horizontal, 8)
            .frame(minHeight: 26)
            .background(
                isHovered && isEnabled ? AppColors.hoverFill : AppColors.bgSubtle,
                in: RoundedRectangle(cornerRadius: AppRadii.control)
            )
            .overlay(RoundedRectangle(cornerRadius: AppRadii.control).stroke(AppColors.border))
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .onHover { hovering in isHovered = hovering }
        .accessibilityLabel(title)
    }
}

struct EmptyState: View {
    let icon: String
    let title: String
    let detail: String
    var body: some View {
        VStack(alignment: .center, spacing: AppSpacing.md) {
            Image(systemName: icon)
                .font(.system(size: AppFontSizes.lg))
                .foregroundStyle(AppColors.textSecondary)
            Text(title)
                .font(.system(size: AppFontSizes.md, weight: .medium))
                .foregroundStyle(AppColors.textPrimary)
            Text(detail)
                .font(.system(size: AppFontSizes.sm))
                .foregroundStyle(AppColors.textMuted)
                .multilineTextAlignment(.center)
                .frame(maxWidth: 370)
        }
        .frame(maxWidth: .infinity)
        .padding(.vertical, 40)
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier(KoeAccessibilityID.Common.emptyState)
    }
}

struct PageHeading: View {
    let title: String
    let subtitle: String
    var body: some View {
        VStack(alignment: .leading, spacing: AppSpacing.xs) {
            Text(title)
                .font(.system(size: AppFontSizes.lg, weight: .semibold))
                .foregroundStyle(AppColors.textPrimary)
            Text(subtitle)
                .font(.system(size: AppFontSizes.sm))
                .foregroundStyle(AppColors.textSecondary)
        }
    }
}

struct SourceLink: View {
    @State private var isHovered = false
    let source: SourceSnapshot
    let store: HostSessionStore
    var onOpen: (() -> Void)?

    var body: some View {
        Button {
            if let onOpen {
                onOpen()
            } else {
                store.send(.openSource(recordId: source.recordId, segmentId: source.segmentId))
            }
        } label: {
            HStack(spacing: 5) {
                Image(systemName: "arrow.up.right")
                    .font(.system(size: 11, weight: .medium))
                Text(source.title).lineLimit(1)
                Text(TimeLabel.duration(source.startMs)).monospacedDigit()
            }
            .font(.system(size: AppFontSizes.xs, weight: .medium))
            .foregroundStyle(isHovered ? AppColors.brandAccent : AppColors.textSecondary)
            .padding(.horizontal, 6)
            .frame(minHeight: 28, alignment: .leading)
            .background(
                isHovered ? AppColors.bgSubtle : Color.clear,
                in: RoundedRectangle(cornerRadius: AppRadii.control)
            )
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .onHover { hovering in isHovered = hovering }
        .help(source.quote)
        .accessibilityIdentifier(
            KoeAccessibilityID.Common.sourceLink(recordId: source.recordId, segmentId: source.segmentId)
        )
    }
}
