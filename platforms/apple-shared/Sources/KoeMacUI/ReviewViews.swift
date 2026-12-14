import SwiftUI

enum ReviewTab {
    case actions, memory
}

struct TasksView: View {
    let store: HostSessionStore
    var initialTab: ReviewTab = .actions

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            Picker("行动与记忆", selection: Binding(
                get: { initialTab },
                set: { store.send(.navigate(section: $0 == .memory ? "memory" : "tasks")) }
            )) {
                Text("行动").tag(ReviewTab.actions)
                Text("记忆").tag(ReviewTab.memory)
            }
            .labelsHidden()
            .pickerStyle(.segmented)
            .fixedSize()
            .padding(.horizontal, AppSpacing.page)
            .padding(.top, AppSpacing.xl)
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
            VStack(alignment: .leading, spacing: AppSpacing.xl) {
                PageHeading(title: "行动", subtitle: "从讨论中找到行动，由你决定是否开始。")
                Picker("显示待办", selection: $filter) {
                    Text("待处理").tag("active")
                    Text("已完成").tag("completed")
                    Text("已忽略").tag("dismissed")
                }
                .labelsHidden()
                .pickerStyle(.segmented)
                .fixedSize()
                .accessibilityIdentifier(KoeAccessibilityID.Review.taskFilterPicker)
                .accessibilityValue(filter)

                if items.isEmpty {
                    EmptyState(icon: "checkmark.circle", title: "这里暂时没有待办", detail: "在记录原文中选择“设为待办”，或整理纪要后确认提取的行动。")
                }
                LazyVStack(spacing: AppSpacing.md) {
                    ForEach(items) { item in TaskRow(item: item, store: store) }
                }
                .accessibilityElement(children: .contain)
                .accessibilityIdentifier(KoeAccessibilityID.Review.taskList)
                .accessibilityValue("\(items.count)")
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
    @State private var editing = false

    var body: some View {
        HStack(alignment: .top, spacing: AppSpacing.md) {
            if item.state == "accepted" {
                Button { store.send(.completeTask(itemId: item.id, completed: !item.completed)) } label: {
                    Image(systemName: item.completed ? "checkmark.circle.fill" : "circle")
                        .font(.system(size: AppFontSizes.md))
                        .foregroundStyle(item.completed ? AppColors.success : AppColors.textMuted)
                        .frame(width: 28, height: 28)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .help(item.completed ? "恢复待办" : "完成待办")
                .accessibilityLabel(item.completed ? "恢复待办" : "完成待办")
                .accessibilityIdentifier(KoeAccessibilityID.Review.taskCompleteButton(item.id))
                .accessibilityValue(item.completed ? "completed" : "pending")
            } else {
                Image(systemName: "checklist")
                    .font(.system(size: AppFontSizes.sm))
                    .foregroundStyle(AppColors.textSecondary)
                    .frame(width: 28, height: 28)
            }

            VStack(alignment: .leading, spacing: 6) {
                Text(item.text)
                    .font(.system(size: AppFontSizes.sm))
                    .strikethrough(item.completed)
                    .foregroundStyle(item.completed ? AppColors.textMuted : AppColors.textPrimary)
                    .fixedSize(horizontal: false, vertical: true)
                if let due = item.due {
                    Text(due)
                        .font(.system(size: AppFontSizes.xs))
                        .foregroundStyle(AppColors.textMuted)
                }
                if let source = item.sources.first { SourceLink(source: source, store: store) }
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
                    .accessibilityIdentifier(KoeAccessibilityID.Review.taskEditButton(item.id))
            }
        }
        .padding(AppSpacing.lg)
        .background(AppColors.surface1, in: RoundedRectangle(cornerRadius: AppRadii.cardOuter))
        .overlay(RoundedRectangle(cornerRadius: AppRadii.cardOuter).stroke(AppColors.border))
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier(KoeAccessibilityID.Review.taskRow(item.id))
        .accessibilityValue(item.completed ? "completed" : item.state)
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
            VStack(alignment: .leading, spacing: AppSpacing.xl) {
                HStack(alignment: .top) {
                    PageHeading(title: "记忆", subtitle: "留下有用的决定、偏好与事实，每一条都有来处。")
                    Spacer()
                    Toggle("显示已忽略", isOn: $showDismissed)
                        .toggleStyle(.checkbox)
                        .font(.system(size: AppFontSizes.xs))
                        .accessibilityIdentifier(KoeAccessibilityID.Review.memoryShowDismissedToggle)
                        .accessibilityValue(showDismissed ? "enabled" : "disabled")
                }
                if items.isEmpty {
                    EmptyState(icon: "square.stack.3d.up", title: "让值得记住的内容留在这里", detail: "在记录中点击“记住”，或确认整理出的记忆。随时可以修改或移除。")
                }
                LazyVStack(spacing: AppSpacing.md) {
                    ForEach(items) { item in MemoryRow(item: item, store: store) }
                }
                .accessibilityElement(children: .contain)
                .accessibilityIdentifier(KoeAccessibilityID.Review.memoryList)
                .accessibilityValue("\(items.count)")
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
    @State private var editing = false

    var body: some View {
        HStack(alignment: .top, spacing: AppSpacing.md) {
            Image(systemName: "bookmark.circle")
                .font(.system(size: AppFontSizes.md))
                .foregroundStyle(AppColors.textSecondary)
                .frame(width: 26, height: 26)
            VStack(alignment: .leading, spacing: AppSpacing.sm) {
                Text(item.text)
                    .font(.system(size: AppFontSizes.sm))
                    .foregroundStyle(AppColors.textPrimary)
                    .lineSpacing(5)
                    .fixedSize(horizontal: false, vertical: true)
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
                .accessibilityLabel("更多记忆操作")
                .accessibilityIdentifier(KoeAccessibilityID.Review.memoryMenu(item.id))
            }
        }
        .padding(AppSpacing.lg)
        .background(AppColors.surface1, in: RoundedRectangle(cornerRadius: AppRadii.cardOuter))
        .overlay(RoundedRectangle(cornerRadius: AppRadii.cardOuter).stroke(AppColors.border))
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier(KoeAccessibilityID.Review.memoryRow(item.id))
        .accessibilityValue(item.state)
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
