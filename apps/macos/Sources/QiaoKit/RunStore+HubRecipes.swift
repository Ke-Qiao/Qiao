import Foundation

extension WorkbenchStore {
    func resetHubClient() {
        if let hubClient { Task { await hubClient.close() } }
        hubClient = nil
        hubConfigurationID = UUID()
        workerNodes = nil
        hubStatus = nil
        workerNodesError = nil
    }

    /// These operations are global and can run before a project or database has been opened.
    private func hubOperation<T: Sendable>(_ capability: BackendCapability,
        _ operation: (QiaoIPCClient) async throws -> T?) async throws -> T? {
        guard !isPreview, backendCapabilities.contains(capability) else { return nil }
        let client: QiaoIPCClient
        if let hubClient { client = hubClient }
        else {
            client = try QiaoIPCClient(executableURL: requireExecutable(),
                                       databaseURL: storageRootURL.appendingPathComponent("probe-nonexistent.sqlite"))
            hubClient = client
        }
        let value: T?
        do {
            value = try await operation(client)
        } catch {
            guard hubClient === client else { throw CancellationError() }
            throw error
        }
        guard hubClient === client else { throw CancellationError() }
        if value == nil { backendCapabilities.remove(capability) }
        return value
    }

    public func refreshWorkerNodes() async {
        let configuration = hubConfigurationID
        guard !isPreview, refreshingWorkerNodes != configuration else { return }
        refreshingWorkerNodes = configuration
        defer { if refreshingWorkerNodes == configuration { refreshingWorkerNodes = nil } }
        do {
            let nodes = try await hubOperation(.hubNodes) { try await $0.hubNodes() }
            let status = try? await hubOperation(.hubStatus) { try await $0.hubStatus() }
            guard configuration == hubConfigurationID else { return }
            workerNodes = nodes
            hubStatus = status
            workerNodesError = nil
        } catch is CancellationError {
        } catch {
            guard configuration == hubConfigurationID else { return }
            workerNodes = nil
            workerNodesError = error.localizedDescription
        }
    }

    public func monitorWorkerNodes() async {
        guard !isPreview else { return }
        while !Task.isCancelled && backendCapabilities.contains(.hubNodes) {
            await refreshWorkerNodes()
            do { try await Task.sleep(for: .seconds(5)) } catch { return }
        }
    }

    public func enrollWorker(host: String?, port: UInt16?, ttlSecs: UInt32? = nil) async throws -> HubEnrollWire? {
        try await hubOperation(.hubEnroll) { try await $0.hubEnroll(host: host, port: port, ttlSecs: ttlSecs) }
    }

    public func startHub(bind: String = "0.0.0.0:7443", advertiseMDNS: Bool = false) async throws -> HubStatusWire? {
        let status = try await hubOperation(.hubStart) { try await $0.hubStart(bind: bind, advertiseMDNS: advertiseMDNS) }
        if let status { hubStatus = status }
        await refreshWorkerNodes()
        return status
    }

    public func stopHub() async throws {
        _ = try await hubOperation(.hubStop) { try await $0.hubStop() }
        await refreshWorkerNodes()
    }

    public func recipes(project: String?) async throws -> [RecipeWire]? {
        try await hubOperation(.recipes) { try await $0.recipes(project: project) }
    }
}
