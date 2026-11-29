import QiaoKit
import SwiftUI

struct ApprovalBar: View {
    @Bindable var store: WorkbenchStore
    @Bindable var ui: UIState
    let integrator: TaskWire
    let project: ProjectWire?

    private struct ApprovalTarget {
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
                    if let review, case .passed = TestOutcome.parse(review.checkLog ?? "") {
                        Text("·")
                        Text("快进合入 \(branch)")
                            .font(.caption)
                    }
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

            Button("合入 \(branch)") {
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
        .confirmationDialog(
            "合入到 \(approval?.branch ?? branch)？",
            isPresented: Binding(get: { approval != nil }, set: { if !$0 { approval = nil } }),
            titleVisibility: .visible, presenting: approval
        ) { target in
            Button("合入 \(String(target.commit.prefix(7)))") {
                Task {
                    guard store.selectedRunID == target.runID else { return }
                    do {
                        try await store.approveIntegrationCandidate(taskID: target.taskID, expectedCommit: target.commit,
                                                                    reviewRevision: target.reviewRevision)
                    } catch {
                        if store.selectedRunID == target.runID { store.bannerErrorMessage = error.localizedDescription }
                    }
                }
            }
            Button("取消", role: .cancel) {}
        } message: { target in
            Text("\(target.branch) 将快进到通过测试的提交。合入前会再次确认源仓库工作区干净、基线未变。")
        }
    }
}
