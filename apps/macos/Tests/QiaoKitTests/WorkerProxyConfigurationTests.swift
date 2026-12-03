import Foundation
@testable import QiaoKit
import Testing

struct WorkerProxyConfigurationTests {
    @Test func threeModesPersistAndRestoringDefaultsReleasesTheCLIOverride() throws {
        let suite = "qiao-worker-proxy-\(UUID().uuidString)"
        let defaults = try #require(UserDefaults(suiteName: suite))
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(suite)
        let file = root.appendingPathComponent("qiao/config.toml")
        defer {
            defaults.removePersistentDomain(forName: suite)
            try? FileManager.default.removeItem(at: root)
        }
        let inherited = [
            "QIAO_WORKER_PROXY": "http://old.test", "QIAO_WORKER_NO_PROXY": "old.test",
            "HTTPS_PROXY": "http://outer.test", "PATH": "/usr/bin"
        ]
        let unset = WorkerProxyConfiguration.load(from: defaults, configFileURL: file)
        #expect(unset.mode == nil)
        #expect(try unset.environment(inheriting: inherited) == inherited)
        #expect(try unset.environment(inheriting: [:]).isEmpty)

        for mode in [WorkerProxyConfiguration.Mode.inherit, .direct] {
            try WorkerProxyConfiguration(mode: mode).save(to: defaults, configFileURL: file)
            let saved = WorkerProxyConfiguration.load(from: defaults, configFileURL: file)
            #expect(saved.mode == mode)
            let env = try saved.environment(inheriting: inherited)
            #expect(env == ["QIAO_WORKER_PROXY": mode.rawValue, "HTTPS_PROXY": "http://outer.test", "PATH": "/usr/bin"])
        }
        try WorkerProxyConfiguration(mode: .custom, url: "socks5h://[::1]:1080", noProxy: " localhost,.local ").save(to: defaults, configFileURL: file)
        let custom = WorkerProxyConfiguration.load(from: defaults, configFileURL: file)
        #expect(custom == WorkerProxyConfiguration(mode: .custom, url: "socks5h://[::1]:1080", noProxy: "localhost,.local"))
        let env = try custom.environment(inheriting: inherited)
        #expect(env == ["QIAO_WORKER_PROXY": custom.url, "QIAO_WORKER_NO_PROXY": custom.noProxy,
                        "HTTPS_PROXY": "http://outer.test", "PATH": "/usr/bin"])
        let noBypassOverride = WorkerProxyConfiguration(mode: .custom, url: custom.url, noProxy: "  ")
        #expect(try noBypassOverride.environment(inheriting: inherited)["QIAO_WORKER_NO_PROXY"] == "old.test")
        let nativeBypass = ["NO_PROXY": "local.test", "no_proxy": "lower.test"]
        #expect(try noBypassOverride.environment(inheriting: nativeBypass) == [
            "QIAO_WORKER_PROXY": custom.url, "NO_PROXY": "local.test", "no_proxy": "lower.test"
        ])

        try WorkerProxyConfiguration().save(to: defaults, configFileURL: file)
        #expect(WorkerProxyConfiguration.load(from: defaults, configFileURL: file) == unset)
    }

    @Test func invalidInputKeepsThePreviousConfiguration() throws {
        let suite = "qiao-worker-proxy-\(UUID().uuidString)"
        let defaults = try #require(UserDefaults(suiteName: suite))
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(suite)
        let file = root.appendingPathComponent("qiao/config.toml")
        defer {
            defaults.removePersistentDomain(forName: suite)
            try? FileManager.default.removeItem(at: root)
        }
        let saved = WorkerProxyConfiguration(mode: .direct)
        try saved.save(to: defaults, configFileURL: file)
        for url in ["", "host:1080", "ftp://proxy.test", "https:///missing-host", "http://bad host",
                    "http://proxy:99999", "socks5://proxy:port", "https://p\nroxy", "http://h\n",
                    "http://proxy:", "https://%2f", "socks5h://[bad]", "https://example.999",
                    "https://user:sample-password@host:99999", "http://proxy\\path"] {
            #expect(throws: QiaoAPIError.self) {
                try WorkerProxyConfiguration(mode: .custom, url: url).save(to: defaults, configFileURL: file)
            }
        }
        for invalidBypass in ["a\u{0}b", "localhost\n", "\rlocalhost"] {
            #expect(throws: QiaoAPIError.self) {
                try WorkerProxyConfiguration(mode: .custom, url: "https://proxy.test", noProxy: invalidBypass).save(to: defaults, configFileURL: file)
            }
        }
        let rejected = WorkerProxyConfiguration(mode: .custom, url: "https://user:sample-password@host:99999")
        let error = #expect(throws: QiaoAPIError.self) { try rejected.save(to: defaults, configFileURL: file) }
        #expect(error?.message.contains("sample-password") == false)
        #expect(WorkerProxyConfiguration.load(from: defaults, configFileURL: file) == saved)
        for url in ["http://proxy.test", "HTTPS://user:pass@proxy.test:443/path?q=a#proxy", "socks5://localhost:1080",
                    "socks5h://[::1]:1080", "http://代理.测试:8080", "http://127.0.0.1:8080"] {
            let env = try WorkerProxyConfiguration(mode: .custom, url: url).environment(inheriting: [:])
            #expect(env["QIAO_WORKER_PROXY"] == url)
        }
    }

    @Test func driverStartHelperReceivesTheWorkerProxyAlongsideModelCatalogSettings() async throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: root) }
        let binary = root.appendingPathComponent("qiao-fixture")
        let script = #"""
        #!/bin/sh
        IFS= read -r request || exit 1
        printf '{"v":1,"id":1,"result":{"state":"running","log":"%s|%s|%s"}}\n' "$QIAO_WORKER_PROXY" "$QIAO_WORKER_NO_PROXY" "$QIAO_MODEL_CATALOG"
        """#
        try Data(script.utf8).write(to: binary)
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: binary.path)
        let client = QiaoIPCClient(executableURL: binary, databaseURL: root.appendingPathComponent("fixture.sqlite"),
                                   catalogConfiguration: .init(source: .file, path: "/fixture.json"),
                                   workerProxyConfiguration: .init(mode: .custom, url: "http://proxy.test:8080", noProxy: "localhost"))
        defer { Task { await client.close() } }
        let status = try await client.start(projectPath: nil, workDirPath: root.path, check: [])
        #expect(status.log == "http://proxy.test:8080|localhost|/fixture.json")
    }

    @Test func operatorFilePreservesOtherSettingsAndCommentsAndFollowsCLIChanges() throws {
        let suite = "qiao-proxy-file-\(UUID().uuidString)"
        let defaults = try #require(UserDefaults(suiteName: suite))
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(suite)
        let file = WorkerProxyConfiguration.operatorConfigURL(environment: ["XDG_CONFIG_HOME": root.path, "HOME": "/unused"])
        defer {
            defaults.removePersistentDomain(forName: suite)
            try? FileManager.default.removeItem(at: root)
        }
        #expect(file.path == root.appendingPathComponent("qiao/config.toml").path)
        #expect(WorkerProxyConfiguration.operatorConfigURL(environment: ["XDG_CONFIG_HOME": "relative", "HOME": "/example"]).path
                == "/example/.config/qiao/config.toml")
        defaults.set(["mode": "direct"], forKey: "io.qiao.workerProxy")
        #expect(WorkerProxyConfiguration.launchOverride(from: defaults, configFileURL: file).mode == .direct)
        let direct = WorkerProxyConfiguration(mode: .direct)
        try direct.save(to: defaults, configFileURL: file)
        let launch = WorkerProxyConfiguration.launchOverride(from: defaults, configFileURL: file)
        #expect(try launch.environment(inheriting: ["QIAO_WORKER_PROXY": "inherit"]) == ["QIAO_WORKER_PROXY": "inherit"])
        let manager = FileManager.default
        #expect(try manager.attributesOfItem(atPath: file.deletingLastPathComponent().path)[.posixPermissions] as? Int == 0o700)
        #expect(try manager.attributesOfItem(atPath: file.path)[.posixPermissions] as? Int == 0o600)
        #expect(try String(contentsOf: file, encoding: .utf8) == "worker_proxy = \"direct\"\n")

        let other = """
        # operator notes
        docs = '''
        worker_proxy = "example inside text"
        [not_a_table]
        '''
        options = [
          "[brackets] # inside string",
        ]
        """
        let table = "[worker]\nworker_proxy = 'nested'\n"
        let document = other + "\n'worker_proxy'  =  'http://cli.test' # local note\nworker_no_proxy = '.local'\n" + table
        try document.write(to: file, atomically: true, encoding: .utf8)
        #expect(WorkerProxyConfiguration.load(from: defaults, configFileURL: file) ==
                .init(mode: .custom, url: "http://cli.test", noProxy: ".local"))
        try direct.save(to: defaults, configFileURL: file)
        #expect(try String(contentsOf: file, encoding: .utf8) ==
                other + "\n'worker_proxy'  =  \"direct\" # local note\n" + table)
        #expect(try manager.attributesOfItem(atPath: file.path)[.posixPermissions] as? Int == 0o600)
        let custom = WorkerProxyConfiguration(mode: .custom, url: "http://name:pass@proxy.test/path#fragment", noProxy: #"a"b\c"#)
        try custom.save(to: defaults, configFileURL: file)
        #expect(WorkerProxyConfiguration.load(from: defaults, configFileURL: file) == custom)
        try WorkerProxyConfiguration().save(to: defaults, configFileURL: file)
        #expect(try String(contentsOf: file, encoding: .utf8) == other + "\n # local note\n" + table)
        #expect(WorkerProxyConfiguration.load(from: defaults, configFileURL: file).mode == nil)

        try direct.save(to: defaults, configFileURL: file)
        try (other + "\n" + table).write(to: file, atomically: true, encoding: .utf8)
        #expect(WorkerProxyConfiguration.load(from: defaults, configFileURL: file).mode == nil)

        let escaped = #""worker_\u0070roxy" = """http://cli.\U00000074est""""#
        try escaped.write(to: file, atomically: true, encoding: .utf8)
        #expect(WorkerProxyConfiguration.load(from: defaults, configFileURL: file).url == "http://cli.test")
        try direct.save(to: defaults, configFileURL: file)
        #expect(try String(contentsOf: file, encoding: .utf8) == #""worker_\u0070roxy" = "direct""#)
    }
}
