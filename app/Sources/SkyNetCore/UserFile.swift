import Foundation

public enum UserFileError: Error, Equatable {
    /// The file is there and cannot be read now, or was and is away for a moment.
    case unreadable
    /// It cannot be understood, nor renamed.
    case notSetAside
    /// A write was asked for while the file holds something nobody read.
    case notRead
    /// A newer SkyNet wrote it.
    case newer
    /// Something `remove` should delete is still there.
    case notRemoved
}

/// A test process never reaches the user's own files: the default places of
/// History and Memory are in this folder there. Nil in the app.
public enum TestRun {
    public static let folder: URL? = {
        let p = ProcessInfo.processInfo
        guard isTest(bundle: Bundle.main.bundleURL, process: p.processName, xctest: NSClassFromString("XCTestCase") != nil) else { return nil }
        return FileManager.default.temporaryDirectory.appendingPathComponent("skynet-tests-\(p.processIdentifier)")
    }()

    /// Never an app bundle, whatever its executable is called: the real app
    /// must not end up on an empty temp folder. SwiftPM's runners are not one.
    static func isTest(bundle: URL, process: String, xctest: Bool) -> Bool {
        bundle.pathExtension.lowercased() != "app" && (xctest || ["xctest", "swiftpm-testing-helper"].contains(process))
    }
}

/// A file the app loads, changes and writes back whole (History, Memory).
///
/// One that another program changed since it was read or written here counts
/// as unread again: its entries are merged before the next save.
///
/// Only a file that is not there counts as empty. One that is there and
/// cannot be read (no permission, a sync tool, a disk error) may be a good
/// one: it is never written over, and each save tries to read it again first.
/// When such a file goes missing, a sync or restore tool may be swapping it:
/// it counts as gone only once it has been missing for `goneAfter` seconds.
/// One that reads but cannot be understood (cut short, damaged, from a newer
/// SkyNet) is renamed, and only then is a new one started.
public final class UserFile {
    /// Renamed copies kept per file: the oldest, which most likely holds the
    /// most, and the newest four.
    public static let keepAside = 5
    /// Seconds, from the first try that finds an unread file missing.
    public static let goneAfter: TimeInterval = 5

    /// The largest file, in bytes, that is tried again on a timer.
    public static let retryLimit: Int64 = 8 << 20

    public let url: URL
    /// What the file holds is known: it was read, or written by this run.
    /// Until then nothing is written over it.
    public private(set) var known = false
    /// It is there (or was, a moment ago), and what it holds could not be read so far.
    public private(set) var unread = false
    /// This run met a file here that it never read, and that is gone or was
    /// set aside since: nobody knows what it holds, should it come back.
    /// Reading the file that is here now does not change that; a clear, which
    /// then goes by the dates, does.
    private var missed = false
    /// Such a file went missing: it may come back.
    private var lost = false
    /// A clear cannot know all that it clears.
    public var unsure: Bool { unread || missed }
    /// The person cleared it in this run.
    private var wasCleared = false
    /// When a try first found it missing after it was unread, until it is seen again.
    private var missingSince: TimeInterval?
    /// `remove` was asked for while the file was away: what comes back in
    /// this run is not wanted either.
    public private(set) var forgotten = false
    /// The file as this run last read, wrote or removed it (nil: no file).
    private var seen: Stamp?
    /// Another program changed it, and it was not understood since: maybe only
    /// half written. What it was then, and when that was first seen.
    private var half: (stamp: Stamp?, since: TimeInterval)?
    private var rewritten = false
    /// It cannot be read since another program changed it.
    public var unreadSinceChange: Bool { unread && rewritten }
    /// SkyNet quits: there is no time to wait for the other half.
    public var quitting = false
    private let now: () -> TimeInterval

    /// Which file it is and when it changed; never what it holds.
    private struct Stamp: Equatable {
        let device: dev_t, inode: ino_t, size: Int64
        /// Written, and changed in any way: a tool can set the first one back.
        let seconds: Int, nanoseconds: Int, changedSeconds: Int, changedNanoseconds: Int

        init?(_ url: URL) {
            var info = stat()
            guard url.path.withCString({ stat($0, &info) }) == 0 else { return nil }
            device = info.st_dev
            inode = info.st_ino
            size = Int64(info.st_size)
            seconds = info.st_mtimespec.tv_sec
            nanoseconds = info.st_mtimespec.tv_nsec
            changedSeconds = info.st_ctimespec.tv_sec
            changedNanoseconds = info.st_ctimespec.tv_nsec
        }
    }

    /// Another program changed the file since this run read, wrote or removed
    /// it. One that it deleted does not count: the next save writes it again.
    public var changed: Bool {
        guard known, let there = Stamp(url) else { return false }
        return there != seen
    }
    /// Why what the file held is not shown, while that is so.
    public private(set) var trouble: String?
    /// `own`: the file itself could not be deleted. `delete`: something else could not.
    /// `old`: one that was missing at the clear may still come back.
    private enum Topic { case read, save, own, delete, setAside, cameBack, old }
    /// What the person should be told, until it is taken or no longer true.
    private var notices: [(topic: Topic, text: String, later: Lasting?)] = []

    /// A notice in words that are true at the next start too, while one of
    /// the `paths` is there (or it names none).
    public struct Lasting: Codable, Equatable {
        public let text: String
        let paths: [String]
        public var holds: Bool { paths.isEmpty || paths.contains { UserFile.isThere(URL(fileURLWithPath: $0)) } }
    }
    /// What was logged since the last save that worked: each cause once.
    private(set) var logged: [String] = []
    /// Other files with the same text, such as one half written: `remove` deletes them too.
    private let leftovers: [URL]

    /// `now`: seconds on a clock that never goes back.
    public init(_ url: URL, leftovers: [URL] = [], now: @escaping () -> TimeInterval = UserFile.uptime) {
        self.url = url
        self.leftovers = leftovers
        self.now = now
    }

    public static func uptime() -> TimeInterval { ProcessInfo.processInfo.systemUptime }

    /// At start and before each save: what the file holds, the first time it
    /// can be read. Nil when that is known already or there is no file (any
    /// more: one `decode` cannot understand is renamed here). An error means
    /// the file is there, or may be back in a moment, and must not be written.
    public func read<T>(_ decode: (Data) throws -> T) throws -> T? {
        if changed {
            NSLog("SkyNet: another program changed %@", shownPath)
            (known, rewritten) = (false, true)
        }
        guard !known else { return nil }
        let data: Data
        let there = Stamp(url)  // before the read: a change during it is found next time
        do {
            data = try Data(contentsOf: url)
            missingSince = nil
        } catch {
            guard Self.isThere(url) else {
                if unread {
                    let since = missingSince ?? now()
                    missingSince = since
                    if now() - since < Self.goneAfter { throw UserFileError.unreadable }
                    NSLog("SkyNet: %@ is gone", shownPath)
                    (unread, trouble, logged) = (false, nil, [])  // said again if it comes back unreadable
                    (missed, lost) = (true, true)
                    over(.read)
                }
                return nil
            }
            if forgotten {  // back, and cleared before: not wanted, readable or not
                discard(.unreadable)
                return nil
            }
            try cannotRead(error.localizedDescription)
        }
        let value: T
        do {
            value = try decode(data)
        } catch {
            // Another program may still be writing it: only one that stays
            // the same for a while is damaged.
            if rewritten, !quitting {
                let since = half.flatMap { $0.stamp == there ? $0.since : nil } ?? now()
                half = (there, since)
                if now() - since < Self.goneAfter { try cannotRead("another program changed it, and it is not complete") }
            }
            if forgotten {
                discard(.unreadable)
                return nil
            }
            // Never the error's own text: it can quote the file.
            try setAside(error as? UserFileError == .newer ? "a newer SkyNet wrote it" : "it is not what SkyNet writes")
            return nil
        }
        if unread { NSLog("SkyNet: %@ can be read again", shownPath) }
        (known, seen) = (true, there)
        if !rewritten { lost = false }  // it is back; else this is our own file, changed
        (unread, trouble) = (false, nil)
        (rewritten, half) = (false, nil)
        over(.read)
        if forgotten {  // back: the caller drops what was cleared
            forgotten = false
            over(.own)
        }
        return value
    }

    /// The file is there: it is left alone and tried again.
    private func cannotRead(_ why: String) throws -> Never {
        unread = true
        missingSince = nil
        trouble = tell(.read, "cannot read \(shownPath): \(why)",
                       notice: "SkyNet cannot read \(shownPath) right now, so what it holds is not shown. The file is left as "
                           + "it is. SkyNet keeps trying while it runs.")
        throw UserFileError.unreadable
    }

    /// What is said before History or Memory is cleared, and in the README.
    public static let clearedCopies = "A copy of the file that is put back while SkyNet is running is deleted as well, if it holds "
        + "only what you cleared. To restore a backup, put it back while SkyNet is closed."

    /// What was found in a file that came back after it was cleared.
    public enum CameBack {
        case onlyCleared
        /// It could not be read when it was cleared, so only the dates tell.
        case nothingNewer
        case unreadable
    }

    /// Deletes the file, which came back after it was cleared, and says so.
    /// The copies stay: they may be from after that.
    public func discard(_ held: CameBack) {
        try? FileManager.default.removeItem(at: url)
        (known, seen) = (true, Stamp(url))  // one that cannot be deleted is replaced by the next save
        (unread, trouble, missingSince, forgotten) = (false, nil, nil, false)
        (rewritten, half) = (false, nil)
        over(.read, .save, .own, .cameBack, .old)
        logged = []
        guard Self.isThere(url) else {
            let what = switch held {
            case .onlyCleared: "It held only what you cleared"
            case .nothingNewer: "It held nothing newer than the clear"
            case .unreadable: "SkyNet could not read it"
            }
            let text = "\(shownPath) came back after you cleared it. \(what), so SkyNet deleted it. To restore a backup, put it "
                + "back while SkyNet is closed."
            _ = tell(.cameBack, "\(shownPath) came back after it was cleared, and was deleted", notice: text, later: Lasting(text: text, paths: []))
            return
        }
        _ = tell(.own, "cannot delete \(shownPath)",
                 notice: "SkyNet could not delete \(shownPath). It is still on disk: delete it by hand.", later: notDeleted)
    }

    /// Runs `replace`, which writes the file, after `read`: refused while the
    /// file holds something that was not read. While it is not `known`,
    /// `replace` must use `put`.
    public func write(_ replace: () throws -> Void) throws {
        do {
            guard known ? !changed : !unread && !Self.isThere(url) else { throw UserFileError.notRead }
            do {
                try replace()
            } catch where !known && Self.isThere(url) {
                throw UserFileError.notRead  // it appeared just now: the next save reads it
            }
        } catch {
            if !unread {  // else `read` said it
                let why = error as? UserFileError == .notRead ? "it holds something SkyNet has not read" : error.localizedDescription
                _ = tell(.save, "cannot save \(shownPath): \(why)",
                         notice: "SkyNet cannot save \(shownPath) (\(why)). What is new is kept only until you quit. SkyNet keeps trying "
                             + "while it runs.")
            }
            throw error
        }
        (known, seen) = (true, Stamp(url))
        missingSince = nil
        (rewritten, half) = (false, nil)
        let wasMissing = forgotten
        forgotten = false  // from now on what is in its place may be new: it is read, not deleted
        logged = []
        over(.read, .save, .own)
        if wasMissing { tellOld() }
        for u in leftovers { try? FileManager.default.removeItem(at: u) }  // from a run that ended while it wrote
    }

    /// The file was missing at the clear, and there is a new one now.
    private func tellOld() {
        over(.old)
        _ = tell(.old, "the old \(shownPath) was missing when it was cleared",
                 notice: "The old \(shownPath) was missing when you cleared it. If it comes back after you quit, delete it by hand.",
                 later: wasMissingAtClear)
    }

    /// By the next start such a file holds what is new too: not one to delete by hand.
    private var notDeleted: Lasting {
        Lasting(text: "SkyNet could not delete \(shownPath) when you cleared it. If you see old entries, clear it again.", paths: [url.path])
    }
    private var wasMissingAtClear: Lasting {
        Lasting(text: "\(shownPath) was missing when you cleared it. If you see old entries, clear it again.", paths: [url.path])
    }

    /// Moves the finished `half` to the file's place. A file that was not read
    /// is never replaced, also when it appeared after `read` found none.
    public func put(_ half: URL) throws {
        if !known {
            try Self.moveNew(half, to: url)
        } else if FileManager.default.fileExists(atPath: url.path) {
            _ = try FileManager.default.replaceItemAt(url, withItemAt: half)
        } else {
            try FileManager.default.moveItem(at: half, to: url)
        }
    }

    /// Renames in one step that fails when `to` is there. `moveItem` looks
    /// first and then renames, which replaces a file that appears in between;
    /// it is used only on a volume that cannot do the one step.
    static func moveNew(_ from: URL, to: URL) throws {
        let failed = from.path.withCString { f -> Int32 in
            to.path.withCString { t -> Int32 in renamex_np(f, t, UInt32(RENAME_EXCL)) == 0 ? 0 : errno }
        }
        switch failed {
        case 0: return
        case EEXIST: throw UserFileError.notRead
        case ENOTSUP, EINVAL: try FileManager.default.moveItem(at: from, to: to)
        default: throw NSError(domain: NSPOSIXErrorDomain, code: Int(failed))
        }
    }

    /// The person asked to forget it: the file goes, and its renamed copies.
    /// One that is away for a moment is `forgotten`, and the notice says so.
    public func remove() throws {
        let away = (unread || missingSince != nil) && !Self.isThere(url)
        let wasLost = lost && !away
        (wasCleared, missed, lost) = (true, false, false)
        if away { forgotten = true }
        known = true  // what it held is not wanted back, even when it cannot be removed now
        (unread, trouble, missingSince) = (false, nil, nil)
        over(.read, .save, .own, .delete, .cameBack, .old)
        let folder = url.deletingLastPathComponent()
        var all = [url] + leftovers
        var left: [URL] = []
        do {
            all += try copies().map(\.url)
        } catch {
            if Self.isThere(folder) { left.append(folder) }  // there may be copies in it
        }
        for u in all {
            try? FileManager.default.removeItem(at: u)
            if Self.isThere(u) { left.append(u) }
        }
        seen = Stamp(url)  // one that could not be deleted is not wanted either
        (rewritten, half) = (false, nil)
        if away {
            logged = []
            _ = tell(.own, "\(shownPath) is missing, so it was not deleted",
                     notice: "SkyNet cannot find \(shownPath) right now, so there was nothing to delete. SkyNet removes it if it "
                         + "comes back before you quit. If it comes back later, delete it by hand.", later: wasMissingAtClear)
        } else if wasLost {
            logged = []
            tellOld()
        }
        guard !left.isEmpty else {
            over(.setAside)  // the copies it names are gone too
            return
        }
        logged = []  // said each time the person asks
        // Two notices: a later save replaces the file, but not what else is left.
        for (topic, urls) in [(Topic.own, left.filter { $0 == url }), (Topic.delete, left.filter { $0 != url })] where !urls.isEmpty {
            let names = urls.map(Self.shown).joined(separator: ", ")
            let text = "SkyNet could not delete \(names). It is still on disk: delete it by hand."
            _ = tell(topic, "cannot delete \(names)", notice: text,
                     later: topic == .own ? notDeleted : Lasting(text: text, paths: urls.map(\.path)))
        }
        throw UserFileError.notRemoved
    }

    /// Deletes a `forgotten` file that came back. Only while this run has
    /// nothing in the file itself; else a save replaces what came back.
    public func removeForgotten() throws {
        if forgotten, isOnDisk { try remove() }
    }

    private var isOnDisk: Bool { ([url] + leftovers).contains(where: Self.isThere) || (try? copies())?.isEmpty == false }

    /// There is something for `remove` to delete, or may be again in a moment.
    public var leftOnDisk: Bool { unread || isOnDisk }

    /// What the person should be told about the file now. That it cannot be
    /// read or saved goes away once that works; the rest stays until taken.
    public var notice: String? { notices.isEmpty ? nil : notices.map { $0.text }.joined(separator: "\n") }

    /// What to say of it at the next start, when SkyNet quits now.
    public var lasting: [Lasting] {
        var all = notices.compactMap { $0.later }
        if unread, wasCleared {
            all.append(Lasting(text: "SkyNet could not read \(shownPath) before it quit. It may hold what you cleared: if you see old "
                + "entries, clear it again.", paths: [url.path]))
        }
        return all
    }

    /// `notice`, which is then not given again.
    public func takeNotice() -> String? {
        defer { notices = [] }
        return notice
    }

    private func over(_ topics: Topic...) { notices.removeAll { topics.contains($0.topic) } }

    /// Throws `newer` when JSON `data` names a version above `version`.
    public static func refuseNewer(_ data: Data, than version: Int) throws {
        struct Header: Decodable { let version: Int? }
        if let v = (try? JSONDecoder().decode(Header.self, from: data))?.version, v > version { throw UserFileError.newer }
    }

    /// False only when nothing has this name (or its folder is missing). A
    /// link to a file that is away, on a disk that is not connected for
    /// example, is there.
    static func isThere(_ url: URL) -> Bool {
        var info = stat()
        return url.path.withCString { lstat($0, &info) == 0 || errno != ENOENT }
    }

    /// For a file that was unread: is another `read` worth it? Slow when the
    /// disk is, so never on the main thread. A missing file is: its time runs.
    public static func canBeRead(_ url: URL) -> Bool {
        guard isThere(url) else { return true }
        guard let size = Stamp(url)?.size, size <= retryLimit else { return false }
        return (try? Data(contentsOf: url)) != nil
    }

    /// Without the account name: `~/.skynet/memory.json`.
    private static func shown(_ url: URL) -> String { (url.path as NSString).abbreviatingWithTildeInPath }
    private var shownPath: String { Self.shown(url) }

    /// Logs `why` and keeps `text` for the person, once per cause. Returns `text`.
    private func tell(_ topic: Topic, _ why: String, notice text: String, later: Lasting? = nil) -> String {
        if !logged.contains(why) {
            logged.append(why)
            notices.append((topic, text, later))
            NSLog("SkyNet: %@", why)
        }
        return text
    }

    private var copyPrefix: String { url.lastPathComponent + ".unreadable-" }

    /// The renamed copies, oldest first.
    private func copies() throws -> [(stamp: UInt64, url: URL)] {
        let folder = url.deletingLastPathComponent()
        return try FileManager.default.contentsOfDirectory(atPath: folder.path)
            .compactMap { name -> (stamp: UInt64, url: URL)? in
                guard name.hasPrefix(copyPrefix), let stamp = UInt64(name.dropFirst(copyPrefix.count)), stamp < .max else { return nil }
                return (stamp, folder.appendingPathComponent(name))
            }
            .sorted { $0.stamp < $1.stamp }
    }

    /// `history.json` becomes `history.json.unreadable-<ms since 1970>`.
    private func setAside(_ why: String) throws {
        let older = (try? copies()) ?? []
        // After every copy there is, so the order holds.
        let stamp = max(UInt64(Date().timeIntervalSince1970 * 1000), older.last.map { $0.stamp + 1 } ?? 0)
        let copy = url.deletingLastPathComponent().appendingPathComponent(copyPrefix + String(stamp))
        do {
            try Self.moveNew(url, to: copy)
        } catch {
            unread = true
            trouble = tell(.read, "cannot understand \(shownPath) (\(why)), nor rename it: \(error.localizedDescription)",
                           notice: "SkyNet cannot understand \(shownPath) and could not rename it. The file is left as it is, and "
                               + "nothing new is saved in it until that works.")
            throw UserFileError.notSetAside
        }
        (unread, missed) = (false, true)
        (rewritten, half) = (false, nil)
        over(.read)
        let text = "SkyNet could not understand \(shownPath), so it starts a new one. The old file was kept as "
            + "\(copy.lastPathComponent)." + (wasCleared ? " It may hold what you cleared: clear again to delete it." : "")
        trouble = tell(.setAside, "\(shownPath) renamed to \(copy.lastPathComponent): \(why)", notice: text,
                       later: Lasting(text: text, paths: [copy.path]))
        for old in older.dropFirst().dropLast(Self.keepAside - 2) { try? FileManager.default.removeItem(at: old.url) }
    }
}
