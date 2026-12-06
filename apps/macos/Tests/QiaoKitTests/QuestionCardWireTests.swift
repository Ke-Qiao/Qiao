import Foundation
import Testing
@testable import QiaoKit

@Suite("Agent question cards")
struct QuestionCardWireTests {
    private func card(_ id: Int64, task: Int64, status: String = "pending") -> TaskQuestionCardWire {
        .init(id: id, taskID: task, attempt: 2, status: status, title: "Which path?", allowSkip: true,
              questions: [.init(id: "path", question: "Choose a path", options: [
                .init(label: "A", description: "Current path", recommended: true), .init(label: "B")
              ])], askedAtMs: 100)
    }

    @Test func decodeRustCardsAndLegacySnapshots() throws {
        let decoder = JSONDecoder()
        let old = try decoder.decode(SnapshotWire.self, from: Data(#"{"status":"running","cursor":0,"tasks":[],"edges":[]}"#.utf8))
        #expect(old.pendingQuestions == nil && old.activePendingQuestions.isEmpty)
        let snapshot = try decoder.decode(SnapshotWire.self, from: Data(#"""
        {"status":"running","cursor":5,"tasks":[],"edges":[],"pending_questions":[
         {"id":9,"task_id":4,"attempt":2,"status":"pending","title":"Routes","allow_skip":false,
          "questions":[{"id":"paths","question":"Which routes?","multi_select":true,"options":[
           {"label":"A","recommended":true,"description":"Main route"},{"label":"B"}]}],"asked_at_ms":123}]}
        """#.utf8))
        let card = try #require(snapshot.activePendingQuestions.first)
        #expect(card.id == 9 && card.taskID == 4 && card.attempt == 2 && card.askedAtMs == 123)
        #expect(!card.allowSkip && card.answers == nil && card.answeredAtMs == nil)
        let item = try #require(card.questions.first)
        #expect(item.id == "paths" && item.multiSelect && item.options[0].recommended)
        #expect(item.options[0].description == "Main route" && !item.options[1].recommended)
        let history = try decoder.decode([TaskQuestionCardWire].self, from: Data(#"""
        [{"id":9,"task_id":4,"attempt":2,"status":"answered","title":"Routes","allow_skip":false,
          "questions":[],"asked_at_ms":123,"answered_at_ms":130,
          "answers":[{"question_id":"paths","selected_labels":["A","B"],"custom_text":"Both"}]},
         {"id":10,"task_id":4,"attempt":2,"status":"skipped","title":"Format","allow_skip":true,
          "questions":[],"asked_at_ms":135,"answered_at_ms":140,"answers":[]}]
        """#.utf8))
        #expect(history[0].answers == [.init(questionID: "paths", selectedLabels: ["A", "B"], customText: "Both")])
        #expect(history[1].answers == [] && history[1].answeredAtMs == 140)
    }

    @Test func attentionIsPerRunAndCardAndLinksToTheTask() {
        var tracker = RunAttentionTracker()
        var snapshot = SnapshotWire(project: nil, tasks: [], edges: [], status: "running", cursor: 4, approval: nil)
        var run = RunRecord(title: "Build", databasePath: "/db", workDirPath: "/work", projectPath: nil, checkCommand: [])
        let first = card(1, task: 20), second = card(2, task: 20), other = card(3, task: 30)
        func evaluate(_ focused: Bool) -> [RunAttentionEvent] {
            tracker.evaluate(run: run, snapshot: snapshot, driverStatus: nil, modelPolicy: nil,
                             sessions: nil, isFocusedByOperator: focused)
        }
        snapshot.pendingQuestions = [first]
        #expect(evaluate(true).isEmpty)
        #expect(evaluate(false).isEmpty)
        snapshot.pendingQuestions = [second, other]
        let events = evaluate(false)
        #expect(events.map(\.taskID) == [20, 30])
        #expect(events.first?.title == "AI 助手正在等你确认" && events.first?.body == "「Build」：Which path?")
        #expect(events.map(\.dedupKey) == ["awaiting_question:\(run.id.uuidString):2", "awaiting_question:\(run.id.uuidString):3"])
        #expect(evaluate(false).isEmpty)
        #expect(tracker.record(events, focused: false).isEmpty)
        run.sidebarStatus.driverState = "failed"
        run.updateStatus(snapshot: snapshot, driver: nil, models: nil, sessions: nil)
        #expect(run.attentionReasons.first == .awaitingQuestion && run.needsAttention)
        #expect(run.sidebarStatus.attentionTasks == [.init(kind: .question, taskID: 20), .init(kind: .question, taskID: 30)])
        #expect(RunAttentionTracker.pendingAttentionBadgeCount(for: [run]) == 1)
        run.id = UUID()
        #expect(evaluate(false).count == 2)
        snapshot.pendingQuestions = []
        run.sidebarStatus.driverState = nil
        run.updateStatus(snapshot: snapshot, driver: nil, models: nil, sessions: nil)
        #expect(!run.needsAttention && run.sidebarStatus.attentionTasks == [])
        #expect(RunAttentionTracker.pendingAttentionBadgeCount(for: [run]) == 0)
    }

    @MainActor @Test func backgroundMonitorFindsAndClearsQuestionsWithAnUnchangedOverview() async {
        struct Sample: RunStatusMonitorDataSource {
            let overview: ProjectRunsOverviewWire
            let snapshot: SnapshotWire
            func scanProjectRuns(projectPath: String?, libraryPath: String) async throws -> ProjectRunsOverviewWire { overview }
            func inspectRunDetails(databasePath: String) async throws -> FineInspectedRun {
                .init(snapshot: snapshot, driverStatus: nil, modelPolicy: nil, sessions: nil, failedAttemptNumbers: [:])
            }
        }
        let monitor = RunStatusMonitor()
        let library = "/managed", database = library + "/run/db"
        let run = RunRecord(title: "Build", databasePath: database, workDirPath: library, projectPath: nil, checkCommand: [])
        let item = ProjectRunWire(database: database, base: nil, branch: nil, status: "running",
                                  taskCounts: ["claimed": 1], latestActivity: "2026-12-06T10:00:00Z")
        let overview = ProjectRunsOverviewWire(project: nil, library: library, runs: [item])
        let task = TaskWire(id: 3, agent: "codex", instruction: "Build", status: "claimed", token: nil, result: nil)
        var snapshot = SnapshotWire(project: nil, tasks: [task], edges: [], status: "running", cursor: 10, approval: nil)
        func tick(_ previous: [RunRecord]) async -> RunMonitorTickOutput {
            await monitor.performTick(runs: previous, managedLibraryPath: library, ignoredDiscoveredDatabases: [],
                                      activeViewedRunIDs: [], isAppActive: false, dataSource: Sample(overview: overview, snapshot: snapshot))
        }
        let initial = await tick([run])
        #expect(initial.updatedRuns.first?.needsAttention == false)
        snapshot.pendingQuestions = [card(12, task: 3)]
        let betweenChecks = await tick(initial.updatedRuns)
        #expect(betweenChecks.attentionEvents.isEmpty)
        let asked = await tick(betweenChecks.updatedRuns)
        #expect(asked.updatedRuns.first?.needsAttention == true && asked.updatedRuns.first?.isUnread == true)
        #expect(asked.attentionEvents.map(\.taskID) == [3])
        #expect(asked.updatedRuns.first?.sidebarStatus.attentionTasks == [.init(kind: .question, taskID: 3)])
        snapshot.pendingQuestions = []
        let betweenReplies = await tick(asked.updatedRuns)
        let cleared = await tick(betweenReplies.updatedRuns)
        #expect(cleared.updatedRuns.first?.needsAttention == false && cleared.attentionEvents.isEmpty)
        #expect(cleared.updatedRuns.first?.sidebarStatus.attentionTasks == [])
    }

    @MainActor @Test func ipcLoadsHistoryAnswersSkipsAndRechecksPendingWithoutAnEvent() async throws {
        let fm = FileManager.default
        let folder = fm.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try fm.createDirectory(at: folder, withIntermediateDirectories: true)
        defer { try? fm.removeItem(at: folder) }
        let db = folder.appendingPathComponent("cards")
        let client = try fixtureClient(db: db, cards: [card(7, task: 1), card(8, task: 2), card(9, task: 3)])
        defer { Task { await client.close() } }
        let store = WorkbenchStore(customStorageRoot: folder, preview: true)
        store.activeClient = client
        let run = RunRecord(title: "Test", databasePath: db.path, workDirPath: folder.path, projectPath: nil, checkCommand: [])
        store.runs = [run]
        store.selectedRunID = run.id

        await store.refreshRun(using: client, full: true)
        #expect(store.runQuestions.map(\.id) == [7, 8, 9])
        #expect(store.selectedRun?.needsAttention == true)
        #expect(try await client.questions(taskID: 2).map(\.id) == [8])
        let answer = QuestionAnswerWire(questionID: "path", selectedLabels: ["A"], customText: "保留原样")
        let hold = folder.appendingPathComponent("cards.hold")
        try Data("snapshot".utf8).write(to: hold)
        let submission = Task { try await store.answerQuestion(questionID: 7, answers: [answer]) }
        try await waitForFile(folder.appendingPathComponent("cards.waiting"))
        #expect(store.snapshot?.activePendingQuestions.map(\.id) == [8, 9])
        #expect(store.runQuestions.first?.answers == [answer])
        try fm.removeItem(at: hold)
        try await submission.value
        try await store.answerQuestion(questionID: 8, answers: [], skipped: true)
        #expect(store.snapshot?.activePendingQuestions.map(\.id) == [9])
        #expect(store.runQuestions.first?.answers == [answer] && store.runQuestions.last { $0.id == 8 }?.status == "skipped")

        // The backend can observe a vanished owner without writing a journal entry.
        let history = Array(store.runQuestions.prefix(2)) + [card(9, task: 3, status: "cancelled")]
        try JSONEncoder().encode(history).write(to: db, options: .atomic)
        await store.loadTaskQuestions(taskID: 3)
        #expect(store.runQuestions == history)
        await store.refreshRun(using: client, full: false)
        #expect(store.events.isEmpty && store.snapshot?.cursor == 0)
        #expect(store.snapshot?.activePendingQuestions == [] && store.runQuestions == history)
        #expect(store.selectedRun?.needsAttention == false)
        let log = try String(contentsOf: folder.appendingPathComponent("cards.log"), encoding: .utf8)
        let requests = try log.split(separator: "\n").map {
            try #require(JSONSerialization.jsonObject(with: Data($0.utf8)) as? NSDictionary)
        }
        let replies = requests.filter { $0["op"] as? String == "answer_question" }
        #expect(replies == [
            ["op": "answer_question", "question_id": 7, "answers": [
                ["question_id": "path", "selected_labels": ["A"], "custom_text": "保留原样"]
            ], "skipped": false],
            ["op": "answer_question", "question_id": 8, "answers": [], "skipped": true]
        ])
        #expect(requests.contains(["op": "questions"]) && requests.contains(["op": "questions", "task": 2]))
        #expect(requests.contains(["op": "questions", "task": 3]))
        await store.detach()
        #expect(store.runQuestions.isEmpty && store.snapshot?.pendingQuestions == nil)
    }

    @MainActor @Test func oldAnswerAndHistoryRepliesCannotChangeTheNewRun() async throws {
        let fm = FileManager.default
        let folder = fm.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try fm.createDirectory(at: folder, withIntermediateDirectories: true)
        defer { try? fm.removeItem(at: folder) }
        let originalDB = folder.appendingPathComponent("original")
        let original = try fixtureClient(db: originalDB, cards: [card(7, task: 1)])
        let replacement = try fixtureClient(db: folder.appendingPathComponent("replacement"), cards: [card(7, task: 2)])
        defer { Task { await original.close(); await replacement.close() } }
        let store = WorkbenchStore(customStorageRoot: folder, preview: true)
        store.activeClient = original
        await store.refreshRun(using: original, full: true)

        // Delay the old helper while its answer is in flight. An outstanding action keeps
        // the old connection alive during a switch, just as it does in a real window.
        let hold = URL(fileURLWithPath: originalDB.path + ".hold")
        let waiting = URL(fileURLWithPath: originalDB.path + ".waiting")
        try Data("questions".utf8).write(to: hold)
        let history = Task { await store.refreshQuestionHistory(taskID: nil, client: original) }
        try await waitForFile(waiting)
        let send = Task { try await store.answerQuestion(questionID: 7, answers: [], skipped: true) }
        let deadline = ContinuousClock.now.advanced(by: .seconds(5))
        while !store.isPerformingAction, ContinuousClock.now < deadline { await Task.yield() }
        try #require(store.isPerformingAction)
        store.resetAttachment()
        store.activeClient = replacement
        await store.refreshRun(using: replacement, full: true)
        try fm.removeItem(at: hold)
        try await send.value
        await history.value
        #expect(store.snapshot?.activePendingQuestions == [card(7, task: 2)])
        #expect(store.runQuestions == [card(7, task: 2)])
        #expect(try await replacement.questions().first?.status == "pending")
    }

    private func waitForFile(_ file: URL) async throws {
        let deadline = ContinuousClock.now.advanced(by: .seconds(5))
        while !FileManager.default.fileExists(atPath: file.path), ContinuousClock.now < deadline {
            try await Task.sleep(for: .milliseconds(10))
        }
        try #require(FileManager.default.fileExists(atPath: file.path))
    }

    private func fixtureClient(db: URL, cards: [TaskQuestionCardWire]) throws -> QiaoIPCClient {
        let helper = db.deletingLastPathComponent().appendingPathComponent("question-api")
        if !FileManager.default.fileExists(atPath: helper.path) {
            try Self.fixture.write(to: helper, atomically: true, encoding: .utf8)
            try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: helper.path)
        }
        try JSONEncoder().encode(cards).write(to: db)
        return QiaoIPCClient(executableURL: helper, databaseURL: db)
    }

    private static let fixture = #"""
    #!/usr/bin/perl
    use strict;
    use JSON::PP;
    $| = 1;
    while (my $line = <STDIN>) {
        my $frame = decode_json($line);
        my $r = $frame->{request};
        open(my $log, '>>', "$ARGV[1].log") or die $!;
        print $log encode_json($r), "\n";
        close $log;
        open(my $db, '<', $ARGV[1]) or die $!;
        my $cards = decode_json(do { local $/; <$db> });
        close $db;
        my @pending = grep { $_->{status} eq 'pending' } @$cards;
        my %results = (snapshot => {status=>'running',cursor=>0,tasks=>[],edges=>[],pending_questions=>\@pending},
                       events => {next_cursor=>0,events=>[]}, run_config => undef, sessions => []);
        if ($r->{op} eq 'questions') {
            $results{questions} = [grep { !exists $r->{task} || $_->{task_id} == $r->{task} } @$cards];
        } elsif ($r->{op} eq 'answer_question') {
            my ($card) = grep { $_->{id} == $r->{question_id} } @pending;
            $card->{status} = $r->{skipped} ? 'skipped' : 'answered';
            $card->{answers} = $r->{answers};
            $card->{answered_at_ms} = 200;
            open(my $out, '>', $ARGV[1]) or die $!;
            print $out encode_json($cards);
            close $out;
            $results{answer_question} = $card;
        }
        my $reply = {v=>1,id=>$frame->{id}};
        if (exists $results{$r->{op}}) { $reply->{result} = $results{$r->{op}}; }
        else { $reply->{error} = {code=>'invalid_request',message=>'unknown variant'}; }
        if (open(my $hold, '<', "$ARGV[1].hold")) {
            my $op = <$hold>;
            close $hold;
            if ($op eq $r->{op}) {
                open(my $signal, '>', "$ARGV[1].waiting") or die $!;
                close $signal;
                for (1..600) { last unless -f "$ARGV[1].hold"; select undef, undef, undef, 0.01; }
            }
        }
        print encode_json($reply), "\n";
    }
    """#
}
