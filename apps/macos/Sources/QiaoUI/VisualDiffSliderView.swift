import AppKit
import CryptoKit
import QiaoKit
import SwiftUI

struct PreviewCommandDraft {
    var snapshots, runtime: String
    let directory: String?

    init(_ options: PreviewGateOptions = .init()) {
        snapshots = PipelinePresets.displayCommand(options.snapshotCommand ?? [])
        runtime = PipelinePresets.displayCommand(options.previewCommand ?? [])
        directory = options.snapshotDir
    }

    var options: PreviewGateOptions {
        .init(snapshotCommand: PipelinePresets.tokenizeCommand(snapshots), snapshotDir: directory,
              previewCommand: PipelinePresets.tokenizeCommand(runtime))
    }
}

struct PreviewCommandFields: View {
    @Binding var draft: PreviewCommandDraft

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            Text("视觉快照命令（可选）").font(.callout.weight(.medium))
            TextField("./ci/screens {out_dir}", text: $draft.snapshots)
                .font(.callout.monospaced()).textFieldStyle(.roundedBorder)
            Text("在基线和候选版本各执行一次，将图片写入 {out_dir}。").font(.caption).foregroundStyle(.secondary)
            Text("运行时预览命令（可选）").font(.callout.weight(.medium)).padding(.top, 4)
            TextField("./ci/runtime-smoke", text: $draft.runtime)
                .font(.callout.monospaced()).textFieldStyle(.roundedBorder)
            Text("在候选工作树执行一次，退出码为 0 才能通过验证。").font(.caption).foregroundStyle(.secondary)
        }
    }
}

struct PreviewAttempt: Hashable {
    let runID: UUID
    let task: Int64
    let attempt: UInt32
    let commit: String
}

struct VisualChangesTabs<Changes: View>: View {
    let store: WorkbenchStore
    let attempt: PreviewAttempt
    @ViewBuilder let changes: () -> Changes
    @State private var pairs: [PreviewArtifactsWire.Pair] = []
    @State private var visual = false
    @State private var error: String?
    @State private var reload = 0

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            if !pairs.isEmpty {
                Picker("变更内容", selection: $visual) {
                    Text("代码差异").tag(false)
                    Text("视觉对比").tag(true)
                }
                .labelsHidden().pickerStyle(.segmented)
            }
            if visual, !pairs.isEmpty { VisualDiffSliderView(pairs: pairs) }
            else { changes() }
            if let error {
                Text(error).font(.caption).foregroundStyle(.red).textSelection(.enabled)
                Button("重新读取视觉证据") { reload += 1 }.controlSize(.small)
            }
        }
        .task(id: reload) {
            do {
                let evidence = try await store.previewArtifacts(runID: attempt.runID, task: attempt.task, attempt: attempt.attempt)
                guard !Task.isCancelled else { return }
                pairs = evidence?.pairs ?? []
                error = nil
            } catch { if !Task.isCancelled { self.error = error.localizedDescription } }
        }
    }
}

extension PreviewArtifactsWire.Pair.Status {
    var label: String {
        switch self {
        case .changed: "已变化"
        case .added: "新增"
        case .removed: "已删除"
        case .unchanged: "未变化"
        }
    }
}

struct VerifiedSnapshotImages: Sendable {
    let before, after: Data?

    static func read(_ pair: PreviewArtifactsWire.Pair) throws -> Self {
        func bytes(path: String?, digest: String?, present: Bool) throws -> Data? {
            if !present && path == nil && digest == nil { return nil }
            guard present, let path, let digest else {
                throw QiaoAPIError(code: "missing_evidence", message: "快照路径或 SHA-256 缺失。")
            }
            let file = try FileHandle(forReadingFrom: URL(fileURLWithPath: path))
            defer { try? file.close() }
            let limit = 16 * 1024 * 1024
            guard let data = try file.read(upToCount: limit + 1), data.count <= limit,
                  SHA256.hash(data: data).map({ String(format: "%02x", $0) }).joined() == digest else {
                throw QiaoAPIError(code: "snapshot_digest", message: "SHA-256 校验失败 · \(pair.name)")
            }
            return data
        }
        return try .init(before: bytes(path: pair.baselinePath, digest: pair.baselineSHA256, present: pair.status != .added),
                         after: bytes(path: pair.candidatePath, digest: pair.candidateSHA256, present: pair.status != .removed))
    }
}

struct VisualDiffSliderView: View {
    let pairs: [PreviewArtifactsWire.Pair]
    @State private var selected: String?
    @State private var sideBySide = false

    var body: some View {
        let pair = pairs.first { $0.name == selected } ?? pairs.first
        VStack(alignment: .leading, spacing: 9) {
            ScrollView {
                VStack(spacing: 1) {
                    ForEach(pairs) { item in
                        Button { selected = item.name } label: {
                            HStack {
                                Image(systemName: "photo").foregroundStyle(.secondary)
                                Text(item.name).lineLimit(1).truncationMode(.middle)
                                Spacer()
                                Text(item.status.label).font(.caption).foregroundStyle(.secondary)
                            }
                            .padding(.horizontal, 8).padding(.vertical, 5)
                            .background(item.name == pair?.name ? Palette.sidebarSelection : .clear,
                                        in: RoundedRectangle(cornerRadius: Radius.control))
                            .contentShape(Rectangle())
                        }
                        .buttonStyle(.plain)
                    }
                }
            }
            .frame(height: min(125, CGFloat(pairs.count) * 29))
            if let pair {
                Picker("图片布局", selection: $sideBySide) {
                    Text("拖拽对比").tag(false)
                    Text("并排").tag(true)
                }
                .pickerStyle(.segmented).labelsHidden().fixedSize()
                SnapshotComparison(pair: pair, sideBySide: sideBySide).id(pair)
            }
        }
    }

    static func fraction(at x: CGFloat, width: CGFloat) -> CGFloat {
        width > 0 ? min(1, max(0, x / width)) : 0.5
    }
}

private struct SnapshotComparison: View {
    let pair: PreviewArtifactsWire.Pair
    let sideBySide: Bool
    @State private var split: CGFloat = 0.5
    @State private var before: NSImage?
    @State private var after: NSImage?
    @State private var ready = false
    @State private var error: String?

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            if let error {
                Label(error, systemImage: "exclamationmark.triangle").foregroundStyle(.red).textSelection(.enabled)
            } else if ready {
                SnapshotImageCanvas(before: before, after: after, name: pair.name, sideBySide: sideBySide, split: $split)
                    .frame(height: 225).clipShape(RoundedRectangle(cornerRadius: Radius.row))
                Label("SHA-256 已校验", systemImage: "checkmark.seal")
                    .font(.caption).foregroundStyle(.secondary).padding(.horizontal, 7).padding(.vertical, 3)
                    .background(Palette.well, in: Capsule())
                    .help("Before  \(pair.baselineSHA256 ?? "—")\nAfter  \(pair.candidateSHA256 ?? "—")")
            } else { ProgressView("正在校验图片…").controlSize(.small) }
        }
        .task(id: pair) {
            do {
                let data = try await Task.detached(priority: .userInitiated) { [pair] in try VerifiedSnapshotImages.read(pair) }.value
                guard !Task.isCancelled else { return }
                before = data.before.flatMap(NSImage.init(data:))
                after = data.after.flatMap(NSImage.init(data:))
                guard (data.before == nil || before != nil) && (data.after == nil || after != nil) else {
                    throw QiaoAPIError(code: "snapshot_format", message: "无法显示图片 · \(pair.name)")
                }
                ready = true
            } catch { if !Task.isCancelled { self.error = error.localizedDescription } }
        }
    }

}

struct SnapshotImageCanvas: View {
    let before, after: NSImage?
    let name: String
    let sideBySide: Bool
    @Binding var split: CGFloat

    var body: some View {
        if sideBySide {
            HStack(spacing: 1) {
                layer(before).overlay(alignment: .topLeading) { badge("Before") }
                layer(after).overlay(alignment: .topTrailing) { badge("After") }
            }
        } else {
            GeometryReader { geometry in
                let width = geometry.size.width
                ZStack(alignment: .leading) {
                    layer(after)
                    layer(before).mask(alignment: .leading) { Rectangle().frame(width: width * split) }
                    Rectangle().fill(.tint).frame(width: 2)
                        .overlay { Image(systemName: "arrow.left.and.right").font(.caption2)
                            .padding(4).background(.regularMaterial, in: Capsule()) }
                        .offset(x: width * split - 1)
                }
                .overlay(alignment: .topLeading) { badge("Before") }
                .overlay(alignment: .topTrailing) { badge("After") }
                .contentShape(Rectangle())
                .gesture(DragGesture(minimumDistance: 0).onChanged { value in
                    split = VisualDiffSliderView.fraction(at: value.location.x, width: width)
                })
                .focusable()
                .onMoveCommand { direction in
                    if direction == .left { split = max(0, split - 0.05) }
                    if direction == .right { split = min(1, split + 0.05) }
                }
                .accessibilityElement(children: .ignore).accessibilityLabel("Before / After 对比分隔线")
                .accessibilityValue("\(Int(split * 100))%")
                .accessibilityAdjustableAction { direction in
                    split = min(1, max(0, split + (direction == .increment ? 0.05 : -0.05)))
                }
            }
        }
    }

    private func layer(_ image: NSImage?) -> some View {
        ZStack {
            Palette.tile
            if let image { Image(nsImage: image).resizable().scaledToFit().accessibilityLabel(name) }
            else { Text("此版本无图片").font(.caption).foregroundStyle(.secondary) }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    private func badge(_ text: String) -> some View {
        Text(verbatim: text).font(.caption2.weight(.medium)).padding(.horizontal, 5).padding(.vertical, 2)
            .background(.regularMaterial, in: Capsule()).padding(5)
    }
}
