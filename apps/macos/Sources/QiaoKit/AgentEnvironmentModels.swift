import Foundation

// MARK: - Unified Agent Environment & MCP Host Setup Wire Models

public struct RunsDiagnosticWire: Codable, Sendable, Equatable, Hashable {
    public let path: String
    public let status: String
    public let mode: String?
    public let expectedMode: String
    public let error: String?

    enum CodingKeys: String, CodingKey {
        case path, status, mode, error
        case expectedMode = "expected_mode"
    }

    public init(path: String, status: String, mode: String? = nil, expectedMode: String = "0700", error: String? = nil) {
        self.path = path
        self.status = status
        self.mode = mode
        self.expectedMode = expectedMode
        self.error = error
    }
}

public struct MCPHostSetupStatusWire: Codable, Sendable, Equatable, Hashable {
    public let host: String
    public let defaultRole: String
    public let configPath: String
    public let configExists: Bool
    public let configured: Bool
    public let configuredRole: String?
    public let configuredLibrary: String?
    public let configuredBinary: String?
    public let libraryMatches: Bool
    public let configError: String?

    enum CodingKeys: String, CodingKey {
        case host, configured
        case defaultRole = "default_role"
        case configPath = "config_path"
        case configExists = "config_exists"
        case configuredRole = "configured_role"
        case configuredLibrary = "configured_library"
        case configuredBinary = "configured_binary"
        case libraryMatches = "library_matches"
        case configError = "config_error"
    }

    public init(
        host: String,
        defaultRole: String,
        configPath: String,
        configExists: Bool,
        configured: Bool,
        configuredRole: String? = nil,
        configuredLibrary: String? = nil,
        configuredBinary: String? = nil,
        libraryMatches: Bool = false,
        configError: String? = nil
    ) {
        self.host = host
        self.defaultRole = defaultRole
        self.configPath = configPath
        self.configExists = configExists
        self.configured = configured
        self.configuredRole = configuredRole
        self.configuredLibrary = configuredLibrary
        self.configuredBinary = configuredBinary
        self.libraryMatches = libraryMatches
        self.configError = configError
    }
}

public struct AgentEnvironmentItemWire: Codable, Sendable, Equatable, Hashable, Identifiable {
    public let id: String
    public let kind: String // "native" | "mcp_host" | "discovery_only"
    public let executable: String?
    public let executableSource: String?
    public let cliVersion: String?
    public let desktopApp: String?
    public let desktopVersion: String?
    public let auth: String
    public let minVersion: String?
    public let versionSupported: Bool
    public let mcpHost: String?
    public let mcpSetup: MCPHostSetupStatusWire?
    public let sessions: [MCPSessionWire]

    enum CodingKeys: String, CodingKey {
        case id, kind, executable, auth, sessions
        case executableSource = "executable_source"
        case cliVersion = "cli_version"
        case desktopApp = "desktop_app"
        case desktopVersion = "desktop_version"
        case minVersion = "min_version"
        case versionSupported = "version_supported"
        case mcpHost = "mcp_host"
        case mcpSetup = "mcp_setup"
    }

    public init(
        id: String,
        kind: String,
        executable: String? = nil,
        executableSource: String? = nil,
        cliVersion: String? = nil,
        desktopApp: String? = nil,
        desktopVersion: String? = nil,
        auth: String = "not_applicable",
        minVersion: String? = nil,
        versionSupported: Bool = true,
        mcpHost: String? = nil,
        mcpSetup: MCPHostSetupStatusWire? = nil,
        sessions: [MCPSessionWire] = []
    ) {
        self.id = id
        self.kind = kind
        self.executable = executable
        self.executableSource = executableSource
        self.cliVersion = cliVersion
        self.desktopApp = desktopApp
        self.desktopVersion = desktopVersion
        self.auth = auth
        self.minVersion = minVersion
        self.versionSupported = versionSupported
        self.mcpHost = mcpHost
        self.mcpSetup = mcpSetup
        self.sessions = sessions
    }

    public var isNative: Bool { kind == "native" }
    public var isMCPHost: Bool { kind == "mcp_host" }
    public var isDiscoveryOnly: Bool { kind == "discovery_only" }

    /// Whether the agent has a local installation or active connection on this Mac.
    public var isInstalled: Bool {
        switch kind {
        case "native":
            return executable != nil
        case "mcp_host":
            return executable != nil || desktopApp != nil || mcpSetup?.configured == true || !sessions.isEmpty
        default:
            // Cursor Desktop is already represented as the `cursor` MCP host; only surface `cursor-cli`
            // as discovered when its standalone CLI (`cursor-agent`) is actually present.
            if id == "cursor-cli" { return executable != nil }
            return executable != nil || desktopApp != nil
        }
    }

    /// Compact Magpie-style version and origin label shown inline beside the agent name.
    public var versionSummary: String? {
        if executableSource == "claude_desktop" {
            if let cli = cliVersion { return "Claude Desktop 内置 · \(cli)" }
            return "Claude Desktop 内置"
        }
        var parts: [String] = []
        if let cli = cliVersion, !cli.isEmpty {
            if desktopVersion != nil {
                parts.append("CLI \(cli)")
            } else {
                parts.append(cli)
            }
        }
        if let app = desktopVersion, !app.isEmpty {
            if cliVersion != nil {
                if app != cliVersion { parts.append("App \(app)") }
            } else {
                parts.append("App \(app)")
            }
        }
        return parts.isEmpty ? nil : parts.joined(separator: "  ")
    }

    public var executableSourceLabel: String? {
        switch executableSource {
        case "override": return "自定义覆盖"
        case "path": return "系统 PATH"
        case "local_bin": return "~/.local/bin"
        case "claude_desktop": return "Claude Desktop 内置"
        case "app_bundle": return "应用内置 CLI"
        default: return nil
        }
    }

    public var authLabel: String {
        switch auth {
        case "authenticated": return "已登录"
        case "not_authenticated": return "未登录"
        case "host_managed": return "由官方宿主管理登录"
        case "not_checked": return "未检查登录态"
        case "unavailable": return "未安装 CLI"
        case "probe_failed": return "登录态探测失败"
        case "timed_out": return "登录态探测超时"
        default: return "不适用"
        }
    }
}

public struct AgentEnvironmentWire: Codable, Sendable, Equatable {
    public let runs: RunsDiagnosticWire
    public let agents: [AgentEnvironmentItemWire]

    public init(runs: RunsDiagnosticWire, agents: [AgentEnvironmentItemWire]) {
        self.runs = runs
        self.agents = agents
    }
}

public struct SetupHostSmokeWire: Codable, Sendable, Equatable {
    public let status: String
    public let temporaryLibrary: Bool
    public let tools: [String]

    enum CodingKeys: String, CodingKey {
        case status, tools
        case temporaryLibrary = "temporary_library"
    }
}

/// Decodes either a raw TOML string (Codex) or a structured JSON snippet (AGY / Cursor / Claude Desktop).
public struct SetupConfigSnippetWire: Decodable, Sendable, Equatable {
    public let formattedText: String

    public init(formattedText: String) {
        self.formattedText = formattedText
    }

    public init(from decoder: any Decoder) throws {
        let single = try decoder.singleValueContainer()
        if let raw = try? single.decode(String.self) {
            self.formattedText = raw
            return
        }
        let anyValue = try single.decode(AnyJSONValue.self)
        let data = try JSONSerialization.data(withJSONObject: anyValue.foundationObject, options: [.prettyPrinted, .sortedKeys])
        self.formattedText = String(decoding: data, as: UTF8.self)
    }

    private enum AnyJSONValue: Decodable {
        case null, bool(Bool), int(Int64), double(Double), string(String), array([Self]), object([String: Self])

        init(from decoder: any Decoder) throws {
            let c = try decoder.singleValueContainer()
            if c.decodeNil() { self = .null }
            else if let b = try? c.decode(Bool.self) { self = .bool(b) }
            else if let i = try? c.decode(Int64.self) { self = .int(i) }
            else if let d = try? c.decode(Double.self) { self = .double(d) }
            else if let s = try? c.decode(String.self) { self = .string(s) }
            else if let a = try? c.decode([Self].self) { self = .array(a) }
            else { self = .object(try c.decode([String: Self].self)) }
        }

        var foundationObject: Any {
            switch self {
            case .null: return NSNull()
            case .bool(let b): return b
            case .int(let i): return i
            case .double(let d): return d
            case .string(let s): return s
            case .array(let a): return a.map(\.foundationObject)
            case .object(let o): return o.mapValues(\.foundationObject)
            }
        }
    }
}

public struct SetupHostResultWire: Decodable, Sendable, Equatable {
    public let agent: String
    public let binary: String
    public let library: RunsDiagnosticWire
    public let configPath: String
    public let config: SetupConfigSnippetWire
    public let written: Bool
    public let smoke: SetupHostSmokeWire
    public let mcpSetup: MCPHostSetupStatusWire?

    enum CodingKeys: String, CodingKey {
        case agent, binary, library, config, written, smoke
        case configPath = "config_path"
        case mcpSetup = "mcp_setup"
    }
}

public struct RemoveHostSetupResultWire: Decodable, Sendable, Equatable {
    public let host: String
    public let configPath: String
    public let removed: Bool
    public let mcpSetup: MCPHostSetupStatusWire

    enum CodingKeys: String, CodingKey {
        case host, removed
        case configPath = "config_path"
        case mcpSetup = "mcp_setup"
    }
}

// MARK: - Local Native Agent Enablement & Binary Override Preferences

/// Persists which native CLIs participate in automatic orchestration by default.
public struct AgentEnablementConfiguration: Equatable, Sendable {
    public static let defaultsKey = "io.qiao.disabledNativeAgents"
    public static let didChangeNotification = Notification.Name("io.qiao.agentEnablementChanged")

    public var disabledAgents: Set<String>

    public init(disabledAgents: Set<String> = []) {
        self.disabledAgents = disabledAgents.intersection(Set(TaskWire.nativeAgents))
    }

    public func isEnabled(_ agent: String) -> Bool {
        !disabledAgents.contains(agent)
    }

    public mutating func setEnabled(_ enabled: Bool, for agent: String) {
        guard TaskWire.nativeAgents.contains(agent) else { return }
        if enabled {
            disabledAgents.remove(agent)
        } else {
            disabledAgents.insert(agent)
        }
    }

    public var enabledNativeAgents: [String] {
        TaskWire.nativeAgents.filter { !disabledAgents.contains($0) }
    }

    /// Returns enabled native agents for new automatic runs, falling back to all native agents if none are enabled.
    public func defaultDispatchAgents() -> [String] {
        let enabled = enabledNativeAgents
        return enabled.isEmpty ? TaskWire.nativeAgents : enabled
    }

    public static func load(from defaults: UserDefaults = .standard) -> Self {
        let raw = defaults.stringArray(forKey: defaultsKey) ?? []
        return Self(disabledAgents: Set(raw))
    }

    public func save(to defaults: UserDefaults = .standard, notify: Bool = true) {
        let filtered = TaskWire.nativeAgents.filter { disabledAgents.contains($0) }
        if filtered.isEmpty {
            defaults.removeObject(forKey: Self.defaultsKey)
        } else {
            defaults.set(filtered, forKey: Self.defaultsKey)
        }
        if notify {
            NotificationCenter.default.post(name: Self.didChangeNotification, object: nil)
        }
    }
}

/// Persists optional operator-selected absolute binary overrides for native CLI workers (`QIAO_*_BIN`).
public struct AgentBinaryOverrides: Equatable, Sendable {
    public static let defaultsKey = "io.qiao.agentBinaryOverrides"
    public static let supportedAgents = TaskWire.nativeAgents

    public var paths: [String: String]

    public init(paths: [String: String] = [:]) {
        var cleaned: [String: String] = [:]
        for agent in Self.supportedAgents {
            if let value = paths[agent]?.trimmingCharacters(in: .whitespacesAndNewlines), !value.isEmpty {
                cleaned[agent] = value
            }
        }
        self.paths = cleaned
    }

    public static func environmentVariable(for agent: String) -> String? {
        switch agent {
        case "codex": return "QIAO_CODEX_BIN"
        case "claude": return "QIAO_CLAUDE_BIN"
        case "agy-cli": return "QIAO_AGY_BIN"
        default: return nil
        }
    }

    public func path(for agent: String) -> String? {
        paths[agent]
    }

    public static func load(from defaults: UserDefaults = .standard) -> Self {
        guard let stored = defaults.dictionary(forKey: defaultsKey) as? [String: String] else {
            return Self()
        }
        return Self(paths: stored)
    }

    public static func validatePath(_ raw: String) throws -> String {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        let expanded = (trimmed as NSString).expandingTildeInPath
        guard (expanded as NSString).isAbsolutePath else {
            throw QiaoAPIError(code: "invalid_path", message: "请输入可执行文件的绝对路径。")
        }
        guard BackendLocator.isExecutableFile(atPath: expanded) else {
            throw QiaoAPIError(code: "invalid_path", message: "所选路径不是可执行的常规文件。")
        }
        return expanded
    }

    public mutating func setPath(_ raw: String?, for agent: String) throws {
        guard Self.supportedAgents.contains(agent) else { return }
        let trimmed = raw?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        if trimmed.isEmpty {
            paths.removeValue(forKey: agent)
            return
        }
        paths[agent] = try Self.validatePath(trimmed)
    }

    public func save(to defaults: UserDefaults = .standard) {
        if paths.isEmpty {
            defaults.removeObject(forKey: Self.defaultsKey)
        } else {
            defaults.set(paths, forKey: Self.defaultsKey)
        }
    }

    func environment(inheriting base: [String: String]) -> [String: String] {
        guard !paths.isEmpty else { return base }
        var result = base
        for (agent, path) in paths {
            if let envKey = Self.environmentVariable(for: agent), BackendLocator.isExecutableFile(atPath: path) {
                result[envKey] = path
            }
        }
        return result
    }
}

// MARK: - Installable Agent Catalog ("安装其他 Agent")

public struct AgentInstallMethod: Identifiable, Hashable, Sendable {
    public let id: String
    public let label: String
    public let command: String
    public let isURL: Bool

    public init(label: String, command: String, isURL: Bool = false) {
        self.id = "\(label):\(command)"
        self.label = label
        self.command = command
        self.isURL = isURL
    }
}

public struct AgentInstallCatalogEntry: Identifiable, Hashable, Sendable {
    public let id: String
    public let displayName: String
    public let supportBadge: String?
    public let methods: [AgentInstallMethod]

    public init(id: String, displayName: String, supportBadge: String? = nil, methods: [AgentInstallMethod]) {
        self.id = id
        self.displayName = displayName
        self.supportBadge = supportBadge
        self.methods = methods
    }
}

public enum AgentInstallCatalog {
    /// Ordered catalog of installable agents shown in the collapsible "安装其他 Agent" section when not installed.
    public static let all: [AgentInstallCatalogEntry] = [
        AgentInstallCatalogEntry(
            id: "codex",
            displayName: "Codex",
            supportBadge: "原生执行器",
            methods: [
                AgentInstallMethod(label: "Homebrew", command: "brew install --cask codex"),
                AgentInstallMethod(label: "npm", command: "npm install -g @openai/codex")
            ]
        ),
        AgentInstallCatalogEntry(
            id: "claude",
            displayName: "Claude Code",
            supportBadge: "原生执行器",
            methods: [
                AgentInstallMethod(label: "安装脚本", command: "curl -fsSL https://claude.ai/install.sh | bash"),
                AgentInstallMethod(label: "npm", command: "npm install -g @anthropic-ai/claude-code")
            ]
        ),
        AgentInstallCatalogEntry(
            id: "agy-cli",
            displayName: "Antigravity CLI",
            supportBadge: "原生执行器",
            methods: [
                AgentInstallMethod(label: "安装文档", command: "https://antigravity.google/docs/getting-started?tab=cli", isURL: true)
            ]
        ),
        AgentInstallCatalogEntry(
            id: "gemini-cli",
            displayName: "Gemini CLI",
            methods: [
                AgentInstallMethod(label: "Homebrew", command: "brew install gemini-cli"),
                AgentInstallMethod(label: "npm", command: "npm install -g @google/gemini-cli")
            ]
        ),
        AgentInstallCatalogEntry(
            id: "opencode",
            displayName: "OpenCode",
            methods: [
                AgentInstallMethod(label: "安装脚本", command: "curl -fsSL https://opencode.ai/v2/install | bash"),
                AgentInstallMethod(label: "npm", command: "npm install -g --allow-scripts=@opencode/cli @opencode/cli")
            ]
        ),
        AgentInstallCatalogEntry(
            id: "aider",
            displayName: "Aider",
            methods: [
                AgentInstallMethod(label: "uv", command: "uv tool install aider-chat"),
                AgentInstallMethod(label: "Homebrew", command: "brew install aider")
            ]
        ),
        AgentInstallCatalogEntry(
            id: "cursor-cli",
            displayName: "Cursor CLI",
            methods: [
                AgentInstallMethod(label: "安装脚本", command: "curl -fsSL https://cursor.com/install | bash")
            ]
        ),
        AgentInstallCatalogEntry(
            id: "deveco-code",
            displayName: "DevEco Code",
            methods: [
                AgentInstallMethod(label: "npm", command: "npm install -g --allow-scripts=@deveco/deveco-code @deveco/deveco-code")
            ]
        ),
        AgentInstallCatalogEntry(
            id: "pi",
            displayName: "Pi",
            methods: [
                AgentInstallMethod(label: "npm", command: "npm install -g @earendil-works/pi-coding-agent")
            ]
        ),
        AgentInstallCatalogEntry(
            id: "hermes",
            displayName: "Hermes Agent",
            methods: [
                AgentInstallMethod(label: "安装脚本", command: "curl -fsSL https://raw.githubusercontent.com/NousResearch/hermes-agent/main/scripts/install.sh | bash")
            ]
        ),
        AgentInstallCatalogEntry(
            id: "grok",
            displayName: "Grok Build",
            methods: [
                AgentInstallMethod(label: "官网", command: "https://x.ai/grok", isURL: true)
            ]
        ),
        AgentInstallCatalogEntry(
            id: "deepseek-harness",
            displayName: "DeepSeek Harness",
            methods: [
                AgentInstallMethod(label: "官网", command: "https://www.deepseek.com", isURL: true)
            ]
        )
    ]

    /// Returns entries that are not currently installed according to the latest environment probe.
    public static func uninstalledEntries(given agents: [AgentEnvironmentItemWire]) -> [AgentInstallCatalogEntry] {
        let installedIDs = Set(agents.filter(\.isInstalled).map(\.id))
        return all.filter { !installedIDs.contains($0.id) }
    }
}
