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
        .confirmationDialog(
            ui.deletingRun.map { "删除「\($0.title)」？" } ?? "删除运行？",
            isPresented: deleteConfirmationBinding,
            titleVisibility: .visible,
            presenting: ui.deletingRun
        ) { run in
            Button("删除", role: .destructive) {
                if ui.splitPane?.id == run.id {
                    ui.closeSplit()
                }
                ui.deletingRun = nil
                Task { await store.deleteRunPermanently(run.id) }
            }
            Button("取消", role: .cancel) {
                ui.deletingRun = nil
            }
        } message: { _ in
            Text("托管运行会删除本地数据库和工作树。外部运行只从列表移除，数据库里的任务会保留。")
        }
        .onChange(of: store.selectedRunID) { _, _ in
            ui.revisePreviewTaskID = nil
            ui.inspectorTab = .overview
            // Switching runs always reveals the unobstructed flow diagram first.
            ui.isShowingInspector = false
        }
        .onChange(of: store.runs) { _, newRuns in
            ui.syncSplitMetadata(from: newRuns)
        }
    }

    private var deleteConfirmationBinding: Binding<Bool> {
        Binding(
            get: { ui.deletingRun != nil },
            set: { if !$0 { ui.deletingRun = nil } }
        )
    }
}

// MARK: - Codex-Style Project-Grouped Sidebar

struct SidebarView: View {
    @Bindable var store: WorkbenchStore
    @Bindable var ui: UIState
    @Environment(\.openWindow) private var openWindow

    @State private var collapsedProjects: Set<String> = []
    @State private var expandedFullProjects: Set<String> = []
    @State private var isPinnedSectionExpanded = true
    @State private var isArchivedSectionExpanded = false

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
        store.runs.filter { $0.isPinned && !$0.isArchived }
    }

    private var archivedRuns: [RunRecord] {
        store.runs.filter(\.isArchived)
    }

    private var projectGroups: [ProjectGroup] {
        var buckets: [String: [RunRecord]] = [:]
        var order: [String] = []
        for run in store.runs where !run.isPinned && !run.isArchived {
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

                    if !archivedRuns.isEmpty {
                        archivedSection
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
                            store: store,
                            ui: ui,
                            run: run,
                            subtitle: run.projectDisplayName,
                            indented: false,
                            onOpenInNewWindow: { openWindow(id: "run-window", value: run) }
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
                        store: store,
                        ui: ui,
                        run: run,
                        subtitle: nil,
                        indented: true,
                        onOpenInNewWindow: { openWindow(id: "run-window", value: run) }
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

    // MARK: Archived Section

    private var archivedSection: some View {
        VStack(alignment: .leading, spacing: 4) {
            Button {
                withAnimation(.snappy(duration: 0.18)) {
                    isArchivedSectionExpanded.toggle()
                }
            } label: {
                HStack(spacing: 5) {
                    Image(systemName: "archivebox")
                        .font(.system(size: 10.5))
                    Text("已归档")
                    Text("\(archivedRuns.count)")
                        .monospacedDigit()
                        .foregroundStyle(.tertiary)
                    Image(systemName: "chevron.down")
                        .font(.system(size: 8.5, weight: .bold))
                        .rotationEffect(.degrees(isArchivedSectionExpanded ? 0 : -90))
                }
                .font(.system(size: 11, weight: .medium))
                .foregroundStyle(.secondary)
                .padding(.horizontal, 8)
                .padding(.vertical, 2)
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)

            if isArchivedSectionExpanded {
                VStack(alignment: .leading, spacing: 2) {
                    ForEach(archivedRuns) { run in
                        SidebarRunItem(
                            store: store,
                            ui: ui,
                            run: run,
                            subtitle: run.projectDisplayName,
                            indented: false,
                            onOpenInNewWindow: { openWindow(id: "run-window", value: run) }
                        )
                    }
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
        if let renamingID = ui.renamingRunID,
           !slice.contains(where: { $0.id == renamingID }),
           let renaming = group.runs.first(where: { $0.id == renamingID }) {
            slice.append(renaming)
        }
        return slice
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
    @Bindable var store: WorkbenchStore
    @Bindable var ui: UIState
    let run: RunRecord
    let subtitle: String?
    let indented: Bool
    let onOpenInNewWindow: () -> Void

    @State private var hovering = false
    @State private var draftTitle = ""
    @FocusState private var renameFocused: Bool

    private var isSelected: Bool {
        store.selectedRunID == run.id
    }

    private var isSplitOpen: Bool {
        ui.splitPane?.id == run.id
    }

    private var isRenaming: Bool {
        ui.renamingRunID == run.id
    }

    private var titleWeight: Font.Weight {
        if run.isUnread { return .semibold }
        if isSelected { return .medium }
        return .regular
    }

    var body: some View {
        let shape = RoundedRectangle(cornerRadius: 8, style: .continuous)
        HStack(spacing: 6) {
            if isRenaming {
                inlineRenameField
            } else {
                Button {
                    store.selectedRunID = run.id
                    store.markRunRead(run.id)
                } label: {
                    HStack(spacing: 7) {
                        if run.isUnread {
                            Circle()
                                .fill(Color.accentColor)
                                .frame(width: 6, height: 6)
                                .help("未读")
                        }

                        VStack(alignment: .leading, spacing: 1) {
                            Text(run.title)
                                .font(.system(size: 13, weight: titleWeight))
                                .foregroundStyle(.primary)
                                .opacity(isSelected || run.isUnread ? 1.0 : 0.88)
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
                            trailingIndicators
                        }
                    }
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)

                if hovering {
                    hoverQuickActions
                }
            }
        }
        .padding(.leading, indented ? 28 : 10)
        .padding(.trailing, 8)
        .padding(.vertical, 5.5)
        .background(rowBackground, in: shape)
        .onHover { hovering = $0 }
        .onChange(of: isRenaming, initial: true) { _, active in
            if active {
                draftTitle = run.title
                DispatchQueue.main.async {
                    renameFocused = true
                }
            }
        }
        .onChange(of: renameFocused) { wasFocused, nowFocused in
            if wasFocused && !nowFocused && isRenaming {
                commitRename()
            }
        }
        .contextMenu {
            contextMenuItems
        }
        .accessibilityElement(children: .combine)
    }

    private var inlineRenameField: some View {
        TextField("对话名称", text: $draftTitle)
            .textFieldStyle(.plain)
            .font(.system(size: 13, weight: .medium))
            .focused($renameFocused)
            .padding(.horizontal, 6)
            .padding(.vertical, 2)
            .background(Palette.well, in: RoundedRectangle(cornerRadius: 5, style: .continuous))
            .overlay(
                RoundedRectangle(cornerRadius: 5, style: .continuous)
                    .strokeBorder(Color.accentColor.opacity(0.65), lineWidth: 1)
            )
            .onSubmit {
                commitRename()
            }
            .onExitCommand {
                cancelRename()
            }
    }

    private var hoverQuickActions: some View {
        HStack(spacing: 2) {
            Button {
                store.togglePinRun(run.id)
            } label: {
                Image(systemName: run.isPinned ? "pin.slash" : "pin")
                    .font(.system(size: 11))
                    .foregroundStyle(.secondary)
                    .frame(width: 20, height: 20)
                    .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .help(run.isPinned ? "取消置顶 (⌥⌘P)" : "置顶 (⌥⌘P)")

            Button {
                toggleArchive()
            } label: {
                Image(systemName: run.isArchived ? "tray.and.arrow.up" : "archivebox")
                    .font(.system(size: 11))
                    .foregroundStyle(.secondary)
                    .frame(width: 20, height: 20)
                    .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .help(run.isArchived ? "取消归档 (⌥⌘A)" : "归档 (⌥⌘A)")
        }
    }

    @ViewBuilder
    private var contextMenuItems: some View {
        Button {
            draftTitle = run.title
            ui.renamingRunID = run.id
        } label: {
            Label("重命名", systemImage: "pencil")
        }

        Button {
            store.togglePinRun(run.id)
        } label: {
            Label(run.isPinned ? "取消置顶" : "置顶", systemImage: run.isPinned ? "pin.slash" : "pin")
        }
        .keyboardShortcut("p", modifiers: [.command, .option])

        Button {
            store.toggleUnreadRun(run.id)
        } label: {
            Label(run.isUnread ? "标为已读" : "标为未读", systemImage: run.isUnread ? "message" : "message.badge")
        }

        Divider()

        Menu {
            Button("复制标题") {
                Platform.copy(run.title)
            }
            Divider()
            Button("复制 MCP 连接命令") {
                Platform.copy(store.mcpCommandString(for: run, role: "agy"))
            }
            Button("复制 MCP JSON 配置") {
                if let snippet = store.mcpServerJSONSnippet(for: run, role: "agy") {
                    Platform.copy(snippet)
                }
            }
            Divider()
            Button("复制数据库路径") {
                Platform.copy(run.databasePath)
            }
            Button("复制工作树目录") {
                Platform.copy(run.workDirPath)
            }
            if let projectPath = run.projectPath, !projectPath.isEmpty {
                Button("复制项目路径") {
                    Platform.copy(projectPath)
                }
            }
        } label: {
            Label("复制", systemImage: "doc.on.doc")
        }

        Menu {
            Button {
                ui.openSplit(run: run, side: .trailing, in: store)
            } label: {
                Label("在右侧分屏打开", systemImage: "rectangle.righthalf.inset.filled")
            }
            Button {
                ui.openSplit(run: run, side: .leading, in: store)
            } label: {
                Label("在左侧分屏打开", systemImage: "rectangle.lefthalf.inset.filled")
            }
            Divider()
            Button(action: onOpenInNewWindow) {
                Label("在新窗口中打开", systemImage: "macwindow.badge.plus")
            }
            if ui.splitPane != nil {
                Divider()
                Button {
                    ui.closeSplit()
                } label: {
                    Label("关闭分屏", systemImage: "rectangle.portrait")
                }
            }
        } label: {
            Label("分屏", systemImage: "rectangle.split.2x1")
        }

        Divider()

        Button {
            toggleArchive()
        } label: {
            Label(run.isArchived ? "取消归档" : "归档", systemImage: run.isArchived ? "tray.and.arrow.up" : "archivebox")
        }
        .keyboardShortcut("a", modifiers: [.command, .option])

        Button(role: .destructive) {
            ui.deletingRun = run
        } label: {
            Label("删除", systemImage: "trash")
        }
    }

    private func commitRename() {
        let trimmed = draftTitle.trimmingCharacters(in: .whitespacesAndNewlines)
        if !trimmed.isEmpty && trimmed != run.title {
            store.renameRun(run.id, title: trimmed)
        }
        if ui.renamingRunID == run.id {
            ui.renamingRunID = nil
        }
    }

    private func cancelRename() {
        draftTitle = run.title
        if ui.renamingRunID == run.id {
            ui.renamingRunID = nil
        }
    }

    private func toggleArchive() {
        if !run.isArchived && ui.splitPane?.id == run.id {
            ui.closeSplit()
        }
        store.toggleArchiveRun(run.id)
    }

    private var rowBackground: Color {
        if isSelected { return Palette.sidebarSelection }
        if hovering || isRenaming { return Palette.sidebarHover }
        return .clear
    }

    @ViewBuilder
    private var trailingIndicators: some View {
        HStack(spacing: 5) {
            if isSplitOpen && !isSelected {
                Image(systemName: "rectangle.split.2x1")
                    .font(.system(size: 10))
                    .foregroundStyle(.tertiary)
                    .help("已在分屏打开")
            }
            trailingStatusIndicator
        }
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
