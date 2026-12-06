import AppKit
import QiaoKit
import SwiftUI

private struct NodeAnchorKey: PreferenceKey {
    static let defaultValue: [String: Anchor<CGRect>] = [:]
    static func reduce(value: inout [String: Anchor<CGRect>], nextValue: () -> [String: Anchor<CGRect>]) {
        value.merge(nextValue()) { $1 }
    }
}

/// Column widths are also used to lay out the bookends, so fit includes long branch names.
struct FlowCanvasMetrics {
    static let inset = Space.l
    let tileWidth: CGFloat
    let isCompact: Bool
    let columnGap: CGFloat
    let pierWidth: CGFloat
    let gateWidth: CGFloat
    let graphWidth: CGFloat
    let scale: CGFloat
    let showsZoomControl: Bool

    init(viewportWidth: CGFloat, stages: Int, hasProject: Bool, fit: Bool) {
        let available = max(0, viewportWidth - 2 * Self.inset)
        let stageCount = CGFloat(stages)
        let gaps = CGFloat(max(0, stages + (hasProject ? 2 : 0) - 1))
        let regularMinimum: CGFloat = 169
        let regularBookends: CGFloat = hasProject ? 84 + 128 : 0
        let roomy = available >= stageCount * regularMinimum + regularBookends + gaps * Space.xl

        // Spend space on two-line task cards first, then on wider bookends and gutters.
        pierWidth = hasProject ? (roomy ? 84 : 76) : 0
        gateWidth = hasProject ? (roomy ? 128 : 112) : 0
        columnGap = roomy ? Space.xl : 20
        let perStage = floor((available - pierWidth - gateWidth - gaps * columnGap) / max(1, stageCount))
        tileWidth = min(roomy ? 240 : regularMinimum, max(152, perStage))
        isCompact = stages > 0 && tileWidth < regularMinimum
        graphWidth = stageCount * tileWidth + gaps * columnGap + pierWidth + gateWidth
        showsZoomControl = graphWidth > available
        scale = fit && graphWidth > available ? available / graphWidth : 1
    }
}

/// A scale effect changes drawing and hit testing. Give the scroll view its scaled size as well.
private struct ScaledGraphLayout: Layout {
    let scale: CGFloat

    func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) -> CGSize {
        let natural = subviews[0].sizeThatFits(.unspecified)
        return CGSize(width: natural.width * scale, height: natural.height * scale)
    }

    func placeSubviews(in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) {
        subviews[0].place(at: bounds.origin, anchor: .topLeading, proposal: .unspecified)
    }
}

/// Badges can make one branch taller. Equal-height slots keep its connector opposite its sibling.
struct FlowBranchLayout: Layout {
    let spacing = Space.m

    func centerY(index: Int, slotHeight: CGFloat) -> CGFloat {
        CGFloat(index) * (slotHeight + spacing) + slotHeight / 2
    }

    func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) -> CGSize {
        let sizes = subviews.map { $0.sizeThatFits(.unspecified) }
        let height = (sizes.map(\.height).max() ?? 0) * CGFloat(sizes.count)
        return CGSize(width: sizes.map(\.width).max() ?? 0, height: height + CGFloat(max(0, sizes.count - 1)) * spacing)
    }

    func placeSubviews(in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) {
        guard !subviews.isEmpty else { return }
        let slotHeight = (bounds.height - CGFloat(subviews.count - 1) * spacing) / CGFloat(subviews.count)
        for (index, subview) in subviews.enumerated() {
            let y = bounds.minY + centerY(index: index, slotHeight: slotHeight)
            subview.place(at: CGPoint(x: bounds.midX, y: y), anchor: .center, proposal: .unspecified)
        }
    }
}

/// The run as a horizontal Left -> Right pipeline: baseline on the left, parallel work stacked
/// vertically within each stage column, and the merge gate on the right.
struct FlowView: View {
    @Bindable var store: WorkbenchStore
    @Bindable var ui: UIState
    let snapshot: SnapshotWire
    var onActivatePane: (() -> Void)? = nil

    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @AppStorage("io.qiao.reduceFlowMotion") private var appReduceMotion = false
    @FocusState private var isCanvasFocused: Bool

    private var flowAnimation: Animation? {
        reduceMotion || appReduceMotion ? nil : .snappy(duration: 0.2, extraBounce: 0)
    }

    var body: some View {
        let layout = store.derived?.layout ?? DAGLayoutEngine.compute(tasks: snapshot.tasks, edges: snapshot.edges)
        let affected = reviseAffected
        let specs = edgeSpecs(layout, affected: affected)
        let animate = !reduceMotion && !appReduceMotion && !store.isPreview
            && specs.contains { $0.tone == .active || $0.tone == .affected }

        GeometryReader { proxy in
            let metrics = FlowCanvasMetrics(
                viewportWidth: proxy.size.width,
                stages: layout.columns.count,
                hasProject: snapshot.project != nil,
                fit: ui.isFlowFitToWidth
            )

            ScrollViewReader { scrollProxy in
                ScrollView([.horizontal, .vertical]) {
                    ScaledGraphLayout(scale: metrics.scale) {
                        graph(layout, metrics: metrics, affected: affected)
                            .backgroundPreferenceValue(NodeAnchorKey.self) { anchors in
                                GeometryReader { geometry in
                                    EdgeLayer(segments: resolve(specs, anchors: anchors, in: geometry), animate: animate)
                                }
                            }
                            .scaleEffect(metrics.scale, anchor: .topLeading)
                    }
                    .padding(.horizontal, FlowCanvasMetrics.inset)
                    .padding(.top, Space.xl)
                    .padding(.bottom, metrics.showsZoomControl ? Space.xxl + Space.m : Space.xl)
                    .frame(minWidth: proxy.size.width, minHeight: proxy.size.height, alignment: .top)
                    .background {
                        Color.clear.contentShape(Rectangle()).onTapGesture {
                            onActivatePane?()
                            isCanvasFocused = true
                            withAnimation(flowAnimation) { ui.dismissInspector(in: store) }
                        }
                    }
                }
                .scrollIndicators(.automatic)
                .onAppear {
                    if ui.isShowingInspector, let tid = store.selectedTaskID {
                        DispatchQueue.main.async {
                            scrollProxy.scrollTo("flow-node-\(tid)", anchor: .center)
                        }
                    }
                }
                .onChange(of: store.selectedTaskID) { _, tid in
                    guard let tid else { return }
                    withAnimation(flowAnimation) {
                        scrollProxy.scrollTo("flow-node-\(tid)", anchor: .center)
                    }
                }
                .onChange(of: ui.isShowingInspector) { _, showing in
                    guard showing, let tid = store.selectedTaskID else { return }
                    DispatchQueue.main.async {
                        withAnimation(flowAnimation) {
                            scrollProxy.scrollTo("flow-node-\(tid)", anchor: .center)
                        }
                    }
                }
                .focusable()
                .focused($isCanvasFocused)
                .focusEffectDisabled()
                .onKeyPress(.upArrow) { moveSelection(.up, in: layout, scrollProxy: scrollProxy) }
                .onKeyPress(.downArrow) { moveSelection(.down, in: layout, scrollProxy: scrollProxy) }
                .onKeyPress(.leftArrow) { moveSelection(.left, in: layout, scrollProxy: scrollProxy) }
                .onKeyPress(.rightArrow) { moveSelection(.right, in: layout, scrollProxy: scrollProxy) }
                .onKeyPress(keys: [.return]) { key in
                    guard !key.modifiers.contains(.command) else { return .ignored }
                    return toggleInspectorForSelection(in: layout)
                }
                .onKeyPress(.space) { toggleInspectorForSelection(in: layout) }
                .onKeyPress(.escape) {
                    guard ui.isShowingInspector,
                          !(NSApp.keyWindow?.firstResponder is NSText) else { return .ignored }
                    withAnimation(flowAnimation) {
                        ui.dismissInspector(in: store)
                    }
                    return .handled
                }
            }
            .overlay(alignment: .bottomTrailing) {
                if metrics.showsZoomControl {
                    SettingsSegmentedPill(options: [(true, "适应"), (false, "100%")], selection: Binding(
                        get: { ui.isFlowFitToWidth },
                        set: { fit in
                            onActivatePane?()
                            withAnimation(flowAnimation) { ui.isFlowFitToWidth = fit }
                        }
                    ))
                    .accessibilityElement(children: .contain)
                    .accessibilityLabel("流程画布缩放")
                    .help("切换适应宽度或 100% 大小 (⌘0)")
                    .padding(.trailing, FlowCanvasMetrics.inset)
                    .padding(.bottom, Space.s)
                }
            }
        }
        .onAppear {
            claimCanvasFocusIfIdle()
        }
        .onChange(of: store.selectedRunID) { _, _ in
            claimCanvasFocusIfIdle()
        }
        .background {
            GridDots()
                .mask(LinearGradient(colors: [.clear, .black], startPoint: .top, endPoint: UnitPoint(x: 0.5, y: 0.14)))
        }
    }

    private func claimCanvasFocusIfIdle() {
        guard ui.renamingRunID == nil else { return }
        DispatchQueue.main.async {
            guard ui.renamingRunID == nil,
                  !(NSApp.keyWindow?.firstResponder is NSText) else { return }
            isCanvasFocused = true
        }
    }

    private func moveSelection(
        _ direction: DAGNavigationDirection,
        in layout: DAGLayoutResult,
        scrollProxy: ScrollViewProxy
    ) -> KeyPress.Result {
        guard let nextID = layout.neighborTaskID(from: store.selectedTaskID, direction: direction) else {
            return .ignored
        }
        onActivatePane?()
        withAnimation(flowAnimation) {
            store.selectedTaskID = nextID
            scrollProxy.scrollTo("flow-node-\(nextID)", anchor: .center)
        }
        return .handled
    }

    private func toggleInspectorForSelection(in layout: DAGLayoutResult) -> KeyPress.Result {
        onActivatePane?()
        if store.selectedTaskID != nil {
            withAnimation(flowAnimation) {
                if ui.isShowingInspector {
                    ui.dismissInspector(in: store)
                } else {
                    ui.isShowingInspector = true
                }
            }
            return .handled
        }
        if let firstID = layout.neighborTaskID(from: nil, direction: .right) {
            withAnimation(flowAnimation) {
                store.selectedTaskID = firstID
                ui.isShowingInspector = true
            }
            return .handled
        }
        return .ignored
    }

    // MARK: Stage Columns

    private func graph(_ layout: DAGLayoutResult, metrics: FlowCanvasMetrics, affected: Set<Int64>) -> some View {
        let waiting = snapshot.tasksWaitingOnDependencies
        return Grid(alignment: .center, horizontalSpacing: metrics.columnGap, verticalSpacing: Space.s) {
            GridRow(alignment: .firstTextBaseline) {
                if let project = snapshot.project {
                    Text(store.developerMode && project.workspaceKind == .git ? "基线" : "原文件夹")
                }
                ForEach(Array(layout.columns.enumerated()), id: \.offset) { index, nodes in
                    Text(columnLabel(nodes, index: index, total: layout.columns.count))
                }
                if let project = snapshot.project {
                    Text(store.developerMode && project.workspaceKind == .git ? "合入" : "交付")
                }
            }
            .font(Typo.sectionHeader)
            .foregroundStyle(.secondary)

            GridRow(alignment: .center) {
                if let project = snapshot.project {
                    PierCard(project: project, width: metrics.pierWidth, developerMode: store.developerMode)
                        .anchorPreference(key: NodeAnchorKey.self, value: .bounds) { ["pier": $0] }
                }
                ForEach(Array(layout.columns.enumerated()), id: \.offset) { _, nodes in
                    FlowBranchLayout {
                        ForEach(nodes) { node in
                            nodeView(node, affected: affected, metrics: metrics, waiting: waiting)
                                .anchorPreference(key: NodeAnchorKey.self, value: .bounds) { [node.id: $0] }
                        }
                    }
                }
                if let project = snapshot.project {
                    GateCard(project: project, phase: gatePhase, width: metrics.gateWidth, developerMode: store.developerMode,
                             checkMode: store.savedRunConfig?.effectiveCheckMode ?? store.selectedRun?.checkMode ?? .auto)
                        .anchorPreference(key: NodeAnchorKey.self, value: .bounds) { ["gate": $0] }
                }
            }
        }
    }

    private func columnLabel(_ nodes: [DAGLayoutNode], index: Int, total: Int) -> String {
        var tasks: [TaskWire] = []
        var placeholder = false
        for node in nodes {
            switch node.kind {
            case .task(let task): tasks.append(task)
            case .dispatchPlaceholder: placeholder = true
            }
        }
        if placeholder && tasks.isEmpty { return "派发" }
        guard !tasks.isEmpty else { return "阶段 \(index + 1)" }
        if tasks.allSatisfy(\.isCodingRole) {
            return tasks.count > 1 ? "并行编码" : "编码"
        }
        if tasks.allSatisfy(\.isIntegrator) { return "集成" }
        if tasks.allSatisfy({ !$0.isCodingRole && !$0.isIntegrator }) {
            if tasks.allSatisfy({ $0.role == "report" }) { return "汇报" }
            if tasks.allSatisfy({ $0.role == "review" }) { return "审查" }
            if tasks.allSatisfy({ $0.role == "plan" }) { return "规划" }
            if snapshot.edges.isEmpty { return "收件箱" }
            if index == 0 { return "规划" }
            if index == total - 1 { return "汇报" }
        }
        return "阶段 \(index + 1)"
    }

    @ViewBuilder
    private func nodeView(_ node: DAGLayoutNode, affected: Set<Int64>, metrics: FlowCanvasMetrics, waiting: Set<Int64>) -> some View {
        switch node.kind {
        case .task(let task):
            let verdict = store.currentVerdict(for: task)
            TaskTile(
                task: task,
                developerMode: store.developerMode,
                conflict: store.conflictPresentation(for: task)?.phase,
                contract: store.contractPresentation(for: task),
                verdict: verdict,
                parsedInstruction: store.parsedInstruction(for: task),
                attempt: verdict.map { Int($0.attempt) } ?? store.attemptCount(for: task.id),
                isSelected: store.selectedTaskID == task.id && ui.isShowingInspector,
                isKeyboardFocused: store.selectedTaskID == task.id && !ui.isShowingInspector,
                isAffected: affected.contains(task.id),
                overlapCount: store.collisionReport?.overlaps(for: task.id).count ?? 0,
                lastChange: store.lastChange(for: task.id),
                referenceNow: store.isPreview ? (store.events.last.flatMap { TimeFormat.date($0.timestamp) } ?? Date()) : Date(),
                mcpOnline: store.sessions.contains { $0.agent == task.agent },
                stalledByDriver: store.isStalledByDriver(task),
                awaitingQuestion: snapshot.activePendingQuestions.contains { $0.taskID == task.id },
                queuedState: QueuedLocalState(task: task, waitingOnDependencies: waiting, driverHalted: store.isDriverHalted),
                width: metrics.tileWidth, compact: metrics.isCompact, animation: flowAnimation
            )
            .id("flow-node-\(task.id)")
            .onTapGesture {
                onActivatePane?()
                isCanvasFocused = true
                withAnimation(flowAnimation) {
                    ui.selectAgent(task.id, in: store)
                }
            }
            .contextMenu { tileMenu(task) }

        case .dispatchPlaceholder(_, let hint):
            DispatchSlotTile(hint: hint, width: metrics.tileWidth, compact: metrics.isCompact)
        }
    }

    @ViewBuilder
    private func tileMenu(_ task: TaskWire) -> some View {
        if store.developerMode,
           case .gitChange(let change) = ParsedTaskResult.parse(raw: task.result, agent: task.agent, status: task.status, role: task.role) {
            Button("复制提交号") { Platform.copy(change.commit) }
            Button("在访达中显示工作树") { Platform.reveal(change.worktree) }
            Button("在终端中打开工作树") { Platform.openTerminal(at: change.worktree) }
            Divider()
        }
        Button("复制任务指令") { Platform.copy(task.instruction) }
    }

    // MARK: Horizontal Edges (Left -> Right)

    private var reviseAffected: Set<Int64> {
        guard let id = ui.revisePreviewTaskID else { return [] }
        return DAGLayoutEngine.affectedDescendants(of: id, edges: snapshot.edges)
    }

    private var gatePhase: GateCard.Phase {
        if let approval = snapshot.approval { return .merged(approval) }
        if snapshot.approvalTask(events: store.events) != nil { return .ready }
        let integrators = snapshot.tasks.filter(\.isIntegrator)
        guard !integrators.isEmpty else { return .unconfigured }
        if snapshot.reviewGatePassed == false,
           snapshot.activeReviewRevision != nil || integrators.allSatisfy({ $0.status == "completed" }) {
            return .awaitingReview
        }
        return .waiting
    }

    private func edgeSpecs(_ layout: DAGLayoutResult, affected: Set<Int64>) -> [EdgeSpec] {
        let status = Dictionary(uniqueKeysWithValues: snapshot.tasks.map { ("task-\($0.id)", $0.status) })
        // Driver-owned work that is "claimed" but not moving must not get the flowing edge.
        let stalled = Set(snapshot.tasks.filter { store.isStalledByDriver($0) }.map { "task-\($0.id)" })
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
            } else if from == "completed" && to == "claimed" && !stalled.contains(edge.toNodeID) {
                tone = .active
            } else if from == "completed" {
                tone = .done
            } else {
                tone = .pending
            }
            specs.append(EdgeSpec(id: edge.id, from: edge.fromNodeID, to: edge.toNodeID, tone: tone))
        }

        specs += store.collisionReport?.siblingConnectors(in: layout) ?? []
        guard snapshot.project != nil else { return specs }

        for node in layout.columns.first ?? [] {
            let tone: EdgeSpec.Tone = status[node.id] == "claimed" && !stalled.contains(node.id) ? .active : .done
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
            if spec.tone == .collision {
                return EdgeSegment(id: spec.id, start: CGPoint(x: from.maxX, y: from.maxY - 14),
                                   end: CGPoint(x: to.maxX, y: to.minY + 14), tone: .collision)
            }
            return EdgeSegment(
                id: spec.id,
                start: CGPoint(x: from.maxX + 1, y: from.midY),
                end: CGPoint(x: to.minX - 5, y: to.midY),
                tone: spec.tone
            )
        }
    }
}

struct EdgeSpec: Identifiable {
    enum Tone { case done, active, pending, affected, success, collision }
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
                    let dx = max(1, (segment.end.x - segment.start.x) * 0.54)
                    var path = Path()
                    path.move(to: segment.start)
                    let (color, style) = appearance(segment.tone, phase: phase)
                    if segment.tone == .collision {
                        let gutter = max(segment.start.x, segment.end.x) + 7
                        path.addLine(to: CGPoint(x: gutter, y: segment.start.y))
                        path.addLine(to: CGPoint(x: gutter, y: segment.end.y))
                        path.addLine(to: segment.end)
                        context.stroke(path, with: .color(color), style: style)
                        continue
                    }
                    path.addCurve(
                        to: segment.end,
                        control1: CGPoint(x: segment.start.x + dx, y: segment.start.y),
                        control2: CGPoint(x: segment.end.x - dx, y: segment.end.y)
                    )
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
        case .collision:
            return (Color.orange.opacity(0.75), StrokeStyle(lineWidth: 1.25, lineCap: .round, lineJoin: .round, dash: [3, 3]))
        }
    }
}

// MARK: - Tiles & Bookends

private struct TaskTile: View {
    let task: TaskWire
    let developerMode: Bool
    let conflict: ConflictPhase?
    let contract: ContractPresentation
    let verdict: ReviewVerdictWire?
    let parsedInstruction: ParsedTaskInstruction
    let attempt: Int
    let isSelected: Bool
    var isKeyboardFocused: Bool = false
    let isAffected: Bool
    let overlapCount: Int
    let lastChange: Date?
    var referenceNow: Date = Date()
    let mcpOnline: Bool
    var stalledByDriver = false
    let awaitingQuestion: Bool
    let queuedState: QueuedLocalState?
    let width: CGFloat
    let compact: Bool
    let animation: Animation?

    @State private var hovering = false

    var body: some View {
        let shape = RoundedRectangle(cornerRadius: Radius.card, style: .continuous)
        let title = NodeNaming.title(for: task, cached: parsedInstruction)
        let detail = verdict?.summary ?? NodeNaming.detail(for: task, cached: parsedInstruction)

        VStack(alignment: .leading, spacing: compact ? Space.xs : Space.s) {
            HStack(spacing: Space.s) {
                RoleGlyph(agent: task.agent, size: compact ? Space.xl : 28)
                VStack(alignment: .leading, spacing: 2) {
                    HStack(spacing: Space.xs) {
                        Text(title).font(Typo.body.weight(.semibold)).lineLimit(1).help(title)
                        Spacer(minLength: 0)
                        statusGlyph
                    }
                    Text(metadata)
                        .font(Typo.caption)
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                        .help(metadata)
                }
                .layoutPriority(1)
            }

            Text(detail)
                .font(Typo.callout)
                .foregroundStyle(.secondary)
                .lineLimit(compact ? 1 : 2, reservesSpace: true)

            if overlapCount > 0 || conflict != nil || contract.lock != nil || contract.hasPathViolation || contract.redUnexpectedlyPassed {
                FlowLayout(spacing: Space.xs) {
                    if overlapCount > 0 { CollisionBadge(count: overlapCount) }
                    if let conflict {
                        EvidenceCapsule(title: conflict.title, symbol: "arrow.triangle.merge", tint: conflict.tint)
                    }
                    ContractBadges(evidence: contract)
                }
            }
            Group {
                if awaitingQuestion {
                    EvidenceCapsule(title: "等你回答", symbol: "questionmark.bubble.fill", tint: .orange)
                } else if let verdict {
                    ReviewVerdictPill(record: verdict)
                } else if !developerMode && task.status == "completed" {
                    Text("已完成")
                        .font(Typo.caption)
                        .foregroundStyle(.secondary)
                } else {
                    footer
                }
            }
            .frame(minHeight: 18, alignment: .leading)
            .lineLimit(1)
        }
        .padding(compact ? Space.s : Space.m)
        .frame(width: width, alignment: .leading)
        .background(Palette.tile, in: shape)
        .overlay {
            shape.strokeBorder(borderColor, style: borderStyle)
        }
        .shadow(color: .black.opacity(hovering ? 0.10 : 0.045), radius: hovering ? 10 : 2.5, y: hovering ? 4 : 1)
        .offset(y: hovering && animation != nil ? -1 : 0)
        .animation(animation, value: hovering)
        .animation(animation, value: isSelected)
        .onHover { hovering = $0 }
        .contentShape(shape)
        .help(detail)
        .accessibilityElement(children: .combine)
        .accessibilityAddTraits(isSelected ? [.isButton, .isSelected] : .isButton)
    }

    @ViewBuilder
    private var statusGlyph: some View {
        if stalledByDriver {
            Image(systemName: "pause.circle.fill")
                .font(Typo.title)
                .foregroundStyle(.orange)
                .accessibilityLabel("执行器已停止")
        } else {
            StatusGlyph(status: task.status, size: Typo.Size.title)
        }
    }

    private var metadata: String {
        var parts: [String] = []
        if attempt > 1 { parts.append("第 \(attempt) 次") }
        if let lastChange, ["claimed", "completed", "failed"].contains(task.status) {
            parts.append(TimeFormat.relative(lastChange, now: referenceNow))
        }
        return parts.isEmpty ? RoleStyle.name(task.agent) : parts.joined(separator: " · ")
    }

    @ViewBuilder
    private var footer: some View {
        let result = ParsedTaskResult.parse(raw: task.result, agent: task.agent, status: task.status, role: task.role)
        HStack(spacing: Space.xs) {
            switch (task.status, result) {
            case ("completed", .gitChange(let change)):
                CommitChip(commit: change.commit)
                    .fixedSize()
                if task.isIntegrator {
                    Label("测试通过", systemImage: "checkmark")
                        .font(Typo.sectionHeader)
                        .foregroundStyle(.green)
                        .labelStyle(CompactLabelStyle())
                } else if let stat = DiffStat.parse(change.diffstat) {
                    DiffStatLabel(insertions: stat.insertions, deletions: stat.deletions)
                }
            case ("completed", .dispatchPlan(let plan)):
                let summary = Text("已派发 \(plan.tasks.count) 项")
                    .font(Typo.caption)
                    .foregroundStyle(.secondary)
                ViewThatFits(in: .horizontal) {
                    HStack(spacing: Space.xs) {
                        ForEach(Array(plan.tasks.enumerated()), id: \.offset) { _, item in
                            RoleGlyph(agent: item.agent, size: 18)
                        }
                        summary
                    }
                    .fixedSize()
                    summary
                }
                .help(plan.tasks.map { RoleStyle.name($0.agent) }.joined(separator: "、"))
            case ("completed", _):
                Text("已交付")
                    .font(Typo.caption)
                    .foregroundStyle(.tertiary)
            case ("claimed", _) where stalledByDriver:
                Label("执行器已停止", systemImage: "pause.circle")
                    .font(Typo.sectionHeader)
                    .foregroundStyle(.orange)
                    .labelStyle(CompactLabelStyle())
            case ("claimed", _):
                Text(task.adapterKind == "mcp" ? "代理正在处理…" : "正在编写…")
                    .font(Typo.sectionHeader)
                    .foregroundStyle(.tint)
            case ("failed", _):
                Label("需要处理", systemImage: "exclamationmark.triangle.fill")
                    .font(Typo.sectionHeader)
                    .foregroundStyle(.red)
                    .labelStyle(CompactLabelStyle())
            case ("queued", _) where task.isAGYCodingRole:
                Text("待交给 AGY 编码")
                    .font(Typo.caption)
                    .foregroundStyle(.secondary)
            case ("queued", _) where task.adapterKind == "mcp":
                HStack(spacing: Space.xs) {
                    Circle()
                        .fill(mcpOnline ? Color.green : Color.orange)
                        .frame(width: 6, height: 6)
                    Text(mcpOnline ? "代理在线" : "等待代理连接")
                        .font(Typo.caption)
                        .foregroundStyle(.secondary)
                }
            case ("queued", _):
                if let queuedState {
                    switch queuedState {
                    case .cooldown(let wait):
                        Text(wait.label).font(Typo.caption).foregroundStyle(.orange).help(wait.details)
                    case .halted:
                        Text(queuedState.label).font(Typo.caption).foregroundStyle(.orange)
                    case .upstream:
                        Text(queuedState.label).font(Typo.caption).foregroundStyle(.tertiary)
                    case .ready:
                        Text(queuedState.label).font(Typo.caption).foregroundStyle(.secondary)
                    }
                }
            case ("blocked", _):
                Text("已暂停")
                    .font(Typo.caption)
                    .foregroundStyle(.tertiary)
            default:
                Text(StatusStyle.of(task.status).label)
                    .font(Typo.caption)
                    .foregroundStyle(.tertiary)
            }
        }
    }

    private var borderColor: Color {
        if isAffected { return .orange }
        if isSelected { return .accentColor }
        if isKeyboardFocused { return Color.accentColor.opacity(0.65) }
        return Palette.tileStroke
    }

    private var borderStyle: StrokeStyle {
        if isAffected { return StrokeStyle(lineWidth: 1.5, dash: [5, 3]) }
        if isSelected { return StrokeStyle(lineWidth: 2) }
        if isKeyboardFocused { return StrokeStyle(lineWidth: 1.4) }
        return StrokeStyle(lineWidth: 0.5)
    }
}

private struct DispatchSlotTile: View {
    let hint: String
    let width: CGFloat
    let compact: Bool

    var body: some View {
        let parsed = NodeNaming.dispatchHint(hint)
        let shape = RoundedRectangle(cornerRadius: Radius.card, style: .continuous)
        let detail = parsed.range.isEmpty ? "规划完成后，这里会出现具体的编码任务。" : "规划完成后，将在这里生成 \(parsed.range) 项编码任务。"
        let roleNames = parsed.roles.map(RoleStyle.name).joined(separator: "、")

        VStack(alignment: .leading, spacing: compact ? Space.xs : Space.s) {
            HStack(spacing: Space.s) {
                Image(systemName: "square.stack.3d.down.right")
                    .font(Typo.callout.weight(.semibold))
                    .foregroundStyle(.secondary)
                    .frame(width: compact ? Space.xl : 28, height: compact ? Space.xl : 28)
                    .background(Palette.well, in: RoundedRectangle(cornerRadius: Radius.row, style: .continuous))
                VStack(alignment: .leading, spacing: 1) {
                    Text("等待派发")
                        .font(Typo.body.weight(.semibold))
                    Text("由规划决定")
                        .font(Typo.caption)
                        .foregroundStyle(.secondary)
                }
                .lineLimit(1)
            }
            Text(detail)
                .font(Typo.callout)
                .foregroundStyle(.secondary)
                .lineLimit(compact ? 1 : 2, reservesSpace: true)
            if !parsed.roles.isEmpty {
                ViewThatFits(in: .horizontal) {
                    HStack(spacing: Space.xs) {
                        ForEach(Array(parsed.roles.enumerated()), id: \.offset) { _, role in
                            RoleGlyph(agent: role, size: 18)
                                .accessibilityHidden(true)
                        }
                        Text(roleNames)
                    }
                    .fixedSize()
                    Text(roleNames).lineLimit(1)
                }
                .font(Typo.caption)
                .foregroundStyle(.secondary)
                .help(roleNames)
            }
        }
        .padding(compact ? Space.s : Space.m)
        .frame(width: width, alignment: .leading)
        .overlay {
            shape.strokeBorder(Color.secondary.opacity(0.35), style: StrokeStyle(lineWidth: 1, dash: [4, 4]))
        }
        .help(detail)
    }
}

private struct PierCard: View {
    let project: ProjectWire
    let width: CGFloat
    let developerMode: Bool

    var body: some View {
        VStack(alignment: .leading, spacing: Space.xs) {
            if !developerMode {
                Text(project.repoName)
                    .font(Typo.callout.weight(.semibold))
                    .lineLimit(1)
                    .help(project.repoName)
                Text("起始版本").font(Typo.caption).foregroundStyle(.secondary)
            } else if project.workspaceKind == .folder {
                Label(project.repoName, systemImage: "folder")
                    .font(Typo.callout.weight(.semibold))
                Text("隔离副本").font(Typo.caption).foregroundStyle(.secondary)
            } else {
                HStack(spacing: Space.xs) {
                    Image(systemName: "arrow.triangle.branch")
                        .font(Typo.caption.weight(.semibold))
                        .foregroundStyle(.secondary)
                    Text(project.displayBranch)
                        .font(Typo.callout.weight(.semibold))
                        .lineLimit(1)
                        .help(project.displayBranch)
                }
                Text(project.shortBase)
                    .font(Typo.mono)
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
                    .fixedSize(horizontal: true, vertical: false)
                    .help(project.base)
            }
        }
        .padding(.horizontal, Space.s)
        .padding(.vertical, Space.s)
        .frame(width: width, alignment: .leading)
        .background(Palette.well, in: RoundedRectangle(cornerRadius: Radius.card, style: .continuous))
        .overlay {
            RoundedRectangle(cornerRadius: Radius.card, style: .continuous)
                .strokeBorder(Palette.tileStroke, lineWidth: 0.5)
        }
    }
}

private struct GateCard: View {
    enum Phase: Equatable {
        case waiting
        case awaitingReview
        case unconfigured
        case ready
        case merged(ApprovalWire)
    }

    let project: ProjectWire
    let phase: Phase
    let width: CGFloat
    let developerMode: Bool
    let checkMode: CheckMode

    var body: some View {
        VStack(alignment: .leading, spacing: Space.xs) {
            HStack(spacing: Space.xs) {
                Image(systemName: symbol)
                    .font(Typo.callout.weight(.semibold))
                    .foregroundStyle(tint)
                Text(title)
                    .font(Typo.callout.weight(.semibold))
                    .lineLimit(1)
                    .help(title)
            }
            Text(subtitle)
                .font(.system(size: Typo.Size.caption, design: subtitleDesign))
                .foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)
        }
        .padding(.horizontal, Space.s)
        .padding(.vertical, Space.s)
        .frame(width: width, alignment: .leading)
        .background(background, in: RoundedRectangle(cornerRadius: Radius.card, style: .continuous))
        .overlay {
            if phase == .ready {
                RoundedRectangle(cornerRadius: Radius.card, style: .continuous)
                    .strokeBorder(Color.accentColor.opacity(0.55), style: StrokeStyle(lineWidth: 1, dash: [4, 3]))
            } else {
                RoundedRectangle(cornerRadius: Radius.card, style: .continuous)
                    .strokeBorder(Palette.tileStroke, lineWidth: 0.5)
            }
        }
    }

    private var symbol: String {
        if case .merged = phase { return "checkmark.seal.fill" }
        return "arrow.triangle.merge"
    }

    private var subtitleDesign: Font.Design {
        if developerMode, case .merged = phase { return .monospaced }
        return .default
    }

    private var tint: Color {
        switch phase {
        case .merged: return .green
        case .ready: return .accentColor
        case .waiting, .awaitingReview, .unconfigured: return .secondary
        }
    }

    private var title: String {
        if !developerMode {
            switch phase {
            case .merged: return "已应用"
            case .ready: return "待应用改动"
            case .waiting, .awaitingReview, .unconfigured: return project.repoName
            }
        }
        if project.workspaceKind == .folder {
            return phase == .ready ? "等待交付" : project.repoName
        }
        switch phase {
        case .merged(let receipt): return "已交付 \(receipt.targetBranch ?? project.displayBranch)"
        case .ready: return "待合入 \(project.displayBranch)"
        case .waiting, .awaitingReview, .unconfigured: return project.displayBranch
        }
    }

    private var subtitle: String {
        if !developerMode {
            switch phase {
            case .merged(let receipt):
                switch receipt.mode {
                case "branch": return "已保存为独立新版本"
                case "export": return "已另存为新文件夹"
                case "apply", "ff-only": return "已保存到原文件夹"
                case "squash": return "已保存到选定版本"
                default: return project.repoName
                }
            case .ready: return "等待你确认"
            case .awaitingReview: return "等待审查通过"
            case .waiting: return "正在等待检查"
            case .unconfigured: return "此工作流未设置检查"
            }
        }
        if project.workspaceKind == .folder {
            if case .merged(let receipt) = phase {
                return receipt.mode == "export" ? "已另存为新文件夹" : "已应用到原文件夹"
            }
            if phase == .ready { return "检查已完成" }
        }
        switch phase {
        case .merged(let receipt): return String((receipt.deliveredCommit ?? receipt.commit).prefix(7))
        case .ready: return checkMode == .custom ? "测试已通过" : "检查已完成"
        case .awaitingReview: return "等待审查通过"
        case .waiting: return "等待集成校验"
        case .unconfigured: return "此流程未配置集成测试"
        }
    }

    private var background: Color {
        switch phase {
        case .merged: return Color.green.opacity(0.12)
        case .ready: return Color.accentColor.opacity(0.08)
        case .waiting, .awaitingReview, .unconfigured: return Palette.well
        }
    }
}
