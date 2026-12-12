import AppKit
import QiaoKit
import SwiftUI
import UniformTypeIdentifiers

// MARK: - Stable-UID Editor Model (D7: Renaming / Clearing Node IDs Never Drops Upstream References)

@dynamicMemberLookup
struct EditorPipelineNode: Identifiable, Equatable, Sendable {
    let uid: UUID
    var definition: PipelineNodeWire
    var dependencyUIDs: [UUID]

    var id: String {
        get { definition.id }
        set { definition.id = newValue }
    }

    // Edit the submitted definition in place, preserving backend-owned checks and retry settings.
    subscript<T>(dynamicMember key: WritableKeyPath<PipelineNodeWire, T>) -> T {
        get { definition[keyPath: key] }
        set { definition[keyPath: key] = newValue }
    }
}

struct PipelineEditorModel: Equatable, Sendable {
    let draftID = UUID()
    var nodes: [EditorPipelineNode]
    var autoHeal: AutoHealPolicyWire?
    private var lastEnabledPolicy: AutoHealPolicyWire?
    private(set) var invalidTokenLimit: String?
    var workerPool: WorkerPoolPolicyWire?
    private var sourcePipeline: PipelineWire
    private let originalUIDs: [String: UUID]

    var hasCustomRunStrategy: Bool {
        workerPool == .auto || (autoHeal?.maxRevisions ?? 0) > 0
    }

    var runStrategySummary: String {
        let location = workerPool == .auto ? "自动分配" : "本机"
        let retries = autoHeal?.maxRevisions ?? 0
        let retry = retries > 0 ? "最多重试 \(retries) 次" : "关闭重试"
        return "\(location) · \(retry)"
    }

    init(pipeline: PipelineWire) {
        autoHeal = pipeline.autoHeal
        sourcePipeline = pipeline
        workerPool = pipeline.workerPool
        let sourceNodes = pipeline.nodes
        var uidBySlug: [String: UUID] = [:]
        var initial: [EditorPipelineNode] = []

        for wire in sourceNodes {
            let uid = UUID()
            if uidBySlug[wire.id] == nil {
                uidBySlug[wire.id] = uid
            }
            initial.append(EditorPipelineNode(uid: uid, definition: wire, dependencyUIDs: []))
        }

        for (index, wire) in sourceNodes.enumerated() {
            initial[index].dependencyUIDs = wire.needs.compactMap { uidBySlug[$0] }
        }
        self.nodes = initial
        self.originalUIDs = uidBySlug
    }

    func toPipelineWire() -> PipelineWire {
        let slugByUID = Dictionary(uniqueKeysWithValues: nodes.map { ($0.uid, $0.id) })
        let wireNodes = nodes.map { node in
            var definition = node.definition
            definition.needs = node.dependencyUIDs.compactMap { slugByUID[$0] }
            return definition
        }
        var draft = sourcePipeline
        draft.workerPool = workerPool
        draft.nodes = wireNodes
        draft.autoHeal = autoHeal
        let currentIDs = originalUIDs.compactMapValues { slugByUID[$0] }
        draft.updateAttachmentTargets(renamed: currentIDs.filter { $0.key != $0.value },
                                      removed: Set(originalUIDs.keys).subtracting(currentIDs.keys))
        return draft
    }

    mutating func setAgent(at index: Int, to agent: String) {
        guard nodes[index].agent != agent else { return }
        nodes[index].agent = agent
        let previousRole = nodes[index].role
        if agent == "integrator" {
            nodes[index].dispatch = nil
            nodes[index].role = nil
        } else if TaskWire.localAgents.contains(agent) {
            nodes[index].role = nodes[index].dispatch != nil ? "plan" : (["code", "integrate"].contains(previousRole) ? nil : previousRole)
        } else {
            nodes[index].role = previousRole == "review" ? "review" : nil
        }
        nodes[index].model = nil
        nodes[index].reasoningEffort = nil
        if TaskWire.desktopAgents.contains(agent) {
            nodes[index].runsOn = nil
            nodes[index].redispatchPolicy = nil
        } else {
            nodes[index].requireBrowser = nil
            nodes[index].requireComputerUse = nil
        }
        if agent != "integrator" {
            nodes[index].definition.clearChecks()
            nodes[index].onConflict = nil
        }
        clearContractIfIneligible(at: index)
    }

    mutating func setAGYCoding(at index: Int, enabled: Bool) {
        guard nodes[index].agent == "agy" else { return }
        setRole(at: index, to: enabled ? "code" : nil)
    }

    mutating func setRole(at index: Int, to role: String?) {
        nodes[index].role = role
        if role == "plan" || role == "review" {
            nodes[index].requireBrowser = nil
            nodes[index].requireComputerUse = nil
        }
        if let role, role != "plan" { nodes[index].dispatch = nil }
        clearContractIfIneligible(at: index)
    }

    mutating func setAutoHealEnabled(_ enabled: Bool) {
        if enabled {
            var policy = autoHeal ?? lastEnabledPolicy ?? .init(onCheckFailure: true, onReviewReject: true)
            policy.maxRevisions = max(1, policy.maxRevisions)
            autoHeal = policy
        } else if autoHeal != nil {
            lastEnabledPolicy = autoHeal
            autoHeal = nil
            invalidTokenLimit = nil
        }
    }

    var tokenLimitText: String {
        get { invalidTokenLimit ?? autoHeal?.maxTokens.map(String.init) ?? "" }
        set {
            let value = newValue.trimmingCharacters(in: .whitespacesAndNewlines)
            let limit = UInt64(value)
            guard value.isEmpty || limit != nil else {
                invalidTokenLimit = newValue
                return
            }
            invalidTokenLimit = nil
            autoHeal?.maxTokens = limit
        }
    }

    private mutating func clearContractIfIneligible(at index: Int) {
        guard !nodes[index].definition.isCodingRole else { return }
        nodes[index].contractLockPaths = nil
        nodes[index].lockCreatedPaths = nil
        nodes[index].verifyRedCheck = nil
    }

    func conflictPolicy(at index: Int) -> OnConflictWire? {
        nodes[index].onConflict ?? sourcePipeline.onConflict
    }

    mutating func setConflictPolicy(at index: Int, to policy: OnConflictWire?) {
        // Rust inherits a pipeline-wide default when a node omits on_conflict.
        // Turning one node off must keep the effective policy on the other integrators.
        if policy == nil, let inherited = sourcePipeline.onConflict {
            for other in nodes.indices where other != index && nodes[other].agent == "integrator" && nodes[other].onConflict == nil {
                nodes[other].onConflict = inherited
            }
            sourcePipeline.onConflict = nil
        }
        nodes[index].onConflict = policy
    }

    func downstreamAndSelfUIDs(of startUID: UUID) -> Set<UUID> {
        var childrenByParent: [UUID: [UUID]] = [:]
        for node in nodes {
            for dep in node.dependencyUIDs {
                childrenByParent[dep, default: []].append(node.uid)
            }
        }
        var visited: Set<UUID> = [startUID]
        var queue: [UUID] = [startUID]
        while !queue.isEmpty {
            let cur = queue.removeFirst()
            for child in childrenByParent[cur] ?? [] where !visited.contains(child) {
                visited.insert(child)
                queue.append(child)
            }
        }
        return visited
    }

    mutating func addNode() -> Int {
        var n = nodes.count + 1
        let existing = Set(nodes.map(\.id))
        var newID = "step_\(n)"
        while existing.contains(newID) {
            n += 1
            newID = "step_\(n)"
        }
        let parentUID = nodes.last?.uid
        nodes.append(
            EditorPipelineNode(
                uid: UUID(),
                definition: PipelineNodeWire(id: newID, agent: "agy-cli", instruction: "请说明当前阶段的具体执行要求与交付标准。"),
                dependencyUIDs: parentUID.map { [$0] } ?? []
            )
        )
        return nodes.count - 1
    }

    mutating func duplicateNode(at index: Int) -> Int {
        guard nodes.indices.contains(index) else { return 0 }
        let source = nodes[index]
        let existing = Set(nodes.map(\.id))
        let base = source.id.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ? "step" : source.id
        var copyID = "\(base)_copy"
        var suffix = 2
        while existing.contains(copyID) {
            copyID = "\(base)_copy_\(suffix)"
            suffix += 1
        }
        var copy = EditorPipelineNode(uid: UUID(), definition: source.definition, dependencyUIDs: source.dependencyUIDs)
        copy.id = copyID
        copy.dispatch = nil
        let insertIndex = min(nodes.count, index + 1)
        nodes.insert(copy, at: insertIndex)
        return insertIndex
    }

    mutating func moveNode(from index: Int, offset: Int) -> Int {
        let target = index + offset
        guard nodes.indices.contains(index), nodes.indices.contains(target) else { return index }
        nodes.swapAt(index, target)
        return target
    }

    mutating func deleteNode(at index: Int) {
        guard nodes.count > 1, nodes.indices.contains(index) else { return }
        let removedUID = nodes[index].uid
        nodes.remove(at: index)
        for i in nodes.indices {
            nodes[i].dependencyUIDs.removeAll { $0 == removedUID }
        }
    }

    mutating func toggleDependency(at index: Int, targetUID: UUID) {
        guard nodes.indices.contains(index), nodes[index].uid != targetUID else { return }
        if let pos = nodes[index].dependencyUIDs.firstIndex(of: targetUID) {
            nodes[index].dependencyUIDs.remove(at: pos)
        } else {
            let forbidden = downstreamAndSelfUIDs(of: nodes[index].uid)
            guard !forbidden.contains(targetUID) else { return }
            nodes[index].dependencyUIDs.append(targetUID)
            nodes[index].dispatch = nil
        }
    }
}

enum PipelineValidationState: Equatable {
    case checking
    case valid(stages: Int)
    case invalid(String)

    var isValid: Bool {
        if case .valid = self { return true }
        return false
    }
}

// MARK: - Shared Horizontal Pipeline Canvas & Node Inspector (Used Inline in Composer + Standalone Editor)

extension NodeNaming {
    static func editorLabels(nodeID: String, agent: String) -> (title: String, subtitle: String) {
        let role = RoleStyle.name(agent)
        if let title = known[nodeID] {
            return (title, "\(nodeID) · \(role)")
        }
        return (nodeID.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ? "未命名" : nodeID, role)
    }
}

private struct MiniNodeAnchorKey: PreferenceKey {
    static let defaultValue: [String: Anchor<CGRect>] = [:]
    static func reduce(value: inout [String: Anchor<CGRect>], nextValue: () -> [String: Anchor<CGRect>]) {
        value.merge(nextValue()) { $1 }
    }
}

/// Reusable horizontal (`Left -> Right`) visual pipeline canvas + node property editor.
/// Embedded directly inside `ComposerSheet` (`新建运行`) by default, and also used in `PipelineEditorView`.
struct HorizontalPipelineEditorWorkspace: View {
    @Bindable var store: WorkbenchStore
    @Binding var model: PipelineEditorModel
    @Binding var selectedIndex: Int
    @Binding var validationState: PipelineValidationState
    @State private var catalogs: [String: ModelCatalogWire] = [:]
    @State private var catalogError: String?
    @State private var runStrategyExpanded: Bool?
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @AppStorage("io.qiao.reduceFlowMotion") private var appReduceMotion = false
    @FocusState private var canvasFocused: Bool
    var canvasHeight: CGFloat = 176
    var isCompactInline: Bool = false
    var onImportFile: (() -> Void)? = nil
    var onSaveAsTemplate: (() -> Void)? = nil

    private var safeSelectedIndex: Int {
        guard !model.nodes.isEmpty else { return 0 }
        return min(max(0, selectedIndex), model.nodes.count - 1)
    }

    var body: some View {
        let draftWire = model.toPipelineWire()
        let shape = RoundedRectangle(cornerRadius: Radius.card, style: .continuous)

        VStack(spacing: 0) {
            canvasToolbar(draftWire: draftWire)

            if !isCompactInline {
                executionLocationPicker
            }
            Divider()

            horizontalStageCanvas(for: draftWire)
                .frame(height: canvasHeight)

            Divider()

            if isCompactInline {
                runStrategyDisclosure
            } else {
                AutoHealSettingsStrip(model: $model)
            }
            Divider()

            nodeInspectorPane
                .background(Palette.inspector)
        }
        .background(Palette.tile, in: shape)
        .overlay {
            shape.strokeBorder(Palette.tileStroke, lineWidth: 0.6)
        }
        .clipShape(shape)
        .task(id: model) {
            guard model.invalidTokenLimit == nil else {
                validationState = .invalid("Token 预算上限格式有误或数值过大。请输入非负整数，留空表示不限。")
                return
            }
            await runDebouncedValidation(for: draftWire)
        }
        .task(id: store.hubConfigurationID) {
            if store.workerNodes == nil { await store.refreshWorkerNodes() }
        }
    }

    @ViewBuilder
    private var executionLocationPicker: some View {
        if store.backendCapabilities.contains(.hubNodes) {
            Picker("执行位置", selection: Binding(get: { model.workerPool ?? .localOnly }, set: { model.workerPool = $0 })) {
                Text("本机").tag(WorkerPoolPolicyWire.localOnly)
                Text("自动分配").tag(WorkerPoolPolicyWire.auto)
            }
            .pickerStyle(.segmented).fixedSize().frame(maxWidth: .infinity, alignment: .leading)
            .padding(.horizontal, Space.l).padding(.vertical, Space.xs)
            .help("池策略适用于未指定约束的节点。带有系统、标签或节点 ID 的阶段按自身约束匹配。")
        }
    }

    private var runStrategyDisclosure: some View {
        let expanded = Binding(get: { runStrategyExpanded ?? model.hasCustomRunStrategy }, set: { runStrategyExpanded = $0 })
        return DisclosureGroup(isExpanded: expanded) {
            executionLocationPicker
            AutoHealSettingsStrip(model: $model)
        } label: {
            HStack(spacing: Space.s) {
                Text("运行策略").font(Typo.bodyEmphasis)
                if !expanded.wrappedValue {
                    Text(model.runStrategySummary)
                        .font(Typo.caption)
                        .foregroundStyle(.secondary)
                        .padding(.horizontal, Space.s)
                        .padding(.vertical, 2)
                        .background(Palette.well, in: Capsule())
                }
            }
        }
        .padding(.horizontal, Space.m)
        .padding(.vertical, Space.s)
        .onChange(of: model.draftID, initial: true) {
            runStrategyExpanded = model.hasCustomRunStrategy
        }
        .onChange(of: model.hasCustomRunStrategy) {
            if model.hasCustomRunStrategy { runStrategyExpanded = true }
        }
        .transaction { transaction in
            if reduceMotion || appReduceMotion {
                transaction.animation = nil
                transaction.disablesAnimations = true
            }
        }
    }

    private func canvasToolbar(draftWire: PipelineWire) -> some View {
        HStack(spacing: 10) {
            validationStatusBadge(nodeCount: draftWire.nodes.count)

            Spacer(minLength: 8)

            Menu {
                Button("载入「并行协作」模板") {
                    model = PipelineEditorModel(pipeline: PipelinePresets.teamPipeline)
                    selectedIndex = 0
                }
                if !store.templateStore.templates.isEmpty {
                    Divider()
                    ForEach(store.templateStore.templates) { saved in
                        Button("载入预设：\(saved.meta.name)") {
                            model = PipelineEditorModel(pipeline: saved.pipeline)
                            selectedIndex = 0
                        }
                    }
                }
                if let onImportFile {
                    Divider()
                    Button("从 JSON 文件导入…", action: onImportFile)
                }
            } label: {
                Label("载入模板", systemImage: "square.stack.3d.up")
            }
            .controlSize(.small)
            .fixedSize()

            if let onSaveAsTemplate {
                Button(action: onSaveAsTemplate) {
                    Label("存为模板…", systemImage: "bookmark")
                }
                .controlSize(.small)
                .fixedSize()
                .disabled(!validationState.isValid)
            }

            Button {
                selectedIndex = model.addNode()
            } label: {
                Label("添加节点", systemImage: "plus")
            }
            .controlSize(.small)
            .fixedSize()
        }
        .padding(.horizontal, 14)
        .padding(.vertical, 9)
        .background(Palette.inspector)
    }

    private func horizontalStageCanvas(for draftWire: PipelineWire) -> some View {
        let layout = PipelineDraftAnalyzer.previewLayout(for: draftWire)
        return ScrollViewReader { scroll in
            GeometryReader { proxy in
                ScrollView([.horizontal, .vertical]) {
                    Grid(alignment: .center, horizontalSpacing: Space.xxl, verticalSpacing: Space.s) {
                        GridRow(alignment: .firstTextBaseline) {
                            ForEach(layout.columns.indices, id: \.self) { stage in
                                Text("阶段 \(stage + 1)")
                            }
                        }
                        .font(Typo.sectionHeader)
                        .foregroundStyle(.secondary)

                        GridRow(alignment: .center) {
                            ForEach(Array(layout.columns.enumerated()), id: \.offset) { _, nodes in
                                FlowBranchLayout {
                                    ForEach(nodes) { node in
                                        miniNodeView(node)
                                            .id(node.id)
                                            .anchorPreference(key: MiniNodeAnchorKey.self, value: .bounds) { [node.id: $0] }
                                    }
                                }
                            }
                        }
                    }
                    .padding(.horizontal, Space.l)
                    .padding(.vertical, Space.s)
                    .frame(minWidth: proxy.size.width, minHeight: proxy.size.height, alignment: .center)
                    .backgroundPreferenceValue(MiniNodeAnchorKey.self) { anchors in
                        GeometryReader { geo in
                            Canvas { context, _ in
                                for edge in layout.edges where !edge.isTransitive {
                                    guard let a = anchors[edge.fromNodeID], let b = anchors[edge.toNodeID] else { continue }
                                    let from = geo[a]
                                    let to = geo[b]
                                    let start = CGPoint(x: from.maxX + 1, y: from.midY)
                                    let end = CGPoint(x: to.minX - 4, y: to.midY)
                                    let dx = max(14, (end.x - start.x) * 0.54)
                                    var path = Path()
                                    path.move(to: start)
                                    path.addCurve(
                                        to: end,
                                        control1: CGPoint(x: start.x + dx, y: start.y),
                                        control2: CGPoint(x: end.x - dx, y: end.y)
                                    )
                                    let style = edge.isPlaceholder
                                        ? StrokeStyle(lineWidth: 1.1, lineCap: .round, dash: [3, 4])
                                        : StrokeStyle(lineWidth: 1.3, lineCap: .round)
                                    let color = Color.secondary.opacity(edge.isPlaceholder ? 0.35 : 0.5)
                                    context.stroke(path, with: .color(color), style: style)
                                    let cap = CGRect(x: end.x - 2, y: end.y - 2, width: 4, height: 4)
                                    context.fill(Path(ellipseIn: cap), with: .color(color))
                                }
                            }
                            .allowsHitTesting(false)
                        }
                    }
                }
                .focusable()
                .focused($canvasFocused)
                .focusEffectDisabled()
                .onKeyPress(keys: [.leftArrow, .rightArrow, .upArrow, .downArrow]) { key in
                    let direction: DAGNavigationDirection
                    switch key.key {
                    case .leftArrow: direction = .left
                    case .rightArrow: direction = .right
                    case .upArrow: direction = .up
                    case .downArrow: direction = .down
                    default: return .ignored
                    }
                    guard let next = layout.neighborTaskID(from: Int64(safeSelectedIndex + 1), direction: direction) else {
                        return .ignored
                    }
                    selectedIndex = Int(next - 1)
                    scroll.scrollTo("task-\(next)", anchor: .center)
                    return .handled
                }
            }
        }
        .background {
            ZStack {
                Palette.canvas
                GridDots(spacing: 20)
            }
        }
    }

    @ViewBuilder
    private func miniNodeView(_ node: DAGLayoutNode) -> some View {
        switch node.kind {
        case .task(let task):
            let idx = Int(task.id - 1)
            let isSelected = idx == safeSelectedIndex
            let nodeID = idx < model.nodes.count ? model.nodes[idx].id : "\(task.id)"
            let labels = NodeNaming.editorLabels(nodeID: nodeID, agent: task.agent)
            let shape = RoundedRectangle(cornerRadius: Radius.card, style: .continuous)

            Button {
                if model.nodes.indices.contains(idx) {
                    selectedIndex = idx
                    canvasFocused = true
                }
            } label: {
                HStack(spacing: Space.s) {
                    RoleGlyph(agent: task.agent, size: 24)
                    VStack(alignment: .leading, spacing: 1) {
                        Text(labels.title)
                            .font(Typo.callout.weight(.semibold))
                            .foregroundStyle(.primary)
                            .lineLimit(1)
                        Text(labels.subtitle)
                            .font(Typo.caption)
                            .foregroundStyle(.secondary)
                            .lineLimit(1)
                    }
                }
                .padding(.horizontal, 11)
                .padding(.vertical, 8)
                .frame(minWidth: 118, maxWidth: 148, alignment: .leading)
                .background(Palette.tile, in: shape)
                .overlay {
                    shape.strokeBorder(
                        isSelected ? Color.accentColor : Palette.tileStroke,
                        lineWidth: isSelected ? 1.8 : 0.6
                    )
                }
                .shadow(color: .black.opacity(isSelected ? 0.08 : 0.03), radius: 4, y: 1)
                .contentShape(shape)
            }
            .buttonStyle(.plain)
            .contextMenu {
                Button("复制节点") {
                    selectedIndex = model.duplicateNode(at: idx)
                }
                Button("前移顺序") {
                    selectedIndex = model.moveNode(from: idx, offset: -1)
                }
                .disabled(idx <= 0)
                Button("后移顺序") {
                    selectedIndex = model.moveNode(from: idx, offset: 1)
                }
                .disabled(idx >= model.nodes.count - 1)
                Divider()
                Button("删除节点", role: .destructive) {
                    model.deleteNode(at: idx)
                    selectedIndex = min(selectedIndex, max(0, model.nodes.count - 1))
                }
                .disabled(model.nodes.count <= 1)
            }

        case .dispatchPlaceholder:
            let shape = RoundedRectangle(cornerRadius: Radius.card, style: .continuous)
            HStack(spacing: 6) {
                Image(systemName: "square.stack.3d.down.right")
                    .font(.system(size: 11, weight: .semibold))
                    .foregroundStyle(.secondary)
                Text("动态派发槽")
                    .font(.system(size: 11, weight: .medium))
                    .foregroundStyle(.secondary)
            }
            .padding(.horizontal, 10)
            .padding(.vertical, 8)
            .overlay {
                shape.strokeBorder(Color.secondary.opacity(0.35), style: StrokeStyle(lineWidth: 1, dash: [4, 3]))
            }
        }
    }

    @ViewBuilder
    private var nodeInspectorPane: some View {
        if model.nodes.isEmpty {
            ContentUnavailableView("没有节点", systemImage: "square.dashed")
        } else {
            let idx = safeSelectedIndex
            let node = model.nodes[idx]
            let native = TaskWire.localAgents.contains(node.agent)
            let desktop = TaskWire.desktopAgents.contains(node.agent)
            VStack(alignment: .leading, spacing: 14) {
                HStack(spacing: 10) {
                    SectionLabel("选中节点属性（\(idx + 1) / \(model.nodes.count)）")
                    Spacer()
                    Button {
                        selectedIndex = model.duplicateNode(at: idx)
                    } label: {
                        Label("复制", systemImage: "plus.square.on.square")
                            .font(.caption)
                    }
                    .buttonStyle(.borderless)

                    Button(role: .destructive) {
                        model.deleteNode(at: idx)
                        selectedIndex = min(selectedIndex, max(0, model.nodes.count - 1))
                    } label: {
                        Label("删除节点", systemImage: "trash")
                            .font(.caption)
                    }
                    .buttonStyle(.borderless)
                    .disabled(model.nodes.count <= 1)
                }

                // Compact 2-column top row: Node ID on left + Role selector on right
                HStack(alignment: .top, spacing: 16) {
                    VStack(alignment: .leading, spacing: 5) {
                        Text("节点 ID")
                            .font(.caption.weight(.medium))
                            .foregroundStyle(.secondary)
                        TextField(
                            "例如 plan / frontend / test",
                            text: Binding(
                                get: { model.nodes[idx].id },
                                set: { model.nodes[idx].id = $0 }
                            )
                        )
                        .font(.system(size: 13, design: .monospaced))
                        .textFieldStyle(.roundedBorder)
                        .frame(width: 176)
                    }

                    VStack(alignment: .leading, spacing: 5) {
                        Text("执行代理")
                            .font(.caption.weight(.medium))
                            .foregroundStyle(.secondary)

                        FlowLayout(spacing: 6) {
                            ForEach(["agy-cli", "claude", "codex", "integrator", "agy"] + TaskWire.desktopAgents, id: \.self) { presetRole in
                                let active = node.agent == presetRole
                                Button {
                                    model.setAgent(at: idx, to: presetRole)
                                } label: {
                                    HStack(spacing: 5) {
                                        RoleGlyph(agent: presetRole, size: 17)
                                        Text(presetRole == "agy" ? "AGY 原聊天" : RoleStyle.name(presetRole))
                                            .font(.system(size: 12, weight: active ? .semibold : .regular))
                                    }
                                    .padding(.horizontal, 8)
                                    .padding(.vertical, 4)
                                    .background(
                                        active ? Color.accentColor.opacity(0.12) : Palette.well,
                                        in: RoundedRectangle(cornerRadius: Radius.control, style: .continuous)
                                    )
                                    .overlay {
                                        RoundedRectangle(cornerRadius: Radius.control, style: .continuous)
                                            .strokeBorder(active ? Color.accentColor : Palette.hairline, lineWidth: active ? 1.2 : 0.5)
                                    }
                                }
                                .buttonStyle(.plain)
                            }

                            TextField(
                                "自定义角色",
                                text: Binding(
                                    get: { model.nodes[idx].agent },
                                    set: { model.setAgent(at: idx, to: $0) }
                                )
                            )
                            .font(.system(size: 12, design: .monospaced))
                            .textFieldStyle(.roundedBorder)
                            .frame(width: 96)
                            .help("自定义 MCP 角色名")
                        }
                    }
                }

                if !desktop && store.backendCapabilities.contains(.hubNodes) {
                    NodePlacementEditor(placement: $model.nodes[idx].definition.runsOn,
                                        pool: model.workerPool ?? .localOnly, agent: node.agent, workers: store.workerNodes ?? [])
                        .id(node.uid)
                }

                if native || TaskWire.adapterKind(for: node.agent) == "mcp" {
                    let defaultRole: String? = native ? (node.dispatch == nil ? "code" : "plan") : nil
                    Picker("任务职责", selection: Binding<String?>(
                        get: { model.nodes[idx].role ?? defaultRole },
                        set: { model.setRole(at: idx, to: $0) }
                    )) {
                        if !native { Text("默认").tag(String?.none) }
                        Text("规划").tag(Optional("plan"))
                        if native || node.agent == "agy" || node.role == "code" {
                            Text("编码").tag(Optional("code"))
                        }
                        Text("审查").tag(Optional("review"))
                        Text("汇报").tag(Optional("report"))
                    }
                    .pickerStyle(.segmented)
                }

                if desktop {
                    Text("由本机桌面宿主选择模型。请先在「代理与服务」里连接接单服务。")
                        .font(.caption).foregroundStyle(.secondary)
                    if node.definition.isCodingRole || node.role == "report" {
                        Toggle("要求使用宿主浏览器并回传验收记录", isOn: Binding(
                            get: { model.nodes[idx].requireBrowser == true },
                            set: { model.nodes[idx].requireBrowser = $0 ? true : nil }
                        ))
                        Toggle("要求使用 Computer Use 并回传桌面操作记录", isOn: Binding(
                            get: { model.nodes[idx].requireComputerUse == true },
                            set: { model.nodes[idx].requireComputerUse = $0 ? true : nil }
                        ))
                    }
                } else if native {
                    ModelMenu(
                        title: "执行模型", models: catalogs[node.agent]?.models ?? [],
                        selection: Binding(
                            get: { model.nodes[idx].model.map(ModelSelectionChoice.specific) ?? .nativeDefault },
                            set: { choice in
                                if case .specific(let id) = choice { model.nodes[idx].model = id }
                                else { model.nodes[idx].model = nil }
                            }
                        ),
                        allowInherit: false, defaultTitle: "使用默认设置"
                    )
                    .task(id: node.agent) {
                        catalogError = nil
                        guard catalogs[node.agent] == nil else { return }
                        let choices = await store.probeModelCatalogs(agents: [node.agent])
                        guard !Task.isCancelled else { return }
                        switch choices[node.agent] {
                        case .success(let catalog): catalogs[node.agent] = catalog
                        case .failure(let error): catalogError = error.localizedDescription
                        case nil: break
                        }
                    }
                    if let catalogError {
                        Text(catalogError).font(.caption).foregroundStyle(.secondary)
                    }
                    Picker("推理深度", selection: Binding(
                        get: { model.nodes[idx].reasoningEffort },
                        set: { model.nodes[idx].reasoningEffort = $0 }
                    )) {
                        Text("使用默认设置").tag(String?.none)
                        ForEach(RoleModelPreference.efforts(for: node.agent), id: \.self) { Text($0).tag(Optional($0)) }
                    }
                    .fixedSize()
                } else if node.agent == "chatgpt-web" {
                    Picker("模型模式", selection: $model.nodes[idx].definition.model) {
                        Text("使用服务默认设置").tag(String?.none)
                        ForEach(["pro", "thinking", "standard"], id: \.self) { Text($0).tag(Optional($0)) }
                    }
                    .fixedSize()
                } else if node.agent == "agy" {
                    if node.role == "code" {
                        Text("用节点 ID（如 frontend 前端、backend 后端）和下方指令指定这次改哪一部分。需绑定 Git 仓库，发送后到任务详情复制 AGY 提示。")
                            .font(.caption)
                            .foregroundStyle(.secondary)
                    } else if node.dispatch != nil {
                        Text("切换到审查或其他非规划职责会关闭此节点的动态派发。")
                            .font(.caption)
                            .foregroundStyle(.secondary)
                    }
                }

                if node.agent == "integrator" {
                    ConflictPolicyEditor(policy: Binding(
                        get: { model.conflictPolicy(at: idx) }, set: { model.setConflictPolicy(at: idx, to: $0) }
                    ))
                } else if node.definition.isCodingRole {
                    ContractGateEditor(node: $model.nodes[idx].definition).id(node.uid)
                }

                Toggle("允许服务接管此节点", isOn: Binding(
                    get: { model.nodes[idx].allowTakeover == true },
                    set: { model.nodes[idx].allowTakeover = $0 }
                ))
                .toggleStyle(.switch)
                .controlSize(.small)

                VStack(alignment: .leading, spacing: 5) {
                    Text("角色指令 (Instruction)")
                        .font(.caption.weight(.medium))
                        .foregroundStyle(.secondary)
                    let shape = RoundedRectangle(cornerRadius: Radius.row, style: .continuous)
                    TextEditor(
                        text: Binding(
                            get: { model.nodes[idx].instruction },
                            set: { model.nodes[idx].instruction = $0 }
                        )
                    )
                    .font(.system(size: 13))
                    .lineSpacing(2.5)
                    .scrollContentBackground(.hidden)
                    .padding(7)
                    .frame(height: isCompactInline ? 72 : 96)
                    .background(Color(nsColor: .textBackgroundColor), in: shape)
                    .overlay { shape.strokeBorder(Palette.tileStroke, lineWidth: 0.6) }
                }

                // Upstream Dependencies
                upstreamNeedsEditor(at: idx, node: node)

                // Only a root planning node may dispatch.
                if node.dependencyUIDs.isEmpty && (node.role == nil || node.role == "plan")
                    && node.agent != "integrator"
                    && (!TaskWire.localAgents.contains(node.agent) || node.role == "plan" || node.dispatch != nil) {
                    dispatchEditor(at: idx, node: node)
                }
            }
            .padding(16)
        }
    }

    @ViewBuilder
    private func upstreamNeedsEditor(at idx: Int, node: EditorPipelineNode) -> some View {
        let forbidden = model.downstreamAndSelfUIDs(of: node.uid)
        let otherNodes = model.nodes.enumerated().filter { $0.offset != idx }

        VStack(alignment: .leading, spacing: 6) {
            Text("上游依赖 (needs)")
                .font(.caption.weight(.medium))
                .foregroundStyle(.secondary)

            if node.dispatch != nil {
                Text("已启用动态派发，该节点作为起始根节点运行，不设上游依赖。")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            } else if otherNodes.isEmpty {
                Text("当前没有其他可依赖的节点。")
                    .font(.caption)
                    .foregroundStyle(.tertiary)
            } else {
                FlowLayout(spacing: 6) {
                    ForEach(otherNodes, id: \.element.uid) { otherOffset, candidate in
                        let displayLabel = candidate.id.trimmingCharacters(in: .whitespaces).isEmpty
                            ? "未命名 #\(otherOffset + 1)"
                            : candidate.id
                        let isChecked = node.dependencyUIDs.contains(candidate.uid)
                        let causesCycle = !isChecked && forbidden.contains(candidate.uid)
                        Button {
                            model.toggleDependency(at: idx, targetUID: candidate.uid)
                        } label: {
                            HStack(spacing: 5) {
                                Image(systemName: isChecked ? "checkmark.circle.fill" : "circle")
                                    .font(.system(size: 11))
                                    .foregroundStyle(isChecked ? Color.accentColor : Color.secondary)
                                Text(displayLabel)
                                    .font(.system(size: 12, weight: isChecked ? .semibold : .regular, design: .monospaced))
                            }
                            .padding(.horizontal, 9)
                            .padding(.vertical, 4)
                            .background(
                                isChecked ? Color.accentColor.opacity(0.12) : Palette.well,
                                in: Capsule()
                            )
                            .opacity(causesCycle ? 0.4 : 1.0)
                        }
                        .buttonStyle(.plain)
                        .disabled(causesCycle)
                        .help(causesCycle ? "勾选「\(displayLabel)」会产生环路依赖" : "依赖「\(displayLabel)」完成后再启动")
                    }
                }
            }
        }
    }

    @ViewBuilder
    private func dispatchEditor(at idx: Int, node: EditorPipelineNode) -> some View {
        let isEnabled = node.dispatch != nil
        VStack(alignment: .leading, spacing: 8) {
            Toggle(
                "启用动态派发（由规划角色按需生成编码子任务）",
                isOn: Binding(
                    get: { model.nodes[idx].dispatch != nil },
                    set: { on in
                        if on {
                            model.nodes[idx].dependencyUIDs = []
                            model.nodes[idx].dispatch = DispatchWire(agents: ["codex", "claude"], maxTasks: 2)
                        } else {
                            model.nodes[idx].dispatch = nil
                        }
                    }
                )
            )
            .font(.callout)

            if isEnabled, let dispatch = node.dispatch {
                let commonAgents = TaskWire.localAgents + ["agy"]
                let agents = commonAgents + dispatch.agents.filter { !commonAgents.contains($0) }
                VStack(alignment: .leading, spacing: 8) {
                    LazyVGrid(columns: [GridItem(.adaptive(minimum: 105), alignment: .leading)], alignment: .leading) {
                        ForEach(agents, id: \.self) { agent in
                            Toggle(RoleStyle.name(agent), isOn: Binding(
                                get: { dispatch.agents.contains(agent) },
                                set: { toggleDispatchAgent(at: idx, role: agent, include: $0) }
                            ))
                        }
                    }
                    Stepper(
                        "最多 \(dispatch.maxTasks) 项",
                        value: Binding(
                            get: { model.nodes[idx].dispatch?.maxTasks ?? 2 },
                            set: { model.nodes[idx].dispatch?.maxTasks = $0 }
                        ),
                        in: 1...8
                    )
                }
                .toggleStyle(.checkbox)
                .font(.callout)
                .padding(9)
                .background(Palette.well, in: RoundedRectangle(cornerRadius: Radius.row, style: .continuous))
            }
        }
    }

    @ViewBuilder
    private func validationStatusBadge(nodeCount: Int) -> some View {
        switch validationState {
        case .checking:
            HStack(spacing: 6) {
                ProgressView().controlSize(.small)
                Text("正在校验管线拓扑…")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
        case .valid(let stages):
            HStack(spacing: 6) {
                Image(systemName: "checkmark.circle.fill")
                    .foregroundStyle(.green)
                Text("横向管线有效 · \(stages) 阶段 / \(nodeCount) 节点（点击节点编辑）")
                    .font(.caption.weight(.medium))
                    .foregroundStyle(.secondary)
            }
        case .invalid(let message):
            HStack(spacing: 6) {
                Image(systemName: "exclamationmark.triangle.fill")
                    .foregroundStyle(.red)
                Text(message)
                    .font(.caption)
                    .foregroundStyle(.red)
                    .lineLimit(1)
            }
        }
    }

    private func toggleDispatchAgent(at index: Int, role: String, include: Bool) {
        guard var dispatch = model.nodes[index].dispatch else { return }
        if include {
            if !dispatch.agents.contains(role) {
                dispatch.agents.append(role)
            }
        } else {
            dispatch.agents.removeAll { $0 == role }
        }
        model.nodes[index].dispatch = dispatch
    }

    private func runDebouncedValidation(for currentDraft: PipelineWire) async {
        switch PipelineDraftAnalyzer.validateStructure(currentDraft) {
        case .failure(let err):
            validationState = .invalid(err.message)
            return
        case .success(let stages):
            if store.isPreview || store.resolvedExecutableURL == nil {
                validationState = .valid(stages: stages)
                return
            }
            validationState = .checking
            try? await Task.sleep(for: .milliseconds(250))
            guard !Task.isCancelled else { return }
            do {
                try await store.validatePipeline(currentDraft)
                guard !Task.isCancelled else { return }
                validationState = .valid(stages: stages)
            } catch {
                guard !Task.isCancelled else { return }
                validationState = .invalid(error.localizedDescription)
            }
        }
    }
}

// MARK: - Standalone Template Editor Sheet (Used for "存为管线模板…" & Editing Saved Templates)

public struct PipelineEditorView: View {
    @Bindable var store: WorkbenchStore
    var editingTemplateID: UUID?
    let initialPipeline: PipelineWire
    var initialName: String
    var initialSummary: String
    var savesAsTemplateOnly: Bool
    let onApply: (_ name: String, _ pipeline: PipelineWire, _ savedTemplate: SavedPipelineTemplate?) -> Void

    @Environment(\.dismiss) private var dismiss

    @State private var model: PipelineEditorModel
    @State private var selectedIndex: Int = 0
    @State private var validationState: PipelineValidationState = .valid(stages: 4)
    @State private var isPresentingSavePopover = false
    @State private var isConfirmingDiscard = false
    @State private var presetName: String
    @State private var presetSummary: String
    @State private var saveError: String?

    public init(
        store: WorkbenchStore,
        initialPipeline: PipelineWire = PipelinePresets.teamPipeline,
        editingTemplateID: UUID? = nil,
        initialName: String = "",
        initialSummary: String = "",
        savesAsTemplateOnly: Bool = false,
        onApply: @escaping (_ name: String, _ pipeline: PipelineWire, _ savedTemplate: SavedPipelineTemplate?) -> Void = { _, _, _ in }
    ) {
        let normalizedInitial = initialPipeline.nodes.isEmpty ? PipelinePresets.teamPipeline : initialPipeline
        self.store = store
        self.editingTemplateID = editingTemplateID
        self.initialPipeline = normalizedInitial
        self.initialName = initialName
        self.initialSummary = initialSummary
        self.savesAsTemplateOnly = savesAsTemplateOnly
        self.onApply = onApply
        self._model = State(initialValue: PipelineEditorModel(pipeline: normalizedInitial))
        self._presetName = State(initialValue: initialName)
        self._presetSummary = State(initialValue: initialSummary)
        switch PipelineDraftAnalyzer.validateStructure(normalizedInitial) {
        case .success(let stages):
            self._validationState = State(initialValue: .valid(stages: stages))
        case .failure(let err):
            self._validationState = State(initialValue: .invalid(err.message))
        }
    }

    private var currentWire: PipelineWire {
        model.toPipelineWire()
    }

    private var hasUnsavedChanges: Bool {
        currentWire != initialPipeline
    }

    public var body: some View {
        let draftWire = currentWire
        VStack(spacing: 0) {
            HStack(spacing: 12) {
                VStack(alignment: .leading, spacing: 2) {
                    Text(savesAsTemplateOnly ? "提取并保存管线模板" : (editingTemplateID == nil ? "管线编排工作台" : "编辑管线预设"))
                        .font(.headline)
                    Text("按横向阶段（左 → 右）组织角色协作关系，导出的 JSON 与 qiao CLI 完全通用。")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }
                Spacer()
            }
            .padding(.horizontal, 20)
            .padding(.vertical, 14)
            .background(Palette.inspector)

            Divider()

            ScrollView {
                HorizontalPipelineEditorWorkspace(
                    store: store,
                    model: $model,
                    selectedIndex: $selectedIndex,
                    validationState: $validationState,
                    canvasHeight: 196,
                    isCompactInline: false
                )
                .padding(16)
            }
            .background(Palette.canvas)

            Divider()
            footerBar(draftWire: draftWire)
        }
        .frame(width: 900, height: 640)
        .confirmationDialog("放弃未保存的编排修改？", isPresented: $isConfirmingDiscard, titleVisibility: .visible) {
            Button("放弃修改", role: .destructive) {
                dismiss()
            }
            Button("继续编辑", role: .cancel) {}
        } message: {
            Text("当前对阶段节点或依赖关系的修改尚未应用或保存为预设。")
        }
    }

    private func footerBar(draftWire: PipelineWire) -> some View {
        HStack(spacing: 12) {
            if let saveError {
                Text(saveError)
                    .font(.caption)
                    .foregroundStyle(.red)
                    .lineLimit(1)
            }
            Spacer(minLength: 8)

            Button("导出 JSON…") {
                exportJSON(draftWire: draftWire)
            }
            .disabled(!validationState.isValid)

            if !savesAsTemplateOnly && editingTemplateID == nil {
                Button("另存为预设…") {
                    saveError = nil
                    if presetName.isEmpty {
                        presetName = initialName.isEmpty ? "自定义管线 (\(draftWire.nodes.count) 节点)" : initialName
                    }
                    isPresentingSavePopover = true
                }
                .disabled(!validationState.isValid)
                .popover(isPresented: $isPresentingSavePopover, arrowEdge: .top) {
                    savePresetPopover(draftWire: draftWire)
                }
            }

            Button("取消", role: .cancel) {
                if hasUnsavedChanges {
                    isConfirmingDiscard = true
                } else {
                    dismiss()
                }
            }
            .keyboardShortcut(.cancelAction)

            if savesAsTemplateOnly {
                Button("保存为模板…") {
                    saveError = nil
                    if presetName.isEmpty {
                        presetName = initialName.isEmpty ? "自定义管线 (\(draftWire.nodes.count) 节点)" : initialName
                    }
                    isPresentingSavePopover = true
                }
                .buttonStyle(.borderedProminent)
                .keyboardShortcut(.defaultAction)
                .disabled(!validationState.isValid)
                .popover(isPresented: $isPresentingSavePopover, arrowEdge: .top) {
                    savePresetPopover(draftWire: draftWire)
                }
            } else if let editingTemplateID {
                Button("保存更改") {
                    do {
                        let saved = try store.templateStore.save(id: editingTemplateID, name: presetName,
                                                                 summary: presetSummary, pipeline: draftWire)
                        onApply(saved.meta.name, draftWire, saved)
                        dismiss()
                    } catch { saveError = error.localizedDescription }
                }
                .buttonStyle(.borderedProminent)
                .keyboardShortcut(.defaultAction)
                .disabled(!validationState.isValid)
            } else {
                Button("使用此编排") {
                    let label = presetName.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                        ? "自定义编排"
                        : presetName.trimmingCharacters(in: .whitespacesAndNewlines)
                    onApply(label, draftWire, nil)
                    dismiss()
                }
                .buttonStyle(.borderedProminent)
                .keyboardShortcut(.defaultAction)
                .disabled(!validationState.isValid)
            }
        }
        .padding(.horizontal, 20)
        .padding(.vertical, 12)
        .background(Palette.inspector)
    }

    private func savePresetPopover(draftWire: PipelineWire) -> some View {
        VStack(alignment: .leading, spacing: 12) {
            Text(editingTemplateID == nil ? "保存为本地预设" : "更新本地预设")
                .font(.callout.weight(.semibold))

            TextField("预设名称（如：前后端双审管线）", text: $presetName)
                .textFieldStyle(.roundedBorder)

            TextField("简短说明（可选）", text: $presetSummary)
                .textFieldStyle(.roundedBorder)

            if let saveError {
                Text(saveError)
                    .font(.caption)
                    .foregroundStyle(.red)
            }

            HStack {
                Spacer()
                Button("取消") { isPresentingSavePopover = false }
                Button("保存") {
                    do {
                        let saved = try store.templateStore.save(
                            id: editingTemplateID,
                            name: presetName,
                            summary: presetSummary,
                            pipeline: draftWire
                        )
                        isPresentingSavePopover = false
                        onApply(saved.meta.name, draftWire, saved)
                        dismiss()
                    } catch {
                        saveError = error.localizedDescription
                    }
                }
                .buttonStyle(.borderedProminent)
                .disabled(presetName.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
            }
        }
        .padding(16)
        .frame(width: 320)
    }

    private func exportJSON(draftWire: PipelineWire) {
        let panel = NSSavePanel()
        panel.title = "导出管线 JSON"
        panel.nameFieldStringValue = (presetName.isEmpty ? "pipeline" : presetName) + ".json"
        panel.canCreateDirectories = true
        guard panel.runModal() == .OK, let url = panel.url else { return }
        do {
            try PipelineTemplateStore.export(draftWire, to: url)
        } catch {
            saveError = error.localizedDescription
        }
    }
}

/// Simple wrapping horizontal flow layout for upstream dependency capsules.
struct FlowLayout: Layout {
    var spacing: CGFloat = 6

    func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) -> CGSize {
        let maxWidth = proposal.width ?? .infinity
        var x: CGFloat = 0
        var y: CGFloat = 0
        var rowHeight: CGFloat = 0
        var totalWidth: CGFloat = 0

        for subview in subviews {
            let size = subview.sizeThatFits(.unspecified)
            if x > 0 && x + size.width > maxWidth {
                x = 0
                y += rowHeight + spacing
                rowHeight = 0
            }
            totalWidth = max(totalWidth, x + size.width)
            rowHeight = max(rowHeight, size.height)
            x += size.width + spacing
        }
        return CGSize(width: totalWidth, height: y + rowHeight)
    }

    func placeSubviews(in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) {
        var x = bounds.minX
        var y = bounds.minY
        var rowHeight: CGFloat = 0

        for subview in subviews {
            let size = subview.sizeThatFits(.unspecified)
            if x > bounds.minX && x + size.width > bounds.maxX {
                x = bounds.minX
                y += rowHeight + spacing
                rowHeight = 0
            }
            subview.place(at: CGPoint(x: x, y: y), proposal: ProposedViewSize(size))
            rowHeight = max(rowHeight, size.height)
            x += size.width + spacing
        }
    }
}
