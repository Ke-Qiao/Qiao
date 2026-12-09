import QiaoKit
import SwiftUI

// MARK: - Diff Views

struct ParsedDiffContent<Content: View>: View {
    let diff: String
    @ViewBuilder let content: (DiffDocument) -> Content
    private struct Input: Equatable {
        let text: String
        static func == (lhs: Self, rhs: Self) -> Bool { lhs.text.utf8.elementsEqual(rhs.text.utf8) }
    }
    @State private var loaded: (source: Input, document: DiffDocument)?

    var body: some View {
        let input = Input(text: diff)
        return Group {
            if let loaded, loaded.source == input {
                content(loaded.document)
            } else {
                ProgressView("正在读取差异…").controlSize(.small).padding()
            }
        }
        .task(id: input) {
            let document = await DiffParser.shared.parse(diff)
            if !Task.isCancelled { loaded = (input, document) }
        }
    }
}

struct DiffFileList: View {
    let document: DiffDocument
    @State private var collapsed: Set<Int> = []

    var body: some View {
        LazyVStack(alignment: .leading, spacing: 12) {
            ForEach(document.previewFiles) { file in
                VStack(alignment: .leading, spacing: 0) {
                    DiffFileHeader(file: file, collapsed: collapsed.contains(file.id)) {
                        if !collapsed.insert(file.id).inserted { collapsed.remove(file.id) }
                    }
                    if !collapsed.contains(file.id) {
                        Divider()
                        ForEach(file.lines) { line in DiffLineRow(line: line) }
                            .textSelection(.enabled)
                    }
                }
                .background(Palette.tile, in: RoundedRectangle(cornerRadius: Radius.row))
                .clipShape(RoundedRectangle(cornerRadius: Radius.row))
            }
            if document.hiddenPreviewLines > 0 {
                Text("还有 \(document.hiddenPreviewLines) 行未显示").font(.caption).foregroundStyle(.secondary)
            }
        }
    }
}

private struct DiffFileHeader: View {
    let file: DiffFile
    let collapsed: Bool
    var match: Range<String.Index>?
    var quote: (() -> Void)?
    var agents: [String] = []
    let toggle: () -> Void

    var body: some View {
        HStack(spacing: 7) {
            Button(action: toggle) {
                Image(systemName: "chevron.right")
                    .rotationEffect(.degrees(collapsed ? 0 : 90))
                    .frame(width: 18, height: 18)
            }
            .accessibilityLabel(collapsed ? "展开文件" : "折叠文件")
            Button(action: quote ?? toggle) {
                HStack {
                    DiffCodeText(text: file.path, match: match)
                        .fontWeight(.semibold)
                    if file.isNew { Text("新文件").foregroundStyle(.green) }
                    if file.isDeleted { Text("已删除").foregroundStyle(.red) }
                    InlineAttributionPills(agents: agents)
                    Spacer(minLength: 4)
                    DiffStatLabel(insertions: file.added, deletions: file.removed)
                }
                .contentShape(Rectangle())
            }
            .help(quote == nil ? "展开或折叠文件" : "将文件路径加入返工反馈")
        }
        .buttonStyle(.plain)
        .font(.system(size: 12, design: .monospaced))
        .padding(.horizontal, 8)
        .padding(.vertical, 6)
        .background(Palette.tile)
    }
}

private struct DiffCodeText: View {
    let text: String
    var styled: AttributedString?
    var match: Range<String.Index>?
    @Environment(\.colorScheme) private var scheme

    var body: Text {
        guard match != nil else {
            if let styled { return Text(styled) }
            return Text(verbatim: text.isEmpty ? " " : text)
        }
        var value = styled ?? AttributedString(text)
        if let match, let span = Range(match, in: value) {
            value[span].backgroundColor = Color.yellow.opacity(scheme == .dark ? 0.37 : 0.55)
            value[span].foregroundColor = .primary
        }
        return Text(value)
    }
}

private struct DiffLineRow: View {
    enum Gutter { case compact, unified, old, new }
    let line: DiffLine
    var columns: Gutter = .compact
    var match: Range<String.Index>?
    var commentLabel: String?
    var quote: ((_ number: Int, _ oldSide: Bool) -> Void)?

    var body: some View {
        if line.kind == .hunk || line.kind == .note {
            DiffCodeText(text: line.text, match: match)
                .font(.system(size: 11, design: .monospaced))
                .foregroundStyle(.secondary)
                .padding(.horizontal, 10).padding(.vertical, 4)
                .frame(maxWidth: .infinity, alignment: .leading)
                .background(Color.accentColor.opacity(0.05))
        } else {
            HStack(alignment: .firstTextBaseline, spacing: 0) {
                switch columns {
                case .compact: gutter(line.new ?? line.old, oldSide: line.new == nil)
                case .unified:
                    gutter(line.old, oldSide: true)
                    gutter(line.new, oldSide: false)
                case .old: gutter(line.old, oldSide: true)
                case .new: gutter(line.new, oldSide: false)
                }
                Text(line.kind == .added ? "+" : line.kind == .removed ? "−" : " ")
                    .foregroundStyle(line.kind == .added ? Color.green : .red)
                    .frame(width: 15)
                let code = DiffCodeText(text: line.text, styled: line.styled, match: match)
                    .fixedSize(horizontal: false, vertical: true)
                    .frame(maxWidth: .infinity, alignment: .leading)
                if let quote {
                    code.textSelection(.enabled).contentShape(Rectangle()).onTapGesture {
                        let oldSide = columns == .old || line.new == nil
                        if let number = oldSide ? line.old : line.new { quote(number, oldSide) }
                    }
                } else {
                    code
                }
                if line.noTrailingNewline {
                    Image(systemName: "return").foregroundStyle(.secondary)
                        .help("文件末尾没有换行").accessibilityLabel("文件末尾没有换行")
                }
            }
            .font(.system(size: 12, design: .monospaced))
            .padding(.trailing, 6).padding(.vertical, 1)
            .background(line.kind == .added ? Palette.added : line.kind == .removed ? Palette.removed : .clear)
        }
    }

    @ViewBuilder private func gutter(_ number: Int?, oldSide: Bool) -> some View {
        let label = Text(number.map(String.init) ?? "")
            .font(.system(size: 11, design: .monospaced)).foregroundStyle(.secondary)
            .frame(minWidth: 32, alignment: .trailing).padding(.trailing, 4)
        if let number, let quote {
            Button { quote(number, oldSide) } label: { label.contentShape(Rectangle()) }
                .buttonStyle(.plain)
                .help(commentLabel ?? "引用第 \(number) 行")
        } else {
            label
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
                                .font(.system(size: 10, weight: .bold))
                            Text("回到最新")
                                .font(.system(size: 11, weight: .medium))
                        }
                        .padding(.horizontal, 9)
                        .padding(.vertical, 4)
                        .background(.regularMaterial, in: Capsule())
                        .overlay { Capsule().strokeBorder(Palette.hairline, lineWidth: 0.5) }
                    }
                    .buttonStyle(.plain)
                    .padding(10)
                }
            }
        }
        .frame(height: height, alignment: .topLeading)
        .background(Palette.well, in: RoundedRectangle(cornerRadius: Radius.row, style: .continuous))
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
    let ui: UIState
    @State private var query = ""
    @State private var sideBySide = false
    @State private var recipientID: Int64?
    @Environment(\.dismiss) private var dismiss

    public init(store: WorkbenchStore, taskID: Int64, ui: UIState = UIState()) {
        self.store = store
        self.taskID = taskID
        self.ui = ui
    }

    private var source: DiffPresentationSource? {
        if let review = store.taskReviews[taskID] { return .committedReview(review) }
        if let live = store.liveTaskWork[taskID] {
            let status = store.snapshot?.tasks.first { $0.id == taskID }?.status ?? "claimed"
            return .liveWorktree(live, taskStatus: status)
        }
        return nil
    }

    public var body: some View {
        Group {
            if let source, let task = store.snapshot?.tasks.first(where: { $0.id == taskID }),
               let runID = store.selectedRunID {
                ParsedDiffContent(diff: source.rawDiff) { document in
                    DiffReviewContent(store: store, ui: ui, task: task, runID: runID, source: source, document: document,
                                      query: $query, sideBySide: $sideBySide, recipientID: $recipientID)
                        .id(ObjectIdentifier(document))
                }
            } else {
                VStack {
                    ContentUnavailableView("暂无可审查的差异", systemImage: "doc.text.magnifyingglass")
                    Button("完成") { dismiss() }.keyboardShortcut(.cancelAction)
                }
                .padding()
            }
        }
        .frame(minWidth: 860, idealWidth: 1080, minHeight: 600, idealHeight: 760)
        .focusedSceneValue(\.diffFindUI, ui)
    }
}

private struct DiffReviewContent: View {
    let store: WorkbenchStore
    let ui: UIState
    let task: TaskWire
    let runID: UUID
    let source: DiffPresentationSource
    let document: DiffDocument
    @Binding var query: String
    @Binding var sideBySide: Bool
    @Binding var recipientID: Int64?

    @Environment(\.dismiss) private var dismiss
    private enum Field { case find, feedback }
    @FocusState private var focus: Field?
    @State private var findSelection: TextSelection?
    @State private var feedbackSelection: TextSelection?
    @State private var collapsed: Set<Int> = []
    @State private var selectedFileID: Int?
    @State private var search = DiffSearchResults(hits: [])
    @State private var rows: [DiffDisplayRow] = []
    @State private var renderedLayout: DiffLayout?
    @State private var jump: DiffAnchor?
    @State private var quoteFeedback: UIState.Toast?
    @State private var approval: ApprovalTarget?
    @State private var inlineIndex: InlineDiffIndex?
    @State private var commentLocation: InlineCommentLocation?
    @State private var error: String?

    private var layout: DiffLayout { DiffLayout(sideBySide: sideBySide, collapsed: collapsed) }
    private var hit: DiffSearchHit? { search.selected }
    private var targets: [TaskWire] { store.snapshot?.feedbackRecipients(for: task) ?? [] }
    private var recipient: TaskWire? { targets.first { $0.id == recipientID } ?? targets.first }
    private var draftKey: DiffSheetItem { .init(id: recipient?.id ?? task.id, runID: runID) }
    private var delivery: ApprovalTarget? {
        if case .committedReview(let review) = source { return ApprovalTarget(store: store, review: review) }
        return nil
    }

    private var currentIndex: InlineDiffIndex? {
        inlineIndex?.candidate == delivery ? inlineIndex : nil
    }

    var body: some View {
        VStack(spacing: 0) {
            toolbar
            Divider()
            ScrollViewReader { proxy in
                HStack(spacing: 0) {
                    if document.files.count >= 3 {
                        DiffFileJumpSidebar(files: document.files, selectedFileID: selectedFileID ?? document.files.first?.id) { file in
                            reveal(.file(file.id), file: file.id)
                        }
                        .frame(width: 228)
                        Divider()
                    }
                    if document.files.isEmpty {
                        ContentUnavailableView("暂无可显示的差异", systemImage: "doc.text.magnifyingglass",
                                               description: Text(source.isLive ? "工作树当前没有未提交改动。" : "未找到差异补丁。"))
                    } else {
                        VStack(spacing: 0) {
                            if sideBySide {
                                HStack(spacing: 0) {
                                    Text("修改前").frame(maxWidth: .infinity)
                                    Text("修改后").frame(maxWidth: .infinity)
                                }
                                .font(.caption).foregroundStyle(.secondary).padding(.vertical, 4)
                                Divider()
                            }
                            ScrollView {
                                LazyVStack(alignment: .leading, spacing: 0) {
                                    ForEach(rows) { row in
                                        rowView(row, file: document.files[row.fileID])
                                            .id(row.id)
                                    }
                                    if source.isTruncated {
                                        Text("差异超过 256 KiB，仅显示已读取的部分。").font(.caption).padding()
                                    }
                                }
                            }
                        }
                        .background(Palette.canvas)
                    }
                }
                .frame(maxWidth: .infinity, maxHeight: .infinity)
                .task(id: layout) {
                    let requested = layout
                    let updated = await document.rows(for: requested)
                    guard !Task.isCancelled else { return }
                    rows = updated
                    renderedLayout = requested
                }
                .task(id: ScrollRequest(anchor: jump, ready: renderedLayout == layout)) {
                    guard let jump, renderedLayout == layout else { return }
                    await Task.yield()
                    guard !Task.isCancelled else { return }
                    proxy.scrollTo(jump, anchor: .center)
                    self.jump = nil
                }
            }
            Divider()
            if let index = currentIndex, store.backendCapabilities.contains(.reviseComments)
                || store.inlineComments[index.candidate]?.isEmpty == false {
                InlineDiffCommentsView(store: store, candidate: index.candidate) { receipt in
                    guard store.selectedRunID == runID else { return }
                    ui.toast = .init(message: "已将评论发给 \(receipt.revisedTasks.count) 个编码任务")
                    dismiss()
                }
            }
            decisionBar
        }
        .task(id: delivery) {
            inlineIndex = nil
            guard let delivery else { return }
            do {
                if let attribution = try await store.diffAttribution(for: delivery) {
                    let index = await Task.detached(priority: .userInitiated) { [document] in
                        InlineDiffIndex(document: document, attribution: attribution, candidate: delivery)
                    }.value
                    if !Task.isCancelled { inlineIndex = index }
                }
            } catch { if !Task.isCancelled { self.error = error.localizedDescription } }
        }
        .task(id: query) {
            let result = await document.matches(for: query)
            guard !Task.isCancelled else { return }
            search = DiffSearchResults(hits: result)
            revealHit()
        }
        .onChange(of: sideBySide) { _, _ in revealHit() }
        .onChange(of: ui.diffSearchFocusToken) { _, _ in focusFind() }
        .onChange(of: draftKey) { _, _ in feedbackSelection = nil }
        .sheet(item: $approval) { ApprovalDeliverySheet(store: store, target: $0) }
        .sheet(item: $commentLocation) { InlineCommentEditor(location: $0, targets: targets, store: store) }
    }

    private struct ScrollRequest: Equatable {
        let anchor: DiffAnchor?
        let ready: Bool
    }

    private var toolbar: some View {
        VStack(spacing: 10) {
            HStack(spacing: 10) {
                RoleGlyph(agent: task.agent, size: 28)
                VStack(alignment: .leading, spacing: 2) {
                    Text(store.nodeTitle(for: task)).font(.headline)
                    Text(source.subtitle(fileCount: document.files.count)).font(.caption).foregroundStyle(.secondary)
                }
                Spacer()
                DiffStatLabel(insertions: document.additions, deletions: document.deletions)
                if source.isLive {
                    Button { Task { await store.refreshLiveWorkSnapshot(for: task) } } label: {
                        Label("刷新工作树", systemImage: "arrow.clockwise")
                    }.labelStyle(.iconOnly)
                }
                Button("完成") { dismiss() }.keyboardShortcut(.cancelAction)
            }
            HStack(spacing: 8) {
                Button(action: focusFind) { Label("在差异中查找", systemImage: "magnifyingglass") }
                    .buttonStyle(.plain).keyboardShortcut("f").help("在差异中查找 (⌘F)")
                TextField("查找文件或代码", text: $query, selection: $findSelection)
                    .textFieldStyle(.roundedBorder).focused($focus, equals: .find)
                    .onSubmit { navigate(1) }
                    .accessibilityLabel("在差异中查找")
                if !query.isEmpty {
                    Text("\(hit == nil ? 0 : search.index + 1) / \(search.hits.count)").monospacedDigit().font(.caption)
                }
                Button { navigate(-1) } label: { Label("上一个匹配", systemImage: "chevron.up") }
                    .keyboardShortcut("g", modifiers: [.command, .shift])
                    .disabled(hit == nil)
                Button { navigate(1) } label: { Label("下一个匹配", systemImage: "chevron.down") }
                    .keyboardShortcut("g")
                    .disabled(hit == nil)
                Picker("差异布局", selection: $sideBySide) {
                    Text("统一").tag(false)
                    Text("并排").tag(true)
                }
                .pickerStyle(.segmented).labelsHidden().fixedSize()
                let allCollapsed = !document.files.isEmpty && collapsed.count == document.files.count
                Button(allCollapsed ? "全部展开" : "全部折叠") {
                    collapsed = allCollapsed ? [] : Set(document.files.map(\.id))
                }
                .disabled(document.files.isEmpty)
            }
            .labelStyle(.iconOnly)
        }
        .padding(12)
    }

    private func navigate(_ offset: Int) {
        search.move(by: offset)
        revealHit()
    }

    private func focusFind() {
        focus = .find
        findSelection = TextSelection(range: query.startIndex..<query.endIndex)
    }

    private func revealHit() {
        if let hit { reveal(sideBySide ? hit.pairedAnchor : hit.anchor, file: hit.fileID) }
    }

    private func reveal(_ anchor: DiffAnchor, file: Int) {
        selectedFileID = file
        collapsed.remove(file)
        jump = anchor
    }

    @ViewBuilder private func rowView(_ row: DiffDisplayRow, file: DiffFile) -> some View {
        switch row.content {
        case .header:
            DiffFileHeader(file: file, collapsed: collapsed.contains(file.id),
                           match: hit?.anchor == row.id ? hit?.range : nil, quote: { quote(file.path, nil) },
                           agents: currentIndex?.fileAgents[file.id] ?? []) {
                if !collapsed.insert(file.id).inserted { collapsed.remove(file.id) }
            }
            .padding(.top, 5)
        case .unified(let line):
            lineView(line, file: file, columns: .unified)
        case .pair(let pair):
            if let line = pair.left, line.kind == .hunk || line.kind == .note {
                lineView(line, file: file, columns: .unified)
            } else {
                HStack(alignment: .top, spacing: 0) {
                    column(pair.left, file: file, side: .old)
                    Divider()
                    column(pair.right, file: file, side: .new)
                }
            }
        }
    }

    private func column(_ line: DiffLine?, file: DiffFile, side: DiffLineRow.Gutter) -> some View {
        Group {
            if let line { lineView(line, file: file, columns: side) }
            else { Color.clear.frame(height: 1) }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    @ViewBuilder private func lineView(_ line: DiffLine, file: DiffFile, columns: DiffLineRow.Gutter) -> some View {
        let location = currentIndex?.locations[line.id]
        let canComment = store.backendCapabilities.contains(.reviseComments)
        let match = hit?.anchor == .line(line.id) ? hit?.range : nil
        if line.kind == .hunk, let location {
            Button { commentLocation = location } label: {
                HStack(spacing: 6) {
                    DiffLineRow(line: line, columns: columns, match: match)
                    InlineAttributionPills(agents: location.agents, ambiguous: location.automaticTask == nil)
                    if canComment { Image(systemName: "text.bubble").font(.caption) }
                }
                .padding(.trailing, 8).contentShape(Rectangle())
            }
            .buttonStyle(.plain).disabled(!canComment).help("为这个差异块添加评论")
        } else {
            HStack(spacing: 3) {
                DiffLineRow(line: line, columns: columns, match: match,
                            commentLabel: canComment ? location.map { "为 \($0.lineLabel) 添加行内评论" } : nil) { number, oldSide in
                    if let location, canComment { commentLocation = location }
                    else { quote(oldSide ? file.oldPath ?? file.path : file.path, number) }
                }
                if let location, currentIndex?.attributedStarts.contains(line.id) == true {
                    InlineAttributionPills(agents: location.agents, ambiguous: location.automaticTask == nil)
                }
            }
        }
    }

    private func quote(_ path: String, _ number: Int?) {
        let key = draftKey
        ui.quote(path: path, line: number, into: key)
        focus = .feedback
        quoteFeedback = .init(message: "已加入引用")
    }

    private var decisionBar: some View {
        let targets = targets
        let target = recipient
        let key = draftKey
        let draft = ui.reviseDraft(for: key)
        let approvalTarget = delivery
        let canSend = !source.isLive && (!task.isIntegrator || approvalTarget != nil)
            && target.map { store.snapshot?.canRevise($0) == true } == true
        let expected = target.flatMap { store.taskReviews[$0.id]?.attempt }
        return VStack(alignment: .leading, spacing: Space.s) {
            HStack(spacing: Space.s) {
                Text("返工反馈").font(Typo.bodyEmphasis)
                if targets.count > 1, let target {
                    Picker("交给", selection: Binding(get: { target.id }, set: { recipientID = $0 })) {
                        ForEach(targets) { Text("#\($0.id) \(store.nodeTitle(for: $0))").tag($0.id) }
                    }.fixedSize()
                } else if let target, target.id != task.id {
                    Text("交给 #\(target.id) \(store.nodeTitle(for: target))").font(.caption)
                }
                if let quoteFeedback {
                    Label(quoteFeedback.message, systemImage: "checkmark").font(.caption).foregroundStyle(.secondary)
                        .task(id: quoteFeedback.id) {
                            // AppKit initially selects the whole field when the line-number click moves focus.
                            await Task.yield()
                            if !Task.isCancelled, focus == .feedback {
                                feedbackSelection = TextSelection(insertionPoint: draft.wrappedValue.endIndex)
                            }
                            try? await Task.sleep(for: .seconds(1.5))
                            if !Task.isCancelled { self.quoteFeedback = nil }
                        }
                }
                Spacer()
                if let approvalTarget {
                    Button("批准并交付…") { approval = approvalTarget }
                        .buttonStyle(.borderedProminent).disabled(store.isPerformingAction)
                }
                if canSend, let target {
                    Button("发送返工反馈") {
                        guard let expected else { return }
                        let submitted = draft.wrappedValue
                        Task {
                            guard store.selectedRunID == runID,
                                  approvalTarget?.isCurrent(in: store) != false,
                                  store.taskReviews[target.id]?.attempt == expected else { return }
                            do {
                                try await store.reviseCodingTask(taskID: target.id, expectedAttempt: expected, feedback: submitted)
                                if draft.wrappedValue == submitted { draft.wrappedValue = "" }
                                if store.selectedRunID == runID {
                                    ui.revisePreviewTaskID = nil
                                    ui.toast = .init(message: "已将反馈发给任务 #\(target.id)")
                                    dismiss()
                                }
                            } catch { self.error = error.localizedDescription }
                        }
                    }
                    .disabled(expected == nil || draft.wrappedValue.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                              || store.isPerformingAction)
                } else if approvalTarget == nil {
                    Text(currentIndex == nil ? "点文件名或行号引用" : "点文件名加入引用")
                        .font(Typo.caption)
                        .foregroundStyle(.secondary)
                }
            }
            TextField("填写返工反馈", text: draft, selection: $feedbackSelection, axis: .vertical)
                .lineLimit(1...5).textFieldStyle(.roundedBorder)
                .focused($focus, equals: .feedback)
                .accessibilityLabel("返工反馈")
                .help(currentIndex == nil ? "点击文件名或行号引用到反馈" : "可引用文件名或上下文行")
            if let error { Text(error).font(.caption).foregroundStyle(.red).textSelection(.enabled) }
        }
        .padding(.horizontal, Space.l)
        .padding(.vertical, Space.m)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(Palette.tile)
        .task(id: canSend && expected == nil ? target?.id : nil) {
            if canSend, expected == nil, let target { await store.loadReview(taskID: target.id) }
        }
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
        let shape = RoundedRectangle(cornerRadius: Radius.control, style: .continuous)
        Button(action: action) {
            HStack(alignment: .firstTextBaseline, spacing: Space.s) {
                Text(statusBadge.text)
                    .font(Typo.mono.bold())
                    .foregroundStyle(statusBadge.tint)
                    .frame(width: 12)

                VStack(alignment: .leading, spacing: Space.xs) {
                    Text(file.fileName)
                        .font(Typo.callout.weight(isSelected ? .semibold : .regular))
                        .foregroundStyle(.primary)
                        .lineLimit(1)
                        .truncationMode(.middle)
                    HStack(alignment: .firstTextBaseline, spacing: Space.xs) {
                        if !file.directory.isEmpty {
                            Text(file.directory)
                                .font(Typo.mono)
                                .foregroundStyle(.secondary)
                                .lineLimit(1)
                                .truncationMode(.middle)
                        }
                        Spacer(minLength: 0)
                        DiffStatLabel(insertions: file.added, deletions: file.removed)
                            .fixedSize(horizontal: true, vertical: false)
                    }
                }
            }
            .padding(.horizontal, Space.s)
            .padding(.vertical, Space.s)
            .background(
                isSelected ? Palette.sidebarSelection : (hovering ? Palette.sidebarHover : Color.clear),
                in: shape
            )
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .help(file.path)
        .onHover { hovering = $0 }
    }
}
