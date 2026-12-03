import Darwin
import Foundation

/// Only root string assignments belong to the operator proxy. Keep the rest of the document verbatim.
struct OperatorProxyFile {
    private static let keys = ["worker_proxy", "worker_no_proxy"]
    private let text: String
    private var values: [String: String] = [:]
    private var assignments: [String: (value: Range<String.Index>, line: Range<String.Index>)] = [:]

    var configuration: WorkerProxyConfiguration? {
        guard let proxy = values["worker_proxy"] else { return nil }
        let mode: WorkerProxyConfiguration.Mode = switch proxy {
        case "direct": .direct
        case "inherit": .inherit
        default: .custom
        }
        return .init(mode: mode, url: mode == .custom ? proxy : "", noProxy: values["worker_no_proxy"] ?? "")
    }

    init(_ text: String) throws {
        self.text = text
        var cursor = text.startIndex
        while cursor < text.endIndex {
            let line = cursor
            while cursor < text.endIndex, text[cursor].isWhitespace { cursor = text.index(after: cursor) }
            guard cursor < text.endIndex, text[cursor] != "[" else { break }
            if text[cursor] == "#" {
                cursor = Self.afterLine(in: text, at: cursor)
                continue
            }
            let keyStart = cursor
            while cursor < text.endIndex, text[cursor] != "=" {
                if text[cursor] == "'" || text[cursor] == "\"" {
                    cursor = try Self.quotedEnd(in: text, at: cursor)
                } else {
                    guard !text[cursor].isNewline else { throw Self.formatError }
                    cursor = text.index(after: cursor)
                }
            }
            let key = text[keyStart..<cursor].trimmingCharacters(in: .whitespaces)
            guard cursor < text.endIndex else { throw Self.formatError }
            cursor = text.index(after: cursor)
            while cursor < text.endIndex, text[cursor] == " " || text[cursor] == "\t" { cursor = text.index(after: cursor) }
            let start = cursor
            var depth = 0
            // Bracketed values and multiline strings can themselves contain lines that look like assignments.
            while cursor < text.endIndex {
                let c = text[cursor]
                if c == "'" || c == "\"" {
                    cursor = try Self.quotedEnd(in: text, at: cursor)
                    continue
                }
                if depth == 0 && (c == "#" || c.isNewline) { break }
                if c == "#" { cursor = Self.afterLine(in: text, at: cursor); continue }
                if c == "[" || c == "{" { depth += 1 }
                if c == "]" || c == "}" { depth -= 1 }
                cursor = text.index(after: cursor)
            }
            guard depth == 0 else { throw Self.formatError }
            let next = Self.afterLine(in: text, at: cursor)
            // Quoted TOML keys can contain escapes. A dotted key remains nested.
            let name: String
            if (key.first == "\"" || key.first == "'"), try Self.quotedEnd(in: key, at: key.startIndex) == key.endIndex {
                name = try Self.decodeString(key[...])
            } else { name = key }
            if Self.keys.contains(name) {
                var end = cursor
                while end > start, text[text.index(before: end)].isWhitespace { end = text.index(before: end) }
                let range = start..<end
                guard values[name] == nil else { throw Self.formatError }
                values[name] = try Self.decodeString(text[range])
                // Keep a trailing comment and blank lines even when removing a setting.
                let beginning = text[..<keyStart].lastIndex(where: \.isNewline).map { text.index(after: $0) } ?? line
                let removeEnd = cursor < text.endIndex && text[cursor] == "#" ? end : next
                assignments[name] = (range, beginning..<removeEnd)
            }
            cursor = next
        }
    }

    func updating(proxy: String?, bypass: String?) throws -> String {
        var edits: [(Range<String.Index>, String)] = []
        var additions = ""
        let newline = text.contains("\r\n") ? "\r\n" : "\n"
        for (key, setting) in zip(Self.keys, [proxy, bypass]) {
            let quoted = try setting.map { value in
                let encoder = JSONEncoder()
                encoder.outputFormatting = .withoutEscapingSlashes
                return String(decoding: try encoder.encode(value), as: UTF8.self)
            }
            if let assignment = assignments[key] {
                edits.append((quoted == nil ? assignment.line : assignment.value, quoted ?? ""))
            } else if let quoted {
                additions += "\(key) = \(quoted)\(newline)"
            }
        }
        // Apply edits against the original indices, including any non-ASCII text in the document.
        var result = additions
        var start = text.startIndex
        for (range, replacement) in edits.sorted(by: { $0.0.lowerBound < $1.0.lowerBound }) {
            result += text[start..<range.lowerBound] + replacement
            start = range.upperBound
        }
        return result + text[start...]
    }

    private static var formatError: QiaoAPIError {
        .init(code: "invalid_config", message: "无法更新 config.toml，请检查顶层代理设置的 TOML 格式。")
    }

    private static func afterLine(in text: String, at index: String.Index) -> String.Index {
        text[index...].firstIndex(where: \.isNewline).map { text.index(after: $0) } ?? text.endIndex
    }

    private static func quotedEnd(in text: String, at start: String.Index) throws -> String.Index {
        let quote = text[start]
        let multiline = text[start...].hasPrefix(String(repeating: String(quote), count: 3))
        var index = text.index(start, offsetBy: multiline ? 3 : 1)
        while index < text.endIndex {
            let c = text[index]
            index = text.index(after: index)
            if c == "\\", quote == "\"" {
                guard index < text.endIndex else { throw formatError }
                index = text.index(after: index)
            } else if c == quote {
                if !multiline { return index }
                var count = 1
                while index < text.endIndex, text[index] == quote {
                    index = text.index(after: index)
                    count += 1
                }
                if count >= 3 { return index }
            } else if !multiline && c.isNewline { throw formatError }
        }
        throw formatError
    }

    private static func decodeString(_ value: Substring) throws -> String {
        guard let quote = value.first, quote == "'" || quote == "\"", value.last == quote else { throw formatError }
        let delimiter = value.hasPrefix(String(repeating: String(quote), count: 3)) ? 3 : 1
        guard value.count >= delimiter * 2 else { throw formatError }
        var body = value.dropFirst(delimiter).dropLast(delimiter)
        if delimiter == 3, body.first?.isNewline == true { body = body.dropFirst() }
        guard quote == "\"", body.contains("\\") else { return String(body) }
        let escapes: [Character: Character] = ["b": "\u{8}", "t": "\t", "n": "\n", "f": "\u{c}",
                                               "r": "\r", "\"": "\"", "\\": "\\"]
        var decoded = ""
        while let c = body.popFirst() {
            guard c == "\\" else { decoded.append(c); continue }
            guard let escape = body.popFirst() else { throw formatError }
            if let escaped = escapes[escape] {
                decoded.append(escaped)
            } else if escape == "U" || escape == "u" {
                let digits = escape == "U" ? 8 : 4
                let hex = body.prefix(digits)
                guard hex.count == digits, let code = UInt32(hex, radix: 16), let scalar = UnicodeScalar(code) else { throw formatError }
                decoded.unicodeScalars.append(scalar)
                body = body.dropFirst(digits)
            } else if delimiter == 3 && escape.isWhitespace {
                while body.first?.isWhitespace == true { body = body.dropFirst() }
            } else { throw formatError }
        }
        return decoded
    }

    static func read(_ url: URL) throws -> Self? {
        let fd = open(url.path, O_RDONLY | O_CLOEXEC | O_NOFOLLOW | O_NONBLOCK)
        guard fd >= 0 else {
            if errno == ENOENT { return nil }
            throw POSIXError(.init(rawValue: errno) ?? .EIO)
        }
        let file = FileHandle(fileDescriptor: fd, closeOnDealloc: true)
        defer { try? file.close() }
        var info = stat()
        guard fstat(fd, &info) == 0, info.st_mode & S_IFMT == S_IFREG, info.st_size <= 1_048_576 else { throw formatError }
        let data = try file.read(upToCount: 1_048_577) ?? Data()
        guard data.count <= 1_048_576, let text = String(data: data, encoding: .utf8) else { throw formatError }
        return try Self(text)
    }

    static func write(_ text: String, to url: URL) throws {
        let parent = url.deletingLastPathComponent()
        try FileManager.default.createDirectory(at: parent, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
        // mkstemp creates mode 0600 before any credentials reach disk. Rename publishes the complete edit.
        var template = Array(parent.appendingPathComponent(".config-XXXXXX").path.utf8CString)
        let fd = mkstemp(&template)
        guard fd >= 0 else { throw POSIXError(.init(rawValue: errno) ?? .EIO) }
        defer { unlink(template) }
        let file = FileHandle(fileDescriptor: fd, closeOnDealloc: true)
        try file.write(contentsOf: Data(text.utf8))
        try file.close()
        guard rename(template, url.path) == 0 else { throw POSIXError(.init(rawValue: errno) ?? .EIO) }
    }
}
