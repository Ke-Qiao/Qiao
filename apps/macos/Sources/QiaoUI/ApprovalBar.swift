import QiaoKit
import SwiftUI

typealias ApprovalTarget = ReviewCandidate

struct ApprovalBar: View {
    private struct ReviewRequest: Equatable {
        let taskID: Int64
        let revision: Int64?
    }

    @Bindable var store: WorkbenchStore
    @Bindable var ui: UIState
    let integrator: TaskWire
    let project: ProjectWire?
    @State private var approval: ApprovalTarget?
    @State private var webPreview: WebPreviewSource?
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @AppStorage("io.qiao.reduceFlowMotion") private var appReduceMotion = false

    private var standardGit: Bool { !store.developerMode && project?.workspaceKind != .folder }

    private var deliveryTitle: String {
        guard store.developerMode && project?.workspaceKind != .folder else { return "改动已准备好，可以交付" }
        let mode = store.savedRunConfig?.effectiveCheckMode ?? store.selectedRun?.checkMode
        return mode == .custom ? "测试已通过，可以合入" : "检查已完成，可以合入"
    }

    var body: some View {
        let review = store.taskReviews[integrator.id]
        let target = ApprovalTarget(store: store, review: review)

        Group {
            if standardGit {
                VStack(alignment: .leading, spacing: Space.s) {
                    Label(StandardModeCopy.readyMessage, systemImage: "folder")
                        .font(.headline)
                    FlowLayout(spacing: Space.s) { actions(for: target) }
                }
                .frame(maxWidth: .infinity, alignment: .leading)
            } else {
                HStack(spacing: 14) {
                    Image(systemName: "arrow.triangle.merge")
                        .font(.system(size: 18, weight: .semibold))
                        .foregroundStyle(.tint)
                        .frame(width: 34, height: 34)
                        .background(Color.accentColor.opacity(0.12), in: Circle())

                    VStack(alignment: .leading, spacing: 3) {
                        Text(deliveryTitle)
                            .font(.headline)
                        if project?.workspaceKind == .folder {
                            Text(project?.repoName ?? "").font(.callout).foregroundStyle(.secondary)
                        } else if store.developerMode {
                            HStack(spacing: 6) {
                                Text(project?.shortBase ?? "")
                                Image(systemName: "arrow.right")
                                    .imageScale(.small)
                                Text(review.map { String($0.commit.prefix(7)) } ?? "读取中…")
                            }
                            .font(.system(size: 11, design: .monospaced))
                            .foregroundStyle(.secondary)
                        }
                    }

                    Spacer(minLength: 16)
                    actions(for: target)
                }
            }
        }
        .padding(.leading, 14)
        .padding(.trailing, 12)
        .padding(.vertical, 12)
        .floatingSurface(cornerRadius: Radius.floating)
        .frame(maxWidth: 640)
        .findWebPreview(target.flatMap { _ in WebPreviewSource(store: store, task: integrator) }, available: $webPreview)
        .task(id: ReviewRequest(taskID: integrator.id, revision: store.snapshot?.activeReviewRevision)) {
            await store.loadReview(taskID: integrator.id)
        }
        .sheet(item: $approval) { target in
            ApprovalDeliverySheet(store: store, target: target)
        }
    }

    @ViewBuilder private func actions(for target: ApprovalTarget?) -> some View {
        if target != nil && webPreview != nil {
            WebPreviewButton(store: store, task: integrator, available: $webPreview)
                .controlSize(.large)
        }
        Button("查看变更") {
            withAnimation(reduceMotion || appReduceMotion ? nil : .snappy(duration: 0.22, extraBounce: 0)) {
                store.selectedTaskID = integrator.id
                ui.inspectorTab = .changes
                ui.isShowingInspector = true
            }
        }
        .controlSize(.large)

        if let target {
            Button(standardGit ? StandardModeCopy.applyAction : "交付…") {
                approval = target
            }
            .buttonStyle(.borderedProminent)
            .controlSize(.large)
            .disabled(store.isPerformingAction)
        } else {
            // A disabled prominent button loses its bezel and reads as plain text; show the wait instead.
            Button {} label: {
                HStack(spacing: 6) {
                    ProgressView().controlSize(.small)
                    Text(standardGit ? "正在读取改动…" : "读取候选…")
                }
            }
            .buttonStyle(.bordered)
            .controlSize(.large)
            .disabled(true)
        }
    }
}

struct ApprovalDeliverySheet: View {
    let store: WorkbenchStore
    let target: ApprovalTarget
    @State private var reverified: ApprovalTarget?
    @State private var status: DeliveryStatusWire?
    @State private var readingStatus = true
    @State private var rebasing = false
    @State private var evidence: ApprovalTarget?
    private var candidate: ApprovalTarget { reverified ?? target }
    @Environment(\.dismiss) private var dismiss
    @State private var mode: DeliveryMode
    @State private var targetDir: String?
    private let isFolder: Bool
    private var standardGit: Bool { !isFolder && !store.developerMode }

    init(store: WorkbenchStore, target: ApprovalTarget) {
        self.store = store
        self.target = target
        isFolder = store.snapshot?.project?.workspaceKind == .folder
        _mode = State(initialValue: isFolder ? .apply : StandardModeCopy.DeliveryChoice.originalFolder.mode)
    }
    @State private var branch = ""
    @State private var message = ""
    @State private var approvalPolicy: ApprovalPolicyWire = .autoOnCleanReplay
    @State private var submitting = false
    @State private var error: String?

    private var delivery: ApprovalDelivery {
        if standardGit {
            return ApprovalDelivery(mode: mode == .branch ? .branch : .ffOnly, targetBranch: branch)
        }
        return ApprovalDelivery(mode: mode, targetBranch: branch, message: message, targetDir: targetDir)
    }
    private var canEnqueueDelivery: Bool {
        !isFolder && !standardGit && (mode == .ffOnly || mode == .squash) && store.backendCapabilities.contains(.coordQueue)
    }
    private var reviewIsCurrent: Bool {
        candidate.isCurrent(in: store)
    }

    private var canConfirm: Bool {
        guard reviewIsCurrent && !store.isPerformingAction else { return false }
        if mode == .export { return targetDir != nil }
        if mode == .ffOnly {
            if standardGit && store.backendCapabilities.contains(.deliveryStatus) && status == nil { return false }
            return !readingStatus && status?.worktreeClean != false && status?.canFastForward != false
        }
        return true
    }

    private var summary: String {
        switch mode {
        case .apply: "将修改安全同步回原文件夹，并在 Qiao 内保留原文件备份，不会生成 .git。"
        case .export: "导出完整修改结果到你选择的新文件夹，原目录保持不变。"
        case .ffOnly: "将干净的原分支 \(target.branch) 从基线快进到受测提交。"
        case .branch: "将受测提交交付到 \(delivery.targetBranch ?? "自动命名的 qiao/… 分支")，主仓可继续工作。"
        case .squash: "将受测改动压为一个提交，交付到 \(delivery.targetBranch ?? target.branch)。"
        }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            Text(standardGit ? "保存这次改动" : "交付集成结果").font(.headline)
            if isFolder {
                Picker("交付方式", selection: $mode) {
                    Text("应用到原文件夹（推荐）").tag(DeliveryMode.apply)
                    Text("另存为新文件夹（原文件夹不动）").tag(DeliveryMode.export)
                }
                .pickerStyle(.radioGroup)
                if mode == .export {
                    Button("选择导出文件夹…") {
                        if let url = Platform.chooseDirectory(title: "选择导出文件夹", message: "选择一个空文件夹，或在这里新建一个文件夹。") {
                            targetDir = url.path
                        }
                    }
                    if let targetDir { Text(targetDir).font(.caption).textSelection(.enabled) }
                }
            } else if standardGit {
                ForEach(StandardModeCopy.DeliveryChoice.allCases, id: \.mode) { choice in
                    deliveryCard(choice)
                }
                if mode == .branch { TextField("版本名称（可留空）", text: $branch) }
                if mode == .ffOnly { standardFolderStatus }
            } else {
                HStack {
                    Text("受测提交 \(candidate.commit.prefix(12)) · 审阅版本 \(candidate.reviewRevision)")
                        .font(.callout.monospacedDigit()).textSelection(.enabled)
                    Spacer()
                    if store.backendCapabilities.contains(.deliveryStatus) {
                        Button { Task { await loadStatus() } } label: { Label("刷新交付状态", systemImage: "arrow.clockwise") }
                            .buttonStyle(.borderless).labelStyle(.iconOnly).disabled(readingStatus || !reviewIsCurrent)
                    }
                }
                Picker("交付方式", selection: $mode) {
                    ForEach([DeliveryMode.ffOnly, .branch, .squash], id: \.self) { Text($0.rawValue).tag($0) }
                }
                .pickerStyle(.segmented)
                if mode == .ffOnly, let status {
                    if status.headDiverged {
                        VStack(alignment: .leading, spacing: 6) {
                            Label(status.behindCommits > 0 ? "主分支已前进 \(status.behindCommits) 个提交" : "主分支已偏离运行基线",
                                  systemImage: "arrow.triangle.branch")
                                .font(.callout.weight(.medium)).help(status.currentHead)
                            if store.backendCapabilities.contains(.rebaseVerify) {
                                Button("变基到最新主线并复测") { Task { await rebase() } }
                                    .disabled(!reviewIsCurrent || store.isPerformingAction)
                                if rebasing { ProgressView("正在复跑检查…").controlSize(.small) }
                            }
                        }
                        .padding(10).frame(maxWidth: .infinity, alignment: .leading)
                        .background(Palette.well, in: RoundedRectangle(cornerRadius: Radius.row))
                    }
                    if !status.worktreeClean {
                        Text("请先处理主仓中的未提交改动。").font(.caption).foregroundStyle(.secondary)
                    } else if !status.headDiverged && !status.canFastForward {
                        Text("当前分支无法快进到受测提交。").font(.caption).foregroundStyle(.secondary)
                    }
                }
                if mode != .ffOnly {
                    TextField(mode == .branch ? "目标分支（留空自动命名）" : "目标分支（留空使用原分支）", text: $branch)
                }
                if mode == .squash { TextField("提交说明（可选）", text: $message, axis: .vertical).lineLimit(1...4) }
            }
            if canEnqueueDelivery {
                Picker("队列重放策略", selection: $approvalPolicy) {
                    ForEach(ApprovalPolicyWire.allCases, id: \.self) { policy in
                        Text(policy.label).tag(policy)
                    }
                }
                .pickerStyle(.menu)
            }
            if !standardGit { Text(summary).font(.callout).foregroundStyle(.secondary) }
            if reverified != nil, reviewIsCurrent {
                Label(standardGit ? "已同步最新内容并通过检查" : "变基复测已通过", systemImage: "checkmark.seal").font(.callout)
            }
            if let error { Text(error).foregroundStyle(.red).textSelection(.enabled) }
            if !reviewIsCurrent {
                Text(standardGit ? "这次改动有了新版本。请关闭窗口，重新查看后再保存。" : "审阅版本已更新，请关闭后重新查看候选。")
                    .foregroundStyle(.orange)
            }
            HStack {
                if !isFolder && store.developerMode && store.backendCapabilities.contains(.prDraft) {
                    Button("证据链 PR 预览…") { evidence = candidate }
                        .disabled(!reviewIsCurrent || store.isPerformingAction)
                }
                Spacer()
                Button("取消", role: .cancel) { dismiss() }
                if canEnqueueDelivery {
                    Button("加入交付队列") {
                        let choice = delivery
                        let target = candidate
                        let policy = approvalPolicy
                        guard reviewIsCurrent, !submitting else { return }
                        submitting = true
                        Task {
                            defer { submitting = false }
                            guard store.selectedRunID == target.runID else { return }
                            do {
                                _ = try await store.enqueueIntegrationCandidate(
                                    target,
                                    delivery: choice,
                                    approvalPolicy: policy
                                )
                                dismiss()
                            } catch { self.error = error.localizedDescription }
                        }
                    }
                    .disabled(!reviewIsCurrent || store.isPerformingAction)
                    .help("交由项目交付队列按序自动重放、复测并落盘；即使主线已前进也可直接排队")
                }
                Button(standardGit ? "确认保存" : "确认交付") {
                    let choice = delivery
                    let target = candidate
                    guard canConfirm, !submitting else { return }
                    submitting = true
                    Task {
                        defer { submitting = false }
                        guard store.selectedRunID == target.runID else { return }
                        do {
                            try await store.approveIntegrationCandidate(taskID: target.taskID, expectedCommit: target.commit,
                                                                        reviewRevision: target.reviewRevision, delivery: choice)
                            dismiss()
                        } catch {
                            if standardGit && choice.mode == .branch {
                                self.error = "未能保存独立新版本。可以更换版本名称，或留空让 Qiao 命名后再试。"
                            } else {
                                self.error = standardGit ? "这次保存未完成。请重新检查原文件夹后再试。" : error.localizedDescription
                            }
                        }
                    }
                }
                .buttonStyle(.borderedProminent)
                .disabled(!canConfirm)
            }
        }
        .textFieldStyle(.roundedBorder)
        .padding(22)
        .frame(width: 480)
        .disabled(submitting)
        .interactiveDismissDisabled(submitting)
        .onChange(of: standardGit) { _, enabled in
            if enabled && mode == .squash { mode = .ffOnly }
            error = nil
        }
        .task(id: candidate) { if !isFolder { await loadStatus() } }
        .sheet(item: $evidence) { EvidencePRSheet(store: store, candidate: $0, initialBranch: branch) }
    }

    private func deliveryCard(_ choice: StandardModeCopy.DeliveryChoice) -> some View {
        let selected = mode == choice.mode
        let shape = RoundedRectangle(cornerRadius: Radius.row, style: .continuous)
        return Button { mode = choice.mode } label: {
            HStack(alignment: .top, spacing: Space.s) {
                Image(systemName: selected ? "checkmark.circle.fill" : "circle")
                    .foregroundStyle(selected ? Color.accentColor : Color.secondary)
                    .accessibilityHidden(true)
                VStack(alignment: .leading, spacing: Space.xs) {
                    Text(choice.title).font(Typo.bodyEmphasis)
                    Text(choice.subtitle).font(Typo.caption).foregroundStyle(.secondary)
                }
                .multilineTextAlignment(.leading)
            }
            .padding(Space.m)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(Palette.tile, in: shape)
            .overlay { shape.strokeBorder(selected ? Color.accentColor : Palette.tileStroke, lineWidth: selected ? 1.5 : 0.6) }
            .contentShape(shape)
        }
        .buttonStyle(.plain)
        .accessibilityAddTraits(selected ? .isSelected : [])
    }

    @ViewBuilder private var standardFolderStatus: some View {
        if store.backendCapabilities.contains(.deliveryStatus) {
            if let status {
                ForEach(StandardModeCopy.warnings(for: status), id: \.self) { warning in
                    Label(warning, systemImage: "exclamationmark.circle")
                        .font(.callout)
                }
                if status.headDiverged && !status.canFastForward && store.backendCapabilities.contains(.rebaseVerify) {
                    Button("同步最新内容并复查") { Task { await rebase() } }
                        .disabled(!reviewIsCurrent || store.isPerformingAction)
                }
            }
            if readingStatus || rebasing {
                ProgressView(rebasing ? "正在同步和检查…" : "正在检查原文件夹…").controlSize(.small)
            } else if status == nil || error != nil || status?.worktreeClean == false || status?.canFastForward == false {
                Button("重新检查原文件夹") { Task { await loadStatus() } }
                    .buttonStyle(.link)
                    .disabled(!reviewIsCurrent || store.isPerformingAction)
            }
        }
    }

    private func loadStatus() async {
        let pin = candidate
        readingStatus = true
        error = nil
        status = nil
        do {
            let current = try await store.deliveryStatus(for: pin)
            if !Task.isCancelled, candidate == pin { status = current }
        } catch {
            if !Task.isCancelled {
                self.error = standardGit ? "暂时无法检查原文件夹。请重新检查，或保存为独立新版本。" : error.localizedDescription
            }
        }
        if !Task.isCancelled { readingStatus = false }
    }

    private func rebase() async {
        let pin = candidate
        guard reviewIsCurrent, !submitting else { return }
        submitting = true
        rebasing = true
        error = nil
        defer { submitting = false; rebasing = false }
        do {
            guard let receipt = try await store.rebaseVerify(pin) else { return }
            guard let next = ApprovalTarget(store: store, review: store.taskReviews[pin.taskID]),
                  next.runID == pin.runID, next.taskID == receipt.taskID, next.commit == receipt.commit,
                  next.reviewRevision == receipt.reviewRevision else {
                error = standardGit ? "检查已完成。请关闭窗口，重新查看最新改动。" : "复测已完成，请重新打开审阅查看新候选。"
                return
            }
            status = nil
            readingStatus = true
            reverified = next
        } catch {
            self.error = standardGit ? "同步或检查未完成。请重试，或保存为独立新版本。" : error.localizedDescription
        }
    }
}
