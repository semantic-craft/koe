import SwiftUI

struct AskView: View {
    let store: HostSessionStore
    @State private var draft: String

    init(store: HostSessionStore, suggestedQuestion: String = "") {
        self.store = store
        _draft = State(initialValue: suggestedQuestion)
    }

    private var ask: AskSnapshot { store.ask }
    private var latestSources: [SourceSnapshot] {
        ask.messages.last(where: { $0.role == "assistant" })?.sources ?? []
    }

    var body: some View {
        let ask = store.ask
        let records = store.records
        let selectedRecordId = store.navigation.selectedRecordId
        let providerConfigured = store.settings.provider.configured
        HStack(spacing: 0) {
            VStack(alignment: .leading, spacing: 0) {
                VStack(alignment: .leading, spacing: AppSpacing.lg) {
                    PageHeading(title: "问 AI", subtitle: "从记下来的事情中，找到有出处的回答。")
                    HStack(spacing: AppSpacing.sm) {
                        scopeButton("all", title: "所有记录", ask: ask)
                        if let recordId = ask.recordId,
                           let record = records.first(where: { $0.id == recordId }) {
                            scopeButton("record", title: record.title, recordId: record.id, ask: ask)
                        }
                        if let recordId = selectedRecordId,
                           recordId != ask.recordId,
                           let record = records.first(where: { $0.id == recordId }) {
                            scopeButton("record", title: record.title, recordId: record.id, ask: ask)
                        }
                        Spacer()
                        if !providerConfigured {
                            KoeBadge("本地检索", tint: AppColors.textMuted)
                        }
                    }
                }
                .padding(AppSpacing.page)

                Divider().overlay(AppColors.border)

                ScrollViewReader { proxy in
                    ScrollView {
                        LazyVStack(alignment: .leading, spacing: AppSpacing.xl) {
                            if ask.messages.isEmpty {
                                EmptyState(
                                    icon: "bubble.left.and.text.bubble.right",
                                    title: "有些事，不必再从头想起",
                                    detail: "提问一段讨论、一项决定，或接下来要做的事。回答会连接到真实的原文。"
                                )
                                if !providerConfigured {
                                    Text("尚未配置 AI 服务。现在可以搜索原文，配置后可以生成回答。")
                                        .font(.system(size: AppFontSizes.xs))
                                        .foregroundStyle(AppColors.textMuted)
                                        .frame(maxWidth: .infinity)
                                }
                            }
                            ForEach(ask.messages) { message in
                                messageView(message).id(message.id)
                            }
                            if ask.phase == "pending" {
                                HStack(spacing: AppSpacing.sm) {
                                    ProgressView().controlSize(.small)
                                    Text("正在查阅相关记录…")
                                        .font(.system(size: AppFontSizes.xs))
                                        .foregroundStyle(AppColors.textMuted)
                                }
                                .accessibilityElement(children: .contain)
                                .accessibilityIdentifier(KoeAccessibilityID.Ask.pendingIndicator)
                                .id("pending")
                            }
                        }
                        .padding(AppSpacing.page)
                    }
                    .onChange(of: ask.messages.count) { _, _ in
                        if let last = ask.messages.last { proxy.scrollTo(last.id, anchor: .bottom) }
                    }
                }

                HStack(alignment: .bottom, spacing: AppSpacing.md) {
                    TextField("问问你记下来的事…", text: $draft, axis: .vertical)
                        .textFieldStyle(.plain)
                        .lineLimit(1...5)
                        .font(.system(size: AppFontSizes.sm))
                        .foregroundStyle(AppColors.textPrimary)
                        .padding(.vertical, 7)
                        .onSubmit { submit() }
                        .accessibilityIdentifier(KoeAccessibilityID.Ask.inputField)
                    KoeActionButton("发送", systemImage: "arrow.up", isPrimary: true) { submit() }
                        .disabled(draft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty || ask.phase == "pending")
                        .accessibilityIdentifier(KoeAccessibilityID.Ask.sendButton)
                        .accessibilityValue(ask.phase == "pending" ? "pending" : "idle")
                }
                .padding(.horizontal, AppSpacing.md)
                .padding(.vertical, AppSpacing.sm)
                .background(AppColors.surface1, in: RoundedRectangle(cornerRadius: AppRadii.cardInner))
                .overlay(RoundedRectangle(cornerRadius: AppRadii.cardInner).stroke(AppColors.border))
                .padding(.horizontal, AppSpacing.page)
                .padding(.vertical, AppSpacing.lg)
            }

            if !latestSources.isEmpty {
                Rectangle().fill(AppColors.border).frame(width: 1)
                ScrollView {
                    VStack(alignment: .leading, spacing: AppSpacing.lg) {
                        Text("回答的来源")
                            .font(.system(size: AppFontSizes.sm, weight: .semibold))
                            .foregroundStyle(AppColors.textPrimary)
                        ForEach(latestSources) { source in
                            VStack(alignment: .leading, spacing: AppSpacing.sm) {
                                SourceLink(source: source, store: store)
                                Text(source.quote)
                                    .font(.system(size: AppFontSizes.xs))
                                    .foregroundStyle(AppColors.textSecondary)
                                    .lineSpacing(4)
                                    .fixedSize(horizontal: false, vertical: true)
                            }
                            .padding(AppSpacing.md)
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .background(AppColors.surface1, in: RoundedRectangle(cornerRadius: AppRadii.cardInner))
                            .overlay(RoundedRectangle(cornerRadius: AppRadii.cardInner).stroke(AppColors.border))
                        }
                    }
                    .padding(AppSpacing.lg)
                }
                .frame(width: 264)
                .background(AppColors.bgPanel)
                .accessibilityElement(children: .contain)
                .accessibilityIdentifier(KoeAccessibilityID.Ask.sourcesPanel)
            }
        }
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier(KoeAccessibilityID.Ask.page)
    }

    private func scopeButton(_ scope: String, title: String, recordId: String? = nil, ask: AskSnapshot) -> some View {
        let isSelected = ask.scope == scope
            && (scope != "record" || ask.recordId == recordId)
        let accessibilityID = recordId.map { KoeAccessibilityID.Ask.scopeRecordButton($0) }
            ?? KoeAccessibilityID.Ask.scopeAllButton
        return Button {
            store.send(.setAskScope(scope: scope, recordId: recordId))
        } label: {
            Text(title)
                .lineLimit(1)
                .font(.system(size: AppFontSizes.xs, weight: isSelected ? .semibold : .regular))
                .foregroundStyle(isSelected ? AppColors.textPrimary : AppColors.textMuted)
                .padding(.horizontal, AppSpacing.md)
                .frame(minHeight: 30)
                .background(
                    isSelected ? AppColors.accentSoft : AppColors.surface1,
                    in: RoundedRectangle(cornerRadius: AppRadii.control)
                )
                .overlay(
                    RoundedRectangle(cornerRadius: AppRadii.control)
                        .stroke(isSelected ? AppColors.accent.opacity(0.45) : AppColors.border)
                )
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .disabled(ask.phase == "pending")
        .accessibilityIdentifier(accessibilityID)
        .accessibilityValue(isSelected ? "selected" : "unselected")
    }

    private func messageView(_ message: AskMessageSnapshot) -> some View {
        let isUser = message.role == "user"
        return VStack(alignment: .leading, spacing: AppSpacing.sm) {
            HStack(spacing: AppSpacing.sm) {
                if isUser {
                    Image(systemName: "person.crop.circle")
                        .font(.system(size: AppFontSizes.sm))
                        .foregroundStyle(AppColors.textMuted)
                } else {
                    KoeDayringMark(size: 18)
                }
                Text(isUser ? "你" : "Koe")
                    .font(.system(size: AppFontSizes.xs, weight: .semibold))
                    .foregroundStyle(isUser ? AppColors.textMuted : AppColors.textPrimary)
                if !isUser, message.mode == "retrieval" {
                    KoeBadge("原文检索", tint: AppColors.textMuted)
                }
            }
            Text(message.text)
                .font(.system(size: AppFontSizes.sm))
                .foregroundStyle(AppColors.textPrimary)
                .lineSpacing(6)
                .textSelection(.enabled)
            if !message.sources.isEmpty {
                VStack(alignment: .leading, spacing: AppSpacing.xs) {
                    ForEach(message.sources) { source in SourceLink(source: source, store: store) }
                }
            }
        }
        .padding(AppSpacing.lg)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(
            isUser ? AppColors.bgSubtle.opacity(0.75) : AppColors.surface1,
            in: RoundedRectangle(cornerRadius: AppRadii.cardOuter)
        )
        .overlay(
            RoundedRectangle(cornerRadius: AppRadii.cardOuter)
                .stroke(AppColors.border)
        )
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier(KoeAccessibilityID.Ask.message(message.id))
    }

    private func submit() {
        let question = draft.trimmingCharacters(in: .whitespacesAndNewlines)
        let ask = store.ask
        guard !question.isEmpty, ask.phase != "pending" else { return }
        store.send(.ask(
            question: question,
            scope: ask.scope,
            recordId: ask.recordId
        ))
        if store.navigation.effectiveError == nil { draft = "" }
    }
}
