import Foundation
import KoeAppleCore
import UserNotifications

public struct KoeQuietNotificationPayload: Equatable, Sendable {
    public let identifier: String
    public let title: String
    public let body: String
    public let threadIdentifier: String
    public let recordId: String
    public let syncedCount: Int
    public let isSilent: Bool

    public init(
        identifier: String,
        title: String,
        body: String,
        threadIdentifier: String,
        recordId: String,
        syncedCount: Int,
        isSilent: Bool
    ) {
        self.identifier = identifier
        self.title = title
        self.body = body
        self.threadIdentifier = threadIdentifier
        self.recordId = recordId
        self.syncedCount = syncedCount
        self.isSilent = isSilent
    }
}

@MainActor
public protocol KoeUserNotificationDelivering: AnyObject {
    var onOpenRecord: ((String) -> Void)? { get set }
    func deliver(_ payload: KoeQuietNotificationPayload)
}

@MainActor
public final class NoopUserNotificationBackend: KoeUserNotificationDelivering {
    public var onOpenRecord: ((String) -> Void)?

    public init() {}

    public func deliver(_ payload: KoeQuietNotificationPayload) {}
}

@MainActor
private final class SystemUserNotificationBackend: NSObject, KoeUserNotificationDelivering, UNUserNotificationCenterDelegate {
    var onOpenRecord: ((String) -> Void)?
    private let center: UNUserNotificationCenter
    private var hasRequestedAuthorization = false
    private var isRequestingAuthorization = false
    private var pendingPayloads: [KoeQuietNotificationPayload] = []

    override init() {
        self.center = UNUserNotificationCenter.current()
        super.init()
        self.center.delegate = self
    }

    func deliver(_ payload: KoeQuietNotificationPayload) {
        if !hasRequestedAuthorization {
            hasRequestedAuthorization = true
            isRequestingAuthorization = true
            pendingPayloads.append(payload)
            center.requestAuthorization(options: [.alert]) { [weak self] granted, _ in
                Task { @MainActor [weak self] in
                    guard let self else { return }
                    self.isRequestingAuthorization = false
                    let queued = self.pendingPayloads
                    self.pendingPayloads.removeAll()
                    guard granted else { return }
                    for item in queued {
                        self.enqueueRequest(for: item)
                    }
                }
            }
            return
        }
        if isRequestingAuthorization {
            pendingPayloads.append(payload)
            return
        }
        enqueueRequest(for: payload)
    }

    private func enqueueRequest(for payload: KoeQuietNotificationPayload) {
        let content = UNMutableNotificationContent()
        content.title = payload.title
        content.body = payload.body
        content.threadIdentifier = payload.threadIdentifier
        content.sound = nil
        content.userInfo = [
            "recordId": payload.recordId,
            "syncedCount": payload.syncedCount
        ]
        let request = UNNotificationRequest(
            identifier: payload.identifier,
            content: content,
            trigger: nil
        )
        center.add(request, withCompletionHandler: nil)
    }

    nonisolated func userNotificationCenter(
        _ center: UNUserNotificationCenter,
        willPresent notification: UNNotification,
        withCompletionHandler completionHandler: @escaping (UNNotificationPresentationOptions) -> Void
    ) {
        completionHandler(KoeNotificationCoordinator.foregroundPresentationOptions)
    }

    nonisolated func userNotificationCenter(
        _ center: UNUserNotificationCenter,
        didReceive response: UNNotificationResponse,
        withCompletionHandler completionHandler: @escaping () -> Void
    ) {
        let recordId = response.notification.request.content.userInfo["recordId"] as? String
        completionHandler()
        guard let recordId, !recordId.isEmpty else { return }
        Task { @MainActor [weak self] in
            self?.onOpenRecord?(recordId)
        }
    }
}

@MainActor
public final class KoeNotificationCoordinator {
    public static let beanSyncThreadIdentifier = "koe.bean.sync"
    nonisolated public static let foregroundPresentationOptions: UNNotificationPresentationOptions = [.banner, .list]

    public var onOpenRecord: ((String) -> Void)?
    private var backend: KoeUserNotificationDelivering
    private var hasSeededBaseline = false
    private var knownSyncedFileIds: Set<UInt32> = []
    private var handledRecordIds: Set<String> = []
    private var trackedBeanRecordIds: Set<String> = []
    private var readyWaveRecords: [RecordSnapshot] = []
    private var readyWaveRecordIds: Set<String> = []
    private var summaryHoldCounts: [String: Int] = [:]
    private var nextNotificationSequence: UInt64 = 0

    public init(backend: KoeUserNotificationDelivering = KoeNotificationCoordinator.makeDefaultBackend()) {
        self.backend = backend
        bindBackend()
    }

    public static func canUseSystemNotificationCenter(
        bundleIdentifier: String? = Bundle.main.bundleIdentifier,
        bundlePathExtension: String = Bundle.main.bundleURL.pathExtension,
        environment: [String: String] = ProcessInfo.processInfo.environment
    ) -> Bool {
        guard let bundleIdentifier, !bundleIdentifier.isEmpty else { return false }
        guard bundlePathExtension.lowercased() == "app" else { return false }
        if environment["XCTestConfigurationFilePath"] != nil
            || environment["XCTestBundlePath"] != nil
            || environment["XCTestSessionIdentifier"] != nil {
            return false
        }
        return true
    }

    public static func makeDefaultBackend() -> KoeUserNotificationDelivering {
        guard canUseSystemNotificationCenter() else {
            return NoopUserNotificationBackend()
        }
        return SystemUserNotificationBackend()
    }

    public func setBackend(_ backend: KoeUserNotificationDelivering) {
        self.backend = backend
        bindBackend()
    }

    public func reset() {
        hasSeededBaseline = false
        knownSyncedFileIds.removeAll()
        handledRecordIds.removeAll()
        trackedBeanRecordIds.removeAll()
        readyWaveRecords.removeAll()
        readyWaveRecordIds.removeAll()
        summaryHoldCounts.removeAll()
    }

    public func handleNotificationClick(recordId: String) {
        guard !recordId.isEmpty else { return }
        onOpenRecord?(recordId)
    }

    public func process(snapshot: HostSnapshot) {
        if !hasSeededBaseline {
            seedBaseline(from: snapshot)
            return
        }

        for file in snapshot.device.files where file.synced && !knownSyncedFileIds.contains(file.id) {
            knownSyncedFileIds.insert(file.id)
            if let recordId = file.recordId, !recordId.isEmpty, !handledRecordIds.contains(recordId) {
                trackedBeanRecordIds.insert(recordId)
            }
        }

        for record in snapshot.records where record.source == "录音豆" && !handledRecordIds.contains(record.id) {
            let isActiveRealtimeCapture = snapshot.device.recording && snapshot.device.liveRecordId == record.id
            if !isActiveRealtimeCapture {
                trackedBeanRecordIds.insert(record.id)
            }
        }

        let recordsById = Dictionary(
            snapshot.records.map { ($0.id, $0) },
            uniquingKeysWith: { first, _ in first }
        )
        for index in readyWaveRecords.indices {
            if let refreshed = recordsById[readyWaveRecords[index].id] {
                readyWaveRecords[index] = refreshed
            }
        }

        for record in snapshot.records {
            guard trackedBeanRecordIds.contains(record.id) else { continue }
            let isActiveRealtimeCapture = snapshot.device.recording && snapshot.device.liveRecordId == record.id
            guard !isActiveRealtimeCapture else { continue }
            if record.status == "已整理" && !record.isTranscribing {
                trackedBeanRecordIds.remove(record.id)
                summaryHoldCounts.removeValue(forKey: record.id)
                handledRecordIds.insert(record.id)
                if readyWaveRecordIds.insert(record.id).inserted {
                    readyWaveRecords.append(record)
                }
            } else if record.status == "无语音" && !record.isTranscribing {
                trackedBeanRecordIds.remove(record.id)
                summaryHoldCounts.removeValue(forKey: record.id)
                handledRecordIds.insert(record.id)
            }
        }

        for trashed in snapshot.trashRecords {
            trackedBeanRecordIds.remove(trashed.id)
            summaryHoldCounts.removeValue(forKey: trashed.id)
        }

        guard !readyWaveRecords.isEmpty else { return }
        guard snapshot.device.transferPhase != "pulling_offline" else { return }
        guard !snapshot.device.files.contains(where: \.downloading) else { return }
        let hasTranscribingTrackedRecord = snapshot.records.contains { record in
            trackedBeanRecordIds.contains(record.id) && record.isTranscribing
        }
        guard !hasTranscribingTrackedRecord else { return }
        if snapshot.error == nil {
            var hasSummarizingTrackedRecord = false
            for record in snapshot.records where trackedBeanRecordIds.contains(record.id) && record.segmentCount > 0 {
                let nextCount = (summaryHoldCounts[record.id] ?? 0) + 1
                summaryHoldCounts[record.id] = nextCount
                if nextCount <= 4 {
                    hasSummarizingTrackedRecord = true
                }
            }
            if hasSummarizingTrackedRecord {
                return
            }
        }
        if let detail = snapshot.detail,
           trackedBeanRecordIds.contains(detail.id),
           detail.isProcessing {
            return
        }

        flushReadyWave()
    }

    private func bindBackend() {
        backend.onOpenRecord = { [weak self] recordId in
            self?.handleNotificationClick(recordId: recordId)
        }
    }

    private func seedBaseline(from snapshot: HostSnapshot) {
        hasSeededBaseline = true
        for file in snapshot.device.files where file.synced {
            knownSyncedFileIds.insert(file.id)
        }
        let isPullingOffline = snapshot.device.transferPhase == "pulling_offline"
        let downloadingRecordIds = Set(
            snapshot.device.files
                .filter(\.downloading)
                .compactMap(\.recordId)
        )
        for record in snapshot.records {
            if record.status == "已整理" || record.status == "无语音" {
                handledRecordIds.insert(record.id)
                continue
            }
            guard record.source == "录音豆" else { continue }
            let isActiveRealtimeCapture = snapshot.device.recording && snapshot.device.liveRecordId == record.id
            let isCurrentlySyncingOrTranscribing = isPullingOffline
                || record.isTranscribing
                || isActiveRealtimeCapture
                || downloadingRecordIds.contains(record.id)
            if !isCurrentlySyncingOrTranscribing {
                handledRecordIds.insert(record.id)
            }
        }
    }

    private func flushReadyWave() {
        guard let first = readyWaveRecords.first else { return }
        let latest = readyWaveRecords.max { lhs, rhs in
            lhs.createdAtEpochSec < rhs.createdAtEpochSec
        } ?? first
        let syncedCount = readyWaveRecords.count
        readyWaveRecords.removeAll()
        readyWaveRecordIds.removeAll()

        nextNotificationSequence &+= 1
        let body: String
        if syncedCount == 1 {
            body = "已完成 1 条录音同步与纪要整理：\(latest.title)"
        } else {
            body = "已完成 \(syncedCount) 条录音同步与纪要整理"
        }
        let payload = KoeQuietNotificationPayload(
            identifier: "koe.bean.sync.\(latest.id).\(nextNotificationSequence)",
            title: "录音豆同步完成",
            body: body,
            threadIdentifier: Self.beanSyncThreadIdentifier,
            recordId: latest.id,
            syncedCount: syncedCount,
            isSilent: true
        )
        backend.deliver(payload)
    }
}
