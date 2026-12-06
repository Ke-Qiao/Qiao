import SwiftUI

struct MarkdownResultHeader: View {
    let title: String
    let markdown: String
    let ui: UIState
    @State private var reading = false

    var body: some View {
        ViewThatFits(in: .horizontal) {
            HStack { SectionLabel(title); Spacer(minLength: Space.xs); actions }
            VStack(alignment: .leading, spacing: Space.s) { SectionLabel(title); actions }
        }
        .resizableSheet(isPresented: reading) {
            ResizableSheetContent(view: MarkdownReaderSheet(title: title, markdown: markdown, ui: ui) { reading = false },
                                  title: title, minimum: .init(width: 460, height: 320), ideal: .init(width: 880, height: 640))
        }
    }

    private var actions: some View {
        HStack(spacing: Space.s) {
            Button { reading = true } label: {
                Label("展开阅读", systemImage: "arrow.up.left.and.arrow.down.right")
            }
            MarkdownCopyActions(markdown: markdown, ui: ui)
        }
        .buttonStyle(.borderless)
        .font(Typo.caption)
        .fixedSize()
    }
}

struct MarkdownReaderSheet: View {
    let title: String
    let markdown: String
    let ui: UIState
    let close: () -> Void

    var body: some View {
        VStack(spacing: 0) {
            HStack(spacing: Space.m) {
                Text(title).font(Typo.title)
                Spacer()
                MarkdownCopyActions(markdown: markdown, ui: ui)
                Button("完成", action: close).keyboardShortcut(.cancelAction)
            }
            .padding(Space.l)
            Divider()
            ScrollView {
                MarkdownDocumentView(markdown)
                    .frame(maxWidth: 820, alignment: .leading)
                    .padding(Space.xl)
                    .frame(maxWidth: .infinity)
            }
        }
        .background(Palette.canvas)
    }
}

private struct MarkdownCopyActions: View {
    let markdown: String
    let ui: UIState
    @State private var copied: String?

    var body: some View {
        HStack(spacing: Space.s) {
            copyButton("复制", symbol: "doc.on.doc") { markdown }
            copyButton("给 Gemini 解读", symbol: "sparkles") { ReportPresentation(markdown: markdown).geminiPrompt }
        }
        .task(id: copied) {
            guard copied != nil else { return }
            try? await Task.sleep(for: .seconds(1.5))
            if !Task.isCancelled { copied = nil }
        }
    }

    private func copyButton(_ title: String, symbol: String, value: @escaping () -> String) -> some View {
        Button {
            if ui.copy(value()) { copied = title }
        } label: {
            Label(copied == title ? "已复制" : title, systemImage: copied == title ? "checkmark" : symbol)
        }
    }
}
