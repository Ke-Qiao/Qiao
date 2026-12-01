import QiaoKit
import SwiftUI

private let radarForeground = Palette.dynamic(
    light: .init(srgbRed: 0.57, green: 0.26, blue: 0.02, alpha: 1),
    dark: .init(srgbRed: 1, green: 0.70, blue: 0.36, alpha: 1)
)

extension CollisionReportWire {
    func siblingConnectors(in layout: DAGLayoutResult) -> [EdgeSpec] {
        guard !overlaps.isEmpty else { return [] }
        let nodes = Dictionary(uniqueKeysWithValues: layout.columns.flatMap { $0 }.compactMap { node in
            node.taskID.map { ($0, node) }
        })
        var seen = Set<String>()
        var connectors: [EdgeSpec] = []
        for overlap in overlaps {
            let participants = overlap.tasks.compactMap { nodes[$0.taskID] }
            for siblings in Dictionary(grouping: participants, by: \.column).values {
                let ordered = siblings.sorted { $0.row < $1.row }
                for (upper, lower) in zip(ordered, ordered.dropFirst()) {
                    let id = "collision-\(upper.id)-\(lower.id)"
                    if seen.insert(id).inserted {
                        connectors.append(EdgeSpec(id: id, from: upper.id, to: lower.id, tone: .collision))
                    }
                }
            }
        }
        return connectors
    }
}

extension CollisionTaskWire.Touch {
    var label: String {
        switch self {
        case .dirty: "未提交"
        case .committed: "已提交"
        case .both: "已提交 · 未提交"
        }
    }
}

struct SteeringFocus: Equatable {
    let runID: UUID
    let taskID: Int64
    let attempt: UInt32
    let path: String
}

extension UIState {
    func inspectCollision(_ participant: CollisionTaskWire, in store: WorkbenchStore, steerAbout path: String? = nil) {
        let taskID = participant.taskID
        guard let runID = store.selectedRunID, store.snapshot?.tasks.contains(where: { $0.id == taskID }) == true else { return }
        store.selectedTaskID = taskID
        inspectorTab = .overview
        isShowingInspector = true
        steeringFocus = path.map { SteeringFocus(runID: runID, taskID: taskID, attempt: participant.attempt, path: $0) }
    }
}

struct CollisionBadge: View {
    let count: Int

    var body: some View {
        Text("⚠ \(count) 处文件重叠")
            .font(.caption.weight(.semibold))
            .foregroundStyle(radarForeground)
            .padding(.horizontal, 7).padding(.vertical, 2)
            .background(Color.orange.opacity(0.12), in: Capsule())
    }
}

struct CollisionRadarView: View {
    let store: WorkbenchStore
    let ui: UIState
    var taskID: Int64?

    var body: some View {
        if store.backendCapabilities.contains(.collisions), let report = store.collisionReport,
           taskID.map(report.parallelTasks.contains) ?? true {
            let paths = taskID.map(report.overlaps(for:)) ?? report.overlaps
            let missing = report.unreadableTasks.filter { taskID == nil || $0 == taskID }
            VStack(alignment: .leading, spacing: 8) {
                HStack {
                    SectionLabel("并行冲突雷达")
                    if !paths.isEmpty { CollisionBadge(count: paths.count).fixedSize() }
                }
                if paths.isEmpty && missing.isEmpty {
                    Text(report.parallelTasks.isEmpty ? "尚无可比较的并行编码任务" : "已检查的路径没有重叠")
                        .font(.caption).foregroundStyle(.secondary)
                }
                ForEach(paths.prefix(3)) { overlapRow($0) }
                if paths.count > 3 {
                    DisclosureGroup("其余 \(paths.count - 3) 处重叠") {
                        LazyVStack(alignment: .leading, spacing: 8) {
                            ForEach(paths.dropFirst(3)) { overlapRow($0) }
                        }
                    }.font(.caption)
                }
                if !missing.isEmpty {
                    Text("无法读取工作区或提交 · \(missing.map { "#\($0)" }.joined(separator: "、"))")
                        .font(.caption).foregroundStyle(.secondary)
                }
            }
            .padding(12)
            .tileSurface()
            .help("上次检查 \(report.checkedAt)")
        }
    }

    private func overlapRow(_ overlap: CollisionOverlapWire) -> some View {
        VStack(alignment: .leading, spacing: 5) {
            Divider()
            HStack(alignment: .firstTextBaseline, spacing: 8) {
                Text(verbatim: overlap.path)
                    .font(.caption.monospaced()).textSelection(.enabled)
                    .frame(maxWidth: .infinity, alignment: .leading)
                Text(overlap.severity == .high ? "高风险" : "提醒")
                    .font(.caption2.weight(.semibold)).foregroundStyle(radarForeground)
                    .padding(.horizontal, 6).padding(.vertical, 2)
                    .background(Color.orange.opacity(overlap.severity == .high ? 0.16 : 0.08), in: Capsule())
            }
            ForEach(overlap.tasks) { participant in
                let id = participant.taskID
                HStack(spacing: 6) {
                    Button("#\(id) \(RoleStyle.name(participant.agent))") {
                        ui.inspectCollision(participant, in: store)
                    }
                    .help("跳到任务 #\(id) · 第 \(participant.attempt) 次尝试")
                    Text(participant.touch.label).foregroundStyle(.secondary)
                    Spacer(minLength: 0)
                    if store.backendCapabilities.contains(.steer), let snapshot = store.snapshot,
                       let task = snapshot.tasks.first(where: { $0.id == id }), task.agent == participant.agent,
                       task.canSteer(in: snapshot) {
                        Button("纠偏") { ui.inspectCollision(participant, in: store, steerAbout: overlap.path) }
                            .accessibilityLabel("为任务 #\(id) 纠偏，涉及文件 \(overlap.path)")
                    }
                }.font(.caption).buttonStyle(.link)
            }
        }
    }
}
