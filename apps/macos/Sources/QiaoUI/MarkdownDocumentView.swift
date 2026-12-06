import SwiftUI

enum MarkdownColumnAlignment: Equatable {
    case left, center, right
}

struct MarkdownListItem: Equatable {
    let indent: Int
    let number: Int?
    var text: String
}

enum MarkdownBlock: Equatable {
    case heading(level: Int, text: String)
    case paragraph(String)
    case thematicBreak
    case codeBlock(language: String?, code: String)
    case table(headers: [String], alignments: [MarkdownColumnAlignment], rows: [[String]])
    case unorderedList([MarkdownListItem])
    case orderedList([MarkdownListItem])
    case blockquote([MarkdownBlock])

    var isList: Bool {
        switch self {
        case .orderedList, .unorderedList: true
        default: false
        }
    }
}

enum MarkdownDocumentParser {
    static func parse(_ text: String) -> [MarkdownBlock] {
        parse(text, quoteDepth: 0)
    }

    private static func parse(_ text: String, quoteDepth: Int) -> [MarkdownBlock] {
        let rawLines = text.split(omittingEmptySubsequences: false, whereSeparator: \.isNewline)
        let lines = rawLines.map(String.init)
        var blocks: [MarkdownBlock] = []
        var paragraph: [String] = []
        var index = 0

        func flushParagraph() {
            if !paragraph.isEmpty {
                blocks.append(.paragraph(paragraph.joined(separator: "\n")))
                paragraph.removeAll(keepingCapacity: true)
            }
        }

        while index < lines.count {
            let line = lines[index]
            let trimmed = line.trimmingCharacters(in: .whitespaces)
            index += 1
            if trimmed.isEmpty {
                flushParagraph()
            } else if let fence = Fence(line) {
                flushParagraph()
                let start = index
                while index < lines.count && !fence.closes(lines[index]) { index += 1 }
                let code = start < index ? String(text[rawLines[start].startIndex..<rawLines[index - 1].endIndex]) : ""
                blocks.append(.codeBlock(language: fence.language, code: code))
                if index < lines.count { index += 1 }
            } else if let heading = line.prefixMatch(of: /[ ]{0,3}(#{1,6})(?:[ \t]+(.*)|$)/) {
                flushParagraph()
                let title = String(heading.2 ?? "").replacingOccurrences(
                    of: #"(?:^|[ \t]+)#+[ \t]*$"#, with: "", options: .regularExpression
                )
                blocks.append(.heading(level: heading.1.count, text: title))
            } else if isThematicBreak(trimmed) {
                flushParagraph()
                blocks.append(.thematicBreak)
            } else if let headers = tableCells(line), index < lines.count,
                      let dividers = tableCells(lines[index]), dividers.count == headers.count,
                      let alignments = tableAlignments(dividers) {
                flushParagraph()
                index += 1
                var rows: [[String]] = []
                while index < lines.count, let cells = tableCells(lines[index]) {
                    var row = Array(cells.prefix(headers.count))
                    row += Array(repeating: "", count: headers.count - row.count)
                    rows.append(row)
                    index += 1
                }
                blocks.append(.table(headers: headers, alignments: alignments, rows: rows))
            } else if let first = listItem(line) {
                flushParagraph()
                var items = [first]
                while index < lines.count {
                    let next = lines[index]
                    if isThematicBreak(next.trimmingCharacters(in: .whitespaces)) { break }
                    if let item = listItem(next) {
                        guard (item.number == nil) == (first.number == nil) else { break }
                        items.append(item)
                    } else if let previous = items.last, indentation(next) > previous.indent,
                              !next.trimmingCharacters(in: .whitespaces).isEmpty, Fence(next) == nil {
                        items[items.count - 1].text += "\n" + next.trimmingCharacters(in: .whitespaces)
                    } else {
                        break
                    }
                    index += 1
                }
                blocks.append(first.number == nil ? .unorderedList(items) : .orderedList(items))
            } else if quoteDepth < 32, let quote = quoteText(line) {
                flushParagraph()
                var quoted = [quote]
                while index < lines.count, let next = quoteText(lines[index]) {
                    quoted.append(next)
                    index += 1
                }
                blocks.append(.blockquote(parse(quoted.joined(separator: "\n"), quoteDepth: quoteDepth + 1)))
            } else {
                paragraph.append(line)
            }
        }
        flushParagraph()
        return blocks
    }

    private struct Fence {
        let marker: Character
        let length: Int
        let language: String?

        init?(_ line: String) {
            let content = line.drop(while: { $0 == " " })
            guard content.startIndex.utf16Offset(in: line) <= 3, let marker = content.first,
                  marker == "`" || marker == "~" else { return nil }
            let marks = content.prefix(while: { $0 == marker })
            guard marks.count >= 3 else { return nil }
            let info = content[marks.endIndex...]
            guard marker != "`" || !info.contains("`") else { return nil }
            self.marker = marker
            length = marks.count
            language = info.split(whereSeparator: \.isWhitespace).first.map(String.init)
        }

        func closes(_ line: String) -> Bool {
            let content = line.drop(while: { $0 == " " })
            guard content.startIndex.utf16Offset(in: line) <= 3 else { return false }
            let marks = content.prefix(while: { $0 == marker })
            return marks.count >= length && content[marks.endIndex...].allSatisfy(\.isWhitespace)
        }
    }

    private static func isThematicBreak(_ line: String) -> Bool {
        guard let mark = line.first, mark == "-" || mark == "*" || mark == "_" else { return false }
        var count = 0
        for character in line {
            if character == mark { count += 1 }
            else if !character.isWhitespace { return false }
        }
        return count >= 3
    }

    private static func quoteText(_ line: String) -> String? {
        guard let match = line.prefixMatch(of: /[ ]{0,3}>[ \t]?(.*)/) else { return nil }
        return String(match.1)
    }

    private static func indentation(_ line: String) -> Int {
        line.prefix(while: { $0 == " " || $0 == "\t" }).reduce(0) { $1 == "\t" ? ($0 / 4 + 1) * 4 : $0 + 1 }
    }

    private static func listItem(_ line: String) -> MarkdownListItem? {
        guard let match = line.wholeMatch(of: /[ \t]*(?:[-*+]|([0-9]{1,9})[.)])(?:[ \t]+(.*)|$)/) else { return nil }
        return MarkdownListItem(indent: indentation(line), number: match.1.flatMap { Int($0) }, text: String(match.2 ?? ""))
    }

    private static func tableAlignments(_ dividers: [String]) -> [MarkdownColumnAlignment]? {
        var result: [MarkdownColumnAlignment] = []
        for divider in dividers {
            guard divider.wholeMatch(of: /:?-+:?/) != nil else { return nil }
            result.append(divider.hasSuffix(":") ? (divider.hasPrefix(":") ? .center : .right) : .left)
        }
        return result
    }

    private static func tableCells(_ line: String) -> [String]? {
        guard line.contains("|") else { return nil }
        let trimmed = line.trimmingCharacters(in: .whitespaces)
        var cells: [String] = []
        var cell = ""
        var escaped = false
        var endsInPipe = false
        for character in trimmed {
            endsInPipe = false
            if escaped {
                if character != "|" { cell.append("\\") }
                cell.append(character)
                escaped = false
            } else if character == "\\" {
                escaped = true
            } else if character == "|" {
                cells.append(cell.trimmingCharacters(in: .whitespaces))
                cell = ""
                endsInPipe = true
            } else {
                cell.append(character)
            }
        }
        guard !cells.isEmpty else { return nil }
        if escaped { cell.append("\\") }
        if !endsInPipe { cells.append(cell.trimmingCharacters(in: .whitespaces)) }
        if trimmed.hasPrefix("|") { cells.removeFirst() }
        return cells.isEmpty ? nil : cells
    }
}

// Every statement must parse before a local preview is shown.
struct MermaidFlowchart: Equatable {
    enum Direction: String { case LR, TD, TB, RL }

    struct Node: Equatable, Identifiable {
        let id: String
        let label: String
    }

    struct Edge: Equatable {
        let from: String
        let to: String
        let label: String?
    }

    let direction: Direction
    let nodes: [Node]
    let edges: [Edge]
}

enum MermaidFlowchartParser {
    static func parse(_ source: String) -> MermaidFlowchart? {
        let statements = source.split(whereSeparator: \.isNewline)
            .map { $0.trimmingCharacters(in: .whitespaces) }
            .filter { !$0.isEmpty && !$0.hasPrefix("%%") }
            .flatMap { splitStatements($0) }
        guard let first = statements.first,
              let header = first.wholeMatch(of: /(?:flowchart|graph)\s+(LR|TD|TB|RL)/),
              let direction = MermaidFlowchart.Direction(rawValue: String(header.1)) else { return nil }
        var ids: [String] = []
        var labels: [String: String] = [:]
        var edges: [MermaidFlowchart.Edge] = []

        func record(_ node: (id: String, label: String?)) {
            if labels[node.id] == nil { ids.append(node.id) }
            labels[node.id] = node.label ?? labels[node.id] ?? node.id
        }

        for statement in statements.dropFirst() {
            var rest = statement[...]
            guard var previous = readNode(&rest) else { return nil }
            record(previous)
            while !rest.isEmpty {
                let label: String?
                if rest.hasPrefix("-->") {
                    rest = rest.dropFirst(3).drop(while: \.isWhitespace)
                    if rest.first == "|" {
                        guard let end = rest.dropFirst().firstIndex(of: "|") else { return nil }
                        label = unquote(rest[rest.index(after: rest.startIndex)..<end])
                        rest = rest[rest.index(after: end)...].drop(while: \.isWhitespace)
                    } else {
                        label = nil
                    }
                } else if rest.hasPrefix("--"), rest.dropFirst(2).first?.isWhitespace == true,
                          let arrow = rest.dropFirst(2).range(of: "-->") {
                    let value = unquote(rest[rest.index(rest.startIndex, offsetBy: 2)..<arrow.lowerBound])
                    guard !value.isEmpty else { return nil }
                    label = value
                    rest = rest[arrow.upperBound...].drop(while: \.isWhitespace)
                } else {
                    return nil
                }
                guard let next = readNode(&rest) else { return nil }
                record(next)
                edges.append(.init(from: previous.id, to: next.id, label: label))
                previous = next
            }
        }
        guard ids.count >= 2, !edges.isEmpty else { return nil }
        return MermaidFlowchart(direction: direction, nodes: ids.map { .init(id: $0, label: labels[$0] ?? $0) }, edges: edges)
    }

    // Mermaid accepts semicolons between statements and inside labels.
    private static func splitStatements(_ line: String) -> [String] {
        var start = line.startIndex
        var statements: [String] = []
        var quote = false
        var closer: Character?
        for index in line.indices {
            let character = line[index]
            if character == "\"" { quote.toggle() }
            guard !quote else { continue }
            if let closing = closer {
                if character == closing { closer = nil }
            } else {
                switch character {
                case "[": closer = "]"
                case "{": closer = "}"
                case "(": closer = ")"
                case "|": closer = "|"
                case ";":
                    statements.append(line[start..<index].trimmingCharacters(in: .whitespaces))
                    start = line.index(after: index)
                default: break
                }
            }
        }
        statements.append(line[start...].trimmingCharacters(in: .whitespaces))
        return statements.filter { !$0.isEmpty }
    }

    private static func unquote(_ value: Substring) -> String {
        let text = value.trimmingCharacters(in: .whitespaces)
        if text.count >= 2, text.first == "\"", text.last == "\"" {
            return String(text.dropFirst().dropLast())
        }
        return text
    }

    private static func readNode(_ rest: inout Substring) -> (id: String, label: String?)? {
        guard let match = rest.prefixMatch(of: /\w+(?:-\w+)*/) else { return nil }
        let id = String(match.output)
        guard !["subgraph", "end", "direction", "classDef", "class", "style", "linkStyle", "click"].contains(id) else {
            return nil
        }
        rest = rest[match.range.upperBound...].drop(while: \.isWhitespace)
        let closer: Character
        switch rest.first {
        case "[": closer = "]"
        case "(": closer = ")"
        case "{": closer = "}"
        default: return (id, nil)
        }
        rest = rest.dropFirst()
        let label: String
        if rest.first == "\"" {
            rest = rest.dropFirst()
            guard let end = rest.firstIndex(of: "\"") else { return nil }
            label = String(rest[..<end])
            rest = rest[rest.index(after: end)...]
        } else {
            guard let end = rest.firstIndex(of: closer) else { return nil }
            label = String(rest[..<end])
            rest = rest[end...]
        }
        guard rest.first == closer else { return nil }
        rest = rest.dropFirst().drop(while: \.isWhitespace)
        return (id, label)
    }
}

struct MarkdownDocumentView: View {
    private let blocks: [MarkdownBlock]

    init(_ text: String) {
        blocks = MarkdownDocumentParser.parse(text)
    }

    private init(blocks: [MarkdownBlock]) {
        self.blocks = blocks
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            ForEach(blocks.indices, id: \.self) { index in
                blockView(blocks[index])
                    .padding(.top, spacing(before: index))
            }
        }
        .font(Typo.body)
        .textSelection(.enabled)
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    private func spacing(before index: Int) -> CGFloat {
        guard index > 0 else { return 0 }
        if case .heading(let level, _) = blocks[index] { return level <= 2 ? Space.xl : Space.l }
        if blocks[index].isList && blocks[index - 1].isList { return Space.xs }
        return Space.m
    }

    @ViewBuilder
    private func blockView(_ block: MarkdownBlock) -> some View {
        switch block {
        case let .heading(level, text):
            RichText(text)
                .font(headingFont(level))
                .accessibilityAddTraits(.isHeader)
        case .paragraph(let text):
            RichText(text).lineSpacing(3)
        case .thematicBreak:
            Divider()
        case let .codeBlock(language, source):
            MarkdownCodeCard(language: language, source: source)
                .id(source)
        case let .table(headers, alignments, rows):
            MarkdownTableView(headers: headers, alignments: alignments, rows: rows)
        case .unorderedList(let items), .orderedList(let items):
            VStack(alignment: .leading, spacing: Space.xs) {
                ForEach(items.indices, id: \.self) { index in
                    let item = items[index]
                    HStack(alignment: .firstTextBaseline, spacing: Space.s) {
                        Text(verbatim: item.number.map { "\($0)." } ?? "•")
                            .monospacedDigit().foregroundStyle(.secondary)
                        RichText(item.text)
                    }
                    .padding(.leading, CGFloat(item.indent) * Space.xs)
                }
            }
        case .blockquote(let quoted):
            MarkdownDocumentView(blocks: quoted)
                .padding(.vertical, Space.s)
                .padding(.horizontal, Space.m)
                .background(Palette.well, in: RoundedRectangle(cornerRadius: Radius.control))
                .overlay(alignment: .leading) {
                    Capsule().fill(Color.accentColor.opacity(0.55)).frame(width: 3)
                }
        }
    }

    private func headingFont(_ level: Int) -> Font {
        switch level {
        case 1: Typo.display
        case 2: .title3.weight(.semibold)
        case 3: Typo.title
        case 4: .headline
        case 5: Typo.bodyEmphasis
        default: Typo.callout.weight(.medium)
        }
    }
}

private struct MarkdownTableView: View {
    let headers: [String]
    let alignments: [MarkdownColumnAlignment]
    let rows: [[String]]

    var body: some View {
        ScrollView(.horizontal, showsIndicators: true) {
            Grid(horizontalSpacing: 0, verticalSpacing: 0) {
                row(headers, header: true)
                ForEach(rows.indices, id: \.self) { index in
                    row(rows[index], header: false)
                }
            }
            .clipShape(RoundedRectangle(cornerRadius: Radius.control))
            .overlay { RoundedRectangle(cornerRadius: Radius.control).strokeBorder(Palette.hairline) }
        }
    }

    private func row(_ cells: [String], header: Bool) -> some View {
        GridRow {
            ForEach(cells.indices, id: \.self) { index in
                RichText(cells[index])
                    .font(header ? Typo.bodyEmphasis : Typo.body)
                    .padding(.horizontal, Space.s).padding(.vertical, 6)
                    .frame(maxWidth: 300, maxHeight: .infinity, alignment: alignment(alignments[index]))
                    .background(header ? Palette.well : Palette.tile)
                    .overlay(alignment: .trailing) { Rectangle().fill(Palette.hairline).frame(width: 1) }
                    .overlay(alignment: .bottom) { Rectangle().fill(Palette.hairline).frame(height: 1) }
            }
        }
    }

    private func alignment(_ value: MarkdownColumnAlignment) -> Alignment {
        switch value {
        case .left: .leading
        case .center: .center
        case .right: .trailing
        }
    }
}

private struct MarkdownCodeCard: View {
    let language: String?
    let source: String
    private let graph: MermaidFlowchart?
    @State private var showSource = false
    @State private var copyCount = 0

    init(language: String?, source: String) {
        self.language = language
        self.source = source
        graph = language?.lowercased() == "mermaid" ? MermaidFlowchartParser.parse(source) : nil
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack(spacing: Space.s) {
                Text(verbatim: language?.lowercased() == "mermaid" ? "Mermaid 流程图" : language?.uppercased() ?? "代码")
                    .font(Typo.sectionHeader)
                    .lineLimit(1)
                Spacer(minLength: Space.xs)
                if graph != nil {
                    Picker("Mermaid 显示方式", selection: $showSource) {
                        Text("流程图").tag(false)
                        Text("源码").tag(true)
                    }
                    .labelsHidden().pickerStyle(.segmented).controlSize(.small).fixedSize()
                }
                Button {
                    if Platform.copy(source) { copyCount += 1 }
                } label: {
                    Label(copyCount > 0 ? "已复制" : "复制", systemImage: copyCount > 0 ? "checkmark" : "doc.on.doc")
                }
                .font(Typo.caption).buttonStyle(.borderless)
                .help("复制代码")
                .task(id: copyCount) {
                    guard copyCount > 0 else { return }
                    do { try await Task.sleep(for: .seconds(2)) } catch { return }
                    copyCount = 0
                }
            }
            .padding(.horizontal, Space.s).padding(.vertical, 6)
            .background(Palette.well)
            Divider()
            if let graph, !showSource {
                MermaidFlowPreview(graph: graph).padding(Space.s)
            } else {
                ScrollView(.horizontal, showsIndicators: true) {
                    Text(verbatim: source)
                        .font(Typo.mono)
                        .fixedSize(horizontal: true, vertical: true)
                        .textSelection(.enabled)
                        .padding(Space.s)
                }
            }
        }
        .background(Palette.tile)
        .clipShape(RoundedRectangle(cornerRadius: Radius.row))
        .overlay { RoundedRectangle(cornerRadius: Radius.row).strokeBorder(Palette.hairline) }
    }
}

/// A stage and all of its outgoing branches share a row. Long labels wrap inside the inspector.
private struct MermaidFlowPreview: View {
    let graph: MermaidFlowchart
    let outgoing: [String: [MermaidFlowchart.Edge]]
    let labels: [String: String]
    let stages: [MermaidFlowchart.Node]

    init(graph: MermaidFlowchart) {
        self.graph = graph
        let outgoing = Dictionary(grouping: graph.edges, by: \.from)
        let destinations = Set(graph.edges.map(\.to))
        self.outgoing = outgoing
        labels = Dictionary(uniqueKeysWithValues: graph.nodes.map { ($0.id, $0.label) })
        stages = graph.nodes.filter { outgoing[$0.id] != nil || !destinations.contains($0.id) }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: Space.m) {
            ForEach(stages) { node in
                if let branches = outgoing[node.id] {
                    let vertical = graph.direction == .TD || graph.direction == .TB
                    let layout = vertical ? AnyLayout(VStackLayout(alignment: .leading, spacing: Space.xs))
                        : AnyLayout(HStackLayout(spacing: Space.s))
                    layout {
                        if graph.direction != .RL { card(node.label) }
                        VStack(alignment: .leading, spacing: Space.xs) {
                            ForEach(branches.indices, id: \.self) { index in
                                let edge = branches[index]
                                layout {
                                    if graph.direction != .RL { arrow(edge) }
                                    card(labels[edge.to] ?? edge.to)
                                    if graph.direction == .RL { arrow(edge) }
                                }
                            }
                        }
                        if graph.direction == .RL { card(node.label) }
                    }
                } else {
                    card(node.label)
                }
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .accessibilityLabel("流程图")
    }

    private func card(_ label: String) -> some View {
        Text(verbatim: label).font(Typo.bodyEmphasis)
            .fixedSize(horizontal: false, vertical: true)
            .padding(.horizontal, Space.s).padding(.vertical, 5)
            .background(Palette.well, in: RoundedRectangle(cornerRadius: Radius.control))
            .overlay { RoundedRectangle(cornerRadius: Radius.control).strokeBorder(Palette.hairline) }
    }

    private func arrow(_ edge: MermaidFlowchart.Edge) -> some View {
        VStack(spacing: 2) {
            if let label = edge.label {
                Text(verbatim: label).font(Typo.caption).fixedSize(horizontal: false, vertical: true)
            }
            Image(systemName: arrowName).imageScale(.small)
                .accessibilityLabel("指向")
        }
        .foregroundStyle(.secondary)
    }

    private var arrowName: String {
        switch graph.direction {
        case .TD, .TB: "arrow.down"
        case .RL: "arrow.left"
        case .LR: "arrow.right"
        }
    }
}
