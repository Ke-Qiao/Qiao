import Foundation
import Testing
@testable import QiaoKit
@testable import QiaoUI

@MainActor
@Suite("Phase 2 desktop editor and launch actions")
struct WorkbenchEditorTests {
    @Test func modelEffortAndTakeoverRoundTripWithNodeAndPipelineSettings() async throws {
        let source = #"""
        {"default_model":"base","default_effort":"medium","on_conflict":{"agent":"claude","reasoning_effort":"low"},
         "retry_policy":{"max_retries":1,"backoff_secs":0,"retry_on":["timeout"]},
         "nodes":[{"id":"code","agent":"codex","model":"chosen","reasoning_effort":"ultra","allow_takeover":true,
                   "instruction":"implement","idle_timeout_secs":100,"max_wall_time_secs":300,
                   "retry_policy":{"max_retries":1,"backoff_secs":1,"retry_on":["timeout"]}},
                  {"id":"gate","agent":"integrator","needs":["code"],"instruction":"verify",
                   "checks":[{"name":"first","command":"true"},{"name":"second","command":["make","test"],"wall_timeout_secs":60}]}]}
        """#
        let original = try JSONDecoder().decode(PipelineWire.self, from: Data(source.utf8))
        var editor = PipelineEditorModel(pipeline: original)
        #expect(editor.toPipelineWire() == original && original.integratorsHaveChecks)
        editor.nodes[0].id = "frontend"
        editor.nodes[0].model = "edited"
        editor.nodes[0].reasoningEffort = "high"
        editor.nodes[0].allowTakeover = false
        let copy = editor.duplicateNode(at: 0)
        let copied = editor.toPipelineWire().nodes[copy]
        #expect(copied.model == "edited" && copied.reasoningEffort == "high" && copied.allowTakeover == false)
        editor.setAgent(at: copy, to: "agy-cli")
        #expect(editor.nodes[copy].reasoningEffort == nil && editor.nodes[copy].model == nil)
        editor.nodes[copy].reasoningEffort = "max"
        let updated = editor.toPipelineWire()
        let data = try PipelineTemplateStore.encodePurePipeline(updated)
        let json = try #require(JSONSerialization.jsonObject(with: data) as? [String: Any])
        let nodes = try #require(json["nodes"] as? [[String: Any]])
        #expect(nodes[0]["reasoning_effort"] as? String == "high" && nodes[0]["allow_takeover"] as? Bool == false)
        #expect(nodes[copy]["max_wall_time_secs"] as? Int == 300 && nodes[copy]["retry_policy"] != nil)
        #expect(updated.nodes.last?.needs == ["frontend"] && updated.integratorsHaveChecks)
        #expect(try JSONDecoder().decode(PipelineWire.self, from: data) == updated)
        let store = WorkbenchStore(preview: true)
        try await store.validatePipeline(updated)
        editor.setAgent(at: editor.nodes.count - 1, to: "agy")
        #expect(!editor.toPipelineWire().nodes.last!.hasConfiguredChecks)
        let legacy = PipelineWire(nodes: [.init(id: "old", agent: "agy", instruction: "go")])
        let legacyText = String(decoding: try PipelineTemplateStore.encodePurePipeline(PipelineEditorModel(pipeline: legacy).toPipelineWire()), as: UTF8.self)
        #expect(!legacyText.contains("reasoning_effort") && !legacyText.contains("allow_takeover"))
        var web = PipelineEditorModel(pipeline: legacy)
        web.setAgent(at: 0, to: "chatgpt-web")
        web.nodes[0].model = "thinking"
        try await store.validatePipeline(web.toPipelineWire())
    }

    @Test func rerunOpensInlineCustomComposerAndPlainNewRunClearsItsPrefill() async throws {
        let store = DemoData.makeStore(.running), ui = UIState()
        let run = try #require(store.selectedRun)
        let expected = try await store.draftForRerun(run)
        ui.openRerun(run, in: store)
        let limit = ContinuousClock.now + .seconds(2)
        while !ui.isPresentingComposer && ContinuousClock.now < limit { try await Task.sleep(for: .milliseconds(5)) }
        #expect(ui.isPresentingComposer && ui.prefilledOrchestrationMode == "custom")
        #expect(ui.prefilledPipeline == expected.pipeline && ui.prefilledCheck == expected.checkCommand)
        #expect(ui.prefilledCheckMode == expected.checkMode)
        #expect(ui.prefilledRequest == expected.request && ui.prefilledProjectPath == expected.projectPath)
        #expect(store.selectedRunID == run.id)
        ui.openComposer()
        #expect(ui.prefilledPipeline == nil && ui.prefilledCheck == nil && ui.prefilledRequest.isEmpty)
    }

    @Test func homepageStartsAndSelectsOneRunWhileCustomizeOnlyOpensADraft() async throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
        let suite = "qiao-home-" + UUID().uuidString
        let defaults = try #require(UserDefaults(suiteName: suite))
        defer {
            defaults.removePersistentDomain(forName: suite)
            try? FileManager.default.removeItem(at: root)
        }
        // This helper records the same submit_auto/start exchange without launching a model.
        let helper = root.appendingPathComponent("helper")
        try #"""
        #!/usr/bin/perl
        use JSON::PP;
        $| = 1;
        while (<STDIN>) {
            my $frame = decode_json($_); my $r = $frame->{request}; my $op = $r->{op};
            my $result = {};
            if ($op eq 'submit_auto' || $op eq 'start') {
                open(my $log, '>>', "$ARGV[1].trace") or die $!; print $log encode_json($r), "\n"; close($log);
            }
            $result = {plan=>1} if $op eq 'submit_auto';
            $result = {state=>'running',log=>''} if $op eq 'start' || $op eq 'driver';
            $result = {tasks=>[],edges=>[],status=>'pending',cursor=>1} if $op eq 'snapshot';
            $result = {next_cursor=>1,events=>[]} if $op eq 'events';
            $result = undef if $op eq 'run_config';
            $result = [] if $op eq 'sessions';
            print encode_json({v=>1,id=>$frame->{id},result=>$result}), "\n";
        }
        """#.write(to: helper, atomically: true, encoding: .utf8)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: helper.path)
        defaults.set(helper.path, forKey: BackendLocator.userDefaultsKey)
        let repo = root.appendingPathComponent("repo")
        // TMPDIR can be inside the checkout. Give this Swift fixture its own repository boundary.
        let git = try Process.run(URL(fileURLWithPath: "/usr/bin/git"), arguments: ["init", "--quiet", repo.path])
        git.waitUntilExit()
        try #require(git.terminationStatus == 0)
        try Data().write(to: repo.appendingPathComponent("Package.swift"))
        let store = WorkbenchStore(customStorageRoot: root.appendingPathComponent("Qiao"), preferences: defaults)
        let ui = UIState()
        var draft = HomeLaunchDraft()
        draft.selectProject(repo.path, in: store)
        #expect(draft.launchIssue != nil && draft.checkCommand == "swift test")
        draft.request = "Ship this\nwith checks."
        draft.checkMode = .custom
        draft.checkCommand = "make 'two words'"
        #expect(draft.launchIssue == nil)
        draft.dispatch = DispatchWire(agents: [], maxTasks: 1)
        #expect(draft.launchIssue != nil)
        draft.dispatch.agents = ["claude"]
        #expect(draft.launchIssue == nil)
        draft.customize(in: ui)
        #expect(ui.prefilledOrchestrationMode == "custom" && ui.prefilledRequest == draft.request)
        #expect(ui.prefilledProjectPath == repo.path && ui.prefilledCheck == ["make", "two words"] && store.runs.isEmpty)
        ui.isPresentingComposer = false
        try await draft.launch(in: store)
        let run = try #require(store.selectedRun)
        #expect(store.runs.count == 1 && !ui.isPresentingComposer)
        #expect(run.checkCommand == ["make", "two words"] && run.originalRequest == draft.request)
        let trace = try String(contentsOfFile: run.databasePath + ".trace", encoding: .utf8).split(separator: "\n").map {
            try #require(JSONSerialization.jsonObject(with: Data($0.utf8)) as? [String: Any])
        }
        #expect(trace.compactMap { $0["op"] as? String } == ["submit_auto", "start"])
        #expect(trace[0]["request"] as? String == draft.request && trace[0]["project"] as? String == repo.path)
        let dispatch = try #require(trace[0]["dispatch"] as? [String: Any])
        #expect(dispatch["agents"] as? [String] == ["claude"] && dispatch["max_tasks"] as? Int == 1)
        #expect(trace[1]["check_mode"] as? String == "custom")
        #expect(trace[1]["work_dir"] as? String == run.workDirPath && trace[1]["check"] as? [String] == run.checkCommand)
        let folder = root.appendingPathComponent("plain project")
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: false)
        draft.selectProject(folder.path, in: store)
        #expect(draft.checkMode == .auto)
        for mode in [CheckMode.auto, .aiReviewOnly] {
            draft.checkMode = mode
            draft.checkCommand = ""
            #expect(draft.launchIssue == nil)
            try await draft.launch(in: store)
            let started = try #require(store.selectedRun)
            let data = try String(contentsOfFile: started.databasePath + ".trace", encoding: .utf8)
            let start = try #require(data.split(separator: "\n").last)
            let options = try #require(JSONSerialization.jsonObject(with: Data(start.utf8)) as? [String: Any])
            #expect(options["project"] as? String == folder.path && options["check_mode"] as? String == mode.rawValue)
            #expect(options["check"] as? [String] == [] && started.checkMode == mode)
            #expect(!FileManager.default.fileExists(atPath: folder.appendingPathComponent(".git").path))
        }
        draft.checkMode = .custom
        #expect(draft.launchIssue != nil)
        draft.checkCommand = "npm run lint && npm test"
        #expect(draft.launchIssue == nil)
        draft.customize(in: ui)
        #expect(ui.prefilledCheck == ["/bin/sh", "-c", draft.checkCommand])
        #expect(ui.prefilledCheckMode == .custom)
        draft.selectProject("", in: store)
        draft.dispatch.agents = []
        #expect(draft.checkCommand.isEmpty && draft.launchIssue == nil)
        await store.detach()
    }
}
