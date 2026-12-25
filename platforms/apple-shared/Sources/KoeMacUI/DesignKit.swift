import AppKit
import SwiftUI

public enum AppColors {
    public static let accent = adaptive(light: 0x18191D, dark: 0xF2F3F6)
    public static let onAccent = adaptive(light: 0xFFFFFF, dark: 0x131417)
    public static let accentSoft = adaptive(light: 0xE8E9EF, dark: 0x2B2D36)
    public static let brandLive = Color(hex: 0xFF5A36)
    public static let brandAccent = adaptive(light: 0xCE3617, dark: 0xFF5A36)
    public static let surface0 = adaptive(light: 0xF7F7F9, dark: 0x131417)
    public static let surface1 = adaptive(light: 0xFFFFFF, dark: 0x1B1C21)
    public static let surfaceElevated = adaptive(light: 0xFFFFFF, dark: 0x24252D)
    public static let bgPanel = adaptive(light: 0xF1F1F5, dark: 0x17181D)
    public static let bgSubtle = adaptive(light: 0xECECF1, dark: 0x24262E)
    public static let hoverFill = adaptive(light: 0xE5E6ED, dark: 0x2D2F3A)
    public static let border = adaptive(light: 0xE1E1E8, dark: 0x2D2F39)
    public static let textPrimary = adaptive(light: 0x18191D, dark: 0xF2F3F6)
    public static let textSecondary = adaptive(light: 0x52545E, dark: 0xB2B5C0)
    public static let textMuted = adaptive(light: 0x71737E, dark: 0x8B8E9B)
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
    public static let cardOuter: CGFloat = 10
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
        let corner = size * 0.25
        let barW = max(1.5, size * 0.088)
        let ringSize = size * 0.62
        ZStack {
            RoundedRectangle(cornerRadius: corner, style: .continuous)
                .fill(Color(hex: 0x1A1B1F))
            Circle()
                .trim(from: 0.47, to: 0.83)
                .stroke(Color.white.opacity(0.95), style: StrokeStyle(lineWidth: barW, lineCap: .round))
                .frame(width: ringSize, height: ringSize)
            Circle()
                .trim(from: 0.09, to: 0.40)
                .stroke(Color.white.opacity(0.42), style: StrokeStyle(lineWidth: barW, lineCap: .round))
                .frame(width: ringSize, height: ringSize)
            HStack(spacing: max(1.2, size * 0.04)) {
                Capsule().fill(Color.white.opacity(0.96)).frame(width: barW, height: size * 0.19)
                Capsule().fill(Color.white.opacity(0.96)).frame(width: barW, height: size * 0.34)
                Capsule().fill(Color.white.opacity(0.96)).frame(width: barW, height: size * 0.24)
            }
            Circle()
                .fill(AppColors.brandLive)
                .frame(width: max(3.0, size * 0.175), height: max(3.0, size * 0.175))
                .offset(x: ringSize * 0.48, y: -ringSize * 0.14)
        }
        .frame(width: size, height: size)
        .accessibilityHidden(true)
    }
}

struct KoeSidebarVisualEffect: NSViewRepresentable {
    func makeNSView(context: Context) -> NSVisualEffectView {
        let view = NSVisualEffectView()
        view.material = .sidebar
        view.blendingMode = .behindWindow
        view.state = .followsWindowActiveState
        return view
    }

    func updateNSView(_ nsView: NSVisualEffectView, context: Context) {}
}

struct KoeSegmentedOption<Value: Hashable>: Identifiable {
    let value: Value
    let title: String
    var id: Value { value }
}

struct KoeSegmentedControl<Value: Hashable>: View {
    @Environment(\.colorScheme) private var colorScheme
    @Binding var selection: Value
    let options: [KoeSegmentedOption<Value>]

    var body: some View {
        HStack(spacing: 2) {
            ForEach(options) { option in
                let active = selection == option.value
                Button {
                    guard selection != option.value else { return }
                    withAnimation(.easeOut(duration: 0.14)) {
                        selection = option.value
                    }
                } label: {
                    Text(option.title)
                        .font(.system(size: AppFontSizes.xs, weight: active ? .semibold : .medium))
                        .foregroundStyle(active ? AppColors.textPrimary : AppColors.textSecondary)
                        .lineLimit(1)
                        .padding(.horizontal, 12)
                        .frame(minHeight: 26)
                        .background {
                            if active {
                                RoundedRectangle(cornerRadius: AppRadii.control, style: .continuous)
                                    .fill(AppColors.surfaceElevated)
                                    .overlay(
                                        RoundedRectangle(cornerRadius: AppRadii.control, style: .continuous)
                                            .stroke(AppColors.border.opacity(colorScheme == .dark ? 0.85 : 0.75), lineWidth: 0.5)
                                    )
                                    .shadow(color: Color.black.opacity(colorScheme == .dark ? 0.25 : 0.06), radius: 1.5, x: 0, y: 0.5)
                            }
                        }
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .focusEffectDisabled()
                .accessibilityValue(active ? "selected" : "unselected")
            }
        }
        .padding(3)
        .background(
            RoundedRectangle(cornerRadius: AppRadii.cardInner, style: .continuous)
                .fill(AppColors.bgSubtle)
        )
        .overlay(
            RoundedRectangle(cornerRadius: AppRadii.cardInner, style: .continuous)
                .stroke(AppColors.border.opacity(0.65), lineWidth: 0.5)
        )
        .fixedSize()
        .accessibilityElement(children: .contain)
    }
}

struct KoeHairlineDivider: View {
    var leadingInset: CGFloat = 0
    var body: some View {
        Rectangle()
            .fill(AppColors.border.opacity(0.75))
            .frame(height: 0.5)
            .padding(.leading, leadingInset)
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
            .padding(.horizontal, 11)
            .frame(minHeight: 30)
            .background(backgroundColor, in: RoundedRectangle(cornerRadius: AppRadii.control, style: .continuous))
            .overlay(
                RoundedRectangle(cornerRadius: AppRadii.control, style: .continuous)
                    .stroke(primary ? Color.clear : borderColor.opacity(0.85), lineWidth: 0.5)
            )
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .focusEffectDisabled()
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
            .background(AppColors.surface1, in: RoundedRectangle(cornerRadius: AppRadii.cardOuter, style: .continuous))
            .overlay(RoundedRectangle(cornerRadius: AppRadii.cardOuter, style: .continuous).stroke(AppColors.border.opacity(0.8), lineWidth: 0.5))
    }
}

struct KoeBadge: View {
    @Environment(\.colorScheme) private var colorScheme
    let text: String
    var tint: Color = AppColors.accent
    init(_ text: String, tint: Color = AppColors.accent) { self.text = text; self.tint = tint }
    var body: some View {
        Text(text)
            .font(.system(size: 11, weight: .medium))
            .monospacedDigit()
            .lineLimit(1)
            .fixedSize(horizontal: true, vertical: false)
            .foregroundStyle(tint)
            .padding(.horizontal, 7)
            .padding(.vertical, 2.5)
            .background(
                tint.opacity(colorScheme == .dark ? 0.15 : 0.08),
                in: RoundedRectangle(cornerRadius: 5, style: .continuous)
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
                isHovered && isEnabled ? AppColors.hoverFill : AppColors.bgSubtle.opacity(0.75),
                in: RoundedRectangle(cornerRadius: AppRadii.control, style: .continuous)
            )
            .overlay(RoundedRectangle(cornerRadius: AppRadii.control, style: .continuous).stroke(AppColors.border.opacity(0.75), lineWidth: 0.5))
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .focusEffectDisabled()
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
    var subtitle: String?
    var body: some View {
        VStack(alignment: .leading, spacing: AppSpacing.xs) {
            Text(title)
                .font(.system(size: AppFontSizes.lg, weight: .semibold))
                .foregroundStyle(AppColors.textPrimary)
            if let subtitle, !subtitle.isEmpty {
                Text(subtitle)
                    .font(.system(size: AppFontSizes.sm))
                    .foregroundStyle(AppColors.textSecondary)
            }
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
