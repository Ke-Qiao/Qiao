import Foundation
import SQLite3

// MARK: - Discovered External Agent Session & Project Models

public struct ExternalAgentSession: Sendable, Equatable, Hashable, Identifiable {
    public let id: String
    public let agent: String // "codex", "claude", "agy"
    public let title: String
    public let projectPath: String
    public let branch: String?
    public let model: String?
    public let isRunning: Bool
    public let updatedAt: Date
    let transcriptURL: URL?
    /// First user message of the session, when the transcript exposes one.
    public let summaryPreview: String?

    public init(
        id: String,
        agent: String,
        title: String,
        projectPath: String,
        branch: String? = nil,
        model: String? = nil,
        isRunning: Bool = false,
        updatedAt: Date,
        transcriptURL: URL? = nil,
        summaryPreview: String? = nil
    ) {
        self.id = id
        self.agent = agent
        self.title = title
        self.projectPath = projectPath
        self.branch = branch
        self.model = model
        self.isRunning = isRunning
        self.updatedAt = updatedAt
        self.transcriptURL = transcriptURL
        self.summaryPreview = summaryPreview
    }

    public var projectName: String {
        URL(fileURLWithPath: projectPath).lastPathComponent
    }

    public var listID: String { "\(agent):\(id)" }
}

public struct ExternalAgentProject: Sendable, Equatable, Hashable, Identifiable {
    public var id: String { projectPath }
    public let projectPath: String
    public let projectName: String
    public let agents: [String]
    public let latestBranch: String?
    public let lastActiveAt: Date
    public let sessions: [ExternalAgentSession]
    public let localQiaoDatabasePath: String?

    public init(
        projectPath: String,
        projectName: String,
        agents: [String],
        latestBranch: String?,
        lastActiveAt: Date,
        sessions: [ExternalAgentSession],
        localQiaoDatabasePath: String? = nil
    ) {
        self.projectPath = projectPath
        self.projectName = projectName
        self.agents = agents
        self.latestBranch = latestBranch
        self.lastActiveAt = lastActiveAt
        self.sessions = sessions
        self.localQiaoDatabasePath = localQiaoDatabasePath
    }
}

// MARK: - Read-Only Local Agent Session & Workspace Scanner

public enum ExternalAgentDiscovery {
    struct ScanStamp {
        let roots: SearchRoots
        let modificationDates: [Date?]
        let time: ContinuousClock.Instant

        func isFresh(comparedTo next: ScanStamp) -> Bool {
            roots == next.roots && modificationDates == next.modificationDates && time.duration(to: next.time) < .seconds(60)
        }
    }

    public struct SearchRoots: Equatable, Sendable {
        public let codexDirectory: URL
        public let claudeDirectory: URL
        public let antigravityDirectory: URL
        public let requireDirectoryExists: Bool

        // Nested transcripts and SQLite pages can change without touching their parent directory.
        // A timed rescan catches those edits even when these cheap signals stay the same.
        func modificationDates() -> [Date?] {
            let sources = [codexDirectory, codexDirectory.appendingPathComponent("session_index.jsonl"),
                           claudeDirectory.appendingPathComponent("projects"),
                           antigravityDirectory.appendingPathComponent("conversation_summaries.db"),
                           antigravityDirectory.appendingPathComponent("conversation_summaries.db-wal")]
            return sources.map { try? $0.resourceValues(forKeys: [.contentModificationDateKey]).contentModificationDate }
        }

        public init(
            codexDirectory: URL? = nil,
            claudeDirectory: URL? = nil,
            antigravityDirectory: URL? = nil,
            requireDirectoryExists: Bool = true
        ) {
            let home = FileManager.default.homeDirectoryForCurrentUser
            self.codexDirectory = codexDirectory ?? home.appendingPathComponent(".codex", isDirectory: true)
            self.claudeDirectory = claudeDirectory ?? home.appendingPathComponent(".claude", isDirectory: true)
            self.antigravityDirectory = antigravityDirectory ?? home
                .appendingPathComponent(".gemini/antigravity", isDirectory: true)
            self.requireDirectoryExists = requireDirectoryExists
        }
    }

    /// Asynchronously scans local Codex, Claude Code, and Antigravity (AGY) stores in strict read-only mode,
    /// returning projects grouped by canonical workspace path and ordered by most recent activity.
    public static func scan(roots: SearchRoots = SearchRoots()) async -> [ExternalAgentProject] {
        await Task.detached(priority: .utility) {
            scanSync(roots: roots)
        }.value
    }

    public static func scanSync(roots: SearchRoots = SearchRoots()) -> [ExternalAgentProject] {
        var collected: [ExternalAgentSession] = []
        collected.append(contentsOf: scanCodex(at: roots.codexDirectory, requireExists: roots.requireDirectoryExists))
        collected.append(contentsOf: scanAntigravity(at: roots.antigravityDirectory, requireExists: roots.requireDirectoryExists))
        collected.append(contentsOf: scanClaude(at: roots.claudeDirectory, requireExists: roots.requireDirectoryExists))

        var byProject: [String: [ExternalAgentSession]] = [:]
        for session in collected {
            let key = normalizeProjectPath(session.projectPath)
            guard !key.isEmpty else { continue }
            var normalized = session
            if normalized.projectPath != key {
                normalized = ExternalAgentSession(
                    id: session.id,
                    agent: session.agent,
                    title: session.title,
                    projectPath: key,
                    branch: session.branch,
                    model: session.model,
                    isRunning: session.isRunning,
                    updatedAt: session.updatedAt,
                    transcriptURL: session.transcriptURL,
                    summaryPreview: session.summaryPreview
                )
            }
            byProject[key, default: []].append(normalized)
        }

        var projects: [ExternalAgentProject] = []
        let fm = FileManager.default
        for (path, rawSessions) in byProject {
            // Deduplicate by id and sort newest first
            var seenIDs = Set<String>()
            let sortedSessions = rawSessions
                .sorted { $0.updatedAt > $1.updatedAt }
                .filter { seenIDs.insert($0.listID).inserted }

            guard let newest = sortedSessions.first else { continue }

            var orderedAgents: [String] = []
            for s in sortedSessions where !orderedAgents.contains(s.agent) {
                orderedAgents.append(s.agent)
            }

            let branch = sortedSessions.lazy.compactMap { s -> String? in
                guard let b = s.branch?.trimmingCharacters(in: .whitespacesAndNewlines), !b.isEmpty else { return nil }
                return b.hasPrefix("refs/heads/") ? String(b.dropFirst("refs/heads/".count)) : b
            }.first

            let localDBCandidates = [
                URL(fileURLWithPath: path).appendingPathComponent(".git/qiao/run.sqlite").path(percentEncoded: false),
                URL(fileURLWithPath: path).appendingPathComponent(".qiao/run.sqlite").path(percentEncoded: false)
            ]
            let foundLocalDB = localDBCandidates.first { fm.fileExists(atPath: $0) }

            projects.append(
                ExternalAgentProject(
                    projectPath: path,
                    projectName: URL(fileURLWithPath: path).lastPathComponent,
                    agents: orderedAgents,
                    latestBranch: branch,
                    lastActiveAt: newest.updatedAt,
                    sessions: Array(sortedSessions.prefix(12)),
                    localQiaoDatabasePath: foundLocalDB
                )
            )
        }

        return projects.sorted { $0.lastActiveAt > $1.lastActiveAt }
    }

    // MARK: - 1. Codex (`~/.codex/state_*.sqlite` + `session_index.jsonl`)

    private static func scanCodex(at codexDir: URL, requireExists: Bool) -> [ExternalAgentSession] {
        let fm = FileManager.default
        guard let entries = try? fm.contentsOfDirectory(
            at: codexDir,
            includingPropertiesForKeys: [.contentModificationDateKey],
            options: [.skipsHiddenFiles]
        ) else {
            return []
        }

        let indexTitles = readCodexSessionIndexTitles(at: codexDir.appendingPathComponent("session_index.jsonl"))

        let stateDBs = entries
            .filter { $0.lastPathComponent.hasPrefix("state_") && $0.pathExtension == "sqlite" }
            .sorted { a, b in
                let da = (try? a.resourceValues(forKeys: [.contentModificationDateKey]).contentModificationDate) ?? .distantPast
                let db = (try? b.resourceValues(forKeys: [.contentModificationDateKey]).contentModificationDate) ?? .distantPast
                return da > db
            }

        guard let newestStateDB = stateDBs.first else { return [] }
        guard let db = openReadOnlySQLite(at: newestStateDB) else { return [] }
        defer { sqlite3_close(db) }

        // These metadata fields were added in different Codex releases.
        func column(_ name: String) -> String {
            sqlite3_table_column_metadata(db, nil, "threads", name, nil, nil, nil, nil, nil) == SQLITE_OK
                ? name : "NULL"
        }
        let parent = column("attached_thread_parent_id")
        let sql = """
        SELECT id, cwd, title, \(column("name")), substr(\(column("first_user_message")), 1, 4096), updated_at,
               \(column("git_branch")), \(column("model")), \(column("rollout_path"))
        FROM threads
        WHERE archived = 0
          AND source NOT LIKE '%"subagent"%'
          AND (\(parent) IS NULL OR \(parent) = '')
        ORDER BY updated_at DESC
        LIMIT 80;
        """

        var stmt: OpaquePointer?
        guard sqlite3_prepare_v2(db, sql, -1, &stmt, nil) == SQLITE_OK, let stmt else { return [] }
        defer { sqlite3_finalize(stmt) }

        var sessions: [ExternalAgentSession] = []
        while sqlite3_step(stmt) == SQLITE_ROW {
            let id = columnText(stmt, 0)
            let cwd = columnText(stmt, 1)
            guard isEligibleProjectDirectory(cwd, requireExists: requireExists) else { continue }

            let rawTitle = columnText(stmt, 2)
            let explicitName = columnText(stmt, 3)
            let firstUserMsg = columnText(stmt, 4)
            let updatedSecs = sqlite3_column_int64(stmt, 5)
            let gitBranch = columnOptionalText(stmt, 6)
            let model = columnOptionalText(stmt, 7)

            let resolvedTitle = cleanSessionTitle(
                preferred: [indexTitles[id], explicitName],
                fallbacks: [rawTitle, firstUserMsg]
            )
            guard !resolvedTitle.isEmpty, resolvedTitle != "Guardian review" else { continue }

            let date = Date(timeIntervalSince1970: TimeInterval(updatedSecs))
            sessions.append(
                ExternalAgentSession(
                    id: id,
                    agent: "codex",
                    title: resolvedTitle,
                    projectPath: cwd,
                    branch: gitBranch,
                    model: model,
                    isRunning: false,
                    updatedAt: date,
                    transcriptURL: columnOptionalText(stmt, 8).flatMap { SessionDistiller.transcript(at: $0, under: codexDir) },
                    summaryPreview: firstUserMsg
                )
            )
        }
        return sessions
    }

    private static func readCodexSessionIndexTitles(at url: URL) -> [String: String] {
        guard let handle = try? FileHandle(forReadingFrom: url) else { return [:] }
        defer { try? handle.close() }
        // Read up to trailing 512 KiB so large index files stay instantaneous
        let maxBytes = 512 * 1024
        if let end = try? handle.seekToEnd(), end > UInt64(maxBytes) {
            try? handle.seek(toOffset: end - UInt64(maxBytes))
        } else {
            try? handle.seek(toOffset: 0)
        }
        guard let data = try? handle.readToEnd(), !data.isEmpty else { return [:] }
        let text = UTF8ChunkDecoder.decodeTailSlice(data, skipLeadingContinuations: true)

        struct IndexRow: Decodable {
            let id: String
            let thread_name: String?
        }

        var map: [String: String] = [:]
        let decoder = JSONDecoder()
        for line in text.split(separator: "\n") {
            if let row = try? decoder.decode(IndexRow.self, from: Data(line.utf8)),
               let name = row.thread_name?.trimmingCharacters(in: .whitespacesAndNewlines),
               !name.isEmpty {
                map[row.id] = name
            }
        }
        return map
    }

    // MARK: - 2. Antigravity / AGY (`~/.gemini/antigravity/conversation_summaries.db`)

    private static func scanAntigravity(at agyDir: URL, requireExists: Bool) -> [ExternalAgentSession] {
        let dbURL = agyDir.appendingPathComponent("conversation_summaries.db")
        guard let db = openReadOnlySQLite(at: dbURL) else { return [] }
        defer { sqlite3_close(db) }

        let sql = """
        SELECT conversation_id, title, substr(preview, 1, 4096), last_modified_time, workspace_uris, status
        FROM conversation_summaries
        WHERE nesting_depth = 0 AND killed = 0
        ORDER BY last_modified_time DESC
        LIMIT 60;
        """

        var stmt: OpaquePointer?
        guard sqlite3_prepare_v2(db, sql, -1, &stmt, nil) == SQLITE_OK, let stmt else { return [] }
        defer { sqlite3_finalize(stmt) }

        var sessions: [ExternalAgentSession] = []
        while sqlite3_step(stmt) == SQLITE_ROW {
            let id = columnText(stmt, 0)
            let title = columnText(stmt, 1)
            let preview = columnText(stmt, 2)
            let modifiedRaw = columnText(stmt, 3)
            let urisRaw = columnText(stmt, 4)
            let status = columnText(stmt, 5)

            guard let projectPath = extractFirstWorkspacePath(fromJSON: urisRaw),
                  isEligibleProjectDirectory(projectPath, requireExists: requireExists) else {
                continue
            }

            let resolvedTitle = cleanSessionTitle(preferred: [title], fallbacks: [preview])
            guard !resolvedTitle.isEmpty else { continue }

            let updated = parseFlexibleTimestamp(modifiedRaw) ?? Date.distantPast
            let running = status.contains("RUNNING")

            sessions.append(
                ExternalAgentSession(
                    id: id,
                    agent: "agy",
                    title: resolvedTitle,
                    projectPath: projectPath,
                    branch: nil,
                    model: nil,
                    isRunning: running,
                    updatedAt: updated,
                    summaryPreview: preview
                )
            )
        }
        return sessions
    }

    // MARK: - 3. Claude Code (`~/.claude/projects/<slug>/*.jsonl`)

    private static func scanClaude(at claudeDir: URL, requireExists: Bool) -> [ExternalAgentSession] {
        let projectsDir = claudeDir.appendingPathComponent("projects", isDirectory: true)
        let fm = FileManager.default
        guard let projectFolders = try? fm.contentsOfDirectory(
            at: projectsDir,
            includingPropertiesForKeys: [.isDirectoryKey],
            options: [.skipsHiddenFiles]
        ) else {
            return []
        }

        var jsonlFiles: [(url: URL, mtime: Date)] = []
        for folder in projectFolders {
            guard let items = try? fm.contentsOfDirectory(
                at: folder,
                includingPropertiesForKeys: [.contentModificationDateKey],
                options: [.skipsHiddenFiles]
            ) else { continue }
            for file in items where file.pathExtension == "jsonl" {
                let mtime = (try? file.resourceValues(forKeys: [.contentModificationDateKey]).contentModificationDate) ?? .distantPast
                jsonlFiles.append((file, mtime))
            }
        }

        jsonlFiles.sort { $0.mtime > $1.mtime }

        var sessions: [ExternalAgentSession] = []
        for candidate in jsonlFiles.prefix(40) {
            guard let parsed = parseClaudeSessionHead(at: candidate.url, fallbackDate: candidate.mtime),
                  isEligibleProjectDirectory(parsed.projectPath, requireExists: requireExists) else {
                continue
            }
            sessions.append(parsed)
        }
        return sessions
    }

    private static func parseClaudeSessionHead(at url: URL, fallbackDate: Date) -> ExternalAgentSession? {
        guard let handle = try? FileHandle(forReadingFrom: url) else { return nil }
        defer { try? handle.close() }
        // Read only first 64 KiB so multi-megabyte session transcripts stay instantaneous
        guard let headData = try? handle.read(upToCount: 65_536), !headData.isEmpty else { return nil }
        let headText = UTF8ChunkDecoder.decodeTailSlice(headData, skipLeadingContinuations: false)

        var sessionID = url.deletingPathExtension().lastPathComponent
        var cwd: String?
        var branch: String?
        var firstPrompt: String?
        var latestTimestamp: Date?

        for line in headText.split(separator: "\n").prefix(24) {
            guard let obj = (try? JSONSerialization.jsonObject(with: Data(line.utf8))) as? [String: Any] else {
                continue
            }
            if let sid = obj["sessionId"] as? String, !sid.isEmpty {
                sessionID = sid
            }
            if cwd == nil, let foundCwd = obj["cwd"] as? String, !foundCwd.isEmpty {
                cwd = foundCwd
            }
            if branch == nil, let foundBranch = obj["gitBranch"] as? String, !foundBranch.isEmpty {
                branch = foundBranch
            }
            if let ts = obj["timestamp"] as? String, let date = parseFlexibleTimestamp(ts) {
                latestTimestamp = date
            }
            if firstPrompt == nil, (obj["type"] as? String) == "user" {
                if let msg = obj["message"] as? [String: Any] {
                    if let str = msg["content"] as? String {
                        firstPrompt = str
                    } else if let blocks = msg["content"] as? [[String: Any]] {
                        firstPrompt = blocks.compactMap { $0["text"] as? String }.joined(separator: " ")
                    }
                } else if let str = obj["content"] as? String {
                    firstPrompt = str
                }
            }
            if cwd != nil && firstPrompt != nil {
                break
            }
        }

        guard let resolvedCwd = cwd else { return nil }
        let title = cleanSessionTitle(preferred: [], fallbacks: [firstPrompt ?? ""])
        guard !title.isEmpty else { return nil }

        return ExternalAgentSession(
            id: sessionID,
            agent: "claude",
            title: title,
            projectPath: resolvedCwd,
            branch: branch,
            model: nil,
            isRunning: false,
            updatedAt: fallbackDate > (latestTimestamp ?? .distantPast) ? fallbackDate : (latestTimestamp ?? fallbackDate),
            transcriptURL: SessionDistiller.transcript(at: url.path, under: url.deletingLastPathComponent().deletingLastPathComponent())
        )
    }

    // MARK: - Helpers

    private static func openReadOnlySQLite(at url: URL) -> OpaquePointer? {
        guard FileManager.default.fileExists(atPath: url.path(percentEncoded: false)) else { return nil }
        var db: OpaquePointer?
        let flags = SQLITE_OPEN_READONLY | SQLITE_OPEN_NOMUTEX
        guard sqlite3_open_v2(url.path(percentEncoded: false), &db, flags, nil) == SQLITE_OK, let opened = db else {
            if let db { sqlite3_close(db) }
            return nil
        }
        sqlite3_busy_timeout(opened, 120)
        return opened
    }

    private static func columnText(_ stmt: OpaquePointer, _ index: Int32) -> String {
        guard let cStr = sqlite3_column_text(stmt, index) else { return "" }
        return String(cString: cStr)
    }

    private static func columnOptionalText(_ stmt: OpaquePointer, _ index: Int32) -> String? {
        guard sqlite3_column_type(stmt, index) != SQLITE_NULL,
              let cStr = sqlite3_column_text(stmt, index) else { return nil }
        let text = String(cString: cStr).trimmingCharacters(in: .whitespacesAndNewlines)
        return text.isEmpty ? nil : text
    }

    private static func extractFirstWorkspacePath(fromJSON raw: String) -> String? {
        guard let data = raw.data(using: .utf8),
              let uris = (try? JSONSerialization.jsonObject(with: data)) as? [String],
              let first = uris.first else {
            return nil
        }
        if first.hasPrefix("file://"), let url = URL(string: first) {
            return url.path(percentEncoded: false)
        }
        return first
    }

    private static func normalizeProjectPath(_ raw: String) -> String {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard trimmed.hasPrefix("/") else { return "" }
        let std = URL(fileURLWithPath: trimmed).standardizedFileURL.path(percentEncoded: false)
        return std.count > 1 && std.hasSuffix("/") ? String(std.dropLast()) : std
    }

    private static func isEligibleProjectDirectory(_ rawPath: String, requireExists: Bool) -> Bool {
        let path = normalizeProjectPath(rawPath)
        guard path.hasPrefix("/"), path != "/" else { return false }
        let excludedPrefixes = [
            "/tmp/", "/private/tmp/",
            "/var/folders/", "/private/var/folders/"
        ]
        if excludedPrefixes.contains(where: { path.hasPrefix($0) }) {
            return false
        }
        if path.contains("/Application Support/Qiao/Runs/") || path.contains("/.codex/worktrees/") {
            return false
        }
        let home = FileManager.default.homeDirectoryForCurrentUser.path(percentEncoded: false)
        if path == home {
            return false
        }
        if requireExists {
            var isDir: ObjCBool = false
            guard FileManager.default.fileExists(atPath: path, isDirectory: &isDir), isDir.boolValue else {
                return false
            }
        }
        return true
    }

    private static func cleanSessionTitle(preferred: [String?], fallbacks: [String]) -> String {
        for candidate in preferred {
            if let c = candidate?.trimmingCharacters(in: .whitespacesAndNewlines), !c.isEmpty {
                return truncateTitle(c)
            }
        }
        for raw in fallbacks {
            let extracted = extractHumanPrompt(from: raw)
            if !extracted.isEmpty {
                return truncateTitle(extracted)
            }
        }
        return ""
    }

    private static func extractHumanPrompt(from raw: String) -> String {
        var working = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !working.isEmpty else { return "" }

        // Handle Codex IDE wrapper ("## My request:\n...")
        if let markerRange = working.range(of: "## My request:", options: .caseInsensitive) {
            working = String(working[markerRange.upperBound...]).trimmingCharacters(in: .whitespacesAndNewlines)
        }
        // Strip XML-like system wrappers (e.g. <USER_REQUEST>...</USER_REQUEST> or <ide_context>)
        if let open = working.range(of: "<USER_REQUEST>"),
           let close = working.range(of: "</USER_REQUEST>"),
           open.upperBound < close.lowerBound {
            working = String(working[open.upperBound..<close.lowerBound])
        }

        for line in working.components(separatedBy: .newlines) {
            let trimmed = line
                .trimmingCharacters(in: .whitespacesAndNewlines)
                .trimmingCharacters(in: CharacterSet(charactersIn: "#>*` "))
            if trimmed.isEmpty { continue }
            if trimmed.hasPrefix("<") && trimmed.hasSuffix(">") { continue }
            if trimmed.lowercased().hasPrefix("files mentioned by the user") { continue }
            if trimmed.lowercased().hasPrefix("distinguish instructions") { continue }
            return trimmed
        }
        return ""
    }

    private static func truncateTitle(_ text: String, maxChars: Int = 64) -> String {
        let singleLine = text
            .components(separatedBy: .newlines)
            .map { $0.trimmingCharacters(in: .whitespaces) }
            .filter { !$0.isEmpty }
            .joined(separator: " ")
        guard singleLine.count > maxChars else { return singleLine }
        return String(singleLine.prefix(maxChars)) + "…"
    }

    private static func parseFlexibleTimestamp(_ raw: String) -> Date? {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return nil }

        let isoFrac = ISO8601DateFormatter()
        isoFrac.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
        if let d = isoFrac.date(from: trimmed) { return d }

        let isoPlain = ISO8601DateFormatter()
        isoPlain.formatOptions = [.withInternetDateTime]
        if let d = isoPlain.date(from: trimmed) { return d }

        // SQLite timestamp with space separator: "2026-11-23 19:08:12.351043+00:00"
        let normalized = trimmed.replacingOccurrences(of: " ", with: "T", range: trimmed.range(of: " "))
        if let d = isoFrac.date(from: normalized) ?? isoPlain.date(from: normalized) {
            return d
        }
        // Strip excessive microsecond digits if > 3 decimals for Foundation ISO8601DateFormatter
        if let dotIdx = normalized.firstIndex(of: "."),
           let tzIdx = normalized[dotIdx...].firstIndex(where: { $0 == "+" || $0 == "-" || $0 == "Z" }) {
            let frac = normalized[normalized.index(after: dotIdx)..<tzIdx]
            let ms = String(frac.prefix(3))
            let rebuilt = String(normalized[..<dotIdx]) + "." + ms + String(normalized[tzIdx...])
            if let d = isoFrac.date(from: rebuilt) {
                return d
            }
        }
        return nil
    }
}
