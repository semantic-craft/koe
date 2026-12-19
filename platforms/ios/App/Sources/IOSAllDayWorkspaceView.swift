import KoeAppleCore
import SwiftUI

struct IOSAllDayWorkspaceView: View {
    let store: HostSessionStore
    let onSelectRecord: (String) -> Void
    let onOpenSource: (SourceSnapshot) -> Void
    private var workspace: AllDayWorkspaceSnapshot { store.allDayWorkspace }

    var body: some View {
        IOSWorkspaceCaptureHeader(store: store, mode: .allDay, title: "全天记录",
                                  source: workspace.sourceLabel, status: workspace.isActive ? (workspace.isPaused ? "已暂停" : "记录中") : "待机",
                                  isActive: workspace.isActive, canStart: workspace.canStart)
        HStack(spacing: 10) {
            if !workspace.availableDates.isEmpty {
                Picker("查看日期", selection: Binding(get: { workspace.selectedDate }, set: { store.send(.selectAllDayDate(date: $0)) })) {
                    ForEach(workspace.availableDates, id: \.self) { day in Text(day).tag(day) }
                }
                .pickerStyle(.menu)
                .font(IOSFonts.footnoteSemibold)
                .monospacedDigit()
                .tint(IOSColors.textPrimary)
                .padding(.horizontal, 10)
                .frame(minHeight: 34)
                .background(IOSColors.surface1, in: Capsule())
                .overlay(Capsule().stroke(IOSColors.border, lineWidth: 1))
                .frame(minHeight: 44)
            }
            Text("事件 \(workspace.eventCount) · 已录 \(TimeLabel.duration(workspace.totalRecordedMs)) · 空档 \(workspace.gapCount)")
                .font(IOSFonts.caption)
                .foregroundStyle(IOSColors.textMuted)
                .monospacedDigit()
            Spacer(minLength: 0)
        }
        IOSCard {
            VStack(alignment: .leading, spacing: 8) {
                Text("当日回顾")
                    .font(IOSFonts.headline)
                    .foregroundStyle(IOSColors.textPrimary)
                if let review = workspace.dailyReview {
                    Text(review.overview)
                        .font(IOSFonts.subheadline)
                        .foregroundStyle(IOSColors.textPrimary)
                    ForEach(IOSWorkspaceLine.keyed(review.highlights)) { line in
                        Text("• " + line.text)
                            .font(IOSFonts.footnote)
                            .foregroundStyle(IOSColors.textSecondary)
                    }
                    IOSWorkspaceSources(sources: review.sources, onOpenSource: onOpenSource)
                } else {
                    Text("当日暂无带原话引用的回顾。")
                        .font(IOSFonts.footnote)
                        .foregroundStyle(IOSColors.textMuted)
                }
            }
        }
        Text("时间线")
            .font(IOSFonts.headline)
            .foregroundStyle(IOSColors.textPrimary)
        if workspace.spans.isEmpty {
            Text("当日暂无时间线")
                .font(IOSFonts.footnote)
                .foregroundStyle(IOSColors.textMuted)
        }
        ForEach(workspace.spans) { span in
            IOSAllDaySpanRow(span: span, onSelectRecord: onSelectRecord, onOpenSource: onOpenSource)
        }
        IOSCard {
            VStack(alignment: .leading, spacing: 12) {
                Text("集中复查")
                    .font(IOSFonts.headline)
                    .foregroundStyle(IOSColors.textPrimary)
                ForEach(workspace.reviewTasks) { item in
                    IOSWorkspaceReviewRow(item: item, store: store, onOpenSource: onOpenSource)
                }
                ForEach(workspace.reviewMemories) { item in
                    IOSWorkspaceReviewRow(item: item, store: store, onOpenSource: onOpenSource)
                }
                ForEach(workspace.reviewDecisions) { decision in
                    VStack(alignment: .leading, spacing: 6) {
                        IOSBadge("决策", tint: IOSColors.brand)
                        Text(decision.text)
                            .font(IOSFonts.subheadline)
                            .foregroundStyle(IOSColors.textPrimary)
                        IOSWorkspaceSources(sources: decision.sources, onOpenSource: onOpenSource)
                    }
                }
                if workspace.reviewTasks.isEmpty && workspace.reviewMemories.isEmpty && workspace.reviewDecisions.isEmpty {
                    Text("当日暂无待复查内容。")
                        .font(IOSFonts.footnote)
                        .foregroundStyle(IOSColors.textMuted)
                }
            }
        }
        IOSWorkspaceExport(title: "导出当日 Markdown") { analysis, sources in
            .forAllDay(date: workspace.selectedDate, includeAnalysis: analysis, includeSources: sources)
        }.accessibilityIdentifier("all-day-export-markdown")
    }
}

struct IOSAllDaySpanRow: View {
    let span: AllDaySpanSnapshot
    let onSelectRecord: (String) -> Void
    let onOpenSource: (SourceSnapshot) -> Void

    var body: some View {
        if span.kind == "pause" || span.kind == "unrecorded_gap" {
            Label(span.statusSummaryLabel, systemImage: span.kind == "pause" ? "pause" : "ellipsis")
                .font(IOSFonts.caption)
                .foregroundStyle(IOSColors.textMuted)
                .padding(.horizontal, 12).padding(.vertical, 4)
        } else {
            IOSCard {
                VStack(alignment: .leading, spacing: 8) {
                    Text(span.title ?? "对话片段")
                        .font(IOSFonts.headline)
                        .foregroundStyle(IOSColors.textPrimary)
                    Text(span.statusSummaryLabel)
                        .font(IOSFonts.caption)
                        .foregroundStyle(IOSColors.textMuted)
                        .monospacedDigit()
                    if let badge = span.sliceBadgeText { IOSBadge(badge) }
                    if !span.speakers.isEmpty {
                        Text(span.speakers.joined(separator: "、"))
                            .font(IOSFonts.captionMedium)
                            .foregroundStyle(IOSColors.textSecondary)
                    }
                    if !span.preview.isEmpty {
                        Text(span.preview)
                            .font(IOSFonts.subheadline)
                            .foregroundStyle(IOSColors.textPrimary)
                    }
                    ForEach(IOSWorkspaceLine.keyed(span.summaryPoints)) { point in
                        Text("• " + point.text)
                            .font(IOSFonts.footnote)
                            .foregroundStyle(IOSColors.textSecondary)
                    }
                    if span.slices.count > 1 {
                        Text("切片直达").font(.caption).foregroundStyle(.secondary)
                        ScrollView(.horizontal, showsIndicators: false) {
                            HStack {
                                ForEach(span.slices) { slice in
                                    Button(slice.timeRangeLabel) {
                                        if let first = slice.firstSegment {
                                            onOpenSource(first)
                                        } else {
                                            onSelectRecord(slice.recordId)
                                        }
                                    }
                                    .font(.footnote.monospacedDigit())
                                    .buttonStyle(.bordered)
                                    .buttonBorderShape(.capsule)
                                    .accessibilityIdentifier("all-day-slice-chip-\(slice.id)")
                                }
                            }
                        }
                    }
                    if let source = span.firstSegment {
                        IOSPrimaryButton("回到原文", isPrimary: false) { onOpenSource(source) }
                    } else if let id = span.primaryRecordId ?? span.recordId {
                        IOSPrimaryButton("打开记录", isPrimary: false) { onSelectRecord(id) }
                    }
                }
            }
        }
    }
}
