import QiaoKit
import SwiftUI

/// Compact live/recorded native coding agent activity timeline (`turn`, `tool`, `message` events).
struct AgentActivityTimeline: View {
    let stream: TaskActivityStreamState
    var attempt: AttemptWire?
    let developerMode: Bool
    @State private var expanded = false

    struct MappedActivityItem {
        let label: String
        let symbol: String
        let tint: Color
        let isUnknown: Bool
    }

    static func mapKind(_ kind: String) -> MappedActivityItem {
        switch kind {
        case "turn_started":
            return MappedActivityItem(label: "开始一轮", symbol: "play.circle", tint: .accentColor, isUnknown: false)
        case "tool_started":
            return MappedActivityItem(label: "调用工具", symbol: "hammer", tint: .secondary, isUnknown: false)
        case "tool_completed":
            return MappedActivityItem(label: "工具执行完成", symbol: "checkmark.circle", tint: .secondary, isUnknown: false)
        case "message":
            return MappedActivityItem(label: "输出消息", symbol: "text.bubble", tint: .primary, isUnknown: false)
        case "turn_completed":
            return MappedActivityItem(label: "本轮结束", symbol: "checkmark.circle.fill", tint: .green, isUnknown: false)
        case "turn_failed":
            return MappedActivityItem(label: "本轮失败", symbol: "xmark.circle.fill", tint: .red, isUnknown: false)
        default:
            return MappedActivityItem(label: "其他事件", symbol: "circle.dotted", tint: .secondary, isUnknown: true)
        }
    }

    static func summary(for event: AgentActivityEventWire) -> String {
        let label = mapKind(event.kind).label
        guard event.kind == "tool_started" || event.kind == "tool_completed" else { return label }
        return ([label] + [event.toolName, event.detail].compactMap { $0 }.filter { !$0.isEmpty }).joined(separator: " · ")
    }

    var body: some View {
        let events = developerMode ? stream.events : FriendlyActivityCopy.condenseForStandardMode(stream.events)
        VStack(alignment: .leading, spacing: Space.s) {
            HStack(spacing: 6) {
                SectionLabel("实时动态（第 \(stream.attempt) 次尝试）")
                if let attempt { AttemptDurationLabel(attempt: attempt) }
                Spacer()
                if let usage = stream.usage, usage.hasAnyReportedField {
                    Text(UsageFormatter.attemptSummary(usage))
                        .font(Typo.mono)
                        .foregroundStyle(.secondary)
                        .help(UsageFormatter.cacheBreakdownTooltip(usage))
                }
            }

            if events.isEmpty {
                Text(developerMode ? "等待代理上报回合动态…" : "正在等待助手的第一条进度…")
                    .font(.caption)
                    .foregroundStyle(.tertiary)
                    .padding(.vertical, 4)
            } else {
                LazyVStack(alignment: .leading, spacing: 5) {
                    ForEach(expanded ? events[...] : events.suffix(12)) { event in
                        let mapped = Self.mapKind(event.kind)
                        let summary = developerMode ? Self.summary(for: event) : FriendlyActivityCopy.summary(for: event)
                        HStack(spacing: Space.s) {
                            Text(TimeFormat.date(event.timestamp).map(TimeFormat.clock) ?? "")
                                .font(Typo.mono)
                                .foregroundStyle(.secondary)
                                .lineLimit(1)
                                .fixedSize()

                            Image(systemName: mapped.symbol)
                                .font(.system(size: 11, weight: .medium))
                                .foregroundStyle(mapped.tint)
                                .frame(width: 14)

                            Text(summary)
                                .font(Typo.callout)
                                .foregroundStyle(event.kind == "turn_failed" ? .red : .primary)
                                .lineLimit(expanded ? nil : 1)

                            Spacer(minLength: 0)
                        }
                        .help(developerMode && mapped.isUnknown ? "原始类型：\(event.kind)" : summary)
                    }

                    if events.count > 12 {
                        Button(expanded ? "收起到最近 12 条" : "展开全部 \(events.count) 条") { expanded.toggle() }
                            .buttonStyle(.link)
                            .font(.caption2)
                    }
                    if stream.truncated {
                        Text(developerMode ? "超过 512 条，后续动态已省略。" : "记录较长，仅显示开头和最近的进度。")
                            .font(.caption2)
                            .foregroundStyle(.secondary)
                    }
                }
                .padding(Space.m)
                .background(Palette.well, in: RoundedRectangle(cornerRadius: Radius.card, style: .continuous))
            }
        }
    }
}

struct AttemptDurationLabel: View {
    let attempt: AttemptWire

    var body: some View {
        if let duration = attempt.duration {
            durationText(duration)
        } else if attempt.status == "claimed", let start = attempt.startedAtMs, start >= 0, attempt.endedAtMs == nil {
            TimelineView(.periodic(from: .now, by: 1)) { tick in
                let elapsed = tick.date.timeIntervalSince1970 - Double(start) / 1000
                if elapsed >= 0 { durationText(.seconds(elapsed)) }
            }
        }
    }

    private func durationText(_ duration: Duration) -> some View {
        let units: Set<Duration.UnitsFormatStyle.Unit> = duration < .seconds(1) ? [.milliseconds] : [.hours, .minutes, .seconds]
        return Text("耗时 \(duration.formatted(.units(allowed: units, width: .abbreviated)))")
            .font(.caption.monospacedDigit())
            .foregroundStyle(.secondary)
    }
}
