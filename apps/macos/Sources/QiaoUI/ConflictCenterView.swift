import QiaoKit
import SwiftUI

struct ConflictCenterView: View {
    @Bindable var store: WorkbenchStore
    let projectPath: String
    @Binding var actionError: String?
    @Binding var busy: Bool

    @State private var onlyOpen = true
    @State private var levelFilter: DetectionLevelWire? = nil

    private var allCollisions: [CoordCollisionRecordWire] {
        store.coordination.collisions(for: projectPath)
    }

    private var filtered: [CoordCollisionRecordWire] {
        allCollisions.filter { item in
            if onlyOpen && (item.state == .intentional || item.state == .resolved) {
                return false
            }
            if let levelFilter, item.detectionLevel != levelFilter {
                return false
            }
            return true
        }
    }

    private var requests: [CoordRequestRecordWire] {
        store.coordination.requests(for: projectPath)
    }

    private var previewResult: CoordPreviewResponseWire? {
        store.coordination.preview(for: projectPath)
    }

    private var semanticResult: CoordSemanticReviewResponseWire? {
        store.coordination.semanticReview(for: projectPath)
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack(spacing: 10) {
                SectionLabel("项目冲突中心（单 Run + 跨 Run）")
                Spacer()
                Picker("检测级别", selection: $levelFilter) {
                    Text("全部级别").tag(Optional<DetectionLevelWire>.none)
                    Text("L4 验证").tag(Optional<DetectionLevelWire>.some(.l4Verify))
                    Text("L4 预合并").tag(Optional<DetectionLevelWire>.some(.l4MergeTree))
                    Text("L3 符号").tag(Optional<DetectionLevelWire>.some(.l3Symbol))
                    Text("L2 区间").tag(Optional<DetectionLevelWire>.some(.l2Hunk))
                    Text("L1 路径").tag(Optional<DetectionLevelWire>.some(.l1Path))
                }
                .pickerStyle(.menu)
                .frame(width: 120)

                Toggle("仅看未处理", isOn: $onlyOpen)
                    .toggleStyle(.checkbox)
                    .font(.caption)
            }

            HStack(spacing: 8) {
                Button {
                    perform {
                        _ = try await store.runCombinedPreview(projectPath: projectPath, verify: true)
                    }
                } label: {
                    Label("L4-B 联合验证预合并", systemImage: "checkmark.shield")
                }
                .controlSize(.small)
                .disabled(busy || store.isPerformingAction)

                Button {
                    perform {
                        _ = try await store.runSemanticReview(projectPath: projectPath)
                    }
                } label: {
                    Label("AI 语义冲突审阅", systemImage: "brain")
                }
                .controlSize(.small)
                .disabled(busy || store.isPerformingAction)

                Button {
                    perform {
                        _ = try await store.triggerAutoCoordination(projectPath: projectPath)
                    }
                } label: {
                    Label("发送避让协调", systemImage: "paperplane")
                }
                .controlSize(.small)
                .disabled(busy || store.isPerformingAction)

                Spacer()
            }

            if let preview = previewResult {
                previewBanner(preview)
            }

            if let semantic = semanticResult {
                semanticReviewBanner(semantic)
            }

            if let report = store.coordination.collisionsReport(for: projectPath), !report.unreadableRuns.isEmpty {
                Text("部分 Run 工作区不可读取：\(report.unreadableRuns.map { String($0.prefix(8)) }.joined(separator: "、"))")
                    .font(.caption)
                    .foregroundStyle(.orange)
            }

            if filtered.isEmpty {
                Text(allCollisions.isEmpty
                     ? "未检测到单 Run 或跨 Run 的文件/代码重叠。"
                     : "当前筛选条件下没有需要关注的冲突项。")
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(12)
                    .background(Palette.well, in: RoundedRectangle(cornerRadius: Radius.row))
            } else {
                ForEach(filtered) { col in
                    collisionCard(col)
                }
            }

            if !requests.isEmpty {
                Divider()
                    .padding(.vertical, 4)
                SectionLabel("分层自动协调记录（侧车建议 & MCP 请求）")
                ForEach(requests.prefix(8)) { req in
                    coordRequestRow(req)
                }
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    private func previewBanner(_ preview: CoordPreviewResponseWire) -> some View {
        let passed = preview.mergeStatus == "clean" && preview.verifyStatus == "passed"
        let failed = preview.mergeStatus != "clean" || preview.verifyStatus == "failed"
        let tint: Color = passed ? .green : (failed ? .red : .orange)
        return VStack(alignment: .leading, spacing: 5) {
            HStack(spacing: 8) {
                Image(systemName: passed ? "checkmark.circle.fill" : (failed ? "xmark.octagon.fill" : "info.circle.fill"))
                    .foregroundStyle(tint)
                Text("联合预合并结果：merge=\(preview.mergeStatus)\(preview.verifyStatus.map { " · verify=\($0)" } ?? "")（\(preview.inputs.count) 个 Run）")
                    .font(.caption.weight(.semibold))
                Spacer()
            }
            if !preview.conflictedPaths.isEmpty {
                Text("文本冲突文件：\(preview.conflictedPaths.joined(separator: "、"))")
                    .font(.caption.monospaced())
                    .foregroundStyle(.red)
            }
            if let err = preview.verifyError, !err.isEmpty {
                Text(err)
                    .font(.caption2.monospaced())
                    .foregroundStyle(.secondary)
                    .lineLimit(3)
            }
        }
        .padding(10)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(tint.opacity(0.08), in: RoundedRectangle(cornerRadius: Radius.row))
    }

    private func semanticReviewBanner(_ review: CoordSemanticReviewResponseWire) -> some View {
        let passed = review.verdict == "approve"
        let failed = review.verdict == "request_changes"
        let tint: Color = passed ? .green : (failed ? .red : .orange)
        return VStack(alignment: .leading, spacing: 5) {
            HStack(spacing: 8) {
                Image(systemName: passed ? "checkmark.seal.fill" : (failed ? "exclamationmark.octagon.fill" : "info.circle.fill"))
                    .foregroundStyle(tint)
                Text("跨 Run 语义审阅：\(review.verdict)\(review.reviewerAgent.map { " · \($0)" } ?? "")")
                    .font(.caption.weight(.semibold))
                Spacer()
            }
            if !review.summary.isEmpty {
                Text(review.summary)
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
            ForEach(review.findings.prefix(4)) { finding in
                Text("[\(finding.severity)] \(finding.title) — \(finding.detail)")
                    .font(.caption2)
                    .foregroundStyle(.primary)
            }
        }
        .padding(10)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(tint.opacity(0.08), in: RoundedRectangle(cornerRadius: Radius.row))
    }

    private func coordRequestRow(_ req: CoordRequestRecordWire) -> some View {
        HStack(spacing: 8) {
            Text("Run \(req.targetRunUUID.prefix(8)) · #\(req.targetTaskID)")
                .font(.caption.monospaced().weight(.medium))
            badge(req.deliveryMode.label, tint: .secondary)
            badge(req.status.label, tint: req.status == .accepted ? .green : (req.status == .cannotAvoid || req.status == .timedOut ? .orange : .accentColor))
            Spacer()
            Text(req.requestID)
                .font(.caption2.monospaced())
                .foregroundStyle(.tertiary)
        }
        .padding(.horizontal, 10)
        .padding(.vertical, 7)
        .tileSurface()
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

    private func collisionCard(_ col: CoordCollisionRecordWire) -> some View {
        let isIntentional = col.state == .intentional
        return VStack(alignment: .leading, spacing: 7) {
            HStack(alignment: .firstTextBaseline, spacing: 8) {
                Text(verbatim: col.path)
                    .font(.caption.monospaced().weight(.semibold))
                    .textSelection(.enabled)
                    .frame(maxWidth: .infinity, alignment: .leading)
                if let sym = col.symbol, !sym.isEmpty {
                    badge("ƒ \(sym)", tint: .purple)
                }
                badge(col.scope == .crossRun ? "跨 Run" : "单 Run", tint: .secondary)
                badge(col.detectionLevel.shortLabel, tint: .secondary)
                badge(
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
                        Text(p.baseHunks.prefix(4).map { "L\($0.start)+\($0.len)" }.joined(separator: ", "))
                            .font(.caption2.monospaced())
                            .foregroundStyle(.tertiary)
                    }
                    Spacer()
                }
            }

            HStack {
                if col.mergeTreeConflict {
                    Label("merge-tree 实测文本冲突", systemImage: "exclamationmark.triangle.fill")
                        .font(.caption2.weight(.medium))
                        .foregroundStyle(.red)
                } else if col.detectionLevel == .l2Hunk && col.severity == .low {
                    Text("共祖行距安全分离，可自动并行合入")
                        .font(.caption2)
                        .foregroundStyle(.secondary)
                }
                Spacer()
                Button(isIntentional ? "恢复告警" : "标记为有意重叠") {
                    guard !busy else { return }
                    busy = true
                    actionError = nil
                    Task {
                        defer { busy = false }
                        do {
                            _ = try await store.markCollisionIntentional(
                                projectPath: projectPath,
                                collisionID: col.collisionID,
                                intentional: !isIntentional
                            )
                        } catch {
                            actionError = error.localizedDescription
                        }
                    }
                }
                .buttonStyle(.link)
                .font(.caption)
                .disabled(busy || store.isPerformingAction)
            }
        }
        .padding(11)
        .tileSurface()
        .opacity(isIntentional ? 0.65 : 1)
    }

    private func badge(_ text: String, tint: Color) -> some View {
        Text(text)
            .font(.caption2.weight(.semibold))
            .foregroundStyle(tint == .secondary ? AnyShapeStyle(.secondary) : AnyShapeStyle(tint))
            .padding(.horizontal, 6)
            .padding(.vertical, 2)
            .background(tint == .secondary ? Palette.well : tint.opacity(0.14), in: Capsule())
    }

    private func severityTint(_ severity: CoordSeverityWire) -> Color {
        switch severity {
        case .critical, .high: .red
        case .medium: .orange
        case .low, .info: .secondary
        }
    }
}
