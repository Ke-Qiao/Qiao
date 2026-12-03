import AppKit
import Testing
@testable import QiaoKit
@testable import QiaoUI

@MainActor
@Suite("Flow canvas sizing and branch alignment", .serialized)
struct Phase2FlowTests {
    @Test(arguments: [CGFloat(224), 256, 320])
    func defaultWindowKeepsRegularCardsAcrossSidebarWidths(sidebar: CGFloat) {
        let viewport = 1320 - sidebar - 1
        let metrics = FlowCanvasMetrics(viewportWidth: viewport, stages: 4, hasProject: true, fit: true)
        #expect(!metrics.isCompact)
        #expect(metrics.tileWidth > 168)
        #expect(metrics.scale == 1 && !metrics.showsZoomControl)
        #expect(metrics.graphWidth + 2 * FlowCanvasMetrics.inset <= viewport)
    }

    @Test func wideAndProjectlessGraphsUseTheirAvailableRoom() {
        let roomy = FlowCanvasMetrics(viewportWidth: 1600, stages: 4, hasProject: true, fit: true)
        #expect(!roomy.isCompact && roomy.tileWidth == 240 && roomy.scale == 1)
        #expect(!roomy.showsZoomControl)
        let noBookends = FlowCanvasMetrics(viewportWidth: 970, stages: 4, hasProject: false, fit: true)
        #expect(!noBookends.isCompact && !noBookends.showsZoomControl)
        #expect(noBookends.pierWidth == 0 && noBookends.gateWidth == 0)
        #expect(noBookends.graphWidth == 4 * noBookends.tileWidth + 3 * noBookends.columnGap)
    }

    @Test(arguments: [CGFloat(360), 420, 520, 550, 790, 927])
    func narrowPaneScalesTheIntactGraphInFitAndScrollsAtActualSize(viewport: CGFloat) {
        let fit = FlowCanvasMetrics(viewportWidth: viewport, stages: 4, hasProject: true, fit: true)
        let full = FlowCanvasMetrics(viewportWidth: viewport, stages: 4, hasProject: true, fit: false)
        let contentWidth = viewport - 2 * FlowCanvasMetrics.inset
        #expect(fit.isCompact && full.isCompact)
        #expect(fit.showsZoomControl && full.showsZoomControl)
        #expect(fit.tileWidth == 152 && full.tileWidth == fit.tileWidth)
        #expect(fit.columnGap == 20 && full.columnGap == fit.columnGap)
        #expect(fit.pierWidth == 76 && full.pierWidth == fit.pierWidth)
        #expect(fit.gateWidth == 112 && full.gateWidth == fit.gateWidth)
        #expect(fit.graphWidth == fit.pierWidth + 4 * fit.tileWidth + fit.gateWidth + 5 * fit.columnGap)
        #expect(fit.graphWidth == full.graphWidth)
        #expect(fit.scale > 0 && fit.scale < 1)
        #expect(abs(fit.scale * fit.graphWidth - contentWidth) < 0.001)
        #expect(full.graphWidth > contentWidth && full.scale == 1)
    }

    @Test(arguments: [CGFloat(928), 970, 992])
    func compactCardsThatFitAtActualSizeHideZoom(viewport: CGFloat) async {
        let fit = FlowCanvasMetrics(viewportWidth: viewport, stages: 4, hasProject: true, fit: true)
        let full = FlowCanvasMetrics(viewportWidth: viewport, stages: 4, hasProject: true, fit: false)
        #expect(fit.isCompact && (152...168).contains(fit.tileWidth))
        #expect(fit.graphWidth + 2 * FlowCanvasMetrics.inset <= viewport)
        #expect(fit.scale == 1 && !fit.showsZoomControl)
        #expect(full.scale == 1 && !full.showsZoomControl)
        let font = NSFont.monospacedSystemFont(ofSize: Typo.Size.caption, weight: .regular)
        let shortCommit = ("6328d4c" as NSString).size(withAttributes: [.font: font])
        #expect(shortCommit.width <= fit.pierWidth - 2 * Space.s)
    }

    @Test func emptyGraphHasAFiniteSizeAtStartup() {
        let empty = FlowCanvasMetrics(viewportWidth: 0, stages: 0, hasProject: false, fit: true)
        #expect(empty.graphWidth == 0 && empty.scale == 1 && !empty.showsZoomControl)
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
