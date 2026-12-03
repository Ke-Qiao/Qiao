import Darwin
import Foundation

public struct WorkerProxyConfiguration: Equatable, Sendable {
    public enum Mode: String, Sendable {
        case inherit, direct, custom
    }

    /// An unset mode lets the backend resolve its own environment and config.toml.
    public var mode: Mode?
    public var url: String
    public var noProxy: String

    private static let defaultsKey = "io.qiao.workerProxy"

    public init(mode: Mode? = nil, url: String = "", noProxy: String = "") {
        self.mode = mode
        self.url = url
        self.noProxy = noProxy
    }

    public static var operatorConfigURL: URL { operatorConfigURL(environment: ProcessInfo.processInfo.environment) }

    static func operatorConfigURL(environment: [String: String]) -> URL {
        let directory: URL
        if let path = environment["XDG_CONFIG_HOME"], path.hasPrefix("/") {
            directory = URL(fileURLWithPath: path)
        } else {
            let home = environment["HOME"].map { URL(fileURLWithPath: $0) } ?? FileManager.default.homeDirectoryForCurrentUser
            directory = home.appendingPathComponent(".config")
        }
        return directory.appendingPathComponent("qiao/config.toml")
    }

    public static func load(from defaults: UserDefaults = .standard, configFileURL: URL = operatorConfigURL) -> Self {
        do {
            if let config = try OperatorProxyFile.read(configFileURL)?.configuration { return config }
        } catch { return Self() }
        return legacyPreference(from: defaults)
    }

    /// Let qiao apply its normal environment-over-config precedence on every launch.
    /// Only pre-sync desktop preferences still need to be passed to the child process.
    public static func launchOverride(from defaults: UserDefaults = .standard, configFileURL: URL = operatorConfigURL) -> Self {
        let legacy = legacyPreference(from: defaults)
        guard legacy.mode != nil else { return Self() }
        do {
            return try OperatorProxyFile.read(configFileURL)?.configuration == nil ? legacy : Self()
        } catch { return Self() }
    }

    private static func legacyPreference(from defaults: UserDefaults) -> Self {
        // Older desktop releases saved only a preference. After the first sync, even deleting
        // the CLI file or its proxy keys is authoritative.
        guard let saved = defaults.dictionary(forKey: defaultsKey) as? [String: String],
              saved["synced"] == nil, let mode = saved["mode"].flatMap(Mode.init(rawValue:)) else { return Self() }
        return Self(mode: mode, url: saved["url"] ?? "", noProxy: saved["noProxy"] ?? "")
    }

    public func save(to defaults: UserDefaults = .standard, configFileURL: URL = Self.operatorConfigURL) throws {
        let custom = mode == .custom ? try validatedCustomSettings() : nil
        let file = try OperatorProxyFile.read(configFileURL)
        if mode != nil || file != nil {
            let document = try file ?? OperatorProxyFile("")
            let updated = try document.updating(proxy: custom?.url ?? mode?.rawValue,
                                                bypass: custom.flatMap { $0.noProxy.isEmpty ? nil : $0.noProxy })
            try OperatorProxyFile.write(updated, to: configFileURL)
        }
        if let mode {
            var entry = ["mode": mode.rawValue, "synced": "true"]
            entry["url"] = custom?.url
            entry["noProxy"] = custom?.noProxy
            defaults.set(entry, forKey: Self.defaultsKey)
        } else {
            defaults.removeObject(forKey: Self.defaultsKey)
        }
    }

    func environment(inheriting base: [String: String]) throws -> [String: String] {
        guard let mode else { return base }
        var result = base
        if mode == .custom {
            let custom = try validatedCustomSettings()
            result["QIAO_WORKER_PROXY"] = custom.url
            if !custom.noProxy.isEmpty {
                result["QIAO_WORKER_NO_PROXY"] = custom.noProxy
            }
        } else {
            result["QIAO_WORKER_PROXY"] = mode.rawValue
            result.removeValue(forKey: "QIAO_WORKER_NO_PROXY")
        }
        return result
    }

    private func validatedCustomSettings() throws -> (url: String, noProxy: String) {
        let whitespaceOrControl = CharacterSet.whitespacesAndNewlines.union(.controlCharacters)
        guard url.rangeOfCharacter(from: whitespaceOrControl.union(CharacterSet(charactersIn: "\\\"<>\u{60}"))) == nil,
              let delimiter = url.range(of: "://"),
              url[delimiter.upperBound...].prefix(while: { !"/?#".contains($0) }).last != ":",
              let parts = URLComponents(string: url),
              let scheme = parts.scheme?.lowercased(), ["http", "https", "socks5", "socks5h"].contains(scheme),
              let host = parts.host, Self.isValidHost(host),
              parts.rangeOfPort == nil || parts.port.flatMap(UInt16.init(exactly:)) != nil else {
            throw QiaoAPIError(code: "invalid_proxy", message: "请输入含主机名的 http、https、socks5 或 socks5h 代理地址。")
        }
        guard noProxy.rangeOfCharacter(from: .controlCharacters) == nil else {
            throw QiaoAPIError(code: "invalid_no_proxy", message: "请用逗号分隔 NO_PROXY 条目，并放在同一行。")
        }
        return (url, noProxy.trimmingCharacters(in: .whitespaces))
    }

    private static func isValidHost(_ host: String) -> Bool {
        guard !host.isEmpty, host.rangeOfCharacter(from: .controlCharacters) == nil else { return false }
        if host.hasPrefix("["), host.hasSuffix("]") {
            var address = in6_addr()
            return inet_pton(AF_INET6, String(host.dropFirst().dropLast()), &address) == 1
        }
        let forbidden = CharacterSet(charactersIn: "#%/:<>?@[\\]^|").union(.whitespacesAndNewlines)
        guard host.rangeOfCharacter(from: forbidden) == nil else { return false }

        // Like the backend URL parser, interpret a numeric final label as an IPv4 address.
        let domain = host.hasSuffix(".") ? String(host.dropLast()) : host
        let last = domain.split(separator: ".", omittingEmptySubsequences: false).last ?? ""
        if !last.isEmpty && (last.allSatisfy({ $0.isASCII && $0.isNumber })
            || (last.lowercased().hasPrefix("0x") && last.dropFirst(2).allSatisfy(\.isHexDigit))) {
            var address = in_addr()
            return inet_aton(domain, &address) == 1
        }
        return true
    }
}
