import QiaoKit
import SwiftUI

private struct NodeAnchorKey: PreferenceKey {
    static let defaultValue: [String: Anchor<CGRect>] = [:]
    static func reduce(value: inout [String: Anchor<CGRect>], nextValue: () -> [String: Anchor<CGRect>]) {
        value.merge(nextValue()) { $1 }
    }
}

/// The run as a vertical spine: the baseline at the top, parallel work side by side,
/// and the merge gate at the bottom. Adapts smoothly when the detail panel opens so
/// nodes are never clipped or occluded, and dismisses the panel when clicking empty canvas.
struct FlowView: View {
    @Bindable var store: WorkbenchStore
    @Bindable var ui: UIState
    let snapshot: SnapshotWire

    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    private let rowGap: CGFloat = 38

    private struct CanvasMetrics {
        let margin: CGFloat
        let gutter: CGFloat
        let symmetricGutter: Bool
        let tileWidth: CGFloat
        let tileSpacing: CGFloat
        let rowWidth: CGFloat
    }

    private func computeMetrics(viewportWidth: CGFloat, widestRowCount: Int) -> CanvasMetrics {
        let count = CGFloat(max(1, widestRowCount))
        let isCompact = viewportWidth < 720
        let margin: CGFloat = isCompact ? 18 : 28
        let tileSpacing: CGFloat = isCompact ? 12 : 16
        let gutter: CGFloat = isCompact ? 50 : 68
        let inner = max(320, viewportWidth - margin * 2)

        // Check if symmetric gutter (pure visual centering relative to whole canvas) fits comfortably
        let idealSymmetricNeeded = count * 256 + (count - 1) * tileSpacing + gutter * 2
        if inner >= idealSymmetricNeeded {
            return CanvasMetrics(
                margin: margin,
                gutter: gutter,
                symmetricGutter: true,
                tileWidth: 260,
                tileSpacing: tileSpacing,
                rowWidth: inner
            )
        }

        // Otherwise reserve gutter only on the leading side so no right-side space is wasted
        let availableForTiles = inner - gutter - 8 - (count - 1) * tileSpacing
        let fittedTile = floor(availableForTiles / count)
        let clampedTile = min(260, max(192, fittedTile))
        let totalNeeded = gutter + 8 + count * clampedTile + (count - 1) * tileSpacing

        return CanvasMetrics(
            margin: margin,
            gutter: gutter,
            symmetricGutter: false,
            tileWidth: clampedTile,
            tileSpacing: tileSpacing,
            rowWidth: max(inner, totalNeeded)
        )
    }

    var body: some View {
        let layout = DAGLayoutEngine.compute(tasks: snapshot.tasks, edges: snapshot.edges)
        let affected = reviseAffected
        let specs = edgeSpecs(layout, affected: affected)
        let animate = !reduceMotion && specs.contains { $0.tone == .active || $0.tone == .affected }
        let widestCount = max(1, layout.columns.map(\.count).max() ?? 1)

        GeometryReader { proxy in
            let metrics = computeMetrics(viewportWidth: proxy.size.width, widestRowCount: widestCount)

            ScrollView([.vertical, .horizontal]) {
                ZStack(alignment: .top) {
                    // Full-bleed blank canvas hit layer: single click anywhere outside a card dismisses the panel
                    Color.clear
                        .contentShape(Rectangle())
                        .onTapGesture {
                            withAnimation(.snappy(duration: 0.22, extraBounce: 0)) {
                                ui.dismissInspector(in: store)
                            }
                        }

                    VStack(spacing: rowGap) {
                        if let project = snapshot.project {
                            stageRow("基线", metrics: metrics) {
                                PierPill(project: project)
                                    .anchorPreference(key: NodeAnchorKey.self, value: .bounds) { ["pier": $0] }
                            }
                        }

                        ForEach(Array(layout.columns.enumerated()), id: \.offset) { index, nodes in
                            stageRow(rowLabel(nodes, index: index, total: layout.columns.count), metrics: metrics) {
                                ForEach(nodes) { node in
                                    nodeView(node, affected: affected, tileWidth: metrics.tileWidth)
                                        .anchorPreference(key: NodeAnchorKey.self, value: .bounds) { [node.id: $0] }
                                }
                            }
                        }

                        if let project = snapshot.project {
                            stageRow("合入", metrics: metrics) {
                                GatePill(project: project, phase: gatePhase)
                                    .anchorPreference(key: NodeAnchorKey.self, value: .bounds) { ["gate": $0] }
                            }
                        }
                    }
                    .padding(.horizontal, metrics.margin)
                    .padding(.top, 18)
                    .padding(.bottom, 132)
                    .backgroundPreferenceValue(NodeAnchorKey.self) { anchors in
                        GeometryReader { geometry in
                            EdgeLayer(segments: resolve(specs, anchors: anchors, in: geometry), animate: animate)
                        }
                    }
                }
                .frame(minWidth: proxy.size.width, minHeight: proxy.size.height, alignment: .top)
            }
            .scrollIndicators(.automatic)
        }
        .background {
            GridDots()
                .mask(LinearGradient(colors: [.clear, .black], startPoint: .top, endPoint: UnitPoint(x: 0.5, y: 0.18)))
        }
    }

    // MARK: Rows

    @ViewBuilder
    private func stageRow<Content: View>(
        _ label: String,
        metrics: CanvasMetrics,
        @ViewBuilder content: () -> Content
    ) -> some View {
        if metrics.symmetricGutter {
            ZStack(alignment: .leading) {
                HStack(spacing: metrics.tileSpacing) {
                    content()
                }
                .padding(.horizontal, metrics.gutter)
                .frame(maxWidth: .infinity)
                .allowsHitTesting(true)

                Text(label)
                    .font(.system(size: 11, weight: .medium))
                    .foregroundStyle(.tertiary)
                    .frame(width: metrics.gutter, alignment: .leading)
                    .allowsHitTesting(false)
            }
            .frame(width: metrics.rowWidth)
        } else {
            HStack(alignment: .center, spacing: 8) {
                Text(label)
                    .font(.system(size: 11, weight: .medium))
                    .foregroundStyle(.tertiary)
                    .frame(width: metrics.gutter, alignment: .leading)
                    .allowsHitTesting(false)

                HStack(spacing: metrics.tileSpacing) {
                    content()
                }
                .frame(maxWidth: .infinity, alignment: .center)
            }
            .frame(width: metrics.rowWidth)
        }
    }

    private func rowLabel(_ nodes: [DAGLayoutNode], index: Int, total: Int) -> String {
        var agents: [String] = []
        var placeholder = false
        for node in nodes {
            switch node.kind {
            case .task(let task): agents.append(task.agent)
            case .dispatchPlaceholder: placeholder = true
            }
        }
        if placeholder && agents.isEmpty { return "派发" }
        guard !agents.isEmpty else { return "" }
        if agents.allSatisfy({ $0 == "codex" || $0 == "claude" }) {
            return agents.count > 1 ? "并行编码" : "编码"
        }
        if agents.allSatisfy({ $0 == "integrator" }) { return "集成" }
        if agents.allSatisfy({ !["codex", "claude", "integrator"].contains($0) }) {
            if snapshot.edges.isEmpty { return "收件箱" }
            if index == 0 { return "规划" }
            if index == total - 1 { return "汇报" }
        }
        return ""
    }

    @ViewBuilder
    private func nodeView(_ node: DAGLayoutNode, affected: Set<Int64>, tileWidth: CGFloat) -> some View {
        switch node.kind {
        case .task(let task):
            TaskTile(
                task: task,
                attempt: store.attemptCount(for: task.id),
                isSelected: store.selectedTaskID == task.id && ui.isShowingInspector,
                isAffected: affected.contains(task.id),
                lastChange: store.lastChange(for: task.id),
                mcpOnline: store.sessions.contains { $0.agent == task.agent },
                width: tileWidth
            )
            .onTapGesture {
                withAnimation(.snappy(duration: 0.22, extraBounce: 0)) {
                    ui.selectAgent(task.id, in: store)
                }
            }
            .contextMenu { tileMenu(task) }

        case .dispatchPlaceholder(_, let hint):
            DispatchSlotTile(hint: hint, width: tileWidth)
        }
    }

    @ViewBuilder
    private func tileMenu(_ task: TaskWire) -> some View {
        if case .gitChange(let change) = ParsedTaskResult.parse(raw: task.result, agent: task.agent, status: task.status) {
            Button("复制提交号") { Platform.copy(change.commit) }
            Button("在访达中显示工作树") { Platform.reveal(change.worktree) }
            Button("在终端中打开工作树") { Platform.openTerminal(at: change.worktree) }
            Divider()
        }
        Button("复制任务指令") { Platform.copy(task.instruction) }
    }

    // MARK: Edges

    private var reviseAffected: Set<Int64> {
        guard let id = ui.revisePreviewTaskID else { return [] }
        return DAGLayoutEngine.affectedDescendants(of: id, edges: snapshot.edges)
    }

    private var gatePhase: GatePill.Phase {
        if let approval = snapshot.approval { return .merged(approval.commit) }
        if snapshot.status == "completed" { return .ready }
        return .waiting
    }

    private func edgeSpecs(_ layout: DAGLayoutResult, affected: Set<Int64>) -> [EdgeSpec] {
        let status = Dictionary(uniqueKeysWithValues: snapshot.tasks.map { ("task-\($0.id)", $0.status) })
        func taskID(_ nodeID: String) -> Int64? {
            nodeID.hasPrefix("task-") ? Int64(nodeID.dropFirst(5)) : nil
        }

        var specs: [EdgeSpec] = []
        var hasOutgoing = Set<String>()

        for edge in layout.edges where !edge.isTransitive {
            hasOutgoing.insert(edge.fromNodeID)
            let from = status[edge.fromNodeID]
            let to = status[edge.toNodeID]
            let tone: EdgeSpec.Tone
            if let a = taskID(edge.fromNodeID), let b = taskID(edge.toNodeID), affected.contains(a), affected.contains(b) {
                tone = .affected
            } else if edge.isPlaceholder {
                tone = .pending
            } else if from == "completed" && to == "claimed" {
                tone = .active
            } else if from == "completed" {
                tone = .done
            } else {
                tone = .pending
            }
            specs.append(EdgeSpec(id: edge.id, from: edge.fromNodeID, to: edge.toNodeID, tone: tone))
        }

        guard snapshot.project != nil else { return specs }

        for node in layout.columns.first ?? [] {
            let tone: EdgeSpec.Tone = status[node.id] == "claimed" ? .active : .done
            specs.append(EdgeSpec(id: "pier-\(node.id)", from: "pier", to: node.id, tone: tone))
        }
        for node in layout.columns.flatMap({ $0 }) where !hasOutgoing.contains(node.id) {
            let tone: EdgeSpec.Tone
            if snapshot.approval != nil {
                tone = .success
            } else if status[node.id] == "completed" {
                tone = .done
            } else {
                tone = .pending
            }
            specs.append(EdgeSpec(id: "gate-\(node.id)", from: node.id, to: "gate", tone: tone))
        }
        return specs
    }

    private func resolve(_ specs: [EdgeSpec], anchors: [String: Anchor<CGRect>], in geometry: GeometryProxy) -> [EdgeSegment] {
        specs.compactMap { spec in
            guard let a = anchors[spec.from], let b = anchors[spec.to] else { return nil }
            let from = geometry[a]
            let to = geometry[b]
            return EdgeSegment(
                id: spec.id,
                start: CGPoint(x: from.midX, y: from.maxY + 1),
                end: CGPoint(x: to.midX, y: to.minY - 5),
                tone: spec.tone
            )
        }
    }
}

struct EdgeSpec: Identifiable {
    enum Tone { case done, active, pending, affected, success }
    let id: String
    let from: String
    let to: String
    let tone: Tone
}

private struct EdgeSegment: Identifiable {
    let id: String
    let start: CGPoint
    let end: CGPoint
    let tone: EdgeSpec.Tone
}

private struct EdgeLayer: View {
    let segments: [EdgeSegment]
    let animate: Bool

    var body: some View {
        TimelineView(.animation(minimumInterval: 1.0 / 30.0, paused: !animate)) { timeline in
            let phase = animate ? CGFloat(timeline.date.timeIntervalSinceReferenceDate.truncatingRemainder(dividingBy: 60)) * -16 : 0
            Canvas { context, _ in
                for segment in segments {
                    let dy = max(16, (segment.end.y - segment.start.y) * 0.55)
                    var path = Path()
                    path.move(to: segment.start)
                    path.addCurve(
                        to: segment.end,
                        control1: CGPoint(x: segment.start.x, y: segment.start.y + dy),
                        control2: CGPoint(x: segment.end.x, y: segment.end.y - dy)
                    )
                    let (color, style) = appearance(segment.tone, phase: phase)
                    context.stroke(path, with: .color(color), style: style)

                    let cap = CGRect(x: segment.end.x - 2.5, y: segment.end.y - 2.5, width: 5, height: 5)
                    context.fill(Path(ellipseIn: cap), with: .color(color))
                }
            }
        }
        .allowsHitTesting(false)
    }

    private func appearance(_ tone: EdgeSpec.Tone, phase: CGFloat) -> (Color, StrokeStyle) {
        switch tone {
        case .done:
            return (Color.secondary.opacity(0.45), StrokeStyle(lineWidth: 1.25, lineCap: .round))
        case .success:
            return (Color.green.opacity(0.75), StrokeStyle(lineWidth: 1.5, lineCap: .round))
        case .active:
            return (Color.accentColor, StrokeStyle(lineWidth: 1.6, lineCap: .round, dash: [6, 5], dashPhase: phase))
        case .pending:
            return (Color.secondary.opacity(0.3), StrokeStyle(lineWidth: 1, lineCap: .round, dash: [2, 4]))
        case .affected:
            return (Color.orange, StrokeStyle(lineWidth: 1.6, lineCap: .round, dash: [5, 4], dashPhase: phase))
        }
    }
}

// MARK: - Tiles

private struct TaskTile: View {
    let task: TaskWire
    let attempt: Int
    let isSelected: Bool
    let isAffected: Bool
    let lastChange: Date?
    let mcpOnline: Bool
    let width: CGFloat

    @State private var hovering = false

    var body: some View {
        let shape = RoundedRectangle(cornerRadius: 13, style: .continuous)

        VStack(alignment: .leading, spacing: 9) {
            HStack(spacing: 10) {
                RoleGlyph(agent: task.agent, size: 28)
                VStack(alignment: .leading, spacing: 1) {
                    Text(NodeNaming.title(for: task))
                        .font(.system(size: 13, weight: .semibold))
                        .lineLimit(1)
                    Text(meta)
                        .font(.system(size: 11))
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                }
                Spacer(minLength: 4)
                StatusGlyph(status: task.status, size: 15)
            }

            Text(NodeNaming.detail(for: task))
                .font(.system(size: 12))
                .foregroundStyle(.secondary)
                .lineLimit(2, reservesSpace: true)
                .lineSpacing(1.5)

            footer
                .frame(height: 18)
        }
        .padding(12)
        .frame(width: width, alignment: .leading)
        .background(Palette.tile, in: shape)
        .overlay {
            shape.strokeBorder(borderColor, style: borderStyle)
        }
        .shadow(color: .black.opacity(hovering ? 0.10 : 0.045), radius: hovering ? 10 : 2.5, y: hovering ? 4 : 1)
        .offset(y: hovering ? -1 : 0)
        .animation(.snappy(duration: 0.18), value: hovering)
        .animation(.snappy(duration: 0.18), value: isSelected)
        .onHover { hovering = $0 }
        .contentShape(shape)
        .accessibilityElement(children: .combine)
        .accessibilityAddTraits(isSelected ? [.isButton, .isSelected] : .isButton)
    }

    private var meta: String {
        var parts = [RoleStyle.name(task.agent)]
        if attempt > 1 { parts.append("第 \(attempt) 次") }
        if let lastChange, ["claimed", "completed", "failed"].contains(task.status) {
            parts.append(TimeFormat.relative(lastChange))
        }
        return parts.joined(separator: " · ")
    }

    @ViewBuilder
    private var footer: some View {
        let result = ParsedTaskResult.parse(raw: task.result, agent: task.agent, status: task.status)
        HStack(spacing: 8) {
            switch (task.status, result) {
            case ("completed", .gitChange(let change)):
                CommitChip(commit: change.commit)
                if task.isIntegrator {
                    Label("测试通过", systemImage: "checkmark")
                        .font(.system(size: 11, weight: .medium))
                        .foregroundStyle(.green)
                        .labelStyle(CompactLabelStyle())
                } else if let stat = DiffStat.parse(change.diffstat) {
                    DiffStatLabel(insertions: stat.insertions, deletions: stat.deletions)
                }
            case ("completed", .dispatchPlan(let plan)):
                HStack(spacing: 3) {
                    ForEach(Array(plan.tasks.enumerated()), id: \.offset) { _, item in
                        RoleGlyph(agent: item.agent, size: 18)
                    }
                }
                Text("已派发 \(plan.tasks.count) 项")
                    .font(.system(size: 11))
                    .foregroundStyle(.secondary)
            case ("completed", _):
                Text("已交付")
                    .font(.system(size: 11))
                    .foregroundStyle(.tertiary)
            case ("claimed", _):
                Text(task.adapterKind == "mcp" ? "代理正在处理…" : "正在编写…")
                    .font(.system(size: 11, weight: .medium))
                    .foregroundStyle(.tint)
            case ("failed", _):
                Label("需要处理", systemImage: "exclamationmark.triangle.fill")
                    .font(.system(size: 11, weight: .medium))
                    .foregroundStyle(.red)
                    .labelStyle(CompactLabelStyle())
            case ("queued", _) where task.adapterKind == "mcp":
                Circle()
                    .fill(mcpOnline ? Color.green : Color.orange)
                    .frame(width: 6, height: 6)
                Text(mcpOnline ? "代理在线" : "等待代理连接")
                    .font(.system(size: 11))
                    .foregroundStyle(.secondary)
            case ("blocked", _):
                Text("已暂停")
                    .font(.system(size: 11))
                    .foregroundStyle(.tertiary)
            default:
                Text("等待上游")
                    .font(.system(size: 11))
                    .foregroundStyle(.tertiary)
            }
            Spacer(minLength: 0)
        }
    }

    private var borderColor: Color {
        if isAffected { return .orange }
        if isSelected { return .accentColor }
        return Palette.tileStroke
    }

    private var borderStyle: StrokeStyle {
        if isAffected { return StrokeStyle(lineWidth: 1.5, dash: [5, 3]) }
        return StrokeStyle(lineWidth: isSelected ? 2 : 0.5)
    }
}

private struct DispatchSlotTile: View {
    let hint: String
    let width: CGFloat

    var body: some View {
        let parsed = NodeNaming.dispatchHint(hint)
        let shape = RoundedRectangle(cornerRadius: 13, style: .continuous)

        VStack(alignment: .leading, spacing: 9) {
            HStack(spacing: 10) {
                Image(systemName: "square.stack.3d.down.right")
                    .font(.system(size: 12, weight: .semibold))
                    .foregroundStyle(.secondary)
                    .frame(width: 28, height: 28)
                    .background(Palette.well, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                VStack(alignment: .leading, spacing: 1) {
                    Text("等待派发")
                        .font(.system(size: 13, weight: .semibold))
                    Text("由规划决定")
                        .font(.system(size: 11))
                        .foregroundStyle(.secondary)
                }
                Spacer()
            }
            Text(parsed.range.isEmpty ? "规划完成后，这里会出现具体的编码任务。" : "规划完成后，将在这里生成 \(parsed.range) 项编码任务。")
                .font(.system(size: 12))
                .foregroundStyle(.secondary)
                .lineLimit(2, reservesSpace: true)
            HStack(spacing: 4) {
                ForEach(parsed.roles, id: \.self) { role in
                    RoleGlyph(agent: role, size: 18)
                }
                Text(parsed.roles.map(RoleStyle.name).joined(separator: "、"))
                    .font(.system(size: 11))
                    .foregroundStyle(.tertiary)
                    .padding(.leading, 2)
                Spacer()
            }
            .frame(height: 18)
        }
        .padding(12)
        .frame(width: width, alignment: .leading)
        .overlay {
            shape.strokeBorder(Color.secondary.opacity(0.35), style: StrokeStyle(lineWidth: 1, dash: [4, 4]))
        }
    }
}

private struct PierPill: View {
    let project: ProjectWire

    var body: some View {
        HStack(spacing: 7) {
            Image(systemName: "arrow.triangle.branch")
                .foregroundStyle(.secondary)
            Text(project.displayBranch)
                .fontWeight(.semibold)
            Text(project.shortBase)
                .font(.system(size: 11, design: .monospaced))
                .foregroundStyle(.secondary)
                .help(project.base)
        }
        .font(.system(size: 12))
        .padding(.horizontal, 14)
        .padding(.vertical, 7)
        .background(Palette.well, in: Capsule())
    }
}

private struct GatePill: View {
    enum Phase: Equatable {
        case waiting
        case ready
        case merged(String)
    }

    let project: ProjectWire
    let phase: Phase

    var body: some View {
        HStack(spacing: 7) {
            Image(systemName: symbol)
                .foregroundStyle(tint)
            Text(title)
                .fontWeight(.semibold)
            Text(subtitle)
                .font(.system(size: 11, design: .monospaced))
                .foregroundStyle(.secondary)
        }
        .font(.system(size: 12))
        .padding(.horizontal, 14)
        .padding(.vertical, 7)
        .background(background, in: Capsule())
        .overlay {
            if phase == .ready {
                Capsule().strokeBorder(Color.accentColor.opacity(0.55), style: StrokeStyle(lineWidth: 1, dash: [4, 3]))
            }
        }
    }

    private var symbol: String {
        if case .merged = phase { return "checkmark.seal.fill" }
        return "arrow.triangle.merge"
    }

    private var tint: Color {
        switch phase {
        case .merged: return .green
        case .ready: return .accentColor
        case .waiting: return .secondary
        }
    }

    private var title: String {
        switch phase {
        case .merged: return "已合入 \(project.displayBranch)"
        case .ready: return "等你批准合入 \(project.displayBranch)"
        case .waiting: return project.displayBranch
        }
    }

    private var subtitle: String {
        switch phase {
        case .merged(let commit): return String(commit.prefix(7))
        case .ready: return ""
        case .waiting: return "未就绪"
        }
    }

    private var background: Color {
        switch phase {
        case .merged: return Color.green.opacity(0.12)
        case .ready: return Color.accentColor.opacity(0.08)
        case .waiting: return Palette.well
        }
    }
}
