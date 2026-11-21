import Foundation
import Testing
@testable import QiaoKit

struct AttemptRecoveryTests {
    @Test func readsLaunchDetailsPerAttemptAndAcceptsOlderRuns() throws {
        let json = """
        [{"number":1,"status":"abandoned","native_process":{"cwd":"/custom/old","worker_pid":18,"native_pid":27}},
         {"number":2,"status":"claimed"}]
        """
        let attempts = try JSONDecoder().decode([AttemptWire].self, from: Data(json.utf8))
        let original = try #require(attempts.first?.nativeProcess)
        #expect(original.cwd == "/custom/old")
        #expect(original.workerPID == 18)
        #expect(original.nativePID == 27)
        #expect(attempts.last?.nativeProcess == nil)
    }

    @Test func inspectsRecordedDirectoryEvenWhenAnExpectedWorktreeExists() async throws {
        let temp = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        let recorded = temp.appendingPathComponent("direct assignment")
        let expected = temp.appendingPathComponent("5-codex-1")
        defer { try? FileManager.default.removeItem(at: temp) }
        for path in [recorded, expected] {
            try FileManager.default.createDirectory(at: path, withIntermediateDirectories: true)
            let git = Process()
            git.executableURL = URL(fileURLWithPath: "/usr/bin/git")
            git.arguments = ["init", "-q", path.path]
            try git.run()
            git.waitUntilExit()
            #expect(git.terminationStatus == 0)
        }
        try Data("old attempt".utf8).write(to: recorded.appendingPathComponent("partial.txt"))
        let outside = temp.appendingPathComponent("outside.txt")
        try Data("outside the worktree".utf8).write(to: outside)
        try FileManager.default.createSymbolicLink(at: recorded.appendingPathComponent("outside-link"), withDestinationURL: outside)
        let task = TaskWire(id: 5, agent: "codex", instruction: "work", status: "claimed", token: nil, result: nil)
        let live = await LiveWorkProbe.inspect(task: task, attempt: 1, workDir: temp.path,
                                              baseCommit: nil, recordedCWD: recorded.path)
        #expect(live.worktreePath == recorded.path)
        #expect(live.touchedFiles.map(\.path) == ["outside-link", "partial.txt"])
        #expect(live.liveDiff.contains("old attempt"))
        #expect(!live.liveDiff.contains("outside the worktree"))
        #expect(live.headCommit == nil)
        let missing = temp.appendingPathComponent("removed").path
        let removed = await LiveWorkProbe.inspect(task: task, attempt: 1, workDir: temp.path,
                                                 baseCommit: nil, recordedCWD: missing)
        #expect(removed.worktreePath == missing)
        #expect(!removed.worktreeExists)
        let fallback = try #require(LiveWorkProbe.expectedWorktreePath(
            workDir: temp.path, task: task, attempt: 1, parsedResult: .none))
        #expect(URL(fileURLWithPath: fallback).path == expected.path)
    }

    @Test func importedTemplatesUseTheRustFieldContract() throws {
        func decode(_ json: String) throws -> PipelineWire {
            try JSONDecoder().decode(PipelineWire.self, from: Data(json.utf8))
        }
        let node = #""id":"plan","agent":"agy","instruction":"plan""#
        let dispatch = #""dispatch":{"agents":["codex"],"max_tasks":1}"#
        let valid = #"{"nodes":[{\#(node),\#(dispatch)}]}"#
        let pipeline = try decode(valid)
        #expect(pipeline.nodes.first?.needs == [])
        #expect(pipeline.nodes.first?.dispatch?.agents == ["codex"])
        for invalid in [
            #"{"nodes":[{\#(node),"needs":null}]}"#,
            #"{"nodes":[{\#(node),"need":[]}]}"#,
            valid.replacingOccurrences(of: #""max_tasks":1"#, with: #""max_tasks":1,"limit":2"#),
            #"{"nodes":[{\#(node)}],"unexpected":true}"#
        ] {
            #expect(throws: DecodingError.self) { _ = try decode(invalid) }
        }
    }
}
