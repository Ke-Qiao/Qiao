import AppKit
import SwiftUI
import Testing
import XCTest
@testable import QiaoUI

@Suite("Markdown reports and local Mermaid flowcharts")
struct RealWorldUXFixesTests {
    @Test func allHeadingLevelsAndParagraphsPreserveInlineMarkup() {
        let headings = (1...6).map { String(repeating: "#", count: $0) + " 标题 \($0)" }
        let document = (headings + ["正文含 **加粗** 和 `code`。", "还有[链接](https://example.org)。", "---"])
            .joined(separator: "\r\n")
        let expected = (1...6).map { MarkdownBlock.heading(level: $0, text: "标题 \($0)") }
        #expect(MarkdownDocumentParser.parse(document) == expected + [
            .paragraph("正文含 **加粗** 和 `code`。\n还有[链接](https://example.org)。"), .thematicBreak
        ])
    }

    @Test(arguments: ["swift", "rust", "python", "bash", "json", "markdown", "text", "mermaid"])
    func fenceRetainsLanguageIndentationAndBlankLines(language: String) {
        let source = "\tcall()\n\n    return true  \n"
        let document = "~~~~\(language)\n\(source)\n~~~~\n### 验收"
        #expect(MarkdownDocumentParser.parse(document) == [
            .codeBlock(language: language, code: source), .heading(level: 3, text: "验收")
        ])
    }

    @Test func literalFencesAndUnclosedCodeKeepTheirSource() {
        let code = "```sh\n  echo ok\n```\n~~~\n```` suffix"
        #expect(MarkdownDocumentParser.parse("````md\n" + code + "\n`````") == [.codeBlock(language: "md", code: code)])
        #expect(MarkdownDocumentParser.parse("```\n    unfinished\n") == [.codeBlock(language: nil, code: "    unfinished\n")])
        #expect(MarkdownDocumentParser.parse("```\r\n  a\r\n\tb\r\n```") == [.codeBlock(language: nil, code: "  a\r\n\tb")])
    }

    @Test func listsCanMixOrderedAndUnorderedMarkersAtSeveralDepths() {
        let document = "3. 开始\n   - 第一项\n     7) 下一级\n        继续\n4. 完成\n* * *\n> 引用\n> **第二行**"
        #expect(MarkdownDocumentParser.parse(document) == [
            .orderedList([.init(indent: 0, number: 3, text: "开始")]),
            .unorderedList([.init(indent: 3, number: nil, text: "第一项")]),
            .orderedList([
                .init(indent: 5, number: 7, text: "下一级\n继续"),
                .init(indent: 0, number: 4, text: "完成")
            ]),
            .thematicBreak,
            .blockquote([.paragraph("引用\n**第二行**")])
        ])
    }

    @Test func quotesContainStructuredBlocks() {
        let quote = "> ## 检查\n> 1. 运行\n> > **通过**"
        #expect(MarkdownDocumentParser.parse(quote) == [.blockquote([
            .heading(level: 2, text: "检查"), .orderedList([.init(indent: 0, number: 1, text: "运行")]),
            .blockquote([.paragraph("**通过**")])
        ])])
    }

    @Test func tablesUseDividerAlignmentAndKeepEmptyAndEscapedCells() {
        let markdown = "字段 | 状态 | 数量\n:--- | :---: | ---:\n| **A** | | 3 |\n| A\\|B | `ok` |\n\n尾注"
        #expect(MarkdownDocumentParser.parse(markdown) == [
            .table(headers: ["字段", "状态", "数量"], alignments: [.left, .center, .right],
                   rows: [["**A**", "", "3"], ["A|B", "`ok`", ""]]),
            .paragraph("尾注")
        ])
        #expect(MarkdownDocumentParser.parse("a | b\n--- | invalid") == [.paragraph("a | b\n--- | invalid")])
    }

    @Test func chineseFlowchartRetainsEachNodeAndBothBranchLabels() throws {
        let source = """
        flowchart LR
        A["触发器 Trigger"] --> B("收集输入") --> C[运行]
        C --> D{"验收?"}
        D -- "通过" --> E["发布"]
        D -->|需要修改| B
        """
        let graph = try #require(MermaidFlowchartParser.parse(source))
        #expect(graph.direction == .LR)
        #expect(graph.nodes.map(\.id) == ["A", "B", "C", "D", "E"])
        #expect(graph.nodes.map(\.label) == ["触发器 Trigger", "收集输入", "运行", "验收?", "发布"])
        #expect(graph.edges == [.init(from: "A", to: "B", label: nil), .init(from: "B", to: "C", label: nil),
                                .init(from: "C", to: "D", label: nil), .init(from: "D", to: "E", label: "通过"),
                                .init(from: "D", to: "B", label: "需要修改")])
    }

    @Test(arguments: ["LR", "TD", "TB", "RL"])
    func graphAcceptsDirectionAndLaterNodeDeclarations(direction: String) throws {
        let graph = try #require(MermaidFlowchartParser.parse("graph \(direction); A-->|通过|B; B[\"完成; Done\"]; C"))
        #expect(graph.direction.rawValue == direction)
        #expect(graph.nodes.map(\.label) == ["A", "完成; Done", "C"])
        #expect(graph.edges == [.init(from: "A", to: "B", label: "通过")])
    }

    @Test(arguments: ["sequenceDiagram\nA->>B: Hi", "flowchart TD\nA-->B\nsubgraph A",
                      "graph TD\nA-->B\nstyle B fill:red", "graph RL\nA-->", "graph LR\nA-->A",
                      "graph TD\nA\nB", "flowchart LR\nA---B-->C"])
    func unsupportedDiagramsKeepTheEntireCodeBlock(source: String) {
        #expect(MermaidFlowchartParser.parse(source) == nil)
        #expect(MarkdownDocumentParser.parse("```mermaid\n\(source)\n```") == [.codeBlock(language: "mermaid", code: source)])
    }
}

@MainActor
final class RealWorldUXFixesHostingTests: XCTestCase {
    func testMermaidSegmentsSwitchBetweenPreviewAndLiteralSource() throws {
        let source = "flowchart LR\nA[\"起点\"] -- \"通过\" --> B[终点]"
        let document = "# 流程\n\n```mermaid\n" + source + "\n```\n\n```markdown\n  **保留符号**\n```"
        for scheme in [ColorScheme.light, .dark] {
            let view = NSHostingView(rootView: MarkdownDocumentView(document).frame(width: 300)
                .environment(\.colorScheme, scheme).environment(\.accessibilityEnabled, true))
            view.setFrameSize(view.fittingSize)
            view.layoutSubtreeIfNeeded()
            let preview = accessibleText(view)
            for label in ["Mermaid 流程图", "起点", "通过", "终点", "MARKDOWN", "  **保留符号**"] {
                XCTAssertTrue(preview.contains(label), "Missing \(label) from \(preview)")
            }
            XCTAssertFalse(preview.contains("flowchart LR"))
            let control = try XCTUnwrap(segmentedControl(view))
            XCTAssertEqual((0..<control.segmentCount).map { control.label(forSegment: $0) }, ["流程图", "源码"])
            control.selectedSegment = 1
            XCTAssertTrue(control.sendAction(control.action, to: control.target))
            view.layoutSubtreeIfNeeded()
            XCTAssertTrue(accessibleText(view).contains(source))
            control.selectedSegment = 0
            XCTAssertTrue(control.sendAction(control.action, to: control.target))
            view.layoutSubtreeIfNeeded()
            XCTAssertFalse(accessibleText(view).contains("flowchart LR"))
        }
    }

    private func segmentedControl(_ view: NSView) -> NSSegmentedControl? {
        if let control = view as? NSSegmentedControl { return control }
        return view.subviews.lazy.compactMap { self.segmentedControl($0) }.first
    }

    private func accessibleText(_ element: AnyObject) -> String {
        let object = element as? NSObject
        let value = object?.responds(to: NSSelectorFromString("accessibilityValue")) == true
            ? object?.value(forKey: "accessibilityValue") as? String : nil
        let labels = [element.accessibilityLabel?(), element.accessibilityTitle?(), value].compactMap { $0 }
        let children = (element.accessibilityChildren?() ?? []).map { accessibleText($0 as AnyObject) }
        return (labels + children).joined(separator: "\n")
    }
}
