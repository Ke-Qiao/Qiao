import AppKit
import QiaoKit
import SwiftUI

// MARK: - Magpie-Style Agent Management Section

struct AgentSettingsSection: View {
    @Bindable var store: WorkbenchStore
    let catalogModels: [String: [String]]
    let catalogSources: [String: String]
    let isProbingCatalog: Bool
    let searchQuery: String
    let onRefreshCatalog: () -> Void
    let onBackendConfigChanged: () -> Void

    @State private var enablement = AgentEnablementConfiguration.load()
    @State private var isUnconfiguredExpanded = true
    @State private var isInstallExpanded: Bool
    @State private var busyHosts: Set<String> = []
    @State private var actionError: String?
    @State private var inspectedAgentID: String?
    @State private var copiedTag: String?
    @State private var isCheckingAuth = false

    init(
        store: WorkbenchStore,
        catalogModels: [String: [String]],
        catalogSources: [String: String],
        isProbingCatalog: Bool,
        searchQuery: String,
        initialInstallExpanded: Bool = false,
        onRefreshCatalog: @escaping () -> Void,
        onBackendConfigChanged: @escaping () -> Void
    ) {
        self.store = store
        self.catalogModels = catalogModels
        self.catalogSources = catalogSources
        self.isProbingCatalog = isProbingCatalog
        self.searchQuery = searchQuery
        self._isInstallExpanded = State(initialValue: initialInstallExpanded)
        self.onRefreshCatalog = onRefreshCatalog
        self.onBackendConfigChanged = onBackendConfigChanged
    }

    private var resolvedAgents: [AgentEnvironmentItemWire] {
        if let env = store.agentEnvironment, !env.agents.isEmpty {
            return env.agents
        }
        return Self.fallbackAgents(from: store)
    }

    private var activeAgents: [AgentEnvironmentItemWire] {
        resolvedAgents.filter { item in
            if item.isNative {
                return item.isInstalled && enablement.isEnabled(item.id)
            }
            if item.isMCPHost {
                return item.mcpSetup?.configured == true || !item.sessions.isEmpty
            }
            return false
        }
    }

    private var unconfiguredAgents: [AgentEnvironmentItemWire] {
        resolvedAgents.filter { item in
            if item.isNative {
                return item.isInstalled && !enablement.isEnabled(item.id)
            }
            if item.isMCPHost {
                return item.isInstalled && item.mcpSetup?.configured != true && item.sessions.isEmpty
            }
            return item.isInstalled
        }
    }

    private var installableAgents: [AgentInstallCatalogEntry] {
        AgentInstallCatalog.uninstalledEntries(given: resolvedAgents)
    }

    private var inspectedAgent: AgentEnvironmentItemWire? {
        guard let inspectedAgentID else { return nil }
        return resolvedAgents.first { $0.id == inspectedAgentID }
    }

    private var shouldShowInstallExpanded: Bool {
        if isInstallExpanded { return true }
        let q = searchQuery.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !q.isEmpty else { return false }
        return installableAgents.contains { entry in
            entry.displayName.localizedStandardContains(q)
                || entry.id.localizedStandardContains(q)
                || entry.methods.contains { $0.command.localizedStandardContains(q) || $0.label.localizedStandardContains(q) }
        }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: Space.m) {
            headerBar

            if let actionError {
                HStack(spacing: Space.s) {
                    Image(systemName: "exclamationmark.triangle.fill")
                        .foregroundStyle(.orange)
                        .font(Typo.callout)
                    Text(actionError)
                        .font(Typo.callout)
                        .foregroundStyle(.primary)
                        .fixedSize(horizontal: false, vertical: true)
                    Spacer(minLength: Space.s)
                    Button {
                        self.actionError = nil
                    } label: {
                        Image(systemName: "xmark")
                            .font(Typo.caption.weight(.semibold))
                            .foregroundStyle(.secondary)
                    }
                    .buttonStyle(.plain)
                }
                .padding(.horizontal, Space.m)
                .padding(.vertical, Space.s)
                .background(Color.orange.opacity(Tint.subtle), in: RoundedRectangle(cornerRadius: Radius.row, style: .continuous))
                .overlay {
                    RoundedRectangle(cornerRadius: Radius.row, style: .continuous)
                        .strokeBorder(Color.orange.opacity(0.28), lineWidth: 0.6)
                }
            }

            // 1. Active / Configured Agents
            SettingsSectionGroup(title: nil) {
                if activeAgents.isEmpty {
                    SettingsRow(
                        title: "暂无已启用或已接入的 Agent",
                        subtitle: "在下方「未设置」中开启开关即可启用原生执行器或写入 MCP 宿主配置。"
                    ) {
                        EmptyView()
                    }
                } else {
                    ForEach(activeAgents) { item in
                        agentRow(for: item)
                    }
                }
            }

            // 2. Magpie-style centered collapse/expand bar + "未设置" section
            if !unconfiguredAgents.isEmpty {
                HStack {
                    Spacer()
                    Button {
                        withAnimation(.snappy(duration: 0.18)) {
                            isUnconfiguredExpanded.toggle()
                        }
                    } label: {
                        HStack(spacing: Space.xs) {
                            Text(isUnconfiguredExpanded ? "收起" : "展开未设置 (\(unconfiguredAgents.count))")
                                .font(Typo.callout.weight(.medium))
                            Image(systemName: isUnconfiguredExpanded ? "chevron.up" : "chevron.down")
                                .font(.system(size: Typo.Size.micro, weight: .semibold))
                        }
                        .foregroundStyle(.secondary)
                        .padding(.horizontal, Space.m)
                        .padding(.vertical, Space.xs)
                        .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    Spacer()
                }
                .padding(.top, -Space.xs)

                if isUnconfiguredExpanded {
                    SettingsSectionGroup(title: "未设置") {
                        ForEach(unconfiguredAgents) { item in
                            agentRow(for: item)
                        }
                    }
                }
            }

            // 3. Magpie-style "安装其他 Agent (N)" collapsible card list
            if !installableAgents.isEmpty {
                installOtherAgentsSection
            }
        }
        .onAppear {
            if !store.isPreview {
                enablement = .load()
            }
        }
        .onReceive(NotificationCenter.default.publisher(for: AgentEnablementConfiguration.didChangeNotification)) { _ in
            if !store.isPreview {
                enablement = .load()
            }
        }
        .sheet(isPresented: Binding(
            get: { inspectedAgent != nil },
            set: { if !$0 { inspectedAgentID = nil } }
        )) {
            if let agent = inspectedAgent {
                AgentDetailSheet(
                    store: store,
                    agent: agent,
                    catalogModels: catalogModels[agent.id] ?? [],
                    catalogSource: catalogSources[agent.id],
                    isEnabled: agent.isNative ? enablement.isEnabled(agent.id) : (agent.mcpSetup?.configured == true),
                    isBusy: agent.mcpHost.map { busyHosts.contains($0) } ?? false,
                    onToggleNative: { enabled in toggleNative(agent.id, enabled: enabled) },
                    onToggleMCPHost: { enabled in
                        if let host = agent.mcpHost {
                            Task { await toggleMCPHost(host, enable: enabled) }
                        }
                    },
                    onRefreshCatalog: onRefreshCatalog,
                    onRefreshAuth: { Task { await runAuthCheck() } },
                    onBackendConfigChanged: onBackendConfigChanged,
                    onClose: { inspectedAgentID = nil }
                )
            }
        }
    }

    // MARK: - Header Bar

    private var headerBar: some View {
        HStack(alignment: .center, spacing: Space.m) {
            Text("开启「启用 / 接入」后，原生 CLI 会参与自动编排并沿用所选默认模型；MCP 宿主会自动写入 Qiao 运行库配置。")
                .font(Typo.callout)
                .foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)

            Spacer(minLength: Space.s)

            HStack(spacing: Space.xs) {
                Button {
                    guard !store.isPreview else { return }
                    Task { await runAuthCheck() }
                } label: {
                    HStack(spacing: Space.xs) {
                        if isCheckingAuth {
                            ProgressView()
                                .controlSize(.mini)
                        } else {
                            Image(systemName: "person.badge.shield.checkmark")
                                .font(Typo.caption)
                        }
                        Text(isCheckingAuth ? "检查中…" : "检查登录态")
                            .font(Typo.callout.weight(.medium))
                    }
                    .foregroundStyle(.secondary)
                    .padding(.horizontal, Space.s)
                    .padding(.vertical, 5)
                    .background(Palette.well, in: RoundedRectangle(cornerRadius: Radius.control, style: .continuous))
                    .overlay {
                        RoundedRectangle(cornerRadius: Radius.control, style: .continuous)
                            .strokeBorder(Palette.tileStroke, lineWidth: 0.6)
                    }
                }
                .buttonStyle(.plain)
                .disabled(isCheckingAuth || store.isProbingAgentEnvironment)
                .help("非交互式检查本机 Codex 与 Claude CLI 登录状态")

                Button {
                    guard !store.isPreview else { return }
                    store.refreshExecutableLocation()
                    Task {
                        await store.refreshEnvironmentDiagnostics()
                        onRefreshCatalog()
                    }
                } label: {
                    Group {
                        if store.isProbingAgentEnvironment && !isCheckingAuth {
                            ProgressView().controlSize(.mini)
                        } else {
                            Image(systemName: "arrow.clockwise")
                                .font(Typo.callout.weight(.medium))
                        }
                    }
                    .foregroundStyle(.secondary)
                    .frame(width: 28, height: 26)
                    .background(Palette.well, in: RoundedRectangle(cornerRadius: Radius.control, style: .continuous))
                    .overlay {
                        RoundedRectangle(cornerRadius: Radius.control, style: .continuous)
                            .strokeBorder(Palette.tileStroke, lineWidth: 0.6)
                    }
                }
                .buttonStyle(.plain)
                .disabled(store.isProbingAgentEnvironment)
                .help("重新检测本机 Agent、版本与 MCP 配置")
                .accessibilityLabel("重新检测")
            }
        }
        .padding(.horizontal, Space.xs)
    }

    // MARK: - Agent Row (Magpie Anatomy)

    private func agentRow(for item: AgentEnvironmentItemWire) -> some View {
        let host = item.mcpHost
        let isHostBusy = host.map { busyHosts.contains($0) } ?? false

        return HStack(alignment: .center, spacing: Space.m) {
            RoleGlyph(agent: item.id, size: 30)

            VStack(alignment: .leading, spacing: 3) {
                HStack(alignment: .firstTextBaseline, spacing: 6) {
                    Text(Self.displayTitle(for: item))
                        .font(Typo.bodyEmphasis)
                        .foregroundStyle(.primary)
                        .lineLimit(1)

                    if let version = item.versionSummary {
                        Text(version)
                            .font(Typo.caption.monospaced())
                            .foregroundStyle(.secondary)
                            .lineLimit(1)
                    }

                    if item.isNative && !item.versionSupported, let min = item.minVersion {
                        Text("需 ≥ \(min)")
                            .font(.system(size: Typo.Size.caption2, weight: .medium))
                            .foregroundStyle(.orange)
                            .padding(.horizontal, 6)
                            .padding(.vertical, 1)
                            .background(Color.orange.opacity(Tint.fill), in: Capsule())
                    } else if item.isMCPHost, item.mcpSetup?.configured == true, item.mcpSetup?.libraryMatches == false {
                        Text("运行库路径不同")
                            .font(.system(size: Typo.Size.caption2, weight: .medium))
                            .foregroundStyle(.orange)
                            .padding(.horizontal, 6)
                            .padding(.vertical, 1)
                            .background(Color.orange.opacity(Tint.fill), in: Capsule())
                    }
                }

                HStack(spacing: 5) {
                    let status = statusPresentation(for: item)
                    Circle()
                        .fill(status.dotColor)
                        .frame(width: 6, height: 6)
                    Text(status.text)
                        .font(Typo.caption)
                        .foregroundStyle(status.isWarning ? Color.orange : Color.secondary)
                        .lineLimit(1)
                        .truncationMode(.tail)
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)

            HStack(spacing: Space.m) {
                Button {
                    inspectedAgentID = item.id
                } label: {
                    HStack(spacing: 3) {
                        Text("详情")
                        Image(systemName: "chevron.right")
                            .font(.system(size: Typo.Size.micro, weight: .semibold))
                    }
                    .font(Typo.callout)
                    .foregroundStyle(.secondary)
                    .padding(.horizontal, Space.xs)
                    .padding(.vertical, 4)
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .help("查看 \(Self.displayTitle(for: item)) 的路径、配置与高级选项")

                if item.isNative {
                    AgentInlineModelMenu(
                        role: item.id,
                        models: catalogModels[item.id] ?? [],
                        isProbing: isProbingCatalog,
                        preview: store.isPreview
                    )

                    Toggle("", isOn: Binding(
                        get: { enablement.isEnabled(item.id) },
                        set: { toggleNative(item.id, enabled: $0) }
                    ))
                    .toggleStyle(.switch)
                    .labelsHidden()
                    .controlSize(.small)
                    .accessibilityLabel("启用 \(Self.displayTitle(for: item))")
                } else if item.isMCPHost, let host {
                    if isHostBusy {
                        ProgressView()
                            .controlSize(.small)
                            .frame(width: 34, height: 20)
                    } else {
                        Toggle("", isOn: Binding(
                            get: { item.mcpSetup?.configured == true },
                            set: { newValue in
                                guard !store.isPreview else { return }
                                Task { await toggleMCPHost(host, enable: newValue) }
                            }
                        ))
                        .toggleStyle(.switch)
                        .labelsHidden()
                        .controlSize(.small)
                        .disabled(!store.isPreview && !store.backendCapabilities.contains(.setupHost))
                        .accessibilityLabel("接入 \(Self.displayTitle(for: item)) MCP")
                    }
                } else {
                    Text("仅发现")
                        .font(Typo.callout)
                        .foregroundStyle(.tertiary)
                        .frame(minWidth: 46, alignment: .trailing)
                }
            }
        }
        .padding(.horizontal, Space.l)
        .padding(.vertical, 11)
        .frame(minHeight: 58)
    }

    // MARK: - Install Other Agents Section (Magpie Screenshot 2)

    private var installOtherAgentsSection: some View {
        VStack(alignment: .leading, spacing: Space.s) {
            Button {
                withAnimation(.snappy(duration: 0.18)) {
                    isInstallExpanded.toggle()
                }
            } label: {
                HStack(spacing: 6) {
                    Text("安装其他 Agent (\(installableAgents.count))")
                        .font(Typo.callout.weight(.medium))
                        .foregroundStyle(.secondary)
                    Image(systemName: shouldShowInstallExpanded ? "chevron.up" : "chevron.down")
                        .font(.system(size: Typo.Size.micro, weight: .semibold))
                        .foregroundStyle(.tertiary)
                }
                .padding(.horizontal, Space.xs)
                .padding(.vertical, 2)
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)

            if shouldShowInstallExpanded {
                Text("在终端运行任一命令，安装后点击上方刷新即可列在这里。npm 命令需要 Node.js (nodejs.org)。")
                    .font(Typo.caption)
                    .foregroundStyle(.secondary)
                    .padding(.horizontal, Space.xs)

                VStack(spacing: Space.s) {
                    ForEach(installableAgents) { entry in
                        installCard(for: entry)
                    }
                }
            }
        }
        .padding(.top, Space.xs)
    }

    private func installCard(for entry: AgentInstallCatalogEntry) -> some View {
        let cardShape = RoundedRectangle(cornerRadius: Radius.card, style: .continuous)
        return HStack(alignment: entry.methods.count > 1 ? .top : .center, spacing: Space.m) {
            HStack(spacing: Space.s) {
                RoleGlyph(agent: entry.id, size: 22)
                VStack(alignment: .leading, spacing: 2) {
                    Text(entry.displayName)
                        .font(Typo.bodyEmphasis)
                        .foregroundStyle(.primary)
                        .lineLimit(1)
                    if let badge = entry.supportBadge {
                        Text(badge)
                            .font(.system(size: Typo.Size.caption2, weight: .medium))
                            .foregroundStyle(Color.accentColor)
                    }
                }
            }
            .frame(width: 146, alignment: .leading)
            .padding(.top, entry.methods.count > 1 ? 4 : 0)

            VStack(spacing: Space.xs) {
                ForEach(entry.methods) { method in
                    HStack(spacing: Space.s) {
                        Text(method.label)
                            .font(Typo.caption)
                            .foregroundStyle(.secondary)
                            .frame(width: 58, alignment: .leading)
                            .lineLimit(1)

                        HStack {
                            Text(method.command)
                                .font(Typo.mono)
                                .foregroundStyle(.primary.opacity(0.88))
                                .lineLimit(1)
                                .truncationMode(.middle)
                                .textSelection(.enabled)
                            Spacer(minLength: 0)
                        }
                        .padding(.horizontal, Space.s)
                        .padding(.vertical, 6)
                        .background(Palette.well, in: RoundedRectangle(cornerRadius: Radius.control, style: .continuous))
                        .overlay {
                            RoundedRectangle(cornerRadius: Radius.control, style: .continuous)
                                .strokeBorder(Palette.hairline.opacity(0.65), lineWidth: 0.5)
                        }

                        if method.isURL, let url = URL(string: method.command) {
                            Button {
                                NSWorkspace.shared.open(url)
                            } label: {
                                Image(systemName: "arrow.up.right.square")
                                    .font(Typo.callout.weight(.medium))
                                    .foregroundStyle(.secondary)
                                    .frame(width: 24, height: 24)
                                    .contentShape(Rectangle())
                            }
                            .buttonStyle(.plain)
                            .help("在浏览器中打开")
                        } else {
                            let tag = "install:\(entry.id):\(method.id)"
                            SettingsCopyIconButton(copied: copiedTag == tag) {
                                copyWithFeedback(method.command, tag: tag)
                            }
                        }
                    }
                }
            }
        }
        .padding(.horizontal, Space.l)
        .padding(.vertical, Space.m)
        .background(Palette.tile, in: cardShape)
        .overlay {
            cardShape.strokeBorder(Palette.tileStroke, lineWidth: 0.6)
        }
    }

    // MARK: - Status & Display Helpers

    static func displayTitle(for item: AgentEnvironmentItemWire) -> String {
        switch item.id {
        case "claude": return "Claude Code"
        case "agy-cli": return "Antigravity CLI"
        case "agy": return "Antigravity"
        default: return RoleStyle.name(item.id)
        }
    }

    private struct StatusPresentation {
        let dotColor: Color
        let text: String
        let isWarning: Bool
    }

    private func statusPresentation(for item: AgentEnvironmentItemWire) -> StatusPresentation {
        if item.isNative {
            if !item.versionSupported, let min = item.minVersion {
                return StatusPresentation(
                    dotColor: .orange,
                    text: "版本低于 \(min)，需要升级后才能启用权限隔离",
                    isWarning: true
                )
            }
            if !enablement.isEnabled(item.id) {
                return StatusPresentation(
                    dotColor: Color.secondary.opacity(0.45),
                    text: "未启用 · 暂不参与自动编排，可在自定义管线中手动选用",
                    isWarning: false
                )
            }
            if item.auth == "not_authenticated" {
                return StatusPresentation(
                    dotColor: .orange,
                    text: "已启用 · 检测到未登录，请在终端完成登录后再派单",
                    isWarning: true
                )
            }
            var segments = ["已启用"]
            if item.auth == "authenticated" {
                segments.append("已登录")
            } else if item.auth == "host_managed" {
                segments.append("官方宿主管理登录")
            }
            if let models = catalogModels[item.id], !models.isEmpty {
                segments.append("可选 \(models.count) 个模型")
            } else {
                segments.append("后台执行器就绪")
            }
            return StatusPresentation(dotColor: .green, text: segments.joined(separator: " · "), isWarning: false)
        }

        if item.isMCPHost {
            if let err = item.mcpSetup?.configError, !err.isEmpty {
                return StatusPresentation(dotColor: .orange, text: "配置文件异常 · \(err)", isWarning: true)
            }
            let onlineCount = item.sessions.count
            let configured = item.mcpSetup?.configured == true
            let role = item.mcpSetup?.configuredRole ?? item.mcpSetup?.defaultRole ?? item.id
            if configured && item.mcpSetup?.libraryMatches == false {
                return StatusPresentation(
                    dotColor: .orange,
                    text: "已接入 · 指向其他运行库，打开详情可更新为当前运行库",
                    isWarning: true
                )
            }
            if onlineCount > 0 {
                let prefix = configured ? "已接入" : "在线"
                return StatusPresentation(
                    dotColor: .green,
                    text: "\(prefix) · \(onlineCount) 个活跃 MCP 会话 · 角色 \(role)",
                    isWarning: false
                )
            }
            if configured {
                let fileName = item.mcpSetup.map { URL(fileURLWithPath: $0.configPath).lastPathComponent } ?? "配置"
                return StatusPresentation(
                    dotColor: .green,
                    text: "已接入 · 已写入 \(fileName)，重载宿主窗口后生效",
                    isWarning: false
                )
            }
            let shortPath = item.mcpSetup?.configPath.abbreviatingHome ?? ""
            let hint = shortPath.isEmpty ? "开启开关即可自动接入 Qiao MCP" : "开启开关自动写入 \(shortPath)"
            return StatusPresentation(dotColor: Color.secondary.opacity(0.45), text: "未接入 · \(hint)", isWarning: false)
        }

        return StatusPresentation(
            dotColor: Color.secondary.opacity(0.45),
            text: "仅发现 · 暂未内置为 Qiao 原生执行器",
            isWarning: false
        )
    }

    // MARK: - Actions

    private func toggleNative(_ agent: String, enabled: Bool) {
        enablement.setEnabled(enabled, for: agent)
        if !store.isPreview {
            enablement.save()
        }
    }

    private func toggleMCPHost(_ host: String, enable: Bool) async {
        guard !store.isPreview, !busyHosts.contains(host) else { return }
        busyHosts.insert(host)
        actionError = nil
        defer { busyHosts.remove(host) }
        do {
            if enable {
                _ = try await store.setupMCPHost(host, write: true)
            } else {
                _ = try await store.removeMCPHostSetup(host)
            }
        } catch {
            actionError = error.localizedDescription
        }
    }

    private func runAuthCheck() async {
        guard !store.isPreview, !isCheckingAuth else { return }
        isCheckingAuth = true
        defer { isCheckingAuth = false }
        await store.refreshAgentEnvironment(checkAuth: true)
    }

    private func copyWithFeedback(_ text: String, tag: String) {
        Platform.copy(text)
        copiedTag = tag
        Task { @MainActor in
            try? await Task.sleep(for: .seconds(1.5))
            if copiedTag == tag { copiedTag = nil }
        }
    }

    // MARK: - Fallback for older qiao backends without `agent_environment`

    static func fallbackAgents(from store: WorkbenchStore) -> [AgentEnvironmentItemWire] {
        if let agents = store.inventory?.agents ?? store.environmentInventory?.agents, !agents.isEmpty {
            return agents.filter { $0.adapter != "builtin" }.map { agent in
                let kind: String
                switch agent.adapter {
                case "native": kind = "native"
                case "mcp": kind = "mcp_host"
                default: kind = "discovery_only"
                }
                return AgentEnvironmentItemWire(
                    id: agent.id,
                    kind: kind,
                    executable: agent.executable,
                    desktopApp: agent.desktopApp,
                    auth: agent.id == "agy" || agent.id == "agy-cli" ? "host_managed" : "not_checked",
                    mcpHost: agent.id == "agy" ? "agy" : nil,
                    sessions: agent.sessions
                )
            }
        }
        return store.discoveredTools.map { tool in
            let adapter = TaskWire.adapterKind(for: tool.id)
            return AgentEnvironmentItemWire(
                id: tool.id,
                kind: adapter == "native" ? "native" : (adapter == "mcp" ? "mcp_host" : "discovery_only"),
                executable: tool.executable
            )
        }
    }
}

// MARK: - Compact Magpie-Style Inline Model Selector Pill

private struct AgentInlineModelMenu: View {
    let role: String
    let models: [String]
    let isProbing: Bool
    let preview: Bool

    @State private var preference: RoleModelPreference

    init(role: String, models: [String], isProbing: Bool, preview: Bool) {
        self.role = role
        self.models = models
        self.isProbing = isProbing
        self.preview = preview
        _preference = State(initialValue: preview ? RoleModelPreference() : RoleModelPreference.load(for: role))
    }

    private var currentLabel: String {
        if let model = preference.model, !model.isEmpty {
            return model
        }
        return "默认"
    }

    var body: some View {
        let shape = RoundedRectangle(cornerRadius: Radius.control, style: .continuous)
        Menu {
            Button {
                preference.model = nil
            } label: {
                if preference.model == nil {
                    Label("CLI 默认", systemImage: "checkmark")
                } else {
                    Text("CLI 默认")
                }
            }

            if let current = preference.model, !models.contains(current) {
                Divider()
                Label("\(current)（当前）", systemImage: "checkmark")
                    .disabled(true)
            }

            if !models.isEmpty {
                Divider()
                ForEach(models, id: \.self) { model in
                    Button {
                        preference.model = model
                    } label: {
                        if preference.model == model {
                            Label(model, systemImage: "checkmark")
                        } else {
                            Text(model)
                        }
                    }
                }
            } else if isProbing {
                Divider()
                Text("正在读取可选模型…")
            }
        } label: {
            HStack(spacing: 6) {
                Image(systemName: RoleStyle.symbol(role))
                    .font(.system(size: 10, weight: .semibold))
                    .foregroundStyle(RoleStyle.tint(role))
                Text(currentLabel)
                    .font(Typo.callout.weight(.medium))
                    .foregroundStyle(preference.model == nil ? Color.secondary : Color.primary)
                    .lineLimit(1)
                    .truncationMode(.middle)
                Spacer(minLength: 4)
                Image(systemName: "chevron.down")
                    .font(.system(size: 9, weight: .semibold))
                    .foregroundStyle(.tertiary)
            }
            .padding(.horizontal, Space.s)
            .padding(.vertical, 5)
            .frame(width: 172, alignment: .leading)
            .background(Palette.well, in: shape)
            .overlay {
                shape.strokeBorder(Palette.tileStroke, lineWidth: 0.6)
            }
            .contentShape(shape)
        }
        .menuStyle(.button)
        .buttonStyle(.plain)
        .menuIndicator(.hidden)
        .fixedSize()
        .help("选择 \(RoleStyle.name(role)) 的默认模型")
        .onChange(of: preference) { _, updated in
            if !preview { updated.save(for: role) }
        }
        .onReceive(NotificationCenter.default.publisher(for: RoleModelPreference.didChangeNotification)) { note in
            guard !preview, (note.object as? String) == role else { return }
            let fresh = RoleModelPreference.load(for: role)
            if fresh != preference { preference = fresh }
        }
    }
}

// MARK: - Agent Detail Sheet ("详情 ›")

private struct AgentDetailSheet: View {
    @Bindable var store: WorkbenchStore
    let agent: AgentEnvironmentItemWire
    let catalogModels: [String]
    let catalogSource: String?
    let isEnabled: Bool
    let isBusy: Bool
    let onToggleNative: (Bool) -> Void
    let onToggleMCPHost: (Bool) -> Void
    let onRefreshCatalog: () -> Void
    let onRefreshAuth: () -> Void
    let onBackendConfigChanged: () -> Void
    let onClose: () -> Void

    @State private var preference: RoleModelPreference
    @State private var binaryOverrides = AgentBinaryOverrides.load()
    @State private var overrideError: String?
    @State private var dryRunPreview: SetupHostResultWire?
    @State private var dryRunError: String?
    @State private var isRunningDryRun = false
    @State private var copiedTag: String?

    init(
        store: WorkbenchStore,
        agent: AgentEnvironmentItemWire,
        catalogModels: [String],
        catalogSource: String?,
        isEnabled: Bool,
        isBusy: Bool,
        onToggleNative: @escaping (Bool) -> Void,
        onToggleMCPHost: @escaping (Bool) -> Void,
        onRefreshCatalog: @escaping () -> Void,
        onRefreshAuth: @escaping () -> Void,
        onBackendConfigChanged: @escaping () -> Void,
        onClose: @escaping () -> Void
    ) {
        self.store = store
        self.agent = agent
        self.catalogModels = catalogModels
        self.catalogSource = catalogSource
        self.isEnabled = isEnabled
        self.isBusy = isBusy
        self.onToggleNative = onToggleNative
        self.onToggleMCPHost = onToggleMCPHost
        self.onRefreshCatalog = onRefreshCatalog
        self.onRefreshAuth = onRefreshAuth
        self.onBackendConfigChanged = onBackendConfigChanged
        self.onClose = onClose
        _preference = State(initialValue: store.isPreview ? RoleModelPreference() : RoleModelPreference.load(for: agent.id))
    }

    var body: some View {
        VStack(spacing: 0) {
            // Sheet Header
            HStack(spacing: Space.m) {
                RoleGlyph(agent: agent.id, size: 36)
                VStack(alignment: .leading, spacing: 3) {
                    HStack(spacing: Space.s) {
                        Text(AgentSettingsSection.displayTitle(for: agent))
                            .font(Typo.title)
                        SettingsStaticBadge(symbol: "tag", text: RoleStyle.kind(agent.kind))
                    }
                    if let version = agent.versionSummary {
                        Text(version)
                            .font(Typo.caption.monospaced())
                            .foregroundStyle(.secondary)
                    }
                }
                Spacer()
                Button("完成", action: onClose)
                    .keyboardShortcut(.cancelAction)
            }
            .padding(.horizontal, Space.xl)
            .padding(.vertical, Space.l)
            .background(Palette.inspector)

            Divider().overlay(Palette.hairline)

            ScrollView {
                VStack(alignment: .leading, spacing: Space.l) {
                    if agent.isNative {
                        nativeDetailSections
                    } else if agent.isMCPHost {
                        mcpHostDetailSections
                    } else {
                        discoveryDetailSections
                    }
                }
                .padding(Space.xl)
            }
        }
        .frame(width: 560, height: 520)
        .background(Palette.canvas)
        .onChange(of: preference) { _, updated in
            if !store.isPreview && agent.isNative {
                updated.save(for: agent.id)
            }
        }
        .onReceive(NotificationCenter.default.publisher(for: RoleModelPreference.didChangeNotification)) { note in
            guard !store.isPreview, agent.isNative, (note.object as? String) == agent.id else { return }
            let fresh = RoleModelPreference.load(for: agent.id)
            if fresh != preference { preference = fresh }
        }
    }

    // MARK: - Native Detail Sections

    @ViewBuilder
    private var nativeDetailSections: some View {
        SettingsSectionGroup(title: "默认模型与编排") {
            SettingsRow(
                title: "参与自动编排",
                subtitle: "关闭后不再自动派发给此代理，自定义管线中仍可显式选用"
            ) {
                Toggle("", isOn: Binding(get: { isEnabled }, set: { onToggleNative($0) }))
                    .toggleStyle(.switch)
                    .labelsHidden()
                    .controlSize(.small)
            }

            SettingsRow(title: "默认模型") {
                ModelMenu(
                    title: "模型",
                    models: catalogModels,
                    selection: Binding(
                        get: { preference.model.map(ModelSelectionChoice.specific) ?? .nativeDefault },
                        set: { preference.model = $0.specificValue }
                    ),
                    allowInherit: false,
                    fillsWidth: true
                )
                .frame(width: 240, alignment: .trailing)
            }

            SettingsRow(title: "默认推理深度") {
                ModelMenu(
                    title: "推理深度",
                    models: RoleModelPreference.efforts(for: agent.id),
                    selection: Binding(
                        get: { preference.effort.map(ModelSelectionChoice.specific) ?? .nativeDefault },
                        set: { preference.effort = $0.specificValue }
                    ),
                    allowInherit: false,
                    fillsWidth: true
                )
                .frame(width: 180, alignment: .trailing)
            }
        }

        SettingsSectionGroup(title: "运行环境与可执行文件") {
            SettingsRow(
                title: "当前可执行文件",
                subtitle: agent.executable?.abbreviatingHome ?? "未检测到可执行文件",
                isMonospacedSubtitle: agent.executable != nil
            ) {
                HStack(spacing: Space.xs) {
                    if let source = agent.executableSourceLabel {
                        SettingsStaticBadge(symbol: "folder", text: source)
                    }
                    if let path = agent.executable {
                        SettingsCopyIconButton(copied: copiedTag == "exec-path") {
                            copyWithFeedback(path, tag: "exec-path")
                        }
                    }
                }
            }

            let overridePath = binaryOverrides.path(for: agent.id)
            SettingsRow(
                title: "自定义路径覆盖",
                actionLinkTitle: overridePath == nil ? nil : "恢复自动检测",
                onActionLink: overridePath == nil ? nil : { applyOverride(nil) },
                subtitle: overrideError ?? overridePath?.abbreviatingHome ?? "留空时自动按环境与本机默认位置探测",
                isMonospacedSubtitle: overrideError == nil && overridePath != nil
            ) {
                SettingsActionPill(title: "选择…") {
                    if let url = Platform.chooseFile(title: "选择 \(RoleStyle.name(agent.id)) 可执行文件") {
                        applyOverride(url.path(percentEncoded: false))
                    }
                }
            }

            if let app = agent.desktopApp {
                SettingsRow(
                    title: "关联桌面应用",
                    subtitle: app.abbreviatingHome,
                    isMonospacedSubtitle: true
                ) {
                    if let ver = agent.desktopVersion {
                        SettingsStaticBadge(symbol: "app", text: ver)
                    }
                }
            }

            SettingsRow(
                title: "登录状态",
                subtitle: agent.minVersion.map { "最低版本要求：\($0)" }
            ) {
                HStack(spacing: Space.s) {
                    SettingsStatusCapsule(
                        ok: agent.auth == "authenticated" || agent.auth == "host_managed",
                        text: agent.authLabel
                    )
                    if agent.id == "codex" || agent.id == "claude" {
                        SettingsActionPill(title: "立即检查") { onRefreshAuth() }
                            .disabled(store.isPreview || store.isProbingAgentEnvironment)
                    }
                }
            }
        }

        if !catalogModels.isEmpty {
            SettingsSectionGroup(title: "可见模型 (\(catalogModels.count))\(catalogSource.map { " · \($0)" } ?? "")") {
                FlowLayout(spacing: Space.xs) {
                    ForEach(catalogModels, id: \.self) { model in
                        Text(model)
                            .font(Typo.mono)
                            .textSelection(.enabled)
                            .padding(.horizontal, Space.s)
                            .padding(.vertical, Space.xs)
                            .background(Palette.well, in: Capsule())
                    }
                }
                .padding(Space.m)
            }
        }
    }

    // MARK: - MCP Host Detail Sections

    @ViewBuilder
    private var mcpHostDetailSections: some View {
        let setup = agent.mcpSetup
        let host = agent.mcpHost ?? agent.id

        SettingsSectionGroup(title: "MCP 宿主接入") {
            SettingsRow(
                title: "自动接入 Qiao MCP",
                subtitle: setup?.configured == true
                    ? "已将 qiao 条目合入宿主配置，保留其余 MCP 服务与注释"
                    : "开启后运行 9 项工具握手验证，并将 qiao 写入宿主配置文件"
            ) {
                if isBusy {
                    ProgressView().controlSize(.small)
                } else {
                    Toggle("", isOn: Binding(get: { isEnabled }, set: { onToggleMCPHost($0) }))
                        .toggleStyle(.switch)
                        .labelsHidden()
                        .controlSize(.small)
                        .disabled(!store.isPreview && !store.backendCapabilities.contains(.setupHost))
                }
            }

            if let setup {
                if setup.configured && !setup.libraryMatches {
                    SettingsRow(
                        title: "运行库路径不一致",
                        subtitle: "宿主当前指向 \(setup.configuredLibrary?.abbreviatingHome ?? "其他目录")，点击同步至当前运行库"
                    ) {
                        SettingsActionPill(title: "同步配置", prominent: true) {
                            onToggleMCPHost(true)
                        }
                        .disabled(store.isPreview || isBusy)
                    }
                }

                SettingsRow(
                    title: "宿主配置文件",
                    subtitle: setup.configPath.abbreviatingHome,
                    isMonospacedSubtitle: true
                ) {
                    HStack(spacing: Space.xs) {
                        SettingsCopyIconButton(copied: copiedTag == "mcp-config-path") {
                            copyWithFeedback(setup.configPath, tag: "mcp-config-path")
                        }
                        if setup.configExists {
                            SettingsActionPill(title: "在访达中显示") {
                                Platform.reveal(setup.configPath)
                            }
                        }
                    }
                }

                SettingsRow(
                    title: "路由角色",
                    subtitle: "管线节点的 agent 字段填写此名称即可投递给该宿主"
                ) {
                    SettingsStaticBadge(symbol: "person.badge.key", text: setup.configuredRole ?? setup.defaultRole)
                }

                if let err = setup.configError, !err.isEmpty {
                    SettingsRow(title: "配置诊断", subtitle: err) {
                        SettingsStatusCapsule(ok: false, text: "需修复")
                    }
                }
            }
        }

        SettingsSectionGroup(title: "在线 MCP 会话 (\(agent.sessions.count))") {
            if agent.sessions.isEmpty {
                SettingsRow(
                    title: "当前无在线会话",
                    subtitle: "在宿主中重新加载 MCP 配置后，会话会实时出现在这里。"
                ) { EmptyView() }
            } else {
                ForEach(agent.sessions) { session in
                    SettingsRow(
                        title: session.clientName,
                        subtitle: "角色 \(session.agent) · \(session.source)"
                    ) {
                        SettingsStatusCapsule(ok: true, text: "在线")
                    }
                }
            }
        }

        SettingsSectionGroup(title: "配置预检与代码片段") {
            SettingsRow(
                title: "安全预检（dry-run）",
                subtitle: "在临时运行库执行真实 stdio 握手，不修改宿主配置文件"
            ) {
                SettingsActionPill(title: isRunningDryRun ? "预检中…" : "运行预检") {
                    Task { await runDryRun(host: host) }
                }
                .disabled(store.isPreview || isRunningDryRun || !store.backendCapabilities.contains(.setupHost))
            }

            if let dryRunError {
                Text(dryRunError)
                    .font(Typo.caption)
                    .foregroundStyle(.red)
                    .padding(Space.m)
            }

            if let dryRunPreview {
                VStack(alignment: .leading, spacing: Space.s) {
                    HStack {
                        SettingsStatusCapsule(
                            ok: dryRunPreview.smoke.status == "passed",
                            text: "握手\(dryRunPreview.smoke.status == "passed" ? "通过" : dryRunPreview.smoke.status) · \(dryRunPreview.smoke.tools.count) 项工具"
                        )
                        Spacer()
                        SettingsCopyIconButton(copied: copiedTag == "dry-run-snippet") {
                            copyWithFeedback(dryRunPreview.config.formattedText, tag: "dry-run-snippet")
                        }
                    }
                    Text(dryRunPreview.config.formattedText)
                        .font(Typo.mono)
                        .foregroundStyle(.secondary)
                        .textSelection(.enabled)
                        .padding(Space.s)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .background(Palette.well, in: RoundedRectangle(cornerRadius: Radius.row, style: .continuous))
                }
                .padding(Space.m)
            }
        }
    }

    // MARK: - Discovery-Only Detail Sections

    @ViewBuilder
    private var discoveryDetailSections: some View {
        SettingsSectionGroup(title: "本机发现信息") {
            if let exec = agent.executable {
                SettingsRow(
                    title: "可执行文件",
                    subtitle: exec.abbreviatingHome,
                    isMonospacedSubtitle: true
                ) {
                    HStack(spacing: Space.xs) {
                        SettingsCopyIconButton(copied: copiedTag == "disc-exec") {
                            copyWithFeedback(exec, tag: "disc-exec")
                        }
                        SettingsActionPill(title: "在访达中显示") {
                            Platform.reveal(exec)
                        }
                    }
                }
            }

            if let app = agent.desktopApp {
                SettingsRow(
                    title: "桌面应用",
                    subtitle: app.abbreviatingHome,
                    isMonospacedSubtitle: true
                ) {
                    if let ver = agent.desktopVersion {
                        SettingsStaticBadge(symbol: "app", text: ver)
                    }
                }
            }

            SettingsRow(
                title: "执行支持状态",
                subtitle: "该工具已在本机识别，Qiao 暂未内置其非交互式原生执行适配器。若该工具支持标准 stdio MCP，可在其 MCP 设置中手动添加 qiao mcp --agent <角色> --library <运行库>。"
            ) {
                SettingsStaticBadge(symbol: "eye", text: "仅发现")
            }
        }
    }

    // MARK: - Helpers

    private func applyOverride(_ rawPath: String?) {
        do {
            try binaryOverrides.setPath(rawPath, for: agent.id)
            if !store.isPreview {
                binaryOverrides.save()
                onBackendConfigChanged()
            }
            overrideError = nil
        } catch {
            overrideError = error.localizedDescription
        }
    }

    private func runDryRun(host: String) async {
        guard !isRunningDryRun else { return }
        isRunningDryRun = true
        dryRunError = nil
        defer { isRunningDryRun = false }
        do {
            dryRunPreview = try await store.setupMCPHost(host, write: false, dryRun: true)
        } catch {
            dryRunError = error.localizedDescription
        }
    }

    private func copyWithFeedback(_ text: String, tag: String) {
        Platform.copy(text)
        copiedTag = tag
        Task { @MainActor in
            try? await Task.sleep(for: .seconds(1.5))
            if copiedTag == tag { copiedTag = nil }
        }
    }
}
