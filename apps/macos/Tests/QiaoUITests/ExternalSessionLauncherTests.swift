import Foundation
import QiaoKit
import Testing
@testable import QiaoUI

struct ExternalSessionLauncherTests {
    @Test func openOriginalSession() throws {
        let fm = FileManager.default
        let root = fm.temporaryDirectory.appendingPathComponent("Qiao's test \(UUID())", isDirectory: true)
        try fm.createDirectory(at: root, withIntermediateDirectories: true)
        defer { try? fm.removeItem(at: root) }
        let executable = root.appendingPathComponent("Fixture CLI")
        try Data("#!/bin/sh\nprintf '%s\\n' \"$@\" > received\n".utf8).write(to: executable)
        try fm.setAttributes([.posixPermissions: 0o700], ofItemAtPath: executable.path)
        let id = UUID().uuidString.lowercased()
        func session(_ role: String, id: String) -> ExternalAgentSession {
            ExternalAgentSession(id: id, agent: role, title: "Example", projectPath: root.path, updatedAt: Date())
        }
        for (role, argument) in [("codex", "resume"), ("claude", "--resume")] {
            let target = session(role, id: id)
            let script = try #require(target.terminalResumeScript(executable: executable.path))
            let file = root.appendingPathComponent("launch.command")
            try Data(script.utf8).write(to: file)
            let process = Process()
            process.executableURL = URL(fileURLWithPath: "/bin/sh")
            process.arguments = [file.path]
            try process.run()
            process.waitUntilExit()
            #expect(process.terminationStatus == 0)
            #expect(!fm.fileExists(atPath: file.path))
            let args = try String(contentsOf: root.appendingPathComponent("received"), encoding: .utf8)
            #expect(args == "\(argument)\n\(id)\n")
        }
        #expect(session("codex", id: id).codexThreadURL?.absoluteString == "codex://threads/\(id)")
        #expect(session("codex", id: "new").codexThreadURL == nil)
        #expect(session("claude", id: "--help").terminalResumeScript(executable: executable.path) == nil)
        #expect(session("agy", id: id).terminalResumeScript(executable: executable.path) == nil)
    }
}
