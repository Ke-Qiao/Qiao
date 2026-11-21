import AppKit
import QiaoKit
import QiaoUI
import SwiftUI

final class QiaoAppDelegate: NSObject, NSApplicationDelegate {
    func applicationDidFinishLaunching(_ notification: Notification) {
        NSApplication.shared.setActivationPolicy(.regular)
        NSApplication.shared.activate()
    }
}

@main
struct QiaoWorkbenchApp: App {
    @NSApplicationDelegateAdaptor(QiaoAppDelegate.self) private var appDelegate
    @State private var store = WorkbenchStore()
    @State private var ui = UIState()

    var body: some Scene {
        Group {
            WindowGroup("Qiao", id: "main") {
                QiaoRootView(store: store, ui: ui)
                    .qiaoCommandContext(store: store, ui: ui, hasSidebar: true)
                    .task { await store.bootstrap() }
            }
            .defaultSize(width: 1320, height: 820)

            WindowGroup("Qiao 运行", id: "run-window", for: RunRecord.self) { $run in
                if let run {
                    StandaloneRunWindowView(run: run)
                }
            }
            .defaultSize(width: 1020, height: 780)
        }
        .windowToolbarStyle(.unified(showsTitle: false))
        .commands { QiaoCommands() }

        Settings {
            QiaoSettingsView(store: store)
        }
    }
}
