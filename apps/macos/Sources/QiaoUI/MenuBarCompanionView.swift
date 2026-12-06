import AppKit
import QiaoKit
import SwiftUI

struct MenuBarRunSummary {
    struct Action: Identifiable {
        let run: RunRecord
        let item: MenuBarAttentionItem
        var id: String { "\(run.id)-\(item.taskID)-\(item.kind.rawValue)" }
        var target: RunNotificationTarget { .init(runID: run.id, taskID: item.taskID) }

        var label: String {
            switch item.kind {
            case .question: "回答提问"
            case .model: "选择模型"
            case .review: "审批合入"
            case .retry: "重试失败任务"
            }
        }

        var symbol: String {
            switch item.kind {
            case .question: "questionmark.bubble"
            case .model: "cpu"
            case .review: "checkmark.seal"
            case .retry: "arrow.clockwise"
            }
        }
    }

    let running: [RunRecord]
    let attention: [Action]

    init(runs: [RunRecord]) {
        let visible = runs.filter { !$0.isArchived && !$0.isApproved && $0.lastKnownStatus != "cancelled" }
        running = visible.filter {
            ($0.sidebarStatus.claimed ?? 0) > 0 || $0.lastKnownStatus == "running" || ($0.lastKnownStatus == "pending" &&
                ["running", "starting"].contains($0.sidebarStatus.driverState))
        }
        attention = visible.flatMap { run in
            (run.sidebarStatus.attentionTasks ?? []).map { Action(run: run, item: $0) }
        }
    }
}

public enum MenuBarCompanionPreference {
    public static let storageKey = "io.qiao.showMenuBarCompanion"

    /// Prevents `MenuBarExtra` KVO write-backs of an unchanged visibility value from
    /// writing back to `@AppStorage` / `UserDefaults` and causing an infinite
    /// `NSUserDefaultsDidChangeNotification` -> `AppGraph` main-thread update loop.
    @MainActor
    public static func deduplicatedBinding(_ source: Binding<Bool>) -> Binding<Bool> {
        Binding(
            get: { source.wrappedValue },
            set: { newValue in
                guard source.wrappedValue != newValue else { return }
                source.wrappedValue = newValue
            }
        )
    }
}

public struct MenuBarCompanionLabel: View {
    let store: WorkbenchStore
    @MainActor private static var bridgeCache: [Int: NSImage] = [:]

    public init(store: WorkbenchStore) { self.store = store }

    public var body: some View {
        let count = MenuBarRunSummary(runs: store.runs).attention.count
        Image(nsImage: Self.bridge(count: count))
            .accessibilityLabel(count == 0 ? "Qiao" : "Qiao，\(count) 项需要处理")
            .onAppear { store.startBackgroundMonitorIfNeeded() }
    }

    // A single template image keeps the bridge and count legible in either menu bar appearance.
    // Cached per displayed count bucket (0...99, 100 == "99+") so SwiftUI sees a stable NSImage
    // reference instead of re-allocating and re-laying out the status item on unrelated updates.
    @MainActor
    static func bridge(count: Int) -> NSImage {
        let bucket = max(0, min(count, 100))
        if let cached = bridgeCache[bucket] {
            return cached
        }
        let text = (bucket > 99 ? "99+" : "\(bucket)") as NSString
        let attributes: [NSAttributedString.Key: Any] = [
            .font: NSFont.monospacedDigitSystemFont(ofSize: 9, weight: .semibold),
            .foregroundColor: NSColor.black
        ]
        let badgeWidth = bucket > 0 ? max(13, ceil(text.size(withAttributes: attributes).width) + 5) : 0
        let size = NSSize(width: bucket > 0 ? 23 + badgeWidth : 20, height: 18)
        let image = NSImage(size: size, flipped: false) { _ in
            NSColor.black.setStroke()
            let spans = NSBezierPath()
            spans.lineWidth = 1.65
            spans.lineCapStyle = .round
            spans.move(to: NSPoint(x: 1, y: 12))
            spans.line(to: NSPoint(x: 19, y: 12))
            for x in [CGFloat(2), 10] {
                spans.move(to: NSPoint(x: x, y: 5))
                spans.curve(to: NSPoint(x: x + 8, y: 5),
                            controlPoint1: NSPoint(x: x, y: 12.5), controlPoint2: NSPoint(x: x + 8, y: 12.5))
            }
            spans.stroke()
            if bucket > 0 {
                let badge = NSRect(x: 22, y: 2, width: badgeWidth, height: 14)
                NSBezierPath(roundedRect: badge, xRadius: 5, yRadius: 5).stroke()
                let label = text.size(withAttributes: attributes)
                text.draw(at: NSPoint(x: badge.midX - label.width / 2, y: badge.midY - label.height / 2),
                          withAttributes: attributes)
            }
            return true
        }
        image.isTemplate = true
        bridgeCache[bucket] = image
        return image
    }
}

public struct MenuBarCompanionView: View {
    let store: WorkbenchStore
    let ui: UIState
    @Environment(\.openWindow) private var openWindow

    public init(store: WorkbenchStore, ui: UIState) {
        self.store = store
        self.ui = ui
    }

    public var body: some View {
        let summary = MenuBarRunSummary(runs: store.runs)
        let project = ui.isPresentingComposer ? ui.prefilledProjectPath : ui.activeWorkspace(primaryStore: store).store.selectedRun?.projectPath
        VStack(alignment: .leading, spacing: 12) {
            HStack {
                Text("Qiao").font(.headline)
                Spacer()
                Button("打开主窗口", systemImage: "macwindow", action: activateMain)
                    .buttonStyle(.borderless)
            }
            Divider()
            ScrollView {
                VStack(alignment: .leading, spacing: 14) {
                    section("需要你处理") {
                        if summary.attention.isEmpty { empty("暂无待办") }
                        ForEach(summary.attention) { action in
                            Button {
                                activateMain()
                                ui.navigate(to: action.target, in: store)
                            } label: {
                                HStack {
                                    Image(systemName: action.symbol).frame(width: 18).foregroundStyle(.orange)
                                    VStack(alignment: .leading, spacing: 2) {
                                        Text(!store.developerMode && action.item.kind == .review ? "确认应用改动" : action.label)
                                        Text("\(action.run.title) · #\(action.item.taskID)").font(.caption)
                                            .lineLimit(1).foregroundStyle(.secondary)
                                    }
                                    Spacer()
                                    Image(systemName: "chevron.right").font(.caption2).foregroundStyle(.tertiary)
                                }.contentShape(Rectangle())
                            }.buttonStyle(.plain)
                        }
                    }
                    section("运行中") {
                        if summary.running.isEmpty { empty("暂无正在运行的任务") }
                        ForEach(summary.running) { run in
                            Button {
                                activateMain()
                                ui.navigate(to: .init(runID: run.id, taskID: nil), in: store)
                            } label: {
                                VStack(alignment: .leading, spacing: 4) {
                                    HStack {
                                        Text(run.title).lineLimit(1)
                                        Spacer()
                                        if let total = run.sidebarStatus.total, let done = run.sidebarStatus.completed {
                                            Text("\(done) / \(total)").font(.caption.monospacedDigit())
                                        }
                                    }
                                    if let total = run.sidebarStatus.total, total > 0, let done = run.sidebarStatus.completed {
                                        ProgressView(value: Double(done), total: Double(total)).progressViewStyle(.linear)
                                    }
                                }.contentShape(Rectangle())
                            }.buttonStyle(.plain)
                        }
                    }
                    if store.backendCapabilities.contains(.hubNodes) {
                        section("在线远端工作机") {
                            if let nodes = store.workerNodes {
                                let online = nodes.filter { $0.online && !$0.isLocal }
                                if online.isEmpty { empty("暂无在线工作机") }
                                ForEach(online) { node in
                                    HStack {
                                        Label(node.name, systemImage: node.os.symbol).lineLimit(1)
                                        Spacer()
                                        Text("\(node.used) / \(node.maxConcurrency)").monospacedDigit()
                                    }.font(.caption)
                                }
                            } else { empty(store.workerNodesError ?? "正在读取工作机…") }
                        }
                    }
                }.frame(maxWidth: .infinity, alignment: .leading)
            }
            if store.backendCapabilities.contains(.recipes) {
                Divider()
                RecipeCatalogContent(store: store, project: project) { recipes in
                    let template = store.developerMode ? "配方" : StandardModeCopy.workflowTemplate
                    Menu(ui.isPresentingComposer ? "载入\(template)到当前草稿" : "从\(template)新建运行", systemImage: "books.vertical") {
                        ForEach([RecipeWire.Source.repo, .builtin], id: \.self) { source in
                            let group = recipes.filter { $0.source == source }
                            if !group.isEmpty {
                                let groupName = source == .repo ? (store.developerMode ? "仓库" : "项目") : "内置"
                                Section("\(groupName)\(template)") {
                                    ForEach(group) { recipe in
                                        Button(recipe.name) {
                                            activateMain()
                                            ui.openRecipe(recipe, project: project)
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        .padding(15).frame(width: 318, height: 375)
        .task(id: store.hubConfigurationID) { await store.monitorWorkerNodes() }
    }

    private func activateMain() {
        openWindow(id: "main")
        NSApp.activate()
    }

    private func section<Content: View>(_ title: String, @ViewBuilder content: () -> Content) -> some View {
        VStack(alignment: .leading, spacing: 7) {
            Text(title).font(.caption.weight(.semibold)).foregroundStyle(.secondary)
            content()
        }
    }

    private func empty(_ message: String) -> some View {
        Text(message).font(.callout).foregroundStyle(.secondary)
    }
}

extension UIState {
    func openRecipe(_ recipe: RecipeWire, project: String?) {
        if !isPresentingComposer {
            openComposer(forProjectPath: project, initialMode: "custom",
                         initialCheck: recipe.recommendedCheck, checkMode: .auto, initialPipeline: recipe.pipeline)
        }
        isComposerSuspended = false
        pendingComposerRecipe = recipe
    }
}
