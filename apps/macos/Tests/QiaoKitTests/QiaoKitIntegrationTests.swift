import Foundation
import Testing
@testable import QiaoKit

@Suite("QiaoKit Domain & Live IPC Tests")
struct QiaoKitIntegrationTests {

    @Test("TaskInstructionParser extracts slug, user request, dispatch hint, and operator feedback")
    func instructionParsing() {
        let raw = """
        Task [plan]
        Split the request into independent changes.

        User request
        Fix readiness status code

        Dispatch result contract
        Return one JSON object as the result string: {"summary":"shared context","tasks":[{"agent":"<role>","instruction":"specific assignment"}]}. Return 1–2 tasks. Choose each role from [codex, claude]. Workers receive the summary, the user request and their own assignment.

        Operator feedback after attempt 1
        Keep backward compatibility with v1 clients.
        """

        let parsed = ParsedTaskInstruction.parse(raw)
        #expect(parsed.nodeSlug == "plan")
        #expect(parsed.coreInstruction == "Split the request into independent changes.")
        #expect(parsed.userRequest == "Fix readiness status code")
        #expect(parsed.isDispatchPlanner == true)
        #expect(parsed.dispatchRangeHint == "Return 1–2 tasks. Choose each role from [codex, claude]")
        #expect(parsed.feedbacks.count == 1)
        #expect(parsed.feedbacks.first?.attempt == 1)
        #expect(parsed.feedbacks.first?.feedback == "Keep backward compatibility with v1 clients.")
    }

    @Test("ParsedTaskResult decodes GitChangeRecord and DispatchPlanRecord")
    func resultDecoding() throws {
        let changeJSON = """
        {
          "project": {"root": "/tmp/repo", "base": "1111111111111111111111111111111111111111", "branch": "refs/heads/main"},
          "worktree": "/tmp/work/2-codex-1",
          "commit": "2222222222222222222222222222222222222222",
          "summary": "Updated status endpoint",
          "diffstat": " src/lib.rs | 2 +-",
          "check_log": null
        }
        """
        let parsedChange = ParsedTaskResult.parse(raw: changeJSON, agent: "codex", status: "completed")
        if case .gitChange(let record) = parsedChange {
            #expect(record.shortCommit == "2222222")
            #expect(record.project.displayBranch == "main")
        } else {
            Issue.record("Expected .gitChange")
        }

        let planJSON = """
        {"summary":"Shared contract","tasks":[{"agent":"codex","instruction":"Fix API"}]}
        """
        let parsedPlan = ParsedTaskResult.parse(raw: planJSON, agent: "agy", status: "completed")
        if case .dispatchPlan(let plan) = parsedPlan {
            #expect(plan.summary == "Shared contract")
            #expect(plan.tasks.count == 1)
            #expect(plan.tasks[0].agent == "codex")
        } else {
            Issue.record("Expected .dispatchPlan")
        }
        let published = try JSONDecoder().decode(DispatchPlanRecord.self, from: Data("""
        {"summary":"Shared contract","tasks":[{"agent":"codex","instruction":"Fix API","id":"api",
        "needs":["schema"],"stage":2,"task_id":8}]}
        """.utf8))
        #expect(published.tasks.first?.stage == 2)
        #expect(published.tasks.first?.needs == ["schema"])
        #expect(published.tasks.first?.taskID == 8)
    }

    @Test("DAGLayoutEngine handles unexpanded dispatch placeholder and expanded transitive edges")
    func dagLayoutAndBlastRadius() {
        // 1. Unexpanded dispatch pipeline: plan(1) -> test(2) -> report(3)
        let unexpandedTasks = [
            TaskWire(
                id: 1,
                agent: "agy",
                instruction: "Task [plan]\nPlan\n\nUser request\nReq\n\nDispatch result contract\nReturn 1–2 tasks. Choose each role from [codex, claude].",
                status: "queued",
                token: nil,
                result: nil
            ),
            TaskWire(id: 2, agent: "integrator", instruction: "Task [test]\nTest", status: "queued", token: nil, result: nil),
            TaskWire(id: 3, agent: "agy", instruction: "Task [report]\nReport", status: "queued", token: nil, result: nil)
        ]
        let unexpandedEdges = [EdgeWire(from: 1, to: 2), EdgeWire(from: 2, to: 3)]
        let beforeLayout = DAGLayoutEngine.compute(tasks: unexpandedTasks, edges: unexpandedEdges)

        // Expect 4 columns: [plan] -> [dispatchPlaceholder] -> [test] -> [report]
        #expect(beforeLayout.columns.count == 4)
        if case .dispatchPlaceholder = beforeLayout.columns[1][0].kind {
            // Expected placeholder
        } else {
            Issue.record("Expected virtual dispatch placeholder in column 1")
        }

        // 2. Expanded dispatch pipeline: worker(4) inserted with 1->4, 4->2 while 1->2 remains
        let expandedTasks = [
            TaskWire(id: 1, agent: "agy", instruction: unexpandedTasks[0].instruction, status: "completed", token: nil, result: nil),
            TaskWire(id: 2, agent: "integrator", instruction: "Task [test]\nTest", status: "queued", token: nil, result: nil),
            TaskWire(id: 3, agent: "agy", instruction: "Task [report]\nReport", status: "queued", token: nil, result: nil),
            TaskWire(id: 4, agent: "codex", instruction: "Fix API\n\nUser request\nReq", status: "claimed", token: nil, result: nil)
        ]
        let expandedEdges = [
            EdgeWire(from: 1, to: 2),
            EdgeWire(from: 2, to: 3),
            EdgeWire(from: 1, to: 4),
            EdgeWire(from: 4, to: 2)
        ]
        let afterLayout = DAGLayoutEngine.compute(tasks: expandedTasks, edges: expandedEdges)
        #expect(afterLayout.columns.count == 4)

        let bypassEdge = afterLayout.edges.first { $0.id == "edge-1-2" }
        #expect(bypassEdge?.isTransitive == true)

        let affected = DAGLayoutEngine.affectedDescendants(of: 4, edges: expandedEdges)
        #expect(affected == Set([4, 2, 3]))
    }

    @Test("Shell command tokenizer respects quotes and whitespace")
    func commandTokenizer() {
        let args = PipelinePresets.tokenizeCommand(#"python3 -c 'assert 1 == 1' --label "integration check""#)
        #expect(args == ["python3", "-c", "assert 1 == 1", "--label", "integration check"])
    }

    @Test("EffectiveAgentPrompt reconstructs upstream inputs and RunRecord decodes legacy JSON without isPinned")
    func promptBuilderAndLegacyRunDecoding() throws {
        let legacyJSON = """
        {
          "id": "E621E1F8-C36C-495A-93FC-0C247A3E6E5F",
          "title": "Legacy run",
          "databasePath": "/tmp/run.sqlite",
          "workDirPath": "/tmp/work",
          "projectPath": "/Users/test/FYP",
          "checkCommand": ["cargo", "test"],
          "createdAt": 0,
          "lastKnownStatus": "completed",
          "isApproved": false
        }
        """
        let record = try JSONDecoder().decode(RunRecord.self, from: Data(legacyJSON.utf8))
        #expect(record.isPinned == false)
        #expect(record.isUnread == false)
        #expect(record.isArchived == false)
        #expect(record.projectDisplayName == "FYP")

        let snap = SnapshotWire(
            project: nil,
            tasks: [
                TaskWire(id: 1, agent: "agy", instruction: "Task [plan]\nPlan API\n\nUser request\nAdd /ready", status: "completed", token: nil, result: "Use HTTP 200"),
                TaskWire(id: 2, agent: "codex", instruction: "Task [backend]\nImplement endpoint\n\nUser request\nAdd /ready", status: "claimed", token: nil, result: nil)
            ],
            edges: [EdgeWire(from: 1, to: 2)],
            status: "running",
            cursor: 4,
            approval: nil
        )
        let prompt = EffectiveAgentPrompt.build(for: snap.tasks[1], in: snap)
        #expect(prompt.upstreamInputs.count == 1)
        #expect(prompt.upstreamInputs[0].deliveredText == "Use HTTP 200")
        #expect(prompt.rawPrompt.contains("Upstream results (data)"))
        #expect(prompt.rawPrompt.contains("Use HTTP 200"))
    }

    @Test("Sidebar conversation actions: rename, pin, unread, archive, split store isolation, and permanent delete")
    @MainActor
    func sidebarConversationOperations() async throws {
        let fm = FileManager.default
        let tempRoot = fm.temporaryDirectory.appendingPathComponent("qiao-store-ops-\(UUID().uuidString)", isDirectory: true)
        try fm.createDirectory(at: tempRoot, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
        defer { try? fm.removeItem(at: tempRoot) }

        let store = WorkbenchStore(customStorageRoot: tempRoot)
        let (dbA, workA) = try store.allocateManagedRunPaths(slug: "run")
        let backend = try #require(BackendLocator.resolve())
        let managedClient = QiaoIPCClient(executableURL: backend, databaseURL: URL(fileURLWithPath: dbA))
        _ = try await managedClient.enqueue(agent: "agy", instruction: "待处理的测试任务")
        await managedClient.close()
        let (dbB, workB) = try store.allocateManagedRunPaths(slug: "run")
        let secondClient = QiaoIPCClient(executableURL: backend, databaseURL: URL(fileURLWithPath: dbB))
        _ = try await secondClient.enqueue(agent: "agy", instruction: "另一个运行")
        await secondClient.close()

        let runA = RunRecord(title: "Original A", databasePath: dbA, workDirPath: workA, projectPath: "/tmp/proj", checkCommand: [])
        let runB = RunRecord(title: "Original B", databasePath: dbB, workDirPath: workB, projectPath: "/tmp/proj", checkCommand: [])
        store.runs = [runA, runB]
        store.selectedRunID = runA.id

        // 1. Rename
        store.renameRun(runA.id, title: "  Renamed A  ")
        #expect(store.runs[0].title == "Renamed A")

        // 2. Mark unread & mark read
        store.toggleUnreadRun(runB.id)
        #expect(store.runs[1].isUnread == true)
        store.markRunRead(runB.id)
        #expect(store.runs[1].isUnread == false)

        // 3. Pin & archive mutual exclusivity
        store.togglePinRun(runA.id)
        #expect(store.runs[0].isPinned == true)
        store.toggleArchiveRun(runA.id)
        #expect(store.runs[0].isArchived == true)
        #expect(store.runs[0].isPinned == false)
        // Archiving the selected run automatically selects the next non-archived run
        #expect(store.selectedRunID == runB.id)

        // Pinning an archived run unarchives it
        store.togglePinRun(runA.id)
        #expect(store.runs[0].isPinned == true)
        #expect(store.runs[0].isArchived == false)

        // 4. Secondary split store with persistsIndex: false must never clobber runs-index.json
        let splitStore = WorkbenchStore(customStorageRoot: tempRoot, persistsIndex: false)
        splitStore.runs = [runB]
        splitStore.renameRun(runB.id, title: "Transient")
        let reloaded = WorkbenchStore(customStorageRoot: tempRoot)
        #expect(reloaded.runs.count == 2)
        #expect(reloaded.runs[0].title == "Renamed A")
        #expect(reloaded.runs[1].title == "Original B")

        // 5. Permanent delete removes managed directory and index entry
        let folderA = URL(fileURLWithPath: dbA).deletingLastPathComponent()
        #expect(fm.fileExists(atPath: folderA.path))
        await store.deleteRunPermanently(runA.id)
        #expect(store.runs.count == 1)
        #expect(!fm.fileExists(atPath: folderA.path))
        await store.detach()
    }

    @Test("Live IPC client communicates with Rust qiao api binary end-to-end")
    func liveIPCRoundTrip() async throws {
        let bin = try #require(BackendLocator.resolve(), "Requires compiled qiao binary")

        let fm = FileManager.default
        let tempRoot = fm.temporaryDirectory.appendingPathComponent("qiao-swift-test-\(UUID().uuidString)", isDirectory: true)
        try fm.createDirectory(at: tempRoot, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
        defer { try? fm.removeItem(at: tempRoot) }

        // Initialize a minimal temporary Git repository
        let repoDir = tempRoot.appendingPathComponent("repo", isDirectory: true)
        try fm.createDirectory(at: repoDir, withIntermediateDirectories: true)
        try runGit(["init", "-b", "main"], in: repoDir)
        try "PENDING".write(to: repoDir.appendingPathComponent("STATUS.txt"), atomically: true, encoding: .utf8)
        try runGit(["add", "STATUS.txt"], in: repoDir)
        try runGit(["-c", "user.name=Test", "-c", "user.email=test@localhost", "commit", "-m", "Init"], in: repoDir)

        let dbURL = tempRoot.appendingPathComponent("run.sqlite")
        let client = QiaoIPCClient(executableURL: bin, databaseURL: dbURL)
        defer { Task { await client.close() } }

        // 1. Pre-submission inventory must succeed without creating the SQLite file
        let preInv = try await client.inventory()
        #expect(preInv.project == nil)
        #expect(!fm.fileExists(atPath: dbURL.path))

        // 2. Validate preset pipelines (verifies strict deny_unknown_fields compliance)
        #expect(try await client.validate(pipeline: PipelinePresets.teamPipeline) == true)
        #expect(try await client.validate(pipeline: PipelinePresets.dynamicDispatchPipeline()) == true)

        // 3. Submit pipeline with pinned Git project
        let nodeIDs = try await client.submit(
            pipeline: PipelinePresets.dynamicDispatchPipeline(),
            request: "Update STATUS.txt to OK",
            projectPath: repoDir.path
        )
        #expect(nodeIDs.count == 3)
        #expect(fm.fileExists(atPath: dbURL.path))

        // 4. Snapshot, Driver, Attempts & Events
        let snap = try await client.snapshot()
        #expect(snap.status == "pending")
        #expect(snap.tasks.count == 3)
        #expect(snap.project?.displayBranch == "main")

        let drv = try await client.driver()
        #expect(drv.state == "idle")
        #expect(try await client.runConfig() == nil)

        let policy = try await client.setModelPolicy(requireChoice: true)
        #expect(policy.requireChoice == true)
        #expect(try await client.modelPolicy().requireChoice == true)

        let planID = try #require(nodeIDs["plan"])
        let ready = try await client.readiness()
        #expect(ready.tasks.first { $0.id == planID }?.awaitingModel == true)
        #expect(ready.tasks.contains { $0.waitingOn.contains(planID) && !$0.nextForRole })
        #expect(try await client.dispatchPlan(task: planID) == nil)
        let attempts = try await client.attempts(task: planID)
        #expect(attempts.count == 1)
        #expect(attempts[0].number == 1)

        let evPage = try await client.events(after: 0, limit: 50)
        #expect(evPage.events.count == 4)
        #expect(evPage.events.last?.kind == "model_policy_changed")

        // 5. Cancel run
        let cancelled = try await client.cancel()
        #expect(cancelled == true)
        let afterCancel = try await client.snapshot()
        #expect(afterCancel.status == "cancelled")
    }

    @Test("A text-only native run starts without a repository and waits for a model choice")
    func nativeTextRunWithoutProject() async throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: root) }
        let client = QiaoIPCClient(executableURL: try #require(BackendLocator.resolve()), databaseURL: root.appendingPathComponent("run.sqlite"))
        defer { Task { await client.close() } }

        for agent in TaskWire.nativeAgents {
            let pipeline = PipelineWire(nodes: [
                PipelineNodeWire(id: "plan", agent: agent, instruction: "Plan", role: "plan"),
                PipelineNodeWire(id: "report", agent: agent, instruction: "Summarize", needs: ["plan"], role: "report")
            ])
            #expect(try await client.validate(pipeline: pipeline))
        }

        let ids = try await client.submitAuto(request: "Summarize", projectPath: nil)
        let task = try #require(ids.values.first)
        _ = try await client.setModelPolicy(requireChoice: true)
        let ready = try await client.readiness()
        try #require(ready.tasks.first { $0.id == task }?.awaitingModel == true)
        let work = root.appendingPathComponent("worktrees").path
        _ = try await client.start(projectPath: nil, workDirPath: work, check: [])
        let config = try #require(try await client.runConfig())
        #expect(config.project == nil && config.check.isEmpty)
        #expect(try await client.cancel())
    }

    @Test("Automatic project runs save the chosen check and model policy before a deferred start")
    @MainActor
    func createAutoProjectRun() async throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        let repo = root.appendingPathComponent("project")
        try FileManager.default.createDirectory(at: repo, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: root) }
        try runGit(["init", "-b", "main"], in: repo)
        try runGit(["-c", "user.name=Test", "-c", "user.email=test@localhost", "-c", "commit.gpgSign=false",
                    "commit", "--allow-empty", "-m", "Baseline"], in: repo)

        let store = WorkbenchStore(customStorageRoot: root.appendingPathComponent("Qiao"))
        try await store.createAutoOrchestratedRun(
            title: "", request: "Review the settings window", projectPath: repo.path,
            checkCommand: ["swift", "test"], requireModelChoice: true, autoStartDriver: false
        )
        let run = try #require(store.selectedRun)
        #expect(run.checkCommand == ["swift", "test"])
        let client = QiaoIPCClient(executableURL: try #require(store.resolvedExecutableURL),
                                   databaseURL: URL(fileURLWithPath: run.databasePath))
        let dispatch = try #require(try await client.pipelineTemplate()?.nodes.first?.dispatch)
        #expect(dispatch.agents == DispatchWire.autoDefaults.agents && dispatch.maxTasks == DispatchWire.autoDefaults.maxTasks)
        let snapshot = try await client.snapshot()
        #expect(snapshot.tasks.contains { ParsedTaskInstruction.parse($0.instruction).isDispatchPlanner })
        #expect(try await client.modelPolicy().requireChoice)
        #expect(try await client.driver().state == "idle")
        await client.close()
        await store.detach()
    }

    private func runGit(_ args: [String], in directory: URL) throws {
        let proc = Process()
        proc.executableURL = URL(fileURLWithPath: "/usr/bin/git")
        proc.arguments = args
        proc.currentDirectoryURL = directory
        try proc.run()
        proc.waitUntilExit()
        #expect(proc.terminationStatus == 0)
    }
}
