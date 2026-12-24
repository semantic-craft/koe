import KoeAppleCore
import SwiftUI

struct IOSWorkspaceCaptureHeader: View {
    let store: HostSessionStore
    let mode: CaptureMode
    let title: String
    let source: String
    let status: String
    let isActive: Bool
    let canStart: Bool

    var body: some View {
        IOSCard(borderColor: isActive ? IOSColors.live.opacity(0.4) : IOSColors.border) {
            VStack(alignment: .leading, spacing: 10) {
                HStack(alignment: .center, spacing: 8) {
                    Text(title)
                        .font(IOSFonts.headline)
                        .foregroundStyle(IOSColors.textPrimary)
                    Spacer(minLength: 4)
                    IOSBadge(status, tint: isActive ? IOSColors.brand : IOSColors.textSecondary)
                }
                ViewThatFits(in: .horizontal) {
                    HStack(spacing: 10) {
                        IOSCaptureSourceButton(store: store, title: source)
                        Spacer(minLength: 4)
                        actionControl
                    }
                    VStack(alignment: .leading, spacing: 8) {
                        IOSCaptureSourceButton(store: store, title: source)
                        actionControl
                    }
                }
            }
        }
    }

    @ViewBuilder
    private var actionControl: some View {
        if isActive {
            IOSCaptureActionButtons(store: store, mode: mode, identifierPrefix: "workspace-capture")
        } else {
            IOSPrimaryButton(mode == .quickNote ? "开始录音" : "开始\(mode.title)", systemImage: "mic.fill") {
                store.startCapture(mode, stayOnPage: true)
            }
            .disabled(!canStart)
            .accessibilityIdentifier("workspace-capture-start")
        }
    }
}

struct IOSWorkspaceExport: View {
    let title: String
    let request: (Bool, Bool) -> WorkspaceExportRequest
    @Environment(IOSFileActions.self) private var files
    @State private var includeAnalysis = true
    @State private var includeSources = true

    var body: some View {
        IOSCard {
            VStack(alignment: .leading, spacing: 10) {
                Toggle("附带 AI 分析", isOn: $includeAnalysis)
                    .tint(IOSColors.brand)
                Toggle("附带来源引用", isOn: $includeSources)
                    .tint(IOSColors.brand)
                IOSPrimaryButton(title, systemImage: "square.and.arrow.up", isPrimary: false) {
                    files.exportWorkspace(request(includeAnalysis, includeSources))
                }
            }
            .font(IOSFonts.subheadline)
        }
    }
}

struct IOSWorkspaceSources: View {
    let sources: [SourceSnapshot]
    let onOpenSource: (SourceSnapshot) -> Void

    var body: some View {
        ForEach(sources) { source in
            IOSSourceLink(source: source) { onOpenSource(source) }
        }
    }
}

struct IOSWorkspaceReviewRow: View {
    let item: WorkspaceSourcedItemSnapshot
    let store: HostSessionStore
    let onOpenSource: (SourceSnapshot) -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack(spacing: 6) {
                IOSBadge(item.kind == "task" ? "待办" : "记忆", tint: IOSColors.textSecondary)
                if item.state == "proposed" {
                    IOSBadge("待确认", tint: IOSColors.warning)
                } else if item.state == "accepted" {
                    IOSBadge(item.completed ? "已完成" : "已采纳", tint: IOSColors.success)
                }
                if let due = item.due {
                    Text(due)
                        .font(IOSFonts.caption)
                        .foregroundStyle(IOSColors.textMuted)
                }
            }
            Text(item.text)
                .font(IOSFonts.subheadline)
                .foregroundStyle(IOSColors.textPrimary)
            IOSWorkspaceSources(sources: item.sources, onOpenSource: onOpenSource)
            if item.state == "proposed" {
                HStack(spacing: 8) {
                    IOSPrimaryButton("采纳") { store.send(.reviewItem(itemId: item.id, decision: .accept)) }
                    IOSPrimaryButton("忽略", isPrimary: false) { store.send(.reviewItem(itemId: item.id, decision: .dismiss)) }
                }
            }
        }
    }
}

struct IOSWorkspaceTranscript: View {
    let segments: [SegmentSnapshot]
    let recordID: String?
    let title: String
    let onOpenSource: (SourceSnapshot) -> Void

    var body: some View {
        ForEach(segments) { segment in
            Button {
                if let recordID {
                    onOpenSource(SourceSnapshot(recordId: recordID, title: title, segment: segment))
                }
            } label: {
                VStack(alignment: .leading, spacing: 4) {
                    HStack(spacing: 6) {
                        if segment.timed != false {
                            Text(TimeLabel.duration(segment.startMs)).monospacedDigit()
                        }
                        if let speaker = segment.speaker { Text(speaker) }
                        Image(systemName: "arrow.up.right")
                    }
                    .font(IOSFonts.captionMedium)
                    .foregroundStyle(IOSColors.brand)
                    Text(segment.text)
                        .font(IOSFonts.subheadline)
                        .foregroundStyle(IOSColors.textPrimary)
                        .multilineTextAlignment(.leading)
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .contentShape(Rectangle())
            }.buttonStyle(.plain).disabled(recordID == nil)
        }
    }
}

// Snapshot strings have no server ID. Keep identical lines distinct when a draft repeats.
struct IOSWorkspaceLine: Identifiable {
    struct LineID: Hashable {
        let text: String
        let occurrence: Int
    }
    let id: LineID
    var text: String { id.text }

    static func keyed(_ lines: [String]) -> [Self] {
        var counts: [String: Int] = [:]
        return lines.map { line in
            counts[line, default: 0] += 1
            return Self(id: LineID(text: line, occurrence: counts[line, default: 0]))
        }
    }
}
