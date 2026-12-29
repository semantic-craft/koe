import AppKit
import SwiftUI
import Testing
@testable import KoeMacUI

@MainActor
struct AskViewTests {
    @Test("The scope menu selects a record other than the current detail")
    func selectRecord() throws {
        try withAskView { view in
            let store = view.store
            let selected = try #require(store.navigation.selectedRecordId)
            let other = try #require(store.recordsSlice.records.first { $0.id != selected })
            #expect(store.ask.scope == "all")
            press(view.scopeRecordItem(other))
            #expect(store.ask.scope == "record")
            #expect(store.ask.recordId == other.id)
        }
    }

    @Test("Copy sends only the assistant response to the pasteboard")
    func copyResponse() throws {
        try withAskView { view in
            view.store.send(.ask(question: "Meeting", scope: "all", recordId: nil))
            let answer = try #require(view.store.ask.messages.first { $0.role == "assistant" })
            let board = NSPasteboard.withUniqueName()
            defer { board.releaseGlobally() }
            board.setString("Prior contents", forType: .string)
            press(view.copyMessageButton(answer, pasteboard: board))
            #expect(board.string(forType: .string) == answer.text)
        }
    }

    private func withAskView(_ check: (AskView) throws -> Void) throws {
        MacAXTestSupport.ensureAppLaunched()
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: directory) }
        let store = HostSessionStore(workspacePath: directory.path)
        defer { store.shutdown() }
        store.send(.createNote(title: "First", text: "Meeting agenda", stayOnPage: false))
        store.send(.createNote(title: "Second", text: "Project update", stayOnPage: false))
        store.send(.navigate(section: "ask"))
        try check(AskView(store: store))
    }

    private func press(_ button: some View) {
        let (window, host) = MacAXTestSupport.makeOffscreenWindow(rootView: button.buttonStyle(PressOnAppear()))
        defer { MacAXTestSupport.tearDownWindow(window) }
        host.layoutSubtreeIfNeeded()
        host.displayIfNeeded()
    }

    private struct PressOnAppear: PrimitiveButtonStyle {
        func makeBody(configuration: Configuration) -> some View {
            configuration.label.onAppear { configuration.trigger() }
        }
    }
}
