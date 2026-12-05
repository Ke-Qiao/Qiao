import Foundation
import QiaoKit

enum FriendlyActivityCopy {
    static func summary(for event: AgentActivityEventWire) -> String {
        switch event.kind {
        case "turn_started": return "开始新一轮思考与分析"
        case "tool_started", "tool_completed":
            let step = toolStep(name: event.toolName, detail: event.detail)
            return (event.kind == "tool_started" ? "正在" : "") + step
        case "message": return "整理阶段说明"
        case "turn_completed": return "完成本轮处理"
        case "turn_failed": return "本轮执行受阻，等待恢复或重试"
        default: return "助手更新了进度"
        }
    }

    static func summary(for event: RunEventWire) -> String {
        switch event.kind {
        case "task_created": return "已安排任务"
        case "snapshot", "task_status":
            switch event.status {
            case "queued", "pending": return "正在等待开始"
            case "claimed", "running": return "正在处理任务"
            case "completed": return "已完成任务"
            case "failed": return "处理遇到问题，需要查看"
            case "blocked": return "已暂停，等待前面的任务恢复"
            case "abandoned": return "已结束这次尝试"
            case "cancelled": return "已取消任务"
            case "approved": return "已确认交付改动"
            default: return "任务进度已更新"
            }
        case "review_requested": return "收到修改意见，需要再调整"
        case "review_ready": return "改动已准备好，等你确认"
        case "candidate_invalidated": return "改动需要重新整理后再确认"
        case "review_approved", "approved": return "已确认交付改动"
        case "task_taken_over": return "这项任务已有新的负责人"
        case "follow_up_posted": return "收到新的补充说明"
        case "model_selected": return "已选好本次使用的 AI 模型"
        case "model_policy_changed": return event.status == "manual" ? "改为由你选择 AI 模型" : "改为自动选择 AI 模型"
        case "auto_healed": return "已安排助手再次修正问题"
        case "auto_heal_budget_exhausted": return "自动修正已暂停，需要你查看"
        case "run_cancelled": return "已取消这次运行"
        default: return "进度已更新"
        }
    }

    static func condenseForStandardMode(_ events: [AgentActivityEventWire]) -> [AgentActivityEventWire] {
        var rows: [AgentActivityEventWire] = []
        var pending: [String: PendingTool] = [:]
        for event in events {
            // Long streams can contain a gap between the retained head and tail.
            if let prior = rows.last, prior.seq >= event.seq || prior.seq + 1 != event.seq {
                pending.removeAll()
            }
            let tool = event.toolName?.lowercased() ?? ""
            switch event.kind {
            case "tool_started" where !tool.isEmpty:
                pending[tool, default: PendingTool()].start(event)
            case "tool_completed" where !tool.isEmpty:
                if let start = pending[tool]?.finish(event), rows.last?.seq == start.seq {
                    rows[rows.count - 1] = AgentActivityEventWire(seq: event.seq, kind: event.kind,
                        timestamp: event.timestamp, toolName: event.toolName, detail: event.detail ?? start.detail)
                    continue
                }
            case "turn_started", "turn_completed", "turn_failed":
                pending.removeAll()
            default: break
            }
            rows.append(event)
        }
        return rows
    }

    private struct PendingTool {
        var count = 0
        var starts: [AgentActivityEventWire] = []

        mutating func start(_ event: AgentActivityEventWire) {
            count += 1
            starts.append(event)
        }

        mutating func finish(_ event: AgentActivityEventWire) -> AgentActivityEventWire? {
            let matches = starts.indices.filter { index in
                let detail = starts[index].detail
                return detail == event.detail || detail == nil || event.detail == nil
            }
            guard let first = matches.first else { return nil }
            // Concurrent calls can share a name. Without an ID or a distinguishing
            // filename, keep all possible starts visible until the group finishes.
            let start = matches.count == 1 ? starts.remove(at: first) : nil
            count -= 1
            if count == 0 { starts.removeAll() }
            return start
        }
    }

    static func reviewVersion(_ revision: Int64?) -> String? {
        guard let revision, revision > 0 else { return nil }
        return "第 \(revision) 版"
    }

    private static func toolStep(name: String?, detail: String?) -> String {
        var verb = executable(name ?? "")
        var target = detail
        switch verb {
        case "", "bash", "sh", "zsh", "shell", "shell_command", "exec_command", "functions.exec_command",
             "run_command", "command", "command_execution", "terminal":
            let command = commandParts(detail ?? "")
            verb = command.verb
            target = fileArgument(command.arguments)
        default:
            // Some streams supply the command itself alongside the tool name.
            if let detail, let first = detail.split(whereSeparator: \.isWhitespace).first, first.lowercased() == verb {
                target = fileArgument(commandParts(detail).arguments)
            }
        }
        switch verb {
        case "rg", "grep", "glob", "find", "search", "grep_search", "find_by_name":
            return "搜索项目文件"
        case "cat", "read", "read_file", "view_file", "head", "tail", "sed", "ls", "list_dir":
            return fileStep("查看项目文件", target)
        case "edit", "write", "write_file", "apply_patch", "replace", "file_change", "multiedit",
             "edit_file", "write_to_file", "replace_file_content", "multi_replace_file_content":
            return fileStep("修改文件内容", target)
        case "cargo", "swift", "npm", "pnpm", "yarn", "pytest", "python", "python3", "go", "gradle",
             "gradlew", "make", "cmake", "npx", "rustc", "rustfmt":
            return "运行自动检查与验证"
        case "git": return "核对文件改动记录"
        default: return "使用工具协助处理"
        }
    }

    private static func executable(_ word: String) -> String {
        word.split(separator: "/").last.map { $0.lowercased() } ?? ""
    }

    // Tool metadata may contain a command verb or a wrapped command. Only the
    // verb and an identifiable final filename are suitable for display.
    private static func commandParts(_ detail: String) -> (verb: String, arguments: String) {
        var words = detail.split(maxSplits: 1, whereSeparator: \.isWhitespace)
        if let first = words.first, ["sh", "bash", "zsh"].contains(executable(String(first))) {
            words = words.dropFirst().first?.split(maxSplits: 1, whereSeparator: \.isWhitespace) ?? []
        }
        if let option = words.first, ["-lc", "-c"].contains(option), let payload = words.dropFirst().first {
            words = unquote(payload).split(maxSplits: 1, whereSeparator: \.isWhitespace)
        }
        return (executable(String(words.first ?? "")), String(words.dropFirst().first ?? ""))
    }

    private static func unquote(_ text: Substring) -> Substring {
        if text.count >= 2, let quote = text.first, quote == "\"" || quote == "'", text.last == quote {
            return text.dropFirst().dropLast()
        }
        return text
    }

    private static func fileArgument(_ arguments: String) -> String? {
        guard !arguments.contains(where: { ";&|><`$".contains($0) || $0.isNewline }) else { return nil }
        let text = arguments.trimmingCharacters(in: .whitespaces)
        if let quote = text.last, quote == "\"" || quote == "'",
           let opening = text.dropLast().lastIndex(of: quote) {
            return String(text[text.index(after: opening)..<text.index(before: text.endIndex)])
        }
        return text.split(whereSeparator: \.isWhitespace).last.map(String.init)
    }

    private static func fileStep(_ label: String, _ path: String?) -> String {
        guard let path, !path.contains(where: \.isNewline) else { return label }
        let text = unquote(path.trimmingCharacters(in: .whitespaces)[...])
        guard text.last != "/", text.last != "\\",
              let name = text.split(whereSeparator: { $0 == "/" || $0 == "\\" }).last,
              name != ".", name != "..", !name.hasPrefix("-"),
              !name.contains(" ") || name.contains(".") || name.count < text.count,
              name.contains(where: { $0.isLetter || $0.isNumber }),
              name.allSatisfy({ $0.isLetter || $0.isNumber || " ._-+()[]@'（）".contains($0) }) else { return label }
        let shortName = name.count > 48 ? String(name.prefix(47)) + "…" : String(name)
        return "\(label) · \(shortName)"
    }
}
