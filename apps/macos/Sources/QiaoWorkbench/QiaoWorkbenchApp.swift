import AppKit
import QiaoKit
import QiaoUI
import SwiftUI

final class QiaoAppDelegate: NSObject, NSApplicationDelegate {
    func applicationDidFinishLaunching(_ notification: Notification) {
        NSApplication.shared.setActivationPolicy(.regular)
        NSApplication.shared.activate()
    }

    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool {
        false
    }
}

@main
struct QiaoWorkbenchApp: App {
    @NSApplicationDelegateAdaptor(QiaoAppDelegate.self) private var appDelegate
    @AppStorage(QiaoAppearanceMode.storageKey) private var appearanceRaw = QiaoAppearanceMode.system.rawValue
    @AppStorage(MenuBarCompanionPreference.storageKey) private var showMenuBarCompanion = true
    @State private var store = WorkbenchStore()
    @State private var ui = UIState()
    @State private var notifier = RunAttentionNotifier.shared
    @Environment(\.openWindow) private var openWindow

    var body: some Scene {
        Group {
            Window("Qiao", id: "main") {
                QiaoRootView(store: store, ui: ui)
                    .qiaoCommandContext(store: store, ui: ui, hasSidebar: true)
                    .applyQiaoAppearance(appearanceRaw)
                    .task { await store.bootstrap() }
            }
            .defaultSize(width: 1320, height: 820)
            .onChange(of: notifier.pendingNotificationTarget, initial: true) { _, target in
                guard let target else { return }
                ui.navigate(to: target, in: store)
                openWindow(id: "main")
                NSApplication.shared.activate()
                notifier.pendingNotificationTarget = nil
            }

            WindowGroup("Qiao 运行", id: "run-window", for: RunRecord.self) { $run in
                if let run {
                    StandaloneRunWindowView(run: run)
                        .applyQiaoAppearance(appearanceRaw)
                        .rerunDestination(store: store, ui: ui, opensMainWindow: true)
                }
            }
            .defaultSize(width: 1020, height: 780)
        }
        .windowToolbarStyle(.unified(showsTitle: false))
        .commands { QiaoCommands() }

        MenuBarExtra(isInserted: MenuBarCompanionPreference.deduplicatedBinding($showMenuBarCompanion)) {
            MenuBarCompanionView(store: store, ui: ui)
                .applyQiaoAppearance(appearanceRaw)
        } label: {
            MenuBarCompanionLabel(store: store)
        }
        .menuBarExtraStyle(.window)

        Settings {
            QiaoSettingsView(store: store, ui: ui)
                .applyQiaoAppearance(appearanceRaw)
        }
        .defaultSize(width: 820, height: 600)
    }
}
