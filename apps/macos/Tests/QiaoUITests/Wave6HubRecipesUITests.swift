import AppKit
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

    @Test func workerNodesViewHidesLiveSectionsInPreviewAndRendersCleanly() {
        let previewStore = WorkbenchStore(preview: true, persistsIndex: false)
        let previewView = WorkerNodesView(store: previewStore)
        #expect(!previewView.showsLanDiscoverySection)
        #expect(!previewView.showsAssistCodeSection)

        let previewHost = NSHostingView(rootView: previewView.frame(width: 760))
        previewHost.layoutSubtreeIfNeeded()
        let previewSize = previewHost.fittingSize
        #expect(previewSize.width > 0 && previewSize.height > 0)

        let liveRoot = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString, isDirectory: true)
        defer { try? FileManager.default.removeItem(at: liveRoot) }
        let liveStore = WorkbenchStore(customStorageRoot: liveRoot, persistsIndex: false)
        liveStore.hubStatus = HubStatusWire(
            initialized: true,
            running: true,
            pid: 4242,
            addr: "0.0.0.0:7443",
            pin: "sha256:abc",
            transport: "tls",
            nodesTotal: 1,
            nodesOnline: 1,
            relayAddr: "relay.example.com:7445",
            relayConnected: true
        )
        liveStore.discoveredLanPeers = [
            DiscoveredLanPeerWire(
                deviceID: "dev-win",
                name: "Win GPU",
                os: .windows,
                arch: .x86_64,
                ip: "192.168.1.33",
                offerPort: 7444,
                tools: ["codex"],
                labels: ["rust", "gpu=cuda"],
                maxConcurrency: 4,
                alreadyPaired: false,
                pairedThisHub: false
            ),
            DiscoveredLanPeerWire(
                deviceID: "dev-linux",
                name: "Linux CI",
                os: .linux,
                arch: .aarch64,
                ip: "192.168.1.44",
                offerPort: 7444,
                tools: ["claude"],
                labels: ["docker"],
                maxConcurrency: 2,
                alreadyPaired: true,
                pairedThisHub: true
            )
        ]
        let liveView = WorkerNodesView(store: liveStore)
        #expect(liveView.showsLanDiscoverySection)
        #expect(liveView.showsAssistCodeSection)

        let liveHost = NSHostingView(rootView: liveView.frame(width: 760))
        liveHost.layoutSubtreeIfNeeded()
        let liveSize = liveHost.fittingSize
        #expect(liveSize.width > 0 && liveSize.height > previewSize.height)

        // Capability downgrades hide each new card independently
        liveStore.backendCapabilities.remove(.hubScan)
        #expect(!WorkerNodesView(store: liveStore).showsLanDiscoverySection)
        #expect(WorkerNodesView(store: liveStore).showsAssistCodeSection)

        liveStore.backendCapabilities.remove(.hubConnectAssist)
        #expect(!WorkerNodesView(store: liveStore).showsAssistCodeSection)

        // Settings search topic discovers LAN & Assist keywords
        #expect(SettingsSearchTopic.workers.matches("局域网"))
        #expect(SettingsSearchTopic.workers.matches("协助码"))
        #expect(SettingsSearchTopic.workers.matches("中继"))

        // Peer with offerPort == 0 (e.g. already paired to another Hub) must NOT show an active Connect button
        let otherHubPeer = DiscoveredLanPeerWire(
            deviceID: "dev-other",
            name: "Other Hub Mac",
            os: .macos,
            arch: .aarch64,
            ip: "192.168.1.88",
            offerPort: 0,
            tools: ["codex"],
            labels: ["xcode"],
            maxConcurrency: 2,
            alreadyPaired: true,
            pairedThisHub: false
        )
        #expect(LanPeerActionState(peer: otherHubPeer, isConnecting: false) == .requiresRePair)
        #expect(LanPeerActionState(peer: liveStore.discoveredLanPeers[0], isConnecting: false) == .connectable)
        #expect(LanPeerActionState(peer: liveStore.discoveredLanPeers[0], isConnecting: true) == .connecting)
        #expect(LanPeerActionState(peer: liveStore.discoveredLanPeers[1], isConnecting: false) == .pairedThisHub)
        liveStore.backendCapabilities.insert(.hubScan)
        liveStore.backendCapabilities.insert(.hubConnectAssist)
        liveStore.discoveredLanPeers.append(otherHubPeer)
        let withOtherHubHost = NSHostingView(rootView: WorkerNodesView(store: liveStore).frame(width: 760))
        withOtherHubHost.layoutSubtreeIfNeeded()
        #expect(withOtherHubHost.fittingSize.height > liveSize.height)
        liveStore.discoveredLanPeers.removeLast()

        if let outputPath = ProcessInfo.processInfo.environment["QIAO_CAPTURE_WORKER_SCREENSHOT"],
           !outputPath.isEmpty {
            let previousRelay = UserDefaults.standard.object(forKey: "qiao.hub.relayAddr")
            UserDefaults.standard.set("relay.example.com:7445", forKey: "qiao.hub.relayAddr")
            defer {
                if let previousRelay { UserDefaults.standard.set(previousRelay, forKey: "qiao.hub.relayAddr") }
                else { UserDefaults.standard.removeObject(forKey: "qiao.hub.relayAddr") }
            }
            liveStore.resolvedExecutableURL = URL(fileURLWithPath: "/usr/bin/true")
            liveStore.refreshingWorkerNodes = liveStore.hubConfigurationID
            liveStore.workerNodes = [
                try! JSONDecoder().decode(HubNodeWire.self, from: Data(#"""
                {"node_id":"node-mac-studio","name":"MacBook Pro (本机)","os":"macos","arch":"aarch64",
                 "tools":["codex","claude"],"labels":["xcode","rust"],"is_local":true,"online":true,
                 "last_seen_ms":1700000000000,"used":1,"max_concurrency":4,"cooldown_until_ms":0,"rtt_ms":null}
                """#.utf8)),
                try! JSONDecoder().decode(HubNodeWire.self, from: Data(#"""
                {"node_id":"node-win-office","name":"Office-RTX4090","os":"windows","arch":"x86_64",
                 "tools":["codex"],"labels":["gpu=cuda","rust"],"is_local":false,"online":true,
                 "last_seen_ms":1700000000000,"used":1,"max_concurrency":4,"cooldown_until_ms":0,"rtt_ms":14}
                """#.utf8))
            ]
            // Avoid background IPC polling overwriting fixture state while rendering the screenshot
            liveStore.backendCapabilities.insert(.hubScan)
            liveStore.backendCapabilities.insert(.hubConnectAssist)
            liveStore.backendCapabilities.insert(.hubConnectLan)
            liveStore.backendCapabilities.insert(.hubStart)
            liveStore.backendCapabilities.insert(.hubEnroll)
            liveStore.backendCapabilities.insert(.hubNodes)

            _ = NSApplication.shared
            let screenshotSize = CGSize(width: 820, height: 860)
            let content = VStack(spacing: 0) {
                HStack(spacing: Space.m) {
                    HStack(spacing: Space.xs) {
                        ForEach(QiaoSettingsCategory.allCases) { category in
                            let isActive = category == .workers
                            Text(category.rawValue)
                                .font(Typo.body.weight(isActive ? .semibold : .regular))
                                .foregroundStyle(isActive ? Color.primary : Color.secondary)
                                .padding(.horizontal, Space.m)
                                .padding(.vertical, Space.xs)
                                .background(
                                    isActive ? Palette.sidebarSelection : Color.clear,
                                    in: RoundedRectangle(cornerRadius: Radius.control, style: .continuous)
                                )
                        }
                    }
                    Spacer(minLength: Space.m)
                    HStack(spacing: Space.xs) {
                        Image(systemName: "magnifyingglass")
                            .font(Typo.callout.weight(.medium))
                            .foregroundStyle(.tertiary)
                        Text("查找设置")
                            .font(Typo.body)
                            .foregroundStyle(.tertiary)
                        Spacer(minLength: 0)
                    }
                    .padding(.horizontal, Space.s)
                    .padding(.vertical, Space.xs)
                    .frame(width: 196)
                    .background(Palette.well, in: RoundedRectangle(cornerRadius: Radius.row, style: .continuous))
                    .overlay {
                        RoundedRectangle(cornerRadius: Radius.row, style: .continuous)
                            .strokeBorder(Palette.tileStroke, lineWidth: 0.6)
                    }
                }
                .padding(.horizontal, Space.l)
                .padding(.vertical, Space.m)
                .background(Palette.canvas)

                Divider().overlay(Palette.hairline)

                ScrollView {
                    WorkerNodesView(store: liveStore)
                        .padding(.horizontal, Space.xl)
                        .padding(.top, Space.l)
                        .padding(.bottom, Space.xl)
                }
            }
            .frame(width: screenshotSize.width, height: screenshotSize.height)
            .background(Palette.canvas)

            let controller = NSHostingController(rootView: content)
            let window = NSWindow(
                contentRect: NSRect(origin: .zero, size: screenshotSize),
                styleMask: [.borderless],
                backing: .buffered,
                defer: false
            )
            window.contentViewController = controller
            window.appearance = NSAppearance(named: .aqua)
            window.setContentSize(screenshotSize)
            window.setFrameOrigin(NSPoint(x: -30_000, y: -30_000))
            window.makeKeyAndOrderFront(nil)
            defer { window.orderOut(nil) }

            let view = controller.view
            view.layoutSubtreeIfNeeded()
            RunLoop.main.run(until: Date().addingTimeInterval(0.05))
            view.layoutSubtreeIfNeeded()

            let bounds = view.bounds
            if !bounds.isEmpty,
               let bitmap = NSBitmapImageRep(
                   bitmapDataPlanes: nil,
                   pixelsWide: Int(bounds.width * 2),
                   pixelsHigh: Int(bounds.height * 2),
                   bitsPerSample: 8,
                   samplesPerPixel: 4,
                   hasAlpha: true,
                   isPlanar: false,
                   colorSpaceName: .deviceRGB,
                   bytesPerRow: 0,
                   bitsPerPixel: 0
               ) {
                bitmap.size = bounds.size
                view.cacheDisplay(in: bounds, to: bitmap)
                if let png = bitmap.representation(using: .png, properties: [:]) {
                    try? png.write(to: URL(fileURLWithPath: outputPath), options: .atomic)
                }
            }
        }
    }
}

private var hasImageRenderer: Bool {
    CIContext().createCGImage(CIImage(color: .white), from: CGRect(x: 0, y: 0, width: 8, height: 8)) != nil
}
