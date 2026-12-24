import SwiftUI

struct VoiceHighlight: Identifiable {
    let source: SourceSnapshot
    let segmentID: String
    let markMs: UInt64?
    let occurrence: Int

    var id: String { "\(source.id).\(occurrence)" }
    var time: String { TimeLabel.duration(markMs ?? source.startMs) }

    func command(in detail: RecordDetailSnapshot) -> HostCommand {
        detail.openSourceCommand(for: source, markMs: markMs)
    }

    static func targets(in detail: RecordDetailSnapshot) -> [Self] {
        RecordDetailSnapshot.deduplicatedHighlights(detail.highlights).flatMap { source -> [Self] in
            let segment = detail.segment(for: source)
            guard let segmentID = segment?.id ?? (detail.inputVersion == nil ? source.segmentId : nil) else {
                return []
            }
            let marks = source.marksMs.isEmpty ? segment?.marksMs ?? [] : source.marksMs
            if marks.isEmpty {
                return [Self(source: source, segmentID: segmentID, markMs: nil, occurrence: 0)]
            }
            return marks.enumerated().map { index, mark in
                Self(source: source, segmentID: segmentID, markMs: mark, occurrence: index)
            }
        }
    }
}

struct VoiceMarkLinks: View {
    let marks: [UInt64]
    let open: (UInt64) -> Void

    var body: some View {
        if !marks.isEmpty {
            ForEach(marks.indices, id: \.self) { index in
                let time = TimeLabel.duration(marks[index])
                Button { open(marks[index]) } label: {
                    Label(time, systemImage: "star.fill")
                        .font(.caption.weight(.medium))
                        .monospacedDigit()
                        .foregroundStyle(AppColors.brandAccent)
                }
                .buttonStyle(.bordered)
                .controlSize(.small)
                .accessibilityLabel("手动标记 \(time)，第 \(index + 1) 次")
            }
        }
    }
}
