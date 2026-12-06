import Foundation
import Testing
@testable import QiaoKit

@Suite("Agent Environment, Enablement, Overrides & MCP Host IPC")
struct AgentEnvironmentTests {
    private func decode<T: Decodable>(_ type: T.Type, _ json: String) throws -> T {
        try JSONDecoder().decode(type, from: Data(json.utf8))
    }

    @Test func decodesAgentEnvironmentAndFormatsMagpieVersionSummaries() throws {
        let json = #"""
        {
          "runs": {"path": "/tmp/Runs", "status": "ok", "mode": "0700", "expected_mode": "0700"},
          "agents": [
            {
              "id": "codex", "kind": "native",
              "executable": "/usr/local/bin/codex", "executable_source": "path",
              "cli_version": "0.173.0-alpha.4.1",
              "desktop_app": "/Applications/Codex.app", "desktop_version": "26.1123.101703",
              "auth": "authenticated", "min_version": null, "version_supported": true,
              "mcp_host": null, "mcp_setup": null, "sessions": []
            },
            {
              "id": "claude", "kind": "native",
              "executable": "/Users/test/Library/Application Support/Claude/claude-code/2.1.331/abc/claude.app/Contents/MacOS/claude",
              "executable_source": "claude_desktop",
              "cli_version": "2.1.331",
              "desktop_app": "/Applications/Claude.app", "desktop_version": "7.37095.0",
              "auth": "not_checked", "min_version": null, "version_supported": true,
              "mcp_host": null, "mcp_setup": null, "sessions": []
            },
            {
              "id": "cursor", "kind": "mcp_host",
              "executable": "/Applications/Cursor.app/Contents/Resources/app/bin/cursor", "executable_source": "app_bundle",
              "cli_version": "3.23.12",
              "desktop_app": "/Applications/Cursor.app", "desktop_version": "3.23.12",
              "auth": "not_applicable", "min_version": null, "version_supported": true,
              "mcp_host": "cursor",
              "mcp_setup": {
                "host": "cursor", "default_role": "cursor",
                "config_path": "/Users/test/.cursor/mcp.json",
                "config_exists": false, "configured": false,
                "configured_role": null, "configured_library": null, "configured_binary": null,
                "library_matches": false, "config_error": null
              },
              "sessions": []
            },
            {
              "id": "cursor-cli", "kind": "discovery_only",
              "executable": null, "executable_source": null, "cli_version": null,
              "desktop_app": "/Applications/Cursor.app", "desktop_version": "3.23.12",
              "auth": "not_applicable", "min_version": null, "version_supported": true,
              "mcp_host": null, "mcp_setup": null, "sessions": []
            },
            {
              "id": "deepseek-harness", "kind": "discovery_only",
              "executable": null, "executable_source": null, "cli_version": null,
              "desktop_app": "/Applications/DeepSeek Harness.app", "desktop_version": "0.2.0-rc.2",
              "auth": "not_applicable", "min_version": null, "version_supported": true,
              "mcp_host": null, "mcp_setup": null, "sessions": []
            }
          ]
        }
        """#

        let env = try decode(AgentEnvironmentWire.self, json)
        #expect(env.runs.status == "ok")
        #expect(env.agents.count == 5)

        let codex = try #require(env.agents.first { $0.id == "codex" })
        #expect(codex.isInstalled && codex.isNative)
        #expect(codex.versionSummary == "CLI 0.173.0-alpha.4.1  App 26.1123.101703")

        let claude = try #require(env.agents.first { $0.id == "claude" })
        #expect(claude.versionSummary == "Claude Desktop 内置 · 2.1.331")
        #expect(claude.executableSourceLabel == "Claude Desktop 内置")

        let cursor = try #require(env.agents.first { $0.id == "cursor" })
        #expect(cursor.isInstalled && cursor.isMCPHost)
        // Identical CLI and App versions collapse to one label rather than repeating.
        #expect(cursor.versionSummary == "CLI 3.23.12")

        // Cursor desktop app alone must not mark `cursor-cli` (cursor-agent) as installed.
        let cursorCLI = try #require(env.agents.first { $0.id == "cursor-cli" })
        #expect(!cursorCLI.isInstalled)

        let deepseek = try #require(env.agents.first { $0.id == "deepseek-harness" })
        #expect(deepseek.isInstalled && deepseek.versionSummary == "App 0.2.0-rc.2")

        let uninstalled = AgentInstallCatalog.uninstalledEntries(given: env.agents).map(\.id)
        #expect(!uninstalled.contains("codex"))
        #expect(!uninstalled.contains("claude"))
        #expect(!uninstalled.contains("deepseek-harness"))
        #expect(uninstalled.contains("cursor-cli"))
        #expect(uninstalled.contains("gemini-cli"))
        #expect(uninstalled.contains("opencode"))
    }

    @Test func decodesBothJSONAndTOMLSetupSnippets() throws {
        let jsonHost = #"""
        {
          "agent": "cursor",
          "binary": "/usr/local/bin/qiao",
          "library": {"path": "/tmp/Runs", "status": "ok", "mode": "0700", "expected_mode": "0700"},
          "config_path": "/Users/test/.cursor/mcp.json",
          "config": {"mcpServers": {"qiao": {"command": "/usr/local/bin/qiao", "args": ["mcp", "--agent", "cursor"]}}},
          "written": false,
          "smoke": {"status": "passed", "temporary_library": true, "tools": ["list_runs", "claim_task"]},
          "mcp_setup": {
            "host": "cursor", "default_role": "cursor",
            "config_path": "/Users/test/.cursor/mcp.json",
            "config_exists": false, "configured": false,
            "configured_role": null, "configured_library": null, "configured_binary": null,
            "library_matches": false, "config_error": null
          }
        }
        """#
        let parsedJSON = try decode(SetupHostResultWire.self, jsonHost)
        #expect(parsedJSON.smoke.tools.count == 2)
        #expect(parsedJSON.config.formattedText.contains("\"mcpServers\""))

        let tomlHost = #"""
        {
          "agent": "codex-mcp",
          "binary": "/usr/local/bin/qiao",
          "library": {"path": "/tmp/Runs", "status": "ok", "mode": "0700", "expected_mode": "0700"},
          "config_path": "/Users/test/.codex/config.toml",
          "config": "[mcp_servers.qiao]\ncommand = \"/usr/local/bin/qiao\"\nargs = [\"mcp\"]\n",
          "written": true,
          "smoke": {"status": "passed", "temporary_library": false, "tools": ["list_runs"]},
          "mcp_setup": {
            "host": "codex", "default_role": "codex-mcp",
            "config_path": "/Users/test/.codex/config.toml",
            "config_exists": true, "configured": true,
            "configured_role": "codex-mcp", "configured_library": "/tmp/Runs",
            "configured_binary": "/usr/local/bin/qiao",
            "library_matches": true, "config_error": null
          }
        }
        """#
        let parsedTOML = try decode(SetupHostResultWire.self, tomlHost)
        #expect(parsedTOML.written)
        #expect(parsedTOML.config.formattedText.contains("[mcp_servers.qiao]"))
        #expect(parsedTOML.mcpSetup?.libraryMatches == true)
    }

    @Test func enablementPersistsDisabledNativeAgentsAndFallsBackWhenAllDisabled() throws {
        let suiteName = "io.qiao.test.enablement.\(UUID().uuidString)"
        let defaults = try #require(UserDefaults(suiteName: suiteName))
        defer { defaults.removePersistentDomain(forName: suiteName) }

        var config = AgentEnablementConfiguration.load(from: defaults)
        #expect(config.enabledNativeAgents == TaskWire.nativeAgents)
        #expect(config.defaultDispatchAgents() == TaskWire.nativeAgents)

        config.setEnabled(false, for: "claude")
        config.save(to: defaults, notify: false)

        let reloaded = AgentEnablementConfiguration.load(from: defaults)
        #expect(!reloaded.isEnabled("claude"))
        #expect(reloaded.isEnabled("codex"))
        #expect(reloaded.isEnabled("agy-cli"))
        #expect(reloaded.defaultDispatchAgents() == ["codex", "agy-cli"])

        var allOff = reloaded
        for id in TaskWire.nativeAgents { allOff.setEnabled(false, for: id) }
        #expect(allOff.enabledNativeAgents.isEmpty)
        // Auto-dispatch never receives an empty agent list even if every switch is turned off.
        #expect(allOff.defaultDispatchAgents() == TaskWire.nativeAgents)
    }

    @Test func binaryOverridesValidateExecutablesAndBuildEnvironment() throws {
        let fm = FileManager.default
        let dir = fm.temporaryDirectory.appendingPathComponent("qiao-bin-override-\(UUID().uuidString)", isDirectory: true)
        try fm.createDirectory(at: dir, withIntermediateDirectories: true)
        defer { try? fm.removeItem(at: dir) }

        let suiteName = "io.qiao.test.overrides.\(UUID().uuidString)"
        let defaults = try #require(UserDefaults(suiteName: suiteName))
        defer { defaults.removePersistentDomain(forName: suiteName) }

        let nonExec = dir.appendingPathComponent("plain.txt")
        try Data("hi".utf8).write(to: nonExec)
        let fakeCodex = dir.appendingPathComponent("fake-codex")
        try Data("#!/bin/sh\necho 1.0.0\n".utf8).write(to: fakeCodex)
        try fm.setAttributes([.posixPermissions: 0o700], ofItemAtPath: fakeCodex.path)

        var overrides = AgentBinaryOverrides()
        #expect(throws: QiaoAPIError.self) { try overrides.setPath("relative/codex", for: "codex") }
        #expect(throws: QiaoAPIError.self) { try overrides.setPath(nonExec.path, for: "codex") }

        try overrides.setPath(fakeCodex.path, for: "codex")
        overrides.save(to: defaults)
        let loaded = AgentBinaryOverrides.load(from: defaults)
        #expect(loaded.path(for: "codex") == fakeCodex.path)

        let env = loaded.environment(inheriting: ["PATH": "/usr/bin"])
        #expect(env["QIAO_CODEX_BIN"] == fakeCodex.path)
        #expect(env["PATH"] == "/usr/bin")

        var cleared = loaded
        try cleared.setPath("", for: "codex")
        cleared.save(to: defaults)
        #expect(AgentBinaryOverrides.load(from: defaults).paths.isEmpty)
    }

    @Test func ipcClientCallsRealAgentEnvironmentAndDryRunSetupHost() async throws {
        let fm = FileManager.default
        let root = fm.temporaryDirectory.appendingPathComponent("qiao-ipc-agents-\(UUID().uuidString)", isDirectory: true)
        let library = root.appendingPathComponent("Runs", isDirectory: true)
        try fm.createDirectory(at: library, withIntermediateDirectories: true)
        try fm.setAttributes([.posixPermissions: 0o700], ofItemAtPath: library.path)
        defer { try? fm.removeItem(at: root) }

        let bin = try #require(BackendLocator.resolve())
        let client = QiaoIPCClient(executableURL: bin, databaseURL: root.appendingPathComponent("probe.sqlite"))
        defer { Task { await client.close() } }

        let dryRun = try #require(try await client.setupHost("cursor", library: library, write: false, dryRun: true))
        #expect(!dryRun.written)
        #expect(dryRun.agent == "cursor")
        #expect(dryRun.smoke.status == "passed")
        #expect(dryRun.smoke.temporaryLibrary)
        #expect(dryRun.smoke.tools.count >= 9)
        #expect(dryRun.smoke.tools.contains("list_runs"))
        #expect(dryRun.smoke.tools.contains("claim_code"))
        #expect(dryRun.smoke.tools.contains("complete_task"))
        #expect(dryRun.config.formattedText.contains("\"qiao\""))
    }
}
