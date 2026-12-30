import AppKit
import Foundation
import Testing
@testable import SkyNetClient
@testable import SkyNetCore
@testable import SkyNetApp

/// Nobody is at the Mac: Live and an open push to talk end, the card says
/// why, and coming back turns nothing on. The notifications are posted by the
/// tests; no socket or microphone opens.
@MainActor
struct LiveAwayTests {
    final class Sent {
        var types: [String] = []
        func count(_ type: String) -> Int { types.filter { $0 == type }.count }
    }

    /// An app that may start Live, watched as in the app delegate.
    @MainActor final class Desk {
        let state: AppState
        let workspace = NotificationCenter(), distributed = NotificationCenter()
        let watch: AwayWatch
        /// Brain starts that have not come to an end.
        var starts = 0

        init() {
            let state = onboardingState()
            self.state = state
            watch = AwayWatch(workspace: workspace, distributed: distributed, told: { state.wentAway() })
            state.autoStartBrain = true
            state.brainURL = "ws://127.0.0.1:8765/v1/session"
            state.startMicrophone = {}
            state.consent = Disclosure.Consent(accepted: Set(state.recipients(includeLive: true)))
            state.ensureBrain = { [unowned self] _, _ in self.starts += 1 }
            state.scheduleReconnect = { _, work in work.perform() }
        }

        /// A session wired like a real one but never started.
        func session(_ status: ConnectionStatus = .connected) -> (ClientSession, Sent) {
            let s = ClientSession(config: SessionConfig(), overlay: state.overlay), sent = Sent()
            s.connection.sentTap = { sent.types.append($0.type) }
            state.session = s
            state.wire(s)
            state.status = status
            return (s, sent)
        }

        func lock() { distributed.post(name: Notification.Name("com.apple.screenIsLocked"), object: nil) }
        func unlock() { distributed.post(name: Notification.Name("com.apple.screenIsUnlocked"), object: nil) }
    }

    func brainSays(_ s: ClientSession, on: Bool, error: String? = nil) throws {
        s.handle(try Envelope(type: EventType.liveState, ts: 0,
                              data: JSONValue.from(LiveState(on: on, provider: "gemini-live:gemini-4-live", fps: 1, error: error))))
    }

    @Test func aLockedMacEndsLive() {
        let desk = Desk(), (s, sent) = desk.session()
        defer { s.close() }
        desk.state.setLive(true)
        #expect(desk.state.live && sent.count(EventType.liveStart) == 1)
        desk.lock()
        #expect(!desk.state.live && !desk.state.menuBarActivity.microphoneOpen)
        #expect(sent.count(EventType.liveStop) == 1)
        #expect(desk.state.answerIsProblem && desk.state.answer == CompanionNotice.away(live: true).full)
        #expect(desk.state.overlay.model.labelText == "Live is off: screen off or locked")
    }

    /// The lock notification is not documented, so each of the others is enough.
    @Test func sleepScreensOffAndAnotherUserEachEndLiveWithoutTheLockNotification() {
        for name in [NSWorkspace.willSleepNotification, NSWorkspace.screensDidSleepNotification,
                     NSWorkspace.sessionDidResignActiveNotification] {
            let desk = Desk(), (s, sent) = desk.session()
            defer { s.close() }
            desk.state.setLive(true)
            desk.workspace.post(name: name, object: nil)
            #expect(!desk.state.live && sent.count(EventType.liveStop) == 1, "\(name.rawValue)")
        }
    }

    @Test func aLockedMacClosesPushToTalk() {
        let desk = Desk(), (s, sent) = desk.session()
        defer { s.close() }
        desk.state.startListening()
        let chunk = desk.state.mic.onChunk
        chunk?(Data(count: 4))
        desk.state.sendHeard()
        #expect(desk.state.listening && s.connection.sentFrames == 1)
        chunk?(Data(count: 4))  // still on its way from the audio thread
        desk.lock()
        #expect(!desk.state.listening && s.connection.sentFrames == 1)
        desk.state.stopListening()  // the talk keys are let go
        // The brain is told to forget the words, never that they are a request.
        #expect(sent.count(EventType.inputNack) == 1 && sent.count(EventType.inputAudioEnd) == 0)
        #expect(desk.state.answerIsProblem && desk.state.answer == CompanionNotice.away(live: false).full)
    }

    /// Dropping the words stops a running task too, and the card says so.
    @Test func pushToTalkCutOffDuringATaskSaysThatTheTaskStopped() {
        let desk = Desk(), (s, sent) = desk.session()
        defer { s.close() }
        desk.state.brainSession = "s1"
        s.events.task(TaskUpdated(taskID: "1", state: "active", title: "sort the inbox"))
        desk.state.startListening()
        desk.lock()
        #expect(sent.count(EventType.inputNack) == 1 && s.stopped)
        #expect(desk.state.answer?.contains("a task that was running was stopped") == true)
        s.events.task(TaskUpdated(taskID: "1", state: "stopped", title: "sort the inbox"))
        #expect(desk.state.current == nil)
        #expect(desk.state.answer?.contains("a task that was running was stopped") == true)
    }

    /// The brain confirms the stop with a plain "off": the label with the
    /// reason stays, and goes by itself.
    @Test func theBrainsAnswerDoesNotWipeTheReason() throws {
        let desk = Desk(), (s, _) = desk.session()
        defer { s.close() }
        let model = desk.state.overlay.model
        desk.state.setLive(true)
        desk.lock()
        try brainSays(s, on: false)
        #expect(model.state == .error && model.labelText == "Live is off: screen off or locked")
        model.advance(pointer: .zero, now: BuddyModel.now + 5)
        #expect(model.state == .idle)
    }

    @Test func unlockingDoesNotTurnLiveOn() {
        let desk = Desk(), (s, sent) = desk.session()
        defer { s.close() }
        desk.state.setLive(true)
        desk.lock()
        desk.workspace.post(name: NSWorkspace.willSleepNotification, object: nil)
        desk.workspace.post(name: NSWorkspace.didWakeNotification, object: nil)
        desk.workspace.post(name: NSWorkspace.screensDidWakeNotification, object: nil)
        desk.workspace.post(name: NSWorkspace.sessionDidBecomeActiveNotification, object: nil)
        desk.unlock()
        s.events.connected(SessionCreated(session: "s2"))
        #expect(!desk.state.live && !desk.state.listening && sent.count(EventType.liveStart) == 1)
    }

    /// The sharing page was open for Live: accepting it later shares, and
    /// does not open the microphone.
    @Test func aLiveThatWaitedForConsentIsForgotten() {
        let desk = Desk(), (s, sent) = desk.session()
        defer { s.close() }
        desk.state.consent = Disclosure.Consent(accepted: [])
        desk.state.setLive(true)
        #expect(desk.state.wantsLive)
        desk.lock()
        #expect(!desk.state.wantsLive && desk.state.answer == nil)  // nothing was on
        desk.state.acceptDisclosure()
        #expect(!desk.state.live && sent.count(EventType.liveStart) == 0)
    }

    /// Twice, and "unlocked" before "locked": Live that is on ends each time,
    /// and a second notification neither stops again nor replaces the card.
    @Test func repeatedAndLateNotificationsStillEndLive() {
        let desk = Desk(), (s, sent) = desk.session()
        defer { s.close() }
        desk.state.setLive(true)
        desk.lock()
        desk.state.showAnswer("The invoice total is 120 EUR.")
        desk.lock()
        #expect(sent.count(EventType.liveStop) == 1 && desk.state.answer == "The invoice total is 120 EUR.")
        // Its "unlocked" never came. The person is back and starts Live.
        desk.state.setLive(true)
        #expect(desk.state.live)
        desk.workspace.post(name: NSWorkspace.screensDidSleepNotification, object: nil)
        #expect(!desk.state.live && sent.count(EventType.liveStop) == 2)
        desk.state.setLive(true)
        desk.unlock()
        desk.lock()
        #expect(!desk.state.live && sent.count(EventType.liveStop) == 3)
    }

    /// The brain's "on" was on its way when the Mac was locked.
    @Test func aLiveThatWasJustStartingEnds() throws {
        let desk = Desk(), (s, sent) = desk.session()
        defer { s.close() }
        desk.state.setLive(true)
        #expect(desk.state.liveDetail == "Starting")
        desk.lock()
        try brainSays(s, on: true)
        #expect(!desk.state.live && sent.count(EventType.liveStop) == 2)
        try brainSays(s, on: false, error: "live session closed")
        #expect(!desk.state.live && desk.state.answer == CompanionNotice.away(live: true).full)
    }

    /// A changed mode opens a new session, and Live comes back with it.
    @Test func aLiveThatWasReconnectingStaysOff() {
        let desk = Desk(), (old, _) = desk.session()
        defer { old.close() }
        desk.state.setLive(true)
        desk.state.mode = .guide
        #expect(desk.starts == 1 && desk.state.live && desk.state.session == nil)
        desk.lock()
        #expect(!desk.state.live)
        let (new, sent) = desk.session(.connecting)
        defer { new.close() }
        new.events.connected(SessionCreated(session: "s2"))
        #expect(!desk.state.live && sent.count(EventType.liveStart) == 0)
    }

    /// The brain closes a session whose first message is not session.create.
    @Test func nothingIsSentToASessionThatIsStillOpening() {
        let desk = Desk(), (s, sent) = desk.session(.connecting)
        defer { s.close() }
        desk.state.setLive(true)
        desk.lock()
        #expect(!desk.state.live && sent.types.isEmpty)
        s.events.connected(SessionCreated(session: "s1"))
        #expect(!desk.state.live && sent.count(EventType.liveStart) == 0)
    }

    /// The connection breaks during sleep: the card still says why Live is off.
    @Test func aLostConnectionDoesNotHideWhyLiveEnded() {
        let desk = Desk(), (s, _) = desk.session()
        let why = CompanionNotice.away(live: true).full
        desk.state.setLive(true)
        desk.lock()
        s.events.disconnected("The network connection was lost.")
        #expect(desk.state.answer?.hasPrefix(why) == true && desk.state.answer?.contains("reconnecting") == true)
        s.close()
        let (back, _) = desk.session(.connecting)
        defer { back.close() }
        back.events.connected(SessionCreated(session: "s2"))
        #expect(desk.state.answer == why + "\n" + CompanionNotice.reconnected.full)
        #expect(!desk.state.live)
    }

    @Test func theBrainsReasonForEndingLiveIsShown() throws {
        let desk = Desk(), (s, sent) = desk.session()
        defer { s.close() }
        let why = "nobody talked to it for 10 minutes, so it turned itself off. Your microphone and screen are no longer shared."
        desk.state.setLive(true)
        try brainSays(s, on: true)
        #expect(desk.state.live && desk.state.liveDetail == "gemini-4-live · 1 fps")
        try brainSays(s, on: false, error: why)
        #expect(!desk.state.live && desk.state.answerIsProblem && desk.state.answer == "Live is off: " + why)
        #expect(desk.state.overlay.model.state == .error && desk.state.overlay.model.labelText.hasPrefix("Live is off: nobody"))
        #expect(sent.count(EventType.liveStop) == 0)  // it has ended there already
        // Turned off by the person: there is nothing to explain.
        desk.state.answer = nil
        desk.state.setLive(true)
        desk.state.setLive(false)
        try brainSays(s, on: false)
        #expect(desk.state.answer == nil)
    }
}
