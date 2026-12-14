import AVFoundation
import Foundation
import os

final class IOSAudioSession: Sendable {
    enum Owner: String, Sendable { case microphone, playback }

    private struct State: Sendable {
        var owners: Set<Owner> = []
        var allowBluetoothHFP = false
    }

    static let playbackLogger = Logger(subsystem: "com.semanticcraft.koe.ios", category: "playback")
    private let setSystemCategory: @Sendable (
        AVAudioSession.Category,
        AVAudioSession.Mode,
        AVAudioSession.CategoryOptions
    ) throws -> Void
    private let setSystemActive: @Sendable (Bool) throws -> Void
    private let transitionLock = NSLock()
    private let state = OSAllocatedUnfairLock<State>(initialState: State())

    static func microphoneCategoryOptions(allowBluetoothHFP: Bool) -> AVAudioSession.CategoryOptions {
        allowBluetoothHFP
            ? [.defaultToSpeaker, .allowBluetoothA2DP, .allowBluetoothHFP]
            : [.defaultToSpeaker, .allowBluetoothA2DP]
    }

    init(
        setCategory: @escaping @Sendable (
            AVAudioSession.Category,
            AVAudioSession.Mode,
            AVAudioSession.CategoryOptions
        ) throws -> Void = { category, mode, options in
            let session = AVAudioSession.sharedInstance()
            if session.category != category || session.mode != mode || session.categoryOptions != options {
                try session.setCategory(category, mode: mode, options: options)
            }
        },
        setActive: @escaping @Sendable (Bool) throws -> Void = { active in
            try AVAudioSession.sharedInstance().setActive(active, options: active ? [] : .notifyOthersOnDeactivation)
        }
    ) {
        setSystemCategory = setCategory
        setSystemActive = setActive
    }

    // Idle discovery enables HFP without activating the session so Bluetooth headsets stay listed in availableInputs without altering an owned route.
    func prepareInputDiscovery() throws -> Bool {
        transitionLock.lock()
        defer { transitionLock.unlock() }
        let current = state.withLock { $0 }
        guard current.owners != [.playback] else { return false }
        if current.owners.isEmpty { try configure(microphone: true, allowBluetoothHFP: true) }
        return true
    }

    private func configure(microphone: Bool, allowBluetoothHFP: Bool) throws {
        let category: AVAudioSession.Category = microphone ? .playAndRecord : .playback
        let options: AVAudioSession.CategoryOptions = microphone
            ? Self.microphoneCategoryOptions(allowBluetoothHFP: allowBluetoothHFP)
            : []
        try setSystemCategory(category, .default, options)
    }

    func setActive(_ active: Bool, for owner: Owner, allowBluetoothHFP: Bool = false) throws {
        transitionLock.lock()
        defer { transitionLock.unlock() }
        let current = state.withLock { $0 }
        let updatedOwners = active ? current.owners.union([owner]) : current.owners.subtracting([owner])
        let updatedHFP = owner == .microphone ? (active && allowBluetoothHFP) : current.allowBluetoothHFP
        guard current.owners != updatedOwners || current.allowBluetoothHFP != updatedHFP else { return }
        if !updatedOwners.isEmpty {
            let usesMic = updatedOwners.contains(.microphone)
            try configure(microphone: usesMic, allowBluetoothHFP: usesMic && updatedHFP)
        }
        if current.owners.isEmpty != updatedOwners.isEmpty {
            try setSystemActive(active)
            Self.playbackLogger.info("Audio session active=\(active), owner=\(owner.rawValue, privacy: .public)")
        }
        state.withLock { $0 = State(owners: updatedOwners, allowBluetoothHFP: updatedHFP) }
    }

    func reactivate(for owner: Owner) throws {
        transitionLock.lock()
        defer { transitionLock.unlock() }
        let current = state.withLock { $0 }
        guard current.owners.contains(owner) else { return }
        let usesMic = current.owners.contains(.microphone)
        try configure(microphone: usesMic, allowBluetoothHFP: usesMic && current.allowBluetoothHFP)
        try setSystemActive(true)
        Self.playbackLogger.info("Audio session reactivated, owner=\(owner.rawValue, privacy: .public)")
    }
}
