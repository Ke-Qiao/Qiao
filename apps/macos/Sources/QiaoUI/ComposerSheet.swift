import QiaoKit
import SwiftUI
import UniformTypeIdentifiers

private enum Template: String, CaseIterable, Identifiable {
    case team
    case dispatch
    case single

    var id: String { rawValue }

    var title: String {
        switch self {
        case .team: return "并行协作"
        case .dispatch: return "按需派发"
        case .single: return "单项任务"
        }
    }

    var summary: String {
        switch self {
        case .team: return "AGY 规划，Claude 与 Codex 同时编写，合并测试后汇报。"
        case .dispatch: return "AGY 读完需求再决定派给谁、派几项。"
        case .single: return "直接交给一个角色，不涉及 Git。"
        }
    }

    var symbol: String {
        switch self {
        case .team: return "person.2"
        case .dispatch: return "arrow.triangle.branch"
        case .single: return "tray"
        }
    }
}

struct ComposerSheet: View {
    @Bindable var store: WorkbenchStore
    var initialProjectPath: String? = nil
    var appendingTo: RunRecord? = nil
    @Environment(\.dismiss) private var dismiss

    @State private var request = ""
    @State private var projectPath = ""
    @State private var template: Template = .team
    @State private var imported: (name: String, pipeline: PipelineWire)?
    @State private var checkCommand = ""
    @State private var showsAdvanced = false
    @State private var startImmediately = true
    @State private var requireModelChoice = false
    @State private var allowCodex = true
    @State private var allowClaude = true
    @State private var maxTasks = 2
    @State private var singleAgent = "agy"
    @State private var error: String?
    @State private var isSubmitting = false
    @State private var isDropTargeted = false

    @FocusState private var requestFocused: Bool

    var body: some View {
        VStack(spacing: 0) {
            ScrollView {
                VStack(alignment: .leading, spacing: 24) {
                    Text(appendingTo.map { "向「\($0.title)」追加任务" } ?? "新建运行")
                        .font(.title2.weight(.semibold))

                    requestEditor

                    if usesProject {
                        field("仓库") { projectPicker }
                    }

                    if appendingTo == nil {
                        field("编排") { templatePicker }
                    } else {
                        rolePicker
                    }

                    if needsCheck {
                        field("集成测试") { checkField }
                    }

                    if appendingTo == nil {
                        DisclosureGroup("更多选项", isExpanded: $showsAdvanced) {
                            advanced
                                .padding(.top, 12)
                        }
                        .font(.callout)
                    }

                    if let error {
                        Label(error, systemImage: "exclamationmark.triangle.fill")
                            .font(.callout)
                            .foregroundStyle(.red)
                            .textSelection(.enabled)
                    }
                }
                .padding(28)
            }

            Divider()

            HStack(spacing: 10) {
                Text("⌘↩ 开始")
                    .font(.caption)
                    .foregroundStyle(.tertiary)
                Spacer()
                Button("取消", role: .cancel) { dismiss() }
                    .keyboardShortcut(.cancelAction)
                Button {
                    guard !isSubmitting else { return }
                    isSubmitting = true
                    Task { await submit() }
                } label: {
                    if isSubmitting || store.isPerformingAction {
                        ProgressView().controlSize(.small)
                    } else {
                        Text(usesProject ? "开始运行" : "交给 \(RoleStyle.name(singleAgent))")
                    }
                }
                .buttonStyle(.borderedProminent)
                .keyboardShortcut(.return, modifiers: .command)
                .disabled(!canSubmit || store.isPerformingAction)
            }
            .padding(.horizontal, 20)
            .padding(.vertical, 14)
        }
        .frame(width: 620, height: appendingTo == nil ? 640 : 410)
        .disabled(isSubmitting)
        .interactiveDismissDisabled(isSubmitting)
        .onAppear {
            if let initialProjectPath, !initialProjectPath.isEmpty, projectPath.isEmpty {
                setProject(URL(fileURLWithPath: initialProjectPath))
            }
            requestFocused = true
        }
    }

    // MARK: Sections

    private var requestEditor: some View {
        let shape = RoundedRectangle(cornerRadius: 12, style: .continuous)
        return ZStack(alignment: .topLeading) {
            TextEditor(text: $request)
                .font(.system(size: 15))
                .lineSpacing(4)
                .scrollContentBackground(.hidden)
                .focused($requestFocused)
                .padding(.horizontal, 10)
                .padding(.vertical, 12)
            if request.isEmpty {
                Text("描述你想完成的改动……\n例如：为服务添加 /ready 就绪探针，并在状态页实时展示结果。")
                    .font(.system(size: 15))
                    .lineSpacing(4)
                    .foregroundStyle(.tertiary)
                    .padding(.horizontal, 15)
                    .padding(.vertical, 12)
                    .allowsHitTesting(false)
            }
        }
        .frame(height: 140)
        .background(Color(nsColor: .textBackgroundColor), in: shape)
        .overlay { shape.strokeBorder(requestFocused ? Color.accentColor.opacity(0.6) : Palette.tileStroke, lineWidth: requestFocused ? 1.5 : 0.5) }
        .animation(.snappy(duration: 0.15), value: requestFocused)
    }

    private var projectPicker: some View {
        let shape = RoundedRectangle(cornerRadius: 10, style: .continuous)
        return HStack(spacing: 12) {
            Image(systemName: projectPath.isEmpty ? "folder.badge.plus" : "folder.fill")
                .font(.system(size: 18))
                .foregroundStyle(projectPath.isEmpty ? Color.secondary : Color.accentColor)
                .frame(width: 26)
            VStack(alignment: .leading, spacing: 2) {
                Text(projectPath.isEmpty ? "选择一个 Git 仓库" : URL(fileURLWithPath: projectPath).lastPathComponent)
                    .font(.callout.weight(.medium))
                Text(projectPath.isEmpty ? "也可以把文件夹拖到这里" : projectPath.abbreviatingHome)
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
                    .truncationMode(.middle)
            }
            Spacer()
            Button(projectPath.isEmpty ? "选择…" : "更改…") {
                if let url = Platform.chooseDirectory(title: "选择 Git 仓库", message: "仓库需要至少有一次提交") {
                    setProject(url)
                }
            }
        }
        .padding(12)
        .background(isDropTargeted ? Color.accentColor.opacity(0.08) : Palette.well, in: shape)
        .overlay {
            if isDropTargeted {
                shape.strokeBorder(Color.accentColor, style: StrokeStyle(lineWidth: 1.5, dash: [5, 4]))
            }
        }
        .dropDestination(for: URL.self) { urls, _ in
            guard let url = urls.first else { return false }
            setProject(url)
            return true
        } isTargeted: { isDropTargeted = $0 }
    }

    private var templatePicker: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack(spacing: 10) {
                ForEach(Template.allCases) { item in
                    TemplateCard(template: item, isSelected: imported == nil && template == item) {
                        imported = nil
                        template = item
                    }
                }
            }
            HStack(spacing: 6) {
                if let imported {
                    Image(systemName: "doc.text.fill")
                        .foregroundStyle(.tint)
                    Text("使用 \(imported.name)（\(imported.pipeline.nodes.count) 个节点）")
                    Button("移除") { self.imported = nil }
                        .buttonStyle(.link)
                } else {
                    Button("从文件导入管线…", action: importPipeline)
                        .buttonStyle(.link)
                }
            }
            .font(.caption)
        }
    }

    private var checkField: some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack(spacing: 8) {
                TextField("cargo test --offline", text: $checkCommand)
                    .font(.system(size: 13, design: .monospaced))
                    .textFieldStyle(.roundedBorder)
                Menu {
                    ForEach(["cargo test --offline", "swift test", "npm test", "pytest", "go test ./..."], id: \.self) { preset in
                        Button(preset) { checkCommand = preset }
                    }
                } label: {
                    Image(systemName: "list.bullet")
                }
                .menuStyle(.borderlessButton)
                .menuIndicator(.hidden)
                .fixedSize()
                .help("常用命令")
            }
            Text("在合并后的工作树中运行，退出码为 0 视为通过。")
                .font(.caption)
                .foregroundStyle(.secondary)
        }
    }

    private var rolePicker: some View {
        HStack {
            TextField("接单角色", text: $singleAgent)
                .textFieldStyle(.roundedBorder)
            Menu("选择角色") {
                let roles = Set((store.inventory?.agents.map(\.id) ?? []) + ["agy", "codex", "claude"])
                ForEach(roles.sorted(), id: \.self) { role in
                    Button(RoleStyle.name(role)) { singleAgent = role }
                }
            }
            .fixedSize()
        }
    }

    @ViewBuilder
    private var advanced: some View {
        VStack(alignment: .leading, spacing: 14) {
            if template == .single && imported == nil {
                rolePicker
            }

            if template == .dispatch && imported == nil {
                HStack(spacing: 16) {
                    Toggle("Codex", isOn: $allowCodex)
                    Toggle("Claude", isOn: $allowClaude)
                    Divider().frame(height: 16)
                    Stepper("最多 \(maxTasks) 项", value: $maxTasks, in: 1...8)
                }
                .toggleStyle(.checkbox)
            }

            if usesProject {
                Toggle("提交后立即启动后台执行器", isOn: $startImmediately)
                    .disabled(projectPath.isEmpty)
                Toggle("编码前由我选择模型", isOn: $requireModelChoice)
            }
        }
        .font(.callout)
    }

    private func field<Content: View>(_ title: String, @ViewBuilder content: () -> Content) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            SectionLabel(title)
            content()
        }
    }

    // MARK: Logic

    private var pipeline: PipelineWire {
        if let imported { return imported.pipeline }
        switch template {
        case .team, .single:
            return PipelinePresets.teamPipeline
        case .dispatch:
            var roles: [String] = []
            if allowCodex { roles.append("codex") }
            if allowClaude { roles.append("claude") }
            return PipelinePresets.dynamicDispatchPipeline(allowedAgents: roles, maxTasks: maxTasks)
        }
    }

    private var usesProject: Bool {
        appendingTo == nil && (imported != nil || template != .single)
    }

    private var needsCheck: Bool {
        usesProject && pipeline.hasIntegrator
    }

    private var canSubmit: Bool {
        guard !request.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { return false }
        if let appendingTo, store.selectedRunID != appendingTo.id || store.snapshot?.canEnqueue != true {
            return false
        }
        if !usesProject { return !singleAgent.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty }
        if template == .dispatch && imported == nil && !allowCodex && !allowClaude { return false }
        if pipeline.requiresProject && projectPath.isEmpty { return false }
        if needsCheck && startImmediately && PipelinePresets.tokenizeCommand(checkCommand).isEmpty { return false }
        return true
    }

    private func setProject(_ url: URL) {
        let path = url.path(percentEncoded: false)
        projectPath = path
        if checkCommand.trimmingCharacters(in: .whitespaces).isEmpty {
            checkCommand = PipelinePresets.suggestedCheckCommand(forProjectPath: path)
        }
    }

    private func importPipeline() {
        guard let url = Platform.chooseFile(title: "导入管线 JSON") else { return }
        do {
            let pipeline = try JSONDecoder().decode(PipelineWire.self, from: Data(contentsOf: url))
            imported = (url.lastPathComponent, pipeline)
            error = nil
        } catch {
            self.error = "无法读取管线文件：\(error.localizedDescription)"
        }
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
            } else if !usesProject {
                try await store.createStandaloneTaskRun(agent: singleAgent, instruction: request)
            } else {
                if imported != nil {
                    try await store.validatePipeline(pipeline)
                }
                try await store.createPipelineRun(
                    title: "",
                    pipeline: pipeline,
                    request: request,
                    projectPath: projectPath.isEmpty ? nil : projectPath,
                    checkCommand: PipelinePresets.tokenizeCommand(checkCommand),
                    requireModelChoice: requireModelChoice,
                    autoStartDriver: startImmediately && !projectPath.isEmpty
                )
            }
            dismiss()
        } catch {
            self.error = error.localizedDescription
        }
    }
}

private struct TemplateCard: View {
    let template: Template
    let isSelected: Bool
    let select: () -> Void

    @State private var hovering = false

    var body: some View {
        let shape = RoundedRectangle(cornerRadius: 11, style: .continuous)
        Button(action: select) {
            VStack(alignment: .leading, spacing: 8) {
                Image(systemName: template.symbol)
                    .font(.system(size: 16, weight: .medium))
                    .foregroundStyle(isSelected ? Color.accentColor : Color.secondary)
                    .frame(height: 20)
                Text(template.title)
                    .font(.callout.weight(.semibold))
                    .foregroundStyle(.primary)
                Text(template.summary)
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .lineLimit(3, reservesSpace: true)
                    .multilineTextAlignment(.leading)
            }
            .padding(12)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(isSelected ? Color.accentColor.opacity(0.08) : (hovering ? Palette.well : Color.clear), in: shape)
            .overlay {
                shape.strokeBorder(isSelected ? Color.accentColor : Palette.hairline, lineWidth: isSelected ? 1.5 : 0.5)
            }
            .contentShape(shape)
        }
        .buttonStyle(.plain)
        .onHover { hovering = $0 }
        .animation(.snappy(duration: 0.15), value: isSelected)
        .accessibilityAddTraits(isSelected ? .isSelected : [])
    }
}

// MARK: - Start Driver

struct StartDriverSheet: View {
    @Bindable var store: WorkbenchStore
    let run: RunRecord
    @Environment(\.dismiss) private var dismiss

    @State private var workDir = ""
    @State private var checkCommand = ""

    var body: some View {
        VStack(alignment: .leading, spacing: 20) {
            VStack(alignment: .leading, spacing: 6) {
                Text("启动后台执行器")
                    .font(.title3.weight(.semibold))
                Text("执行器会在独立的工作树中运行 Codex、Claude 与集成测试。关闭 Qiao 后它仍会继续工作。")
                    .font(.callout)
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
            }

            VStack(alignment: .leading, spacing: 8) {
                SectionLabel("工作树位置")
                HStack {
                    Text(workDir.isEmpty ? "未选择" : workDir.abbreviatingHome)
                        .font(.system(size: 12, design: .monospaced))
                        .lineLimit(1)
                        .truncationMode(.middle)
                        .frame(maxWidth: .infinity, alignment: .leading)
                    Button("更改…") {
                        if let url = Platform.chooseDirectory(title: "选择工作树存放位置", message: "必须位于目标仓库之外") {
                            workDir = url.path(percentEncoded: false)
                        }
                    }
                }
                .padding(10)
                .background(Palette.well, in: RoundedRectangle(cornerRadius: 9, style: .continuous))
            }

            VStack(alignment: .leading, spacing: 8) {
                SectionLabel("集成测试命令")
                TextField("cargo test --offline", text: $checkCommand)
                    .font(.system(size: 13, design: .monospaced))
                    .textFieldStyle(.roundedBorder)
                if requiresCheck && PipelinePresets.tokenizeCommand(checkCommand).isEmpty {
                    Text("这次运行包含集成节点，需要一条测试命令。")
                        .font(.caption)
                        .foregroundStyle(.orange)
                }
            }

            HStack {
                Spacer()
                Button("取消", role: .cancel) { dismiss() }
                    .keyboardShortcut(.cancelAction)
                Button("启动") {
                    let args = PipelinePresets.tokenizeCommand(checkCommand)
                    Task {
                        guard store.selectedRunID == run.id else { dismiss(); return }
                        await store.startDriver(overrideWorkDir: workDir, overrideCheck: args)
                        dismiss()
                    }
                }
                .buttonStyle(.borderedProminent)
                .keyboardShortcut(.defaultAction)
                .disabled(store.selectedRunID != run.id || store.isPerformingAction
                    || workDir.isEmpty || (requiresCheck && PipelinePresets.tokenizeCommand(checkCommand).isEmpty))
            }
        }
        .padding(24)
        .frame(width: 500)
        .onAppear {
            if store.selectedRunID == run.id {
                workDir = store.savedRunConfig?.workDir ?? run.workDirPath
                checkCommand = PipelinePresets.displayCommand(store.savedRunConfig?.check ?? run.checkCommand)
            }
        }
    }

    private var requiresCheck: Bool {
        store.snapshot?.tasks.contains { $0.isIntegrator && $0.status == "queued" } ?? false
    }
}
