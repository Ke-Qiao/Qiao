import QiaoKit
import SwiftUI

struct PromptInspectorCard: View {
    let task: TaskWire
    let snapshot: SnapshotWire
    @Binding var isExpanded: Bool
    @Binding var showRawPrompt: Bool
    @State private var copiedPrompt = false

    var body: some View {
        let prompt = EffectiveAgentPrompt.build(for: task, in: snapshot)
        let shape = RoundedRectangle(cornerRadius: 10, style: .continuous)

        VStack(alignment: .leading, spacing: 8) {
            SectionLabel("提示词")

            VStack(alignment: .leading, spacing: 0) {
                HStack(spacing: 8) {
                    Button {
                        withAnimation(.snappy(duration: 0.2)) {
                            isExpanded.toggle()
                        }
                    } label: {
                        HStack(spacing: 8) {
                            Image(systemName: "chevron.right")
                                .font(.system(size: 10, weight: .bold))
                                .foregroundStyle(.tertiary)
                                .rotationEffect(.degrees(isExpanded ? 90 : 0))
                            Text(isExpanded ? "收起提示词" : "查看提示词")
                                .font(.callout.weight(.medium))
                                .foregroundStyle(.primary)
                            Text(promptMetaSummary(prompt))
                                .font(.caption)
                                .foregroundStyle(.tertiary)
                                .lineLimit(1)
                            Spacer(minLength: 4)
                        }
                        .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)

                    Button {
                        Platform.copy(prompt.rawPrompt)
                        copiedPrompt = true
                        Task {
                            try? await Task.sleep(for: .seconds(1.5))
                            copiedPrompt = false
                        }
                    } label: {
                        Text(copiedPrompt ? "已复制" : "复制")
                            .font(.caption)
                            .foregroundStyle(copiedPrompt ? .green : .secondary)
                    }
                    .buttonStyle(.plain)
                    .help("复制发送给该 Agent 的完整提示词")
                }
                .padding(.horizontal, 12)
                .padding(.vertical, 10)

                if isExpanded {
                    Divider().opacity(0.6)

                    VStack(alignment: .leading, spacing: 14) {
                        HStack {
                            Picker("格式", selection: $showRawPrompt) {
                                Text("分段").tag(false)
                                Text("完整原文").tag(true)
                            }
                            .pickerStyle(.segmented)
                            .labelsHidden()
                            .controlSize(.small)
                            .frame(width: 130)
                            Spacer()
                        }

                        if showRawPrompt {
                            ScrollView([.vertical, .horizontal]) {
                                Text(prompt.rawPrompt)
                                    .font(.system(size: 11.5, design: .monospaced))
                                    .foregroundStyle(.primary)
                                    .textSelection(.enabled)
                                    .fixedSize(horizontal: false, vertical: true)
                                    .frame(maxWidth: .infinity, alignment: .leading)
                            }
                            .frame(maxHeight: 280)
                            .padding(10)
                            .background(Palette.canvas, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                        } else {
                            promptBlock("角色指令", text: prompt.parsed.coreInstruction)

                            if let req = prompt.parsed.userRequest {
                                promptBlock("用户需求", text: req)
                            }

                            if prompt.parsed.isDispatchPlanner, let hint = prompt.parsed.dispatchRangeHint {
                                promptBlock("动态派发契约", text: hint, mono: true)
                            }

                            if !prompt.upstreamInputs.isEmpty {
                                VStack(alignment: .leading, spacing: 6) {
                                    Text("上游传入上下文 (\(prompt.upstreamInputs.count))")
                                        .font(.caption.weight(.medium))
                                        .foregroundStyle(.secondary)
                                    ForEach(prompt.upstreamInputs) { up in
                                        VStack(alignment: .leading, spacing: 3) {
                                            HStack(spacing: 6) {
                                                RoleGlyph(agent: up.agent, size: 16)
                                                Text("#\(up.taskID) \(RoleStyle.name(up.agent))")
                                                    .font(.caption.weight(.medium))
                                                Spacer()
                                                Text(StatusStyle.of(up.status).label)
                                                    .font(.caption2)
                                                    .foregroundStyle(.tertiary)
                                            }
                                            if let delivered = up.deliveredText {
                                                Text(NodeNaming.plain(delivered))
                                                    .font(.caption)
                                                    .foregroundStyle(.secondary)
                                                    .lineLimit(4)
                                                    .textSelection(.enabled)
                                            } else {
                                                Text("（上游尚未产出结果，领取时将自动注入）")
                                                    .font(.caption)
                                                    .foregroundStyle(.tertiary)
                                            }
                                        }
                                        .padding(8)
                                        .background(Palette.canvas, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
                                    }
                                }
                            }

                            if !prompt.parsed.feedbacks.isEmpty {
                                VStack(alignment: .leading, spacing: 6) {
                                    Text("返工修改意见")
                                        .font(.caption.weight(.medium))
                                        .foregroundStyle(.secondary)
                                    ForEach(prompt.parsed.feedbacks) { entry in
                                        HStack(alignment: .top, spacing: 8) {
                                            RoundedRectangle(cornerRadius: 1)
                                                .fill(Color.orange)
                                                .frame(width: 2)
                                            VStack(alignment: .leading, spacing: 2) {
                                                Text("第 \(entry.attempt) 次尝试后")
                                                    .font(.caption2)
                                                    .foregroundStyle(.tertiary)
                                                Text(entry.feedback)
                                                    .font(.callout)
                                                    .textSelection(.enabled)
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    .padding(12)
                }
            }
            .background(Palette.well, in: shape)
        }
    }

    private func promptBlock(_ label: String, text: String, mono: Bool = false) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            Text(label)
                .font(.caption.weight(.medium))
                .foregroundStyle(.secondary)
            Text(text)
                .font(mono ? .system(size: 11.5, design: .monospaced) : .callout)
                .foregroundStyle(.primary)
                .lineSpacing(2.5)
                .textSelection(.enabled)
                .fixedSize(horizontal: false, vertical: true)
        }
    }

    private func promptMetaSummary(_ prompt: EffectiveAgentPrompt) -> String {
        var tags: [String] = []
        if prompt.parsed.userRequest != nil { tags.append("含需求") }
        if !prompt.upstreamInputs.isEmpty { tags.append("\(prompt.upstreamInputs.count) 项上游") }
        if !prompt.parsed.feedbacks.isEmpty { tags.append("\(prompt.parsed.feedbacks.count) 条批注") }
        return tags.joined(separator: " · ")
    }
}
