import Foundation
import Testing
@testable import QiaoKit

struct RetryWireTests {
    @Test func oldAndNewSnapshotsDecode() throws {
        let legacy = #"{"tasks":[{"id":1,"agent":"codex","status":"queued","instruction":"work"}],"edges":[],"status":"pending","cursor":1}"#
        let old = try JSONDecoder().decode(SnapshotWire.self, from: Data(legacy.utf8))
        let task = try #require(old.tasks.first)
        #expect(old.nextRetryAtMs == nil && old.agentCooldowns.isEmpty)
        #expect(task.retryAfterMs == nil && task.retryErrorClass == nil && task.retryReason == nil)
        #expect(task.autoRetriesUsed == nil && task.autoRetriesMax == nil)

        let current = """
        {"tasks":[{"id":1,"agent":"codex","status":"queued","instruction":"work","retry_after_ms":2000000000000,
        "retry_error_class":"rate_limit","retry_reason":"Try again","auto_retries_used":2,"auto_retries_max":5}],
        "edges":[],"status":"pending","cursor":2,"next_retry_at_ms":2000000000000,"agent_cooldowns":[
        {"agent":"codex","ready_at_ms":2000000000000,"error_class":"rate_limit","reason":"Try again"}]}
        """
        let snapshot = try JSONDecoder().decode(SnapshotWire.self, from: Data(current.utf8))
        let queued = try #require(snapshot.tasks.first)
        #expect(snapshot.nextRetryAtMs == 2_000_000_000_000 && queued.retryAfterMs == snapshot.nextRetryAtMs)
        #expect(queued.retryErrorClass == "rate_limit" && queued.retryReason == "Try again")
        #expect(queued.autoRetriesUsed == 2 && queued.autoRetriesMax == 5)
        #expect(snapshot.agentCooldowns == [.init(agent: "codex", readyAtMs: 2_000_000_000_000, errorClass: "rate_limit", reason: "Try again")])
        #expect(try JSONDecoder().decode(SnapshotWire.self, from: JSONEncoder().encode(snapshot)) == snapshot)
    }
}
