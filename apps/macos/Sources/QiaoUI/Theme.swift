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

// MARK: - Design Tokens
//
// One scale per dimension. New code should reach for these instead of literals so that
// neighbouring surfaces share the same rhythm.

enum Typo {
    /// Point sizes aligned with the macOS text styles (body = 13).
    enum Size {
        static let micro: CGFloat = 9      // disclosure chevrons
        static let caption2: CGFloat = 10
        static let caption: CGFloat = 11
        static let callout: CGFloat = 12
        static let body: CGFloat = 13
        static let title: CGFloat = 15
        static let display: CGFloat = 22
    }

    static let display = Font.system(size: Size.display, weight: .semibold)
    static let title = Font.system(size: Size.title, weight: .semibold)
    static let body = Font.system(size: Size.body)
    static let bodyEmphasis = Font.system(size: Size.body, weight: .medium)
    static let callout = Font.system(size: Size.callout)
    static let caption = Font.system(size: Size.caption)
    static let sectionHeader = Font.system(size: Size.caption, weight: .medium)
    static let mono = Font.system(size: Size.caption, design: .monospaced)
}

enum Space {
    static let xs: CGFloat = 4
    static let s: CGFloat = 8
    static let m: CGFloat = 12
    static let l: CGFloat = 16
    static let xl: CGFloat = 24
    static let xxl: CGFloat = 32
}

enum Radius {
    static let control: CGFloat = 6
    static let row: CGFloat = 8
    static let card: CGFloat = 12
    static let panel: CGFloat = 16
    static let floating: CGFloat = 22
}

enum Tint {
    /// Background wash behind a tinted label or callout.
    static let subtle: Double = 0.08
    /// Filled chip / glyph plate.
    static let fill: Double = 0.14
}

// MARK: - Roles

enum RoleStyle {
    static func tint(_ agent: String) -> Color {
        switch agent {
        case "agy", "agy-cli", "agy-app": return .indigo
        case "claude", "claude-desktop", "claude-app": return .orange
        case "codex", "codex-mcp", "codex-app": return .teal
        case "cursor", "cursor-cli": return .cyan
        case "gemini-cli": return .blue
        case "opencode": return .mint
        case "deepseek-harness": return .blue
        case "hermes": return .purple
        case "grok": return .gray
        case "pi": return .pink
        case "deveco-code": return .green
        case "integrator": return .green
        default: return .gray
        }
    }

    static func symbol(_ agent: String) -> String {
        switch agent {
        case "agy", "agy-cli": return "sparkle"
        case "claude": return "chevron.left.forwardslash.chevron.right"
        case "agy-app", "codex-app", "claude-app", "claude-desktop": return "desktopcomputer"
        case "codex": return "terminal"
        case "codex-mcp": return "cable.connector"
        case "cursor": return "cursorarrow.rays"
        case "cursor-cli": return "terminal"
        case "gemini-cli": return "sparkles"
        case "opencode": return "curlybraces"
        case "deepseek-harness": return "cpu"
        case "hermes": return "bolt.horizontal.circle"
        case "grok": return "slash.circle"
        case "pi": return "command"
        case "deveco-code": return "square.stack.3d.up"
        case "integrator": return "arrow.triangle.merge"
        case "aider": return "wrench.adjustable"
        default: return "person.crop.circle"
        }
    }

    static func name(_ agent: String) -> String {
        switch agent {
        case "agy-cli": return "AGY CLI"
        case "agy-app": return "AGY 桌面"
        case "codex-app": return "Codex 桌面"
        case "claude-app": return "Claude 桌面"
        case "agy": return "AGY"
        case "claude": return "Claude"
        case "claude-desktop": return "Claude Desktop"
        case "codex": return "Codex"
        case "codex-mcp": return "Codex MCP"
        case "cursor": return "Cursor"
        case "cursor-cli": return "Cursor CLI"
        case "gemini-cli": return "Gemini CLI"
        case "opencode": return "OpenCode"
        case "deepseek-harness": return "DeepSeek Harness"
        case "hermes": return "Hermes Agent"
        case "grok": return "Grok Build"
        case "pi": return "Pi"
        case "deveco-code": return "DevEco Code"
        case "integrator": return "集成器"
        case "aider": return "Aider"
        default: return agent
        }
    }

    static func kind(_ adapter: String) -> String {
        switch adapter {
        case "native": return "本机 CLI"
        case "mcp": return "MCP 代理"
        case "mcp_host": return "MCP 宿主"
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

// MARK: - Run Indicator
//
// One mapping from run state to colour and shape, shared by the sidebar, run header and
// menu bar so the same run never reads "running" in one place and "stopped" in another.

struct RunIndicator: Equatable {
    enum Kind: Equatable {
        case running
        case attention
        case failed
        case done
        case idle
    }

    let kind: Kind
    /// Short label for a capsule. Only attention states carry one; calm states stay a dot.
    let label: String?
    let help: String

    var tint: Color {
        switch kind {
        case .running: .accentColor
        case .attention: .orange
        case .failed: .red
        // Calm states stay grey so colour is reserved for "look here".
        case .done: Color.secondary.opacity(0.45)
        case .idle: Color.secondary.opacity(0.2)
        }
    }

    /// Most urgent first, so the capsule always names the thing that blocks progress.
    private static let severity: [RunAttentionReason] = [.awaitingQuestion, .failed, .interrupted, .awaitingModel, .waitingMCP, .approval]

    static func of(_ run: RunRecord, extra: [RunAttentionReason] = []) -> RunIndicator {
        let present = Set(run.attentionReasons + extra)
        let reasons = severity.filter(present.contains)
        if let first = reasons.first {
            let suffix = reasons.count > 1 ? " +\(reasons.count - 1)" : ""
            let isError = first == .failed
            return RunIndicator(kind: isError ? .failed : .attention, label: first.rawValue + suffix,
                                help: reasons.map(\.rawValue).joined(separator: "、"))
        }
        if run.isApproved { return RunIndicator(kind: .done, label: nil, help: "已合入") }
        switch run.lastKnownStatus {
        case "running":
            return RunIndicator(kind: .running, label: nil, help: "运行中")
        case "completed":
            return RunIndicator(kind: .done, label: nil, help: "已完成")
        case "cancelled":
            return RunIndicator(kind: .idle, label: nil, help: "已取消")
        default:
            return RunIndicator(kind: .idle, label: nil, help: "等待中")
        }
    }
}

/// A fixed-width leading status slot so every sidebar title starts on the same x.
struct StatusDot: View {
    let indicator: RunIndicator
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @AppStorage("io.qiao.reduceFlowMotion") private var appReduceMotion = false
    @State private var pulse = false

    var body: some View {
        ZStack {
            if indicator.kind == .running && !reduceMotion && !appReduceMotion {
                Circle()
                    .fill(indicator.tint.opacity(0.35))
                    .frame(width: 6, height: 6)
                    .scaleEffect(pulse ? 2.0 : 1.0)
                    .opacity(pulse ? 0 : 1)
                    .animation(.easeOut(duration: 1.4).repeatForever(autoreverses: false), value: pulse)
                    .onAppear { pulse = true }
            }
            Circle()
                .fill(indicator.tint)
                .frame(width: 6, height: 6)
        }
        .frame(width: 8, height: 8)
        .help(indicator.help)
        .accessibilityLabel(indicator.help)
    }
}

extension WorkbenchStore {
    /// The run still has local work, but its background driver stopped unexpectedly. Every
    /// "in progress" signal for driver-owned tasks must yield to this.
    var isDriverHalted: Bool {
        guard let snapshot, snapshot.approval == nil,
              ["pending", "running", "failed"].contains(snapshot.status) else { return false }
        return ["failed", "interrupted"].contains(driverStatus?.state ?? "")
    }

    /// Native and integrator tasks only advance while the driver is alive; MCP tasks do not.
    func isStalledByDriver(_ task: TaskWire) -> Bool {
        isDriverHalted && task.status == "claimed" && (task.isLocalAgent || task.isIntegrator)
    }

    /// Live driver state for the selected run, folded into the persisted sidebar reasons.
    func liveAttention(for run: RunRecord) -> [RunAttentionReason] {
        guard run.id == selectedRunID, isDriverHalted else { return [] }
        return driverStatus?.state == "failed" ? [.failed] : [.interrupted]
    }
}

// MARK: - Naming

enum NodeNaming {
    static let known: [String: String] = [
        "plan": "规划", "frontend": "前端", "backend": "后端", "test": "集成测试",
        "check": "集成校验", "report": "汇报", "code": "编码", "review": "审查",
        "ui": "界面", "api": "接口", "auto": "自主规划"
    ]

    @MainActor
    static func title(for task: TaskWire, cached parsed: ParsedTaskInstruction? = nil) -> String {
        let resolved = parsed ?? ParsedTaskInstruction.parse(task.instruction)
        if let slug = task.nodeKey ?? resolved.nodeSlug {
            if let followUp = slug.wholeMatch(of: /(?:reply|turn|followup)-([1-9][0-9]*)/) {
                return "第 \(followUp.1) 轮追问"
            }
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
            return integrationSummary(DiffStat.parse(change.diffstat))
        case ("completed", let parsedResult), ("failed", let parsedResult):
            if let brief = parsedResult.briefSummary { return humanize(brief) }
        case ("blocked", let parsedResult):
            if let brief = parsedResult.briefSummary { return humanize(brief) }
        default:
            break
        }
        return (parsed ?? ParsedTaskInstruction.parse(task.instruction)).displaySubtitle
    }

    static func integrationSummary(_ stat: DiffStat?) -> String {
        guard let stat else { return "合并后的候选提交" }
        return "合并后的候选提交，共修改 \(stat.files) 个文件"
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

    static func minute(_ date: Date) -> String {
        date.formatted(.verbatim("\(hour: .twoDigits(clock: .twentyFourHour, hourCycle: .zeroBased)):\(minute: .twoDigits)",
                                 timeZone: .autoupdatingCurrent, calendar: .autoupdatingCurrent))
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
            .background(tint.opacity(Tint.fill),
                        in: RoundedRectangle(cornerRadius: size * 0.28, style: .continuous))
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
            .background(Palette.well, in: RoundedRectangle(cornerRadius: Radius.control, style: .continuous))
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
        .background(tint.opacity(0.08), in: RoundedRectangle(cornerRadius: Radius.card, style: .continuous))
    }
}

struct ProgressStrip: View {
    let tasks: [TaskWire]
    /// When the driver has stopped, in-flight segments turn orange instead of pretending to move.
    var halted = false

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
        case "claimed": return halted ? .orange : .accentColor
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
