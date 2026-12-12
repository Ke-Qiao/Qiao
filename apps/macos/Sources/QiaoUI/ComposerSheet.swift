import AppKit
import QiaoKit
import SwiftUI
import UniformTypeIdentifiers

enum ComposerOrchestrationMode: String, CaseIterable, Identifiable {
    case autoDesign = "auto"
    case customPipeline = "custom"
    case singleTask = "single"

    var id: String { rawValue }

    var title: String {
        switch self {
        case .customPipeline: return "自定义编排"
        case .autoDesign: return "自主编排"
        case .singleTask: return "单项任务"
        }
    }

    var summary: String {
        switch self {
        case .customPipeline: return "从模板开始，在横向画布中编辑阶段和依赖。"
        case .autoDesign: return "描述目标，由 Qiao 拆分任务并选择助手。"
        case .singleTask: return "让本机代理执行一项文本任务，或交给 MCP 会话领取。"
        }
    }

    var symbol: String {
        switch self {
        case .customPipeline: return "point.3.connected.trianglepath.dotted"
        case .autoDesign: return "wand.and.stars"
        case .singleTask: return "tray"
        }
    }
}

struct ComposerSheet: View {
    @Bindable var store: WorkbenchStore
    var projectLabels = ProjectFolderPicker.Labels.current
    var initialProjectPath: String? = nil
    var initialRequest: String = ""
    var initialTitle: String = ""
    var initialMode: String? = nil
    var initialCheck: [String]? = nil
    var initialCheckMode: CheckMode? = nil
    var initialPreviewOptions: PreviewGateOptions? = nil
    var initialPipeline: PipelineWire? = nil
    var initialCapsule: ContextCapsuleWire? = nil
    var ui: UIState?
    var appendingTo: RunRecord? = nil
    var closeSheet: (() -> Void)?
    @Environment(\.dismiss) private var dismiss
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @AppStorage("io.qiao.reduceFlowMotion") private var appReduceMotion = false

    @State private var request = ""
    @State private var capsule: ContextCapsuleWire?
    @State private var usePlaybook = true
    @State private var title = ""
    @State private var projectPath = ""
    @State private var mode: ComposerOrchestrationMode = .autoDesign
    @State private var autoDispatch = DispatchWire.autoDefaults
    @State private var planner = "agy-cli"

    // Inline horizontal custom pipeline state
    @State private var editorModel = PipelineEditorModel(pipeline: PipelinePresets.teamPipeline)
    @State private var selectedNodeIndex = 0
    @State private var validationState: PipelineValidationState = .valid(stages: 4)
    @State private var activeRecipe: RecipeWire?
    @State private var selectedSavedTemplateID: UUID?
    @State private var importedFileName: String?

    // Inline "Save as preset" popover state (no full-screen second editor sheet)
    @State private var isShowingSavePresetPopover = false
    @State private var presetDraftName = ""
    @State private var presetDraftSummary = ""
    @State private var presetSaveNotice: String?

    @State private var checkMode: CheckMode = .auto
    @State private var showsAdvancedVerification = false
    @State private var workDirOverride: String?
    @State private var checkOverride: String?
    @State private var previewCommands = PreviewCommandDraft()
    @State private var checkSuggestion = RepositoryCheckSuggestion()
    @State private var showsAdvanced = false
    @State private var startImmediately = true
    @State private var requireModelChoice = false
    @State private var singleAgent = "agy-cli"
    @State private var error: String?
    @State private var isSubmitting = false
    @State private var isDropTargeted = false
    @State private var didInitialize = false

    @FocusState private var requestFocused: Bool

    fileprivate var minimumSize: CGSize { appendingTo == nil ? CGSize(width: 650, height: 440) : CGSize(width: 450, height: 300) }
    fileprivate var initialSize: CGSize { appendingTo == nil ? CGSize(width: 880, height: 760) : CGSize(width: 560, height: 400) }
    var initialOrchestrationMode: ComposerOrchestrationMode {
        if initialPipeline != nil { return .customPipeline }
        return initialMode.flatMap(ComposerOrchestrationMode.init(rawValue:)) ?? .autoDesign
    }
    private var controlAnimation: Animation? {
        reduceMotion || appReduceMotion ? nil : .snappy(duration: 0.15, extraBounce: 0)
    }
    private func close() { if let closeSheet { closeSheet() } else { dismiss() } }

    private var startsConversation: Bool {
        !store.developerMode && appendingTo == nil && mode == .autoDesign && projectPath.isEmpty
    }

    var body: some View {
        VStack(spacing: 0) {
            ScrollView {
                VStack(alignment: .leading, spacing: Space.l) {
                    headerRow

                    field("任务目标") {
                        requestEditor
                        if appendingTo == nil, let draft = Binding($capsule) {
                            ContextCapsuleCard(capsule: draft, remove: { capsule = nil })
                        }
                    }

                    if appendingTo == nil {
                        if showsProjectField {
                            field(mode == .autoDesign ? projectLabels.section + "（可选）" : projectLabels.section) {
                                projectPicker
                                if !projectPath.isEmpty {
                                    ProjectPlaybookControls(store: store, project: projectPath, enabled: $usePlaybook)
                                        .id(projectPath)
                                }
                            }
                        }

                        field("编排方式") {
                            orchestrationSection
                        }

                        if showsCheckField || (mode == .customPipeline && currentCustomPipeline.needsDriver) {
                            field("验证方式") {
                                if showsCheckField { VerificationModePicker(selection: $checkMode) }
                                if store.developerMode {
                                    advancedVerification
                                } else {
                                    DisclosureGroup("高级验证选项", isExpanded: $showsAdvancedVerification) { advancedVerification }
                                        .onChange(of: checkMode, initial: true) { _, mode in
                                            if mode == .custom { showsAdvancedVerification = true }
                                        }
                                }
                            }
                        }

                        advancedOptions
                    } else {
                        field("接单角色") {
                            singleRoleStrip
                        }
                    }

                    if let error {
                        Label(error, systemImage: "exclamationmark.triangle.fill")
                            .font(.callout)
                            .foregroundStyle(.red)
                            .textSelection(.enabled)
                    }
                }
                .padding(.horizontal, Space.xl)
                .padding(.top, Space.l)
                .padding(.bottom, Space.xxl)
            }

            Divider()

            footerBar
        }
        .background(Palette.canvas)
        .frame(minWidth: minimumSize.width, idealWidth: initialSize.width, maxWidth: .infinity,
               minHeight: minimumSize.height, idealHeight: initialSize.height, maxHeight: .infinity)
        .transaction { transaction in
            if reduceMotion || appReduceMotion {
                transaction.animation = nil
                transaction.disablesAnimations = true
            }
        }
        .disabled(isSubmitting)
        .interactiveDismissDisabled(isSubmitting)
        .onAppear {
            guard !didInitialize else { return }
            didInitialize = true
            capsule = initialCapsule
            title = initialTitle
            showsAdvanced = !initialTitle.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
            if !store.isPreview {
                autoDispatch = DispatchWire(
                    agents: AgentEnablementConfiguration.load().defaultDispatchAgents(),
                    maxTasks: DispatchWire.autoDefaults.maxTasks
                )
            }
            if appendingTo != nil { singleAgent = "agy" }
            store.templateStore.reload()

            if !initialRequest.isEmpty {
                request = initialRequest
            }
            mode = initialOrchestrationMode
            if let initialProjectPath, !initialProjectPath.isEmpty {
                setProject(URL(fileURLWithPath: initialProjectPath))
            }
            if let initialPipeline {
                loadPipeline(initialPipeline)
            }
            if let initialCheck, !initialCheck.isEmpty { checkOverride = PipelinePresets.displayCommand(initialCheck) }
            checkMode = initialCheckMode ?? .legacy(check: initialCheck ?? [])
            if let initialPreviewOptions { previewCommands = PreviewCommandDraft(initialPreviewOptions) }
            requestFocused = request.isEmpty
        }
        .onChange(of: ui?.pendingComposerRecipe, initial: true) { _, recipe in
            if let recipe {
                loadRecipe(recipe)
                ui?.pendingComposerRecipe = nil
            }
        }
        .onChange(of: projectPath) { _, path in ui?.prefilledProjectPath = path.isEmpty ? nil : path }
        .onChange(of: editorModel) { _, newValue in
            let wire = newValue.toPipelineWire()
            if let savedID = selectedSavedTemplateID,
               let saved = store.templateStore.templates.first(where: { $0.id == savedID }),
               saved.pipeline != wire {
                selectedSavedTemplateID = nil
            }
        }
    }

    // MARK: - Header & Request Input

    private var headerRow: some View {
        HStack(alignment: .firstTextBaseline) {
            Text(appendingTo.map { "向「\($0.title)」追加任务" } ?? "新建运行")
                .font(Typo.display)
            Spacer()
        }
    }

    private var requestEditor: some View {
        let shape = RoundedRectangle(cornerRadius: Radius.card, style: .continuous)
        let placeholderText: String = {
            if appendingTo != nil {
                return "描述要追加给该角色的具体任务……"
            }
            switch mode {
            case .autoDesign:
                if startsConversation { return StandardModeCopy.planningPlaceholder }
                return "直接描述你想完成的目标，无需手动拆分阶段……\n例如：梳理当前仓库鉴权链路，补齐刷新令牌过期测试并修复潜在并发竞态。"
            case .customPipeline:
                return "描述你想完成的改动……\n例如：为服务添加 /ready 就绪探针，并在状态页实时展示结果。"
            case .singleTask:
                return "输入直接交给单个 Agent 处理的问题或任务……"
            }
        }()

        return ZStack(alignment: .topLeading) {
            TextEditor(text: $request)
                .font(.system(size: Typo.Size.title))
                .lineSpacing(Space.xs)
                .scrollContentBackground(.hidden)
                .focused($requestFocused)
                .accessibilityLabel("任务目标")
                .padding(Space.s)
            if request.isEmpty {
                Text(placeholderText)
                    .font(.system(size: Typo.Size.title))
                    .lineSpacing(Space.xs)
                    .foregroundStyle(.tertiary)
                    .padding(.horizontal, Space.s + 5)
                    .padding(.vertical, Space.s)
                    .allowsHitTesting(false)
                    .accessibilityHidden(true)
            }
        }
        .frame(height: appendingTo == nil ? 84 : 132)
        .background(Palette.tile, in: shape)
        .overlay {
            shape.strokeBorder(
                requestFocused ? Color.accentColor.opacity(0.65) : Palette.tileStroke,
                lineWidth: requestFocused ? 1.5 : 0.6
            )
        }
        .animation(controlAnimation, value: requestFocused)
    }

    // MARK: - Repository Picker (with Discovered Local Projects Quick Menu)

    private var candidateProjectPaths: [(name: String, path: String)] {
        var seen: Set<String> = []
        var items: [(String, String)] = []
        for ext in store.externalAgentProjects {
            if seen.insert(ext.projectPath).inserted {
                items.append((ext.projectName, ext.projectPath))
            }
        }
        for run in store.runs {
            if let path = run.projectPath, !path.isEmpty, seen.insert(path).inserted {
                items.append((run.projectDisplayName, path))
            }
        }
        return items
    }

    private var projectPicker: some View {
        let shape = RoundedRectangle(cornerRadius: Radius.card, style: .continuous)
        return HStack(spacing: Space.m) {
            Image(systemName: projectPath.isEmpty ? "folder.badge.plus" : "folder.fill")
                .font(.system(size: Typo.Size.title))
                .foregroundStyle(projectPath.isEmpty ? Color.secondary : Color.accentColor)
                .frame(width: 24)
            VStack(alignment: .leading, spacing: 2) {
                Text(
                    projectPath.isEmpty
                        ? projectLabels.title
                        : URL(fileURLWithPath: projectPath).lastPathComponent
                )
                .font(Typo.bodyEmphasis)
                Group {
                    if !projectPath.isEmpty {
                        Text(projectPath.abbreviatingHome)
                    } else {
                        Text(projectLabels.hint)
                    }
                }
                .font(Typo.caption)
                .foregroundStyle(.secondary)
                .lineLimit(1)
                .truncationMode(.middle)
            }
            Spacer()

            if !projectPath.isEmpty && mode == .autoDesign {
                Button("清除") {
                    projectPath = ""
                    checkOverride = nil
                    checkSuggestion = RepositoryCheckSuggestion()
                }
                .buttonStyle(.borderless)
                .font(.caption)
                .foregroundStyle(.secondary)
            }

            if !candidateProjectPaths.isEmpty {
                Menu {
                    ForEach(candidateProjectPaths, id: \.path) { item in
                        Button {
                            setProject(URL(fileURLWithPath: item.path))
                        } label: {
                            Text("\(item.name)  (\(item.path.abbreviatingHome))")
                        }
                    }
                } label: {
                    Label("本机项目", systemImage: "clock.arrow.circlepath")
                }
                .controlSize(.small)
                .fixedSize()
            }

            Button(projectPath.isEmpty ? "选择…" : "更改…") {
                if let url = ProjectFolderPicker.choose() {
                    setProject(url)
                }
            }
            .controlSize(.small)
        }
        .padding(.horizontal, Space.m)
        .padding(.vertical, Space.s)
        .background(isDropTargeted ? Color.accentColor.opacity(Tint.subtle) : Palette.well, in: shape)
        .overlay {
            if isDropTargeted {
                shape.strokeBorder(Color.accentColor, style: StrokeStyle(lineWidth: 1.5, dash: [5, 4]))
            } else {
                shape.strokeBorder(Palette.hairline, lineWidth: 0.5)
            }
        }
        .dropDestination(for: URL.self) { urls, _ in
            guard let url = urls.first, (try? url.resourceValues(forKeys: [.isDirectoryKey]).isDirectory) == true else { return false }
            setProject(url)
            return true
        } isTargeted: { isDropTargeted = $0 }
    }

    // MARK: - Orchestration Mode & Inline Workspace

    private var orchestrationSection: some View {
        VStack(alignment: .leading, spacing: Space.m) {
            HStack(spacing: Space.s) {
                ForEach(ComposerOrchestrationMode.allCases) { item in
                    ModeCard(
                        symbol: item.symbol,
                        title: item.title,
                        summary: item.summary,
                        isSelected: mode == item,
                        animation: controlAnimation
                    ) {
                        mode = item
                    }
                }
            }

            switch mode {
            case .customPipeline:
                inlineCustomPipelineSection
            case .autoDesign:
                autoDesignPreviewCard
                Picker("规划与汇报", selection: $planner) {
                    ForEach(["agy-cli"] + TaskWire.desktopAgents, id: \.self) { agent in
                        Text(RoleStyle.name(agent)).tag(agent)
                    }
                }
                .pickerStyle(.segmented)
                .onChange(of: planner) { _, agent in
                    autoDispatch.agents = TaskWire.desktopAgents.contains(agent)
                        ? [agent] : AgentEnablementConfiguration.load().defaultDispatchAgents()
                }
                if !projectPath.isEmpty {
                    AutoDispatchSettings(dispatch: $autoDispatch)
                }
            case .singleTask:
                singleRoleStrip
            }
        }
    }

    private var inlineCustomPipelineSection: some View {
        VStack(alignment: .leading, spacing: Space.s) {
            // Quick preset bar directly above the inline horizontal canvas
            ScrollView(.horizontal, showsIndicators: false) {
                HStack(spacing: Space.s) {
                    RecipeGalleryView(store: store, project: projectPath.isEmpty ? nil : projectPath,
                                      selected: activeRecipe?.pipeline == currentCustomPipeline ? activeRecipe : nil, load: loadRecipe)

                    PresetPillButton(
                        symbol: "person.2",
                        title: "并行协作",
                        subtitle: "4 阶段",
                        isSelected: activeRecipe == nil && selectedSavedTemplateID == nil && importedFileName == nil
                            && currentCustomPipeline == PipelinePresets.teamPipeline
                    ) {
                        loadTeamPreset()
                    }

                    ForEach(store.templateStore.templates) { saved in
                        SavedTemplateChip(
                            template: saved,
                            isSelected: selectedSavedTemplateID == saved.id,
                            onSelect: {
                                activeRecipe = nil
                                importedFileName = nil
                                selectedSavedTemplateID = saved.id
                                loadPipeline(saved.pipeline)
                                selectedNodeIndex = 0
                            },
                            onReveal: {
                                Platform.reveal(store.templateStore.fileURL(for: saved).path(percentEncoded: false))
                            },
                            onDelete: {
                                if selectedSavedTemplateID == saved.id {
                                    selectedSavedTemplateID = nil
                                }
                                try? store.templateStore.delete(id: saved.id)
                            }
                        )
                    }

                    if let importedFileName {
                        Label("已导入 · \(importedFileName)", systemImage: "doc.badge.gearshape")
                            .font(Typo.caption)
                            .foregroundStyle(.secondary)
                            .padding(.horizontal, Space.s)
                            .padding(.vertical, Space.xs)
                            .background(Palette.well, in: Capsule())
                    }

                    if let presetSaveNotice {
                        Label(presetSaveNotice, systemImage: "checkmark.circle.fill")
                            .font(.caption)
                            .foregroundStyle(.green)
                    }
                }
                .padding(.vertical, 2)
            }

            // Inline Horizontal (`Left -> Right`) Pipeline Canvas + Node Editor (No second window!)
            HorizontalPipelineEditorWorkspace(
                store: store,
                model: $editorModel,
                selectedIndex: $selectedNodeIndex,
                validationState: $validationState,
                canvasHeight: 148,
                isCompactInline: true,
                onImportFile: importPipeline,
                onSaveAsTemplate: {
                    presetDraftName = selectedSavedTemplate?.meta.name ?? importedFileName ?? ""
                    presetDraftSummary = selectedSavedTemplate?.meta.summary ?? ""
                    isShowingSavePresetPopover = true
                }
            )
            .popover(isPresented: $isShowingSavePresetPopover, arrowEdge: .top) {
                savePresetPopover
            }
        }
    }

    private var savePresetPopover: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text("保存管线模板")
                .font(Typo.bodyEmphasis)
            TextField("模板名称", text: $presetDraftName)
                .textFieldStyle(.roundedBorder)
            TextField("简短说明（可选）", text: $presetDraftSummary)
                .textFieldStyle(.roundedBorder)
            HStack {
                Spacer()
                Button("取消") { isShowingSavePresetPopover = false }
                Button("保存") {
                    let trimmed = presetDraftName.trimmingCharacters(in: .whitespacesAndNewlines)
                    guard !trimmed.isEmpty else { return }
                    do {
                        let saved = try store.templateStore.save(
                            id: selectedSavedTemplateID,
                            name: trimmed,
                            summary: presetDraftSummary,
                            symbol: "point.3.connected.trianglepath.dotted",
                            pipeline: editorModel.toPipelineWire()
                        )
                        selectedSavedTemplateID = saved.id
                        importedFileName = nil
                        presetSaveNotice = "已存为「\(saved.meta.name)」"
                        isShowingSavePresetPopover = false
                    } catch {
                        self.error = error.localizedDescription
                    }
                }
                .buttonStyle(.borderedProminent)
                .disabled(presetDraftName.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
            }
        }
        .padding(16)
        .frame(width: 320)
    }

    var autoDesignPreviewCard: some View {
        let shape = RoundedRectangle(cornerRadius: Radius.card, style: .continuous)
        let stages: [(symbol: String, title: String, detail: String)] = startsConversation ? [
            ("text.magnifyingglass", "读取问题", "理解你的目标和限制"),
            ("text.document", "生成方案", "在对话中阅读完整方案"),
            ("bubble.left.and.text.bubble.right", "继续追问或转交落地", "补充细节，或选文件夹开始实施")
        ] : projectPath.isEmpty ? [
            ("text.magnifyingglass", "读取目标", "\(RoleStyle.name(planner)) 读取需求"),
            ("wand.and.stars", "规划与执行", "助手自行安排步骤"),
            ("text.document", "交付结果", "在任务详情查看文本")
        ] : [
            ("wand.and.stars", "拆分任务", "\(RoleStyle.name(planner)) 安排分工和先后顺序"),
            ("arrow.triangle.branch", "执行子任务", "助手分别完成代码改动"),
            ("checkmark.seal", "验证结果", "按所选方式检查改动"),
            ("text.document", "汇报结果", "总结改动和检查结果")
        ]

        return VStack(alignment: .leading, spacing: 14) {
            HStack(spacing: 8) {
                Image(systemName: "sparkles")
                    .font(.system(size: 13, weight: .semibold))
                    .foregroundStyle(Color.accentColor)
                Text(startsConversation ? "自由规划对话（支持多轮追问，可随时转交文件夹落地）" :
                        projectPath.isEmpty ? "\(RoleStyle.name(planner)) 将根据目标规划并交付文本结果" : "\(RoleStyle.name(planner)) 将根据目标拆分并分配任务")
                    .font(.callout.weight(.semibold))
            }

            // Horizontal Left -> Right schematic flow matching Qiao's horizontal pipeline language
            HStack(spacing: 8) {
                ForEach(Array(stages.enumerated()), id: \.offset) { idx, stage in
                    HStack(spacing: 8) {
                        VStack(alignment: .leading, spacing: 4) {
                            HStack(spacing: 6) {
                                Image(systemName: stage.symbol)
                                    .font(.system(size: 12, weight: .semibold))
                                    .foregroundStyle(Color.accentColor)
                                Text(stage.title)
                                    .font(.system(size: 12, weight: .semibold))
                            }
                            Text(stage.detail)
                                .font(.system(size: 11))
                                .foregroundStyle(.secondary)
                                .lineLimit(2)
                        }
                        .padding(10)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .background(Palette.canvas, in: RoundedRectangle(cornerRadius: Radius.row, style: .continuous))
                        .overlay {
                            RoundedRectangle(cornerRadius: Radius.row, style: .continuous)
                                .strokeBorder(Palette.hairline, lineWidth: 0.5)
                        }

                        if idx < stages.count - 1 {
                            Image(systemName: "arrow.right")
                                .font(.system(size: 11, weight: .semibold))
                                .foregroundStyle(.tertiary)
                        }
                    }
                }
            }
        }
        .padding(16)
        .background(Palette.tile, in: shape)
        .overlay {
            shape.strokeBorder(Palette.tileStroke, lineWidth: 0.6)
        }
    }

    private var singleRoleStrip: some View {
        let shape = RoundedRectangle(cornerRadius: Radius.card, style: .continuous)
        let roles = Set((store.inventory?.agents.map(\.id) ?? []) + ["agy"] + TaskWire.localAgents)
            .filter { canAssignSingleTask(to: $0) }.sorted()

        return FlowLayout(spacing: 8) {
            Text("执行代理")
                .font(.caption.weight(.medium))
                .foregroundStyle(.secondary)

            ForEach(roles, id: \.self) { role in
                let active = singleAgent == role
                Button {
                    singleAgent = role
                } label: {
                    HStack(spacing: 6) {
                        RoleGlyph(agent: role, size: 18)
                        Text(role == "agy" ? "AGY 原聊天" : RoleStyle.name(role))
                            .font(.system(size: 12, weight: active ? .semibold : .regular))
                    }
                    .padding(.horizontal, 10)
                    .padding(.vertical, 6)
                    .background(
                        active ? Color.accentColor.opacity(0.12) : Palette.well,
                        in: RoundedRectangle(cornerRadius: Radius.row, style: .continuous)
                    )
                    .overlay {
                        RoundedRectangle(cornerRadius: Radius.row, style: .continuous)
                            .strokeBorder(active ? Color.accentColor : Palette.hairline, lineWidth: active ? 1.2 : 0.5)
                    }
                }
                .buttonStyle(.plain)
            }

            TextField("自定义角色 ID", text: $singleAgent)
                .font(.system(size: 12, design: .monospaced))
                .textFieldStyle(.roundedBorder)
                .frame(width: 128)
                .help("输入 1 至 128 个英文字母、数字、连字符、下划线或点。Codex、Claude 和集成测试通过项目管线运行。")
        }
        .padding(12)
        .background(Palette.tile, in: shape)
        .overlay {
            shape.strokeBorder(Palette.tileStroke, lineWidth: 0.6)
        }
    }

    @ViewBuilder
    private var advancedVerification: some View {
        VStack(alignment: .leading, spacing: Space.s) {
            WorkDirectoryPicker(path: $workDirOverride, defaultLabel: "由 Qiao 创建", allowsReset: true)
            if showsCheckField {
                if checkMode == .custom {
                    CustomCheckField(command: Binding(get: { checkCommand }, set: { checkOverride = $0 }))
                } else if store.developerMode, let configuredCheckLabel, checkMode == .auto {
                    Text(configuredCheckLabel).font(.caption).foregroundStyle(.secondary)
                }
                if store.backendCapabilities.contains(.previewArtifacts) {
                    PreviewCommandFields(draft: $previewCommands)
                }
            }
        }
    }

    private var advancedOptions: some View {
        DisclosureGroup(isExpanded: $showsAdvanced) {
            VStack(alignment: .leading, spacing: Space.m) {
                field("运行标题（可选）") {
                    TextField("默认使用任务目标", text: $title)
                        .textFieldStyle(.roundedBorder)
                        .accessibilityLabel("运行标题")
                }
                if mode != .singleTask {
                    Toggle("提交后立即启动后台执行器", isOn: $startImmediately)
                        .disabled(mode == .customPipeline && !currentCustomPipeline.needsDriver)
                    Toggle("执行前由我确认各代理所用模型", isOn: $requireModelChoice)
                }
            }
            .padding(.top, Space.s)
        } label: {
            HStack(spacing: Space.s) {
                Text("更多运行选项")
                    .font(Typo.bodyEmphasis)
                if !showsAdvanced && !title.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                    Text(title)
                        .font(Typo.callout)
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                }
            }
        }
        .font(Typo.callout)
    }

    // MARK: - Footer

    private var footerBar: some View {
        let reason = submitDisabledReason
        let bezel = RoundedRectangle(cornerRadius: Radius.control, style: .continuous)
        return HStack(spacing: Space.m) {
            if let reason {
                Label(reason, systemImage: "info.circle")
                    .font(Typo.callout)
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
            } else {
                Text("⌘↩ 开始")
                    .font(Typo.caption)
                    .foregroundStyle(.secondary)
            }

            Spacer(minLength: Space.s)

            Button("取消", role: .cancel) { close() }
                .keyboardShortcut(.cancelAction)

            Button {
                guard !isSubmitting else { return }
                isSubmitting = true
                Task { await submit() }
            } label: {
                if isSubmitting || store.isPerformingAction {
                    ProgressView().controlSize(.small)
                } else {
                    switch (appendingTo != nil, mode) {
                    case (true, _):
                        Text("追加给 \(RoleStyle.name(singleAgent))")
                    case (false, .autoDesign):
                        Label(!startImmediately ? "创建运行" : startsConversation ? StandardModeCopy.planningAction : "自主编排并运行",
                              systemImage: "wand.and.stars")
                    case (false, .customPipeline):
                        Text("开始运行")
                    case (false, .singleTask):
                        Text("交给 \(RoleStyle.name(singleAgent))")
                    }
                }
            }
            .buttonStyle(.borderedProminent)
            .keyboardShortcut(.return, modifiers: .command)
            .disabled(reason != nil)
            .background {
                if reason != nil {
                    bezel.fill(Palette.well)
                }
            }
            .overlay {
                if reason != nil {
                    bezel.strokeBorder(Palette.hairline, lineWidth: 1)
                        .allowsHitTesting(false)
                }
            }
            .fixedSize()
        }
        .padding(.horizontal, Space.xl)
        .padding(.vertical, Space.m)
        .background(Palette.inspector)
    }

    private func field<Content: View>(_ title: String, @ViewBuilder content: () -> Content) -> some View {
        VStack(alignment: .leading, spacing: Space.s) {
            SectionLabel(title)
            content()
        }
    }

    // MARK: - Logic & Submission

    static func canAssignInboxTask(to role: String, inventory: InventoryWire?) -> Bool {
        guard role.wholeMatch(of: /[A-Za-z0-9._-]{1,128}/) != nil else { return false }
        let adapter = inventory?.agents.first { $0.id == role }?.adapter ?? TaskWire.adapterKind(for: role)
        return adapter == "mcp"
    }

    static func canAssignSingleTask(to agent: String, appending: Bool, inventory: InventoryWire?) -> Bool {
        if !appending && TaskWire.localAgents.contains(agent) { return true }
        return canAssignInboxTask(to: agent, inventory: inventory)
    }

    private func canAssignSingleTask(to agent: String) -> Bool {
        Self.canAssignSingleTask(to: agent, appending: appendingTo != nil, inventory: store.inventory)
    }

    private var selectedSavedTemplate: SavedPipelineTemplate? {
        guard let selectedSavedTemplateID else { return nil }
        return store.templateStore.templates.first { $0.id == selectedSavedTemplateID }
    }

    private var currentCustomPipeline: PipelineWire {
        editorModel.toPipelineWire()
    }

    private var configuredCheckLabel: String? {
        if mode == .customPipeline && currentCustomPipeline.integratorsHaveChecks { return "使用管线节点的检查步骤" }
        return checkSuggestion.configurationFile.map { "使用 \($0) 的检查步骤" }
    }

    private var checkCommand: String {
        if let checkOverride { return checkOverride }
        if mode == .customPipeline, let recommended = activeRecipe?.recommendedCheck {
            return PipelinePresets.displayCommand(recommended)
        }
        return checkSuggestion.command
    }

    private var previewOptions: PreviewGateOptions {
        showsCheckField && store.backendCapabilities.contains(.previewArtifacts) ? previewCommands.options : .init()
    }

    private var showsProjectField: Bool {
        appendingTo == nil && mode != .singleTask
    }

    private var showsCheckField: Bool {
        guard appendingTo == nil else { return false }
        switch mode {
        case .customPipeline:
            return currentCustomPipeline.hasIntegrator
        case .autoDesign:
            return !projectPath.isEmpty
        case .singleTask:
            return false
        }
    }

    var submitDisabledReason: String? {
        if isSubmitting { return "正在提交任务…" }
        if store.isPerformingAction { return "正在处理当前操作，请稍候。" }
        if request.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty { return "请先填写任务目标。" }
        if let appendingTo, store.selectedRunID != appendingTo.id || store.snapshot?.canEnqueue != true {
            return "当前运行无法追加任务，请重新选择收件箱。"
        }
        if appendingTo != nil || mode == .singleTask {
            return canAssignSingleTask(to: singleAgent)
                ? nil
                : (appendingTo != nil ? "请选择 AGY，或输入有效的 MCP 角色 ID。" : "请选择可用代理，或输入有效的 MCP 角色 ID。")
        }
        if mode == .autoDesign && !projectPath.isEmpty && autoDispatch.agents.isEmpty {
            return "请在派发设置中至少选择一个编码助手。"
        }
        if mode == .customPipeline {
            switch validationState {
            case .checking: return "正在校验管线…"
            case .invalid(let reason): return reason
            case .valid: break
            }
            if currentCustomPipeline.requiresProject && projectPath.isEmpty { return "请为这条管线选择项目文件夹。" }
        }
        if showsCheckField && startImmediately && checkMode.commandIsMissing(checkCommand) {
            return "请填写自定义命令，或选择自动检查。"
        }
        return nil
    }

    private func loadRecipe(_ recipe: RecipeWire) {
        mode = .customPipeline
        activeRecipe = recipe
        selectedSavedTemplateID = nil
        importedFileName = nil
        checkOverride = nil
        selectedNodeIndex = 0
        loadPipeline(recipe.pipeline)
    }

    private func loadTeamPreset() {
        activeRecipe = nil
        selectedSavedTemplateID = nil
        importedFileName = nil
        loadPipeline(PipelinePresets.teamPipeline)
        selectedNodeIndex = 0
    }

    private func setProject(_ url: URL) {
        let path = url.path(percentEncoded: false)
        guard projectPath != path else { return }
        projectPath = path
        checkOverride = nil
        checkSuggestion = store.checkSuggestion(forProjectPath: path)
    }

    private func importPipeline() {
        guard let url = Platform.chooseFile(title: "导入管线 JSON") else { return }
        do {
            let imported = try PipelineTemplateStore.importPipeline(from: url)
            activeRecipe = nil
            selectedSavedTemplateID = nil
            importedFileName = url.deletingPathExtension().lastPathComponent
            loadPipeline(imported)
            selectedNodeIndex = 0
            error = nil
        } catch {
            self.error = "无法读取管线文件：\(error.localizedDescription)"
        }
    }

    private func loadPipeline(_ pipeline: PipelineWire) {
        if initialCapsule == nil { capsule = pipeline.contextCapsule }
        if let disabled = pipeline.disablePlaybook { usePlaybook = !disabled }
        editorModel = PipelineEditorModel(pipeline: pipeline)
    }

    private func submit() async {
        defer { isSubmitting = false }
        error = nil
        do {
            if let appendingTo {
                guard store.selectedRunID == appendingTo.id, store.snapshot?.canEnqueue == true else {
                    error = "当前收件箱已变更，请重新打开追加任务。"
                    return
                }
                try await store.enqueueAdditionalStandaloneTask(agent: singleAgent, instruction: request)
            } else {
                switch mode {
                case .singleTask:
                    try await store.createStandaloneTaskRun(agent: singleAgent, instruction: request, title: title, contextCapsule: capsule)

                case .autoDesign:
                    try await store.createAutoOrchestratedRun(
                        title: title,
                        request: request,
                        projectPath: projectPath.isEmpty ? nil : projectPath,
                        dispatch: planner != "agy-cli" && !projectPath.isEmpty ? autoDispatch :
                            autoDispatch.overrideForAutoRun(hasProject: !projectPath.isEmpty),
                        planner: planner == "agy-cli" ? nil : planner,
                        checkCommand: projectPath.isEmpty ? [] : checkMode.arguments(checkCommand),
                        checkMode: projectPath.isEmpty ? .auto : checkMode,
                        workDirOverride: workDirOverride, previewOptions: previewOptions,
                        requireModelChoice: requireModelChoice,
                        contextCapsule: capsule, disablePlaybook: !usePlaybook,
                        autoStartDriver: startImmediately
                    )

                case .customPipeline:
                    var pipe = currentCustomPipeline
                    // The editable card and switch take precedence over the imported handoff.
                    pipe.contextCapsule = nil
                    pipe.disablePlaybook = nil
                    try await store.validatePipeline(pipe)
                    try await store.createPipelineRun(
                        title: title,
                        pipeline: pipe,
                        request: request,
                        projectPath: projectPath.isEmpty ? nil : projectPath,
                        checkCommand: showsCheckField ? checkMode.arguments(checkCommand) : [],
                        checkMode: showsCheckField ? checkMode : .auto,
                        workDirOverride: workDirOverride, previewOptions: previewOptions,
                        requireModelChoice: requireModelChoice,
                        contextCapsule: capsule, disablePlaybook: !usePlaybook,
                        autoStartDriver: startImmediately
                    )
                }
            }
            close()
        } catch {
            self.error = error.localizedDescription
        }
    }
}

extension View {
    func composerSheet(isPresented: Bool, isSuspended: Bool = false, onDismiss: @escaping () -> Void,
                       content: @escaping () -> ComposerSheet?) -> some View {
        resizableSheet(isPresented: isPresented, isSuspended: isSuspended) { () -> ResizableSheetContent<ComposerSheet>? in
            guard var composer = content() else { return nil }
            composer.closeSheet = onDismiss
            return ResizableSheetContent(view: composer, title: composer.appendingTo == nil ? "新建运行" : "追加任务",
                                         minimum: composer.minimumSize, ideal: composer.initialSize)
        }
    }
}

extension DispatchWire {
    func overrideForAutoRun(hasProject: Bool) -> DispatchWire? {
        hasProject && self != .autoDefaults ? self : nil
    }
}

struct AutoDispatchSettings: View {
    @Binding var dispatch: DispatchWire
    @State private var isExpanded = false
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @AppStorage("io.qiao.reduceFlowMotion") private var appReduceMotion = false

    var body: some View {
        DisclosureGroup(isExpanded: $isExpanded) {
            VStack(alignment: .leading, spacing: Space.s) {
                FlowLayout(spacing: Space.m) {
                    Text("编码助手")
                    ForEach(TaskWire.localAgents, id: \.self) { agent in
                        Toggle(RoleStyle.name(agent), isOn: Binding(
                            get: { dispatch.agents.contains(agent) },
                            set: { enabled in
                                dispatch.agents = TaskWire.localAgents.filter {
                                    $0 == agent ? enabled : dispatch.agents.contains($0)
                                }
                            }
                        ))
                    }
                }
                .toggleStyle(.checkbox)
                Stepper("最多拆成 \(dispatch.maxTasks) 个编码子任务", value: $dispatch.maxTasks, in: 1...8)
                    .fixedSize()
                Text("只有编码子任务计入上限。桌面助手需提前在「代理与服务」中连接。")
                    .font(Typo.caption)
                    .foregroundStyle(.secondary)
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(.top, Space.s)
        } label: {
            HStack(spacing: Space.s) {
                Text("派发设置")
                    .font(Typo.bodyEmphasis)
                if dispatch.agents.isEmpty {
                    Label("请至少选择一个编码助手", systemImage: "exclamationmark.circle")
                        .font(Typo.caption)
                        .foregroundStyle(.orange)
                } else if !isExpanded {
                    Text("\(dispatch.agents.map(RoleStyle.name).joined(separator: "、")) · 最多 \(dispatch.maxTasks) 项")
                        .font(Typo.caption)
                        .foregroundStyle(.secondary)
                        .padding(.horizontal, Space.s)
                        .background(Palette.well, in: Capsule())
                }
            }
        }
        .font(Typo.callout)
        .padding(.horizontal, Space.m)
        .padding(.vertical, Space.s)
        .tileSurface(cornerRadius: Radius.card)
        .transaction { transaction in
            if reduceMotion || appReduceMotion {
                transaction.animation = nil
                transaction.disablesAnimations = true
            }
        }
    }
}

struct ResizableSheetContent<Content: View> {
    let view: Content
    let title: String
    let minimum: CGSize
    let ideal: CGSize
}

extension View {
    func resizableSheet<Content: View>(isPresented: Bool, isSuspended: Bool = false,
                                       content: @escaping () -> ResizableSheetContent<Content>?) -> some View {
        background(ResizableSheetPresenter(isPresented: isPresented, isSuspended: isSuspended, content: content)
            .frame(width: 0, height: 0))
    }
}

// AppKit owns the resize limits and keeps the same SwiftUI content as the user drags an edge.
private struct ResizableSheetPresenter<Content: View>: NSViewRepresentable {
    let isPresented: Bool
    let isSuspended: Bool
    let content: () -> ResizableSheetContent<Content>?

    func makeNSView(context: Context) -> Anchor { Anchor() }
    func updateNSView(_ anchor: Anchor, context: Context) {
        anchor.presentation = self
        anchor.synchronize()
    }
    static func dismantleNSView(_ anchor: Anchor, coordinator: ()) {
        anchor.presentation = nil
        anchor.endSheet()
    }

    final class Anchor: NSView {
        var presentation: ResizableSheetPresenter?
        private var sheet: NSPanel?

        override func viewDidMoveToWindow() {
            super.viewDidMoveToWindow()
            synchronize()
        }

        func synchronize() {
            guard let presentation, presentation.isPresented else { endSheet(); return }
            guard let parent = window else { return }
            if presentation.isSuspended {
                // Keep the hosting view and its unsent draft while the operator inspects a run.
                if let sheet, let owner = sheet.sheetParent {
                    owner.endSheet(sheet)
                    sheet.orderOut(nil)
                }
                return
            }
            if let sheet {
                if sheet.sheetParent == nil { parent.beginSheet(sheet) }
                return
            }
            guard let content = presentation.content() else { return }
            let minimum = content.minimum, ideal = content.ideal
            let size = parent.screen.map { screen in
                CGSize(width: max(minimum.width, min(ideal.width, screen.visibleFrame.width - 32)),
                       height: max(minimum.height, min(ideal.height, screen.visibleFrame.height - 64)))
            } ?? ideal
            let panel = NSPanel(contentRect: CGRect(origin: .zero, size: size), styleMask: [.titled, .resizable],
                                backing: .buffered, defer: false)
            sheet = panel
            panel.title = content.title
            panel.titleVisibility = .hidden
            panel.isReleasedWhenClosed = false
            let container = NSView(frame: CGRect(origin: .zero, size: size))
            let host = NSHostingView(rootView: content.view.background(Color(nsColor: .windowBackgroundColor)))
            host.frame = container.bounds
            host.autoresizingMask = [.width, .height]
            container.addSubview(host)
            panel.contentView = container
            parent.beginSheet(panel)
            panel.contentMinSize = minimum
        }

        func endSheet() {
            guard let sheet else { return }
            self.sheet = nil
            sheet.sheetParent?.endSheet(sheet)
            sheet.orderOut(nil)
        }
    }
}

// MARK: - Supporting Cards & Pills

private struct ModeCard: View {
    let symbol: String
    let title: String
    let summary: String
    let isSelected: Bool
    let animation: Animation?
    let select: () -> Void

    @State private var hovering = false

    var body: some View {
        let shape = RoundedRectangle(cornerRadius: Radius.card, style: .continuous)
        Button(action: select) {
            VStack(alignment: .leading, spacing: Space.xs) {
                HStack {
                    Image(systemName: symbol)
                        .foregroundStyle(isSelected ? Color.accentColor : Color.secondary)
                    Spacer()
                    if isSelected {
                        Image(systemName: "checkmark.circle.fill")
                            .foregroundStyle(Color.accentColor)
                            .accessibilityHidden(true)
                    }
                }
                .font(.system(size: Typo.Size.title, weight: .medium))
                .frame(height: 18)
                Text(title)
                    .font(Typo.bodyEmphasis)
                    .foregroundStyle(.primary)
                Text(summary)
                    .font(Typo.caption)
                    .foregroundStyle(.secondary)
                    .lineLimit(2, reservesSpace: true)
                    .multilineTextAlignment(.leading)
            }
            .padding(Space.m)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(
                hovering && !isSelected ? Palette.well : Palette.tile,
                in: shape
            )
            .overlay {
                shape.strokeBorder(isSelected ? Color.accentColor : Palette.tileStroke, lineWidth: isSelected ? 1.5 : 0.6)
            }
            .contentShape(shape)
        }
        .buttonStyle(.plain)
        .onHover { hovering = $0 }
        .animation(animation, value: isSelected)
        .accessibilityAddTraits(isSelected ? .isSelected : [])
    }
}

private struct PresetPillButton: View {
    let symbol: String
    let title: String
    let subtitle: String
    let isSelected: Bool
    let action: () -> Void

    @State private var hovering = false

    var body: some View {
        let shape = RoundedRectangle(cornerRadius: Radius.row, style: .continuous)
        Button(action: action) {
            HStack(spacing: Space.xs) {
                Image(systemName: symbol)
                    .font(Typo.callout)
                    .foregroundStyle(isSelected ? Color.accentColor : Color.secondary)
                Text(title)
                    .font(Typo.callout)
                    .foregroundStyle(.primary)
                    .lineLimit(1)
                Text(subtitle)
                    .font(Typo.caption)
                    .foregroundStyle(.secondary)
            }
            .padding(.horizontal, Space.s)
            .padding(.vertical, Space.xs)
            .background(hovering || isSelected ? Palette.well : Palette.tile, in: shape)
            .overlay {
                shape.strokeBorder(isSelected ? Color.accentColor : Palette.hairline, lineWidth: isSelected ? 1 : 0.5)
            }
            .contentShape(shape)
        }
        .buttonStyle(.plain)
        .onHover { hovering = $0 }
        .accessibilityAddTraits(isSelected ? .isSelected : [])
    }
}

private struct SavedTemplateChip: View {
    let template: SavedPipelineTemplate
    let isSelected: Bool
    let onSelect: () -> Void
    let onReveal: () -> Void
    let onDelete: () -> Void

    var body: some View {
        PresetPillButton(
            symbol: template.meta.symbol,
            title: template.meta.name,
            subtitle: "\(template.pipeline.nodes.count) 节点",
            isSelected: isSelected,
            action: onSelect
        )
        .contextMenu {
            Button("在访达中显示 JSON", action: onReveal)
            Divider()
            Button("删除模板", role: .destructive, action: onDelete)
        }
    }
}

enum ProjectFolderPicker {
    struct Labels {
        let section: String
        let title: String
        let hint: String
        static let current = Self(section: "项目文件夹", title: ProjectFolderPicker.title, hint: ProjectFolderPicker.message)
    }
    static let title = "选择项目文件夹"
    static let message = "支持普通文件夹（隔离副本 + 自动备份，不生成 .git）或 Git 仓库"

    @MainActor static func choose() -> URL? {
        Platform.chooseDirectory(title: title, message: message)
    }
}

extension CheckMode {
    var title: String {
        switch self {
        case .auto: "自动检查（推荐）"
        case .aiReviewOnly: "仅 AI 审查（免测试命令）"
        case .custom: "自定义命令"
        }
    }

    func arguments(_ command: String) -> [String] {
        guard self == .custom, !command.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { return [] }
        return PipelinePresets.tokenizeCommand(command, preservingShellSyntax: true)
    }

    func commandIsMissing(_ command: String) -> Bool {
        self == .custom && arguments(command).first?.isEmpty != false
    }
}

struct VerificationModePicker: View {
    @Binding var selection: CheckMode

    var body: some View {
        Picker("验证方式", selection: $selection) {
            ForEach(CheckMode.allCases, id: \.self) { mode in Text(mode.title).tag(mode) }
        }
        .labelsHidden()
        .fixedSize()
    }
}

struct CustomCheckField: View {
    @Binding var command: String

    var body: some View {
        HStack {
            TextField("输入自定义命令，例如 npm run lint && npm test", text: $command)
                .textFieldStyle(.roundedBorder)
                .font(.callout.monospaced())
                .accessibilityLabel("自定义检查命令")
            Menu("常用命令") {
                ForEach(["cargo test --offline", "swift test", "npm test", "pytest", "go test ./..."], id: \.self) { preset in
                    Button(preset) { command = preset }
                }
            }
            .fixedSize()
        }
    }
}

private struct WorkDirectoryPicker: View {
    @Binding var path: String?
    let defaultLabel: String
    let allowsReset: Bool

    var body: some View {
        HStack(spacing: Space.s) {
            Text("工作副本位置").font(.callout)
            Text(path?.abbreviatingHome ?? defaultLabel)
                .font(.caption.monospaced())
                .lineLimit(1)
                .truncationMode(.middle)
                .frame(maxWidth: .infinity, alignment: .leading)
            if allowsReset, path != nil {
                Button("恢复默认") { path = nil }
            }
            Button("更改…") {
                if let url = Platform.chooseDirectory(title: "选择工作副本存放位置", message: "请选择项目文件夹以外的位置") {
                    path = url.path(percentEncoded: false)
                }
            }
        }
    }
}

// MARK: - Start Driver

struct StartDriverSheet: View {
    @Bindable var store: WorkbenchStore
    let run: RunRecord
    @Environment(\.dismiss) private var dismiss

    @State private var workDir = ""
    @State private var checkMode: CheckMode = .auto
    @State private var checkCommand = ""
    @State private var previewCommands = PreviewCommandDraft()
    @State private var showsAdvanced = false

    private var hasIntegrator: Bool {
        store.snapshot?.tasks.contains(where: \.isIntegrator) == true
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 20) {
            VStack(alignment: .leading, spacing: 6) {
                Text("启动后台执行器").font(.title3.weight(.semibold))
                Text("Qiao 会在独立的工作空间里处理任务。关闭 Qiao 后，任务仍会继续。")
                    .font(.callout)
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
            }
            if hasIntegrator {
                SectionLabel("验证方式")
                VerificationModePicker(selection: $checkMode)
            }

            if store.developerMode {
                advancedVerification
            } else {
                DisclosureGroup("高级验证选项", isExpanded: $showsAdvanced) { advancedVerification }
                    .onChange(of: checkMode, initial: true) { _, mode in
                        if mode == .custom { showsAdvanced = true }
                    }
            }
            HStack {
                Spacer()
                Button("取消", role: .cancel) { dismiss() }
                    .keyboardShortcut(.cancelAction)
                Button("启动") {
                    let mode: CheckMode = hasIntegrator ? checkMode : .auto
                    Task {
                        guard store.selectedRunID == run.id else { dismiss(); return }
                        await store.startDriver(overrideWorkDir: workDir, overrideCheck: mode.arguments(checkCommand),
                                                checkMode: mode, overridePreviewOptions: store.backendCapabilities.contains(.previewArtifacts)
                                                    ? previewCommands.options : .init())
                        dismiss()
                    }
                }
                .buttonStyle(.borderedProminent)
                .keyboardShortcut(.defaultAction)
                .disabled(store.selectedRunID != run.id || store.isPerformingAction || workDir.isEmpty
                    || (hasIntegrator && checkMode.commandIsMissing(checkCommand)))
            }
        }
        .padding(24)
        .frame(width: 500)
        .onAppear {
            guard store.selectedRunID == run.id else { return }
            let config = store.savedRunConfig
            workDir = config?.workDir ?? run.workDirPath
            let saved = config?.check ?? run.checkCommand
            checkMode = (config?.effectiveCheckMode ?? run.checkMode).editorSelection(check: saved)
            let project = store.snapshot?.project?.root ?? run.projectPath
            checkCommand = saved.isEmpty ? (project.map { store.checkSuggestion(forProjectPath: $0).command } ?? "")
                : PipelinePresets.displayCommand(saved)
            previewCommands = PreviewCommandDraft(config?.previewOptions ?? run.previewOptions)
        }
    }

    private var advancedVerification: some View {
        VStack(alignment: .leading, spacing: 8) {
            WorkDirectoryPicker(path: Binding(get: { workDir }, set: { workDir = $0 ?? run.workDirPath }),
                                defaultLabel: run.workDirPath, allowsReset: false)
            if hasIntegrator {
                if checkMode == .custom { CustomCheckField(command: $checkCommand) }
                if store.backendCapabilities.contains(.previewArtifacts) { PreviewCommandFields(draft: $previewCommands) }
            }
        }
    }
}
