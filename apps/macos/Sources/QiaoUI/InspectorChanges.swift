import QiaoKit
import SwiftUI

struct InspectorChangesSection: View {
    @Bindable var store: WorkbenchStore
    @Bindable var ui: UIState
    let task: TaskWire

    private var liveWork: LiveTaskWorkSnapshot? {
        store.liveTaskWork[task.id]
    }

    private var checkLogStream: CheckLogStreamState? {
        guard store.backendCapabilities.contains(.checkLog),
              let stream = store.taskCheckLogStreams[task.id],
              stream.availability != .loading else {
            return nil
        }
        return stream
    }

    private var resolution: ConflictInfoWire? {
        store.taskReviews[task.id]?.conflictResolution ?? store.failedConflictResolutions[task.id]
    }

    var body: some View {
        if task.isIntegrator, let resolution {
            ConflictResolutionCard(resolution: resolution)
        }
        if task.isIntegrator, let runID = store.selectedRunID, let review = store.taskReviews[task.id] {
            let attempt = PreviewAttempt(runID: runID, task: task.id, attempt: review.attempt, commit: review.commit)
            VisualChangesTabs(store: store, attempt: attempt) { changes }.id(attempt)
        } else {
            changes
        }
    }

    @ViewBuilder private var changes: some View {
        if let review = store.taskReviews[task.id] {
            diffPreview(.committedReview(review))

            if task.isIntegrator, let stream = checkLogStream {
                VStack(alignment: .leading, spacing: 10) {
                    SectionLabel("测试日志")
                    CheckLogStreamContentView(
                        store: store,
                        stream: stream,
                        height: 260,
                        followsTail: task.status == "claimed",
                        showsOutcome: true
                    )
                }
            } else if let log = review.checkLog {
                VStack(alignment: .leading, spacing: 10) {
                    SectionLabel("测试日志")
                    TestOutcomeRow(outcome: TestOutcome.parse(log))
                    LogBox(text: log)
                    if review.logTruncated {
                        Text("日志超过 256 KiB，已截断。")
                            .font(.caption)
                            .foregroundStyle(.secondary)
                    }
                }
            }
        } else if let liveWork, (!liveWork.liveDiff.isEmpty || liveWork.checkLog != nil || checkLogStream != nil) {
            if !liveWork.liveDiff.isEmpty {
                diffPreview(.liveWorktree(liveWork, taskStatus: task.status))
            }

            if task.isIntegrator, let stream = checkLogStream {
                VStack(alignment: .leading, spacing: 10) {
                    SectionLabel("测试日志")
                    CheckLogStreamContentView(
                        store: store,
                        stream: stream,
                        height: 260,
                        followsTail: task.status == "claimed",
                        showsOutcome: task.status != "claimed"
                    )
                }
            } else if let log = liveWork.checkLog, !log.isEmpty {
                VStack(alignment: .leading, spacing: 10) {
                    SectionLabel("测试日志")
                    TestOutcomeRow(outcome: TestOutcome.parse(log))
                    LogBox(text: log, followsTail: task.status == "claimed")
                }
            }
        } else if task.isIntegrator, let stream = checkLogStream {
            VStack(alignment: .leading, spacing: 10) {
                SectionLabel("测试日志")
                CheckLogStreamContentView(
                    store: store,
                    stream: stream,
                    height: 260,
                    followsTail: task.status == "claimed",
                    showsOutcome: task.status != "claimed"
                )
            }
        } else if resolution == nil {
            HStack(spacing: 8) {
                ProgressView().controlSize(.small)
                Text("正在读取差异与测试记录…")
                    .font(.callout)
                    .foregroundStyle(.secondary)
            }
            .frame(maxWidth: .infinity, alignment: .center)
            .padding(.top, 40)
        }
    }

    private func diffPreview(_ source: DiffPresentationSource) -> some View {
        ParsedDiffContent(diff: source.rawDiff) { document in
            VStack(alignment: .leading, spacing: Space.m) {
                HStack(spacing: Space.s) {
                    Text(source.subtitle(fileCount: document.files.count))
                        .font(Typo.callout.weight(.medium))
                        .lineLimit(1)
                        .truncationMode(.tail)
                        .help(source.subtitle(fileCount: document.files.count))
                    Spacer(minLength: 0)
                    DiffStatLabel(insertions: document.additions, deletions: document.deletions)
                        .fixedSize(horizontal: true, vertical: false)
                    if source.isLive {
                        Button { Task { await store.refreshSelectedTaskDetails() } } label: {
                            Label("刷新实时差异", systemImage: "arrow.clockwise")
                        }
                    }
                    Button {
                        if let runID = store.selectedRunID { ui.diffSheet = .init(id: task.id, runID: runID) }
                    } label: {
                        Label("在窗口中查看完整差异", systemImage: "arrow.up.left.and.arrow.down.right")
                    }
                }
                .labelStyle(.iconOnly)
                .buttonStyle(.borderless)
                DiffFileList(document: document)
                if source.isTruncated {
                    Text("差异超过 256 KiB，仅显示已读取的部分。").font(.caption).foregroundStyle(.secondary)
                }
            }
        }
    }
}

struct CheckLogStreamContentView: View {
    let store: WorkbenchStore
    let stream: CheckLogStreamState
    var height: CGFloat = 260
    var followsTail: Bool = false
    var showsOutcome: Bool = true

    var body: some View {
        switch stream.availability {
        case .loading:
            EmptyView()

        case .unavailable:
            Text("测试日志尚未建立或已移走。")
                .font(.caption)
                .foregroundStyle(.secondary)

        case .failed(let message):
            Callout(tint: .red, symbol: "exclamationmark.triangle.fill") {
                HStack {
                    Text("读取测试日志出错")
                        .font(.callout.weight(.semibold))
                    Spacer()
                    Button("重新读取") {
                        Task { await store.reloadSelectedTaskCheckLog() }
                    }
                    .buttonStyle(.link)
                    .font(.caption)
                }
                Text(message)
                    .font(.system(size: 12, design: .monospaced))
                    .foregroundStyle(.secondary)
                    .textSelection(.enabled)
            }

        case .available:
            if stream.text.isEmpty {
                Text("测试日志文件已创建，等待输出…")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            } else {
                if showsOutcome {
                    TestOutcomeRow(outcome: TestOutcome.parse(stream.text))
                }
                LogBox(text: stream.text, height: height, followsTail: followsTail)
                if stream.isTrimmed {
                    Text("仅保留末尾 256 KiB。")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }
            }
        }
    }
}
