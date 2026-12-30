import SwiftUI

struct RecordSearchHitRow: View {
    let hit: RecordSearchHitSnapshot
    let store: HostSessionStore
    let isManaging: Bool
    let isSelected: Bool
    let onToggleSelect: () -> Void

    @State private var isHovered = false

    private var record: RecordSnapshot { hit.record }

    private var metadataLine: String {
        var parts = [TimeLabel.date(record.createdAtEpochSec), record.source]
        if record.durationMs > 0 {
            parts.append(TimeLabel.duration(record.durationMs))
        }
        return parts.joined(separator: "  ")
    }

    var body: some View {
        HStack(spacing: 14) {
            if isManaging {
                Button {
                    onToggleSelect()
                } label: {
                    Image(systemName: isSelected ? "checkmark.square.fill" : "square")
                        .font(.system(size: AppFontSizes.md))
                        .foregroundStyle(isSelected ? AppColors.accent : AppColors.textMuted)
                        .frame(width: 28, height: 28)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .accessibilityLabel(isSelected ? "取消选择 \(record.title)" : "选择 \(record.title)")
                .accessibilityIdentifier(KoeAccessibilityID.Records.searchHitSelectCheckbox(record.id))
                .accessibilityValue(isSelected ? "selected" : "unselected")
            }

            Button {
                if isManaging {
                    onToggleSelect()
                } else if let segmentId = hit.matchedSegmentId {
                    store.send(.openSource(recordId: record.id, segmentId: segmentId))
                } else {
                    store.send(.selectRecord(recordId: record.id))
                }
            } label: {
                HStack(alignment: .top, spacing: 14) {
                    Image(systemName: record.durationMs > 0 ? "waveform" : "doc.text")
                        .foregroundStyle(AppColors.accent)
                        .frame(width: 38, height: 38)
                        .background(AppColors.bgSubtle, in: RoundedRectangle(cornerRadius: 7))

                    VStack(alignment: .leading, spacing: 6) {
                        HStack(spacing: AppSpacing.sm) {
                            if let category = hit.categoryLabel {
                                KoeBadge(category, tint: AppColors.textSecondary)
                            }
                            Text(record.title)
                                .font(.system(size: AppFontSizes.sm, weight: .medium))
                                .foregroundStyle(AppColors.textPrimary)
                                .lineLimit(1)
                        }

                        if let snippet = hit.visibleSnippet {
                            HStack(alignment: .top, spacing: 8) {
                                RoundedRectangle(cornerRadius: 1.5)
                                    .fill(AppColors.accent.opacity(0.45))
                                    .frame(width: 3)
                                VStack(alignment: .leading, spacing: 3) {
                                    Text(snippet)
                                        .font(.system(size: AppFontSizes.xs))
                                        .foregroundStyle(AppColors.textSecondary)
                                        .lineLimit(2)
                                    if let startMs = hit.startMs {
                                        Text("定位原文  \(TimeLabel.duration(startMs))")
                                            .font(.system(size: AppFontSizes.xs))
                                            .foregroundStyle(AppColors.textMuted)
                                            .monospacedDigit()
                                    }
                                }
                            }
                            .padding(.horizontal, 8)
                            .padding(.vertical, 6)
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .background(AppColors.bgSubtle, in: RoundedRectangle(cornerRadius: AppRadii.control))
                        }

                        Text(metadataLine)
                            .font(.system(size: AppFontSizes.xs))
                            .foregroundStyle(AppColors.textMuted)
                            .monospacedDigit()
                    }
                    Spacer(minLength: 10)
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .accessibilityIdentifier(KoeAccessibilityID.Records.searchHitRow(record.id))
            .accessibilityValue(isManaging ? (isSelected ? "selected" : "unselected") : record.status)

            HStack(spacing: 8) {
                KoeBadge(record.effectiveMode == "meeting" ? "会议纪要" : record.modeLabel, tint: AppColors.accent)
                if let project = record.project, !project.isEmpty {
                    KoeBadge(project, tint: AppColors.textSecondary)
                }
                if record.archived {
                    KoeBadge("已归档", tint: AppColors.textSecondary)
                }
                KoeBadge(record.status)
                if !isManaging {
                    Image(systemName: "chevron.right")
                        .font(.system(size: AppFontSizes.xs))
                        .foregroundStyle(AppColors.textMuted)
                }
            }
        }
        .padding(.horizontal, 10)
        .padding(.vertical, 14)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(rowBackground, in: RoundedRectangle(cornerRadius: AppRadii.control))
        .overlay(alignment: .bottom) { Rectangle().fill(AppColors.border).frame(height: 1) }
        .contentShape(Rectangle())
        .onHover { hovering in
            isHovered = hovering
        }
    }

    private var rowBackground: Color {
        if isManaging && isSelected {
            return AppColors.accentSoft
        }
        if isHovered {
            return AppColors.bgPanel
        }
        return Color.clear
    }
}

struct RecordWindowFooter: View {
    let window: RecordWindowSnapshot
    let onLoadOlder: () -> Void

    var body: some View {
        HStack(spacing: 12) {
            Text(RecordListFormatting.windowFooterSummary(window))
                .font(.system(size: AppFontSizes.xs))
                .foregroundStyle(AppColors.textSecondary)
                .monospacedDigit()
            Spacer(minLength: 8)
            KoeActionButton("加载更早记录", systemImage: "clock.arrow.circlepath", action: onLoadOlder)
                .accessibilityIdentifier(KoeAccessibilityID.Records.loadOlderButton)
        }
        .padding(.horizontal, AppSpacing.lg)
        .padding(.vertical, AppSpacing.md)
        .background(AppColors.surface1, in: RoundedRectangle(cornerRadius: AppRadii.cardOuter))
        .overlay(RoundedRectangle(cornerRadius: AppRadii.cardOuter).stroke(AppColors.border))
    }
}

struct RecordProjectFilterMenu: View {
    let distinctProjects: [String]
    @Binding var selectedProjectFilter: RecordProjectFilter

    var body: some View {
        Menu {
            Button("全部项目") { selectedProjectFilter = .all }
            Button("未归类") { selectedProjectFilter = .unassigned }
            if !distinctProjects.isEmpty {
                Divider()
                ForEach(distinctProjects, id: \.self) { name in
                    Button(name) { selectedProjectFilter = .project(name) }
                }
            }
        } label: {
            HStack(spacing: 6) {
                Image(systemName: "folder")
                Text(selectedProjectFilter.title)
                    .lineLimit(1)
            }
            .font(.system(size: AppFontSizes.xs, weight: .medium))
            .foregroundStyle(AppColors.textPrimary)
        }
        .menuStyle(.borderlessButton)
        .tint(AppColors.textPrimary)
        .fixedSize()
        .padding(.horizontal, 10)
        .frame(minHeight: 30)
        .background(AppColors.surface1, in: RoundedRectangle(cornerRadius: AppRadii.control, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: AppRadii.control, style: .continuous).stroke(AppColors.border.opacity(0.8), lineWidth: 0.5))
        .accessibilityIdentifier(KoeAccessibilityID.Records.projectFilterMenu)
        .accessibilityValue(selectedProjectFilter.title)
    }
}

struct RecordSortOrderMenu: View {
    @Binding var sortOrder: RecordSortOrder

    var body: some View {
        Menu {
            ForEach(RecordSortOrder.allCases) { order in
                Button {
                    sortOrder = order
                } label: {
                    if sortOrder == order {
                        Label(order.title, systemImage: "checkmark")
                    } else {
                        Text(order.title)
                    }
                }
            }
        } label: {
            HStack(spacing: 6) {
                Image(systemName: "arrow.up.arrow.down")
                Text(sortOrder.title)
            }
            .font(.system(size: AppFontSizes.xs, weight: .medium))
            .foregroundStyle(AppColors.textPrimary)
        }
        .menuStyle(.borderlessButton)
        .tint(AppColors.textPrimary)
        .fixedSize()
        .padding(.horizontal, 10)
        .frame(minHeight: 30)
        .background(AppColors.surface1, in: RoundedRectangle(cornerRadius: AppRadii.control, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: AppRadii.control, style: .continuous).stroke(AppColors.border.opacity(0.8), lineWidth: 0.5))
        .accessibilityIdentifier(KoeAccessibilityID.Records.sortOrderMenu)
        .accessibilityValue(sortOrder.rawValue)
    }
}

struct RecordSelectionControlStrip: View {
    let visibleCount: Int
    let selectedCount: Int
    let allVisibleSelected: Bool
    let onToggleSelectAll: () -> Void
    let onClearSelection: () -> Void

    var body: some View {
        HStack(spacing: 12) {
            KoeActionButton(
                allVisibleSelected ? "取消全选" : "全选当前列表 (\(visibleCount))",
                systemImage: allVisibleSelected ? "checkmark.square.fill" : "square",
                action: onToggleSelectAll
            )
            .accessibilityIdentifier(KoeAccessibilityID.Records.selectAllButton)
            .accessibilityValue(allVisibleSelected ? "selected" : "unselected")
            Text("已选 \(selectedCount) 条")
                .font(.system(size: AppFontSizes.xs))
                .foregroundStyle(AppColors.textSecondary)
                .monospacedDigit()
            Spacer()
            if selectedCount > 0 {
                Button(action: onClearSelection) {
                    Text("清空选择")
                        .font(.system(size: AppFontSizes.xs))
                        .foregroundStyle(AppColors.textSecondary)
                        .padding(.horizontal, 8)
                        .frame(minHeight: 30)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .accessibilityIdentifier(KoeAccessibilityID.Records.clearSelectionButton)
            }
        }
        .padding(.horizontal, 14)
        .padding(.vertical, 10)
        .background(AppColors.bgPanel, in: RoundedRectangle(cornerRadius: AppRadii.control))
        .overlay(RoundedRectangle(cornerRadius: AppRadii.control).stroke(AppColors.border))
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier(KoeAccessibilityID.Records.selectionStrip)
    }
}

struct RecordFilterPill: View {
    let category: RecordFilterCategory
    let title: String
    let count: Int?
    let isSelected: Bool
    let action: () -> Void

    var body: some View {
        Button(action: action) {
            HStack(spacing: 5) {
                Text(title)
                if let count {
                    Text("\(count)").monospacedDigit()
                }
            }
            .font(.system(size: AppFontSizes.xs, weight: isSelected ? .semibold : .regular))
            .foregroundStyle(isSelected ? AppColors.textPrimary : AppColors.textSecondary)
            .lineLimit(1)
            .fixedSize(horizontal: true, vertical: false)
            .padding(.horizontal, 10)
            .frame(minHeight: 28)
            .background(
                isSelected ? AppColors.accentSoft : AppColors.surface1,
                in: RoundedRectangle(cornerRadius: AppRadii.control, style: .continuous)
            )
            .overlay(
                RoundedRectangle(cornerRadius: AppRadii.control, style: .continuous)
                    .stroke((isSelected ? AppColors.accent.opacity(0.4) : AppColors.border).opacity(0.85), lineWidth: 0.5)
            )
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .focusEffectDisabled()
        .accessibilityIdentifier(KoeAccessibilityID.Records.filterPill(category.rawValue))
        .accessibilityValue(isSelected ? "selected" : "unselected")
    }
}
