import Testing
@testable import QiaoUI

struct ReportPresentationTests {
    @Test func plainSummaryAndCompleteTechnicalDetailsStaySeparate() {
        let report = ReportPresentation(markdown: """
        ## 人话总结
        首页现在可以打印。
        ```md
        ## 专业技术报告
        ```

        ## 专业技术报告
        - 修改 print.css。
        - 已执行样式检查。

        ### 未验证
        实体打印机。
        """.replacingOccurrences(of: "\n", with: "\r\n"))
        #expect(report.hasSections)
        #expect(report.plainSummary == "首页现在可以打印。\n```md\n## 专业技术报告\n```")
        #expect(report.technicalReport == "- 修改 print.css。\n- 已执行样式检查。\n\n### 未验证\n实体打印机。")
        #expect(report.geminiPrompt.hasSuffix(report.technicalReport))
        #expect(report.geminiPrompt.contains("怎样自己验收"))
        #expect(!report.geminiPrompt.contains("首页现在可以打印"))
    }

    @Test(arguments: ["旧版完整报告", "## 人话总结\n只有一段", "## 人话总结\n\n## 专业技术报告\n正文"])
    func incompleteOrOlderReportCanStillBeReadAndCopied(markdown: String) {
        let report = ReportPresentation(markdown: markdown)
        #expect(!report.hasSections)
        #expect(report.plainSummary == markdown)
        #expect(report.technicalReport == markdown)
        #expect(report.geminiPrompt.hasSuffix(markdown))
    }

    @Test func aHeadingInAnIndentedExampleDoesNotEndTheSummary() {
        let report = ReportPresentation(markdown: "## 人话总结\n示例：\n\n    ## 专业技术报告\n\n## 专业技术报告\n详细结果")
        #expect(report.plainSummary.contains("    ## 专业技术报告"))
        #expect(report.technicalReport == "详细结果")
    }
}
