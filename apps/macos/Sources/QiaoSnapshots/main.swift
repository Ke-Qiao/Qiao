import AppKit
import QiaoKit
import QiaoUI
import SwiftUI

// Renders fixture states of the real window into PNG files for visual review.
// Usage: qiao-snapshots <output-directory>

let outputDirectory = URL(
    fileURLWithPath: CommandLine.arguments.dropFirst().first ?? "/tmp/qiao-snapshots",
    isDirectory: true
)
try? FileManager.default.createDirectory(at: outputDirectory, withIntermediateDirectories: true)

let application = NSApplication.shared
// A regular app can own a key window, so prominent controls render in their active state.
application.setActivationPolicy(.regular)

@MainActor
func render<Content: View>(_ name: String, size: CGSize, dark: Bool, window chrome: Bool = true, @ViewBuilder content: () -> Content) {
    let controller = NSHostingController(rootView: content())
    controller.sceneBridgingOptions = [.toolbars, .title]

    let window = NSWindow(
        contentRect: NSRect(origin: .zero, size: size),
        styleMask: chrome ? [.titled, .closable, .miniaturizable, .resizable, .fullSizeContentView] : [.borderless],
        backing: .buffered,
        defer: false
    )
    window.contentViewController = controller
    window.toolbarStyle = .unified
    window.titleVisibility = .hidden
    window.appearance = NSAppearance(named: dark ? .darkAqua : .aqua)
    window.setContentSize(size)
    window.setFrameOrigin(NSPoint(x: -30_000, y: -30_000))
    window.makeKeyAndOrderFront(nil)
    NSApp.activate(ignoringOtherApps: true)

    for _ in 0..<12 {
        RunLoop.main.run(until: Date().addingTimeInterval(0.08))
    }

    let view: NSView = window.contentView?.superview ?? controller.view
    guard let bitmap = view.bitmapImageRepForCachingDisplay(in: view.bounds) else {
        print("✗ \(name): no bitmap")
        return
    }
    view.cacheDisplay(in: view.bounds, to: bitmap)
    let url = outputDirectory.appendingPathComponent("\(name).png")
    if let data = bitmap.representation(using: .png, properties: [:]) {
        try? data.write(to: url)
        print("✓ \(url.path)")
    }
    window.orderOut(nil)
}

MainActor.assumeIsolated {
    let size = CGSize(width: 1320, height: 860)
    let compactSize = CGSize(width: 1120, height: 820)
    for dark in [false, true] {
        let suffix = dark ? "dark" : "light"

        // 1. Default unobstructed view when selecting a run (project-grouped sidebar, panel closed)
        do {
            let store = DemoData.makeStore(.review)
            render("1-review-\(suffix)", size: size, dark: dark) { QiaoRootView(store: store, ui: UIState()) }
        }
        // 2. Clicking an in-progress agent in a compact window: non-occluded flow + live worktree & prompt
        do {
            let store = DemoData.makeStore(.running)
            let ui = UIState()
            ui.selectAgent(3, in: store)
            render("3-running-\(suffix)", size: compactSize, dark: dark) { QiaoRootView(store: store, ui: ui) }
        }
        // 3. Reviewing integrated changes
        do {
            let store = DemoData.makeStore(.review)
            let ui = UIState()
            ui.selectAgent(4, in: store)
            ui.inspectorTab = .changes
            render("2-changes-\(suffix)", size: size, dark: dark) { QiaoRootView(store: store, ui: ui) }
        }
        // 4. Dispatch waiting state
        do {
            let store = DemoData.makeStore(.dispatch)
            render("4-dispatch-\(suffix)", size: size, dark: dark) { QiaoRootView(store: store, ui: UIState()) }
        }
        // 5. Activity timeline
        do {
            let store = DemoData.makeStore(.review)
            let ui = UIState()
            ui.mode = .activity
            render("5-activity-\(suffix)", size: size, dark: dark) { QiaoRootView(store: store, ui: ui) }
        }
        // 6. Welcome empty state
        do {
            let store = DemoData.makeStore(.welcome)
            render("6-welcome-\(suffix)", size: size, dark: dark) { QiaoRootView(store: store, ui: UIState()) }
        }
        // 7. Composer sheet
        do {
            let store = DemoData.makeStore(.welcome)
            render("7-composer-\(suffix)", size: CGSize(width: 620, height: 640), dark: dark, window: false) {
                DemoData.composer(store)
            }
        }
        // 8. Split workspace + sidebar unread/archived/rename states
        do {
            let store = DemoData.makeStore(.review)
            let runningFixture = DemoData.makeStore(.running)
            let ui = UIState()
            if let pinnedRun = store.runs.first(where: { $0.isPinned }) {
                ui.splitPane = SplitPane(run: pinnedRun, side: .trailing, sourceStore: runningFixture)
                ui.splitPane?.ui.mode = .activity
            }
            if let editable = store.runs.first(where: { $0.title.contains("整理健康检查") }) {
                ui.renamingRunID = editable.id
            }
            render("8-split-\(suffix)", size: CGSize(width: 1440, height: 860), dark: dark) {
                QiaoRootView(store: store, ui: ui)
            }
        }
    }
}
