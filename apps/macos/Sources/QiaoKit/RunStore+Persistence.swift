import Foundation

public struct RepositoryCheckSuggestion: Equatable, Sendable {
    public var command = ""
    public var configurationFile: String?
    public init() {}
}

extension WorkbenchStore {
    private func repositoryRoot(for path: String) -> URL? {
        guard !path.isEmpty else { return nil }
        let selected = URL(fileURLWithPath: ProjectRunsScanner.canonicalPath(path))
        var directory = selected
        while directory.path != "/" {
            if FileManager.default.fileExists(atPath: directory.appendingPathComponent(".git").path) { return directory }
            directory.deleteLastPathComponent()
        }
        return selected
    }

    public func checkSuggestion(forProjectPath path: String) -> RepositoryCheckSuggestion {
        var suggestion = RepositoryCheckSuggestion()
        guard let root = repositoryRoot(for: path) else { return suggestion }
        let configHome = ProcessInfo.processInfo.environment["XDG_CONFIG_HOME"].flatMap {
            ($0 as NSString).isAbsolutePath ? URL(fileURLWithPath: $0) : nil
        } ?? FileManager.default.homeDirectoryForCurrentUser.appendingPathComponent(".config")
        for file in [root.appendingPathComponent(".qiao.toml"), configHome.appendingPathComponent("qiao/config.toml")] {
            if Self.declaresChecks(in: file) {
                suggestion.configurationFile = file.lastPathComponent
                return suggestion
            }
        }
        let key = "io.qiao.repoCheck." + root.path
        if let remembered = preferences.stringArray(forKey: key) {
            suggestion.command = PipelinePresets.displayCommand(remembered)
        } else if let previous = runs.filter({ run in
            guard !run.isImported, !run.checkCommand.isEmpty, let path = run.projectPath else { return false }
            return repositoryRoot(for: path)?.path == root.path
        }).max(by: { $0.createdAt < $1.createdAt }) {
            // Migrate the latest known command from pre-memory sidebar records.
            suggestion.command = PipelinePresets.displayCommand(previous.checkCommand)
            rememberCheck(previous.checkCommand, forProjectPath: root.path)
        } else {
            suggestion.command = PipelinePresets.suggestedCheckCommand(forProjectPath: root.path)
        }
        return suggestion
    }

    func rememberCheck(_ arguments: [String], forProjectPath path: String?) {
        guard !isPreview, let path, let root = repositoryRoot(for: path), !arguments.isEmpty else { return }
        preferences.set(arguments, forKey: "io.qiao.repoCheck." + root.path)
    }

    // Detect the root key only. The helper interprets the actual TOML steps, argv and timeouts.
    private static func declaresChecks(in url: URL) -> Bool {
        guard let size = try? url.resourceValues(forKeys: [.fileSizeKey, .isRegularFileKey]),
              size.isRegularFile == true, let bytes = size.fileSize, bytes <= 1024 * 1024,
              let source = try? String(contentsOf: url, encoding: .utf8) else { return false }
        // Ignore comments and multiline strings, including apparent table headers inside shell scripts.
        let lexicalTokens = /(?s:"""(?:\\.|"(?!\"\")|[^"\\])*"""|'''[\s\S]*?''')|"(?:\\.|[^"\\])*"|'[^'\n]*'|#[^\n]*/
        let declarations = source.replacing(lexicalTokens) { token in
            let text = token.output
            if text.hasPrefix("#") { return "" }
            if text.hasPrefix("\"\"\"") || text.hasPrefix("'''") { return "\"\"" }
            return String(text)
        }
        var atRoot = true
        for line in declarations.split(whereSeparator: \.isNewline) {
            let key = line.trimmingCharacters(in: .whitespaces)
            if key.wholeMatch(of: /\[\[\s*(?:checks|"checks"|'checks')\s*\]\]/) != nil { return true }
            if key.hasPrefix("[") { atRoot = false }
            if atRoot, key.prefixMatch(of: /(?:checks|"checks"|'checks')\s*=/) != nil { return true }
        }
        return false
    }

    // MARK: - Sidebar Management, Metadata Sync & Persistence

    public func removeRunFromSidebar(_ id: UUID) {
        guard let record = runs.first(where: { $0.id == id }) else { return }
        let database = ProjectRunsScanner.canonicalPath(record.databasePath)
        if database.hasPrefix(ProjectRunsScanner.canonicalPath(managedRunsRootURL.path) + "/") {
            ignoreDiscoveredDatabase(database)
        }
        runs.removeAll { $0.id == id }
        savePersistedRuns()
        if selectedRunID == id {
            selectedRunID = runs.first(where: { !$0.isArchived })?.id
        }
    }

    public func renameRun(_ id: UUID, title: String) {
        let trimmed = title.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty, let idx = runs.firstIndex(where: { $0.id == id }) else { return }
        runs[idx].title = trimmed
        savePersistedRuns()
    }

    public func togglePinRun(_ id: UUID) {
        guard let idx = runs.firstIndex(where: { $0.id == id }) else { return }
        runs[idx].isPinned.toggle()
        if runs[idx].isPinned {
            runs[idx].isArchived = false
        }
        savePersistedRuns()
    }

    public func toggleUnreadRun(_ id: UUID) {
        guard let idx = runs.firstIndex(where: { $0.id == id }) else { return }
        runs[idx].isUnread.toggle()
        savePersistedRuns()
    }

    public func markRunRead(_ id: UUID) {
        guard let idx = runs.firstIndex(where: { $0.id == id }), runs[idx].isUnread else { return }
        runs[idx].isUnread = false
        savePersistedRuns()
    }

    public func toggleArchiveRun(_ id: UUID) {
        guard let idx = runs.firstIndex(where: { $0.id == id }) else { return }
        runs[idx].isArchived.toggle()
        if runs[idx].isArchived {
            runs[idx].isPinned = false
            if selectedRunID == id {
                selectedRunID = runs.first(where: { !$0.isArchived && $0.id != id })?.id
            }
        }
        savePersistedRuns()
    }

    func applyDiscoveredRuns(_ groups: [String: [DiscoveredProjectRun]]) {
        // Selection, manual imports and ignore decisions may have changed during the scan.
        let registered = Set(runs.map { ProjectRunsScanner.canonicalPath($0.databasePath) }).union(creatingDatabasePaths)
        let eligible = groups.compactMapValues { items -> [DiscoveredProjectRun]? in
            let visible = items.filter {
                !registered.contains($0.canonicalDatabasePath) && !ignoredDiscoveredDatabases.contains($0.canonicalDatabasePath)
            }
            return visible.isEmpty ? nil : visible
        }
        guard autoImportManagedRuns else {
            discoveredProjectRuns = eligible
            return
        }
        discoveredProjectRuns = [:]
        let newlyDiscovered = eligible.values.flatMap { $0 }.sorted {
            if $0.latestActivity != $1.latestActivity { return ($0.latestActivity ?? "") > ($1.latestActivity ?? "") }
            return $0.canonicalDatabasePath < $1.canonicalDatabasePath
        }
        let newRecords = newlyDiscovered.map { item in
            let database = URL(fileURLWithPath: item.canonicalDatabasePath)
            let stem = database.deletingPathExtension().lastPathComponent
            let folder = database.deletingLastPathComponent()
            let fallbackTitle = ["run", "inbox", "tasks"].contains(stem) ? folder.lastPathComponent : stem
            var record = RunRecord(
                title: item.requestSummary ?? fallbackTitle, databasePath: item.canonicalDatabasePath,
                workDirPath: folder.appendingPathComponent("\(stem)-worktrees").path,
                projectPath: item.projectPath, checkCommand: [],
                lastKnownStatus: item.status, isApproved: item.approved == true, isImported: true
            )
            if let raw = item.createdAt, let date = try? Date.ISO8601FormatStyle(includingFractionalSeconds: true).parse(raw) {
                record.createdAt = date
            }
            record.sidebarStatus.completed = item.completedTasks
            record.sidebarStatus.claimed = item.taskCounts["claimed"] ?? 0
            record.sidebarStatus.total = item.totalTasks
            record.sidebarStatus.driverState = item.driverState
            record.isUnread = record.needsAttention || ["pending", "running"].contains(item.status)
            return record
        }
        runs.insert(contentsOf: newRecords, at: 0)
    }

    public func ignoreDiscoveredDatabase(_ canonicalDatabasePath: String) {
        let canonical = ProjectRunsScanner.canonicalPath(canonicalDatabasePath)
        guard !canonical.isEmpty else { return }
        ignoredDiscoveredDatabases.insert(canonical)
        for key in discoveredProjectRuns.keys {
            discoveredProjectRuns[key]?.removeAll { $0.canonicalDatabasePath == canonical }
            if discoveredProjectRuns[key]?.isEmpty == true {
                discoveredProjectRuns.removeValue(forKey: key)
            }
        }
        saveIgnoredDatabases()
    }

    public func deleteRunPermanently(_ id: UUID) async {
        guard let record = runs.first(where: { $0.id == id }) else { return }
        let database = URL(fileURLWithPath: record.databasePath).standardizedFileURL
        let folder = database.deletingLastPathComponent()
        let physicalRoot = managedRunsRootURL.resolvingSymlinksInPath()
        let expectedDatabase = physicalRoot.appendingPathComponent(folder.lastPathComponent)
            .appendingPathComponent(database.lastPathComponent)
        let isManaged = !record.isImported && ["run.sqlite", "inbox.sqlite"].contains(database.lastPathComponent)
            && folder.deletingLastPathComponent().resolvingSymlinksInPath().path == physicalRoot.path
            && database.resolvingSymlinksInPath().path == expectedDatabase.path
        guard isManaged, !isPreview, FileManager.default.fileExists(atPath: folder.path) else {
            removeRunFromSidebar(id)
            return
        }

        do {
            guard FileManager.default.fileExists(atPath: database.path) else {
                throw QiaoAPIError(code: "missing_database", message: "运行数据库缺失，无法核对工作目录。可将此运行归档。")
            }
            let client = QiaoIPCClient(executableURL: try requireExecutable(), databaseURL: database)
            defer { Task { await client.close() } }
            let before = try await client.snapshot()
            let inUse = QiaoAPIError(code: "run_in_use", message: "运行仍有执行者，请先在运行页处理，或将运行归档。")
            guard !before.tasks.contains(where: { $0.status == "claimed" }),
                  !["starting", "running"].contains(try await client.driver().state) else { throw inUse }
            if !["cancelled", "completed", "empty"].contains(before.status) {
                _ = try await client.cancel()
            }
            let state = try await client.snapshot()
            guard ["cancelled", "completed", "empty"].contains(state.status),
                  !["starting", "running"].contains(try await client.driver().state) else { throw inUse }
            let blocked = Set(state.tasks.filter { $0.status == "blocked" && ($0.isNative || $0.isCodingRole || $0.isIntegrator) }.map(\.id))
            if !blocked.isEmpty {
                var previous: [Int64: String] = [:]
                var cursor: Int64 = 0
                while cursor < state.cursor {
                    let page = try await client.events(after: cursor, limit: 500)
                    guard page.nextCursor > cursor else { break }
                    for event in page.events where ["snapshot", "task_created", "task_status"].contains(event.kind) {
                        if let id = event.taskID, blocked.contains(id), event.status != "blocked" {
                            previous[id] = event.status
                        }
                    }
                    cursor = page.nextCursor
                }
                guard cursor == state.cursor, blocked.allSatisfy({ previous[$0] == "queued" }) else {
                    throw QiaoAPIError(code: "unverified_exit", message: "无法确认取消时本地任务的进程已退出。已保留数据库和工作目录，可将运行归档。")
                }
            }
            try FileManager.default.removeItem(at: folder)
            removeRunFromSidebar(id)
        } catch {
            bannerErrorMessage = error.localizedDescription
        }
    }

    public func updateSelectedRunExecutionSettings(workDirPath: String, checkCommand: [String], checkMode: CheckMode? = nil, previewOptions: PreviewGateOptions? = nil) {
        let mode = checkMode ?? .legacy(check: checkCommand)
        let options = previewOptions ?? selectedRun?.previewOptions ?? .init()
        guard let idx = runs.firstIndex(where: { $0.id == selectedRunID }),
              runs[idx].workDirPath != workDirPath || runs[idx].checkCommand != checkCommand
                || runs[idx].previewOptions != options || runs[idx].checkMode != mode else { return }
        runs[idx].workDirPath = workDirPath
        runs[idx].checkMode = mode
        runs[idx].checkCommand = checkCommand
        runs[idx].previewOptions = options
        savePersistedRuns()
    }

    /// Receives live metadata updates forwarded from a secondary split or standalone window store (D3).
    public func applyForwardedRunMetadata(
        runID: UUID,
        status: String,
        isApproved: Bool,
        projectPath: String?,
        sidebarStatus: RunSidebarStatus? = nil,
        pullRequestURL: URL? = nil
    ) {
        guard let idx = runs.firstIndex(where: { $0.id == runID }) else { return }
        var updated = runs[idx]
        updated.lastKnownStatus = status
        updated.isApproved = isApproved
        if let pullRequestURL { updated.pullRequestURL = pullRequestURL }
        if let sidebarStatus { updated.sidebarStatus = sidebarStatus }
        if updated.projectPath == nil, let projectPath, !projectPath.isEmpty { updated.projectPath = projectPath }
        guard updated != runs[idx] else { return }
        runs[idx] = updated
        savePersistedRuns()
    }

    // MARK: - MCP Configuration Helper

    public func mcpCommandString(for run: RunRecord, role: String = "agy") -> String {
        let binPath = resolvedExecutableURL?.path(percentEncoded: false) ?? "qiao"
        return "\(shellQuote(binPath)) --db \(shellQuote(run.databasePath)) mcp --agent=\(shellQuote(role))"
    }

    public func mcpCommandString(forRole role: String = "agy") -> String? {
        guard let run = selectedRun else { return nil }
        return mcpCommandString(for: run, role: role)
    }

    public func mcpServerJSONSnippet(for run: RunRecord, role: String = "agy") -> String? {
        mcpServerJSONSnippet(name: "qiao-inbox", args: ["--db", run.databasePath, "mcp", "--agent=\(role)"])
    }

    /// One persistent server for managed runs; explicitly bound configuration for other databases.
    public func agyCodingMCPConfig(for run: RunRecord? = nil) -> String? {
        let args: [String]
        let name: String
        if let run, agyCodingRunKey(for: run) == nil {
            guard run.databasePath.hasPrefix("/"), run.workDirPath.hasPrefix("/") else { return nil }
            args = ["--db", run.databasePath, "mcp", "--agent", "agy", "--coding-work-dir", run.workDirPath]
            name = boundAGYCodingServerName(for: run)
        } else {
            args = ["mcp", "--agent", "agy", "--library", agyCodingLibrary.path]
            name = "qiao"
        }
        return mcpServerJSONSnippet(name: name, args: args)
    }

    public func onboardingMCPConfig(for run: RunRecord, task: TaskWire) -> String? {
        if task.isAGYCodingRole { return agyCodingMCPConfig(for: run) }
        if agyCodingRunKey(for: run) != nil {
            return mcpServerJSONSnippet(name: "qiao", args: ["mcp", "--agent", task.agent, "--library", agyCodingLibrary.path])
        }
        return mcpServerJSONSnippet(for: run, role: task.agent)
    }

    public func agyCodingPrompt(for run: RunRecord, task: TaskWire, attempt: UInt32) -> String? {
        guard task.isAGYCodingRole, task.status == "queued", attempt > 0 else { return nil }
        let runKey = agyCodingRunKey(for: run)
        guard runKey != nil || (run.databasePath.hasPrefix("/") && run.workDirPath.hasPrefix("/")) else { return nil }
        var args: [String: Any] = ["id": task.id, "attempt": attempt]
        if let runKey { args["run"] = runKey }
        guard let bytes = try? JSONSerialization.data(withJSONObject: args, options: .sortedKeys),
              let claim = String(data: bytes, encoding: .utf8) else { return nil }
        let receiptRun = runKey == nil ? "这两个工具都不要传 run。" : "这两个工具都传入与领取时相同的 run。"
        let server = runKey == nil ? boundAGYCodingServerName(for: run) : "qiao（旧配置名 qiao-coding）"
        return """
        请使用 \(server) MCP，仅执行本次指定的 AGY 编码任务。
        1. 调用 claim_code，参数：\(claim)。若未领取到任务或出现错误，请停止并报告，不要领取其他任务。
        2. 读取领取结果里的任务指令，只在返回的隔离工作树内修改与验证；不要改原仓库，也不要自行合并。领取凭据 token 仅用于工具参数，不要写进消息、文件或报告。
        3. 调用 finish_code，传入领取结果中的 id、attempt、token，以及包含测试命令和结果的简短 summary。由 Qiao 收集实际已修改的文件，不要自行传入路径、提交或补丁。如果无法交付，传 failed: true 并在 summary 中说明原因。
        4. 用同一个 id、attempt 和原 token 调用只读的 code_status 查询交付和下游集成状态。\(receiptRun)若 finish_code 回包丢失，先立即查询（不传 wait_seconds）：编码状态仍为 claimed 才可原样重发 finish_code，已 completed 就用查询返回的候选提交，不要重交。不要为确认交付而重新领取。
        5. 确认编码状态为 completed 后，可用 wait_seconds: 30 让 Qiao 等已配置的集成。若到期仍在等待且需要最终结果，用原凭据继续有界等待，不要连续发起即时查询，也不必让用户重新点名；明确阻塞时如实汇报。
        6. 在本聊天分别汇报改动、自己运行的测试及结果、候选提交号，以及 Qiao 集成节点的独立结果。集成状态为 completed 且返回提交号才算 Qiao 复测通过；集成状态为 queued 或 claimed 时只报等待结果；not_included 表示集成候选未包含本次编码提交，不能算复测通过。integrations 为空表示未配置下游集成；查询失败则说明未确认。
        """
    }

    private func boundAGYCodingServerName(for run: RunRecord) -> String {
        "qiao-code-" + run.id.uuidString.lowercased().replacingOccurrences(of: "-", with: "")
    }

    private var agyCodingLibrary: URL {
        managedRunsRootURL.standardizedFileURL.resolvingSymlinksInPath()
    }

    private func agyCodingRunKey(for run: RunRecord) -> String? {
        let database = URL(fileURLWithPath: run.databasePath).standardizedFileURL
        let folder = database.deletingLastPathComponent()
        let library = agyCodingLibrary
        let expectedDatabase = library.appendingPathComponent(folder.lastPathComponent).appendingPathComponent("run.sqlite")
        guard !run.isImported, database.lastPathComponent == "run.sqlite",
              folder.deletingLastPathComponent().resolvingSymlinksInPath().path == library.path,
              database.resolvingSymlinksInPath().path == expectedDatabase.path else { return nil }
        return folder.lastPathComponent
    }

    private func mcpServerJSONSnippet(name: String, args: [String]) -> String? {
        let binPath = resolvedExecutableURL?.path(percentEncoded: false) ?? "/path/to/qiao"
        let dict: [String: Any] = [
            "mcpServers": [
                name: [
                    "command": binPath,
                    "args": args
                ]
            ]
        ]
        guard let data = try? JSONSerialization.data(withJSONObject: dict, options: [.prettyPrinted, .sortedKeys]),
              let str = String(data: data, encoding: .utf8) else {
            return nil
        }
        return str
    }

    public func mcpServerJSONSnippet(forRole role: String = "agy") -> String? {
        guard let run = selectedRun else { return nil }
        return mcpServerJSONSnippet(for: run, role: role)
    }

    // MARK: - Internal Persistence Helpers

    func requireExecutable() throws -> URL {
        refreshExecutableLocation()
        guard let url = resolvedExecutableURL else {
            throw QiaoAPIError(
                code: "missing_binary",
                message: "未能定位 qiao 后端可执行文件。请先运行 cargo build 或在应用设置中指定路径。"
            )
        }
        return url
    }

    func syncRunRecordMetadata(from snap: SnapshotWire, sessions: [MCPSessionWire]?) {
        guard let idx = runs.firstIndex(where: { $0.id == selectedRunID }) else { return }
        var updated = runs[idx]
        updated.updateStatus(snapshot: snap, driver: driverStatus, models: modelPolicy, sessions: sessions, events: events)
        guard updated != runs[idx] else { return }
        runs[idx] = updated
        savePersistedRuns()
        onMetadataSync?(updated.id, updated.lastKnownStatus, updated.isApproved, updated.projectPath)
    }

    func ensurePrivateDirectory(at url: URL) throws {
        try FileManager.default.createDirectory(
            at: url,
            withIntermediateDirectories: true,
            attributes: [.posixPermissions: 0o700]
        )
    }

    func loadPersistedRuns() {
        guard let data = try? Data(contentsOf: indexFileURL),
              let decoded = try? JSONDecoder().decode([RunRecord].self, from: data) else {
            return
        }
        runs = decoded
        RunAttentionNotifier.shared.syncDockBadge(for: decoded)
    }

    func savePersistedRuns() {
        guard !isPreview, persistsIndex else { return }
        do {
            let data = try JSONEncoder().encode(runs)
            try data.write(to: indexFileURL, options: .atomic)
            RunAttentionNotifier.shared.syncDockBadge(for: runs)
            NotificationCenter.default.post(
                name: Self.runsIndexChangedNotification,
                object: self,
                userInfo: ["runs": runs]
            )
        } catch {
            bannerErrorMessage = "无法保存运行列表。\n" + error.localizedDescription
        }
    }

    func loadIgnoredDatabases() {
        guard let data = try? Data(contentsOf: ignoredDatabasesURL),
              let decoded = try? JSONDecoder().decode([String].self, from: data) else {
            return
        }
        ignoredDiscoveredDatabases = Set(decoded.map(ProjectRunsScanner.canonicalPath))
    }

    func saveIgnoredDatabases() {
        guard !isPreview, persistsIndex else { return }
        if let data = try? JSONEncoder().encode(Array(ignoredDiscoveredDatabases).sorted()) {
            try? data.write(to: ignoredDatabasesURL, options: .atomic)
        }
    }

    func shellQuote(_ value: String) -> String {
        if value.allSatisfy({ $0.isLetter || $0.isNumber || "-_./".contains($0) }) {
            return value
        }
        return "'" + value.replacingOccurrences(of: "'", with: "'\\''") + "'"
    }
}
