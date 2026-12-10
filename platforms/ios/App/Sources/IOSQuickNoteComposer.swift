import KoeAppleCore
import SwiftUI

struct IOSQuickNoteComposer: View {
    let store: HostSessionStore
    @State private var quickNoteDraft = ""
    @FocusState private var isQuickNoteFocused: Bool

    var body: some View {
        IOSCard {
            VStack(alignment: .leading, spacing: 10) {
                HStack(spacing: 6) {
                    Image(systemName: "square.and.pencil")
                        .font(IOSFonts.subheadlineSemibold)
                        .foregroundStyle(IOSColors.brand)
                    Text("快速文字闪记")
                        .font(IOSFonts.subheadlineSemibold)
                        .foregroundStyle(IOSColors.textPrimary)
                    Spacer()
                }

                HStack(spacing: 8) {
                    TextField("快速记下一段想法…", text: $quickNoteDraft)
                        .font(IOSFonts.subheadline)
                        .foregroundStyle(IOSColors.textPrimary)
                        .padding(.horizontal, 12)
                        .frame(minHeight: 44)
                        .background(IOSColors.bgSubtle, in: RoundedRectangle(cornerRadius: IOSRadii.control))
                        .overlay(
                            RoundedRectangle(cornerRadius: IOSRadii.control)
                                .stroke(IOSColors.border, lineWidth: 1)
                        )
                        .submitLabel(.done)
                        .focused($isQuickNoteFocused)
                        .accessibilityIdentifier("quick-note-input")
                        .onSubmit {
                            submitQuickNote()
                        }

                    IOSPrimaryButton("保存闪记", isPrimary: true, minimumHeight: 44) {
                        submitQuickNote()
                    }
                    .disabled(quickNoteDraft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                    .accessibilityIdentifier("quick-note-submit")
                }
            }
        }
    }

    private func submitQuickNote() {
        isQuickNoteFocused = false
        IOSTodayView.submitQuickNote(draft: &quickNoteDraft, store: store)
    }
}
