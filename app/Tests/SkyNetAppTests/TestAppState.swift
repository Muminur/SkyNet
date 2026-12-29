import Foundation
import SkyNetClient
import SkyNetCore
import Testing
@testable import SkyNetApp

/// A new folder path inside the package build folder, not created yet.
func testScratch() -> URL {
    URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent()
        .deletingLastPathComponent().appendingPathComponent(".build/test-scratch/\(UUID().uuidString)")
}

/// An AppState with its own history and memory files, never the user's: just
/// opening a damaged one renames it. Nothing is created before a save.
@MainActor
func testAppState(store: UserDefaults, in folder: URL = testScratch(),
                  now: @escaping () -> TimeInterval = UserFile.uptime) -> AppState {
    AppState(store: store, memory: MemoryStore(directory: folder.appendingPathComponent("memory"), now: now),
             history: HistoryStore(url: folder.appendingPathComponent("history.json"), now: now))
}

/// A new install only plans until the person picks another mode; finishing
/// setup does not change that.
@MainActor
@Test func aNewInstallStartsInDryRunAndStaysThere() throws {
    let suite = "skynet.tests.first-start.\(UUID().uuidString)"
    let store = try #require(UserDefaults(suiteName: suite))
    defer { store.removePersistentDomain(forName: suite) }
    let first = testAppState(store: store)
    #expect(first.mode == .dryRun)
    first.onboarded = true
    let second = testAppState(store: store)
    #expect(second.onboarded && second.mode == .dryRun)
    #expect(second.savedDataNotice == nil)
}

/// The mode is saved only when it is changed. Someone who finished setup
/// before new installs began in Dry-run, and never changed it, has worked in
/// Background: an update does not switch it.
@MainActor
@Test func anInstallThatNeverPickedAModeKeepsBackground() throws {
    let suite = "skynet.tests.update.\(UUID().uuidString)"
    let store = try #require(UserDefaults(suiteName: suite))
    defer { store.removePersistentDomain(forName: suite) }
    store.set(true, forKey: "onboarded")
    #expect(testAppState(store: store).mode == .background)
    #expect(store.string(forKey: "mode") == "background")

    // The same for one who accepted what is shared, then closed setup early.
    for (key, value) in [("disclosureRecipients", ["OpenAI"] as Any), ("disclosureAccepted", true as Any)] {
        store.removePersistentDomain(forName: suite)
        store.set(value, forKey: key)
        #expect(testAppState(store: store).mode == .background, "\(key)")
    }
}

/// A dry run did nothing, so its steps never say that it did.
@Test func dryRunStepsReadAsPlans() {
    let lines = ["click 712 116": "Would click", "type \"Jev\"": "Would type \"Jev\"", "press cmd+space": "Would press cmd+space",
                 "open Safari": "Would open Safari", "wait 500": "Wait 500 ms", "done \"Found it\"": "Planned: Found it", "say \"Hi\"": "Said \"Hi\""]
    for (line, words) in lines { #expect(Step.words(for: line, planned: true) == words) }
    #expect(Step.words(for: "click 712 116") == "Clicked")
}

/// The saved step follows the mode its command ran in.
@MainActor
@Test func aFinishedCommandIsSavedAsPlannedOrDone() throws {
    let suite = "skynet.tests.steps.\(UUID().uuidString)"
    let store = try #require(UserDefaults(suiteName: suite))
    defer { store.removePersistentDomain(forName: suite) }
    let s = testAppState(store: store)
    s.taskUpdated(TaskUpdated(taskID: "1", state: "active", title: "a task"))
    s.commandDone(WireCommand(cmdID: "c1", line: "click 1 2", mode: "dry-run"), ExecOutcome(ok: true, via: "dry-run"))
    s.commandDone(WireCommand(cmdID: "c2", line: "click 1 2", mode: "background"), ExecOutcome(ok: true, via: "ax-press"))
    let steps = try #require(s.tasks.first).steps
    #expect(steps.map(\.text) == ["Would click", "Clicked"])
    #expect(steps.map(\.spokenStatus) == ["planned", "done"])
}

/// Taking Drive back never leaves the person in an acting mode they did not pick.
@MainActor
@Test func turningDriveOffFallsBackToDryRun() throws {
    let suite = "skynet.tests.drive.\(UUID().uuidString)"
    let store = try #require(UserDefaults(suiteName: suite))
    defer { store.removePersistentDomain(forName: suite) }
    let s = testAppState(store: store)
    s.driveConsent = true
    s.mode = .drive
    s.driveConsent = false
    #expect(s.mode == .dryRun && store.string(forKey: "mode") == "dry-run")
}

/// Another mode picked while the setup's dry run is going ends that dry run;
/// later sessions run in the picked mode.
@MainActor
@Test func pickingAModeDuringTheSetupsDryRunAppliesIt() {
    let state = onboardingState()
    state.autoStartBrain = true
    state.brainURL = "ws://127.0.0.1:8765/v1/session"
    state.ensureBrain = { _, _ in }  // still starting: nothing connects
    state.runInstantDemo()
    #expect(state.demo == .running && state.effectiveMode == .dryRun)
    state.session = ClientSession(config: SessionConfig())  // as once the brain is up
    state.mode = .background
    #expect(state.session == nil && state.forcedMode == nil && state.effectiveMode == .background)
    #expect(state.demo == .failed("Stopped: you picked another mode.") && state.pendingText.isEmpty)
}

/// A choice that is saved and cannot be understood never becomes a less
/// private or less careful one than the user may have picked.
@MainActor
@Test func savedChoicesThatCannotBeUnderstoodFallBackToTheCarefulOne() throws {
    let suite = "skynet.tests.careful.\(UUID().uuidString)"
    let store = try #require(UserDefaults(suiteName: suite))
    defer { store.removePersistentDomain(forName: suite) }
    let fresh = testAppState(store: store)
    #expect(fresh.mode == .dryRun && fresh.captureMode == .screen && fresh.pointerTolerance == .standard)
    #expect(!fresh.voiceLocal && fresh.speechModel.isEmpty && fresh.companion.memoryEnabled)
    #expect(fresh.savedDataNotice == nil)

    for key in ["mode", "captureMode", "pointerTolerance", "speechModel", "voiceLocal", "voiceOn", "voiceEngine", "confirmRisky"] {
        store.set("from-a-newer-build", forKey: key)
    }
    store.set(Data("not json".utf8), forKey: CompanionSettings.defaultsKey)
    let s = testAppState(store: store)
    #expect(s.mode == .dryRun && s.captureMode == .app && s.pointerTolerance == .sensitive)
    #expect(s.voiceLocal && s.speechModel == LocalSpeechModel.defaultID)
    #expect(!s.voiceOn && s.voiceEngine == .system && s.confirmRisky)
    #expect(!s.companion.memoryEnabled)
    // Said once, with what is used now and never the saved value.
    #expect(s.savedDataNotice == "SkyNet could not understand these saved settings, so it plays safe: "
        + "Shortcuts and microphone (now the defaults), Memory (now off), Mode (now Dry run), "
        + "Screen sharing (now Private mode: one app), Speech model (now Parakeet v3), Voice stays on this Mac (now on), "
        + "Voice engine (now on this Mac), Pointer tolerance (now Sensitive). Choose again to change them.")
    s.dismissSavedDataNotice()
    s.taskUpdated(TaskUpdated(taskID: "1", state: "done", title: "a task"))
    #expect(s.savedDataNotice == nil)
    #expect(testAppState(store: store).savedDataNotice == nil)  // nor at the next launch
    store.set("guide", forKey: "mode")
    #expect(testAppState(store: store).savedDataNotice == nil)
    store.set("from-a-newer-build", forKey: "mode")  // it was fine in between: said again, alone
    #expect(testAppState(store: store).savedDataNotice?.contains("safe: Mode (now Dry run). Choose") == true)

    store.set("", forKey: "speechModel")  // the cloud, picked by the user
    store.set(false, forKey: "voiceLocal")
    store.set("guide", forKey: "mode")
    let chosen = testAppState(store: store)
    #expect(chosen.speechModel.isEmpty && !chosen.voiceLocal && chosen.mode == .guide)
}

/// Another change saves over a setting that was not understood before the
/// person has seen the card: it is still said, until dismissed.
@MainActor
@Test func aSettingThatFellBackIsSaidUntilDismissed() throws {
    let suite = "skynet.tests.unseen.\(UUID().uuidString)"
    let store = try #require(UserDefaults(suiteName: suite))
    defer { store.removePersistentDomain(forName: suite) }
    store.set("from-a-newer-build", forKey: "mode")
    #expect(testAppState(store: store).savedDataNotice?.contains("Mode (now Dry run)") == true)
    store.set("dry-run", forKey: "mode")
    store.set("from-a-newer-build", forKey: "captureMode")
    let s = testAppState(store: store)
    #expect(s.savedDataNotice?.contains("Screen sharing (now Private mode: one app)") == true)
    #expect(s.savedDataNotice?.contains("At an earlier start SkyNet could not understand these saved settings and played safe: Mode.") == true)
    s.dismissSavedDataNotice()
    #expect(testAppState(store: store).savedDataNotice == nil)
}
