import Foundation

struct DiffLine: Identifiable, Equatable, Sendable {
    enum Kind: Sendable { case context, added, removed, hunk, note }
    let id: Int
    let kind: Kind
    let text: String
    let old: Int?
    let new: Int?
    let styled: AttributedString?
    var noTrailingNewline = false
}

struct DiffLinePair: Identifiable, Sendable {
    let id: Int
    let left: DiffLine?
    let right: DiffLine?
}

struct DiffFile: Identifiable, Sendable {
    let id: Int
    var path: String
    var oldPath: String?
    var lines: [DiffLine] = []
    var pairs: [DiffLinePair] = []
    var pairedRowIDs: [Int: Int] = [:]
    var added = 0
    var removed = 0
    var isNew = false
    var isDeleted = false

    var fileName: String { (path as NSString).lastPathComponent }
    var directory: String {
        let dir = (path as NSString).deletingLastPathComponent
        return dir.isEmpty ? "" : dir + "/"
    }

    mutating func pairLines() {
        var index = 0
        while index < lines.count {
            let start = index
            let line = lines[index]
            if line.kind == .added || line.kind == .removed {
                while index < lines.count && lines[index].kind == .removed { index += 1 }
                let middle = index
                while index < lines.count && lines[index].kind == .added { index += 1 }
                for offset in 0..<max(middle - start, index - middle) {
                    let left = start + offset < middle ? lines[start + offset] : nil
                    let right = middle + offset < index ? lines[middle + offset] : nil
                    let id = (left ?? lines[middle + offset]).id
                    pairs.append(.init(id: id, left: left, right: right))
                    if let right, right.id != id { pairedRowIDs[right.id] = id }
                }
            } else {
                pairs.append(.init(id: line.id, left: line, right: line))
                index += 1
            }
        }
    }
}

enum DiffAnchor: Hashable, Sendable {
    case file(Int), line(Int)
}

struct DiffLayout: Equatable, Sendable {
    var sideBySide = false
    var collapsed: Set<Int> = []
}

struct DiffDisplayRow: Identifiable, Sendable {
    enum Content: Sendable { case header, unified(DiffLine), pair(DiffLinePair) }
    let fileID: Int
    let id: DiffAnchor
    let content: Content
}

struct DiffSearchHit: Equatable, Sendable {
    let fileID: Int
    let anchor: DiffAnchor
    let pairedAnchor: DiffAnchor
    let range: Range<String.Index>
}

struct DiffSearchResults {
    let hits: [DiffSearchHit]
    private(set) var index = 0
    var selected: DiffSearchHit? { hits.indices.contains(index) ? hits[index] : nil }

    mutating func move(by offset: Int) {
        guard !hits.isEmpty else { return }
        index = (index + offset + hits.count) % hits.count
    }
}

/// Immutable so the inspector and sheet can share one parse, including the aligned rows.
final class DiffDocument: Sendable {
    let files: [DiffFile]
    let additions: Int
    let deletions: Int
    let previewFiles: [DiffFile]
    let hiddenPreviewLines: Int

    init(files: [DiffFile]) {
        self.files = files
        additions = files.reduce(0) { $0 + $1.added }
        deletions = files.reduce(0) { $0 + $1.removed }
        var remaining = 500
        var preview: [DiffFile] = []
        for var file in files {
            guard remaining > 0 else { break }
            if file.lines.count > remaining { file.lines = Array(file.lines.prefix(remaining)) }
            preview.append(file)
            remaining -= file.lines.count
        }
        previewFiles = preview
        hiddenPreviewLines = files.reduce(0) { $0 + $1.lines.count } - (500 - remaining)
    }

    func rows(for layout: DiffLayout) async -> [DiffDisplayRow] {
        var rows: [DiffDisplayRow] = []
        for file in files {
            if Task.isCancelled { return [] }
            rows.append(.init(fileID: file.id, id: .file(file.id), content: .header))
            guard !layout.collapsed.contains(file.id) else { continue }
            if layout.sideBySide {
                rows.append(contentsOf: file.pairs.map { .init(fileID: file.id, id: .line($0.id), content: .pair($0)) })
            } else {
                rows.append(contentsOf: file.lines.map { .init(fileID: file.id, id: .line($0.id), content: .unified($0)) })
            }
        }
        return rows
    }

    func matches(for query: String) async -> [DiffSearchHit] {
        guard !query.isEmpty else { return [] }
        var hits: [DiffSearchHit] = []
        for file in files {
            for range in HighlightedText.matchRanges(in: file.path, needle: query) {
                hits.append(.init(fileID: file.id, anchor: .file(file.id), pairedAnchor: .file(file.id), range: range))
            }
            for line in file.lines {
                if Task.isCancelled { return [] }
                for range in HighlightedText.matchRanges(in: line.text, needle: query) {
                    hits.append(.init(fileID: file.id, anchor: .line(line.id),
                                      pairedAnchor: .line(file.pairedRowIDs[line.id] ?? line.id), range: range))
                }
            }
        }
        return hits
    }
}

actor DiffParser {
    static let shared = DiffParser()
    private var cache: [Data: DiffDocument] = [:]
    private var recent: [Data] = []

    func parse(_ diff: String) -> DiffDocument {
        // Hash and compare the actual patch bytes here, off the UI actor. Live edits
        // can share an attempt number and committed reviews can share a commit.
        let key = Data(diff.utf8)
        if let cached = cache[key] {
            recent.removeAll { $0 == key }
            recent.append(key)
            return cached
        }
        let document = DiffDocument(files: Self.readFiles(diff))
        if recent.count == 4 { cache.removeValue(forKey: recent.removeFirst()) }
        recent.append(key)
        cache[key] = document
        return document
    }

    private static func readFiles(_ diff: String) -> [DiffFile] {
        var files: [DiffFile] = []
        var file = DiffFile(id: -1, path: "")
        var language: DiffSyntax.Language?
        var inHunk = false
        var old = 0, new = 0, lineID = 0

        func finishFile() {
            guard file.id >= 0 else { return }
            file.pairLines()
            files.append(file)
        }
        func append(_ kind: DiffLine.Kind, _ text: String, old: Int? = nil, new: Int? = nil) {
            lineID += 1
            let styled = (old != nil || new != nil) ? DiffSyntax.highlight(text, language: language) : nil
            file.lines.append(.init(id: lineID, kind: kind, text: text, old: old, new: new, styled: styled))
        }

        for bytes in diff.utf8.split(separator: 10, omittingEmptySubsequences: false) {
            let line = String(decoding: bytes.last == 13 ? bytes.dropLast() : bytes[...], as: UTF8.self)
            if line.hasPrefix("diff --git ") {
                finishFile()
                let marker = line.range(of: " \"b/") ?? line.range(of: " b/")
                let name = marker.map { String(line[line.index(after: $0.lowerBound)...]) } ?? line
                file = DiffFile(id: files.count, path: gitPath(name, prefixed: true))
                inHunk = false
            } else if file.id >= 0 {
                if line.hasPrefix("@@ ") {
                    let parts = line.split(separator: " ", maxSplits: 3)
                    guard parts.count >= 3 else { continue }
                    func start(_ token: Substring) -> Int {
                        Int(token.dropFirst().prefix(while: { $0.isNumber })) ?? 0
                    }
                    old = start(parts[1])
                    new = start(parts[2])
                    language = DiffSyntax.Language(path: file.path)
                    inHunk = true
                    append(.hunk, line)
                } else if inHunk {
                    switch line.first {
                    case "+":
                        append(.added, String(line.dropFirst()), new: new)
                        new += 1
                        file.added += 1
                    case "-":
                        append(.removed, String(line.dropFirst()), old: old)
                        old += 1
                        file.removed += 1
                    case " ":
                        append(.context, String(line.dropFirst()), old: old, new: new)
                        old += 1
                        new += 1
                    case "\\":
                        if let last = file.lines.indices.last { file.lines[last].noTrailingNewline = true }
                    default: break
                    }
                } else if line.hasPrefix("--- "), !line.hasPrefix("--- /dev/null") {
                    file.oldPath = gitPath(String(line.dropFirst(4)), prefixed: true)
                    file.path = file.oldPath ?? file.path
                } else if line.hasPrefix("+++ "), !line.hasPrefix("+++ /dev/null") {
                    file.path = gitPath(String(line.dropFirst(4)), prefixed: true)
                } else if line.hasPrefix("rename to ") || line.hasPrefix("copy to ") {
                    file.path = gitPath(String(line.split(separator: " ", maxSplits: 2).last ?? ""), prefixed: false)
                } else if line.hasPrefix("new file mode") {
                    file.isNew = true
                } else if line.hasPrefix("deleted file mode") {
                    file.isDeleted = true
                } else if line.hasPrefix("Binary files") || line == "GIT binary patch" {
                    append(.note, "二进制文件")
                }
            }
        }
        finishFile()
        return files
    }

    // Git quotes control characters and, by default, non-ASCII path bytes as C escapes.
    private static func gitPath(_ field: String, prefixed: Bool) -> String {
        let name = field.prefix(while: { $0 != "\t" })
        var path = String(name)
        if name.first == "\"", name.last == "\"" {
            var bytes: [UInt8] = []
            var input = name.dropFirst().dropLast().utf8.makeIterator()
            let escapes: [UInt8: UInt8] = [97: 7, 98: 8, 116: 9, 110: 10, 118: 11, 102: 12, 114: 13]
            while let byte = input.next() {
                if byte == 92, let next = input.next() {
                    if (48...51).contains(next), let b = input.next(), let c = input.next(),
                       (48...55).contains(b), (48...55).contains(c) {
                        bytes.append((next - 48) * 64 + (b - 48) * 8 + (c - 48))
                    } else {
                        bytes.append(escapes[next] ?? next)
                    }
                } else {
                    bytes.append(byte)
                }
            }
            path = String(decoding: bytes, as: UTF8.self)
        }
        return prefixed && (path.hasPrefix("a/") || path.hasPrefix("b/")) ? String(path.dropFirst(2)) : path
    }
}
