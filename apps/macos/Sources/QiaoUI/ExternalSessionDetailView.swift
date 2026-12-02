import AppKit
import QiaoKit
import SwiftUI

// MARK: - Conversation Model

/// One line in an external session as Qiao knows it. Today only the session's opening message
/// is read from disk; replies typed in Qiao stay local until a channel can deliver them.
struct ExternalSessionMessage: Identifiable, Equatable, Sendable {
    enum Role: Equatable, Sendable {
        case origin     // first user message read from the agent's transcript
        case user       // typed in Qiao
        case agent      // reply relayed back by the backend (future)
    }

    enum Delivery: Equatable, Sendable {
        case draft              // no channel yet; kept on this Mac only
        case sending
        case delivered
        case failed(String)
    }

    let id: UUID
    let role: Role
    let text: String
    let date: Date
    var delivery: Delivery

    init(id: UUID = UUID(), role: Role, text: String, date: Date = Date(), delivery: Delivery = .delivered) {
        self.id = id
        self.role = role
        self.text = text
        self.date = date
        self.delivery = delivery
    }
}

/// The seam the backend will fill: relay a message into the original Codex / Claude Code / AGY
/// session and stream replies back. Until then the UI degrades to local drafts.
protocol ExternalSessionChannel: Sendable {
    func canDeliver(to session: ExternalAgentSession) -> Bool
    func send(_ text: String, to session: ExternalAgentSession) async throws
}

struct UnavailableExternalSessionChannel: ExternalSessionChannel {
    func canDeliver(to session: ExternalAgentSession) -> Bool { false }

    func send(_ text: String, to session: ExternalAgentSession) async throws {
        throw QiaoAPIError(code: "external_session_unavailable", message: "后端尚未支持向本机 Agent 会话发送消息。")
    }
}

// MARK: - Detail View

/// Shown in the detail column when an external session is selected in the sidebar or on Home.
struct ExternalSessionDetailView: View {
    @Bindable var store: WorkbenchStore
    @Bindable var ui: UIState
    let session: ExternalAgentSession
    var channel: any ExternalSessionChannel = UnavailableExternalSessionChannel()

    @State private var draft = ""
    @FocusState private var isComposerFocused: Bool

    private var canDeliver: Bool { channel.canDeliver(to: session) }

    private var referenceNow: Date {
        store.isPreview ? session.updatedAt.addingTimeInterval(600) : Date()
    }

    private var messages: [ExternalSessionMessage] {
        var list: [ExternalSessionMessage] = []
        if let preview = session.summaryPreview?.trimmingCharacters(in: .whitespacesAndNewlines), !preview.isEmpty {
            list.append(ExternalSessionMessage(role: .origin, text: preview, date: session.updatedAt))
        }
        return list + (ui.externalSessionDrafts[session.listID] ?? [])
    }

    var body: some View {
        VStack(spacing: 0) {
            header
                .padding(.horizontal, 28)
                .padding(.top, 20)
                .padding(.bottom, Space.m)

            Divider().opacity(0.6)

            ScrollViewReader { proxy in
                ScrollView {
                    VStack(alignment: .leading, spacing: Space.m) {
                        if !canDeliver { relayNotice }
                        if messages.isEmpty {
                            emptyTranscript
                        } else {
                            ForEach(messages) { message in
                                MessageBubble(
                                    message: message,
                                    agent: session.agent,
                                    referenceNow: referenceNow,
                                    onCopy: { ui.copy(message.text, feedback: "已复制消息") },
                                    onDelete: message.role == .user ? { deleteDraft(message.id) } : nil
                                )
                                .id(message.id)
                            }
                        }
                    }
                    .padding(.horizontal, 28)
                    .padding(.vertical, Space.l)
                    .frame(maxWidth: 760, alignment: .leading)
                    .frame(maxWidth: .infinity)
                }
                .onChange(of: messages.last?.id) { _, last in
                    guard let last else { return }
                    withAnimation(.snappy(duration: 0.2)) { proxy.scrollTo(last, anchor: .bottom) }
                }
            }
        }
        .background(Palette.canvas)
        .safeAreaInset(edge: .bottom, spacing: 0) {
            composer
                .padding(.horizontal, 28)
                .padding(.bottom, 20)
                .frame(maxWidth: 816)
                .frame(maxWidth: .infinity)
        }
        .onExitCommand { ui.closeExternalSession() }
    }

    // MARK: Header

    private var header: some View {
        VStack(alignment: .leading, spacing: Space.m) {
            HStack(spacing: 6) {
                Label(session.projectName, systemImage: "folder")
                if let branch = session.branch {
                    Text("/").foregroundStyle(.quaternary)
                    Label(branch, systemImage: "arrow.triangle.branch")
                }
                Spacer(minLength: Space.s)
                Button {
                    ui.closeExternalSession()
                } label: {
                    Image(systemName: "xmark")
                        .font(.system(size: 11, weight: .semibold))
                        .foregroundStyle(.secondary)
                        .frame(width: 24, height: 24)
                        .background(Palette.well, in: Circle())
                }
                .buttonStyle(.plain)
                .help("返回主页 (Esc)")
            }
            .font(.callout)
            .foregroundStyle(.secondary)
            .labelStyle(CompactLabelStyle())

            Text(session.title)
                .font(Typo.display)
                .lineLimit(2)
                .textSelection(.enabled)
                .fixedSize(horizontal: false, vertical: true)

            HStack(spacing: Space.s) {
                RoleGlyph(agent: session.agent, size: 20)
                Text(metaLine)
                    .font(.callout)
                    .foregroundStyle(.secondary)
                if session.isRunning {
                    HStack(spacing: 4) {
                        Circle().fill(.green).frame(width: 6, height: 6)
                        Text("活跃中")
                    }
                    .font(.caption.weight(.medium))
                    .foregroundStyle(.green)
                }
                Spacer(minLength: Space.m)
                actions
            }
        }
    }

    private var metaLine: String {
        var parts = [RoleStyle.name(session.agent)]
        if let model = session.model, !model.isEmpty { parts.append(model) }
        parts.append(TimeFormat.relative(session.updatedAt, now: referenceNow))
        return parts.joined(separator: " · ")
    }

    private var actions: some View {
        HStack(spacing: Space.s) {
            Button {
                ui.openHandoff(from: session, in: store)
            } label: {
                Label("交给团队开工…", systemImage: "shippingbox")
            }
            .help("提炼这段会话的上下文，在 Qiao 新建一次多角色运行")

            Button {
                Task { await Platform.openExternalSession(session, in: store, ui: ui) }
            } label: {
                Label(session.openActionTitle, systemImage: "arrow.up.forward.app")
            }
            .help(session.openActionHelp)

            Menu {
                Button("以标题新建 Qiao 运行…") {
                    ui.openComposer(forProjectPath: session.projectPath, initialRequest: session.title, initialMode: "auto")
                }
                Divider()
                Button("复制会话标题") { ui.copy(session.title, feedback: "已复制会话标题") }
                Button("复制项目路径") { ui.copy(session.projectPath, feedback: "已复制项目路径") }
                Divider()
                Button("在访达中打开项目") { Platform.reveal(session.projectPath) }
                Button("在终端中打开项目") { Platform.openTerminal(at: session.projectPath) }
            } label: {
                Image(systemName: "ellipsis")
            }
            .menuIndicator(.hidden)
            .fixedSize()
            .help("更多操作")
        }
        .controlSize(.regular)
    }

    // MARK: Transcript

    private var relayNotice: some View {
        Callout(tint: .secondary, symbol: "info.circle") {
            Text("Qiao 还不能把消息直接送进这个会话")
                .font(.callout.weight(.medium))
            Text("你写下的内容会作为本机草稿保留在这里。需要继续时，复制草稿并点「\(session.openActionTitle)」。后端接入后，草稿可以一键发送。")
                .font(.caption)
                .foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)
        }
    }

    private var emptyTranscript: some View {
        VStack(spacing: Space.s) {
            Image(systemName: "text.bubble")
                .font(.system(size: 22))
                .foregroundStyle(.tertiary)
            Text("这个会话没有可读取的开场消息")
                .font(.callout.weight(.medium))
                .foregroundStyle(.secondary)
            Text("完整对话记录将在后端接入后显示。")
                .font(.caption)
                .foregroundStyle(.tertiary)
        }
        .frame(maxWidth: .infinity)
        .padding(.vertical, Space.xxl)
    }

    // MARK: Composer

    private var trimmedDraft: String {
        draft.trimmingCharacters(in: .whitespacesAndNewlines)
    }

    private var composer: some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack(alignment: .bottom, spacing: Space.s) {
                TextField("给 \(RoleStyle.name(session.agent)) 写点什么…", text: $draft, axis: .vertical)
                    .textFieldStyle(.plain)
                    .font(Typo.body)
                    .lineLimit(1...6)
                    .focused($isComposerFocused)
                    .onSubmit(submit)
                    .padding(.vertical, 4)

                Button(action: submit) {
                    Image(systemName: canDeliver ? "arrow.up.circle.fill" : "tray.and.arrow.down.fill")
                        .font(.system(size: 20))
                        .foregroundStyle(trimmedDraft.isEmpty ? AnyShapeStyle(.tertiary) : AnyShapeStyle(Color.accentColor))
                }
                .buttonStyle(.plain)
                .keyboardShortcut(.return, modifiers: .command)
                .disabled(trimmedDraft.isEmpty)
                .help(canDeliver ? "发送 (⌘↩)" : "保存为草稿 (⌘↩)")
            }
            .padding(.leading, 14)
            .padding(.trailing, 8)
            .padding(.vertical, 8)
            .floatingSurface(cornerRadius: Radius.panel)

            Text(canDeliver ? "⌘↩ 发送" : "⌘↩ 保存草稿 · 后端接入前不会发送给 \(RoleStyle.name(session.agent))")
                .font(.caption)
                .foregroundStyle(.tertiary)
                .padding(.leading, 14)
        }
    }

    private func submit() {
        let text = trimmedDraft
        guard !text.isEmpty else { return }
        let key = session.listID
        let message = ExternalSessionMessage(role: .user, text: text, delivery: canDeliver ? .sending : .draft)
        ui.externalSessionDrafts[key, default: []].append(message)
        draft = ""
        guard canDeliver else { return }
        let target = session
        let channel = channel
        Task {
            let outcome: ExternalSessionMessage.Delivery
            do {
                try await channel.send(text, to: target)
                outcome = .delivered
            } catch {
                outcome = .failed(error.localizedDescription)
            }
            if let index = ui.externalSessionDrafts[key]?.firstIndex(where: { $0.id == message.id }) {
                ui.externalSessionDrafts[key]?[index].delivery = outcome
            }
        }
    }

    private func deleteDraft(_ id: UUID) {
        ui.externalSessionDrafts[session.listID]?.removeAll { $0.id == id }
    }
}

// MARK: - Bubble

private struct MessageBubble: View {
    let message: ExternalSessionMessage
    let agent: String
    let referenceNow: Date
    let onCopy: () -> Void
    let onDelete: (() -> Void)?

    @State private var hovering = false

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack(spacing: 6) {
                Text(caption)
                    .font(.caption.weight(.medium))
                    .foregroundStyle(.secondary)
                Text(TimeFormat.relative(message.date, now: referenceNow))
                    .font(.caption)
                    .foregroundStyle(.tertiary)
                Spacer(minLength: Space.s)
                if hovering {
                    Button("复制", action: onCopy)
                        .buttonStyle(.link)
                        .font(.caption)
                    if let onDelete {
                        Button("删除", role: .destructive, action: onDelete)
                            .buttonStyle(.link)
                            .font(.caption)
                    }
                }
            }

            Text(message.text)
                .font(Typo.body)
                .lineSpacing(3)
                .textSelection(.enabled)
                .frame(maxWidth: .infinity, alignment: .leading)

            if let status = deliveryLabel {
                Label(status.text, systemImage: status.symbol)
                    .labelStyle(CompactLabelStyle())
                    .font(.caption)
                    .foregroundStyle(status.tint)
            }
        }
        .padding(Space.m)
        .background(background, in: RoundedRectangle(cornerRadius: Radius.card, style: .continuous))
        .overlay {
            RoundedRectangle(cornerRadius: Radius.card, style: .continuous)
                .strokeBorder(Palette.tileStroke, lineWidth: 0.5)
        }
        .onHover { hovering = $0 }
        .contextMenu {
            Button("复制", action: onCopy)
            if let onDelete { Button("删除草稿", role: .destructive, action: onDelete) }
        }
    }

    private var caption: String {
        switch message.role {
        case .origin: "会话开场 · 你"
        case .user: "你"
        case .agent: RoleStyle.name(agent)
        }
    }

    private var background: Color {
        switch message.role {
        case .user: Color.accentColor.opacity(Tint.subtle)
        case .origin, .agent: Palette.tile
        }
    }

    private var deliveryLabel: (text: String, symbol: String, tint: Color)? {
        switch message.delivery {
        case .draft: ("仅保存在本机 · 等待后端接入", "tray", .secondary)
        case .sending: ("正在发送…", "arrow.up.circle", .secondary)
        case .delivered: message.role == .user ? ("已送达", "checkmark.circle", .green) : nil
        case .failed(let reason): ("发送失败：\(reason)", "exclamationmark.triangle.fill", .red)
        }
    }
}
