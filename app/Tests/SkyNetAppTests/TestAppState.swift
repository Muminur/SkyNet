import Foundation
import SkyNetCore
import Testing
@testable import SkyNetApp

/// A new folder path inside the package build folder, not created yet.
func testScratch() -> URL {
    URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent()
        .deletingLastPathComponent().appendingPathComponent(".build/test-scratch/\(UUID().uuidString)")
}

/// An AppState with its own history and memory files, never the user's: just
/// opening a damaged one renames it. Nothing is created before a save.
@MainActor
func testAppState(store: UserDefaults, in folder: URL = testScratch()) -> AppState {
    AppState(store: store, memory: MemoryStore(directory: folder.appendingPathComponent("memory")),
             history: HistoryStore(url: folder.appendingPathComponent("history.json")))
}

/// A choice that is saved and cannot be understood never becomes a less
/// private or less careful one than the user may have picked.
@MainActor
@Test func savedChoicesThatCannotBeUnderstoodFallBackToTheCarefulOne() throws {
    let suite = "skynet.tests.careful.\(UUID().uuidString)"
    let store = try #require(UserDefaults(suiteName: suite))
    defer { store.removePersistentDomain(forName: suite) }
    let fresh = testAppState(store: store)
    #expect(fresh.mode == .background && fresh.captureMode == .screen && fresh.pointerTolerance == .standard)
    #expect(!fresh.voiceLocal && fresh.speechModel.isEmpty && fresh.companion.memoryEnabled)

    for key in ["mode", "captureMode", "pointerTolerance", "speechModel", "voiceLocal", "voiceOn", "voiceEngine", "confirmRisky"] {
        store.set("from-a-newer-build", forKey: key)
    }
    store.set(Data("not json".utf8), forKey: CompanionSettings.defaultsKey)
    let s = testAppState(store: store)
    #expect(s.mode == .dryRun && s.captureMode == .app && s.pointerTolerance == .sensitive)
    #expect(s.voiceLocal && s.speechModel == LocalSpeechModel.defaultID)
    #expect(!s.voiceOn && s.voiceEngine == .system && s.confirmRisky)
    #expect(!s.companion.memoryEnabled)

    store.set("", forKey: "speechModel")  // the cloud, picked by the user
    store.set(false, forKey: "voiceLocal")
    store.set("guide", forKey: "mode")
    let chosen = testAppState(store: store)
    #expect(chosen.speechModel.isEmpty && !chosen.voiceLocal && chosen.mode == .guide)
}
