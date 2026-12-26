import AppKit
import CoreGraphics
import Foundation
import Testing
@testable import SkyNetClient
@testable import SkyNetCore

/// Held keys in Background mode, missing Accessibility permission, input
/// pacing and Stop. Nothing is posted: every poster here only records, and
/// the one real poster hands its events to the test instead of to macOS.
@Suite struct InputParityTests {
    /// Records events and pauses in one list, in the order they happened.
    final class Trace: EventPoster {
        var steps: [String] = []
        var events: [OSEvent] = []
        var afterPost: (OSEvent) -> Void = { _ in }
        func post(_ e: OSEvent, to target: PostTarget) throws {
            events.append(e)
            steps.append(e.kind.rawValue)
            afterPost(e)
        }
    }

    static let mapping = Mapping(shotW: 100, shotH: 100,
                                 display: DisplayGeometry(id: 1, x: 0, y: 0, widthPt: 100, heightPt: 100, scale: 1))

    /// A drive executor whose pauses are recorded, not slept.
    func drive() -> (Executor, Trace) {
        let trace = Trace()
        let ex = Executor(mode: .drive, poster: trace)
        ex.pause = { trace.steps.append("pause \($0)") }
        return (ex, trace)
    }

    /// A US keyboard: some characters need Shift or Option, and a Cyrillic
    /// letter sits on the D key, as on a Russian layout.
    static func usStroke(_ name: String) -> KeyStroke? {
        switch name {
        case "?": return KeyStroke(code: 44, flags: Keys.flags(for: ["shift"]))
        case "+": return KeyStroke(code: 24, flags: Keys.flags(for: ["shift"]))
        case "\u{2211}": return KeyStroke(code: 13, flags: Keys.flags(for: ["option"]))
        case "\u{432}": return KeyStroke(code: 2)
        default: return Keys.codes[name].map { KeyStroke(code: $0) }
        }
    }

    /// The real poster; its finished events land in `sent`, never in macOS.
    final class Outbox {
        var sent: [CGEvent] = []
        var access = true
        func poster() -> CGEventPoster {
            let p = CGEventPoster(hasAccess: { self.access })
            p.resolveStroke = InputParityTests.usStroke
            p.deliver = { ev, _ in self.sent.append(ev) }
            return p
        }
    }

    // MARK: held keys and accessibility

    @Test func accessibilityStandsInForInputOnlyWhenNoKeyIsHeld() {
        let commands: [Command] = [.click(x: 1, y: 1, button: .left, count: 1), .type(text: "d"), .press(keys: ["return"]),
                                   .pressElement(n: 1), .typeElement(n: 1, text: "d")]
        let free = HeldState()
        var key = HeldState(), button = HeldState()
        key.keys = ["shift"]
        button.button = .left
        for cmd in commands {
            #expect(Executor.usesAX(cmd, held: free))
            #expect(!Executor.usesAX(cmd, held: key))
            #expect(Executor.usesAX(cmd, held: button))  // a held button changes no key or press
        }
        // Moving the keyboard focus means the same with a key held.
        #expect(Executor.usesAX(.focusElement(n: 1), held: key))
    }

    /// The Background call site: the stand-in answers only where accessibility
    /// would have been used.
    @Test func aBackgroundCommandSkipsAccessibilityWhileAKeyIsHeld() {
        let poster = RecordingPoster()
        let ex = Executor(mode: .background, poster: poster)
        ex.pause = { _ in }
        ex.resolveStroke = Self.usStroke
        ex.resolveOpen = { _ in .app(path: "/tmp/FixtureApp.app") }
        ex.performOpen = { _, _ in nil }
        ex.runningPID = { _ in 999_999 }  // no such process
        _ = ex.execute(.open(target: "FixtureApp"), mapping: nil)  // keys go to that pid now
        var asked = 0
        ex.axStandIn = { _ in asked += 1; return ExecOutcome(ok: true, via: "ax-confirm") }
        #expect(ex.execute(.press(keys: ["return"]), mapping: nil).via == "ax-confirm")
        #expect(asked == 1 && poster.log.isEmpty)

        ex.axStandIn = { _ in asked += 1; return nil }  // `hold` itself falls through to events
        #expect(ex.execute(.hold(key: "shift"), mapping: nil).ok)
        asked = 0
        ex.axStandIn = { _ in asked += 1; return ExecOutcome(ok: true, via: "ax-confirm") }
        poster.clear()
        for cmd in [Command.press(keys: ["return"]), .type(text: "d")] {
            #expect(ex.execute(cmd, mapping: nil).via == "pid-events", "\(cmd)")
        }
        #expect(asked == 0)
        #expect(poster.log.map(\.0.kind) == [.keyDown, .keyUp, .unicode])
        #expect(poster.log.allSatisfy { $0.0.flags & Keys.flags(for: ["shift"]) != 0 && $0.1 == .process(999_999) })
    }

    @Test func pressingAnElementWithAKeyHeldClicksInsteadOfTheAccessibilityPress() {
        let (ex, _) = drive()
        var presses = 0
        func press() -> String {
            ex.pressElement(.pressElement(n: 1), axPress: { presses += 1; return ExecOutcome(ok: true, via: "ax-press") },
                            clickCenter: { ExecOutcome(ok: true, via: "click") }).via
        }
        #expect(press() == "ax-press" && presses == 1)
        #expect(ex.execute(.holdMouse(button: .left), mapping: nil).ok)
        #expect(press() == "ax-press" && presses == 2)  // only a button is held
        #expect(ex.execute(.release(key: "all"), mapping: nil).ok)
        #expect(ex.execute(.hold(key: "shift"), mapping: nil).ok)
        #expect(press() == "click" && presses == 2)
    }

    /// The whole screen is shared, so clicks and keys may go to any app. A
    /// click or typing that stands in for an accessibility action may not.
    @Test func anElementClickWithAKeyHeldMustLandOnTheTargetApp() {
        let (ex, trace) = drive()
        ex.targetApp = "FixtureApp"
        ex.restrictClicksToTarget = false
        ex.windowStack = { [StackedWindow(x: 0, y: 0, w: 100, h: 100, isTarget: false, owner: "Mail")] }
        func click() -> ExecOutcome { ex.clickElement(at: CGPoint(x: 50, y: 50), mapping: Self.mapping, axOnly: false) }
        #expect(click().ok)  // nothing held: as before
        #expect(ex.execute(.hold(key: "shift"), mapping: nil).ok)
        trace.events = []
        let out = click()
        #expect(!out.ok && out.error?.hasPrefix("off_target_window") == true)
        #expect(trace.events.isEmpty)
        #expect(!ex.restrictClicksToTarget)  // back to what the session chose
        ex.windowStack = { [StackedWindow(x: 0, y: 0, w: 100, h: 100, isTarget: true)] }
        #expect(click().ok && trace.events.contains { $0.kind == .mouseDown })
    }

    @Test func elementTypingWithAKeyHeldStopsWhenTheTargetLeavesTheFront() {
        let (ex, trace) = drive()
        ex.targetApp = "FixtureApp"
        ex.restrictClicksToTarget = false
        ex.frontmostWait = 0
        ex.boundTarget = { ProcessIdentity(pid: 42, startSec: 1, startUsec: 0) }
        ex.targetAlive = { _ in true }
        #expect(ex.execute(.hold(key: "shift"), mapping: nil).ok)
        var typed = 0
        trace.afterPost = { if $0.kind == .unicode { typed += 1 } }
        ex.frontmostPID = { typed == 0 ? 42 : 999 }  // another app comes forward after the first chunk
        let out = ex.typeIntoElement(String(repeating: "a", count: 100), pid: 42, mapping: nil, focus: { true },
                                     axInsert: { Issue.record("a key is held"); return nil },
                                     clickCenter: { ExecOutcome(ok: false, error: "no click needed", via: "none") })
        #expect(!out.ok && out.error == Executor.targetChanged)
        #expect(typed == 1 && ex.held.isEmpty && !ex.restrictClicksToTarget)
    }

    @Test func typingIntoAnElementWithAKeyHeldSendsKeysNotAccessibilityText() {
        let (ex, trace) = drive()
        ex.resolveStroke = Self.usStroke
        ex.frontmostPID = { 42 }
        var inserts = 0
        func enterText() -> ExecOutcome {
            ex.typeIntoElement("d", pid: 42, mapping: nil, focus: { true },
                               axInsert: { inserts += 1; return ExecOutcome(ok: true, via: "ax-insert") },
                               clickCenter: { ExecOutcome(ok: false, error: "no click needed", via: "none") })
        }
        #expect(ex.execute(.hold(key: "cmd"), mapping: nil).ok)
        #expect(enterText().via == "hid-events" && inserts == 0)
        #expect(trace.events.last?.kind == .unicode && trace.events.last?.flags == Keys.modifierFlags["cmd"])
        #expect(ex.execute(.release(key: "cmd"), mapping: nil).ok)
        #expect(enterText().via == "ax-insert" && inserts == 1)
    }

    @Test func onlyKeysTheGateCheckedAreTypedAsShortcuts() {
        let cmd = Keys.flags(for: ["cmd"]), shift = Keys.flags(for: ["shift"])
        #expect(CGEventPoster.isChord(cmd) && CGEventPoster.isChord(shift | Keys.flags(for: ["control"])))
        #expect(!CGEventPoster.isChord(0) && !CGEventPoster.isChord(shift))  // Shift still types text
        // The gate read "D" as d: Cmd+D goes down, not Cmd+Shift+D.
        let want: [UInt16] = [2, 2, 49, 48, 36]
        #expect(CGEventPoster.chordStrokes("dD \t\n", resolve: Self.usStroke) == want.map { KeyStroke(code: $0) })
        // Needs Shift; needs Option; a key under a name the gate does not know;
        // the sign that is another name for Cmd; no key at all; e plus an accent.
        for text in ["?", "+", "\u{2211}", "\u{432}", "\u{2318}", "\u{1F600}", "e\u{301}"] {
            #expect(CGEventPoster.chordStrokes("d" + text, resolve: Self.usStroke) == nil, "\(text)")
        }
    }

    @Test func theRealPosterSendsExactlyTheCheckedKeysWithTheHeldModifiers() {
        let box = Outbox()
        let ex = Executor(mode: .drive, poster: box.poster())
        ex.pause = { _ in }
        ex.resolveStroke = Self.usStroke
        #expect(ex.execute(.hold(key: "cmd"), mapping: nil).ok)
        box.sent = []
        #expect(ex.execute(.type(text: "aD"), mapping: nil).ok)
        #expect(box.sent.map { $0.getIntegerValueField(.keyboardEventKeycode) } == [0, 0, 2, 2])
        #expect(box.sent.map(\.type) == [.keyDown, .keyUp, .keyDown, .keyUp])
        for ev in box.sent {
            #expect(ev.flags.contains(.maskCommand))
            #expect(!ev.flags.contains(.maskShift) && !ev.flags.contains(.maskAlternate))
        }
        // Without Cmd or Control the text travels as text, whatever its keys are.
        #expect(ex.execute(.release(key: "cmd"), mapping: nil).ok)
        box.sent = []
        #expect(ex.execute(.type(text: "D?"), mapping: nil).ok)
        #expect(box.sent.map { $0.getIntegerValueField(.keyboardEventKeycode) } == [0, 0])
    }

    @Test func aLineWithAnUncheckedShortcutIsRefusedBeforeAnythingIsPosted() {
        for key in ["cmd", "control"] {
            for last in ["?", "\u{2211}", "\u{432}"] {
                let (ex, trace) = drive()
                ex.resolveStroke = Self.usStroke
                ex.frontmostPID = { 42 }
                #expect(ex.execute(.hold(key: key), mapping: nil).ok)
                trace.events = []
                let text = String(repeating: "a", count: 45) + last  // in the third chunk
                let out = ex.execute(.type(text: text), mapping: nil)
                #expect(!out.ok && out.error == Executor.noShortcutKey, "\(key) \(last)")
                // `type #N` neither focuses nor clicks the field first.
                let element = ex.typeIntoElement(text, pid: 42, mapping: nil, focus: { Issue.record("focused"); return true },
                                                 axInsert: { nil }, clickCenter: { Issue.record("clicked"); return ExecOutcome(ok: true, via: "x") })
                #expect(!element.ok && element.error == Executor.noShortcutKey)
                #expect(trace.events.isEmpty && ex.held.keys == [key])
            }
        }
        // Shift alone still types text.
        let (ex, trace) = drive()
        ex.resolveStroke = Self.usStroke
        #expect(ex.execute(.hold(key: "shift"), mapping: nil).ok)
        #expect(ex.execute(.type(text: "\u{2211}"), mapping: nil).ok && trace.events.last?.kind == .unicode)
    }

    // MARK: Accessibility permission

    @Test func withoutAccessibilityPermissionInputIsRefusedNotReportedAsDone() {
        for cmd in [Command.click(x: 5, y: 5, button: .left, count: 1), .type(text: "hello"), .press(keys: ["cmd", "a"]),
                    .scroll(x: 5, y: 5, dx: 0, dy: 80), .hold(key: "shift"), .holdMouse(button: .left)] {
            let box = Outbox()
            box.access = false
            let ex = Executor(mode: .drive, poster: box.poster())
            ex.pause = { _ in }
            let out = ex.execute(cmd, mapping: Self.mapping)
            #expect(!out.ok && out.error == PostError.noPostAccess.description, "\(cmd)")
            #expect(ex.postedCount == 0 && ex.held.isEmpty && box.sent.isEmpty, "\(cmd)")
        }
    }

    @Test func aStopStillSendsTheReleasesWhenThePermissionIsGone() {
        let box = Outbox()
        let ex = Executor(mode: .drive, poster: box.poster())
        ex.pause = { _ in }
        #expect(ex.execute(.hold(key: "a"), mapping: nil).ok)
        #expect(ex.execute(.holdMouse(button: .left), mapping: nil).ok)
        box.access = false
        box.sent = []
        #expect(ex.releaseAll() == ["a", "mouse_left"])
        let types = box.sent.map(\.type)
        #expect(types.contains(.keyUp) && types.contains(.leftMouseUp))
        #expect(!types.contains(.keyDown) && !types.contains(.leftMouseDown))

        // A release line is sent too, but not reported as done.
        box.access = true
        #expect(ex.execute(.hold(key: "a"), mapping: nil).ok)
        box.access = false
        box.sent = []
        let out = ex.execute(.release(key: "a"), mapping: nil)
        #expect(!out.ok && out.error == PostError.noPostAccess.description)
        #expect(box.sent.contains { $0.type == .keyUp } && ex.held.isEmpty)
        #expect(box.sent.filter { $0.type == .keyUp }.count == 1)  // once, not again while cleaning up
    }

    @Test func anUnreadableElementIsBlamedOnTheMissingPermission() {
        let ex = Executor(mode: .background, poster: RecordingPoster())
        let then = ElementSnapshot(role: "AXButton", name: "Send", frame: [0, 0, 10, 10], enabled: true, pid: 42)
        ex.axTrusted = { false }
        #expect(ex.elementRefusal(then, nil)?.error == Executor.noAccessibility)
        #expect(ex.elementRefusal(then, then) == nil)
        ex.axTrusted = { true }
        #expect(ex.elementRefusal(then, nil)?.error == "stale_target")
        var renamed = then
        renamed.name = "Delete"
        #expect(ex.elementRefusal(then, renamed)?.error == "stale_target")
    }

    @MainActor @Test func aMissingPermissionIsShownToTheUser() {
        let overlay = OverlayController()  // never shown
        let s = ClientSession(config: SessionConfig(), overlay: overlay)
        var errors: [ErrorEvent] = []
        s.events.error = { errors.append($0) }
        func finish(_ out: ExecOutcome) {
            let cmd = WireCommand(cmdID: "c1", line: "press a", frameSeq: nil, mode: "background")
            s.inFlight = cmd
            s.finish(cmd, out)
        }
        func finish(_ error: String) { finish(ExecOutcome(ok: false, error: error, via: "none")) }
        finish("stale_target")
        #expect(errors.isEmpty)
        finish(PostError.noPostAccess.description)
        #expect(errors.map(\.code) == ["input_access"])
        #expect(errors.first?.message.contains("Accessibility") == true)
        #expect(overlay.model.state == .error && overlay.model.labelText == "Check Accessibility permission")
        // Once, not for every refused line; a wait proves nothing.
        finish(PostError.noPostAccess.description)
        finish(ExecOutcome(ok: true, via: "noop", planned: [OSEvent(.sleep, ms: 5)]))
        finish(Executor.noAccessibility)
        #expect(errors.count == 1)
        // Input worked, then the permission was taken away again.
        finish(ExecOutcome(ok: true, via: "pid-events", planned: [OSEvent(.keyDown, key: "a"), OSEvent(.keyUp, key: "a")]))
        finish(Executor.noAccessibility)
        #expect(errors.map(\.code) == ["input_access", "input_access"])
        // The next request is told again.
        s.resumeInput()
        finish(PostError.noPostAccess.description)
        #expect(errors.count == 3)
        #expect(errors.last?.message.contains("may not click or type") == true)
    }

    /// Dry-run and Guide read elements but never click or type.
    @MainActor @Test func theMissingPermissionIsNamedForWhatTheModeDoes() {
        for mode in [InputMode.dryRun, .guide] {
            var config = SessionConfig()
            config.mode = mode
            let s = ClientSession(config: config)
            var message = ""
            s.events.error = { message = $0.message }
            let cmd = WireCommand(cmdID: "c1", line: "point #1", frameSeq: nil, mode: mode.rawValue)
            s.inFlight = cmd
            s.finish(cmd, ExecOutcome(ok: false, error: Executor.noAccessibility, via: "none"))
            #expect(message.contains("may not read the buttons") && !message.contains("click or type"), "\(mode)")
        }
    }

    // MARK: pacing

    @Test func aPressWaitsForTheHoverAndEachTypedChunkIsPaced() {
        let (ex, trace) = drive()
        #expect(ex.execute(.double(x: 5, y: 5), mapping: Self.mapping).ok)
        #expect(trace.steps == ["mouse_move", "pause 15000", "mouse_down", "mouse_up", "mouse_down", "mouse_up"])
        trace.steps = []
        #expect(ex.execute(.type(text: String(repeating: "a", count: 45)), mapping: nil).ok)
        #expect(trace.steps == ["unicode", "pause 4000", "unicode", "pause 4000", "unicode", "pause 4000"])
        trace.steps = []
        #expect(ex.execute(.press(keys: ["cmd", "a"]), mapping: nil).ok)
        #expect(!trace.steps.contains { $0.hasPrefix("pause") })
    }

    // MARK: stop

    @Test func aStopEndsTypingBetweenChunksAndLetsGoOfHeldKeys() {
        let (ex, trace) = drive()
        #expect(ex.execute(.hold(key: "shift"), mapping: nil).ok)
        var chunks = 0
        trace.afterPost = { if $0.kind == .unicode { chunks += 1 } }
        let out = ex.cancellable(by: { chunks >= 2 }) {
            ex.execute(.type(text: String(repeating: "a", count: 200)), mapping: nil)
        }
        #expect(!out.ok && out.error?.hasPrefix("stopped") == true)
        #expect(chunks == 2)
        #expect(trace.events.last?.kind == .keyUp && trace.events.last?.key == "shift")
        #expect(ex.held.isEmpty)
        // The stop that follows still reports what was let go, once.
        #expect(ex.releaseAll() == ["shift"])
        #expect(ex.releaseAll().isEmpty)
        // The next command runs normally.
        #expect(ex.execute(.type(text: "b"), mapping: nil).ok)
    }

    /// Text typed with Cmd held is a run of shortcuts: each is its own event,
    /// so a stop, or another app in front, ends it at once.
    @Test func aStopEndsTypedShortcutsBetweenKeys() {
        let (ex, trace) = drive()
        ex.resolveStroke = Self.usStroke
        #expect(ex.execute(.hold(key: "cmd"), mapping: nil).ok)
        var typed: [String] = []
        trace.afterPost = { if $0.kind == .unicode { typed.append($0.text ?? "") } }
        let out = ex.cancellable(by: { typed.count >= 2 }) { ex.execute(.type(text: "abcdef"), mapping: nil) }
        #expect(!out.ok && typed == ["a", "b"])
        #expect(ex.held.isEmpty)
        // Plain text still travels in chunks.
        #expect(Executor.oneShortcutEach(OSEvent(.unicode, text: "abc")).map(\.text) == ["abc"])
    }

    @Test func aStopDuringADragLetsGoWhereItStarted() {
        let (ex, trace) = drive()
        var drags = 0
        trace.afterPost = { if $0.kind == .mouseDrag { drags += 1 } }
        let out = ex.cancellable(by: { drags >= 2 }) {
            ex.execute(.drag(x1: 10, y1: 10, x2: 90, y2: 90), mapping: Self.mapping)
        }
        #expect(!out.ok)
        let down = trace.events.first { $0.kind == .mouseDown }
        let tail = trace.events.suffix(2)
        #expect(tail.map(\.kind) == [.mouseDrag, .mouseUp])
        #expect(tail.allSatisfy { $0.x == down?.x && $0.y == down?.y })
        #expect(drags == 3)  // two of the eight steps, then the way back
        #expect(ex.held.isEmpty && ex.pressedAt == nil)
    }

    @Test func aStopDuringTheHoverPauseNeverPresses() {
        let (ex, trace) = drive()
        var stopped = false
        ex.pause = { _ in stopped = true }
        let out = ex.cancellable(by: { stopped }) {
            ex.execute(.click(x: 5, y: 5, button: .left, count: 1), mapping: Self.mapping)
        }
        #expect(!out.ok && trace.events.map(\.kind) == [.mouseMove])
    }

    /// The first question to an app can take two seconds. A stop meanwhile:
    /// the element is not even read, and no click stands in for it.
    @Test func aStopDuringTheFirstQuestionEndsAnElementLine() throws {
        // Any running app: nothing in it is read or pressed.
        let app = try #require(NSWorkspace.shared.runningApplications.first { a in
            a.bundleIdentifier.map { Apps.find($0)?.processIdentifier == a.processIdentifier } ?? false
        })
        let pid = app.processIdentifier
        let snap = ElementSnapshot(role: "AXButton", name: "Send", frame: [0, 0, 10, 10], enabled: true, pid: pid)
        let poster = RecordingPoster()
        let ex = Executor(mode: .background, targetApp: app.bundleIdentifier, poster: poster)
        var stopped = false
        ex.axTrusted = { true }
        ex.appAnswers = { _ in stopped = true; return true }
        for cmd in [Command.pressElement(n: 1), .focusElement(n: 1), .typeElement(n: 1, text: "x")] {
            stopped = false
            let out = ex.cancellable(by: { stopped }) {
                ex.executeElement(cmd, node: AXNode.application(pid: pid), expected: snap, mapping: Self.mapping)
            }
            #expect(!out.ok && out.error?.hasPrefix("stopped") == true, "\(cmd)")
        }
        // The same when the stop is seen right before the press.
        let click = ex.cancellable(by: { true }) {
            ex.pressElement(.pressElement(n: 1), axPress: { nil },
                            clickCenter: { ex.clickElement(at: CGPoint(x: 5, y: 5), mapping: Self.mapping, axOnly: false) })
        }
        #expect(click.error?.hasPrefix("stopped") == true && poster.log.isEmpty)
    }

    /// Crosses from the executor queue to the test; the semaphore orders the accesses.
    final class Seen: @unchecked Sendable {
        var before: Bool?
        var after: Bool?
    }

    /// The session's own Stop reaches the command that is running. `open` runs
    /// a stub here, so nothing is opened or posted.
    @MainActor @Test func theStopButtonReachesARunningCommand() {
        let s = ClientSession(config: SessionConfig())  // Background
        let ex = s.executor, seen = Seen(), started = DispatchSemaphore(value: 0)
        ex.resolveOpen = { _ in .app(path: "/tmp/FixtureApp.app") }
        ex.runningPID = { _ in nil }
        ex.performOpen = { [unowned ex] _, _ in
            seen.before = ex.cancelled()
            started.signal()
            let end = Date().addingTimeInterval(30)
            while !ex.cancelled() && Date() < end { usleep(1_000) }
            seen.after = ex.cancelled()
            return nil
        }
        s.queue = [WireCommand(cmdID: "c1", line: #"open "FixtureApp""#, frameSeq: nil, mode: "background")]
        s.pump()
        #expect(started.wait(timeout: .now() + 30) == .success)
        s.userStop()  // returns once the command has ended
        #expect(seen.before == false && seen.after == true)
        #expect(!ex.cancelled())  // the next command starts clean
    }
}
