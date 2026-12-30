import SwiftUI

/// A sheet must keep the draft and source mapping it actually displayed, even
/// when the host subsequently publishes a newer generation for the same note.
public struct RecordingReviewPreview: Identifiable {
    public let detail: RecordDetailSnapshot
    let writing: RecordingWritingSnapshot
    let review: RecordingWritingSnapshot.Review
    public var id: UInt64 { review.draftId }

    public init?(_ detail: RecordDetailSnapshot) {
        guard let writing = detail.writing, let review = writing.review else { return nil }
        self.detail = detail
        self.writing = writing
        self.review = review
    }
}

public struct RecordingReviewSheet: View {
    let preview: RecordingReviewPreview
    let store: HostSessionStore
    let jump: (SegmentSnapshot) -> Void
    @Environment(\.dismiss) private var dismiss
    @State private var selection = Set<String>()
    @State private var confirmDiscard = false
    @State private var error: String?

    public init(preview: RecordingReviewPreview, store: HostSessionStore, jump: @escaping (SegmentSnapshot) -> Void) {
        self.preview = preview
        self.store = store
        self.jump = jump
    }

    public var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack {
                Text("复核新稿").font(.title3.weight(.semibold)).accessibilityAddTraits(.isHeader)
                Spacer()
                Button("稍后再看") { dismiss() }
                    .keyboardShortcut(.cancelAction)
                    .accessibilityIdentifier("record-review-later")
            }
            .frame(minHeight: writingControlHeight)
            #if os(iOS)
            .controlSize(.large)
            #endif
            .padding(.horizontal, 20)
            .padding(.vertical, 12)
            Divider()
            ScrollView {
                LazyVStack(alignment: .leading, spacing: 16) {
                    if preview.writing.edited {
                        Label("你编辑过的整理稿会保留。采用新稿只会更新 AI 纪要和选中的事项。", systemImage: "pencil")
                            .font(.callout)
                    }
                    comparison
                    if !preview.review.changes.isEmpty {
                        Divider()
                        changeList
                    }
                }
                .padding(20)
            }
            Divider()
            if let error {
                Text(error).font(.callout).foregroundStyle(.red).textSelection(.enabled)
                    .padding(.horizontal, 20).padding(.top, 8)
            }
            HStack {
                Button("放弃新稿", role: .destructive) { confirmDiscard = true }
                    .accessibilityIdentifier("record-review-discard")
                    .confirmationDialog("放弃这次整理的新稿？", isPresented: $confirmDiscard) {
                        Button("放弃新稿", role: .destructive) { submit(accept: false) }
                        Button("取消", role: .cancel) {}
                    }
                Spacer()
                Button("采用新稿") { submit(accept: true) }
                    .buttonStyle(.borderedProminent)
                    .accessibilityIdentifier("record-review-accept")
            }
            .frame(minHeight: writingControlHeight)
            #if os(iOS)
            .controlSize(.large)
            #endif
            .padding(.horizontal, 20)
            .padding(.vertical, 12)
        }
        #if os(macOS)
        .frame(minWidth: 480, idealWidth: 620, minHeight: 420, idealHeight: 620)
        #endif
    }

    private var comparison: some View {
        let review = preview.review
        return VStack(alignment: .leading, spacing: 12) {
            Text("当前稿 · \(review.oldTitle)").font(.headline).accessibilityAddTraits(.isHeader)
            Text(review.oldText).lineSpacing(5).textSelection(.enabled)
            Divider()
            Text("新稿 · \(review.newTitle)").font(.headline).accessibilityAddTraits(.isHeader)
            WritingParagraphs(text: review.newText, paragraphs: review.paragraphs, detail: preview.detail, jump: openSource)
        }
    }

    @ViewBuilder private var changeList: some View {
        VStack(alignment: .leading, spacing: 6) {
            Text("事项变动 · 已选 \(selection.count)/\(preview.review.changes.count)")
                .font(.headline).monospacedDigit()
                .accessibilityAddTraits(.isHeader)
            Text("只应用选中的事项变动，已编辑或确认的事项会保留。")
                .font(.callout).foregroundStyle(.primary.opacity(0.75))
        }
        ForEach(preview.review.changes) { change in
            VStack(alignment: .leading, spacing: 6) {
                Toggle(isOn: selected(change.id)) {
                    VStack(alignment: .leading, spacing: 4) {
                        Text(change.label).font(.subheadline.weight(.semibold))
                        if let before = change.before {
                            if let after = change.after {
                                Text("原有　\(before)").foregroundStyle(.primary.opacity(0.75))
                                Text("改为　\(after)")
                            } else {
                                Text(before)
                            }
                        } else if let after = change.after {
                            Text(after)
                        }
                    }
                    .fixedSize(horizontal: false, vertical: true)
                }
                .frame(minHeight: writingControlHeight)
                .accessibilityIdentifier("record-review-change-\(change.id)")
                WritingCitations(ids: change.citations, detail: preview.detail, jump: openSource)
            }
            if change.id != preview.review.changes.last?.id { Divider() }
        }
    }

    private func selected(_ id: String) -> Binding<Bool> {
        Binding(get: { selection.contains(id) }, set: { checked in
            if checked { selection.insert(id) } else { selection.remove(id) }
        })
    }

    private func submit(accept: Bool) {
        guard let command = preview.writing.reviewCommand(accept: accept, selection: selection) else { return }
        error = store.sendReturningError(command)
        if error == nil { dismiss() }
    }

    private func openSource(_ segment: SegmentSnapshot) {
        dismiss()
        jump(segment)
    }
}
