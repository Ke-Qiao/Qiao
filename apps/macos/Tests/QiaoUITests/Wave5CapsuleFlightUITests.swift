import Foundation
import Testing
@testable import QiaoKit
@testable import QiaoUI

@MainActor
@Suite("Wave 5 replay, ROI and composer interactions")
struct Wave5CapsuleFlightUITests {
    @Test func ganttScrubberAlignsAttemptsActivityAndSimultaneousEvents() throws {
        let json = #"""
        {"run_started_at":"2026-01-01T01:00:00.000Z","run_ended_at":null,"total_duration_ms":4000,
         "critical_path_task_ids":[7],"bottleneck_task_id":7,"spans":[
          {"task_id":7,"node_slug":"code","agent":"codex","attempt":1,"status":"failed",
           "queued_at":"2026-01-01T01:00:00Z","started_at":"2026-01-01T01:00:01Z","ended_at":"2026-01-01T01:00:02Z",
           "wait_ms":1000,"active_ms":1000,"input_tokens":null,"output_tokens":0,"activity_count":2},
          {"task_id":7,"node_slug":"code","agent":"codex","attempt":2,"status":"queued","queued_at":null,
           "started_at":null,"ended_at":null,"wait_ms":0,"active_ms":0,"activity_count":0}]}
        """#
        let timeline = try JSONDecoder().decode(TimelineWire.self, from: Data(json.utf8))
        let span = timeline.spans[0]
        #expect(span.id != timeline.spans[1].id)
        #expect(span.inputTokens == nil && span.outputTokens == 0)
        #expect(timeline.criticalPathTaskIDs == [span.taskID] && timeline.bottleneckTaskID == span.taskID)
        let events = [
            RunEventWire(seq: 1, taskID: 7, kind: "task_created", status: "queued", timestamp: "2026-01-01T01:00:00Z"),
            RunEventWire(seq: 2, taskID: 7, kind: "task_status", status: "claimed", timestamp: "2026-01-01T01:00:01Z"),
            RunEventWire(seq: 3, taskID: 7, kind: "snapshot", status: "queued", timestamp: "2026-02-02T01:00:00Z")
        ]
        let activity = [AgentActivityEventWire(seq: 1, kind: "turn_started", timestamp: "2026-01-01T01:00:01Z")]
        let plot = FlightPlot(timeline, events: events, activity: [span.id: .init(taskID: span.taskID, attempt: span.attempt, events: activity)])
        #expect(plot.segment(start: span.queuedAt, length: span.waitMs) == 0...0.25)
        #expect(plot.segment(start: span.startedAt, length: span.activeMs) == 0.25...0.5)
        #expect(plot.segment(start: timeline.spans[1].queuedAt, length: 0) == nil)
        #expect(plot.fraction(-10) == 0 && plot.fraction(5000) == 1)
        #expect(plot.markers(at: 999).map(\.id) == ["event-1"])
        #expect(Set(plot.markers(at: 1000).map(\.id)) == Set(["event-2", "activity-7-1-1"]))
        #expect(plot.markers.count == 3)
    }

    @Test func absentTimingAndMetricsWithNoSamplesHaveFiniteScales() throws {
        let json = #"{"run_started_at":null,"total_duration_ms":0,"critical_path_task_ids":[],"spans":[]}"#
        let timeline = try JSONDecoder().decode(TimelineWire.self, from: Data(json.utf8))
        let plot = FlightPlot(timeline, events: [], activity: [:])
        #expect(plot.fraction(0) == 0 && plot.markers(at: 0).isEmpty)
        for metric in ROIMetric.allCases { #expect(metric.scale(for: []) == 1) }
    }

    @Test func roiBarsCompareFullGroupIdentityAndExcludeCachedReadsFromTokenTotals() throws {
        let metrics = #""attempts":4,"completed_attempts":2,"failed_attempts":1,"first_pass_rate":0.5,"avg_revisions_per_task":0.25,"median_active_ms":1500,"total_input_tokens":120,"total_output_tokens":30,"cache_read_tokens":60,"approved_runs":1"#
        let json = """
        {"project":"/p","library":"/runs","skipped":1,"truncated":true,
         "summary":{"total_runs":3,"approved_runs":1,"failed_runs":0,"total_revisions":1},
         "groups":[{"agent":"codex","model":"m","reasoning_effort":"high",\(metrics)},
                   {"agent":"codex","model":"m","reasoning_effort":null,\(metrics)},
                   {"agent":"codex","model":null,"reasoning_effort":null,\(metrics)}]}
        """
        let report = try JSONDecoder().decode(ROIAnalyticsWire.self, from: Data(json.utf8))
        let first = try #require(report.groups.first)
        #expect(Set(report.groups.map(\.id)).count == 3)
        #expect(ROIMetric.firstPass.scale(for: report.groups) == 1)
        #expect(ROIMetric.firstPass.value(first) == 0.5 && ROIMetric.revisions.value(first) == 0.25)
        #expect(ROIMetric.duration.value(first) == 1500 && ROIMetric.tokens.scale(for: report.groups) == 150)
        #expect(first.cacheReadTokens == 60 && report.skipped == 1 && report.truncated)
    }

    @Test func sessionHandoffOpensTheRightProjectAndANewComposerClearsIt() async throws {
        let store = WorkbenchStore(preview: true)
        let ui = UIState()
        let session = ExternalAgentSession(id: "session", agent: "agy", title: "Repair parser",
                                           projectPath: "/demo", updatedAt: Date(), summaryPreview: "必须保持格式。")
        ui.openHandoff(from: session, in: store)
        let clock = ContinuousClock()
        let deadline = clock.now + .seconds(2)
        while !ui.isPresentingComposer, clock.now < deadline { try await Task.sleep(for: .milliseconds(5)) }
        #expect(ui.prefilledProjectPath == "/demo" && ui.prefilledOrchestrationMode == "auto")
        #expect(ui.prefilledRequest == session.title && ui.prefilledCapsule?.constraints == ["必须保持格式。"])
        ui.openComposer()
        #expect(ui.prefilledCapsule == nil)
        #expect(FlowMode.available(in: store).contains(.flight))
        store.backendCapabilities.remove(.timeline)
        #expect(!FlowMode.available(in: store).contains(.flight))
    }
}
