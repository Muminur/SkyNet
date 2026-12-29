import Foundation

/// A small local memory of the user's recent tasks and stated preferences.
///
/// Stored only in `~/.skynet/memory.json` (folder 0700, file 0600). It
/// leaves the Mac only inside the planner prompt sent to the model the user
/// chose (`memory.set`, PROTOCOL.md). Viewable and clearable in Settings.
public final class MemoryStore {
    public struct Entry: Codable, Equatable, Sendable, Identifiable {
        public var text: String
        public var at: Date
        public var id: String { "\(at.timeIntervalSince1970)|\(text)" }
        public init(text: String, at: Date) {
            self.text = text
            self.at = at
        }

        /// The file keeps whole seconds.
        func hasDate(of e: Entry) -> Bool {
            at.timeIntervalSince1970.rounded(.down) == e.at.timeIntervalSince1970.rounded(.down)
        }
    }

    public struct Contents: Codable, Equatable, Sendable {
        public var version = 1
        public var tasks: [Entry] = []
        public var preferences: [Entry] = []
        public init() {}
        public var isEmpty: Bool { tasks.isEmpty && preferences.isEmpty }
    }

    public static let maxTasks = 12
    public static let maxPreferences = 12
    public static let maxEntryChars = 200
    public static let maxContextChars = 1_500

    public let directory: URL
    public var url: URL { file.url }
    /// `memory.json`: never written over while it holds something unread.
    private let file: UserFile
    public private(set) var contents = Contents()
    /// Something recorded is not in the file yet.
    public private(set) var unsaved = false
    /// What the person cleared in this run, and when last: none of it is merged back.
    private var cleared: [Entry] = []
    private var clearedAt = Date.distantPast
    /// When the person last cleared a file that could not be read. What it
    /// held is not known, so everything up to then counts as cleared.
    private var clearedUnread: Date?

    public static var defaultDirectory: URL {
        (TestRun.folder ?? FileManager.default.homeDirectoryForCurrentUser).appendingPathComponent(".skynet")
    }
    /// The next file, while it is written.
    private static func half(in directory: URL) -> URL { directory.appendingPathComponent(".memory.json.tmp") }

    public init(directory: URL = MemoryStore.defaultDirectory, now: @escaping () -> TimeInterval = UserFile.uptime) {
        self.directory = directory
        file = UserFile(directory.appendingPathComponent("memory.json"), leftovers: [Self.half(in: directory)], now: now)
        try? readFile(late: false)
    }

    /// What is remembered, with what the file holds when it could not be read
    /// before and can be now. What is not in the file yet is saved, or tried again.
    public func load() -> Contents {
        if file.forgotten, contents.isEmpty {
            try? readFile(late: true)  // another program may have added something since
            if contents.isEmpty {
                guard !file.unread else { return contents }  // maybe half written
                try? file.removeForgotten()  // the notice names what could not be deleted
                return contents
            }
        }
        if !unsaved, !file.forgotten { try? readFile(late: true) }
        // Set aside just now, or deleted by another program: written anew.
        if !contents.isEmpty, !file.known, !file.unread { unsaved = true }
        if unsaved || file.forgotten { try? save() }  // forgotten: what came back may be in the file's place
        return contents
    }

    /// Quitting has something to do: save, merge what another program wrote,
    /// or remove a cleared file that came back.
    public var needsLoadAtQuit: Bool { unsaved || file.forgotten || file.changed || file.unread && !contents.isEmpty
        || file.unreadSinceChange }

    /// `load` for the last time, before SkyNet quits.
    public func loadAtQuit() {
        file.quitting = true
        _ = load()
    }

    /// Unless it is known: what the file holds joins what this run remembered,
    /// but for what was cleared. `late`: not at start, so the entries pass
    /// `clean` again like everything this run added.
    private func readFile(late: Bool) throws {
        guard let held = try readHeld() else { return }
        var wanted = held
        // What is remembered now is no cleared entry: the file may be our own, only touched.
        func gone(_ e: Entry, _ ours: [Entry]) -> Bool { isCleared(e) && !ours.contains { $0.text == e.text && $0.hasDate(of: e) } }
        wanted.tasks.removeAll { gone($0, contents.tasks) }
        wanted.preferences.removeAll { gone($0, contents.preferences) }
        let discarded = wanted.isEmpty && !held.isEmpty
        if discarded { file.discard(clearedUnread == nil ? .onlyCleared : .nothingNewer) }
        contents.tasks = Self.merged(contents.tasks, with: wanted.tasks, late: late, cap: Self.maxTasks)
        contents.preferences = Self.merged(contents.preferences, with: wanted.preferences, late: late, cap: Self.maxPreferences)
        // There is no file any more, whatever it held.
        if discarded { unsaved = !contents.isEmpty }
        // The file lacks something, or holds what it should not.
        if late, !contents.isEmpty, contents.tasks.map(\.text) != held.tasks.map(\.text)
            || contents.preferences.map(\.text) != held.preferences.map(\.text) { unsaved = true }
    }

    /// What the file holds, unless that is known.
    private func readHeld() throws -> Contents? {
        try file.read { data -> Contents in
            try UserFile.refuseNewer(data, than: Contents().version)
            return try JSONDecoder.memory.decode(Contents.self, from: data)
        }
    }

    /// The person cleared it. The same text with a date after the clear is new.
    private func isCleared(_ e: Entry) -> Bool {
        if let clearedUnread, e.at <= clearedUnread { return true }
        let text = Self.clean(e.text) ?? e.text
        return cleared.contains { c in
            (c.text.caseInsensitiveCompare(text) == .orderedSame || c.text.caseInsensitiveCompare(e.text) == .orderedSame)
                && (e.at <= clearedAt || c.hasDate(of: e))
        }
    }

    /// The newest of both, without repeats; at the same time, `ours` first.
    private static func merged(_ ours: [Entry], with held: [Entry], late: Bool, cap: Int) -> [Entry] {
        var both = ours
        for var e in held {
            if late {
                guard let t = clean(e.text) else { continue }
                e.text = t
            }
            both.append(e)
        }
        var all: [Entry] = []
        for (_, e) in both.enumerated().sorted(by: { ($1.element.at, $0.offset) < ($0.element.at, $1.offset) })
        where !all.contains(where: { $0.text.caseInsensitiveCompare(e.text) == .orderedSame }) { all.append(e) }
        return Array(all.prefix(cap))
    }

    /// What the person should be told about the file, once.
    public func takeNotice() -> String? { file.takeNotice() }
    public var notice: String? { file.notice }
    public var lasting: [UserFile.Lasting] { file.lasting }

    /// Why what the file held is not in `contents`, while that is so.
    public var trouble: String? { file.trouble }

    /// The file is there, and what it holds could not be read so far.
    public var unread: Bool { file.unread }
    /// Cleared while the file was away: it goes when it comes back.
    public var forgotten: Bool { file.forgotten }
    /// Another program changed the file since.
    public var changed: Bool { file.changed }

    /// The file, or a copy of it set aside, is there to be cleared.
    public var leftOnDisk: Bool { file.leftOnDisk }

    /// Record a task the user asked for, plus the preference it states, if any.
    public func record(task: String, at now: Date = Date()) {
        guard let t = Self.clean(task) else { return }
        contents.tasks.removeAll { $0.text.caseInsensitiveCompare(t) == .orderedSame }
        contents.tasks.insert(Entry(text: t, at: now), at: 0)
        contents.tasks = Array(contents.tasks.prefix(Self.maxTasks))
        if let p = Self.statedPreference(in: task).flatMap(Self.clean) {
            contents.preferences.removeAll { $0.text.caseInsensitiveCompare(p) == .orderedSame }
            contents.preferences.insert(Entry(text: p, at: now), at: 0)
            contents.preferences = Array(contents.preferences.prefix(Self.maxPreferences))
        }
        unsaved = true
        try? save()  // when it fails the notice says so; `contents` has it for this run
    }

    /// Forget everything: the file goes, and any copy of it set aside.
    public func clear() throws {
        // Another program may have added something: that goes too.
        if let held = try? readHeld() { cleared += held.tasks + held.preferences }
        clearedAt = Date()
        if file.unsure { clearedUnread = clearedAt }
        cleared += contents.tasks + contents.preferences
        contents = Contents()
        unsaved = false
        try file.remove()
    }

    /// Write with 0600 in a 0700 folder; refuses a folder another user owns or
    /// can write, and a file that is there and could not be read.
    public func save() throws {
        try readFile(late: true)
        let fm = FileManager.default
        try file.write {
            if !fm.fileExists(atPath: directory.path) {
                try fm.createDirectory(at: directory, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
            }
            let attrs = try fm.attributesOfItem(atPath: directory.path)
            let owner = (attrs[.ownerAccountID] as? NSNumber)?.uint32Value
            let mode = (attrs[.posixPermissions] as? NSNumber)?.intValue ?? 0
            guard owner == getuid(), mode & 0o022 == 0 else { throw MemoryError.folderNotPrivate }
            let data = try JSONEncoder.memory.encode(contents)
            let tmp = Self.half(in: directory)
            try? fm.removeItem(at: tmp)
            defer { try? fm.removeItem(at: tmp) }  // nothing there once it took the file's place
            guard fm.createFile(atPath: tmp.path, contents: data, attributes: [.posixPermissions: 0o600]) else {
                throw MemoryError.writeFailed
            }
            try file.put(tmp)
            try fm.setAttributes([.posixPermissions: 0o600], ofItemAtPath: url.path)
        }
        unsaved = false
    }

    /// The short context the planner gets ("" when empty).
    public func context() -> String { Self.context(contents) }

    public static func context(_ c: Contents) -> String {
        guard !c.isEmpty else { return "" }
        var lines: [String] = []
        if !c.preferences.isEmpty { lines.append("Stated preferences: " + c.preferences.map(\.text).joined(separator: " | ")) }
        if !c.tasks.isEmpty { lines.append("Recent tasks (newest first): " + c.tasks.map(\.text).joined(separator: " | ")) }
        return lines.joined(separator: "\n").prefixScalars(maxContextChars)  // well under WireLimits.memoryChars
    }

    /// "Remember that I use Arc", "I prefer dark mode", "always reply in French".
    public static func statedPreference(in text: String) -> String? {
        let t = text.trimmingCharacters(in: .whitespacesAndNewlines)
        let lower = t.lowercased()
        for p in ["remember that ", "remember: ", "remember "] where lower.hasPrefix(p) {
            return String(t.dropFirst(p.count))
        }
        for p in ["i prefer ", "i always ", "i never ", "i like ", "i use ", "call me ", "always ", "never ", "my name is "]
        where lower.hasPrefix(p) {
            return t
        }
        return nil
    }

    /// One line, capped, with anything that looks like a key or password dropped.
    static func clean(_ text: String) -> String? {
        let words = text.split(whereSeparator: \.isWhitespace).map(String.init).filter { !looksSecret($0) }
        let lower = text.lowercased()
        if ["password", "passcode", "api key", "secret", "token"].contains(where: lower.contains) { return nil }
        let t = words.joined(separator: " ")
        guard !t.isEmpty else { return nil }
        return String(t.prefix(maxEntryChars))
    }

    static func looksSecret(_ w: String) -> Bool {
        let core = w.trimmingCharacters(in: .punctuationCharacters)
        guard core.count >= 20 else { return false }
        let allowed = CharacterSet.alphanumerics.union(CharacterSet(charactersIn: "-_./+="))
        guard core.unicodeScalars.allSatisfy(allowed.contains) else { return false }
        return core.contains(where: \.isNumber) && core.contains(where: \.isLetter)
    }
}

public enum MemoryError: LocalizedError, Equatable {
    case folderNotPrivate, writeFailed

    public var errorDescription: String? {
        switch self {
        case .folderNotPrivate: return "its folder belongs to another user or can be changed by one: make it private with chmod 700"
        case .writeFailed: return "the new file could not be written"
        }
    }
}

/// Which task updates go into memory: only tasks the user started (typed,
/// spoken or re-activated), when they become active, with memory on and
/// outside the first-run dry run. A task the model added (`task add
/// "Always ..."`) never becomes a stored task or preference.
public enum MemoryPolicy {
    public static func remembers(_ t: TaskUpdated, memoryOn: Bool, firstRun: Bool) -> Bool {
        memoryOn && !firstRun && t.startedByUser && t.state == "active"
    }
}

extension JSONEncoder {
    static var memory: JSONEncoder {
        let e = JSONEncoder()
        e.dateEncodingStrategy = .iso8601
        e.outputFormatting = [.prettyPrinted, .sortedKeys]
        return e
    }
}

extension JSONDecoder {
    static var memory: JSONDecoder {
        let d = JSONDecoder()
        d.dateDecodingStrategy = .iso8601
        return d
    }
}
