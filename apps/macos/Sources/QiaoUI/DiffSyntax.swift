import SwiftUI

/// Single-line lexical colouring. Unknown file types keep the system text colour.
enum DiffSyntax {
    enum Style { case keyword, string, comment, type }

    struct Token: Equatable, Sendable {
        let range: Range<String.Index>
        let style: Style
    }

    enum Language: CaseIterable, Sendable {
        case swift, rust, javascript, typescript, python, json, toml, markdown

        init?(path: String) {
            switch (path as NSString).pathExtension.lowercased() {
            case "swift": self = .swift
            case "rs": self = .rust
            case "js", "jsx", "mjs", "cjs": self = .javascript
            case "ts", "tsx", "mts", "cts": self = .typescript
            case "py", "pyi": self = .python
            case "json", "jsonc": self = .json
            case "toml": self = .toml
            case "md", "markdown", "mdx": self = .markdown
            default: return nil
            }
        }

        fileprivate var words: (keywords: String, types: String) {
            switch self {
            case .swift:
                ("actor async await break case catch class defer do else enum extension false fileprivate for func guard if import in init is let nil override private protocol public return self some static struct switch throw throws true try var where while", "Any Bool Character Double Float Int String UInt Void")
            case .rust:
                ("as async await break const continue crate dyn else enum extern false fn for if impl in let loop match mod move mut pub ref return self static struct super trait true type unsafe use where while", "bool char f32 f64 i8 i16 i32 i64 i128 isize str u8 u16 u32 u64 u128 usize")
            case .javascript, .typescript:
                ("abstract as async await break case catch class const constructor continue declare default delete else enum export extends false finally for from function if implements import in instanceof interface let new null of private public readonly return static super switch this throw true try type typeof undefined var while yield", "any bigint boolean never number object string symbol unknown void")
            case .python:
                ("and as assert async await break case class continue def del elif else except False finally for from global if import in is lambda match None nonlocal not or pass raise return True try while with yield", "bool bytes dict float int list object set str tuple")
            case .json: ("false null true", "")
            case .toml: ("false true inf nan", "")
            case .markdown: ("", "")
            }
        }

        fileprivate var pattern: String {
            if self == .markdown {
                return #"(?<comment><!--.*?(?:-->|$))|(?<keyword>^\s{0,3}#{1,6}(?=\s)|^\s*(?:[-*+]|\d+\.)\s)|(?<string>\x60+[^\x60]*\x60+)|(?<type>\[[^\]]+\]\([^)]+\))"#
            }
            let comment = (self == .python || self == .toml) ? "#.*" : #"//.*|/\*.*?(?:\*/|$)"#
            let strings = #""(?:\\.|[^"\\])*"?|'(?:\\.|[^'\\])*'?|\x60(?:\\.|[^\x60\\])*\x60?"#
            var fields = ["(?<comment>" + comment + ")"]
            if self == .json { fields.append(#"(?<type>"(?:\\.|[^"\\])*"(?=\s*:))"#) }
            if self == .toml { fields.append(#"(?<type>^\s*\[{1,2}[^\]]+\]{1,2}|[\w.-]+(?=\s*=))"#) }
            fields.append("(?<string>" + strings + ")")
            fields.append(#"(?<word>\b[A-Za-z_][A-Za-z_0-9]*\b)"#)
            return fields.joined(separator: "|")
        }
    }

    private struct Rules {
        let regex: NSRegularExpression
        let keywords: Set<Substring>
        let types: Set<Substring>
        init(_ language: Language) {
            regex = try! NSRegularExpression(pattern: language.pattern)
            keywords = Set(language.words.keywords.split(separator: " "))
            types = Set(language.words.types.split(separator: " "))
        }
    }
    private static let rules = Dictionary(uniqueKeysWithValues: Language.allCases.map { ($0, Rules($0)) })

    private static let colors: [Style: Color] = [
        .keyword: Palette.dynamic(light: NSColor(srgbRed: 0.43, green: 0.16, blue: 0.55, alpha: 1),
                                  dark: NSColor(srgbRed: 0.9, green: 0.66, blue: 0.96, alpha: 1)),
        .string: Palette.dynamic(light: NSColor(srgbRed: 0.57, green: 0.24, blue: 0.09, alpha: 1),
                                 dark: NSColor(srgbRed: 1, green: 0.74, blue: 0.57, alpha: 1)),
        .type: Palette.dynamic(light: NSColor(srgbRed: 0.05, green: 0.36, blue: 0.44, alpha: 1),
                               dark: NSColor(srgbRed: 0.56, green: 0.85, blue: 0.92, alpha: 1)),
        .comment: .secondary
    ]

    static func highlight(_ text: String, language: Language?) -> AttributedString? {
        let spans = tokens(in: text, language: language)
        guard !spans.isEmpty else { return nil }
        var result = AttributedString()
        var cursor = text.startIndex
        for span in spans {
            result.append(AttributedString(text[cursor..<span.range.lowerBound]))
            var token = AttributedString(text[span.range])
            token.foregroundColor = colors[span.style]
            result.append(token)
            cursor = span.range.upperBound
        }
        result.append(AttributedString(text[cursor...]))
        return result
    }

    static func tokens(in text: String, language: Language?) -> [Token] {
        guard let language, let rules = rules[language], !text.isEmpty else { return [] }
        var tokens: [Token] = []
        rules.regex.enumerateMatches(in: text, range: NSRange(text.startIndex..., in: text)) { match, _, _ in
            guard let match, let range = Range(match.range, in: text) else { return }
            let word = text[range]
            let style: Style
            if match.range(withName: "comment").location != NSNotFound { style = .comment }
            else if match.range(withName: "string").location != NSNotFound { style = .string }
            else if (language == .json || language == .toml || language == .markdown),
                    match.range(withName: "type").location != NSNotFound { style = .type }
            else if language == .markdown || rules.keywords.contains(word) { style = .keyword }
            else if rules.types.contains(word) || word.first?.isUppercase == true { style = .type }
            else { return }
            tokens.append(Token(range: range, style: style))
        }
        return tokens
    }
}
