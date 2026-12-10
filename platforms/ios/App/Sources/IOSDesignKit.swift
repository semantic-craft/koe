import KoeAppleCore
import SwiftUI

struct IOSCard<Content: View>: View {
    private let fillsHeight: Bool
    private let borderColor: Color
    private let content: Content

    init(
        fillsHeight: Bool = false,
        borderColor: Color = IOSColors.border,
        @ViewBuilder content: () -> Content
    ) {
        self.fillsHeight = fillsHeight
        self.borderColor = borderColor
        self.content = content()
    }

    var body: some View {
        content
            .padding(16)
            .frame(
                maxWidth: .infinity,
                maxHeight: fillsHeight ? .infinity : nil,
                alignment: .topLeading
            )
            .background(IOSColors.surface1, in: RoundedRectangle(cornerRadius: IOSRadii.card))
            .overlay(
                RoundedRectangle(cornerRadius: IOSRadii.card)
                    .stroke(borderColor, lineWidth: 1)
            )
    }
}

struct IOSBadge: View {
    let text: String
    var tint: Color = IOSColors.accent

    init(_ text: String, tint: Color = IOSColors.accent) {
        self.text = text
        self.tint = tint
    }

    var body: some View {
        Text(text)
            .font(IOSFonts.captionMedium)
            .lineLimit(1)
            .fixedSize(horizontal: true, vertical: false)
            .foregroundStyle(tint)
            .padding(.horizontal, 8)
            .padding(.vertical, 4)
            .background(tint.opacity(0.14), in: Capsule())
    }
}

struct IOSFilterChip: View {
    let title: String
    let selected: Bool
    var horizontalPadding: CGFloat = 12
    let action: () -> Void

    init(
        _ title: String,
        selected: Bool,
        horizontalPadding: CGFloat = 12,
        action: @escaping () -> Void
    ) {
        self.title = title
        self.selected = selected
        self.horizontalPadding = horizontalPadding
        self.action = action
    }

    var body: some View {
        Button(action: action) {
            Text(title)
                .font(selected ? IOSFonts.footnoteSemibold : IOSFonts.footnoteMedium)
                .foregroundStyle(selected ? IOSColors.onAccent : IOSColors.textSecondary)
                .lineLimit(1)
                .padding(.horizontal, horizontalPadding)
                .frame(minHeight: 34)
                .background(selected ? IOSColors.accent : IOSColors.surface1, in: Capsule())
                .overlay(
                    Capsule()
                        .stroke(selected ? IOSColors.accent : IOSColors.border, lineWidth: 1)
                )
                .frame(minHeight: 44)
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityAddTraits(selected ? .isSelected : [])
    }
}

struct IOSMenuPillLabel: View {
    let title: String
    var systemImage: String?
    var showsChevron: Bool = true
    var active: Bool = false

    var body: some View {
        HStack(spacing: 6) {
            if let systemImage {
                Image(systemName: systemImage)
                    .foregroundStyle(active ? IOSColors.brand : IOSColors.textSecondary)
            }
            Text(title)
                .lineLimit(1)
            if showsChevron {
                Image(systemName: "chevron.down")
                    .font(IOSFonts.captionSemibold)
                    .foregroundStyle(IOSColors.textMuted)
            }
        }
        .font(IOSFonts.footnoteMedium)
        .foregroundStyle(IOSColors.textPrimary)
        .padding(.horizontal, 12)
        .frame(minHeight: 34)
        .background(active ? IOSColors.brandSoft : IOSColors.bgSubtle, in: Capsule())
        .overlay(
            Capsule()
                .stroke(active ? IOSColors.brand.opacity(0.35) : IOSColors.border, lineWidth: 1)
        )
        .frame(minHeight: 44)
        .contentShape(Rectangle())
    }
}

struct IOSInlineTextButton: View {
    @Environment(\.isEnabled) private var isEnabled
    let title: String
    var systemImage: String?
    var role: ButtonRole?
    let action: () -> Void

    init(
        _ title: String,
        systemImage: String? = nil,
        role: ButtonRole? = nil,
        action: @escaping () -> Void
    ) {
        self.title = title
        self.systemImage = systemImage
        self.role = role
        self.action = action
    }

    private var tintColor: Color {
        guard isEnabled else { return IOSColors.textMuted }
        return role == .destructive ? IOSColors.danger : IOSColors.brand
    }

    var body: some View {
        Button(role: role, action: action) {
            HStack(spacing: 5) {
                if let systemImage {
                    Image(systemName: systemImage)
                }
                Text(title)
                    .lineLimit(1)
            }
            .font(IOSFonts.footnoteMedium)
            .foregroundStyle(tintColor)
            .padding(.horizontal, 10)
            .frame(minHeight: 32)
            .background(
                (role == .destructive ? IOSColors.danger : IOSColors.brand).opacity(isEnabled ? 0.08 : 0.04),
                in: RoundedRectangle(cornerRadius: IOSRadii.control)
            )
            .frame(minWidth: 44, minHeight: 44)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
    }
}

struct IOSPrimaryButton: View {
    @Environment(\.isEnabled) private var isEnabled
    let title: String
    var systemImage: String?
    var isPrimary: Bool = true
    var trailingImage: Bool = false
    var fillsWidth: Bool = false
    let action: () -> Void
    let minimumHeight: CGFloat

    init(
        _ title: String,
        systemImage: String? = nil,
        isPrimary: Bool = true,
        trailingImage: Bool = false,
        fillsWidth: Bool = false,
        minimumHeight: CGFloat = 38,
        action: @escaping () -> Void
    ) {
        self.title = title
        self.systemImage = systemImage
        self.isPrimary = isPrimary
        self.trailingImage = trailingImage
        self.fillsWidth = fillsWidth
        self.minimumHeight = minimumHeight
        self.action = action
    }

    private var foregroundColor: Color {
        guard isEnabled else { return IOSColors.textMuted }
        return isPrimary ? IOSColors.onAccent : IOSColors.textPrimary
    }

    private var backgroundColor: Color {
        guard isEnabled else { return IOSColors.bgSubtle }
        return isPrimary ? IOSColors.accent : IOSColors.bgSubtle
    }

    private var borderColor: Color {
        guard isEnabled else { return IOSColors.border }
        return isPrimary ? IOSColors.accent : IOSColors.border
    }

    var body: some View {
        Button(action: action) {
            HStack(spacing: 6) {
                if let systemImage, !trailingImage {
                    Image(systemName: systemImage)
                }
                Text(title)
                    .lineLimit(1)
                if let systemImage, trailingImage {
                    Image(systemName: systemImage)
                }
            }
            .font(IOSFonts.footnoteSemibold)
            .foregroundStyle(foregroundColor)
            .padding(.horizontal, 12)
            .frame(maxWidth: fillsWidth ? .infinity : nil, minHeight: minimumHeight)
            .background(
                backgroundColor,
                in: RoundedRectangle(cornerRadius: IOSRadii.control)
            )
            .overlay(
                RoundedRectangle(cornerRadius: IOSRadii.control)
                    .stroke(borderColor, lineWidth: 1)
            )
            .frame(minWidth: 44, maxWidth: fillsWidth ? .infinity : nil, minHeight: max(44, minimumHeight))
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityLabel(title)
    }
}

struct IOSInfoTip: View {
    let title: String
    let message: String
    @State private var isPresented = false

    init(_ message: String, title: String = "说明") {
        self.title = title
        self.message = message
    }

    var body: some View {
        Button {
            isPresented.toggle()
        } label: {
            Image(systemName: "info.circle")
                .font(IOSFonts.subheadline)
                .foregroundStyle(IOSColors.textMuted)
                .frame(minWidth: 44, minHeight: 44)
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityLabel(title)
        .popover(isPresented: $isPresented) {
            VStack(alignment: .leading, spacing: 8) {
                Text(title)
                    .font(IOSFonts.subheadlineSemibold)
                    .foregroundStyle(IOSColors.textPrimary)
                Text(message)
                    .font(IOSFonts.footnote)
                    .foregroundStyle(IOSColors.textSecondary)
                    .fixedSize(horizontal: false, vertical: true)
            }
            .padding(16)
            .frame(maxWidth: 280, alignment: .leading)
            .presentationCompactAdaptation(.popover)
        }
    }
}

private struct IOSViewportHeight: EnvironmentKey {
    static let defaultValue: CGFloat = 0
}

extension EnvironmentValues {
    var iosViewportHeight: CGFloat {
        get { self[IOSViewportHeight.self] }
        set { self[IOSViewportHeight.self] = newValue }
    }
}

struct IOSContentHuggingSheet<Content: View>: View {
    private let minHeight: CGFloat
    private let maxHeight: CGFloat
    private let content: Content
    @Environment(\.iosViewportHeight) private var viewportHeight
    @State private var measuredHeight: CGFloat = 320

    init(
        minHeight: CGFloat = 220,
        maxHeight: CGFloat = 640,
        @ViewBuilder content: () -> Content
    ) {
        self.minHeight = minHeight
        self.maxHeight = maxHeight
        self.content = content()
    }

    var body: some View {
        ScrollView {
            content
                .frame(maxWidth: .infinity, alignment: .leading)
                .onGeometryChange(for: CGFloat.self) { proxy in
                    proxy.size.height
                } action: { newHeight in
                    let clamped = min(max(newHeight + 8, minHeight), maxHeight)
                    if abs(clamped - measuredHeight) > 1 {
                        measuredHeight = clamped
                    }
                }
        }
        .scrollBounceBehavior(.basedOnSize)
        .background(IOSColors.surface0)
        .presentationDetents(viewportHeight > 0 ? [.height(min(measuredHeight, viewportHeight * 0.9)), .large] : [.large])
        .presentationCornerRadius(20)
        .presentationDragIndicator(.visible)
        .tint(IOSColors.brand)
    }
}

struct IOSChromeSurfaceModifier: ViewModifier {
    let fallbackColor: Color

    func body(content: Content) -> some View {
        if #available(iOS 26, *) {
            content.background(.regularMaterial)
        } else {
            content.background(fallbackColor)
        }
    }
}

extension View {
    func iosChromeSurface(_ fallbackColor: Color = IOSColors.surface0) -> some View {
        modifier(IOSChromeSurfaceModifier(fallbackColor: fallbackColor))
    }
}

struct IOSSourceLink: View {
    let source: SourceSnapshot
    let action: () -> Void

    var body: some View {
        Button(action: action) {
            HStack(spacing: 6) {
                Image(systemName: "arrow.up.right")
                    .foregroundStyle(IOSColors.brand)
                Text(source.title)
                    .foregroundStyle(IOSColors.textPrimary)
                    .lineLimit(1)
                Text(TimeLabel.duration(source.startMs))
                    .foregroundStyle(IOSColors.textMuted)
                    .monospacedDigit()
            }
            .font(IOSFonts.captionMedium)
            .padding(.horizontal, 10)
            .frame(minHeight: 32)
            .background(IOSColors.bgSubtle, in: RoundedRectangle(cornerRadius: IOSRadii.control))
            .overlay(
                RoundedRectangle(cornerRadius: IOSRadii.control)
                    .stroke(IOSColors.border, lineWidth: 1)
            )
            .frame(minHeight: 44)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityLabel("跳转来源 \(source.title)")
    }
}

struct IOSEmptyState: View {
    let icon: String
    let title: String
    let detail: String

    var body: some View {
        VStack(spacing: 10) {
            Image(systemName: icon)
                .font(IOSFonts.title3)
                .foregroundStyle(IOSColors.brand)
            Text(title)
                .font(IOSFonts.headline)
                .foregroundStyle(IOSColors.textPrimary)
            Text(detail)
                .font(IOSFonts.footnote)
                .foregroundStyle(IOSColors.textMuted)
                .multilineTextAlignment(.center)
                .fixedSize(horizontal: false, vertical: true)
        }
        .frame(maxWidth: .infinity)
        .padding(.vertical, 32)
        .padding(.horizontal, 20)
    }
}
