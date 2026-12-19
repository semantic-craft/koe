import KoeAppleCore
import SwiftUI
import UniformTypeIdentifiers

struct IOSDjiImportCard: View {
    let importer: DjiStagedVolumeImporter
    @Binding var expanded: Bool?
    @State private var choosing = false
    @State private var selectionError = ""

    private var instructions: String {
        switch importer.rememberedCount {
        case 0: "在「文件」里选择发射器上存放 WAV 的文件夹。找不到磁盘时，检查充电盒是否支持导出、线缆能否传数据。"
        case 1: "选择文件夹不会自动导入第一支。单麦点「导入录音」，双麦再选另一支的文件夹，选好后一起导入。"
        default: "导入时会读取已连接的录音文件夹。添加文件夹后会自动一起导入。"
        }
    }

    var body: some View {
        let count = importer.rememberedCount
        let preferredExpansion = expanded ?? (count > 0 || !importer.message.isEmpty)
        let isExpanded = importer.busy || preferredExpansion
        VStack(alignment: .leading, spacing: 10) {
            Button {
                expanded = !preferredExpansion
            } label: {
                IOSRecordingDeviceLabel(
                    title: "DJI Mic Mini 2S",
                    icon: "externaldrive",
                    detail: count == 0 ? "发射器内录，接充电盒导入" : "已记住 \(count) 个录音文件夹",
                    chevron: isExpanded ? "chevron.up" : "chevron.down"
                )
            }
            .buttonStyle(.plain)
            .disabled(importer.busy)
            .accessibilityIdentifier("dji-case-card-toggle")
            .accessibilityValue(isExpanded ? "已展开" : "已收起")
            if isExpanded {
                Text(RecordingGuide.dji)
                    .accessibilityIdentifier("dji-recording-guide")
                Text(instructions)
                    .font(IOSFonts.footnote)
                    .foregroundStyle(IOSColors.textSecondary)
                Text("只读导入，保留设备原件。导入后到「记录」回听。")
                    .font(IOSFonts.footnote)
                    .foregroundStyle(IOSColors.textSecondary)
                if !selectionError.isEmpty { Text(selectionError).foregroundStyle(IOSColors.danger) }
                if !importer.message.isEmpty { Text(importer.message) }
                if count > 0 {
                    IOSPrimaryButton("导入录音", systemImage: "square.and.arrow.down", fillsWidth: true) {
                        Task {
                            selectionError = ""
                            await importer.refresh()
                        }
                    }
                    .disabled(importer.busy)
                    .accessibilityIdentifier("dji-import-refresh")
                    HStack(spacing: 12) {
                        if count < 4 {
                            Button(count == 1 ? "再选第 2 支" : "添加文件夹") { choosing = true }
                                .accessibilityIdentifier("dji-import-select")
                        }
                        Spacer(minLength: 0)
                        Button("忘记文件夹") {
                            selectionError = ""
                            expanded = false
                            importer.clear()
                        }
                    }
                    .frame(minHeight: 44)
                    .disabled(importer.busy)
                } else {
                    IOSPrimaryButton("选择录音文件夹", systemImage: "folder", fillsWidth: true) {
                        choosing = true
                    }
                    .disabled(importer.busy)
                    .accessibilityIdentifier("dji-import-select")
                }
            }
        }
        .font(IOSFonts.subheadlineMedium)
        .fileImporter(isPresented: $choosing, allowedContentTypes: [.folder], allowsMultipleSelection: false) { result in
            Task {
                do {
                    guard let url = try result.get().first else { return }
                    selectionError = ""
                    try await importer.remember(url)
                    if importer.rememberedCount > 1 { await importer.refresh() }
                } catch {
                    selectionError = error.localizedDescription
                }
            }
        }
    }
}
