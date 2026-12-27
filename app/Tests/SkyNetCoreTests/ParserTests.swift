import Foundation
import Testing
@testable import SkyNetCore

@Suite struct ParserTests {
    func cmd(_ s: String, w: Int? = nil, h: Int? = nil) -> Command? { CommandParser.parse(s, width: w, height: h)?.command }
    func rejected(_ s: String, w: Int? = nil, h: Int? = nil) -> String? {
        if case .rejected(let r)? = CommandParser.parse(s, width: w, height: h)?.result { return r }
        return nil
    }

    @Test func numericBounds() {
        #expect(rejected("wait " + String(repeating: "9", count: 500)) != nil)
        #expect(rejected("scroll 0 0 0 2147483648") != nil)
        #expect(cmd("move 2.5 3.5") == .move(x: 2, y: 4))
    }

    @Test func basicVerbs() {
        #expect(cmd("move 10 20") == .move(x: 10, y: 20))
        #expect(cmd("click 10 20") == .click(x: 10, y: 20, button: .left, count: 1))
        #expect(cmd("click 10 20 right x2") == .click(x: 10, y: 20, button: .right, count: 2))
        #expect(cmd("double 5 6") == .double(x: 5, y: 6))
        #expect(cmd("drag 1 2 3 4") == .drag(x1: 1, y1: 2, x2: 3, y2: 4))
        #expect(cmd("scroll 100 200 0 -120") == .scroll(x: 100, y: 200, dx: 0, dy: -120))
        #expect(cmd(#"type "Jev""#) == .type(text: "Jev"))
        #expect(cmd("press cmd+shift+t") == .press(keys: ["cmd", "shift", "t"]))
        #expect(cmd("press Enter") == .press(keys: ["return"]))
        // Menu routes the planner prompt teaches: Help-menu search, settings.
        #expect(cmd("press cmd+shift+/") == .press(keys: ["cmd", "shift", "/"]))
        #expect(cmd("press cmd+,") == .press(keys: ["cmd", ","]))
        #expect(cmd("hold shift") == .hold(key: "shift"))
        #expect(cmd("release all") == .release(key: "all"))
        #expect(cmd("hold mouse right") == .holdMouse(button: .right))
        #expect(cmd("release mouse") == .releaseMouse)
        #expect(cmd("wait 250") == .wait(ms: 250))
        #expect(cmd("inspect 1 2 30 40") == .inspect(x: 1, y: 2, w: 30, h: 40))
        #expect(cmd(#"say "on it""#) == .say(text: "on it"))
        #expect(cmd(#"done "searched""#) == .done(text: "searched"))
        #expect(cmd(#"task add "buy milk""#) == .taskAdd(text: "buy milk"))
        #expect(cmd("task activate 3") == .taskActivate(id: 3))
        #expect(cmd("task done 2") == .taskDone(id: 2))
        #expect(cmd(#"note "remember this""#) == .note(text: "remember this"))
    }

    @Test func lenientForms() {
        #expect(cmd("- click 10, 20") == .click(x: 10, y: 20, button: .left, count: 1))
        #expect(cmd("1. click 10 20") == .click(x: 10, y: 20, button: .left, count: 1))
        #expect(cmd("`click 10 20`") == .click(x: 10, y: 20, button: .left, count: 1))
        #expect(cmd("click(10, 20)") == .click(x: 10, y: 20, button: .left, count: 1))
        #expect(cmd("type “smart quotes”") == .type(text: "smart quotes"))
        #expect(cmd("doubleclick 3 4") == .double(x: 3, y: 4))
        #expect(cmd("rightclick 3 4") == .click(x: 3, y: 4, button: .right, count: 1))
        #expect(cmd("hotkey cmd+c") == .press(keys: ["cmd", "c"]))
        #expect(cmd("click 10.6 20.4") == .click(x: 11, y: 20, button: .left, count: 1))
        #expect(cmd(#"type "a\nb""#) == .type(text: "a\nb"))
        #expect(cmd("press cmd++") == .press(keys: ["cmd", "+"]))
    }

    @Test func proseIsIgnored() {
        #expect(CommandParser.parse("I will click the search field now") == nil)
        #expect(CommandParser.parse("Type the query into the box") == nil)
        #expect(CommandParser.parse("Move the mouse to the button") == nil)
        #expect(CommandParser.parse("# comment") == nil)
        #expect(CommandParser.parse("   ") == nil)
        #expect(CommandParser.parse("click1 2") == nil)
    }

    @Test func rejections() {
        #expect(rejected("click 2000 10", w: 1280, h: 800) == "point 2000,10 outside screenshot")
        #expect(rejected("click 10 20 x5") == "click count must be 1-3")
        #expect(rejected("click 10 20 sideways") == "unknown click option 'sideways'")
        #expect(rejected("wait 99999") == "wait must be 0-10000 ms")
        #expect(rejected("press cmd+banana") != nil)
        #expect(rejected("drag 1 2 3") == "drag needs X1 Y1 X2 Y2")
        #expect(rejected("inspect 1 2 0 5") == "inspect needs positive W H")
        #expect(rejected("task activate x") == "task activate needs a numeric ID")
        #expect(rejected(#"type """#) == "type needs text")
    }

    @Test func streamingLineParser() {
        var p = LineParser(width: 1280, height: 800)
        var got: [Command] = []
        for chunk in ["Sure.\n```\ncli", "ck 10 20\ntype \"J", "ev\"\n``", "`\npress ret", "urn"] {
            got += p.feed(chunk).compactMap(\.command)
        }
        #expect(got == [.click(x: 10, y: 20, button: .left, count: 1), .type(text: "Jev")])
        got += p.flush().compactMap(\.command)
        #expect(got.last == .press(keys: ["return"]))
        #expect(p.prose == ["Sure."])
        #expect(p.count == 3)
    }

    @Test func keys() {
        #expect(Keys.normalize("Ctrl") == "control")
        #expect(Keys.normalize("⌘") == "cmd")
        #expect(Keys.normalize("nope") == nil)
        #expect(Keys.parseCombo("+") == nil)
        #expect(Keys.parseCombo("plus") == ["+"])
        #expect(Keys.parseCombo("cmd++") == ["cmd", "+"])
        #expect(Keys.parseCombo("cmd+plus") == ["cmd", "+"])
        #expect(Keys.flags(for: ["cmd", "shift"]) == 0x0012_0000)
        #expect(Keys.codes["return"] == 36)
        #expect(cmd("hold rightctrl") == .hold(key: "rightcontrol"))
        #expect(cmd("press rightalt+a") == .press(keys: ["rightoption", "a"]))
        #expect(cmd("press rightwin+c") == .press(keys: ["rightcmd", "c"]))
    }

    /// The entries of one `NAME: dict[...] = { ... }` table in src/skynet/act/keys.py.
    static func pythonTable(_ name: String) throws -> [String] {
        let root = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent()
            .deletingLastPathComponent().deletingLastPathComponent()
        let source = try String(contentsOf: root.appendingPathComponent("src/skynet/act/keys.py"), encoding: .utf8)
        let lines = source.split(whereSeparator: \.isNewline).map { $0.trimmingCharacters(in: .whitespaces) }
        let start = try #require(lines.firstIndex { $0.hasPrefix(name + ": dict[") })
        return lines[(start + 1)...].prefix { $0 != "}" }.filter { !$0.hasPrefix("#") }
            .map { $0.hasSuffix(",") ? String($0.dropLast()) : $0 }
    }

    static func jsonTable<V>(_ name: String, of: V.Type) throws -> [String: V] {
        let entries = try pythonTable(name)
        let json = "{" + entries.joined(separator: ",") + "}"
        return try #require(JSONSerialization.jsonObject(with: Data(json.utf8)) as? [String: V])
    }

    /// Every key name the brain accepts is accepted here and means the same key.
    @Test func keyNamesMatchPython() throws {
        let codes = try Self.jsonTable("KEY_CODES", of: Int.self)
        #expect(codes.count > 80)
        #expect(codes == Keys.codes.mapValues { Int($0) })
        let aliases = try Self.jsonTable("ALIASES", of: String.self)
        #expect(aliases.count > 40)
        #expect(aliases == Keys.aliases)
        for (alias, key) in aliases { #expect(Keys.normalize(alias) == key, "\(alias)") }
        var flags: [String: UInt64] = [:]
        for line in try Self.pythonTable("MODIFIER_FLAGS") {
            let parts = line.components(separatedBy: ": 0x")
            try #require(parts.count == 2)
            flags[parts[0].replacingOccurrences(of: "\"", with: "")] = UInt64(parts[1], radix: 16)
        }
        #expect(flags == Keys.modifierFlags)
    }

    /// The table is protocol/key-names.v1.json, which every other client and
    /// the brain are checked against too.
    @Test func keyNamesAreTheSharedList() throws {
        let url = try ProtocolSpecTests.specURL().deletingLastPathComponent().appendingPathComponent("key-names.v1.json")
        let list = try #require(JSONSerialization.jsonObject(with: Data(contentsOf: url)) as? [String: Any])
        let keys = try #require(list["keys"] as? [String: [String: Any]])
        #expect(keys.count > 80)
        #expect(keys.compactMapValues { $0["macos"] as? Int } == Keys.codes.mapValues { Int($0) })
        var aliases: [String: String] = [:]
        for (key, entry) in keys {
            for alias in entry["aliases"] as? [String] ?? [] { aliases[alias] = key }
        }
        #expect(aliases == Keys.aliases)
        #expect(Set(list["modifiers"] as? [String] ?? []) == Keys.modifiers)
        // Delete is forward delete; the key a Mac labels "delete" is backspace.
        #expect(cmd("press delete") == .press(keys: ["forwarddelete"]) && Keys.codes["forwarddelete"] == 117)
        #expect(cmd("press backspace") == .press(keys: ["backspace"]) && Keys.codes["backspace"] == 51)
    }
}
