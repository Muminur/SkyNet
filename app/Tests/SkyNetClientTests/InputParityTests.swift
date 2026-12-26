import CoreGraphics
import Foundation
import Testing
@testable import SkyNetClient
@testable import SkyNetCore

/// Held keys in Background mode, missing Accessibility permission, input
/// pacing and Stop. Nothing is posted: every poster here only records, or
/// refuses before it creates an event.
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

    // MARK: held keys and accessibility

    @Test func accessibilityStandsInForInputOnlyWhenNothingIsHeld() {
        let commands: [Command] = [.click(x: 1, y: 1, button: .left, count: 1), .type(text: "d"), .press(keys: ["return"]),
                                   .pressElement(n: 1), .typeElement(n: 1, text: "d")]
        let free = HeldState()
        var key = HeldState(), button = HeldState()
        key.keys = ["shift"]
        button.button = .left
        for cmd in commands {
            #expect(Executor.usesAX(cmd, held: free))
            #expect(!Executor.usesAX(cmd, held: key))
            #expect(!Executor.usesAX(cmd, held: button))
        }
        // Moving the keyboard focus means the same with a key held.
        #expect(Executor.usesAX(.focusElement(n: 1), held: key))
    }

    @Test func typingIntoAnElementWithAKeyHeldSendsKeysNotAccessibilityText() {
        let (ex, trace) = drive()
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

    @Test func typingWithCmdHeldUsesTheKeysOfTheCharacters() {
        let cmd = Keys.flags(for: ["cmd"]), shift = Keys.flags(for: ["shift"])
        #expect(CGEventPoster.isChord(cmd) && CGEventPoster.isChord(shift | Keys.flags(for: ["control"])))
        #expect(!CGEventPoster.isChord(0) && !CGEventPoster.isChord(shift))  // Shift still types text
        let resolve: (String) -> KeyStroke? = { name in Keys.codes[name].map { KeyStroke(code: $0) } }
        let want = [KeyStroke(code: 2), KeyStroke(code: 2, flags: shift), KeyStroke(code: 36)]
        #expect(CGEventPoster.chordStrokes("dD\n", resolve: resolve) == want)
        #expect(CGEventPoster.chordStrokes("d\u{1F600}", resolve: resolve) == nil)
    }

    // MARK: Accessibility permission

    @Test func withoutAccessibilityPermissionInputIsRefusedNotReportedAsDone() {
        for cmd in [Command.click(x: 5, y: 5, button: .left, count: 1), .type(text: "hello"), .press(keys: ["cmd", "a"]),
                    .scroll(x: 5, y: 5, dx: 0, dy: 80), .hold(key: "shift"), .holdMouse(button: .left)] {
            let ex = Executor(mode: .drive, poster: CGEventPoster(hasAccess: { false }))
            ex.pause = { _ in }
            let out = ex.execute(cmd, mapping: Self.mapping)
            #expect(!out.ok && out.error == PostError.noPostAccess.description, "\(cmd)")
            #expect(ex.postedCount == 0 && ex.held.isEmpty, "\(cmd)")
        }
    }

    @MainActor @Test func aMissingPermissionIsShownToTheUser() {
        let overlay = OverlayController()  // never shown
        let s = ClientSession(config: SessionConfig(), overlay: overlay)
        var errors: [ErrorEvent] = []
        s.events.error = { errors.append($0) }
        func finish(_ error: String) {
            let cmd = WireCommand(cmdID: "c1", line: "press a", frameSeq: nil, mode: "background")
            s.inFlight = cmd
            s.finish(cmd, ExecOutcome(ok: false, error: error, via: "none"))
        }
        finish("stale_target")
        #expect(errors.isEmpty)
        finish(PostError.noPostAccess.description)
        #expect(errors.map(\.code) == ["input_access"])
        #expect(errors.first?.message.contains("Accessibility") == true)
        #expect(overlay.model.state == .error && overlay.model.labelText == "Check Accessibility permission")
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
