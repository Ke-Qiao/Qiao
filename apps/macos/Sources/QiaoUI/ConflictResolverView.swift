import QiaoKit
import SwiftUI

enum ConflictPhase: Equatable {
    case pending, resolving, resolutionFailed, aiResolved, manuallyResolved, checkFailed

    var title: String {
        switch self {
        case .pending: "冲突待调解"
        case .resolving: "冲突调解中"
        case .resolutionFailed: "冲突调解失败"
        case .aiResolved: "已 AI 调解"
        case .manuallyResolved: "已手动调解"
        case .checkFailed: "已调解 · 检查失败"
        }
    }

    var tint: Color {
        switch self {
        case .pending: .orange
        case .resolutionFailed, .checkFailed: .red
        case .resolving, .aiResolved, .manuallyResolved: .indigo
        }
    }

    var offersResolver: Bool { self == .pending || self == .resolutionFailed }
}

struct ConflictPresentation {
    let phase: ConflictPhase
    let paths: [String]
    let worktree: String
    var summary: String?
    var expectedAttempt: UInt32?

    init?(task: TaskWire, attempt: AttemptWire?, info: ConflictInfoWire?, reviewed: ConflictInfoWire?) {
        guard task.isIntegrator else { return nil }
        let current = attempt.flatMap { $0.status == task.status ? $0 : nil }
        switch task.status {
        case "completed":
            guard let reviewed, reviewed.taskID == task.id, reviewed.resolutionCommit != nil else { return nil }
            let merges = (reviewed.previous ?? []) + [reviewed]
            phase = merges.contains { $0.resolverAgent != nil } ? .aiResolved : .manuallyResolved
            paths = reviewed.conflictedPaths
            worktree = reviewed.worktreePath
        case "claimed", "queued":
            guard let info, info.taskID == task.id, info.status == "resolving" else { return nil }
            phase = .resolving
            paths = info.conflictedPaths
            worktree = info.worktreePath
        case "failed":
            let diagnostic = task.conflict ?? current?.conflict
            // conflict_info also returns conflicts from earlier, unrelated attempts.
            let live = info.flatMap { record -> ConflictInfoWire? in
                guard record.taskID == task.id else { return nil }
                if let diagnostic, diagnostic.worktree != record.worktreePath { return nil }
                if let current { return current.number == record.attempt ? record : nil }
                return diagnostic == nil ? nil : record
            }
            guard let files = diagnostic?.conflictedFiles ?? live?.conflictedPaths,
                  let tree = diagnostic?.worktree ?? live?.worktreePath else { return nil }
            paths = files
            worktree = tree
            summary = diagnostic?.summary
            switch live?.status {
            case "check_failed": phase = .checkFailed
            case "resolution_failed": phase = .resolutionFailed
            case "resolving": phase = .resolving
            case "resolved": phase = live?.resolverAgent == nil ? .manuallyResolved : .aiResolved
            default: phase = .pending
            }
            if phase.offersResolver || phase == .checkFailed {
                if let live { expectedAttempt = live.attempt }
                else if current?.conflict == nil || current?.conflict == diagnostic { expectedAttempt = current?.number }
            }
        default:
            return nil
        }
    }
}

extension WorkbenchStore {
    func conflictPresentation(for task: TaskWire) -> ConflictPresentation? {
        ConflictPresentation(task: task, attempt: taskAttempts[task.id]?.last, info: conflictInfoByTask[task.id],
                             reviewed: taskReviews[task.id]?.conflictResolution)
    }
}

struct EvidenceCapsule: View {
    let title: String
    let symbol: String
    let tint: Color

    var body: some View {
        Label(title, systemImage: symbol)
            .font(.caption2.weight(.semibold))
            .foregroundStyle(tint)
            .padding(.horizontal, 7)
            .padding(.vertical, 3)
            .background(tint.opacity(0.11), in: Capsule())
    }
}

struct ConflictResolverView: View {
    let store: WorkbenchStore
    let ui: UIState
    let runID: UUID
    let task: TaskWire
    let conflict: ConflictPresentation
    let canResolve: Bool

    @State private var agent = "codex"
    @State private var model = ""
    @State private var effort = ""

    var body: some View {
        Callout(tint: conflict.phase.tint, symbol: "arrow.triangle.branch") {
            Text(conflict.phase.title).font(.headline)
            if store.developerMode {
                conflictDetails
                if canResolve {
                    if offersAIResolution {
                        Divider()
                        resolverOptions
                        resolverButton
                    }
                    manualControls
                }
            } else {
                if offersAIResolution {
                    Text("多位助手改到了同一处内容，点下方按钮即可让 AI 自动协调合并，无需你手动处理代码冲突。")
                        .font(Typo.callout)
                    resolverButton
                }
                DisclosureGroup("手动处理（开发者）") {
                    VStack(alignment: .leading, spacing: Space.s) {
                        conflictDetails
                        if offersAIResolution { resolverOptions }
                        if canResolve { manualControls }
                    }
                }
                .font(Typo.callout)
            }
        }
    }

    private var offersAIResolution: Bool {
        canResolve && conflict.phase.offersResolver && store.backendCapabilities.contains(.resolveConflict)
    }

    @ViewBuilder private var conflictDetails: some View {
        if let summary = conflict.summary {
            Text(store.developerMode ? summary : FriendlyDiagnostics.sanitized(summary)).font(.caption).textSelection(.enabled)
        }
        ForEach(conflict.paths, id: \.self) { path in
            Text(verbatim: path).font(.callout.monospaced()).textSelection(.enabled)
        }
        if [.resolutionFailed, .checkFailed].contains(conflict.phase), let result = task.result {
            Text(store.developerMode ? result : FriendlyDiagnostics.sanitized(result)).font(.caption).textSelection(.enabled)
        }
        Text(verbatim: conflict.worktree).font(.caption.monospaced()).textSelection(.enabled)
        HStack {
            Button("在访达中显示") { Platform.reveal(conflict.worktree) }
            Button("复制工作树路径") { ui.copy(conflict.worktree, feedback: "已复制冲突工作树路径") }
        }
        .buttonStyle(.link)
    }

    @ViewBuilder private var manualControls: some View {
        Divider()
        Text("手动处理时，在上面的工作树中解决冲突并提交合并，再继续集成检查。").font(.caption)
        Button("继续集成") {
            guard let attempt = conflict.expectedAttempt else { return }
            Task {
                guard store.selectedRunID == runID, store.selectedTaskID == task.id else { return }
                await store.continueIntegration(taskID: task.id, expectedAttempt: attempt)
            }
        }
        .disabled(conflict.expectedAttempt == nil || store.isPerformingAction)
    }

    @ViewBuilder private var resolverOptions: some View {
        Picker("调解代理", selection: $agent) {
            ForEach(TaskWire.nativeAgents, id: \.self) { Text(RoleStyle.name($0)).tag($0) }
        }
        .onChange(of: agent) { _, _ in model = ""; effort = "" }
        .task(id: agent) {
            if store.modelCatalogs[agent] == nil { await store.refreshModelCatalog(for: agent) }
        }
        HStack {
            TextField("模型 ID（留空使用默认）", text: $model).textFieldStyle(.roundedBorder)
            if let models = store.modelCatalogs[agent]?.models, !models.isEmpty {
                Menu("模型目录") {
                    ForEach(models, id: \.self) { name in Button(name) { model = name } }
                }
                .fixedSize()
            }
        }
        Picker("推理深度", selection: $effort) {
            Text("CLI 默认").tag("")
            ForEach(RoleModelPreference.efforts(for: agent), id: \.self) { Text($0).tag($0) }
        }
    }

    private var resolverButton: some View {
        Button("AI 调解冲突") {
            guard let attempt = conflict.expectedAttempt else { return }
            let modelID = model.trimmingCharacters(in: .whitespacesAndNewlines)
            Task {
                guard store.selectedRunID == runID, store.selectedTaskID == task.id else { return }
                await store.resolveConflict(taskID: task.id, expectedAttempt: attempt, agent: agent,
                                            model: modelID.isEmpty ? nil : modelID,
                                            reasoningEffort: effort.isEmpty ? nil : effort)
            }
        }
        .buttonStyle(.borderedProminent)
        .disabled(conflict.expectedAttempt == nil || store.isPerformingAction)
    }
}

struct ConflictResolutionCard: View {
    let resolution: ConflictInfoWire

    var body: some View {
        Callout(tint: .indigo, symbol: "arrow.triangle.merge") {
            Text("冲突调解增量").font(.headline)
            ForEach((resolution.previous ?? []) + [resolution], id: \.attempt) { merge in
                Text("第 \(merge.attempt) 次集成尝试 · \(merge.resolverAgent.map(RoleStyle.name) ?? "手动调解")")
                    .font(.callout.weight(.medium))
                ForEach(merge.conflictedPaths, id: \.self) { path in
                    Text(verbatim: path).font(.caption.monospaced()).textSelection(.enabled)
                }
                if let diff = merge.resolutionDiffSummary, !diff.isEmpty {
                    DisclosureGroup("查看调解差异") { LogBox(text: diff, height: 160) }
                }
                if merge.diffTruncated {
                    Text("调解差异超过 256 KiB，仅显示已读取的部分。").font(.caption).foregroundStyle(.secondary)
                }
            }
        }
    }
}

struct ConflictPolicyEditor: View {
    @Binding var policy: OnConflictWire?

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text("冲突自动调解").font(.caption.weight(.medium)).foregroundStyle(.secondary)
            Picker("冲突自动调解", selection: Binding(
                get: { policy?.agent },
                set: { agent in
                    guard agent != policy?.agent else { return }
                    policy = agent.map { OnConflictWire(agent: $0, maxAttempts: policy?.maxAttempts) }
                }
            )) {
                Text("关闭").tag(String?.none)
                ForEach(TaskWire.nativeAgents, id: \.self) { Text(RoleStyle.name($0)).tag(Optional($0)) }
            }
            .pickerStyle(.segmented)
            .labelsHidden()
            if let policy {
                Stepper("最多尝试 \(policy.maxAttempts ?? 1) 次", value: Binding(
                    get: { self.policy?.maxAttempts ?? 1 }, set: { self.policy?.maxAttempts = $0 }
                ), in: 1...3)
            }
        }
        .font(.callout)
    }
}
