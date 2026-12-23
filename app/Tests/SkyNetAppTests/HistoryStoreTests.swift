import Foundation
import SkyNetCore
import Testing
@testable import SkyNetApp

/// A history.json that cannot be read is never written over, and one that
/// cannot be understood is set aside. Only temp folders, never the user's.
@Suite struct HistoryStoreTests {
    let fm = FileManager.default

    /// A folder path inside the package build folder, not created yet.
    func scratch() -> URL {
        URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent()
            .deletingLastPathComponent().appendingPathComponent(".build/test-scratch/\(UUID().uuidString)")
    }

    func task(_ title: String, session: String = "old", state: String = "done") -> TaskRecord {
        TaskRecord(id: "\(session)-\(title)", run: "\(session)/\(title)", title: title, state: state,
                   started: Date(timeIntervalSince1970: 1000), mode: "guide")
    }

    func chmod(_ mode: Int, _ url: URL) throws {
        try fm.setAttributes([.posixPermissions: mode], ofItemAtPath: url.path)
    }

    func copies(_ dir: URL) throws -> [URL] {
        try fm.contentsOfDirectory(atPath: dir.path).filter { $0.hasPrefix("history.json.unreadable-") }
            .map { dir.appendingPathComponent($0) }
    }

    @Test func aMissingHistoryIsEmptyAndSaves() throws {
        let dir = scratch(), url = dir.appendingPathComponent("history.json")
        defer { try? fm.removeItem(at: dir) }
        let h = HistoryStore(url: url)
        #expect(h.load().isEmpty && h.takeNotice() == nil)
        #expect(!fm.fileExists(atPath: dir.path))  // nothing is made before there is something to keep
        #expect(h.save([task("a")], session: "old") == nil)
        #expect(HistoryStore(url: url).load() == [task("a")])
        #expect(try copies(dir).isEmpty)
    }

    @Test(.enabled(if: geteuid() != 0, "root reads every file"))
    func anUnreadableHistoryIsLeftAloneThenMerged() throws {
        let dir = scratch(), url = dir.appendingPathComponent("history.json")
        defer { try? fm.removeItem(at: dir) }
        _ = HistoryStore(url: url).save((0..<200).map { task("\($0)") }, session: "old")
        let before = try Data(contentsOf: url)
        try chmod(0, url)

        let h = HistoryStore(url: url)
        #expect(h.load().isEmpty)
        #expect(h.takeNotice()?.contains("left as it is") == true)
        let ours = [task("running", session: "new", state: "active"), task("finished", session: "new")]
        #expect(h.save(ours, session: "new") == nil)
        #expect(h.takeNotice() == nil)  // said once

        try chmod(0o600, url)
        #expect(try Data(contentsOf: url) == before)
        #expect(try copies(dir).isEmpty)

        // This run's tasks first, then the file's: the newest 200 and the running one.
        let want = ours + (0..<199).map { task("\($0)") }
        #expect(h.save(ours, session: "new") == want)
        #expect(HistoryStore(url: url).load() == want)
        #expect(h.save(want, session: "new") == nil)  // merged once
    }

    @Test func aHistoryThatCannotBeUnderstoodIsSetAside() throws {
        let bad = [#"[{"id": "1", "title": "cut sho"#, "", "{nope", #"{"version": 2, "tasks": []}"#, #"[{"title": "no id"}]"#]
        for text in bad {
            let dir = scratch(), url = dir.appendingPathComponent("history.json")
            defer { try? fm.removeItem(at: dir) }
            try fm.createDirectory(at: dir, withIntermediateDirectories: true)
            try Data(text.utf8).write(to: url)
            let h = HistoryStore(url: url)
            #expect(h.load().isEmpty)
            #expect(h.takeNotice()?.contains("was kept as history.json.unreadable-") == true, "\(text)")
            #expect(h.save([task("new")], session: "old") == nil)
            let kept = try copies(dir)
            #expect(kept.count == 1, "\(text)")
            #expect(try kept.first.map { try Data(contentsOf: $0) } == Data(text.utf8))
            #expect(HistoryStore(url: url).load() == [task("new")])
        }
    }

    /// The person sees it in the popover's "What happened" card, and the old
    /// tasks come back into the list once the file can be read.
    @Test(.enabled(if: geteuid() != 0, "root reads every file")) @MainActor
    func theAppSaysSoAndShowsTheOldTasksLater() throws {
        let dir = scratch(), url = dir.appendingPathComponent("history.json")
        defer { try? fm.removeItem(at: dir) }
        _ = HistoryStore(url: url).save([task("old")], session: "old")
        try chmod(0, url)
        let suite = "io.github.muminur.skynet.app.history-tests"
        let store = try #require(UserDefaults(suiteName: suite))
        store.removePersistentDomain(forName: suite)
        defer { store.removePersistentDomain(forName: suite) }

        let state = AppState(store: store, memory: MemoryStore(directory: dir.appendingPathComponent("memory")),
                             history: HistoryStore(url: url))
        #expect(state.answerIsProblem && state.answer?.contains("history.json") == true)
        state.brainSession = "new"
        try chmod(0o600, url)
        state.taskUpdated(TaskUpdated(taskID: "1", state: "done", title: "new"))
        #expect(state.tasks.map(\.title) == ["new", "old"])
        #expect(HistoryStore(url: url).load().map(\.title) == ["new", "old"])
    }
}
