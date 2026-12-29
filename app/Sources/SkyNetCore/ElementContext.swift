import Foundation

/// What the brain's safety gate reads around an element besides its own
/// name: the dialog it sits in and, for an element with no name, its nearest
/// named ancestor. Pure rules, so they are testable without the
/// Accessibility API.
public enum ElementContext {
    public static let dialogLimit = 200
    public static let nameLimit = 120

    /// A container whose title and text make the context of the buttons in
    /// it: a sheet, a dialog or alert window, or a web page's dialog (a group
    /// with subrole AXApplicationDialog or AXApplicationAlertDialog, from
    /// role="dialog" and role="alertdialog"). An OK button under "Delete
    /// “Report 12”? This cannot be undone." is a delete. Titled groups are
    /// not: a settings pane titled "Notifications for sent mail" would make
    /// every switch in it ask.
    public static func isDialog(role: String, subrole: String, title: String) -> Bool {
        role == "AXSheet" || role == "AXDialog" || subrole == "AXDialog" || subrole == "AXSystemDialog"
            || subrole == "AXApplicationDialog" || subrole == "AXApplicationAlertDialog"
    }

    /// Containers that open on top of an app for a moment: an open menu, a
    /// popover, a sheet, a dialog or alert window. What sits in one is what
    /// the user is looking at, and controls behind it are often covered, so
    /// the element table lists it first (`layer`).
    public static func layer(role: String, subrole: String) -> String? {
        switch role {
        case "AXMenu": return "menu"
        case "AXPopover": return "popover"
        case "AXSheet": return "sheet"
        case "AXDialog": return "dialog"
        default:
            return subrole == "AXDialog" || subrole == "AXSystemDialog" || subrole == "AXApplicationDialog"
                || subrole == "AXApplicationAlertDialog" ? "dialog" : nil
        }
    }

    /// The dialog's title, then its texts, on one line and capped.
    public static func dialogText(title: String, texts: [String], limit: Int = dialogLimit) -> String {
        let parts = ([title] + texts).map { $0.split(whereSeparator: \.isWhitespace).joined(separator: " ") }
            .filter { !$0.isEmpty }
        var seen = Set<String>()
        let unique = parts.filter { seen.insert($0).inserted }
        return String(unique.joined(separator: " ").prefix(limit))
    }

    /// Whether two texts of `dialogText` are of the same question, but for a
    /// countdown or a percentage. A text cut at `dialogLimit` ends where it was
    /// cut: of two such texts only what both have counts.
    public static func sameDialog(_ a: String, _ b: String) -> Bool {
        if a == b { return true }
        let x = steady(a), y = steady(b)
        guard min(a.count, b.count) >= dialogLimit - 1 else { return x == y }  // (a cut can end in a space less)
        let n = min(x.count, y.count)
        return x.prefix(n) == y.prefix(n)
    }

    /// A button that does nothing whatever its dialog says: the dialog of a copy
    /// names another file each second. (Not "No" or "Close": those can lose what
    /// was not saved.)
    public static func cancels(_ title: String) -> Bool {
        ["cancel", "cancelar", "annuler", "abbrechen", "отмена", "отменить", "إلغاء", "الغاء", "रद्द करें", "取消", "キャンセル", "취소"]
            .contains(title.trimmingCharacters(in: .whitespaces).lowercased())
    }

    /// What a countdown counts, in the languages of the most common dialogs.
    static let time: Set<String> = [
        "s", "sec", "secs", "second", "seconds", "min", "mins", "minute", "minutes", "h", "hr", "hrs", "hour", "hours", "sek", "sekunde",
        "sekunden", "minuten", "stunde", "stunden", "seconde", "secondes", "heure", "heures", "segundo", "segundos", "minuto", "minutos", "秒",
    ]

    /// `text` with each percentage and span of time ("45 %", "9 seconds")
    /// written as 0. Any other number can be what the dialog is about ("Report
    /// 12"), and so can one in a question ("Refund 5 %?"). The unit in small
    /// letters only: the next text can begin with "Minutes".
    static func steady(_ text: String) -> String {
        let c = Array(text)
        func end(_ from: Int, _ of: (Character) -> Bool) -> Int {
            var i = from
            while i < c.count, of(c[i]) { i += 1 }
            return i
        }
        func asked(_ from: Int) -> Bool {
            for i in from..<c.count {
                if c[i] == "?" || c[i] == "\u{FF1F}" || c[i] == "\u{061F}" { return true }
                if c[i] == "." || c[i] == "!", i + 1 == c.count || c[i + 1].isWhitespace { return false }
            }
            return false
        }
        var out = ""
        var i = 0
        while i < c.count {
            guard c[i].isNumber else {
                out.append(c[i])
                i += 1
                continue
            }
            var stop = end(i) { $0.isNumber }
            while stop + 1 < c.count, c[stop] == "." || c[stop] == ",", c[stop + 1].isNumber { stop = end(stop + 1) { $0.isNumber } }
            let unit = end(stop) { $0.isWhitespace }
            let after = end(unit) { $0.isLetter }
            if asked(stop) {
                out.append(contentsOf: String(c[i..<stop]))
                i = stop
            } else if unit < c.count, c[unit] == "%" {
                out.append("0")
                i = unit + 1
            } else if time.contains(String(c[unit..<after])) {
                out.append("0")
                i = after
            } else {
                out.append(contentsOf: String(c[i..<stop]))
                i = stop
            }
        }
        return out
    }

    /// The name an element is reported by: title, description, placeholder,
    /// then help (tooltip). Empty when it has none of them.
    public static func name(title: String, label: String, placeholder: String, help: String) -> String {
        let n = [title, label, placeholder, help].first { !$0.trimmingCharacters(in: .whitespaces).isEmpty } ?? ""
        return String(n.prefix(nameLimit))
    }

    /// The name an unnamed element inherits for its children: its own title
    /// or description, else the one it inherited. Windows pass theirs on
    /// to nobody: a document title ("Blog post draft") says nothing about
    /// the buttons in it.
    public static func ancestor(role: String, ownName: String, inherited: String) -> String {
        if role == "AXWindow" { return "" }
        return ownName.isEmpty ? inherited : String(ownName.prefix(nameLimit))
    }

    /// An unnamed control is listed when it has a tooltip or a named
    /// ancestor, so a pixel click on it can still be named for the gate.
    public static func listsUnnamed(pressable: Bool, help: String, ancestor: String) -> Bool {
        pressable && !(help.isEmpty && ancestor.isEmpty)
    }

    /// A password field: never read, and nothing under it either.
    public static func isSecure(role: String, subrole: String) -> Bool {
        role == "AXSecureTextField" || subrole == "AXSecureTextField"
    }

    /// A dialog's title and the text in it (static texts, a bounded walk,
    /// never under a password field), for the gate: "Delete “Report 12”?
    /// This cannot be undone."
    public static func dialogText<N: ContextNode>(of d: N, title: String, maxNodes: Int = 80) -> String {
        var texts: [String] = []
        var stack = Array(d.children.reversed())
        var seen = 0
        while let n = stack.popLast(), seen < maxNodes {
            seen += 1
            let role = n.role
            if isSecure(role: role, subrole: n.subrole) { continue }
            if role == "AXStaticText", let v = n.value, !v.isEmpty { texts.append(v) }
            stack.append(contentsOf: n.children.reversed())
        }
        return dialogText(title: title, texts: texts)
    }

    /// The dialog text an open container inherits when the walk starts at
    /// the container itself rather than at its window: that of its nearest
    /// dialog ancestor, up to and including its window. A popover in a
    /// "Delete account? This cannot be undone." dialog keeps that text for
    /// the gate. "" when no ancestor up to the window is a dialog.
    public static func inheritedDialogText<N: ContextNode>(_ n: N, maxDepth: Int = 500) -> String {
        var p = n.parent
        var depth = 0
        while let a = p, depth < maxDepth {
            depth += 1
            let own = a.title.isEmpty ? a.label : a.title
            if isDialog(role: a.role, subrole: a.subrole, title: own) { return dialogText(of: a, title: own) }
            if a.role == "AXWindow" || a.role == "AXApplication" { return "" }
            p = a.parent
        }
        return ""
    }
}

/// A node of the accessibility tree as the context rules read it: AXNode
/// in the client, a small fake tree in tests.
public protocol ContextNode {
    var role: String { get }
    var subrole: String { get }
    var title: String { get }
    var label: String { get }
    var value: String? { get }
    var children: [Self] { get }
    var parent: Self? { get }
}
