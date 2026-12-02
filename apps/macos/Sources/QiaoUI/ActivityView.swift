import QiaoKit
import SwiftUI

struct ActivityView: View {
    @Bindable var store: WorkbenchStore
    @Bindable var ui: UIState
    let snapshot: SnapshotWire
    let events: [RunEventWire]
    var onActivatePane: (() -> Void)? = nil

    @FocusState private var isFocused: Bool

    /// Consecutive task creations collapse into one "plan created" entry.
    private enum Entry: Identifiable {
        case single(RunEventWire)
        case created([RunEventWire])

        var id: Int64 {
            switch self {
            case .single(let event): return event.seq
            case .created(let events): return events.first?.seq ?? 0
            }
        }
    }

    private var entries: [Entry] {
        var result: [Entry] = []
        var batch: [RunEventWire] = []
        let filteredEvents = events.filter { ui.activityFilter.matches($0) }
        for event in filteredEvents {
            if event.kind == "task_created" {
                if let last = batch.last, last.timestamp.prefix(19) != event.timestamp.prefix(19) {
                    result.append(.created(batch))
                    batch = []
                }
                batch.append(event)
            } else {
                if !batch.isEmpty {
                    result.append(.created(batch))
                    batch = []
                }
                result.append(.single(event))
            }
        }
        if !batch.isEmpty { result.append(.created(batch)) }
        return result.reversed()
    }

    var body: some View {
        Group {
            if events.isEmpty {
                ContentUnavailableView("还没有活动", systemImage: "clock")
                    .contentShape(Rectangle())
                    .onTapGesture {
                        isFocused = true
                        dismissInspector()
                    }
            } else {
                let tasks = Dictionary(uniqueKeysWithValues: snapshot.tasks.map { ($0.id, $0) })
                let items = entries

                VStack(alignment: .leading, spacing: 0) {
                    filterBar
                        .padding(.horizontal, 28)
                        .padding(.top, 10)
                        .padding(.bottom, 8)

                    ScrollView {
                        ZStack(alignment: .topLeading) {
                            Color.clear
                                .contentShape(Rectangle())
                                .onTapGesture {
                                    isFocused = true
                                    dismissInspector()
                                }

                            if items.isEmpty {
                                Text("当前筛选条件下没有事件")
                                    .font(.callout)
                                    .foregroundStyle(.tertiary)
                                    .padding(.horizontal, 32)
                                    .padding(.top, 36)
                            } else {
                                LazyVStack(alignment: .leading, spacing: 0) {
                                    ForEach(Array(items.enumerated()), id: \.element.id) { index, entry in
                                        switch entry {
                                        case .single(let event):
                                            let linkedTask = event.taskID.flatMap { tasks[$0] }
                                            ActivityRow(
                                                timestamp: event.timestamp,
                                                tint: tint(for: event),
                                                isFirst: index == 0,
                                                isLast: index == items.count - 1,
                                                isSelected: linkedTask != nil && store.selectedTaskID == linkedTask?.id && ui.isShowingInspector,
                                                tooltip: unknownEventTooltip(for: event),
                                                onSelect: linkedTask.map { task in
                                                    {
                                                        onActivatePane?()
                                                        isFocused = true
                                                        withAnimation(.snappy(duration: 0.22, extraBounce: 0)) {
                                                            ui.selectAgent(task.id, in: store)
                                                        }
                                                    }
                                                }
                                            ) {
                                                sentence(for: event, task: linkedTask)
                                            }
                                        case .created(let batch):
                                            ActivityRow(
                                                timestamp: batch.first?.timestamp ?? "",
                                                tint: Color.secondary.opacity(0.5),
                                                isFirst: index == 0,
                                                isLast: index == items.count - 1,
                                                isSelected: false,
                                                tooltip: nil,
                                                onSelect: nil
                                            ) {
                                                HStack(spacing: 8) {
                                                    HStack(spacing: 3) {
                                                        ForEach(batch.compactMap { $0.taskID.flatMap { tasks[$0] } }) { task in
                                                            Button {
                                                                onActivatePane?()
                                                                isFocused = true
                                                                withAnimation(.snappy(duration: 0.22, extraBounce: 0)) {
                                                                    ui.selectAgent(task.id, in: store)
                                                                }
                                                            } label: {
                                                                RoleGlyph(agent: task.agent, size: 18)
                                                            }
                                                            .buttonStyle(.plain)
                                                            .help("查看 \(NodeNaming.title(for: task, cached: store.parsedInstruction(for: task)))")
                                                        }
                                                    }
                                                    Text("计划已建立，共 \(batch.count) 项任务")
                                                        .foregroundStyle(.secondary)
                                                }
                                            }
                                        }
                                    }
                                }
                                .frame(maxWidth: 680, alignment: .leading)
                                .padding(.horizontal, 32)
                                .padding(.top, 12)
                                .padding(.bottom, 132)
                            }
                        }
                        .frame(maxWidth: .infinity, minHeight: 360, alignment: .topLeading)
                    }
                }
            }
        }
        .focusable()
        .focused($isFocused)
        .focusEffectDisabled()
        .onKeyPress(.escape) {
            guard ui.isShowingInspector else { return .ignored }
            withAnimation(.snappy(duration: 0.22, extraBounce: 0)) {
                ui.dismissInspector(in: store)
            }
            return .handled
        }
    }

    private var filterBar: some View {
        HStack(spacing: 6) {
            ForEach(ActivityEventFilter.allCases) { item in
                let active = ui.activityFilter == item
                Button {
                    onActivatePane?()
                    isFocused = true
                    withAnimation(.snappy(duration: 0.16)) {
                        ui.activityFilter = item
                    }
                } label: {
                    Text(item.rawValue)
                        .font(.system(size: 12, weight: active ? .semibold : .regular))
                        .foregroundStyle(active ? Color.accentColor : Color.secondary)
                        .padding(.horizontal, 10)
                        .padding(.vertical, 4)
                        .background(
                            active ? Color.accentColor.opacity(0.12) : Palette.well,
                            in: Capsule()
                        )
                }
                .buttonStyle(.plain)
            }
            Spacer(minLength: 0)
        }
    }

    private func dismissInspector() {
        onActivatePane?()
        if ui.isShowingInspector {
            withAnimation(.snappy(duration: 0.22, extraBounce: 0)) {
                ui.dismissInspector(in: store)
            }
        }
    }

    @ViewBuilder
    private func sentence(for event: RunEventWire, task: TaskWire?) -> some View {
        HStack(spacing: 8) {
            if let task {
                RoleGlyph(agent: task.agent, size: 18)
            }
            Text("\(Text(subject(task)).foregroundStyle(.primary).fontWeight(.medium))  \(Self.verb(event))")
                .foregroundStyle(.secondary)
        }
    }

    private func subject(_ task: TaskWire?) -> String {
        guard let task else { return "运行" }
        return "\(RoleStyle.name(task.agent)) · \(NodeNaming.title(for: task, cached: store.parsedInstruction(for: task)))"
    }

    private static let knownEventKinds: Set<String> = [
        "snapshot", "task_created", "task_status", "review_requested",
        "review_ready", "candidate_invalidated", "review_approved", "run_cancelled",
        "task_taken_over", "follow_up_posted", "model_selected", "model_policy_changed"
    ]

    private func unknownEventTooltip(for event: RunEventWire) -> String? {
        guard !Self.knownEventKinds.contains(event.kind) else { return nil }
        return "原始事件类型：\(event.kind)（状态：\(event.status)）"
    }

    static func verb(_ event: RunEventWire) -> String {
        switch event.kind {
        case "task_created": return "已创建任务"
        case "snapshot": return "记录为\(StatusStyle.of(event.status).label)"
        case "task_status":
            switch event.status {
            case "claimed": return "开始执行"
            case "completed": return "完成"
            case "failed": return "失败"
            case "queued": return "重新排队"
            case "blocked": return "因上游失败而暂停"
            default: return StatusStyle.of(event.status).label
            }
        case "review_requested": return "被退回修改"
        case "review_ready": return "已生成待合入候选（\(event.status)）"
        case "candidate_invalidated": return "已使原合入候选失效"
        case "task_taken_over": return "已由另一执行者接手"
        case "follow_up_posted": return "收到了后续说明"
        case "review_approved": return "已批准交付"
        case "run_cancelled": return "已取消"
        case "model_selected": return "已选定模型"
        case "model_policy_changed": return event.status == "manual" ? "改为由你选择模型" : "改为使用默认模型"
        default: return "其他事件"
        }
    }

    private func tint(for event: RunEventWire) -> Color {
        switch event.kind {
        case "review_approved", "review_ready": return .green
        case "review_requested", "candidate_invalidated": return .orange
        case "run_cancelled": return .secondary
        case "model_selected", "model_policy_changed": return .indigo
        case "snapshot": return Color.secondary.opacity(0.5)
        default: return StatusStyle.of(event.status).tint
        }
    }
}

private struct ActivityRow<Content: View>: View {
    let timestamp: String
    let tint: Color
    let isFirst: Bool
    let isLast: Bool
    let isSelected: Bool
    let tooltip: String?
    let onSelect: (() -> Void)?
    @ViewBuilder let content: Content

    @State private var hovering = false

    var body: some View {
        let rowBody = HStack(alignment: .top, spacing: 14) {
            Text(TimeFormat.date(timestamp).map(TimeFormat.clock) ?? "")
                .font(.system(size: 11, design: .monospaced))
                .foregroundStyle(.tertiary)
                .frame(width: 58, alignment: .trailing)
                .padding(.top, 5)

            VStack(spacing: 0) {
                Rectangle()
                    .fill(isFirst ? Color.clear : Palette.hairline)
                    .frame(width: 1, height: 9)
                Circle()
                    .fill(tint)
                    .frame(width: 8, height: 8)
                Rectangle()
                    .fill(isLast ? Color.clear : Palette.hairline)
                    .frame(width: 1)
                    .frame(maxHeight: .infinity)
            }
            .frame(width: 10)

            if let onSelect {
                let shape = RoundedRectangle(cornerRadius: Radius.row, style: .continuous)
                Button(action: onSelect) {
                    HStack(spacing: 8) {
                        content
                            .font(.callout)
                        Spacer(minLength: 8)
                        if hovering || isSelected {
                            Image(systemName: "chevron.right")
                                .font(.system(size: 10, weight: .semibold))
                                .foregroundStyle(.tertiary)
                        }
                    }
                    .padding(.horizontal, 8)
                    .padding(.vertical, 4)
                    .background(
                        isSelected ? Palette.sidebarSelection : (hovering ? Palette.sidebarHover : Color.clear),
                        in: shape
                    )
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .onHover { hovering = $0 }
                .padding(.bottom, 12)
            } else {
                content
                    .font(.callout)
                    .padding(.horizontal, 8)
                    .padding(.vertical, 4)
                    .padding(.bottom, 12)

                Spacer(minLength: 0)
            }
        }
        .fixedSize(horizontal: false, vertical: true)

        if let tooltip {
            rowBody.help(tooltip)
        } else {
            rowBody
        }
    }
}
