import AppKit
import QiaoKit
import SwiftUI
import UniformTypeIdentifiers

extension TimelineSpanWire {
    var attemptLabel: String {
        let node = NodeNaming.known[nodeSlug] ?? nodeSlug
        return "\(node) · 第 \(attempt) 次"
    }
}

extension EnvironmentValues {
    @Entry var previewFlightTimeline: TimelineWire?
}

/// Horizontal positions come from the recorded UTC clock, including its gaps.
struct FlightPlot {
    struct Marker: Identifiable {
        let id: String
        let ms: Double
        let label: String
        let attempt: TimelineSpanWire.ID?
    }

    let origin: Date?
    let duration: Double
    let markers: [Marker]

    @MainActor init(_ timeline: TimelineWire, events: [RunEventWire], activity: [TimelineSpanWire.ID: TaskActivityStreamState],
                    developerMode: Bool = true) {
        let start = timeline.runStartedAt.flatMap(Self.date)
        origin = start
        duration = Double(timeline.totalDurationMs)
        func marker(_ timestamp: String, _ id: String, _ label: String, attempt: TimelineSpanWire.ID? = nil) -> Marker? {
            guard let start, let date = Self.date(timestamp) else { return nil }
            let ms = (date.timeIntervalSince(start) * 1000).rounded()
            guard ms >= 0, ms <= Double(timeline.totalDurationMs) else { return nil }
            return Marker(id: id, ms: ms, label: label, attempt: attempt)
        }
        let run = events.compactMap { event in
            let task = event.taskID.map { developerMode ? "#\($0)" : "任务 \($0)" }
            let summary = developerMode ? ActivityView.verb(event) : FriendlyActivityCopy.summary(for: event)
            return marker(event.timestamp, "event-\(event.seq)", [task, summary]
                .compactMap { $0 }.joined(separator: " · "))
        }
        let turns = timeline.spans.flatMap { span in
            // Replay keeps the start marker so scrubbing between start and finish shows the in-flight action.
            (activity[span.id]?.events ?? []).compactMap { event in
                let label = developerMode
                    ? "\(span.attemptLabel) · \(AgentActivityTimeline.summary(for: event))"
                    : "任务 \(span.taskID) · \(span.attemptLabel) · \(FriendlyActivityCopy.summary(for: event))"
                return marker(event.timestamp, "activity-\(span.taskID)-\(span.attempt)-\(event.seq)", label, attempt: span.id)
            }
        }
        markers = (run + turns).sorted { $0.ms < $1.ms }
    }

    private static func date(_ text: String) -> Date? {
        TimeFormat.date(text) ?? (try? Date(text, strategy: .iso8601))
    }

    func fraction(_ ms: Double) -> Double {
        duration > 0 ? min(1, max(0, ms / duration)) : 0
    }

    func segment(start: String?, length: UInt64) -> ClosedRange<Double>? {
        guard let origin, let start, let date = Self.date(start) else { return nil }
        let offset = (date.timeIntervalSince(origin) * 1000).rounded()
        return fraction(offset)...fraction(offset + Double(length))
    }

    func markers(at ms: Double) -> ArraySlice<Marker> {
        // Simultaneous parallel transitions should all be readable at the same cursor.
        var low = 0, high = markers.count
        while low < high {
            let middle = low + (high - low) / 2
            if markers[middle].ms <= ms { low = middle + 1 } else { high = middle }
        }
        guard low > 0 else { return [] }
        var first = low - 1
        while first > 0, markers[first - 1].ms == markers[low - 1].ms { first -= 1 }
        return markers[first..<low]
    }

    static func time(_ ms: Double) -> String {
        if ms < 1000 { return "\(ms.formatted(.number.precision(.fractionLength(0)))) ms" }
        return Duration.seconds(ms / 1000).formatted(.units(allowed: [.hours, .minutes, .seconds],
                                                             width: .narrow, fractionalPart: .show(length: 1)))
    }
}

struct FlightRecorderView: View {
    let store: WorkbenchStore
    let run: RunRecord
    @Environment(\.previewFlightTimeline) private var previewFlightTimeline
    @State private var timeline: TimelineWire?
    @State private var capsule: ContextCapsuleWire?
    @State private var selected: TimelineSpanWire.ID?
    @State private var activity: [TimelineSpanWire.ID: TaskActivityStreamState] = [:]
    @State private var error: String?
    @State private var capsuleError: String?
    @State private var reload = 0

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: Space.m) {
                if let timeline = previewFlightTimeline ?? timeline {
                    FlightChart(timeline: timeline, events: store.events, activity: activity, selected: $selected,
                                developerMode: store.developerMode)
                    if let capsule {
                        DisclosureGroup("会话胶囊 · \(capsule.sourceTitle)") {
                            Text(capsule.distilledSummary).frame(maxWidth: .infinity, alignment: .leading).textSelection(.enabled)
                        }
                        .font(Typo.body)
                        .padding(Space.l)
                        .tileSurface(cornerRadius: Radius.card)
                    }
                } else if error == nil {
                    if store.isPreview || !store.backendCapabilities.contains(.timeline) {
                        ContentUnavailableView("暂无时间线", systemImage: "clock")
                    } else { ProgressView("正在读取回放…") }
                }
                if let error = error ?? capsuleError {
                    Text(error).foregroundStyle(.red).textSelection(.enabled)
                    Button("重新读取") { reload += 1 }
                }
            }
            .padding(.horizontal, Space.xl).padding(.vertical, Space.m)
        }
        .task(id: reload) {
            do {
                let draft = try await store.savedCapsule(for: run)
                try Task.checkCancellation()
                capsule = draft
                capsuleError = nil
            } catch { if !Task.isCancelled { capsuleError = error.localizedDescription } }
        }
        .task(id: reload) {
            if previewFlightTimeline == nil { await followRecording() }
        }
    }

    private func followRecording() async {
        error = nil
        var previous: [TimelineSpanWire.ID: TimelineSpanWire] = [:]
        var lastCursor: Int64?
        do {
            while !Task.isCancelled {
                let cursor = store.snapshot?.cursor
                // New activity can arrive without a run event. A terminal run can also be reopened for revision.
                if lastCursor == nil || cursor != lastCursor || timeline?.runEndedAt == nil {
                    let sample = try await store.flightTimeline(for: run)
                    try Task.checkCancellation()
                    timeline = sample
                    guard let sample else { return }
                    var streams = activity
                    for span in sample.spans where span.activityCount > 0 && previous[span.id] != span {
                        streams[span.id] = try await store.flightActivity(for: span, in: run)
                    }
                    try Task.checkCancellation()
                    activity = streams
                    previous = Dictionary(uniqueKeysWithValues: sample.spans.map { ($0.id, $0) })
                    lastCursor = cursor
                }
                try await Task.sleep(for: .seconds(3))
            }
        } catch { if !Task.isCancelled { self.error = error.localizedDescription } }
    }
}

private struct FlightChart: View {
    let timeline: TimelineWire
    let plot: FlightPlot
    let activity: [TimelineSpanWire.ID: TaskActivityStreamState]
    @Binding var selected: TimelineSpanWire.ID?
    @State private var cursor: Double = 0
    private let labelWidth: CGFloat = 170

    init(timeline: TimelineWire, events: [RunEventWire], activity: [TimelineSpanWire.ID: TaskActivityStreamState],
         selected: Binding<TimelineSpanWire.ID?>, developerMode: Bool) {
        self.timeline = timeline
        self.activity = activity
        self.plot = FlightPlot(timeline, events: events, activity: activity, developerMode: developerMode)
        self._selected = selected
    }

    var body: some View {
        VStack(alignment: .leading, spacing: Space.m) {
            HStack(spacing: Space.s) {
                Label("尝试时间线", systemImage: "chart.bar.xaxis").font(Typo.title)
                Spacer()
                Text(FlightPlot.time(plot.duration)).font(Typo.mono).foregroundStyle(.secondary)
            }
            HStack(spacing: Space.m) {
                Label("等待", systemImage: "minus").foregroundStyle(.secondary)
                Label("工作", systemImage: "rectangle.fill").foregroundStyle(.tint)
                Label("关键路径", systemImage: "link").foregroundStyle(.indigo)
                if let id = timeline.bottleneckTaskID {
                    Label("瓶颈 #\(id)", systemImage: "hourglass").foregroundStyle(.orange)
                }
            }.font(Typo.caption)
            if timeline.spans.isEmpty {
                ContentUnavailableView("尚未记录任务尝试", systemImage: "clock")
            } else {
                if let start = plot.origin {
                    HStack(spacing: Space.s) {
                        Text("记录时间").frame(width: labelWidth, alignment: .leading)
                        Text(TimeFormat.clock(start)).font(Typo.mono)
                        Spacer()
                        Text(TimeFormat.clock(start.addingTimeInterval(plot.duration / 1000))).font(Typo.mono)
                    }
                    .padding(.horizontal, Space.s).font(Typo.sectionHeader).foregroundStyle(.secondary)
                }
                LazyVStack(spacing: Space.xs) {
                    ForEach(timeline.spans) { row($0) }
                }
            }
            HStack(spacing: Space.s) {
                Text("事件标记").font(Typo.sectionHeader).foregroundStyle(.secondary)
                    .frame(width: labelWidth, alignment: .leading)
                markerTrack
            }.padding(.horizontal, Space.s)
            Divider()
            HStack(spacing: Space.s) {
                Text("回放位置").font(Typo.sectionHeader)
                markerStep(forward: false)
                Slider(value: $cursor, in: 0...max(1, plot.duration)).labelsHidden()
                    .disabled(plot.duration == 0).accessibilityLabel("回放位置")
                markerStep(forward: true)
                Text(FlightPlot.time(cursor)).font(Typo.mono)
            }
            let current = plot.markers(at: cursor)
            if current.isEmpty {
                Text("此位置尚无已记录的事件").foregroundStyle(.secondary).font(Typo.caption)
            } else {
                ForEach(current) { marker in
                    Label("\(FlightPlot.time(marker.ms)) · \(marker.label)",
                          systemImage: marker.attempt != nil ? "waveform" : "circle.fill")
                        .font(Typo.caption).textSelection(.enabled)
                }
            }
            if let span = timeline.spans.first(where: { $0.id == selected }) { detail(span) }
        }
        .padding(Space.l)
        .tileSurface(cornerRadius: Radius.card)
        .onChange(of: timeline.spans.map(\.id), initial: true) { _, ids in
            if !ids.contains(where: { $0 == selected }) { selected = ids.first }
        }
    }

    private func row(_ span: TimelineSpanWire) -> some View {
        let critical = timeline.criticalPathTaskIDs.contains(span.taskID)
        let bottleneck = timeline.bottleneckTaskID == span.taskID
        return HStack(spacing: Space.s) {
            Button {
                selected = span.id
            } label: {
                HStack(spacing: Space.xs) {
                    RoleGlyph(agent: span.agent, size: 16)
                    Text(span.attemptLabel).lineLimit(1)
                    Spacer(minLength: 0)
                    if critical { Image(systemName: "link").foregroundStyle(.indigo).help("关键路径") }
                    if bottleneck { Image(systemName: "hourglass").foregroundStyle(.orange).help("瓶颈") }
                }
                .frame(width: labelWidth, alignment: .leading)
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .help(span.attemptLabel)
            GeometryReader { geometry in
                let width = geometry.size.width
                ZStack(alignment: .leading) {
                    Capsule().fill(Palette.well).frame(height: 12)
                    if let wait = plot.segment(start: span.queuedAt, length: span.waitMs) {
                        bar(wait, width: width, color: .secondary.opacity(0.5))
                    }
                    if let active = plot.segment(start: span.startedAt, length: span.activeMs) {
                        bar(active, width: width, color: critical ? .indigo : RoleStyle.tint(span.agent))
                    } else if span.queuedAt == nil {
                        Text("无时间记录").font(Typo.caption).foregroundStyle(.secondary)
                    }
                    Rectangle().fill(.primary.opacity(0.7)).frame(width: 1).offset(x: plot.fraction(cursor) * width)
                }
                .contentShape(Rectangle())
                .gesture(scrub(width: width) { _ in selected = span.id })
            }
        }
        .font(Typo.callout).frame(height: Space.xxl).padding(.horizontal, Space.s)
        .background(selected == span.id ? Palette.sidebarSelection : .clear,
                    in: RoundedRectangle(cornerRadius: Radius.row, style: .continuous))
        .accessibilityLabel("\(span.attemptLabel)，\(RoleStyle.name(span.agent))\(critical ? "，关键路径" : "")\(bottleneck ? "，瓶颈" : "")")
    }

    private func markerStep(forward: Bool) -> some View {
        let next = forward ? plot.markers.first { $0.ms > cursor } : plot.markers.last { $0.ms < cursor }
        return Button {
            if let next {
                cursor = next.ms
                if let attempt = next.attempt { selected = attempt }
            }
        } label: {
            Label(forward ? "下一个标记" : "上一个标记", systemImage: forward ? "chevron.right" : "chevron.left")
                .labelStyle(.iconOnly)
        }
        .controlSize(.small).disabled(next == nil)
    }

    private func bar(_ range: ClosedRange<Double>, width: CGFloat, color: Color) -> some View {
        let start = min(max(0, width - 2), range.lowerBound * width)
        return Capsule().fill(color).frame(width: max(2, (range.upperBound - range.lowerBound) * width), height: 8)
            .offset(x: start)
    }

    private var markerTrack: some View {
        GeometryReader { geometry in
            let width = geometry.size.width
            Canvas { context, size in
                for marker in plot.markers {
                    let x = plot.fraction(marker.ms) * size.width
                    let rect = CGRect(x: min(x, max(0, size.width - 2)), y: marker.attempt != nil ? 7 : 0, width: 2, height: 6)
                    context.fill(Path(rect), with: .color(marker.attempt != nil ? .teal : .secondary))
                }
                let x = plot.fraction(cursor) * size.width
                context.fill(Path(CGRect(x: min(x, max(0, size.width - 1)), y: 0, width: 1, height: size.height)), with: .color(.primary))
            }
            .contentShape(Rectangle()).gesture(scrub(width: width) { ms in
                if let attempt = plot.markers(at: ms).last(where: { $0.attempt != nil })?.attempt { selected = attempt }
            })
        }
        .frame(height: 14)
        .accessibilityLabel("运行事件和各次尝试的活动标记")
    }

    private func scrub(width: CGFloat, select: @escaping (Double) -> Void) -> some Gesture {
        DragGesture(minimumDistance: 0).onChanged { value in
            cursor = min(1, max(0, value.location.x / max(1, width))) * plot.duration
            select(cursor)
        }
    }

    private func detail(_ span: TimelineSpanWire) -> some View {
        VStack(alignment: .leading, spacing: Space.xs) {
            HStack(spacing: Space.s) {
                RoleGlyph(agent: span.agent, size: 16)
                Text(span.attemptLabel).font(Typo.bodyEmphasis)
                Text("#\(span.taskID)").font(Typo.mono).foregroundStyle(.secondary)
            }
            Text([RoleStyle.name(span.agent), span.model, span.reasoningEffort, StatusStyle.of(span.status).label]
                .compactMap { $0 }.joined(separator: " · "))
            Text("等待 \(FlightPlot.time(Double(span.waitMs))) · 工作 \(FlightPlot.time(Double(span.activeMs))) · \(span.activityCount) 条活动")
            Text("输入 \(span.inputTokens.map { $0.formatted() } ?? "未上报") · 输出 \(span.outputTokens.map { $0.formatted() } ?? "未上报") tokens")
            if activity[span.id]?.truncated == true { Text("仅保留了开头和最近的活动记录。").foregroundStyle(.secondary) }
        }
        .font(Typo.caption).textSelection(.enabled)
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(Space.m)
        .background(Palette.well, in: RoundedRectangle(cornerRadius: Radius.row, style: .continuous))
    }
}

struct ArchiveReplaySheet: View {
    let bundle: QiaoRunBundleWire
    @AppStorage(WorkbenchStore.developerModeKey) private var developerMode = false
    @Environment(\.dismiss) private var dismiss
    @State private var selected: TimelineSpanWire.ID?

    var body: some View {
        VStack(alignment: .leading, spacing: Space.m) {
            HStack(spacing: Space.s) {
                Label("运行记录 · 只读回放", systemImage: "archivebox").font(Typo.display)
                Spacer()
                Button("关闭") { dismiss() }.keyboardShortcut(.cancelAction)
            }
            let payload = bundle.payload
            Text(payload.metadata.requestSummary ?? payload.metadata.runUUID ?? bundle.format).font(Typo.title)
            let status = payload.snapshot.status == "completed" && payload.approval == nil
                ? "已完成" : RunStatusStyle.of(status: payload.snapshot.status, approved: payload.approval != nil).label
            Text([payload.metadata.project, payload.metadata.branch, status].compactMap { $0 }.joined(separator: " · "))
                .font(Typo.caption).foregroundStyle(.secondary).textSelection(.enabled)
            ScrollView {
                VStack(alignment: .leading, spacing: Space.m) {
                    FlightChart(timeline: payload.timeline, events: payload.events, activity: [:], selected: $selected,
                                developerMode: developerMode)
                    if let selected {
                        if let task = payload.snapshot.tasks.first(where: { $0.id == selected.taskID }) {
                            DisclosureGroup("任务指令与结果") {
                                Text([task.instruction, task.result].compactMap { $0 }.joined(separator: "\n\n"))
                                    .frame(maxWidth: .infinity, alignment: .leading).textSelection(.enabled)
                            }
                        }
                        if let review = payload.reviews.first(where: { $0.taskID == selected.taskID && $0.attempt == selected.attempt }) {
                            reviewEvidence(review)
                        }
                    }
                    if let approval = payload.approval {
                        Text("批准回执 · #\(approval.taskID) · \(approval.deliveredCommit ?? approval.commit)")
                            .textSelection(.enabled)
                    }
                    if !payload.usage.agents.isEmpty {
                        DisclosureGroup("运行用量") {
                            ForEach(payload.usage.agents) { agent in
                                LabeledContent(RoleStyle.name(agent.agent), value: UsageFormatter.attemptSummary(agent.tokens))
                            }
                        }
                    }
                    Text("SHA-256  \(bundle.sha256)").font(Typo.mono).foregroundStyle(.secondary).textSelection(.enabled)
                }
            }
        }
        .padding(Space.xl).frame(minWidth: 600, idealWidth: 740, minHeight: 440, idealHeight: 600)
        .background(Palette.canvas)
        .readOnlyReplayCommands()
    }

    @ViewBuilder private func reviewEvidence(_ review: QiaoRunBundleWire.Review) -> some View {
        if let commit = review.commit { Text("审查提交 · \(commit)").font(Typo.mono).textSelection(.enabled) }
        if let diff = review.diff { evidence("代码差异", text: diff) }
        if let log = review.checkLog { evidence(review.logTruncated ? "检查日志（节选）" : "检查日志", text: log) }
        if review.omittedFiles > 0 { Text("差异省略了 \(review.omittedFiles) 个文件").font(Typo.caption) }
        ForEach(review.unavailable, id: \.self) { Text($0).font(Typo.caption).foregroundStyle(.secondary) }
    }

    private func evidence(_ title: String, text: String) -> some View {
        DisclosureGroup(title) {
            ScrollView([.horizontal, .vertical]) {
                Text(verbatim: text).font(Typo.mono).textSelection(.enabled)
            }.frame(maxWidth: .infinity, maxHeight: 260, alignment: .leading)
        }
    }
}

@MainActor
enum ArchivePanels {
    static func inspect(in store: WorkbenchStore) async throws -> QiaoRunBundleWire? {
        let panel = NSOpenPanel()
        panel.title = "打开运行记录"
        panel.allowedContentTypes = [UTType(filenameExtension: "qiaorun") ?? .json]
        panel.canChooseDirectories = false
        guard panel.runModal() == .OK, let file = panel.url else { return nil }
        return try await store.inspectBundle(file)
    }

    static func export(_ run: RunRecord, in store: WorkbenchStore, ui: UIState) {
        let panel = NSSavePanel()
        panel.title = "导出运行记录"
        panel.message = "请选择新的 .qiaorun 文件名。"
        panel.allowedContentTypes = [UTType(filenameExtension: "qiaorun") ?? .json]
        panel.nameFieldStringValue = "Qiao-\(run.id.uuidString.prefix(8)).qiaorun"
        guard panel.runModal() == .OK, let out = panel.url else { return }
        Task {
            do {
                if let receipt = try await store.exportBundle(for: run, out: out) {
                    ui.toast = UIState.Toast(message: "已导出 \(URL(fileURLWithPath: receipt.path).lastPathComponent)")
                }
            } catch { store.bannerErrorMessage = error.localizedDescription }
        }
    }
}
