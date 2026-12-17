import KoeAppleCore
import SwiftUI

private struct IndexedAskSource: Identifiable {
    let rank: Int
    let source: SourceSnapshot

    var id: String { "\(rank):\(source.id)" }
}

struct IOSAskView: View {
    let store: HostSessionStore
    var suggestedQuestion: Binding<String> = .constant("")
    let onOpenSource: (SourceSnapshot) -> Void

    @State private var questionDraft = ""
    @State private var inspectedSource: SourceSnapshot?

    var body: some View {
        let ask = store.ask
        let records = store.records
        let providerConfigured = store.settings.provider.configured
        let selectedRecordTitle = records.first { $0.id == ask.recordId }?.title

        VStack(spacing: 0) {
            HStack(spacing: 8) {
                IOSFilterChip("全部记录", selected: ask.scope == "all") {
                    store.send(.setAskScope(scope: "all", recordId: nil))
                }
                .accessibilityIdentifier("ask-scope-all")

                Menu {
                    ForEach(records) { record in
                        Button(record.title) { store.send(.setAskScope(scope: "record", recordId: record.id)) }
                            .accessibilityIdentifier("ask-scope-\(record.id)")
                    }
                    if store.recordWindow.hasMore {
                        Divider()
                        Button("加载更早记录") {
                            store.sendAsync(
                                .setRecordWindow(windowDays: RecordWindowSnapshot.nextWindowDays(after: store.recordWindow.windowDays))
                            )
                        }
                    }
                } label: {
                    IOSMenuPillLabel(
                        title: ask.scope == "record" ? (selectedRecordTitle ?? "选择记录") : "选择记录",
                        active: ask.scope == "record"
                    )
                }
                .disabled(records.isEmpty)
                .accessibilityIdentifier("ask-scope-picker")

                Spacer(minLength: 4)

                if !providerConfigured {
                    IOSBadge("本地检索", tint: IOSColors.textMuted)
                }
            }
            .padding(.horizontal, 16)
            .padding(.vertical, 6)
            .background(IOSColors.bgPanel)

            ScrollViewReader { proxy in
                ScrollView {
                    LazyVStack(alignment: .leading, spacing: 12) {
                        if ask.messages.isEmpty {
                            IOSEmptyState(
                                icon: "bubble.left.and.text.bubble.right",
                                title: "向已保存的记录提问",
                                detail: "提问讨论结论、待办或决定，回答将附带可追溯的原文出处。"
                            )
                        } else {
                            ForEach(ask.messages) { message in
                                messageCard(message)
                            }
                        }

                        if ask.phase == "pending" {
                            HStack(spacing: 8) {
                                ProgressView()
                                Text("正在查阅相关记录…")
                                    .font(IOSFonts.caption)
                                    .foregroundStyle(IOSColors.textMuted)
                            }
                            .padding(.horizontal, 8)
                        }
                        Color.clear.frame(height: 1).id("ask-bottom")
                    }
                    .frame(maxWidth: 760)
                    .padding(16)
                    .frame(maxWidth: .infinity)
                }
                .background(IOSColors.bgPanel)
                .onChange(of: ask.messages.last?.id, initial: true) { proxy.scrollTo("ask-bottom", anchor: .bottom) }
                .onChange(of: ask.phase) { proxy.scrollTo("ask-bottom", anchor: .bottom) }
            }

            IOSAskComposer(store: store, questionDraft: $questionDraft)
        }
        .onChange(of: suggestedQuestion.wrappedValue, initial: true) {
            if !suggestedQuestion.wrappedValue.isEmpty {
                questionDraft = suggestedQuestion.wrappedValue
                suggestedQuestion.wrappedValue = ""
            }
        }
        .navigationTitle("问 AI")
        .navigationBarTitleDisplayMode(.inline)
        .sheet(item: $inspectedSource) { source in
            IOSAskSourceEvidenceSheet(source: source) {
                inspectedSource = nil
                onOpenSource(source)
            }
            .tint(IOSColors.brand)
        }
    }

    private func messageCard(_ message: AskMessageSnapshot) -> some View {
        let isUser = message.role == "user"
        let indexedSources = zip(1..., message.sources).map {
            IndexedAskSource(rank: $0.0, source: $0.1)
        }
        return IOSCard {
            VStack(alignment: .leading, spacing: 8) {
                HStack(spacing: 6) {
                    Image(systemName: isUser ? "person.crop.circle" : "waveform.circle")
                        .font(IOSFonts.footnoteMedium)
                        .foregroundStyle(isUser ? IOSColors.textMuted : IOSColors.brand)
                    Text(isUser ? "你" : "Koe")
                        .font(IOSFonts.captionSemibold)
                        .foregroundStyle(IOSColors.textMuted)
                    if !isUser && message.mode == "retrieval" {
                        IOSBadge("原文检索", tint: IOSColors.textMuted)
                    }
                    Spacer()
                    if !isUser {
                        Button {
                            UIPasteboard.general.string = message.text
                        } label: {
                            Image(systemName: "doc.on.doc")
                                .font(IOSFonts.footnoteMedium)
                                .foregroundStyle(IOSColors.textSecondary)
                                .frame(minWidth: 44, minHeight: 44)
                                .contentShape(Rectangle())
                        }
                        .buttonStyle(.plain)
                        .padding(.trailing, -10)
                        .padding(.vertical, -10)
                        .accessibilityLabel("复制")
                        .accessibilityIdentifier("copy-\(message.id)")
                    }
                }

                Text(message.text)
                    .textSelection(.enabled)
                    .font(IOSFonts.subheadline)
                    .foregroundStyle(IOSColors.textPrimary)
                    .fixedSize(horizontal: false, vertical: true)

                if !indexedSources.isEmpty {
                    ScrollView(.horizontal, showsIndicators: false) {
                        HStack(spacing: 8) {
                            ForEach(indexedSources) { item in
                                Button {
                                    onOpenSource(item.source)
                                } label: {
                                    Text("[S\(item.rank)]")
                                        .font(IOSFonts.captionSemibold)
                                        .foregroundStyle(IOSColors.brand)
                                        .padding(.horizontal, 10)
                                        .frame(minHeight: 30)
                                        .background(IOSColors.brandSoft, in: Capsule())
                                        .overlay(Capsule().stroke(IOSColors.brand.opacity(0.28), lineWidth: 1))
                                        .frame(minWidth: 44, minHeight: 44)
                                        .contentShape(Rectangle())
                                }
                                .buttonStyle(.plain)
                                .contextMenu {
                                    Button("查看来源摘录") { inspectedSource = item.source }
                                }
                                .accessibilityIdentifier("ask-source-chip-\(item.rank)")
                                .accessibilityLabel("[S\(item.rank)]")
                            }
                        }
                    }
                }
            }
        }
    }
}

private struct IOSAskSourceEvidenceSheet: View {
    let source: SourceSnapshot
    let onJumpToRecord: () -> Void
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        IOSContentHuggingSheet(minHeight: 240, maxHeight: 460) {
            VStack(alignment: .leading, spacing: 12) {
                HStack {
                    Text("原文来源")
                        .font(IOSFonts.headline)
                        .foregroundStyle(IOSColors.textPrimary)
                    Spacer()
                    IOSPrimaryButton("关闭", isPrimary: false, minimumHeight: 34) {
                        dismiss()
                    }
                }

                HStack(spacing: 8) {
                    Text(source.title)
                        .font(IOSFonts.subheadlineSemibold)
                        .foregroundStyle(IOSColors.textPrimary)
                    Spacer()
                    IOSBadge(TimeLabel.duration(source.startMs), tint: IOSColors.textSecondary)
                }

                Text(source.quote)
                    .font(IOSFonts.subheadline)
                    .foregroundStyle(IOSColors.textSecondary)
                    .padding(12)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .background(IOSColors.bgSubtle, in: RoundedRectangle(cornerRadius: IOSRadii.control))

                IOSPrimaryButton("打开完整记录", systemImage: "arrow.up.right", isPrimary: true) {
                    onJumpToRecord()
                }
            }
            .padding(20)
        }
    }
}
