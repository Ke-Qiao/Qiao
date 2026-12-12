import Foundation

extension WorkbenchStore {
    func resetHubClient() {
        if let hubClient { Task { await hubClient.close() } }
        hubClient = nil
        hubConfigurationID = UUID()
        workerNodes = nil
        hubStatus = nil
        workerNodesError = nil
        discoveredLanPeers = []
        scanningLanPeers = false
        hasScannedLanPeers = false
        lanScanError = nil
        lastConnectionBanner = nil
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

    public func startHub(
        bind: String = "0.0.0.0:7443",
        advertiseMDNS: Bool = false,
        relay: String? = nil
    ) async throws -> HubStatusWire? {
        let trimmedRelay = relay?.trimmingCharacters(in: .whitespacesAndNewlines)
        let effectiveRelay = trimmedRelay?.isEmpty == false ? trimmedRelay : nil
        let status = try await hubOperation(.hubStart) {
            try await $0.hubStart(bind: bind, advertiseMDNS: advertiseMDNS, relay: effectiveRelay)
        }
        if let status { hubStatus = status }
        await refreshWorkerNodes()
        return status
    }

    public func stopHub() async throws {
        _ = try await hubOperation(.hubStop) { try await $0.hubStop() }
        await refreshWorkerNodes()
    }

    public func scanLanPeers(timeoutMs: UInt64 = 2000) async {
        let configuration = hubConfigurationID
        guard !isPreview, !scanningLanPeers, backendCapabilities.contains(.hubScan) else { return }
        scanningLanPeers = true
        lanScanError = nil
        defer {
            if hubConfigurationID == configuration {
                scanningLanPeers = false
            }
        }
        do {
            let scan = try await hubOperation(.hubScan) { try await $0.hubScan(timeoutMs: timeoutMs) }
            guard configuration == hubConfigurationID else { return }
            if let scan {
                discoveredLanPeers = scan.peers
                hasScannedLanPeers = true
                lanScanError = nil
            } else {
                discoveredLanPeers = []
                lanScanError = nil
            }
        } catch is CancellationError {
        } catch {
            guard configuration == hubConfigurationID else { return }
            lanScanError = error.localizedDescription
        }
    }

    public func connectLanPeer(_ peer: DiscoveredLanPeerWire) async throws -> HubConnectResultWire {
        guard peer.offerPort > 0 else {
            throw QiaoAPIError(code: "invalid_request", message: "该工作机暂未开放配对端口，请在该机器运行 qiao worker up --re-pair 后重试。")
        }
        let configuration = hubConfigurationID
        guard let result = try await hubOperation(.hubConnectLan, {
            try await $0.hubConnectLan(ip: peer.ip, offerPort: peer.offerPort, deviceID: peer.deviceID)
        }) else {
            throw QiaoAPIError(code: "unsupported_operation", message: "当前 qiao 后端不支持局域网直连配对，请更新后端后重试。")
        }
        guard configuration == hubConfigurationID else { throw CancellationError() }
        if result.connected {
            discoveredLanPeers = discoveredLanPeers.map { candidate in
                guard candidate.id == peer.id else { return candidate }
                return DiscoveredLanPeerWire(
                    deviceID: candidate.deviceID,
                    name: result.name ?? candidate.name,
                    os: candidate.os,
                    arch: candidate.arch,
                    ip: candidate.ip,
                    offerPort: candidate.offerPort,
                    tools: candidate.tools,
                    labels: candidate.labels,
                    maxConcurrency: candidate.maxConcurrency,
                    alreadyPaired: true,
                    pairedThisHub: true
                )
            }
            let displayName = result.name ?? peer.name
            if let sas = result.sasCode, !sas.isEmpty {
                lastConnectionBanner = "已连接 \(displayName) · 验证码 \(sas)"
            } else {
                lastConnectionBanner = "已连接 \(displayName)"
            }
            await refreshWorkerNodes()
        }
        return result
    }

    public func connectAssistCode(
        _ code: String,
        passcode: String? = nil,
        relay: String? = nil
    ) async throws -> HubConnectResultWire {
        guard let normalized = NormalizedAssistInput.normalize(code: code, passcode: passcode) else {
            throw QiaoAPIError(code: "invalid_request", message: "请输入协助码。")
        }
        let trimmedRelay = relay?.trimmingCharacters(in: .whitespacesAndNewlines)
        let effectiveRelay = trimmedRelay?.isEmpty == false ? trimmedRelay : nil
        let configuration = hubConfigurationID
        guard let result = try await hubOperation(.hubConnectAssist, {
            try await $0.hubConnectAssist(
                assistCode: normalized.code,
                passcode: normalized.passcode,
                relay: effectiveRelay
            )
        }) else {
            throw QiaoAPIError(code: "unsupported_operation", message: "当前 qiao 后端不支持跨网协助码连接，请更新后端后重试。")
        }
        guard configuration == hubConfigurationID else { throw CancellationError() }
        if result.connected {
            let displayName = result.name ?? result.nodeID ?? "远端工作机"
            var summary = ["已连接 \(displayName)", result.modeDisplayLabel]
            if let sas = result.sasCode, !sas.isEmpty {
                summary.append("验证码 \(sas)")
            }
            lastConnectionBanner = summary.joined(separator: " · ")
            await refreshWorkerNodes()
        }
        return result
    }

    public func clearConnectionBanner() {
        lastConnectionBanner = nil
    }

    public func recipes(project: String?) async throws -> [RecipeWire]? {
        try await hubOperation(.recipes) { try await $0.recipes(project: project) }
    }
}
