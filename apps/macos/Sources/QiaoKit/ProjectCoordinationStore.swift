import Foundation
import Observation

@Observable
@MainActor
public final class ProjectCoordinationStore {
    public var statusByProject: [String: CoordStatusResponseWire] = [:]
    public var briefByProject: [String: CoordBriefResponseWire] = [:]
    public var collisionsByProject: [String: CoordCollisionsResponseWire] = [:]
    public var previewByProject: [String: CoordPreviewResponseWire] = [:]
    public var semanticReviewByProject: [String: CoordSemanticReviewResponseWire] = [:]
    public var requestsByProject: [String: [CoordRequestRecordWire]] = [:]
    public var queueByProject: [String: CoordQueueResponseWire] = [:]
    public var ticketsByProject: [String: [CoordTicketRecordWire]] = [:]
    public var isLoadingByProject: [String: Bool] = [:]
    public var errorByProject: [String: String] = [:]

    public init() {}

    public static func projectKey(for projectPath: String) -> String {
        (projectPath as NSString).standardizingPath
    }

    public func status(for projectPath: String) -> CoordStatusResponseWire? {
        statusByProject[Self.projectKey(for: projectPath)]
    }

    public func brief(for projectPath: String) -> CoordBriefResponseWire? {
        briefByProject[Self.projectKey(for: projectPath)]
    }

    public func collisionsReport(for projectPath: String) -> CoordCollisionsResponseWire? {
        collisionsByProject[Self.projectKey(for: projectPath)]
    }

    public func collisions(for projectPath: String) -> [CoordCollisionRecordWire] {
        (collisionsByProject[Self.projectKey(for: projectPath)]?.collisions ?? []).sorted { lhs, rhs in
            if lhs.state == .intentional && rhs.state != .intentional { return false }
            if lhs.state != .intentional && rhs.state == .intentional { return true }
            if lhs.severity.rank != rhs.severity.rank { return lhs.severity.rank > rhs.severity.rank }
            return lhs.path < rhs.path
        }
    }

    public func openCollisions(for projectPath: String) -> [CoordCollisionRecordWire] {
        collisions(for: projectPath).filter { $0.state != .resolved && $0.state != .intentional }
    }

    public func highCollisionCount(for projectPath: String) -> Int {
        openCollisions(for: projectPath).filter { $0.severity.rank >= CoordSeverityWire.high.rank }.count
    }

    public func queueResponse(for projectPath: String) -> CoordQueueResponseWire? {
        queueByProject[Self.projectKey(for: projectPath)]
    }

    public func queueEntries(for projectPath: String) -> [CoordDeliveryEntryWire] {
        queueByProject[Self.projectKey(for: projectPath)]?.entries ?? []
    }

    public func activeQueueEntries(for projectPath: String) -> [CoordDeliveryEntryWire] {
        queueEntries(for: projectPath).filter { $0.state != .delivered && $0.state != .cancelled }
    }

    public func tickets(for projectPath: String) -> [CoordTicketRecordWire] {
        ticketsByProject[Self.projectKey(for: projectPath)] ?? []
    }

    public func preview(for projectPath: String) -> CoordPreviewResponseWire? {
        previewByProject[Self.projectKey(for: projectPath)]
    }

    public func semanticReview(for projectPath: String) -> CoordSemanticReviewResponseWire? {
        semanticReviewByProject[Self.projectKey(for: projectPath)]
    }

    public func leases(for projectPath: String) -> [CoordLeaseRecordWire] {
        statusByProject[Self.projectKey(for: projectPath)]?.leases ?? []
    }

    public func requests(for projectPath: String) -> [CoordRequestRecordWire] {
        requestsByProject[Self.projectKey(for: projectPath)] ?? []
    }

    public func runDeps(for projectPath: String) -> [CoordRunDepWire] {
        statusByProject[Self.projectKey(for: projectPath)]?.runDeps ?? []
    }

    public func runDeps(for projectPath: String, childRunUUID: String) -> [CoordRunDepWire] {
        runDeps(for: projectPath).filter { $0.childRunUUID == childRunUUID }
    }

    public func isLoading(for projectPath: String) -> Bool {
        isLoadingByProject[Self.projectKey(for: projectPath)] ?? false
    }

    public func error(for projectPath: String) -> String? {
        errorByProject[Self.projectKey(for: projectPath)]
    }

    public func hasVisibleBadge(for projectPath: String) -> Bool {
        let activeQueue = activeQueueEntries(for: projectPath).count
        let openColl = openCollisions(for: projectPath).count
        let st = status(for: projectPath)
        let pendingTickets = st?.pendingTickets ?? tickets(for: projectPath).count
        let multiRunCount = (st?.activeRuns ?? 0) + (st?.unlandedRuns ?? 0)
        return activeQueue > 0 || openColl > 0 || pendingTickets > 0 || multiRunCount > 1
    }

    public func reset() {
        statusByProject = [:]
        briefByProject = [:]
        collisionsByProject = [:]
        previewByProject = [:]
        semanticReviewByProject = [:]
        requestsByProject = [:]
        queueByProject = [:]
        ticketsByProject = [:]
        isLoadingByProject = [:]
        errorByProject = [:]
    }
}

extension WorkbenchStore {
    public func refreshProjectCoordination(for projectPath: String) async {
        guard !isPreview, let client = activeClient else { return }
        await refreshProjectCoordination(for: projectPath, using: client)
    }

    func refreshProjectCoordinationIfDue(
        using client: QiaoIPCClient,
        snapshot snap: SnapshotWire,
        full: Bool,
        hasEvents: Bool
    ) async {
        guard !isPreview,
              backendCapabilities.contains(.coordStatus),
              let projectPath = snap.project?.root ?? selectedRun?.projectPath,
              !projectPath.isEmpty else { return }
        let active = snap.status == "running" || snap.status == "pending"
            || !coordination.activeQueueEntries(for: projectPath).isEmpty
        let now = ContinuousClock.now
        guard full || (active ? now >= (nextCoordCheck ?? now) : hasEvents) else { return }
        let next = now.advanced(by: .seconds(4))
        nextCoordCheck = next
        await refreshProjectCoordination(for: projectPath, using: client)
    }

    private func refreshProjectCoordination(for projectPath: String, using client: QiaoIPCClient) async {
        let key = ProjectCoordinationStore.projectKey(for: projectPath)
        coordination.isLoadingByProject[key] = true
        defer { coordination.isLoadingByProject[key] = false }

        async let st = backendCapabilities.contains(.coordStatus) ? (try? client.coordStatus(project: projectPath)) : nil
        async let br = backendCapabilities.contains(.coordBrief) ? (try? client.coordBrief(project: projectPath)) : nil
        async let cols = backendCapabilities.contains(.coordCollisions) ? (try? client.coordCollisions(project: projectPath)) : nil
        async let reqs = backendCapabilities.contains(.coordCollisions) ? (try? client.coordRequests(project: projectPath)) : nil
        async let queue = backendCapabilities.contains(.coordQueue) ? (try? client.coordQueue(project: projectPath, includeTerminal: true)) : nil
        async let tks = backendCapabilities.contains(.coordTickets) ? (try? client.ticketList(project: projectPath, includeTerminal: false)) : nil

        let (statusResult, briefResult, collisionsResult, requestsResult, queueResult, ticketsResult) = await (st, br, cols, reqs, queue, tks)
        let unsupported = await client.unsupportedCapabilities
        guard activeClient === client else { return }
        if !unsupported.isEmpty { backendCapabilities.subtract(unsupported) }

        if let statusResult { coordination.statusByProject[key] = statusResult }
        if let briefResult { coordination.briefByProject[key] = briefResult }
        if let collisionsResult { coordination.collisionsByProject[key] = collisionsResult }
        if let requestsResult { coordination.requestsByProject[key] = requestsResult }
        if let queueResult { coordination.queueByProject[key] = queueResult }
        if let ticketsResult { coordination.ticketsByProject[key] = ticketsResult }
        coordination.errorByProject.removeValue(forKey: key)
    }

    @discardableResult
    public func enqueueIntegrationCandidate(
        _ candidate: ReviewCandidate,
        delivery: ApprovalDelivery,
        approvalPolicy: ApprovalPolicyWire = .autoOnCleanReplay
    ) async throws -> CoordDeliveryEntryWire? {
        guard candidate.isCurrent(in: self),
              let client = activeClient,
              let project = snapshot?.project?.root ?? selectedRun?.projectPath else {
            throw QiaoAPIError(code: "stale_review", message: "审阅版本已更新，请重新查看候选。")
        }
        guard !isPerformingAction else { return nil }
        bannerErrorMessage = nil
        actionsInFlight += 1
        defer { finishAction() }

        let entry = try await client.coordEnqueue(
            project: project,
            task: candidate.taskID,
            expectCommit: candidate.commit,
            reviewRevision: candidate.reviewRevision,
            delivery: delivery,
            approvalPolicy: approvalPolicy
        )
        let unsupported = await client.unsupportedCapabilities
        if !unsupported.isEmpty { backendCapabilities.subtract(unsupported) }
        guard activeClient === client else { return entry }
        await refreshProjectCoordination(for: project, using: client)
        await refreshRun(using: client, full: true)
        return entry
    }

    @discardableResult
    public func reapproveDeliveryEntry(
        projectPath: String,
        entry: Int64,
        attempt: UInt32,
        expectCommit: String
    ) async throws -> CoordDeliveryEntryWire? {
        guard let client = activeClient, !isPerformingAction else { return nil }
        actionsInFlight += 1
        defer { finishAction() }
        let updated = try await client.coordReapprove(
            project: projectPath,
            entry: entry,
            attempt: attempt,
            expectCommit: expectCommit
        )
        guard activeClient === client else { return updated }
        await refreshProjectCoordination(for: projectPath, using: client)
        await refreshRun(using: client, full: true)
        return updated
    }

    @discardableResult
    public func continueDeliveryConflict(
        projectPath: String,
        entry: Int64
    ) async throws -> CoordDeliveryEntryWire? {
        guard let client = activeClient, !isPerformingAction else { return nil }
        actionsInFlight += 1
        defer { finishAction() }
        let updated = try await client.coordResolve(project: projectPath, entry: entry)
        guard activeClient === client else { return updated }
        await refreshProjectCoordination(for: projectPath, using: client)
        return updated
    }

    @discardableResult
    public func togglePauseDelivery(
        projectPath: String,
        entry: Int64,
        paused: Bool
    ) async throws -> CoordDeliveryEntryWire? {
        guard let client = activeClient, !isPerformingAction else { return nil }
        actionsInFlight += 1
        defer { finishAction() }
        let updated = try await client.coordPause(project: projectPath, entry: entry, paused: paused)
        guard activeClient === client else { return updated }
        await refreshProjectCoordination(for: projectPath, using: client)
        return updated
    }

    @discardableResult
    public func cancelDeliveryEntry(
        projectPath: String,
        entry: Int64
    ) async throws -> CoordDeliveryEntryWire? {
        guard let client = activeClient, !isPerformingAction else { return nil }
        actionsInFlight += 1
        defer { finishAction() }
        let updated = try await client.coordCancelDelivery(project: projectPath, entry: entry)
        guard activeClient === client else { return updated }
        await refreshProjectCoordination(for: projectPath, using: client)
        return updated
    }

    @discardableResult
    public func markCollisionIntentional(
        projectPath: String,
        collisionID: String,
        intentional: Bool
    ) async throws -> CoordCollisionRecordWire? {
        guard let client = activeClient, !isPerformingAction else { return nil }
        actionsInFlight += 1
        defer { finishAction() }
        let updated = try await client.coordMarkOverlap(
            project: projectPath,
            collision: collisionID,
            intentional: intentional
        )
        guard activeClient === client else { return updated }
        await refreshProjectCoordination(for: projectPath, using: client)
        return updated
    }

    @discardableResult
    public func tickDeliveryQueue(projectPath: String) async throws -> Bool {
        guard let client = activeClient, !isPerformingAction else { return false }
        actionsInFlight += 1
        defer { finishAction() }
        let res = try await client.coordTick(project: projectPath)
        guard activeClient === client else { return res?.progressed ?? false }
        await refreshProjectCoordination(for: projectPath, using: client)
        await refreshRun(using: client, full: true)
        return res?.progressed ?? false
    }

    @discardableResult
    public func resolveDeliveryConflictWithAgent(
        projectPath: String,
        entry: Int64,
        agent: String,
        model: String? = nil,
        reasoningEffort: String? = nil
    ) async throws -> CoordDeliveryEntryWire? {
        guard let client = activeClient, !isPerformingAction else { return nil }
        actionsInFlight += 1
        defer { finishAction() }
        let updated = try await client.coordResolve(
            project: projectPath,
            entry: entry,
            agent: agent,
            model: model,
            reasoningEffort: reasoningEffort
        )
        guard activeClient === client else { return updated }
        await refreshProjectCoordination(for: projectPath, using: client)
        return updated
    }

    @discardableResult
    public func reorderDeliveryQueue(
        projectPath: String,
        targetRef: String,
        order: [Int64]
    ) async throws -> CoordQueueResponseWire? {
        guard let client = activeClient, !isPerformingAction else { return nil }
        actionsInFlight += 1
        defer { finishAction() }
        let updated = try await client.coordReorder(project: projectPath, targetRef: targetRef, order: order)
        guard activeClient === client else { return updated }
        await refreshProjectCoordination(for: projectPath, using: client)
        return updated
    }

    @discardableResult
    public func expandTaskScope(
        projectPath: String,
        taskID: Int64,
        paths: [String] = [],
        allowAll: Bool = true
    ) async throws -> CoordExpandScopeResponseWire? {
        guard let client = activeClient, !isPerformingAction else { return nil }
        actionsInFlight += 1
        defer { finishAction() }
        let updated = try await client.coordExpandScope(task: taskID, paths: paths, allowAll: allowAll)
        guard activeClient === client else { return updated }
        await refreshProjectCoordination(for: projectPath, using: client)
        await refreshRun(using: client, full: true)
        return updated
    }

    @discardableResult
    public func submitProjectTicket(
        projectPath: String,
        title: String? = nil,
        request: String,
        expectedPaths: [String] = [],
        priority: TicketPriorityWire = .normal,
        triageMode: TriageModeWire = .auto,
        dryRun: Bool = false
    ) async throws -> TicketSubmitResponseWire? {
        guard let client = activeClient, !isPerformingAction else { return nil }
        actionsInFlight += 1
        defer { finishAction() }
        let response = try await client.ticketSubmit(
            project: projectPath,
            title: title,
            request: request,
            expectedPaths: expectedPaths,
            priority: priority,
            triageMode: triageMode,
            dryRun: dryRun
        )
        guard activeClient === client else { return response }
        if !dryRun {
            await refreshProjectCoordination(for: projectPath, using: client)
        }
        return response
    }

    @discardableResult
    public func resolveProjectTicket(
        projectPath: String,
        ticketID: Int64,
        action: TicketResolveActionWire,
        after: String? = nil,
        into: Int64? = nil
    ) async throws -> CoordTicketRecordWire? {
        guard let client = activeClient, !isPerformingAction else { return nil }
        actionsInFlight += 1
        defer { finishAction() }
        let updated = try await client.ticketResolve(
            project: projectPath,
            ticketID: ticketID,
            action: action,
            after: after,
            into: into
        )
        guard activeClient === client else { return updated }
        await refreshProjectCoordination(for: projectPath, using: client)
        return updated
    }

    @discardableResult
    public func cancelProjectTicket(
        projectPath: String,
        ticketID: Int64
    ) async throws -> CoordTicketRecordWire? {
        guard let client = activeClient, !isPerformingAction else { return nil }
        actionsInFlight += 1
        defer { finishAction() }
        let updated = try await client.ticketCancel(project: projectPath, ticketID: ticketID)
        guard activeClient === client else { return updated }
        await refreshProjectCoordination(for: projectPath, using: client)
        return updated
    }

    @discardableResult
    public func runCombinedPreview(
        projectPath: String,
        verify: Bool = true,
        force: Bool = false
    ) async throws -> CoordPreviewResponseWire? {
        guard let client = activeClient, !isPerformingAction else { return nil }
        actionsInFlight += 1
        defer { finishAction() }
        let result = try await client.coordPreview(project: projectPath, verify: verify, force: force)
        guard activeClient === client else { return result }
        if let result {
            coordination.previewByProject[ProjectCoordinationStore.projectKey(for: projectPath)] = result
        }
        await refreshProjectCoordination(for: projectPath, using: client)
        return result
    }

    @discardableResult
    public func triggerAutoCoordination(projectPath: String) async throws -> [CoordRequestRecordWire]? {
        guard let client = activeClient, !isPerformingAction else { return nil }
        actionsInFlight += 1
        defer { finishAction() }
        let created = try await client.coordNegotiate(project: projectPath)
        guard activeClient === client else { return created }
        await refreshProjectCoordination(for: projectPath, using: client)
        return created
    }

    @discardableResult
    public func refreshRunDependency(
        projectPath: String,
        childRunUUID: String,
        parentRunUUID: String
    ) async throws -> CoordRunDepWire? {
        guard let client = activeClient, !isPerformingAction else { return nil }
        actionsInFlight += 1
        defer { finishAction() }
        let dep = try await client.coordRefreshDep(
            project: projectPath,
            childRunUUID: childRunUUID,
            parentRunUUID: parentRunUUID
        )
        guard activeClient === client else { return dep }
        await refreshProjectCoordination(for: projectPath, using: client)
        return dep
    }

    @discardableResult
    public func runSemanticReview(
        projectPath: String,
        agent: String? = nil
    ) async throws -> CoordSemanticReviewResponseWire? {
        guard let client = activeClient, !isPerformingAction else { return nil }
        actionsInFlight += 1
        defer { finishAction() }
        let review = try await client.coordSemanticReview(project: projectPath, agent: agent)
        guard activeClient === client else { return review }
        if let review {
            coordination.semanticReviewByProject[ProjectCoordinationStore.projectKey(for: projectPath)] = review
        }
        await refreshProjectCoordination(for: projectPath, using: client)
        return review
    }

    @discardableResult
    public func releaseExclusiveLease(
        projectPath: String,
        resourceKey: String
    ) async throws -> CoordLeaseRecordWire? {
        guard let client = activeClient, !isPerformingAction else { return nil }
        actionsInFlight += 1
        defer { finishAction() }
        let rec = try await client.coordLeaseRelease(project: projectPath, resourceKey: resourceKey)
        guard activeClient === client else { return rec }
        await refreshProjectCoordination(for: projectPath, using: client)
        return rec
    }
}
