import QiaoKit
import SwiftUI

extension SnapshotWire {
    var isStandaloneConversation: Bool {
        project == nil && !tasks.isEmpty && tasks.allSatisfy { !$0.isCodingRole && !$0.isIntegrator }
    }
}

struct StandaloneConversationView: View {
    let store: WorkbenchStore
    let ui: UIState
    let run: RunRecord
    let snapshot: SnapshotWire
    @Environment(\.rerunDestination) private var destination
    @Environment(\.openWindow) private var openWindow
    @State private var wideComposer = false

    private var composerLayout: AnyLayout {
        wideComposer ? AnyLayout(HStackLayout(alignment: .bottom, spacing: Space.s))
                     : AnyLayout(VStackLayout(alignment: .leading, spacing: Space.s))
    }

    var body: some View {
        let turns = snapshot.tasks.sorted { $0.id < $1.id }
        let pendingCardKeys = snapshot.activePendingQuestions.map { "\($0.taskID):\($0.id)" }
        ScrollViewReader { scroll in
            ScrollView {
                // Keep turns eager: LazyVStack can drop a single tall turn from the viewport on macOS
                // when an inline AgentQuestionCard collapses below the current scroll offset.
                VStack(alignment: .leading, spacing: Space.xl) {
                    ForEach(Array(turns.enumerated()), id: \.element.id) { index, task in
                        ConversationTurn(store: store, ui: ui, task: task, number: index + 1)
                            .id(task.id)
                    }
                }
                .padding(.vertical, Space.l)
                .frame(maxWidth: 820)
                .padding(.horizontal, Space.xl)
                .frame(maxWidth: .infinity)
            }
            .onChange(of: turns.last?.id, initial: true) { oldID, newID in
                guard let newID else { return }
                // Poll this turn without opening or replacing an explicit inspector selection.
                if !ui.isShowingInspector { store.selectedTaskID = newID }
                if oldID != newID { scroll.scrollTo(newID, anchor: .top) }
            }
            .onChange(of: pendingCardKeys) { oldKeys, newKeys in
                let targetID: Int64?
                if let firstPending = snapshot.activePendingQuestions.first?.taskID {
                    targetID = firstPending
                } else if !oldKeys.isEmpty,
                          let previousTaskID = oldKeys.first?.split(separator: ":").first.flatMap({ Int64($0) }) {
                    targetID = turns.contains(where: { $0.id == previousTaskID }) ? previousTaskID : turns.last?.id
                } else {
                    targetID = nil
                }
                guard let targetID else { return }
                DispatchQueue.main.async {
                    scroll.scrollTo(targetID, anchor: .top)
                }
            }
            .onChange(of: ui.isShowingInspector) { _, isShowing in
                if !isShowing { store.selectedTaskID = turns.last?.id }
            }
        }
        .background(Palette.canvas)
        .safeAreaInset(edge: .bottom, spacing: 0) {
            composerLayout {
                ConversationReplyField(store: store, taskID: turns.last(where: { $0.status == "completed" })?.id,
                                       canSend: snapshot.canContinueConversation == true)
                Button("选文件夹交给团队落地", systemImage: "folder") {
                    guard let folder = Platform.chooseDirectory(title: "选择团队工作的文件夹") else { return }
                    if destination?.opensMainWindow == true { openWindow(id: "main") }
                    (destination?.ui ?? ui).openPlanningHandoff(from: run, turns: turns, folder: folder)
                }
                .buttonStyle(.bordered)
                .disabled((destination?.ui ?? ui).isPresentingComposer)
            }
            .frame(maxWidth: 820)
            .padding(.horizontal, Space.xl)
            .padding(.vertical, Space.m)
            .frame(maxWidth: .infinity)
            .background(Palette.inspector)
            .overlay(alignment: .top) { Divider() }
            .onGeometryChange(for: Bool.self, of: { $0.size.width >= 640 }) { wideComposer = $0 }
        }
    }
}

private extension TaskWire {
    var conversationPrompt: String {
        let parsed = ParsedTaskInstruction.parse(instruction)
        return parsed.userRequest ?? parsed.coreInstruction
    }
}

extension UIState {
    func openPlanningHandoff(from run: RunRecord, turns: [TaskWire], folder: URL) {
        guard !isPresentingComposer, let first = turns.first else { return }
        // Leave room for JSON escapes under the backend's 64 KiB encoded capsule limit.
        func excerpt(_ text: String, bytes: Int) -> String {
            let clean = FriendlyDiagnostics.sanitized(text)
            guard clean.utf8.count > bytes else { return clean }
            return UTF8ChunkDecoder.decodeTailSlice(Data(clean.utf8.prefix(bytes)), skipLeadingContinuations: false) + "…"
        }
        let goal = excerpt(first.conversationPrompt, bytes: 2_048)
        var sections = ["原始目标\n" + goal]
        let updates = turns.dropFirst().suffix(6).map { excerpt($0.conversationPrompt, bytes: 768) }
        if !updates.isEmpty { sections.append("最近的补充说明\n" + updates.joined(separator: "\n")) }
        if let latest = turns.last(where: { $0.status == "completed" && $0.result?.isEmpty == false }),
           let plan = latest.result {
            sections.append("最新方案\n" + excerpt(plan, bytes: 20_480))
        }
        let capsule = ContextCapsuleWire(sourceAgent: "Qiao", sourceSessionID: run.id.uuidString,
                                        sourceTitle: excerpt(run.title, bytes: 512),
                                        distilledSummary: sections.joined(separator: "\n\n"))
        openComposer(forProjectPath: folder.path(percentEncoded: false), initialRequest: "请在所选文件夹落实这份方案。\n\n" + goal,
                     initialMode: "auto", contextCapsule: capsule)
    }
}

struct ConversationTurn: View {
    let store: WorkbenchStore
    let ui: UIState
    let task: TaskWire
    let number: Int
    @Environment(\.openSettings) private var openSettings
    @Environment(\.rerunDestination) private var destination
    @Environment(\.questionPaneIsActive) private var questionPaneIsActive

    private var pendingCards: [TaskQuestionCardWire] {
        store.snapshot?.activePendingQuestions.filter { $0.taskID == task.id } ?? []
    }

    var body: some View {
        let response = task.result ?? ""
        let report = ReportPresentation(markdown: response)
        VStack(alignment: .trailing, spacing: Space.m) {
            VStack(alignment: .leading, spacing: Space.xs) {
                Text("你").font(Typo.caption).foregroundStyle(.secondary)
                Text(verbatim: task.conversationPrompt).textSelection(.enabled)
            }
            .padding(Space.m)
            .background(Color.accentColor.opacity(Tint.subtle), in: RoundedRectangle(cornerRadius: Radius.card))
            .padding(.leading, Space.xl)

            VStack(alignment: .leading, spacing: Space.m) {
                FlowLayout(spacing: Space.m) {
                    identity
                    copyActions(response, report: report)
                }
                ForEach(store.answeredQuestions(for: task.id)) { card in
                    AnsweredQuestionSummaryCard(card: card)
                }
                switch task.status {
                case "completed":
                    if response.isEmpty {
                        Text("助手已完成本轮，未返回文字。").foregroundStyle(.secondary)
                    } else if report.hasSections {
                        ReportCard(report: report, ui: ui, showsGeminiAction: false)
                    } else {
                        MarkdownDocumentView(response)
                    }
                case "failed":
                    failure
                case "queued", "claimed":
                    if pendingCards.isEmpty {
                        Text(store.snapshot?.status == "cancelled" ? "这次对话已取消。" : progressText)
                            .font(Typo.callout).foregroundStyle(.secondary)
                    } else {
                        Label(latestActivityText ?? "收到确认后继续本轮", systemImage: "waveform")
                            .font(Typo.caption).foregroundStyle(.secondary)
                        ForEach(pendingCards) { card in
                            AgentQuestionCard(store: store, card: card, agent: task.agent,
                                              presentation: ui.questionPresentation,
                                              enablesSubmitShortcut: handlesShortcut(for: card))
                        }
                    }
                default:
                    Text(StatusStyle.of(task.status).label).foregroundStyle(.secondary)
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(Space.l)
            .tileSurface(cornerRadius: Radius.card)
        }
        .accessibilityElement(children: .contain)
    }

    private var identity: some View {
        HStack(spacing: Space.s) {
            Text("\(StandardModeCopy.assistantName(for: task.agent)) · 第 \(number) 轮")
                .font(Typo.bodyEmphasis)
                .accessibilityAddTraits(.isHeader)
            if pendingCards.isEmpty {
                StatusPill(status: task.status)
            } else {
                EvidenceCapsule(title: "等你回答", symbol: "questionmark.bubble.fill", tint: .orange)
            }
        }
    }

    private func handlesShortcut(for card: TaskQuestionCardWire) -> Bool {
        guard questionPaneIsActive, let snapshot = store.snapshot else { return false }
        return ui.documentShortcutQuestion(in: snapshot, runID: store.selectedRunID) == card.id
            && !ui.inspectorHandlesQuestionShortcut(card, in: store)
    }

    @ViewBuilder
    private func copyActions(_ raw: String, report: ReportPresentation) -> some View {
        if task.status == "completed", !raw.isEmpty {
            HStack(spacing: Space.s) {
                Button("复制全文") { ui.copy(raw, feedback: "已复制全文") }
                Button("复制给 Gemini 解读") { ui.copy(report.geminiPrompt, feedback: "已复制给 Gemini 的解读提示") }
            }
            .controlSize(.small)
        }
    }

    private var progressText: String {
        latestActivityText ?? (task.status == "queued" ? "等待助手开始这一轮…" : "助手正在准备回复…")
    }

    private var latestActivityText: String? {
        if task.status == "claimed", let event = store.taskActivityStreams[task.id]?.events.last {
            return FriendlyActivityCopy.summary(for: event)
        }
        if let event = store.events.last(where: { $0.taskID == task.id && $0.status == task.status }) {
            return FriendlyActivityCopy.summary(for: event)
        }
        return nil
    }

    @ViewBuilder
    private var failure: some View {
        let attempt = store.taskAttempts[task.id]?.last
        let diagnostic = FriendlyDiagnostics.explain(task.result ?? attempt?.result ?? "")
        if diagnostic.recommendedAction == .openSettings {
            FriendlyErrorCard(diagnostic: diagnostic, action: {
                (destination?.ui ?? ui).requestedSettingsCategory = .agents
                openSettings()
            })
        } else if store.snapshot?.status != "cancelled" {
            FriendlyErrorCard(diagnostic: diagnostic, action: {
                guard let runID = store.selectedRunID, let attempt, attempt.status == "failed" else { return }
                Task {
                    guard store.selectedRunID == runID else { return }
                    await store.retryTask(task.id, expectedAttempt: attempt.number)
                }
            }, actionKind: .retryTask, actionDisabled: attempt?.status != "failed" || store.isPerformingAction)
            .task(id: store.snapshot?.cursor) { await store.loadActivityAttempts(taskID: task.id) }
        } else {
            FriendlyErrorCard(diagnostic: diagnostic)
        }
    }
}

struct ConversationReplyField: View {
    let store: WorkbenchStore
    let taskID: Int64?
    let canSend: Bool
    @State private var draft = ""
    @State private var sending = false
    @FocusState private var focused: Bool

    private var message: String { draft.trimmingCharacters(in: .whitespacesAndNewlines) }
    private var awaitingQuestion: Bool { store.snapshot?.activePendingQuestions.isEmpty == false }
    private var canSubmit: Bool { canSend && !awaitingQuestion && taskID != nil && !message.isEmpty && !sending && !store.isPerformingAction }
    private var assistantWorking: Bool {
        guard let snapshot = store.snapshot, snapshot.status != "cancelled", !store.isDriverHalted else { return false }
        let driverRunning = ["starting", "running"].contains(store.driverStatus?.state ?? "")
        return snapshot.tasks.contains { $0.status == "claimed" || ($0.isLocalAgent && $0.status == "queued" && driverRunning) }
    }

    var body: some View {
        HStack(alignment: .bottom, spacing: Space.s) {
            TextField(awaitingQuestion ? "请先回答上方确认卡，助手将继续当前轮次…" : "补充细节、回答上面的问题，或继续追问…",
                      text: $draft, axis: .vertical)
                .textFieldStyle(.roundedBorder)
                .lineLimit(1...6)
                .focused($focused)
                .disabled(awaitingQuestion)
            Button(action: submit) {
                HStack(spacing: Space.xs) {
                    if sending || (!awaitingQuestion && assistantWorking) {
                        ProgressView().controlSize(.small)
                    }
                    Text("发送继续")
                }
            }
            .buttonStyle(.borderedProminent)
            .keyboardShortcut(focused && !awaitingQuestion ? KeyboardShortcut(.return, modifiers: .command) : nil)
            .disabled(!canSubmit)
            .help("发送继续（⌘↩）")
        }
        .onChange(of: store.selectedRunID) { _, _ in draft = "" }
    }

    private func submit() {
        guard canSubmit, let taskID, let runID = store.selectedRunID else { return }
        let submitted = draft
        let text = message
        sending = true
        Task {
            defer { sending = false }
            guard store.selectedRunID == runID else { return }
            do {
                try await store.continueConversation(fromTaskID: taskID, message: text)
                if store.selectedRunID == runID, draft == submitted { draft = "" }
            } catch {
                if store.selectedRunID == runID { store.bannerErrorMessage = error.localizedDescription }
            }
        }
    }
}
