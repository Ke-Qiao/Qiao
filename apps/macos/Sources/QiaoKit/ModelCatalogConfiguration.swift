import Foundation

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
