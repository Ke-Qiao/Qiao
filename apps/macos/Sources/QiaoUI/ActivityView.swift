import QiaoKit
import SwiftUI

struct ActivityView: View {
    let snapshot: SnapshotWire
    let events: [RunEventWire]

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
        for event in events {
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
        if events.isEmpty {
            ContentUnavailableView("还没有活动", systemImage: "clock")
        } else {
            let tasks = Dictionary(uniqueKeysWithValues: snapshot.tasks.map { ($0.id, $0) })
            let items = entries
            ScrollView {
                LazyVStack(alignment: .leading, spacing: 0) {
                    ForEach(Array(items.enumerated()), id: \.element.id) { index, entry in
                        switch entry {
                        case .single(let event):
                            ActivityRow(
                                timestamp: event.timestamp,
                                tint: tint(for: event),
                                isFirst: index == 0,
                                isLast: index == items.count - 1
                            ) {
                                sentence(for: event, task: event.taskID.flatMap { tasks[$0] })
                            }
                        case .created(let batch):
                            ActivityRow(
                                timestamp: batch.first?.timestamp ?? "",
                                tint: Color.secondary.opacity(0.5),
                                isFirst: index == 0,
                                isLast: index == items.count - 1
                            ) {
                                HStack(spacing: 8) {
                                    HStack(spacing: 3) {
                                        ForEach(batch.compactMap { $0.taskID.flatMap { tasks[$0] } }) { task in
                                            RoleGlyph(agent: task.agent, size: 18)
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
                .padding(.top, 20)
                .padding(.bottom, 132)
                .frame(maxWidth: .infinity, alignment: .leading)
            }
        }
    }

    @ViewBuilder
    private func sentence(for event: RunEventWire, task: TaskWire?) -> some View {
        HStack(spacing: 8) {
            if let task {
                RoleGlyph(agent: task.agent, size: 18)
            }
            Text("\(Text(subject(task)).foregroundStyle(.primary).fontWeight(.medium))  \(verb(event))")
                .foregroundStyle(.secondary)
        }
    }

    private func subject(_ task: TaskWire?) -> String {
        guard let task else { return "运行" }
        return "\(RoleStyle.name(task.agent)) · \(NodeNaming.title(for: task))"
    }

    private func verb(_ event: RunEventWire) -> String {
        switch event.kind {
        case "snapshot": return "记录为\(StatusStyle.of(event.status).label)"
        case "task_status":
            switch event.status {
            case "claimed": return "开始执行"
            case "completed": return "完成"
            case "failed": return "失败"
            case "queued": return "重新排队"
            case "blocked": return "因上游失败而暂停"
            default: return event.status
            }
        case "review_requested": return "被退回修改"
        case "review_approved": return "已批准，快进合入"
        case "run_cancelled": return "已取消"
        case "model_selected": return "已选定模型"
        case "model_policy_changed": return event.status == "manual" ? "改为由你选择模型" : "改为使用默认模型"
        default: return event.kind
        }
    }

    private func tint(for event: RunEventWire) -> Color {
        switch event.kind {
        case "review_approved": return .green
        case "review_requested": return .orange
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
    @ViewBuilder let content: Content

    var body: some View {
        HStack(alignment: .top, spacing: 14) {
            Text(TimeFormat.date(timestamp).map(TimeFormat.clock) ?? "")
                .font(.system(size: 11, design: .monospaced))
                .foregroundStyle(.tertiary)
                .frame(width: 58, alignment: .trailing)
                .padding(.top, 2)

            VStack(spacing: 0) {
                Rectangle()
                    .fill(isFirst ? Color.clear : Palette.hairline)
                    .frame(width: 1, height: 6)
                Circle()
                    .fill(tint)
                    .frame(width: 8, height: 8)
                Rectangle()
                    .fill(isLast ? Color.clear : Palette.hairline)
                    .frame(width: 1)
                    .frame(maxHeight: .infinity)
            }
            .frame(width: 10)

            content
                .font(.callout)
                .padding(.bottom, 18)

            Spacer(minLength: 0)
        }
        .fixedSize(horizontal: false, vertical: true)
    }
}
