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
        case 0: "用 USB-C 连接充电仓，在「文件」中选择内录目录。只读导入，不会清理实体卡。"
        case 1: "已记住 1 卷。单麦点「刷新导入」，双麦点「再添一卷」一起导入。"
        default: "已记住 \(importer.rememberedCount) 卷。刷新时会一起导入已连接的卷。"
        }
    }

    var body: some View {
        let remembered = importer.rememberedCount > 0
        let preferredExpansion = expanded ?? (remembered || !importer.message.isEmpty)
        let isExpanded = importer.busy || preferredExpansion
        VStack(alignment: .leading, spacing: 10) {
            Divider()
            Button {
                expanded = !preferredExpansion
            } label: {
                Label("DJI 充电仓 · USB-C", systemImage: isExpanded ? "chevron.down" : "chevron.right")
                    .frame(minHeight: 44)
            }
            .accessibilityIdentifier("dji-case-card-toggle")
            .accessibilityValue(isExpanded ? "已展开" : "已收起")
            if isExpanded {
                Text(instructions)
                    .font(IOSFonts.footnote)
                    .foregroundStyle(IOSColors.textSecondary)
                if !selectionError.isEmpty { Text(selectionError) }
                if !importer.message.isEmpty { Text(importer.message) }
                if remembered {
                    DjiRefreshButton(importer: importer)
                    HStack(spacing: 20) {
                        if importer.rememberedCount < 4 {
                            Button("再添一卷") { choosing = true }
                                .accessibilityIdentifier("dji-import-select")
                        }
                        Button("清除记忆") {
                            selectionError = ""
                            expanded = false
                            importer.clear()
                        }
                    }
                    .frame(minHeight: 44)
                    .disabled(importer.busy)
                } else {
                    Button("选择充电仓目录") { choosing = true }
                        .frame(minHeight: 44)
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

struct IOSDjiImportShortcut: View {
    let importer: DjiStagedVolumeImporter

    var body: some View {
        IOSCard {
            VStack(alignment: .leading, spacing: 6) {
                HStack {
                    Label("DJI 充电仓", systemImage: "externaldrive")
                    Spacer()
                    DjiRefreshButton(importer: importer)
                }
                if !importer.message.isEmpty {
                    Text(importer.message).font(IOSFonts.footnote)
                }
            }
        }
    }
}

private struct DjiRefreshButton: View {
    let importer: DjiStagedVolumeImporter

    var body: some View {
        Button("刷新导入") { Task { await importer.refresh() } }
            .frame(minHeight: 44)
            .disabled(importer.busy)
            .accessibilityIdentifier("dji-import-refresh")
    }
}
