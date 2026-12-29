import KoeAppleCore
import SwiftUI

struct IOSTaskCard: View {
    let store: HostSessionStore
    let task: TaskSnapshot
    let onOpenSource: (SourceSnapshot) -> Void
    @State private var editing = false

    var body: some View {
        IOSCard {
            VStack(alignment: .leading, spacing: 10) {
                HStack(alignment: .top, spacing: 8) {
                    if task.state == "accepted" {
                        Button {
                            store.send(.completeTask(itemId: task.id, completed: !task.completed))
                        } label: {
                            Image(systemName: task.completed ? "checkmark.circle.fill" : "circle")
                                .font(IOSFonts.title3)
                                .foregroundStyle(task.completed ? IOSColors.success : IOSColors.textMuted)
                                .frame(width: 44, height: 44)
                                .contentShape(Rectangle())
                        }
                        .buttonStyle(.plain)
                        .padding(.leading, -10)
                        .padding(.top, -8)
                        .accessibilityLabel(task.completed ? "标记未完成" : "标记已完成")
                    }

                    VStack(alignment: .leading, spacing: 6) {
                        Text(task.text)
                            .font(IOSFonts.subheadlineMedium)
                            .foregroundStyle(IOSColors.textPrimary)
                            .strikethrough(task.completed)
                        if let hint = task.relatedHint {
                            Text(hint.label)
                                .font(IOSFonts.caption)
                                .foregroundStyle(IOSColors.warning)
                                .lineLimit(2)
                        }
                        HStack(spacing: 8) {
                            IOSBadge(
                                task.state == "dismissed" ? "已忽略" : (task.state == "proposed" ? "待确认" : "已采纳"),
                                tint: task.state == "proposed" ? IOSColors.warning : IOSColors.success
                            )
                            if let due = task.due, !due.isEmpty {
                                Text("截止 \(due)")
                                    .font(IOSFonts.caption)
                                    .foregroundStyle(IOSColors.textMuted)
                            }
                        }
                    }
                    Spacer()
                }

                if task.state == "proposed" {
                    HStack(spacing: 8) {
                        IOSPrimaryButton("采纳", systemImage: "checkmark", isPrimary: true) {
                            store.send(.reviewItem(itemId: task.id, decision: .accept))
                        }
                        .accessibilityIdentifier("review-accept-\(task.id)")
                        IOSPrimaryButton("忽略", systemImage: "xmark", isPrimary: false) {
                            store.send(.reviewItem(itemId: task.id, decision: .dismiss))
                        }
                        .accessibilityIdentifier("review-dismiss-\(task.id)")
                    }
                } else if task.state == "accepted" {
                    IOSInlineTextButton("编辑待办", systemImage: "pencil") {
                        editing = true
                    }
                    .accessibilityIdentifier("review-edit-\(task.id)")
                } else if task.state == "dismissed" {
                    IOSInlineTextButton("恢复", systemImage: "arrow.uturn.backward") {
                        store.send(.reviewItem(itemId: task.id, decision: .reset))
                    }
                    .accessibilityIdentifier("review-reset-\(task.id)")
                }

                if !task.sources.isEmpty {
                    ScrollView(.horizontal, showsIndicators: false) {
                        HStack(spacing: 8) {
                            ForEach(task.sources) { source in
                                IOSSourceLink(source: source) {
                                    onOpenSource(source)
                                }
                            }
                        }
                    }
                }
            }
        }
        .sheet(isPresented: $editing) {
            IOSItemEditorSheet(store: store, task: task)
                .tint(IOSColors.brand)
        }
    }
}

struct IOSMemoryCard: View {
    let store: HostSessionStore
    let memory: MemorySnapshot
    let onOpenSource: (SourceSnapshot) -> Void
    @State private var editing = false

    var body: some View {
        IOSCard {
            VStack(alignment: .leading, spacing: 10) {
                HStack(alignment: .top, spacing: 8) {
                    Text(memory.text)
                        .font(IOSFonts.subheadline)
                        .foregroundStyle(IOSColors.textPrimary)
                        .fixedSize(horizontal: false, vertical: true)
                    Spacer(minLength: 4)
                    IOSBadge(
                        memory.state == "dismissed" ? "已忽略" : (memory.state == "proposed" ? "待确认" : "已记住"),
                        tint: memory.state == "proposed" ? IOSColors.warning : IOSColors.success
                    )
                }

                if let hint = memory.relatedHint {
                    Text(hint.label)
                        .font(IOSFonts.caption)
                        .foregroundStyle(IOSColors.warning)
                        .lineLimit(2)
                }

                if memory.state == "proposed" {
                    HStack(spacing: 8) {
                        IOSPrimaryButton("记住", systemImage: "checkmark", isPrimary: true) {
                            store.send(.reviewItem(itemId: memory.id, decision: .accept))
                        }
                        .accessibilityIdentifier("review-accept-\(memory.id)")
                        IOSPrimaryButton("忽略", systemImage: "xmark", isPrimary: false) {
                            store.send(.reviewItem(itemId: memory.id, decision: .dismiss))
                        }
                        .accessibilityIdentifier("review-dismiss-\(memory.id)")
                    }
                } else if memory.state == "accepted" {
                    HStack(spacing: 8) {
                        IOSInlineTextButton("编辑记忆", systemImage: "pencil") {
                            editing = true
                        }
                        .accessibilityIdentifier("review-edit-\(memory.id)")
                        IOSInlineTextButton("移除", systemImage: "trash", role: .destructive) {
                            store.send(.reviewItem(itemId: memory.id, decision: .dismiss))
                        }
                        .accessibilityIdentifier("review-dismiss-\(memory.id)")
                    }
                } else if memory.state == "dismissed" {
                    IOSInlineTextButton("恢复", systemImage: "arrow.uturn.backward") {
                        store.send(.reviewItem(itemId: memory.id, decision: .reset))
                    }
                    .accessibilityIdentifier("review-reset-\(memory.id)")
                }

                if !memory.sources.isEmpty {
                    ScrollView(.horizontal, showsIndicators: false) {
                        HStack(spacing: 8) {
                            ForEach(memory.sources) { source in
                                IOSSourceLink(source: source) {
                                    onOpenSource(source)
                                }
                            }
                        }
                    }
                }
            }
        }
        .sheet(isPresented: $editing) {
            IOSItemEditorSheet(store: store, memory: memory)
                .tint(IOSColors.brand)
        }
    }
}
