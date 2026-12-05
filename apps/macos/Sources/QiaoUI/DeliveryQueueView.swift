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
    enum Tab: String, CaseIterable, Identifiable {
        case queue = "交付队列"
        case conflicts = "冲突中心"
        case activity = "项目态势与工单"
        var id: String { rawValue }
    }

    @Bindable var store: WorkbenchStore
    let projectPath: String
    @Environment(\.dismiss) private var dismiss
    @State private var selectedTab: Tab = .queue
    @State private var actionError: String?
    @State private var reorderNotice: String?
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

    private var openCollisionCount: Int {
        store.coordination.openCollisions(for: projectPath).count
    }

    private var pendingTicketCount: Int {
        store.coordination.tickets(for: projectPath).count
    }

    private var availableNativeMediators: [String] {
        let local = store.discoveredTools
            .filter { $0.executable != nil && ["codex", "claude", "agy-cli"].contains($0.id) }
            .map(\.id)
        return local.isEmpty ? ["codex", "claude"] : local
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            header

            Picker("视图", selection: $selectedTab) {
                Text("交付队列 (\(store.coordination.activeQueueEntries(for: projectPath).count))").tag(Tab.queue)
                Text("冲突中心 (\(openCollisionCount))").tag(Tab.conflicts)
                Text("态势与工单 (\(pendingTicketCount))").tag(Tab.activity)
            }
            .pickerStyle(.segmented)
            .labelsHidden()

            if let actionError {
                Text(actionError)
                    .font(.callout)
                    .foregroundStyle(.red)
                    .textSelection(.enabled)
            }
            if let reorderNotice {
                Text(reorderNotice)
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }

            ScrollView {
                Group {
                    switch selectedTab {
                    case .queue:
                        queueSection
                    case .conflicts:
                        ConflictCenterView(
                            store: store,
                            projectPath: projectPath,
                            actionError: $actionError,
                            busy: $busy
                        )
                    case .activity:
                        ProjectActivityView(
                            store: store,
                            projectPath: projectPath,
                            actionError: $actionError,
                            busy: $busy
                        )
                    }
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
        .frame(width: 720, height: 580)
        .task(id: projectPath) {
            await store.refreshProjectCoordination(for: projectPath)
        }
    }

    private var header: some View {
        HStack(spacing: 10) {
            VStack(alignment: .leading, spacing: 2) {
                Text("项目协调工作台 · \(projectName)")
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
        let activeByRef = Dictionary(
            grouping: entries.filter { $0.state != .delivered && $0.state != .cancelled },
            by: \.targetRef
        ).mapValues { $0.sorted { ($0.position, $0.entryID) < ($1.position, $1.entryID) } }

        return VStack(alignment: .leading, spacing: 8) {
            HStack {
                SectionLabel("按目标分支串行交付队列")
                Spacer()
                Text("\(entries.count) 项")
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .monospacedDigit()
            }
            if entries.isEmpty {
                Text("当前没有排队或历史交付项。在集成审阅通过后，可通过「加入交付队列」安全串行合入目标分支。")
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(12)
                    .background(Palette.well, in: RoundedRectangle(cornerRadius: Radius.row))
            } else {
                ForEach(entries) { entry in
                    let siblings = activeByRef[entry.targetRef] ?? []
                    let siblingIndex = siblings.firstIndex(where: { $0.entryID == entry.entryID })
                    deliveryEntryCard(entry, siblings: siblings, siblingIndex: siblingIndex)
                }
            }
        }
    }

    private func deliveryEntryCard(
        _ entry: CoordDeliveryEntryWire,
        siblings: [CoordDeliveryEntryWire],
        siblingIndex: Int?
    ) -> some View {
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
                if let latestAttempt, latestAttempt.replayKind == .aiMediated {
                    stateBadge("AI 调解\(latestAttempt.resolverAgent.map { " · \($0)" } ?? "")", tint: .purple)
                }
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

                    if entry.state == .conflicted {
                        Menu("派 AI 调解") {
                            ForEach(availableNativeMediators, id: \.self) { agent in
                                Button("使用 \(RoleStyle.name(agent)) 调解并复测") {
                                    runAction {
                                        _ = try await store.resolveDeliveryConflictWithAgent(
                                            projectPath: projectPath,
                                            entry: entry.entryID,
                                            agent: agent
                                        )
                                    }
                                }
                            }
                        }
                        .controlSize(.small)
                        .disabled(busy || store.isPerformingAction)

                        if let wt = latestAttempt?.worktreePath {
                            Button("打开冲突工作树") {
                                Platform.reveal(wt)
                            }
                            .controlSize(.small)
                        }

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

                    if let idx = siblingIndex, siblings.count > 1, entry.state == .queued {
                        Button {
                            moveEntry(siblings: siblings, from: idx, to: idx - 1, targetRef: entry.targetRef)
                        } label: {
                            Image(systemName: "arrow.up")
                        }
                        .controlSize(.small)
                        .disabled(idx == 0 || busy || store.isPerformingAction)
                        .help("在队列中上移（将重算后续项验证）")

                        Button {
                            moveEntry(siblings: siblings, from: idx, to: idx + 1, targetRef: entry.targetRef)
                        } label: {
                            Image(systemName: "arrow.down")
                        }
                        .controlSize(.small)
                        .disabled(idx + 1 >= siblings.count || busy || store.isPerformingAction)
                        .help("在队列中下移（将重算后续项验证）")
                    }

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

    private func moveEntry(
        siblings: [CoordDeliveryEntryWire],
        from: Int,
        to: Int,
        targetRef: String
    ) {
        guard siblings.indices.contains(from), siblings.indices.contains(to) else { return }
        var ids = siblings.map(\.entryID)
        let moved = ids.remove(at: from)
        ids.insert(moved, at: to)
        reorderNotice = "已调整队列顺序，受影响的下游候选将在下一轮重新验证。"
        runAction {
            _ = try await store.reorderDeliveryQueue(
                projectPath: projectPath,
                targetRef: targetRef,
                order: ids
            )
        }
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
