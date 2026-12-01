import Darwin
import Foundation

/// Builds a handoff from the discovered session's recent conversation or indexed summary.
public enum SessionDistiller {
    static let tailBytes = 64 * 1024

    static func transcript(at path: String, under root: URL) -> URL? {
        guard path.hasPrefix("/"), URL(fileURLWithPath: path).pathExtension == "jsonl" else { return nil }
        let file = URL(fileURLWithPath: path).resolvingSymlinksInPath().standardizedFileURL
        let directory = root.resolvingSymlinksInPath().standardizedFileURL
        return file.path.hasPrefix(directory.path + "/") && file.pathExtension == "jsonl" ? file : nil
    }

    public static func distill(_ session: ExternalAgentSession) async -> ContextCapsuleWire {
        await Task.detached(priority: .userInitiated) { draft(from: session) }.value
    }

    static func draft(from session: ExternalAgentSession) -> ContextCapsuleWire {
        let title = bounded(redact(session.title), bytes: 512)
        var messages = session.transcriptURL.map { messagesFromTail($0, agent: session.agent) } ?? []
        if messages.isEmpty { messages = [session.summaryPreview ?? ""] }
        // Codex may record the same turn as both a response item and a display event.
        let uniqueTurns = messages.enumerated().filter { $0.offset == 0 || messages[$0.offset - 1] != $0.element }
        let lines = redact(uniqueTurns.map(\.element).joined(separator: "\n")).components(separatedBy: .newlines)
            .map { $0.trimmingCharacters(in: .whitespacesAndNewlines) }.filter { !$0.isEmpty }
        let recent = lines.suffix(40)
        func matching(_ pattern: String) -> [String] {
            var seen = Set<String>()
            let matches = recent.filter { $0.range(of: pattern, options: .regularExpression) != nil }
                .map { bounded($0, bytes: 384) }.filter { seen.insert($0).inserted }
            return Array(matches.suffix(8))
        }

        var files = [String]()
        for line in recent {
            let text = bounded(line, bytes: 2048)
            for match in fileReference.matches(in: text, range: NSRange(text.startIndex..., in: text)) {
                if let range = Range(match.range, in: text) {
                    let path = bounded(String(text[range]), bytes: 256)
                    if !files.contains(path) { files.append(path) }
                    if files.count == 12 { break }
                }
            }
            if files.count == 12 { break }
        }
        let summary = recent.suffix(6).map { bounded($0, bytes: 680) }.joined(separator: "\n")
        return ContextCapsuleWire(
            sourceAgent: bounded(redact(session.agent), bytes: 128),
            sourceSessionID: bounded(redact(session.id), bytes: 256), sourceTitle: title,
            distilledSummary: summary.isEmpty ? title : summary,
            decisions: matching(#"(?i)\b(decision|decided|agreed|we chose)\b|决定|决策|已选|确定采用"#),
            constraints: matching(#"(?i)\b(constraint|must|mustn't|never|required|do not|only)\b|约束|必须|禁止|不得|只能"#),
            referencedFiles: files,
            openQuestions: matching(#"(?i)[?？]$|\b(open question|unresolved)\b|待确认|待解决"#)
        )
    }

    // Read a regular file by descriptor so a missing or replaced transcript falls back to its index entry.
    private static func messagesFromTail(_ url: URL, agent: String) -> [String] {
        let fd = open(url.path, O_RDONLY | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC)
        guard fd >= 0 else { return [] }
        let file = FileHandle(fileDescriptor: fd, closeOnDealloc: true)
        defer { try? file.close() }
        var info = stat()
        guard fstat(fd, &info) == 0, info.st_mode & S_IFMT == S_IFREG, info.st_size > 0 else { return [] }
        let offset = max(0, info.st_size - Int64(tailBytes))
        do {
            try file.seek(toOffset: UInt64(offset))
            guard let bytes = try file.read(upToCount: tailBytes) else { return [] }
            // A partial JSON record (including a split UTF-8 character) simply fails to decode.
            return bytes.split(separator: 0x0A).suffix(160).compactMap { line in
                guard let record = (try? JSONSerialization.jsonObject(with: Data(line))) as? [String: Any] else { return nil }
                return conversationText(record, agent: agent)
            }
        } catch { return [] }
    }

    private static func conversationText(_ row: [String: Any], agent: String) -> String? {
        let type = row["type"] as? String
        let message: [String: Any]
        if agent == "codex", let payload = row["payload"] as? [String: Any] {
            if type == "event_msg", ["user_message", "agent_message"].contains(payload["type"] as? String ?? "") {
                return payload["message"] as? String
            }
            guard type == "response_item", payload["type"] as? String == "message",
                  ["user", "assistant"].contains(payload["role"] as? String ?? "") else { return nil }
            message = payload
        } else {
            guard agent == "claude", ["user", "assistant"].contains(type ?? "") else { return nil }
            message = row["message"] as? [String: Any] ?? row
        }
        if let content = message["content"] as? String { return content }
        return (message["content"] as? [[String: Any]])?.compactMap { block in
            guard ["text", "input_text", "output_text"].contains(block["type"] as? String ?? "") else { return nil }
            return block["text"] as? String
        }.joined(separator: "\n")
    }

    private static let fileReference = try! NSRegularExpression(
        pattern: #"(?<![\w./-])(?:/|\.\.?/)?(?:[\w.+@-]+/)*(?:[\w.+-]+\.(?:swift|rs|py|tsx?|jsx?|go|java|kt|dart|[ch]pp|[chm]|mm|jsonl?|md|toml|ya?ml|sh|sql|html|css|txt|lock|plist|xcconfig)|Makefile|Dockerfile|Gemfile)\b"#,
        options: [.caseInsensitive]
    )

    private static let secrets = [
        #"(?is)-----BEGIN [^-]*PRIVATE KEY-----.*?(?:-----END [^-]*PRIVATE KEY-----|\z)"#,
        #"(?i)\b(?:bearer|basic)\s+[a-z0-9._~+/=-]+"#,
        #"(?i)\b(?:sk-|gh[pousr]_|github_pat_|xox[baprs]-|qsvc_|qclaim_|AIza|AKIA|ASIA)[a-z0-9._-]+"#,
        #"\beyJ[\w-]+\.[\w-]+\.[\w-]+\b|(?i)\b[0-9a-f]{64}\b"#,
        #"(?i)://[^/\s:@]+:[^/\s@]+@"#,
        #"(?i)(?:--[\w-]*(?:api[_-]?key|token|secret|password|passwd|credential)\s+|["']?\b[\w.-]*(?:api[_-]?key|token|secret|password|passwd|authorization|credential)["']?\s*[:=]\s*)(?:"(?:\\.|[^"\\])*(?:"|\z)|'(?:\\.|[^'\\])*(?:'|\z)|\[REDACTED\]|[^\s,;\]}]+)"#
    ].map { try! NSRegularExpression(pattern: $0) }

    static func redact(_ text: String) -> String {
        secrets.reduce(text) { result, expression in
            expression.stringByReplacingMatches(in: result, range: NSRange(result.startIndex..., in: result),
                                                withTemplate: "[REDACTED]")
        }
    }

    private static func bounded(_ text: String, bytes: Int) -> String {
        guard text.utf8.count > bytes else { return text }
        return UTF8ChunkDecoder.decodeTailSlice(Data(text.utf8.prefix(bytes)), skipLeadingContinuations: false) + "…"
    }
}
