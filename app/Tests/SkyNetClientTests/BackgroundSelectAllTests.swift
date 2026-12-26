import ApplicationServices
import Foundation
import Testing
@testable import SkyNetClient
@testable import SkyNetCore

/// Only fake AX attributes and a recording poster. No app is opened.
@Suite struct BackgroundSelectAllTests {
    final class Field {
        var value = "海棠"
        var range = NSRange(location: 2, length: 0)
        var focused = true
        var writes: [String] = []
        var reads = 0

        func field() -> Executor.AXTextField {
            var field = Executor.AXTextField(readValue: { self.reads += 1; return self.value }, isSettable: { _ in true },
                set: { attribute, text in
                    self.writes.append(attribute)
                    self.value = attribute == kAXValueAttribute ? text :
                        (self.value as NSString).replacingCharacters(in: self.range, with: text)
                    self.range = NSRange(location: self.value.utf16.count, length: 0)
                    return true
                })
            field.readRange = { self.range }
            field.setRange = { self.range = $0; return true }
            return field
        }
    }

    func executor() -> Executor {
        let ex = Executor(mode: .background, poster: RecordingPoster())
        ex.resolveOpen = { _ in .app(path: "/tmp/FixtureApp.app") }
        ex.performOpen = { _, _ in nil }
        ex.runningPID = { _ in 42 }
        _ = ex.execute(.open(target: "FixtureApp"), mapping: nil)  // route plain type to the stub pid
        ex.axTypeSettleTimeout = 0
        return ex
    }

    @Test func onlyAnExactSelectAllWithoutHeldInputMatches() {
        var held = HeldState()
        #expect(Executor.isSelectAll(["cmd", "a"], held: held))
        #expect(Executor.isSelectAll(["rightcmd", "a"], held: held))
        for keys in [["cmd", "c"], ["cmd", "shift", "a"], ["a"], ["control", "a"]] {
            #expect(!Executor.isSelectAll(keys, held: held))
        }
        held.keys = ["shift"]
        #expect(!Executor.isSelectAll(["cmd", "a"], held: held))
    }

    @Test func replacingIdenticalTextNeverAppends() {
        let ex = executor(), input = Field()
        input.value = "松竹🍎"
        for text in ["海棠", "海棠"] {
            let out = ex.selectAll(field: input.field(), pid: 42, planned: []) { _ in input.focused }
            #expect(out.ok && out.via == "ax-select-all")
            #expect(input.range == NSRange(location: 0, length: input.value.utf16.count))
            #expect(ex.execute(.type(text: text), mapping: nil).ok)
            #expect(input.value == text && ex.selectedAll == nil)
        }
        #expect(input.writes == [kAXSelectedTextAttribute, kAXSelectedTextAttribute])
        #expect(ex.postedCount == 0)
    }

    @Test func elementReplacementChecksTheTargetAndUsesValueWithoutAppending() throws {
        let ex = executor(), input = Field()
        var field = input.field()
        field.isSettable = { $0 != kAXSelectedTextAttribute }
        // This handle only distinguishes an element request from a plain type.
        // No AX attribute is queried.
        let node = AXNode.application(pid: ProcessInfo.processInfo.processIdentifier)
        for same in [false, true] {
            _ = ex.selectAll(field: field, pid: 42, planned: []) { $0 == nil || same }
            let selection = try #require(ex.selectedAll)
            let out = ex.replaceSelection(selection, text: "新月", pid: 42, requested: node, planned: [])
            #expect(out.ok == same)
            #expect(input.value == (same ? "新月" : "海棠"))
        }
        #expect(input.writes == [kAXValueAttribute])
    }

    @Test func changedProcessFocusValueOrRangeRefusesTheWrite() {
        for change in ["pid", "focus", "value", "range"] {
            let ex = executor(), input = Field()
            _ = ex.selectAll(field: input.field(), pid: change == "pid" ? 41 : 42, planned: []) { _ in input.focused }
            if change == "focus" { input.focused = false }
            if change == "value" { input.value = "海风" }  // same length
            if change == "range" { input.range = NSRange(location: 2, length: 0) }
            #expect(ex.execute(.type(text: "新月"), mapping: nil).error == "stale_target")
            #expect(ex.selectedAll == nil && input.writes.isEmpty && ex.postedCount == 0)
        }
    }

    @Test func ignoredSelectionOrWriteIsNeverRetriedAsAnAppend() {
        let ex = executor(), input = Field()
        var field = input.field()
        field.setRange = { _ in true }
        #expect(ex.selectAll(field: field, pid: 42, planned: []) { _ in true }.error == "selection_unverified")
        #expect(ex.selectedAll == nil)
        field = input.field()
        field.set = { attr, _ in input.writes.append(attr); return true }
        _ = ex.selectAll(field: field, pid: 42, planned: []) { _ in true }
        #expect(ex.execute(.type(text: "新月"), mapping: nil).error == "replacement_unverified")
        #expect(input.writes.count == 1 && ex.postedCount == 0)
    }

    @Test func stopAndInterveningCommandsDiscardTheSelection() {
        let ex = executor(), input = Field()
        _ = ex.selectAll(field: input.field(), pid: 42, planned: []) { _ in true }
        ex.releaseAll()
        #expect(ex.selectedAll == nil)
        _ = ex.selectAll(field: input.field(), pid: 42, planned: []) { _ in true }
        _ = ex.execute(.say(text: "next"), mapping: nil)
        #expect(ex.selectedAll == nil)
    }

    /// Posted blind, Cmd+A may select nothing, and the text typed next would
    /// be added to the field instead of replacing it.
    @Test func selectAllInAnAppThatDoesNotAnswerIsRefusedAndPostsNothing() {
        let ex = executor()
        var asked = 0
        ex.appAnswers = { _ in asked += 1; return false }
        let out = ex.execute(.press(keys: ["cmd", "a"]), mapping: nil)
        #expect(!out.ok && out.error == "selection_unverified" && out.via == "none")
        #expect(asked == 1 && ex.postedCount == 0 && ex.selectedAll == nil && ex.held.isEmpty)
        // Other shortcuts still go to the app as events.
        #expect(ex.execute(.press(keys: ["cmd", "c"]), mapping: nil).ok)
        #expect(ex.postedCount > 0)
    }

    /// Every read may wait for a slow app. A stop during the last one before
    /// the write must win.
    @Test func aStopWhileTheFieldAnswersWritesNothing() throws {
        let ex = executor(), input = Field()
        var armed = false, stopped = false
        var field = input.field()
        let read = field.readValue
        field.readValue = { if armed { stopped = true }; return read() }
        func stopping<T>(_ body: () -> T) -> T {
            armed = true
            stopped = false
            defer { armed = false }
            return ex.cancellable(by: { stopped }, body)
        }
        let typed = stopping { ex.axType("新月", field: field, planned: []) }
        #expect(typed == nil)
        let selected = stopping { ex.selectAll(field: field, pid: 42, planned: []) { _ in true } }
        #expect(selected.error?.hasPrefix("stopped") == true)
        #expect(ex.selectedAll == nil && input.range == NSRange(location: 2, length: 0))
        #expect(ex.selectAll(field: field, pid: 42, planned: []) { _ in true }.ok)
        let selection = try #require(ex.selectedAll)
        let replaced = stopping { ex.replaceSelection(selection, text: "新月", pid: 42, requested: nil, planned: []) }
        #expect(replaced.error?.hasPrefix("stopped") == true)
        #expect(input.writes.isEmpty && input.value == "海棠" && ex.postedCount == 0)
    }

    @Test func secureValueIsNeverRead() {
        let ex = Executor(mode: .background, poster: RecordingPoster()), input = Field()
        var secure = input.field()
        secure.isSecure = true
        #expect(!ex.selectAll(field: secure, pid: 42, planned: []) { _ in true }.ok)
        #expect(ex.axType("example", field: secure, planned: [])?.ok == true)
        #expect(input.reads == 0)
    }
}
