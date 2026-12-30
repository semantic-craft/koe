import SwiftUI
import UniformTypeIdentifiers

public struct LibraryBackupControls: View {
    private typealias Entry = LibraryBackupSnapshot.Entry
    private typealias Preview = LibraryBackupSnapshot.Preview
    private typealias Confirmation = LibraryBackupSnapshot.Confirmation

    private let store: HostSessionStore
    private let previewFile: (URL) async -> Void
    private let export: (Entry) async -> Void
    @State private var selectingFile = false
    @State private var fileOperation: String?
    @State private var confirmation: Confirmation?

    public init(store: HostSessionStore, previewFile: @escaping (URL) async -> Void,
                export: @escaping (LibraryBackupSnapshot.Entry) async -> Void) {
        self.store = store
        self.previewFile = previewFile
        self.export = export
    }

    public var body: some View {
        if let backup = store.settings.libraryBackup {
            VStack(alignment: .leading, spacing: 16) {
                if backup.busy || fileOperation != nil || !backup.status.isEmpty {
                    HStack {
                        if backup.busy || fileOperation != nil { ProgressView().controlSize(.small) }
                        Text(fileOperation ?? backup.status)
                    }
                    .accessibilityIdentifier("library-backup-status")
                }
                if let preview = backup.preview {
                    previewSection(preview)
                } else {
                    backupActions(backup)
                    Divider()
                    schedule(backup)
                    if !backup.entries.isEmpty {
                        Divider()
                        backupList(backup.entries)
                    }
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .disabled(backup.busy || fileOperation != nil)
            .fileImporter(isPresented: $selectingFile, allowedContentTypes: [.data]) { result in
                switch result {
                case .success(let url):
                    guard url.isFileURL, url.pathExtension.lowercased() == "koebackup" else {
                        store.reportNativeError("请选择 .koebackup 备份文件。")
                        return
                    }
                    performFileOperation("正在准备备份文件…") { await previewFile(url) }
                case .failure(let error):
                    if (error as? CocoaError)?.code != .userCancelled {
                        store.reportNativeError("无法选择备份文件：\(error.localizedDescription)")
                    }
                }
            }
            .alert(confirmation?.title ?? "", isPresented: Binding(
                get: { confirmation != nil }, set: { if !$0 { confirmation = nil } }
            ), presenting: confirmation) { action in
                Button(action.buttonTitle, role: .destructive) {
                    guard let command = action.command(in: store.settings.libraryBackup) else {
                        store.reportNativeError("备份状态已更新，请重新核对。")
                        return
                    }
                    store.send(command)
                }
                Button("取消", role: .cancel) {}
            } message: { action in
                Text(action.message)
            }
        }
    }

    private func performFileOperation(_ description: String, action: @escaping @MainActor () async -> Void) {
        guard fileOperation == nil, let backup = store.settings.libraryBackup,
              !backup.busy, backup.preview == nil else { return }
        fileOperation = description
        Task { @MainActor in
            defer { fileOperation = nil }
            await action()
        }
    }

    private func backupActions(_ backup: LibraryBackupSnapshot) -> some View {
        VStack(alignment: .leading, spacing: 10) {
            if backup.lastSuccessEpochSec > 0 {
                Text("上次备份 · \(backupDate(backup.lastSuccessEpochSec))").monospacedDigit()
            } else {
                Text("尚未备份").foregroundStyle(.primary.opacity(0.75))
            }
            Toggle("包含本机音频", isOn: Binding(
                get: { backup.includeAudio }, set: { store.send(backup.configure(includeAudio: $0)) }
            ))
            .accessibilityIdentifier("library-backup-audio")
            Text("手动和自动备份均包含文稿和事项，不含密钥。备份文件未加密，请妥善保管。")
                .font(.footnote).foregroundStyle(.primary.opacity(0.75))
            actionRow {
                Button("立即备份") { store.send(.createLibraryBackup) }
                    .buttonStyle(.borderedProminent)
                    .accessibilityIdentifier("library-backup-create")
                Button("选择备份文件…") { selectingFile = true }
                    .buttonStyle(.bordered)
                    .accessibilityIdentifier("library-backup-select")
            }
        }
    }

    private func schedule(_ backup: LibraryBackupSnapshot) -> some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack {
                Text("自动备份").accessibilityHidden(true)
                Picker("自动备份", selection: Binding(
                    get: { backup.intervalDays }, set: { store.send(backup.configure(intervalDays: $0)) }
                )) {
                    Text("关闭").tag(0)
                    Text("每天").tag(1)
                    Text("每 7 天").tag(7)
                    Text("每 30 天").tag(30)
                }
                .labelsHidden()
                .pickerStyle(.menu)
                .accessibilityIdentifier("library-backup-interval")
            }
            Stepper("保留最近 \(backup.keepCount) 份自动备份", value: Binding(
                get: { backup.keepCount }, set: { store.send(backup.configure(keepCount: $0)) }
            ), in: 1...30)
            .accessibilityIdentifier("library-backup-keep")
            Text("应用运行且空闲时自动备份。手动备份不受保留份数限制。")
                .font(.footnote).foregroundStyle(.primary.opacity(0.75))
        }
    }

    private func previewSection(_ preview: Preview) -> some View {
        VStack(alignment: .leading, spacing: 10) {
            Label("恢复预览", systemImage: "exclamationmark.triangle")
                .font(.headline)
            Text("备份时间 · \(backupDate(preview.createdEpochSec))").monospacedDigit()
            Text("\(preview.recordCount) 条记录 · \(audioSummary(preview.includeAudio, preview.audioCount))")
            Text(preview.warning).fontWeight(.medium)
            actionRow {
                Button("取消恢复") { store.send(.cancelLibraryRestore) }
                    .buttonStyle(.bordered)
                    .accessibilityIdentifier("library-backup-cancel")
                Button("恢复备份…", role: .destructive) { confirmation = .restore(preview) }
                    .buttonStyle(.bordered)
                    .disabled(preview.token.isEmpty)
                    .accessibilityIdentifier("library-backup-restore")
            }
        }
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("library-backup-preview")
    }

    private func backupList(_ entries: [Entry]) -> some View {
        LazyVStack(alignment: .leading, spacing: 12) {
            Text("本机备份 · \(entries.count) 份").font(.headline)
            ForEach(entries) { entry in
                VStack(alignment: .leading, spacing: 6) {
                    if entry.id != entries.first?.id { Divider().padding(.bottom, 6) }
                    Text("\(backupDate(entry.createdEpochSec)) · \(entry.scheduled ? "自动" : "手动")")
                        .fontWeight(.medium).monospacedDigit()
                    let size = ByteCountFormatter.string(fromByteCount: Int64(clamping: entry.byteCount), countStyle: .file)
                    Text("\(entry.recordCount) 条记录 · \(audioSummary(entry.includeAudio, entry.audioCount)) · \(size)")
                        .font(.callout).foregroundStyle(.primary.opacity(0.75))
                    actionRow {
                        Button("导出…") {
                            performFileOperation("正在准备导出…") { await export(entry) }
                        }
                        .accessibilityIdentifier("library-backup-export-\(entry.id)")
                        Button("预检") { store.send(.previewLibraryRestore(path: entry.path)) }
                            .accessibilityIdentifier("library-backup-preview-\(entry.id)")
                        Button("删除…", role: .destructive) { confirmation = .delete(entry) }
                            .accessibilityIdentifier("library-backup-delete-\(entry.id)")
                    }
                    .buttonStyle(.bordered)
                }
            }
        }
    }

    private func audioSummary(_ included: Bool, _ count: Int) -> String {
        included && count > 0 ? "\(count) 个音频文件" : "不含音频"
    }

    private func actionRow<Content: View>(@ViewBuilder content: () -> Content) -> some View {
        ViewThatFits(in: .horizontal) {
            HStack(spacing: 10, content: content).fixedSize(horizontal: true, vertical: false)
            VStack(alignment: .leading, spacing: 10, content: content)
        }
        #if os(iOS)
        .controlSize(.large)
        #endif
    }
}

private func backupDate(_ seconds: UInt64) -> String {
    Date(timeIntervalSince1970: Double(seconds))
        .formatted(.dateTime.year().month().day().hour().minute().locale(Locale(identifier: "zh_Hans_CN")))
}

private extension LibraryBackupSnapshot.Preview {
    var warning: String {
        "将替换当前 \(currentRecordCount) 条记录和本机音频。此操作不能撤销，请先备份当前资料。"
    }
}

private extension LibraryBackupSnapshot.Confirmation {
    var title: String {
        switch self {
        case .restore: "确认替换当前资料？"
        case .delete: "删除这份备份？"
        }
    }

    var buttonTitle: String {
        switch self {
        case .restore: "替换并恢复"
        case .delete: "删除备份"
        }
    }

    var message: String {
        switch self {
        case .restore(let preview):
            "将恢复 \(backupDate(preview.createdEpochSec)) 的备份。\n\(preview.warning)"
        case .delete(let entry):
            "只删除 \(backupDate(entry.createdEpochSec)) 的这份备份，现有资料不受影响。"
        }
    }
}
