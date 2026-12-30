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
        testScratch()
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

    @Test func aTestProcessNeverGetsTheUsersHistory() throws {
        let folder = try #require(TestRun.folder)
        #expect(HistoryStore.userURL.path.hasPrefix(folder.path))
        // `enabled` (off in screenshot modes) is for the user's history only.
        #expect(HistoryStore().isUsers && !HistoryStore(url: scratch()).isUsers)
    }

    @Test(.enabled(if: geteuid() != 0, "root writes in every folder"))
    func aSaveThatFailsIsSaidOnceAndTriedAgain() throws {
        let dir = scratch(), url = dir.appendingPathComponent("history.json")
        defer {
            try? chmod(0o700, dir)
            try? fm.removeItem(at: dir)
        }
        try fm.createDirectory(at: dir, withIntermediateDirectories: true)
        try chmod(0o500, dir)
        let h = HistoryStore(url: url)
        _ = h.save([task("a")], session: "old")
        #expect(h.unsaved && !h.unread)
        #expect(h.takeNotice()?.contains("cannot save") == true)
        _ = h.save([task("a")], session: "old")
        #expect(h.takeNotice() == nil)
        try chmod(0o700, dir)
        _ = h.save([task("a")], session: "old")
        #expect(!h.unsaved)
        #expect(HistoryStore(url: url).load() == [task("a")])
    }

    /// An app on `dir`'s history.json and memory/memory.json that takes itself
    /// for connected; `sent` gets each memory context meant for the brain.
    @MainActor func app(_ dir: URL, sent: @escaping (String) -> Void = { _ in },
                        now: @escaping () -> TimeInterval = UserFile.uptime) -> AppState {
        let state = testAppState(store: UserDefaults(suiteName: "skynet.tests.files.\(UUID().uuidString)")!, in: dir, now: now)
        state.deliverMemory = sent
        state.status = .connected
        state.brainSession = "new"
        return state
    }

    /// Both files with one old entry, unreadable. Returns their URLs.
    func unreadable(in dir: URL) throws -> (history: URL, memory: URL) {
        let url = dir.appendingPathComponent("history.json")
        _ = HistoryStore(url: url).save([task("old")], session: "old")
        let m = MemoryStore(directory: dir.appendingPathComponent("memory"))
        m.record(task: "old")
        try chmod(0, url)
        try chmod(0, m.url)
        return (url, m.url)
    }

    @Test(.enabled(if: geteuid() != 0, "root reads every file")) @MainActor
    func theNoticeStaysUntilDismissedAndLaterTroubleIsAdded() throws {
        let dir = scratch()
        defer { try? fm.removeItem(at: dir) }
        let files = try unreadable(in: dir)
        let state = app(dir)
        #expect(state.savedDataNotice?.contains("history.json") == true && state.savedDataNotice?.contains("memory.json") == true)
        #expect(state.history.unread && state.history.trouble != nil)
        state.showAnswer("The total is 120 EUR.")
        state.showProblem("The network connection was lost.")
        #expect(state.savedDataNotice?.contains("left as it is") == true)

        // Readable now, and damaged: that is said when it is found.
        state.dismissSavedDataNotice()
        try chmod(0o600, files.history)
        try Data("{nope".utf8).write(to: files.history)
        state.taskUpdated(TaskUpdated(taskID: "1", state: "done", title: "new"))
        #expect(state.savedDataNotice?.contains("was kept as history.json.unreadable-") == true)
        state.taskUpdated(TaskUpdated(taskID: "2", state: "done", title: "later"))
        #expect(state.savedDataNotice?.contains("was kept as") == true)  // a save that works does not take it away
        #expect(try copies(dir).count == 1)
        #expect(HistoryStore(url: files.history).load().map(\.title) == ["later", "new"])
    }

    /// Unreadable, then away for a moment (a sync or restore tool): opening
    /// History or Settings, and quitting, put no empty file in its place.
    @Test(.enabled(if: geteuid() != 0, "root reads every file")) @MainActor
    func noEmptyFileIsWrittenWhileTheRealOneIsAway() throws {
        let dir = scratch()
        defer { try? fm.removeItem(at: dir) }
        let files = try unreadable(in: dir)
        let state = app(dir)
        state.historyOpened()  // a failed try, with nothing to save
        #expect(!state.history.unsaved && !state.memory.unsaved)
        for url in [files.history, files.memory] { try fm.moveItem(at: url, to: url.appendingPathExtension("away")) }
        state.saveBeforeQuit()
        state.historyOpened()
        #expect(state.rememberedNow().isEmpty)
        for url in [files.history, files.memory] {
            #expect(!fm.fileExists(atPath: url.path))
            try fm.moveItem(at: url.appendingPathExtension("away"), to: url)
            try chmod(0o600, url)
        }
        state.taskUpdated(TaskUpdated(taskID: "1", state: "done", title: "new"))
        #expect(HistoryStore(url: files.history).load().map(\.title) == ["new", "old"])
        #expect(state.rememberedNow().tasks.map(\.text) == ["old"])
    }

    /// Moves both files out of the way, as a sync tool does while it swaps them, or back.
    func move(_ files: (history: URL, memory: URL), away: Bool) throws {
        for url in [files.history, files.memory] {
            let other = url.appendingPathExtension("away")
            try fm.moveItem(at: away ? url : other, to: away ? other : url)
        }
    }

    /// The same with something to save: no path writes a file in the place of
    /// the unread ones, and their entries are there when they are back.
    @Test(.enabled(if: geteuid() != 0, "root reads every file")) @MainActor
    func unreadFilesThatAreAwayForAMomentAreNotReplaced() throws {
        let dir = scratch()
        defer { try? fm.removeItem(at: dir) }
        let files = try unreadable(in: dir)
        var time: TimeInterval = 100
        let state = app(dir, now: { time })
        try move(files, away: true)
        state.remember(task: "new")
        state.taskUpdated(TaskUpdated(taskID: "1", state: "done", title: "new"))
        time += 4.9
        for _ in 0..<9 {  // the time counts, not the number of tries
            state.historyOpened()
            _ = state.rememberedNow()
            state.saveBeforeQuit()
        }
        #expect(!fm.fileExists(atPath: files.history.path) && !fm.fileExists(atPath: files.memory.path))
        #expect(state.history.unsaved && state.memory.unsaved)
        #expect(state.history.unread && state.history.trouble != nil && state.memory.trouble != nil)
        #expect(state.savedDataNotice?.contains("history.json") == true && state.savedDataNotice?.contains("memory.json") == true)

        try move(files, away: false)
        try chmod(0o600, files.history)
        try chmod(0o600, files.memory)
        state.taskUpdated(TaskUpdated(taskID: "2", state: "done", title: "later"))
        #expect(state.rememberedNow().tasks.map(\.text) == ["new", "old"])
        #expect(HistoryStore(url: files.history).load().map(\.title) == ["later", "new", "old"])
        #expect(MemoryStore(directory: files.memory.deletingLastPathComponent()).contents.tasks.map(\.text) == ["new", "old"])
        #expect(state.savedDataNotice == nil)
    }

    @Test(.enabled(if: geteuid() != 0, "root reads every file")) @MainActor
    func unreadFilesThatStayAwayCountAsGone() throws {
        let dir = scratch()
        defer { try? fm.removeItem(at: dir) }
        let files = try unreadable(in: dir)
        var time: TimeInterval = 100
        let state = app(dir, now: { time })
        try move(files, away: true)
        state.remember(task: "new")
        state.taskUpdated(TaskUpdated(taskID: "1", state: "done", title: "new"))
        time += UserFile.goneAfter
        state.saveBeforeQuit()
        #expect(HistoryStore(url: files.history).load().map(\.title) == ["new"])
        #expect(MemoryStore(directory: files.memory.deletingLastPathComponent()).contents.tasks.map(\.text) == ["new"])
        #expect(try fm.contentsOfDirectory(atPath: dir.path).sorted() == ["history.json", "history.json.away", "memory"])
    }

    /// Nothing to save, away for long, then back: opening History finds it.
    @Test(.enabled(if: geteuid() != 0, "root reads every file")) @MainActor
    func openingHistoryFindsAFileThatCameBackLate() throws {
        let dir = scratch()
        defer { try? fm.removeItem(at: dir) }
        let files = try unreadable(in: dir)
        var time: TimeInterval = 100
        let state = app(dir, now: { time })
        try move(files, away: true)
        state.historyOpened()
        #expect(state.history.unread)
        time += 60
        state.historyOpened()
        _ = state.rememberedNow()
        #expect(!state.history.unread && state.history.trouble == nil)
        #expect(state.savedDataNotice?.contains("history.json") != true)
        try move(files, away: false)
        state.historyOpened()
        #expect(state.history.unread && state.savedDataNotice?.contains("history.json") == true)  // said again
        try chmod(0o600, files.history)
        state.historyOpened()
        #expect(state.tasks.map(\.title) == ["old"] && state.savedDataNotice?.contains("history.json") != true)
    }

    @Test func aHalfWrittenHistoryIsDeletedByTheNextSave() throws {
        let dir = scratch(), url = dir.appendingPathComponent("history.json")
        defer { try? fm.removeItem(at: dir) }
        _ = HistoryStore(url: url).save([task("a")], session: "old")
        try Data("half".utf8).write(to: dir.appendingPathComponent(".history.json.tmp"))
        let h = HistoryStore(url: url)
        #expect(h.save(h.load(), session: "old") == nil)
        #expect(try fm.contentsOfDirectory(atPath: dir.path) == ["history.json"])
        #expect(HistoryStore(url: url).load() == [task("a")])
    }

    /// Cleared while the file was away, and nothing new recorded: quitting
    /// deletes it when it is back.
    @Test(.enabled(if: geteuid() != 0, "root reads every file")) @MainActor
    func quittingDeletesAClearedMemoryThatCameBack() throws {
        let dir = scratch()
        defer { try? fm.removeItem(at: dir) }
        let files = try unreadable(in: dir)
        let state = app(dir)
        try move(files, away: true)
        state.clearMemory()
        #expect(state.savedDataNotice?.contains("comes back") == true)
        try move(files, away: false)  // still unreadable
        state.saveBeforeQuit()
        #expect(!fm.fileExists(atPath: files.memory.path))
        #expect(fm.fileExists(atPath: files.history.path))
    }

    /// Quitting leaves a file alone that it has nothing to add to: a damaged
    /// one is found, and said, at the next start.
    @Test(.enabled(if: geteuid() != 0, "root reads every file")) @MainActor
    func quittingWithNothingNewTouchesNoFile() throws {
        let dir = scratch()
        defer { try? fm.removeItem(at: dir) }
        let files = try unreadable(in: dir)
        let state = app(dir)
        for url in [files.history, files.memory] {
            try chmod(0o600, url)
            try Data("{nope".utf8).write(to: url)
        }
        state.saveBeforeQuit()
        for url in [files.history, files.memory] { #expect(try Data(contentsOf: url) == Data("{nope".utf8)) }
        #expect(app(dir).savedDataNotice?.components(separatedBy: "was kept as").count == 3)
    }

    @Test(.enabled(if: geteuid() != 0, "root writes in every folder")) @MainActor
    func aNoticeGoesAwayOnceSavingWorks() throws {
        let dir = scratch()
        defer {
            try? chmod(0o700, dir)
            try? fm.removeItem(at: dir)
        }
        try fm.createDirectory(at: dir, withIntermediateDirectories: true)
        try chmod(0o500, dir)
        let state = app(dir)
        #expect(state.savedDataNotice == nil)
        state.taskUpdated(TaskUpdated(taskID: "1", state: "active", title: "new"))
        #expect(state.savedDataNotice?.contains("cannot save") == true)
        try chmod(0o700, dir)
        state.taskUpdated(TaskUpdated(taskID: "1", state: "done", title: "new"))
        #expect(state.savedDataNotice == nil)
    }

    @Test(.enabled(if: geteuid() != 0, "root reads every file")) @MainActor
    func theBrainGetsTheMemoryWhateverTheFileDoes() throws {
        let dir = scratch(), folder = dir.appendingPathComponent("memory")
        defer {
            try? chmod(0o700, folder)
            try? fm.removeItem(at: dir)
        }
        let files = try unreadable(in: dir)
        var sent: [String] = []
        let state = app(dir) { sent.append($0) }
        state.remember(task: "new")
        #expect(sent == ["Recent tasks (newest first): new"])
        // Settings opens and the file can be read: the brain gets both.
        try chmod(0o600, files.memory)
        #expect(state.rememberedNow().tasks.map(\.text) == ["new", "old"])
        #expect(sent.last == "Recent tasks (newest first): new | old")
        _ = state.rememberedNow()
        #expect(sent.count == 2)  // nothing new, nothing sent

        // The file cannot be deleted: the brain forgets, and the person learns which file is left.
        state.dismissSavedDataNotice()
        try chmod(0o500, folder)
        state.clearMemory()
        #expect(sent.count == 3 && sent.last == "")
        #expect(state.savedDataNotice?.contains("could not delete") == true && state.savedDataNotice?.contains("memory.json") == true)
        #expect(state.memory.leftOnDisk)
    }

    @Test(.enabled(if: geteuid() != 0, "root reads every file")) @MainActor
    func quittingSavesWhatCouldNotBeSavedBefore() throws {
        let dir = scratch()
        defer { try? fm.removeItem(at: dir) }
        let files = try unreadable(in: dir)
        let state = app(dir)
        state.remember(task: "new")
        state.taskUpdated(TaskUpdated(taskID: "1", state: "done", title: "new"))
        try chmod(0o600, files.history)
        try chmod(0o600, files.memory)
        state.saveBeforeQuit()
        #expect(HistoryStore(url: files.history).load().map(\.title) == ["new", "old"])
        #expect(MemoryStore(directory: dir.appendingPathComponent("memory")).contents.tasks.map(\.text) == ["new", "old"])
    }

    // MARK: Tried again by itself

    @Test(.enabled(if: geteuid() != 0, "root reads every file")) @MainActor
    func aFileThatCanBeReadAgainIsReadWithoutASave() throws {
        let dir = scratch()
        defer { try? fm.removeItem(at: dir) }
        let files = try unreadable(in: dir)
        var sent: [String] = []
        let state = app(dir) { sent.append($0) }
        #expect(state.tasks.isEmpty && state.savedDataNotice != nil)
        try chmod(0o600, files.history)
        try chmod(0o600, files.memory)
        state.retryFiles(ready: [])  // the look off the main thread found neither: not read here
        #expect(state.tasks.isEmpty && state.history.unread && state.memory.unread)
        state.retryFiles(ready: [files.history, files.memory])
        #expect(state.tasks.map(\.title) == ["old"])
        #expect(state.memory.contents.tasks.map(\.text) == ["old"] && sent.last == "Recent tasks (newest first): old")
        #expect(state.savedDataNotice == nil)
    }

    /// One retry waits at a time, and none once everything is saved.
    @Test(.enabled(if: geteuid() != 0, "root writes in every folder")) @MainActor
    func theRetryRunsOnlyWhileThereIsTrouble() throws {
        let dir = scratch()
        defer {
            try? chmod(0o700, dir)
            try? fm.removeItem(at: dir)
        }
        try fm.createDirectory(at: dir, withIntermediateDirectories: true)
        let state = app(dir)
        var waiting: [(Set<URL>) -> Void] = []
        state.scheduleFileRetry = { waiting.append($0) }
        state.taskUpdated(TaskUpdated(taskID: "1", state: "done", title: "a"))
        #expect(waiting.isEmpty)
        try chmod(0o500, dir)
        state.taskUpdated(TaskUpdated(taskID: "2", state: "done", title: "b"))
        state.taskUpdated(TaskUpdated(taskID: "3", state: "done", title: "c"))
        #expect(waiting.count == 1 && state.history.unsaved)
        waiting.first?([])
        #expect(waiting.count == 2 && state.history.unsaved)  // still no: the next one
        try chmod(0o700, dir)
        waiting.last?([])
        #expect(waiting.count == 2 && !state.history.unsaved && state.savedDataNotice == nil)
        #expect(HistoryStore(url: dir.appendingPathComponent("history.json")).load().map(\.title) == ["c", "b", "a"])
    }

    // MARK: Clear history

    @Test @MainActor func clearingHistoryDeletesTheCopiesToo() throws {
        let dir = scratch(), url = dir.appendingPathComponent("history.json")
        defer { try? fm.removeItem(at: dir) }
        _ = HistoryStore(url: url).save([task("old")], session: "old")
        try Data("{nope".utf8).write(to: dir.appendingPathComponent("history.json.unreadable-1"))
        try Data("half".utf8).write(to: dir.appendingPathComponent(".history.json.tmp"))
        let mine = dir.appendingPathComponent("history.json.unreadable-note")
        try Data("mine".utf8).write(to: mine)
        let state = app(dir)
        state.remember(task: "kept in Memory")
        state.clearHistory()
        #expect(state.tasks.isEmpty && state.savedDataNotice == nil)
        #expect(try fm.contentsOfDirectory(atPath: dir.path).sorted() == [mine.lastPathComponent, "memory"])
        #expect(state.memory.contents.tasks.map(\.text) == ["kept in Memory"])
    }

    @Test @MainActor func clearingHistoryKeepsTheRunningTask() throws {
        let dir = scratch(), url = dir.appendingPathComponent("history.json")
        defer { try? fm.removeItem(at: dir) }
        // One that an earlier run left "active" does not run.
        _ = HistoryStore(url: url).save([task("old"), task("stale", state: "active")], session: "old")
        let state = app(dir)
        state.taskUpdated(TaskUpdated(taskID: "1", state: "done", title: "finished"))
        state.taskUpdated(TaskUpdated(taskID: "2", state: "queued", title: "next"))
        state.taskUpdated(TaskUpdated(taskID: "3", state: "active", title: "running"))
        state.clearHistory()
        #expect(state.tasks.map(\.title) == ["running"])
        #expect(HistoryStore(url: url).load().map(\.title) == ["running"])
        // A late word on a cleared task does not bring it back; one that starts is new.
        state.taskUpdated(TaskUpdated(taskID: "1", state: "done", title: "finished"))
        state.taskUpdated(TaskUpdated(taskID: "3", state: "done", title: "running"))
        #expect(state.tasks.map(\.title) == ["running"] && state.tasks.first?.state == "done")
        state.taskUpdated(TaskUpdated(taskID: "2", state: "active", title: "next"))
        state.taskUpdated(TaskUpdated(taskID: "2", state: "done", title: "next"))
        #expect(HistoryStore(url: url).load().map(\.title) == ["next", "running"])
    }

    /// Another program restores the file after the clear, with a task from
    /// another Mac that is newer than the clear.
    @Test @MainActor func whatClearHistoryRemovedIsNotMergedBack() throws {
        let dir = scratch(), url = dir.appendingPathComponent("history.json")
        defer { try? fm.removeItem(at: dir) }
        _ = HistoryStore(url: url).save([task("old")], session: "old")
        let state = app(dir)
        state.taskUpdated(TaskUpdated(taskID: "1", state: "active", title: "running"))
        let before = state.tasks
        state.clearHistory()
        var theirs = task("theirs", session: "mac2")
        theirs.started = Date(timeIntervalSinceNow: 5)
        try JSONEncoder().encode([theirs] + before + [task("unknown here")]).write(to: url, options: .atomic)
        state.taskUpdated(TaskUpdated(taskID: "1", state: "done", title: "running"))
        // The one that was not here is merged, though it is older than the clear.
        #expect(state.tasks.map(\.title) == ["theirs", "running", "unknown here"] && state.savedDataNotice == nil)
        #expect(HistoryStore(url: url).load() == state.tasks)
    }

    /// Unread and away while it is cleared: it goes when it is back.
    @Test(.enabled(if: geteuid() != 0, "root reads every file")) @MainActor
    func aClearedHistoryThatComesBackIsDeleted() throws {
        let dir = scratch()
        defer { try? fm.removeItem(at: dir) }
        let files = try unreadable(in: dir)
        let state = app(dir)
        try move(files, away: true)
        state.clearHistory()
        #expect(state.savedDataNotice?.contains("comes back") == true)
        try move(files, away: false)  // still unreadable
        state.retryFiles(ready: [])
        #expect(!fm.fileExists(atPath: files.history.path) && state.tasks.isEmpty)
        #expect(state.savedDataNotice?.contains("could not read it, so SkyNet deleted it") == true)
        #expect(fm.fileExists(atPath: files.memory.path))
    }

    // MARK: Changed by another program

    @Test @MainActor func aFileChangedByAnotherProgramIsMergedNotReplaced() throws {
        let dir = scratch(), url = dir.appendingPathComponent("history.json")
        defer { try? fm.removeItem(at: dir) }
        _ = HistoryStore(url: url).save([task("old")], session: "old")
        let state = app(dir)
        state.taskUpdated(TaskUpdated(taskID: "1", state: "done", title: "ours"))
        #expect(!state.history.changed)
        // Two full lists: theirs has a task newer than all of ours.
        var newest = task("newest", session: "mac2")
        newest.started = Date(timeIntervalSinceNow: 5)
        try JSONEncoder().encode([newest] + (0..<199).map { task("\($0)", session: "mac2") }).write(to: url, options: .atomic)
        #expect(state.history.changed)
        state.saveBeforeQuit()
        #expect(Array(state.tasks.map(\.title).prefix(3)) == ["newest", "ours", "old"])
        #expect(state.tasks.count == 200 && !state.history.changed)
        #expect(HistoryStore(url: url).load() == state.tasks)
    }

    @Test func ourOwnSaveIsNoChange() throws {
        let dir = scratch(), url = dir.appendingPathComponent("history.json")
        defer { try? fm.removeItem(at: dir) }
        let h = HistoryStore(url: url)
        #expect(h.save([task("a")], session: "old") == nil && !h.changed)
        #expect(h.save([task("b")], session: "old") == nil && !h.changed)  // nothing merged
        #expect(HistoryStore(url: url).load() == [task("b")])
    }

    /// Of a task on both sides, the record that got further stays.
    @Test func aTaskOnBothSidesIsKeptOnce() {
        var done = task("a", session: "mac2")
        done.ended = Date(timeIntervalSince1970: 1010)
        let open = task("a", session: "mac2", state: "active")
        #expect(TaskBook.merged([open], older: [done], session: "new") == [done])
        #expect(TaskBook.merged([done], older: [open], session: "new") == [done])
        #expect(TaskBook.merged([open], older: [done], session: "mac2") == [open])  // it runs here
    }

    @Test @MainActor func aChangedFileThatIsDamagedIsSetAside() throws {
        let dir = scratch(), url = dir.appendingPathComponent("history.json")
        defer { try? fm.removeItem(at: dir) }
        var time: TimeInterval = 100
        let state = app(dir, now: { time })
        state.taskUpdated(TaskUpdated(taskID: "1", state: "done", title: "ours"))
        try Data("{nope".utf8).write(to: url)
        state.taskUpdated(TaskUpdated(taskID: "2", state: "done", title: "later"))
        time += UserFile.goneAfter
        state.retryFiles(ready: [url])
        #expect(HistoryStore(url: url).load().map(\.title) == ["later", "ours"])
        #expect(try copies(dir).map { try Data(contentsOf: $0) } == [Data("{nope".utf8)])
        #expect(state.savedDataNotice?.contains("was kept as history.json.unreadable-") == true)
    }

    /// The other program writes in place: the first half is no damaged file.
    @Test @MainActor func aFileThatIsStillBeingWrittenIsWaitedFor() throws {
        let dir = scratch(), url = dir.appendingPathComponent("history.json")
        defer { try? fm.removeItem(at: dir) }
        var time: TimeInterval = 100
        let state = app(dir, now: { time })
        state.taskUpdated(TaskUpdated(taskID: "1", state: "done", title: "ours"))
        let all = try JSONEncoder().encode([task("theirs", session: "mac2")])
        for part in [Data(), all.prefix(10), all.prefix(20)] {
            try part.write(to: url)
            time += 4
            state.taskUpdated(TaskUpdated(taskID: "2", state: "done", title: "later"))
            #expect(state.history.unread && state.history.unsaved)
        }
        #expect(try copies(dir).isEmpty)
        try all.write(to: url)
        state.retryFiles(ready: [url])
        #expect(HistoryStore(url: url).load().map(\.title) == ["later", "ours", "theirs"])
        #expect(try copies(dir).isEmpty && state.savedDataNotice == nil)
    }

    /// Restored with nothing else to save: also gone at the next start.
    @Test @MainActor func aRestoredHistoryWithOnlyClearedTasksIsDeleted() throws {
        let dir = scratch(), url = dir.appendingPathComponent("history.json")
        defer { try? fm.removeItem(at: dir) }
        var ahead = task("ahead", session: "mac2")
        ahead.started = Date(timeIntervalSinceNow: 86_400)
        _ = HistoryStore(url: url).save([ahead, task("old")], session: "old")
        let before = try Data(contentsOf: url)
        let state = app(dir)
        #expect(state.tasks.count == 2)
        state.clearHistory()
        try before.write(to: url)
        state.historyOpened()
        #expect(state.tasks.isEmpty && !fm.fileExists(atPath: url.path))
        #expect(state.savedDataNotice?.contains("history.json came back after you cleared it. It held only what you cleared") == true)
        state.dismissSavedDataNotice()
        state.historyOpened()
        #expect(state.savedDataNotice == nil)  // once
        // Only in this run: after the next start a backup is read normally.
        try before.write(to: url)
        #expect(app(dir).tasks.map(\.title) == ["ahead", "old"])
        // That clock does not hide what is new since.
        var theirs = task("theirs", session: "mac2")
        theirs.started = Date(timeIntervalSinceNow: 5)
        try JSONEncoder().encode([ahead, theirs]).write(to: url)
        state.saveBeforeQuit()
        #expect(HistoryStore(url: url).load().map(\.title) == ["theirs"])
    }

    /// Deleted while SkyNet quits: the card is there at the next start, until dismissed.
    @Test @MainActor func aFileDeletedAtQuitIsSaidAtTheNextStart() throws {
        let dir = scratch(), url = dir.appendingPathComponent("history.json")
        let suite = "skynet.tests.deleted.\(UUID().uuidString)"
        let store = try #require(UserDefaults(suiteName: suite))
        defer {
            store.removePersistentDomain(forName: suite)
            try? fm.removeItem(at: dir)
        }
        _ = HistoryStore(url: url).save([task("old")], session: "old")
        let before = try Data(contentsOf: url)
        let state = testAppState(store: store, in: dir)
        state.clearHistory()
        try before.write(to: url)
        state.saveBeforeQuit()
        #expect(!fm.fileExists(atPath: url.path))
        let next = testAppState(store: store, in: dir)
        #expect(next.savedDataNotice?.contains("only what you cleared") == true)
        next.dismissSavedDataNotice()
        #expect(testAppState(store: store, in: dir).savedDataNotice == nil)
    }

    /// Never read, then missing for so long that it counts as gone. Cleared
    /// then, at once or after a new file was started, nothing of it returns.
    @Test(.enabled(if: geteuid() != 0, "root reads every file")) @MainActor
    func aFileThatWasNeverReadIsClearedAlsoOnceItCountsAsGone() throws {
        for (startsNew, touched) in [(false, false), (true, false), (true, true)] {
            let dir = scratch()
            defer { try? fm.removeItem(at: dir) }
            let files = try unreadable(in: dir)
            var time: TimeInterval = 100
            let state = app(dir, now: { time })
            try move(files, away: true)
            state.retryFiles(ready: [files.history, files.memory])
            time += UserFile.goneAfter
            state.retryFiles(ready: [files.history, files.memory])
            #expect(!state.history.unread && !state.memory.unread)
            if startsNew {
                state.taskUpdated(TaskUpdated(taskID: "1", state: "done", title: "new"))
                state.remember(task: "new")
                #expect(fm.fileExists(atPath: files.history.path) && fm.fileExists(atPath: files.memory.path))
            }
            if touched {  // our own new files are read: that says nothing of the old ones
                for url in [files.history, files.memory] {
                    try fm.setAttributes([.modificationDate: Date(timeIntervalSinceNow: -50)], ofItemAtPath: url.path)
                }
                state.historyOpened()
                #expect(state.tasks.map(\.title) == ["new"] && state.rememberedNow().tasks.map(\.text) == ["new"])
            }
            state.clearHistory()
            state.clearMemory()
            // Missing at the clear, and the person hears that.
            let said = startsNew ? "was missing when you cleared it. If you see old entries, clear it again." : "delete it by hand"
            #expect(state.savedDataNotice?.components(separatedBy: said).count == 3, "\(startsNew)")
            try move(files, away: false)
            try chmod(0o600, files.history)
            try chmod(0o600, files.memory)
            state.historyOpened()
            #expect(state.tasks.isEmpty && state.rememberedNow().isEmpty, "\(startsNew)")
            #expect(!fm.fileExists(atPath: files.history.path) && !fm.fileExists(atPath: files.memory.path), "\(startsNew)")
        }
    }

    /// Set aside as damaged and then cleared: nobody read what it held.
    @Test @MainActor func aFileSetAsideBeforeAClearDoesNotReturn() throws {
        let dir = scratch(), url = dir.appendingPathComponent("history.json")
        defer { try? fm.removeItem(at: dir) }
        _ = HistoryStore(url: url).save([task("old")], session: "old")
        let good = try Data(contentsOf: url)
        try good.prefix(20).write(to: url)
        let state = app(dir)
        #expect(try copies(dir).count == 1)
        state.clearHistory()
        try good.write(to: url)  // the sync tool brings the whole one
        state.historyOpened()
        #expect(state.tasks.isEmpty && !fm.fileExists(atPath: url.path))
        #expect(try copies(dir).isEmpty)
    }

    /// Cleared while away, then something new was saved: what comes next is
    /// maybe another Mac's, so it is waited for, never deleted unread.
    @Test(.enabled(if: geteuid() != 0, "root reads every file")) @MainActor
    func aSaveAfterTheClearEndsTheDeletingUnread() throws {
        let dir = scratch()
        defer { try? fm.removeItem(at: dir) }
        let files = try unreadable(in: dir)
        let state = app(dir)
        try move(files, away: true)
        state.clearHistory()
        #expect(state.savedDataNotice?.contains("removes it if it comes back before you quit") == true)
        state.taskUpdated(TaskUpdated(taskID: "1", state: "done", title: "new"))
        #expect(!state.history.forgotten && state.savedDataNotice?.contains("before you quit") != true)
        // There is a new file in its place now: never one to delete by hand.
        #expect(state.savedDataNotice?.contains("If you see old entries, clear it again.") == true)
        #expect(state.savedDataNotice?.contains("by hand") == false)

        var theirs = task("theirs", session: "mac2")
        theirs.started = Date(timeIntervalSinceNow: 5)
        try JSONEncoder().encode([theirs]).write(to: files.history, options: .atomic)
        try chmod(0, files.history)
        state.historyOpened()
        #expect(state.history.unread && fm.fileExists(atPath: files.history.path))
        try chmod(0o600, files.history)
        state.retryFiles(ready: [files.history])
        #expect(state.tasks.map(\.title) == ["theirs", "new"])
        #expect(HistoryStore(url: files.history).load() == state.tasks)
    }

    /// The save of the running task does not hide that a copy is still there.
    @Test(.enabled(if: geteuid() != 0, "root deletes everything")) @MainActor
    func aCopyThatCannotBeDeletedIsStillSaidAfterTheNextSave() throws {
        let dir = scratch(), copy = dir.appendingPathComponent("history.json.unreadable-1")
        defer {
            try? chmod(0o700, copy)
            try? fm.removeItem(at: dir)
        }
        try fm.createDirectory(at: copy, withIntermediateDirectories: true)
        try Data("x".utf8).write(to: copy.appendingPathComponent("x"))
        try chmod(0o500, copy)
        let state = app(dir)
        state.taskUpdated(TaskUpdated(taskID: "1", state: "active", title: "running"))
        state.clearHistory()
        #expect(!state.history.unsaved && state.tasks.map(\.title) == ["running"])
        #expect(state.savedDataNotice?.contains("could not delete") == true && state.savedDataNotice?.contains("unreadable-1") == true)
    }

    /// Back only half written when SkyNet quits, with no task to save. One
    /// that was away at the clear is deleted, another is set aside; both are
    /// said at the next start, once each, until dismissed.
    @Test(.enabled(if: geteuid() != 0, "root reads every file")) @MainActor
    func aClearedFileThatIsHalfWrittenAtQuitIsNotLeft() throws {
        for wasAway in [true, false] {
            let dir = scratch(), suite = "skynet.tests.half.\(UUID().uuidString)"
            let store = try #require(UserDefaults(suiteName: suite))
            defer {
                store.removePersistentDomain(forName: suite)
                try? fm.removeItem(at: dir)
            }
            let files = try unreadable(in: dir)
            if !wasAway { try chmod(0o600, files.history) }
            let state = testAppState(store: store, in: dir)
            if wasAway { try move(files, away: true) }
            state.clearHistory()
            #expect(state.history.forgotten == wasAway)
            try Data("[{".utf8).write(to: files.history)
            state.historyOpened()
            #expect(state.history.unread && state.tasks.isEmpty)
            state.saveBeforeQuit()
            #expect(!fm.fileExists(atPath: files.history.path))
            #expect(try copies(dir).count == (wasAway ? 0 : 1))
            let said = wasAway ? "SkyNet could not read it, so SkyNet deleted it" : "was kept as history.json.unreadable-"
            for _ in 0..<2 {
                let next = testAppState(store: store, in: dir)
                #expect(next.savedDataNotice?.components(separatedBy: said).count == 2, "\(wasAway)")
                #expect(next.savedDataNotice?.contains("may hold what you cleared") == !wasAway)
                next.saveBeforeQuit()  // not dismissed
            }
            testAppState(store: store, in: dir).dismissSavedDataNotice()
            #expect(testAppState(store: store, in: dir).savedDataNotice?.contains(said) != true)
        }
    }

    /// Damaged where nothing can be renamed or deleted, and cleared there:
    /// nobody read it, so the good one that comes later does not return.
    @Test(.enabled(if: geteuid() != 0, "root renames in every folder")) @MainActor
    func aDamagedFileThatCouldNotBeRenamedDoesNotReturnAfterAClear() throws {
        let dir = scratch(), url = dir.appendingPathComponent("history.json")
        defer {
            try? chmod(0o700, dir)
            try? fm.removeItem(at: dir)
        }
        _ = HistoryStore(url: url).save([task("old")], session: "old")
        let good = try Data(contentsOf: url)
        try good.prefix(20).write(to: url)
        try chmod(0o500, dir)
        let state = app(dir)
        #expect(state.history.unread)
        state.clearHistory()
        #expect(state.savedDataNotice?.contains("could not delete") == true)
        try chmod(0o700, dir)
        try good.write(to: url)
        state.historyOpened()
        #expect(state.tasks.isEmpty && !fm.fileExists(atPath: url.path))
    }

    /// What is kept for the next start is true then, and goes with a clear.
    @Test(.enabled(if: geteuid() != 0, "root reads every file")) @MainActor
    func theCardOfAnEarlierRunIsStillTrue() throws {
        let suite = "skynet.tests.earlier.\(UUID().uuidString)"
        let store = try #require(UserDefaults(suiteName: suite))
        let dir = scratch()
        defer {
            store.removePersistentDomain(forName: suite)
            try? fm.removeItem(at: dir)
        }
        let files = try unreadable(in: dir)
        try chmod(0o600, files.memory)
        // Missing at the clear, then replaced by a new file: not one to delete by hand.
        let first = testAppState(store: store, in: dir)
        try fm.removeItem(at: files.history)
        first.clearHistory()
        first.taskUpdated(TaskUpdated(taskID: "1", state: "done", title: "new"))
        first.saveBeforeQuit()
        let second = testAppState(store: store, in: dir)
        #expect(second.tasks.map(\.title) == ["new"])
        #expect(second.savedDataNotice?.contains("If you see old entries, clear it again") == true)
        #expect(second.savedDataNotice?.contains("by hand") == false && second.savedDataNotice?.contains("before you quit") == false)

        // Damaged at quit: said next time, until a clear deletes the copy.
        try Data("{nope".utf8).write(to: files.history)
        second.saveBeforeQuit()
        let third = testAppState(store: store, in: dir)
        #expect(third.savedDataNotice?.contains("was kept as history.json.unreadable-") == true)
        third.clearMemory()  // another file
        #expect(third.savedDataNotice?.contains("was kept as") == true)
        third.clearHistory()
        #expect(third.savedDataNotice == nil)
        third.saveBeforeQuit()
        #expect(testAppState(store: store, in: dir).savedDataNotice == nil)

        // A copy that the person deleted meanwhile is not spoken of.
        try Data("{nope".utf8).write(to: files.history)
        let fourth = testAppState(store: store, in: dir)
        fourth.saveBeforeQuit()
        #expect(testAppState(store: store, in: dir).savedDataNotice?.contains("was kept as") == true)
        for copy in try copies(dir) { try fm.removeItem(at: copy) }
        #expect(testAppState(store: store, in: dir).savedDataNotice == nil)
    }

    /// After the clear a new file was started, and the old one is back,
    /// unreadable, when SkyNet quits: it is not deleted unread, but told.
    @Test(.enabled(if: geteuid() != 0, "root reads every file")) @MainActor
    func anUnreadableFileAtQuitAfterAClearIsTold() throws {
        let suite = "skynet.tests.unread.\(UUID().uuidString)"
        let store = try #require(UserDefaults(suiteName: suite))
        let dir = scratch()
        defer {
            store.removePersistentDomain(forName: suite)
            try? fm.removeItem(at: dir)
        }
        let files = try unreadable(in: dir)
        let state = testAppState(store: store, in: dir)
        try move(files, away: true)
        state.clearHistory()
        state.taskUpdated(TaskUpdated(taskID: "1", state: "done", title: "new"))
        try fm.removeItem(at: files.history)
        try move(files, away: false)
        state.saveBeforeQuit()
        #expect(fm.fileExists(atPath: files.history.path))
        try chmod(0o600, files.history)
        let next = testAppState(store: store, in: dir)
        #expect(next.savedDataNotice?.contains("It may hold what you cleared") == true)
        next.clearHistory()
        #expect(next.savedDataNotice?.contains("history.json") != true)
    }

    /// Settings, when it is open, hears of what a retry merged.
    @Test @MainActor func aMergeIntoMemoryIsAnnounced() throws {
        let dir = scratch()
        defer { try? fm.removeItem(at: dir) }
        let state = app(dir)
        state.remember(task: "ours")
        let count = state.memoryChanges
        let other = MemoryStore(directory: dir.appendingPathComponent("other"))
        other.record(task: "theirs", at: Date(timeIntervalSinceNow: 5))
        try Data(contentsOf: other.url).write(to: state.memory.url, options: .atomic)
        state.retryFiles(ready: [])
        #expect(state.memoryChanges == count + 1 && state.memory.contents.tasks.map(\.text) == ["theirs", "ours"])
        state.retryFiles(ready: [])
        #expect(state.memoryChanges == count + 1)
    }

    /// Cleared while away, back and still unreadable, with a new task to save.
    @Test(.enabled(if: geteuid() != 0, "root reads every file")) @MainActor
    func aClearedHistoryThatComesBackUnreadableIsReplaced() throws {
        let dir = scratch()
        defer { try? fm.removeItem(at: dir) }
        let files = try unreadable(in: dir)
        let state = app(dir)
        try move(files, away: true)
        state.clearHistory()
        try move(files, away: false)
        state.taskUpdated(TaskUpdated(taskID: "1", state: "done", title: "new"))
        #expect(!state.history.unsaved)
        #expect(HistoryStore(url: files.history).load().map(\.title) == ["new"])
    }

    /// Old records share the brain's task ids: a merge never swaps one for another.
    @Test func tasksThatShareAnOldIDAreAllKept() {
        func old(_ title: String, at: Double, steps: Int) -> TaskRecord {
            TaskRecord(id: "1", title: title, state: "done", started: Date(timeIntervalSince1970: at), mode: "guide",
                       steps: (0..<steps).map { Step(id: "\($0)", line: "x", text: "x", status: .done) })
        }
        let a = old("a", at: 1, steps: 2), b = old("b", at: 2, steps: 5), c = old("c", at: 3, steps: 1)
        #expect(TaskBook.merged([a, b], older: [a, b, c], session: "new") == [c, b, a])
    }

    /// Another Mac's open task is not shown as the one that runs here.
    @Test @MainActor func onlyThisSessionsTaskIsCurrent() throws {
        let dir = scratch(), url = dir.appendingPathComponent("history.json")
        defer { try? fm.removeItem(at: dir) }
        let state = app(dir)
        state.taskUpdated(TaskUpdated(taskID: "1", state: "active", title: "here"))
        var theirs = task("there", session: "mac2", state: "active")
        theirs.started = Date(timeIntervalSinceNow: 5)
        try JSONEncoder().encode([theirs]).write(to: url, options: .atomic)
        state.historyOpened()
        #expect(state.tasks.map(\.title) == ["there", "here"] && state.current?.title == "here")
        state.taskUpdated(TaskUpdated(taskID: "1", state: "done", title: "here"))
        #expect(state.current == nil)
    }

    /// The person sees it in the popover's card for it, and the old tasks come
    /// back into the list once the file can be read.
    @Test(.enabled(if: geteuid() != 0, "root reads every file")) @MainActor
    func theAppSaysSoAndShowsTheOldTasksLater() throws {
        let dir = scratch(), url = dir.appendingPathComponent("history.json")
        defer { try? fm.removeItem(at: dir) }
        _ = HistoryStore(url: url).save([task("old")], session: "old")
        try chmod(0, url)
        let state = app(dir)
        #expect(state.savedDataNotice?.contains("history.json") == true)
        state.historyOpened()
        #expect(state.tasks.isEmpty && state.history.unread)
        try chmod(0o600, url)
        state.taskUpdated(TaskUpdated(taskID: "1", state: "done", title: "new"))
        #expect(state.tasks.map(\.title) == ["new", "old"])
        #expect(state.savedDataNotice == nil)  // read and saved: no longer true
        #expect(HistoryStore(url: url).load().map(\.title) == ["new", "old"])
    }
}
