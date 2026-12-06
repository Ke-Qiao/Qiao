import AppKit
import SwiftUI
import Testing
@testable import QiaoKit
@testable import QiaoUI

@MainActor
@Suite("Magpie-style Agent Settings UI")
struct AgentSettingsUITests {
    @Test func settingsSearchMatchesNewAgentAndHostTerms() {
        for query in ["Cursor", "Claude Desktop", "Gemini", "OpenCode", "安装", "详情", "登录态", "未设置"] {
            #expect(SettingsSearchTopic.adapters.matches(query), "Expected .adapters to match \(query)")
        }
    }

    @Test func agentSettingsDisplaysActiveAndUnconfiguredAgentsWithControls() throws {
        let store = DemoData.makeAgentSettingsStore()
        let view = QiaoSettingsView(store: store, initialCategory: .agents)
        let hosted = NSHostingView(rootView: view.frame(width: 820, height: 740))
        hosted.setFrameSize(CGSize(width: 820, height: 740))
        hosted.layoutSubtreeIfNeeded()

        let env = try #require(store.agentEnvironment)
        #expect(env.agents.contains { $0.id == "codex" && $0.isNative && $0.isInstalled })
        #expect(env.agents.contains { $0.id == "cursor" && $0.isMCPHost && $0.isInstalled })
        #expect(AgentInstallCatalog.uninstalledEntries(given: env.agents).map(\.id).contains("gemini-cli"))
    }

    @Test func fallbackAgentListWorksWhenBackendPredatesAgentEnvironment() {
        let store = DemoData.makeStore(.review)
        store.agentEnvironment = nil
        let fallback = AgentSettingsSection.fallbackAgents(from: store)
        #expect(!fallback.isEmpty)
        #expect(fallback.contains { $0.id == "codex" && $0.isNative })
        #expect(fallback.contains { $0.id == "agy" && $0.isMCPHost })
    }
}
