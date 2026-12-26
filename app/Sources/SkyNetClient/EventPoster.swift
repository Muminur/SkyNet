import ApplicationServices
import CoreGraphics
import Foundation
import SkyNetCore

/// Where OS events go.
public enum PostTarget: Hashable, Sendable {
    /// The HID event stream (drive mode): moves the real pointer.
    case system
    /// One process (background mode): the real pointer does not move.
    case process(pid_t)
}

public protocol EventPoster: AnyObject {
    func post(_ e: OSEvent, to target: PostTarget) throws
}

public enum PostError: Error, CustomStringConvertible, Equatable {
    case createFailed(String)
    case noPostAccess
    public var description: String {
        switch self {
        case .createFailed(let k): return "could not create \(k) event"
        case .noPostAccess: return "no permission to post events (Accessibility)"
        }
    }
}

/// Records events instead of posting them (dry-run and tests).
public final class RecordingPoster: EventPoster {
    public private(set) var log: [(OSEvent, PostTarget)] = []
    public init() {}
    public func post(_ e: OSEvent, to target: PostTarget) throws { log.append((e, target)) }
    public func clear() { log.removeAll() }
}

/// Builds CGEvents tagged with `SkyNet.eventTag` and posts them.
public final class CGEventPoster: EventPoster {
    let source: CGEventSource?
    /// macOS drops posted events without a word when SkyNet may not post
    /// them, so that right is asked for before every event (the user can take
    /// it away while a command runs). It is the right to post events, not the
    /// one to use accessibility actions: a process can have only that one.
    /// Accessibility includes it, and is asked too because its answer follows
    /// a new grant while SkyNet runs. Replaceable in tests.
    let hasAccess: () -> Bool
    /// The current layout's key for a key name. Replaceable in tests.
    var resolveStroke: (String) -> KeyStroke? = { KeyboardLayout.shared.resolveStroke($0) }
    /// Hands a finished event to macOS. Replaceable in tests.
    var deliver: (CGEvent, PostTarget) -> Void = { ev, target in
        switch target {
        case .system: ev.post(tap: .cghidEventTap)
        case .process(let pid): ev.postToPid(pid)
        }
    }
    /// Last position we sent to each target, used for button events without coordinates.
    var lastPoint: [PostTarget: CGPoint] = [:]

    public init(hasAccess: @escaping () -> Bool = { CGPreflightPostEventAccess() || AXIsProcessTrusted() }) {
        self.hasAccess = hasAccess
        source = CGEventSource(stateID: .privateState)
        source?.userData = SkyNet.eventTag
        // Let our events through right after real user input.
        source?.localEventsSuppressionInterval = 0
    }

    /// kCGMouseEventWindowUnderMousePointer(ThatCanHandleThisEvent).
    static let windowUnderPointer = CGEventField(rawValue: 91)!
    static let windowThatCanHandle = CGEventField(rawValue: 92)!

    /// The target app's on-screen window under `p`, else its frontmost normal window.
    public static func windowID(pid: pid_t, at p: CGPoint) -> CGWindowID? {
        guard let info = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], kCGNullWindowID) as? [[String: Any]] else {
            return nil
        }
        var fallback: CGWindowID?
        for w in info {
            guard (w[kCGWindowOwnerPID as String] as? pid_t) == pid, (w[kCGWindowLayer as String] as? Int) == 0,
                let id = w[kCGWindowNumber as String] as? CGWindowID,
                let b = w[kCGWindowBounds as String] as? [String: CGFloat]
            else { continue }
            let r = CGRect(x: b["X"] ?? 0, y: b["Y"] ?? 0, width: b["Width"] ?? 0, height: b["Height"] ?? 0)
            if r.contains(p) { return id }
            if fallback == nil { fallback = id }
        }
        return fallback
    }

    func tag(_ ev: CGEvent, flags: UInt64) {
        ev.setIntegerValueField(.eventSourceUserData, value: SkyNet.eventTag)
        ev.flags = CGEventFlags(rawValue: flags)
    }

    func mouseTypes(_ b: MouseButton) -> (down: CGEventType, up: CGEventType, drag: CGEventType, cg: CGMouseButton) {
        switch b {
        case .left: return (.leftMouseDown, .leftMouseUp, .leftMouseDragged, .left)
        case .right: return (.rightMouseDown, .rightMouseUp, .rightMouseDragged, .right)
        case .middle: return (.otherMouseDown, .otherMouseUp, .otherMouseDragged, .center)
        }
    }

    func currentPoint(_ target: PostTarget) -> CGPoint {
        if let p = lastPoint[target] { return p }
        return CGEvent(source: nil)?.location ?? .zero
    }

    private var downStrokes: [String: KeyStroke] = [:]

    /// Cmd or Control is held: typed characters are shortcuts, not text.
    static func isChord(_ flags: UInt64) -> Bool { flags & Keys.flags(for: ["cmd", "control"]) != 0 }

    /// The keys that type `text` as shortcuts. A plain unicode event has key
    /// code 0 ("a" on a US keyboard), so an app that goes by the key code
    /// would run Cmd+A for "d".
    ///
    /// The brain's safety gate checked each character as its lowercased key
    /// together with the held keys (`typed_key` in safety/gate.py), so exactly
    /// that goes down: "D" is Cmd+D, never Cmd+Shift+D. nil, and nothing may
    /// be posted, when a character has no such key: one the gate does not know
    /// as a key, or one that needs Shift or Option on this layout.
    static func chordStrokes(_ text: String, resolve: (String) -> KeyStroke?) -> [KeyStroke]? {
        var out: [KeyStroke] = []
        for ch in text.unicodeScalars {  // code points, as the gate reads them
            let name: String
            switch ch {
            case "\n", "\r": name = "return"
            case "\t": name = "tab"
            case " ": name = "space"
            default:
                name = String(ch).lowercased()
                // Itself a key, not another name for one (the command sign).
                guard Keys.normalize(name) == name else { return nil }
            }
            guard let stroke = resolve(name), stroke.flags == 0 else { return nil }
            out.append(stroke)
        }
        return out
    }

    public func post(_ e: OSEvent, to target: PostTarget) throws {
        // Letting go is always tried, and only then reported as refused.
        let isRelease = e.kind == .keyUp || e.kind == .mouseUp
        if e.kind != .sleep, !isRelease, !hasAccess() { throw PostError.noPostAccess }
        let point = (e.x != nil && e.y != nil) ? CGPoint(x: e.x!, y: e.y!) : currentPoint(target)
        switch e.kind {
        case .sleep:
            if e.ms > 0 { usleep(useconds_t(e.ms) * 1000) }
        case .mouseMove, .mouseDown, .mouseUp, .mouseDrag:
            let t = mouseTypes(e.button)
            let type: CGEventType
            switch e.kind {
            case .mouseMove: type = .mouseMoved
            case .mouseDown: type = t.down
            case .mouseUp: type = t.up
            default: type = t.drag
            }
            guard let ev = CGEvent(mouseEventSource: source, mouseType: type, mouseCursorPosition: point, mouseButton: t.cg) else {
                throw PostError.createFailed(e.kind.rawValue)
            }
            if e.kind == .mouseDown || e.kind == .mouseUp {
                ev.setIntegerValueField(.mouseEventClickState, value: Int64(e.clickState))
            }
            if case .process(let pid) = target, let wid = Self.windowID(pid: pid, at: point) {
                // Events posted to a process skip the window server's hit test;
                // without a window number AppKit cannot route the click.
                ev.setIntegerValueField(Self.windowUnderPointer, value: Int64(wid))
                ev.setIntegerValueField(Self.windowThatCanHandle, value: Int64(wid))
            }
            tag(ev, flags: e.flags)
            deliver(ev, target)
            lastPoint[target] = point
        case .keyDown, .keyUp:
            // Character keys follow the user's layout (AZERTY code 0 is "q").
            guard let key = e.key, let stroke = downStrokes[key] ?? resolveStroke(key),
                let ev = CGEvent(keyboardEventSource: source, virtualKey: CGKeyCode(stroke.code), keyDown: e.kind == .keyDown)
            else { throw PostError.createFailed(e.kind.rawValue) }
            tag(ev, flags: e.flags | stroke.flags)
            deliver(ev, target)
            downStrokes[key] = e.kind == .keyDown ? stroke : nil
        case .unicode where Self.isChord(e.flags):
            guard let strokes = Self.chordStrokes(e.text ?? "", resolve: resolveStroke) else {
                throw PostError.createFailed("shortcut")
            }
            for stroke in strokes {
                for down in [true, false] {
                    guard let ev = CGEvent(keyboardEventSource: source, virtualKey: CGKeyCode(stroke.code), keyDown: down) else {
                        throw PostError.createFailed("shortcut")
                    }
                    tag(ev, flags: e.flags)
                    deliver(ev, target)
                }
            }
        case .unicode:
            let units = Array((e.text ?? "").utf16)
            for down in [true, false] {
                guard let ev = CGEvent(keyboardEventSource: source, virtualKey: 0, keyDown: down) else {
                    throw PostError.createFailed("unicode")
                }
                units.withUnsafeBufferPointer { ev.keyboardSetUnicodeString(stringLength: units.count, unicodeString: $0.baseAddress) }
                tag(ev, flags: e.flags)
                deliver(ev, target)
            }
        case .scroll:
            guard let ev = CGEvent(scrollWheelEvent2Source: source, units: .line, wheelCount: 2, wheel1: Int32(e.dy), wheel2: Int32(e.dx), wheel3: 0) else {
                throw PostError.createFailed("scroll")
            }
            ev.location = point
            tag(ev, flags: e.flags)
            deliver(ev, target)
        }
        if isRelease, !hasAccess() { throw PostError.noPostAccess }
    }
}
