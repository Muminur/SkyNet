import AppKit
import ApplicationServices

/// Ends a walk through an app's elements that takes too long: each read of an
/// app that hangs waits for its full timeout.
public struct AXDeadline {
    private let end: Double
    private let now: () -> Double

    /// `now`: seconds on a clock that only goes forward; tests give their own.
    public init(seconds: Double, now: @escaping () -> Double = { ProcessInfo.processInfo.systemUptime }) {
        self.now = now
        end = now() + seconds
    }

    public var passed: Bool { now() >= end }
}

/// The walk behind `AXNode.elementOrDeepest`, over any kind of node.
enum AXWalk {
    /// The smallest node under `roots` whose frame holds `p`. Nil when
    /// `expired` before the walk was done: half a walk may name the wrong one.
    static func deepest<N>(at p: CGPoint, from roots: [N], limit: Int = 3000, frame: (N) -> CGRect?, children: (N) -> [N],
                           expired: () -> Bool) -> N? {
        var best: (node: N, area: CGFloat)?
        var stack = roots
        var seen = 0
        while let n = stack.popLast(), seen < limit {
            if expired() { return nil }
            seen += 1
            guard let f = frame(n), f.contains(p) else { continue }
            let area = f.width * f.height
            if best.map({ area <= $0.area }) ?? true { best = (n, area) }
            stack.append(contentsOf: children(n))
        }
        return best?.node
    }

    /// The hit itself when it is a leaf, else what `walk` finds. Nil once
    /// `stop`: finding out may have waited for a slow app, and a click acts on
    /// what comes back.
    static func settled<N>(_ hit: N?, isLeaf: (N) -> Bool, stop: () -> Bool, walk: () -> N?) -> N? {
        let leaf = hit.map(isLeaf) ?? false
        if stop() { return nil }
        return leaf ? hit : walk()
    }
}

/// Thin, fail-soft wrapper over the Accessibility API. Every call returns nil
/// or false instead of throwing, so the executor can fall back to events.
public struct AXNode: CustomStringConvertible {
    public let element: AXUIElement

    public init(_ element: AXUIElement) { self.element = element }

    public static func application(pid: pid_t) -> AXNode { AXNode(AXUIElementCreateApplication(pid)) }
    public static var systemWide: AXNode { AXNode(AXUIElementCreateSystemWide()) }

    /// Asked before a run of reads: false when the app does not answer within
    /// `seconds` (it hangs), so that none of them is tried. Only this one read
    /// is cut short. The others keep macOS's own, longer limit: an app that is
    /// merely busy must not look like one with an empty field or no password
    /// field, and a press that answers late must not be done a second time.
    func answers(within seconds: Float = 2) -> Bool {
        AXUIElementSetMessagingTimeout(element, seconds)
        defer { AXUIElementSetMessagingTimeout(element, 0) }  // 0: the usual limit again
        var value: CFTypeRef?
        return AXUIElementCopyAttributeValue(element, kAXRoleAttribute as CFString, &value) != .cannotComplete
    }

    public func attr(_ name: String) -> CFTypeRef? {
        var value: CFTypeRef?
        let err = AXUIElementCopyAttributeValue(element, name as CFString, &value)
        return err == .success ? value : nil
    }

    public func string(_ name: String) -> String? {
        guard let v = attr(name) else { return nil }
        if let s = v as? String { return s }
        if let n = v as? NSNumber { return n.stringValue }
        return nil
    }

    public var role: String { string(kAXRoleAttribute) ?? "" }
    public var subrole: String { string(kAXSubroleAttribute) ?? "" }
    public var title: String { string(kAXTitleAttribute) ?? "" }
    public var identifier: String { string(kAXIdentifierAttribute) ?? "" }
    public var label: String { string(kAXDescriptionAttribute) ?? "" }
    public var value: String? { string(kAXValueAttribute) }
    public var enabled: Bool { (attr(kAXEnabledAttribute) as? Bool) ?? true }
    public var pid: pid_t {
        var p: pid_t = 0
        AXUIElementGetPid(element, &p)
        return p
    }

    public var children: [AXNode] {
        guard let arr = attr(kAXChildrenAttribute) as? [AXUIElement] else { return [] }
        return arr.map(AXNode.init)
    }

    public var parent: AXNode? {
        guard let v = attr(kAXParentAttribute), CFGetTypeID(v) == AXUIElementGetTypeID() else { return nil }
        return AXNode(v as! AXUIElement)
    }

    public var focused: AXNode? {
        guard let v = attr(kAXFocusedUIElementAttribute), CFGetTypeID(v) == AXUIElementGetTypeID() else { return nil }
        return AXNode(v as! AXUIElement)
    }

    public var windows: [AXNode] {
        guard let arr = attr(kAXWindowsAttribute) as? [AXUIElement] else { return [] }
        return arr.map(AXNode.init)
    }

    func node(_ name: String) -> AXNode? {
        guard let v = attr(name), CFGetTypeID(v) == AXUIElementGetTypeID() else { return nil }
        return AXNode(v as! AXUIElement)
    }

    /// Every window we can reach. `AXWindows` can come back empty (for example
    /// while the app's windows sit on another Space), so also try the main and
    /// focused window, the focused element's window, and window children.
    public var allWindows: [AXNode] { allWindows(until: { false }) }

    /// Stops asking, and returns what it has, once `expired`.
    func allWindows(until expired: () -> Bool) -> [AXNode] {
        var out = windows
        func add(_ w: AXNode?) {
            if let w, !out.contains(where: { CFEqual($0.element, w.element) }) { out.append(w) }
        }
        if expired() { return out }
        add(node(kAXMainWindowAttribute))
        if expired() { return out }
        add(node(kAXFocusedWindowAttribute))
        if expired() { return out }
        if let f = focused {
            add(f.node(kAXWindowAttribute))
            if f.role == "AXWindow" { add(f) }
        }
        if expired() { return out }
        for c in children where c.role == "AXWindow" && !out.contains(where: { CFEqual($0.element, c.element) }) { out.append(c) }
        return out
    }

    /// Frame in Quartz global points (top-left origin).
    public var frame: CGRect? {
        guard let p = attr(kAXPositionAttribute), let s = attr(kAXSizeAttribute) else { return nil }
        var point = CGPoint.zero
        var size = CGSize.zero
        guard CFGetTypeID(p) == AXValueGetTypeID(), CFGetTypeID(s) == AXValueGetTypeID() else { return nil }
        AXValueGetValue(p as! AXValue, .cgPoint, &point)
        AXValueGetValue(s as! AXValue, .cgSize, &size)
        return CGRect(origin: point, size: size)
    }

    public var actions: [String] {
        var names: CFArray?
        guard AXUIElementCopyActionNames(element, &names) == .success, let arr = names as? [String] else { return [] }
        return arr
    }

    public func isSettable(_ name: String) -> Bool {
        var settable = DarwinBoolean(false)
        return AXUIElementIsAttributeSettable(element, name as CFString, &settable) == .success && settable.boolValue
    }

    @discardableResult
    public func perform(_ action: String) -> Bool {
        AXUIElementPerformAction(element, action as CFString) == .success
    }

    @discardableResult
    public func set(_ name: String, _ value: CFTypeRef) -> Bool {
        AXUIElementSetAttributeValue(element, name as CFString, value) == .success
    }

    /// Hit test. On an application element the app itself answers, so this
    /// works even when other windows cover the point.
    public func element(at point: CGPoint) -> AXNode? {
        var out: AXUIElement?
        guard AXUIElementCopyElementAtPosition(element, Float(point.x), Float(point.y), &out) == .success, let e = out else {
            return nil
        }
        return AXNode(e)
    }

    /// Hit test with a fallback: when the app does not answer the hit test
    /// (seen right after launch), walk its windows for the smallest element
    /// whose frame holds the point. Nil when that takes past `deadline`, or
    /// once `stop` is true.
    public func elementOrDeepest(at p: CGPoint, deadline: AXDeadline = AXDeadline(seconds: 2),
                                 stop: @escaping () -> Bool = { false }) -> AXNode? {
        let expired = { deadline.passed || stop() }
        guard !expired(), answers() else { return nil }
        // Inactive apps can answer with an element that does not hold the point
        // (often their menu bar); ignore such hits.
        let hit = element(at: p).flatMap { h -> AXNode? in
            guard h.role != "AXApplication" else { return h }
            return (h.frame?.contains(p) ?? false) ? h : nil
        }
        // A hit on a leaf is final; a hit on a container (window, group) is
        // refined by walking down, because some apps answer coarse hit tests
        // when their window is not on the current Space.
        let containers: Set<String> = ["AXApplication", "AXWindow", "AXGroup", "AXScrollArea", "AXSplitGroup", "AXLayoutArea"]
        return AXWalk.settled(hit, isLeaf: { !containers.contains($0.role) }, stop: stop) {
            if expired() { return nil }
            let roots: [AXNode]
            if let h = hit, h.role != "AXApplication" { roots = [h] } else { roots = allWindows(until: expired) }
            return AXWalk.deepest(at: p, from: roots, frame: { $0.frame }, children: { $0.children }, expired: expired)
        }
    }

    /// Depth-first search, bounded so a huge tree cannot stall the executor.
    public func first(maxNodes: Int = 4000, where match: (AXNode) -> Bool) -> AXNode? {
        var stack = [self]
        var seen = 0
        while let n = stack.popLast(), seen < maxNodes {
            seen += 1
            if match(n) { return n }
            stack.append(contentsOf: n.children.reversed())
        }
        return nil
    }

    public static let textRoles: Set<String> = ["AXTextField", "AXTextArea", "AXSearchField", "AXComboBox"]
    public static let pressRoles: Set<String> = [
        "AXButton", "AXCheckBox", "AXRadioButton", "AXMenuItem", "AXMenuButton", "AXPopUpButton",
        "AXLink", "AXDisclosureTriangle", "AXMenuBarItem", "AXTab",
    ]

    public var isText: Bool { Self.textRoles.contains(role) }
    public var isPressable: Bool { Self.pressRoles.contains(role) || actions.contains(kAXPressAction) && role != "AXWindow" }

    /// A password field (NSSecureTextField reports role AXTextField with
    /// subrole AXSecureTextField). Its value is never read back or reported.
    public var isSecure: Bool { AXSearch.isSecure(role: role, subrole: subrole) }

    public var summary: [String: String] {
        var d = ["role": role]
        if !title.isEmpty { d["title"] = title }
        if !identifier.isEmpty { d["id"] = identifier }
        if !label.isEmpty { d["label"] = label }
        if !isSecure, let v = value, !v.isEmpty { d["value"] = String(v.prefix(200)) }
        return d
    }

    public var description: String {
        let name = [title, label, identifier].first(where: { !$0.isEmpty }) ?? ""
        return "\(role)\(name.isEmpty ? "" : " '\(name)'")\(value.map { " value='\($0.prefix(60))'" } ?? "")"
    }
}

public enum AXPermission {
    public static var trusted: Bool { AXIsProcessTrusted() }

    /// Shows the system prompt only when `prompt` is true.
    public static func check(prompt: Bool) -> Bool {
        let key = kAXTrustedCheckOptionPrompt.takeUnretainedValue() as String
        return AXIsProcessTrustedWithOptions([key: prompt] as CFDictionary)
    }
}

/// Finding running apps by name or bundle id.
public enum Apps {
    public static func find(_ nameOrBundle: String) -> NSRunningApplication? {
        let q = nameOrBundle.lowercased()
        let apps = NSWorkspace.shared.runningApplications
        return apps.first { $0.bundleIdentifier?.lowercased() == q }
            ?? apps.first { $0.localizedName?.lowercased() == q }
            ?? apps.first { $0.executableURL?.lastPathComponent.lowercased() == q }
    }

    public static var frontmost: NSRunningApplication? { NSWorkspace.shared.frontmostApplication }

    /// The app that owns the on-screen window under a global point.
    public static func pidAt(_ p: CGPoint, excluding: Set<pid_t> = []) -> pid_t? {
        guard let info = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], kCGNullWindowID) as? [[String: Any]] else {
            return nil
        }
        for w in info {
            guard let layer = w[kCGWindowLayer as String] as? Int, layer == 0,
                let pid = w[kCGWindowOwnerPID as String] as? pid_t, !excluding.contains(pid),
                let b = w[kCGWindowBounds as String] as? [String: CGFloat]
            else { continue }
            let r = CGRect(x: b["X"] ?? 0, y: b["Y"] ?? 0, width: b["Width"] ?? 0, height: b["Height"] ?? 0)
            if r.contains(p) { return pid }
        }
        return nil
    }
}
