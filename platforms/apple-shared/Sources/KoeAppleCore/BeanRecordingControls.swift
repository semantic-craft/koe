import SwiftUI

/// Both Apple clients use the device snapshot directly, including when the radio is offline.
public struct BeanRecordingControls: View {
    let device: DeviceSnapshot
    let send: (HostCommand) -> Void
    let openRecord: (String) -> Void
    @State private var showingHistory = false
    @State private var selectedRecord: String?

    public init(device: DeviceSnapshot, send: @escaping (HostCommand) -> Void,
                openRecord: @escaping (String) -> Void) {
        self.device = device
        self.send = send
        self.openRecord = openRecord
    }

    public var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            Toggle(isOn: Binding(
                get: { device.autoDownload },
                set: { send(.setBeanAutoDownload(enabled: $0)) }
            )) {
                Text("自动取回录音").frame(maxWidth: .infinity, alignment: .leading)
            }
            .toggleStyle(.switch)
            .accessibilityIdentifier("device-bean-auto-download")
            Text("关闭后，正在取回的录音会完成，仍可手动取回。")
                .font(.footnote)
                .foregroundStyle(.primary.opacity(0.75))
                .fixedSize(horizontal: false, vertical: true)
            if let history = device.catalogHistory {
                Button {
                    showingHistory = true
                } label: {
                    HStack {
                        Text("历史清单 · \(history.knownCount) 条")
                        Spacer()
                        if history.notListedCount > 0 {
                            Text("\(history.notListedCount) 条未列出").font(.footnote)
                        }
                        Image(systemName: "chevron.right").font(.caption)
                    }
                    #if os(iOS)
                    .frame(minHeight: 44)
                    #else
                    .frame(minHeight: 24)
                    #endif
                    .contentShape(Rectangle())
                }
                .buttonStyle(.borderless)
                .foregroundStyle(.tint)
                .accessibilityIdentifier("device-bean-catalog-history")
                .sheet(isPresented: $showingHistory, onDismiss: {
                    if let selectedRecord {
                        self.selectedRecord = nil
                        openRecord(selectedRecord)
                    }
                }) {
                    BeanCatalogHistorySheet(history: history) { recordID in
                        selectedRecord = recordID
                        showingHistory = false
                    }
                }
            }
        }
    }
}

struct BeanCatalogHistorySheet: View {
    let history: DeviceCatalogHistory
    let openRecord: (String) -> Void
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack {
                Text("历史清单 · \(history.knownCount) 条")
                    .font(.title3.weight(.semibold)).accessibilityAddTraits(.isHeader)
                Spacer()
                Button { dismiss() } label: {
                    Text("完成")
                        #if os(iOS)
                        .frame(minWidth: 44, minHeight: 44)
                        .contentShape(Rectangle())
                        #endif
                }
                .keyboardShortcut(.cancelAction)
                .accessibilityIdentifier("device-bean-history-close")
            }
            .padding(.horizontal, 20)
            .padding(.vertical, 16)
            Divider()
            ScrollView {
                LazyVStack(alignment: .leading, spacing: 14) {
                    VStack(alignment: .leading, spacing: 6) {
                        Text("\(history.current ? "本次核对" : "上次核对") · \(historyDate(history.lastCheckedEpochSec))")
                            .font(.headline)
                        Text("未列出 \(history.notListedCount) 条，其中 \(history.neverSavedCount) 条未曾保存到本机。")
                        Text("未列出不代表录音已删除。").foregroundStyle(.primary.opacity(0.75))
                    }
                    .font(.callout)
                    ForEach(history.entries) { entry in
                        Divider()
                        row(entry)
                    }
                }
                .padding(20)
            }
        }
        #if os(macOS)
        .frame(minWidth: 380, idealWidth: 470, minHeight: 320, idealHeight: 480)
        #endif
    }

    private func historyDate(_ seconds: UInt64) -> String {
        Date(timeIntervalSince1970: Double(seconds))
            .formatted(.dateTime.year().month().day().hour().minute().locale(Locale(identifier: "zh_Hans_CN")))
    }

    private func row(_ entry: DeviceCatalogHistory.Entry) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            Text("录音 \(String(entry.id)) · \(TimeLabel.duration(entry.durationMs))")
                .font(.body.weight(.medium)).monospacedDigit()
            Text(entry.status).font(.callout)
            Text("上次见到 · \(historyDate(entry.lastSeenEpochSec))")
                .font(.footnote).foregroundStyle(.primary.opacity(0.75))
            if let recordID = entry.recordId, !recordID.isEmpty {
                Button { openRecord(recordID) } label: {
                    Text("查看记录")
                        #if os(iOS)
                        .frame(minHeight: 44)
                        .contentShape(Rectangle())
                        #endif
                }
                .buttonStyle(.borderless)
                .foregroundStyle(.tint)
                .accessibilityIdentifier("device-bean-history-record-\(entry.id)")
            }
        }
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("device-bean-history-entry-\(entry.id)")
    }
}
