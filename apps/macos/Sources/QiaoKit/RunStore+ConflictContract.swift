extension WorkbenchStore {
    func refreshConflictAndContractEvidence(using client: QiaoIPCClient, snapshot snap: SnapshotWire,
                                            changedTasks: Set<Int64>?) async {
        if let report = await performCapabilityCall(.contractLocks, { try await client.contractLocks() }),
           activeClient === client, snapshot?.cursor == snap.cursor {
            contractLocks = report
        }

        for task in snap.tasks where task.isIntegrator && (changedTasks?.contains(task.id) ?? true) {
            // An unrelated branch may advance the run cursor while this task's evidence is in flight.
            func stillCurrent() -> Bool {
                activeClient === client && (events.last { $0.taskID == task.id }?.seq ?? 0) <= snap.cursor
            }
            guard stillCurrent(), backendCapabilities.contains(.conflictInfo) else { continue }
            guard let info = await performCapabilityCall(.conflictInfo, { try await client.conflictInfo(task: task.id) }),
                  stillCurrent() else { continue }
            conflictInfoByTask[task.id] = info
            guard let info else { continue }
            if task.status == "completed" {
                // Only the current candidate's review can associate a historical resolution with this attempt.
                await loadReview(taskID: task.id)
            } else if task.status == "failed", task.conflict?.worktree == info.worktreePath, info.attempt > 1 {
                if info.status == "check_failed", info.resolutionCommit != nil {
                    failedConflictResolutions[task.id] = info
                }
                if let review = try? await client.failedConflictReview(task: task.id),
                   stillCurrent(), review.taskID == task.id, review.attempt == info.attempt {
                    failedConflictResolutions[task.id] = review.conflictResolution
                }
            }
        }
    }
}
