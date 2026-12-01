import QiaoKit
import SwiftUI

struct InlineCommentLocation: Identifiable, Hashable, Sendable {
    let candidate: ReviewCandidate
    let file: String
    let lines: ClosedRange<Int>
    let agents: [String]
    let automaticTask: Int64?
    var id: Self { self }

    var lineLabel: String {
        lines.lowerBound == lines.upperBound ? "L\(lines.lowerBound)" : "L\(lines.lowerBound)–\(lines.upperBound)"
    }

    func comment(body: String, override: Int64?) -> InlineDiffCommentWire? {
        let text = body.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !text.isEmpty, automaticTask != nil || override != nil,
              let start = UInt32(exactly: lines.lowerBound), let end = UInt32(exactly: lines.upperBound) else { return nil }
        return .init(file: file, lineStart: start, lineEnd: end, body: text, overrideTaskID: override)
    }
}

/// The displayed patch contains context, while the backend attributes only changed new-side spans.
struct InlineDiffIndex: Sendable {
    let candidate: ReviewCandidate
    private(set) var fileAgents: [Int: [String]] = [:]
    private(set) var locations: [Int: InlineCommentLocation] = [:]
    private(set) var attributedStarts: Set<Int> = []

    init(document: DiffDocument, attribution: DiffAttributionWire, candidate: ReviewCandidate) {
        self.candidate = candidate
        let files = Dictionary(grouping: attribution.files, by: { Data($0.path.utf8) })
        for file in document.files {
            guard let record = files[Data(file.path.utf8)]?.first else { continue }
            fileAgents[file.id] = Set(record.owners.map(\.agent)).sorted()
            index(file, record: record)
        }
    }

    private mutating func index(_ file: DiffFile, record: DiffAttributionWire.File) {
        var header: Int?
        var first: Int?, last: Int?
        var previousNewLine = 0
        var i = 0
        let starts = Set(record.hunks.filter { $0.newCount > 0 }.map { Int($0.newStart) })
        let candidate = candidate
        func location(_ range: ClosedRange<Int>) -> InlineCommentLocation? {
            // Both Git and diff_attribution order hunks by their position in the new file.
            let hunks = record.hunks
            var low = 0, high = hunks.count
            while low < high {
                let middle = (low + high) / 2
                if hunks[middle].lines.upperBound < range.lowerBound { low = middle + 1 } else { high = middle }
            }
            let touched = hunks[low...].prefix { $0.lines.lowerBound <= range.upperBound }
            guard let owner = touched.first else { return nil }
            var next = range.lowerBound
            var automatic = owner.attributedTaskID
            for hunk in touched {
                if hunk.ambiguous || hunk.attributedTaskID != automatic || hunk.lines.lowerBound > next { automatic = nil }
                next = max(next, hunk.lines.upperBound + 1)
            }
            return .init(candidate: candidate, file: record.path, lines: range,
                         agents: Set(touched.compactMap(\.attributedAgent)).sorted(),
                         automaticTask: next > range.upperBound ? automatic : nil)
        }
        while i < file.lines.count {
            let line = file.lines[i]
            if line.kind == .hunk {
                if let header, let first, let last { locations[header] = location(first...last) }
                header = line.id
                first = nil
                last = nil
                let token = line.text.split(separator: " ").dropFirst(2).first?.dropFirst() ?? ""
                let start = Int(token.prefix(while: \.isNumber)) ?? 0
                previousNewLine = token.hasSuffix(",0") ? start : max(0, start - 1)
            } else if line.kind == .removed {
                let start = i
                while i < file.lines.count, file.lines[i].kind == .removed { i += 1 }
                // Replaced old lines refer to the new replacement. A pure deletion uses Git's anchor.
                var end = i
                while end < file.lines.count, file.lines[end].kind == .added { end += 1 }
                let anchor = max(1, previousNewLine)
                let range = end > i ? (file.lines[i].new ?? anchor)...(file.lines[end - 1].new ?? anchor) : anchor...anchor
                if let target = location(range) {
                    for removed in file.lines[start..<i] { locations[removed.id] = target }
                    if end == i { attributedStarts.insert(file.lines[start].id) }
                    first = first ?? range.lowerBound
                    last = range.upperBound
                }
                continue
            } else if let number = line.new {
                previousNewLine = number
                if line.kind == .added, let target = location(number...number) {
                    locations[line.id] = target
                    if starts.contains(number) { attributedStarts.insert(line.id) }
                    first = first ?? number
                    last = number
                }
            }
            i += 1
        }
        if let header, let first, let last { locations[header] = location(first...last) }
    }
}

struct InlineAttributionPills: View {
    let agents: [String]
    var ambiguous = false

    var body: some View {
        ForEach(agents, id: \.self) { agent in
            Text(agent == "agy-cli" ? "agy" : agent)
                .font(.system(size: 10, weight: .medium, design: .monospaced))
                .foregroundStyle(RoleStyle.tint(agent))
                .padding(.horizontal, 6).padding(.vertical, 2)
                .background(RoleStyle.tint(agent).opacity(0.10), in: Capsule())
                .accessibilityLabel("归属 \(agent)")
        }
        if ambiguous {
            Text("待指定").font(.caption2).foregroundStyle(.secondary)
                .padding(.horizontal, 5).padding(.vertical, 2).background(Palette.well, in: Capsule())
        }
    }
}

struct InlineCommentEditor: View {
    let location: InlineCommentLocation
    let targets: [TaskWire]
    let store: WorkbenchStore
    @State private var bodyText = ""
    @State private var targetID: Int64?
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text("添加行内评论").font(.headline)
            Text("\(location.file) · \(location.lineLabel)").font(.callout.monospaced()).textSelection(.enabled)
            Picker("返工分支", selection: $targetID) {
                Text(location.automaticTask.map { "自动溯源 · #\($0)" } ?? "请选择上游编码任务").tag(Int64?.none)
                ForEach(targets) { task in
                    Text("#\(task.id) \(store.nodeTitle(for: task)) · \(task.agent)").tag(Optional(task.id))
                }
            }
            TextField("说明需要修改的内容", text: $bodyText, axis: .vertical)
                .textFieldStyle(.roundedBorder).lineLimit(3...8)
            HStack {
                Spacer()
                Button("取消", role: .cancel) { dismiss() }
                Button("添加评论") {
                    if let comment = location.comment(body: bodyText, override: targetID) {
                        store.addInlineComment(comment, to: location.candidate)
                        dismiss()
                    }
                }
                .keyboardShortcut(.defaultAction)
                .disabled(!location.candidate.isCurrent(in: store) || store.isPerformingAction
                          || location.comment(body: bodyText, override: targetID) == nil)
            }
        }
        .padding(20).frame(width: 420)
    }
}

struct InlineDiffCommentsView: View {
    let store: WorkbenchStore
    let candidate: ReviewCandidate
    let onRevised: (ReviseCommentsWire) -> Void
    @State private var expanded = false
    @State private var error: String?

    var body: some View {
        let comments = store.inlineComments[candidate] ?? []
        VStack(alignment: .leading, spacing: 6) {
            HStack {
                if comments.isEmpty {
                    Label("点击改动行或差异块添加评论", systemImage: "text.bubble").foregroundStyle(.secondary)
                } else {
                    Button { expanded.toggle() } label: {
                        Label("已添加 \(comments.count) 条行内评论", systemImage: expanded ? "chevron.down" : "chevron.right")
                    }
                    .buttonStyle(.plain)
                    Spacer()
                    if store.backendCapabilities.contains(.reviseComments) {
                        Button("按评论自动溯源返工") {
                            Task {
                                do {
                                    if let receipt = try await store.reviseComments(for: candidate) { onRevised(receipt) }
                                } catch { self.error = error.localizedDescription }
                            }
                        }
                        .disabled(store.isPerformingAction || !candidate.isCurrent(in: store))
                    }
                }
            }
            if expanded, !comments.isEmpty {
                ScrollView {
                    VStack(alignment: .leading, spacing: 5) {
                        ForEach(Array(comments.enumerated()), id: \.offset) { index, comment in
                            HStack {
                                Text("\(comment.file):\(comment.lineStart)–\(comment.lineEnd)  \(comment.body)")
                                    .textSelection(.enabled)
                                Spacer()
                                Button { store.removeInlineComment(at: index, from: candidate) } label: {
                                    Label("移除评论", systemImage: "minus.circle")
                                }
                                .buttonStyle(.borderless).labelStyle(.iconOnly).disabled(store.isPerformingAction)
                            }
                        }
                    }
                }
                .frame(maxHeight: 85)
            }
            if let error { Text(error).foregroundStyle(.red).textSelection(.enabled) }
        }
        .font(.callout).padding(.horizontal, 12).padding(.vertical, 7)
        .frame(maxWidth: .infinity, alignment: .leading).background(Palette.tile)
    }
}
