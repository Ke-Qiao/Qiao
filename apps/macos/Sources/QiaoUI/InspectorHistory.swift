import QiaoKit
import SwiftUI

extension WorkbenchStore {
    func answeredQuestions(for taskID: Int64) -> [TaskQuestionCardWire] {
        runQuestions.filter { $0.taskID == taskID && ($0.status == "answered" || $0.status == "skipped") }
    }
}

struct InspectorHistorySection: View {
    let store: WorkbenchStore
    let task: TaskWire

    var body: some View {
        let attempts = store.taskAttempts[task.id] ?? []
        if attempts.isEmpty {
            Text("正在读取尝试记录…")
                .font(.callout)
                .foregroundStyle(.secondary)
        } else {
            VStack(alignment: .leading, spacing: 0) {
                ForEach(Array(attempts.reversed().enumerated()), id: \.element.number) { index, attempt in
                    let verdict = task.role == "review" ? store.reviewVerdicts.first { $0.taskID == task.id && $0.attempt == attempt.number } : nil
                    AttemptRow(task: task, attempt: attempt, isLast: index == attempts.count - 1, verdict: verdict)
                }
            }
        }
    }
}

struct AttemptRow: View {
    let task: TaskWire
    let attempt: AttemptWire
    let isLast: Bool
    var verdict: ReviewVerdictWire? = nil

    var body: some View {
        let style = StatusStyle.of(attempt.status)
        let parsed = ParsedTaskResult.parse(raw: attempt.result, agent: task.agent, status: attempt.status, role: task.role)
        HStack(alignment: .top, spacing: 12) {
            VStack(spacing: 0) {
                StatusGlyph(status: attempt.status, size: 14)
                    .padding(.top, 1)
                Rectangle()
                    .fill(isLast ? Color.clear : Palette.hairline)
                    .frame(width: 1)
                    .frame(maxHeight: .infinity)
                    .padding(.top, 4)
            }
            VStack(alignment: .leading, spacing: 5) {
                HStack(spacing: 6) {
                    Text("第 \(attempt.number) 次")
                        .font(.callout.weight(.semibold))
                    Text(style.label)
                        .font(.caption)
                        .foregroundStyle(style.tint)
                    AttemptDurationLabel(attempt: attempt)
                }
                if let model = attempt.requestedModel {
                    Label(model, systemImage: "cpu")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                        .labelStyle(CompactLabelStyle())
                } else if attempt.modelSelected == true {
                    Label("CLI 默认模型", systemImage: "cpu")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                        .labelStyle(CompactLabelStyle())
                }
                if let usage = attempt.usage, usage.hasAnyReportedField {
                    Label(UsageFormatter.attemptSummary(usage), systemImage: "chart.bar.xaxis")
                        .font(.system(size: 11, design: .monospaced))
                        .foregroundStyle(.secondary)
                        .labelStyle(CompactLabelStyle())
                        .help(UsageFormatter.cacheBreakdownTooltip(usage))
                }
                if let verdict {
                    ReviewVerdictView(record: verdict)
                } else if case .gitChange(let change) = parsed {
                    CommitChip(commit: change.commit)
                } else if let brief = parsed.briefSummary {
                    Text(NodeNaming.humanize(brief))
                        .font(.callout)
                        .foregroundStyle(.secondary)
                        .lineLimit(3)
                        .textSelection(.enabled)
                }
                if let process = attempt.nativeProcess {
                    NativeLaunchDetails(process: process)
                }
            }
            .padding(.bottom, 20)
            Spacer(minLength: 0)
        }
        .fixedSize(horizontal: false, vertical: true)
    }
}
