import Foundation
@testable import QiaoKit
import Testing

struct ModelCatalogConfigurationTests {
    @Test func explicitSourceReplacesInheritedCatalogAndCanBeCleared() throws {
        let suite = "qiao-catalog-test-\(UUID().uuidString)"
        let defaults = try #require(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }
        let inherited = ["QIAO_MODEL_CATALOG": "/old.json", "QIAO_MAGPIE_BIN": "/old/bin", "PATH": "/usr/bin"]
        #expect(ModelCatalogConfiguration.load(from: defaults).environment(inheriting: inherited) == inherited)

        let fixture = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        let bundle = fixture.appendingPathComponent("Magpie.app")
        let entry = bundle.appendingPathComponent("Contents/MacOS/magpie")
        try FileManager.default.createDirectory(at: entry.deletingLastPathComponent(), withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: fixture) }
        try Data().write(to: entry)
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: entry.path)
        let plist = try PropertyListSerialization.data(fromPropertyList: ["CFBundleExecutable": "magpie"], format: .xml, options: 0)
        try plist.write(to: bundle.appendingPathComponent("Contents/Info.plist"))
        try ModelCatalogConfiguration(source: .magpie, path: bundle.path).save(to: defaults)
        let magpie = ModelCatalogConfiguration(source: .magpie, path: entry.path)
        #expect(ModelCatalogConfiguration.load(from: defaults).environment(inheriting: inherited)
                == ["QIAO_MAGPIE_BIN": entry.path, "PATH": "/usr/bin"])
        #expect(throws: QiaoAPIError.self) {
            try ModelCatalogConfiguration(source: .file, path: "relative.json").save(to: defaults)
        }
        #expect(ModelCatalogConfiguration.load(from: defaults) == magpie)
        try ModelCatalogConfiguration(source: .native).save(to: defaults)
        #expect(ModelCatalogConfiguration.load(from: defaults).environment(inheriting: inherited) == ["PATH": "/usr/bin"])
        try ModelCatalogConfiguration().save(to: defaults)
        #expect(ModelCatalogConfiguration.load(from: defaults).environment(inheriting: inherited) == inherited)
    }

    @Test func customCatalogReachesRealBackendAndPreservesRoleBoundaries() async throws {
        let binary = try #require(BackendLocator.resolve())
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: root) }
        let file = root.appendingPathComponent("models.json")
        try Data(#"{"claude":["a/sonnet"],"codex":["b/codex"]}"#.utf8).write(to: file)
        let client = QiaoIPCClient(
            executableURL: binary, databaseURL: root.appendingPathComponent("probe.sqlite"),
            catalogConfiguration: ModelCatalogConfiguration(source: .file, path: file.path)
        )
        defer { Task { await client.close() } }
        let claude = try await client.models(agent: "claude")
        let codex = try await client.models(agent: "codex")
        #expect(claude.source == "operator" && claude.models == ["a/sonnet"])
        #expect(codex.source == "operator" && codex.models == ["b/codex"])
    }
}
