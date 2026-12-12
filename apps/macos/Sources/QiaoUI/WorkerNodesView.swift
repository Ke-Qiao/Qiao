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
    @State private var pairing = false
    @State private var localToolchains: [String] = []
    @State private var togglingHub = false
    @State private var hubActionError: String?

    var body: some View {
        SettingsSectionGroup(title: "工作机") {
            if !store.isPreview,
               (store.hubStatus != nil || store.backendCapabilities.contains(.hubStart)) {
                hubServiceRow
            }
            SettingsRow(title: "算力节点", subtitle: "容量和健康状态每 5 秒更新") {
                if store.backendCapabilities.contains(.hubEnroll) && store.backendCapabilities.contains(.hubNodes) {
                    Button("配对新节点", systemImage: "dot.radiowaves.left.and.right") { pairing = true }
                        .disabled(store.resolvedExecutableURL == nil)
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
        .task(id: store.hubConfigurationID) {
            localToolchains = await Task.detached(priority: .utility) {
                Self.toolchainLabels(on: ProcessInfo.processInfo.environment["PATH"] ?? "")
            }.value
            await store.monitorWorkerNodes()
        }
        .sheet(isPresented: $pairing) { WorkerPairingSheet(store: store) }
        .onChange(of: store.hubConfigurationID) { pairing = false }
    }

    @ViewBuilder
    private var hubServiceRow: some View {
        let running = store.hubStatus?.running == true
        let subtitle: String = {
            if let err = hubActionError { return err }
            if running, let addr = store.hubStatus?.addr {
                let transport = store.hubStatus?.transport == "tls" ? "SPKI TLS" : "Loopback"
                return "正在监听 \(addr) · \(transport)"
            }
            return "启动本地 Control Hub 后，远端 Windows / Linux 工作机即可主动连入领单"
        }()
        SettingsRow(title: "Control Hub 服务", subtitle: subtitle) {
            HStack(spacing: 10) {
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

    private func toggleHub(start: Bool) {
        guard !togglingHub else { return }
        togglingHub = true
        hubActionError = nil
        Task {
            defer { togglingHub = false }
            do {
                if start {
                    _ = try await store.startHub(bind: "0.0.0.0:7443", advertiseMDNS: false)
                } else {
                    try await store.stopHub()
                }
            } catch {
                hubActionError = error.localizedDescription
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
