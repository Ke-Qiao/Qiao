import AppKit
import QiaoKit
import SwiftUI

struct SecondarySplitPaneHost: View {
    let split: SplitPane
    let isActive: Bool
    let onActivate: () -> Void
    let onPromote: () -> Void
    let onClose: () -> Void

    var body: some View {
        let splitStore = split.store
        let splitUI = split.ui

        VStack(spacing: 0) {
            SplitPaneHeader(
                run: splitStore.selectedRun,
                ui: splitUI,
                store: splitStore,
                isSecondary: true,
                isActive: isActive,
                onActivate: onActivate,
                onPromote: onPromote,
                onClose: onClose
            )
            SingleRunWorkspacePane(
                store: splitStore,
                ui: splitUI,
                isInSplit: true,
                onActivatePane: onActivate
            )
        }
        .modifier(RunPaneActions(store: splitStore, ui: splitUI))
    }
}

struct SplitPaneHeader: View {
    let run: RunRecord?
    @Bindable var ui: UIState
    @Bindable var store: WorkbenchStore
    let isSecondary: Bool
    let isActive: Bool
    let onActivate: () -> Void
    let onPromote: (() -> Void)?
    let onClose: (() -> Void)?

    var body: some View {
        HStack(spacing: 8) {
            Circle()
                .fill(isActive ? Color.accentColor : Color.secondary.opacity(0.25))
                .frame(width: 5.5, height: 5.5)

            Image(systemName: run?.projectPath == nil ? "tray" : "folder")
                .font(.system(size: 11))
                .foregroundStyle(.tertiary)
            if let run {
                Text(run.projectDisplayName)
                    .font(.system(size: 11.5, weight: .medium))
                    .foregroundStyle(.secondary)
                    .opacity(isActive ? 1.0 : 0.75)
                Text("·")
                    .foregroundStyle(.quaternary)
                Text(run.title)
                    .font(.system(size: 12, weight: isActive ? .semibold : .regular))
                    .foregroundStyle(.primary)
                    .opacity(isActive ? 1.0 : 0.72)
                    .lineLimit(1)
            }

            Spacer(minLength: 8)

            Picker("视图", selection: $ui.mode) {
                ForEach(FlowMode.available(in: store)) { mode in
                    Text(mode.rawValue).tag(mode)
                }
            }
            .pickerStyle(.segmented)
            .controlSize(.small)
            .labelsHidden()
            .frame(width: 150)
            .onChange(of: ui.mode) { _, _ in onActivate() }

            Button {
                onActivate()
                withAnimation(.snappy(duration: 0.22, extraBounce: 0)) {
                    if ui.isShowingInspector {
                        ui.dismissInspector(in: store)
                    } else {
                        ui.isShowingInspector = true
                    }
                }
            } label: {
                Image(systemName: "sidebar.trailing")
                    .font(.system(size: 11.5))
                    .foregroundStyle(ui.isShowingInspector ? .primary : .secondary)
                    .frame(width: 22, height: 22)
                    .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .help("显示或隐藏此分屏详情面板")

            if isSecondary {
                if let onPromote {
                    Button(action: onPromote) {
                        Image(systemName: "arrow.up.left.and.arrow.down.right")
                            .font(.system(size: 10.5, weight: .medium))
                            .foregroundStyle(.secondary)
                            .frame(width: 22, height: 22)
                            .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .help("单列展开此对话")
                }
                if let onClose {
                    Button(action: onClose) {
                        Image(systemName: "xmark")
                            .font(.system(size: 10.5, weight: .semibold))
                            .foregroundStyle(.secondary)
                            .frame(width: 22, height: 22)
                            .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .help("关闭分屏")
                }
            }
        }
        .padding(.horizontal, 14)
        .frame(height: 34)
        .background(isActive ? Palette.inspector : Palette.inspector.opacity(0.45))
        .contentShape(Rectangle())
        .onTapGesture { onActivate() }
        .overlay(alignment: .bottom) {
            Rectangle().fill(Palette.hairline).frame(height: 1)
        }
    }
}

struct SplitWorkspaceDivider: View {
    @Binding var fraction: CGFloat
    let totalWidth: CGFloat
    @State private var dragStartFraction: CGFloat?

    var body: some View {
        Rectangle()
            .fill(Palette.hairline)
            .frame(width: 1)
            .overlay {
                Color.clear
                    .frame(width: 7)
                    .contentShape(Rectangle())
                    .onHover { inside in
                        if inside {
                            NSCursor.resizeLeftRight.push()
                        } else {
                            NSCursor.pop()
                        }
                    }
                    .onTapGesture(count: 2) {
                        withAnimation(.snappy(duration: 0.18)) {
                            fraction = 0.5
                        }
                    }
                    .gesture(
                        DragGesture(minimumDistance: 1, coordinateSpace: .global)
                            .onChanged { value in
                                let initial = dragStartFraction ?? fraction
                                dragStartFraction = initial
                                guard totalWidth > 200 else { return }
                                let proposed = initial + (value.translation.width / totalWidth)
                                fraction = min(0.68, max(0.32, proposed))
                            }
                            .onEnded { _ in
                                dragStartFraction = nil
                            }
                    )
            }
    }
}

struct InspectorResizeDivider: View {
    @Binding var width: CGFloat
    @State private var dragStartWidth: CGFloat?

    var body: some View {
        Rectangle()
            .fill(Palette.hairline)
            .frame(width: 1)
            .overlay {
                Color.clear
                    .frame(width: 7)
                    .contentShape(Rectangle())
                    .onHover { inside in
                        if inside {
                            NSCursor.resizeLeftRight.push()
                        } else {
                            NSCursor.pop()
                        }
                    }
                    .gesture(
                        DragGesture(minimumDistance: 1, coordinateSpace: .global)
                            .onChanged { value in
                                let initial = dragStartWidth ?? width
                                dragStartWidth = initial
                                let proposed = initial - value.translation.width
                                width = min(520, max(320, proposed))
                            }
                            .onEnded { _ in
                                dragStartWidth = nil
                            }
                    )
            }
    }
}
