import QiaoKit
import SwiftUI

struct AutoHealCapsule: View {
    let status: HealStatusWire

    var body: some View {
        HStack(spacing: 6) {
            Text("自动重试 \(status.roundsUsed)/\(status.policy.map { String($0.maxRevisions) } ?? "—")")
                .monospacedDigit()
                .padding(.horizontal, 7)
                .padding(.vertical, 2)
                .background(Palette.well, in: Capsule())
            if status.budgetExhausted {
                Label("重试次数已用完", systemImage: "exclamationmark.circle")
                    .foregroundStyle(.orange)
                    .labelStyle(CompactLabelStyle())
            }
        }
        .font(.caption.weight(.medium))
        .accessibilityElement(children: .combine)
    }
}

struct AutoHealStatusView: View {
    let status: HealStatusWire
    let tasks: [TaskWire]

    private func taskName(_ id: Int64) -> String {
        guard let task = tasks.first(where: { $0.id == id }),
              let key = task.nodeKey ?? ParsedTaskInstruction.parse(task.instruction).nodeSlug else { return "#\(id)" }
        return "\(key) #\(id)"
    }

    private var stopReason: String? {
        switch status.exhaustedReason {
        case "max_revisions": "已达自动返工轮数上限"
        case "max_tokens": "已达 Token 预算上限"
        case "usage_unknown": "用量上报不完整，自动返工已停止"
        case let reason: reason
        }
    }

    var body: some View {
        let rounds = Dictionary(grouping: status.ledger, by: \.round)
        VStack(alignment: .leading, spacing: 10) {
            SectionLabel("失败自动重试")
            AutoHealCapsule(status: status)
            let cap = status.policy?.maxTokens.map { " / \($0.formatted())" } ?? ""
            Text("累计 Token \(status.tokensUsed.formatted())\(cap)\(status.usageComplete ? "" : " · 用量不完整")")
                .font(.caption).foregroundStyle(.secondary)
            if status.budgetExhausted, let stopReason {
                Text(stopReason).font(.caption).foregroundStyle(.orange)
            }
            if rounds.isEmpty {
                Text("尚无自动返工记录").font(.caption).foregroundStyle(.secondary)
            }
            ForEach(rounds.keys.sorted(), id: \.self) { number in
                if let targets = rounds[number], let trigger = targets.first {
                    Divider()
                    roundView(trigger, targets: targets)
                }
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .textSelection(.enabled)
        .padding(12)
        .background(Palette.tile, in: RoundedRectangle(cornerRadius: Radius.card))
        .overlay { RoundedRectangle(cornerRadius: Radius.card).strokeBorder(Palette.tileStroke) }
    }

    private func roundView(_ trigger: HealRoundWire, targets: [HealRoundWire]) -> some View {
        let cause = trigger.triggerKind == .checkFailure ? "测试失败" : "审查打回"
        return HStack(alignment: .top, spacing: 9) {
            VStack(spacing: 4) {
                Circle().fill(Color.secondary).frame(width: 6, height: 6)
                Rectangle().fill(Palette.hairline).frame(width: 1)
            }
            .padding(.top, 5)
            VStack(alignment: .leading, spacing: 5) {
                Text("第 \(trigger.round) 轮 · \(cause)").font(.callout.weight(.semibold))
                Text("触发于 \(taskName(trigger.triggerTaskID)) · 第 \(trigger.triggerAttempt) 次尝试")
                Text("启动时 Token \(trigger.tokensUsedSnapshot.formatted())")
                    .help(trigger.createdAt)
                ForEach(targets, id: \.targetTaskID) { target in
                    Label("\(taskName(target.targetTaskID)) → 第 \(target.revisedAttempt) 次尝试", systemImage: "arrow.triangle.branch")
                        .foregroundStyle(.primary)
                        .padding(.top, 3)
                    Text(target.feedbackSummary)
                        .lineLimit(4)
                        .help(target.feedbackSummary)
                }
            }
            .font(.caption)
            .foregroundStyle(.secondary)
        }
        .fixedSize(horizontal: false, vertical: true)
    }
}

struct AutoHealSettingsStrip: View {
    @Binding var model: PipelineEditorModel

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            Toggle("失败自动重试", isOn: Binding(
                get: { (model.autoHeal?.maxRevisions ?? 0) > 0 },
                set: { model.setAutoHealEnabled($0) }
            ))
            .toggleStyle(.switch)
            .font(.callout.weight(.medium))
            if let policy = Binding($model.autoHeal), policy.wrappedValue.maxRevisions > 0 {
                FlowLayout(spacing: 12) {
                    Stepper("最大自动返工轮数  \(policy.wrappedValue.maxRevisions)", value: policy.maxRevisions, in: 1...5)
                    HStack(spacing: 5) {
                        Text("Token 预算上限")
                        TextField("不限", text: $model.tokenLimitText)
                            .textFieldStyle(.roundedBorder)
                            .frame(width: 100)
                            .accessibilityLabel("Token 预算上限")
                    }
                }
                FlowLayout(spacing: 12) {
                    Toggle("测试失败自动修复", isOn: policy.onCheckFailure)
                    Toggle("审查打回自动修复", isOn: policy.onReviewReject)
                }
                .toggleStyle(.checkbox)
            }
        }
        .controlSize(.small)
        .font(.caption)
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(.horizontal, 14)
        .padding(.vertical, 9)
    }
}
