import AppKit
import Foundation
@testable import Koe
@testable import KoeAppleCore
import Testing

extension SerializedMacHostSuites {
@Suite("Extreme optimization app delegate lazy init and deferred launch", .serialized)
@MainActor
struct ExtremeOptAppLifecycleTests {
    @Test("Deferred launch keeps handle unopened until async open completes and shuts down cleanly")
    func deferredLaunchOpensAsynchronouslyAndCleansUpOnShutdown() async throws {
        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("koe-host-deferred-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: dir) }

        let previousPath = KoeMainEntry.workspacePath
        KoeMainEntry.workspacePath = dir.path
        defer { KoeMainEntry.workspacePath = previousPath }

        let delegate = KoeAppDelegate(
            usesSystemInputsProvider: false,
            usesDeferredOpenOnLaunch: true
        )
        defer {
            delegate.applicationWillTerminate(Notification(name: NSApplication.willTerminateNotification))
            delegate.store = nil
        }

        // Before launch, no session store or native hardware subsystems should be created eagerly.
        #expect(delegate.store == nil)

        delegate.applicationWillFinishLaunching(
            Notification(name: NSApplication.willFinishLaunchingNotification)
        )
        let deferredStore = try #require(delegate.store)
        // Synchronous handle must still be 0 right after applicationWillFinishLaunching returns.
        #expect(deferredStore.handle == 0)
        #expect(deferredStore.isOpeningSession)

        // Wait for openSessionAsync + initial snapshot + any queued startup syncs to settle.
        for _ in 0..<200 {
            if deferredStore.handle != 0 && !deferredStore.isOpeningSession {
                break
            }
            try await Task.sleep(for: .milliseconds(10))
        }
        await deferredStore.decodeQueue.waitUntilIdleForTesting()
        #expect(deferredStore.handle != 0)
        #expect(deferredStore.nativeError == nil)

        // Shutdown via applicationWillTerminate must destroy the handle cleanly.
        delegate.applicationWillTerminate(Notification(name: NSApplication.willTerminateNotification))
        #expect(deferredStore.handle == 0)
        #expect(deferredStore.nativeError == nil)
    }

    @Test("Terminating KoeAppDelegate mid-deferred-open cancels cleanly without handle leaks or nativeError")
    func terminateMidDeferredOpenCancelsCleanly() async throws {
        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("koe-host-early-quit-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: dir) }

        let previousPath = KoeMainEntry.workspacePath
        KoeMainEntry.workspacePath = dir.path
        defer { KoeMainEntry.workspacePath = previousPath }

        let delegate = KoeAppDelegate(
            usesSystemInputsProvider: false,
            usesDeferredOpenOnLaunch: true
        )
        delegate.applicationWillFinishLaunching(
            Notification(name: NSApplication.willFinishLaunchingNotification)
        )
        let deferredStore = try #require(delegate.store)
        #expect(deferredStore.handle == 0)

        // Immediately terminate while openSessionAsync is still in flight on decodeQueue.
        delegate.applicationWillTerminate(Notification(name: NSApplication.willTerminateNotification))
        await deferredStore.decodeQueue.waitUntilIdleForTesting()

        #expect(deferredStore.handle == 0)
        #expect(deferredStore.nativeError == nil)
        delegate.store = nil
    }
}
}
