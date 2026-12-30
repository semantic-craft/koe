import SwiftUI

struct StaleMinutesBanner: View {
    let recordId: String
    let isProcessing: Bool
    let store: HostSessionStore

    var body: some View {
        KoeCard {
            HStack(alignment: .center, spacing: AppSpacing.lg) {
                VStack(alignment: .leading, spacing: AppSpacing.xs) {
                    Text("原文或说话人已更新，当前纪要待重新整理")
                        .font(.system(size: AppFontSizes.sm, weight: .semibold))
                        .foregroundStyle(AppColors.textPrimary)
                    Text("点击右侧按钮可按最新原文与说话人重新生成纪要，未操作前仍保留旧版内容。")
                        .font(.system(size: AppFontSizes.xs))
                        .foregroundStyle(AppColors.textSecondary)
                }
                Spacer()
                KoeActionButton("重新整理纪要", systemImage: "arrow.clockwise", isPrimary: true) {
                    store.send(.summarize(recordId: recordId))
                }
                .disabled(isProcessing)
                .accessibilityIdentifier(KoeAccessibilityID.Transcript.resummarizeButton)
            }
        }
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier(KoeAccessibilityID.Transcript.staleBanner)
    }
}

struct TranscriptDetailView: View {
    let detail: RecordDetailSnapshot
    let store: HostSessionStore
    var onScrollToSegment: (String) -> Void = { _ in }
    @State private var editingSegmentId: String?
    @State private var segmentTextDraft = ""
    @State private var namingSegmentId: String?
    @State private var segmentSpeakerDraft = ""
    @State private var renamingBatchSpeaker: String?
    @State private var batchSpeakerDraft = ""

    var body: some View {
        LazyVStack(alignment: .leading, spacing: AppSpacing.lg) {
            if detail.segments.isEmpty {
                if detail.status == "无语音" {
                    EmptyState(
                        icon: "waveform.slash",
                        title: "未检测到语音",
                        detail: "这段录音未识别到人声，原始录音已保留，可回放或手动重新转写。"
                    )
                } else {
                    EmptyState(
                        icon: "text.bubble",
                        title: "还没有文字",
                        detail: detail.audioPath == nil ? "这条记录尚未包含原文。" : "录音已保留，配置转写服务后可以开始转写。"
                    )
                }
                if detail.audioPath != nil {
                    KoeActionButton(detail.status == "无语音" ? "重新转写" : "转写并整理", isPrimary: true) {
                        store.send(.transcribe(recordId: detail.id))
                    }
                    .disabled(detail.isProcessing)
                    .accessibilityIdentifier(KoeAccessibilityID.Transcript.transcribeEmptyButton)
                }
            } else {
                let chapters = detail.visibleChapters
                if !chapters.isEmpty {
                    KoeCard {
                        VStack(alignment: .leading, spacing: AppSpacing.md) {
                            Text("章节").font(.headline)
                            ForEach(chapters.indices, id: \.self) { index in
                                let chapter = chapters[index]
                                Button {
                                    guard let source = detail.transcriptSource(chapter.segmentId) else { return }
                                    if store.sendReturningError(detail.openSourceCommand(for: source)) == nil,
                                       store.recordDetail.focusSegmentId == chapter.segmentId {
                                        onScrollToSegment(chapter.segmentId)
                                    }
                                } label: {
                                    HStack(spacing: AppSpacing.md) {
                                        if detail.segments.first(where: { $0.id == chapter.segmentId })?.timed != false {
                                            Text(TimeLabel.duration(chapter.startMs)).monospacedDigit()
                                        }
                                        Text(chapter.title).multilineTextAlignment(.leading)
                                    }
                                }
                                .buttonStyle(.link)
                                .accessibilityIdentifier(KoeAccessibilityID.RecordDetail.chapterButton + ".\(index)")
                            }
                        }
                    }
                }
                if detail.minutesStale && detail.writing?.review == nil {
                    StaleMinutesBanner(recordId: detail.id, isProcessing: detail.isProcessing, store: store)
                }
                if !detail.canEditTranscript {
                    Text(detail.archived
                         ? "已开启归档保护，取消归档后可编辑原文与说话人。"
                         : "正在录音、同步或转写中，完成后可编辑原文与说话人。")
                        .font(.system(size: AppFontSizes.xs))
                        .foregroundStyle(AppColors.textMuted)
                }
                if !detail.segments.contains(where: { ($0.recordId ?? detail.id) != detail.id }),
                   !detail.speakers.isEmpty || detail.canRetranscribe {
                    speakerAndRetranscribeBar
                }
                ForEach(detail.segments) { segment in segmentCard(segment) }
            }
        }
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier(KoeAccessibilityID.Transcript.container)
        .onChange(of: detail.id) { _, _ in resetDrafts() }
        .onChange(of: detail.inputVersion) { _, _ in resetDrafts() }
        .onChange(of: detail.canEditTranscript) { _, editable in
            if !editable { resetDrafts() }
        }
    }

    private var speakerAndRetranscribeBar: some View {
        KoeCard {
            VStack(alignment: .leading, spacing: AppSpacing.md) {
                HStack(spacing: AppSpacing.sm) {
                    if !detail.speakers.isEmpty {
                        Text("说话人")
                            .font(.system(size: AppFontSizes.xs, weight: .medium))
                            .foregroundStyle(AppColors.textMuted)
                        ScrollView(.horizontal, showsIndicators: false) {
                            HStack(spacing: AppSpacing.sm) {
                                ForEach(detail.speakers) { sp in speakerChip(sp) }
                            }
                        }
                    } else {
                        Spacer()
                    }
                    if detail.canRetranscribe {
                        KoeActionButton(detail.transcriptionRetryHint == nil ? "重新转写完整录音" : "重试转写", systemImage: "arrow.clockwise") {
                            store.send(.transcribe(recordId: detail.id))
                        }
                        .disabled(detail.isProcessing)
                        .help(detail.transcriptionRetryHint ?? "保留原记录和来源，在新副本中重新转写完整录音")
                        .accessibilityIdentifier(KoeAccessibilityID.Transcript.retranscribeButton)
                    }
                }

                if let targetSpeaker = renamingBatchSpeaker,
                   detail.canEditTranscript,
                   detail.speakers.contains(where: { $0.name == targetSpeaker }) {
                    HStack(spacing: AppSpacing.sm) {
                        TextField("将「\(targetSpeaker)」批量改为新名称", text: $batchSpeakerDraft)
                            .textFieldStyle(.roundedBorder)
                            .font(.system(size: AppFontSizes.sm))
                            .onSubmit { submitBatchRename(from: targetSpeaker) }
                            .accessibilityIdentifier(KoeAccessibilityID.Transcript.batchSpeakerField)
                        KoeActionButton("批量改名", isPrimary: true) { submitBatchRename(from: targetSpeaker) }
                            .disabled(batchSpeakerDraft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                            .accessibilityIdentifier(KoeAccessibilityID.Transcript.batchSpeakerSaveButton)
                        KoeActionButton("取消") { renamingBatchSpeaker = nil }
                            .accessibilityIdentifier(KoeAccessibilityID.Transcript.batchSpeakerCancelButton)
                    }
                    let others = detail.speakers.filter { $0.name != targetSpeaker }
                    if !others.isEmpty {
                        HStack(spacing: AppSpacing.sm) {
                            Text("快捷合并")
                                .font(.system(size: AppFontSizes.xs))
                                .foregroundStyle(AppColors.textMuted)
                            ScrollView(.horizontal, showsIndicators: false) {
                                HStack(spacing: AppSpacing.sm) {
                                    ForEach(others) { other in
                                        KoeActionButton("合并到 \(other.name)") {
                                            mergeSpeaker(from: targetSpeaker, to: other.name)
                                        }
                                        .accessibilityIdentifier(KoeAccessibilityID.Transcript.mergeSpeakerButton(other.name))
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    private func speakerChip(_ sp: SpeakerSummarySnapshot) -> some View {
        let isSelected = renamingBatchSpeaker == sp.name && detail.canEditTranscript
        return Button {
            onScrollToSegment(sp.firstSegmentId)
            if detail.canEditTranscript {
                if renamingBatchSpeaker == sp.name {
                    renamingBatchSpeaker = nil
                } else {
                    renamingBatchSpeaker = sp.name
                    batchSpeakerDraft = sp.name
                }
            }
        } label: {
            Text("\(sp.name) \(sp.segmentCount) 段")
                .font(.system(size: AppFontSizes.xs, weight: isSelected ? .semibold : .regular))
                .foregroundStyle(isSelected ? AppColors.textPrimary : AppColors.textSecondary)
                .monospacedDigit()
                .padding(.horizontal, 10)
                .frame(minHeight: 30)
                .background(
                    isSelected ? AppColors.accentSoft : AppColors.bgSubtle,
                    in: RoundedRectangle(cornerRadius: AppRadii.control)
                )
                .overlay(
                    RoundedRectangle(cornerRadius: AppRadii.control)
                        .stroke(isSelected ? AppColors.accent : AppColors.border)
                )
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityIdentifier(KoeAccessibilityID.Transcript.speakerChip(sp.name))
        .accessibilityValue(isSelected ? "selected" : "unselected")
    }

    private func segmentCard(_ segment: SegmentSnapshot) -> some View {
        let isFocused = store.recordDetail.focusSegmentId == segment.id
        return VStack(alignment: .leading, spacing: AppSpacing.md) {
            segmentHeader(segment)
            if segment.timed != false && segment.audioAvailable == false {
                Text("这段原音不可用")
                    .font(.system(size: AppFontSizes.xs))
                    .foregroundStyle(AppColors.textSecondary)
            }
            if namingSegmentId == segment.id && detail.canEditTranscript {
                segmentSpeakerEditor(segment)
            }
            if editingSegmentId == segment.id && detail.canEditTranscript {
                VStack(alignment: .leading, spacing: AppSpacing.sm) {
                    TextField("修正这段原文", text: $segmentTextDraft, axis: .vertical)
                        .textFieldStyle(.roundedBorder)
                        .font(.system(size: AppFontSizes.sm))
                        .onSubmit { applySegmentText(segment.id, text: segmentTextDraft) }
                        .accessibilityIdentifier(KoeAccessibilityID.Transcript.segmentTextField(segment.id))
                    HStack(spacing: AppSpacing.sm) {
                        KoeActionButton("保存修改", isPrimary: true) {
                            applySegmentText(segment.id, text: segmentTextDraft)
                        }
                        .disabled(segmentTextDraft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                        .accessibilityIdentifier(KoeAccessibilityID.Transcript.segmentTextSaveButton(segment.id))
                        KoeActionButton("取消") { editingSegmentId = nil }
                            .accessibilityIdentifier(KoeAccessibilityID.Transcript.segmentTextCancelButton(segment.id))
                    }
                }
            } else {
                Text(segment.text)
                    .font(.system(size: AppFontSizes.sm))
                    .foregroundStyle(AppColors.textPrimary)
                    .lineSpacing(6)
                    .textSelection(.enabled)
            }
            if let orig = segment.originalText {
                HStack(alignment: .firstTextBaseline, spacing: AppSpacing.sm) {
                    Text("识别原文：\(orig)")
                        .font(.system(size: AppFontSizes.xs))
                        .foregroundStyle(AppColors.textMuted)
                        .textSelection(.enabled)
                    if detail.canEditTranscript {
                        KoeInlineActionButton(title: "恢复识别原文", tint: AppColors.textSecondary) {
                            applySegmentText(segment.id, text: orig)
                        }
                        .accessibilityIdentifier(KoeAccessibilityID.Transcript.segmentRestoreOriginalButton(segment.id))
                    }
                }
            }
            if detail.canEditTranscript {
                segmentEditFooter(segment)
            }
        }
        .padding(AppSpacing.lg)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(
            isFocused ? AppColors.accentSoft : AppColors.surface1,
            in: RoundedRectangle(cornerRadius: AppRadii.cardInner)
        )
        .overlay(
            RoundedRectangle(cornerRadius: AppRadii.cardInner)
                .stroke(isFocused ? AppColors.brandAccent.opacity(0.45) : AppColors.border)
        )
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier(KoeAccessibilityID.Transcript.segmentCard(segment.id))
        .id(segment.id)
    }

    private func segmentHeader(_ segment: SegmentSnapshot) -> some View {
        HStack(spacing: AppSpacing.sm) {
            Button {
                if segment.canReplay { store.send(detail.openSourceCommand(for: segment)) }
            } label: {
                Text(segment.timed == false ? "无时码" : TimeLabel.duration(segment.startMs))
                    .monospacedDigit()
                    .font(.system(size: AppFontSizes.xs, weight: .semibold))
                    .foregroundStyle(segment.canReplay ? AppColors.brandAccent : AppColors.textMuted)
            }
            .buttonStyle(.plain)
            .disabled(!segment.canReplay)
            .accessibilityIdentifier(KoeAccessibilityID.Transcript.segmentTimestampButton(segment.id))

            if !segment.marksMs.isEmpty {
                ScrollView(.horizontal, showsIndicators: false) {
                    HStack {
                        VoiceMarkLinks(marks: segment.marksMs) { ms in
                            store.send(detail.openSourceCommand(for: segment, markMs: ms))
                        }
                    }
                }
            }

            if detail.canEditTranscript {
                Button(segment.speaker ?? "设置说话人") {
                    segmentSpeakerDraft = segment.speaker ?? ""
                    namingSegmentId = segment.id
                    editingSegmentId = nil
                }
                .buttonStyle(.plain)
                .font(.system(size: AppFontSizes.xs, weight: .medium))
                .foregroundStyle(segment.speaker == nil ? AppColors.textMuted : AppColors.textPrimary)
                .accessibilityIdentifier(KoeAccessibilityID.Transcript.segmentSpeakerButton(segment.id))
            } else {
                Text(segment.speaker ?? "原文")
                    .font(.system(size: AppFontSizes.xs))
                    .foregroundStyle(AppColors.textMuted)
            }

            if segment.isEdited { KoeBadge("已编辑", tint: AppColors.textSecondary) }
            Spacer()
            Menu {
                let source = detail.source(for: segment)
                Button("标记重点") { store.send(.addHighlight(recordId: source.recordId, segmentId: source.segmentId)) }
                Button("设为待办") { store.send(.createTask(recordId: source.recordId, segmentId: source.segmentId)) }
                Button("记住") { store.send(.saveMemory(recordId: source.recordId, segmentId: source.segmentId)) }
                if let orig = segment.originalText {
                    Divider()
                    Button("恢复识别原文") { applySegmentText(segment.id, text: orig) }
                        .disabled(!detail.canEditTranscript)
                }
            } label: {
                Image(systemName: "ellipsis")
                    .foregroundStyle(AppColors.textSecondary)
                    .frame(width: 26, height: 26)
            }
            .menuStyle(.borderlessButton)
            .menuIndicator(.hidden)
            .tint(AppColors.textSecondary)
            .frame(width: 28)
            .help("更多段落操作")
            .accessibilityLabel("更多段落操作")
            .accessibilityIdentifier(KoeAccessibilityID.Transcript.segmentMenu(segment.id))
        }
    }

    private func segmentSpeakerEditor(_ segment: SegmentSnapshot) -> some View {
        VStack(alignment: .leading, spacing: AppSpacing.sm) {
            HStack(spacing: AppSpacing.sm) {
                TextField("此段说话人（留空清除）", text: $segmentSpeakerDraft)
                    .textFieldStyle(.roundedBorder)
                    .font(.system(size: AppFontSizes.xs))
                    .onSubmit { submitSegmentSpeaker(segment.id) }
                    .accessibilityIdentifier(KoeAccessibilityID.Transcript.segmentSpeakerField(segment.id))
                KoeActionButton("保存说话人", isPrimary: true) { submitSegmentSpeaker(segment.id) }
                    .accessibilityIdentifier(KoeAccessibilityID.Transcript.segmentSpeakerSaveButton(segment.id))
                KoeInlineActionButton(title: "清除", tint: AppColors.textSecondary) {
                    applySegmentSpeaker(segment.id, speaker: "")
                }
                .accessibilityIdentifier(KoeAccessibilityID.Transcript.segmentSpeakerClearButton(segment.id))
                KoeInlineActionButton(title: "取消", tint: AppColors.textSecondary) {
                    namingSegmentId = nil
                }
                .accessibilityIdentifier(KoeAccessibilityID.Transcript.segmentSpeakerCancelButton(segment.id))
            }
            if !detail.speakers.isEmpty {
                HStack(spacing: AppSpacing.sm) {
                    Text("已有说话人")
                        .font(.system(size: AppFontSizes.xs))
                        .foregroundStyle(AppColors.textMuted)
                    ScrollView(.horizontal, showsIndicators: false) {
                        HStack(spacing: AppSpacing.sm) {
                            ForEach(detail.speakers) { sp in
                                KoeInlineActionButton(title: sp.name) {
                                    applySegmentSpeaker(segment.id, speaker: sp.name)
                                }
                                .accessibilityIdentifier(
                                    KoeAccessibilityID.Transcript.segmentSpeakerQuickPick(segment.id, speaker: sp.name)
                                )
                            }
                        }
                    }
                }
            }
        }
    }

    private func segmentEditFooter(_ segment: SegmentSnapshot) -> some View {
        HStack(spacing: AppSpacing.sm) {
            KoeInlineActionButton(title: "编辑原文", icon: "pencil", tint: AppColors.textSecondary) {
                segmentTextDraft = segment.text
                editingSegmentId = segment.id
                namingSegmentId = nil
            }
            .accessibilityIdentifier(KoeAccessibilityID.Transcript.segmentEditButton(segment.id))
            KoeInlineActionButton(
                title: segment.speaker == nil ? "标注说话人" : "改说话人",
                icon: "person",
                tint: AppColors.textSecondary
            ) {
                segmentSpeakerDraft = segment.speaker ?? ""
                namingSegmentId = segment.id
                editingSegmentId = nil
            }
            .accessibilityIdentifier(KoeAccessibilityID.Transcript.segmentAnnotateSpeakerButton(segment.id))
            Spacer()
        }
    }

    private func resetDrafts() {
        editingSegmentId = nil
        segmentTextDraft = ""
        namingSegmentId = nil
        segmentSpeakerDraft = ""
        renamingBatchSpeaker = nil
        batchSpeakerDraft = ""
    }

    private func applySegmentText(_ segmentId: String, text: String) {
        guard let source = detail.transcriptSource(segmentId) else { return }
        store.send(.editSegmentText(recordId: source.recordId, segmentId: source.segmentId, text: text))
        if store.navigation.effectiveError == nil && editingSegmentId == segmentId {
            editingSegmentId = nil
        }
    }

    private func submitSegmentSpeaker(_ segmentId: String) {
        applySegmentSpeaker(segmentId, speaker: segmentSpeakerDraft)
    }

    private func applySegmentSpeaker(_ segmentId: String, speaker: String) {
        guard let source = detail.transcriptSource(segmentId) else { return }
        store.send(.setSegmentSpeaker(recordId: source.recordId, segmentId: source.segmentId, speaker: speaker))
        if store.navigation.effectiveError == nil { namingSegmentId = nil }
    }

    private func submitBatchRename(from fromSpeaker: String) {
        mergeSpeaker(from: fromSpeaker, to: batchSpeakerDraft)
    }

    private func mergeSpeaker(from fromSpeaker: String, to toSpeaker: String) {
        store.send(.renameSpeaker(recordId: detail.id, fromSpeaker: fromSpeaker, toSpeaker: toSpeaker))
        if store.navigation.effectiveError == nil {
            renamingBatchSpeaker = nil
            batchSpeakerDraft = ""
        }
    }
}
