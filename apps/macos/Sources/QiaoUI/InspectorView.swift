import AppKit
import QiaoKit
import SwiftUI

struct InspectorView: View {
    @Bindable var store: WorkbenchStore
    @Bindable var ui: UIState

    var body: some View {
        Group {
            if let task = store.selectedTask, let snapshot = store.snapshot {
                TaskInspector(store: store, ui: ui, task: task, snapshot: snapshot)
                    .id(task.id)
                    .id(store.selectedRunID)
            } else if let run = store.selectedRun {
                RunInspector(store: store, ui: ui, run: run)
            } else {
                Text("选择一次运行")
                    .font(.callout)
                    .foregroundStyle(.tertiary)
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
            }
        }
        .focusable()
        .focusEffectDisabled()
        .onKeyPress(.escape) {
            guard ui.isShowingInspector,
                  !(NSApp.keyWindow?.firstResponder is NSText) else {
                return .ignored
            }
            withAnimation(.snappy(duration: 0.22, extraBounce: 0)) {
                ui.dismissInspector(in: store)
            }
            return .handled
        }
    }
}
