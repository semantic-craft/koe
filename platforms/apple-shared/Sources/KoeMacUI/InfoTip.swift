import SwiftUI

struct InfoTip: View {
    let text: String
    @State private var isPresented = false

    init(_ text: String) { self.text = text }

    var body: some View {
        Button {
            isPresented.toggle()
        } label: {
            Image(systemName: "questionmark.circle")
                .font(.system(size: AppFontSizes.xs))
                .foregroundStyle(AppColors.textMuted)
                .frame(width: 28, height: 28)
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityLabel("说明")
        .popover(isPresented: $isPresented) {
            Text(text)
                .font(.system(size: AppFontSizes.xs))
                .foregroundStyle(AppColors.textPrimary)
                .lineSpacing(4)
                .padding(AppSpacing.lg)
                .frame(width: 300, alignment: .leading)
                .background(AppColors.surfaceElevated)
        }
    }
}
