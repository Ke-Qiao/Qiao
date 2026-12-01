import SwiftUI

/// Renders `text` with case/diacritic-insensitive matches of `query` highlighted in semibold + subtle accent tint.
public struct HighlightedText: View {
    public let text: String
    public let query: String
    public var baseWeight: Font.Weight = .regular

    public init(_ text: String, query: String, baseWeight: Font.Weight = .regular) {
        self.text = text
        self.query = query
        self.baseWeight = baseWeight
    }

    nonisolated public static func matchRanges(in text: String, query: String) -> [Range<String.Index>] {
        matchRanges(in: text, needle: query.trimmingCharacters(in: .whitespacesAndNewlines))
    }

    nonisolated static func matchRanges(in text: String, needle: String) -> [Range<String.Index>] {
        guard !needle.isEmpty, !text.isEmpty else { return [] }

        var ranges: [Range<String.Index>] = []
        var searchStart = text.startIndex
        while searchStart < text.endIndex,
              let found = text.range(
                  of: needle,
                  options: [.caseInsensitive, .diacriticInsensitive],
                  range: searchStart..<text.endIndex
              ),
              !found.isEmpty {
            ranges.append(found)
            searchStart = found.upperBound
        }
        return ranges
    }

    public var body: some View {
        let ranges = Self.matchRanges(in: text, query: query)
        if ranges.isEmpty {
            Text(text)
                .fontWeight(baseWeight)
        } else {
            Text(buildAttributed(ranges: ranges))
        }
    }

    private func buildAttributed(ranges: [Range<String.Index>]) -> AttributedString {
        var result = AttributedString()
        var cursor = text.startIndex

        for match in ranges {
            if cursor < match.lowerBound {
                var plain = AttributedString(text[cursor..<match.lowerBound])
                plain.inlinePresentationIntent = nil
                result.append(plain)
            }
            var highlighted = AttributedString(text[match])
            highlighted.backgroundColor = Color.accentColor.opacity(0.18)
            highlighted.inlinePresentationIntent = .stronglyEmphasized
            result.append(highlighted)
            cursor = match.upperBound
        }

        if cursor < text.endIndex {
            let tail = AttributedString(text[cursor..<text.endIndex])
            result.append(tail)
        }
        return result
    }
}
