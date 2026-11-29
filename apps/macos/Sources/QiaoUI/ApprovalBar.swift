import QiaoKit
import SwiftUI

struct ApprovalBar: View {
    @Bindable var store: WorkbenchStore
    @Bindable var ui: UIState
    let integrator: TaskWire
    let project: ProjectWire?

    fileprivate struct ApprovalTarget: Identifiable {
        let id = UUID()
        let runID: UUID
        let taskID: Int64
        let commit: String
        let reviewRevision: Int64
        let branch: String
    }
    @State private var approval: ApprovalTarget?

    var body: some View {
        let review = store.taskReviews[integrator.id]
        let branch = project?.displayBranch ?? "目标分支"

        HStack(spacing: 14) {
            Image(systemName: "arrow.triangle.merge")
                .font(.system(size: 18, weight: .semibold))
                .foregroundStyle(.tint)
                .frame(width: 34, height: 34)
                .background(Color.accentColor.opacity(0.12), in: Circle())

            VStack(alignment: .leading, spacing: 3) {
                Text("测试已通过，可以合入")
                    .font(.headline)
                HStack(spacing: 6) {
                    Text(project?.shortBase ?? "")
                    Image(systemName: "arrow.right")
                        .imageScale(.small)
                    Text(review.map { String($0.commit.prefix(7)) } ?? "读取中…")
                }
                .font(.system(size: 11, design: .monospaced))
                .foregroundStyle(.secondary)
            }

            Spacer(minLength: 16)

            Button("查看变更") {
                withAnimation(.snappy(duration: 0.22, extraBounce: 0)) {
                    store.selectedTaskID = integrator.id
                    ui.inspectorTab = .changes
                    ui.isShowingInspector = true
                }
            }
            .controlSize(.large)

            Button("交付…") {
                if let runID = store.selectedRunID, let review, let revision = review.reviewRevision {
                    approval = ApprovalTarget(runID: runID, taskID: integrator.id, commit: review.commit,
                                              reviewRevision: revision, branch: branch)
                }
            }
            .buttonStyle(.borderedProminent)
            .controlSize(.large)
            .disabled(review?.reviewRevision == nil || review?.reviewRevision != store.snapshot?.activeReviewRevision || store.isPerformingAction)
        }
        .padding(.leading, 14)
        .padding(.trailing, 12)
        .padding(.vertical, 12)
        .floatingSurface(cornerRadius: 22)
        .frame(maxWidth: 640)
        .task(id: store.snapshot?.activeReviewRevision) {
            await store.loadReview(taskID: integrator.id)
        }
        .sheet(item: $approval) { target in
            ApprovalDeliverySheet(store: store, target: target)
        }
    }
}

private struct ApprovalDeliverySheet: View {
    let store: WorkbenchStore
    let target: ApprovalBar.ApprovalTarget
    @Environment(\.dismiss) private var dismiss
    @State private var mode: DeliveryMode = .ffOnly
    @State private var branch = ""
    @State private var message = ""
    @State private var submitting = false
    @State private var error: String?

    private var delivery: ApprovalDelivery { .init(mode: mode, targetBranch: branch, message: message) }
    private var reviewIsCurrent: Bool {
        store.selectedRunID == target.runID && store.snapshot?.activeReviewRevision == target.reviewRevision
            && store.taskReviews[target.taskID]?.commit == target.commit
            && store.taskReviews[target.taskID]?.reviewRevision == target.reviewRevision
    }

    private var summary: String {
        switch mode {
        case .ffOnly: "将干净的原分支 \(target.branch) 从基线快进到受测提交。"
        case .branch: "将受测提交交付到 \(delivery.targetBranch ?? "自动命名的 qiao/… 分支")，主仓可继续工作。"
        case .squash: "将受测改动压为一个提交，交付到 \(delivery.targetBranch ?? target.branch)。"
        }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            Text("交付集成结果").font(.headline)
            Text("受测提交 \(target.commit.prefix(12)) · 审阅版本 \(target.reviewRevision)")
                .font(.callout.monospacedDigit()).textSelection(.enabled)
            Picker("交付方式", selection: $mode) {
                ForEach(DeliveryMode.allCases, id: \.self) { Text($0.rawValue).tag($0) }
            }
            .pickerStyle(.segmented)
            if mode != .ffOnly {
                TextField(mode == .branch ? "目标分支（留空自动命名）" : "目标分支（留空使用原分支）", text: $branch)
            }
            if mode == .squash { TextField("提交说明（可选）", text: $message, axis: .vertical).lineLimit(1...4) }
            Text(summary).font(.callout).foregroundStyle(.secondary)
            if let error { Text(error).foregroundStyle(.red).textSelection(.enabled) }
            if !reviewIsCurrent { Text("审阅版本已更新，请关闭后重新查看候选。").foregroundStyle(.orange) }
            HStack {
                Spacer()
                Button("取消", role: .cancel) { dismiss() }
                Button("确认交付") {
                    let choice = delivery
                    guard reviewIsCurrent, !submitting else { return }
                    submitting = true
                    Task {
                        defer { submitting = false }
                        guard store.selectedRunID == target.runID else { return }
                        do {
                            try await store.approveIntegrationCandidate(taskID: target.taskID, expectedCommit: target.commit,
                                                                        reviewRevision: target.reviewRevision, delivery: choice)
                            dismiss()
                        } catch { self.error = error.localizedDescription }
                    }
                }
                .buttonStyle(.borderedProminent)
                .disabled(!reviewIsCurrent || store.isPerformingAction)
            }
        }
        .textFieldStyle(.roundedBorder)
        .padding(22)
        .frame(width: 440)
        .disabled(submitting)
        .interactiveDismissDisabled(submitting)
    }
}
