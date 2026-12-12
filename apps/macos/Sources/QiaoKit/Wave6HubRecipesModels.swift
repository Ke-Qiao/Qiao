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

    enum CodingKeys: String, CodingKey {
        case initialized, running, pid, addr, pin, transport
        case nodesTotal = "nodes_total"
        case nodesOnline = "nodes_online"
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
