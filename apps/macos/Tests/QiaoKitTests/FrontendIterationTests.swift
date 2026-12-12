import Foundation
import Testing
@testable import QiaoKit

@Suite("DriverLogProbe UTF-8 Tail Truncation Tests")
struct DriverLogProbeTests {

    @Test("Large Chinese UTF-8 log (> 256 KiB) truncates cleanly across all byte offsets without mojibake")
    func utf8SafeLargeLogTail() async throws {
        let fm = FileManager.default
        let tempDir = fm.temporaryDirectory.appendingPathComponent("qiao-log-probe-\(UUID().uuidString)", isDirectory: true)
        try fm.createDirectory(at: tempDir, withIntermediateDirectories: true)
        defer { try? fm.removeItem(at: tempDir) }

        let logURL = tempDir.appendingPathComponent("driver.log")
        let line = "【执行器日志】阶段校验正在运行：编译后端工作树并核对候选提交哈希与中文多字节边界 🚀\n"
        let repeatedCount = (300 * 1024) / line.utf8.count + 16
        let suffixMarker = "=== 尾部完整标记：退出码 101 ===\n"
        let fullText = String(repeating: line, count: repeatedCount) + suffixMarker
        let fullData = Data(fullText.utf8)
        #expect(fullData.count > 256 * 1024)
        try fullData.write(to: logURL)

        // Test 4 consecutive byte caps so at least two cut right inside 3-byte/4-byte UTF-8 sequences
        for delta in 0..<4 {
            let cap = 128 * 1024 - delta
            let tail = try #require(await DriverLogProbe.readTail(at: logURL.path, maxBytes: cap))
            #expect(tail.isTruncated == true)
            #expect(!tail.content.contains("\u{FFFD}"), "Truncated tail at cap \(cap) must never contain replacement char")
            #expect(tail.content.hasSuffix(suffixMarker))
            #expect(tail.content.utf8.count <= cap)
        }
    }

    @Test("Small log file returns complete content without truncation")
    func smallLogNotTruncated() async throws {
        let fm = FileManager.default
        let tempDir = fm.temporaryDirectory.appendingPathComponent("qiao-log-small-\(UUID().uuidString)", isDirectory: true)
        try fm.createDirectory(at: tempDir, withIntermediateDirectories: true)
        defer { try? fm.removeItem(at: tempDir) }

        let logURL = tempDir.appendingPathComponent("driver.log")
        let sample = "driver started\nall checks green\n"
        try Data(sample.utf8).write(to: logURL)

        let tail = try #require(await DriverLogProbe.readTail(at: logURL.path, maxBytes: 128 * 1024))
        #expect(tail.isTruncated == false)
        #expect(tail.content == sample)
    }
}

@Suite("PipelineTemplateStore CRUD & Strict Wire Contract Tests")
struct PipelineTemplateStoreTests {

    @Test("Historical dispatch templates preserve the original limits without spawning worker tasks twice")
    func historicalDispatchDraft() throws {
        let planner = TaskWire(id: 1, agent: "agy",
            instruction: "Task [Plan.v2]\nPlan\n\nDispatch result contract\nReturn 1–4 tasks. Choose each role from [codex].",
            status: "completed", token: nil, result: nil)
        let check = TaskWire(id: 2, agent: "integrator", instruction: "Task [check]\nTest",
                             status: "completed", token: nil, result: nil)
        let code = TaskWire(id: 3, agent: "codex", instruction: "Make the change",
                            status: "completed", token: nil, result: nil)
        let snap = SnapshotWire(project: nil, tasks: [planner, check, code],
            edges: [EdgeWire(from: 1, to: 2), EdgeWire(from: 1, to: 3), EdgeWire(from: 3, to: 2)],
            status: "completed", cursor: 3, approval: nil)
        let dynamic = PipelineTemplateStore.extractDraft(from: snap, dispatchedWorkers: [3])
        #expect(dynamic.nodes.count == 2)
        #expect(dynamic.nodes[0].id == "Plan.v2")
        #expect(dynamic.nodes[0].dispatch == DispatchWire(agents: ["codex"], maxTasks: 4))
        #expect(dynamic.nodes[1].needs == ["Plan.v2"])
        let fixed = PipelineTemplateStore.extractDraft(from: snap)
        #expect(fixed.nodes.count == 3 && fixed.nodes[0].dispatch == nil)
        #expect(fixed.nodes[1].needs == ["codex"])
        _ = try PipelineDraftAnalyzer.validateStructure(fixed).get()
    }

    @Test("AGY coding survives template storage, requires a Git project, and can feed integration")
    @MainActor
    func agyCodingRoleRoundTrips() throws {
        let oldJSON = #"{"nodes":[{"id":"plan","agent":"agy","instruction":"Plan"}]}"#
        let old = try JSONDecoder().decode(PipelineWire.self, from: Data(oldJSON.utf8))
        #expect(old.nodes[0].role == nil)
        #expect(old.requiresProject == false)
        let reencoded = String(decoding: try JSONEncoder().encode(old), as: UTF8.self)
        #expect(!reencoded.contains("\"role\""))

        let frontend = try JSONDecoder().decode(PipelineWire.self, from: Data(#"{"nodes":[{"id":"frontend","agent":"agy","role":"code","instruction":"Implement the UI"}]}"#.utf8))
        #expect(frontend.requiresProject)
        let pipeline = PipelineWire(nodes: frontend.nodes + [
            PipelineNodeWire(id: "test", agent: "integrator", instruction: "Test", needs: ["frontend"])
        ])
        #expect(try PipelineDraftAnalyzer.validateStructure(pipeline).get() == 2)
        #expect(PipelineDraftAnalyzer.previewLayout(for: pipeline).edges.contains { $0.isCodingLineage })

        let temp = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: temp) }
        let store = PipelineTemplateStore(customDirectory: temp)
        let saved = try store.save(name: "AGY 前端", summary: "", pipeline: pipeline)
        #expect(try PipelineTemplateStore.importPipeline(from: store.fileURL(for: saved)) == pipeline)
        #expect(PipelineTemplateStore(customDirectory: temp).templates.first?.pipeline.nodes.first?.role == "code")
    }

    @Test("Native harnesses run text roles without Git and code roles through integration")
    func nativeTaskRoles() throws {
        for agent in TaskWire.nativeAgents {
            for role in ["plan", "review", "report"] {
                let pipeline = PipelineWire(nodes: [PipelineNodeWire(id: "text", agent: agent, instruction: "Read", role: role)])
                #expect(pipeline.needsDriver && !pipeline.requiresProject)
                let task = TaskWire(id: 1, agent: agent, instruction: "Read", status: "completed", token: nil, result: "ready", role: role)
                #expect(task.isNative && !task.isCodingRole && !task.isReviewableGitTask)
            }
            let pipeline = PipelineWire(nodes: [
                PipelineNodeWire(id: "code", agent: agent, instruction: "Implement"),
                PipelineNodeWire(id: "check", agent: "integrator", instruction: "Verify", needs: ["code"])
            ])
            #expect(pipeline.needsDriver && pipeline.requiresProject)
            #expect(try PipelineDraftAnalyzer.validateStructure(pipeline).get() == 2)
            var dynamic = PipelinePresets.dynamicDispatchPipeline(allowedAgents: [agent])
            dynamic.nodes[0].agent = agent
            _ = try PipelineDraftAnalyzer.validateStructure(dynamic).get()
        }
        #expect(PipelinePresets.teamPipeline.nodes.last?.role == "report")
    }

    @Test("Desktop jobs keep their evidence requirements and use only a local driver")
    func desktopTasksAndCapabilities() throws {
        #expect(TaskWire.adapterKind(for: "agy") == "mcp")
        #expect(TaskWire.adapterKind(for: "agy-cli") == "native")
        for agent in TaskWire.desktopAgents {
            #expect(TaskWire.adapterKind(for: agent) == "desktop_app")
            let node = PipelineNodeWire(id: "verify", agent: agent, instruction: "Test", role: "report",
                                        requireBrowser: true, requireComputerUse: true)
            let pipeline = PipelineWire(nodes: [node])
            let data = try JSONEncoder().encode(pipeline)
            let text = String(decoding: data, as: UTF8.self)
            #expect(text.contains("require_browser") && text.contains("require_computer_use"))
            #expect(try JSONDecoder().decode(PipelineWire.self, from: data) == pipeline)
            #expect(pipeline.needsDriver && !pipeline.requiresProject)
            #expect(try PipelineDraftAnalyzer.validateStructure(pipeline).get() == 1)
            let code = PipelineWire(nodes: [PipelineNodeWire(id: "edit", agent: agent, instruction: "Code")])
            #expect(code.needsDriver && code.requiresProject)
            var invalid = pipeline
            invalid.nodes[0].runsOn = PlacementWire(node: "remote")
            #expect((try? PipelineDraftAnalyzer.validateStructure(invalid).get()) == nil)
            invalid = pipeline
            invalid.nodes[0].model = "cli-only"
            #expect((try? PipelineDraftAnalyzer.validateStructure(invalid).get()) == nil)
            invalid = pipeline
            invalid.nodes[0].agent = "codex"
            #expect((try? PipelineDraftAnalyzer.validateStructure(invalid).get()) == nil)
        }
    }

    @Test("AGY handoff targets a run, task and attempt without changing legacy run bindings")
    @MainActor
    func agyCodingHandoffUsesManagedRunOrExplicitBinding() throws {
        let temp = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: temp) }
        let store = WorkbenchStore(customStorageRoot: temp, persistsIndex: false)
        let paths = try store.allocateManagedRunPaths()
        let run = RunRecord(title: "Run", databasePath: paths.dbPath, workDirPath: paths.workDirPath,
                            projectPath: nil, checkCommand: [])
        let folder = URL(fileURLWithPath: paths.dbPath).deletingLastPathComponent().lastPathComponent
        let task = try JSONDecoder().decode(TaskWire.self, from: Data(#"{"id":7,"agent":"agy","role":"code","node_key":"backend","instruction":"Implement API","status":"queued"}"#.utf8))
        #expect(task.isAGYCodingRole && !task.isNativeCodingRole)
        let snap = SnapshotWire(project: nil, tasks: [task], edges: [], status: "pending", cursor: 1, approval: nil)
        #expect(PipelineTemplateStore.extractDraft(from: snap).nodes.first?.id == "backend")
        #expect(PipelineTemplateStore.extractDraft(from: snap).nodes.first?.role == "code")

        let prompt = try #require(store.agyCodingPrompt(for: run, task: task, attempt: 2))
        #expect(prompt.contains("{\"attempt\":2,\"id\":7,\"run\":\"\(folder)\"}"))
        #expect(prompt.contains("finish_code"))
        #expect(prompt.contains("code_status") && prompt.contains("这两个工具都传入与领取时相同的 run"))
        #expect(prompt.contains("编码状态仍为 claimed 才可原样重发 finish_code"))
        #expect(prompt.contains("先立即查询（不传 wait_seconds）") && prompt.contains("wait_seconds: 30"))
        #expect(prompt.contains("集成状态为 completed 且返回提交号才算 Qiao 复测通过"))
        #expect(prompt.contains("集成状态为 queued 或 claimed 时只报等待结果"))
        #expect(prompt.contains("not_included") && prompt.contains("integrations 为空表示未配置下游集成"))
        #expect(prompt.contains("在本聊天分别汇报"))
        let config = try #require(store.agyCodingMCPConfig(for: run))
        #expect(config == store.agyCodingMCPConfig())
        #expect(config.contains("--library") && !config.contains(folder))
        #expect(store.mcpServerJSONSnippet(for: run)?.contains("qiao-inbox") == true)

        let imported = RunRecord(title: "Imported", databasePath: "/tmp/unmanaged/run.sqlite",
                                 workDirPath: "/tmp/unmanaged/worktrees", projectPath: nil, checkCommand: [], isImported: true)
        let explicit = try #require(store.agyCodingPrompt(for: imported, task: task, attempt: 2))
        let fixed = try #require(store.agyCodingMCPConfig(for: imported))
        let server = "qiao-code-" + imported.id.uuidString.lowercased().replacingOccurrences(of: "-", with: "")
        #expect(explicit.contains(server) && fixed.contains(server))
        #expect(explicit.contains("{\"attempt\":2,\"id\":7}") && !explicit.contains("\"run\":"))
        #expect(explicit.contains("code_status") && explicit.contains("这两个工具都不要传 run"))
        #expect(fixed.contains("--coding-work-dir") && !fixed.contains("--coding-library"))
        let planner = TaskWire(id: 8, agent: "agy", instruction: "Plan", status: "queued", token: nil, result: nil)
        #expect(store.agyCodingPrompt(for: run, task: planner, attempt: 2) == nil)

        let result = #"{"project":{"root":"/tmp/repo","base":"base"},"worktree":"/tmp/tree","commit":"candidate","summary":"Implemented API","diffstat":"1 file changed"}"#
        if case .gitChange(let change) = ParsedTaskResult.parse(raw: result, agent: "agy", status: "completed", role: task.role) {
            #expect(change.commit == "candidate")
        } else {
            Issue.record("An AGY coding result should surface its Git candidate")
        }
        #expect(ParsedTaskResult.parse(raw: result, agent: "agy", status: "completed") == .text(result))
    }

    @Test("Saved template file on disk is pure PipelineWire JSON with zero extraneous metadata fields")
    @MainActor
    func crudAndStrictWireFormat() throws {
        let fm = FileManager.default
        let tempDir = fm.temporaryDirectory.appendingPathComponent("qiao-templates-\(UUID().uuidString)", isDirectory: true)
        try fm.createDirectory(at: tempDir, withIntermediateDirectories: true)
        defer { try? fm.removeItem(at: tempDir) }

        let store = PipelineTemplateStore(customDirectory: tempDir)
        #expect(store.templates.isEmpty)

        // 1. Save template
        let saved = try store.save(
            name: "前后端双审管线",
            summary: "规划 -> 并行编码 -> 集成 -> 汇报",
            pipeline: PipelinePresets.teamPipeline
        )
        #expect(store.templates.count == 1)

        // 2. Verify physical JSON file has ONLY {"nodes": [...]} and passes strict PipelineWire decoder
        let rawFileURL = store.fileURL(for: saved)
        let rawData = try Data(contentsOf: rawFileURL)
        let topObject = try #require(try JSONSerialization.jsonObject(with: rawData) as? [String: Any])
        #expect(Set(topObject.keys) == Set(["nodes"]))
        let decodedStrict = try JSONDecoder().decode(PipelineWire.self, from: rawData)
        #expect(decodedStrict == PipelinePresets.teamPipeline)

        // 3. Reload from fresh store instance
        let reloadedStore = PipelineTemplateStore(customDirectory: tempDir)
        #expect(reloadedStore.templates.count == 1)
        #expect(reloadedStore.templates[0].meta.name == "前后端双审管线")
        #expect(reloadedStore.templates[0].pipeline == PipelinePresets.teamPipeline)

        // 4. Rename
        try reloadedStore.rename(id: saved.id, name: "更新后的双审管线", summary: "新说明")
        #expect(reloadedStore.templates[0].meta.name == "更新后的双审管线")
        #expect(reloadedStore.templates[0].meta.summary == "新说明")

        // 5. Export & import
        let exportedURL = tempDir.appendingPathComponent("exported-cli.json")
        try PipelineTemplateStore.export(PipelinePresets.dynamicDispatchPipeline(), to: exportedURL)
        let imported = try PipelineTemplateStore.importPipeline(from: exportedURL)
        #expect(imported == PipelinePresets.dynamicDispatchPipeline())

        // 6. Delete removes both index entry and JSON file
        try reloadedStore.delete(id: saved.id)
        #expect(reloadedStore.templates.isEmpty)
        #expect(!fm.fileExists(atPath: rawFileURL.path))
    }

    @Test("PipelineDraftAnalyzer catches cycles and missing coding ancestors, and extracts drafts from snapshots")
    func analyzerValidationAndReverseExtraction() {
        // Valid team pipeline -> 4 stages
        if case .success(let stages) = PipelineDraftAnalyzer.validateStructure(PipelinePresets.teamPipeline) {
            #expect(stages == 4)
        } else {
            Issue.record("Expected teamPipeline to pass structural validation")
        }

        // Cyclic pipeline -> rejected
        let cyclic = PipelineWire(nodes: [
            PipelineNodeWire(id: "a", agent: "agy", instruction: "Step A", needs: ["b"]),
            PipelineNodeWire(id: "b", agent: "agy", instruction: "Step B", needs: ["a"])
        ])
        if case .failure(let err) = PipelineDraftAnalyzer.validateStructure(cyclic) {
            #expect(err.code == "cycle_detected")
        } else {
            Issue.record("Expected cyclic pipeline to fail")
        }

        // Integrator without coding upstream -> rejected
        let badIntegrator = PipelineWire(nodes: [
            PipelineNodeWire(id: "plan", agent: "agy", instruction: "Plan"),
            PipelineNodeWire(id: "test", agent: "integrator", instruction: "Merge", needs: ["plan"])
        ])
        if case .failure(let err) = PipelineDraftAnalyzer.validateStructure(badIntegrator) {
            #expect(err.code == "integrator_no_coding")
        } else {
            Issue.record("Expected integrator without coding upstream to fail")
        }

        // Reverse extraction from historical snapshot
        let snap = SnapshotWire(
            project: nil,
            tasks: [
                TaskWire(id: 1, agent: "agy", instruction: "Task [plan]\nPlan work\n\nUser request\nFix bug", status: "completed", token: nil, result: nil),
                TaskWire(id: 2, agent: "codex", instruction: "Task [backend]\nCode fix\n\nUser request\nFix bug", status: "completed", token: nil, result: nil),
                TaskWire(id: 3, agent: "integrator", instruction: "Task [test]\nRun check\n\nUser request\nFix bug", status: "completed", token: nil, result: nil)
            ],
            edges: [EdgeWire(from: 1, to: 2), EdgeWire(from: 2, to: 3)],
            status: "completed",
            cursor: 6,
            approval: nil
        )
        let extracted = PipelineTemplateStore.extractDraft(from: snap)
        #expect(extracted.nodes.map(\.id) == ["plan", "backend", "test"])
        #expect(extracted.nodes[1].needs == ["plan"])
        #expect(extracted.nodes[2].needs == ["backend"])
        #expect(extracted.nodes[1].instruction == "Code fix")
    }
}

@Suite("DAG Keyboard Navigation Tests")
struct DAGNavigationTests {

    @Test("Navigates horizontal Left -> Right linear chain, two-branch diamond, and unexpanded dispatch placeholder topology")
    func keyboardNavigationTopologies() {
        // 1. Horizontal linear chain: stage 0 (1) -> stage 1 (2) -> stage 2 (3)
        let chainTasks = [
            TaskWire(id: 1, agent: "agy", instruction: "Task [plan]\nP", status: "completed", token: nil, result: nil),
            TaskWire(id: 2, agent: "codex", instruction: "Task [code]\nC", status: "claimed", token: nil, result: nil),
            TaskWire(id: 3, agent: "agy", instruction: "Task [report]\nR", status: "queued", token: nil, result: nil)
        ]
        let chainLayout = DAGLayoutEngine.compute(
            tasks: chainTasks,
            edges: [EdgeWire(from: 1, to: 2), EdgeWire(from: 2, to: 3)]
        )
        #expect(chainLayout.neighborTaskID(from: nil, direction: .right) == 1)
        #expect(chainLayout.neighborTaskID(from: 1, direction: .left) == 1)
        #expect(chainLayout.neighborTaskID(from: 1, direction: .right) == 2)
        #expect(chainLayout.neighborTaskID(from: 2, direction: .right) == 3)
        #expect(chainLayout.neighborTaskID(from: 3, direction: .right) == 3)
        #expect(chainLayout.neighborTaskID(from: 3, direction: .left) == 2)

        // 2. Horizontal diamond: plan(1) -> [claude(2) over codex(3) stacked vertically] -> test(4) -> report(5)
        let diamondTasks = [
            TaskWire(id: 1, agent: "agy", instruction: "Task [plan]\nP", status: "completed", token: nil, result: nil),
            TaskWire(id: 2, agent: "claude", instruction: "Task [frontend]\nF", status: "completed", token: nil, result: nil),
            TaskWire(id: 3, agent: "codex", instruction: "Task [backend]\nB", status: "completed", token: nil, result: nil),
            TaskWire(id: 4, agent: "integrator", instruction: "Task [test]\nT", status: "completed", token: nil, result: nil),
            TaskWire(id: 5, agent: "agy", instruction: "Task [report]\nR", status: "completed", token: nil, result: nil)
        ]
        let diamondLayout = DAGLayoutEngine.compute(
            tasks: diamondTasks,
            edges: [
                EdgeWire(from: 1, to: 2),
                EdgeWire(from: 1, to: 3),
                EdgeWire(from: 2, to: 4),
                EdgeWire(from: 3, to: 4),
                EdgeWire(from: 4, to: 5)
            ]
        )
        #expect(diamondLayout.neighborTaskID(from: 1, direction: .right) == 2)
        #expect(diamondLayout.neighborTaskID(from: 2, direction: .down) == 3)
        #expect(diamondLayout.neighborTaskID(from: 3, direction: .down) == 3)
        #expect(diamondLayout.neighborTaskID(from: 3, direction: .up) == 2)
        #expect(diamondLayout.neighborTaskID(from: 3, direction: .right) == 4)
        #expect(diamondLayout.neighborTaskID(from: 4, direction: .right) == 5)
        #expect(diamondLayout.neighborTaskID(from: 5, direction: .left) == 4)
        #expect(diamondLayout.neighborTaskID(from: 4, direction: .left) == 2)

        // 3. Unexpanded dispatch with virtual placeholder: plan(1) -> [slot] -> test(2) -> report(3)
        let dispatchTasks = [
            TaskWire(
                id: 1,
                agent: "agy",
                instruction: "Task [plan]\nPlan\n\nDispatch result contract\nReturn 1–2 tasks. Choose each role from [codex, claude].",
                status: "queued",
                token: nil,
                result: nil
            ),
            TaskWire(id: 2, agent: "integrator", instruction: "Task [test]\nT", status: "queued", token: nil, result: nil),
            TaskWire(id: 3, agent: "agy", instruction: "Task [report]\nR", status: "queued", token: nil, result: nil)
        ]
        let dispatchLayout = DAGLayoutEngine.compute(
            tasks: dispatchTasks,
            edges: [EdgeWire(from: 1, to: 2), EdgeWire(from: 2, to: 3)]
        )
        #expect(dispatchLayout.columns.count == 4)
        // Must skip virtual dispatch placeholder in stage column 1
        #expect(dispatchLayout.neighborTaskID(from: 1, direction: .right) == 2)
        #expect(dispatchLayout.neighborTaskID(from: 2, direction: .left) == 1)
    }
}

@Suite("RunAttentionTracker Edge-Triggered Deduplication Tests")
struct RunAttentionNotifierTests {

    @Test("Same (runID, taskID, attempt) fires once across polls, and re-fires when retried into attempt + 1")
    func deduplicationAndRetryReTrigger() {
        var tracker = RunAttentionTracker()
        let run = RunRecord(
            title: "重构鉴权中间件",
            databasePath: "/tmp/auth.sqlite",
            workDirPath: "/tmp/auth-work",
            projectPath: "/tmp/repo",
            checkCommand: ["cargo", "test"],
            lastKnownStatus: "failed"
        )
        let failedSnap = SnapshotWire(
            project: ProjectWire(root: "/tmp/repo", base: "1111111", branch: "refs/heads/main"),
            tasks: [
                TaskWire(id: 2, agent: "codex", instruction: "Task [backend]\nImpl", status: "failed", token: nil, result: "exit 1")
            ],
            edges: [],
            status: "failed",
            cursor: 5,
            approval: nil
        )

        // First poll on attempt 1 (backgrounded) -> triggers once
        let firstBatch = tracker.evaluate(
            run: run,
            snapshot: failedSnap,
            driverStatus: nil,
            modelPolicy: nil,
            sessions: [],
            attemptNumbers: [2: 1],
            isFocusedByOperator: false
        )
        #expect(firstBatch.count == 1)
        #expect(firstBatch[0].dedupKey == "task_failed:\(run.id.uuidString):2:1")

        // Second poll with identical state -> suppressed (0 events)
        let secondBatch = tracker.evaluate(
            run: run,
            snapshot: failedSnap,
            driverStatus: nil,
            modelPolicy: nil,
            sessions: [],
            attemptNumbers: [2: 1],
            isFocusedByOperator: false
        )
        #expect(secondBatch.isEmpty)

        // Retry enters attempt 2 and fails again -> triggers cleanly for attempt 2!
        let retryFailedBatch = tracker.evaluate(
            run: run,
            snapshot: failedSnap,
            driverStatus: nil,
            modelPolicy: nil,
            sessions: [],
            attemptNumbers: [2: 2],
            isFocusedByOperator: false
        )
        #expect(retryFailedBatch.count == 1)
        #expect(retryFailedBatch[0].dedupKey == "task_failed:\(run.id.uuidString):2:2")
    }

    @Test("Focused runs suppress redundant banners while recording seen keys, and badge count excludes archived/approved")
    func focusSuppressionAndBadgeCount() {
        var tracker = RunAttentionTracker()
        let runA = RunRecord(title: "A", databasePath: "/tmp/a", workDirPath: "/tmp/wa", projectPath: nil, checkCommand: [], lastKnownStatus: "failed")
        let runB = RunRecord(title: "B", databasePath: "/tmp/b", workDirPath: "/tmp/wb", projectPath: nil, checkCommand: [], lastKnownStatus: "completed", isApproved: false)
        let runC = RunRecord(title: "C", databasePath: "/tmp/c", workDirPath: "/tmp/wc", projectPath: nil, checkCommand: [], lastKnownStatus: "completed", isApproved: true)
        let runD = RunRecord(title: "D", databasePath: "/tmp/d", workDirPath: "/tmp/wd", projectPath: nil, checkCommand: [], lastKnownStatus: "failed", isArchived: true)

        #expect(RunAttentionTracker.pendingAttentionBadgeCount(for: [runA, runB, runC, runD]) == 2)

        let awaitingPolicy = ModelPolicyWire(
            requireChoice: true,
            awaiting: [AwaitingModelWire(taskID: 3, agent: "codex", attempt: 1)]
        )
        let snap = SnapshotWire(
            project: nil,
            tasks: [TaskWire(id: 3, agent: "codex", instruction: "Task [code]\nCode", status: "queued", token: nil, result: nil)],
            edges: [],
            status: "running",
            cursor: 2,
            approval: nil
        )

        // Seen while operator is already viewing the run -> returns empty AND marks seen
        let whileFocused = tracker.evaluate(
            run: runA,
            snapshot: snap,
            driverStatus: nil,
            modelPolicy: awaitingPolicy,
            sessions: [],
            isFocusedByOperator: true
        )
        #expect(whileFocused.isEmpty)

        // Switching away later does NOT retroactively spam for the already-seen state
        let afterUnfocus = tracker.evaluate(
            run: runA,
            snapshot: snap,
            driverStatus: nil,
            modelPolicy: awaitingPolicy,
            sessions: [],
            isFocusedByOperator: false
        )
        #expect(afterUnfocus.isEmpty)
    }
}
