import Foundation

public enum UserFileError: Error, Equatable {
    /// The file is there and cannot be read now.
    case unreadable
    /// It cannot be understood, nor renamed.
    case notSetAside
    /// A write was asked for while the file holds something nobody read.
    case notRead
    /// A newer SkyNet wrote it.
    case newer
}

/// A file the app loads, changes and writes back whole (History, Memory).
///
/// Only a file that is not there counts as empty. One that is there and
/// cannot be read (no permission, a sync tool, a disk error) may be a good
/// one: it is never written over, and each save tries to read it again first.
/// One that reads but cannot be understood (cut short, damaged, from a newer
/// SkyNet) is renamed, and only then is a new one started.
public final class UserFile {
    /// Renamed copies kept per file; the oldest go first.
    public static let keepAside = 5

    public let url: URL
    /// What the file holds is known: it was read, or written by this run.
    /// Until then nothing is written over it.
    private var known = false
    private var notice: String?
    /// The last trouble logged, so a run of saves logs it once.
    private(set) var logged = ""

    public init(_ url: URL) { self.url = url }

    /// At start and before each save: what the file holds, the first time it
    /// can be read. Nil when that is known already or there is no file (any
    /// more: one `decode` cannot understand is renamed here). An error means
    /// the file is there and must not be written over.
    public func read<T>(_ decode: (Data) throws -> T) throws -> T? {
        guard !known else { return nil }
        let data: Data
        do {
            data = try Data(contentsOf: url)
        } catch {
            guard Self.isThere(url) else { return nil }
            tell("cannot read \(url.path): \(error.localizedDescription)",
                 notice: "SkyNet cannot read \(shownPath) right now, so what it holds is not shown. The file is left as it is. "
                    + "SkyNet tries again whenever there is something new to save in it.")
            throw UserFileError.unreadable
        }
        let value: T
        do {
            value = try decode(data)
        } catch {
            // Never the error's own text: it can quote the file.
            try setAside(error as? UserFileError == .newer ? "a newer SkyNet wrote it" : "it is not what SkyNet writes")
            return nil
        }
        known = true
        if !logged.isEmpty { NSLog("SkyNet: %@ can be read again", url.path) }
        return value
    }

    /// Runs `replace`, which writes the file, after `read`: refused while the
    /// file holds something that was not read.
    public func write(_ replace: () throws -> Void) throws {
        guard known || !Self.isThere(url) else { throw UserFileError.notRead }
        try replace()
        known = true
    }

    /// The person asked to forget it: the file goes, and its renamed copies.
    public func remove() throws {
        known = true  // what it held is not wanted back, even when it cannot be removed now
        var failed: Error?
        var all = [url]
        do {
            all += try copies().map(\.url)
        } catch {
            if Self.isThere(url.deletingLastPathComponent()) { failed = error }
        }
        for u in all {
            do {
                try FileManager.default.removeItem(at: u)
            } catch {
                if failed == nil, Self.isThere(u) { failed = error }
            }
        }
        if let failed { throw failed }
    }

    /// There is something for `remove` to delete.
    public var leftOnDisk: Bool { Self.isThere(url) || (try? copies())?.isEmpty == false }

    /// What the person should be told about the file, once.
    public func takeNotice() -> String? {
        defer { notice = nil }
        return notice
    }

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

    private var shownPath: String { (url.path as NSString).abbreviatingWithTildeInPath }

    private func tell(_ why: String, notice text: String) {
        guard logged != why else { return }
        logged = why
        notice = text
        NSLog("SkyNet: %@", why)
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
        // After every copy there is, so the order holds. (moveItem never
        // replaces a file.)
        let stamp = max(UInt64(Date().timeIntervalSince1970 * 1000), older.last.map { $0.stamp + 1 } ?? 0)
        let copy = url.deletingLastPathComponent().appendingPathComponent(copyPrefix + String(stamp))
        do {
            try FileManager.default.moveItem(at: url, to: copy)
        } catch {
            tell("cannot understand \(url.path) (\(why)), nor rename it: \(error.localizedDescription)",
                 notice: "SkyNet cannot understand \(shownPath) and could not rename it. The file is left as it is, and nothing new "
                    + "is saved in it until that works.")
            throw UserFileError.notSetAside
        }
        tell("\(url.path) renamed to \(copy.lastPathComponent): \(why)",
             notice: "SkyNet could not understand \(shownPath), so it starts a new one. The old file was kept as \(copy.lastPathComponent).")
        for old in older.dropLast(Self.keepAside - 1) { try? FileManager.default.removeItem(at: old.url) }
    }
}
