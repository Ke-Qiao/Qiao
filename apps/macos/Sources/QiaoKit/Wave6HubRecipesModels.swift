import Foundation

public enum WorkerOS: String, Codable, CaseIterable, Sendable {
    case macos, linux, windows
}

public enum WorkerArch: String, Codable, CaseIterable, Sendable {
    case aarch64, x86_64
}

public enum WorkerPoolPolicyWire: String, Codable, Sendable {
    case localOnly = "local_only"
    case auto
}

public enum RedispatchPolicyWire: String, Codable, Sendable {
    case fencedLease = "fenced_lease"
    case requireVerifiedStop = "require_verified_stop"
}

public struct PlacementWire: Codable, Hashable, Sendable {
    public var os: WorkerOS?
    public var arch: WorkerArch?
    public var labels: Set<String>
    public var node: String?

    public init(os: WorkerOS? = nil, arch: WorkerArch? = nil, labels: Set<String> = [], node: String? = nil) {
        self.os = os
        self.arch = arch
        self.labels = labels
        self.node = node
    }

    enum CodingKeys: String, CodingKey { case os, arch, labels, node }

    public init(from decoder: Decoder) throws {
        let c = try decoder.pipelineFields(CodingKeys.self)
        os = try c.decodeIfPresent(WorkerOS.self, forKey: .os)
        arch = try c.decodeIfPresent(WorkerArch.self, forKey: .arch)
        labels = c.contains(.labels) ? try c.decode(Set<String>.self, forKey: .labels) : []
        node = try c.decodeIfPresent(String.self, forKey: .node)
    }

    public func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        try c.encodeIfPresent(os, forKey: .os)
        try c.encodeIfPresent(arch, forKey: .arch)
        if !labels.isEmpty { try c.encode(labels.sorted(), forKey: .labels) }
        try c.encodeIfPresent(node, forKey: .node)
    }

    var validationMessage: String? {
        func validLabel(_ value: String) -> Bool {
            (1...64).contains(value.utf8.count) && value.allSatisfy {
                $0.isASCII && ($0.isLowercase || $0.isNumber || "._=/-".contains($0))
            }
        }
        if labels.count > 32 { return "工作机标签最多可以有 32 个。" }
        let format = "须为 1–64 个小写英文字母、数字或 ._=/-。"
        if !labels.allSatisfy(validLabel) { return "工作机标签" + format }
        if let node, !validLabel(node) { return "工作机 ID" + format }
        return nil
    }
}

public struct HubNodeWire: Codable, Hashable, Identifiable, Sendable {
    public let nodeID: String
    public var id: String { nodeID }
    public let name: String
    public let os: WorkerOS
    public let arch: WorkerArch
    public let tools: [String]
    public let labels: [String]
    public let isLocal: Bool
    public let online: Bool
    public let lastSeenMs: Int64
    public let used: UInt32
    public let maxConcurrency: UInt32
    public let cooldownUntilMs: Int64
    public let rttMs: UInt32?

    enum CodingKeys: String, CodingKey {
        case name, os, arch, tools, labels, online, used
        case nodeID = "node_id", isLocal = "is_local", lastSeenMs = "last_seen_ms"
        case maxConcurrency = "max_concurrency", cooldownUntilMs = "cooldown_until_ms", rttMs = "rtt_ms"
    }
}

public struct HubEnrollWire: Codable, Equatable, Sendable {
    public let pairingURI: String
    public let expiresAtMs: Int64
    public let addr: String
    public let pin: String

    enum CodingKeys: String, CodingKey {
        case pairingURI = "pairing_uri", expiresAtMs = "expires_at_ms", addr, pin
    }

    public var pairCommand: String {
        // Double quotes protect the issuer's query separators in sh, PowerShell and cmd.exe.
        let portable = pairingURI.allSatisfy {
            $0.isASCII && ($0.isLetter || $0.isNumber || ":/?&=[]-._".contains($0))
        }
        if portable { return "qiao worker pair \"\(pairingURI)\"" }
        return PipelinePresets.displayCommand(["qiao", "worker", "pair", pairingURI])
    }
    public var expiresAt: Date { Date(timeIntervalSince1970: Double(expiresAtMs) / 1000) }
}

public struct HubStatusWire: Codable, Equatable, Sendable {
    public let initialized: Bool
    public let running: Bool
    public let pid: Int32?
    public let addr: String?
    public let pin: String?
    public let transport: String?
    public let nodesTotal: Int
    public let nodesOnline: Int
    public let relayAddr: String?
    public let relayConnected: Bool?

    public init(
        initialized: Bool,
        running: Bool,
        pid: Int32? = nil,
        addr: String? = nil,
        pin: String? = nil,
        transport: String? = nil,
        nodesTotal: Int = 0,
        nodesOnline: Int = 0,
        relayAddr: String? = nil,
        relayConnected: Bool? = nil
    ) {
        self.initialized = initialized
        self.running = running
        self.pid = pid
        self.addr = addr
        self.pin = pin
        self.transport = transport
        self.nodesTotal = nodesTotal
        self.nodesOnline = nodesOnline
        self.relayAddr = relayAddr
        self.relayConnected = relayConnected
    }

    enum CodingKeys: String, CodingKey {
        case initialized, running, pid, addr, pin, transport
        case nodesTotal = "nodes_total"
        case nodesOnline = "nodes_online"
        case relayAddr = "relay_addr"
        case relayConnected = "relay_connected"
    }
}

public struct DiscoveredLanPeerWire: Codable, Hashable, Identifiable, Sendable {
    public let deviceID: String
    public let name: String
    public let os: WorkerOS
    public let arch: WorkerArch
    public let ip: String
    public let offerPort: UInt16
    public let tools: [String]
    public let labels: [String]
    public let maxConcurrency: UInt32
    public let alreadyPaired: Bool
    public let pairedThisHub: Bool

    public var id: String { "\(deviceID)-\(ip)-\(offerPort)" }
    public var canAcceptLanOffer: Bool { !pairedThisHub && offerPort > 0 }

    public init(
        deviceID: String,
        name: String,
        os: WorkerOS,
        arch: WorkerArch,
        ip: String,
        offerPort: UInt16,
        tools: [String] = [],
        labels: [String] = [],
        maxConcurrency: UInt32 = 1,
        alreadyPaired: Bool = false,
        pairedThisHub: Bool = false
    ) {
        self.deviceID = deviceID
        self.name = name
        self.os = os
        self.arch = arch
        self.ip = ip
        self.offerPort = offerPort
        self.tools = tools
        self.labels = labels
        self.maxConcurrency = maxConcurrency
        self.alreadyPaired = alreadyPaired
        self.pairedThisHub = pairedThisHub
    }

    enum CodingKeys: String, CodingKey {
        case name, os, arch, ip, tools, labels
        case deviceID = "device_id"
        case offerPort = "offer_port"
        case maxConcurrency = "max_concurrency"
        case alreadyPaired = "already_paired"
        case pairedThisHub = "paired_this_hub"
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        deviceID = try c.decode(String.self, forKey: .deviceID)
        name = try c.decode(String.self, forKey: .name)
        os = try c.decode(WorkerOS.self, forKey: .os)
        arch = try c.decode(WorkerArch.self, forKey: .arch)
        ip = try c.decode(String.self, forKey: .ip)
        offerPort = try c.decode(UInt16.self, forKey: .offerPort)
        tools = try c.decodeIfPresent([String].self, forKey: .tools) ?? []
        labels = try c.decodeIfPresent([String].self, forKey: .labels) ?? []
        maxConcurrency = try c.decodeIfPresent(UInt32.self, forKey: .maxConcurrency) ?? 1
        alreadyPaired = try c.decodeIfPresent(Bool.self, forKey: .alreadyPaired) ?? false
        pairedThisHub = try c.decodeIfPresent(Bool.self, forKey: .pairedThisHub) ?? false
    }
}

public struct HubScanWire: Codable, Equatable, Sendable {
    public let peers: [DiscoveredLanPeerWire]

    public init(peers: [DiscoveredLanPeerWire]) {
        self.peers = peers
    }
}

public struct HubConnectResultWire: Codable, Equatable, Sendable {
    public let connected: Bool
    public let nodeID: String?
    public let name: String?
    public let sasCode: String?
    public let addr: String?
    public let mode: String?
    public let relayAddr: String?

    public init(
        connected: Bool,
        nodeID: String? = nil,
        name: String? = nil,
        sasCode: String? = nil,
        addr: String? = nil,
        mode: String? = nil,
        relayAddr: String? = nil
    ) {
        self.connected = connected
        self.nodeID = nodeID
        self.name = name
        self.sasCode = sasCode
        self.addr = addr
        self.mode = mode
        self.relayAddr = relayAddr
    }

    enum CodingKeys: String, CodingKey {
        case connected, name, addr, mode
        case nodeID = "node_id"
        case sasCode = "sas_code"
        case relayAddr = "relay_addr"
    }

    public var isRelayed: Bool {
        if let lowered = mode?.lowercased() {
            if lowered.contains("direct") || lowered == "lan" { return false }
            if lowered.contains("relay") { return true }
        }
        return relayAddr?.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty == false
    }

    public var modeDisplayLabel: String {
        isRelayed ? "中继加密隧道" : "直连"
    }
}

/// Normalizes and splits cross-LAN assist codes pasted by users in either direct (`QIAO-D1-...`)
/// or 9-digit relay formats (`482-917-305`, `QIAO-482917305-K7M4P9`, `482-917-305 K7M4P9`, etc.).
public struct NormalizedAssistInput: Equatable, Sendable {
    public enum Kind: Equatable, Sendable {
        case direct
        case relay
    }

    public let kind: Kind
    public let code: String
    public let passcode: String?

    public init(kind: Kind, code: String, passcode: String?) {
        self.kind = kind
        self.code = code
        self.passcode = passcode
    }

    public static func normalizePasscode(_ raw: String?) -> String? {
        guard let raw else { return nil }
        let cleaned = raw.filter { !$0.isWhitespace && $0 != "-" }.uppercased()
        return cleaned.isEmpty ? nil : cleaned
    }

    public static func normalize(code rawCode: String, passcode rawPasscode: String? = nil) -> NormalizedAssistInput? {
        let trimmed = rawCode.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return nil }

        // Direct assist code: QIAO-D1-<base64url> (preserve exact payload case).
        if trimmed.count >= 8, trimmed.prefix(8).lowercased() == "qiao-d1-" {
            let payload = String(trimmed.dropFirst(8)).filter { !$0.isWhitespace }
            return NormalizedAssistInput(kind: .direct, code: "QIAO-D1-\(payload)", passcode: nil)
        }

        let explicitPasscode = normalizePasscode(rawPasscode)

        // Strip optional leading "QIAO-" or "QIAO " prefix (case-insensitive).
        var body = trimmed
        if body.count >= 5 {
            let prefix = body.prefix(5).uppercased()
            if prefix == "QIAO-" || prefix == "QIAO " {
                body = String(body.dropFirst(5)).trimmingCharacters(in: .whitespacesAndNewlines)
            }
        }

        // Scan 9 ASCII digits allowing '-' and whitespace between digit groups.
        var digits: [Character] = []
        var cursor = body.startIndex
        while cursor < body.endIndex, digits.count < 9 {
            let ch = body[cursor]
            if ch.isASCII && ch.isNumber {
                digits.append(ch)
                cursor = body.index(after: cursor)
            } else if ch == "-" || ch.isWhitespace {
                cursor = body.index(after: cursor)
            } else {
                break
            }
        }

        if digits.count == 9 {
            let remainder = body[cursor...]
            let formattedCode = "\(String(digits[0..<3]))-\(String(digits[3..<6]))-\(String(digits[6..<9]))"
            if remainder.isEmpty {
                return NormalizedAssistInput(kind: .relay, code: formattedCode, passcode: explicitPasscode)
            }
            if let first = remainder.first, first.isWhitespace || first == "-" || first == "/" || first == ":" {
                let tail = remainder.drop { $0.isWhitespace || $0 == "-" || $0 == "/" || $0 == ":" }
                let embeddedPasscode = normalizePasscode(String(tail))
                return NormalizedAssistInput(
                    kind: .relay,
                    code: formattedCode,
                    passcode: explicitPasscode ?? embeddedPasscode
                )
            }
        }

        return NormalizedAssistInput(kind: .relay, code: trimmed, passcode: explicitPasscode)
    }

    /// Detects a pasted combined relay assist code + 6-character passcode (e.g. `QIAO-482917305-K7M4P9`
    /// or `482-917-305 K7M4P9`) so the UI can cleanly split it into the two input fields without
    /// interrupting manual typing.
    public static func splitCombinedPaste(_ rawCode: String) -> (code: String, passcode: String)? {
        guard let parsed = normalize(code: rawCode, passcode: nil),
              parsed.kind == .relay,
              let passcode = parsed.passcode,
              passcode.count == 6 else {
            return nil
        }
        return (parsed.code, passcode)
    }
}

public struct CheckReceiptWire: Codable, Hashable, Equatable, Sendable {
    public let candidateCommitOID: String
    public let reviewRevision: Int64
    public let exportedTestTreeOID: String
    public let workerNodeID: String
    public let os: WorkerOS
    public let arch: WorkerArch
    public let containmentLevel: String
    public let exitCode: Int32
    public let logSha256: String

    enum CodingKeys: String, CodingKey {
        case os, arch
        case candidateCommitOID = "candidate_commit_oid"
        case reviewRevision = "review_revision"
        case exportedTestTreeOID = "exported_test_tree_oid"
        case workerNodeID = "worker_node_id"
        case containmentLevel = "containment_level"
        case exitCode = "exit_code"
        case logSha256 = "log_sha256"
    }
}

public struct RemoteWorkerWire: Codable, Hashable, Equatable, Sendable {
    public let workerNodeID: String
    public let workerName: String
    public let workerOS: String
    public let workerArch: String
    public let hubJobID: String
    public let checkReceipt: CheckReceiptWire?

    enum CodingKeys: String, CodingKey {
        case workerNodeID = "worker_node_id"
        case workerName = "worker_name"
        case workerOS = "worker_os"
        case workerArch = "worker_arch"
        case hubJobID = "hub_job_id"
        case checkReceipt = "check_receipt"
    }
}

public struct RecipeWire: Codable, Hashable, Identifiable, Sendable {
    public enum Source: String, Codable, Sendable { case builtin, repo }
    public let id: String
    public let name: String
    public let description: String
    public let tags: [String]
    public let source: Source
    public let pipeline: PipelineWire
    public let recommendedCheck: [String]?

    enum CodingKeys: String, CodingKey {
        case id, name, description, tags, source, pipeline
        case recommendedCheck = "recommended_check"
    }
}

/// Each action points at the task that needs an operator, including in runs without an open window.
public struct MenuBarAttentionItem: Codable, Hashable, Identifiable, Sendable {
    public enum Kind: String, Codable, Sendable { case question, model, review, retry }
    public let kind: Kind
    public let taskID: Int64
    public var id: Self { self }

    public static func items(snapshot: SnapshotWire, policy: ModelPolicyWire?, events: [RunEventWire] = [],
                             previous: [Self] = []) -> [Self] {
        guard snapshot.approval == nil, snapshot.status != "cancelled" else { return [] }
        // A failed policy read carries no new choice information. The snapshot still
        // rules out earlier choices for tasks that have left the queue or disappeared.
        let awaiting = Set(policy?.awaiting.map(\.taskID) ?? previous.filter { $0.kind == .model }.map(\.taskID))
        var items = snapshot.tasks.compactMap { task -> Self? in
            if task.status == "failed" { return Self(kind: .retry, taskID: task.id) }
            if task.status == "queued", awaiting.contains(task.id) { return Self(kind: .model, taskID: task.id) }
            return nil
        }
        if let task = snapshot.approvalTask(events: events) {
            items.append(Self(kind: .review, taskID: task.id))
        }
        return snapshot.activePendingQuestions.map { Self(kind: .question, taskID: $0.taskID) } + items
    }
}
