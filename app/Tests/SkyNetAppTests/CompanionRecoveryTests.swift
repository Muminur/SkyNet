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

        let back = session(state)
        defer { back.close() }
        back.launchCapture = { _ in }
        back.events.connected(SessionCreated(session: "s2"))
        #expect(state.sharingStopped && !back.capturing)
        state.shareAgain()  // the user's own click
        #expect(!state.sharingStopped && back.capturing && state.sessionConfig(for: url).captureEnabled)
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
