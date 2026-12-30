import SwiftUI

/// Freeze the text and its revision together while the editor is open.
private struct WritingEdit: Identifiable {
    let writing: RecordingWritingSnapshot
    var id: String { writing.recordId }
}

public struct RecordingWritingView: View {
    let writing: RecordingWritingSnapshot
    let detail: RecordDetailSnapshot
    let store: HostSessionStore
    let jump: (SegmentSnapshot) -> Void
    @State private var edit: WritingEdit?
    @State private var expanded = false

    public init(writing: RecordingWritingSnapshot, detail: RecordDetailSnapshot,
                store: HostSessionStore, jump: @escaping (SegmentSnapshot) -> Void) {
        self.writing = writing
        self.detail = detail
        self.store = store
        self.jump = jump
    }

    public var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack {
                Text("整理稿").font(.title3.weight(.semibold)).accessibilityAddTraits(.isHeader)
                Spacer()
                Button {
                    edit = WritingEdit(writing: writing)
                } label: {
                    Label("编辑", systemImage: "pencil")
                        .frame(minHeight: writingControlHeight)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.borderless)
                .foregroundStyle(.tint)
                .disabled(detail.archived || detail.isProcessing)
                .accessibilityLabel("编辑整理稿")
                .accessibilityIdentifier("record-writing-edit")
            }
            if writing.edited || writing.stale {
                Text([writing.edited ? "已编辑" : nil, writing.stale ? "原文已更新" : nil]
                    .compactMap { $0 }.joined(separator: " · "))
                    .font(.footnote).foregroundStyle(.primary.opacity(0.75))
            }
            let paragraphs = writing.visibleParagraphs
            let folded = paragraphs.count > 2 || writing.text.utf8.count > 600
            if folded && !expanded {
                Text(writing.text.prefix(600)).lineLimit(3).lineSpacing(5)
            } else {
                WritingParagraphs(text: writing.text, paragraphs: paragraphs, detail: detail, jump: jump)
            }
            if folded {
                Button {
                    expanded.toggle()
                } label: {
                    Label(expanded ? "收起全文" : "展开全文", systemImage: expanded ? "chevron.up" : "chevron.down")
                        .frame(minHeight: writingControlHeight)
                        .contentShape(Rectangle())
                }
                .accessibilityIdentifier("record-writing-expand")
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .sheet(item: $edit) { item in
            RecordingWritingEditor(writing: item.writing, store: store)
        }
    }
}

struct RecordingWritingEditor: View {
    let writing: RecordingWritingSnapshot
    let store: HostSessionStore
    @Environment(\.dismiss) private var dismiss
    @State private var text: String
    @State private var error: String?
    @State private var confirmCancel = false

    init(writing: RecordingWritingSnapshot, store: HostSessionStore) {
        self.writing = writing
        self.store = store
        _text = State(initialValue: writing.text)
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack {
                Text("编辑整理稿").font(.headline)
                Spacer()
                Button("取消") {
                    if text == writing.text { dismiss() } else { confirmCancel = true }
                }
                .keyboardShortcut(.cancelAction)
                .confirmationDialog("放弃未保存的修改？", isPresented: $confirmCancel) {
                    Button("放弃修改", role: .destructive) { dismiss() }
                    Button("继续编辑", role: .cancel) {}
                }
                Button("保存") {
                    guard let command = writing.editCommand(text) else { return }
                    error = store.sendReturningError(command)
                    if error == nil { dismiss() }
                }
                .buttonStyle(.borderedProminent)
                .keyboardShortcut("s", modifiers: .command)
                .disabled(text == writing.text || writing.editCommand(text) == nil)
                .accessibilityIdentifier("record-writing-save")
            }
            .frame(minHeight: writingControlHeight)
            #if os(iOS)
            .controlSize(.large)
            #endif
            Text("下次整理时，AI 不会覆盖你保存的内容。")
                .font(.footnote).foregroundStyle(.primary.opacity(0.75))
            TextEditor(text: $text)
                .font(.body)
                .lineSpacing(5)
                .accessibilityLabel("整理稿正文")
                .accessibilityIdentifier("record-writing-text")
            if let error {
                Text(error).font(.callout).foregroundStyle(.red).textSelection(.enabled)
            }
        }
        .padding(20)
        .interactiveDismissDisabled(text != writing.text)
        #if os(macOS)
        .frame(minWidth: 460, idealWidth: 600, minHeight: 360, idealHeight: 480)
        #endif
    }
}

struct WritingParagraphs: View {
    let text: String
    let paragraphs: [RecordingWritingSnapshot.Paragraph]
    let detail: RecordDetailSnapshot
    let jump: (SegmentSnapshot) -> Void

    var body: some View {
        if paragraphs.isEmpty {
            Text(text).lineSpacing(5).textSelection(.enabled)
        } else {
            LazyVStack(alignment: .leading, spacing: 14) {
                ForEach(paragraphs.indices, id: \.self) { index in
                    VStack(alignment: .leading, spacing: 6) {
                        Text(paragraphs[index].text).lineSpacing(5).textSelection(.enabled)
                        WritingCitations(ids: paragraphs[index].citations, detail: detail, jump: jump)
                    }
                }
            }
        }
    }
}

struct WritingCitations: View {
    let ids: [String]
    let detail: RecordDetailSnapshot
    let jump: (SegmentSnapshot) -> Void

    @ScaledMetric(relativeTo: .callout) private var citationWidth: CGFloat = 200

    var body: some View {
        if !ids.isEmpty {
            let column = GridItem(.adaptive(minimum: citationWidth), alignment: .leading)
            LazyVGrid(columns: [column], alignment: .leading, spacing: 4) {
                ForEach(ids.indices, id: \.self) { index in
                    if let segment = detail.segments.first(where: { $0.id == ids[index] }) {
                        Button {
                            jump(segment)
                        } label: {
                            Text(segment.citationLabel)
                                .fixedSize(horizontal: false, vertical: true)
                                .frame(minWidth: writingControlHeight, minHeight: writingControlHeight)
                                .contentShape(Rectangle())
                        }
                        .buttonStyle(.borderless)
                        .foregroundStyle(.tint)
                        .font(.callout.monospacedDigit())
                        .accessibilityLabel("查看原文 \(segment.citationLabel)")
                        .accessibilityIdentifier("record-writing-citation-\(segment.id)")
                        .help(segment.text)
                    }
                }
            }
        }
    }
}

#if os(iOS)
let writingControlHeight: CGFloat = 44
#else
let writingControlHeight: CGFloat = 24
#endif
