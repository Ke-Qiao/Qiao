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

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            ForEach(visibleFiles) { file in
                DiffFileBlock(file: file, wraps: wraps)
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
    @State private var collapsed = false

    var body: some View {
        let shape = RoundedRectangle(cornerRadius: 9, style: .continuous)
        VStack(alignment: .leading, spacing: 0) {
            Button {
                withAnimation(.snappy(duration: 0.2)) { collapsed.toggle() }
            } label: {
                HStack(spacing: 6) {
                    Image(systemName: "chevron.right")
                        .font(.system(size: 9, weight: .bold))
                        .foregroundStyle(.tertiary)
                        .rotationEffect(.degrees(collapsed ? 0 : 90))
                    Text(file.directory)
                        .foregroundStyle(.secondary)
                    + Text(file.fileName)
                        .foregroundStyle(.primary)
                        .fontWeight(.semibold)
                    if file.isNew {
                        Text("新文件")
                            .font(.system(size: 10, weight: .medium))
                            .foregroundStyle(.green)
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

            if !collapsed {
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

    var body: some View {
        ScrollView([.vertical, .horizontal]) {
            Text(text.isEmpty ? "（没有输出）" : text)
                .font(.system(size: 11, design: .monospaced))
                .foregroundStyle(.secondary)
                .textSelection(.enabled)
                .fixedSize(horizontal: true, vertical: true)
                .padding(10)
                .frame(maxWidth: .infinity, alignment: .leading)
        }
        .frame(height: height)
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

struct DiffSheet: View {
    let store: WorkbenchStore
    let taskID: Int64
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        let task = store.snapshot?.tasks.first { $0.id == taskID }
        let review = store.taskReviews[taskID]
        let files = review.map { DiffParser.parse($0.diff) } ?? []

        VStack(spacing: 0) {
            HStack(spacing: 12) {
                if let task {
                    RoleGlyph(agent: task.agent, size: 28)
                    VStack(alignment: .leading, spacing: 2) {
                        Text(NodeNaming.title(for: task))
                            .font(.headline)
                        if let review {
                            Text("\(files.count) 个文件 · 提交 \(String(review.commit.prefix(7)))")
                                .font(.caption)
                                .foregroundStyle(.secondary)
                        }
                    }
                }
                Spacer()
                DiffStatLabel(
                    insertions: files.reduce(0) { $0 + $1.added },
                    deletions: files.reduce(0) { $0 + $1.removed }
                )
                Button("完成") { dismiss() }
                    .keyboardShortcut(.defaultAction)
            }
            .padding(16)

            Divider()

            ScrollView {
                DiffFileList(files: files, wraps: false)
                    .padding(20)
                if review?.diffTruncated == true {
                    Text("差异超过 256 KiB，只显示前半部分。")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                        .padding(.bottom, 20)
                }
            }
            .background(Palette.canvas)
        }
        .frame(minWidth: 860, idealWidth: 1040, minHeight: 600, idealHeight: 760)
    }
}
