import SwiftUI

struct ReadingOutline: View {
    let minutes: StructuredMinutesSnapshot
    let detail: RecordDetailSnapshot
    let jump: (SegmentSnapshot, UInt64?) -> Void

    var body: some View {
        ForEach(minutes.sections(recordTitle: detail.title)) { section in
            KoeCard {
                VStack(alignment: .leading, spacing: AppSpacing.md) {
                    Text(section.heading)
                        .font(.system(size: AppFontSizes.md, weight: .semibold))
                        .foregroundStyle(AppColors.textPrimary)
                    if !section.body.isEmpty {
                        Text(section.body).lineSpacing(6).textSelection(.enabled)
                    }
                    citations(section.citations, key: section.id)
                    ForEach(section.points.indices, id: \.self) { index in
                        let point = section.points[index]
                        HStack(alignment: .firstTextBaseline) {
                            Text("•").foregroundStyle(AppColors.brandAccent)
                            VStack(alignment: .leading, spacing: AppSpacing.sm) {
                                Text(point.label).lineSpacing(4).textSelection(.enabled)
                                citations(point.citations, key: "\(section.id).\(index)")
                            }
                        }
                    }
                }
                .font(.system(size: AppFontSizes.sm))
                .foregroundStyle(AppColors.textSecondary)
            }
        }
    }

    @ViewBuilder private func citations(_ ids: [String], key: String) -> some View {
        if !ids.isEmpty {
            ScrollView(.horizontal) {
                HStack {
                    ForEach(ids.indices, id: \.self) { index in
                        if let segment = detail.segments.first(where: { $0.id == ids[index] }) {
                            Button("[\(ids[index])]") { jump(segment, nil) }
                                .buttonStyle(.bordered)
                                .buttonBorderShape(.capsule)
                                .controlSize(.small)
                                .accessibilityIdentifier(KoeAccessibilityID.RecordDetail.citationButton + ".\(key).\(index)")
                            VoiceMarkLinks(marks: segment.marksMs) { jump(segment, $0) }
                        }
                    }
                }
            }
            .scrollIndicators(.hidden)
        }
    }
}
