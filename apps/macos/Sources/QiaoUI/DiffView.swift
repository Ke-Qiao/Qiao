import QiaoKit
import SwiftUI

// MARK: - Diff Model

struct DiffLine: Identifiable, Equatable {
    enum Kind { case context, added, removed, hunk, note }
    let id: Int
    let kind: Kind
    let text: String
    let old: Int?
    let new: Int?
}

struct DiffFile: Identifiable, Equatable {
    let id: Int
    var path: String
    var lines: [DiffLine] = []
    var added = 0
    var removed = 0
    var isNew = false
    var isDeleted = false

    var fileName: String { (path as NSString).lastPathComponent }
    var directory: String {
        let dir = (path as NSString).deletingLastPathComponent
        return dir.isEmpty ? "" : dir + "/"
    }
}

enum DiffParser {
    static func parse(_ diff: String) -> [DiffFile] {
        var files: [DiffFile] = []
        var current: DiffFile?
        var oldLine = 0
        var newLine = 0
        var lineID = 0

        func flush() {
            if let current { files.append(current) }
        }

        for raw in diff.split(separator: "\n", omittingEmptySubsequences: false) {
            let line = String(raw)
            if line.hasPrefix("diff --git ") {
                flush()
                let path = line.components(separatedBy: " b/").last ?? line
                current = DiffFile(id: files.count, path: path)
                continue
            }
            guard current != nil else { continue }

            if line.hasPrefix("new file mode") {
                current?.isNew = true
            } else if line.hasPrefix("deleted file mode") {
                current?.isDeleted = true
            } else if line.hasPrefix("+++ ") || line.hasPrefix("--- ") || line.hasPrefix("index ")
                        || line.hasPrefix("similarity ") || line.hasPrefix("rename ") {
                continue
            } else if line.hasPrefix("@@") {
                let numbers = hunkStart(line)
                oldLine = numbers.old
                newLine = numbers.new
                let context = line.components(separatedBy: "@@").dropFirst(2).joined(separator: "@@")
                    .trimmingCharacters(in: .whitespaces)
                lineID += 1
                current?.lines.append(DiffLine(id: lineID, kind: .hunk, text: context, old: nil, new: nil))
            } else if line.hasPrefix("Binary files") {
                lineID += 1
                current?.lines.append(DiffLine(id: lineID, kind: .note, text: "二进制文件", old: nil, new: nil))
            } else if line.hasPrefix("\\") {
                continue
            } else if line.hasPrefix("+") {
                lineID += 1
                current?.lines.append(DiffLine(id: lineID, kind: .added, text: String(line.dropFirst()), old: nil, new: newLine))
                current?.added += 1
                newLine += 1
            } else if line.hasPrefix("-") {
                lineID += 1
                current?.lines.append(DiffLine(id: lineID, kind: .removed, text: String(line.dropFirst()), old: oldLine, new: nil))
                current?.removed += 1
                oldLine += 1
            } else if line.hasPrefix(" ") {
                lineID += 1
                current?.lines.append(DiffLine(id: lineID, kind: .context, text: String(line.dropFirst()), old: oldLine, new: newLine))
                oldLine += 1
                newLine += 1
            }
        }
        flush()
        return files
    }

    private static func hunkStart(_ header: String) -> (old: Int, new: Int) {
        // @@ -12,6 +12,10 @@
        let parts = header.split(separator: " ")
        func start(_ token: Substring?) -> Int {
            guard let token else { return 0 }
            return Int(token.dropFirst().split(separator: ",").first ?? "0") ?? 0
        }
        return (start(parts.dropFirst().first), start(parts.dropFirst(2).first))
    }
}

// MARK: - Diff Views

struct DiffFileList: View {
    let files: [DiffFile]
    var wraps = true
    var lineBudget = Int.max
    var collapsedIDs: Binding<Set<Int>>? = nil

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            ForEach(visibleFiles) { file in
                DiffFileBlock(
                    file: file,
                    wraps: wraps,
                    externalCollapsed: collapsedIDs.map { binding in
                        Binding(
                            get: { binding.wrappedValue.contains(file.id) },
                            set: { isCollapsed in
                                if isCollapsed {
                                    binding.wrappedValue.insert(file.id)
                                } else {
                                    binding.wrappedValue.remove(file.id)
                                }
                            }
                        )
                    }
                )
                .id("diff-file-\(file.id)")
            }
            if hiddenLineCount > 0 {
                Text("还有 \(hiddenLineCount) 行未显示")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
        }
    }

    private var visibleFiles: [DiffFile] {
        var remaining = lineBudget
        return files.compactMap { file in
            guard remaining > 0 else { return nil }
            var trimmed = file
            if file.lines.count > remaining {
                trimmed.lines = Array(file.lines.prefix(remaining))
            }
            remaining -= trimmed.lines.count
            return trimmed
        }
    }

    private var hiddenLineCount: Int {
        files.reduce(0) { $0 + $1.lines.count } - visibleFiles.reduce(0) { $0 + $1.lines.count }
    }
}

private struct DiffFileBlock: View {
    let file: DiffFile
    let wraps: Bool
    var externalCollapsed: Binding<Bool>? = nil
    @State private var localCollapsed = false

    private var isCollapsed: Bool {
        externalCollapsed?.wrappedValue ?? localCollapsed
    }

    private func toggleCollapsed() {
        if let externalCollapsed {
            externalCollapsed.wrappedValue.toggle()
        } else {
            localCollapsed.toggle()
        }
    }

    var body: some View {
        let shape = RoundedRectangle(cornerRadius: 9, style: .continuous)
        VStack(alignment: .leading, spacing: 0) {
            Button {
                withAnimation(.snappy(duration: 0.2)) { toggleCollapsed() }
            } label: {
                HStack(spacing: 6) {
                    Image(systemName: "chevron.right")
                        .font(.system(size: 9, weight: .bold))
                        .foregroundStyle(.tertiary)
                        .rotationEffect(.degrees(isCollapsed ? 0 : 90))
                    Text(file.directory)
                        .foregroundStyle(.secondary)
                    + Text(file.fileName)
                        .foregroundStyle(.primary)
                        .fontWeight(.semibold)
                    if file.isNew {
                        Text("新文件")
                            .font(.system(size: 10, weight: .medium))
                            .foregroundStyle(.green)
                    } else if file.isDeleted {
                        Text("已删除")
                            .font(.system(size: 10, weight: .medium))
                            .foregroundStyle(.red)
                    }
                    Spacer(minLength: 8)
                    DiffStatLabel(insertions: file.added, deletions: file.removed)
                }
                .font(.system(size: 11.5, design: .monospaced))
                .lineLimit(1)
                .padding(.horizontal, 10)
                .padding(.vertical, 7)
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)

            if !isCollapsed {
                Divider().opacity(0.6)
                if wraps {
                    lines
                } else {
                    ScrollView(.horizontal) {
                        lines.fixedSize(horizontal: true, vertical: false)
                    }
                }
            }
        }
        .background(Palette.tile, in: shape)
        .clipShape(shape)
        .overlay { shape.strokeBorder(Palette.tileStroke, lineWidth: 0.5) }
    }

    private var lines: some View {
        LazyVStack(alignment: .leading, spacing: 0) {
            ForEach(file.lines) { line in
                DiffLineRow(line: line, wraps: wraps)
            }
        }
        .padding(.vertical, 3)
        .textSelection(.enabled)
    }
}

private struct DiffLineRow: View {
    let line: DiffLine
    let wraps: Bool

    var body: some View {
        if line.kind == .hunk || line.kind == .note {
            HStack(spacing: 6) {
                Image(systemName: "ellipsis")
                    .font(.system(size: 9, weight: .bold))
                Text(line.text.isEmpty ? " " : line.text)
                    .lineLimit(1)
            }
            .font(.system(size: 11, design: .monospaced))
            .foregroundStyle(.secondary)
            .padding(.leading, 12)
            .padding(.vertical, 4)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(Color.accentColor.opacity(0.05))
        } else {
            HStack(alignment: .firstTextBaseline, spacing: 0) {
                if wraps {
                    gutter(line.new ?? line.old)
                } else {
                    gutter(line.old)
                    gutter(line.new)
                }
                Text(marker)
                    .foregroundStyle(markerColor)
                    .frame(width: 16)
                Text(line.text.isEmpty ? " " : line.text)
                    .foregroundStyle(.primary)
                    .lineLimit(wraps ? nil : 1)
                    .fixedSize(horizontal: !wraps, vertical: wraps)
                    .padding(.trailing, 10)
                Spacer(minLength: 0)
            }
            .font(.system(size: 11.5, design: .monospaced))
            .padding(.vertical, 1)
            .background(background)
        }
    }

    private func gutter(_ number: Int?) -> some View {
        Text(number.map(String.init) ?? "")
            .foregroundStyle(.tertiary)
            .font(.system(size: 10.5, design: .monospaced))
            .frame(width: 32, alignment: .trailing)
            .padding(.trailing, 4)
    }

    private var marker: String {
        switch line.kind {
        case .added: return "+"
        case .removed: return "−"
        default: return ""
        }
    }

    private var markerColor: Color {
        line.kind == .added ? .green : .red
    }

    private var background: Color {
        switch line.kind {
        case .added: return Palette.added
        case .removed: return Palette.removed
        default: return .clear
        }
    }
}

struct LogBox: View {
    let text: String
    var height: CGFloat = 220
    var followsTail: Bool = false

    @State private var isPinnedToBottom = true

    var body: some View {
        ScrollViewReader { scrollProxy in
            ScrollView([.vertical, .horizontal]) {
                VStack(alignment: .leading, spacing: 0) {
                    Text(text.isEmpty ? "（没有输出）" : text)
                        .font(.system(size: 11, design: .monospaced))
                        .foregroundStyle(.secondary)
                        .textSelection(.enabled)
                        .fixedSize(horizontal: true, vertical: true)
                        .padding(10)

                    Color.clear
                        .frame(width: 1, height: 1)
                        .id("log-tail-bottom")
                }
                .frame(maxWidth: .infinity, minHeight: max(0, height), alignment: .topLeading)
            }
            .defaultScrollAnchor(followsTail ? .bottom : .topLeading)
            .onScrollGeometryChange(for: Bool.self) { geo in
                if geo.contentSize.height <= geo.containerSize.height + 4 {
                    return true
                }
                return geo.contentOffset.y + geo.containerSize.height >= geo.contentSize.height - 28
            } action: { _, nearBottom in
                if followsTail {
                    isPinnedToBottom = nearBottom
                }
            }
            .onChange(of: text) { _, _ in
                if followsTail && isPinnedToBottom {
                    scrollProxy.scrollTo("log-tail-bottom", anchor: .bottom)
                }
            }
            .overlay(alignment: .bottomTrailing) {
                if followsTail && !isPinnedToBottom && !text.isEmpty {
                    Button {
                        isPinnedToBottom = true
                        withAnimation(.snappy(duration: 0.18)) {
                            scrollProxy.scrollTo("log-tail-bottom", anchor: .bottom)
                        }
                    } label: {
                        HStack(spacing: 4) {
                            Image(systemName: "arrow.down")
                                .font(.system(size: 9.5, weight: .bold))
                            Text("回到最新")
                                .font(.system(size: 11, weight: .medium))
                        }
                        .padding(.horizontal, 9)
                        .padding(.vertical, 4.5)
                        .background(.regularMaterial, in: Capsule())
                        .overlay { Capsule().strokeBorder(Palette.hairline, lineWidth: 0.5) }
                    }
                    .buttonStyle(.plain)
                    .padding(10)
                }
            }
        }
        .frame(height: height, alignment: .topLeading)
        .background(Palette.well, in: RoundedRectangle(cornerRadius: 9, style: .continuous))
    }
}

struct TestOutcomeRow: View {
    let outcome: TestOutcome

    var body: some View {
        switch outcome {
        case .passed(let command):
            row(symbol: "checkmark.circle.fill", tint: .green, title: "测试通过", command: command)
        case .failed(let command, let reason):
            row(symbol: "xmark.circle.fill", tint: .red, title: reason, command: command)
        case .unknown:
            EmptyView()
        }
    }

    private func row(symbol: String, tint: Color, title: String, command: String?) -> some View {
        HStack(spacing: 8) {
            Image(systemName: symbol)
                .foregroundStyle(tint)
            Text(title)
                .font(.callout.weight(.medium))
            if let command {
                Text(command)
                    .font(.system(size: 11, design: .monospaced))
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
                    .truncationMode(.middle)
            }
            Spacer(minLength: 0)
        }
    }
}

// MARK: - Full Window Diff

enum DiffPresentationSource {
    case committedReview(ReviewWire)
    case liveWorktree(LiveTaskWorkSnapshot, taskStatus: String)

    var rawDiff: String {
        switch self {
        case .committedReview(let review): return review.diff
        case .liveWorktree(let live, _): return live.liveDiff
        }
    }

    var isTruncated: Bool {
        switch self {
        case .committedReview(let review): return review.diffTruncated
        case .liveWorktree: return false
        }
    }

    var isLive: Bool {
        if case .liveWorktree = self { return true }
        return false
    }

    func subtitle(fileCount: Int) -> String {
        switch self {
        case .committedReview(let review):
            return "\(fileCount) 个文件 · 提交 \(String(review.commit.prefix(7)))"
        case .liveWorktree(_, let status):
            if status == "claimed" {
                return "\(fileCount) 个文件 · 实时工作树改动（未提交）"
            }
            return "\(fileCount) 个文件 · 失败现场（未提交）"
        }
    }
}

public struct DiffSheet: View {
    let store: WorkbenchStore
    let taskID: Int64
    @Environment(\.dismiss) private var dismiss

    @State private var collapsedFileIDs: Set<Int> = []
    @State private var selectedFileID: Int?

    public init(store: WorkbenchStore, taskID: Int64) {
        self.store = store
        self.taskID = taskID
    }

    private var source: DiffPresentationSource? {
        if let review = store.taskReviews[taskID] {
            return .committedReview(review)
        }
        if let live = store.liveTaskWork[taskID] {
            let status = store.snapshot?.tasks.first { $0.id == taskID }?.status ?? "claimed"
            return .liveWorktree(live, taskStatus: status)
        }
        return nil
    }

    public var body: some View {
        let task = store.snapshot?.tasks.first { $0.id == taskID }
        let resolvedSource = source
        let files = resolvedSource.map { DiffParser.parse($0.rawDiff) } ?? []
        let allCollapsed = !files.isEmpty && collapsedFileIDs.count == files.count

        VStack(spacing: 0) {
            HStack(spacing: 12) {
                if let task {
                    RoleGlyph(agent: task.agent, size: 28)
                    VStack(alignment: .leading, spacing: 2) {
                        Text(NodeNaming.title(for: task))
                            .font(.headline)
                        if let resolvedSource {
                            Text(resolvedSource.subtitle(fileCount: files.count))
                                .font(.caption)
                                .foregroundStyle(.secondary)
                        }
                    }
                }
                Spacer()

                if !files.isEmpty {
                    Button(allCollapsed ? "全部展开" : "全部折叠") {
                        withAnimation(.snappy(duration: 0.18)) {
                            if allCollapsed {
                                collapsedFileIDs.removeAll()
                            } else {
                                collapsedFileIDs = Set(files.map(\.id))
                            }
                        }
                    }
                    .buttonStyle(.borderless)
                    .font(.caption)
                    .foregroundStyle(.secondary)
                }

                if resolvedSource?.isLive == true, let task {
                    Button {
                        Task { await store.refreshLiveWorkSnapshot(for: task) }
                    } label: {
                        Label("刷新", systemImage: "arrow.clockwise")
                    }
                    .buttonStyle(.borderless)
                    .labelStyle(.iconOnly)
                    .help("刷新工作树实时差异")
                }

                DiffStatLabel(
                    insertions: files.reduce(0) { $0 + $1.added },
                    deletions: files.reduce(0) { $0 + $1.removed }
                )

                Button("完成") { dismiss() }
                    .keyboardShortcut(.defaultAction)
            }
            .padding(16)

            Divider()

            ScrollViewReader { scrollProxy in
                HStack(spacing: 0) {
                    if files.count >= 3 {
                        DiffFileJumpSidebar(
                            files: files,
                            selectedFileID: selectedFileID ?? files.first?.id,
                            onSelect: { file in
                                selectedFileID = file.id
                                collapsedFileIDs.remove(file.id)
                                withAnimation(.snappy(duration: 0.2)) {
                                    scrollProxy.scrollTo("diff-file-\(file.id)", anchor: .top)
                                }
                            }
                        )
                        .frame(width: 220)

                        Rectangle()
                            .fill(Palette.hairline)
                            .frame(width: 1)
                    }

                    ScrollView {
                        if files.isEmpty {
                            ContentUnavailableView(
                                "暂无可显示的差异",
                                systemImage: "doc.text.magnifyingglass",
                                description: Text(resolvedSource?.isLive == true ? "工作树当前尚无未提交文件改动。" : "未找到差异补丁。")
                            )
                            .padding(.top, 80)
                        } else {
                            DiffFileList(files: files, wraps: false, collapsedIDs: $collapsedFileIDs)
                                .padding(20)
                            if resolvedSource?.isTruncated == true {
                                Text("差异超过 256 KiB，只显示前半部分。")
                                    .font(.caption)
                                    .foregroundStyle(.secondary)
                                    .padding(.bottom, 20)
                            }
                        }
                    }
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
                    .background(Palette.canvas)
                }
            }
        }
        .frame(minWidth: 860, idealWidth: 1080, minHeight: 600, idealHeight: 760)
    }
}

private struct DiffFileJumpSidebar: View {
    let files: [DiffFile]
    let selectedFileID: Int?
    let onSelect: (DiffFile) -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            Text("文件目录 (\(files.count))")
                .font(.system(size: 11, weight: .semibold))
                .foregroundStyle(.secondary)
                .padding(.horizontal, 12)
                .padding(.top, 12)
                .padding(.bottom, 8)

            ScrollView {
                LazyVStack(alignment: .leading, spacing: 2) {
                    ForEach(files) { file in
                        DiffFileJumpRow(
                            file: file,
                            isSelected: selectedFileID == file.id,
                            action: { onSelect(file) }
                        )
                    }
                }
                .padding(.horizontal, 8)
                .padding(.bottom, 12)
            }
        }
        .background(Palette.inspector)
    }
}

private struct DiffFileJumpRow: View {
    let file: DiffFile
    let isSelected: Bool
    let action: () -> Void

    @State private var hovering = false

    private var statusBadge: (text: String, tint: Color) {
        if file.isNew { return ("+", .green) }
        if file.isDeleted { return ("−", .red) }
        return ("M", .accentColor)
    }

    var body: some View {
        let shape = RoundedRectangle(cornerRadius: 7, style: .continuous)
        Button(action: action) {
            HStack(spacing: 7) {
                Text(statusBadge.text)
                    .font(.system(size: 10.5, weight: .bold, design: .monospaced))
                    .foregroundStyle(statusBadge.tint)
                    .frame(width: 12)

                VStack(alignment: .leading, spacing: 1) {
                    Text(file.fileName)
                        .font(.system(size: 12, weight: isSelected ? .medium : .regular))
                        .foregroundStyle(.primary)
                        .lineLimit(1)
                    if !file.directory.isEmpty {
                        Text(file.directory)
                            .font(.system(size: 10, design: .monospaced))
                            .foregroundStyle(.tertiary)
                            .lineLimit(1)
                            .truncationMode(.middle)
                    }
                }

                Spacer(minLength: 4)

                DiffStatLabel(insertions: file.added, deletions: file.removed)
                    .scaleEffect(0.92, anchor: .trailing)
            }
            .padding(.horizontal, 8)
            .padding(.vertical, 5)
            .background(
                isSelected ? Palette.sidebarSelection : (hovering ? Palette.sidebarHover : Color.clear),
                in: shape
            )
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .onHover { hovering = $0 }
    }
}
