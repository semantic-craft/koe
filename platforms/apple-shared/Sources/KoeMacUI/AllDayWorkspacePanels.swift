import SwiftUI

struct AllDayEventSpanCard: View {
    let span: AllDaySpanSnapshot
    let store: HostSessionStore

    var body: some View {
        KoeCard {
            VStack(alignment: .leading, spacing: AppSpacing.md) {
                HStack(spacing: AppSpacing.sm) {
                    Text(span.timeRangeLabel)
                        .font(.system(size: AppFontSizes.xs, weight: .semibold))
                        .foregroundStyle(AppColors.textPrimary)
                        .monospacedDigit()
                        .lineLimit(1)
                    KoeBadge(TimeLabel.duration(span.durationMs), tint: AppColors.textSecondary)
                    if let sliceBadge = span.sliceBadgeText {
                        KoeBadge(sliceBadge, tint: AppColors.accent)
                    }
                    ForEach(span.speakers, id: \.self) { speaker in
                        KoeBadge(speaker, tint: AppColors.textSecondary)
                    }
                    Spacer(minLength: 4)
                    if span.firstSegment != nil || span.primaryRecordId != nil {
                        KoeActionButton("回到原文", systemImage: "arrow.up.right") {
                            if let first = span.firstSegment {
                                store.send(.openSource(
                                    recordId: first.recordId,
                                    segmentId: first.segmentId
                                ))
                            } else if let recordId = span.primaryRecordId {
                                store.send(.selectRecord(recordId: recordId))
                            }
                        }
                        .accessibilityIdentifier(KoeAccessibilityID.AllDay.eventOpenSourceButton(span.id))
                    }
                }

                Text(span.title ?? "对话片段")
                    .font(.system(size: AppFontSizes.md, weight: .semibold))
                    .foregroundStyle(AppColors.textPrimary)

                if !span.summaryPoints.isEmpty {
                    VStack(alignment: .leading, spacing: 6) {
                        ForEach(span.summaryPoints, id: \.self) { point in
                            Text("· \(point)")
                                .font(.system(size: AppFontSizes.sm))
                                .foregroundStyle(AppColors.textSecondary)
                                .fixedSize(horizontal: false, vertical: true)
                        }
                    }
                } else if !span.preview.isEmpty {
                    Text(span.preview)
                        .font(.system(size: AppFontSizes.sm))
                        .foregroundStyle(AppColors.textSecondary)
                        .lineLimit(3)
                }

                if span.slices.count > 1 {
                    VStack(alignment: .leading, spacing: 6) {
                        Text("切片直达")
                            .font(.system(size: AppFontSizes.xs, weight: .medium))
                            .foregroundStyle(AppColors.textMuted)
                        ScrollView(.horizontal, showsIndicators: false) {
                            HStack(spacing: AppSpacing.xs) {
                                ForEach(span.slices) { slice in
                                    Button {
                                        store.send(slice.jumpCommand)
                                    } label: {
                                        HStack(spacing: 4) {
                                            Image(systemName: "clock")
                                                .font(.system(size: 10))
                                            Text(slice.timeRangeLabel)
                                                .font(.system(size: AppFontSizes.xs, weight: .medium))
                                                .monospacedDigit()
                                        }
                                        .foregroundStyle(AppColors.textPrimary)
                                        .padding(.horizontal, 8)
                                        .padding(.vertical, 4)
                                        .background(
                                            AppColors.bgSubtle,
                                            in: Capsule()
                                        )
                                        .overlay(
                                            Capsule().stroke(AppColors.border)
                                        )
                                        .contentShape(Capsule())
                                    }
                                    .buttonStyle(.plain)
                                    .help("\(slice.title)（\(slice.segmentCount) 段原文）")
                                    .accessibilityIdentifier(KoeAccessibilityID.AllDay.sliceChip(slice.id))
                                }
                            }
                        }
                    }
                }
            }
        }
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier(KoeAccessibilityID.AllDay.eventCard(span.id))
    }
}

struct AllDayIntervalMarkerRow: View {
    let icon: String
    let tint: Color
    let text: String

    var body: some View {
        HStack(spacing: AppSpacing.sm) {
            Image(systemName: icon)
                .font(.system(size: AppFontSizes.sm))
                .foregroundStyle(tint)
            Text(text)
                .font(.system(size: AppFontSizes.xs))
                .foregroundStyle(AppColors.textSecondary)
                .monospacedDigit()
            Spacer()
        }
        .padding(.horizontal, AppSpacing.md)
        .padding(.vertical, AppSpacing.sm)
        .background(AppColors.bgSubtle, in: RoundedRectangle(cornerRadius: AppRadii.cardInner))
        .overlay(RoundedRectangle(cornerRadius: AppRadii.cardInner).stroke(AppColors.border))
    }
}

private enum AllDayReviewTab: String, CaseIterable, Identifiable {
    case tasks
    case decisions
    case memories

    var id: String { rawValue }
}

struct AllDayReviewColumn: View {
    let allDay: AllDayWorkspaceSnapshot
    let store: HostSessionStore

    @State private var selectedTab: AllDayReviewTab = .tasks

    var body: some View {
        VStack(alignment: .leading, spacing: AppSpacing.lg) {
            KoeCard {
                VStack(alignment: .leading, spacing: AppSpacing.md) {
                    Text("集中复查")
                        .font(.system(size: AppFontSizes.md, weight: .semibold))
                        .foregroundStyle(AppColors.textPrimary)

                    HStack(spacing: AppSpacing.sm) {
                        reviewTabPill(.tasks, title: "待办 (\(allDay.reviewTasks.count))")
                        reviewTabPill(.decisions, title: "决定 (\(allDay.reviewDecisions.count))")
                        reviewTabPill(.memories, title: "记忆 (\(allDay.reviewMemories.count))")
                    }

                    switch selectedTab {
                    case .tasks:
                        if allDay.reviewTasks.isEmpty {
                            emptyTabHint("当日还没有待确认或已采纳的待办。")
                        } else {
                            ForEach(allDay.reviewTasks) { item in
                                WorkspaceReviewItemRow(item: item, store: store)
                            }
                        }
                    case .decisions:
                        if allDay.reviewDecisions.isEmpty {
                            emptyTabHint("当日已验证纪要中还没有记录明确决定。")
                        } else {
                            ForEach(allDay.reviewDecisions) { decision in
                                VStack(alignment: .leading, spacing: 6) {
                                    Text(decision.text)
                                        .font(.system(size: AppFontSizes.sm))
                                        .foregroundStyle(AppColors.textPrimary)
                                        .fixedSize(horizontal: false, vertical: true)
                                    ForEach(decision.sources) { source in
                                        SourceLink(source: source, store: store)
                                    }
                                }
                                .padding(AppSpacing.md)
                                .frame(maxWidth: .infinity, alignment: .leading)
                                .background(AppColors.bgSubtle, in: RoundedRectangle(cornerRadius: AppRadii.cardInner))
                            }
                        }
                    case .memories:
                        if allDay.reviewMemories.isEmpty {
                            emptyTabHint("当日还没有沉淀出待确认或已采纳的记忆。")
                        } else {
                            ForEach(allDay.reviewMemories) { item in
                                WorkspaceReviewItemRow(item: item, store: store)
                            }
                        }
                    }
                }
            }

            KoeCard {
                VStack(alignment: .leading, spacing: AppSpacing.md) {
                    HStack(spacing: AppSpacing.sm) {
                        Text("当日 AI 回顾")
                            .font(.system(size: AppFontSizes.md, weight: .semibold))
                            .foregroundStyle(AppColors.textPrimary)

                        if allDay.dailyRollupGenerating {
                            KoeBadge("生成中", tint: AppColors.accent)
                        } else if let review = allDay.dailyReview {
                            if review.mode == "ai" {
                                KoeBadge(
                                    review.isStale ? "待刷新" : "AI 已校验",
                                    tint: review.isStale ? AppColors.warning : AppColors.brandAccent
                                )
                            } else {
                                KoeBadge("切片汇总", tint: AppColors.textSecondary)
                            }
                        }

                        Spacer(minLength: 4)

                        if allDay.canGenerateDailyRollup || allDay.dailyRollupGenerating {
                            let buttonTitle = allDay.dailyReview?.mode == "ai" ? "刷新 AI 回顾" : "生成 AI 回顾"
                            KoeActionButton(buttonTitle, systemImage: "sparkles") {
                                store.send(.generateDailyRollup(date: allDay.selectedDate))
                            }
                            .disabled(allDay.dailyRollupGenerating || !allDay.canGenerateDailyRollup)
                            .accessibilityIdentifier(KoeAccessibilityID.AllDay.generateDailyRollupButton)
                            .accessibilityValue(allDay.dailyRollupGenerating ? "generating" : "idle")
                        }
                    }

                    if let review = allDay.dailyReview {
                        Text(review.overview)
                            .font(.system(size: AppFontSizes.sm))
                            .foregroundStyle(AppColors.textPrimary)
                            .lineSpacing(4)
                            .fixedSize(horizontal: false, vertical: true)

                        if !review.highlightItems.isEmpty {
                            VStack(alignment: .leading, spacing: AppSpacing.sm) {
                                ForEach(review.highlightItems) { item in
                                    VStack(alignment: .leading, spacing: 4) {
                                        Text("· \(item.text)")
                                            .font(.system(size: AppFontSizes.xs))
                                            .foregroundStyle(AppColors.textPrimary)
                                            .fixedSize(horizontal: false, vertical: true)
                                        if !item.sources.isEmpty {
                                            VStack(alignment: .leading, spacing: AppSpacing.xs) {
                                                ForEach(item.sources) { source in
                                                    SourceLink(source: source, store: store)
                                                }
                                            }
                                        }
                                    }
                                    .padding(AppSpacing.sm)
                                    .frame(maxWidth: .infinity, alignment: .leading)
                                    .background(
                                        AppColors.bgSubtle,
                                        in: RoundedRectangle(cornerRadius: AppRadii.cardInner)
                                    )
                                }
                            }
                        } else {
                            if !review.highlights.isEmpty {
                                VStack(alignment: .leading, spacing: 6) {
                                    ForEach(review.highlights, id: \.self) { highlight in
                                        Text("· \(highlight)")
                                            .font(.system(size: AppFontSizes.xs))
                                            .foregroundStyle(AppColors.textSecondary)
                                            .fixedSize(horizontal: false, vertical: true)
                                    }
                                }
                            }

                            if !review.sources.isEmpty {
                                VStack(alignment: .leading, spacing: AppSpacing.xs) {
                                    ForEach(review.sources) { source in
                                        SourceLink(source: source, store: store)
                                    }
                                }
                            }
                        }

                        if let statusNote = review.statusNote, !statusNote.isEmpty {
                            Text(statusNote)
                                .font(.system(size: AppFontSizes.xs))
                                .foregroundStyle(AppColors.textMuted)
                                .fixedSize(horizontal: false, vertical: true)
                        }
                    } else if allDay.canGenerateDailyRollup {
                        Text(
                            store.snapshot.provider.configured
                                ? "当日已有已完成转写的切片，可点击「生成 AI 回顾」汇总跨切片脉络并附精确原话引用。"
                                : "当前未配置云端模型，不会伪造 AI 回顾；配置模型后可跨切片归纳当日脉络并校验原话引用。"
                        )
                        .font(.system(size: AppFontSizes.xs))
                        .foregroundStyle(AppColors.textMuted)
                        .fixedSize(horizontal: false, vertical: true)
                    } else {
                        Text("当日回顾仅汇总已录音并带有原话引用的片段，不会对暂停或未录音空档生成推测内容。")
                            .font(.system(size: AppFontSizes.xs))
                            .foregroundStyle(AppColors.textMuted)
                    }
                }
            }
            .accessibilityElement(children: .contain)
            .accessibilityIdentifier(KoeAccessibilityID.AllDay.dailyRollupCard)
        }
    }

    private func reviewTabPill(_ tab: AllDayReviewTab, title: String) -> some View {
        let isSelected = selectedTab == tab
        return Button {
            selectedTab = tab
        } label: {
            Text(title)
                .font(.system(size: AppFontSizes.xs, weight: isSelected ? .semibold : .regular))
                .foregroundStyle(isSelected ? AppColors.textPrimary : AppColors.textMuted)
                .monospacedDigit()
                .lineLimit(1)
                .padding(.horizontal, 10)
                .frame(minHeight: 30)
                .background(
                    isSelected ? AppColors.accentSoft : AppColors.bgSubtle,
                    in: RoundedRectangle(cornerRadius: AppRadii.control)
                )
                .overlay(
                    RoundedRectangle(cornerRadius: AppRadii.control)
                        .stroke(isSelected ? AppColors.accent.opacity(0.45) : AppColors.border)
                )
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityIdentifier(KoeAccessibilityID.AllDay.reviewTab(tab.rawValue))
        .accessibilityValue(isSelected ? "selected" : "unselected")
    }

    private func emptyTabHint(_ text: String) -> some View {
        Text(text)
            .font(.system(size: AppFontSizes.xs))
            .foregroundStyle(AppColors.textMuted)
            .padding(.vertical, 6)
    }
}
