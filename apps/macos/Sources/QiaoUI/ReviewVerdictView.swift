import QiaoKit
import SwiftUI

struct ReviewVerdictPill: View {
    let record: ReviewVerdictWire

    var title: String {
        switch record.verdict {
        case .approve: "✓ 审查通过"
        case .changesRequested: "↺ 请求修改 (\(record.findings.count))"
        }
    }

    var body: some View {
        let tint: Color = record.verdict == .approve ? .green : .orange
        Text(title)
            .font(.caption.weight(.semibold))
            .foregroundStyle(tint)
            .padding(.horizontal, 8)
            .padding(.vertical, 2)
            .background(tint.opacity(0.12), in: Capsule())
    }
}

struct ReviewVerdictView: View {
    let record: ReviewVerdictWire

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack {
                ReviewVerdictPill(record: record)
                Spacer()
                Text("第 \(record.attempt) 次审查").font(.caption).foregroundStyle(.secondary)
            }
            Text(record.summary).font(.callout)
            ForEach(record.findings.indices, id: \.self) { index in
                Divider()
                findingRow(record.findings[index])
            }
        }
        .textSelection(.enabled)
        .fixedSize(horizontal: false, vertical: true)
        .padding(12)
        .background(Palette.tile, in: RoundedRectangle(cornerRadius: Radius.card))
        .overlay { RoundedRectangle(cornerRadius: Radius.card).strokeBorder(Palette.tileStroke) }
    }

    private func findingRow(_ finding: ReviewFindingWire) -> some View {
        VStack(alignment: .leading, spacing: 5) {
            HStack(spacing: 6) {
                Text(finding.severity.title)
                    .font(.caption.weight(.semibold))
                    .foregroundStyle(finding.severity.tint)
                if let target = finding.targetNode {
                    Label(target, systemImage: "arrow.triangle.branch")
                        .font(.caption.monospaced())
                        .foregroundStyle(.secondary)
                        .padding(.horizontal, 6)
                        .padding(.vertical, 2)
                        .background(Palette.well, in: Capsule())
                }
            }
            Text("\(finding.file):\(String(finding.line))")
                .font(.caption.monospaced())
                .padding(.horizontal, 5)
                .padding(.vertical, 2)
                .background(Palette.well, in: RoundedRectangle(cornerRadius: Radius.control))
            Text(finding.comment).font(.callout)
        }
    }
}

private extension ReviewSeverityWire {
    var title: String {
        switch self {
        case .critical: "严重"
        case .major: "主要"
        case .minor: "次要"
        }
    }

    var tint: Color {
        switch self {
        case .critical: .red
        case .major: .orange
        case .minor: .gray
        }
    }
}
