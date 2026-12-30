import KoeAppleCore
import SwiftUI

struct IOSRecordSearchHitRow: View {
    let hit: RecordSearchHitSnapshot

    private var record: RecordSnapshot { hit.record }

    var body: some View {
        IOSCard {
            VStack(alignment: .leading, spacing: 8) {
                HStack(alignment: .center, spacing: 8) {
                    if let category = hit.categoryLabel {
                        IOSBadge(category, tint: IOSColors.textSecondary)
                    }
                    Text(record.title)
                        .font(IOSFonts.headline)
                        .foregroundStyle(IOSColors.textPrimary)
                        .lineLimit(1)
                    Spacer()
                    IOSBadge(record.modeLabel, tint: IOSColors.textSecondary)
                }

                if let snippet = hit.visibleSnippet {
                    VStack(alignment: .leading, spacing: 4) {
                        Text(snippet)
                            .font(IOSFonts.footnote)
                            .foregroundStyle(IOSColors.textSecondary)
                            .lineLimit(3)
                        if let startMs = hit.startMs {
                            Text("定位原文  \(TimeLabel.duration(startMs))")
                                .font(IOSFonts.caption)
                                .foregroundStyle(IOSColors.textMuted)
                                .monospacedDigit()
                        }
                    }
                    .padding(.horizontal, 10)
                    .padding(.vertical, 8)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .background(IOSColors.bgSubtle, in: RoundedRectangle(cornerRadius: IOSRadii.control))
                }

                HStack(spacing: 8) {
                    Text(TimeLabel.date(record.createdAtEpochSec))
                    Text("·")
                    Text(record.durationMs > 0 ? TimeLabel.duration(record.durationMs) : "\(record.segmentCount) 段")
                        .monospacedDigit()
                    Text("·")
                    Text(record.status)
                    Spacer()
                    if record.archived {
                        IOSBadge("已归档", tint: IOSColors.textMuted)
                    }
                }
                .font(IOSFonts.caption)
                .foregroundStyle(IOSColors.textMuted)
            }
        }
    }
}

struct IOSRecordWindowFooter: View {
    let window: RecordWindowSnapshot
    let onLoadOlder: () -> Void

    var body: some View {
        IOSCard {
            HStack(spacing: 12) {
                Text(RecordListFormatting.windowFooterSummary(window))
                    .font(.system(size: AppFontSizes.xs))
                    .foregroundStyle(IOSColors.textSecondary)
                    .monospacedDigit()
                Spacer(minLength: 8)
                IOSPrimaryButton("加载更早记录", systemImage: "clock.arrow.circlepath", isPrimary: false, action: onLoadOlder)
                    .accessibilityIdentifier("records-load-older-button")
            }
        }
    }
}

struct IOSRecordSearchResultsList: View {
    let hits: [RecordSearchHitSnapshot]
    let isSearchPending: Bool
    let onSelectRecord: @MainActor (String) -> Void
    let onOpenSource: @MainActor (String, String) -> Void

    var body: some View {
        if isSearchPending && hits.isEmpty {
            VStack(spacing: 10) {
                ProgressView()
                Text("正在搜索全部历史记录…")
                    .font(.system(size: AppFontSizes.xs))
                    .foregroundStyle(IOSColors.textMuted)
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .background(IOSColors.bgPanel)
        } else if hits.isEmpty {
            ScrollView {
                IOSEmptyState(
                    icon: "magnifyingglass",
                    title: "暂无匹配记录",
                    detail: "已搜索全部历史记录，尝试更换关键词或筛选条件。"
                )
            }
            .background(IOSColors.bgPanel)
        } else {
            List {
                ForEach(hits) { hit in
                    Button {
                        if let segmentId = hit.matchedSegmentId {
                            onOpenSource(hit.record.id, segmentId)
                        } else {
                            onSelectRecord(hit.record.id)
                        }
                    } label: {
                        IOSRecordSearchHitRow(hit: hit)
                            .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .accessibilityIdentifier("records-search-hit-\(hit.record.id)")
                    .listRowInsets(EdgeInsets(top: 6, leading: 16, bottom: 6, trailing: 16))
                    .listRowSeparator(.hidden)
                    .listRowBackground(Color.clear)
                }
            }
            .listStyle(.plain)
            .scrollContentBackground(.hidden)
            .background(IOSColors.bgPanel)
        }
    }
}

struct IOSRecordCardRow: View {
    let record: RecordSnapshot

    var body: some View {
        IOSCard {
            VStack(alignment: .leading, spacing: 6) {
                HStack(alignment: .center, spacing: 8) {
                    Text(record.title)
                        .font(IOSFonts.headline)
                        .foregroundStyle(IOSColors.textPrimary)
                        .lineLimit(1)
                    Spacer()
                    IOSBadge(record.modeLabel, tint: IOSColors.textSecondary)
                }

                if let project = record.project?.trimmingCharacters(in: .whitespacesAndNewlines), !project.isEmpty {
                    ScrollView(.horizontal, showsIndicators: false) {
                        IOSBadge(project, tint: IOSColors.brand)
                    }
                    .scrollBounceBehavior(.basedOnSize)
                }

                if let preview = record.listPreview {
                    Text(preview)
                        .font(IOSFonts.footnote)
                        .foregroundStyle(IOSColors.textSecondary)
                        .lineLimit(2)
                }

                HStack(spacing: 8) {
                    Text(TimeLabel.date(record.createdAtEpochSec))
                    Text("·")
                    Text(record.durationMs > 0 ? TimeLabel.duration(record.durationMs) : "\(record.segmentCount) 段")
                        .monospacedDigit()
                    Text("·")
                    Text(record.status)
                    Spacer()
                    if record.archived {
                        IOSBadge("已归档", tint: IOSColors.textMuted)
                    }
                }
                .font(IOSFonts.caption)
                .foregroundStyle(IOSColors.textMuted)
            }
        }
    }
}
