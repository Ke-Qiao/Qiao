import Foundation

public struct CleanupReport: Decodable, Equatable, Sendable {
    public let dryRun: Bool
    public let plannedWorktrees, plannedRefs, plannedLogs: [String]
    public let removedWorktrees, prunedRefs, removedLogs: [String]
    public let plannedBytes, reclaimedBytes: Int64
    public let skippedActiveRuns: [String]
    public let skippedRuns, errors: [String: String]

    enum CodingKeys: String, CodingKey {
        case dryRun = "dry_run", plannedWorktrees = "planned_worktrees", plannedRefs = "planned_refs"
        case plannedLogs = "planned_logs", plannedBytes = "planned_bytes", removedWorktrees = "removed_worktrees"
        case prunedRefs = "pruned_refs", removedLogs = "removed_logs", reclaimedBytes = "reclaimed_bytes"
        case skippedActiveRuns = "skipped_active_runs", skippedRuns = "skipped_runs", errors
    }

    var canClean: Bool {
        dryRun && errors.isEmpty && skippedActiveRuns.isEmpty && skippedRuns.isEmpty
            && !(plannedWorktrees.isEmpty && plannedRefs.isEmpty && plannedLogs.isEmpty)
    }
}

public enum CleanupRunGroup: String, CaseIterable, Sendable { case completed = "已完成", cancelled = "已取消", archived = "已归档" }

public struct CleanupCandidate: Identifiable, Sendable {
    public let database: URL
    public let title: String
    public let group: CleanupRunGroup
    public let report: CleanupReport
    let cursor: Int64
    let keepLatestAttempt: Bool
    let fileNumber: UInt64
    public var id: URL { database }
}

public struct StorageCleanupPreview: Sendable {
    public let totalBytes: Int64
    public internal(set) var candidates: [CleanupCandidate] = []
    public internal(set) var skipped: [String: String] = [:]
    public internal(set) var errors: [String: String] = [:]
    public var plannedBytes: Int64 { candidates.reduce(0) { $0 + $1.report.plannedBytes } }
}

public struct StorageCleanupResult: Sendable {
    public internal(set) var reclaimedBytes: Int64 = 0
    public internal(set) var worktrees = 0
    public internal(set) var skipped: [String: String] = [:]
    public internal(set) var errors: [String: String] = [:]
}

struct RunsDiskInventory: Sendable {
    var bytes: Int64 = 0
    var databases: [URL] = []

    static func fileNumber(_ url: URL) throws -> UInt64 {
        let attrs = try FileManager.default.attributesOfItem(atPath: url.path)
        guard ProjectRunsScanner.canonicalPath(url.path) == url.path,
              attrs[.type] as? FileAttributeType == .typeRegular,
              let number = attrs[.systemFileNumber] as? NSNumber else {
            throw QiaoAPIError(code: "database_path", message: "运行数据库路径已改变。")
        }
        return number.uint64Value
    }

    static func scan(_ root: URL) throws -> Self {
        let fm = FileManager.default
        guard try root.resourceValues(forKeys: [.isSymbolicLinkKey]).isSymbolicLink == false else {
            throw QiaoAPIError(code: "library_path", message: "运行库必须是本地目录。")
        }
        let root = URL(fileURLWithPath: ProjectRunsScanner.canonicalPath(root.path), isDirectory: true)
        let keys: Set<URLResourceKey> = [.isRegularFileKey, .isSymbolicLinkKey, .fileSizeKey, .linkCountKey, .fileResourceIdentifierKey]
        var readError: Error?
        guard let entries = fm.enumerator(at: root, includingPropertiesForKeys: Array(keys), errorHandler: { _, error in
            readError = error
            return false
        }) else { throw CocoaError(.fileReadUnknown) }
        var result = Self()
        var sharedFiles = Set<AnyHashable>()
        for case let file as URL in entries {
            try Task.checkCancellation()
            let info = try file.resourceValues(forKeys: keys)
            guard info.isSymbolicLink != true, info.isRegularFile == true else { continue }
            if (info.linkCount ?? 1) > 1, let id = info.fileResourceIdentifier as? AnyHashable,
               !sharedFiles.insert(id).inserted { continue }
            result.bytes += Int64(info.fileSize ?? 0)
            let loose = entries.level == 1 && ["db", "sqlite", "sqlite3"].contains(file.pathExtension)
            let named = entries.level == 2 && ["run.sqlite", "inbox.sqlite"].contains(file.lastPathComponent)
            if (named || loose) && info.linkCount == 1 {
                result.databases.append(URL(fileURLWithPath: ProjectRunsScanner.canonicalPath(file.path)))
            }
        }
        if let readError { throw readError }
        result.databases.sort { $0.path < $1.path }
        return result
    }
}
