import QiaoKit
import SwiftUI

enum ROIMetric: String, CaseIterable, Identifiable {
    case firstPass = "首次通过率", revisions = "平均返工", duration = "工作时长中位数", tokens = "Token 用量"
    var id: Self { self }

    func value(_ group: ROIAnalyticsWire.Group) -> Double {
        switch self {
        case .firstPass: group.firstPassRate
        case .revisions: group.avgRevisionsPerTask
        case .duration: Double(group.medianActiveMs)
        case .tokens: Double(group.totalInputTokens) + Double(group.totalOutputTokens)
        }
    }

    func label(_ group: ROIAnalyticsWire.Group) -> String {
        switch self {
        case .firstPass: group.firstPassRate.formatted(.percent.precision(.fractionLength(0...1)))
        case .revisions: group.avgRevisionsPerTask.formatted(.number.precision(.fractionLength(0...2))) + " 次"
        case .duration: FlightPlot.time(Double(group.medianActiveMs))
        case .tokens: value(group).formatted(.number.precision(.fractionLength(0)))
        }
    }

    func scale(for groups: [ROIAnalyticsWire.Group]) -> Double {
        self == .firstPass ? 1 : max(1, groups.map(value).max() ?? 0)
    }
}

struct ROIDashboardView: View {
    let store: WorkbenchStore
    let project: String
    @Environment(\.dismiss) private var dismiss
    @State private var report: ROIAnalyticsWire?
    @State private var error: String?
    @State private var metric = ROIMetric.firstPass
    @State private var refresh = 0

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack {
                Label("项目 ROI", systemImage: "chart.bar.xaxis").font(.title2.bold())
                Spacer()
                Button("刷新") { refresh += 1 }
                Button("关闭") { dismiss() }.keyboardShortcut(.cancelAction)
            }
            Text(project.abbreviatingHome).font(.callout).foregroundStyle(.secondary)
            if let report {
                HStack {
                    card("运行", report.summary.totalRuns.formatted())
                    card("已批准", report.summary.approvedRuns.formatted())
                    card("失败", report.summary.failedRuns.formatted())
                    card("返工", report.summary.totalRevisions.formatted())
                }
                if report.groups.isEmpty {
                    ContentUnavailableView("运行库中暂无该项目的尝试记录", systemImage: "chart.bar")
                } else {
                    Picker("比较指标", selection: $metric) {
                        ForEach(ROIMetric.allCases) { Text($0.rawValue).tag($0) }
                    }.pickerStyle(.segmented).labelsHidden()
                    let scale = metric.scale(for: report.groups)
                    ScrollView {
                        LazyVStack(alignment: .leading, spacing: 8) {
                            ForEach(report.groups.sorted { metric.value($0) > metric.value($1) }) { group in
                                groupRow(group, scale: scale)
                            }
                        }
                    }
                }
                if report.skipped > 0 || report.truncated {
                    Text("跳过 \(report.skipped) 项\(report.truncated ? " · 已达扫描上限" : "")")
                        .font(.caption).foregroundStyle(.secondary)
                }
                Text("运行库 · \(report.library.abbreviatingHome)").font(.caption).foregroundStyle(.secondary)
            } else if let error {
                Text(error).foregroundStyle(.red).textSelection(.enabled)
            } else {
                ProgressView("正在汇总项目运行…")
            }
            Spacer(minLength: 0)
        }
        .padding(20).frame(minWidth: 580, idealWidth: 680, minHeight: 420, idealHeight: 530)
        .background(Palette.canvas)
        .task(id: refresh) {
            do {
                let result = try await store.projectAnalytics(project)
                try Task.checkCancellation()
                guard let result else { dismiss(); return }
                report = result
                error = nil
            } catch {
                if !Task.isCancelled { report = nil; self.error = error.localizedDescription }
            }
        }
    }

    private func card(_ title: String, _ value: String) -> some View {
        VStack(alignment: .leading, spacing: 5) {
            Text(title).font(.caption).foregroundStyle(.secondary)
            Text(value).font(.title3.weight(.semibold)).monospacedDigit()
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(12).background(Palette.tile, in: RoundedRectangle(cornerRadius: Radius.card))
    }

    private func groupRow(_ group: ROIAnalyticsWire.Group, scale: Double) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack {
                RoleGlyph(agent: group.agent, size: 19)
                Text(RoleStyle.name(group.agent)).bold()
                Text(group.model ?? "模型未记录")
                Text(group.reasoningEffort ?? "深度未记录").foregroundStyle(.secondary)
                Spacer()
                Text(metric.label(group)).bold().monospacedDigit()
            }
            ProgressView(value: min(scale, max(0, metric.value(group))), total: scale)
                .tint(RoleStyle.tint(group.agent)).accessibilityLabel(metric.rawValue)
            Text("\(group.attempts) 次尝试 · 首次通过 \(ROIMetric.firstPass.label(group)) · 平均返工 \(ROIMetric.revisions.label(group)) · 工作中位数 \(ROIMetric.duration.label(group))")
            Text("输入 \(group.totalInputTokens.formatted()) · 输出 \(group.totalOutputTokens.formatted()) · 缓存读取 \(group.cacheReadTokens.formatted()) tokens")
                .foregroundStyle(.secondary)
        }
        .font(.caption).padding(12)
        .background(Palette.tile, in: RoundedRectangle(cornerRadius: Radius.card))
    }
}
