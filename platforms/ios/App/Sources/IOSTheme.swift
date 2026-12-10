import SwiftUI
import UIKit

enum AppFontSizes {
    static let xs: CGFloat = 12
    static let sm: CGFloat = 14
    static let md: CGFloat = 16
    static let lg: CGFloat = 22
}

enum IOSFonts {
    static let caption = Font.caption
    static let captionMedium = Font.caption.weight(.medium)
    static let captionSemibold = Font.caption.weight(.semibold)
    static let footnote = Font.footnote
    static let footnoteMedium = Font.footnote.weight(.medium)
    static let footnoteSemibold = Font.footnote.weight(.semibold)
    static let subheadline = Font.subheadline
    static let subheadlineMedium = Font.subheadline.weight(.medium)
    static let subheadlineSemibold = Font.subheadline.weight(.semibold)
    static let headline = Font.headline
    static let title3 = Font.title3.weight(.semibold)
    static let metric = Font.title3.weight(.semibold).monospacedDigit()
}

enum IOSRadii {
    static let control: CGFloat = 10
    static let controlInner: CGFloat = 6
    static let card: CGFloat = 14
    static let pill: CGFloat = 999
}

enum IOSColors {
    static let surface0 = adaptive(light: 0xF8F8FA, dark: 0x18191E)
    static let surface1 = adaptive(light: 0xFFFFFF, dark: 0x1C1D22)
    static let bgPanel = adaptive(light: 0xF5F5F7, dark: 0x131417)
    static let bgSubtle = adaptive(light: 0xEFEFF2, dark: 0x24262D)
    static let border = adaptive(light: 0xE2E2E7, dark: 0x2E3039)
    static let accent = adaptive(light: 0x1A1B1F, dark: 0xF4F4F6)
    static let onAccent = adaptive(light: 0xFFFFFF, dark: 0x131417)
    static let accentSoft = adaptive(light: 0xECECF0, dark: 0x262830)
    static let brand = adaptive(light: 0xC63415, dark: 0xFF5A36)
    static let brandSoft = adaptive(light: 0xFCECE8, dark: 0x2E1C18)
    static let live = adaptive(light: 0xFF5A36, dark: 0xFF5A36)
    static let textPrimary = adaptive(light: 0x1A1B1F, dark: 0xF4F4F6)
    static let textSecondary = adaptive(light: 0x52545E, dark: 0xB0B2BC)
    static let textMuted = adaptive(light: 0x636570, dark: 0x9093A0)
    static let success = adaptive(light: 0x237444, dark: 0x4ADE80)
    static let warning = adaptive(light: 0x8A520B, dark: 0xFBBF24)
    static let danger = adaptive(light: 0xBE3239, dark: 0xF87171)

    private static func adaptive(light: UInt32, dark: UInt32) -> Color {
        Color(uiColor: UIColor { traits in
            rgbColor(traits.userInterfaceStyle == .dark ? dark : light)
        })
    }

    private static func rgbColor(_ hex: UInt32) -> UIColor {
        UIColor(
            red: CGFloat((hex >> 16) & 0xFF) / 255.0,
            green: CGFloat((hex >> 8) & 0xFF) / 255.0,
            blue: CGFloat(hex & 0xFF) / 255.0,
            alpha: 1.0
        )
    }
}
