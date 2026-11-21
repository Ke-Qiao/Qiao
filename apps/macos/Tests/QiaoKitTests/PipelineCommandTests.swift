import Foundation
import QiaoKit
import Testing

@Suite
struct PipelineCommandTests {
    @Test func editableCommandPreservesEveryArgument() {
        let arguments = [
            "tool", "", "two words", "it's quoted", #""quoted""#, "trailing\\",
            #"C:\some path\file.txt"#, "$HOME", "\t", "两行\n文字", ""
        ]
        #expect(PipelinePresets.tokenizeCommand(PipelinePresets.displayCommand(arguments)) == arguments)
        #expect(PipelinePresets.tokenizeCommand(#"tool '' "" 'a b' c\ d"#) == ["tool", "", "", "a b", "c d"])
        #expect(PipelinePresets.displayCommand(["cargo", "test", "--offline"]) == "cargo test --offline")
    }

    @Test func reopeningStartSheetPreservesAFailingCheck() throws {
        let stored = PipelinePresets.tokenizeCommand("sh -c 'true && false'")
        let reopened = PipelinePresets.tokenizeCommand(PipelinePresets.displayCommand(stored))
        #expect(reopened == ["sh", "-c", "true && false"])
        let shell = Process()
        shell.executableURL = URL(fileURLWithPath: "/bin/sh")
        shell.arguments = Array(reopened.dropFirst())
        try shell.run()
        shell.waitUntilExit()
        #expect(shell.terminationStatus == 1)
    }
}
