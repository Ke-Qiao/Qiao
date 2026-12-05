import QiaoKit
import SwiftUI

struct ActivityView: View {
    @Bindable var store: WorkbenchStore
    @Bindable var ui: UIState
    let snapshot: SnapshotWire
    let events: [RunEventWire]
    var onActivatePane: (() -> Void)? = nil

    @FocusState private var isFocused: Bool
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @AppStorage("io.qiao.reduceFlowMotion") private var appReduceMotion = false

    private var animation: Animation? {
        reduceMotion || appReduceMotion ? nil : .snappy(duration: 0.2, extraBounce: 0)
    }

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
                timeline
            }
        }
        .focusable()
        .focused($isFocused)
        .focusEffectDisabled()
        .onKeyPress(.escape) {
            guard ui.isShowingInspector else { return .ignored }
            withAnimation(animation) {
                ui.dismissInspector(in: store)
            }
            return .handled
        }
    }

    private var timeline: some View {
        let tasks = Dictionary(uniqueKeysWithValues: snapshot.tasks.map { ($0.id, $0) })
        let byTask = Dictionary(grouping: events, by: \.taskID)
        let histories = tasks.mapValues { task in
            ActivityTaskHistory(task: task, events: byTask[task.id] ?? [],
                                attempts: store.taskAttempts[task.id] ?? [],
                                feedbacks: store.parsedInstruction(for: task).feedbacks)
        }
        let items = entries
        return VStack(alignment: .leading, spacing: 0) {
            ScrollView(.horizontal) {
                filterBar
            }
            .scrollIndicators(.hidden)
            .frame(maxWidth: 820, alignment: .leading)
            .padding(.horizontal, 28)
            .padding(.vertical, Space.s)

            ScrollView {
                LazyVStack(alignment: .leading, spacing: 0) {
                    if items.isEmpty {
                        Text("当前筛选条件下没有事件")
                            .font(Typo.callout)
                            .foregroundStyle(.secondary)
                            .padding(.vertical, Space.xl)
                    }
                    ForEach(Array(items.enumerated()), id: \.element.id) { index, entry in
                        let first = index == 0
                        let last = index == items.count - 1
                        switch entry {
                        case .single(let event):
                            let task = event.taskID.flatMap { tasks[$0] }
                            ActivityRow(timestamp: event.timestamp, tint: tint(for: event),
                                        isFirst: first, isLast: last,
                                        isSelected: task != nil && task?.id == store.selectedTaskID && ui.isShowingInspector,
                                        tooltip: unknownEventTooltip(for: event),
                                        onSelect: task.map { task in { inspect(task) } }) {
                                let detail = task.flatMap { task in
                                    histories[task.id]?.detail(for: event, review: store.taskReviews[task.id],
                                                               plan: store.dispatchPlans[task.id], approval: snapshot.approval,
                                                               developerMode: store.developerMode)
                                }
                                sentence(for: event, task: task, detail: detail ?? ActivityDetail())
                            }
                        case .created(let batch):
                            ActivityRow(timestamp: batch.first?.timestamp ?? "", tint: .secondary.opacity(0.5),
                                        isFirst: first, isLast: last, isSelected: false, tooltip: nil, onSelect: nil) {
                                HStack(spacing: Space.s) {
                                    HStack(spacing: Space.xs) {
                                        ForEach(batch.compactMap { $0.taskID.flatMap { tasks[$0] } }) { task in
                                            Button { inspect(task) } label: { RoleGlyph(agent: task.agent, size: 18) }
                                                .buttonStyle(.plain)
                                                .help("查看 \(store.nodeTitle(for: task))")
                                        }
                                    }
                                    Text("计划已建立，共 \(batch.count) 项任务")
                                        .foregroundStyle(.secondary)
                                }
                            }
                        }
                    }
                }
                .frame(maxWidth: 820, alignment: .leading)
                .padding(.horizontal, 28)
                .padding(.vertical, Space.m)
                .frame(maxWidth: .infinity, minHeight: 360, alignment: .topLeading)
                .background {
                    Color.clear.contentShape(Rectangle()).onTapGesture {
                        isFocused = true
                        dismissInspector()
                    }
                }
            }
        }
        .task(id: snapshot.cursor) {
            for task in snapshot.tasks {
                guard !Task.isCancelled else { return }
                if histories[task.id]?.needsAttemptHistory == true {
                    await store.loadActivityAttempts(taskID: task.id)
                }
                if task.isIntegrator, task.status == "completed", !Task.isCancelled {
                    await store.loadReview(taskID: task.id)
                }
            }
        }
        .id(store.selectedRunID)
    }

    private func inspect(_ task: TaskWire) {
        onActivatePane?()
        isFocused = true
        withAnimation(animation) { ui.selectAgent(task.id, in: store) }
    }

    private var filterBar: some View {
        HStack(spacing: Space.s) {
            ForEach(ActivityEventFilter.allCases) { item in
                let active = ui.activityFilter == item
                Button {
                    onActivatePane?()
                    isFocused = true
                    withAnimation(animation) {
                        ui.activityFilter = item
                    }
                } label: {
                    Text(store.developerMode ? item.rawValue : standardFilterLabel(item))
                        .font(Typo.callout.weight(active ? .semibold : .regular))
                        .foregroundStyle(active ? Color.accentColor : Color.secondary)
                        .padding(.horizontal, Space.m)
                        .padding(.vertical, Space.xs)
                        .background(
                            active ? Color.accentColor.opacity(Tint.fill) : Palette.well,
                            in: Capsule()
                        )
                }
                .buttonStyle(.plain)
            }
        }
    }

    private func standardFilterLabel(_ filter: ActivityEventFilter) -> String {
        switch filter {
        case .all: "全部"
        case .transitions: "任务进度"
        case .issues: "问题与修改"
        case .modelsAndMerge: "模型与交付"
        }
    }

    private func dismissInspector() {
        onActivatePane?()
        if ui.isShowingInspector {
            withAnimation(animation) {
                ui.dismissInspector(in: store)
            }
        }
    }

    private func sentence(for event: RunEventWire, task: TaskWire?, detail: ActivityDetail) -> some View {
        let verb = store.developerMode ? Self.verb(event) : FriendlyActivityCopy.summary(for: event)
        let title = Text("\(Text(subject(task)).foregroundStyle(.primary).fontWeight(.medium))  \(verb)")
            .foregroundStyle(.secondary)

        return HStack(alignment: .top, spacing: Space.s) {
            if let task { RoleGlyph(agent: task.agent, size: 18) }
            VStack(alignment: .leading, spacing: Space.xs) {
                if detail.hasMetadata {
                    ViewThatFits(in: .horizontal) {
                        HStack(spacing: Space.s) {
                            title.fixedSize()
                            Spacer(minLength: Space.s)
                            metadata(detail)
                        }
                        VStack(alignment: .leading, spacing: Space.xs) {
                            title
                            metadata(detail)
                        }
                    }
                } else {
                    title
                }
                if let summary = detail.summary {
                    Text(summary)
                        .font(Typo.callout)
                        .foregroundStyle(detail.isFailure ? Color.red.opacity(0.8) : Color.secondary)
                        .lineLimit(1)
                        .help(summary)
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
        }
    }

    private func metadata(_ detail: ActivityDetail) -> some View {
        HStack(spacing: Space.s) {
            if let commit = detail.commit {
                CommitChip(commit: commit)
            }
            if detail.testsPassed {
                Label("测试通过", systemImage: "checkmark.circle")
                    .labelStyle(CompactLabelStyle())
                    .font(Typo.caption.weight(.medium))
                    .foregroundStyle(.green)
            } else if let stat = detail.stat {
                DiffStatLabel(insertions: stat.insertions, deletions: stat.deletions)
            }
            if let badge = detail.badge {
                Text(badge)
                    .font(Typo.caption)
                    .foregroundStyle(.secondary)
                    .padding(.horizontal, Space.s)
                    .padding(.vertical, 2)
                    .background(Palette.well, in: Capsule())
            }
        }
        .fixedSize()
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
        guard store.developerMode, !Self.knownEventKinds.contains(event.kind) else { return nil }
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
        case "review_ready": return "已生成待合入候选"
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
        case "model_selected", "model_policy_changed": return .secondary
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
        let rowBody = HStack(alignment: .top, spacing: Space.s) {
            Text(TimeFormat.date(timestamp).map(TimeFormat.clock) ?? "")
                .font(Typo.mono)
                .foregroundStyle(.secondary)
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
                    HStack(spacing: Space.s) {
                        content
                            .font(Typo.body)
                        Image(systemName: "chevron.right")
                            .font(.system(size: Typo.Size.caption2, weight: .semibold))
                            .foregroundStyle(.tertiary)
                            .opacity(hovering || isSelected ? 1 : 0)
                            .accessibilityHidden(true)
                    }
                    .padding(.horizontal, Space.s)
                    .padding(.vertical, Space.xs)
                    .background(
                        isSelected ? Palette.sidebarSelection : (hovering ? Palette.sidebarHover : Color.clear),
                        in: shape
                    )
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .onHover { hovering = $0 }
                .padding(.bottom, Space.m)
            } else {
                content
                    .font(Typo.body)
                    .padding(.horizontal, Space.s)
                    .padding(.vertical, Space.xs)
                    .padding(.bottom, Space.m)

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
