import Foundation

extension WorkbenchStore {
    // Project and archive operations work from Home even when no run is attached.
    // Export pins its own connection to the chosen database across selection changes.
    private func report<T: Sendable>(_ capability: BackendCapability, database: URL? = nil,
                                     client existing: QiaoIPCClient? = nil,
                                     _ read: (QiaoIPCClient) async throws -> T?) async throws -> T? {
        guard backendCapabilities.contains(capability), !isPreview else { return nil }
        let client = try existing ?? QiaoIPCClient(executableURL: requireExecutable(),
                                                   databaseURL: database ?? storageRootURL.appendingPathComponent("report-probe.sqlite"))
        defer { if existing == nil { Task { await client.close() } } }
        let result = try await read(client)
        if !(await client.supports(capability)), resolvedExecutableURL == client.executableURL {
            backendCapabilities.remove(capability)
        }
        return result
    }

    public func projectPlaybook(_ project: String) async throws -> PlaybookReadWire? {
        try await report(.playbookRead) { try await $0.playbookRead(project: project) }
    }

    public func distillPlaybook(_ project: String, write: Bool = false) async throws -> PlaybookDistillWire? {
        try await report(.playbookDistill) { try await $0.playbookDistill(project: project, library: runsDirectory.path, write: write) }
    }

    public func projectAnalytics(_ project: String) async throws -> ROIAnalyticsWire? {
        try await report(.analytics) { try await $0.analytics(project: project, library: runsDirectory.path) }
    }

    public func exportBundle(for run: RunRecord, out: URL) async throws -> QiaoRunExportWire? {
        try await report(.exportBundle, database: URL(fileURLWithPath: run.databasePath)) { try await $0.exportBundle(out: out) }
    }

    public func inspectBundle(_ file: URL) async throws -> QiaoRunBundleWire? {
        try await report(.inspectBundle) { try await $0.inspectBundle(file: file) }
    }

    public func flightTimeline(for run: RunRecord) async throws -> TimelineWire? {
        guard selectedRunID == run.id, let client = activeClient else { return nil }
        return try await report(.timeline, client: client) { try await $0.timeline() }
    }

    public func savedCapsule(for run: RunRecord) async throws -> ContextCapsuleWire? {
        guard selectedRunID == run.id, let client = activeClient else { return nil }
        return try await report(.contextCapsule, client: client) { try await $0.contextCapsule() }
    }

    public func flightActivity(for span: TimelineSpanWire, in run: RunRecord) async throws -> TaskActivityStreamState? {
        guard selectedRunID == run.id, let client = activeClient, backendCapabilities.contains(.activity) else { return nil }
        var stream = TaskActivityStreamState(taskID: span.taskID, attempt: span.attempt)
        do {
            while true {
                try Task.checkCancellation()
                let page = try await client.activity(task: span.taskID, attempt: span.attempt, after: stream.nextCursor, limit: 1000)
                guard activeClient === client else { throw CancellationError() }
                stream.events += page.events
                stream.truncated = stream.truncated || page.truncated
                let advanced = page.nextCursor > stream.nextCursor
                stream.nextCursor = page.nextCursor
                guard advanced, page.events.count == 1000 else { return stream }
            }
        } catch where Self.isUnsupportedOperationError(error) {
            if activeClient === client { backendCapabilities.remove(.activity) }
            return nil
        }
    }
}
