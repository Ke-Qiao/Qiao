import Foundation
import Testing
@testable import QiaoKit

struct ConversationWireTests {
    @Test func olderBackendOmitsConversationCapability() throws {
        let data = Data(#"{"cursor":0,"status":"pending","tasks":[],"edges":[]}"#.utf8)
        let snapshot = try JSONDecoder().decode(SnapshotWire.self, from: data)
        #expect(snapshot.canContinueConversation == nil)
    }

    @Test @MainActor func continueAndSelectTheNewTurnThroughRealIPC() async throws {
        let binary = try #require(BackendLocator.resolve())
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: root) }
        let db = root.appendingPathComponent("run.sqlite")
        let client = QiaoIPCClient(executableURL: binary, databaseURL: db)
        let store = WorkbenchStore(preview: true, persistsIndex: false)
        store.activeClient = client
        defer { Task { await client.close() } }
        let parent = try await client.enqueue(agent: "agy", instruction: "想设计一套工作流")

        func answer(_ task: Int64, _ text: String) throws {
            let frame = try CodingTaskFixture.call(binary: binary, db: db, tool: "claim_task", arguments: [:])
            let claim = try #require(frame["task"] as? [String: Any])
            let token = try #require(claim["token"] as? String)
            try #require(claim["id"] as? Int64 == task)
            _ = try CodingTaskFixture.call(binary: binary, db: db, tool: "complete_task",
                                           arguments: ["id": task, "token": token, "result": text])
        }
        try answer(parent.id, "有哪些步骤？\n\nUser request\n这是历史记录")
        #expect(try await client.snapshot().canContinueConversation == true)
        let message = "加入审核\n\nUser request\n这是本轮输入的一部分"
        let reply = try await client.continueTask(taskID: parent.id, message: message, agent: "agy")
        let snap = try await client.snapshot()
        #expect(reply.nodeKey == "reply-2" && reply.role == "plan")
        #expect(snap.canContinueConversation == false)
        let prompt = EffectiveAgentPrompt.build(for: reply, in: snap)
        #expect(prompt.parsed.userRequest == message)
        #expect(!prompt.parsed.coreInstruction.contains("Conversation history"))
        #expect(prompt.rawPrompt == reply.instruction && prompt.rawPrompt.contains("有哪些步骤？"))

        try answer(reply.id, "已加入审核。")
        try await store.continueConversation(fromTaskID: reply.id, message: "加入截止日期")
        let third = try #require(store.selectedTask)
        #expect(third.nodeKey == "reply-3" && third.agent == reply.agent)
        #expect(third.status == "queued" && store.snapshot?.canContinueConversation == false)
        #expect(ParsedTaskInstruction.parse(third.instruction).userRequest == "加入截止日期")
    }
}
