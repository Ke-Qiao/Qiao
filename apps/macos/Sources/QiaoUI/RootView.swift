import AppKit
import QiaoKit
import SwiftUI

public struct QiaoRootView: View {
    @Bindable var store: WorkbenchStore
    @Bindable var ui: UIState

    public init(store: WorkbenchStore, ui: UIState) {
        self.store = store
        self.ui = ui
    }

    private struct NavigationState: Equatable {
        let primaryRun: UUID?
        let pane: ActivePane
        let request: UUID?
        let targetCursor: Int64?
    }

    private var navigationState: NavigationState {
        let pending = ui.pendingNotificationTarget
        return NavigationState(primaryRun: store.selectedRunID, pane: ui.activePane, request: pending?.id,
                               targetCursor: pending == nil ? nil : ui.activeWorkspace(primaryStore: store).store.snapshot?.cursor)
    }

    public var body: some View {
        NavigationSplitView {
            SidebarView(store: store, ui: ui)
                .navigationSplitViewColumnWidth(min: 224, ideal: 256, max: 320)
        } detail: {
            RunContainerView(store: store, ui: ui)
        }
        .toolbar {
            if ui.isComposerSuspended {
                Button("继续草稿", systemImage: "square.and.pencil") { ui.isComposerSuspended = false }
            }
        }
        .composerSheet(isPresented: ui.isPresentingComposer, isSuspended: ui.isComposerSuspended, onDismiss: {
            ui.isPresentingComposer = false
            ui.isComposerSuspended = false
        }) {
            ComposerSheet(
                store: store,
                initialProjectPath: ui.prefilledProjectPath,
                initialRequest: ui.prefilledRequest,
                initialMode: ui.prefilledOrchestrationMode,
                initialCheck: ui.prefilledCheck,
                initialCheckMode: ui.prefilledCheckMode,
                initialPreviewOptions: ui.prefilledPreviewOptions,
                initialPipeline: ui.prefilledPipeline,
                initialCapsule: ui.prefilledCapsule,
                ui: ui
            )
        }
        .confirmationDialog(
            ui.deletingRun.map { "删除「\($0.title)」？" } ?? "删除运行？",
            isPresented: deleteConfirmationBinding,
            titleVisibility: .visible,
            presenting: ui.deletingRun
        ) { run in
            Button("删除", role: .destructive) {
                if ui.splitPane?.id == run.id {
                    ui.closeSplit(in: store)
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
        .onChange(of: navigationState, initial: true) { previous, current in
            if previous.primaryRun != current.primaryRun {
                ui.revisePreviewTaskID = nil
                ui.inspectorTab = .overview
                ui.isShowingInspector = false
            }
            ui.resolvePendingNotification(in: store)
        }
        .onChange(of: store.runs) { _, newRuns in
            ui.syncSplitMetadata(from: newRuns)
        }
        .onChange(of: store.selectedRunID) { _, runID in
            if runID != nil { ui.closeExternalSession() }
        }
        .rerunDestination(store: store, ui: ui)
    }

    private var deleteConfirmationBinding: Binding<Bool> {
        Binding(
            get: { ui.deletingRun != nil },
            set: { if !$0 { ui.deletingRun = nil } }
        )
    }
}

// MARK: - Project-grouped sidebar

struct SidebarRunNavigation: FocusedValueKey {
    typealias Value = Self
    let previous: (() -> Void)?
    let next: (() -> Void)?
}

extension FocusedValues {
    var sidebarRunNavigation: SidebarRunNavigation? {
        get { self[SidebarRunNavigation.self] }
        set { self[SidebarRunNavigation.self] = newValue }
    }
}

struct SidebarView: View {
    @Bindable var store: WorkbenchStore
    @Bindable var ui: UIState
    @Environment(\.openWindow) private var openWindow
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @AppStorage("io.qiao.reduceFlowMotion") private var appReduceMotion = false

    @State private var collapsedProjects: Set<String> = []
    @State private var expandedFullProjects: Set<String> = []
    @State private var isPinnedSectionExpanded = true
    @State private var isArchivedSectionExpanded = false
    @AppStorage("io.qiao.sidebar.externalSessionsExpanded") private var isExternalSectionExpanded = false
    @FocusState private var isSearchFocused: Bool

    private let collapsedRunLimit = 5

    init(store: WorkbenchStore, ui: UIState) {
        self.store = store
        self.ui = ui
    }

    private var disclosureAnimation: Animation? {
        reduceMotion || appReduceMotion ? nil : .snappy(duration: 0.18, extraBounce: 0)
    }

    struct ProjectGroup: Identifiable {
        let key: String
        let name: String
        let projectPath: String?
        let runs: [RunRecord]
        var id: String { key }
        var isStandalone: Bool { projectPath == nil }
    }

    private var trimmedSearchQuery: String {
        ui.sidebarSearchQuery.trimmingCharacters(in: .whitespacesAndNewlines)
    }

    private var hasActiveSearch: Bool {
        !trimmedSearchQuery.isEmpty
    }

    private var isFiltering: Bool {
        hasActiveSearch || ui.sidebarFilter != .all
    }

    private var showsPinned: Bool { isPinnedSectionExpanded || hasActiveSearch }
    private var showsArchived: Bool { isArchivedSectionExpanded || hasActiveSearch }

    private func isCollapsed(_ group: ProjectGroup) -> Bool {
        !isFiltering && collapsedProjects.contains(group.key)
    }

    private func showsAllRuns(_ group: ProjectGroup) -> Bool {
        isFiltering || expandedFullProjects.contains(group.key)
    }

    private func matchesSearchAndFilter(_ run: RunRecord) -> Bool {
        guard ui.sidebarFilter.matches(run) else { return false }
        let q = trimmedSearchQuery
        guard !q.isEmpty else { return true }
        if run.title.localizedStandardContains(q) { return true }
        if store.displayProjectName(for: run).localizedStandardContains(q) { return true }
        if let projectPath = run.projectPath, projectPath.localizedStandardContains(q) { return true }
        return false
    }

    private var pinnedRuns: [RunRecord] {
        store.runs.filter { $0.isPinned && !$0.isArchived && matchesSearchAndFilter($0) }
    }

    private var archivedRuns: [RunRecord] {
        store.runs.filter { $0.isArchived && matchesSearchAndFilter($0) }
    }

    var projectGroups: [ProjectGroup] {
        var buckets: [String: [RunRecord]] = [:]
        var metadataByKey: [String: (name: String, projectPath: String?)] = [:]
        var order: [String] = []
        for run in store.runs where !run.isPinned && !run.isArchived && matchesSearchAndFilter(run) {
            let key = run.projectGroupKey
            if buckets[key] == nil {
                order.append(key)
                buckets[key] = []
                metadataByKey[key] = (run.projectDisplayName, run.projectPath)
            }
            buckets[key]?.append(run)
        }
        if !isFiltering {
            for key in store.discoveredProjectRuns.keys.sorted() where buckets[key] == nil {
                guard let item = store.discoveredProjectRuns[key]?.first else { continue }
                let name = item.projectPath.map { URL(fileURLWithPath: $0).lastPathComponent } ?? "独立收件箱"
                order.append(key)
                buckets[key] = []
                metadataByKey[key] = (name, item.projectPath)
            }
        }
        return order.compactMap { key in
            guard let list = buckets[key], let meta = metadataByKey[key] else { return nil }
            return ProjectGroup(
                key: key,
                name: meta.name,
                projectPath: meta.projectPath,
                runs: list
            )
        }
    }

    private var matchingExternalProjects: [ExternalAgentProject] {
        guard ui.sidebarFilter == .all else { return [] }
        let q = trimmedSearchQuery
        guard !q.isEmpty else { return store.externalAgentProjects }
        return store.externalAgentProjects.compactMap { proj in
            let projMatches = proj.projectName.localizedStandardContains(q) || proj.projectPath.localizedStandardContains(q)
            let sessionMatches = proj.sessions.filter { $0.title.localizedStandardContains(q) }
            if projMatches {
                return proj
            }
            if !sessionMatches.isEmpty {
                return ExternalAgentProject(
                    projectPath: proj.projectPath,
                    projectName: proj.projectName,
                    agents: proj.agents,
                    latestBranch: proj.latestBranch,
                    lastActiveAt: sessionMatches[0].updatedAt,
                    sessions: sessionMatches,
                    localQiaoDatabasePath: proj.localQiaoDatabasePath
                )
            }
            return nil
        }
    }

    private var hasAnyVisibleMatches: Bool {
        !pinnedRuns.isEmpty || !projectGroups.isEmpty || !archivedRuns.isEmpty || !matchingExternalProjects.isEmpty
    }

    var visibleRunIDs: [UUID] {
        let projects = projectGroups.flatMap { visibleRuns(in: $0) }
        return ((showsPinned ? pinnedRuns : []) + projects + (showsArchived ? archivedRuns : [])).map(\.id)
    }

    private func navigation(using proxy: ScrollViewProxy) -> SidebarRunNavigation? {
        guard !isSearchFocused, ui.renamingRunID == nil, ui.deletingRun == nil,
              !(ui.isPresentingComposer && !ui.isComposerSuspended), ui.presentedDiffUI == nil else { return nil }
        let visible = visibleRunIDs
        func action(_ direction: SidebarRunDirection) -> (() -> Void)? {
            guard let id = direction.target(from: store.selectedRunID, in: visible) else { return nil }
            return {
                guard let window = NSApp.keyWindow, NSApp.modalWindow == nil,
                      window.attachedSheet == nil, window.sheetParent == nil,
                      !(window.firstResponder is NSText) else { return }
                ui.selectSidebarRun(id, in: store)
                proxy.scrollTo(id)
            }
        }
        return SidebarRunNavigation(previous: action(.previous), next: action(.next))
    }

    var body: some View {
        ScrollViewReader { proxy in
            sidebar
                .focusedSceneValue(\.sidebarRunNavigation, navigation(using: proxy))
        }
    }

    private var sidebar: some View {
        VStack(spacing: 0) {
            ScrollView {
                LazyVStack(alignment: .leading, spacing: Space.l) {
                    VStack(spacing: Space.xs) {
                        HomeSidebarButton(isSelected: store.selectedRunID == nil && ui.selectedExternalSession == nil) {
                            ui.activePane = .primary
                            store.selectedRunID = nil
                            ui.closeExternalSession()
                        }

                        NewRunSidebarButton {
                            ui.openComposer(forProjectPath: store.selectedRun?.projectPath)
                        }

                        SidebarSearchAndFilterBar(
                            query: $ui.sidebarSearchQuery,
                            filter: $ui.sidebarFilter,
                            isSearchFocused: $isSearchFocused
                        )
                        .padding(.top, 2)
                    }
                    .overlay(alignment: .bottom) {
                        Divider().padding(.horizontal, Space.s).offset(y: Space.s)
                    }

                    if !pinnedRuns.isEmpty {
                        pinnedSection
                    }

                    if !projectGroups.isEmpty {
                        projectsSection
                    }

                    if !matchingExternalProjects.isEmpty {
                        externalProjectsSection
                    }

                    if !archivedRuns.isEmpty {
                        archivedSection
                    }
                }
                .padding(.horizontal, 10)
                .padding(.top, Space.s)
                .padding(.bottom, Space.l)
            }
            .overlay {
                if store.runs.isEmpty && store.externalAgentProjects.isEmpty && store.discoveredProjectRuns.isEmpty {
                    Text("还没有运行")
                        .font(.callout)
                        .foregroundStyle(.tertiary)
                } else if isFiltering && !hasAnyVisibleMatches {
                    VStack(spacing: 8) {
                        Text("没有匹配的运行")
                            .font(.callout)
                            .foregroundStyle(.tertiary)
                        Button("清除筛选") {
                            ui.sidebarSearchQuery = ""
                            ui.sidebarFilter = .all
                        }
                        .buttonStyle(.link)
                        .font(.caption)
                    }
                }
            }
            .onChange(of: ui.sidebarSearchFocusToken) { _, _ in
                isSearchFocused = true
            }

            BackendFooter(store: store)
        }
    }

    // MARK: Pinned Section

    private var pinnedSection: some View {
        VStack(alignment: .leading, spacing: Space.xs) {
            SidebarSectionHeader(title: "置顶", expanded: showsPinned, searching: hasActiveSearch) {
                withAnimation(disclosureAnimation) { isPinnedSectionExpanded.toggle() }
            }
            if showsPinned { runRows(pinnedRuns, indented: false) }
        }
    }

    private func runRows(_ runs: [RunRecord], indented: Bool) -> some View {
        ForEach(runs) { run in
            SidebarRunItem(
                store: store, ui: ui, run: run, subtitle: indented ? nil : store.displayProjectName(for: run),
                indented: indented, onOpenInNewWindow: { openWindow(id: "run-window", value: run) }
            )
            .id(run.id)
        }
    }

    // MARK: Projects Section

    private var projectsSection: some View {
        VStack(alignment: .leading, spacing: Space.xs) {
            Text("项目")
                .font(Typo.sectionHeader)
                .foregroundStyle(.secondary)
                .padding(.horizontal, Space.s)
                .frame(minHeight: 20)
                .accessibilityAddTraits(.isHeader)

            VStack(alignment: .leading, spacing: Space.s) {
                ForEach(projectGroups) { group in
                    projectBlock(group)
                }
            }
        }
    }

    @ViewBuilder
    private func projectBlock(_ group: ProjectGroup) -> some View {
        let collapsed = isCollapsed(group)
        let isExpandedAll = showsAllRuns(group)

        VStack(alignment: .leading, spacing: 2) {
            ProjectHeaderRow(
                name: group.isStandalone ? store.standaloneLocationName : group.name,
                searchQuery: trimmedSearchQuery,
                isStandalone: group.isStandalone,
                isCollapsed: collapsed,
                canCollapse: !isFiltering,
                discoveredRuns: isFiltering ? [] : (store.discoveredProjectRuns[group.key] ?? []),
                onImportDiscovered: { item in
                    await store.importDiscoveredRun(item)
                },
                onIgnoreDiscovered: { item in
                    store.ignoreDiscoveredDatabase(item.canonicalDatabasePath)
                },
                onToggleCollapse: {
                    withAnimation(disclosureAnimation) {
                        if collapsed {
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

            if !collapsed {
                runRows(visibleRuns(in: group), indented: true)
                if !isFiltering && group.runs.count > collapsedRunLimit {
                    Button {
                        withAnimation(disclosureAnimation) {
                            if isExpandedAll {
                                expandedFullProjects.remove(group.key)
                            } else {
                                expandedFullProjects.insert(group.key)
                            }
                        }
                    } label: {
                        Text(isExpandedAll ? "收起" : "展开显示")
                            .font(Typo.callout)
                            .foregroundStyle(.secondary)
                            .padding(.leading, Space.xl + Space.l + Space.s)
                            .padding(.vertical, Space.xs)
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
        VStack(alignment: .leading, spacing: Space.xs) {
            SidebarSectionHeader(title: "已归档", count: archivedRuns.count, expanded: showsArchived, searching: hasActiveSearch) {
                withAnimation(disclosureAnimation) { isArchivedSectionExpanded.toggle() }
            }
            if showsArchived { runRows(archivedRuns, indented: false) }
        }
    }

    // MARK: External Local Agent Sessions Section

    private var externalProjectsSection: some View {
        VStack(alignment: .leading, spacing: Space.xs) {
            SidebarSectionHeader(title: "本机 Agent 会话", count: matchingExternalProjects.count,
                                 expanded: isExternalSectionExpanded || hasActiveSearch, searching: hasActiveSearch) {
                withAnimation(disclosureAnimation) { isExternalSectionExpanded.toggle() }
            }

            if isExternalSectionExpanded || hasActiveSearch {
                VStack(alignment: .leading, spacing: 8) {
                    ForEach(matchingExternalProjects.prefix(6)) { extProj in
                        VStack(alignment: .leading, spacing: 2) {
                            HStack(spacing: Space.s) {
                                Image(systemName: "folder.badge.gearshape")
                                    .font(Typo.body)
                                    .foregroundStyle(.secondary)
                                    .frame(width: Space.l)
                                HighlightedText(extProj.projectName, query: trimmedSearchQuery, baseWeight: .medium)
                                    .font(Typo.bodyEmphasis)
                                    .foregroundStyle(.secondary)
                                    .lineLimit(1)
                                Spacer(minLength: 4)
                                Button {
                                    ui.openComposer(forProjectPath: extProj.projectPath, initialMode: "auto")
                                } label: {
                                    Image(systemName: "plus")
                                        .font(.system(size: 11, weight: .semibold))
                                        .foregroundStyle(.secondary)
                                        .frame(width: 20, height: 20)
                                }
                                .buttonStyle(.plain)
                                .help("在 \(extProj.projectName) 中新建运行")
                            }
                            .padding(.horizontal, Space.s)
                            .frame(minHeight: 28)

                            ForEach(extProj.sessions.prefix(hasActiveSearch ? 4 : 2), id: \.listID) { session in
                                SidebarExternalSessionItem(
                                    session: session,
                                    searchQuery: trimmedSearchQuery,
                                    isSelected: ui.selectedExternalSession?.listID == session.listID,
                                    hasDrafts: !(ui.externalSessionDrafts[session.listID]?.isEmpty ?? true),
                                    onSelect: { ui.selectExternalSession(session, in: store) },
                                    onOpen: { Task { await Platform.openExternalSession(session, in: store, ui: ui) } },
                                    onHandoff: { ui.openHandoff(from: session, in: store) },
                                    onCreateRun: {
                                        ui.openComposer(
                                            forProjectPath: session.projectPath,
                                            initialRequest: session.title,
                                            initialMode: "auto"
                                        )
                                    }
                                )
                            }
                        }
                    }
                }
            }
        }
    }

    private func visibleRuns(in group: ProjectGroup) -> [RunRecord] {
        guard !isCollapsed(group) else { return [] }
        guard !showsAllRuns(group), group.runs.count > collapsedRunLimit else {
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

private struct SidebarSectionHeader: View {
    let title: String
    var count: Int?
    let expanded: Bool
    let searching: Bool
    let toggle: () -> Void
    @State private var hovering = false

    var body: some View {
        if searching {
            label
        } else {
            Button(action: toggle) { label }
                .buttonStyle(.plain)
                .onHover { hovering = $0 }
                .accessibilityValue(expanded ? "已展开" : "已收起")
        }
    }

    private var label: some View {
        HStack(spacing: Space.xs) {
            Text(title)
            if let count {
                Text("\(count)").monospacedDigit().foregroundStyle(.tertiary)
            }
            Spacer(minLength: Space.xs)
            if !searching {
                Image(systemName: "chevron.right")
                    .font(.system(size: Typo.Size.micro, weight: .medium))
                    .rotationEffect(.degrees(expanded ? 90 : 0))
                    .accessibilityHidden(true)
            }
        }
        .font(Typo.sectionHeader)
        .foregroundStyle(.secondary)
        .padding(.horizontal, Space.s)
        .frame(minHeight: 20)
        .sidebarRowSurface(hovering: hovering && !searching)
        .contentShape(Rectangle())
        .accessibilityAddTraits(.isHeader)
    }
}

private extension View {
    func sidebarRowSurface(selected: Bool = false, hovering: Bool) -> some View {
        let shape = RoundedRectangle(cornerRadius: Radius.row, style: .continuous)
        return background(selected ? Palette.sidebarSelection : hovering ? Palette.sidebarHover : .clear, in: shape)
            .overlay {
                if selected { shape.strokeBorder(Palette.tileStroke, lineWidth: 1).allowsHitTesting(false) }
            }
    }
}

private struct HomeSidebarButton: View {
    let isSelected: Bool
    let action: () -> Void
    @State private var hovering = false

    var body: some View {
        Button(action: action) {
            HStack(spacing: Space.s) {
                Image(systemName: isSelected ? "house.fill" : "house")
                    .font(Typo.bodyEmphasis)
                    .foregroundStyle(isSelected ? .primary : .secondary)
                    .frame(width: Space.l)
                Text("主页")
                    .font(Typo.body.weight(isSelected ? .semibold : .medium))
                    .foregroundStyle(.primary)
                Spacer(minLength: 0)
            }
            .padding(.horizontal, Space.s)
            .frame(minHeight: 28)
            .sidebarRowSurface(selected: isSelected, hovering: hovering)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .onHover { hovering = $0 }
        .accessibilityAddTraits(isSelected ? .isSelected : [])
    }
}

private struct SidebarExternalSessionItem: View {
    let session: ExternalAgentSession
    let searchQuery: String
    let isSelected: Bool
    let hasDrafts: Bool
    let onSelect: () -> Void
    let onOpen: () -> Void
    let onHandoff: () -> Void
    let onCreateRun: () -> Void
    @State private var hovering = false

    var body: some View {
        Button(action: onSelect) {
            HStack(spacing: Space.s) {
                RoleGlyph(agent: session.agent, size: Space.l)
                HighlightedText(session.title, query: searchQuery, baseWeight: isSelected ? .medium : .regular)
                    .font(Typo.body.weight(isSelected ? .medium : .regular))
                    .foregroundStyle(isSelected ? .primary : .secondary)
                    .lineLimit(1)
                Spacer(minLength: 4)
                if hasDrafts {
                    Image(systemName: "pencil.line")
                        .font(.system(size: 10))
                        .foregroundStyle(.tertiary)
                        .help("有未发送的草稿")
                }
                if session.isRunning {
                    Circle().fill(.green).frame(width: 6, height: 6)
                        .help("活跃中")
                }
            }
            .padding(.leading, Space.xl)
            .padding(.trailing, Space.s)
            .frame(minHeight: 28)
            .sidebarRowSurface(selected: isSelected, hovering: hovering)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .onHover { hovering = $0 }
        .help("在 Qiao 中查看会话。右键可在原 Agent 继续")
        .accessibilityAddTraits(isSelected ? [.isButton, .isSelected] : .isButton)
        .contextMenu {
            Button("在 Qiao 中查看", action: onSelect)
            Button(session.openActionTitle, action: onOpen)
            Divider()
            Button("交给团队开工…", action: onHandoff)
            Button("以标题新建 Qiao 运行…", action: onCreateRun)
            Divider()
            Button("复制会话标题") { Platform.copy(session.title) }
            Button("在访达中显示项目") { Platform.reveal(session.projectPath) }
        }
    }
}

private struct NewRunSidebarButton: View {
    let action: () -> Void
    @State private var hovering = false

    var body: some View {
        Button(action: action) {
            HStack(spacing: Space.s) {
                Image(systemName: "square.and.pencil")
                    .font(Typo.bodyEmphasis)
                    .foregroundStyle(.secondary)
                    .frame(width: Space.l)
                Text("新建运行")
                    .font(Typo.bodyEmphasis)
                    .foregroundStyle(.primary)
                Spacer(minLength: 0)
            }
            .padding(.horizontal, Space.s)
            .frame(minHeight: 28)
            .sidebarRowSurface(hovering: hovering)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .onHover { hovering = $0 }
    }
}

private struct SidebarSearchAndFilterBar: View {
    @Binding var query: String
    @Binding var filter: SidebarRunFilter
    var isSearchFocused: FocusState<Bool>.Binding

    var body: some View {
        HStack(spacing: 6) {
            HStack(spacing: 6) {
                Image(systemName: "magnifyingglass")
                    .font(.system(size: 11, weight: .medium))
                    .foregroundStyle(.tertiary)

                TextField("搜索运行或仓库 (⌘F)", text: $query)
                    .textFieldStyle(.plain)
                    .font(.system(size: 12))
                    .focused(isSearchFocused)
                    .onExitCommand {
                        query = ""
                        isSearchFocused.wrappedValue = false
                    }

                if !query.isEmpty {
                    Button {
                        query = ""
                    } label: {
                        Image(systemName: "xmark.circle.fill")
                            .font(.system(size: 11))
                            .foregroundStyle(.tertiary)
                    }
                    .buttonStyle(.plain)
                    .help("清空搜索")
                }
            }
            .padding(.horizontal, 8)
            .padding(.vertical, 5)
            .background(Palette.well, in: RoundedRectangle(cornerRadius: Radius.control, style: .continuous))

            Menu {
                ForEach(SidebarRunFilter.allCases) { option in
                    Button {
                        filter = option
                    } label: {
                        if filter == option {
                            Label(option.rawValue, systemImage: "checkmark")
                        } else {
                            Text(option.rawValue)
                        }
                    }
                }
            } label: {
                ZStack(alignment: .topTrailing) {
                    Image(systemName: "line.3.horizontal.decrease")
                        .font(.system(size: 12, weight: .medium))
                        .foregroundStyle(filter == .all ? Color.secondary : Color.accentColor)
                        .frame(width: 26, height: 26)
                        .background(
                            filter == .all ? Palette.well : Color.accentColor.opacity(0.12),
                            in: RoundedRectangle(cornerRadius: Radius.control, style: .continuous)
                        )
                    if filter != .all {
                        Circle()
                            .fill(Color.accentColor)
                            .frame(width: 5, height: 5)
                            .offset(x: -2, y: 2)
                    }
                }
            }
            .menuStyle(.borderlessButton)
            .menuIndicator(.hidden)
            .fixedSize()
            .help("筛选运行状态：\(filter.rawValue)")
        }
    }
}

private struct ProjectHeaderRow: View {
    let name: String
    let searchQuery: String
    let isStandalone: Bool
    let isCollapsed: Bool
    let canCollapse: Bool
    let discoveredRuns: [DiscoveredProjectRun]
    let onImportDiscovered: (DiscoveredProjectRun) async -> Void
    let onIgnoreDiscovered: (DiscoveredProjectRun) -> Void
    let onToggleCollapse: () -> Void
    let onNewRunInProject: () -> Void
    let onRevealProject: (() -> Void)?

    @State private var hovering = false
    @State private var isShowingDiscoveredPopover = false

    var body: some View {
        HStack(spacing: Space.s) {
            if canCollapse {
                Button(action: onToggleCollapse) { projectLabel }
                    .buttonStyle(.plain)
                    .accessibilityValue(isCollapsed ? "已收起" : "已展开")
            } else {
                projectLabel
            }

            if !discoveredRuns.isEmpty {
                Button {
                    isShowingDiscoveredPopover.toggle()
                } label: {
                    Text("未导入 \(discoveredRuns.count)")
                        .font(.system(size: 11, weight: .medium))
                        .monospacedDigit()
                        .foregroundStyle(.secondary)
                        .padding(.horizontal, 6)
                        .padding(.vertical, 2)
                        .background(Palette.well, in: Capsule())
                        .fixedSize()
                }
                .buttonStyle(.plain)
                .help("发现 \(discoveredRuns.count) 个尚未导入侧栏的运行")
                .popover(isPresented: $isShowingDiscoveredPopover, arrowEdge: .trailing) {
                    discoveredRunsPopover
                }
            }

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
        .padding(.horizontal, Space.s)
        .frame(minHeight: 28)
        .sidebarRowSurface(hovering: hovering)
        .onHover { hovering = $0 }
        .contextMenu {
            Button("在此项目新建运行", action: onNewRunInProject)
            if let onRevealProject {
                Button("在访达中显示项目文件夹", action: onRevealProject)
            }
            if canCollapse {
                Divider()
                Button(isCollapsed ? "展开项目" : "折叠项目", action: onToggleCollapse)
            }
        }
    }

    private var projectLabel: some View {
        HStack(spacing: Space.s) {
            Image(systemName: iconName)
                .font(Typo.body)
                .foregroundStyle(.secondary)
                .frame(width: Space.l)
            HighlightedText(name, query: searchQuery, baseWeight: .medium)
                .font(Typo.bodyEmphasis)
                .foregroundStyle(.secondary)
                .lineLimit(1)
            Spacer(minLength: 0)
        }
        .contentShape(Rectangle())
    }

    private var discoveredRunsPopover: some View {
        VStack(alignment: .leading, spacing: 10) {
            Text("尚未导入的项目运行")
                .font(.callout.weight(.semibold))
            Text(isStandalone ? "这些\(name)位于应用运行目录中。" : "以下运行位于应用运行目录中，属于项目 \(name)。")
                .font(.caption)
                .foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)

            Divider()

            VStack(alignment: .leading, spacing: 8) {
                ForEach(discoveredRuns) { item in
                    HStack(spacing: 10) {
                        VStack(alignment: .leading, spacing: 2) {
                            HStack(spacing: 6) {
                                Text(item.requestSummary ?? item.displayBranch)
                                    .font(.system(size: 12, weight: .medium, design: .monospaced))
                                    .lineLimit(1)
                                Text(RunStatusStyle.of(status: item.status, approved: item.approved == true).label)
                                    .font(.caption2)
                                    .foregroundStyle(RunStatusStyle.of(status: item.status, approved: item.approved == true).tint)
                            }
                            Text("\(item.completedTasks)/\(item.totalTasks) 完成 · \(URL(fileURLWithPath: item.canonicalDatabasePath).deletingLastPathComponent().lastPathComponent)")
                                .font(.caption)
                                .foregroundStyle(.tertiary)
                                .lineLimit(1)
                            if let activity = item.latestActivity ?? item.createdAt, let date = TimeFormat.date(activity) {
                                Text("\(item.displayBranch) · \(date.formatted())")
                                    .font(.caption2)
                                    .foregroundStyle(.secondary)
                            }
                        }
                        Spacer(minLength: 8)
                        Button("忽略") {
                            onIgnoreDiscovered(item)
                            if discoveredRuns.count <= 1 {
                                isShowingDiscoveredPopover = false
                            }
                        }
                        .controlSize(.small)
                        Button("导入") {
                            Task {
                                await onImportDiscovered(item)
                                if discoveredRuns.count <= 1 {
                                    isShowingDiscoveredPopover = false
                                }
                            }
                        }
                        .buttonStyle(.borderedProminent)
                        .controlSize(.small)
                    }
                }
            }
        }
        .padding(14)
        .frame(width: 340)
    }

    private var iconName: String {
        if hovering && canCollapse {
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
        HStack(spacing: Space.xs) {
            if isRenaming {
                inlineRenameField
                    .padding(.leading, Space.l + Space.s)
            } else {
                Button {
                    ui.selectSidebarRun(run.id, in: store)
                } label: {
                    HStack(spacing: Space.s) {
                        StatusDot(indicator: indicator)
                            .frame(width: Space.l)

                        VStack(alignment: .leading, spacing: 1) {
                            HighlightedText(run.title, query: ui.sidebarSearchQuery, baseWeight: titleWeight)
                                .font(Typo.body.weight(titleWeight))
                                .foregroundStyle(.primary)
                                .opacity(isSelected || run.isUnread ? 1.0 : 0.88)
                                .lineLimit(1)
                            if let subtitle {
                                HighlightedText(subtitle, query: ui.sidebarSearchQuery)
                                    .font(Typo.caption)
                                    .foregroundStyle(.tertiary)
                                    .lineLimit(1)
                            }
                        }

                        Spacer(minLength: 4)

                        if !hovering {
                            trailingIndicators
                        }
                    }
                    .frame(maxWidth: .infinity, minHeight: subtitle == nil ? 28 : 38, alignment: .leading)
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .accessibilityAddTraits(isSelected ? .isSelected : [])

                if hovering {
                    hoverQuickActions
                }
            }
        }
        .padding(.leading, indented ? Space.xl : Space.s)
        .padding(.trailing, Space.s)
        .frame(minHeight: subtitle == nil ? 28 : 38)
        .sidebarRowSurface(selected: isSelected, hovering: hovering || isRenaming)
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
            .background(Palette.well, in: RoundedRectangle(cornerRadius: Radius.control, style: .continuous))
            .overlay(
                RoundedRectangle(cornerRadius: Radius.control, style: .continuous)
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

        Button {
            ui.openRerun(run, in: store)
        } label: {
            Label("以此运行为起点新建…", systemImage: "plus.square.on.square")
        }
        Button {
            ui.openTemplateExtractor(for: run, in: store)
        } label: {
            Label("存为管线模板…", systemImage: "point.3.connected.trianglepath.dotted")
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
                    ui.closeSplit(in: store)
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
            ui.closeSplit(in: store)
        }
        store.toggleArchiveRun(run.id)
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

    private var indicator: RunIndicator {
        RunIndicator.of(run, extra: store.liveAttention(for: run))
    }

    /// Calm states stay a dot in the leading slot; only "needs you" states earn a capsule.
    @ViewBuilder
    private var trailingStatusIndicator: some View {
        if let label = indicator.label {
            capsule(label, tint: indicator.tint)
                .help(indicator.help)
        } else if indicator.kind == .running,
                  let done = run.sidebarStatus.completed, let total = run.sidebarStatus.total, total > 0 {
            Text("\(done)/\(total)")
                .font(.caption2.monospacedDigit())
                .foregroundStyle(.tertiary)
                .help("已完成 \(done) 个任务，共 \(total) 个")
        }
    }

    private func capsule(_ label: String, tint: Color) -> some View {
        Text(label)
            .font(.caption2.monospacedDigit())
            .foregroundStyle(tint)
            .padding(.horizontal, 6)
            .padding(.vertical, 2)
            .background(tint.opacity(Tint.fill), in: Capsule())
            .fixedSize()
    }
}

enum BackendFooterStatus: String {
    case ready = "后端就绪"
    case halted = "执行器已停止"
    case missing = "未找到 qiao"

    static func visible(ready: Bool, halted: Bool, developerMode: Bool) -> Self? {
        if halted { return .halted }
        if !ready { return .missing }
        return developerMode ? .ready : nil
    }
}

private struct BackendFooter: View {
    let store: WorkbenchStore

    var body: some View {
        let status = BackendFooterStatus.visible(ready: store.resolvedExecutableURL != nil,
                                                 halted: store.isDriverHalted,
                                                 developerMode: store.developerMode)
        HStack(spacing: 8) {
            if let status {
                Circle()
                    .fill(status == .ready ? Color.green : .orange)
                    .frame(width: 6, height: 6)
                    .accessibilityHidden(true)
                Text(status.rawValue)
                    .font(.caption)
                    .foregroundStyle(status == .halted ? AnyShapeStyle(.orange) : AnyShapeStyle(.secondary))
                    .help(status == .halted ? "当前运行的后台执行器已停止，可在运行页恢复" : status.rawValue)
            }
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
