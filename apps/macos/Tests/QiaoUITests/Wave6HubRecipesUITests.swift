import CoreImage
import CoreImage.CIFilterBuiltins
import Foundation
import SwiftUI
import Testing
@testable import QiaoKit
@testable import QiaoUI

@MainActor
@Suite("Wave 6 pairing, gallery and menu bar")
struct Wave6HubRecipesUITests {
    private static let invitation = "qiao-pair://v1?addr=build.local:7443&pin=sha256:" + String(repeating: "a", count: 64)
        + "&token=qenroll_" + String(repeating: "b", count: 64)

    @Test func pairingQRCodeIncludesTheFullSizeSymbolAndWhiteQuietZone() throws {
        #expect(PairingQRCode.image(for: "") == nil)
        let generator = CIFilter.qrCodeGenerator()
        generator.correctionLevel = "M"
        generator.message = Data(Self.invitation.utf8)
        let reference = try #require(generator.outputImage)
        let image = try #require(PairingQRCode.image(for: Self.invitation))
        #expect(image.extent == reference.extent.insetBy(dx: -4, dy: -4))
        #expect(image.extent.width == image.extent.height)
        #expect(image.extent.width > (try #require(PairingQRCode.image(for: "short"))).extent.width)
    }

    @Test(.enabled(if: hasImageRenderer, "Optical decoding needs a working Core Image renderer"))
    func pairingQRCodeScansBackToTheExactInvitation() throws {
        let image = try #require(PairingQRCode.image(for: Self.invitation))
        let detector = try #require(CIDetector(ofType: CIDetectorTypeQRCode,
            context: nil, options: [CIDetectorAccuracy: CIDetectorAccuracyHigh]))
        let enlarged = image.transformed(by: .init(scaleX: 8, y: 8))
        let scan = detector.features(in: enlarged).compactMap { ($0 as? CIQRCodeFeature)?.messageString }
        #expect(scan == [Self.invitation])
    }

    @Test func recipeShortcutPrefillsInlineDraftAndPreservesPlacementWhileEditing() throws {
        let recipe = try JSONDecoder().decode(RecipeWire.self, from: Data(#"""
        {"id":"repo-gate","name":"Checks","source":"repo","tags":["ci"],"description":"Verify the change",
         "recommended_check":["make","all checks"],"pipeline":{"worker_pool":"auto","nodes":[
         {"id":"prep","agent":"codex","instruction":"Prepare"},
         {"id":"linux","needs":["prep"],"agent":"codex","instruction":"Check","runs_on":{"os":"linux","labels":["docker"]},
          "redispatch_policy":"require_verified_stop"},
         {"id":"win","needs":["prep"],"agent":"codex","instruction":"Check","runs_on":{"os":"windows"}},
         {"id":"review","needs":["linux","win"],"agent":"agy-cli","instruction":"Report"}]}}
        """#.utf8))
        let ui = UIState()
        ui.openRecipe(recipe, project: "/repository")
        #expect(ui.isPresentingComposer && ui.prefilledOrchestrationMode == "custom" && ui.prefilledProjectPath == "/repository")
        #expect(ui.prefilledRequest.isEmpty && ui.prefilledCheck == ["make", "all checks"])
        #expect(ui.prefilledCheckMode == .auto)
        var editor = PipelineEditorModel(pipeline: try #require(ui.prefilledPipeline))
        #expect(editor.toPipelineWire() == recipe.pipeline)
        let columns = PipelineDraftAnalyzer.previewLayout(for: recipe.pipeline).columns.map { $0.compactMap(\.taskID) }
        #expect(columns == [[1], [2, 3], [4]])
        editor.workerPool = .localOnly
        editor.nodes[1].id = "container"
        editor.nodes[2].runsOn = PlacementWire(node: "local")
        let updated = editor.toPipelineWire()
        #expect(updated.nodes[3].needs == ["container", "win"] && updated.workerPool == .localOnly)
        #expect(updated.nodes[1].runsOn == PlacementWire(os: .linux, labels: ["docker"]))
        #expect(updated.nodes[1].redispatchPolicy == .requireVerifiedStop && updated.nodes[2].runsOn?.node == "local")
        ui.openComposer(forProjectPath: "/my-draft", initialRequest: "Keep this goal")
        ui.openRecipe(recipe, project: "/my-draft")
        #expect(ui.prefilledRequest == "Keep this goal" && ui.prefilledProjectPath == "/my-draft" && ui.pendingComposerRecipe == recipe)
    }

    @Test func galleryKeepsBuiltinsAvailableWhileARepositoryRecipeIsBeingFixed() async throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        let recipes = root.appendingPathComponent(".qiao/recipes", isDirectory: true)
        try FileManager.default.createDirectory(at: recipes, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: root) }
        let store = WorkbenchStore(customStorageRoot: root.appendingPathComponent("Library"), persistsIndex: false)
        let executable = try #require(BackendLocator.resolve(customPath: ""))
        store.resolvedExecutableURL = executable
        let builtins = try await RecipeCatalog.load(project: nil, from: store)
        let file = recipes.appendingPathComponent("desk.json")
        try Data("{}".utf8).write(to: file)
        let broken = try await RecipeCatalog.load(project: root.path, from: store)
        #expect(broken.error?.contains("desk.json") == true)
        #expect(!broken.entries.isEmpty && broken.entries == builtins.entries && builtins.error == nil)
        try Data(#"{"id":"desk","name":"Desk","description":"Review","tags":[],"source":"repo","pipeline":{"nodes":[{"id":"review","agent":"codex","role":"review","instruction":"Review"}]}}"#.utf8).write(to: file)
        let repaired = try await RecipeCatalog.load(project: root.path, from: store)
        #expect(repaired.error == nil && repaired.entries.filter { $0.source == .repo }.map(\.id) == ["desk"])
        await store.detach()
    }

    @Test func selectorsDistinguishInheritanceLocalPinAndConstrainedHosts() {
        typealias Mode = NodePlacementEditor.Mode
        #expect(Mode(nil) == .automatic && Mode(PlacementWire()) == .automatic)
        #expect(Mode.automatic.initialPlacement == nil)
        #expect(Mode(Mode.local.initialPlacement) == .local && Mode.local.initialPlacement?.node == "local")
        #expect(Mode(PlacementWire(os: .macos, node: "local")) == .matching)
        #expect(Mode(PlacementWire(labels: ["docker"])) == .matching)
    }

    @Test func slotHealthUsesTheRegistryClockAndRetainsOfflineWorkers() throws {
        func sample(online: Bool = true, used: Int = 1) throws -> HubNodeWire {
            try JSONDecoder().decode(HubNodeWire.self, from: Data("""
            {"node_id":"n1","name":"builder","is_local":false,"online":\(online),"os":"linux","arch":"aarch64",
             "tools":["codex"],"labels":["docker"],"max_concurrency":2,"used":\(used),"last_seen_ms":900,"cooldown_until_ms":1500}
            """.utf8))
        }
        let before = Date(timeIntervalSince1970: 1), after = Date(timeIntervalSince1970: 1.5)
        #expect(WorkerHealth(try sample(online: false), at: before) == .offline)
        #expect(WorkerHealth(try sample(used: 2), at: before) == .cooling)
        #expect(WorkerHealth(try sample(used: 2), at: after) == .full)
        #expect(WorkerHealth(try sample(), at: after) == .online)
    }

    @Test func localToolchainLabelsRequireAnExecutableInAnAbsoluteDirectory() throws {
        let fm = FileManager.default
        let directory = fm.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try fm.createDirectory(at: directory, withIntermediateDirectories: true)
        defer { try? fm.removeItem(at: directory) }
        let xcode = directory.appendingPathComponent("xcodebuild")
        try Data().write(to: xcode)
        try fm.setAttributes([.posixPermissions: 0o700], ofItemAtPath: xcode.path)
        try fm.createDirectory(at: directory.appendingPathComponent("docker"), withIntermediateDirectories: false)
        #expect(WorkerNodesView.toolchainLabels(on: ".:relative:\(directory.path)") == ["xcode"])
    }

    @Test func attentionSurvivesBackgroundSamplingAndOpensTheRightRunAndTask() throws {
        let store = WorkbenchStore(preview: true, persistsIndex: false)
        let ui = UIState()
        var run = RunRecord(title: "Build", databasePath: "/one", workDirPath: "/work", projectPath: nil, checkCommand: [])
        let work = SnapshotWire(project: nil, tasks: [
            TaskWire(id: 4, agent: "codex", instruction: "Plan", status: "queued", token: nil, result: nil),
            TaskWire(id: 5, agent: "codex", instruction: "Parallel check", status: "claimed", token: nil, result: nil),
            TaskWire(id: 6, agent: "claude", instruction: "Build", status: "failed", token: nil, result: nil),
            TaskWire(id: 7, agent: "agy", instruction: "Report", status: "completed", token: nil, result: nil)
        ], edges: [], status: "failed", cursor: 4, approval: nil)
        let policy = ModelPolicyWire(requireChoice: true, awaiting: [.init(taskID: 4, agent: "codex", attempt: 1)])
        run.updateStatus(snapshot: work, driver: nil, models: policy, sessions: nil)
        run.updateStatus(snapshot: work, driver: nil, models: nil, sessions: nil)
        #expect(run.sidebarStatus.attentionTasks?.map(\.kind) == [.model, .retry])
        var resolved = run
        resolved.updateStatus(snapshot: work, driver: nil, models: .init(requireChoice: true, awaiting: []), sessions: nil)
        #expect(resolved.sidebarStatus.attentionTasks?.map(\.kind) == [.retry])
        var review = RunRecord(title: "Review", databasePath: "/two", workDirPath: "/work", projectPath: nil, checkCommand: [])
        var ready = SnapshotWire(project: nil, tasks: [8, 12].map {
            TaskWire(id: $0, agent: "integrator", instruction: "Integrate", status: "completed", token: nil, result: nil)
        }, edges: [], status: "completed", cursor: 11, approval: nil)
        ready.activeReviewRevision = 3
        ready.activeReviewTaskID = 8
        review.updateStatus(snapshot: ready, driver: nil, models: nil, sessions: nil)
        var archived = run
        archived.id = UUID()
        archived.isArchived = true
        var cancelled = run
        cancelled.id = UUID()
        cancelled.lastKnownStatus = "cancelled"
        store.runs = try JSONDecoder().decode([RunRecord].self, from: JSONEncoder().encode([run, review, archived, cancelled]))
        store.selectedRunID = run.id
        let menu = MenuBarRunSummary(runs: store.runs)
        #expect(menu.running.map(\.id) == [run.id] && menu.running.first?.sidebarStatus.completed == 1)
        #expect(menu.attention.map(\.item.kind) == [.model, .retry, .review])
        #expect(menu.attention.map(\.item.taskID) == [4, 6, 8])
        let action = try #require(menu.attention.last)
        ui.openComposer(forProjectPath: "/draft", initialRequest: "Keep this draft")
        ui.navigate(to: action.target, in: store)
        #expect(store.selectedRunID == review.id && ui.isComposerSuspended)
        store.snapshot = ready
        ui.resolvePendingNotification(in: store)
        #expect(store.selectedTaskID == 8 && ui.isShowingInspector && ui.inspectorTab == .overview)
        ui.openComposer()
        #expect(ui.isPresentingComposer && !ui.isComposerSuspended && ui.prefilledRequest == "Keep this draft")
        let badge = MenuBarCompanionLabel.bridge(count: menu.attention.count)
        #expect(badge.isTemplate && badge.size.width > MenuBarCompanionLabel.bridge(count: 0).size.width)
        ready.activeReviewRevision = nil
        review.updateStatus(snapshot: ready, driver: nil, models: nil, sessions: nil)
        #expect(MenuBarRunSummary(runs: [review]).attention.isEmpty)
    }

    @Test func menuBarBindingDeduplicatesWritesAndBridgeImageCachesByCount() {
        var stored = true
        var writes = 0
        let raw = Binding(
            get: { stored },
            set: { newValue in
                stored = newValue
                writes += 1
            }
        )
        let dedup = MenuBarCompanionPreference.deduplicatedBinding(raw)
        dedup.wrappedValue = true
        dedup.wrappedValue = true
        #expect(writes == 0 && stored == true)
        dedup.wrappedValue = false
        #expect(writes == 1 && stored == false)
        dedup.wrappedValue = false
        #expect(writes == 1 && stored == false)
        dedup.wrappedValue = true
        #expect(writes == 2 && stored == true)

        #expect(MenuBarCompanionLabel.bridge(count: 0) === MenuBarCompanionLabel.bridge(count: 0))
        #expect(MenuBarCompanionLabel.bridge(count: 3) === MenuBarCompanionLabel.bridge(count: 3))
        #expect(MenuBarCompanionLabel.bridge(count: 100) === MenuBarCompanionLabel.bridge(count: 250))
        #expect(MenuBarCompanionLabel.bridge(count: 0) !== MenuBarCompanionLabel.bridge(count: 1))
    }
}

private var hasImageRenderer: Bool {
    CIContext().createCGImage(CIImage(color: .white), from: CGRect(x: 0, y: 0, width: 8, height: 8)) != nil
}
