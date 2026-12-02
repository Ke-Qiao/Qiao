import QiaoKit
import SwiftUI

struct ContextCapsuleCard: View {
    @Binding var capsule: ContextCapsuleWire
    let remove: () -> Void
    @State private var editing = false

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack {
                Label("会话胶囊", systemImage: "shippingbox").font(.headline)
                Text(RoleStyle.name(capsule.sourceAgent)).font(.caption).foregroundStyle(.secondary)
                Spacer()
                Button("编辑…") { editing = true }
                Button("移除", action: remove)
            }
            Text(capsule.distilledSummary).lineLimit(3).textSelection(.enabled)
            ForEach(CapsuleSection.allCases) { section in
                let values = capsule[keyPath: section.key]
                if !values.isEmpty {
                    LabeledContent(section.rawValue, value: values.joined(separator: " · ")).lineLimit(2)
                }
            }
        }
        .font(.callout).controlSize(.small).padding(12)
        .background(Palette.tile, in: RoundedRectangle(cornerRadius: Radius.card))
        .overlay { RoundedRectangle(cornerRadius: Radius.card).strokeBorder(Palette.tileStroke, lineWidth: 0.6) }
        .sheet(isPresented: $editing) {
            ContextCapsuleSheet(draft: capsule) { capsule = $0 }
        }
    }
}

private enum CapsuleSection: String, CaseIterable, Identifiable {
    case decisions = "已定事项", constraints = "约束", files = "引用文件", questions = "待确认"
    var id: Self { self }
    var key: WritableKeyPath<ContextCapsuleWire, [String]> {
        switch self {
        case .decisions: \.decisions
        case .constraints: \.constraints
        case .files: \.referencedFiles
        case .questions: \.openQuestions
        }
    }
}

struct ContextCapsuleSheet: View {
    @State var draft: ContextCapsuleWire
    let save: (ContextCapsuleWire) -> Void
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text("编辑会话胶囊").font(.title2.bold())
            ScrollView {
                VStack(alignment: .leading, spacing: 12) {
                    entry("会话标题", text: $draft.sourceTitle)
                    entry("交接摘要", text: $draft.distilledSummary)
                    ForEach(CapsuleSection.allCases) { section in
                        entry(section.rawValue + "（每行一项）", text: Binding(
                            get: { draft[keyPath: section.key].joined(separator: "\n") },
                            set: { draft[keyPath: section.key] = $0.components(separatedBy: "\n") }
                        ))
                    }
                }
            }
            Divider()
            HStack {
                if exceedsLimit { Text("请将胶囊缩短至 64 KiB 以内。").foregroundStyle(.red) }
                Spacer()
                Button("取消") { dismiss() }.keyboardShortcut(.cancelAction)
                Button("保存") {
                    for section in CapsuleSection.allCases {
                        draft[keyPath: section.key] = draft[keyPath: section.key]
                            .map { $0.trimmingCharacters(in: .whitespacesAndNewlines) }.filter { !$0.isEmpty }
                    }
                    save(draft)
                    dismiss()
                }
                .keyboardShortcut(.defaultAction)
                .disabled(exceedsLimit || draft.distilledSummary.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
            }
        }
        .padding(20).frame(width: 540, height: 560)
    }

    private var exceedsLimit: Bool {
        let encoder = JSONEncoder()
        encoder.outputFormatting = .withoutEscapingSlashes
        return ((try? encoder.encode(draft).count) ?? .max) > 65_536
    }

    private func entry(_ title: String, text: Binding<String>) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            Text(title).font(.caption).foregroundStyle(.secondary)
            TextField(title, text: text, axis: .vertical)
                .labelsHidden().textFieldStyle(.roundedBorder).lineLimit(1...8)
        }
    }
}

struct ProjectPlaybookControls: View {
    let store: WorkbenchStore
    let project: String
    @Binding var enabled: Bool
    @State private var document: PlaybookReadWire?
    @State private var error: String?
    @State private var showProposal = false
    @State private var refresh = 0

    var body: some View {
        VStack(alignment: .leading, spacing: 5) {
            if document != nil || error != nil {
                HStack {
                    Toggle(isOn: $enabled) {
                        Label(".qiao/playbook.md", systemImage: "book.closed")
                    }
                    .toggleStyle(.button).buttonStyle(.bordered).buttonBorderShape(.capsule)
                    .help(document?.path ?? project + "/.qiao/playbook.md")
                    Text(status)
                        .foregroundStyle(.secondary)
                    Spacer()
                    if document != nil, store.backendCapabilities.contains(.playbookDistill) {
                        Button("从历史返工提炼守则") { showProposal = true }
                    }
                }
                .font(.callout).controlSize(.small)
            }
            if let error { Text(error).font(.caption).foregroundStyle(.red).textSelection(.enabled) }
        }
        .task(id: refresh) {
            do {
                let result = try await store.projectPlaybook(project)
                guard !Task.isCancelled else { return }
                document = result
                error = nil
            } catch { if !Task.isCancelled { self.error = error.localizedDescription } }
        }
        .sheet(isPresented: $showProposal) {
            PlaybookProposalSheet(store: store, project: project, existing: document?.markdown) { refresh += 1 }
        }
    }

    private var status: String {
        if !enabled { return "本次关闭" }
        if error != nil { return "读取失败" }
        return document?.markdown == nil ? "尚无守则" : "提交时附上"
    }
}

private struct PlaybookProposalSheet: View {
    let store: WorkbenchStore
    let project: String
    let existing: String?
    let didWrite: () -> Void
    @Environment(\.dismiss) private var dismiss
    @State private var proposal: PlaybookDistillWire?
    @State private var error: String?
    @State private var busy = false

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text("从历史返工提炼守则").font(.title2.bold())
            if let proposal {
                Text("已扫描 \(proposal.scannedRuns) 次运行 · \(proposal.candidates.count) 条候选")
                if proposal.skipped > 0 || proposal.truncated || proposal.omittedCandidates > 0 {
                    Text("跳过 \(proposal.skipped) 项 · 省略 \(proposal.omittedCandidates) 条候选\(proposal.truncated ? " · 已达扫描上限" : "")")
                        .font(.caption).foregroundStyle(.secondary)
                }
                ScrollView {
                    Text(proposal.markdown).font(.body.monospaced()).textSelection(.enabled)
                        .frame(maxWidth: .infinity, alignment: .leading).padding(12)
                }
                .background(Palette.tile, in: RoundedRectangle(cornerRadius: Radius.card))
                Text(proposal.path).font(.caption).foregroundStyle(.secondary).textSelection(.enabled)
            } else if busy { ProgressView("正在扫描运行库…") }
            if let error { Text(error).foregroundStyle(.red).textSelection(.enabled) }
            Spacer(minLength: 0)
            HStack {
                Spacer()
                Button("关闭") { dismiss() }.keyboardShortcut(.cancelAction).disabled(busy && proposal != nil)
                Button("写入项目守则") { Task { await distill(write: true) } }
                    .buttonStyle(.borderedProminent)
                    .disabled(busy || proposal?.candidates.isEmpty != false || proposal?.markdown == existing)
            }
        }
        .padding(20).frame(width: 560, height: 460)
        .task { await distill(write: false) }
        .interactiveDismissDisabled(busy && proposal != nil)
    }

    private func distill(write: Bool) async {
        guard !busy else { return }
        busy = true
        error = nil
        defer { busy = false }
        do {
            let result = try await store.distillPlaybook(project, write: write)
            guard !Task.isCancelled else { return }
            guard let result else { dismiss(); return }
            proposal = result
            if write {
                didWrite()
                dismiss()
            }
        } catch { if !Task.isCancelled { self.error = error.localizedDescription } }
    }
}
