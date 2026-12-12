import CoreImage
import CoreImage.CIFilterBuiltins
import QiaoKit
import SwiftUI

extension WorkerOS {
    var title: String {
        switch self {
        case .macos: "macOS"
        case .linux: "Linux"
        case .windows: "Windows"
        }
    }

    var symbol: String {
        switch self {
        case .macos: "macbook"
        case .linux: "terminal"
        case .windows: "pc"
        }
    }
}

struct WorkerNodesView: View {
    let store: WorkbenchStore
    @AppStorage("qiao.hub.relayAddr") private var relayAddr = ""
    @State private var pairing = false
    @State private var localToolchains: [String] = []
    @State private var togglingHub = false
    @State private var hubActionError: String?

    @State private var connectingPeerID: String?
    @State private var lanConnectFeedback: ConnectionFeedback?

    @State private var assistCode = ""
    @State private var assistPasscode = ""
    @State private var connectingAssist = false
    @State private var assistConnectFeedback: ConnectionFeedback?

    private enum ConnectionFeedback: Equatable {
        case connected(name: String, sasCode: String?, modeLabel: String?, isRelayed: Bool)
        case failed(String)
    }

    private var normalizedRelayAddr: String {
        relayAddr.trimmingCharacters(in: .whitespacesAndNewlines)
    }

    var showsLanDiscoverySection: Bool {
        !store.isPreview && store.backendCapabilities.contains(.hubScan)
    }

    var showsAssistCodeSection: Bool {
        !store.isPreview && store.backendCapabilities.contains(.hubConnectAssist)
    }

    var body: some View {
        VStack(alignment: .leading, spacing: Space.l) {
            workersSection
            if showsLanDiscoverySection {
                lanDiscoverySection
            }
            if showsAssistCodeSection {
                assistCodeSection
            }
        }
        .task(id: store.hubConfigurationID) {
            localToolchains = await Task.detached(priority: .utility) {
                Self.toolchainLabels(on: ProcessInfo.processInfo.environment["PATH"] ?? "")
            }.value
            await store.monitorWorkerNodes()
        }
        .sheet(isPresented: $pairing) { WorkerPairingSheet(store: store) }
        .onChange(of: store.hubConfigurationID) {
            pairing = false
            hubActionError = nil
            connectingPeerID = nil
            lanConnectFeedback = nil
            connectingAssist = false
            assistConnectFeedback = nil
        }
        .onChange(of: assistCode) { _, updated in
            if let split = NormalizedAssistInput.splitCombinedPaste(updated) {
                assistCode = split.code
                assistPasscode = split.passcode
            }
        }
    }

    private var workersSection: some View {
        SettingsSectionGroup(title: "工作机") {
            if !store.isPreview,
               (store.hubStatus != nil || store.backendCapabilities.contains(.hubStart)) {
                hubServiceRow
            }
            SettingsRow(title: "算力节点", subtitle: "容量和健康状态每 5 秒更新") {
                if store.backendCapabilities.contains(.hubEnroll) && store.backendCapabilities.contains(.hubNodes) {
                    Button("手动配对码", systemImage: "qrcode") { pairing = true }
                        .disabled(store.resolvedExecutableURL == nil)
                        .help("生成二维码或 CLI 配对命令（配对新节点）")
                }
            }
            if store.workerNodes?.contains(where: \.isLocal) != true {
                localController
            }
            ForEach(store.workerNodes ?? []) { node in
                WorkerNodeRow(node: node)
            }
            if let error = store.workerNodesError {
                SettingsRow(title: "无法读取工作机", subtitle: error) {
                    Button("重试") { Task { await store.refreshWorkerNodes() } }
                }
            } else if store.workerNodes?.isEmpty == true {
                SettingsRow(title: "尚无已配对的工作机") { EmptyView() }
            }
        }
    }

    @ViewBuilder
    private var hubServiceRow: some View {
        let running = store.hubStatus?.running == true
        let activeRelay = store.hubStatus?.relayAddr?.trimmingCharacters(in: .whitespacesAndNewlines)
        let hasRelay = store.hubStatus?.relayConnected == true || (activeRelay?.isEmpty == false)
        let subtitle: String = {
            if let err = hubActionError { return err }
            if running, let addr = store.hubStatus?.addr {
                let transport = store.hubStatus?.transport == "tls" ? "SPKI TLS" : "Loopback"
                if let activeRelay, !activeRelay.isEmpty {
                    return "正在监听 \(addr) · \(transport) · 中继 \(activeRelay)"
                }
                return "正在监听 \(addr) · \(transport)"
            }
            return "启动本地 Control Hub 后，远端 macOS / Linux / Windows 工作机即可连入领单"
        }()
        SettingsRow(title: "Control Hub 服务", subtitle: subtitle) {
            HStack(spacing: 8) {
                if hasRelay {
                    let relayOnline = store.hubStatus?.relayConnected == true
                    WorkerStatusCapsule(
                        text: relayOnline ? "中继已连接" : (running ? "中继连接中" : "中继已配置"),
                        tint: relayOnline ? .green : .orange
                    )
                }
                (running ? WorkerHealth.online : .offline).pill
                if running {
                    Button(togglingHub ? "正在停止…" : "停止 Hub") {
                        toggleHub(start: false)
                    }
                    .disabled(togglingHub || store.resolvedExecutableURL == nil)
                } else {
                    Button(togglingHub ? "正在启动…" : "启动 Hub") {
                        toggleHub(start: true)
                    }
                    .disabled(togglingHub || store.resolvedExecutableURL == nil)
                }
            }
        }
    }

    private var lanDiscoverySection: some View {
        let subtitle: String = {
            if store.scanningLanPeers {
                return "正在扫描同一 Wi-Fi 下的 Qiao 工作机…"
            }
            if !store.discoveredLanPeers.isEmpty {
                return "已发现 \(store.discoveredLanPeers.count) 台附近机器，点击右侧「连接」即可直接配对"
            }
            return "自动发现同一 Wi-Fi 下的 Qiao 工作机，无需手动复制配对码"
        }()

        return SettingsSectionGroup(title: "局域网发现（同一 Wi-Fi）") {
            SettingsRow(title: "附近工作机", subtitle: subtitle) {
                HStack(spacing: Space.s) {
                    if store.scanningLanPeers {
                        ProgressView().controlSize(.small)
                    }
                    SettingsActionPill(
                        title: store.scanningLanPeers ? "正在扫描…" : "扫描附近机器",
                        prominent: true
                    ) {
                        lanConnectFeedback = nil
                        Task { await store.scanLanPeers() }
                    }
                    .disabled(store.scanningLanPeers || store.resolvedExecutableURL == nil)
                }
            }

            if let scanError = store.lanScanError {
                HStack(spacing: Space.s) {
                    Image(systemName: "exclamationmark.triangle.fill")
                        .foregroundStyle(.red)
                    Text(scanError)
                        .font(Typo.callout)
                        .foregroundStyle(.red)
                        .textSelection(.enabled)
                    Spacer(minLength: Space.s)
                    SettingsActionPill(title: "重试") {
                        Task { await store.scanLanPeers() }
                    }
                    .disabled(store.scanningLanPeers)
                }
                .padding(.horizontal, Space.l)
                .padding(.vertical, Space.s)
                .background(Color.red.opacity(Tint.subtle))
            }

            if let feedback = lanConnectFeedback {
                connectionFeedbackRow(feedback) { lanConnectFeedback = nil }
            }

            ForEach(store.discoveredLanPeers) { peer in
                DiscoveredLanPeerRow(
                    peer: peer,
                    isConnecting: connectingPeerID == peer.id,
                    canConnect: connectingPeerID == nil
                        && store.resolvedExecutableURL != nil
                        && store.backendCapabilities.contains(.hubConnectLan)
                ) {
                    connectLanPeer(peer)
                }
            }

            if store.discoveredLanPeers.isEmpty && store.lanScanError == nil {
                HStack(spacing: Space.s) {
                    Image(systemName: "wifi")
                        .font(Typo.callout)
                        .foregroundStyle(.secondary)
                    Text(store.hasScannedLanPeers
                         ? "未发现附近机器。请在同一 Wi-Fi 的另一台电脑运行 `qiao worker up` 后重试。"
                         : "在同一 Wi-Fi 的另一台电脑运行 `qiao worker up`，再点击「扫描附近机器」。")
                        .font(Typo.callout)
                        .foregroundStyle(.secondary)
                    Spacer(minLength: 0)
                }
                .padding(.horizontal, Space.l)
                .padding(.vertical, Space.m)
            }
        }
    }

    private var assistCodeSection: some View {
        let isDirectPreview = NormalizedAssistInput.normalize(code: assistCode, passcode: assistPasscode)?.kind == .direct
        let runningRelay = store.hubStatus?.relayAddr?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        let needsHubRelayApply = store.hubStatus?.running == true && normalizedRelayAddr != runningRelay

        return SettingsSectionGroup(title: "跨网协助码连接") {
            VStack(alignment: .leading, spacing: Space.s) {
                HStack(alignment: .bottom, spacing: Space.s) {
                    VStack(alignment: .leading, spacing: Space.xs) {
                        Text("协助码")
                            .font(Typo.caption.weight(.medium))
                            .foregroundStyle(.secondary)
                        TextField("例如 482-917-305 或 QIAO-D1-...", text: $assistCode)
                            .textFieldStyle(.roundedBorder)
                            .font(Typo.callout.monospaced())
                            .accessibilityLabel("协助码")
                            .onSubmit { connectAssist() }
                    }

                    VStack(alignment: .leading, spacing: Space.xs) {
                        Text("安全码")
                            .font(Typo.caption.weight(.medium))
                            .foregroundStyle(.secondary)
                        TextField("6位安全码（直连码可留空）", text: $assistPasscode)
                            .textFieldStyle(.roundedBorder)
                            .font(Typo.callout.monospaced())
                            .frame(width: 205)
                            .accessibilityLabel("安全码")
                            .onSubmit { connectAssist() }
                    }

                    if connectingAssist {
                        HStack(spacing: 6) {
                            ProgressView().controlSize(.small)
                            Text("连接中…")
                                .font(Typo.callout)
                                .foregroundStyle(.secondary)
                        }
                        .frame(height: 24)
                    } else {
                        SettingsActionPill(title: "连接", prominent: true) {
                            connectAssist()
                        }
                        .disabled(
                            assistCode.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                                || store.resolvedExecutableURL == nil
                        )
                    }
                }

                if isDirectPreview {
                    Label("已识别直连协助码，无需安全码或中继服务器", systemImage: "bolt.horizontal.circle")
                        .font(Typo.caption)
                        .foregroundStyle(.secondary)
                } else {
                    Text("支持直接粘贴组合码（如 `QIAO-482917305-K7M4P9` 或 `482-917-305 K7M4P9`），系统会自动拆分。")
                        .font(Typo.caption)
                        .foregroundStyle(.secondary)
                }
            }
            .padding(.horizontal, Space.l)
            .padding(.vertical, Space.m)

            if let feedback = assistConnectFeedback {
                connectionFeedbackRow(feedback) { assistConnectFeedback = nil }
            }

            SettingsRow(
                title: "中继服务器（跨 NAT 穿透）",
                subtitle: "直连协助码（QIAO-D1-...）无需中继；跨 NAT 9 位协助码需自建中继：qiao relay start --bind 0.0.0.0:7445"
            ) {
                HStack(spacing: Space.s) {
                    TextField("relay.example.com:7445", text: $relayAddr)
                        .textFieldStyle(.roundedBorder)
                        .font(Typo.mono)
                        .frame(width: 210)
                        .accessibilityLabel("中继服务器地址")
                    if needsHubRelayApply {
                        SettingsActionPill(title: togglingHub ? "应用中…" : "应用到 Hub") {
                            restartHubWithCurrentRelay()
                        }
                        .disabled(togglingHub || store.resolvedExecutableURL == nil)
                    }
                }
            }
        }
    }

    @ViewBuilder
    private func connectionFeedbackRow(_ feedback: ConnectionFeedback, dismiss: @escaping () -> Void) -> some View {
        switch feedback {
        case .connected(let name, let sasCode, let modeLabel, let isRelayed):
            HStack(spacing: Space.s) {
                Image(systemName: "checkmark.circle.fill")
                    .foregroundStyle(.green)
                Text("已连接 \(name)")
                    .font(Typo.callout.weight(.medium))
                if let modeLabel {
                    WorkerStatusCapsule(text: modeLabel, tint: isRelayed ? .blue : .green)
                }
                if let sasCode, !sasCode.isEmpty {
                    Text("验证码 \(sasCode)")
                        .font(Typo.mono)
                        .padding(.horizontal, 6)
                        .padding(.vertical, 2)
                        .background(Palette.well, in: Capsule())
                        .textSelection(.enabled)
                }
                Spacer(minLength: Space.s)
                Button(action: dismiss) {
                    Image(systemName: "xmark")
                        .font(Typo.caption)
                        .foregroundStyle(.secondary)
                }
                .buttonStyle(.plain)
                .accessibilityLabel("关闭提示")
            }
            .padding(.horizontal, Space.l)
            .padding(.vertical, Space.s)
            .background(Color.green.opacity(Tint.subtle))

        case .failed(let message):
            HStack(spacing: Space.s) {
                Image(systemName: "exclamationmark.circle.fill")
                    .foregroundStyle(.red)
                Text(message)
                    .font(Typo.callout)
                    .foregroundStyle(.red)
                    .textSelection(.enabled)
                Spacer(minLength: Space.s)
                Button(action: dismiss) {
                    Image(systemName: "xmark")
                        .font(Typo.caption)
                        .foregroundStyle(.secondary)
                }
                .buttonStyle(.plain)
                .accessibilityLabel("关闭错误提示")
            }
            .padding(.horizontal, Space.l)
            .padding(.vertical, Space.s)
            .background(Color.red.opacity(Tint.subtle))
        }
    }

    private func toggleHub(start: Bool) {
        guard !togglingHub else { return }
        togglingHub = true
        hubActionError = nil
        let relay = normalizedRelayAddr.isEmpty ? nil : normalizedRelayAddr
        Task {
            defer { togglingHub = false }
            do {
                if start {
                    _ = try await store.startHub(bind: "0.0.0.0:7443", advertiseMDNS: true, relay: relay)
                } else {
                    try await store.stopHub()
                }
            } catch {
                hubActionError = error.localizedDescription
            }
        }
    }

    private func restartHubWithCurrentRelay() {
        guard !togglingHub else { return }
        togglingHub = true
        hubActionError = nil
        let relay = normalizedRelayAddr.isEmpty ? nil : normalizedRelayAddr
        Task {
            defer { togglingHub = false }
            do {
                try await store.stopHub()
                _ = try await store.startHub(bind: "0.0.0.0:7443", advertiseMDNS: true, relay: relay)
            } catch {
                hubActionError = error.localizedDescription
            }
        }
    }

    private func connectLanPeer(_ peer: DiscoveredLanPeerWire) {
        guard connectingPeerID == nil else { return }
        connectingPeerID = peer.id
        lanConnectFeedback = nil
        Task {
            defer { connectingPeerID = nil }
            do {
                let result = try await store.connectLanPeer(peer)
                if result.connected {
                    lanConnectFeedback = .connected(
                        name: result.name ?? peer.name,
                        sasCode: result.sasCode,
                        modeLabel: nil,
                        isRelayed: false
                    )
                } else {
                    lanConnectFeedback = .failed("对方未确认连接请求或连接已取消，请重试。")
                }
            } catch {
                lanConnectFeedback = .failed(error.localizedDescription)
            }
        }
    }

    private func connectAssist() {
        let trimmedCode = assistCode.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !connectingAssist, !trimmedCode.isEmpty else { return }
        connectingAssist = true
        assistConnectFeedback = nil
        let passcode = assistPasscode
        let relay = normalizedRelayAddr.isEmpty ? nil : normalizedRelayAddr
        Task {
            defer { connectingAssist = false }
            do {
                let result = try await store.connectAssistCode(trimmedCode, passcode: passcode, relay: relay)
                if result.connected {
                    assistConnectFeedback = .connected(
                        name: result.name ?? result.nodeID ?? "远端工作机",
                        sasCode: result.sasCode,
                        modeLabel: result.modeDisplayLabel,
                        isRelayed: result.isRelayed
                    )
                    assistCode = ""
                    assistPasscode = ""
                } else {
                    assistConnectFeedback = .failed("对方未确认连接或协助码已失效，请检查后重试。")
                }
            } catch {
                assistConnectFeedback = .failed(error.localizedDescription)
            }
        }
    }

    // hub_nodes lists registrations. The controller's scheduler slots belong to a run.
    private var localController: some View {
        #if arch(arm64)
        let arch = "aarch64"
        #else
        let arch = "x86_64"
        #endif
        let tools = store.discoveredTools.filter { $0.executable != nil && TaskWire.nativeAgents.contains($0.id) }.map(\.id)
        return SettingsRow(title: ProcessInfo.processInfo.hostName, subtitle: "本机控制主机 · macOS / \(arch)") {
            Image(systemName: WorkerOS.macos.symbol).font(.title2)
        } trailing: {
            HStack {
                WorkerCapsules(labels: (tools + localToolchains).sorted())
                if store.selectedRun != nil, let config = store.savedRunConfig, let inventory = store.inventory {
                    let local = inventory.agents.filter { ["native", "builtin"].contains($0.adapter) }
                    let used = local.flatMap(\.tasks).count { $0.status == "claimed" }
                    let maximum = Int(config.concurrency ?? 2)
                    SlotMeter(used: used, maximum: maximum).help("当前运行的本机槽位")
                    (used >= maximum ? WorkerHealth.full : .online).pill
                } else {
                    Text("槽位未上报").font(.caption).foregroundStyle(.secondary)
                    if store.workerNodes != nil { WorkerHealth.online.pill.help("本机后端已响应") }
                }
            }
        }
    }

    // Match the executable-presence checks used by the Rust host capability probe.
    nonisolated static func toolchainLabels(on path: String) -> [String] {
        let directories = path.split(separator: ":").filter { $0.hasPrefix("/") }
        let tools = [("docker", "docker"), ("xcodebuild", "xcode"), ("nvcc", "cuda-toolkit"), ("cargo", "rust"), ("cl", "msvc")]
        return tools.compactMap { executable, label in
            directories.contains { BackendLocator.isExecutableFile(atPath: "\($0)/\(executable)") } ? label : nil
        }
    }
}

enum LanPeerActionState: Equatable {
    case pairedThisHub
    case requiresRePair
    case connecting
    case connectable

    init(peer: DiscoveredLanPeerWire, isConnecting: Bool) {
        if peer.pairedThisHub {
            self = .pairedThisHub
        } else if peer.offerPort == 0 {
            self = .requiresRePair
        } else if isConnecting {
            self = .connecting
        } else {
            self = .connectable
        }
    }
}

private struct DiscoveredLanPeerRow: View {
    let peer: DiscoveredLanPeerWire
    let isConnecting: Bool
    let canConnect: Bool
    let onConnect: () -> Void

    var body: some View {
        let capsules = Set(peer.tools + peer.labels).sorted()
        let actionState = LanPeerActionState(peer: peer, isConnecting: isConnecting)
        HStack(spacing: 14) {
            Image(systemName: peer.os.symbol)
                .font(.title2)
                .frame(width: 32)
            VStack(alignment: .leading, spacing: 5) {
                HStack(spacing: Space.s) {
                    Text(peer.name).font(Typo.bodyEmphasis)
                    if peer.alreadyPaired && !peer.pairedThisHub {
                        Text("已配对其他 Hub")
                            .font(Typo.caption)
                            .foregroundStyle(.secondary)
                            .padding(.horizontal, 6)
                            .padding(.vertical, 2)
                            .background(Palette.well, in: Capsule())
                    }
                }
                Text("\(peer.os.title) / \(peer.arch.rawValue) · \(peer.ip)")
                    .font(Typo.caption)
                    .foregroundStyle(.secondary)
                if !capsules.isEmpty {
                    WorkerCapsules(labels: capsules)
                }
            }
            Spacer(minLength: Space.m)
            switch actionState {
            case .pairedThisHub:
                WorkerStatusCapsule(text: "已配对", tint: .green)
            case .requiresRePair:
                WorkerStatusCapsule(text: "需重新配对", tint: .orange)
                    .help("该机器已配对其他 Hub 或暂未开放配对端口。请在该机器运行 qiao worker up --re-pair 后重新扫描。")
            case .connecting:
                HStack(spacing: 6) {
                    ProgressView().controlSize(.small)
                    Text("正在等待对方确认…")
                        .font(Typo.caption)
                        .foregroundStyle(.secondary)
                }
            case .connectable:
                SettingsActionPill(title: "连接", prominent: true, action: onConnect)
                    .disabled(!canConnect)
            }
        }
        .padding(.horizontal, Space.l)
        .padding(.vertical, Space.m)
        .help(peer.offerPort > 0 ? "\(peer.deviceID) (\(peer.ip):\(peer.offerPort))" : "\(peer.deviceID) (\(peer.ip))")
    }
}

private struct WorkerStatusCapsule: View {
    let text: String
    let tint: Color

    var body: some View {
        Text(text)
            .font(.caption.weight(.medium))
            .foregroundStyle(tint)
            .padding(.horizontal, 8)
            .padding(.vertical, 4)
            .background(tint.opacity(0.12), in: Capsule())
    }
}

private struct WorkerNodeRow: View {
    let node: HubNodeWire

    var body: some View {
        HStack(spacing: 14) {
            Image(systemName: node.os.symbol).font(.title2).frame(width: 32)
            VStack(alignment: .leading, spacing: 5) {
                Text(node.name).font(.headline)
                Text("\(node.isLocal ? "本机" : "远端") · \(node.os.title) / \(node.arch.rawValue)")
                    .font(.caption).foregroundStyle(.secondary)
                WorkerCapsules(labels: Set(node.labels + node.tools).sorted())
            }
            Spacer()
            SlotMeter(used: Int(node.used), maximum: Int(node.maxConcurrency))
            TimelineView(.periodic(from: .now, by: 1)) { time in
                WorkerHealth(node, at: time.date).pill
            }
        }
        .padding(.horizontal, 18).padding(.vertical, 12)
        .help(node.nodeID)
    }
}

enum WorkerHealth: String {
    case offline = "离线", cooling = "冷却中", full = "满载", online = "在线"

    init(_ node: HubNodeWire, at time: Date) {
        if !node.online { self = .offline }
        else if Double(node.cooldownUntilMs) > time.timeIntervalSince1970 * 1000 { self = .cooling }
        else if node.used >= node.maxConcurrency { self = .full }
        else { self = .online }
    }

    var tint: Color {
        switch self {
        case .offline: .secondary
        case .cooling, .full: .orange
        case .online: .green
        }
    }

    var pill: some View {
        Text(rawValue).font(.caption.weight(.medium)).foregroundStyle(tint)
            .padding(.horizontal, 8).padding(.vertical, 4).background(tint.opacity(0.12), in: Capsule())
    }
}

private struct WorkerCapsules: View {
    let labels: [String]
    var body: some View {
        FlowLayout(spacing: 4) {
            ForEach(labels, id: \.self) { label in
                Text(label).font(.caption2.monospaced()).lineLimit(1)
                    .padding(.horizontal, 6).padding(.vertical, 2).background(Palette.well, in: Capsule())
            }
        }
    }
}

private struct SlotMeter: View {
    let used: Int
    let maximum: Int
    var body: some View {
        VStack(alignment: .trailing, spacing: 4) {
            Text("\(used) / \(maximum)").font(.caption.monospacedDigit())
            ProgressView(value: Double(min(used, maximum)), total: Double(max(1, maximum)))
                .progressViewStyle(.linear).frame(width: 66)
        }
        .accessibilityElement(children: .ignore)
        .accessibilityLabel("并发槽位").accessibilityValue("已用 \(used)，上限 \(maximum)")
    }
}

enum PairingQRCode {
    static func image(for uri: String) -> CIImage? {
        guard !uri.isEmpty else { return nil }
        let generator = CIFilter.qrCodeGenerator()
        generator.message = Data(uri.utf8)
        generator.correctionLevel = "M"
        guard let code = generator.outputImage else { return nil }
        // Four white modules on every side remain white in both appearances.
        let bounds = code.extent.insetBy(dx: -4, dy: -4)
        return code.composited(over: CIImage(color: .white).cropped(to: bounds)).samplingNearest()
    }
}

struct NodePlacementEditor: View {
    enum Mode: Hashable {
        case local, automatic, matching

        init(_ placement: PlacementWire?) {
            switch placement {
            case nil, PlacementWire(): self = .automatic
            case PlacementWire(node: "local"): self = .local
            default: self = .matching
            }
        }

        var initialPlacement: PlacementWire? {
            switch self {
            case .local: PlacementWire(node: "local")
            case .automatic: nil
            case .matching: PlacementWire(os: .macos)
            }
        }
    }
    @Binding var placement: PlacementWire?
    let pool: WorkerPoolPolicyWire
    let agent: String
    let workers: [HubNodeWire]
    @State private var mode: Mode
    @State private var labelText: String

    init(placement: Binding<PlacementWire?>, pool: WorkerPoolPolicyWire, agent: String, workers: [HubNodeWire]) {
        _placement = placement
        self.pool = pool
        self.agent = agent
        self.workers = workers
        _mode = State(initialValue: Mode(placement.wrappedValue))
        _labelText = State(initialValue: placement.wrappedValue?.labels.sorted().joined(separator: ", ") ?? "")
    }

    private func select(_ mode: Mode) {
        self.mode = mode
        placement = mode.initialPlacement
        labelText = ""
    }

    private var reportedLabels: [String] {
        let matching = workers.filter { node in
            (placement?.os == nil || placement?.os == node.os)
                && (placement?.arch == nil || placement?.arch == node.arch)
                && (placement?.node == nil || placement?.node == node.nodeID)
                && (TaskWire.nativeAgents.contains(agent) ? node.tools.contains(agent) : node.isLocal)
        }
        return Set(matching.flatMap(\.labels)).sorted()
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 7) {
            Picker("执行节点", selection: Binding(get: { mode }, set: select)) {
                Text("本机").tag(Mode.local)
                Text("自动池").tag(Mode.automatic)
                Text("指定 OS 与标签").tag(Mode.matching)
            }
            .pickerStyle(.segmented)
            if mode == .matching {
                HStack {
                    Picker("系统", selection: Binding(get: { placement?.os }, set: { placement?.os = $0 })) {
                        Text("任意").tag(nil as WorkerOS?)
                        ForEach(WorkerOS.allCases, id: \.self) { Text($0.title).tag(Optional($0)) }
                    }
                    Picker("架构", selection: Binding(get: { placement?.arch }, set: { placement?.arch = $0 })) {
                        Text("任意").tag(nil as WorkerArch?)
                        ForEach(WorkerArch.allCases, id: \.self) { Text($0.rawValue).tag(Optional($0)) }
                    }
                }.fixedSize()
                HStack {
                    TextField("标签，以逗号分隔（gpu=cuda, docker）", text: Binding(get: { labelText }, set: { text in
                        labelText = text
                        placement?.labels = Set(text.split { $0 == "," || $0 == "，" || $0.isWhitespace }.map(String.init))
                    }))
                    let labels = reportedLabels
                    if !labels.isEmpty {
                        Menu("选择标签") {
                            ForEach(labels, id: \.self) { label in
                                Toggle(label, isOn: Binding(get: { placement?.labels.contains(label) == true }, set: { enabled in
                                    if enabled { placement?.labels.insert(label) }
                                    else { placement?.labels.remove(label) }
                                    labelText = placement?.labels.sorted().joined(separator: ", ") ?? ""
                                }))
                            }
                        }.fixedSize()
                    }
                    TextField("节点 ID（可选）", text: Binding(get: { placement?.node ?? "" },
                        set: { placement?.node = $0.isEmpty ? nil : $0 }))
                        .frame(maxWidth: 160)
                }.textFieldStyle(.roundedBorder)
            }
            if !TaskWire.nativeAgents.contains(agent), mode != .local {
                Text("此角色由控制主机处理，运行约束须与本机匹配。").font(.caption).foregroundStyle(.secondary)
            } else if mode == .automatic {
                Text(pool == .auto ? "跟随管线，自动选择可用工作机" : "跟随管线，当前仅使用本机")
                    .font(.caption).foregroundStyle(.secondary)
            }
        }
    }
}

private struct WorkerPairingSheet: View {
    let store: WorkbenchStore
    @Environment(\.dismiss) private var dismiss
    @State private var host = ProcessInfo.processInfo.hostName
    @State private var port = ""
    @State private var ttl: UInt32 = 300
    @State private var invitation: HubEnrollWire?
    @State private var qr: NSImage?
    @State private var issuing = false
    @State private var copied = false
    @State private var error: String?

    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            HStack {
                Label("配对新节点", systemImage: "dot.radiowaves.left.and.right").font(.title3.bold())
                Spacer()
                Button("完成") { dismiss() }.keyboardShortcut(.cancelAction)
            }
            if let invitation {
                TimelineView(.periodic(from: .now, by: 1)) { time in
                    let seconds = max(0, Int(ceil(invitation.expiresAt.timeIntervalSince(time.date))))
                    if seconds > 0 {
                        HStack(spacing: 16) {
                            if let qr {
                                let side = qr.size.width * max(1, floor(180 / qr.size.width))
                                Image(nsImage: qr).interpolation(.none).resizable()
                                    .frame(width: side, height: side).frame(width: 180, height: 180)
                                    .accessibilityLabel("工作机配对二维码")
                            }
                            VStack(alignment: .leading, spacing: 7) {
                                Text(invitation.addr).font(.headline)
                                Text("SPKI 指纹").font(.caption).foregroundStyle(.secondary)
                                Text(invitation.pin).font(.caption.monospaced()).textSelection(.enabled)
                                Label("\(seconds / 60) 分 \(seconds % 60) 秒后过期", systemImage: "clock")
                                    .font(.caption.monospacedDigit())
                            }
                        }
                        Text(invitation.pairCommand).font(.caption.monospaced()).textSelection(.enabled)
                        Button(copied ? "已复制配对命令" : "复制配对命令", systemImage: "doc.on.doc") {
                            guard invitation.expiresAt > .now else { return }
                            copied = Platform.copy(invitation.pairCommand)
                        }
                    } else {
                        Label("邀请已过期", systemImage: "clock.badge.exclamationmark")
                        Button("重新生成") { issue() }.disabled(issuing)
                    }
                }
            } else {
                Text("填写工作机可以访问的 Hub 地址。工作机可扫码，或在终端运行配对命令。")
                    .font(.callout).foregroundStyle(.secondary)
                Grid(alignment: .leading, horizontalSpacing: 12, verticalSpacing: 10) {
                    GridRow {
                        Text("Hub 地址")
                        TextField("buildhost.local", text: $host)
                    }
                    GridRow {
                        Text("端口")
                        TextField("使用 Hub 监听端口", text: $port)
                    }
                    GridRow {
                        Text("有效期")
                        Picker("有效期", selection: $ttl) {
                            ForEach([UInt32(60), 300, 900], id: \.self) { Text("\($0 / 60) 分钟").tag($0) }
                        }.labelsHidden().pickerStyle(.segmented)
                    }
                }
                .textFieldStyle(.roundedBorder)
                DisclosureGroup("首次启用 Hub") {
                    Text("qiao hub init\nqiao hub start --bind 0.0.0.0:7443 --advertise-mdns")
                        .font(.caption.monospaced()).textSelection(.enabled)
                }
                Button(issuing ? "正在生成…" : "生成配对邀请") { issue() }
                    .buttonStyle(.borderedProminent)
                    .disabled(issuing || host.trimmingCharacters(in: .whitespaces).isEmpty ||
                              (!port.isEmpty && (UInt16(port) ?? 0) == 0))
            }
            if let error { Text(error).font(.caption).foregroundStyle(.red).textSelection(.enabled) }
        }
        .padding(22).frame(width: 464)
    }

    private func issue() {
        guard !issuing else { return }
        issuing = true
        copied = false
        error = nil
        Task {
            defer { issuing = false }
            do {
                guard let response = try await store.enrollWorker(host: host.trimmingCharacters(in: .whitespaces),
                                                                  port: UInt16(port), ttlSecs: ttl) else {
                    dismiss()
                    return
                }
                qr = PairingQRCode.image(for: response.pairingURI).map { code in
                    let image = NSImage(size: code.extent.size)
                    image.addRepresentation(NSCIImageRep(ciImage: code))
                    return image
                }
                invitation = response
            } catch { self.error = error.localizedDescription }
        }
    }
}
