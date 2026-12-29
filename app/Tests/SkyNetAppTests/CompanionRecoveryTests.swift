import Foundation
import Testing
@testable import SkyNetClient
@testable import SkyNetCore
@testable import SkyNetApp

/// After a lost connection the companion recovers by itself: it says so in a
/// few words (40 characters at most), the card has the whole reason, it
/// retries on its own and says when it is back or when it gave up. No socket
/// opens here: sessions are never started and the brain never runs.
@MainActor
struct CompanionRecoveryTests {
    /// An app whose brain "fails to start" on every retry, with retries run
    /// at once instead of after their delay.
    func app() -> (AppState, () -> Int, () -> [Double]) {
        let state = onboardingState()
        state.autoStartBrain = true
        state.brainURL = "ws://127.0.0.1:8765/v1/session"
        var starts = 0
        var delays: [Double] = []
        state.ensureBrain = { _, done in
            starts += 1
            done(.failed("The brain could not start."))
        }
        state.scheduleReconnect = { delay, work in
            delays.append(delay)
            work.perform()
        }
        return (state, { starts }, { delays })
    }

    /// A session that is wired like a real one but never started.
    func session(_ state: AppState) -> ClientSession {
        let s = ClientSession(config: SessionConfig())
        state.session = s
        state.wire(s)
        return s
    }

    @Test func aLostConnectionRetriesByItselfThenSaysItGaveUp() {
        let (state, starts, delays) = app()
        let s = session(state)
        state.status = .connected
        state.overlay.model.set(state: .working, text: "Working")

        s.events.disconnected("The network connection was lost.")

        // Every try ran on its own, backing off, and then it stopped.
        #expect(starts() == 5)
        #expect(delays() == [0.5, 1, 2, 4, 8])
        #expect(state.reconnectAttempt == 0)
        // The companion says it plainly and within its limit; the card has the reason.
        #expect(state.overlay.model.state == .error)
        #expect(state.overlay.model.labelText == "Can't reach the brain")
        #expect(state.answerIsProblem)
        #expect(state.answer?.contains("after 5 tries") == true)
        #expect(state.answer?.contains("The brain could not start.") == true)
    }

    /// Chunks come on the audio thread; the last one must reach the brain
    /// before the line that says the user is done.
    @Test func theLastWordsAreSentBeforeTheEnd() {
        let state = onboardingState()
        let s = session(state)
        var atEnd: UInt32?
        s.connection.sentTap = { if $0.type == EventType.inputAudioEnd { atEnd = state.audioSeq } }
        state.followMicrophone()
        state.listening = true
        let chunk = state.mic.onChunk
        chunk?(Data(count: 4))
        chunk?(Data(count: 4))
        state.stopListening()
        #expect(atEnd == 2 && s.connection.sentFrames == 2)
        chunk?(Data(count: 4))  // too late: nobody listens any more
        state.sendHeard()
        #expect(state.audioSeq == 2 && s.connection.sentFrames == 2)
    }

    @Test func anInsertThatFailsKeepsTheAnswer() {
        let state = onboardingState()
        let s = session(state)
        let reason = "SkyNet may not click or type on this Mac. Allow it in System Settings, then try again."
        state.answer = "Dear team"
        state.answerIsProblem = false
        state.insertPending = true
        s.events.error(ErrorEvent(code: "input_access", message: reason))
        #expect(state.answer == "Dear team" && !state.answerIsProblem && !state.insertPending)
        #expect(state.answerNote == reason)
        // With no Insert waiting, the card says what happened.
        s.events.error(ErrorEvent(code: "input_access", message: reason))
        #expect(state.answer == reason && state.answerIsProblem)
    }

    /// The user stopped the sharing; then the brain restarts or the socket
    /// drops. The next session must not share the screen again by itself.
    @Test func aReconnectAfterTheUserStoppedSharingDoesNotShareAgain() throws {
        let (state, _, _) = app()
        var connects = 0
        state.ensureBrain = { _, _ in connects += 1 }  // still connecting
        let url = try #require(URL(string: "ws://127.0.0.1:1/v1/session"))
        #expect(state.sessionConfig(for: url).captureEnabled)
        let s = session(state)
        defer { s.close() }
        s.launchCapture = { _ in }  // records nothing
        state.status = .connected
        s.startCapture()
        s.captureEnded(try #require(s.capturer), .sharingStopped, permitted: true)
        #expect(state.sharingStopped && !s.capturing)

        s.events.disconnected("The network connection was lost.")
        #expect(connects == 1)
        #expect(state.sharingStopped && !state.sessionConfig(for: url).captureEnabled)
        #expect(state.sessionConfig(for: url).sharingStopped)

        let back = session(state)
        defer { back.close() }
        back.launchCapture = { _ in }
        back.events.connected(SessionCreated(session: "s2"))
        #expect(state.sharingStopped && !back.capturing)
        state.shareAgain()  // the user's own click
        #expect(!state.sharingStopped && back.capturing && state.sessionConfig(for: url).captureEnabled)
    }

    final class Sent { var types: [String] = [] }

    /// A connected app whose user has just stopped the sharing. No microphone
    /// opens and nothing is recorded; `Sent` holds the types of what went out.
    func stoppedApp(mode: InputMode = .dryRun) throws -> (AppState, ClientSession, Sent) {
        let (state, _, _) = app()
        state.mode = mode  // before the session: a change closes it
        state.startMicrophone = {}
        let s = session(state), sent = Sent()
        s.launchCapture = { _ in }
        s.connection.sentTap = { sent.types.append($0.type) }
        state.status = .connected
        s.startCapture()
        #expect(!state.screenNotShared)
        s.captureEnded(try #require(s.capturer), .sharingStopped, permitted: true)
        return (state, s, sent)
    }

    /// Live with a new company opens the sharing page. Accepting it shares
    /// again in the session that is still open.
    @Test func acceptingTheSharingPageForLiveCapturesAgain() throws {
        let (state, s, sent) = try stoppedApp()
        defer { s.close() }
        #expect(state.menuBarTitle == Disclosure.sharingOffTitle && state.sendingText == Disclosure.sharingOff)
        state.consent = Disclosure.Consent(accepted: [])
        state.setLive(true)
        #expect(state.needsDisclosure && !state.live && state.sharingStopped && !s.capturing)
        state.acceptDisclosure()
        #expect(!state.sharingStopped && s.capturing && state.session === s)
        #expect(state.live && sent.types.contains(EventType.liveStart))
        #expect(!state.screenNotShared && state.menuBarTitle != Disclosure.sharingOffTitle)
        state.endLive(notify: false)
    }

    /// Onboarding run again, left after the sharing page: no Live, no new session.
    @Test func acceptingTheSharingPageAloneCapturesAgain() throws {
        let (state, s, _) = try stoppedApp()
        defer { s.close() }
        state.acceptDisclosure()
        #expect(!state.sharingStopped && s.capturing && !state.screenNotShared && state.session === s)
    }

    @Test func aRequestWhileTheSharingIsOffIsAnsweredNotSent() throws {
        let (state, s, sent) = try stoppedApp(mode: .background)
        defer { s.close() }
        state.consent = Disclosure.Consent(accepted: Set(state.recipients(includeLive: true)))
        func said() -> Bool {
            defer { state.overlay.model.labelText = "" }
            return state.overlay.model.labelText == ClientSession.sharingStoppedMessage
        }
        #expect(said())
        state.draft = "press save"
        state.ask(state.draft)
        #expect(said() && state.draft == "press save" && state.pendingText.isEmpty)
        state.startListening()
        #expect(said() && !state.listening)
        state.setLive(true)
        #expect(said() && !state.live)
        for type in [EventType.inputTextAppend, EventType.inputAudioEnd, EventType.liveStart] {
            #expect(!sent.types.contains(type), "\(type)")
        }
        #expect(state.mode != .dryRun)
        state.replayInDryRun("press save")  // refused, so the mode and the session stay
        #expect(said() && state.mode != .dryRun && state.session === s)
        state.shareAgain()
        state.ask(state.draft)
        #expect(sent.types.contains(EventType.inputTextAppend) && state.draft.isEmpty)
    }

    /// Stopped while the user talks, or while Live is on: one path for both.
    /// The microphone closes, the brain hears one stop, and no end of the
    /// audio, so it drops what it heard.
    @Test func theEndOfTheSharingEndsTalkingAndLive() throws {
        for talking in [true, false] {
            let (state, _, _) = app()
            state.startMicrophone = {}
            state.consent = Disclosure.Consent(accepted: Set(state.recipients(includeLive: true)))
            let s = session(state), sent = Sent()
            defer { s.close() }
            s.launchCapture = { _ in }
            s.connection.sentTap = { sent.types.append($0.type) }
            state.status = .connected
            s.startCapture()
            if talking { state.startListening() } else { state.setLive(true) }
            #expect(state.listening == talking && state.live == !talking)
            s.captureEnded(try #require(s.capturer), .sharingStopped, permitted: true)
            #expect(!state.listening && !state.live)
            state.stopListening()  // the talk keys are let go
            #expect(sent.types.filter { $0 == EventType.inputNack }.count == 1)
            #expect(!sent.types.contains(EventType.inputAudioEnd))
        }
    }

    /// The brain answers the stop with "Paused", and Live says that it ended.
    @Test func theHintStaysUntilTheScreenIsSharedAgain() throws {
        let (state, _, _) = app()
        let model = state.overlay.model
        let s = ClientSession(config: SessionConfig(), overlay: state.overlay)
        defer { s.close() }
        state.session = s
        state.wire(s)
        s.launchCapture = { _ in }
        state.status = .connected
        s.startCapture()
        s.captureEnded(try #require(s.capturer), .sharingStopped, permitted: true)
        for label in ["Paused", "Idle"] {
            s.handle(try Envelope(type: EventType.labelUpdated, ts: 0, data: JSONValue.from(LabelUpdated(label: label))))
            #expect(model.state == .error && model.labelText == ClientSession.sharingStoppedMessage, "\(label)")
        }
        model.advance(pointer: .zero, now: BuddyModel.now + 5)  // an error goes after 4 s
        #expect(model.labelText == ClientSession.sharingStoppedMessage)
        // Something newer is still shown, and the hint comes back after it.
        model.showError("Microphone unavailable")
        #expect(model.labelText == "Microphone unavailable")
        model.advance(pointer: .zero, now: BuddyModel.now + 5)
        #expect(model.labelText == ClientSession.sharingStoppedMessage)
        state.shareAgain()
        #expect(model.state == .idle && model.labelText.isEmpty)
        s.handle(try Envelope(type: EventType.labelUpdated, ts: 0, data: JSONValue.from(LabelUpdated(label: "Paused"))))
        #expect(model.state == .paused)
    }

    /// Not a stop, but the popover and the menu bar must not say it is sent.
    @Test func aCaptureThatFailedIsNotShownAsSharing() throws {
        let (state, _, _) = app()
        let s = session(state)
        defer { s.close() }
        s.launchCapture = { _ in }
        state.status = .connected
        s.startCapture()
        #expect(!state.screenNotShared)
        s.captureStartFailed(try #require(s.capturer), error: NSError(domain: "x", code: 1), permitted: false)
        #expect(state.screenNotShared && !state.sharingStopped && state.menuBarTitle == Disclosure.sharingOffTitle)
        state.shareAgain()
        #expect(!state.screenNotShared && s.capturing)
    }

    /// The stop was still on its way when a reconnect replaced the session.
    @Test func aLateStopFromAReplacedSessionEndsTheNewOnesSharing() throws {
        let (state, _, _) = app()
        let old = session(state)
        old.launchCapture = { _ in }
        old.startCapture()
        let capturer = try #require(old.capturer)
        old.close()
        let new = session(state)
        defer { new.close() }
        new.launchCapture = { _ in }
        new.startCapture()
        old.captureEnded(capturer, .sharingStopped, permitted: true)
        #expect(state.sharingStopped && !new.capturing && new.captureEnd == .sharingStopped)
    }

    @Test func comingBackSaysSo() {
        let (state, _, _) = app()
        state.ensureBrain = { _, _ in }  // the retry is still connecting
        let s = session(state)
        state.status = .connected
        s.events.disconnected("The network connection was lost.")
        #expect(state.reconnectAttempt == 1)
        #expect(state.overlay.model.labelText == "Lost the brain. Reconnecting")
        #expect(state.answer?.contains("The network connection was lost.") == true)

        let back = session(state)  // the retry's session opens
        back.events.connected(SessionCreated(session: "s2"))
        #expect(state.status == .connected && state.reconnectAttempt == 0)
        #expect(state.overlay.model.state == .done && state.overlay.model.labelText == "Back online")
        #expect(state.answerIsProblem && state.answer?.contains("connected to the brain again") == true)
    }

    @Test func aSessionRefusedBeforeItOpenedDoesNotLoop() {
        let (state, starts, _) = app()
        let s = session(state)
        state.status = .connecting  // never connected
        s.events.disconnected("Drive requires Input Monitoring")
        #expect(starts() == 0 && state.reconnectAttempt == 0)
        #expect(state.status == .unreachable("Drive requires Input Monitoring"))
    }

    @Test func aSessionClosedOnPurposeDoesNotRecover() {
        let (state, starts, _) = app()
        let old = session(state)
        state.status = .connected
        _ = session(state)  // replaced (a reconnect for a mode change)
        old.events.disconnected("closed (1000)")
        #expect(starts() == 0 && state.reconnectAttempt == 0 && state.status == .connected)
    }

    @Test func aLongErrorFitsTheCompanionAndTheCardHasItAll() throws {
        let (state, _, _) = app()
        let s = session(state)
        state.showAnswer("The invoice total is 120 EUR.")
        #expect(!state.answerIsProblem)
        let message = "Task failed: ProviderError: HTTP 429 from api.example.com: rate limit reached for requests per minute"
        s.handle(try Envelope(type: EventType.error, ts: 0, data: JSONValue.from(ErrorEvent(code: "task", message: message))))
        #expect(state.answer == message && state.answerIsProblem)
        // A short error is all on the companion: the answer stays.
        state.showAnswer("The invoice total is 120 EUR.")
        s.handle(try Envelope(type: EventType.error, ts: 0, data: JSONValue.from(ErrorEvent(code: "audio_empty", message: "No audio: hold the talk keys"))))
        #expect(state.answer == "The invoice total is 120 EUR." && !state.answerIsProblem)
    }
}
