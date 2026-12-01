import CryptoKit
import Foundation
import SwiftUI
import Testing
@testable import QiaoKit
@testable import QiaoUI

@Suite("Wave 4 review controls")
struct Wave4ReviewDeliveryUITests {
    @MainActor private func reviewStore() throws -> (WorkbenchStore, ReviewCandidate) {
        let store = WorkbenchStore(preview: true)
        store.selectedRunID = UUID()
        store.snapshot = try JSONDecoder().decode(SnapshotWire.self, from: Data(#"""
        {"status":"completed","cursor":1,"active_review_revision":4,"active_review_task_id":3,
         "tasks":[{"id":3,"agent":"integrator","instruction":"verify","status":"completed"}],"edges":[]}
        """#.utf8))
        store.taskReviews[3] = ReviewWire(taskID: 3, attempt: 2, commit: "abc", reviewRevision: 4, diff: "",
                                          diffTruncated: false, checkLog: nil, logTruncated: false)
        return (store, try #require(ReviewCandidate(store: store, review: store.taskReviews[3])))
    }

    @MainActor @Test func linesHunksAndPureDeletionsUseTheReviewedNewSide() async throws {
        let (store, candidate) = try reviewStore()
        let patch = """
        diff --git a/Screen.swift b/Screen.swift
        --- a/Screen.swift
        +++ b/Screen.swift
        @@ -4,3 +4,3 @@
        -button1
        +red
         gap
        -button2
        +blue
        @@ -10 +9,0 @@
        -obsolete
        diff --git a/removed b/removed
        deleted file mode 100644
        --- a/removed
        +++ /dev/null
        @@ -1 +0,0 @@
        -gone
        """
        let document = await DiffParser().parse(patch)
        let attribution = try JSONDecoder().decode(DiffAttributionWire.self, from: Data(#"""
        {"task_id":3,"commit":"abc","files":[{"path":"Screen.swift","owners":[
          {"task_id":1,"node_slug":"color","agent":"codex","attempt":2},{"task_id":2,"node_slug":"theme","agent":"claude","attempt":1}],
          "hunks":[{"new_start":4,"new_count":1,"attributed_task_id":1,"attributed_agent":"codex","ambiguous":false},
                   {"new_start":6,"new_count":1,"attributed_task_id":2,"attributed_agent":"claude","ambiguous":false},
                   {"new_start":9,"new_count":0,"ambiguous":true}]},
         {"path":"removed","owners":[],"hunks":[{"new_start":0,"new_count":0,"ambiguous":true}]}]}
        """#.utf8))
        let index = InlineDiffIndex(document: document, attribution: attribution, candidate: candidate)
        let lines = document.files.flatMap(\.lines)
        func location(_ text: String) throws -> InlineCommentLocation {
            let line = try #require(lines.first { $0.text == text })
            return try #require(index.locations[line.id])
        }
        #expect(index.fileAgents[0] == ["claude", "codex"])
        let hunk = try location("@@ -4,3 +4,3 @@")
        #expect(hunk.lines == 4...6 && hunk.automaticTask == nil && hunk.agents == ["claude", "codex"])
        #expect(hunk.comment(body: "fix", override: nil) == nil)
        let comment = try #require(hunk.comment(body: "  fix  ", override: 2))
        #expect(comment.overrideTaskID == 2 && comment.lineStart == 4 && comment.lineEnd == 6 && comment.body == "fix")
        #expect(try location("red").automaticTask == 1)
        #expect(try location("button2").lines == 6...6)
        #expect(try location("blue").comment(body: "   ", override: nil) == nil)
        #expect(try location("obsolete").lines == 9...9)
        #expect(try location("gone").lines == 1...1)
        let gap = try #require(lines.first { $0.text == "gap" })
        #expect(index.locations[gap.id] == nil)

        store.addInlineComment(comment, to: candidate)
        #expect(store.inlineComments[candidate] == [comment])
        store.removeInlineComment(at: 0, from: candidate)
        #expect(store.inlineComments[candidate]?.isEmpty == true)
        store.snapshot?.activeReviewRevision = 5
        store.addInlineComment(comment, to: candidate)
        #expect(store.inlineComments[candidate]?.isEmpty == true)
    }

    @Test func visualComparisonVerifiesTheDisplayedBytesAndMissingSides() throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: root) }
        let file = root.appendingPathComponent("icon.svg")
        let bytes = Data(#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"/>"#.utf8)
        try bytes.write(to: file)
        let digest = SHA256.hash(data: bytes).map { String(format: "%02x", $0) }.joined()
        func pair(_ status: String, before: Bool, after: Bool, hash: String) throws -> PreviewArtifactsWire.Pair {
            var wire: [String: Any] = ["name": "icon.svg", "status": status, "changed": status != "unchanged"]
            if before { wire["baseline_path"] = file.path; wire["baseline_sha256"] = hash }
            if after { wire["candidate_path"] = file.path; wire["candidate_sha256"] = hash }
            return try JSONDecoder().decode(PreviewArtifactsWire.Pair.self, from: JSONSerialization.data(withJSONObject: wire))
        }
        let added = try pair("added", before: false, after: true, hash: digest)
        let removed = try pair("removed", before: true, after: false, hash: digest)
        let unchanged = try pair("unchanged", before: true, after: true, hash: digest)
        #expect(try VerifiedSnapshotImages.read(added).before == nil)
        #expect(try VerifiedSnapshotImages.read(removed).after == nil)
        #expect(try VerifiedSnapshotImages.read(unchanged).before == bytes)
        #expect(NSImage(data: bytes)?.size == CGSize(width: 10, height: 10))
        #expect(removed.status.label == "已删除" && unchanged.status.label == "未变化")
        let incomplete = try pair("changed", before: false, after: true, hash: digest)
        #expect(throws: QiaoAPIError.self) { try VerifiedSnapshotImages.read(incomplete) }
        try Data("changed after preview".utf8).write(to: file)
        #expect(throws: QiaoAPIError.self) { try VerifiedSnapshotImages.read(added) }
    }

    @MainActor @Test func dividerAndDeliveryControlsRespectTheirBounds() throws {
        #expect(VisualDiffSliderView.fraction(at: -5, width: 100) == 0)
        #expect(VisualDiffSliderView.fraction(at: 25, width: 100) == 0.25)
        #expect(VisualDiffSliderView.fraction(at: 150, width: 100) == 1)
        #expect(VisualDiffSliderView.fraction(at: 20, width: 0) == 0.5)
        #expect(!PRBranchOptions(target: " ", base: "main").canCreatePR)
        #expect(!PRBranchOptions(target: " main", base: "main ").canCreatePR)
        let branch = PRBranchOptions(target: " review/ui ", base: " ")
        #expect(branch.canCreatePR && branch.target == "review/ui" && branch.base == nil)
        let gates = PreviewGateOptions(snapshotCommand: ["./capture", "two words", "{out_dir}"], snapshotDir: "screens",
                                       previewCommand: ["./runtime", ""])
        #expect(PreviewCommandDraft(gates).options == gates)
        #expect(PreviewCommandDraft().options == PreviewGateOptions())
        let (store, candidate) = try reviewStore()
        #expect(candidate.isCurrent(in: store))
        store.selectedRunID = UUID()
        #expect(!candidate.isCurrent(in: store))
    }

    @MainActor @Test func renderedDividerRevealsTheCorrectSourcePixels() throws {
        func swatch(_ color: NSColor) -> NSImage {
            NSImage(size: CGSize(width: 200, height: 100), flipped: false) { rect in
                color.setFill()
                rect.fill()
                return true
            }
        }
        let before = swatch(.red), after = swatch(.blue)
        func redAtCenter(split: CGFloat, sideBySide: Bool = false, x: Int = 100) throws -> Bool {
            let canvas = SnapshotImageCanvas(before: before, after: after, name: "fixture", sideBySide: sideBySide,
                                             split: .constant(split)).frame(width: 200, height: 100)
            let renderer = ImageRenderer(content: canvas)
            renderer.scale = 1
            let bitmap = NSBitmapImageRep(cgImage: try #require(renderer.cgImage))
            let pixel = try #require(bitmap.colorAt(x: x, y: 50)?.usingColorSpace(.deviceRGB))
            try #require(abs(pixel.redComponent - pixel.blueComponent) > 0.8)
            return pixel.redComponent > pixel.blueComponent
        }
        #expect(try redAtCenter(split: 0.75))
        #expect(try !redAtCenter(split: 0.25))
        #expect(try redAtCenter(split: 0.25, sideBySide: true, x: 25))
        #expect(try !redAtCenter(split: 0.75, sideBySide: true, x: 175))
    }
}
