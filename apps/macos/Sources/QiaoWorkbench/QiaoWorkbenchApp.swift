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
        WindowGroup("Qiao", id: "main") {
            QiaoRootView(store: store, ui: ui)
                .task { await store.bootstrap() }
        }
        .defaultSize(width: 1320, height: 820)
        .windowToolbarStyle(.unified(showsTitle: false))
        .commands {
            QiaoCommands(store: store, ui: ui)
        }

        Settings {
            QiaoSettingsView(store: store)
        }
    }
}
