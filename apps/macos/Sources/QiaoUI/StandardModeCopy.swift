import QiaoKit

enum StandardModeCopy {
    static let workflowTemplate = "工作流模板"
    static let readyMessage = "改动已准备好，确认后才会写入原文件夹"
    static let applyAction = "应用到文件夹…"
    static let planningAction = "开始规划对话"
    static let planningPlaceholder = "描述你想规划的方案、工作流或问题，开始多轮对话。需要改动代码或文档时，请先选择文件夹…"

    static func assistantName(for agent: String) -> String {
        switch agent {
        case "agy", "agy-cli": "AGY 助手"
        case "claude", "claude-desktop": "Claude 助手"
        case "codex", "codex-mcp": "Codex 助手"
        case "cursor", "cursor-cli": "Cursor 助手"
        case "gemini-cli": "Gemini 助手"
        case "integrator": "集成助手"
        default: "\(RoleStyle.name(agent)) 助手"
        }
    }

    static func stageLabel(for task: TaskWire) -> String {
        if task.isIntegrator { return "集成检查" }
        if task.isCodingRole { return "修改文件" }
        switch task.role {
        case "plan", "dispatch": return "方案规划"
        case "review": return "检查改动"
        case "report": return "交付报告"
        default: return "文本任务"
        }
    }

    enum DeliveryChoice: CaseIterable {
        case originalFolder, independentVersion

        var mode: DeliveryMode {
            switch self {
            case .originalFolder: .ffOnly
            case .independentVersion: .branch
            }
        }

        var title: String {
            switch self {
            case .originalFolder: "保存到原文件夹（推荐）"
            case .independentVersion: "保存为独立新版本（原文件不动）"
            }
        }

        var subtitle: String {
            switch self {
            case .originalFolder: "把改好的文件安全更新到当前项目文件夹，并保留修改前的版本记录。"
            case .independentVersion: "单独保存一份新版本副本，原文件夹内容保持不变。"
            }
        }
    }

    static let dirtyFolderWarning = "原文件夹里有手动改动。请先处理这些改动，或保存为独立新版本。"
    static let divergedFolderWarning = "原文件夹在运行期间有新变化，需要同步最新内容并复查。"

    static func warnings(for status: DeliveryStatusWire) -> [String] {
        var warnings: [String] = []
        if !status.worktreeClean { warnings.append(dirtyFolderWarning) }
        if !status.canFastForward {
            if status.headDiverged {
                warnings.append(divergedFolderWarning)
            } else if status.worktreeClean {
                warnings.append("当前无法直接更新原文件夹，可以选择保存为独立新版本。")
            }
        }
        return warnings
    }
}
