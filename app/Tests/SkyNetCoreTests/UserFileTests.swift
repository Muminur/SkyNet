import Foundation
import Testing
@testable import SkyNetCore

/// A memory file that cannot be read is never written over, and one that
/// cannot be understood is set aside. Only temp folders, never ~/.skynet.
@Suite struct UserFileTests {
    let fm = FileManager.default

    /// A new private folder inside the package build folder, never /tmp.
    func scratch() throws -> URL {
        let dir = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent()
            .deletingLastPathComponent().appendingPathComponent(".build/test-scratch/\(UUID().uuidString)")
        try fm.createDirectory(at: dir, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
        return dir
    }

    func chmod(_ mode: Int, _ url: URL) throws {
        try fm.setAttributes([.posixPermissions: mode], ofItemAtPath: url.path)
    }

    func copies(_ dir: URL, of name: String = "memory.json") throws -> [URL] {
        try fm.contentsOfDirectory(atPath: dir.path).filter { $0.hasPrefix(name + ".unreadable-") }.sorted()
            .map { dir.appendingPathComponent($0) }
    }

    /// memory.json with these tasks (newest first) and preferences.
    func write(tasks: [String], preferences: [String] = [], in dir: URL) throws -> URL {
        var c = MemoryStore.Contents()
        let at = Date(timeIntervalSince1970: 1_700_000_000)
        c.tasks = tasks.map { .init(text: $0, at: at) }
        c.preferences = preferences.map { .init(text: $0, at: at) }
        let url = dir.appendingPathComponent("memory.json")
        try JSONEncoder.memory.encode(c).write(to: url)
        return url
    }

    // MARK: Memory

    @Test(.enabled(if: geteuid() != 0, "root reads every file"))
    func anUnreadableMemoryIsLeftAloneThenMerged() throws {
        let dir = try scratch()
        defer { try? fm.removeItem(at: dir) }
        let url = try write(tasks: (0..<11).map { "old \($0)" }, preferences: ["I use Arc"], in: dir)
        let before = try Data(contentsOf: url)
        try chmod(0, url)

        let m = MemoryStore(directory: dir)
        #expect(m.contents.isEmpty)
        #expect(m.takeNotice()?.contains("left as it is") == true)
        m.record(task: "new 1")
        m.record(task: "OLD 0")
        #expect(m.contents.tasks.map(\.text) == ["OLD 0", "new 1"])  // kept for this run
        #expect(throws: UserFileError.unreadable) { try m.save() }
        #expect(m.takeNotice() == nil)  // said once

        try chmod(0o600, url)
        #expect(try Data(contentsOf: url) == before)
        #expect(try copies(dir).isEmpty)  // it may be a good file: not moved either

        m.record(task: "new 2")
        // This run's first, then the file's; no repeats; the oldest over the cap goes.
        let want = ["new 2", "OLD 0", "new 1"] + (1..<10).map { "old \($0)" }
        #expect(want.count == MemoryStore.maxTasks)
        #expect(m.contents.tasks.map(\.text) == want)
        let again = MemoryStore(directory: dir)
        #expect(again.contents.tasks.map(\.text) == want)
        #expect(again.contents.preferences.map(\.text) == ["I use Arc"])
    }

    @Test(.enabled(if: geteuid() != 0, "root reads every file"))
    func secretsAreMaskedInAMemoryReadLate() throws {
        let dir = try scratch()
        defer { try? fm.removeItem(at: dir) }
        let url = try write(tasks: ["paste sk-proj-abcdefgh0123456789 into the field", "my password is hunter2", "open Safari"], in: dir)
        try chmod(0, url)
        let m = MemoryStore(directory: dir)
        try chmod(0o600, url)
        m.record(task: "new")
        #expect(m.contents.tasks.map(\.text) == ["new", "paste into the field", "open Safari"])
        let saved = try String(contentsOf: url, encoding: .utf8)
        #expect(!saved.contains("sk-proj") && !saved.contains("hunter2"))
    }

    @Test func aMemoryThatCannotBeUnderstoodIsSetAside() throws {
        let bad: [Data] = [
            Data(#"{"version": 1, "preferences": [], "tasks": [{"text": "cut sho"#.utf8),
            Data(),
            Data([0xFF, 0xFE, 0x00]),
            Data(#"{"version": 2, "preferences": [], "tasks": []}"#.utf8),
            Data(#"{"entries": []}"#.utf8),
        ]
        for (i, bytes) in bad.enumerated() {
            let dir = try scratch()
            defer { try? fm.removeItem(at: dir) }
            let url = dir.appendingPathComponent("memory.json")
            try bytes.write(to: url)
            let m = MemoryStore(directory: dir)
            #expect(m.contents.isEmpty)
            #expect(m.takeNotice()?.contains("was kept as memory.json.unreadable-") == true, "case \(i)")
            m.record(task: "new")
            let kept = try copies(dir)
            #expect(kept.count == 1, "case \(i)")
            #expect(try kept.first.map { try Data(contentsOf: $0) } == bytes, "case \(i): as it was")
            #expect(MemoryStore(directory: dir).contents.tasks.map(\.text) == ["new"])
        }
    }

    @Test func aMissingMemoryIsEmpty() throws {
        let dir = try scratch()
        defer { try? fm.removeItem(at: dir) }
        for folder in [dir, dir.appendingPathComponent("not/there")] {
            let m = MemoryStore(directory: folder)
            #expect(m.contents.isEmpty && m.takeNotice() == nil && !m.leftOnDisk)
            try m.clear()
            m.record(task: "new")
            #expect(MemoryStore(directory: folder).contents.tasks.map(\.text) == ["new"])
            #expect(try copies(folder).isEmpty)
        }
    }

    @Test func clearingMemoryRemovesTheCopiesToo() throws {
        let dir = try scratch()
        defer { try? fm.removeItem(at: dir) }
        try Data("{nope".utf8).write(to: dir.appendingPathComponent("memory.json"))
        let other = dir.appendingPathComponent("memory.json.unreadable-note")
        try Data("mine".utf8).write(to: other)
        try Data("half".utf8).write(to: dir.appendingPathComponent(".memory.json.tmp"))
        let m = MemoryStore(directory: dir)
        #expect(m.leftOnDisk)  // so Settings lets the person clear it
        try m.clear()
        #expect(!m.leftOnDisk)
        #expect(try fm.contentsOfDirectory(atPath: dir.path) == [other.lastPathComponent])
    }

    @Test(.enabled(if: geteuid() != 0, "root reads every file"))
    func aClearedMemoryThatWasUnreadNeverComesBack() throws {
        let dir = try scratch()
        defer { try? fm.removeItem(at: dir) }
        try chmod(0, try write(tasks: ["old"], in: dir))
        let m = MemoryStore(directory: dir)
        try m.clear()
        m.record(task: "new")
        #expect(MemoryStore(directory: dir).contents.tasks.map(\.text) == ["new"])
    }

    @Test func aHalfWrittenMemoryCountsAsLeft() throws {
        let dir = try scratch()
        defer { try? fm.removeItem(at: dir) }
        try Data("half".utf8).write(to: dir.appendingPathComponent(".memory.json.tmp"))
        let m = MemoryStore(directory: dir)
        #expect(m.leftOnDisk && m.contents.isEmpty)
        try m.clear()
        #expect(try fm.contentsOfDirectory(atPath: dir.path).isEmpty)
    }

    @Test(.enabled(if: geteuid() != 0, "root reads every file"))
    func aLateMergeInSettingsIsSaved() throws {
        let dir = try scratch()
        defer { try? fm.removeItem(at: dir) }
        let url = try write(tasks: ["old"], in: dir)
        try chmod(0, url)
        let m = MemoryStore(directory: dir)
        m.record(task: "new")
        #expect(m.load().tasks.map(\.text) == ["new"])
        #expect(m.trouble != nil)
        try chmod(0o600, url)
        #expect(m.load().tasks.map(\.text) == ["new", "old"])
        #expect(m.trouble == nil)
        #expect(MemoryStore(directory: dir).contents.tasks.map(\.text) == ["new", "old"])
    }

    @Test func aFolderOthersCanChangeIsSaidOnce() throws {
        let dir = try scratch()
        defer { try? fm.removeItem(at: dir) }
        try chmod(0o777, dir)
        let m = MemoryStore(directory: dir)
        m.record(task: "one")
        #expect(m.takeNotice()?.contains("chmod 700") == true)
        m.record(task: "two")
        #expect(m.takeNotice() == nil)
        try chmod(0o700, dir)
        #expect(m.load().tasks.count == 2)
        #expect(MemoryStore(directory: dir).contents.tasks.map(\.text) == ["two", "one"])
    }

    @Test func aTestProcessNeverGetsTheUsersMemory() throws {
        let folder = try #require(TestRun.folder)
        #expect(MemoryStore.defaultDirectory.path.hasPrefix(folder.path))
        #expect(MemoryStore.defaultDirectory != fm.homeDirectoryForCurrentUser.appendingPathComponent(".skynet"))
    }

    @Test func anAppBundleIsNeverATestProcess() {
        let runner = URL(fileURLWithPath: "/Library/Developer/CommandLineTools/usr/libexec/swift/pm")
        #expect(TestRun.isTest(bundle: runner, process: "swiftpm-testing-helper", xctest: false))
        #expect(TestRun.isTest(bundle: runner, process: "xctest", xctest: false))
        #expect(TestRun.isTest(bundle: runner, process: "other", xctest: true))
        #expect(!TestRun.isTest(bundle: runner, process: "SkyNetApp", xctest: false))
        for path in ["/Applications/SkyNet.app", "/tmp/a.xctest/SkyNet.app"] {
            #expect(!TestRun.isTest(bundle: URL(fileURLWithPath: path), process: "xctest", xctest: true))
        }
    }

    /// The file is unreadable, then away for a moment, then back.
    @Test(.enabled(if: geteuid() != 0, "root reads every file"))
    func noEmptyMemoryIsWrittenWhileTheFileIsAway() throws {
        let dir = try scratch()
        defer { try? fm.removeItem(at: dir) }
        let url = try write(tasks: ["old"], in: dir), away = dir.appendingPathComponent("away")
        try chmod(0, url)
        let m = MemoryStore(directory: dir)
        #expect(!m.unsaved)
        try fm.moveItem(at: url, to: away)
        #expect(m.load().isEmpty)
        #expect(!fm.fileExists(atPath: url.path))
        try fm.moveItem(at: away, to: url)
        try chmod(0o600, url)
        m.record(task: "new")
        #expect(MemoryStore(directory: dir).contents.tasks.map(\.text) == ["new", "old"])
    }

    // MARK: Changed by another program

    /// What another program does: a new file in the place of the old one.
    func replace(_ url: URL, tasks: [(String, Date)]) throws {
        var c = MemoryStore.Contents()
        c.tasks = tasks.map { .init(text: $0.0, at: $0.1) }
        try JSONEncoder.memory.encode(c).write(to: url, options: .atomic)
    }

    @Test func aMemoryChangedByAnotherProgramIsMergedNotReplaced() throws {
        let dir = try scratch()
        defer { try? fm.removeItem(at: dir) }
        let m = MemoryStore(directory: dir), start = Date(timeIntervalSinceNow: -1000)
        m.record(task: "ours 1", at: start)
        #expect(!m.needsLoadAtQuit)  // our own save is no change
        try replace(m.url, tasks: [("theirs", start + 10), ("paste sk-proj-abcdefgh0123456789 here", start + 5)])
        #expect(m.needsLoadAtQuit)
        m.record(task: "ours 2", at: start + 20)
        let want = ["ours 2", "theirs", "paste here", "ours 1"]
        #expect(m.contents.tasks.map(\.text) == want)
        #expect(MemoryStore(directory: dir).contents.tasks.map(\.text) == want)
        #expect(try !String(contentsOf: m.url, encoding: .utf8).contains("sk-proj"))
        // With nothing new here: opening Settings, or quitting, merges and saves too.
        try replace(m.url, tasks: [("theirs 2", start + 30)])
        #expect(m.load().tasks.map(\.text) == ["theirs 2"] + want)
        #expect(MemoryStore(directory: dir).contents.tasks.map(\.text) == ["theirs 2"] + want && !m.needsLoadAtQuit)
    }

    /// Both sides are full: the newest of either stay, whoever wrote them.
    @Test func aMergeOfTwoFullMemoriesKeepsTheNewestOfBoth() throws {
        let dir = try scratch()
        defer { try? fm.removeItem(at: dir) }
        let m = MemoryStore(directory: dir), start = Date(timeIntervalSinceNow: -1000)
        for i in 0..<12 { m.record(task: "ours \(i)", at: start + Double(2 * i)) }
        try replace(m.url, tasks: (0..<12).reversed().map { ("theirs \($0)", start + Double(2 * $0 + 1)) })
        let want = (6..<12).reversed().flatMap { ["theirs \($0)", "ours \($0)"] }
        #expect(m.load().tasks.map(\.text) == want)
    }

    @Test func whatClearMemoryRemovedIsNotMergedBack() throws {
        let dir = try scratch()
        defer { try? fm.removeItem(at: dir) }
        let m = MemoryStore(directory: dir), old = Date(timeIntervalSinceNow: -1000)
        m.record(task: "secret plan", at: old)
        try m.clear()
        // A sync tool puts it back, with one entry from after the clear and an
        // older one that was not here: both are merged.
        try replace(m.url, tasks: [("theirs", Date(timeIntervalSinceNow: 5)), ("secret plan", old), ("unknown here", old)])
        #expect(m.load().tasks.map(\.text) == ["theirs", "unknown here"] && m.notice == nil)
        m.record(task: "new", at: Date(timeIntervalSinceNow: 6))
        #expect(MemoryStore(directory: dir).contents.tasks.map(\.text) == ["new", "theirs", "unknown here"])
        #expect(try !String(contentsOf: m.url, encoding: .utf8).contains("secret plan"))
    }

    /// Damaged, or from a newer SkyNet: what is remembered is written anew.
    @Test func aMemoryReplacedByADamagedOneIsNotLost() throws {
        for quits in [false, true] {
            let dir = try scratch()
            defer { try? fm.removeItem(at: dir) }
            var time: TimeInterval = 100
            let m = MemoryStore(directory: dir, now: { time })
            m.record(task: "ours")
            try Data(#"{"version": 2, "tasks": []}"#.utf8).write(to: m.url)
            if quits {
                #expect(m.needsLoadAtQuit)
                m.loadAtQuit()
            } else {
                #expect(m.load().tasks.map(\.text) == ["ours"] && m.unread)  // it may be half written
                #expect(try copies(dir).isEmpty)
                time += UserFile.goneAfter
                _ = m.load()
            }
            #expect(try copies(dir).count == 1)
            #expect(MemoryStore(directory: dir).contents.tasks.map(\.text) == ["ours"])
        }
    }

    /// What was cleared includes what another program had just added.
    /// Nothing else to save: it is gone at the next start too.
    @Test func aRestoredMemoryWithOnlyClearedEntriesIsDeleted() throws {
        let dir = try scratch()
        defer { try? fm.removeItem(at: dir) }
        let m = MemoryStore(directory: dir), ahead = Date(timeIntervalSinceNow: 86_400)
        m.record(task: "ours")
        let held = [("from a clock that is ahead", ahead), ("old", Date(timeIntervalSinceNow: -1000))]
        try replace(m.url, tasks: held)
        try m.clear()
        try replace(m.url, tasks: held)
        #expect(m.load().isEmpty)
        #expect(!fm.fileExists(atPath: m.url.path))
        let said = try #require(m.takeNotice())
        #expect(said.contains("memory.json") && said.contains("only what you cleared") && said.contains("while SkyNet is closed"))
        #expect(m.load().isEmpty && m.notice == nil)  // once
        // Only in this run: after the next start a backup is read normally.
        try replace(m.url, tasks: held)
        #expect(MemoryStore(directory: dir).contents.tasks.map(\.text) == held.map(\.0))
        // That clock does not hide what is new since.
        try replace(m.url, tasks: [("theirs", Date(timeIntervalSinceNow: 5))])
        #expect(m.load().tasks.map(\.text) == ["theirs"])
    }

    /// Cleared, asked for again, then the old file comes back: it is deleted,
    /// and the new entry, with the same text, is written.
    @Test func aRequestRepeatedAfterAClearIsNotLost() throws {
        let dir = try scratch()
        defer { try? fm.removeItem(at: dir) }
        let m = MemoryStore(directory: dir), old = Date(timeIntervalSinceNow: -1000)
        m.record(task: "I use Arc", at: old)
        let before = try Data(contentsOf: m.url)
        try m.clear()
        m.record(task: "I use Arc")
        try before.write(to: m.url, options: .atomic)
        #expect(m.load().tasks.map(\.text) == ["I use Arc"])
        #expect(m.notice?.contains("only what you cleared") == true)
        let saved = MemoryStore(directory: dir).contents
        #expect(saved.tasks.map(\.text) == ["I use Arc"] && saved.preferences.map(\.text) == ["I use Arc"])
        #expect(saved.tasks.allSatisfy { $0.at > old + 500 })
    }

    /// Our own new file, only touched, is no old one that came back; also
    /// when its entry is from the second of the clear.
    @Test(.enabled(if: geteuid() != 0, "root reads every file"))
    func aNewFileThatIsOnlyTouchedAfterAClearStays() throws {
        let dir = try scratch()
        defer { try? fm.removeItem(at: dir) }
        try chmod(0, try write(tasks: ["old"], in: dir))
        let m = MemoryStore(directory: dir)
        try m.clear()
        m.record(task: "I use Arc")
        try fm.setAttributes([.modificationDate: Date(timeIntervalSinceNow: -50)], ofItemAtPath: m.url.path)
        #expect(m.changed)
        #expect(m.load().tasks.map(\.text) == ["I use Arc"] && m.notice == nil)
        #expect(MemoryStore(directory: dir).contents.tasks.map(\.text) == ["I use Arc"])
    }

    // MARK: The file itself

    @Test func aChangeByAnotherProgramIsSeenAndOurOwnSaveIsNot() throws {
        let dir = try scratch()
        defer { try? fm.removeItem(at: dir) }
        let url = dir.appendingPathComponent("n.json")
        let f = UserFile(url)
        #expect(try f.read(bytes) == nil)
        #expect(!f.changed)
        try f.write { try Data("ours".utf8).write(to: url, options: .atomic) }
        #expect(!f.changed)
        #expect(try f.read(bytes) == nil)
        // In place with the same length, a new file, and one with an older date.
        try fm.setAttributes([.modificationDate: Date(timeIntervalSince1970: 1000)], ofItemAtPath: url.path)
        #expect(f.changed)
        #expect(throws: UserFileError.notRead) { try f.write { Issue.record("written over") } }
        #expect(try f.read(bytes) == Data("ours".utf8))
        #expect(!f.changed)
        try Data("them".utf8).write(to: url, options: .atomic)
        #expect(f.changed)
        #expect(try f.read(bytes) == Data("them".utf8))
        try fm.removeItem(at: url)
        #expect(!f.changed)  // deleted: the next save writes it again
        try f.write { try Data("ours".utf8).write(to: url, options: .atomic) }
        #expect(try Data(contentsOf: url) == Data("ours".utf8))
    }

    @Test(.enabled(if: geteuid() != 0, "root reads every file"))
    func onlyAFileThatIsReadableAndNotLargeIsTriedOnATimer() throws {
        let dir = try scratch()
        defer { try? fm.removeItem(at: dir) }
        let url = dir.appendingPathComponent("n.json")
        #expect(UserFile.canBeRead(url))  // missing: its five seconds run
        try Data("x".utf8).write(to: url)
        #expect(UserFile.canBeRead(url))
        try chmod(0, url)
        #expect(!UserFile.canBeRead(url))
        try chmod(0o600, url)
        try Data(count: (8 << 20) + 1).write(to: url)
        #expect(!UserFile.canBeRead(url))
    }

    @Test(.enabled(if: geteuid() != 0, "root renames in every folder"))
    func aDamagedFileThatCannotBeRenamedIsLeftAlone() throws {
        let dir = try scratch()
        defer {
            try? chmod(0o700, dir)
            try? fm.removeItem(at: dir)
        }
        let url = dir.appendingPathComponent("n.json")
        try Data("bad".utf8).write(to: url)
        try chmod(0o500, dir)
        let f = UserFile(url)
        for _ in 0..<2 { #expect(throws: UserFileError.notSetAside) { try f.read { _ -> Int in throw Bad() } } }
        #expect(throws: UserFileError.notRead) { try f.write { Issue.record("written over") } }
        #expect(f.unread)
        #expect(f.takeNotice()?.components(separatedBy: "could not rename it").count == 2)  // said once
        #expect(f.takeNotice() == nil)
        #expect(try Data(contentsOf: url) == Data("bad".utf8))
        #expect(try fm.contentsOfDirectory(atPath: dir.path) == ["n.json"])
    }

    struct Bad: Error {}
    func bytes(_ d: Data) -> Data { d }

    @Test(.enabled(if: geteuid() != 0, "root reads every file"))
    func theTimeAnUnreadFileIsMissingStartsAgainWhenItIsSeen() throws {
        let dir = try scratch()
        defer { try? fm.removeItem(at: dir) }
        let url = dir.appendingPathComponent("n.json"), away = dir.appendingPathComponent("away")
        try Data("old".utf8).write(to: url)
        try chmod(0, url)
        var time: TimeInterval = 100
        let f = UserFile(url, now: { time })
        let refused: () -> Void = {
            #expect(throws: UserFileError.unreadable) { try f.read(bytes) }
            #expect(throws: UserFileError.notRead) { try f.write { Issue.record("written") } }
            #expect(f.unread)
        }
        refused()
        try fm.moveItem(at: url, to: away)
        time = 200  // counted from the first try that finds it missing
        refused()
        time = 203
        try fm.moveItem(at: away, to: url)
        refused()
        try fm.moveItem(at: url, to: away)
        time = 206
        refused()
        time = 210.9
        refused()
        time = 211
        #expect(try f.read(bytes) == nil)
        #expect(!f.unread && f.notice == nil)
    }

    /// Missing, back but damaged where nothing can be renamed, missing again:
    /// it was seen, so the time starts again.
    @Test(.enabled(if: geteuid() != 0, "root reads every file"))
    func theTimeStartsAgainWhenTheFileIsSeenDamaged() throws {
        let dir = try scratch()
        defer {
            try? chmod(0o700, dir)
            try? fm.removeItem(at: dir)
        }
        let url = dir.appendingPathComponent("n.json"), away = dir.appendingPathComponent("away")
        try Data("bad".utf8).write(to: url)
        try chmod(0, url)
        var time: TimeInterval = 100
        let f = UserFile(url, now: { time })
        let damaged: (Data) throws -> Data = { _ in throw Bad() }
        #expect(throws: UserFileError.unreadable) { try f.read(damaged) }
        try fm.moveItem(at: url, to: away)
        #expect(throws: UserFileError.unreadable) { try f.read(damaged) }

        time = 103
        try chmod(0o600, away)
        try fm.moveItem(at: away, to: url)
        try chmod(0o500, dir)
        #expect(throws: UserFileError.notSetAside) { try f.read(damaged) }

        time = 106
        try chmod(0o700, dir)
        try fm.moveItem(at: url, to: away)
        #expect(throws: UserFileError.unreadable) { try f.read(damaged) }
        time = 111
        #expect(try f.read(damaged) == nil)
    }

    @Test func aMoveToANewNameNeverReplaces() throws {
        let dir = try scratch()
        defer { try? fm.removeItem(at: dir) }
        let from = dir.appendingPathComponent("from"), to = dir.appendingPathComponent("to")
        try Data("ours".utf8).write(to: from)
        try Data("theirs".utf8).write(to: to)
        #expect(throws: UserFileError.notRead) { try UserFile.moveNew(from, to: to) }
        #expect(try Data(contentsOf: to) == Data("theirs".utf8))
        #expect(try Data(contentsOf: from) == Data("ours".utf8))
        try fm.removeItem(at: to)
        try UserFile.moveNew(from, to: to)
        #expect(try Data(contentsOf: to) == Data("ours".utf8))
        #expect(!fm.fileExists(atPath: from.path))
        #expect(throws: (any Error).self) { try UserFile.moveNew(from, to: dir.appendingPathComponent("other")) }  // no source
    }

    /// Memory unreadable and away for a moment while the person clears it.
    func clearedWhileAway(in dir: URL) throws -> (memory: MemoryStore, file: URL, away: URL) {
        let url = try write(tasks: ["old"], in: dir), away = dir.appendingPathComponent("away")
        try chmod(0, url)
        let m = MemoryStore(directory: dir)
        try fm.moveItem(at: url, to: away)
        #expect(m.leftOnDisk)  // so Settings lets the person clear it
        try m.clear()
        #expect(m.notice?.contains("comes back") == true && !m.leftOnDisk && m.needsLoadAtQuit)
        try chmod(0o600, away)
        return (m, url, away)
    }

    @Test(.enabled(if: geteuid() != 0, "root reads every file"))
    func aClearedMemoryThatComesBackIsDeleted() throws {
        let dir = try scratch()
        defer { try? fm.removeItem(at: dir) }
        let (m, url, away) = try clearedWhileAway(in: dir)
        #expect(m.load().isEmpty)
        try fm.moveItem(at: away, to: url)
        #expect(m.load().isEmpty)
        #expect(!fm.fileExists(atPath: url.path) && m.notice?.contains("nothing newer than the clear") == true)
        #expect(MemoryStore(directory: dir).contents.isEmpty)
    }

    @Test(.enabled(if: geteuid() != 0, "root reads every file"))
    func aClearedMemoryThatComesBackOverANewOneIsReplaced() throws {
        let dir = try scratch()
        defer { try? fm.removeItem(at: dir) }
        let (m, url, away) = try clearedWhileAway(in: dir)
        m.record(task: "new")
        try fm.removeItem(at: url)
        try fm.moveItem(at: away, to: url)
        #expect(m.load().tasks.map(\.text) == ["new"])
        #expect(MemoryStore(directory: dir).contents.tasks.map(\.text) == ["new"])
    }

    @Test func aHalfWrittenMemoryIsDeletedByTheNextSave() throws {
        let dir = try scratch()
        defer { try? fm.removeItem(at: dir) }
        try Data("half".utf8).write(to: dir.appendingPathComponent(".memory.json.tmp"))
        MemoryStore(directory: dir).record(task: "new")
        #expect(try fm.contentsOfDirectory(atPath: dir.path) == ["memory.json"])
    }

    @Test func aFileThatAppearsDuringTheFirstWriteIsNotReplaced() throws {
        let dir = try scratch()
        defer { try? fm.removeItem(at: dir) }
        let url = dir.appendingPathComponent("n.json"), half = dir.appendingPathComponent("half")
        let f = UserFile(url)
        #expect(try f.read(bytes) == nil)
        try Data("ours".utf8).write(to: half)
        #expect(throws: UserFileError.notRead) {
            try f.write {
                try Data("theirs".utf8).write(to: url)
                try f.put(half)
            }
        }
        #expect(try f.read(bytes) == Data("theirs".utf8))  // so the next save has it
        try f.write { try f.put(half) }
        #expect(try Data(contentsOf: url) == Data("ours".utf8))
        #expect(!fm.fileExists(atPath: half.path))
    }

    @Test func theOldestAndTheNewestFourCopiesAreKept() throws {
        let dir = try scratch()
        defer { try? fm.removeItem(at: dir) }
        let url = dir.appendingPathComponent("n.json")
        // Not copies of this file: never touched.
        let others = ["n.json.unreadable-note", "m.json.unreadable-1"].map { dir.appendingPathComponent($0) }
        for o in others { try Data("mine".utf8).write(to: o) }
        for i in 0..<8 {
            try Data("bad \(i)".utf8).write(to: url)
            #expect(try UserFile(url).read { _ -> Int in throw Bad() } == nil)
            #expect(!fm.fileExists(atPath: url.path))
        }
        let kept = try copies(dir, of: "n.json").filter { $0 != others[0] }
        #expect(try kept.map { try String(contentsOf: $0, encoding: .utf8) } == [0, 4, 5, 6, 7].map { "bad \($0)" })
        #expect(others.allSatisfy { fm.fileExists(atPath: $0.path) })
    }

    @Test func nothingUnreadIsWrittenOver() throws {
        let dir = try scratch()
        defer { try? fm.removeItem(at: dir) }
        let url = dir.appendingPathComponent("n.json")
        let text = { (d: Data) in String(decoding: d, as: UTF8.self) }
        let f = UserFile(url)
        #expect(try f.read(text) == nil)
        // It appears after all (a sync tool puts it back).
        try Data("theirs".utf8).write(to: url)
        #expect(throws: UserFileError.notRead) { try f.write { try Data("ours".utf8).write(to: url) } }
        #expect(try f.read(text) == "theirs")
        #expect(try f.read(text) == nil)  // known from now on
        try f.write { try Data("ours".utf8).write(to: url) }
        #expect(try String(contentsOf: url, encoding: .utf8) == "ours")

        // A link to a file on a disk that is not connected is not a missing file.
        let link = dir.appendingPathComponent("link.json")
        try fm.createSymbolicLink(at: link, withDestinationURL: dir.appendingPathComponent("away.json"))
        let l = UserFile(link)
        #expect(throws: UserFileError.unreadable) { try l.read(text) }
        #expect(l.takeNotice()?.contains("left as it is") == true)
        #expect(throws: UserFileError.notRead) { try l.write {} }
    }

    @Test func theLogAndTheNoticeNeverQuoteTheFile() throws {
        let dir = try scratch()
        defer { try? fm.removeItem(at: dir) }
        let url = dir.appendingPathComponent("n.json")
        for text in [#"{"version": 1, "tasks": "hunter2"}"#, "hunter2", #"{"version": 9, "tasks": ["hunter2"]}"#] {
            try Data(text.utf8).write(to: url)
            let f = UserFile(url)
            _ = try f.read { data -> MemoryStore.Contents in
                try UserFile.refuseNewer(data, than: 1)
                return try JSONDecoder.memory.decode(MemoryStore.Contents.self, from: data)
            }
            #expect(!f.logged.isEmpty)
            for line in f.logged { #expect(!line.contains("hunter2") && !line.contains(NSHomeDirectory())) }
            #expect(f.takeNotice()?.contains("hunter2") == false)
        }
    }
}
