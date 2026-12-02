import AppKit
import Testing
@testable import QiaoKit
@testable import QiaoUI

@MainActor
@Suite("Flow canvas sizing and branch alignment")
struct Phase2FlowTests {
    @Test func compactTilesRespondToRoomPerStage() {
        let roomy = FlowCanvasMetrics(viewportWidth: 1600, stages: 4, hasProject: true, fit: true)
        let compact = FlowCanvasMetrics(viewportWidth: 970, stages: 4, hasProject: true, fit: true)
        #expect(!roomy.isCompact && roomy.tileWidth == 240 && roomy.scale == 1)
        #expect(compact.isCompact && (152...164).contains(compact.tileWidth) && compact.scale == 1)
        let noBookends = FlowCanvasMetrics(viewportWidth: 970, stages: 4, hasProject: false, fit: true)
        #expect(!noBookends.isCompact)
        #expect(noBookends.graphWidth == 4 * noBookends.tileWidth + 3 * noBookends.columnGap)
    }

    @Test(arguments: [CGFloat(360), 420, 520, 550, 790])
    func fitKeepsBothBookendsInsideThePane(viewport: CGFloat) {
        let fit = FlowCanvasMetrics(viewportWidth: viewport, stages: 4, hasProject: true, fit: true)
        let full = FlowCanvasMetrics(viewportWidth: viewport, stages: 4, hasProject: true, fit: false)
        let contentWidth = viewport - 2 * FlowCanvasMetrics.inset
        #expect(fit.graphWidth == fit.pierWidth + 4 * fit.tileWidth + fit.gateWidth + 5 * fit.columnGap)
        #expect(fit.tileWidth < full.tileWidth && full.tileWidth == 152)
        #expect(fit.scale > 0 && fit.scale <= 1)
        #expect(fit.scale * fit.graphWidth <= contentWidth + 0.001)
        #expect(full.graphWidth > contentWidth && full.scale == 1)
    }

    @Test(arguments: [CGFloat(420), 460, 500, 550])
    func labelsRemainReadableInAnInspectorPane(viewport: CGFloat) {
        let fit = FlowCanvasMetrics(viewportWidth: viewport, stages: 4, hasProject: true, fit: true)
        #expect(fit.tileWidth >= 72 && fit.tileWidth < 104)
        #expect(Typo.Size.caption * fit.scale >= 9.5)
        #expect(Typo.Size.callout * fit.scale >= 10.5)
        let font = NSFont.monospacedSystemFont(ofSize: Typo.Size.caption, weight: .regular)
        let shortCommit = ("6328d4c" as NSString).size(withAttributes: [.font: font])
        #expect(shortCommit.width <= fit.pierWidth - 2 * Space.xs)
    }

    @Test func emptyGraphHasAFiniteSizeAtStartup() {
        let empty = FlowCanvasMetrics(viewportWidth: 0, stages: 0, hasProject: false, fit: true)
        #expect(empty.graphWidth == 0 && empty.scale == 1)
    }

    @Test(arguments: [1, 2, 3, 4])
    func branchCentersAreSymmetricAroundTheRowMidpoint(count: Int) {
        let branches = FlowBranchLayout()
        let tallest: CGFloat = 118
        let height = CGFloat(count) * tallest + CGFloat(count - 1) * branches.spacing
        for index in 0..<count {
            let a = branches.centerY(index: index, slotHeight: tallest)
            let b = branches.centerY(index: count - 1 - index, slotHeight: tallest)
            #expect((a + b) / 2 == height / 2)
        }
    }
}
