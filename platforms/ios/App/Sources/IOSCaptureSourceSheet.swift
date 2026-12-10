import KoeAppleCore
import SwiftUI

struct IOSCaptureSourceButton: View {
    let store: HostSessionStore
    let title: String
    @State private var showingSources = false

    var body: some View {
        Button {
            showingSources = true
        } label: {
            IOSMenuPillLabel(title: title, systemImage: "mic")
        }
        .buttonStyle(.plain)
        .accessibilityIdentifier("capture-source-picker")
        .accessibilityHint("选择录音输入源")
        .sheet(isPresented: $showingSources) {
            IOSCaptureSourceSheet(store: store)
                .tint(IOSColors.brand)
        }
    }
}

struct IOSCaptureSourceSheet: View {
    let store: HostSessionStore
    @Environment(\.dismiss) private var dismiss
    @State private var selectionError: String?

    private var studio: CaptureStudioSnapshot { store.captureStudio.studio }
    private var effectiveSource: String { studio.activeSource ?? studio.selectedSource }
    private var isAutoMode: Bool { studio.selectionMode == "auto" }

    var body: some View {
        NavigationStack {
            List {
                Section {
                    sourceRow("自动优先", key: "auto", selected: isAutoMode, showsActiveBadge: false)
                    sourceRow(
                        "Soundcore Work 录音豆",
                        key: "bean",
                        selected: !isAutoMode && effectiveSource == "bean",
                        showsActiveBadge: isAutoMode && effectiveSource == "bean"
                    )
                    if studio.inputs.isEmpty {
                        sourceRow(
                            "系统默认麦克风",
                            key: "system_default",
                            selected: !isAutoMode && effectiveSource == "system_default",
                            showsActiveBadge: isAutoMode && effectiveSource == "system_default"
                        )
                    }
                    ForEach(studio.inputs) { input in
                        let matchesInput = effectiveSource == input.sourceKey
                            || (effectiveSource == "system_default" && input.isDefault)
                        sourceRow(
                            input.name,
                            key: input.sourceKey,
                            selected: !isAutoMode && matchesInput,
                            showsActiveBadge: isAutoMode && matchesInput,
                            detail: input.isDefault ? "\(input.badge) · 系统默认" : input.badge
                        )
                    }
                } footer: {
                    if store.captureStudio.isRecordingLocked {
                        Text("正在录音，请先结束当前录音再切换输入源。")
                    } else if let selectionError {
                        Text(selectionError).foregroundStyle(IOSColors.danger)
                    }
                }
                Section("本机音频存储") {
                    if let storage = studio.audioStorage {
                        LabeledContent("音频文件", value: "\(storage.fileCount) 个")
                        LabeledContent("占用空间", value: ByteCountFormatter.string(
                            fromByteCount: Int64(clamping: storage.totalBytes), countStyle: .file))
                    } else {
                        Text("暂无音频存储统计").foregroundStyle(.secondary)
                    }
                }
            }
            .scrollContentBackground(.hidden)
            .background(IOSColors.bgPanel)
            .navigationTitle("录音输入源")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .confirmationAction) {
                    Button("完成") { dismiss() }
                        .accessibilityIdentifier("source-sheet-close")
                }
            }
        }
        .tint(IOSColors.brand)
        .presentationDetents([.fraction(0.76), .large])
        .presentationDragIndicator(.visible)
        .presentationBackground(IOSColors.bgPanel)
    }

    private func sourceRow(
        _ title: String,
        key: String,
        selected: Bool,
        showsActiveBadge: Bool,
        detail: String? = nil
    ) -> some View {
        Button {
            selectionError = store.sendReturningError(.selectCaptureSource(source: key))
        } label: {
            HStack(spacing: 10) {
                VStack(alignment: .leading, spacing: 3) {
                    Text(title)
                        .font(IOSFonts.subheadlineMedium)
                        .foregroundStyle(IOSColors.textPrimary)
                    if let detail {
                        Text(detail)
                            .font(IOSFonts.caption)
                            .foregroundStyle(IOSColors.textMuted)
                    }
                }
                Spacer()
                if selected {
                    Image(systemName: "checkmark")
                        .font(IOSFonts.footnoteSemibold)
                        .foregroundStyle(IOSColors.brand)
                } else if showsActiveBadge {
                    IOSBadge("当前生效", tint: IOSColors.brand)
                }
            }
            .frame(minHeight: 36)
            .contentShape(Rectangle())
        }
        .foregroundStyle(IOSColors.textPrimary)
        .disabled(store.captureStudio.isRecordingLocked)
        .accessibilityAddTraits((selected || showsActiveBadge) ? .isSelected : [])
        .accessibilityIdentifier("source-\(key)")
    }
}
