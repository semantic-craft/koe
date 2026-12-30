import SwiftUI

/// The host supplies the queue order, total count and resume position for both Apple clients.
public struct TodayRecordingActions: View {
    let today: TodaySlice
    let secondary: Color
    let open: (HostCommand) -> Void
    @State private var expanded = false
    @Environment(\.dynamicTypeSize) private var typeSize

    public init(today: TodaySlice, secondary: Color, open: @escaping (HostCommand) -> Void) {
        self.today = today
        self.secondary = secondary
        self.open = open
    }

    public var body: some View {
        let queue = today.pendingQueue
        VStack(alignment: .leading, spacing: 8) {
            if let resume = today.resumeListening {
                resumeButton(resume)
                if !queue.items.isEmpty { Divider() }
            }
            if !queue.items.isEmpty {
                HStack {
                    Text("待处理录音 · \(queue.totalCount) 条")
                        .font(.headline)
                        .accessibilityAddTraits(.isHeader)
                    Spacer()
                    if queue.items.count > 1 {
                        Button {
                            expanded.toggle()
                        } label: {
                            Text(expanded ? "收起" : "展开")
                                .font(.subheadline)
                                .frame(minWidth: 44, minHeight: controlHeight, alignment: .trailing)
                                .contentShape(Rectangle())
                        }
                        .accessibilityLabel(expanded ? "收起待处理录音" : "展开待处理录音")
                        .accessibilityIdentifier("today-pending-recordings-toggle")
                        .buttonStyle(.plain)
                        .foregroundStyle(.tint)
                    }
                }
                ForEach(queue.items.prefix(expanded ? 20 : 1)) { item in
                    if item.id != queue.items.first?.id { Divider() }
                    pendingButton(item)
                }
                if expanded && queue.totalCount > 20 {
                    Text("仅显示前 20 条").font(.footnote).foregroundStyle(secondary)
                }
            }
        }
    }

    private var controlHeight: CGFloat {
        #if os(iOS)
        44
        #else
        24
        #endif
    }

    private var rowLayout: AnyLayout {
        typeSize.isAccessibilitySize
            ? AnyLayout(VStackLayout(alignment: .leading, spacing: 4))
            : AnyLayout(HStackLayout(spacing: 8))
    }

    private func resumeButton(_ resume: ResumeListeningSnapshot) -> some View {
        Button {
            open(.resumeListening(recordId: resume.recordId))
        } label: {
            HStack(spacing: 12) {
                Image(systemName: "play.circle")
                    .font(.title2)
                    .foregroundStyle(.tint)
                    .accessibilityHidden(true)
                rowLayout {
                    VStack(alignment: .leading, spacing: 4) {
                        Text("继续回听").font(.headline)
                        Text(resume.title).font(.subheadline).lineLimit(2)
                    }
                    .frame(maxWidth: .infinity, alignment: .leading)
                    Text("\(TimeLabel.duration(resume.positionMs)) / \(TimeLabel.duration(resume.durationMs))")
                        .font(.callout.monospacedDigit())
                        .foregroundStyle(secondary)
                        .layoutPriority(1)
                }
            }
            .frame(maxWidth: .infinity, minHeight: controlHeight, alignment: .leading)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityIdentifier("today-resume-listening")
    }

    private func pendingButton(_ item: PendingRecordingSnapshot) -> some View {
        Button {
            open(.openPending(recordId: item.recordId))
        } label: {
            HStack(spacing: 8) {
                rowLayout {
                    Text(item.title)
                        .font(.body)
                        .lineLimit(2)
                        .frame(maxWidth: .infinity, alignment: .leading)
                    Text(item.reason)
                        .font(.subheadline)
                        .foregroundStyle(secondary)
                        .layoutPriority(1)
                }
                Image(systemName: "chevron.right")
                    .font(.caption.weight(.medium))
                    .foregroundStyle(secondary)
                    .accessibilityHidden(true)
            }
            .frame(maxWidth: .infinity, minHeight: controlHeight, alignment: .leading)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityIdentifier("today-pending-recording-\(item.recordId)")
    }
}
