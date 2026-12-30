import Foundation

public struct PlaybackSnapshot: Codable, Equatable, Sendable {
    public let recordId: String?
    public let positionMs: UInt64
    public let isPlaying: Bool
    public let requestId: UInt64
    public let rate: Float
    public let lane: String?
    public let lanes: [PlaybackLaneSnapshot]
    public let asset: PlaybackAssetSnapshot?

    // A selected Opus lane gets its WAV preview on the first play request.
    public var canRequestPlayback: Bool {
        asset != nil || lanes.contains { $0.id == lane && $0.available }
    }

    public init(
        recordId: String?,
        positionMs: UInt64,
        isPlaying: Bool,
        requestId: UInt64,
        rate: Float = 1.0,
        lane: String?,
        lanes: [PlaybackLaneSnapshot],
        asset: PlaybackAssetSnapshot?
    ) {
        self.recordId = recordId
        self.positionMs = positionMs
        self.isPlaying = isPlaying
        self.requestId = requestId
        self.rate = rate
        self.lane = lane
        self.lanes = lanes
        self.asset = asset
    }

    private enum CodingKeys: String, CodingKey {
        case recordId, positionMs, isPlaying, requestId, rate, lane, lanes, asset
    }
}

extension PlaybackSnapshot {
    public init(from decoder: Decoder) throws {
        let values = try decoder.container(keyedBy: CodingKeys.self)
        recordId = try values.decodeIfPresent(String.self, forKey: .recordId)
        positionMs = try values.decode(UInt64.self, forKey: .positionMs)
        isPlaying = try values.decode(Bool.self, forKey: .isPlaying)
        requestId = try values.decodeIfPresent(UInt64.self, forKey: .requestId) ?? 0
        rate = try values.decodeIfPresent(Float.self, forKey: .rate) ?? 1.0
        lane = try values.decodeIfPresent(String.self, forKey: .lane)
        lanes = try values.decodeIfPresent([PlaybackLaneSnapshot].self, forKey: .lanes) ?? []
        asset = try values.decodeIfPresent(PlaybackAssetSnapshot.self, forKey: .asset)
    }
}

public struct PlaybackLaneSnapshot: Codable, Equatable, Identifiable, Sendable {
    public let id: String
    public let available: Bool
    public let interruption: String?
    public var label: String { Self.label(for: id) }

    public static func label(for id: String) -> String {
        switch id {
        case "microphone": return "麦克风"
        case "system": return "系统音频"
        case "dji_backup": return "DJI 内录备份"
        case "dji_backup_tx1": return "DJI TX1 内录备份"
        case "dji_backup_tx2": return "DJI TX2 内录备份"
        case "dji_tx1": return "DJI TX1"
        case "dji_tx2": return "DJI TX2"
        default: return "原音频"
        }
    }
}

public struct PlaybackAssetSnapshot: Codable, Equatable, Sendable {
    public let audioPath: String
    public let sampleRate: Int32?
    public let durationNs: Int64
    public let segments: [PlaybackSegmentSnapshot]
    public let waveformPeaks: [UInt8]

    public init(
        audioPath: String,
        sampleRate: Int32?,
        durationNs: Int64,
        segments: [PlaybackSegmentSnapshot],
        waveformPeaks: [UInt8] = []
    ) {
        self.audioPath = audioPath
        self.sampleRate = sampleRate
        self.durationNs = durationNs
        self.segments = segments
        self.waveformPeaks = waveformPeaks
    }

    private enum CodingKeys: String, CodingKey {
        case audioPath, sampleRate, durationNs, segments, waveformPeaks
    }

    public init(from decoder: Decoder) throws {
        let values = try decoder.container(keyedBy: CodingKeys.self)
        audioPath = try values.decode(String.self, forKey: .audioPath)
        sampleRate = try values.decodeIfPresent(Int32.self, forKey: .sampleRate)
        durationNs = try values.decode(Int64.self, forKey: .durationNs)
        segments = try values.decode([PlaybackSegmentSnapshot].self, forKey: .segments)
        waveformPeaks = try values.decodeIfPresent([UInt8].self, forKey: .waveformPeaks) ?? []
    }
}

public struct PlaybackSegmentSnapshot: Codable, Equatable, Sendable {
    public let sourceStartSample: Int64
    public let sampleCount: Int64
    public let timelineStartNs: Int64
}

extension PlaybackSnapshot {
    public func updatingProgress(positionMs: UInt64, isPlaying: Bool) -> PlaybackSnapshot {
        PlaybackSnapshot(
            recordId: recordId,
            positionMs: positionMs,
            isPlaying: isPlaying,
            requestId: requestId,
            rate: rate,
            lane: lane,
            lanes: lanes,
            asset: asset
        )
    }
}

extension HostSnapshot {
    public func updatingPlayback(
        generation: UInt64,
        positionMs: UInt64,
        isPlaying: Bool
    ) -> HostSnapshot {
        HostSnapshot(
            platform: platform,
            speech: speech,
            appUpdate: appUpdate,
            liveCaption: liveCaption,
            microphone: microphone,
            capture: capture,
            dji: dji,
            inboxSync: inboxSync,
            libraryBackup: libraryBackup,
            lifecycle: lifecycle,
            activeCapture: activeCapture,
            workspaces: workspaces,
            reviewCounts: reviewCounts,
            recordWindow: recordWindow,
            recordSearch: recordSearch,
            pendingQueue: pendingQueue,
            resumeListening: resumeListening,
            version: version,
            generation: generation,
            section: section,
            canGoBack: canGoBack,
            selectedRecordId: selectedRecordId,
            focusSegmentId: focusSegmentId,
            records: records,
            trashRecords: trashRecords,
            undoTrash: undoTrash,
            detail: detail,
            tasks: tasks,
            memories: memories,
            ask: ask,
            device: device,
            provider: provider,
            playback: playback.updatingProgress(positionMs: positionMs, isPlaying: isPlaying),
            error: error,
            notice: notice
        )
    }
}
