import QiaoKit
import SwiftUI

struct QuestionDraftState: Equatable {
    var selectedLabels: [String: [String]] = [:]
    var customText: [String: String] = [:]

    mutating func toggleOption(_ label: String, for item: QuestionItemWire) {
        guard item.options.contains(where: { $0.label == label }) else { return }
        if !item.multiSelect {
            selectedLabels[item.id] = selectedLabels[item.id] == [label] ? [] : [label]
        } else if selectedLabels[item.id, default: []].contains(label) {
            selectedLabels[item.id]?.removeAll { $0 == label }
        } else {
            selectedLabels[item.id, default: []].append(label)
        }
    }

    mutating func applyRecommendedDefaults(for questions: [QuestionItemWire]) {
        for item in questions {
            let recommended = item.options.filter(\.recommended).map(\.label)
            if item.multiSelect {
                if !recommended.isEmpty { selectedLabels[item.id] = recommended }
            } else if let label = recommended.first ?? item.options.first?.label {
                selectedLabels[item.id] = [label]
            }
        }
    }

    func answeredCount(for questions: [QuestionItemWire]) -> Int {
        buildAnswers(for: questions).filter { !$0.selectedLabels.isEmpty || $0.customText != nil }.count
    }

    func isReadyToSubmit(for questions: [QuestionItemWire]) -> Bool {
        answeredCount(for: questions) == questions.count
    }

    func buildAnswers(for questions: [QuestionItemWire]) -> [QuestionAnswerWire] {
        questions.map { item in
            let labels = item.options.map(\.label).filter(selectedLabels[item.id, default: []].contains)
            let text = customText[item.id, default: ""].trimmingCharacters(in: .whitespacesAndNewlines)
            return QuestionAnswerWire(questionID: item.id,
                                      selectedLabels: item.multiSelect ? labels : Array(labels.prefix(1)),
                                      customText: text.isEmpty ? nil : text)
        }
    }
}

/// IDs are run-local. The window's canvas, inspector and planning document
/// share edits and submission state for each question.
@MainActor @Observable
final class QuestionPresentationState {
    private struct Key: Hashable {
        let runID: UUID?
        let questionID: Int64
    }
    private var drafts: [Key: QuestionDraftState] = [:]
    private var submitting: Set<Key> = []
    private var errors: [Key: String] = [:]
    private var selection: [UUID?: Int64] = [:]
    private var collapsed: Set<UUID?> = []

    func draft(for questionID: Int64, runID: UUID?) -> QuestionDraftState {
        drafts[Key(runID: runID, questionID: questionID), default: QuestionDraftState()]
    }

    func setDraft(_ draft: QuestionDraftState, for questionID: Int64, runID: UUID?) {
        drafts[Key(runID: runID, questionID: questionID)] = draft
        selection[runID] = questionID
    }

    func isSubmitting(_ questionID: Int64, runID: UUID?) -> Bool {
        submitting.contains(Key(runID: runID, questionID: questionID))
    }

    func error(for questionID: Int64, runID: UUID?) -> String? {
        errors[Key(runID: runID, questionID: questionID)]
    }

    func submit(_ card: TaskQuestionCardWire, skipped: Bool, runID: UUID?, in store: WorkbenchStore) {
        let key = Key(runID: runID, questionID: card.id)
        let draft = draft(for: card.id, runID: runID)
        guard store.selectedRunID == runID, card.status == "pending",
              skipped ? card.allowSkip : draft.isReadyToSubmit(for: card.questions),
              submitting.insert(key).inserted else { return }
        errors[key] = nil
        let answers = skipped ? [] : draft.buildAnswers(for: card.questions)
        Task {
            defer { submitting.remove(key) }
            guard store.selectedRunID == runID else { return }
            do {
                try await store.answerQuestion(questionID: card.id, answers: answers, skipped: skipped)
                drafts.removeValue(forKey: key)
            } catch {
                errors[key] = error.localizedDescription
            }
        }
    }

    func focus(questionID: Int64, runID: UUID?) {
        selection[runID] = questionID
        collapsed.remove(runID)
    }

    func selectedID(in runID: UUID?) -> Int64? { selection[runID] }

    func isExpanded(in runID: UUID?) -> Bool { !collapsed.contains(runID) }

    func toggleExpanded(in runID: UUID?) {
        if !collapsed.insert(runID).inserted { collapsed.remove(runID) }
    }
}

struct AgentQuestionCard: View {
    let store: WorkbenchStore
    let card: TaskQuestionCardWire
    let agent: String
    let presentation: QuestionPresentationState
    var enablesSubmitShortcut = true
    var isFloating = false

    private var draft: QuestionDraftState {
        presentation.draft(for: card.id, runID: store.selectedRunID)
    }

    private var submitting: Bool {
        presentation.isSubmitting(card.id, runID: store.selectedRunID)
    }

    private func edit(_ change: (inout QuestionDraftState) -> Void) {
        var value = draft
        change(&value)
        presentation.setDraft(value, for: card.id, runID: store.selectedRunID)
    }

    var body: some View {
        if card.status == "pending" {
            VStack(alignment: .leading, spacing: 0) {
                if isFloating {
                    ScrollView { form }
                        .containerRelativeFrame(.vertical) { height, _ in
                            min(260, max(88, height * 0.45 - 64))
                        }
                        .scrollBounceBehavior(.basedOnSize)
                } else {
                    form
                }
                Divider()
                footer.padding(Space.m)
            }
            .tileSurface(cornerRadius: Radius.card)
            .accessibilityIdentifier("question-card-\(card.id)")
        } else {
            AnsweredQuestionSummaryCard(card: card)
        }
    }

    private var form: some View {
        VStack(alignment: .leading, spacing: 0) {
            header.padding(Space.m)
            Divider()
            questionList
        }
    }

    private var sourceHeadline: String {
        if agent == "agy" || agent == "agy-cli" {
            let role = store.snapshot?.tasks.first { $0.id == card.taskID }?.role
            let name = role == "plan" || role == "dispatch" ? "AGY 规划助手" : "AGY 助手"
            return "\(name)正在等你确认"
        }
        return "\(RoleStyle.name(agent)) 正在等你确认"
    }

    private var header: some View {
        VStack(alignment: .leading, spacing: Space.s) {
            HStack(alignment: .top, spacing: Space.s) {
                RoleGlyph(agent: agent, size: 28).accessibilityHidden(true)
                VStack(alignment: .leading, spacing: Space.xs) {
                    Text(sourceHeadline)
                        .font(Typo.caption)
                        .foregroundStyle(.secondary)
                    Text(card.title).font(Typo.title)
                }
            }
            FlowLayout(spacing: Space.s) {
                Text("已选 \(draft.answeredCount(for: card.questions))/\(card.questions.count)")
                    .font(Typo.caption.monospacedDigit())
                    .foregroundStyle(.secondary)
                    .padding(.horizontal, Space.s)
                    .padding(.vertical, 2)
                    .background(Palette.well, in: Capsule())
                if card.questions.contains(where: { $0.options.contains(where: \.recommended) }) {
                    Button("采用推荐项") { edit { $0.applyRecommendedDefaults(for: card.questions) } }
                        .controlSize(.small)
                        .disabled(submitting)
                        .accessibilityIdentifier("question-recommended-\(card.id)")
                }
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    private var questionList: some View {
        VStack(alignment: .leading, spacing: Space.l) {
            ForEach(Array(card.questions.enumerated()), id: \.element.id) { index, item in
                VStack(alignment: .leading, spacing: Space.s) {
                    HStack(alignment: .firstTextBaseline, spacing: Space.s) {
                        Text("\(index + 1). \(item.question)")
                            .font(Typo.bodyEmphasis)
                            .fixedSize(horizontal: false, vertical: true)
                        Text(item.multiSelect ? "多选" : "单选")
                            .font(Typo.caption)
                            .foregroundStyle(.secondary)
                            .padding(.horizontal, Space.s)
                            .padding(.vertical, 2)
                            .background(Palette.well, in: Capsule())
                            .fixedSize()
                    }
                    ForEach(item.options, id: \.label) { option in optionRow(option, for: item) }
                    TextField("其他 / 补充说明…", text: Binding(
                        get: { draft.customText[item.id, default: ""] },
                        set: { text in edit { $0.customText[item.id] = text } }
                    ), axis: .vertical)
                    .lineLimit(1...4)
                    .textFieldStyle(.roundedBorder)
                    .accessibilityLabel("\(item.question)，其他 / 补充说明")
                    .accessibilityIdentifier("question-text-\(card.id)-\(item.id)")
                }
            }
        }
        .padding(Space.m)
        .disabled(submitting)
    }

    private func optionRow(_ option: QuestionOptionWire, for item: QuestionItemWire) -> some View {
        let selected = draft.selectedLabels[item.id, default: []].contains(option.label)
        let symbol = item.multiSelect ? (selected ? "checkmark.square.fill" : "square")
                                      : (selected ? "largecircle.fill.circle" : "circle")
        let shape = RoundedRectangle(cornerRadius: Radius.row, style: .continuous)
        return Button {
            edit { $0.toggleOption(option.label, for: item) }
        } label: {
            HStack(alignment: .firstTextBaseline, spacing: Space.s) {
                Image(systemName: symbol)
                    .foregroundStyle(selected ? Color.accentColor : .secondary)
                    .accessibilityHidden(true)
                VStack(alignment: .leading, spacing: Space.xs) {
                    HStack(alignment: .firstTextBaseline, spacing: Space.s) {
                        Text(option.label).font(Typo.bodyEmphasis)
                        if option.recommended {
                            Text("推荐")
                                .font(Typo.caption)
                                .foregroundStyle(Color.accentColor)
                                .padding(.horizontal, Space.s)
                                .padding(.vertical, 1)
                                .background(Color.accentColor.opacity(Tint.fill), in: Capsule())
                                .fixedSize()
                        }
                    }
                    if let description = option.description, !description.isEmpty {
                        Text(description).font(Typo.callout).foregroundStyle(.secondary)
                    }
                }
                .fixedSize(horizontal: false, vertical: true)
                Spacer(minLength: 0)
            }
            .padding(Space.s)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(selected ? Color.accentColor.opacity(Tint.subtle) : Palette.well, in: shape)
            .overlay { shape.strokeBorder(selected ? Color.accentColor : .clear, lineWidth: 1) }
            .contentShape(shape)
        }
        .buttonStyle(.plain)
        .accessibilityAddTraits(selected ? [.isSelected] : [])
        .accessibilityIdentifier("question-option-\(card.id)-\(item.id)-\(option.label)")
    }

    private var footer: some View {
        VStack(alignment: .leading, spacing: Space.s) {
            if let error = presentation.error(for: card.id, runID: store.selectedRunID) {
                Label(error, systemImage: "exclamationmark.circle")
                    .font(Typo.callout)
                    .foregroundStyle(.red)
                    .fixedSize(horizontal: false, vertical: true)
                    .textSelection(.enabled)
            }
            FlowLayout(spacing: Space.s) {
                submitButton
                if card.allowSkip {
                    Button("跳过，按默认继续") { [runID = store.selectedRunID] in
                        presentation.submit(card, skipped: true, runID: runID, in: store)
                    }
                        .accessibilityIdentifier("question-skip-\(card.id)")
                }
                if submitting {
                    ProgressView().controlSize(.small).accessibilityLabel("正在提交")
                }
            }
            .disabled(submitting)
        }
    }

    @ViewBuilder private var submitButton: some View {
        let ready = draft.isReadyToSubmit(for: card.questions)
        let button = Button("提交并继续运行") { [runID = store.selectedRunID] in
            presentation.submit(card, skipped: false, runID: runID, in: store)
        }
            .buttonStyle(.borderedProminent)
            .disabled(!ready)
            .accessibilityIdentifier("question-submit-\(card.id)")
        if enablesSubmitShortcut && ready && !submitting {
            button.keyboardShortcut(.return, modifiers: .command)
                .help("提交并继续运行 (⌘↩)")
        } else {
            button
        }
    }
}

struct AnsweredQuestionSummaryCard: View {
    let card: TaskQuestionCardWire
    @State private var expanded = false

    private var title: String {
        switch card.status {
        case "answered": "已确认：\(card.title)"
        case "skipped": "已跳过，按默认继续：\(card.title)"
        default: "已取消：\(card.title)"
        }
    }

    var body: some View {
        DisclosureGroup(isExpanded: $expanded) {
            VStack(alignment: .leading, spacing: Space.s) {
                ForEach(card.questions, id: \.id) { item in
                    VStack(alignment: .leading, spacing: Space.xs) {
                        Text(item.question).font(Typo.bodyEmphasis)
                        if let answer = card.answers?.first(where: { $0.questionID == item.id }) {
                            if !answer.selectedLabels.isEmpty { Text(answer.selectedLabels.joined(separator: "、")) }
                            if let text = answer.customText, !text.isEmpty { Text(text) }
                        }
                    }
                }
            }
            .font(Typo.callout)
            .foregroundStyle(.secondary)
            .frame(maxWidth: .infinity, alignment: .leading)
            .textSelection(.enabled)
            .padding(.top, Space.s)
        } label: {
            VStack(alignment: .leading, spacing: Space.xs) {
                Label(title, systemImage: card.status == "cancelled" ? "minus.circle" : "checkmark.circle.fill")
                    .font(Typo.bodyEmphasis)
                    .fixedSize(horizontal: false, vertical: true)
                Text("已回复 \(card.answers?.count ?? 0) 项 · \(expanded ? "点击收起" : "点击展开")")
                    .font(Typo.caption)
                    .foregroundStyle(.secondary)
                    .padding(.horizontal, Space.s)
                    .padding(.vertical, 2)
                    .background(Palette.well, in: Capsule())
            }
        }
        .padding(Space.m)
        .tileSurface(cornerRadius: Radius.row)
        .accessibilityIdentifier("question-summary-\(card.id)")
    }
}

struct FloatingQuestionBar: View {
    let store: WorkbenchStore
    let cards: [TaskQuestionCardWire]
    let presentation: QuestionPresentationState
    var enablesSubmitShortcut = true

    var body: some View {
        let runID = store.selectedRunID
        let pending = cards.filter { $0.status == "pending" }
        let current = pending.first { $0.id == presentation.selectedID(in: runID) } ?? pending.first
        if let current {
            let expanded = presentation.isExpanded(in: runID)
            VStack(alignment: .leading, spacing: Space.s) {
                Button {
                    presentation.toggleExpanded(in: runID)
                } label: {
                    HStack(spacing: Space.s) {
                        Image(systemName: "questionmark.bubble.fill").foregroundStyle(Color.accentColor)
                        Text("待回答（\(pending.count)）").font(Typo.bodyEmphasis)
                        if !expanded {
                            Text(current.title).font(Typo.callout).foregroundStyle(.secondary).lineLimit(1)
                        }
                        Spacer(minLength: 0)
                        Text(expanded ? "收起" : "展开").font(Typo.caption).foregroundStyle(.secondary)
                        Image(systemName: expanded ? "chevron.down" : "chevron.up")
                            .font(Typo.caption).foregroundStyle(.secondary)
                    }
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .help(expanded ? "收起提问卡" : "展开提问卡")
                .accessibilityIdentifier("question-bar-disclosure")
                if expanded {
                    if pending.count > 1 {
                        ScrollView(.horizontal) {
                            HStack(spacing: Space.s) {
                                ForEach(pending, id: \.id) { card in tab(for: card, selected: card.id == current.id) }
                            }
                        }
                        .scrollIndicators(.hidden)
                    }
                    AgentQuestionCard(store: store, card: current, agent: agent(for: current),
                                      presentation: presentation, enablesSubmitShortcut: enablesSubmitShortcut,
                                      isFloating: true)
                        .id(current.id)
                }
            }
            .padding(Space.m)
            .frame(maxWidth: 620)
            .floatingSurface(cornerRadius: Radius.panel)
        }
    }

    private func agent(for card: TaskQuestionCardWire) -> String {
        store.snapshot?.tasks.first(where: { $0.id == card.taskID })?.agent ?? "Agent"
    }

    private func tab(for card: TaskQuestionCardWire, selected: Bool) -> some View {
        let agent = agent(for: card)
        let subtitle = store.snapshot?.tasks.first(where: { $0.id == card.taskID }).map {
            store.parsedInstruction(for: $0).displaySubtitle
        }
        let taskTitle = subtitle.flatMap { $0.isEmpty ? nil : $0 } ?? card.title
        return Button {
            presentation.focus(questionID: card.id, runID: store.selectedRunID)
        } label: {
            HStack(spacing: Space.xs) {
                RoleGlyph(agent: agent, size: 16).accessibilityHidden(true)
                Text("\(RoleStyle.name(agent)) · \(taskTitle)")
                    .font(Typo.caption)
                    .lineLimit(1)
                    .frame(maxWidth: 200)
            }
            .padding(.horizontal, Space.s).padding(.vertical, Space.xs)
            .background(selected ? Color.accentColor.opacity(Tint.fill) : Palette.well, in: Capsule())
            .overlay { Capsule().strokeBorder(selected ? Color.accentColor : .clear, lineWidth: 1) }
        }
        .buttonStyle(.plain)
        .help(card.title)
        .accessibilityAddTraits(selected ? [.isSelected] : [])
        .accessibilityIdentifier("question-tab-\(card.id)")
    }
}
