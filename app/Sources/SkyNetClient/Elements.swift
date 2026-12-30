import AppKit
import SkyNetCore

/// Reads the target app's element table (`ax.elements`) with the same walk
/// `ax.query` uses (`AXSearch`), and re-reads one element before acting.
///
/// Privacy: only the app the capture is bound to (pid plus start time) is
/// read, never another app; password fields and what is under them are never
/// listed; elements whose top-left is not on the frame are skipped.
public enum ElementReader {
    /// Roles the model acts on directly (listed first).
    static let actionable: Set<String> = AXNode.textRoles.union(AXNode.pressRoles).union(["AXCell", "AXRow"])

    public static func snapshot(_ n: AXNode) -> ElementSnapshot? {
        let role = n.role
        guard !role.isEmpty, let f = n.frame else { return nil }  // gone, or not on screen
        let name = [n.title, n.label, n.string("AXPlaceholderValue") ?? "", n.identifier].joined(separator: "\u{1F}")
        return ElementSnapshot(role: role, name: name, frame: [Double(f.minX), Double(f.minY), Double(f.width), Double(f.height)],
                               enabled: n.enabled, pid: n.pid)
    }

    /// The numbered table for one frame: actionable and enabled first, at most
    /// `limit`. Truncated also when the app took too long to read.
    public static func table(of app: NSRunningApplication?, mapping: Mapping?, limit: Int = ElementOrdering.defaultLimit,
                             deadline: AXDeadline = AXDeadline(seconds: 5))
        -> (entries: [ElementEntry<AXNode>], truncated: Bool)
    {
        let (_, found, unread) = AXSearch.collect(of: app, mapping: mapping, limit: limit * 3, maxNodes: 4000, deadline: deadline)
        // Time of its own, so that a slow walk still gives a table of what it found.
        let rest = AXDeadline(seconds: 2)
        var late = unread
        let entries: [ElementEntry<AXNode>] = found.compactMap { node, info in
            if rest.passed {
                late = true
                return nil
            }
            guard var snap = snapshot(node) else { return nil }
            snap.dialog = info.dialog ?? ""
            return ElementEntry(info: info, actionable: actionable.contains(info.role), snapshot: snap, ref: node)
        }
        let (numbered, cut) = ElementOrdering.numbered(entries, limit: limit)
        return (numbered, cut || late || found.count >= limit * 3)
    }
}
