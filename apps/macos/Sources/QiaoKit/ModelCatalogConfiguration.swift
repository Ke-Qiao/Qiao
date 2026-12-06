import Foundation

public struct RoleModelPreference: Equatable, Sendable {
    public static let didChangeNotification = Notification.Name("io.qiao.roleModelPreferenceChanged")

    public var model: String?
    public var effort: String?

    public init(model: String? = nil, effort: String? = nil) {
        self.model = model
        self.effort = effort
    }

    public static func efforts(for agent: String) -> [String] {
        switch agent {
        case "codex": ["none", "low", "medium", "high", "xhigh", "ultra", "max"]
        case "agy-cli", "claude": ["low", "medium", "high", "xhigh", "max"]
        default: []
        }
    }

    public static func load(for agent: String, from defaults: UserDefaults = .standard) -> Self {
        guard TaskWire.nativeAgents.contains(agent),
              let entry = defaults.dictionary(forKey: "io.qiao.modelPreference." + agent) else { return Self() }
        let effort = entry["effort"] as? String
        return Self(model: entry["model"] as? String, effort: effort.flatMap { efforts(for: agent).contains($0) ? $0 : nil })
    }

    public func save(for agent: String, to defaults: UserDefaults = .standard) {
        guard TaskWire.nativeAgents.contains(agent) else { return }
        var entry = [String: String]()
        entry["model"] = model
        entry["effort"] = effort.flatMap { Self.efforts(for: agent).contains($0) ? $0 : nil }
        let key = "io.qiao.modelPreference." + agent
        if entry.isEmpty { defaults.removeObject(forKey: key) }
        else { defaults.set(entry, forKey: key) }
        if defaults === UserDefaults.standard {
            NotificationCenter.default.post(name: Self.didChangeNotification, object: agent)
        }
    }
}

public struct BatchModelAssignment: Identifiable, Equatable, Sendable {
    public let task: AwaitingModelWire
    public var model: ModelSelectionChoice
    public var effort: ModelSelectionChoice
    public var id: Int64 { task.taskID }
}

public struct BatchModelAssignmentState: Equatable, Sendable {
    public var rows: [BatchModelAssignment] = []

    public init() {}

    /// Polls can add, release or retry a task while the popover is open.
    public mutating func synchronize(_ waiting: [AwaitingModelWire], defaults: UserDefaults = .standard) {
        let previous = Dictionary(uniqueKeysWithValues: rows.map { ($0.id, $0) })
        rows = waiting.map { task in
            if let row = previous[task.taskID], row.task == task { return row }
            let preference = RoleModelPreference.load(for: task.agent, from: defaults)
            return BatchModelAssignment(task: task,
                model: preference.model.map(ModelSelectionChoice.specific) ?? .nativeDefault,
                effort: preference.effort.map(ModelSelectionChoice.specific) ?? .inherit)
        }
    }
}

public struct ModelCatalogConfiguration: Equatable, Sendable {
    public enum Source: String, Sendable {
        case environment, native, magpie, file
    }

    public var source: Source
    public var path: String
    private static let defaultsKey = "qiaoModelCatalogConfiguration"

    public init(source: Source = .environment, path: String = "") {
        self.source = source
        self.path = path
    }

    public static func load(from defaults: UserDefaults = .standard) -> Self {
        guard let setting = defaults.dictionary(forKey: defaultsKey),
              let raw = setting["source"] as? String, let source = Source(rawValue: raw) else {
            return Self()
        }
        return Self(source: source, path: setting["path"] as? String ?? "")
    }

    public func save(to defaults: UserDefaults = .standard) throws {
        if source == .environment {
            defaults.removeObject(forKey: Self.defaultsKey)
            return
        }
        var setting = ["source": source.rawValue]
        if source == .file || source == .magpie {
            var expanded = (path as NSString).expandingTildeInPath
            guard (expanded as NSString).isAbsolutePath else {
                throw QiaoAPIError(code: "invalid_path", message: "请输入文件的绝对路径。")
            }
            let selection = URL(fileURLWithPath: expanded)
            if source == .magpie, selection.pathExtension.lowercased() == "app",
               let executable = Bundle(url: selection)?.executableURL {
                expanded = executable.path(percentEncoded: false)
            }
            let url = URL(fileURLWithPath: expanded).resolvingSymlinksInPath()
            let isFile = (try? url.resourceValues(forKeys: [.isRegularFileKey]).isRegularFile) == true
            if source == .magpie {
                guard isFile, FileManager.default.isExecutableFile(atPath: expanded) else {
                    throw QiaoAPIError(code: "invalid_path", message: "请选择可执行的 Magpie CLI 文件。")
                }
            } else if !isFile || !FileManager.default.isReadableFile(atPath: expanded) {
                throw QiaoAPIError(code: "invalid_path", message: "请选择可读取的模型目录 JSON 文件。")
            }
            setting["path"] = expanded
        }
        defaults.set(setting, forKey: Self.defaultsKey)
    }

    func environment(inheriting base: [String: String]) -> [String: String] {
        guard source != .environment else { return base }
        var result = base
        result.removeValue(forKey: "QIAO_MODEL_CATALOG")
        result.removeValue(forKey: "QIAO_MAGPIE_BIN")
        if source == .file { result["QIAO_MODEL_CATALOG"] = path }
        if source == .magpie { result["QIAO_MAGPIE_BIN"] = path }
        return result
    }
}
