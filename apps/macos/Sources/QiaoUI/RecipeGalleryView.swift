import QiaoKit
import SwiftUI

struct RecipeCatalog {
    var entries: [RecipeWire] = []
    var error: String?
    var repositoryReadFailed = false

    @MainActor
    static func load(project: String?, from store: WorkbenchStore) async throws -> Self {
        do {
            return Self(entries: try await store.recipes(project: project) ?? [])
        } catch is CancellationError {
            throw CancellationError()
        } catch {
            guard project != nil else { throw error }
            try Task.checkCancellation()
            // Rust rejects the whole repository catalog if any file is invalid.
            // A separate project-free request still returns the built-ins.
            let builtins = try await store.recipes(project: nil) ?? []
            return Self(entries: builtins, error: error.localizedDescription, repositoryReadFailed: true)
        }
    }
}

/// Each window follows its own project. Changing the project hides its previous catalog immediately.
struct RecipeCatalogContent<Content: View>: View {
    let store: WorkbenchStore
    let project: String?
    @ViewBuilder var content: ([RecipeWire]) -> Content

    private struct Query: Equatable {
        let project: String?
        let backend: UUID
        let retry: Int
    }
    @State private var completed: Query?
    @State private var catalog = RecipeCatalog()
    @State private var retry = 0

    var body: some View {
        let query = Query(project: project, backend: store.hubConfigurationID, retry: retry)
        let template = store.developerMode ? "模板" : StandardModeCopy.workflowTemplate
        Group {
            if store.backendCapabilities.contains(.recipes) {
                if completed != query {
                    ProgressView("读取\(template)…").controlSize(.small)
                } else {
                    if let error = catalog.error {
                        VStack(alignment: .leading, spacing: 5) {
                            let source = store.developerMode ? "仓库" : "项目"
                            Text(catalog.repositoryReadFailed ? "无法读取\(source)\(template)：\(error)" : error)
                                .font(.caption).foregroundStyle(.secondary).textSelection(.enabled)
                            Button("重新读取\(template)") { retry += 1 }
                        }
                    }
                    if !catalog.entries.isEmpty { content(catalog.entries) }
                }
            }
        }
        .task(id: query) {
            do {
                let result = try await RecipeCatalog.load(project: query.project, from: store)
                guard !Task.isCancelled else { return }
                catalog = result
            } catch {
                guard !Task.isCancelled else { return }
                catalog = RecipeCatalog(error: error.localizedDescription)
            }
            completed = query
        }
    }
}

struct RecipeGalleryView: View {
    let store: WorkbenchStore
    let project: String?
    let selected: RecipeWire?
    let load: (RecipeWire) -> Void
    @State private var showing = false

    var body: some View {
        if store.backendCapabilities.contains(.recipes) {
            let template = store.developerMode ? "模板" : StandardModeCopy.workflowTemplate
            Button(template, systemImage: "books.vertical") { showing.toggle() }
                .controlSize(.small)
                .popover(isPresented: $showing, arrowEdge: .bottom) {
                    VStack(alignment: .leading, spacing: Space.m) {
                        Text(template).font(Typo.title)
                        RecipeCatalogContent(store: store, project: project) { recipes in
                            ScrollView {
                                LazyVStack(alignment: .leading, spacing: Space.s) {
                                    ForEach([RecipeWire.Source.repo, .builtin], id: \.self) { source in
                                        let group = recipes.filter { $0.source == source }
                                        if !group.isEmpty {
                                            let groupName = source == .repo ? (store.developerMode ? "仓库" : "项目") : "内置"
                                            Text("\(groupName)\(template)")
                                                .font(.caption.weight(.semibold)).foregroundStyle(.secondary)
                                            ForEach(group) { recipe in recipeButton(recipe) }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    .padding(Space.l).frame(width: 420, height: 420, alignment: .topLeading)
                }
        }
    }

    private func recipeButton(_ recipe: RecipeWire) -> some View {
        Button {
            load(recipe)
            showing = false
        } label: {
            VStack(alignment: .leading, spacing: 7) {
                HStack {
                    Text(recipe.name).font(.body.weight(.semibold))
                    Spacer()
                    Image(systemName: recipe == selected ? "checkmark" : "arrow.down.to.line")
                        .foregroundStyle(Color.accentColor)
                }
                Text(recipe.description).font(.caption).foregroundStyle(.secondary)
                RecipeTopology(pipeline: recipe.pipeline)
                FlowLayout(spacing: 5) {
                    ForEach(Array(recipe.tags.enumerated()), id: \.offset) { _, tag in
                        Text(tag).font(.caption2).padding(.horizontal, 6).padding(.vertical, 2)
                            .background(Palette.well, in: Capsule())
                    }
                }
            }
            .padding(10).frame(maxWidth: .infinity, alignment: .leading)
            .background(Palette.tile, in: RoundedRectangle(cornerRadius: Radius.row))
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .help(store.developerMode ? "载入「\(recipe.name)」到下方管线编辑器" : "使用\(StandardModeCopy.workflowTemplate)「\(recipe.name)」")
    }
}

private struct RecipeTopology: View {
    let pipeline: PipelineWire

    var body: some View {
        let layout = PipelineDraftAnalyzer.previewLayout(for: pipeline)
        ScrollView(.horizontal) {
            HStack(spacing: 4) {
                ForEach(Array(layout.columns.enumerated()), id: \.offset) { index, column in
                    if index > 0 {
                        Image(systemName: "arrow.right").font(.caption2).foregroundStyle(.tertiary)
                    }
                    VStack(alignment: .leading, spacing: 3) {
                        ForEach(column) { node in
                            switch node.kind {
                            case .task(let task):
                                let slug = pipeline.nodes[Int(task.id) - 1].id
                                Text(slug).foregroundStyle(RoleStyle.tint(task.agent))
                                    .padding(.horizontal, 5).padding(.vertical, 2)
                                    .background(RoleStyle.tint(task.agent).opacity(0.10), in: Capsule())
                            case .dispatchPlaceholder:
                                Image(systemName: "arrow.triangle.branch").accessibilityLabel("动态派发")
                            }
                        }
                    }
                }
            }.font(.caption2.monospaced())
        }
    }
}
