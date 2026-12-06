import Foundation
import SwiftUI

struct ReportPresentation {
    let markdown: String
    let plainSummary: String
    let technicalReport: String
    let hasSections: Bool

    init(markdown: String) {
        self.markdown = markdown
        let lines = markdown.replacingOccurrences(of: "\r\n", with: "\n").components(separatedBy: .newlines)
        var plain: Int?
        var technical: Int?
        var fence: Substring?
        for (index, line) in lines.enumerated() {
            let indent = line.prefix { $0 == " " }
            // Indented code blocks can quote the same headings as the report.
            guard indent.count < 4, !line.dropFirst(indent.count).hasPrefix("\t") else { continue }
            let label = line.trimmingCharacters(in: .whitespaces)
            if let marker = fence {
                if label.count >= marker.count && label.allSatisfy({ $0 == marker.first }) { fence = nil }
                continue
            }
            if let first = label.first, first == "`" || first == "~" {
                let marker = label.prefix { $0 == first }
                if marker.count >= 3 { fence = marker }
            } else if label == "## 人话总结", plain == nil {
                plain = index
            } else if label == "## 专业技术报告", plain != nil {
                technical = index
                break
            }
        }
        if let plain, let technical {
            let summary = lines[(plain + 1)..<technical].joined(separator: "\n").trimmingCharacters(in: .whitespacesAndNewlines)
            let details = lines[(technical + 1)...].joined(separator: "\n").trimmingCharacters(in: .whitespacesAndNewlines)
            if !summary.isEmpty && !details.isEmpty {
                plainSummary = summary
                technicalReport = details
                hasSections = true
                return
            }
        }
        plainSummary = markdown
        technicalReport = markdown
        hasSections = false
    }

    var geminiPrompt: String {
        "请用简明中文向没有编程经验的人解读下面的报告。说明我会看到哪些变化、怎样自己验收，以及还有哪些事情没有验证。\n\n" + technicalReport
    }
}

struct ReportCard: View {
    let report: ReportPresentation
    let ui: UIState
    var readerActions = false
    var showsGeminiAction = true
    @State private var showTechnical = false

    var body: some View {
        VStack(alignment: .leading, spacing: Space.m) {
            if readerActions {
                MarkdownResultHeader(title: "交付报告", markdown: report.markdown, ui: ui)
            } else {
                SectionLabel("交付报告")
            }
            if report.hasSections {
                Picker("报告内容", selection: $showTechnical) {
                    Text("人话总结").tag(false)
                    Text("专业报告").tag(true)
                }
                .pickerStyle(.segmented)
                .labelsHidden()
            }
            MarkdownDocumentView(showTechnical ? report.technicalReport : report.plainSummary)
            if !readerActions && showsGeminiAction {
                Button {
                    ui.copy(report.geminiPrompt)
                } label: {
                    Label("复制给 Gemini 解读", systemImage: "doc.on.doc")
                }
                .buttonStyle(.borderedProminent)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(Space.m)
        .tileSurface(cornerRadius: Radius.card)
    }
}
