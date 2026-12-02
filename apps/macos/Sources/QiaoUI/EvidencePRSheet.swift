import QiaoKit
import SwiftUI

struct PRBranchOptions: Equatable {
    let target: String
    let base: String?

    init(target: String, base: String) {
        self.target = target.trimmingCharacters(in: .whitespacesAndNewlines)
        let trimmed = base.trimmingCharacters(in: .whitespacesAndNewlines)
        self.base = trimmed.isEmpty ? nil : trimmed
    }

    var canCreatePR: Bool { !target.isEmpty && target != base }
}

struct EvidencePRSheet: View {
    let store: WorkbenchStore
    let candidate: ApprovalTarget
    @Environment(\.dismiss) private var dismiss
    @State private var targetBranch: String
    @State private var baseBranch = ""
    @State private var draft: PRDraftWire?
    @State private var receipt: CreatePRWire?
    @State private var submitting = false
    @State private var copied = false
    @State private var error: String?
    @State private var reload = 0

    init(store: WorkbenchStore, candidate: ApprovalTarget, initialBranch: String) {
        self.store = store
        self.candidate = candidate
        _targetBranch = State(initialValue: initialBranch.isEmpty ? "qiao/review-\(candidate.commit.prefix(10))" : initialBranch)
    }

    private var options: PRBranchOptions { .init(target: targetBranch, base: baseBranch) }
    private var branchDelivered: Bool { candidate == ReviewCandidate(approvedBranchIn: store) }
    private var current: Bool { candidate.isCurrent(in: store) || branchDelivered }

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack {
                Text("证据链 PR 预览").font(.headline)
                Spacer()
                if let draft {
                    Button(copied ? "已复制" : "复制 Markdown") { copied = Platform.copy(draft.body) }
                }
                Button("完成") { dismiss() }.keyboardShortcut(.cancelAction)
            }
            if let draft {
                Text(verbatim: draft.title).font(.title3.weight(.medium)).textSelection(.enabled)
                ScrollView {
                    Text(verbatim: draft.body).font(.callout.monospaced()).textSelection(.enabled)
                        .frame(maxWidth: .infinity, alignment: .leading).padding(12)
                }
                .background(Palette.well, in: RoundedRectangle(cornerRadius: Radius.row))
                HStack {
                    TextField("交付分支", text: $targetBranch).accessibilityLabel("交付分支").disabled(branchDelivered)
                    TextField("PR 基线（默认 \(candidate.branch)）", text: $baseBranch).accessibilityLabel("PR 基线分支")
                }
                .textFieldStyle(.roundedBorder)
                if let receipt {
                    if receipt.dryRun {
                        Text("预演命令 · \(receipt.targetBranch)").font(.caption.weight(.medium))
                        ScrollView(.horizontal) {
                            Text(verbatim: receipt.commands.map(PipelinePresets.displayCommand).joined(separator: "\n"))
                                .font(.caption.monospaced()).textSelection(.enabled)
                        }
                    } else if let url = receipt.url.flatMap(URL.init(string:)) {
                        Link("查看草稿 PR", destination: url)
                    }
                }
                if !current, receipt?.dryRun != false {
                    Text("审阅状态已更新，请重新查看候选。").font(.caption).foregroundStyle(.secondary)
                }
                HStack {
                    if branchDelivered {
                        Label("本地分支已交付", systemImage: "checkmark").font(.caption)
                    } else {
                        Button("仅交付本地分支") { Task { await deliverBranch() } }.disabled(options.target.isEmpty)
                    }
                    Spacer()
                    if store.backendCapabilities.contains(.createPR) {
                        Button("预演 PR") { Task { await submit(push: false) } }
                            .buttonStyle(.borderedProminent).disabled(!options.canCreatePR)
                        Button("推送并创建草稿 PR") { Task { await submit(push: true) } }
                            .disabled(!options.canCreatePR)
                    }
                }
                .disabled(!current || store.isPerformingAction)
            } else if error == nil {
                ProgressView("正在读取验证证据…").frame(maxWidth: .infinity, maxHeight: .infinity)
            }
            if let error {
                Text(error).font(.callout).foregroundStyle(.red).textSelection(.enabled)
                if draft == nil, current { Button("重新读取") { reload += 1 } }
            }
            if submitting { ProgressView().controlSize(.small) }
        }
        .padding(20).frame(minWidth: 580, idealWidth: 650, minHeight: 440, idealHeight: 570)
        .disabled(submitting).interactiveDismissDisabled(submitting)
        .onChange(of: options) { _, _ in receipt = nil; error = nil }
        .task(id: reload) {
            error = nil
            do {
                let response = try await store.prDraft(for: candidate)
                guard !Task.isCancelled else { return }
                if let response { draft = response } else { dismiss() }
            } catch { if !Task.isCancelled { self.error = error.localizedDescription } }
        }
    }

    private func deliverBranch() async {
        guard current, !submitting, !options.target.isEmpty else { return }
        submitting = true
        defer { submitting = false }
        do {
            try await store.approveIntegrationCandidate(taskID: candidate.taskID, expectedCommit: candidate.commit,
                                                        reviewRevision: candidate.reviewRevision,
                                                        delivery: .init(mode: .branch, targetBranch: options.target))
            dismiss()
        } catch { self.error = error.localizedDescription }
    }

    private func submit(push: Bool) async {
        guard current, !submitting, options.canCreatePR else { return }
        submitting = true
        error = nil
        defer { submitting = false }
        do {
            receipt = try await store.createPR(for: candidate, targetBranch: options.target, baseBranch: options.base, push: push)
        } catch { self.error = error.localizedDescription }
    }
}
