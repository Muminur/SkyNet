import AVFoundation
import Foundation
import ScreenCaptureKit
import Testing
@testable import SkyNetClient
@testable import SkyNetCore

/// A capture that ends while the session runs, and display changes. Nothing
/// is recorded: starting a capturer does nothing here.
@MainActor @Suite struct CaptureEndTests {
    static let display = DisplayGeometry(id: 1, x: 0, y: 0, widthPt: 1000, heightPt: 500, scale: 1)
    static let mapping = Mapping(shotW: 1000, shotH: 500, display: display)

    final class Seen {
        var errors: [ErrorEvent] = []
        var userStops = 0
        var done: [ExecOutcome] = []
    }

    /// A dry-run session whose capture runs and has delivered one frame.
    func session() -> (ClientSession, Seen) {
        var config = SessionConfig()
        config.mode = .dryRun
        config.inputTap = false
        let s = ClientSession(config: config), seen = Seen()
        s.launchCapture = { _ in }
        s.events.error = { seen.errors.append($0) }
        s.events.sharingStopped = { seen.userStops += 1 }
        s.events.commandDone = { seen.done.append($1) }
        s.startCapture()
        s.capturer?.fullDisplay = Self.display
        s.captured(frame(), run: s.captureRun)
        s.latest = Self.mapping  // no socket is open, so `sendFrame` kept nothing
        return (s, seen)
    }

    func frame() -> CapturedFrame {
        CapturedFrame(jpeg: Data(), seq: 1, ts: 0, width: 1000, height: 500, display: Self.display)
    }

    func run(_ s: ClientSession, _ seen: Seen, _ line: String, frame: UInt32?, mode: InputMode = .dryRun) async -> ExecOutcome? {
        let before = seen.done.count
        s.queue.append(WireCommand(cmdID: "c\(before)", line: line, frameSeq: frame, mode: mode.rawValue))
        s.pump()
        let end = Date().addingTimeInterval(30)
        while seen.done.count == before && Date() < end { try? await Task.sleep(nanoseconds: 5_000_000) }
        return seen.done.last
    }

    @Test func sharingThatStopsIsShownOnceAndStaysStopped() throws {
        let (s, seen) = session()
        defer { s.close() }
        let c = try #require(s.capturer)
        s.captureEnded(c, .sharingStopped, permitted: true)
        s.captureEnded(c, .sharingStopped, permitted: true)
        #expect(seen.errors == [ErrorEvent(code: "capture_stopped", message: "Sharing stopped. Share again in the menu")])
        #expect(seen.userStops == 1)
        #expect(!s.capturing && c.stopped && s.latest == nil)
        // Nothing starts it again behind the user's back.
        #expect(!s.retriesOnItsOwn)
        var changed = Self.display
        changed.widthPt = 800
        s.displaysChanged([changed])
        #expect(s.capturer === c && !s.capturing)
    }

    @Test func everyEndFitsTheCompanion() throws {
        let ends: [(CaptureEnd, Bool)] = [(.targetExited, true), (.sharingStopped, true), (.failed(domain: "x", code: 1), true),
                                          (.failed(domain: "x", code: 1), false)]
        for (end, permitted) in ends {
            let (s, seen) = session()
            s.captureEnded(try #require(s.capturer), end, permitted: permitted)
            #expect(seen.errors.count == 1 && (seen.errors.first?.message.count ?? 99) <= 40, "\(end)")
            s.close()
        }
    }

    @Test func anOldCaptureAndAClosedSessionAreIgnored() throws {
        let (s, seen) = session()
        let old = ScreenCapturer(options: CaptureOptions(), clock: s.clock) { _ in }
        s.captureEnded(old, .failed(domain: "x", code: 1), permitted: true)
        #expect(s.capturing && seen.errors.isEmpty)
        s.close()
        s.captureEnded(try #require(s.capturer), .failed(domain: "x", code: 1), permitted: true)
        #expect(seen.errors.isEmpty && seen.userStops == 0)
    }

    static func systemError(_ code: SCStreamError.Code) -> NSError {
        NSError(domain: SCStreamError.errorDomain, code: code.rawValue)
    }

    @Test func aStopWhileTheSharingStartsIsFinalToo() throws {
        let (s, seen) = session()
        defer { s.close() }
        let c = try #require(s.capturer)
        s.captureStartFailed(c, error: Self.systemError(.userStopped), permitted: true)
        #expect(!s.capturing && s.captureEnd == .sharingStopped && !s.retriesOnItsOwn)
        #expect(seen.userStops == 1 && seen.errors.count == 1)
        s.displaysChanged([Self.display])
        #expect(s.capturer === c && !s.capturing)
    }

    /// `userDeclined` says that the permission is missing. The user may grant
    /// it while SkyNet runs, so nothing stays off because of it.
    @Test func aMissingPermissionIsNoStopOfTheSharing() throws {
        for permitted in [false, true] {
            let (s, seen) = session()
            defer { s.close() }
            var states: [Bool] = []
            s.events.capturing = { states.append($0) }
            let c = try #require(s.capturer)
            s.captureStartFailed(c, error: Self.systemError(.userDeclined), permitted: permitted)
            #expect(!s.capturing && s.captureEnd == nil && s.retriesOnItsOwn && seen.userStops == 0)
            #expect(seen.errors == [ErrorEvent(code: "capture_start", message: "Check Screen Recording permission")])
            s.displaysChanged([Self.display])
            #expect(s.capturing && s.capturer !== c && states == [false, true])
        }
    }

    /// With no picture the brain would act on an old one, also with keys.
    @Test func noLineActsWhileTheSharingIsStopped() async throws {
        var config = SessionConfig()
        config.mode = .background
        config.inputTap = false
        config.sharingStopped = true  // stopped in the session before this one
        let s = ClientSession(config: config), seen = Seen()
        defer { s.close() }
        s.launchCapture = { _ in }
        s.events.commandDone = { seen.done.append($1) }
        for line in ["type \"x\"", "press return", "hold shift", "open \"Safari\"", "press #1", "click 5 5", "move 5 5"] {
            let out = await run(s, seen, line, frame: nil, mode: .background)
            #expect(out?.ok == false && out?.error == "no_frame_mapping: screen sharing is off", "\(line)")
        }
        #expect(s.executor.postedCount == 0)
        #expect(await run(s, seen, "wait 1", frame: nil, mode: .background)?.ok == true)
        #expect(!ClientSession.acts(.release(key: "all")) && !ClientSession.acts(.releaseMouse))
        s.shareAgain()
        #expect(s.capturing && s.captureEnd == nil)

        let (dry, dryDone) = session()  // a dry run acts on nothing
        defer { dry.close() }
        dry.captureEnded(try #require(dry.capturer), .sharingStopped, permitted: true)
        dry.resumeInput()  // the end of the sharing was a Stop too
        #expect(await run(dry, dryDone, "press return", frame: nil)?.ok == true)
    }

    /// "Share again" is no picture yet, and it may fail: until a frame comes,
    /// the brain still has the one from before the stop.
    @Test func noLineActsBetweenShareAgainAndTheFirstFrame() async throws {
        var config = SessionConfig()
        config.mode = .background
        config.inputTap = false
        let s = ClientSession(config: config), seen = Seen()
        defer { s.close() }
        s.launchCapture = { _ in }
        s.events.commandDone = { seen.done.append($1) }
        s.executor.resolveOpen = { _ in .app(path: "/tmp/FixtureApp.app") }
        s.executor.runningPID = { _ in nil }
        s.executor.performOpen = { _, _ in nil }
        let open = #"open "FixtureApp""#
        // No capture was ever started (`skynet-client --no-capture`): lines run.
        #expect(await run(s, seen, open, frame: nil, mode: .background)?.ok == true)

        s.startCapture()
        s.latest = Self.mapping
        s.captureEnded(try #require(s.capturer), .sharingStopped, permitted: true)
        s.shareAgain()
        s.resumeInput()  // as the next request does
        #expect(s.capturing)
        let lines = [open, "type \"x\"", "press return", "hold shift", "press #1", "click 5 5"]
        for line in lines {
            #expect(await run(s, seen, line, frame: nil, mode: .background)?.error == "stale_target", "\(line)")
        }
        // The shared app is minimised.
        s.captureStartFailed(try #require(s.capturer), error: NSError(domain: "SkyNet", code: 2), permitted: true)
        #expect(!s.capturing && s.captureEnd == nil)
        for line in lines {
            let out = await run(s, seen, line, frame: nil, mode: .background)
            #expect(out?.error == "no_frame_mapping: screen sharing is off", "\(line)")
        }
        // An ordinary failure of a running capture is the same.
        s.shareAgain()
        s.latest = Self.mapping  // its first frame
        #expect(await run(s, seen, open, frame: nil, mode: .background)?.ok == true)
        s.captureEnded(try #require(s.capturer), .failed(domain: "x", code: 1), permitted: true)
        #expect(await run(s, seen, open, frame: nil, mode: .background)?.error == "no_frame_mapping: screen sharing is off")
        #expect(s.executor.postedCount == 0)
    }

    /// Crosses from the executor queue to the test; the semaphore orders the accesses.
    final class Opened: @unchecked Sendable {
        var count = 0
        var sawTheStop = false
    }

    /// The line that runs is cut short and the one behind it never runs, as
    /// with Stop. `open` runs a stub, so nothing is opened or posted.
    @Test func theEndOfTheSharingStopsWhatRuns() throws {
        var config = SessionConfig()
        config.mode = .background
        config.inputTap = false
        let s = ClientSession(config: config)
        defer { s.close() }
        s.launchCapture = { _ in }
        var nacks: [InputNack] = []
        s.connection.sentTap = { if $0.type == EventType.inputNack, let n = try? $0.payload(InputNack.self) { nacks.append(n) } }
        s.startCapture()
        s.latest = Self.mapping
        #expect(s.simulation.execute(.hold(key: "shift"), mapping: nil).ok)

        let ex = s.executor, opened = Opened(), started = DispatchSemaphore(value: 0)
        ex.resolveOpen = { _ in .app(path: "/tmp/FixtureApp.app") }
        ex.runningPID = { _ in nil }
        ex.performOpen = { [unowned ex] _, _ in
            opened.count += 1
            started.signal()
            let end = Date().addingTimeInterval(30)
            while !ex.cancelled() && Date() < end { usleep(1_000) }
            opened.sawTheStop = ex.cancelled()
            return nil
        }
        s.queue = ["c1", "c2"].map { WireCommand(cmdID: $0, line: #"open "FixtureApp""#, frameSeq: nil, mode: "background") }
        s.pump()
        #expect(started.wait(timeout: .now() + 30) == .success)
        s.captureEnded(try #require(s.capturer), .sharingStopped, permitted: true)  // returns once the line has ended
        #expect(opened.sawTheStop && opened.count == 1)
        #expect(s.queue.isEmpty && s.inFlight == nil && s.stopped)
        #expect(s.simulation.held.isEmpty)
        #expect(nacks.count == 1 && nacks.first?.scope == .escape && nacks.first?.cmd_ids == ["c1", "c2"])
    }

    /// A display change can be handled before the stop that came first.
    @Test func aStopThatArrivesAfterARestartStillCounts() throws {
        let (s, seen) = session()
        defer { s.close() }
        let old = try #require(s.capturer)
        var changed = Self.display
        changed.widthPt = 800
        s.displaysChanged([changed])
        let new = try #require(s.capturer)
        #expect(new !== old && s.capturing)
        s.captureEnded(old, .sharingStopped, permitted: true)
        #expect(!s.capturing && new.stopped && s.captureEnd == .sharingStopped && seen.userStops == 1)
        s.shareAgain()  // the user asked
        #expect(s.capturing && s.captureEnd == nil && s.capturer !== new)
        s.captureEnded(old, .sharingStopped, permitted: true)  // that stop was told already
        #expect(s.capturing && seen.userStops == 1)
    }

    @Test func aStopIsToldEvenWhenTheSessionIsClosed() throws {
        let (s, seen) = session()
        let c = try #require(s.capturer)
        s.close()
        s.captureEnded(c, .sharingStopped, permitted: true)
        #expect(seen.userStops == 1 && seen.errors.isEmpty)
    }

    @Test func aSessionToldToStopSharingBeforeItOpensNeverStarts() {
        var config = SessionConfig()
        config.mode = .dryRun
        config.inputTap = false
        let s = ClientSession(config: config)
        defer { s.close() }
        s.launchCapture = { _ in }
        s.stopSharing()
        s.opened()
        #expect(!s.capturing && s.capturer == nil)
    }

    /// The brain reads "more not listed" from a full table only.
    @Test func aTableCutShortIsNotTheSameAsAWholeOne() {
        let (s, _) = session()
        defer { s.close() }
        #expect(!s.lastTableHolds(size: [1000, 500], entries: [], truncated: false))
        s.lastTable = (id: "t1", entries: [], size: [1000, 500], truncated: false)
        #expect(s.lastTableHolds(size: [1000, 500], entries: [], truncated: false))
        #expect(!s.lastTableHolds(size: [1000, 500], entries: [], truncated: true))
        #expect(!s.lastTableHolds(size: [800, 500], entries: [], truncated: false))
    }

    @Test func pointerLinesAreRefusedUntilAFrameArrives() async throws {
        let (s, seen) = session()
        defer { s.close() }
        #expect(await run(s, seen, "click 5 5", frame: nil)?.ok == true)
        s.captureEnded(try #require(s.capturer), .failed(domain: "x", code: 1), permitted: true)
        for line in ["click 5 5", "hold mouse"] {
            #expect(await run(s, seen, line, frame: nil)?.error == "no_frame_mapping", "\(line)")
        }
    }

    @Test func aDisplayChangeStartsANewCaptureAndFrameNumbersGoOn() async throws {
        let (s, seen) = session()
        defer { s.close() }
        let old = try #require(s.capturer), oldRun = s.captureRun
        s.displaysChanged([Self.display])
        #expect(s.capturer === old)  // some other display changed
        var changed = Self.display
        changed.widthPt = 800
        s.displaysChanged([changed])
        #expect(s.capturer !== old && old.stopped && s.capturing && seen.errors.isEmpty)
        #expect(s.latest == nil && s.frameSeq == 1)
        #expect(await run(s, seen, "click 5 5", frame: 1)?.error == "stale_target")  // no frame yet
        s.captured(frame(), run: oldRun)  // still on its way from the old one
        #expect(s.frameSeq == 1)
        s.captured(frame(), run: s.captureRun)
        #expect(s.frameSeq == 2)  // the brain refuses a number that does not rise
        // A line written for a frame of the old display is not placed on the new one.
        s.latest = Self.mapping
        // It is stale, which the brain answers with a new plan: the task goes on.
        #expect(await run(s, seen, "click 5 5", frame: 1)?.error == "stale_target")
        #expect(await run(s, seen, "click 5 5", frame: 2)?.ok == true)
    }

    @Test func aFailedCaptureTriesAgainWhenTheDisplaysChange() throws {
        let (s, seen) = session()
        defer { s.close() }
        let old = try #require(s.capturer)
        s.captureEnded(old, .failed(domain: "x", code: 1), permitted: true)
        #expect(!s.capturing && !s.retriesOnItsOwn && seen.errors.count == 1)
        s.displaysChanged([Self.display])
        #expect(s.capturing && s.capturer !== old)
        // The new one may refuse (no window to show yet) and is tried again.
        s.captureStartFailed(try #require(s.capturer), error: NSError(domain: "SkyNet", code: 2), permitted: true)
        #expect(!s.capturing && s.retriesOnItsOwn)
    }

    /// The brain knows the displays of the start only: a frame of any other
    /// one carries its own area, so a spoken "click" lands at the pointer.
    @Test func aFrameOfAChangedDisplaySaysWhichAreaItShows() {
        #expect(frame().meta.region == nil)
        var f = frame()
        f.cropped = true
        #expect(f.meta.region == [0, 0, 1000, 500])
    }

    @Test func anAppThatMovesToAnotherDisplayIsFollowedInSilence() throws {
        let (s, seen) = session()
        defer { s.close() }
        let old = try #require(s.capturer)
        s.captureEnded(old, .targetOnAnotherDisplay, permitted: true)
        #expect(s.capturing && s.capturer !== old && old.stopped && seen.errors.isEmpty)
    }

    @Test func theUsersOwnStopIsNoFailure() {
        let user = Self.systemError(.userStopped)
        #expect(CaptureEnd(user) == .sharingStopped && CaptureEnd(Self.systemError(.userDeclined)) != .sharingStopped)
        let other = Self.systemError(.noCaptureSource)
        #expect(CaptureEnd(other) == .failed(domain: SCStreamError.errorDomain, code: other.code))
        #expect(CaptureEnd(NSError(domain: "Else", code: user.code)) == .failed(domain: "Else", code: user.code))
    }
}

/// Audio devices that are missing or go away, and closing connections. No
/// audio device is opened: the engine renders by hand.
@MainActor @Suite struct AudioAndConnectionTests {
    @Test func noDeviceIsRefusedBeforeItCanCrash() {
        #expect(AudioInput.usable(sampleRate: 48_000, channels: 1))
        #expect(!AudioInput.usable(sampleRate: 0, channels: 0))
        #expect(!AudioInput.usable(sampleRate: 48_000, channels: 0))
        #expect(!AudioInput.usable(sampleRate: 0, channels: 2))
    }

    /// Unplugging headphones stops the engine; the next sound starts it again.
    @Test func theVoiceComesBackAfterTheEngineStopped() throws {
        let v = VoicePlayer(), sound = Data(count: 480)
        try v.engine.enableManualRenderingMode(.offline, format: v.format, maximumFrameCount: 4096)
        v.flush()  // nothing played yet
        v.play(sound)
        #expect(v.started && v.engine.isRunning)
        v.engine.stop()
        v.play(sound)
        #expect(v.started && v.engine.isRunning)
        v.engine.stop()
        v.flush()
        #expect(!v.started)
        v.play(sound)
        #expect(v.started && v.engine.isRunning)
        v.stop()
        #expect(!v.started && !v.engine.isRunning)
    }

    final class Watch {
        weak var connection: BrainConnection?
        init(_ c: BrainConnection?) { connection = c }
    }

    /// Nothing listens on port 1 of this machine.
    @Test func aLostConnectionSaysSoOnceAndIsFreedWhenClosed() async throws {
        var c: BrainConnection? = BrainConnection(url: try #require(URL(string: "ws://127.0.0.1:1/v1/session")))
        let alive = Watch(c)
        var closes = 0
        c?.onClose = { _ in closes += 1 }
        c?.connect()
        let end = Date().addingTimeInterval(30)
        while closes == 0 && Date() < end { try await Task.sleep(nanoseconds: 10_000_000) }
        try await Task.sleep(nanoseconds: 200_000_000)
        #expect(closes == 1 && c?.isOpen == false)
        c?.close()
        c = nil
        while alive.connection != nil && Date() < end { try await Task.sleep(nanoseconds: 10_000_000) }
        #expect(alive.connection == nil)
    }
}
