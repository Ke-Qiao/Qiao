import QiaoKit
import SwiftUI

extension TaskWire {
    func canSteer(in snapshot: SnapshotWire) -> Bool {
        snapshot.approval == nil && snapshot.status != "cancelled" && (status == "queued" || status == "claimed")
    }

    func canTakeOver(in snapshot: SnapshotWire) -> Bool {
        isCodingRole && snapshot.approval == nil && snapshot.status != "cancelled"
            && ["queued", "claimed", "failed"].contains(status)
    }

    var canRequestNativeStop: Bool {
        isNativeCodingRole && (status == "claimed" || status == "failed")
    }

    func canSubmitHumanPatch(in snapshot: SnapshotWire, attempt: AttemptWire?, path: String) -> Bool {
        canTakeOver(in: snapshot) && status != "queued" && attempt?.status == status
            && attempt?.interventionWorktreePath == path
    }

    func interventionWorktree(attempt: AttemptWire?, live: LiveTaskWorkSnapshot?) -> String? {
        guard isCodingRole, let attempt, attempt.status == status, let live, live.worktreeExists,
              live.taskID == id, live.attempt == attempt.number else { return nil }
        if let recorded = attempt.interventionWorktreePath, live.worktreePath != recorded { return nil }
        return live.worktreePath
    }
}

extension GuidanceEntryWire.Status {
    var label: String {
        switch self {
        case .pending: "待投递"
        case .delivered: "已投递"
        case .acked: "已确认"
        }
    }

    fileprivate var tint: Color {
        switch self {
        case .pending: .secondary
        case .delivered: .accentColor
        case .acked: .green
        }
    }
}

private extension String {
    var optionalField: String? {
        let trimmed = trimmingCharacters(in: .whitespacesAndNewlines)
        return trimmed.isEmpty ? nil : trimmed
    }
}

struct InterventionDraft {
    private(set) var attempt: UInt32?
    var message = ""
    var mode = SteeringMode.nextTurn
    var invalidateInFlight = false
    var patchSummary = ""
    var guidanceExpanded: Bool?

    func showsGuidance(hasHistory: Bool, addressed: Bool) -> Bool {
        addressed || (guidanceExpanded ?? hasHistory)
    }

    mutating func inspect(attempt number: UInt32?) {
        // A poll can briefly evict the attempt details while the same task is still selected.
        guard let number, attempt != number else { return }
        if attempt != nil { self = InterventionDraft() }
        attempt = number
    }

    func matches(_ focus: SteeringFocus?, runID: UUID?, taskID: Int64) -> Bool {
        guard let focus else { return false }
        return focus.runID == runID && focus.taskID == taskID && focus.attempt == attempt
    }
}

// Keep the operator's selected attempt fixed for the lifetime of a takeover sheet.
private struct InterventionTarget: Identifiable {
    let runID: UUID
    let taskID: Int64
    let attempt: UInt32
    var id: UInt32 { attempt }

    @MainActor func isCurrent(in store: WorkbenchStore) -> Bool {
        store.selectedRunID == runID && store.selectedTaskID == taskID && store.taskAttempts[taskID]?.last?.number == attempt
    }
}

struct SteeringTakeoverView: View {
    let store: WorkbenchStore
    let ui: UIState
    let task: TaskWire
    let snapshot: SnapshotWire
    let attempt: AttemptWire?
    @Binding var persistentGuidance: String
    let scrollToGuidance: () -> Void

    static let guidanceAnchor = "task-steering-guidance"
    @FocusState private var editingGuidance: Bool
    @State private var draft = InterventionDraft()
    @State private var takeover: InterventionTarget?

    private var target: InterventionTarget? {
        guard let attempt, attempt.number == draft.attempt, let runID = store.selectedRunID else { return nil }
        return InterventionTarget(runID: runID, taskID: task.id, attempt: attempt.number)
    }

    private var canSteer: Bool {
        task.canSteer(in: snapshot) && store.backendCapabilities.contains(.steer)
    }

    private var canSendPersistentGuidance: Bool {
        let editable = task.canSteer(in: snapshot)
            || (task.status == "failed" && snapshot.approval == nil && snapshot.status != "cancelled")
        return editable && store.backendCapabilities.contains(.persistentGuidance)
    }

    private var addressedFocus: SteeringFocus? {
        guard canSteer, target != nil,
              draft.matches(ui.steeringFocus, runID: store.selectedRunID, taskID: task.id) else { return nil }
        return ui.steeringFocus
    }

    private var canSubmitPatch: Bool {
        guard store.developerMode, store.backendCapabilities.contains(.humanPatch),
              let path = task.interventionWorktree(attempt: attempt, live: store.liveTaskWork[task.id]) else { return false }
        return task.canSubmitHumanPatch(in: snapshot, attempt: attempt, path: path)
    }

    var showsTakeover: Bool {
        store.developerMode && task.canTakeOver(in: snapshot) && store.backendCapabilities.contains(.takeover)
    }

    var body: some View {
        let history = store.taskGuidance[task.id] ?? []
        let hasGuidance = canSteer || canSendPersistentGuidance || !history.isEmpty
        let expanded = draft.showsGuidance(hasHistory: !history.isEmpty || !store.developerMode, addressed: addressedFocus != nil)
        let guidanceTitle = store.developerMode ? (canSteer || !history.isEmpty ? "中途纠偏" : "持续指导") : "给 AI 补充说明"
        Group {
            if hasGuidance || showsTakeover || canSubmitPatch {
                VStack(alignment: .leading, spacing: Space.m) {
                    HStack(spacing: Space.s) {
                        if hasGuidance {
                            Button {
                                draft.guidanceExpanded = !expanded
                            } label: {
                                HStack(spacing: Space.s) {
                                    Image(systemName: expanded ? "chevron.down" : "chevron.right")
                                        .font(.system(size: Typo.Size.micro, weight: .semibold))
                                        .frame(width: Space.m)
                                    Text(guidanceTitle)
                                        .font(Typo.bodyEmphasis)
                                    Spacer(minLength: 0)
                                }
                                .contentShape(Rectangle())
                            }
                            .buttonStyle(.plain)
                            .accessibilityValue(expanded ? "已展开" : "已收起")
                        }
                        if showsTakeover {
                            Button("转交接管…") { takeover = target }
                                .controlSize(.small)
                                .disabled(target == nil || store.isPerformingAction)
                        }
                    }
                    if hasGuidance && expanded {
                        if canSteer { composer }
                        if canSendPersistentGuidance && (store.developerMode || !canSteer) {
                            if canSteer {
                                DisclosureGroup("持续指导") { persistentComposer }.font(Typo.callout)
                            } else {
                                persistentComposer
                            }
                        }
                        if !history.isEmpty { guidanceHistory(history) }
                    }
                    if canSubmitPatch {
                        DisclosureGroup("人工修改") { patchComposer }
                            .font(Typo.callout)
                    }
                }
                .padding(Space.m)
                .tileSurface(cornerRadius: Radius.card)
                .id(Self.guidanceAnchor)
                .sheet(item: $takeover) { target in
                    TakeoverSheet(store: store, ui: ui, target: target, task: task)
                }
            }
        }
        .onChange(of: attempt?.number, initial: true) { _, number in draft.inspect(attempt: number) }
        .onChange(of: history.last?.id) { _, latest in
            if latest != nil { draft.guidanceExpanded = true }
        }
        .onChange(of: store.developerMode) { _, enabled in
            if !enabled {
                takeover = nil
                draft.invalidateInFlight = false
            }
        }
    }

    private var composer: some View {
        VStack(alignment: .leading, spacing: Space.s) {
            TextField(store.developerMode ? "给代理的指导" : "还需要 AI 注意什么？", text: $draft.message, axis: .vertical)
                .lineLimit(2...6).textFieldStyle(.roundedBorder)
                .focused($editingGuidance)
                .onChange(of: addressedFocus, initial: true) { _, focus in
                    guard let focus else { return }
                    draft.guidanceExpanded = true
                    if draft.message.isEmpty { draft.message = focus.path + " " }
                    scrollToGuidance()
                    editingGuidance = true
                    ui.steeringFocus = nil
                }
            if store.developerMode {
                SettingsSegmentedPill(options: [(.nextTurn, "下一轮"), (.currentTurn, "当前轮")], selection: $draft.mode)
                    .disabled(task.status == "claimed" && draft.invalidateInFlight)
                    .accessibilityLabel("指导生效时间")
            }
            HStack {
                if store.developerMode && task.status == "claimed" {
                    Toggle("作废当前回合", isOn: $draft.invalidateInFlight)
                        .controlSize(.small)
                        .onChange(of: draft.invalidateInFlight) { _, enabled in
                            if enabled { draft.mode = .nextTurn }
                        }
                        .help("旧尝试将无法交付。通过重试或接管继续。")
                }
                Spacer()
                Button(store.developerMode ? "发送指导" : "发送说明", action: send)
                    .buttonStyle(.borderedProminent).controlSize(.small)
                    .disabled(draft.message.optionalField == nil || target == nil || store.isPerformingAction)
            }
            if store.developerMode && task.status == "claimed" && draft.invalidateInFlight {
                Text("当前尝试将无法交付。重试或接管后会收到这条指导。")
                    .font(.caption).foregroundStyle(.secondary)
            }
        }
    }

    private func send() {
        guard let target, let text = draft.message.optionalField else { return }
        let selectedMode = store.developerMode ? draft.mode : (task.status == "claimed" ? .currentTurn : .nextTurn)
        let invalidate = store.developerMode && task.status == "claimed" && draft.invalidateInFlight
        Task {
            guard target.isCurrent(in: store), !store.isPerformingAction,
                  let receipt = await store.sendGuidance(taskID: target.taskID, expectedAttempt: target.attempt,
                      message: text, mode: selectedMode, invalidateInFlight: invalidate),
                  target.isCurrent(in: store) else { return }
            if draft.message.optionalField == text { draft.message = "" }
            draft.invalidateInFlight = false
            let feedback = switch (invalidate, receipt.outcome) {
            case (true, "queued_for_next_attempt"): "当前回合已作废，重试或接管时投递指导"
            case (_, "requires_revise_or_retry"): "指导已保存，重试或接管时生效"
            case (_, "queued_for_next_attempt"): "指导已排队，将随领取投递"
            default: "指导已保存，可在回执中查看投递进度"
            }
            ui.toast = .init(message: feedback)
        }
    }

    private func guidanceHistory(_ entries: [GuidanceEntryWire]) -> some View {
        let newest = entries.reversed()
        return VStack(alignment: .leading, spacing: Space.s) {
            ForEach(newest.prefix(3)) { historyRow($0) }
            if entries.count > 3 {
                DisclosureGroup("更早的 \(entries.count - 3) 条指导") {
                    LazyVStack(alignment: .leading, spacing: Space.s) {
                        ForEach(newest.dropFirst(3)) { historyRow($0) }
                    }
                }.font(.caption)
            }
        }
    }

    private func historyRow(_ entry: GuidanceEntryWire) -> some View {
        VStack(alignment: .leading, spacing: Space.xs) {
            Divider()
            HStack {
                Text(entry.targetAttempt.map { "第 \($0) 次尝试" } ?? "持续指导")
                    .font(.caption).foregroundStyle(.secondary)
                Spacer()
                Text(entry.status.label)
                    .font(.caption2.weight(.medium)).foregroundStyle(entry.status.tint)
                    .padding(.horizontal, 7).padding(.vertical, 2)
                    .background(entry.status.tint.opacity(Tint.fill), in: Capsule())
            }
            Text(verbatim: entry.content).font(.callout).textSelection(.enabled)
        }
    }

    private var persistentComposer: some View {
        VStack(alignment: .leading, spacing: Space.s) {
            TextField(store.developerMode ? "补充任务指导（可选）" : "还需要 AI 注意什么？", text: $persistentGuidance, axis: .vertical)
                .textFieldStyle(.roundedBorder)
                .lineLimit(1...5)
            Button(store.developerMode ? "发送持续指导" : "发送说明") {
                guard let runID = store.selectedRunID, let submitted = persistentGuidance.optionalField else { return }
                Task {
                    guard store.selectedRunID == runID, store.selectedTaskID == task.id,
                          let receipt = await store.sendGuidance(taskID: task.id, text: submitted),
                          store.selectedRunID == runID else { return }
                    if persistentGuidance.optionalField == submitted { persistentGuidance = "" }
                    switch receipt.outcome {
                    case "queued_for_next_attempt": ui.toast = .init(message: "已保存指导，代理下次领取时读取")
                    case "delivered_in_flight": ui.toast = .init(message: "已将指导发往当前尝试")
                    case "requires_revise_or_retry": ui.toast = .init(message: "已保存指导，重试或返工时生效")
                    default: ui.toast = .init(message: "已保存任务指导")
                    }
                }
            }
            .buttonStyle(.link)
            .disabled(persistentGuidance.optionalField == nil || store.isPerformingAction)
        }
    }

    private var patchComposer: some View {
        VStack(alignment: .leading, spacing: Space.s) {
            TextField("修改摘要（可选）", text: $draft.patchSummary, axis: .vertical)
                .textFieldStyle(.roundedBorder).lineLimit(1...4)
            Button("提交人工修改并继续") {
                guard let target else { return }
                let summary = draft.patchSummary.optionalField
                Task {
                    guard target.isCurrent(in: store), !store.isPerformingAction,
                          let receipt = await store.submitHumanPatch(taskID: target.taskID, expectedAttempt: target.attempt,
                                                                     summary: summary),
                          target.isCurrent(in: store) else { return }
                    if draft.patchSummary.optionalField == summary { draft.patchSummary = "" }
                    ui.toast = .init(message: "人工修改已提交 · \(receipt.commit.prefix(7))")
                }
            }
            .controlSize(.small).disabled(target == nil || store.isPerformingAction)
        }
    }
}

private struct TakeoverSheet: View {
    let store: WorkbenchStore
    let ui: UIState
    let target: InterventionTarget
    let task: TaskWire
    @Environment(\.dismiss) private var dismiss
    @State private var agent: String
    @State private var model = ""
    @State private var effort = ""
    @State private var reason = ""
    @State private var preserveWorktree = true
    @State private var forceStop = false
    @State private var errorMessage: String?

    init(store: WorkbenchStore, ui: UIState, target: InterventionTarget, task: TaskWire) {
        self.store = store
        self.ui = ui
        self.target = target
        self.task = task
        _agent = State(initialValue: TaskWire.nativeAgents.first { $0 != task.agent } ?? "codex")
    }

    var body: some View {
        VStack(alignment: .leading, spacing: Space.l) {
            Text("转交接管").font(.title3.weight(.semibold))
            Text("任务 #\(task.id) · \(RoleStyle.name(task.agent)) · 第 \(target.attempt) 次尝试")
                .font(.callout).foregroundStyle(.secondary)
            Picker("接管代理", selection: $agent) {
                ForEach(TaskWire.nativeAgents, id: \.self) { Text(verbatim: $0).tag($0) }
            }
            .pickerStyle(.segmented)
            .onChange(of: agent) {
                model = ""
                effort = ""
            }
            TextField("模型（可选）", text: $model).textFieldStyle(.roundedBorder)
            Picker("推理深度", selection: $effort) {
                Text("默认").tag("")
                ForEach(RoleModelPreference.efforts(for: agent), id: \.self) { Text(verbatim: $0).tag($0) }
            }
            Divider()
            Toggle("保留工作区半成品改动", isOn: $preserveWorktree)
            if task.canRequestNativeStop {
                Toggle("停止此尝试的原生进程后接管", isOn: $forceStop)
            }
            TextField("转交原因（可选）", text: $reason, axis: .vertical)
                .lineLimit(2...5).textFieldStyle(.roundedBorder)
            if let errorMessage {
                Text(errorMessage).font(.caption).foregroundStyle(.red).textSelection(.enabled)
            }
            HStack {
                Spacer()
                Button("取消") { dismiss() }.keyboardShortcut(.cancelAction)
                Button("确认接管", action: confirm).buttonStyle(.borderedProminent)
                    .keyboardShortcut(.defaultAction)
                    .disabled(!target.isCurrent(in: store) || !store.backendCapabilities.contains(.takeover))
            }
        }
        .disabled(store.isPerformingAction)
        .padding(Space.xl).frame(width: 380)
    }

    private func confirm() {
        Task {
            guard target.isCurrent(in: store), !store.isPerformingAction else { return }
            errorMessage = nil
            let receipt = await store.takeoverTask(taskID: task.id, expectedAttempt: target.attempt, to: agent,
                model: model.optionalField, effort: effort.optionalField, reason: reason.optionalField,
                preserveWorktree: preserveWorktree, forceStop: task.canRequestNativeStop && forceStop)
            guard store.selectedRunID == target.runID else { return }
            if let receipt {
                let handoff = receipt.handoffCommit.map { " · 交接提交 \($0.prefix(7))" } ?? ""
                ui.toast = .init(message: "已转交给 \(RoleStyle.name(receipt.task.agent)) · 第 \(receipt.attempt) 次尝试" + handoff)
                dismiss()
            } else {
                errorMessage = store.bannerErrorMessage
            }
        }
    }
}
