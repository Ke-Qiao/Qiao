import QiaoKit
import SwiftUI

struct ProjectActivityView: View {
    @Bindable var store: WorkbenchStore
    let projectPath: String
    @Binding var actionError: String?
    @Binding var busy: Bool

    @State private var showSubmitForm = false
    @State private var draftTitle = ""
    @State private var draftRequest = ""
    @State private var draftExpectedPaths = ""
    @State private var draftPriority: TicketPriorityWire = .normal
    @State private var draftTriageMode: TriageModeWire = .auto
    @State private var dryRunPreview: TicketSubmitResponseWire?

    private var status: CoordStatusResponseWire? {
        store.coordination.status(for: projectPath)
    }

    private var brief: CoordBriefResponseWire? {
        store.coordination.brief(for: projectPath)
    }

    private var tickets: [CoordTicketRecordWire] {
        store.coordination.tickets(for: projectPath)
    }

    private var leases: [CoordLeaseRecordWire] {
        store.coordination.leases(for: projectPath)
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 18) {
            runsSection
            if !leases.isEmpty {
                leasesSection
            }
            ticketsSection
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    private var leasesSection: some View {
        VStack(alignment: .leading, spacing: 8) {
            SectionLabel("独占资源租约（Fenced Leases）")
            ForEach(leases) { lease in
                HStack(spacing: 8) {
                    Image(systemName: "lock.shield")
                        .foregroundStyle(lease.state == .active ? Color.orange : Color.purple)
                    Text(verbatim: lease.resourceKey)
                        .font(.caption.monospaced().weight(.semibold))
                    coordBadge(lease.state.label, tint: lease.state == .active ? .orange : .purple)
                    coordBadge("fence #\(lease.fenceToken)", tint: .secondary)
                    if let holder = lease.holderRunUUID {
                        Text("Run \(holder.prefix(8))")
                            .font(.caption2.monospaced())
                            .foregroundStyle(.secondary)
                    }
                    Spacer()
                    Button("释放租约") {
                        perform {
                            _ = try await store.releaseExclusiveLease(
                                projectPath: projectPath,
                                resourceKey: lease.resourceKey
                            )
                        }
                    }
                    .buttonStyle(.link)
                    .font(.caption)
                    .disabled(busy || store.isPerformingAction)
                }
                .padding(10)
                .tileSurface()
            }
        }
    }

    private var runsSection: some View {
        let activeRuns = brief?.activeRuns ?? []
        let unlandedRuns = brief?.unlandedRuns ?? []
        let fallbackRuns = status?.runs ?? []

        return VStack(alignment: .leading, spacing: 8) {
            HStack {
                SectionLabel("项目并行态势（活跃 & 未交付 Run）")
                Spacer()
                if let branch = brief?.headBranch {
                    Text("\(branch) · \(brief?.headOID.prefix(7) ?? "")")
                        .font(.caption.monospaced())
                        .foregroundStyle(.secondary)
                }
            }

            if !activeRuns.isEmpty || !unlandedRuns.isEmpty {
                ForEach(activeRuns) { run in
                    briefRunCard(run, tag: "进行中", tagTint: .accentColor)
                }
                ForEach(unlandedRuns) { run in
                    briefRunCard(run, tag: "已完成未交付", tagTint: .orange)
                }
            } else if !fallbackRuns.isEmpty {
                ForEach(fallbackRuns) { run in
                    VStack(alignment: .leading, spacing: 5) {
                        HStack(spacing: 8) {
                            Text(run.requestSummary)
                                .font(.callout.weight(.medium))
                                .lineLimit(1)
                            Spacer()
                            coordBadge(run.relationMode.label, tint: .secondary)
                            if let group = run.alternativeGroup {
                                coordBadge("组 \(group)", tint: .purple)
                            }
                            coordBadge(run.runStatus, tint: run.runStatus == "completed" ? .orange : .accentColor)
                        }
                        Text("Run \(run.runUUID.prefix(8)) · 基线 \(run.baseOID.prefix(7))")
                            .font(.caption.monospaced())
                            .foregroundStyle(.secondary)
                        runDependencyList(for: run.runUUID)
                    }
                    .padding(10)
                    .tileSurface()
                }
            } else {
                emptyPlaceholder("当前项目暂无其他在途或未交付的 Run。")
            }
        }
    }

    private func briefRunCard(_ run: BriefRunItemWire, tag: String, tagTint: Color) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack(alignment: .firstTextBaseline, spacing: 8) {
                Text(run.requestSummary)
                    .font(.callout.weight(.medium))
                    .lineLimit(2)
                Spacer()
                coordBadge(run.relationMode.label, tint: run.relationMode == .alternative ? .purple : .secondary)
                coordBadge(tag, tint: tagTint)
            }
            Text("Run \(run.runUUID.prefix(8))\(run.targetRef.map { " · \($0.replacingOccurrences(of: "refs/heads/", with: ""))" } ?? "")")
                .font(.caption.monospaced())
                .foregroundStyle(.secondary)
            if !run.observedPaths.isEmpty {
                Text("实际改动：\(run.observedPaths.prefix(6).joined(separator: "、"))\(run.observedPaths.count > 6 ? " 等 \(run.observedPaths.count) 处" : "")")
                    .font(.caption.monospaced())
                    .foregroundStyle(.primary)
            }
            if !run.expectedPaths.isEmpty {
                Text("预计范围：\(run.expectedPaths.prefix(6).joined(separator: "、"))")
                    .font(.caption.monospaced())
                    .foregroundStyle(.secondary)
            }
            if !run.lockedContracts.isEmpty {
                Text("受保护契约：\(run.lockedContracts.joined(separator: "、"))")
                    .font(.caption.monospaced())
                    .foregroundStyle(.orange)
            }
            runDependencyList(for: run.runUUID)
        }
        .padding(10)
        .tileSurface()
    }

    @ViewBuilder
    private func runDependencyList(for childRunUUID: String) -> some View {
        let deps = store.coordination.runDeps(for: projectPath, childRunUUID: childRunUUID)
        if !deps.isEmpty {
            VStack(alignment: .leading, spacing: 4) {
                ForEach(deps) { dep in
                    HStack(spacing: 6) {
                        Image(systemName: dep.stale ? "exclamationmark.triangle.fill" : "arrow.triangle.branch")
                            .foregroundStyle(dep.stale ? .red : .secondary)
                        Text("堆叠依赖 Run \(dep.parentRunUUID.prefix(8)) (\(dep.depMode)\(dep.pinnedParentOID.map { " @ \($0.prefix(7))" } ?? ""))")
                            .font(.caption2.monospaced())
                            .foregroundStyle(dep.stale ? .red : .secondary)
                        if dep.stale {
                            coordBadge("上游候选已变更 (Stale)", tint: .red)
                            Button("刷新锚点") {
                                perform {
                                    _ = try await store.refreshRunDependency(
                                        projectPath: projectPath,
                                        childRunUUID: dep.childRunUUID,
                                        parentRunUUID: dep.parentRunUUID
                                    )
                                }
                            }
                            .buttonStyle(.link)
                            .font(.caption2)
                            .disabled(busy || store.isPerformingAction)
                        }
                        Spacer()
                    }
                }
            }
        }
    }

    private var ticketsSection: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack {
                SectionLabel("工单收件箱（Ticket Pool）")
                Spacer()
                if store.backendCapabilities.contains(.coordTickets) {
                    Button {
                        withAnimation(.snappy(duration: 0.18)) {
                            showSubmitForm.toggle()
                        }
                    } label: {
                        Label(showSubmitForm ? "收起表单" : "提交工单…", systemImage: showSubmitForm ? "chevron.up" : "plus")
                    }
                    .controlSize(.small)
                }
            }

            if showSubmitForm {
                submitTicketForm
            }

            if tickets.isEmpty {
                emptyPlaceholder("暂无排队或待裁决的工单。提交工单后，Qiao 将结合当前并行前沿自动研判并发、排队或人工裁决。")
            } else {
                ForEach(tickets) { ticket in
                    ticketCard(ticket)
                }
            }
        }
    }

    private var submitTicketForm: some View {
        VStack(alignment: .leading, spacing: 10) {
            TextField("标题（可选，留空自动提取）", text: $draftTitle)
            TextField("需求描述（必填）", text: $draftRequest, axis: .vertical)
                .lineLimit(2...4)
            TextField("预计修改路径（可选，逗号或空格分隔，如 crates/cli/src/api.rs）", text: $draftExpectedPaths)
                .font(.caption.monospaced())
            HStack(spacing: 12) {
                Picker("优先级", selection: $draftPriority) {
                    Text("普通").tag(TicketPriorityWire.normal)
                    Text("紧急").tag(TicketPriorityWire.urgent)
                }
                .pickerStyle(.segmented)
                .frame(width: 160)

                Picker("准入模式", selection: $draftTriageMode) {
                    Text("自动 (Tier1+2)").tag(TriageModeWire.auto)
                    Text("仅规则").tag(TriageModeWire.rules)
                    Text("强制 AI").tag(TriageModeWire.ai)
                }
                .pickerStyle(.menu)
                .frame(width: 170)

                Spacer()
            }

            if let preview = dryRunPreview {
                HStack(spacing: 8) {
                    Image(systemName: "sparkles")
                        .foregroundStyle(.tint)
                    Text("预演结论：\(preview.decision.label)（\(preview.triageTier.label)）")
                        .font(.caption.weight(.medium))
                }
                .padding(8)
                .frame(maxWidth: .infinity, alignment: .leading)
                .background(Palette.well, in: RoundedRectangle(cornerRadius: Radius.control))
            }

            HStack {
                Spacer()
                Button("预演研判 (Dry-Run)") {
                    submitTicket(dryRun: true)
                }
                .controlSize(.small)
                .disabled(busy || store.isPerformingAction || draftRequest.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)

                Button("提交工单") {
                    submitTicket(dryRun: false)
                }
                .buttonStyle(.borderedProminent)
                .controlSize(.small)
                .disabled(busy || store.isPerformingAction || draftRequest.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
            }
        }
        .textFieldStyle(.roundedBorder)
        .padding(12)
        .tileSurface()
    }

    private func ticketCard(_ ticket: CoordTicketRecordWire) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack(alignment: .firstTextBaseline, spacing: 8) {
                Text("#\(ticket.ticketID) \(ticket.title)")
                    .font(.callout.weight(.medium))
                    .lineLimit(2)
                Spacer()
                if let tier = ticket.triageTier {
                    coordBadge(tier.label, tint: .secondary)
                }
                if let decision = ticket.triageDecision {
                    coordBadge(decision.label, tint: .secondary)
                }
                coordBadge(ticket.state.label, tint: ticketTint(ticket.state))
            }

            let paths = !ticket.explicitExpectedPaths.isEmpty
                ? ticket.explicitExpectedPaths
                : ticket.predictedExpectedPaths
            if !paths.isEmpty {
                Text("涉及路径：\(paths.joined(separator: "、"))")
                    .font(.caption.monospaced())
                    .foregroundStyle(.secondary)
                    .lineLimit(2)
            }
            if !ticket.deps.isEmpty {
                Text("前置依赖：\(ticket.deps.map { "\($0.dependsOnKind):\($0.dependsOnID.prefix(8)) [\($0.depReason)/\($0.state)]" }.joined(separator: "、"))")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }

            if ticket.state == .needsTriage || ticket.state == .blockedDepFailed || ticket.state == .queuedWaiting || ticket.state == .queuedCapacity {
                HStack(spacing: 8) {
                    if ticket.state == .needsTriage || ticket.state == .blockedDepFailed || ticket.state == .queuedWaiting {
                        Button("强制立即并行") {
                            perform {
                                _ = try await store.resolveProjectTicket(
                                    projectPath: projectPath,
                                    ticketID: ticket.ticketID,
                                    action: .parallel
                                )
                            }
                        }
                        .buttonStyle(.borderedProminent)
                        .controlSize(.small)
                        .disabled(busy || store.isPerformingAction)
                    }
                    Spacer()
                    Button("取消工单", role: .destructive) {
                        perform {
                            _ = try await store.cancelProjectTicket(
                                projectPath: projectPath,
                                ticketID: ticket.ticketID
                            )
                        }
                    }
                    .controlSize(.small)
                    .disabled(busy || store.isPerformingAction)
                }
            }
        }
        .padding(10)
        .tileSurface()
    }

    private func submitTicket(dryRun: Bool) {
        let reqText = draftRequest.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !reqText.isEmpty else { return }
        let titleText = draftTitle.trimmingCharacters(in: .whitespacesAndNewlines)
        let paths = draftExpectedPaths
            .split { $0 == "," || $0.isWhitespace }
            .map { String($0).trimmingCharacters(in: .whitespacesAndNewlines) }
            .filter { !$0.isEmpty }
        perform {
            let res = try await store.submitProjectTicket(
                projectPath: projectPath,
                title: titleText.isEmpty ? nil : titleText,
                request: reqText,
                expectedPaths: paths,
                priority: draftPriority,
                triageMode: draftTriageMode,
                dryRun: dryRun
            )
            if dryRun {
                dryRunPreview = res
            } else {
                dryRunPreview = nil
                draftTitle = ""
                draftRequest = ""
                draftExpectedPaths = ""
                showSubmitForm = false
            }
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

    private func coordBadge(_ text: String, tint: Color) -> some View {
        Text(text)
            .font(.caption2.weight(.semibold))
            .foregroundStyle(tint == .secondary ? AnyShapeStyle(.secondary) : AnyShapeStyle(tint))
            .padding(.horizontal, 6)
            .padding(.vertical, 2)
            .background(tint == .secondary ? Palette.well : tint.opacity(0.14), in: Capsule())
    }

    private func emptyPlaceholder(_ text: String) -> some View {
        Text(text)
            .font(.caption)
            .foregroundStyle(.secondary)
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(12)
            .background(Palette.well, in: RoundedRectangle(cornerRadius: Radius.row))
    }

    private func perform(_ work: @escaping () async throws -> Void) {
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
