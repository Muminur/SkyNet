import Foundation
import Testing
@testable import SkyNetApp

@Test func historyDetailIgnoresASelectionHiddenBySearch() {
    let date = Date(timeIntervalSince1970: 0)
    let unrelated = TaskRecord(id: "1", title: "Shopping", state: "done", started: date, mode: "dryRun")
    let matching = TaskRecord(id: "2", title: "Draft notes", state: "done", started: date, mode: "dryRun")

    #expect(HistoryView.detailTask(from: [unrelated, matching], matching: "NOTES", selection: unrelated.id)?.id == matching.id)
    #expect(HistoryView.detailTask(from: [unrelated], matching: "notes", selection: unrelated.id) == nil)
    #expect(HistoryView.detailTask(from: [unrelated, matching], matching: "", selection: unrelated.id)?.id == unrelated.id)
}

@Test func anEmptyHistorySaysWhenTheFileCouldNotBeRead() {
    #expect(HistoryView.emptyText(query: " ", trouble: nil) == "No tasks yet")
    #expect(HistoryView.emptyText(query: "", trouble: "SkyNet cannot read it") == "SkyNet cannot read it")
    #expect(HistoryView.emptyText(query: "x", trouble: nil) == "No tasks match your search")
}

/// The question says what goes and what stays.
@Test func clearHistoryAsksWithWhatGoes() {
    for part in ["Every task", "steps", "damaged", "half written", "running now stays", "Memory is not", "cannot be undone"] {
        #expect(HistoryView.clearQuestion.contains(part), "\(part)")
    }
    for part in ["Every task and preference", "damaged", "half written", "History is not", "cannot be undone"] {
        #expect(SettingsView.clearMemoryQuestion.contains(part), "\(part)")
    }
    for question in [HistoryView.clearQuestion, SettingsView.clearMemoryQuestion] {
        #expect(question.contains("put back while SkyNet is running is deleted as well"))
        #expect(question.contains("To restore a backup, put it back while SkyNet is closed."))
    }
}

@Test func historySearchIgnoresLeadingAndTrailingWhitespace() {
    let date = Date(timeIntervalSince1970: 0)
    let unrelated = TaskRecord(id: "1", title: "Shopping", state: "done", started: date, mode: "dryRun")
    let matching = TaskRecord(id: "2", title: "Draft notes", state: "done", started: date, mode: "dryRun")
    let tasks = [unrelated, matching]

    #expect(HistoryView.filter(tasks, matching: "  draft notes\n") == [matching])
    #expect(HistoryView.detailTask(from: tasks, matching: "\t \n", selection: unrelated.id)?.id == unrelated.id)
    #expect(HistoryView.filter(tasks, matching: "draft  notes").isEmpty)
}
