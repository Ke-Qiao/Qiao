import AppKit
import QiaoKit

extension ExternalAgentSession {
    var openActionTitle: String {
        agent == "agy" ? "复制标题并打开 AGY" : "在 \(RoleStyle.name(agent)) 继续"
    }

    var openActionHelp: String {
        agent == "agy" ? "打开 AGY 后按 ⌘K，粘贴标题查找原会话" : openActionTitle
    }

    var codexThreadURL: URL? {
        guard agent == "codex", UUID(uuidString: id) != nil else { return nil }
        return URL(string: "codex://threads/\(id)")
    }

    /// Terminal opens .command files without Apple Events permissions. The launcher removes itself
    /// before entering the project, and quotes file paths as data for /bin/sh.
    func terminalResumeScript(executable: String) -> String? {
        guard UUID(uuidString: id) != nil, executable.hasPrefix("/"), projectPath.hasPrefix("/") else { return nil }
        let argument: String
        switch agent {
        case "codex": argument = "resume"
        case "claude": argument = "--resume"
        default: return nil
        }
        func quote(_ value: String) -> String {
            "'" + value.replacingOccurrences(of: "'", with: "'\\''") + "'"
        }
        return """
        #!/bin/sh
        /bin/rm -f "$0"
        cd \(quote(projectPath)) || exit 1
        exec \(quote(executable)) \(argument) \(quote(id))

        """
    }
}

extension Platform {
    @MainActor
    static func openExternalSession(_ session: ExternalAgentSession, in store: WorkbenchStore, ui: UIState) async {
        guard !store.isPreview else { return }
        let workspace = NSWorkspace.shared
        do {
            if session.agent == "agy" {
                guard let app = workspace.urlForApplication(withBundleIdentifier: "com.google.antigravity") else {
                    store.bannerErrorMessage = "找不到 Antigravity 应用。"
                    return
                }
                guard ui.copy(session.title, feedback: "已复制会话标题，打开 AGY 后按 ⌘K 粘贴") else { return }
                _ = try await workspace.openApplication(at: app, configuration: .init())
                return
            }
            if let thread = session.codexThreadURL, workspace.urlForApplication(toOpen: thread) != nil,
               workspace.open(thread) { return }
            let executable = store.inventory?.agents.first { $0.id == session.agent }?.executable
                ?? store.discoveredTools.first { $0.id == session.agent }?.executable
            guard let executable, BackendLocator.isExecutableFile(atPath: executable) else {
                store.bannerErrorMessage = "找不到 \(RoleStyle.name(session.agent)) 的命令行工具。请在设置中检查 Agent 安装状态。"
                return
            }
            guard let script = session.terminalResumeScript(executable: executable) else {
                store.bannerErrorMessage = "这个会话缺少有效的编号或项目路径。"
                return
            }
            guard let terminal = workspace.urlForApplication(withBundleIdentifier: "com.apple.Terminal") else {
                store.bannerErrorMessage = "找不到终端应用。"
                return
            }
            let fm = FileManager.default
            let file = fm.temporaryDirectory.appendingPathComponent("qiao-resume-\(UUID().uuidString).command")
            try Data(script.utf8).write(to: file, options: .withoutOverwriting)
            do {
                try fm.setAttributes([.posixPermissions: 0o700], ofItemAtPath: file.path(percentEncoded: false))
                _ = try await workspace.open([file], withApplicationAt: terminal, configuration: .init())
            } catch {
                try? fm.removeItem(at: file)
                throw error
            }
        } catch {
            store.bannerErrorMessage = error.localizedDescription
        }
    }
}
