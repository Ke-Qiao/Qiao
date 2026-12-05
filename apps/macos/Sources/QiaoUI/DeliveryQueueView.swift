import QiaoKit
import SwiftUI

struct ProjectCoordinationCapsule: View {
    let store: WorkbenchStore
    let projectPath: String

    private var activeQueue: Int { store.coordination.activeQueueEntries(for: projectPath).count }
    private var openCollisions: Int { store.coordination.openCollisions(for: projectPath).count }
    private var highCollisions: Int { store.coordination.highCollisionCount(for: projectPath) }
    private var pendingTickets: Int {
        store.coordination.status(for: projectPath)?.pendingTickets
            ?? store.coordination.tickets(for: projectPath).count
    }

    var body: some View {
        HStack(spacing: 6) {
            if highCollisions > 0 {
                pill("⚠ \(openCollisions) 处跨 Run 冲突", tint: .red)
            } else if openCollisions > 0 {
                pill("⚠ \(openCollisions) 处跨 Run 重叠", tint: .orange)
            }
            if activeQueue > 0 {
                pill("交付队列 \(activeQueue)", tint: .accentColor)
            }
            if pendingTickets > 0 {
                pill("待命工单 \(pendingTickets)", tint: .secondary)
            }
            if openCollisions == 0 && activeQueue == 0 && pendingTickets == 0 {
                let runs = (store.coordination.status(for: projectPath)?.activeRuns ?? 0)
                    + (store.coordination.status(for: projectPath)?.unlandedRuns ?? 0)
                pill("项目并行 \(runs) 个 Run", tint: .secondary)
            }
        }
        .font(.caption.weight(.medium))
        .accessibilityElement(children: .combine)
    }

    private func pill(_ text: String, tint: Color) -> some View {
        Text(text)
            .monospacedDigit()
            .foregroundStyle(tint == .secondary ? AnyShapeStyle(.secondary) : AnyShapeStyle(tint))
            .padding(.horizontal, 7)
            .padding(.vertical, 2)
            .background(tint == .secondary ? Palette.well : tint.opacity(0.12), in: Capsule())
    }
}

struct DeliveryQueueSheet: View {
    @Bindable var store: WorkbenchStore
    let projectPath: String
    @Environment(\.dismiss) private var dismiss
    @State private var actionError: String?
    @State private var busy = false

    private var projectName: String {
        URL(fileURLWithPath: projectPath).lastPathComponent
    }

    private var status: CoordStatusResponseWire? {
        store.coordination.status(for: projectPath)
    }

    private var entries: [CoordDeliveryEntryWire] {
        store.coordination.queueEntries(for: projectPath)
    }

    private var collisions: [CoordCollisionRecordWire] {
        store.coordination.collisions(for: projectPath)
    }

    private var tickets: [CoordTicketRecordWire] {
        store.coordination.tickets(for: projectPath)
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            header
            if let actionError {
                Text(actionError)
                    .font(.callout)
                    .foregroundStyle(.red)
                    .textSelection(.enabled)
            }
            ScrollView {
                VStack(alignment: .leading, spacing: 18) {
                    queueSection
                    collisionsSection
                    ticketsSection
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(.vertical, 2)
            }
            Divider()
            HStack {
                if let status {
                    Text("活跃 Run \(status.activeRuns) · 未交付 \(status.unlandedRuns) · 并发上限 \(status.meta.maxConcurrentRuns)")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                        .monospacedDigit()
                }
                Spacer()
                Button("完成") { dismiss() }
                    .keyboardShortcut(.cancelAction)
            }
        }
        .padding(20)
        .frame(width: 660, height: 540)
        .task(id: projectPath) {
            await store.refreshProjectCoordination(for: projectPath)
        }
    }

    private var header: some View {
        HStack(spacing: 10) {
            VStack(alignment: .leading, spacing: 2) {
                Text("项目协调与交付队列 · \(projectName)")
                    .font(.headline)
                if let daemon = status?.daemon ?? store.coordination.queueResponse(for: projectPath)?.daemon {
                    HStack(spacing: 6) {
                        Circle()
                            .fill(daemon.state == "running" ? Color.green : Color.secondary)
                            .frame(width: 6, height: 6)
                        Text("Coordinator：\(daemon.state)\(daemon.pid.map { " (PID \($0))" } ?? "")")
                            .font(.caption)
                            .foregroundStyle(.secondary)
                    }
                }
            }
            Spacer()
            Button {
                runAction { _ = try await store.tickDeliveryQueue(projectPath: projectPath) }
            } label: {
                Label("推进队列", systemImage: "forward.frame")
            }
            .disabled(busy || store.isPerformingAction)
            .help("立即执行一次交付队列重放、验证与待命工单检查")

            Button {
                Task { await store.refreshProjectCoordination(for: projectPath) }
            } label: {
                Label("刷新", systemImage: "arrow.clockwise")
            }
            .labelStyle(.iconOnly)
            .disabled(store.coordination.isLoading(for: projectPath))
        }
    }

    private var queueSection: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack {
                SectionLabel("交付队列")
                Spacer()
                Text("\(entries.count) 项")
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .monospacedDigit()
            }
            if entries.isEmpty {
                emptyCard("当前没有排队或历史交付项。在集成审阅通过后，可通过「加入交付队列」安全串行合入目标分支。")
            } else {
                ForEach(entries) { entry in
                    deliveryEntryCard(entry)
                }
            }
        }
    }

    private func deliveryEntryCard(_ entry: CoordDeliveryEntryWire) -> some View {
        let latestAttempt = entry.attempts.last
        let isTerminal = entry.state == .delivered || entry.state == .cancelled
        return VStack(alignment: .leading, spacing: 8) {
            HStack(alignment: .firstTextBaseline, spacing: 8) {
                Text("#\(entry.entryID)")
                    .font(.callout.weight(.semibold).monospacedDigit())
                Text(entry.shortTargetBranch)
                    .font(.caption.monospaced())
                    .padding(.horizontal, 6)
                    .padding(.vertical, 2)
                    .background(Palette.well, in: Capsule())
                stateBadge(entry.state.label, tint: stateTint(entry.state))
                if entry.paused {
                    stateBadge("已暂停", tint: .orange)
                }
                Spacer()
                Text(entry.approvalPolicy.label)
                    .font(.caption2)
                    .foregroundStyle(.secondary)
            }

            HStack(spacing: 10) {
                Text("Run \(entry.runUUID.prefix(8)) · 任务 #\(entry.sourceTaskID) · \(entry.sourceCommitOID.prefix(7))")
                    .font(.caption.monospaced())
                    .foregroundStyle(.secondary)
                if let latestAttempt {
                    Text("· \(latestAttempt.replayKind.label) · 校验 \(latestAttempt.checkStatus)")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }
            }

            if let error = entry.lastError, !error.isEmpty {
                Text(error)
                    .font(.caption)
                    .foregroundStyle(.red)
                    .textSelection(.enabled)
            }

            if let latestAttempt, !latestAttempt.conflictedPaths.isEmpty {
                Text("冲突文件：\(latestAttempt.conflictedPaths.joined(separator: "、"))")
                    .font(.caption.monospaced())
                    .foregroundStyle(.orange)
            }

            if let latestAttempt, let excerpt = latestAttempt.remergeDiffExcerpt, !excerpt.isEmpty {
                DisclosureGroup("查看重放合并差异（remerge-diff）") {
                    ScrollView(.horizontal) {
                        Text(excerpt)
                            .font(.system(size: 11, design: .monospaced))
                            .textSelection(.enabled)
                            .frame(maxWidth: .infinity, alignment: .leading)
                    }
                    .padding(8)
                    .background(Palette.well, in: RoundedRectangle(cornerRadius: Radius.control))
                }
                .font(.caption)
            }

            if !isTerminal {
                HStack(spacing: 8) {
                    if entry.state == .needsReapproval,
                       let attempt = latestAttempt,
                       let candidateOID = attempt.candidateOID {
                        Button("确认二次批准") {
                            runAction {
                                _ = try await store.reapproveDeliveryEntry(
                                    projectPath: projectPath,
                                    entry: entry.entryID,
                                    attempt: attempt.attempt,
                                    expectCommit: candidateOID
                                )
                            }
                        }
                        .buttonStyle(.borderedProminent)
                        .controlSize(.small)
                        .disabled(busy || store.isPerformingAction)
                    }

                    if entry.state == .conflicted, let wt = latestAttempt?.worktreePath {
                        Button("在访达中打开冲突工作树") {
                            Platform.reveal(wt)
                        }
                        .controlSize(.small)

                        Button("已手动解冲突，继续验证") {
                            runAction {
                                _ = try await store.continueDeliveryConflict(
                                    projectPath: projectPath,
                                    entry: entry.entryID
                                )
                            }
                        }
                        .buttonStyle(.borderedProminent)
                        .controlSize(.small)
                        .disabled(busy || store.isPerformingAction)
                    }

                    Spacer()

                    Button(entry.paused ? "恢复" : "暂停") {
                        runAction {
                            _ = try await store.togglePauseDelivery(
                                projectPath: projectPath,
                                entry: entry.entryID,
                                paused: !entry.paused
                            )
                        }
                    }
                    .controlSize(.small)
                    .disabled(busy || store.isPerformingAction)

                    Button("取消", role: .destructive) {
                        runAction {
                            _ = try await store.cancelDeliveryEntry(
                                projectPath: projectPath,
                                entry: entry.entryID
                            )
                        }
                    }
                    .controlSize(.small)
                    .disabled(busy || store.isPerformingAction)
                }
            }
        }
        .padding(12)
        .tileSurface()
    }

    private var collisionsSection: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack {
                SectionLabel("项目级冲突雷达（L1 / L2 / L4 预合并）")
                Spacer()
                Text("\(store.coordination.openCollisions(for: projectPath).count) 处待关注")
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .monospacedDigit()
            }
            if collisions.isEmpty {
                emptyCard("未检测到单 Run 或跨 Run 的文件/代码重叠。")
            } else {
                ForEach(collisions) { col in
                    collisionCard(col)
                }
            }
        }
    }

    private func collisionCard(_ col: CoordCollisionRecordWire) -> some View {
        let isIntentional = col.state == .intentional
        return VStack(alignment: .leading, spacing: 6) {
            HStack(alignment: .firstTextBaseline, spacing: 8) {
                Text(verbatim: col.path)
                    .font(.caption.monospaced().weight(.medium))
                    .textSelection(.enabled)
                    .frame(maxWidth: .infinity, alignment: .leading)
                stateBadge(col.detectionLevel.shortLabel, tint: .secondary)
                stateBadge(
                    isIntentional ? "有意重叠" : col.severity.label,
                    tint: isIntentional ? .secondary : severityTint(col.severity)
                )
            }
            ForEach(col.participants) { p in
                HStack(spacing: 6) {
                    Text("Run \(p.runUUID.prefix(8)) · #\(p.taskID) \(RoleStyle.name(p.agent))")
                        .font(.caption)
                    Text(p.touch.label)
                        .font(.caption)
                        .foregroundStyle(.secondary)
                    if !p.baseHunks.isEmpty {
                        Text(p.baseHunks.prefix(3).map { "L\($0.start)+\($0.len)" }.joined(separator: ", "))
                            .font(.caption2.monospaced())
                            .foregroundStyle(.tertiary)
                    }
                    Spacer()
                }
            }
            HStack {
                Text(col.scope == .crossRun ? "跨 Run 重叠" : "单 Run 并行重叠")
                    .font(.caption2)
                    .foregroundStyle(.secondary)
                if col.mergeTreeConflict {
                    Text("· merge-tree 实测冲突")
                        .font(.caption2.weight(.medium))
                        .foregroundStyle(.red)
                }
                Spacer()
                Button(isIntentional ? "恢复告警" : "标记为有意重叠") {
                    runAction {
                        _ = try await store.markCollisionIntentional(
                            projectPath: projectPath,
                            collisionID: col.collisionID,
                            intentional: !isIntentional
                        )
                    }
                }
                .buttonStyle(.link)
                .font(.caption)
                .disabled(busy || store.isPerformingAction)
            }
        }
        .padding(10)
        .tileSurface()
        .opacity(isIntentional ? 0.65 : 1)
    }

    private var ticketsSection: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack {
                SectionLabel("待命工单（Ticket Pool）")
                Spacer()
                Text("\(tickets.count) 项")
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .monospacedDigit()
            }
            if tickets.isEmpty {
                emptyCard("暂无排队待命的工单。可通过 CLI `qiao ticket submit` 托管批量需求并按依赖自动唤醒。")
            } else {
                ForEach(tickets) { ticket in
                    VStack(alignment: .leading, spacing: 5) {
                        HStack {
                            Text("#\(ticket.ticketID) \(ticket.title)")
                                .font(.callout.weight(.medium))
                            Spacer()
                            stateBadge(ticket.state.label, tint: ticketTint(ticket.state))
                        }
                        let paths = !ticket.explicitExpectedPaths.isEmpty
                            ? ticket.explicitExpectedPaths
                            : ticket.predictedExpectedPaths
                        if !paths.isEmpty {
                            Text("预计范围：\(paths.joined(separator: "、"))")
                                .font(.caption.monospaced())
                                .foregroundStyle(.secondary)
                                .lineLimit(2)
                        }
                        if !ticket.deps.isEmpty {
                            Text("前置依赖：\(ticket.deps.map { "\($0.dependsOnKind):\($0.dependsOnID.prefix(8)) (\($0.state))" }.joined(separator: "、"))")
                                .font(.caption)
                                .foregroundStyle(.secondary)
                        }
                    }
                    .padding(10)
                    .tileSurface()
                }
            }
        }
    }

    private func emptyCard(_ text: String) -> some View {
        Text(text)
            .font(.caption)
            .foregroundStyle(.secondary)
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(12)
            .background(Palette.well, in: RoundedRectangle(cornerRadius: Radius.row))
    }

    private func stateBadge(_ text: String, tint: Color) -> some View {
        Text(text)
            .font(.caption2.weight(.semibold))
            .foregroundStyle(tint == .secondary ? AnyShapeStyle(.secondary) : AnyShapeStyle(tint))
            .padding(.horizontal, 6)
            .padding(.vertical, 2)
            .background(tint == .secondary ? Palette.well : tint.opacity(0.14), in: Capsule())
    }

    private func stateTint(_ state: DeliveryQueueStateWire) -> Color {
        switch state {
        case .delivered: .green
        case .conflicted, .failed: .red
        case .needsReapproval: .orange
        case .rebasing, .mediating, .verifying, .readyToLand, .applying: .accentColor
        case .queued, .cancelled: .secondary
        }
    }

    private func severityTint(_ severity: CoordSeverityWire) -> Color {
        switch severity {
        case .critical, .high: .red
        case .medium: .orange
        case .low, .info: .secondary
        }
    }

    private func ticketTint(_ state: TicketStateWire) -> Color {
        switch state {
        case .blockedDepFailed: .red
        case .needsTriage: .orange
        case .dispatched, .dispatching: .green
        default: .secondary
        }
    }

    private func runAction(_ work: @escaping () async throws -> Void) {
        guard !busy else { return }
        busy = true
        actionError = nil
        Task {
            defer { busy = false }
            do {
                try await work()
            } catch {
                actionError = error.localizedDescription
            }
        }
    }
}
