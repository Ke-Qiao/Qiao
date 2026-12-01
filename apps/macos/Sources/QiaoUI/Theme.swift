import AppKit
import QiaoKit
import SwiftUI

// MARK: - Palette
//
// A quiet, paper-like ground with slightly lifted tiles. In dark mode the tile is
// lighter than the canvas, so nodes read as raised rather than recessed.

enum Palette {
    static func dynamic(light: NSColor, dark: NSColor) -> Color {
        Color(nsColor: NSColor(name: nil) { appearance in
            appearance.bestMatch(from: [.aqua, .darkAqua]) == .darkAqua ? dark : light
        })
    }

    static let canvas = dynamic(light: NSColor(white: 0.962, alpha: 1), dark: NSColor(white: 0.118, alpha: 1))
    static let inspector = dynamic(light: NSColor(white: 0.982, alpha: 1), dark: NSColor(white: 0.142, alpha: 1))
    static let tile = dynamic(light: .white, dark: NSColor(white: 0.175, alpha: 1))
    static let tileStroke = dynamic(light: NSColor(white: 0, alpha: 0.07), dark: NSColor(white: 1, alpha: 0.07))
    static let well = dynamic(light: NSColor(white: 0, alpha: 0.04), dark: NSColor(white: 1, alpha: 0.055))
    static let sidebarSelection = dynamic(light: NSColor(white: 0, alpha: 0.078), dark: NSColor(white: 1, alpha: 0.105))
    static let sidebarHover = dynamic(light: NSColor(white: 0, alpha: 0.038), dark: NSColor(white: 1, alpha: 0.048))
    static let gridDot = dynamic(light: NSColor(white: 0, alpha: 0.08), dark: NSColor(white: 1, alpha: 0.055))
    static let hairline = dynamic(light: NSColor(white: 0, alpha: 0.12), dark: NSColor(white: 1, alpha: 0.12))
    static let added = dynamic(
        light: NSColor(srgbRed: 0.16, green: 0.62, blue: 0.30, alpha: 0.11),
        dark: NSColor(srgbRed: 0.25, green: 0.75, blue: 0.40, alpha: 0.15)
    )
    static let removed = dynamic(
        light: NSColor(srgbRed: 0.86, green: 0.22, blue: 0.20, alpha: 0.09),
        dark: NSColor(srgbRed: 0.95, green: 0.35, blue: 0.32, alpha: 0.15)
    )
}

// MARK: - Roles

enum RoleStyle {
    static func tint(_ agent: String) -> Color {
        switch agent {
        case "agy", "agy-cli": return .indigo
        case "claude": return .orange
        case "codex": return .teal
        case "integrator": return .green
        default: return .gray
        }
    }

    static func symbol(_ agent: String) -> String {
        switch agent {
        case "agy", "agy-cli": return "sparkle"
        case "claude": return "chevron.left.forwardslash.chevron.right"
        case "codex": return "terminal"
        case "integrator": return "arrow.triangle.merge"
        case "aider": return "wrench.adjustable"
        default: return "person.crop.circle"
        }
    }

    static func name(_ agent: String) -> String {
        switch agent {
        case "agy-cli": return "AGY CLI"
        case "agy": return "AGY"
        case "claude": return "Claude"
        case "codex": return "Codex"
        case "integrator": return "集成器"
        case "aider": return "Aider"
        default: return agent
        }
    }

    static func kind(_ adapter: String) -> String {
        switch adapter {
        case "native": return "本机 CLI"
        case "mcp": return "MCP 代理"
        case "builtin": return "内置"
        case "discovery_only": return "仅发现"
        default: return adapter
        }
    }
}

// MARK: - Status

struct StatusStyle {
    let label: String
    let symbol: String
    let tint: Color

    static func of(_ status: String) -> StatusStyle {
        switch status {
        case "queued": StatusStyle(label: "等待中", symbol: "circle.dashed", tint: .secondary)
        case "claimed": StatusStyle(label: "进行中", symbol: "circle.dotted", tint: .accentColor)
        case "completed": StatusStyle(label: "已完成", symbol: "checkmark.circle.fill", tint: .green)
        case "failed": StatusStyle(label: "失败", symbol: "xmark.circle.fill", tint: .red)
        case "blocked": StatusStyle(label: "已阻断", symbol: "minus.circle.fill", tint: .secondary)
        case "abandoned": StatusStyle(label: "已作废", symbol: "arrow.uturn.backward.circle.fill", tint: .orange)
        default: StatusStyle(label: status, symbol: "circle", tint: .secondary)
        }
    }
}

struct RunStatusStyle {
    let label: String
    let tint: Color

    static func of(status: String, approved: Bool) -> RunStatusStyle {
        if approved { return RunStatusStyle(label: "已合入", tint: .green) }
        return switch status {
        case "running": RunStatusStyle(label: "运行中", tint: .accentColor)
        case "pending": RunStatusStyle(label: "等待中", tint: .secondary)
        case "completed": RunStatusStyle(label: "待合入", tint: .orange)
        case "failed": RunStatusStyle(label: "需要处理", tint: .red)
        case "cancelled": RunStatusStyle(label: "已取消", tint: .secondary)
        default: RunStatusStyle(label: "空", tint: .secondary)
        }
    }
}

// MARK: - Naming

enum NodeNaming {
    static let known: [String: String] = [
        "plan": "规划", "frontend": "前端", "backend": "后端", "test": "集成测试",
        "check": "集成校验", "report": "汇报", "code": "编码", "review": "审查",
        "ui": "界面", "api": "接口"
    ]

    @MainActor
    static func title(for task: TaskWire, cached parsed: ParsedTaskInstruction? = nil) -> String {
        let resolved = parsed ?? ParsedTaskInstruction.parse(task.instruction)
        if let slug = resolved.nodeSlug {
            return known[slug] ?? slug.capitalized
        }
        return "\(RoleStyle.name(task.agent)) 子任务"
    }

    /// One calm line describing where a task stands, in the user's language.
    @MainActor
    static func detail(for task: TaskWire, cached parsed: ParsedTaskInstruction? = nil) -> String {
        let result = ParsedTaskResult.parse(raw: task.result, agent: task.agent, status: task.status, role: task.role)
        switch (task.status, result) {
        case ("completed", .gitChange(let change)) where task.isIntegrator:
            if let stat = DiffStat.parse(change.diffstat) {
                return "合并后的候选提交，共修改 \(stat.files) 个文件"
            }
            return "合并后的候选提交"
        case ("completed", let parsedResult), ("failed", let parsedResult):
            if let brief = parsedResult.briefSummary { return humanize(brief) }
        case ("blocked", let parsedResult):
            if let brief = parsedResult.briefSummary { return humanize(brief) }
        default:
            break
        }
        return (parsed ?? ParsedTaskInstruction.parse(task.instruction)).displaySubtitle
    }

    static func humanize(_ text: String) -> String {
        if text == "run cancelled by operator" { return "运行已取消" }
        if text.hasPrefix("upstream task "), text.hasSuffix(" failed") {
            let id = text.dropFirst("upstream task ".count).dropLast(" failed".count)
            return "上游 #\(id) 失败，已暂停"
        }
        return plain(text)
    }

    /// Markdown is for reading surfaces; one-line summaries show plain prose.
    static func plain(_ text: String) -> String {
        let flattened: String
        if let attributed = try? AttributedString(
            markdown: text,
            options: .init(interpretedSyntax: .inlineOnlyPreservingWhitespace)
        ) {
            flattened = String(attributed.characters)
        } else {
            flattened = text
        }
        return flattened
            .components(separatedBy: .newlines)
            .map { $0.trimmingCharacters(in: .whitespaces) }
            .filter { !$0.isEmpty }
            .joined(separator: " ")
    }

    static func dispatchHint(_ hint: String) -> (range: String, roles: [String]) {
        var range = ""
        if let match = hint.range(of: #"[0-9]+–[0-9]+"#, options: .regularExpression) {
            range = String(hint[match])
        }
        var roles: [String] = []
        if let open = hint.firstIndex(of: "["), let close = hint.firstIndex(of: "]"), open < close {
            roles = hint[hint.index(after: open)..<close]
                .split(separator: ",")
                .map { $0.trimmingCharacters(in: .whitespaces) }
        }
        return (range, roles)
    }
}

// MARK: - Parsing Helpers

struct DiffStat: Equatable {
    var files = 0
    var insertions = 0
    var deletions = 0

    static func parse(_ diffstat: String) -> DiffStat? {
        guard let line = diffstat.split(separator: "\n").last(where: { $0.contains("changed") }) else {
            return nil
        }
        var stat = DiffStat()
        for part in line.split(separator: ",") {
            let token = part.trimmingCharacters(in: .whitespaces)
            let value = Int(token.prefix { $0.isNumber }) ?? 0
            if token.contains("file") {
                stat.files = value
            } else if token.contains("insertion") {
                stat.insertions = value
            } else if token.contains("deletion") {
                stat.deletions = value
            }
        }
        return stat
    }
}

enum TestOutcome: Equatable {
    case passed(command: String?)
    case failed(command: String?, reason: String)
    case unknown

    static func parse(_ log: String) -> TestOutcome {
        var command: String?
        if let first = log.split(separator: "\n").first, first.hasPrefix("Command ") {
            let json = first.dropFirst("Command ".count)
            if let data = json.data(using: .utf8),
               let args = try? JSONDecoder().decode([String].self, from: data) {
                command = args.joined(separator: " ")
            }
        }
        for line in log.split(separator: "\n").reversed() {
            let text = line.trimmingCharacters(in: .whitespaces)
            if text.hasPrefix("Exit ") {
                return text.hasSuffix("status: 0") ? .passed(command: command) : .failed(command: command, reason: text)
            }
            if text.hasPrefix("Check stopped") {
                return .failed(command: command, reason: text)
            }
        }
        return .unknown
    }
}

enum TimeFormat {
    nonisolated(unsafe) private static let iso: ISO8601DateFormatter = {
        let formatter = ISO8601DateFormatter()
        formatter.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
        return formatter
    }()

    private static let clockFormatter: DateFormatter = {
        let formatter = DateFormatter()
        formatter.dateFormat = "HH:mm:ss"
        return formatter
    }()

    nonisolated(unsafe) private static let relativeFormatter: RelativeDateTimeFormatter = {
        let formatter = RelativeDateTimeFormatter()
        formatter.locale = Locale(identifier: "zh_Hans")
        formatter.unitsStyle = .short
        return formatter
    }()

    static func date(_ timestamp: String) -> Date? {
        iso.date(from: timestamp)
    }

    static func clock(_ date: Date) -> String {
        clockFormatter.string(from: date)
    }

    static func relative(_ date: Date, now: Date = Date()) -> String {
        if now.timeIntervalSince(date) < 45 { return "刚刚" }
        return relativeFormatter.localizedString(for: date, relativeTo: now)
    }
}

extension String {
    var abbreviatingHome: String {
        (self as NSString).abbreviatingWithTildeInPath
    }
}

extension WorkbenchStore {
    func lastChange(for taskID: Int64) -> Date? {
        events.last { $0.taskID == taskID }.flatMap { TimeFormat.date($0.timestamp) }
    }

    func attemptCount(for taskID: Int64) -> Int {
        max(1, taskAttempts[taskID]?.count ?? 1)
    }

    var userRequest: String? {
        if let derived { return derived.userRequest }
        return snapshot?.tasks.lazy.compactMap { ParsedTaskInstruction.parse($0.instruction).userRequest }.first
    }

    func nodeTitle(for task: TaskWire) -> String {
        NodeNaming.title(for: task, cached: parsedInstruction(for: task))
    }
}

// MARK: - Primitive Components

struct RoleGlyph: View {
    let agent: String
    var size: CGFloat = 24

    var body: some View {
        let tint = RoleStyle.tint(agent)
        Image(systemName: RoleStyle.symbol(agent))
            .font(.system(size: size * 0.44, weight: .semibold))
            .foregroundStyle(tint)
            .frame(width: size, height: size)
            .background(tint.opacity(0.13), in: RoundedRectangle(cornerRadius: size * 0.28, style: .continuous))
            .accessibilityLabel(RoleStyle.name(agent))
    }
}

struct StatusGlyph: View {
    let status: String
    var size: CGFloat = 14

    var body: some View {
        if status == "claimed" {
            ProgressView()
                .controlSize(.small)
                .scaleEffect(size / 16)
                .frame(width: size, height: size)
                .accessibilityLabel("进行中")
        } else {
            let style = StatusStyle.of(status)
            Image(systemName: style.symbol)
                .font(.system(size: size, weight: .medium))
                .foregroundStyle(style.tint)
                .frame(width: size, height: size)
                .accessibilityLabel(style.label)
        }
    }
}

struct StatusPill: View {
    let status: String
    var label: String?

    var body: some View {
        let style = StatusStyle.of(status)
        HStack(spacing: 5) {
            StatusGlyph(status: status, size: 11)
            Text(label ?? style.label)
        }
        .font(.caption.weight(.medium))
        .foregroundStyle(style.tint)
        .padding(.horizontal, 8)
        .padding(.vertical, 3)
        .background(style.tint.opacity(0.12), in: Capsule())
    }
}

struct CommitChip: View {
    let commit: String

    var body: some View {
        Text(String(commit.prefix(7)))
            .font(.system(size: 11, weight: .medium, design: .monospaced))
            .foregroundStyle(.secondary)
            .padding(.horizontal, 6)
            .padding(.vertical, 2)
            .background(Palette.well, in: RoundedRectangle(cornerRadius: 5, style: .continuous))
            .help(commit)
    }
}

struct DiffStatLabel: View {
    let insertions: Int
    let deletions: Int

    var body: some View {
        HStack(spacing: 5) {
            Text("+\(insertions)").foregroundStyle(.green)
            Text("−\(deletions)").foregroundStyle(.red)
        }
        .font(.system(size: 11, weight: .medium, design: .monospaced))
    }
}

struct SectionLabel: View {
    let text: String

    init(_ text: String) {
        self.text = text
    }

    var body: some View {
        Text(text)
            .font(.system(size: 11, weight: .semibold))
            .foregroundStyle(.secondary)
            .frame(maxWidth: .infinity, alignment: .leading)
    }
}

struct Callout<Content: View>: View {
    let tint: Color
    let symbol: String
    @ViewBuilder let content: Content

    var body: some View {
        HStack(alignment: .firstTextBaseline, spacing: 10) {
            Image(systemName: symbol)
                .foregroundStyle(tint)
                .font(.system(size: 13, weight: .semibold))
            VStack(alignment: .leading, spacing: 6) {
                content
            }
            .frame(maxWidth: .infinity, alignment: .leading)
        }
        .padding(12)
        .background(tint.opacity(0.08), in: RoundedRectangle(cornerRadius: 10, style: .continuous))
    }
}

struct ProgressStrip: View {
    let tasks: [TaskWire]

    var body: some View {
        HStack(spacing: 3) {
            ForEach(tasks) { task in
                Capsule()
                    .fill(color(task.status))
                    .frame(height: 4)
            }
        }
        .accessibilityElement()
        .accessibilityLabel("进度")
        .accessibilityValue("\(tasks.filter { $0.status == "completed" }.count) / \(tasks.count)")
    }

    private func color(_ status: String) -> Color {
        switch status {
        case "completed": return .green
        case "claimed": return .accentColor
        case "failed": return .red
        case "blocked": return Color.secondary.opacity(0.35)
        default: return Color.primary.opacity(0.12)
        }
    }
}

struct RichText: View {
    let text: String

    init(_ text: String) {
        self.text = text
    }

    var body: some View {
        if let attributed = try? AttributedString(
            markdown: text,
            options: .init(interpretedSyntax: .inlineOnlyPreservingWhitespace)
        ) {
            Text(attributed)
        } else {
            Text(text)
        }
    }
}

struct GridDots: View {
    var spacing: CGFloat = 22

    var body: some View {
        Canvas { context, size in
            let dot = Path(ellipseIn: CGRect(x: 0, y: 0, width: 1.6, height: 1.6))
            var y: CGFloat = spacing / 2
            while y < size.height {
                var x: CGFloat = spacing / 2
                while x < size.width {
                    context.fill(dot.offsetBy(dx: x, dy: y), with: .color(Palette.gridDot))
                    x += spacing
                }
                y += spacing
            }
        }
        .allowsHitTesting(false)
    }
}

extension View {
    /// Floating chrome that sits above the canvas: a lifted card with a soft, wide shadow.
    func floatingSurface(cornerRadius: CGFloat = 16) -> some View {
        let shape = RoundedRectangle(cornerRadius: cornerRadius, style: .continuous)
        return self
            .background(Palette.tile, in: shape)
            .overlay { shape.strokeBorder(Palette.tileStroke, lineWidth: 0.5) }
            .shadow(color: .black.opacity(0.06), radius: 2, y: 1)
            .shadow(color: .black.opacity(0.10), radius: 24, y: 10)
    }

    func tileSurface(cornerRadius: CGFloat = 12) -> some View {
        let shape = RoundedRectangle(cornerRadius: cornerRadius, style: .continuous)
        return self
            .background(Palette.tile, in: shape)
            .overlay { shape.strokeBorder(Palette.tileStroke, lineWidth: 0.5) }
    }
}
