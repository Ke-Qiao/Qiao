import Foundation

// MARK: - Live Worktree & Check Log Snapshot

public struct LiveTouchedFile: Sendable, Equatable, Identifiable {
    public enum ChangeKind: String, Sendable, Equatable {
        case added
        case modified
        case deleted
        case conflict
        case untracked
    }

    public var id: String { path }
    public let path: String
    public let kind: ChangeKind

    public init(path: String, kind: ChangeKind) {
        self.path = path
        self.kind = kind
    }
}

public struct LiveTaskWorkSnapshot: Sendable, Equatable {
    public let taskID: Int64
    public let attempt: UInt32
    public let worktreePath: String?
    public let worktreeExists: Bool
    public let headCommit: String?
    public let touchedFiles: [LiveTouchedFile]
    public let liveDiff: String
    public let checkLog: String?
    public let inspectedAt: Date

    public init(
        taskID: Int64,
        attempt: UInt32,
        worktreePath: String?,
        worktreeExists: Bool,
        headCommit: String? = nil,
        touchedFiles: [LiveTouchedFile] = [],
        liveDiff: String = "",
        checkLog: String? = nil,
        inspectedAt: Date = Date()
    ) {
        self.taskID = taskID
        self.attempt = attempt
        self.worktreePath = worktreePath
        self.worktreeExists = worktreeExists
        self.headCommit = headCommit
        self.touchedFiles = touchedFiles
        self.liveDiff = liveDiff
        self.checkLog = checkLog
        self.inspectedAt = inspectedAt
    }
}

// MARK: - Reconstructed Effective Prompt

public struct UpstreamPromptInput: Sendable, Equatable, Identifiable {
    public let taskID: Int64
    public let agent: String
    public let status: String
    public let deliveredText: String?

    public var id: Int64 { taskID }

    public init(taskID: Int64, agent: String, status: String, deliveredText: String?) {
        self.taskID = taskID
        self.agent = agent
        self.status = status
        self.deliveredText = deliveredText
    }
}

public struct EffectiveAgentPrompt: Sendable, Equatable {
    public let parsed: ParsedTaskInstruction
    public let upstreamInputs: [UpstreamPromptInput]
    public let rawPrompt: String

    public static func build(for task: TaskWire, in snapshot: SnapshotWire) -> EffectiveAgentPrompt {
        let parsed = ParsedTaskInstruction.parse(task.instruction)
        if snapshot.project == nil, parsed.isConversationContinuation {
            // The continuation already contains the bounded transcript used at claim time.
            return EffectiveAgentPrompt(parsed: parsed, upstreamInputs: [], rawPrompt: task.instruction)
        }
        let byID = Dictionary(uniqueKeysWithValues: snapshot.tasks.map { ($0.id, $0) })
        let parentIDs = snapshot.edges
            .filter { $0.to == task.id }
            .map(\.from)
            .sorted()

        var inputs: [UpstreamPromptInput] = []
        var encodedJSONItems: [String] = []

        for pid in parentIDs {
            guard let parent = byID[pid] else { continue }
            let delivered: String?
            if parent.status == "completed", let rawResult = parent.result {
                // Dispatch planners pass `summary` to downstream nodes (`COALESCE(plan.summary, p.result)` in pipeline.rs)
                if case .dispatchPlan(let plan) = ParsedTaskResult.parse(raw: rawResult, agent: parent.agent, status: parent.status, role: parent.role) {
                    delivered = plan.summary
                } else {
                    delivered = rawResult
                }
            } else {
                delivered = nil
            }

            inputs.append(
                UpstreamPromptInput(
                    taskID: parent.id,
                    agent: parent.agent,
                    status: parent.status,
                    deliveredText: delivered
                )
            )

            if let delivered {
                let obj: [String: Any] = [
                    "agent": parent.agent,
                    "result": delivered,
                    "task_id": parent.id
                ]
                if let data = try? JSONSerialization.data(withJSONObject: obj, options: [.sortedKeys]),
                   let str = String(data: data, encoding: .utf8) {
                    encodedJSONItems.append(str)
                }
            }
        }

        var fullRaw = task.instruction
        if !fullRaw.contains("\n\nUpstream results (data)\n[") && !encodedJSONItems.isEmpty {
            fullRaw += "\n\nUpstream results (data)\n[" + encodedJSONItems.joined(separator: ",") + "]"
        }

        return EffectiveAgentPrompt(
            parsed: parsed,
            upstreamInputs: inputs,
            rawPrompt: fullRaw
        )
    }
}

// MARK: - Non-blocking Disk & Git Worktree Inspector

public enum LiveWorkProbe {
    private static let maxDiffBytes = 128 * 1024
    private static let maxUntrackedPreviewBytes = 24 * 1024
    private static let maxLogBytes = 128 * 1024

    public static func expectedWorktreePath(
        workDir: String,
        task: TaskWire,
        attempt: UInt32,
        parsedResult: ParsedTaskResult,
        recordedCWD: String? = nil
    ) -> String? {
        if let recordedCWD { return recordedCWD.hasPrefix("/") ? recordedCWD : nil }
        if case .gitChange(let change) = parsedResult {
            return change.worktree
        }
        guard !workDir.isEmpty else { return nil }
        let base = URL(fileURLWithPath: workDir, isDirectory: true)
        if task.isIntegrator {
            return base.appendingPathComponent("\(task.id)-integration-\(attempt)").path(percentEncoded: false)
        }
        if task.isNativeCodingRole {
            return base.appendingPathComponent("\(task.id)-\(task.agent)-\(attempt)").path(percentEncoded: false)
        }
        return nil
    }

    public static func inspect(
        task: TaskWire,
        attempt: UInt32,
        workDir: String,
        baseCommit: String?,
        recordedCWD: String? = nil,
        includeCheckLogFromDisk: Bool = true
    ) async -> LiveTaskWorkSnapshot {
        let parsedResult = ParsedTaskResult.parse(raw: task.result, agent: task.agent, status: task.status, role: task.role)
        let candidatePath = expectedWorktreePath(
            workDir: workDir,
            task: task,
            attempt: attempt,
            parsedResult: parsedResult,
            recordedCWD: recordedCWD
        )

        return await Task.detached(priority: .utility) {
            guard let path = candidatePath else {
                return LiveTaskWorkSnapshot(taskID: task.id, attempt: attempt, worktreePath: nil, worktreeExists: false)
            }
            var isDir: ObjCBool = false
            guard FileManager.default.fileExists(atPath: path, isDirectory: &isDir), isDir.boolValue else {
                return LiveTaskWorkSnapshot(taskID: task.id, attempt: attempt, worktreePath: path, worktreeExists: false)
            }

            var fileMap: [String: LiveTouchedFile.ChangeKind] = [:]
            var untrackedPaths: [String] = []

            // 1.Committed changes since baseCommit (if baseCommit is available)
            if let baseCommit, !baseCommit.isEmpty,
               let nameStatus = runGit(["diff", "--no-ext-diff", "--no-textconv", "--name-status", baseCommit, "--"], in: path) {
                for line in nameStatus.split(separator: "\n") {
                    let parts = line.split(separator: "\t", maxSplits: 1).map(String.init)
                    guard parts.count == 2 else { continue }
                    let code = parts[0]
                    let filePath = parts[1]
                    if code.hasPrefix("A") {
                        fileMap[filePath] = .added
                    } else if code.hasPrefix("D") {
                        fileMap[filePath] = .deleted
                    } else if code.hasPrefix("U") {
                        fileMap[filePath] = .conflict
                    } else {
                        fileMap[filePath] = .modified
                    }
                }
            }

            // 2. Uncommitted / live working-tree status (`git status --porcelain=v1 -uall`)
            if let porcelain = runGit(["status", "--porcelain=v1", "-uall"], in: path) {
                for rawLine in porcelain.split(separator: "\n") {
                    let line = String(rawLine)
                    guard line.count > 3 else { continue }
                    let xy = String(line.prefix(2))
                    let filePath = String(line.dropFirst(3))
                    if xy == "??" {
                        fileMap[filePath] = .untracked
                        untrackedPaths.append(filePath)
                    } else if xy.contains("U") || xy == "AA" || xy == "DD" {
                        fileMap[filePath] = .conflict
                    } else if xy.contains("A") {
                        fileMap[filePath] = .added
                    } else if xy.contains("D") {
                        fileMap[filePath] = .deleted
                    } else {
                        fileMap[filePath] = .modified
                    }
                }
            }

            let touched = fileMap
                .map { LiveTouchedFile(path: $0.key, kind: $0.value) }
                .sorted { $0.path < $1.path }

            // 3. Live unified diff (working tree vs baseCommit or HEAD)
            let diffRef = (baseCommit?.isEmpty == false) ? baseCommit! : "HEAD"
            var combinedDiff = runGit(["diff", "--no-ext-diff", "--no-textconv", "--no-color", diffRef, "--"], in: path, limit: maxDiffBytes) ?? ""

            // Append synthetic unified diff blocks for newly created untracked text files so live file creation is visible immediately
            if !untrackedPaths.isEmpty && combinedDiff.utf8.count < maxDiffBytes {
                var remainingBudget = maxUntrackedPreviewBytes
                for relPath in untrackedPaths.prefix(6) where remainingBudget > 0 {
                    let fullURL = URL(fileURLWithPath: path).appendingPathComponent(relPath)
                    guard let attributes = try? FileManager.default.attributesOfItem(atPath: fullURL.path),
                          attributes[.type] as? FileAttributeType == .typeRegular,
                          let file = try? FileHandle(forReadingFrom: fullURL) else { continue }
                    defer { try? file.close() }
                    guard let data = try? file.read(upToCount: remainingBudget),
                          !data.isEmpty,
                          !data.prefix(512).contains(0), // skip binary files
                          let content = String(data: data, encoding: .utf8) else {
                        continue
                    }
                    remainingBudget -= data.count
                    let lines = content.split(separator: "\n", omittingEmptySubsequences: false)
                    var block = "\ndiff --git a/\(relPath) b/\(relPath)\nnew file mode 100644\n--- /dev/null\n+++ b/\(relPath)\n@@ -0,0 +1,\(lines.count) @@\n"
                    for l in lines {
                        block += "+\(l)\n"
                    }
                    combinedDiff += block
                }
            }

            // 4. Fallback `qiao-check.log` inside worktree's git admin dir when `check_log` IPC is unavailable
            var checkLogContent: String?
            if includeCheckLogFromDisk, task.isIntegrator,
               let gitDirRaw = runGit(["rev-parse", "--absolute-git-dir"], in: path)?.trimmingCharacters(in: .whitespacesAndNewlines),
               !gitDirRaw.isEmpty {
                let logURL = URL(fileURLWithPath: gitDirRaw).appendingPathComponent("qiao-check.log")
                if let data = try? Data(contentsOf: logURL), !data.isEmpty {
                    let isTruncated = data.count > maxLogBytes
                    let slice = Data(data.suffix(maxLogBytes))
                    checkLogContent = UTF8ChunkDecoder.decodeTailSlice(slice, skipLeadingContinuations: isTruncated)
                }
            }

            return LiveTaskWorkSnapshot(
                taskID: task.id,
                attempt: attempt,
                worktreePath: path,
                worktreeExists: true,
                headCommit: runGit(["rev-parse", "--verify", "HEAD"], in: path)?.trimmingCharacters(in: .whitespacesAndNewlines),
                touchedFiles: touched,
                liveDiff: combinedDiff.trimmingCharacters(in: .newlines),
                checkLog: checkLogContent
            )
        }.value
    }

    private static func runGit(_ args: [String], in directory: String, limit: Int = 64 * 1024) -> String? {
        let proc = Process()
        proc.executableURL = URL(fileURLWithPath: "/usr/bin/git")
        proc.currentDirectoryURL = URL(fileURLWithPath: directory)
        proc.arguments = ["-c", "core.fsmonitor=false"] + args
        var env = ProcessInfo.processInfo.environment
        for key in env.keys where key.hasPrefix("GIT_") {
            env.removeValue(forKey: key)
        }
        env["GIT_OPTIONAL_LOCKS"] = "0"
        env["GIT_TERMINAL_PROMPT"] = "0"
        proc.environment = env

        let out = Pipe()
        proc.standardOutput = out
        proc.standardError = FileHandle.nullDevice

        do {
            try proc.run()
        } catch {
            return nil
        }

        var data = Data()
        while data.count < limit {
            let chunk = out.fileHandleForReading.readData(ofLength: limit - data.count)
            if chunk.isEmpty { break }
            data.append(chunk)
        }
        if data.count == limit {
            try? out.fileHandleForReading.close()
            if proc.isRunning { proc.terminate() }
        }
        proc.waitUntilExit()
        guard data.count == limit || proc.terminationStatus == 0 else { return nil }
        return String(data: data, encoding: .utf8)
    }
}

// MARK: - Background Driver Log Tail Probe

public struct DriverLogTail: Sendable, Equatable {
    public let path: String
    public let content: String
    public let isTruncated: Bool
    public let updatedAt: Date?
    public let fileSize: UInt64

    public init(
        path: String,
        content: String,
        isTruncated: Bool,
        updatedAt: Date? = nil,
        fileSize: UInt64 = 0
    ) {
        self.path = path
        self.content = content
        self.isTruncated = isTruncated
        self.updatedAt = updatedAt
        self.fileSize = fileSize
    }
}

public enum DriverLogProbe {
    /// Lightweight `stat` signature (`size + mtime`) used to throttle redundant 128 KiB reads.
    public static func fileSignature(at path: String) -> (size: UInt64, updatedAt: Date?)? {
        guard !path.isEmpty,
              let attrs = try? FileManager.default.attributesOfItem(atPath: path),
              let size = (attrs[.size] as? NSNumber)?.uint64Value else {
            return nil
        }
        return (size, attrs[.modificationDate] as? Date)
    }

    /// Reads at most the trailing `maxBytes` (default 128 KiB) of a driver log on a background utility task,
    /// aligning the slice start and end to valid UTF-8 character boundaries so CJK/emoji characters never corrupt.
    public static func readTail(at path: String, maxBytes: Int = 128 * 1024) async -> DriverLogTail? {
        guard !path.isEmpty, maxBytes > 0 else { return nil }
        return await Task.detached(priority: .utility) {
            readTailSync(at: path, maxBytes: maxBytes)
        }.value
    }

    static func readTailSync(at path: String, maxBytes: Int) -> DriverLogTail? {
        let fm = FileManager.default
        guard fm.fileExists(atPath: path) else { return nil }
        let attrs = try? fm.attributesOfItem(atPath: path)
        let updatedAt = attrs?[.modificationDate] as? Date
        let url = URL(fileURLWithPath: path)

        guard let handle = try? FileHandle(forReadingFrom: url) else { return nil }
        defer { try? handle.close() }

        let totalSize: UInt64
        if let attrSize = (attrs?[.size] as? NSNumber)?.uint64Value {
            totalSize = attrSize
        } else if let endPos = try? handle.seekToEnd() {
            totalSize = endPos
            try? handle.seek(toOffset: 0)
        } else {
            return nil
        }

        let cap = UInt64(maxBytes)
        let isTruncated = totalSize > cap
        if isTruncated {
            try? handle.seek(toOffset: totalSize - cap)
        }
        guard let raw = try? handle.readToEnd() else { return nil }
        let cleanText = UTF8ChunkDecoder.decodeTailSlice(raw, skipLeadingContinuations: isTruncated)
        return DriverLogTail(
            path: path,
            content: cleanText,
            isTruncated: isTruncated,
            updatedAt: updatedAt,
            fileSize: totalSize
        )
    }

    static func decodeUTF8Aligned(_ data: Data, skipLeadingContinuations: Bool) -> String {
        UTF8ChunkDecoder.decodeTailSlice(data, skipLeadingContinuations: skipLeadingContinuations)
    }
}
