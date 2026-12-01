import Foundation
import Testing
@testable import QiaoKit
@testable import QiaoUI

@Suite("Diff review, annotations and decisions")
struct DiffReviewTests {
    private let patch = """
    diff --git a/src/Old.rs b/src/Find.rs
    rename from src/Old.rs
    rename to src/Find.rs
    --- a/src/Old.rs
    +++ b/src/Find.rs
    @@ -40,4 +51,4 @@
     unchanged
    -old one
    -old two
    +find FIND
     boundary
    +new tail
    @@ -100 +200,0 @@
    -deleted at EOF
    \\ No newline at end of file
    diff --git a/diagram.png b/diagram.png
    Binary files a/diagram.png and b/diagram.png differ
    """

    @Test func concurrentReadersShareOneParseAndLiveChangesInvalidateIt() async throws {
        let parser = DiffParser()
        let header = "diff --git a/a.txt b/a.txt\n@@ -0,0 +1,8000 @@\n"
        let large = header + String(repeating: "+changed\n", count: 8000)
        async let inspector = parser.parse(large)
        async let sheet = parser.parse(large)
        let (a, b) = await (inspector, sheet)
        #expect(a === b)
        #expect(a.additions == 8000 && a.deletions == 0)
        #expect(a.previewFiles.first?.lines.count == 500 && a.hiddenPreviewLines == 7501)
        let changed = await parser.parse(large + "+last line")
        #expect(changed !== a && changed.additions == 8001)
        let original = await parser.parse(header + "+\u{00E9}")
        let decomposed = await parser.parse(header + "+e\u{0301}")
        #expect(original !== decomposed)
    }

    @Test func pairsStayInTheirHunkAndColumnIncludingUnequalReplacements() async throws {
        let document = await DiffParser.shared.parse(patch)
        let file = try #require(document.files.first)
        #expect(file.path == "src/Find.rs" && file.oldPath == "src/Old.rs")
        #expect(file.pairs.map { $0.left?.old } == [nil, 40, 41, 42, 43, nil, nil, 100])
        #expect(file.pairs.map { $0.right?.new } == [nil, 51, 52, nil, 53, 54, nil, nil])
        #expect(file.pairs.last?.left?.noTrailingNewline == true)
        #expect(document.files.last?.lines.first?.kind == .note)
        let oldEOF = """
        diff --git a/a b/a
        @@ -1 +1 @@
        -old
        \\ No newline at end of file
        +new
        \\ No newline at end of file
        """
        let eof = await DiffParser.shared.parse(oldEOF)
        #expect(eof.files[0].pairs.count == 2)
        #expect(eof.files[0].pairs[1].left?.noTrailingNewline == true)
        #expect(eof.files[0].pairs[1].right?.noTrailingNewline == true)
    }

    @Test func matchesCountOccurrencesAndNavigateToRowsInBothLayouts() async throws {
        let document = await DiffParser.shared.parse(patch)
        let file = document.files[0]
        let hits = await document.matches(for: "Find")
        try #require(hits.count == 3)
        #expect(hits[0].anchor == .file(file.id))
        let added = try #require(file.lines.first { $0.kind == .added })
        let removed = try #require(file.lines.first { $0.kind == .removed })
        #expect(hits[1].anchor == .line(added.id))
        #expect(hits[1].pairedAnchor == .line(removed.id))
        #expect(String(added.text[hits[1].range]) == "find")
        #expect(String(added.text[hits[2].range]) == "FIND")
        for split in [true, false] {
            let expanded = await document.rows(for: DiffLayout(sideBySide: split))
            let folded = await document.rows(for: DiffLayout(sideBySide: split, collapsed: [file.id]))
            #expect(Set(expanded.map(\.id)).count == expanded.count)
            #expect(hits.allSatisfy { hit in expanded.contains { $0.id == (split ? hit.pairedAnchor : hit.anchor) } })
            #expect(folded.filter { $0.fileID == file.id }.map(\.id) == [.file(file.id)])
        }
        var results = DiffSearchResults(hits: hits)
        results.move(by: -1)
        #expect(results.selected == hits[2])
        results.move(by: 1)
        #expect(results.selected == hits[0])
        let empty = await document.matches(for: "")
        #expect(empty.isEmpty)
        #expect(await document.matches(for: "no match").isEmpty)
    }

    @Test func quotedGitPathsAndPatchPrefixesSurviveNumbering() async throws {
        let patch = #"""
        diff --git "a/\344\270\255 file.py" "b/\344\270\255 file.py"
        --- "a/\344\270\255 file.py"
        +++ "b/\344\270\255 file.py"
        @@ -10 +20 @@
        --- source text
        +++ source text
        """#.replacingOccurrences(of: "\n", with: "\r\n")
        let file = try #require(await DiffParser.shared.parse(patch).files.first)
        #expect(file.path == "中 file.py")
        #expect(file.lines[1].text == "-- source text" && file.lines[1].old == 10)
        #expect(file.lines[2].text == "++ source text" && file.lines[2].new == 20)
    }

    @Test func supportedLanguagesKeepSourceTextAndStyleDistinctTokens() throws {
        let fixtures: [(String, String, [DiffSyntax.Style])] = [
            ("a.swift", #"let x: String = "//" // note"#, [.keyword, .type, .string, .comment]),
            ("a.rs", #"let x: u32 = "fn"; // use"#, [.keyword, .type, .string, .comment]),
            ("a.jsx", #"const x = "class" // ok"#, [.keyword, .string, .comment]),
            ("a.tsx", #"let x: string = "x" /* ok */"#, [.keyword, .type, .string, .comment]),
            ("a.py", ##"def f(x: str): return "#" # ok"##, [.keyword, .type, .keyword, .string, .comment]),
            ("a.json", #"{"key": true, "x": "str"}"#, [.type, .keyword, .type, .string]),
            ("a.toml", #"[tools] # comment"#, [.type, .comment]),
            ("a.md", "# Heading with `code`", [.keyword, .string])
        ]
        for (path, text, styles) in fixtures {
            let language = try #require(DiffSyntax.Language(path: path))
            #expect(DiffSyntax.tokens(in: text, language: language).map(\.style) == styles)
            let styled = try #require(DiffSyntax.highlight(text, language: language))
            #expect(String(styled.characters) == text)
        }
        #expect(DiffSyntax.Language(path: "Makefile") == nil)
    }

    @Test @MainActor func quotesAppendToTheSameDraftAndFindFollowsThePresentedSheet() {
        let ui = UIState()
        let key = DiffSheetItem(id: 8, runID: UUID())
        let draft = ui.reviseDraft(for: key)
        ui.quote(path: "src/a file.rs", line: 42, into: key)
        #expect(draft.wrappedValue == "src/a file.rs:42: ")
        draft.wrappedValue += "handle errors\n"
        ui.quote(path: "README.md", line: nil, into: key)
        ui.quote(path: "old.rs", line: 3, into: key)
        #expect(draft.wrappedValue == "src/a file.rs:42: handle errors\nREADME.md: \nold.rs:3: ")
        ui.quote(path: "two\nlines", line: 4, into: key)
        #expect(draft.wrappedValue.hasSuffix("\n\"two\\nlines\":4: "))
        #expect(ui.reviseDraft(for: .init(id: key.id, runID: UUID())).wrappedValue.isEmpty)
        #expect(ui.reviseDraft(for: .init(id: key.id + 1, runID: key.runID)).wrappedValue.isEmpty)
        ui.sidebarSearchQuery = "existing"
        ui.diffSheet = key
        ui.focusFind()
        #expect(ui.diffSearchFocusToken == 1 && ui.sidebarSearchFocusToken == 0)
        ui.diffSheet = nil
        let splitRun = RunRecord(title: "split", databasePath: "/fixture", workDirPath: "/work", projectPath: nil, checkCommand: [])
        let split = SplitPane(run: splitRun, side: .trailing, sourceStore: WorkbenchStore(preview: true))
        ui.splitPane = split
        split.ui.diffSheet = .init(id: key.id, runID: splitRun.id)
        ui.focusFind()
        #expect(split.ui.diffSearchFocusToken == 1 && ui.sidebarSearchFocusToken == 0)
        split.ui.diffSheet = nil
        ui.focusFind()
        #expect(ui.sidebarSearchFocusToken == 1 && ui.sidebarSearchQuery == "existing")
    }

    @Test @MainActor func decisionsStayBoundToTheReviewedCandidateAndItsCodingAncestors() throws {
        let snapshot = try JSONDecoder().decode(SnapshotWire.self, from: Data(#"""
        {"tasks":[{"id":1,"agent":"codex","status":"completed","instruction":"A"},
                  {"id":2,"agent":"agy","role":"code","status":"completed","instruction":"B"},
                  {"id":3,"agent":"integrator","status":"completed","instruction":"Join"},
                  {"id":4,"agent":"claude","status":"completed","instruction":"Other"}],
         "edges":[{"from":1,"to":3},{"from":2,"to":3}],"status":"completed","cursor":12,
         "active_review_task_id":3,"active_review_revision":2}
        """#.utf8))
        let reviewed = snapshot.tasks[2]
        #expect(snapshot.feedbackRecipients(for: reviewed).map(\.id) == [1, 2])
        #expect(snapshot.canRevise(snapshot.tasks[0]) && snapshot.canRevise(snapshot.tasks[1]))
        #expect(!snapshot.canRevise(reviewed) && !snapshot.canRevise(snapshot.tasks[3]))
        let store = WorkbenchStore(preview: true)
        store.snapshot = snapshot
        store.selectedRunID = UUID()
        let review = ReviewWire(taskID: 3, attempt: 1, commit: "tested", reviewRevision: 2,
                                diff: patch, diffTruncated: false, checkLog: nil, logTruncated: false)
        store.taskReviews[3] = review
        let target = try #require(ApprovalTarget(store: store, review: review))
        #expect(target.isCurrent(in: store))
        store.snapshot?.activeReviewRevision = 3
        #expect(!target.isCurrent(in: store))
        store.snapshot?.activeReviewRevision = 2
        store.snapshot?.activeReviewTaskID = 7
        #expect(!target.isCurrent(in: store))
    }
}
