import QiaoKit
import SwiftUI

public struct QiaoRootView: View {
    @Bindable var store: WorkbenchStore
    @Bindable var ui: UIState

    public init(store: WorkbenchStore, ui: UIState) {
        self.store = store
        self.ui = ui
    }

    public var body: some View {
        NavigationSplitView {
            SidebarView(store: store, ui: ui)
                .navigationSplitViewColumnWidth(min: 224, ideal: 256, max: 320)
        } detail: {
            RunContainerView(store: store, ui: ui)
        }
        .sheet(isPresented: $ui.isPresentingComposer) {
            ComposerSheet(store: store, initialProjectPath: ui.prefilledProjectPath)
        }
        .sheet(isPresented: $ui.isPresentingStartDriver) {
            StartDriverSheet(store: store)
        }
        .sheet(item: $ui.diffSheet) { item in
            DiffSheet(store: store, taskID: item.id)
        }
        .confirmationDialog("取消这次运行？", isPresented: $ui.isConfirmingCancel, titleVisibility: .visible) {
            Button("取消运行", role: .destructive) {
                Task { await store.cancelCurrentRun() }
            }
            Button("继续运行", role: .cancel) {}
        } message: {
            Text("未完成的任务会被阻断，执行中的进程将停止。已完成的提交和日志仍可查看。")
        }
        .alert("操作没有完成", isPresented: errorBinding, presenting: store.bannerErrorMessage) { _ in
            Button("好") {}
        } message: { message in
            Text(message)
        }
        .onChange(of: store.selectedTaskID) { _, _ in
            ui.revisePreviewTaskID = nil
        }
        .onChange(of: store.selectedRunID) { _, _ in
            ui.revisePreviewTaskID = nil
            ui.inspectorTab = .overview
            // Switching runs always reveals the unobstructed flow diagram first.
            ui.isShowingInspector = false
        }
    }

    private var errorBinding: Binding<Bool> {
        Binding(
            get: { store.bannerErrorMessage != nil && store.resolvedExecutableURL != nil },
            set: { if !$0 { store.bannerErrorMessage = nil } }
        )
    }
}

// MARK: - Codex-Style Project-Grouped Sidebar

struct SidebarView: View {
    @Bindable var store: WorkbenchStore
    @Bindable var ui: UIState

    @State private var collapsedProjects: Set<String> = []
    @State private var expandedFullProjects: Set<String> = []
    @State private var isPinnedSectionExpanded = true

    private let collapsedRunLimit = 5

    private struct ProjectGroup: Identifiable {
        let key: String
        let name: String
        let projectPath: String?
        let runs: [RunRecord]
        var id: String { key }
        var isStandalone: Bool { projectPath == nil }
    }

    private var pinnedRuns: [RunRecord] {
        store.runs.filter(\.isPinned)
    }

    private var projectGroups: [ProjectGroup] {
        var buckets: [String: [RunRecord]] = [:]
        var order: [String] = []
        for run in store.runs where !run.isPinned {
            let key = run.projectGroupKey
            if buckets[key] == nil {
                order.append(key)
                buckets[key] = []
            }
            buckets[key]?.append(run)
        }
        return order.compactMap { key in
            guard let list = buckets[key], let first = list.first else { return nil }
            return ProjectGroup(
                key: key,
                name: first.projectDisplayName,
                projectPath: first.projectPath,
                runs: list
            )
        }
    }

    var body: some View {
        VStack(spacing: 0) {
            ScrollView {
                LazyVStack(alignment: .leading, spacing: 14) {
                    NewRunSidebarButton {
                        ui.openComposer(forProjectPath: store.selectedRun?.projectPath)
                    }

                    if !pinnedRuns.isEmpty {
                        pinnedSection
                    }

                    if !projectGroups.isEmpty {
                        projectsSection
                    }
                }
                .padding(.horizontal, 10)
                .padding(.top, 8)
                .padding(.bottom, 16)
            }
            .overlay {
                if store.runs.isEmpty {
                    Text("还没有运行")
                        .font(.callout)
                        .foregroundStyle(.tertiary)
                }
            }

            BackendFooter(store: store)
        }
    }

    // MARK: Pinned Section

    private var pinnedSection: some View {
        VStack(alignment: .leading, spacing: 4) {
            Button {
                withAnimation(.snappy(duration: 0.18)) {
                    isPinnedSectionExpanded.toggle()
                }
            } label: {
                HStack(spacing: 4) {
                    Text("置顶")
                    Image(systemName: "chevron.down")
                        .font(.system(size: 8.5, weight: .bold))
                        .rotationEffect(.degrees(isPinnedSectionExpanded ? 0 : -90))
                }
                .font(.system(size: 11, weight: .medium))
                .foregroundStyle(.secondary)
                .padding(.horizontal, 8)
                .padding(.vertical, 2)
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)

            if isPinnedSectionExpanded {
                VStack(alignment: .leading, spacing: 2) {
                    ForEach(pinnedRuns) { run in
                        SidebarRunItem(
                            run: run,
                            subtitle: run.projectDisplayName,
                            isSelected: store.selectedRunID == run.id,
                            indented: false,
                            onSelect: { store.selectedRunID = run.id },
                            onTogglePin: { store.togglePinRun(run.id) },
                            onRemove: { store.removeRunFromSidebar(run.id) },
                            onReveal: { Platform.reveal(run.databasePath) },
                            onCopyMCP: { copyMCP(for: run) }
                        )
                    }
                }
            }
        }
    }

    // MARK: Projects Section

    private var projectsSection: some View {
        VStack(alignment: .leading, spacing: 10) {
            Text("项目")
                .font(.system(size: 11, weight: .medium))
                .foregroundStyle(.secondary)
                .padding(.horizontal, 8)

            VStack(alignment: .leading, spacing: 10) {
                ForEach(projectGroups) { group in
                    projectBlock(group)
                }
            }
        }
    }

    @ViewBuilder
    private func projectBlock(_ group: ProjectGroup) -> some View {
        let isCollapsed = collapsedProjects.contains(group.key)
        let isExpandedAll = expandedFullProjects.contains(group.key)
        let visibleRuns = visibleRuns(in: group, showAll: isExpandedAll)

        VStack(alignment: .leading, spacing: 2) {
            ProjectHeaderRow(
                name: group.name,
                isStandalone: group.isStandalone,
                isCollapsed: isCollapsed,
                onToggleCollapse: {
                    withAnimation(.snappy(duration: 0.18)) {
                        if isCollapsed {
                            collapsedProjects.remove(group.key)
                        } else {
                            collapsedProjects.insert(group.key)
                        }
                    }
                },
                onNewRunInProject: {
                    ui.openComposer(forProjectPath: group.projectPath)
                },
                onRevealProject: group.projectPath.map { path in
                    { Platform.reveal(path) }
                }
            )

            if !isCollapsed {
                ForEach(visibleRuns) { run in
                    SidebarRunItem(
                        run: run,
                        subtitle: nil,
                        isSelected: store.selectedRunID == run.id,
                        indented: true,
                        onSelect: { store.selectedRunID = run.id },
                        onTogglePin: { store.togglePinRun(run.id) },
                        onRemove: { store.removeRunFromSidebar(run.id) },
                        onReveal: { Platform.reveal(run.databasePath) },
                        onCopyMCP: { copyMCP(for: run) }
                    )
                }

                if group.runs.count > collapsedRunLimit {
                    Button {
                        withAnimation(.snappy(duration: 0.18)) {
                            if isExpandedAll {
                                expandedFullProjects.remove(group.key)
                            } else {
                                expandedFullProjects.insert(group.key)
                            }
                        }
                    } label: {
                        Text(isExpandedAll ? "收起" : "展开显示")
                            .font(.system(size: 12))
                            .foregroundStyle(.tertiary)
                            .padding(.leading, 28)
                            .padding(.vertical, 4)
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                }
            }
        }
    }

    private func visibleRuns(in group: ProjectGroup, showAll: Bool) -> [RunRecord] {
        guard !showAll, group.runs.count > collapsedRunLimit else {
            return group.runs
        }
        var slice = Array(group.runs.prefix(collapsedRunLimit))
        if let selectedID = store.selectedRunID,
           !slice.contains(where: { $0.id == selectedID }),
           let selected = group.runs.first(where: { $0.id == selectedID }) {
            slice.append(selected)
        }
        return slice
    }

    private func copyMCP(for run: RunRecord) {
        let bin = store.resolvedExecutableURL?.path(percentEncoded: false) ?? "qiao"
        Platform.copy("\(bin) --db '\(run.databasePath)' mcp --agent agy")
    }
}

// MARK: - Sidebar Rows

private struct NewRunSidebarButton: View {
    let action: () -> Void
    @State private var hovering = false

    var body: some View {
        Button(action: action) {
            HStack(spacing: 9) {
                Image(systemName: "square.and.pencil")
                    .font(.system(size: 13, weight: .medium))
                    .foregroundStyle(.secondary)
                    .frame(width: 16)
                Text("新建运行")
                    .font(.system(size: 13, weight: .medium))
                    .foregroundStyle(.primary)
                Spacer(minLength: 0)
            }
            .padding(.horizontal, 8)
            .padding(.vertical, 6)
            .background(
                hovering ? Palette.sidebarHover : Color.clear,
                in: RoundedRectangle(cornerRadius: 8, style: .continuous)
            )
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .onHover { hovering = $0 }
    }
}

private struct ProjectHeaderRow: View {
    let name: String
    let isStandalone: Bool
    let isCollapsed: Bool
    let onToggleCollapse: () -> Void
    let onNewRunInProject: () -> Void
    let onRevealProject: (() -> Void)?

    @State private var hovering = false

    var body: some View {
        HStack(spacing: 7) {
            Button(action: onToggleCollapse) {
                HStack(spacing: 7) {
                    Image(systemName: iconName)
                        .font(.system(size: 12.5, weight: .regular))
                        .foregroundStyle(.secondary)
                        .frame(width: 16)
                    Text(name)
                        .font(.system(size: 13, weight: .medium))
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                    Spacer(minLength: 0)
                }
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)

            if hovering {
                Button(action: onNewRunInProject) {
                    Image(systemName: "plus")
                        .font(.system(size: 11, weight: .semibold))
                        .foregroundStyle(.secondary)
                        .frame(width: 20, height: 20)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .help("在 \(name) 中新建运行")
            }
        }
        .padding(.horizontal, 8)
        .padding(.vertical, 5)
        .background(
            hovering ? Palette.sidebarHover : Color.clear,
            in: RoundedRectangle(cornerRadius: 7, style: .continuous)
        )
        .onHover { hovering = $0 }
        .contextMenu {
            Button("在此项目新建运行", action: onNewRunInProject)
            if let onRevealProject {
                Button("在访达中显示项目文件夹", action: onRevealProject)
            }
            Divider()
            Button(isCollapsed ? "展开项目" : "折叠项目", action: onToggleCollapse)
        }
    }

    private var iconName: String {
        if hovering {
            return isCollapsed ? "chevron.right" : "chevron.down"
        }
        return isStandalone ? "tray" : "folder"
    }
}

private struct SidebarRunItem: View {
    let run: RunRecord
    let subtitle: String?
    let isSelected: Bool
    let indented: Bool
    let onSelect: () -> Void
    let onTogglePin: () -> Void
    let onRemove: () -> Void
    let onReveal: () -> Void
    let onCopyMCP: () -> Void

    @State private var hovering = false

    var body: some View {
        let shape = RoundedRectangle(cornerRadius: 8, style: .continuous)
        HStack(spacing: 6) {
            Button(action: onSelect) {
                HStack(spacing: 8) {
                    VStack(alignment: .leading, spacing: 1) {
                        Text(run.title)
                            .font(.system(size: 13, weight: isSelected ? .medium : .regular))
                            .foregroundStyle(.primary)
                            .opacity(isSelected ? 1.0 : 0.88)
                            .lineLimit(1)
                        if let subtitle {
                            Text(subtitle)
                                .font(.system(size: 11))
                                .foregroundStyle(.tertiary)
                                .lineLimit(1)
                        }
                    }
                    Spacer(minLength: 4)
                    if !hovering {
                        trailingStatusIndicator
                    }
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)

            if hovering {
                HStack(spacing: 2) {
                    Button(action: onTogglePin) {
                        Image(systemName: run.isPinned ? "pin.slash" : "pin")
                            .font(.system(size: 11))
                            .foregroundStyle(.secondary)
                            .frame(width: 20, height: 20)
                            .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .help(run.isPinned ? "取消置顶" : "置顶运行")

                    Button(action: onRemove) {
                        Image(systemName: "archivebox")
                            .font(.system(size: 11))
                            .foregroundStyle(.secondary)
                            .frame(width: 20, height: 20)
                            .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .help("归档移除")
                }
            }
        }
        .padding(.leading, indented ? 28 : 10)
        .padding(.trailing, 8)
        .padding(.vertical, 5.5)
        .background(rowBackground, in: shape)
        .onHover { hovering = $0 }
        .contextMenu {
            Button(run.isPinned ? "取消置顶" : "置顶运行", action: onTogglePin)
            Button("在访达中显示数据库", action: onReveal)
            Button("复制 MCP 连接命令", action: onCopyMCP)
            Divider()
            Button("从列表中移除", role: .destructive, action: onRemove)
        }
        .accessibilityElement(children: .combine)
    }

    private var rowBackground: Color {
        if isSelected { return Palette.sidebarSelection }
        if hovering { return Palette.sidebarHover }
        return .clear
    }

    @ViewBuilder
    private var trailingStatusIndicator: some View {
        if run.lastKnownStatus == "running" {
            ProgressView()
                .controlSize(.mini)
                .scaleEffect(0.8)
                .frame(width: 14, height: 14)
        } else if !run.isApproved && run.lastKnownStatus == "completed" {
            Circle()
                .fill(Color.orange)
                .frame(width: 6, height: 6)
                .help("待合入")
        } else if run.lastKnownStatus == "failed" {
            Circle()
                .fill(Color.red)
                .frame(width: 6, height: 6)
                .help("需要处理")
        }
    }
}

private struct BackendFooter: View {
    let store: WorkbenchStore

    var body: some View {
        let ready = store.resolvedExecutableURL != nil
        HStack(spacing: 8) {
            Circle()
                .fill(ready ? Color.green : Color.orange)
                .frame(width: 6, height: 6)
            Text(ready ? "后端就绪" : "未找到 qiao")
                .font(.caption)
                .foregroundStyle(.secondary)
            Spacer()
            SettingsLink {
                Image(systemName: "gearshape")
            }
            .buttonStyle(.borderless)
            .help("设置 (⌘,)")
        }
        .padding(.horizontal, 16)
        .padding(.vertical, 10)
    }
}
