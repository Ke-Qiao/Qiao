import AppKit
import Foundation
import QiaoKit
import QiaoUI
import SwiftUI

// Renders fixture states of the real window into PNG files for visual review & regression testing.
// Usage: qiao-snapshots <output-directory> [--compare <baseline-directory>]

let args = Array(CommandLine.arguments.dropFirst())
var outputPath = "/tmp/qiao-snapshots"
var compareBaselinePath: String?
var argIndex = 0
while argIndex < args.count {
    if args[argIndex] == "--compare", argIndex + 1 < args.count {
        compareBaselinePath = args[argIndex + 1]
        argIndex += 2
    } else {
        outputPath = args[argIndex]
        argIndex += 1
    }
}

let outputDirectory = URL(fileURLWithPath: outputPath, isDirectory: true)
try? FileManager.default.createDirectory(at: outputDirectory, withIntermediateDirectories: true)

let baselineDirectory = compareBaselinePath.map { URL(fileURLWithPath: $0, isDirectory: true) }
let diffOutputDirectory = URL(fileURLWithPath: "/tmp/qiao-snapshot-diffs", isDirectory: true)
let pixelMismatchTolerance = 0.005 // 0.5% tolerance per SDD v2 Section 3.5 E3

let application = NSApplication.shared
application.setActivationPolicy(.regular)

struct ComparisonFailure {
    let name: String
    let reason: String
}

private func extractRGBABytes(from rep: NSBitmapImageRep) -> [UInt8]? {
    let w = rep.pixelsWide
    let h = rep.pixelsHigh
    guard w > 0, h > 0, let cgImage = rep.cgImage else { return nil }
    var bytes = [UInt8](repeating: 0, count: w * h * 4)
    let colorSpace = CGColorSpaceCreateDeviceRGB()
    guard let ctx = CGContext(
        data: &bytes,
        width: w,
        height: h,
        bitsPerComponent: 8,
        bytesPerRow: w * 4,
        space: colorSpace,
        bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue
    ) else {
        return nil
    }
    ctx.draw(cgImage, in: CGRect(x: 0, y: 0, width: w, height: h))
    return bytes
}

private func writeDiffPNG(
    name: String,
    width: Int,
    height: Int,
    actual: [UInt8],
    baseline: [UInt8]
) -> String? {
    try? FileManager.default.createDirectory(at: diffOutputDirectory, withIntermediateDirectories: true)
    var out = [UInt8](repeating: 0, count: width * height * 4)
    for px in 0..<(width * height) {
        let i = px * 4
        let dr = abs(Int(actual[i]) - Int(baseline[i]))
        let dg = abs(Int(actual[i + 1]) - Int(baseline[i + 1]))
        let db = abs(Int(actual[i + 2]) - Int(baseline[i + 2]))
        let da = abs(Int(actual[i + 3]) - Int(baseline[i + 3]))
        if dr > 2 || dg > 2 || db > 2 || da > 2 {
            out[i] = 255
            out[i + 1] = 36
            out[i + 2] = 64
            out[i + 3] = 255
        } else {
            out[i] = actual[i] / 3
            out[i + 1] = actual[i + 1] / 3
            out[i + 2] = actual[i + 2] / 3
            out[i + 3] = 255
        }
    }
    let colorSpace = CGColorSpaceCreateDeviceRGB()
    guard let ctx = CGContext(
        data: &out,
        width: width,
        height: height,
        bitsPerComponent: 8,
        bytesPerRow: width * 4,
        space: colorSpace,
        bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue
    ), let cg = ctx.makeImage() else {
        return nil
    }
    let rep = NSBitmapImageRep(cgImage: cg)
    let diffURL = diffOutputDirectory.appendingPathComponent("\(name)-diff.png")
    if let data = rep.representation(using: .png, properties: [:]) {
        try? data.write(to: diffURL)
        return diffURL.path
    }
    return nil
}

private func compareAgainstBaseline(name: String, renderedRep: NSBitmapImageRep, baselineDir: URL) -> ComparisonFailure? {
    let baseURL = baselineDir.appendingPathComponent("\(name).png")
    guard let baseData = try? Data(contentsOf: baseURL),
          let baseRep = NSBitmapImageRep(data: baseData) else {
        return ComparisonFailure(name: name, reason: "missing baseline at \(baseURL.path)")
    }

    guard renderedRep.pixelsWide == baseRep.pixelsWide,
          renderedRep.pixelsHigh == baseRep.pixelsHigh else {
        return ComparisonFailure(
            name: name,
            reason: "size mismatch: got \(renderedRep.pixelsWide)x\(renderedRep.pixelsHigh), expected \(baseRep.pixelsWide)x\(baseRep.pixelsHigh)"
        )
    }

    guard let actualBytes = extractRGBABytes(from: renderedRep),
          let baseBytes = extractRGBABytes(from: baseRep) else {
        return ComparisonFailure(name: name, reason: "unable to extract RGBA pixels")
    }

    let totalPixels = renderedRep.pixelsWide * renderedRep.pixelsHigh
    var mismatched = 0
    for px in 0..<totalPixels {
        let i = px * 4
        let dr = abs(Int(actualBytes[i]) - Int(baseBytes[i]))
        let dg = abs(Int(actualBytes[i + 1]) - Int(baseBytes[i + 1]))
        let db = abs(Int(actualBytes[i + 2]) - Int(baseBytes[i + 2]))
        let da = abs(Int(actualBytes[i + 3]) - Int(baseBytes[i + 3]))
        if dr > 2 || dg > 2 || db > 2 || da > 2 {
            mismatched += 1
        }
    }

    let ratio = Double(mismatched) / Double(max(1, totalPixels))
    if ratio > pixelMismatchTolerance {
        let diffPath = writeDiffPNG(
            name: name,
            width: renderedRep.pixelsWide,
            height: renderedRep.pixelsHigh,
            actual: actualBytes,
            baseline: baseBytes
        )
        let pct = String(format: "%.3f%%", ratio * 100)
        return ComparisonFailure(
            name: name,
            reason: "pixel mismatch \(pct) exceeds 0.500% tolerance\(diffPath.map { " (diff: \($0))" } ?? "")"
        )
    }
    return nil
}

@MainActor
enum SnapshotTracker {
    static var renderedCount = 0
    static var failures: [ComparisonFailure] = []
}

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
    if chrome {
        // Offscreen windows can shrink to the split view's empty fitting size.
        controller.sizingOptions = []
        window.contentMinSize = size
        window.contentMaxSize = size
    }
    window.setContentSize(size)
    window.setFrameOrigin(NSPoint(x: -30_000, y: -30_000))
    window.makeKeyAndOrderFront(nil)
    defer { window.orderOut(nil) }
    NSApp.activate(ignoringOtherApps: true)

    for _ in 0..<12 {
        RunLoop.main.run(until: Date().addingTimeInterval(0.08))
    }

    let view: NSView = window.contentView?.superview ?? controller.view
    view.layoutSubtreeIfNeeded()
    // Render directly at the reference images' 2× resolution on all displays.
    let bounds = view.bounds
    guard !chrome || bounds.size == size else {
        SnapshotTracker.failures.append(ComparisonFailure(name: name, reason: "unexpected window size \(bounds.size)"))
        return
    }
    guard !bounds.isEmpty, let bitmap = NSBitmapImageRep(
        bitmapDataPlanes: nil, pixelsWide: Int(bounds.width * 2), pixelsHigh: Int(bounds.height * 2),
        bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true, isPlanar: false,
        colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0
    ) else {
        print("✗ \(name): no bitmap")
        SnapshotTracker.failures.append(ComparisonFailure(name: name, reason: "failed to allocate bitmap"))
        return
    }
    bitmap.size = bounds.size
    view.cacheDisplay(in: bounds, to: bitmap)
    let url = outputDirectory.appendingPathComponent("\(name).png")
    guard let data = bitmap.representation(using: .png, properties: [:]) else {
        SnapshotTracker.failures.append(ComparisonFailure(name: name, reason: "PNG encoding failed"))
        return
    }
    do {
        try data.write(to: url, options: .atomic)
    } catch {
        SnapshotTracker.failures.append(ComparisonFailure(name: name, reason: error.localizedDescription))
        return
    }
    SnapshotTracker.renderedCount += 1
    if let baselineDirectory {
        if let failure = compareAgainstBaseline(name: name, renderedRep: bitmap, baselineDir: baselineDirectory) {
            SnapshotTracker.failures.append(failure)
        } else {
            print("✓ \(name) matches baseline")
        }
    } else {
        print("✓ \(url.path)")
    }
}

MainActor.assumeIsolated {
    let size = CGSize(width: 1320, height: 860)
    let compactSize = CGSize(width: 1120, height: 820)
    for dark in [false, true] {
        let suffix = dark ? "dark" : "light"

        // 1. Default unobstructed view when selecting a run (project-grouped sidebar + discovered run pill, panel closed)
        do {
            let store = DemoData.makeStore(.review)
            render("1-review-\(suffix)", size: size, dark: dark) { QiaoRootView(store: store, ui: UIState()) }
        }
        // 2. Reviewing integrated changes + top-aligned check log
        do {
            let store = DemoData.makeStore(.review)
            let ui = UIState()
            ui.selectAgent(4, in: store)
            ui.inspectorTab = .changes
            render("2-changes-\(suffix)", size: size, dark: dark) { QiaoRootView(store: store, ui: ui) }
        }
        // 3. Clicking an in-progress coding agent: live worktree + AgentActivityTimeline + inline token usage
        do {
            let store = DemoData.makeStore(.running)
            let ui = UIState()
            ui.selectAgent(3, in: store)
            render("3-running-\(suffix)", size: compactSize, dark: dark) { QiaoRootView(store: store, ui: ui) }
        }
        // 4. Dispatch waiting state
        do {
            let store = DemoData.makeStore(.dispatch)
            render("4-dispatch-\(suffix)", size: size, dark: dark) { QiaoRootView(store: store, ui: UIState()) }
        }
        // 5. Activity timeline with per-pane filter bar
        do {
            let store = DemoData.makeStore(.review)
            let ui = UIState()
            ui.mode = .activity
            render("5-activity-\(suffix)", size: size, dark: dark) { QiaoRootView(store: store, ui: ui) }
        }
        // 6. Homepage with auto-discovered local Agent projects & sessions + quick launcher
        do {
            let store = DemoData.makeStore(.welcome)
            render("6-welcome-\(suffix)", size: size, dark: dark) { QiaoRootView(store: store, ui: UIState()) }
        }
        // 7. New run composer with the default autonomous workflow
        do {
            let store = DemoData.makeStore(.welcome)
            render("7-composer-\(suffix)", size: CGSize(width: 880, height: 760), dark: dark, window: false) {
                DemoData.composer(store)
            }
        }
        // 8. Split workspace + sidebar unread/archived/rename states
        do {
            let store = DemoData.makeStore(.review)
            let runningFixture = DemoData.makePinnedSplitStore()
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
        // 9. Driver crashed state: attention banner + RunInspector showing top-aligned driver.log tail & usage
        do {
            let store = DemoData.makeDriverFailedStore()
            let ui = UIState()
            ui.isShowingInspector = true
            render("9-driver-failed-\(suffix)", size: size, dark: dark) {
                QiaoRootView(store: store, ui: ui)
            }
        }
        // 10. Multi-file DiffSheet with left file jump sidebar + live worktree mode
        do {
            let store = DemoData.makeMultiFileLiveDiffStore()
            render("10-diff-sheet-\(suffix)", size: CGSize(width: 1060, height: 720), dark: dark, window: false) {
                DiffSheet(store: store, taskID: 3)
            }
        }
        // 11. Visual Pipeline Composer (stage spine preview + live valid status)
        do {
            let store = DemoData.makeStore(.welcome)
            render("11-pipeline-editor-\(suffix)", size: CGSize(width: 880, height: 620), dark: dark, window: false) {
                PipelineEditorView(store: store, initialPipeline: PipelinePresets.teamPipeline)
            }
        }
        // 12. Sidebar search & filter penetration with HighlightedText across unread, selected, and archived rows
        do {
            let store = DemoData.makeStore(.review)
            if let rustRefactor = store.runs.first(where: { $0.title.contains("按计划书优先用 Rust 重构") }) {
                store.selectedRunID = rustRefactor.id
            }
            let ui = UIState()
            ui.sidebarSearchQuery = "重构"
            render("12-sidebar-search-\(suffix)", size: size, dark: dark) {
                QiaoRootView(store: store, ui: ui)
            }
        }
        // 13. RunInspector Overview with Token Usage (full + partial coverage) & Save-as-Template action
        do {
            let store = DemoData.makeStore(.review)
            let ui = UIState()
            ui.isShowingInspector = true
            render("13-run-usage-\(suffix)", size: size, dark: dark) {
                QiaoRootView(store: store, ui: ui)
            }
        }
        // 14. Prefilled PipelineEditorView extracted from a completed run ("存为管线模板")
        do {
            let store = DemoData.makeStore(.review)
            let extracted = store.snapshot.map(PipelineTemplateStore.extractDraft(from:)) ?? PipelinePresets.teamPipeline
            render("14-extracted-template-\(suffix)", size: CGSize(width: 880, height: 620), dark: dark, window: false) {
                PipelineEditorView(
                    store: store,
                    initialPipeline: extracted,
                    initialName: "为服务添加 /ready 就绪探针 模板",
                    savesAsTemplateOnly: true
                )
            }
        }
        // 15. Magpie-style Settings window (General + Segmented Pills)
        do {
            let store = DemoData.makeStore(.review)
            render("15-settings-\(suffix)", size: CGSize(width: 820, height: 600), dark: dark, window: false) {
                DemoData.generalSettingsBaseline(store)
            }
        }
        // 16. Magpie-style Settings window (Models + Agents/MCP capsules)
        do {
            let store = DemoData.makeStore(.review)
            render("16-settings-models-\(suffix)", size: CGSize(width: 820, height: 600), dark: dark, window: false) {
                QiaoSettingsView(store: store, initialCategory: .models)
            }
        }
        // 17. External agent session opened inside Qiao (sidebar section expanded, local draft)
        do {
            let store = DemoData.makeStore(.welcome)
            let ui = UIState()
            DemoData.prepareExternalSessionDemo(store: store, ui: ui)
            UserDefaults.standard.set(true, forKey: DemoData.externalSessionsExpandedKey)
            render("17-external-session-\(suffix)", size: size, dark: dark) { QiaoRootView(store: store, ui: ui) }
            UserDefaults.standard.removeObject(forKey: DemoData.externalSessionsExpandedKey)
        }
        // 18. Magpie-style Agent Settings window (active native CLIs + MCP hosts + unconfigured + installable)
        do {
            let store = DemoData.makeAgentSettingsStore()
            render("18-settings-agents-\(suffix)", size: CGSize(width: 820, height: 740), dark: dark, window: false) {
                QiaoSettingsView(store: store, initialCategory: .agents)
            }
        }
        // 19. Replay tab with parallel frontend/backend work and a second backend attempt
        render("19-replay-\(suffix)", size: size, dark: dark) { DemoData.replay() }
    }

    if !SnapshotTracker.failures.isEmpty {
        for failure in SnapshotTracker.failures { print("✗ \(failure.name): \(failure.reason)") }
        exit(1)
    }
    if baselineDirectory != nil {
        print("✓ All \(SnapshotTracker.renderedCount) snapshots matched baseline within 0.5% tolerance.")
    }
}
