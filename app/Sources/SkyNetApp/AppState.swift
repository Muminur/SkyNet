import AppKit
import AVFoundation
import Combine
import SkyNetClient
import SkyNetCore
import Security

/// One executed line and its six clocks (ms), for the popover and History.
struct Step: Identifiable, Codable, Equatable {
    enum Status: String, Codable { case done, active, waiting, todo, failed }
    var id: String  // cmd_id
    var line: String
    var text: String  // plain words: "Typed \"Jev\""
    var status: Status
    var ok = true
    var via = ""
    var see: Double?, send: Double?, think: Double?, act: Double?, app: Double?, check: Double?
    var waitedMs: Double?  // confirmation wait inside Act
    /// The status in words for VoiceOver: a dry run's action was planned, not done.
    var spokenStatus: String { status == .done && via == "dry-run" ? "planned" : status.rawValue }
    var totalMs: Double { [see, send, think, act, app, check].compactMap { $0 }.reduce(0, +) }
}

struct TaskRecord: Identifiable, Codable, Equatable {
    /// A UUID the app assigns when it first sees the task. Older history.json
    /// records kept the brain's task id here; they still load.
    var id: String
    /// "<brain session>/<task id>": the brain numbers tasks from 1 in every
    /// session, so the raw task id is not unique. Nil in older records.
    var run: String?
    var title: String
    var state: String  // active | queued | done | stopped
    var started: Date
    var ended: Date?
    var mode: String
    var notes: [String] = []
    var steps: [Step] = []
    var duration: Double { (ended ?? Date()).timeIntervalSince(started) }
    var landed: Bool { state == "done" }
}

/// A request waiting for the brain. A string literal is a typed request.
struct PendingText: Equatable, ExpressibleByStringLiteral {
    var text: String
    var replay = false
    init(text: String, replay: Bool = false) {
        self.text = text
        self.replay = replay
    }
    init(stringLiteral value: String) { self.init(text: value) }
}

/// History bookkeeping: brain events land on the record of their own run.
enum TaskBook {
    static func run(session: String?, task: String) -> String { "\(session ?? "")/\(task)" }

    /// Applies a task update; a task first seen gets a new record (fresh
    /// UUID, start time and mode) even when an older run had the same task id.
    static func update(_ t: TaskUpdated, session: String?, mode: String, in tasks: inout [TaskRecord], now: Date = Date()) {
        let key = run(session: session, task: t.task_id)
        if let i = tasks.firstIndex(where: { $0.run == key }) {
            tasks[i].state = t.state
            tasks[i].title = t.title
            if let n = t.notes { tasks[i].notes = n }
            if t.state == "done" || t.state == "stopped" { tasks[i].ended = tasks[i].ended ?? now }
        } else {
            let ended: Date? = t.state == "done" || t.state == "stopped" ? now : nil
            tasks.insert(TaskRecord(id: UUID().uuidString, run: key, title: t.title, state: t.state, started: now, ended: ended,
                                    mode: mode, notes: t.notes ?? []), at: 0)
        }
        tasks = retainingHistory(tasks, session: session)
    }

    /// Keep the newest 200 finished records and this session's unfinished
    /// runs. An unfinished record of an earlier session (the app or the brain
    /// quit mid-task) never finishes, so it counts toward the 200 like a
    /// finished one instead of staying forever.
    static func retainingHistory(_ tasks: [TaskRecord], session: String?) -> [TaskRecord] {
        let prefix = run(session: session, task: "")
        var kept = 0
        return tasks.filter { task in
            if task.state == "active" || task.state == "queued", task.run?.hasPrefix(prefix) ?? false { return true }
            kept += 1
            return kept <= 200
        }
    }

    /// Older records have the brain's task id, which many tasks share.
    static func key(_ t: TaskRecord) -> String { "\(t.id)|\(t.started.timeIntervalSinceReferenceDate)" }

    /// `tasks` with what history.json holds, newest first: the file could not
    /// be read until now, or another program changed it. Of a task in both,
    /// this session's own record stays, else the one that got further.
    static func merged(_ tasks: [TaskRecord], older held: [TaskRecord], session: String?) -> [TaskRecord] {
        let prefix = run(session: session, task: "")
        let places = Dictionary(tasks.enumerated().map { (key($1), $0) }, uniquingKeysWith: { first, _ in first })
        func got(_ t: TaskRecord) -> (Int, Int) { (t.ended == nil ? 0 : 1, t.steps.count) }
        var all = tasks
        for t in held {
            guard let i = places[key(t)] else {
                all.append(t)
                continue
            }
            let own = all[i].run?.hasPrefix(prefix) ?? false
            if !own, got(t) > got(all[i]) { all[i] = t }
        }
        let newestFirst = all.enumerated().sorted { ($1.element.started, $0.offset) < ($0.element.started, $1.offset) }
        return retainingHistory(newestFirst.map(\.element), session: session)
    }

    /// The active task of this session (never a stale record from history).
    static func activeIndex(session: String?, in tasks: [TaskRecord]) -> Int? {
        let prefix = run(session: session, task: "")
        return tasks.firstIndex { $0.state == "active" && ($0.run?.hasPrefix(prefix) ?? false) }
    }

    /// Records a finished command as a step of the active task, matching
    /// command ids within that record only.
    static func record(_ step: Step, session: String?, in tasks: inout [TaskRecord]) {
        guard let i = activeIndex(session: session, in: tasks) else { return }
        if let j = tasks[i].steps.firstIndex(where: { $0.id == step.id }) { tasks[i].steps[j] = step } else { tasks[i].steps.append(step) }
    }

    /// The step a clock report belongs to: command ids restart with each
    /// brain session, so only this session's records are searched.
    static func stepIndex(cmd: String, session: String?, in tasks: [TaskRecord]) -> (Int, Int)? {
        let prefix = run(session: session, task: "")
        for i in tasks.indices where tasks[i].run?.hasPrefix(prefix) ?? false {
            if let j = tasks[i].steps.firstIndex(where: { $0.id == cmd }) { return (i, j) }
        }
        return nil
    }
}

enum ConnectionStatus: Equatable { case off, connecting, connected, unreachable(String) }

/// The brain uses Listening between tasks even when the client microphone is closed.
struct MenuBarActivity {
    let label: BuddyState
    let microphoneOpen: Bool

    var displayLabel: BuddyState {
        guard label == .idle || label == .listening else { return label }
        return microphoneOpen ? .listening : .idle
    }

    var isActive: Bool {
        microphoneOpen || label == .thinking || label == .working || label == .waiting
    }
}

/// App-wide state. Settings persist in UserDefaults, history in Application
/// Support, API keys in the Keychain (never in files).
final class AppState: ObservableObject {
    /// Where settings persist. `--self-test` swaps in a throwaway suite before
    /// `shared` is first touched, so a test never changes the user's settings.
    /// Only the app's entry points set it. Tests pass their own store to
    /// `init(store:)` instead: tests run in parallel, and one that swapped this
    /// global changed the settings another test's AppState read.
    static var store = UserDefaults.standard
    /// Where task memory lives; `--self-test` points it at its own folder.
    static var memoryDirectory = MemoryStore.defaultDirectory
    static let shared = AppState(memory: MemoryStore(directory: memoryDirectory), history: HistoryStore())

    @Published var mode: InputMode {
        didSet {
            defaults.set(mode.rawValue, forKey: "mode")
            if mode != oldValue, let active = session {
                active.close()
                session = nil
                status = .off
                // The setup's dry run went with it: from now on the picked mode applies.
                if demo == .running { failPending("Stopped: you picked another mode.") }
                // Live sends no request that would reconnect: without a new
                // session its open mic would stream to nothing.
                if live { connect() }
            }
        }
    }
    @Published var brainURL: String { didSet { defaults.set(brainURL, forKey: "brainURL") } }
    @Published var provider: String { didSet { defaults.set(provider, forKey: "provider") } }
    @Published var model: String { didSet { defaults.set(model, forKey: "model") } }
    @Published var driveConsent: Bool { didSet { defaults.set(driveConsent, forKey: "driveConsent"); if !driveConsent && mode == .drive { mode = .dryRun } } }
    /// Ask before sending, deleting, paying or entering credentials (default
    /// on). Off: SkyNet never asks. Sent to the brain in session.create.
    @Published var confirmRisky: Bool { didSet { defaults.set(confirmRisky, forKey: "confirmRisky"); captureChanged(oldValue != confirmRisky) } }
    @Published var countdown: Int {
        didSet {
            let clamped = min(10, max(1, countdown))
            if clamped != countdown {
                countdown = clamped
                return
            }
            defaults.set(countdown, forKey: "countdown")
            session?.confirmCountdown = Double(countdown)
        }
    }
    @Published var showBuddy: Bool { didSet { defaults.set(showBuddy, forKey: "showBuddy"); overlay.model.visible = showBuddy } }
    @Published var followCursor: Bool { didSet { defaults.set(followCursor, forKey: "followCursor"); overlay.model.followPointer = followCursor } }
    @Published var speed: Double { didSet { defaults.set(speed, forKey: "speed") } }
    @Published var letModelSeeSkyNet: Bool { didSet { defaults.set(letModelSeeSkyNet, forKey: "seeSkyNet") } }
    /// Drawings (Settings > General): the model may draw on screen, sees its
    /// own drawings in the frames (on by default, so it can check them), and
    /// the companion glides at this speed.
    @Published var drawingOn: Bool {
        didSet { defaults.set(drawingOn, forKey: "drawingOn"); overlay.drawing.store.setPaused(!drawingOn) }
    }
    @Published var drawingsVisible: Bool {
        didSet {
            defaults.set(drawingsVisible, forKey: "drawingsVisible")
            overlay.drawing.setVisibleToModel(drawingsVisible)
            captureChanged(oldValue != drawingsVisible)
        }
    }
    @Published var cursorSpeed: Theme.Buddy.Speed {
        didSet { defaults.set(cursorSpeed.rawValue, forKey: "cursorSpeed"); Theme.Buddy.speed = cursorSpeed }
    }
    @Published var onboarded: Bool { didSet { defaults.set(onboarded, forKey: "onboarded") } }
    /// `screen` (default): the whole display goes to the model. `app`: Private
    /// mode, only `privateApp`'s windows.
    @Published var captureMode: CaptureMode { didSet { defaults.set(captureMode.rawValue, forKey: "captureMode"); captureChanged(oldValue != captureMode) } }
    @Published var privateApp: String { didSet { defaults.set(privateApp, forKey: "privateApp"); captureChanged(oldValue != privateApp && captureMode == .app) } }
    /// The companies the user accepted in the disclosure (what SkyNet
    /// sends, and to whom). Stored as a set, so turning Live on or switching
    /// the model to a company not in it asks again before any frame or audio
    /// goes there.
    @Published var consent: Disclosure.Consent {
        didSet { defaults.set(consent.stored, forKey: "disclosureRecipients") }
    }
    /// Live was asked for, but its company is not accepted yet: the
    /// disclosure names it, and accepting turns Live on.
    @Published var wantsLive = false
    /// Who receives data right now (with the Live model while Live is on or asked for).
    var shownRecipients: [String] { recipients(includeLive: live || wantsLive) }
    /// Accepted, and the acceptance covers everyone who would receive data now.
    /// No frame is sent before this (connect() waits for it).
    var disclosureAccepted: Bool { consent.covers(shownRecipients) }
    /// Set when something wanted to connect before the disclosure was accepted.
    @Published var needsDisclosure = false
    /// Shows the disclosure window (set by the app delegate).
    var showDisclosure: () -> Void = {}

    @Published var autoStartBrain: Bool { didSet { defaults.set(autoStartBrain, forKey: "autoStartBrain") } }
    /// Settings > Startup: check GitHub for a signed newer release once a day.
    /// Off by default: until it is on, or the user clicks "Check for Updates...",
    /// SkyNet makes no update request. It only tells; it never downloads by itself.
    @Published var updateDaily: Bool { didSet { defaults.set(updateDaily, forKey: "updateDailyCheck") } }
    /// Set by the update controller: one line in the popover when the daily check found a release.
    @Published var updateNote: String?
    /// Told after each brain start (updates: two failures in a row offer the previous version).
    var brainHealth: (Bool) -> Void = { _ in }
    /// The popover's "Download…" on the update note (set by the app delegate).
    var openUpdate: () -> Void = {}
    /// "Voice stays on this Mac": speech-to-text on a local Whisper server (README: Voice that stays on your Mac).
    @Published var voiceLocal: Bool { didSet { defaults.set(voiceLocal, forKey: "voiceLocal") } }
    /// Spoken language, ISO 639-1 ("" = detect).
    @Published var voiceLanguage: String { didSet { defaults.set(voiceLanguage, forKey: "voiceLanguage") } }
    /// How much pointer motion counts as "you took control" in Drive.
    @Published var pointerTolerance: PointerTolerance {
        didSet {
            defaults.set(pointerTolerance.rawValue, forKey: "pointerTolerance")
            if pointerTolerance != oldValue, session != nil { connect() }  // the input tap reads it at session start
        }
    }

    // Spoken replies (Settings > Voice). Applied to the next session.
    @Published var voiceOn: Bool { didSet { defaults.set(voiceOn, forKey: "voiceOn"); speechChanged() } }
    @Published var voiceEngine: SpeechSettings.Engine { didSet { defaults.set(voiceEngine.rawValue, forKey: "voiceEngine"); speechChanged() } }
    @Published var voiceName: String { didSet { defaults.set(voiceName, forKey: "voiceName"); speechChanged() } }
    @Published var voiceRate: Double { didSet { defaults.set(voiceRate, forKey: "voiceRate"); speechChanged() } }

    /// The Live model's voice plays only with Speak replies on (opt-in, off by
    /// default) and never in a quiet session.
    var liveVoice: Bool { voiceOn && !quietSessions }

    var speechSettings: SpeechSettings {
        SpeechSettings(enabled: voiceOn, engine: voiceEngine, voice: voiceName.isEmpty ? nil : voiceName, rate: voiceRate)
    }

    /// The running session keeps its engine; swap it for the new settings.
    func speechChanged() {
        session?.speakLive = liveVoice
        session?.setSpeech(speechSettings, key: { KeychainStore.read(account: "OPENAI_API_KEY") })
    }

    /// "Play a test reply" (onboarding and Settings > Voice): one fixed line in
    /// the picked voice. No microphone, no brain. The cloud voice sends only
    /// this line to OpenAI, and only with its key saved; otherwise it plays on this Mac.
    static let testReplyText = "Hi, I'm SkyNet. Hold the talk keys and tell me what to do."
    var testVoice: SpeechEngine?

    func playTestReply(_ text: String = AppState.testReplyText) {
        testVoice?.stop()
        var s = speechSettings
        s.enabled = true
        testVoice = Speech.make(s, openAIKey: { KeychainStore.read(account: "OPENAI_API_KEY") })
        testVoice?.speak(text)
    }

    /// Opens onboarding again (Settings > General). Set by the app delegate.
    var runOnboarding: () -> Void = {}

    /// Shortcuts, microphone and memory (one JSON value in UserDefaults).
    @Published var companion: CompanionSettings {
        didSet {
            companion.save(to: defaults)
            if companion.talk != oldValue.talk || companion.stop != oldValue.stop || companion.open != oldValue.open {
                shortcutsChanged?()
            }
            if companion.memoryEnabled != oldValue.memoryEnabled { sendMemory() }
        }
    }
    /// Set by the app delegate: re-register the global shortcuts.
    var shortcutsChanged: (() -> Void)?
    /// A shortcut another app or macOS already holds, in plain words.
    @Published var shortcutNote: String?
    /// Why the open shortcut does not work on this Mac (set when shortcuts
    /// are registered); nil when it works. Settings and onboarding show it.
    @Published var openShortcutNote: String?
    /// The open shortcut, only when it works on this Mac.
    var workingOpenShortcut: Shortcut? { openShortcutNote == nil ? companion.open : nil }
    /// Set on the launch where a saved ⌃Space was changed to ⌃⇧Space.
    @Published var talkMovedNote: String?
    /// The latest answer SkyNet gave in words (Copy / Insert).
    @Published var answer: String?
    @Published var answerNote: String?
    /// The card holds what went wrong (an error, a lost connection), not an
    /// answer: it says so and offers no Insert.
    @Published var answerIsProblem = false
    /// Trouble with the history or memory file, and saved settings that could
    /// not be understood. Its own card, there until dismissed or no longer
    /// true: an answer or a reconnect never replaces it.
    @Published private(set) var savedDataNotice: String?
    private var settingsNotice: String?
    /// Names of the saved settings that could not be understood at launch.
    private var unknownSettings: [String] = []
    /// Tries the brain again by itself after the connection drops.
    let reconnectPolicy = ReconnectPolicy()
    /// The try in progress after a drop; 0 when connected or not recovering.
    private(set) var reconnectAttempt = 0
    private var reconnectWork: DispatchWorkItem?
    let memory: MemoryStore
    let history: HistoryStore
    let loginItem: LaunchAtLogin
    let microphones: AudioInputListing
    var pasteboard: PasteboardWriting = SystemPasteboard()

    @Published var status: ConnectionStatus = .off
    @Published var label: BuddyState = .idle
    @Published var tasks: [TaskRecord] = []
    @Published var draft = ""
    @Published var listening = false
    @Published var live = false
    @Published var liveDetail: String?
    /// The model that transcribes on this Mac (LocalSpeechModel id); "" = in the cloud.
    @Published var speechModel: String {
        didSet {
            guard speechModel != oldValue else { return }
            defaults.set(speechModel, forKey: "speechModel")
            if !speechModel.isEmpty && live { endLive(notify: true) }
            brainSettingsChanged()
        }
    }
    @Published var liveProvider: String { didSet { defaults.set(liveProvider, forKey: "liveProvider") } }
    /// One line about the brain: who runs it, or what went wrong, in plain words.
    @Published var brainNote: String?
    /// "Use my ChatGPT plan": is the user's Codex CLI there and signed in (category only).
    @Published var chatgptSignIn: ChatGPTPlan.SignIn = .unchecked
    /// Onboarding's "Signed in on this Mac": each agent CLI's own status check (category only).
    @Published var agentAccounts: [AgentCLI: AgentAccount] = [:]
    /// The onboarding page a first run left off on (`OnboardingStep.key`), so a
    /// relaunch (macOS asks to quit and reopen after Screen Recording) resumes there.
    var onboardingResumeStep: String? {
        get { defaults.string(forKey: "onboardingStep") }
        set { defaults.set(newValue, forKey: "onboardingStep") }
    }
    /// The first-run dry run: nil = not run, else what happened.
    @Published var demo: DemoState = .idle

    enum DemoState: Equatable { case idle, running, done(planned: Int, said: String), failed(String) }

    let defaults: UserDefaults
    let overlay = OverlayController()
    let brain = BrainProcess()
    /// Keychain read for the brain we start; `--self-test` reads nothing.
    var brainKeys: ([String]) -> [String: String] = { KeychainStore.keys(for: $0) }
    /// Is a key saved for this account (existence only); `--shot` answers without the Keychain.
    var keyIsSaved: (String) -> Bool = { AppState.keyPresence.has($0) }
    /// Remembered for a few seconds: the popover's model card asks on every redraw.
    static let keyPresence = KeyPresence(lookup: { KeychainStore.has(account: $0) })
    /// `--self-test` sessions: no screen capture (plain gray frames instead),
    /// no input tap, no Drop flight and no voice, so its dry run asks for no
    /// permission, records nothing, draws nothing on screen and stays silent.
    var quietSessions = false
    var pendingText: [PendingText] = []
    var forcedMode: InputMode?
    var session: ClientSession?
    let mic = MicStreamer()
    var audioSeq: UInt32 = 0
    private let heard = HeardAudio()
    var confirmStarted: [String: Date] = [:]
    /// The brain session task and command ids belong to (set on connect).
    var brainSession: String?

    /// A saved choice: `absent` when there is none, `unknown` (the most careful
    /// one, then added to `fallbacks`) when it is there and cannot be understood.
    static func saved<T: RawRepresentable>(_ key: String, in d: UserDefaults, absent: T, unknown: T, as fallback: SettingFallback,
                                           fallbacks: inout [SettingFallback]) -> T where T.RawValue == String {
        guard let raw = d.object(forKey: key) else { return absent }
        if let text = raw as? String, let value = T(rawValue: text) { return value }
        fallbacks.append(fallback)
        return unknown
    }

    /// The model that transcribes on this Mac, "" for the cloud. A saved one
    /// that this build does not know never turns into the cloud.
    static func savedSpeechModel(in d: UserDefaults, fallbacks: inout [SettingFallback]) -> String {
        guard let raw = d.object(forKey: "speechModel") else { return "" }
        if let id = raw as? String, id.isEmpty { return "" }
        if let known = LocalSpeechModel.named(raw as? String) { return known.id }
        fallbacks.append(.init(name: "Speech model", now: LocalSpeechModel.named(LocalSpeechModel.defaultID)?.name ?? "on this Mac"))
        return LocalSpeechModel.defaultID
    }

    /// `store`: where settings persist (default: `AppState.store`, read once here).
    /// `memory` and `history` have no default, so no test opens the user's by accident.
    init(store: UserDefaults = AppState.store, memory: MemoryStore, history: HistoryStore,
         loginItem: LaunchAtLogin = LaunchAtLogin(), microphones: AudioInputListing = CoreAudioInputs()) {
        self.defaults = store
        self.memory = memory
        self.history = history
        self.loginItem = loginItem
        self.microphones = microphones
        let d = store
        var fallbacks = CompanionSettings.fallbacks(in: d)  // before load, which may save
        // Not ⌃Space on a Mac where macOS switches the input source on it: the
        // default, and a saved ⌃Space once (the popover says so). Sample and
        // self-test settings keep the plain default.
        var talkMoved = false
        if d === UserDefaults.standard {
            let loaded = CompanionSettings.load(from: d, symbolicHotKeys: AppState.symbolicHotKeys,
                                                keyboardSources: AppState.keyboardSources)
            companion = loaded.settings
            talkMoved = loaded.moved
        } else {
            companion = CompanionSettings.load(from: d)
        }
        // A new install starts in Dry-run and stays there until the person picks
        // another mode. Older builds started in Background and saved the mode
        // only on a change: whoever used one without a change (finished setup, or
        // accepted what is shared and closed setup) keeps Background. Written
        // now: later a new install would look like an old one.
        if d.object(forKey: "mode") == nil {
            let used = d.bool(forKey: "onboarded") || d.object(forKey: "disclosureRecipients") != nil
                || d.bool(forKey: "disclosureAccepted")
            let first: InputMode = used ? .background : .dryRun
            d.set(first.rawValue, forKey: "mode")
        }
        mode = AppState.saved("mode", in: d, absent: .dryRun, unknown: .dryRun, as: .init(name: "Mode", now: "Dry run"), fallbacks: &fallbacks)
        brainURL = d.string(forKey: "brainURL") ?? SkyNet.defaultBrainURL
        provider = d.string(forKey: "provider") ?? "OpenAI"
        model = d.string(forKey: "model") ?? "gpt-6-luna"
        driveConsent = d.bool(forKey: "driveConsent")
        confirmRisky = d.object(forKey: "confirmRisky") as? Bool ?? true
        let storedCountdown = d.object(forKey: "countdown") as? Int ?? 3
        countdown = min(10, max(1, storedCountdown))
        showBuddy = d.object(forKey: "showBuddy") as? Bool ?? true
        followCursor = d.object(forKey: "followCursor") as? Bool ?? true
        speed = d.object(forKey: "speed") as? Double ?? 0.5
        letModelSeeSkyNet = d.bool(forKey: "seeSkyNet")
        drawingOn = d.object(forKey: "drawingOn") as? Bool ?? true
        drawingsVisible = d.object(forKey: "drawingsVisible") as? Bool ?? true
        cursorSpeed = Theme.Buddy.Speed(rawValue: d.string(forKey: "cursorSpeed") ?? "") ?? .normal
        onboarded = d.bool(forKey: "onboarded")
        captureMode = AppState.saved("captureMode", in: d, absent: .defaultMode, unknown: .app,
                                     as: .init(name: "Screen sharing", now: "Private mode: one app"), fallbacks: &fallbacks)
        privateApp = d.string(forKey: "privateApp") ?? ""
        consent = Disclosure.Consent()
        speechModel = AppState.savedSpeechModel(in: d, fallbacks: &fallbacks)
        liveProvider = LiveProviders.forApp(d.string(forKey: "liveProvider"))
        autoStartBrain = d.object(forKey: "autoStartBrain") as? Bool ?? true
        updateDaily = d.bool(forKey: "updateDailyCheck")  // off unless turned on
        let savedLocal = d.object(forKey: "voiceLocal")
        voiceLocal = savedLocal.map { $0 as? Bool ?? true } ?? false
        if savedLocal != nil, !(savedLocal is Bool) { fallbacks.append(.init(name: "Voice stays on this Mac", now: "on")) }
        voiceLanguage = d.string(forKey: "voiceLanguage") ?? ""
        // Answers are written on screen; speaking them is opt-in (off until turned on).
        voiceOn = d.object(forKey: "voiceOn") as? Bool ?? false
        voiceEngine = AppState.saved("voiceEngine", in: d, absent: .system, unknown: .system,  // cloud is opt-in
                                     as: .init(name: "Voice engine", now: "on this Mac"), fallbacks: &fallbacks)
        voiceName = d.string(forKey: "voiceName") ?? ""
        voiceRate = d.object(forKey: "voiceRate") as? Double ?? 0.5
        pointerTolerance = AppState.saved("pointerTolerance", in: d, absent: .standard, unknown: .sensitive,
                                          as: .init(name: "Pointer tolerance", now: PointerTolerance.sensitive.title), fallbacks: &fallbacks)
        tasks = history.load()
        // Before the set existed a plain flag was stored. An old `true`
        // counts as accepted for the current recipients (Live off): turning
        // Live on, or a new company, asks again.
        consent = Disclosure.Consent.load(stored: d.stringArray(forKey: "disclosureRecipients"),
                                          legacyAccepted: d.bool(forKey: "disclosureAccepted"),
                                          legacyRecipients: { self.recipients(includeLive: false) })
        if d.object(forKey: "disclosureAccepted") != nil {
            d.set(consent.stored, forKey: "disclosureRecipients")
            d.removeObject(forKey: "disclosureAccepted")
        }
        if talkMoved { talkMovedNote = SystemShortcuts.movedNote() }
        Theme.Buddy.speed = cursorSpeed  // didSet does not run in init
        overlay.drawing.setVisibleToModel(drawingsVisible)
        if !drawingOn { overlay.drawing.store.setPaused(true) }
        // The saved values stay until the person picks others, so what was
        // dismissed is remembered: not said again at every launch.
        unknownSettings = fallbacks.map(\.name)
        let told = d.stringArray(forKey: "unknownSettingsTold") ?? []
        let new = fallbacks.filter { !told.contains($0.name) }
        // Understood again (another change saved over it) before the person
        // dismissed the card: still said, without what is used now.
        let earlier = (d.stringArray(forKey: "unknownSettingsUnseen") ?? []).filter { !unknownSettings.contains($0) }
        let lines = [SettingFallback.notice(new), SettingFallback.earlierNotice(earlier)].compactMap { $0 }
        settingsNotice = lines.isEmpty ? nil : lines.joined(separator: "\n")
        if settingsNotice != nil { d.set(new.map(\.name) + earlier, forKey: "unknownSettingsUnseen") }
        if !told.isEmpty { d.set(told.filter { unknownSettings.contains($0) }, forKey: "unknownSettingsTold") }
        if !unknownSettings.isEmpty {
            NSLog("SkyNet: saved settings not understood, careful choice used: %@", unknownSettings.joined(separator: ", "))
        }
        tellAboutFiles()
    }

    /// macOS's own shortcut table and enabled keyboards (read-only preferences).
    static var symbolicHotKeys: [String: Any]? {
        UserDefaults(suiteName: "com.apple.symbolichotkeys")?.dictionary(forKey: "AppleSymbolicHotKeys")
    }
    static var keyboardSources: Int {
        SystemShortcuts.keyboardSources(
            UserDefaults(suiteName: "com.apple.HIToolbox")?.array(forKey: "AppleEnabledInputSources") as? [[String: Any]])
    }

    var providerSpec: String { BrainLaunch.spec(provider: provider, model: model) }

    /// Voice flags for the brain we start (a brain someone else runs keeps its own).
    /// The voice is set to stay on this Mac: the Whisper server or a speech
    /// model downloaded in Settings > Voice. Live, which streams the mic, stays off.
    var voiceKeptLocal: Bool { voiceLocal || !speechModel.isEmpty }
    var brainArguments: [String] { BrainLaunch.Voice(local: voiceLocal, language: voiceLanguage, model: speechModel).serveArguments }

    /// What the connected brain says about its speech-to-text
    /// (`session.created.voice_local`); nil before it says so or for an older brain.
    @Published var brainReportsVoiceLocal: Bool?

    /// True only when the connected brain reported that the voice stays on
    /// this Mac: what the disclosure says, and what drops the Live model's
    /// company from the recipients. The setting alone never counts.
    var voiceStaysLocal: Bool { BrainLaunch.Voice.staysLocal(brainReported: brainReportsVoiceLocal) }

    /// "Voice stays on this Mac" turned on or off: Live streams the microphone
    /// to its model, so turning it on ends Live; then restart our brain.
    func setVoiceLocal(_ on: Bool) {
        voiceLocal = on
        if on && live { endLive(notify: true) }
        brainSettingsChanged()
    }

    // MARK: - What leaves the Mac

    /// Who receives data: the model's company, the Live model's (only while
    /// Live is on), and OpenAI when its key is saved (speech-to-text and the
    /// safety check).
    func recipients(includeLive: Bool) -> [String] {
        Disclosure.recipients(provider: provider, model: model, liveProvider: includeLive ? LiveProviders.forApp(liveProvider) : nil,
                              openAIKey: KeychainStore.has(account: "OPENAI_API_KEY"), localBaseURL: localBaseURL,
                              voiceLocal: voiceStaysLocal)
    }

    /// Where the Local (Ollama) model runs, as the brain will read it.
    var localBaseURL: String? { brainBaseURL(vendor: "ollama") }

    /// A vendor's custom base URL as the brain will read it (environment, then
    /// its config file); nil for the company's own API. The onboarding key
    /// check sends the key there, as the brain will.
    func brainBaseURL(vendor: String) -> String? {
        let config = FileManager.default.homeDirectoryForCurrentUser.appendingPathComponent(".config/skynet/config.toml")
        return Disclosure.baseURL(vendor: vendor, env: ProcessInfo.processInfo.environment,
                                  configText: try? String(contentsOf: config, encoding: .utf8))
    }

    /// Who receives per-app notes (the planner only), named like the disclosure.
    var notesRecipient: String? {
        Disclosure.notesRecipient(provider: provider, model: model, localBaseURL: localBaseURL)
    }

    var disclosureText: String {
        Disclosure.firstRun(recipients: shownRecipients, voiceLocal: voiceStaysLocal, memoryOn: companion.memoryEnabled)
    }

    /// The app Private mode shares, nil when none is picked.
    var sharedApp: String? { privateApp.isEmpty ? nil : privateApp }

    var menuBarActivity: MenuBarActivity {
        MenuBarActivity(label: status == .connected ? label : .idle, microphoneOpen: listening || live)
    }

    /// Connected, but the screen is not captured: the user stopped it, or it
    /// failed. With no app picked in Private mode, the usual lines say that.
    var screenNotShared: Bool { sharingStopped || (captureDown && !(captureMode == .app && sharedApp == nil)) }

    /// The streaming indicator line, while connected: what is sent now.
    var sendingText: String { screenNotShared ? Disclosure.sharingOff : sharingPlan }

    /// What sharing sends, and to whom, for the pages that ask for it.
    var sharingPlan: String {
        Disclosure.indicator(capture: captureMode, targetApp: sharedApp, recipients: recipients(includeLive: live),
                             active: menuBarActivity.isActive, voiceLocal: voiceStaysLocal)
    }

    /// Apps Private mode can share: running apps with a Dock icon, not SkyNet.
    static func shareableApps() -> [String] {
        let own = ProcessInfo.processInfo.processIdentifier
        let names = NSWorkspace.shared.runningApplications
            .filter { $0.activationPolicy == .regular && $0.processIdentifier != own }
            .compactMap(\.localizedName)
        return Array(Set(names)).sorted { $0.localizedCaseInsensitiveCompare($1) == .orderedAscending }
    }

    /// A capture change takes effect on a fresh session.
    func captureChanged(_ changed: Bool) {
        guard changed, session != nil else { return }
        connect()
    }

    func acceptDisclosure() {
        let wanted = needsDisclosure  // something tried to connect before
        let liveWanted = wantsLive
        consent.accept(shownRecipients)
        needsDisclosure = false
        wantsLive = false
        // An open session shares again too: nothing below would restart it.
        if sharingStopped { if session == nil { sharingStopped = false } else { shareAgain() } }
        if liveWanted {
            setLive(true)  // connects too when needed
        } else if wanted || !pendingText.isEmpty || demo == .running {
            connect()
        }
    }

    /// Shown under the disclosure when it comes back: the companies added
    /// since the user last agreed (nil on the first run).
    var disclosureNewLine: String? {
        consent.accepted == nil ? nil : Disclosure.newRecipientsLine(consent.unaccepted(shownRecipients))
    }

    var menuBarTitle: String {
        if screenNotShared { return Disclosure.sharingOffTitle }
        return Disclosure.menuBarTitle(capture: captureMode, targetApp: sharedApp, recipients: recipients(includeLive: live),
                                       active: menuBarActivity.isActive)
    }

    /// What the session gets: Demo forces dry run whatever the mode switch says.
    var effectiveMode: InputMode {
        BrainLaunch.effectiveMode(requested: forcedMode ?? mode, provider: provider, driveConsent: driveConsent)
    }

    /// Keychain accounts handed to the brain we start, as environment variables
    /// of that process only: the selected provider's, the Live model's, and
    /// OpenAI's (speech-to-text, safety checker). Read only for our own brain.
    var keyAccountsForBrain: [String] {
        BrainLaunch.brainKeyAccounts(provider: provider, liveProvider: LiveProviders.forApp(liveProvider))
    }

    /// What to say when the app uses a brain it did not start.
    var externalBrainNote: String {
        let account = BrainLaunch.provider(named: provider).keyAccount
        return BrainLaunch.externalBrainNote(brainURL: brainURL, provider: provider,
                                             keySaved: account.map { KeychainStore.has(account: $0) } ?? false)
    }

    /// Plain-words check before a real run: does the picked provider have a key?
    var missingKey: String? {
        let p = BrainLaunch.provider(named: provider)
        guard let account = p.keyAccount, !KeychainStore.has(account: account) else { return nil }
        return "\(p.name) needs a key. Paste it in Settings > Models."
    }

    /// The task that runs here, never one an earlier session or another Mac left open.
    var current: TaskRecord? { TaskBook.activeIndex(session: brainSession, in: tasks).map { tasks[$0] } }
    var recent: [TaskRecord] { Array(tasks.filter { $0.state != "active" }.prefix(3)) }

    // MARK: - Session

    private var connectionAttempt = UUID()

    /// The user, or macOS, stopped the screen sharing. Kept here, not in a
    /// session: no reconnect may share again. Only the user does, with "Share
    /// again", by accepting what is shared, or by starting a dry run. In
    /// memory only: opening SkyNet anew shares again.
    @Published private(set) var sharingStopped = false {
        // The companion keeps saying so: the brain's "Paused" comes right after.
        didSet { overlay.model.standing = sharingStopped ? ClientSession.sharingStoppedMessage : nil }
    }

    /// The open session captures nothing now, for whatever reason.
    @Published private(set) var captureDown = false

    /// Asked for something while the sharing is off: nothing is sent, as the
    /// brain would plan on the last picture it got.
    private func sayShareFirst() { overlay.model.showError(ClientSession.sharingStoppedMessage) }

    /// Opens the microphone; tests replace it.
    lazy var startMicrophone: () throws -> Void = { [unowned self] in try self.mic.start() }

    /// "Share again" in the popover.
    func shareAgain() {
        sharingStopped = false
        if let session, status == .connected { session.shareAgain() } else { connect() }
    }

    /// Start the local brain if needed (and allowed), then open the session.
    func connect() {
        reconnectWork?.cancel()  // a connect now replaces a scheduled retry
        reconnectWork = nil
        let attempt = UUID()
        connectionAttempt = attempt
        session?.close()
        session = nil
        captureDown = false
        brainReportsVoiceLocal = nil  // the next brain says for itself
        // Nothing is captured or sent before the user accepted the disclosure.
        guard disclosureAccepted else {
            status = .off
            needsDisclosure = true
            showDisclosure()
            return
        }
        guard let url = BrainLaunch.sessionURL(brainURL) else {
            let why = "Enter a valid ws:// or wss:// address in Settings > Brain."
            status = .unreachable(why)
            brainNote = why
            failPending(why)
            endLiveWithoutSession()
            return
        }
        status = .connecting
        guard autoStartBrain, BrainLaunch.localEndpoint(url.absoluteString) != nil else {
            brainNote = brain.running ? nil : externalBrainNote  // keys are never pushed to a brain we did not start
            openSession(at: url)
            return
        }
        brainNote = brain.running ? nil : "Starting the brain"
        ensureBrain(url.absoluteString) { [weak self] outcome in
            // A newer connect() owns the session now; this completion is stale.
            guard let self, self.connectionAttempt == attempt else { return }
            if case .failed = outcome { self.brainHealth(false) } else if outcome == .started { self.brainHealth(true) }
            switch outcome {
            case .started:
                self.brainNote = nil
                self.openSession(at: url)
            case .alreadyRunning:
                self.brainNote = self.brain.running ? nil : self.externalBrainNote
                self.openSession(at: url)
            case .failed(let why):
                self.brainNote = why
                self.status = .unreachable(why)
                self.failPending(why)
                self.endLiveWithoutSession()
                if self.reconnectAttempt > 0 { self.recover(after: why) }  // a retry that failed: the next one
            }
        }
    }

    /// Starts the brain we own (or finds one running), then calls `done` on
    /// the main queue; replaced in tests so no real brain starts.
    lazy var ensureBrain: (String, @escaping (BrainProcess.Outcome) -> Void) -> Void = { [unowned self] url, done in
        let accounts = self.keyAccountsForBrain
        let read = self.brainKeys
        self.brain.ensure(brainURL: url, providerSpec: self.providerSpec, arguments: self.brainArguments,
                          keys: { read(accounts) }, done: done)
    }

    /// No session can open (the brain did not start, for example after a
    /// mode change reconnected Live): Live turns off and closes the mic
    /// instead of showing Listening with audio going nowhere.
    private func endLiveWithoutSession() {
        guard live else { return }
        endLive(notify: false)
        overlay.model.showError("No brain to talk to: Live is off")
    }

    /// A key or the model changed: restart the brain we started so it picks them up.
    func brainSettingsChanged() {
        switch BrainLaunch.settingsChange(brainRunning: brain.running, sessionOpen: session != nil) {
        case .nothing:
            return
        case .reconnect:
            connect()  // re-apply the effective mode (Demo = dry run)
        case .restart:
            DispatchQueue.global().async { [self] in
                brain.stop()
                DispatchQueue.main.async { self.connect() }
            }
        }
    }

    /// Applies a provider or model change; replaced in tests to count calls.
    lazy var applyBrainSettings: () -> Void = { [unowned self] in self.brainSettingsChanged() }

    /// Onboarding's model cards. On Run onboarding again while connected, the
    /// running brain and session switch to the new model at once, so frames
    /// never keep going to the old company while the menu bar names the new
    /// one; on a first run nothing is connected yet and nothing else happens.
    /// ChatGPT plan restarts through `setUseChatGPTPlan`.
    func chooseModel(_ name: String) {
        if name == ChatGPTPlan.providerName { setUseChatGPTPlan(true); return }
        guard provider != name else { return }
        if name == "Demo" {
            useDemoModel()
        } else {
            provider = name
            model = BrainLaunch.provider(named: name).defaultModel
        }
        applyBrainSettings()
    }

    func failPending(_ why: String) {
        pendingText.removeAll()
        if demo == .running {
            demo = .failed(why)
            forcedMode = nil  // the next session uses the mode the user picked
        }
    }

    func openSession(at url: URL) {
        session?.close()
        let s = ClientSession(config: sessionConfig(for: url), overlay: overlay)
        wire(s)
        status = .connecting
        session = s
        s.start()
    }

    func sessionConfig(for url: URL) -> SessionConfig {
        var cfg = SessionConfig()
        cfg.brainURL = url
        cfg.ownerToken = brain.ownerToken(for: url)  // only the brain this app started
        cfg.mode = effectiveMode
        cfg.driveConsent = driveConsent
        cfg.captureMode = captureMode
        cfg.targetApp = captureMode == .app ? sharedApp : nil  // Private mode: input and capture stay in that app
        cfg.confirmations = confirmRisky
        cfg.confirmCountdown = Double(countdown)
        cfg.captureEnabled = disclosureAccepted && !sharingStopped
        cfg.sharingStopped = sharingStopped
        cfg.pointerTolerance = pointerTolerance
        cfg.capture.includeOwnWindows = letModelSeeSkyNet
        overlay.setVisibleToCapture(letModelSeeSkyNet)
        cfg.drawingsVisible = drawingsVisible
        overlay.drawing.setVisibleToModel(drawingsVisible)
        cfg.speakLive = liveVoice
        cfg.speech = speechSettings
        // Read only when the cloud voice is picked; it stays in this process.
        cfg.speechKey = { KeychainStore.read(account: "OPENAI_API_KEY") }
        if quietSessions {
            cfg.captureEnabled = false
            cfg.blankFrames = true
            cfg.inputTap = false
            cfg.flyToTargets = false
            cfg.speakLive = false
            cfg.speech = nil  // silent: no spoken `say`, no Keychain read for a cloud voice
            cfg.speechKey = { nil }
        }
        return cfg
    }

    /// What the app does with a session's events. Separate from opening it,
    /// so tests can drive a session that never connects anywhere.
    func wire(_ s: ClientSession) {
        s.events.connected = { [weak self, weak s] created in
            guard let self, let s, self.session === s else { return }
            self.status = .connected
            self.brainSession = created.session
            self.brainReportsVoiceLocal = created.voice_local
            self.rememberedTaskIDs.removeAll()
            self.captureDown = !s.capturing && !self.quietSessions
            self.sendMemory()  // before any queued request, so its plan gets it
            if self.sharingStopped, !self.pendingText.isEmpty {
                self.failPending(ClientSession.sharingStoppedMessage)
                self.sayShareFirst()
            }
            let queued = self.pendingText
            self.pendingText.removeAll()
            queued.forEach { self.session?.sendText($0.text, replay: $0.replay) }
            if self.reconnectAttempt > 0 {  // back after a drop: say so
                self.reconnectAttempt = 0
                self.notify(.reconnected, state: .done)
            }
            // A reconnect keeps Live on, unless the voice now stays on this Mac.
            if self.live && !self.voiceKeptLocal && !self.voiceStaysLocal {
                s.startLive(provider: LiveProviders.forApp(self.liveProvider))
            } else if self.live {
                self.endLive(notify: false)
            }
        }
        s.events.disconnected = { [weak self, weak s] why in
            // A session we closed on purpose (reconnect, demo) reports late; ignore it.
            guard let self, let s, self.session === s else { return }
            // Only a connection that was up, or a retry, recovers by itself:
            // a session refused before it opened (Drive without Input
            // Monitoring) would only fail again.
            let lost = self.status == .connected || self.reconnectAttempt > 0
            self.status = .unreachable(why)
            self.failPending(why)
            if self.live { self.endLive(notify: false) }
            if lost { self.recover(after: why) }
        }
        s.events.sharingStopped = { [weak self, weak s] in
            // Also from a session that a reconnect replaced meanwhile: the
            // new one stops sharing too.
            guard let self else { return }
            self.sharingStopped = true
            if let now = self.session, now !== s { now.stopSharing() }
            // The session told the brain to stop, which ends Live and drops
            // what the user was saying. The microphone closes at once.
            self.endLive(notify: false)
            self.dropTalk()
            self.insertFinished(ok: false, dryRun: false)
        }
        s.events.capturing = { [weak self, weak s] on in
            guard let self, let s, self.session === s else { return }
            self.captureDown = !on
        }
        s.events.liveState = { [weak self, weak s] l in
            guard let self, let s, self.session === s else { return }
            if l.on {
                // On at the brain, but turned off here meanwhile: off there too.
                guard self.live else { s.stopLive(); return }
                self.liveDetail = l.provider.map { "\($0.split(separator: ":").last ?? "") · \(Int((l.fps ?? 1).rounded())) fps" }
            } else if self.live {
                self.endLive(notify: false)
                if let why = l.error, !why.isEmpty { self.turnedOff(.liveOff(reason: why)) }
            }
        }
        s.events.say = { [weak self] text in
            self?.demoSaid = text
            self?.showAnswer(text)
        }
        s.events.label = { [weak self] l in self?.label = BuddyState(label: l.label) }
        s.events.task = { [weak self] t in self?.taskUpdated(t) }
        s.events.commandDone = { [weak self] c, out in
            if c.line.hasPrefix("type ") { self?.insertFinished(ok: out.ok, dryRun: c.mode == InputMode.dryRun.rawValue) }
            self?.commandDone(c, out)
        }
        s.events.error = { [weak self] e in
            // These end an Insert. The answer stays in its card, to be
            // inserted again; the reason goes next to it.
            let endsInsert = self?.insertPending == true && ["insert", "bad_event", "input_access"].contains(e.code)
            if endsInsert { self?.insertFinished(ok: false, dryRun: false) }
            // The overlay shows the short line (ClientSession); when that
            // line could not say it all, the card has the whole reason.
            let n = CompanionNotice.error(code: e.code, message: e.message)
            guard n.full != n.short else { return }
            if endsInsert { self?.answerNote = n.full } else { self?.showProblem(n.full) }
        }
        s.events.clock = { [weak self] c in self?.clock(c) }
        s.events.log = { NSLog("SkyNet: %@", $0) }
    }

    /// `replay`: History's "Replay in Dry-run". The title may have been written
    /// by the model or the Live model, so the brain starts it as a model task
    /// (origin "model") and it never becomes a remembered task or preference.
    func ask(_ text: String, replay: Bool = false) {
        let t = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !t.isEmpty else { return }
        if sharingStopped {  // the draft stays, to be sent after "Share again"
            sayShareFirst()
            return
        }
        if let session, status == .connected, disclosureAccepted {
            session.sendText(t, replay: replay)  // also resumes input after a stop
        } else {
            // Sent once the session is up (the brain may take a few seconds to start).
            pendingText.append(PendingText(text: t, replay: replay))
            if status != .connecting { connect() }
        }
        draft = ""
    }

    /// History's "Replay in Dry-run". The mode, and with it the session,
    /// changes only when the request is taken.
    func replayInDryRun(_ title: String) {
        if sharingStopped {
            sayShareFirst()
            return
        }
        mode = .dryRun
        ask(title, replay: true)  // never remembered: the title may be model text
    }

    // MARK: - First-run dry run

    var demoSaid = ""
    var demoTaskID: String?

    /// Onboarding's "Use the Demo model": the scripted model, no key, no network.
    func useDemoModel() {
        provider = "Demo"
        model = BrainLaunch.provider(named: "Demo").defaultModel
    }

    /// A safe first run: a dry-run session (nothing is posted to any app) with
    /// the picked model, or the scripted Demo model when no key is set.
    func runDemo() {
        if let missing = missingKey {
            demo = .failed(missing + " Or go back and pick the Demo model.")
            return
        }
        demo = .running
        demoInstant = false
        demoSaid = ""
        demoTaskID = nil
        forcedMode = .dryRun
        sharingStopped = false  // the user started it, and it looks at the screen
        pendingText = ["Find the most obvious button on screen and say what it does. Dry run: do not change anything."]
        connect()
    }

    /// The first value moment, before any key: an instant command in a dry
    /// run. The brain matches "scroll down" before any model call, so it
    /// works with no model key and makes no network call.
    var demoInstant = false
    static let instantDemoText = "scroll down"

    func runInstantDemo() {
        demo = .running
        demoInstant = true
        demoSaid = ""
        demoTaskID = nil
        forcedMode = .dryRun
        sharingStopped = false
        pendingText = [PendingText(text: Self.instantDemoText)]
        connect()
    }

    /// Called from task updates; finishes the demo and returns to the chosen mode.
    func demoProgress(_ t: TaskUpdated) {
        guard demo == .running else { return }
        if demoTaskID == nil { demoTaskID = t.task_id }
        guard t.task_id == demoTaskID, t.state == "done" || t.state == "stopped" else { return }
        let key = TaskBook.run(session: brainSession, task: t.task_id)
        let planned = tasks.first { $0.run == key }?.steps.count ?? 0
        demo = t.state == "done" ? .done(planned: planned, said: demoSaid)
            : .failed(t.notes?.last ?? "The dry run stopped before it finished.")
        forcedMode = nil
        connect()
    }

    func stop() {
        pendingText.removeAll()  // a request still waiting for the brain is dropped too
        session?.userStop()
    }

    // MARK: - Live

    /// Live on: the mic streams continuously to the live model, which watches
    /// the screen and acts through the same safety gate and modes.
    func setLive(_ on: Bool) {
        if on == live { return }
        if !on { wantsLive = false; endLive(notify: true); return }
        // Live streams the mic to its model: refused while the voice stays on
        // this Mac (the brain refuses it too), before asking for any consent.
        if voiceKeptLocal || voiceStaysLocal {
            wantsLive = false
            overlay.model.showError("Voice stays on this Mac: Live is off")
            return
        }
        // The Live model's company must be in what the user accepted; if it
        // is new, ask first (accepting turns Live on). No audio or frame before.
        guard consent.covers(recipients(includeLive: true)) else {
            wantsLive = true
            needsDisclosure = true
            showDisclosure()
            return
        }
        if sharingStopped {
            sayShareFirst()
            return
        }
        if listening { stopListening() }
        followMicrophone()
        mic.deviceID = chosenMicrophone
        do { try startMicrophone() } catch {
            overlay.model.showError("Microphone unavailable")
            return
        }
        live = true
        turnedOffWhy = nil
        liveDetail = "Starting"
        if let session, status == .connected { session.startLive(provider: LiveProviders.forApp(liveProvider)) } else if status != .connecting { connect() }
        overlay.model.set(state: .listening)
    }

    func endLive(notify: Bool) {
        guard live else { return }
        live = false
        liveDetail = nil
        mic.stop()
        sendHeard()  // Live is off: dropped
        // Not before the brain has the session: Live starts only then, and a
        // session's first message must be the one that creates it.
        if notify, status == .connected { session?.stopLive() }
        overlay.model.setMicLevel(0)
        overlay.model.set(state: .idle)
    }

    /// Nobody is at this Mac now (`AwayWatch`): Live ends, an open push to
    /// talk is dropped, and nothing turns them on again but the person.
    /// Called again while away, it finds nothing on and says nothing.
    func wentAway() {
        wantsLive = false  // also not by accepting the sharing page later
        let wasLive = live, talking = listening
        endLive(notify: true)
        if talking {
            dropTalk()
            // The brain forgets the words it has, and stops what runs.
            if status == .connected { session?.userStop() }
        }
        if wasLive || talking { turnedOff(.away(live: wasLive)) }
    }

    /// Closes push to talk without sending what was said as a request.
    private func dropTalk() {
        guard listening else { return }
        listening = false
        mic.stop()
        sendHeard()  // dropped
        overlay.model.setMicLevel(0)
    }

    /// Why Live or the microphone was last turned off by itself.
    private var turnedOffWhy: String?

    private func turnedOff(_ n: CompanionNotice) {
        turnedOffWhy = n.full
        notify(n, state: .error)
    }

    /// Push to talk: hold ⌃Space. In Live mode the mic is already open.
    func startListening() {
        session?.stopSpeaking()  // the talk shortcut silences SkyNet at once
        guard !listening, !live else { return }
        guard disclosureAccepted else { needsDisclosure = true; showDisclosure(); return }
        if sharingStopped {
            sayShareFirst()
            return
        }
        if session == nil || status != .connected { connect() }
        session?.resumeInput()
        followMicrophone()
        mic.deviceID = chosenMicrophone
        do {
            try startMicrophone()
            listening = true
            overlay.model.set(state: .listening)
        } catch {
            overlay.model.showError("Microphone unavailable")
        }
    }

    func stopListening() {
        guard listening, !live else { return }
        mic.stop()
        sendHeard()  // up to the last word, and only then the end
        listening = false
        session?.endAudio()
        overlay.model.set(state: .thinking)
    }

    /// What the microphone hears comes on the audio thread. The session and
    /// the numbering belong to the main one, so chunks are handed over.
    func followMicrophone() {
        mic.onLevel = { [weak self] lv in DispatchQueue.main.async { self?.overlay.model.setMicLevel(lv) } }
        mic.onChunk = { [weak self, heard] c in
            heard.add(c)
            DispatchQueue.main.async { self?.sendHeard() }
        }
    }

    /// Sends the chunks handed over so far, in order; drops them when nobody
    /// is meant to hear them any more.
    func sendHeard() {
        let chunks = heard.take()
        guard listening || live else { return }
        for c in chunks {
            audioSeq &+= 1
            session?.sendAudio(c, seq: audioSeq)
        }
    }

    // MARK: - Companion: microphone, answer, memory

    /// The saved microphone when it is connected; nil = system default.
    var chosenMicrophone: UInt32? {
        guard companion.microphoneUID != nil else { return nil }
        return MicrophoneChoice.resolve(uid: companion.microphoneUID, in: microphones.inputDevices())?.id
    }

    func showAnswer(_ text: String) {
        let t = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !t.isEmpty, forcedMode == nil else { return }  // the first-run dry run shows its own result
        answer = t
        answerNote = nil
        answerIsProblem = false
    }

    /// What went wrong, in full, in the answer card ("What happened").
    func showProblem(_ text: String) {
        let t = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !t.isEmpty else { return }
        answer = t
        answerNote = nil
        answerIsProblem = true
    }

    /// The companion says it in a few words (40 characters at most), the
    /// bubble next to it and the card say it in full.
    func notify(_ n: CompanionNotice, state: BuddyState) {
        overlay.model.set(state: state, text: n.short)
        overlay.model.say(n.full)
        // A connection lost during sleep is told after the reason Live ended,
        // while the card still shows that, not instead of it.
        if let why = turnedOffWhy, why != n.full, answer?.hasPrefix(why) == true {
            showProblem(why + "\n" + n.full)
        } else {
            showProblem(n.full)
        }
    }

    /// The connection dropped: say so, and try again by itself on the
    /// policy's schedule. After the last try it says it gave up, and the
    /// next request (or Settings) tries again.
    func recover(after why: String) {
        guard disclosureAccepted else {
            reconnectAttempt = 0
            return
        }
        reconnectAttempt += 1
        guard let delay = reconnectPolicy.delay(before: reconnectAttempt) else {
            reconnectAttempt = 0
            notify(.gaveUp(reason: why, tries: reconnectPolicy.tries), state: .error)
            return
        }
        notify(.reconnecting(reason: why, attempt: reconnectAttempt, of: reconnectPolicy.tries), state: .error)
        let work = DispatchWorkItem { [weak self] in
            guard let self, self.reconnectAttempt > 0 else { return }
            self.connect()
        }
        reconnectWork = work
        scheduleReconnect(delay, work)
    }

    /// Runs a retry after its delay; replaced in tests so it runs at once.
    lazy var scheduleReconnect: (Double, DispatchWorkItem) -> Void = { delay, work in
        DispatchQueue.main.asyncAfter(deadline: .now() + delay, execute: work)
    }

    func copyAnswer() {
        guard let answer else { return }
        answerNote = AnswerActions.copy(answer, to: pasteboard) ? "Copied" : "Could not copy"
    }

    /// Type the answer into the focused field of the app the user was in.
    /// The brain runs it as a `type` command through the safety gate, in the
    /// current mode (Dry run only shows it). The popover closes first so
    /// focus goes back to that app.
    func insertAnswer(after delay: TimeInterval = 0.35) {
        guard let answer else { return }
        guard let session, status == .connected else {
            answerNote = "Not connected to the brain."
            return
        }
        if sharingStopped {
            answerNote = ClientSession.sharingStoppedMessage
            return
        }
        NSApp.deactivate()
        DispatchQueue.main.asyncAfter(deadline: .now() + delay) { [weak self] in
            guard let self, self.session === session else { return }
            if self.sharingStopped {  // meanwhile
                self.answerNote = ClientSession.sharingStoppedMessage
                return
            }
            self.insertPending = session.insertAnswer(answer)
            self.answerNote = self.insertPending ? "Inserting" : "Nothing to insert"
        }
    }

    /// An Insert waits for its `type` command or for the brain's error.
    var insertPending = false

    func insertFinished(ok: Bool, dryRun: Bool) {
        guard insertPending else { return }
        insertPending = false
        answerNote = !ok ? "Insert did not run" : dryRun ? "Dry run: planned, nothing typed" : "Inserted"
    }

    /// Task ids of this session already in memory (ids restart per brain session).
    var rememberedTaskIDs = Set<String>()

    /// Counts changes of what is remembered; Settings lists it anew then.
    @Published private(set) var memoryChanges = 0

    func remember(task: String) {
        memory.record(task: task)
        memoryChanges += 1
        sendMemory()  // also when it could not be saved
        tellAboutFiles()
    }

    /// The planner context for the brain: the memory when on, else "".
    var memoryContext: String { companion.memoryEnabled ? memory.context() : "" }

    func sendMemory() {
        guard status == .connected else { return }
        deliverMemory(memoryContext)
    }

    /// Hands the context to the session; replaced in tests to see it.
    lazy var deliverMemory: (String) -> Void = { [unowned self] in self.session?.setMemory($0) }

    func clearMemory() {
        do {
            try memory.clear()
            earlierNotices[Self.memoryPart] = nil
        } catch {}  // the notice names what could not be deleted
        sendMemory()
        tellAboutFiles()
        objectWillChange.send()
    }

    /// What Settings lists: the memory, read again when it could not be before.
    func rememberedNow() -> MemoryStore.Contents {
        let before = memory.contents
        let contents = memory.load()
        if contents != before {
            sendMemory()
            memoryChanges += 1
        }
        tellAboutFiles()
        return contents
    }

    /// Shows what there is to say about the saved data now, in its own card.
    /// (The log has it too.)
    func tellAboutFiles() {
        let now = [settingsNotice, history.notice, memory.notice].compactMap { $0 }
        let earlier = earlierNotices.sorted { $0.key < $1.key }.flatMap { $0.value }.filter { $0.holds }.map { $0.text }
        let all = earlier.filter { line in !now.contains { $0.contains(line) } } + now
        let text = all.isEmpty ? nil : all.joined(separator: "\n")
        if text != savedDataNotice { savedDataNotice = text }
        planFileRetry()
    }

    /// What happened to a file while SkyNet quit, or was still on the card
    /// then: said at the next start, until dismissed.
    private static let earlierKey = "savedDataUnseen"
    /// By file, `historyPart` or `memoryPart`: clearing one drops its lines.
    private var earlierNotices: [String: [UserFile.Lasting]] {
        get { defaults.data(forKey: Self.earlierKey).flatMap { try? JSONDecoder().decode([String: [UserFile.Lasting]].self, from: $0) } ?? [:] }
        set {
            if newValue.values.allSatisfy(\.isEmpty) { defaults.removeObject(forKey: Self.earlierKey) } else {
                defaults.set(try? JSONEncoder().encode(newValue), forKey: Self.earlierKey)
            }
        }
    }
    private static let historyPart = "history", memoryPart = "memory"

    /// Seconds between two tries at a file there is trouble with.
    static let fileRetryEvery: TimeInterval = 5
    private var fileRetryPlanned = false

    /// Tries again by itself, but only while a file could not be read or
    /// saved, or was away when it was cleared.
    private func planFileRetry() {
        guard !fileRetryPlanned, history.unread || history.unsaved || history.forgotten
            || memory.unread || memory.unsaved || memory.forgotten else { return }
        fileRetryPlanned = true
        scheduleFileRetry { [weak self] ready in
            self?.fileRetryPlanned = false
            self?.retryFiles(ready: ready)
        }
    }

    /// Runs the retry after its delay with the unread files that can be read
    /// now, found out off the main thread; replaced in tests.
    lazy var scheduleFileRetry: (@escaping (Set<URL>) -> Void) -> Void = { [unowned self] work in
        let unread = [self.history.unread ? self.history.url : nil, self.memory.unread ? self.memory.url : nil].compactMap { $0 }
        DispatchQueue.global(qos: .utility).asyncAfter(deadline: .now() + AppState.fileRetryEvery) {
            let ready = Set(unread.filter(UserFile.canBeRead))
            DispatchQueue.main.async { work(ready) }
        }
    }

    /// One retry. `ready`: the unread files worth another read.
    func retryFiles(ready: Set<URL>) {
        if history.unread ? ready.contains(history.url) : history.unsaved || history.changed { saveHistory() }
        if memory.unread ? ready.contains(memory.url) : memory.unsaved || memory.changed { _ = rememberedNow() }
        tellAboutFiles()
    }

    /// "Dismiss" on that card: none of it is said again.
    func dismissSavedDataNotice() {
        if settingsNotice != nil {
            defaults.set(unknownSettings, forKey: "unknownSettingsTold")
            defaults.removeObject(forKey: "unknownSettingsUnseen")
        }
        settingsNotice = nil
        earlierNotices = [:]
        _ = history.takeNotice()
        _ = memory.takeNotice()
        tellAboutFiles()
    }

    /// The last chance for what could not be saved in this run. A file with
    /// nothing to add to is not touched: no one would see what came of it.
    func saveBeforeQuit() {
        history.quitting()
        if history.unsaved || history.changed || history.forgotten || history.unreadSinceChange { saveHistory() }
        if memory.needsLoadAtQuit { memory.loadAtQuit() }
        var all = earlierNotices.mapValues { $0.filter { $0.holds } }
        for (part, lines) in [(Self.historyPart, history.lasting), (Self.memoryPart, memory.lasting)] {
            for line in lines where !(all[part] ?? []).contains(line) { all[part, default: []].append(line) }
        }
        earlierNotices = all
    }

    // MARK: - Task bookkeeping

    func saveHistory() {
        if let merged = history.save(tasks, session: brainSession) { tasks = merged }
        tellAboutFiles()
    }

    /// History opens: look again for a file that could not be read, was not
    /// there, or was changed by another program.
    func historyOpened() {
        if !history.known || history.changed { saveHistory() }
    }

    /// Runs whose record was cleared: the brain may still have a note on one.
    private var clearedRuns = Set<String>()

    /// "Clear history", once confirmed: every task goes but the one that runs,
    /// and the file with its renamed and half-written copies.
    func clearHistory() {
        let running = current
        clearedRuns.formUnion(tasks.compactMap { $0.id == running?.id ? nil : $0.run })
        do {
            try history.clear(tasks, keeping: running)
            earlierNotices[Self.historyPart] = nil
        } catch {}  // the notice names what could not be deleted
        tasks = running.map { [$0] } ?? []
        saveHistory()
    }

    func taskUpdated(_ t: TaskUpdated) {
        let run = TaskBook.run(session: brainSession, task: t.task_id)
        if t.state == "active" { clearedRuns.remove(run) }  // it runs (again)
        if !clearedRuns.contains(run) {
            TaskBook.update(t, session: brainSession, mode: effectiveMode.rawValue, in: &tasks)
        }
        // Task ids restart with each brain session; this set is cleared on connect.
        if MemoryPolicy.remembers(t, memoryOn: companion.memoryEnabled, firstRun: forcedMode != nil),
           rememberedTaskIDs.insert(t.task_id).inserted {
            remember(task: t.title)
        }
        saveHistory()
        demoProgress(t)
    }

    func commandDone(_ c: WireCommand, _ out: ExecOutcome) {
        var s = Step(id: c.cmd_id, line: c.line, text: Step.words(for: c.line, planned: c.mode == InputMode.dryRun.rawValue), status: out.ok ? .done : .failed, ok: out.ok, via: out.via)
        if let w = confirmStarted.removeValue(forKey: c.cmd_id) { s.waitedMs = Date().timeIntervalSince(w) * 1000 }
        TaskBook.record(s, session: brainSession, in: &tasks)
    }

    func clock(_ c: ClockReport) {
        guard let (i, j) = TaskBook.stepIndex(cmd: c.cmd_id, session: brainSession, in: tasks) else { return }
        tasks[i].steps[j].see = c.obs
        tasks[i].steps[j].send = c.net
        tasks[i].steps[j].think = c.inf
        tasks[i].steps[j].act = c.disp
        tasks[i].steps[j].app = c.app
        tasks[i].steps[j].check = c.fb
        saveHistory()
    }
}

extension Step {
    /// Plain words for a command line ("click 712 116" -> "Clicked").
    /// `planned`: a dry run did none of it ("Would click"), as on Windows.
    static func words(for line: String, planned: Bool = false) -> String {
        guard let c = CommandParser.parse(line)?.command else { return line }
        if planned, let would = plannedWords(c) { return would }
        switch c {
        case .type(let t): return "Typed \"\(t)\""
        case .click: return "Clicked"
        case .double: return "Double-clicked"
        case .press(let k): return "Pressed \(k.joined(separator: "+"))"
        case .scroll: return "Scrolled"
        case .drag: return "Dragged"
        case .move: return "Moved"
        case .wait(let ms): return "Waited \(ms) ms"
        case .say(let t): return "Said \"\(t)\""
        case .done(let t): return t.isEmpty ? "Done" : t
        case .inspect: return "Looked closer"
        case .pressElement: return "Pressed"
        case .typeElement(_, let t): return "Typed \"\(t)\""
        case .focusElement: return "Focused"
        case .open(let name): return "Opened \(name)"
        case .pointAt(_, _, let l), .pointElement(_, let l): return l.isEmpty ? "Pointed" : "Pointed at \"\(l)\""
        case .draw(let d): return DrawWords.done(d)
        case .clearInk: return "Cleared the drawings"
        default: return line
        }
    }

    /// Nil for what happens in a dry run too: speech, a closer look, drawings.
    private static func plannedWords(_ c: Command) -> String? {
        switch c {
        case .type(let t), .typeElement(_, let t): return "Would type \"\(t)\""
        case .click: return "Would click"
        case .double: return "Would double-click"
        case .press(let k): return "Would press \(k.joined(separator: "+"))"
        case .scroll: return "Would scroll"
        case .drag: return "Would drag"
        case .move: return "Would move"
        case .wait(let ms): return "Wait \(ms) ms"  // a dry run really waits
        case .done(let t): return t.isEmpty ? "Planned" : "Planned: \(t)"
        case .pressElement: return "Would press"
        case .focusElement: return "Would focus"
        case .open(let name): return "Would open \(name)"
        default: return nil
        }
    }
}

/// Microphone chunks on their way from the audio thread to the main one.
final class HeardAudio: @unchecked Sendable {
    private let lock = NSLock()
    private var chunks: [Data] = []

    func add(_ c: Data) { lock.withLock { chunks.append(c) } }

    /// Everything so far, oldest first.
    func take() -> [Data] {
        lock.withLock {
            defer { chunks = [] }
            return chunks
        }
    }
}

/// history.json: a list of task records, newest first. Never written over
/// while it holds something unread (`UserFile`), also from another program.
final class HistoryStore {
    /// Off for `--self-test`: its dry run never reads or joins the user's history.
    static var enabled = true
    static var userURL: URL {
        (TestRun.folder ?? FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0])
            .appendingPathComponent("SkyNet/history.json")
    }

    private let file: UserFile
    let isUsers: Bool
    /// The last save did not work: the file lacks some of this run's tasks.
    private(set) var unsaved = false
    /// The file is there, and what it holds could not be read so far.
    var unread: Bool { file.unread }
    /// The file was read or written in this run.
    var known: Bool { file.known }
    /// Another program changed the file since.
    var changed: Bool { file.changed }
    /// Cleared while the file was away: it goes when it comes back.
    var forgotten: Bool { file.forgotten }
    /// It cannot be read since another program changed it.
    var unreadSinceChange: Bool { file.unreadSinceChange }
    /// The file, or a copy of it set aside, is there to be cleared.
    var leftOnDisk: Bool { on && file.leftOnDisk }
    var url: URL { file.url }
    /// What the person cleared in this run (`TaskBook.key`): none of it is merged back.
    private var cleared = Set<String>()
    /// When the person last cleared a file that could not be read. What it
    /// held is not known, so everything up to then counts as cleared.
    private var clearedUnread: Date?
    /// SkyNet quits: the next save is the last one.
    func quitting() { file.quitting = true }
    /// Why the tasks it held are not shown, while that is so.
    var trouble: String? { file.trouble }
    private var on: Bool { !isUsers || Self.enabled }

    /// `url`: nil for the user's own history; tests give their own file.
    init(url: URL? = nil, now: @escaping () -> TimeInterval = UserFile.uptime) {
        isUsers = url == nil
        let place = url ?? Self.userURL
        file = UserFile(place, leftovers: [Self.half(of: place)], now: now)
    }

    /// The first file, while it is written.
    private static func half(of url: URL) -> URL {
        url.deletingLastPathComponent().appendingPathComponent(".\(url.lastPathComponent).tmp")
    }

    private func read() throws -> [TaskRecord]? {
        try file.read { data -> [TaskRecord] in
            try UserFile.refuseNewer(data, than: 0)  // the list has no version; a format that names one is newer
            return try JSONDecoder().decode([TaskRecord].self, from: data)
        }
    }

    /// The saved tasks; none while the file cannot be read.
    func load() -> [TaskRecord] {
        guard on else { return [] }
        return (try? read()) ?? []
    }

    /// Forgets every task there is but `running`: the file goes, and any copy of it.
    func clear(_ tasks: [TaskRecord], keeping running: TaskRecord?) throws {
        guard on else { return }
        // Another program may have added something: that goes too.
        if let held = try? read() { cleared.formUnion(held.map(TaskBook.key)) }
        if file.unsure { clearedUnread = Date() }
        cleared.formUnion(tasks.map(TaskBook.key))
        if let running { cleared.remove(TaskBook.key(running)) }
        unsaved = false
        try file.remove()
    }

    /// Saves `tasks`. When the file could not be read before and can be now,
    /// or another program changed it, its tasks are merged in, and the merged
    /// list is returned to show.
    func save(_ tasks: [TaskRecord], session: String?) -> [TaskRecord]? {
        guard on else { return nil }
        var merged: [TaskRecord]?
        unsaved = !tasks.isEmpty
        do {
            if let held = try read() {
                // What is listed now is no cleared task: the file may be our own, only touched.
                let ours = Set(tasks.map(TaskBook.key))
                let wanted = held.filter { t in
                    if ours.contains(TaskBook.key(t)) { return true }
                    if let clearedUnread, t.started <= clearedUnread { return false }
                    return !cleared.contains(TaskBook.key(t))
                }
                if wanted.isEmpty, !held.isEmpty { file.discard(clearedUnread == nil ? .onlyCleared : .nothingNewer) }
                let all = TaskBook.merged(tasks, older: wanted, session: session)
                (merged, unsaved) = (all, !all.isEmpty)
            }
            // Never an empty file: one that is away for a moment would be
            // replaced by the next save when it is back.
            guard !(merged ?? tasks).isEmpty else {
                try file.removeForgotten()
                return merged
            }
            try file.write {
                let data = try JSONEncoder().encode(TaskBook.retainingHistory(merged ?? tasks, session: session))
                try FileManager.default.createDirectory(at: file.url.deletingLastPathComponent(), withIntermediateDirectories: true)
                if file.known {
                    try data.write(to: file.url, options: .atomic)
                } else {
                    let half = Self.half(of: file.url)
                    defer { try? FileManager.default.removeItem(at: half) }  // nothing there once it took the file's place
                    try data.write(to: half, options: .atomic)
                    try file.put(half)
                }
            }
            unsaved = false
        } catch {}  // the tasks stay in memory, the next save tries again, and `file` has a notice that says so
        return merged
    }

    /// What the person should be told about the file, once.
    func takeNotice() -> String? { file.takeNotice() }
    var notice: String? { file.notice }
    var lasting: [UserFile.Lasting] { file.lasting }
}

/// Permission checks; none of these prompt.
final class PermissionsModel: ObservableObject {
    @Published var screen = CGPreflightScreenCaptureAccess()
    @Published var accessibility = AXIsProcessTrusted()
    // Microphone state lives in MicrophonePermission (SkyNetClient/Audio.swift).
    private var timer: Timer?

    func poll() {
        stopPolling()
        refresh()
        timer = Timer.scheduledTimer(withTimeInterval: 1, repeats: true) { [weak self] _ in self?.refresh() }
    }
    func stopPolling() {
        timer?.invalidate()
        timer = nil
    }
    func refresh() {
        screen = CGPreflightScreenCaptureAccess()
        accessibility = AXIsProcessTrusted()
    }
    /// Accessibility, Screen Recording and Microphone are all allowed (no prompt).
    static var allGranted: Bool {
        AXIsProcessTrusted() && CGPreflightScreenCaptureAccess()
            && AVCaptureDevice.authorizationStatus(for: .audio) == .authorized
    }
    static func open(_ pane: String) {
        // macOS lists an app under a privacy setting only after the app has asked for it.
        switch pane {
        case "Privacy_Microphone":
            if AVCaptureDevice.authorizationStatus(for: .audio) == .notDetermined {
                AVCaptureDevice.requestAccess(for: .audio) { _ in }
                return
            }
        case "Privacy_ScreenCapture":
            if !CGPreflightScreenCaptureAccess() { _ = CGRequestScreenCaptureAccess() }
        case "Privacy_Accessibility":
            if !AXIsProcessTrusted() {
                _ = AXIsProcessTrustedWithOptions(["AXTrustedCheckOptionPrompt": true] as CFDictionary)
            }
        default: break
        }
        if let u = URL(string: "x-apple.systempreferences:com.apple.preference.security?\(pane)") { NSWorkspace.shared.open(u) }
    }
}
