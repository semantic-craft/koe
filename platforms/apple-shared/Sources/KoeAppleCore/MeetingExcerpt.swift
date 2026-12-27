import Foundation

extension SegmentSnapshot {
    private var clock: String {
        let seconds = startMs / 1000
        return String(format: "%02llu:%02llu:%02llu", seconds / 3600, seconds / 60 % 60, seconds % 60)
    }

    public var citationLabel: String {
        let time = endMs > startMs ? clock : "未计时"
        return "[\(id)] \(speaker ?? "未知发言人") · \(time)"
    }

    fileprivate func quotation(in record: String) -> String {
        let location = "\(recordId ?? record)#\(segmentId ?? id)"
        var fields = [location, speaker ?? "未知发言人"]
        if endMs > startMs {
            fields.append("时间轴 \(clock) · \(startMs)–\(endMs) ms")
            if let fileStartMs { fields.append("原文件 \(fileStartMs) ms") }
        } else {
            fields.append("未计时")
        }
        if let contentRevision { fields.append("记录版本 \(contentRevision)") }
        if let revision { fields.append("句段版本 \(revision)") }
        let origin = fields.joined(separator: " · ")
        if let originalText {
            return "\(origin)\n原始识别「\(originalText)」\n修订文本「\(text)」"
        }
        return "\(origin)\n\(isEdited ? "修订文本" : "原文转写")「\(text)」"
    }
}

extension RecordDetailSnapshot {
    // Resolve view IDs only inside the displayed revision. Never expand a
    // selection to neighbouring sentences or another file's local S number.
    public func excerpt(claim: String, citations: [String]) -> String? {
        guard !minutesStale, !citations.isEmpty, !claim.isEmpty else { return nil }
        let ids = Set(citations)
        let selected = segments.filter { ids.contains($0.id) }
        guard selected.count == ids.count else { return nil }
        let quotes = selected.map { $0.quotation(in: id) }
        return (["纪要归纳（非原话）\n\(claim)"] + quotes).joined(separator: "\n\n")
    }
}
