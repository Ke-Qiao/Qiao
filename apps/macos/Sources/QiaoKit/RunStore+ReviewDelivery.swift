import Foundation

extension WorkbenchStore {
    private var staleReview: QiaoAPIError {
        QiaoAPIError(code: "stale_review", message: "审阅版本已更新，请重新查看候选。")
    }

    private func endpoint(for candidate: ReviewCandidate, allowBranchReceipt: Bool = false) throws -> (QiaoIPCClient, String) {
        guard candidate.isCurrent(in: self) || (allowBranchReceipt && candidate == ReviewCandidate(approvedBranchIn: self)),
              let activeClient,
              let project = snapshot?.project?.root ?? selectedRun?.projectPath else { throw staleReview }
        return (activeClient, project)
    }

    /// Only a missing operation hides a control. A failed check or stale pin reaches the caller.
    private func supported<T: Sendable>(_ capability: BackendCapability, on client: QiaoIPCClient,
                                        _ request: () async throws -> T?) async throws -> T? {
        guard backendCapabilities.contains(capability) else { return nil }
        let result = try await request()
        if result == nil, activeClient === client { backendCapabilities.remove(capability) }
        return result
    }

    public func diffAttribution(for candidate: ReviewCandidate) async throws -> DiffAttributionWire? {
        guard activeClient != nil else { return nil }
        let (client, _) = try endpoint(for: candidate)
        let attribution = try await supported(.diffAttribution, on: client) {
            try await client.diffAttribution(task: candidate.taskID)
        }
        guard let attribution else { return nil }
        guard candidate.isCurrent(in: self), attribution.taskID == candidate.taskID,
              attribution.commit == candidate.commit else { throw staleReview }
        return attribution
    }

    public func addInlineComment(_ comment: InlineDiffCommentWire, to candidate: ReviewCandidate) {
        guard candidate.isCurrent(in: self), !isPerformingAction else { return }
        inlineComments[candidate, default: []].append(comment)
    }

    public func removeInlineComment(at index: Int, from candidate: ReviewCandidate) {
        guard !isPerformingAction, inlineComments[candidate]?.indices.contains(index) == true else { return }
        inlineComments[candidate]?.remove(at: index)
    }

    public func reviseComments(for candidate: ReviewCandidate) async throws -> ReviseCommentsWire? {
        let (client, _) = try endpoint(for: candidate)
        guard !isPerformingAction, let comments = inlineComments[candidate], !comments.isEmpty else { return nil }
        bannerErrorMessage = nil
        actionsInFlight += 1
        defer { finishAction() }
        // revise_comments accepts no client pin. Re-read the candidate immediately before sending.
        let latest = try await client.review(task: candidate.taskID)
        guard candidate.isCurrent(in: self), latest.taskID == candidate.taskID, latest.commit == candidate.commit,
              latest.reviewRevision == candidate.reviewRevision else { throw staleReview }
        guard let receipt = try await supported(.reviseComments, on: client, {
            try await client.reviseComments(integrationTask: candidate.taskID, comments: comments)
        }) else { return nil }
        inlineComments.removeValue(forKey: candidate)
        var resumeError: String?
        do { _ = try await client.resume() } catch { resumeError = error.localizedDescription }
        await refreshRun(using: client, full: true)
        if activeClient === client, let resumeError {
            bannerErrorMessage = "评论已送达，任务已重新排队。请恢复后台执行器。\n\(resumeError)"
        }
        return receipt
    }

    public func previewArtifacts(runID: UUID, task: Int64, attempt: UInt32) async throws -> PreviewArtifactsWire? {
        guard selectedRunID == runID, let client = activeClient else { return nil }
        let artifacts = try await supported(.previewArtifacts, on: client) {
            try await client.previewArtifacts(task: task, attempt: attempt)
        }
        return activeClient === client ? artifacts : nil
    }

    public func deliveryStatus(for candidate: ReviewCandidate) async throws -> DeliveryStatusWire? {
        guard activeClient != nil else { return nil }
        let (client, project) = try endpoint(for: candidate)
        let status = try await supported(.deliveryStatus, on: client) {
            try await client.deliveryStatus(project: project, task: candidate.taskID)
        }
        return candidate.isCurrent(in: self) ? status : nil
    }

    public func rebaseVerify(_ candidate: ReviewCandidate) async throws -> RebaseVerifyWire? {
        let (client, project) = try endpoint(for: candidate)
        guard !isPerformingAction else { return nil }
        bannerErrorMessage = nil
        actionsInFlight += 1
        defer { finishAction() }
        guard let receipt = try await supported(.rebaseVerify, on: client, {
            try await client.rebaseVerify(project: project, task: candidate.taskID, expect: candidate.commit,
                                          reviewRevision: candidate.reviewRevision)
        }) else { return nil }
        guard activeClient === client else { return nil }
        inlineComments.removeValue(forKey: candidate)
        await refreshRun(using: client, full: true)
        guard activeClient === client else { return nil }
        await loadReview(taskID: candidate.taskID)
        return receipt
    }

    public func prDraft(for candidate: ReviewCandidate) async throws -> PRDraftWire? {
        let (client, project) = try endpoint(for: candidate, allowBranchReceipt: true)
        guard let draft = try await supported(.prDraft, on: client, {
            try await client.prDraft(project: project, task: candidate.taskID)
        }) else { return nil }
        guard candidate.isCurrent(in: self) || candidate == ReviewCandidate(approvedBranchIn: self),
              candidate.matches(draft) else { throw staleReview }
        return draft
    }

    public func createPR(for candidate: ReviewCandidate, targetBranch: String, baseBranch: String?,
                         push: Bool = false) async throws -> CreatePRWire? {
        let (client, project) = try endpoint(for: candidate, allowBranchReceipt: true)
        if let approval = snapshot?.approval, targetBranch != approval.targetBranch {
            throw QiaoAPIError(code: "delivered_branch", message: "请使用已交付的本地分支创建 PR。")
        }
        guard !isPerformingAction else { return nil }
        bannerErrorMessage = nil
        actionsInFlight += 1
        defer { finishAction() }
        do {
            let receipt = try await supported(.createPR, on: client) {
                try await client.createPR(project: project, task: candidate.taskID, expect: candidate.commit,
                                          reviewRevision: candidate.reviewRevision, targetBranch: targetBranch,
                                          baseBranch: baseBranch, push: push, dryRun: !push)
            }
            guard let receipt else { return nil }
            guard candidate.matches(receipt.draft), receipt.mode == "branch", receipt.dryRun == !push,
                  receipt.targetBranch == targetBranch else { throw staleReview }
            if push {
                guard let url = receipt.url.flatMap(URL.init(string:)), ["https", "http"].contains(url.scheme),
                      url.host != nil else {
                    throw QiaoAPIError(code: "invalid_pr_url", message: "交付回执缺少可打开的 PR 地址，请查看已交付分支。")
                }
                if let index = runs.firstIndex(where: { $0.id == candidate.runID }) {
                    runs[index].pullRequestURL = url
                    savePersistedRuns()
                    let run = runs[index]
                    onMetadataSync?(run.id, run.lastKnownStatus, run.isApproved, run.projectPath)
                }
                await refreshRun(using: client, full: true)
            }
            return receipt
        } catch {
            if push {
                // The local branch may already be delivered when git push or gh fails.
                await refreshRun(using: client, full: true)
                if activeClient === client { bannerErrorMessage = error.localizedDescription }
            }
            throw error
        }
    }
}
