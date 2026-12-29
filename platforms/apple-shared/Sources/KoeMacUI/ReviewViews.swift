import SwiftUI

enum ReviewTab {
    case actions, memory
}

struct TasksView: View {
    let store: HostSessionStore
    var initialTab: ReviewTab = .actions

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            KoeSegmentedControl(
                selection: Binding(
                    get: { initialTab },
                    set: { store.send(.navigate(section: $0 == .memory ? "memory" : "tasks")) }
                ),
                options: [
                    KoeSegmentedOption(value: ReviewTab.actions, title: "行动"),
                    KoeSegmentedOption(value: ReviewTab.memory, title: "记忆"),
                ]
            )
            .padding(.horizontal, AppSpacing.page)
            .padding(.top, AppSpacing.lg)
            .accessibilityIdentifier(KoeAccessibilityID.Review.tabPicker)
            .accessibilityValue(initialTab == .memory ? "memory" : "actions")

            switch initialTab {
            case .actions: ActionsView(store: store)
            case .memory: MemoryView(store: store)
            }
        }
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier(KoeAccessibilityID.Review.page)
    }
}

private struct ActionsView: View {
    let store: HostSessionStore
    @State private var filter = "active"
    private var items: [TaskSnapshot] {
        store.tasks.filter { item in
            switch filter {
            case "completed": return item.completed && item.state == "accepted"
            case "dismissed": return item.state == "dismissed"
            default: return !item.completed && item.state != "dismissed"
            }
        }
    }

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: AppSpacing.lg) {
                HStack(alignment: .center, spacing: AppSpacing.md) {
                    PageHeading(title: "行动")
                    Spacer()
                    KoeSegmentedControl(
                        selection: $filter,
                        options: [
                            KoeSegmentedOption(value: "active", title: "待处理"),
                            KoeSegmentedOption(value: "completed", title: "已完成"),
                            KoeSegmentedOption(value: "dismissed", title: "已忽略"),
                        ]
                    )
                    .accessibilityIdentifier(KoeAccessibilityID.Review.taskFilterPicker)
                    .accessibilityValue(filter)
                }

                if items.isEmpty {
                    EmptyState(icon: "checkmark.circle", title: "这里暂时没有待办", detail: "在记录原文中选择“设为待办”，或整理纪要后确认提取的行动。")
                } else {
                    LazyVStack(spacing: 0) {
                        ForEach(Array(items.enumerated()), id: \.element.id) { index, item in
                            TaskRow(item: item, store: store, showBottomDivider: index < items.count - 1)
                        }
                    }
                    .background(AppColors.surface1, in: RoundedRectangle(cornerRadius: AppRadii.cardOuter, style: .continuous))
                    .overlay(RoundedRectangle(cornerRadius: AppRadii.cardOuter, style: .continuous).stroke(AppColors.border.opacity(0.8), lineWidth: 0.5))
                    .accessibilityElement(children: .contain)
                    .accessibilityIdentifier(KoeAccessibilityID.Review.taskList)
                }
            }
            .padding(AppSpacing.page)
            .frame(maxWidth: 960, alignment: .leading)
            .frame(maxWidth: .infinity, alignment: .leading)
        }
    }
}

struct TaskRow: View {
    let item: TaskSnapshot
    let store: HostSessionStore
    var showBottomDivider: Bool = false
    @State private var editing = false
    @State private var isHovered = false

    var body: some View {
        HStack(alignment: .top, spacing: AppSpacing.md) {
            if item.state == "accepted" {
                Button { store.send(.completeTask(itemId: item.id, completed: !item.completed)) } label: {
                    Image(systemName: item.completed ? "checkmark.circle.fill" : "circle")
                        .font(.system(size: AppFontSizes.md))
                        .foregroundStyle(item.completed ? AppColors.success : AppColors.textMuted)
                        .frame(width: 24, height: 24)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .focusEffectDisabled()
                .help(item.completed ? "恢复待办" : "完成待办")
                .accessibilityLabel(item.completed ? "恢复待办" : "完成待办")
                .accessibilityIdentifier(KoeAccessibilityID.Review.taskCompleteButton(item.id))
                .accessibilityValue(item.completed ? "completed" : "pending")
            } else {
                Image(systemName: "checklist")
                    .font(.system(size: AppFontSizes.sm))
                    .foregroundStyle(AppColors.textSecondary)
                    .frame(width: 24, height: 24)
            }

            VStack(alignment: .leading, spacing: 4) {
                Text(item.text)
                    .font(.system(size: AppFontSizes.sm))
                    .strikethrough(item.completed)
                    .foregroundStyle(item.completed ? AppColors.textMuted : AppColors.textPrimary)
                    .fixedSize(horizontal: false, vertical: true)
                if let hint = item.relatedHint {
                    Text(hint.label)
                        .font(.system(size: AppFontSizes.xs))
                        .foregroundStyle(AppColors.warning)
                        .lineLimit(1)
                }
                HStack(spacing: AppSpacing.sm) {
                    if let due = item.due {
                        Text(due)
                            .font(.system(size: AppFontSizes.xs))
                            .foregroundStyle(AppColors.textMuted)
                    }
                    if let source = item.sources.first { SourceLink(source: source, store: store) }
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)

            if item.state == "proposed" {
                HStack(spacing: AppSpacing.sm) {
                    KoeActionButton("确认待办", isPrimary: true) { review(.accept) }
                        .accessibilityIdentifier(KoeAccessibilityID.Review.taskAcceptButton(item.id))
                    KoeActionButton("忽略") { review(.dismiss) }
                        .accessibilityIdentifier(KoeAccessibilityID.Review.taskDismissButton(item.id))
                }
            } else if item.state == "dismissed" {
                KoeActionButton("恢复") { review(.reset) }
                    .accessibilityIdentifier(KoeAccessibilityID.Review.taskRestoreButton(item.id))
            } else {
                KoeInlineActionButton(title: "编辑", icon: "pencil") { editing = true }
                    .opacity(isHovered ? 1 : 0.001)
                    .accessibilityIdentifier(KoeAccessibilityID.Review.taskEditButton(item.id))
            }
        }
        .padding(.horizontal, AppSpacing.lg)
        .padding(.vertical, 11)
        .background(isHovered ? AppColors.hoverFill.opacity(0.45) : Color.clear)
        .overlay(alignment: .bottom) {
            if showBottomDivider {
                KoeHairlineDivider(leadingInset: 48)
            }
        }
        .contentShape(Rectangle())
        .onHover { hovering in isHovered = hovering }
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier(KoeAccessibilityID.Review.taskRow(item.id))
        .sheet(isPresented: $editing) {
            ItemEditor(store: store, id: item.id, initialText: item.text, initialDue: item.due, isTask: true)
        }
    }

    private func review(_ decision: ReviewDecision) { store.send(.reviewItem(itemId: item.id, decision: decision)) }
}

struct MemoryView: View {
    let store: HostSessionStore
    @State private var showDismissed = false
    private var items: [MemorySnapshot] {
        store.memories.filter { showDismissed ? $0.state == "dismissed" : $0.state != "dismissed" }
    }

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: AppSpacing.lg) {
                HStack(alignment: .center) {
                    PageHeading(title: "记忆")
                    Spacer()
                    Toggle("显示已忽略", isOn: $showDismissed)
                        .toggleStyle(.checkbox)
                        .font(.system(size: AppFontSizes.xs))
                        .accessibilityIdentifier(KoeAccessibilityID.Review.memoryShowDismissedToggle)
                }
                if items.isEmpty {
                    EmptyState(icon: "square.stack.3d.up", title: "让值得记住的内容留在这里", detail: "在记录中点击“记住”，或确认整理出的记忆。随时可以修改或移除。")
                } else {
                    LazyVStack(spacing: 0) {
                        ForEach(Array(items.enumerated()), id: \.element.id) { index, item in
                            MemoryRow(item: item, store: store, showBottomDivider: index < items.count - 1)
                        }
                    }
                    .background(AppColors.surface1, in: RoundedRectangle(cornerRadius: AppRadii.cardOuter, style: .continuous))
                    .overlay(RoundedRectangle(cornerRadius: AppRadii.cardOuter, style: .continuous).stroke(AppColors.border.opacity(0.8), lineWidth: 0.5))
                    .accessibilityElement(children: .contain)
                    .accessibilityIdentifier(KoeAccessibilityID.Review.memoryList)
                }
            }
            .padding(AppSpacing.page)
            .frame(maxWidth: 960, alignment: .leading)
            .frame(maxWidth: .infinity, alignment: .leading)
        }
    }
}

struct MemoryRow: View {
    let item: MemorySnapshot
    let store: HostSessionStore
    var showBottomDivider: Bool = false
    @State private var editing = false
    @State private var isHovered = false

    var body: some View {
        HStack(alignment: .top, spacing: AppSpacing.md) {
            Image(systemName: "bookmark")
                .font(.system(size: AppFontSizes.sm))
                .foregroundStyle(AppColors.textSecondary)
                .frame(width: 24, height: 24)
            VStack(alignment: .leading, spacing: 4) {
                Text(item.text)
                    .font(.system(size: AppFontSizes.sm))
                    .foregroundStyle(AppColors.textPrimary)
                    .lineSpacing(4)
                    .fixedSize(horizontal: false, vertical: true)
                if let hint = item.relatedHint {
                    Text(hint.label)
                        .font(.system(size: AppFontSizes.xs))
                        .foregroundStyle(AppColors.warning)
                        .lineLimit(1)
                }
                if let source = item.sources.first { SourceLink(source: source, store: store) }
            }
            .frame(maxWidth: .infinity, alignment: .leading)

            if item.state == "proposed" {
                HStack(spacing: AppSpacing.sm) {
                    KoeActionButton("记住这条", isPrimary: true) { review(.accept) }
                        .accessibilityIdentifier(KoeAccessibilityID.Review.memoryAcceptButton(item.id))
                    KoeActionButton("忽略") { review(.dismiss) }
                        .accessibilityIdentifier(KoeAccessibilityID.Review.memoryDismissButton(item.id))
                }
            } else if item.state == "dismissed" {
                KoeActionButton("恢复") { review(.reset) }
                    .accessibilityIdentifier(KoeAccessibilityID.Review.memoryRestoreButton(item.id))
            } else {
                Menu {
                    Button("编辑") { editing = true }
                    Button("移除") { review(.dismiss) }
                } label: {
                    Image(systemName: "ellipsis")
                        .foregroundStyle(AppColors.textSecondary)
                        .frame(width: 28, height: 28)
                }
                .menuStyle(.borderlessButton)
                .menuIndicator(.hidden)
                .tint(AppColors.textSecondary)
                .frame(width: 30)
                .opacity(isHovered ? 1 : 0.35)
                .accessibilityLabel("更多记忆操作")
                .accessibilityIdentifier(KoeAccessibilityID.Review.memoryMenu(item.id))
            }
        }
        .padding(.horizontal, AppSpacing.lg)
        .padding(.vertical, 11)
        .background(isHovered ? AppColors.hoverFill.opacity(0.45) : Color.clear)
        .overlay(alignment: .bottom) {
            if showBottomDivider {
                KoeHairlineDivider(leadingInset: 48)
            }
        }
        .contentShape(Rectangle())
        .onHover { hovering in isHovered = hovering }
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier(KoeAccessibilityID.Review.memoryRow(item.id))
        .sheet(isPresented: $editing) {
            ItemEditor(store: store, id: item.id, initialText: item.text, initialDue: nil, isTask: false)
        }
    }

    private func review(_ decision: ReviewDecision) { store.send(.reviewItem(itemId: item.id, decision: decision)) }
}

public struct ItemEditor: View {
    let store: HostSessionStore
    let id: String
    let isTask: Bool
    @State private var text: String
    @State private var due: String
    @Environment(\.dismiss) private var dismiss

    public init(store: HostSessionStore, id: String, initialText: String, initialDue: String?, isTask: Bool) {
        self.store = store
        self.id = id
        self.isTask = isTask
        _text = State(initialValue: initialText)
        _due = State(initialValue: initialDue ?? "")
    }

    public var body: some View {
        VStack(alignment: .leading, spacing: AppSpacing.lg) {
            Text(isTask ? "编辑待办" : "编辑记忆")
                .font(.system(size: AppFontSizes.md, weight: .semibold))
                .foregroundStyle(AppColors.textPrimary)
            TextEditor(text: $text)
                .font(.system(size: AppFontSizes.sm))
                .foregroundStyle(AppColors.textPrimary)
                .scrollContentBackground(.hidden)
                .padding(AppSpacing.sm)
                .frame(height: 120)
                .background(AppColors.surface1, in: RoundedRectangle(cornerRadius: AppRadii.cardInner))
                .overlay(RoundedRectangle(cornerRadius: AppRadii.cardInner).stroke(AppColors.border))
                .accessibilityIdentifier(KoeAccessibilityID.Review.itemEditorTextField)
            if isTask {
                TextField("截止日期，例如 2026-11-20（可留空）", text: $due)
                    .textFieldStyle(.roundedBorder)
                    .onSubmit { save() }
                    .accessibilityIdentifier(KoeAccessibilityID.Review.itemEditorDueField)
            }
            if let error = store.navigation.effectiveError {
                Text(error).font(.system(size: AppFontSizes.xs)).foregroundStyle(AppColors.danger)
            }
            HStack(spacing: AppSpacing.sm) {
                Spacer()
                KoeActionButton("取消") { dismiss() }
                    .accessibilityIdentifier(KoeAccessibilityID.Review.itemEditorCancelButton)
                KoeActionButton("保存", isPrimary: true) { save() }
                    .disabled(text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                    .accessibilityIdentifier(KoeAccessibilityID.Review.itemEditorSaveButton)
            }
        }
        .padding(AppSpacing.page)
        .frame(width: 470)
        .background(AppColors.surfaceElevated)
        .foregroundStyle(AppColors.textPrimary)
        .tint(AppColors.brandAccent)
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier(KoeAccessibilityID.Review.itemEditor)
    }

    private func save() {
        store.send(.editItem(itemId: id, text: text, due: due.isEmpty ? nil : due))
        if store.navigation.effectiveError == nil { dismiss() }
    }
}
