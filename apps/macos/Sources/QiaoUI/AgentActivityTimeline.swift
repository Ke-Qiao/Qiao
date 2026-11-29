import QiaoKit
import SwiftUI

/// Compact live/recorded native coding agent activity timeline (`turn`, `tool`, `message` events).
struct AgentActivityTimeline: View {
    let stream: TaskActivityStreamState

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

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack(spacing: 6) {
                SectionLabel("实时动态（第 \(stream.attempt) 次尝试）")
                Spacer()
                if let usage = stream.usage, usage.hasAnyReportedField {
                    Text(UsageFormatter.attemptSummary(usage))
                        .font(.system(size: 10.5, design: .monospaced))
                        .foregroundStyle(.secondary)
                        .help(UsageFormatter.cacheBreakdownTooltip(usage))
                }
            }

            if stream.events.isEmpty {
                Text("等待代理上报回合动态…")
                    .font(.caption)
                    .foregroundStyle(.tertiary)
                    .padding(.vertical, 4)
            } else {
                VStack(alignment: .leading, spacing: 5) {
                    ForEach(stream.events.suffix(12)) { event in
                        let mapped = Self.mapKind(event.kind)
                        HStack(spacing: 8) {
                            Text(TimeFormat.date(event.timestamp).map(TimeFormat.clock) ?? "")
                                .font(.system(size: 10.5, design: .monospaced))
                                .foregroundStyle(.tertiary)
                                .frame(width: 52, alignment: .leading)

                            Image(systemName: mapped.symbol)
                                .font(.system(size: 10.5, weight: .medium))
                                .foregroundStyle(mapped.tint)
                                .frame(width: 14)

                            Text(mapped.label)
                                .font(.system(size: 12))
                                .foregroundStyle(event.kind == "turn_failed" ? .red : .primary)

                            Spacer(minLength: 0)
                        }
                        .help(mapped.isUnknown ? "原始类型：\(event.kind)" : event.kind)
                    }

                    if stream.events.count > 12 {
                        Text("仅展示最近 12 条（已接收 \(stream.events.count) 条）")
                            .font(.caption2)
                            .foregroundStyle(.tertiary)
                    }
                    if stream.truncated {
                        Text("超过 512 条，后续动态已省略。")
                            .font(.caption2)
                            .foregroundStyle(.secondary)
                    }
                }
                .padding(10)
                .background(Palette.well, in: RoundedRectangle(cornerRadius: 9, style: .continuous))
            }
        }
    }
}
