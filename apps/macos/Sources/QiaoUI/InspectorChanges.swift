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

    var body: some View {
        if let review = store.taskReviews[task.id] {
            let files = DiffParser.parse(review.diff)
            VStack(alignment: .leading, spacing: 12) {
                HStack(spacing: 8) {
                    Text("\(files.count) 个文件")
                        .font(.callout.weight(.medium))
                    DiffStatLabel(
                        insertions: files.reduce(0) { $0 + $1.added },
                        deletions: files.reduce(0) { $0 + $1.removed }
                    )
                    Spacer()
                    Button {
                        if let runID = store.selectedRunID {
                            ui.diffSheet = DiffSheetItem(id: task.id, runID: runID)
                        }
                    } label: {
                        Label("在窗口中查看", systemImage: "arrow.up.left.and.arrow.down.right")
                    }
                    .buttonStyle(.borderless)
                    .labelStyle(.iconOnly)
                    .help("在窗口中查看完整差异")
                }
                DiffFileList(files: files, wraps: true, lineBudget: 500)
                if review.diffTruncated {
                    Text("差异超过 256 KiB，只显示前半部分。")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }
            }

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
                let files = DiffParser.parse(liveWork.liveDiff)
                VStack(alignment: .leading, spacing: 12) {
                    HStack(spacing: 8) {
                        Text(task.status == "claimed" ? "实时工作树改动 (\(files.count) 个文件)" : "工作树现场差异 (\(files.count) 个文件)")
                            .font(.callout.weight(.medium))
                        Spacer()
                        Button {
                            Task { await store.refreshSelectedTaskDetails() }
                        } label: {
                            Image(systemName: "arrow.clockwise")
                        }
                        .buttonStyle(.borderless)
                        .help("刷新实时差异")

                        Button {
                            if let runID = store.selectedRunID {
                                ui.diffSheet = DiffSheetItem(id: task.id, runID: runID)
                            }
                        } label: {
                            Label("在窗口中查看", systemImage: "arrow.up.left.and.arrow.down.right")
                        }
                        .buttonStyle(.borderless)
                        .labelStyle(.iconOnly)
                        .help("在窗口中查看完整差异")
                    }
                    DiffFileList(files: files, wraps: true, lineBudget: 500)
                }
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
        } else {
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
                    .font(.system(size: 11.5, design: .monospaced))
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
