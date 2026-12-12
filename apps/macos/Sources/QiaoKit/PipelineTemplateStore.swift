import Foundation
import Observation

// MARK: - Saved Pipeline Template Metadata & Models

public struct SavedPipelineTemplateMeta: Codable, Sendable, Equatable, Hashable, Identifiable {
    public var id: UUID
    public var name: String
    public var summary: String
    public var symbol: String
    public var fileName: String
    public var updatedAt: Date

    public init(
        id: UUID = UUID(),
        name: String,
        summary: String,
        symbol: String = "point.3.connected.trianglepath.dotted",
        fileName: String,
        updatedAt: Date = Date()
    ) {
        self.id = id
        self.name = name
        self.summary = summary
        self.symbol = symbol
        self.fileName = fileName
        self.updatedAt = updatedAt
    }
}

public struct SavedPipelineTemplate: Sendable, Equatable, Hashable, Identifiable {
    public var meta: SavedPipelineTemplateMeta
    public var pipeline: PipelineWire

    public var id: UUID { meta.id }

    public init(meta: SavedPipelineTemplateMeta, pipeline: PipelineWire) {
        self.meta = meta
        self.pipeline = pipeline
    }
}

// MARK: - Local Template Store (Pure PipelineWire JSON Files + Index)

@Observable
@MainActor
public final class PipelineTemplateStore {
    public private(set) var templates: [SavedPipelineTemplate] = []
    public let directoryURL: URL
    public let isPreview: Bool

    private var indexURL: URL {
        directoryURL.appendingPathComponent("index.json")
    }

    public init(customDirectory: URL? = nil, preview: Bool = false) {
        if let customDirectory {
            self.directoryURL = customDirectory
        } else {
            let appSupport = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask).first!
            self.directoryURL = appSupport
                .appendingPathComponent("Qiao", isDirectory: true)
                .appendingPathComponent("Templates", isDirectory: true)
        }
        self.isPreview = preview
        guard !preview else { return }
        reload()
    }

    public func setPreviewTemplates(_ items: [SavedPipelineTemplate]) {
        guard isPreview else { return }
        templates = items
    }

    public func reload() {
        guard !isPreview else { return }
        let fm = FileManager.default
        guard fm.fileExists(atPath: indexURL.path),
              let indexData = try? Data(contentsOf: indexURL),
              let metas = try? JSONDecoder().decode([SavedPipelineTemplateMeta].self, from: indexData) else {
            templates = []
            return
        }

        var loaded: [SavedPipelineTemplate] = []
        for meta in metas {
            let fileURL = directoryURL.appendingPathComponent(meta.fileName)
            guard let pipeline = try? Self.importPipeline(from: fileURL) else {
                continue
            }
            loaded.append(SavedPipelineTemplate(meta: meta, pipeline: pipeline))
        }
        templates = loaded
    }

    @discardableResult
    public func save(
        id: UUID? = nil,
        name: String,
        summary: String,
        symbol: String? = nil,
        pipeline: PipelineWire
    ) throws -> SavedPipelineTemplate {
        let trimmedName = name.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmedName.isEmpty else {
            throw QiaoAPIError(code: "empty_template_name", message: "模板名称不能为空。")
        }
        let cleanSummary = summary.trimmingCharacters(in: .whitespacesAndNewlines)
        let targetID = id ?? UUID()
        let existingIdx = templates.firstIndex { $0.id == targetID }
        let fileName = existingIdx.map { templates[$0].meta.fileName } ?? makeFileName(name: trimmedName, id: targetID)

        let meta = SavedPipelineTemplateMeta(
            id: targetID,
            name: trimmedName,
            summary: cleanSummary.isEmpty ? "\(pipeline.nodes.count) 个阶段节点" : cleanSummary,
            symbol: symbol ?? existingIdx.map { templates[$0].meta.symbol } ?? "point.3.connected.trianglepath.dotted",
            fileName: fileName,
            updatedAt: Date()
        )
        let record = SavedPipelineTemplate(meta: meta, pipeline: pipeline)

        if !isPreview {
            try ensureDirectory()
            let pipelineData = try Self.encodePurePipeline(pipeline)
            let fileURL = directoryURL.appendingPathComponent(fileName)
            try pipelineData.write(to: fileURL, options: .atomic)
        }

        var updated = templates
        if let existingIdx { updated[existingIdx] = record } else { updated.insert(record, at: 0) }
        do { try commitIndex(updated) }
        catch {
            let url = fileURL(for: record)
            if let existingIdx { try Self.export(templates[existingIdx].pipeline, to: url) }
            else { try FileManager.default.removeItem(at: url) }
            throw error
        }
        return record
    }

    @discardableResult
    public func duplicate(id: UUID) throws -> SavedPipelineTemplate {
        guard let source = templates.first(where: { $0.id == id }) else {
            throw QiaoAPIError(code: "missing_template", message: "找不到原模板。")
        }
        let base = source.meta.name + " 副本"
        var name = base
        var n = 2
        while templates.contains(where: { $0.meta.name == name }) { name = "\(base) \(n)"; n += 1 }
        return try save(name: name, summary: source.meta.summary, symbol: source.meta.symbol, pipeline: source.pipeline)
    }

    public func rename(id: UUID, name: String, summary: String? = nil) throws {
        let trimmed = name.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty, let idx = templates.firstIndex(where: { $0.id == id }) else { return }
        var updated = templates
        updated[idx].meta.name = trimmed
        if let summary {
            let cleanSummary = summary.trimmingCharacters(in: .whitespacesAndNewlines)
            if !cleanSummary.isEmpty {
                updated[idx].meta.summary = cleanSummary
            }
        }
        updated[idx].meta.updatedAt = Date()
        try commitIndex(updated)
    }

    public func delete(id: UUID) throws {
        guard let idx = templates.firstIndex(where: { $0.id == id }) else { return }
        let original = templates
        var updated = templates
        let removed = updated.remove(at: idx)
        try commitIndex(updated)
        if !isPreview {
            do { try FileManager.default.removeItem(at: fileURL(for: removed)) }
            catch let error as CocoaError where error.code == .fileNoSuchFile { return }
            catch { try commitIndex(original); throw error }
        }
    }

    public func fileURL(for template: SavedPipelineTemplate) -> URL {
        directoryURL.appendingPathComponent(template.meta.fileName)
    }

    nonisolated public static func export(_ pipeline: PipelineWire, to url: URL) throws {
        let data = try encodePurePipeline(pipeline)
        try data.write(to: url, options: .atomic)
    }

    nonisolated public static func importPipeline(from url: URL) throws -> PipelineWire {
        let data = try Data(contentsOf: url)
        let pipeline = try JSONDecoder().decode(PipelineWire.self, from: data)
        // Resolve named dependencies to editor IDs only after checking that they exist.
        _ = try PipelineDraftAnalyzer.validateStructure(pipeline).get()
        return pipeline
    }

    nonisolated public static func encodePurePipeline(_ pipeline: PipelineWire) throws -> Data {
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.prettyPrinted, .sortedKeys]
        return try encoder.encode(pipeline)
    }

    /// Reconstructs an editable `PipelineWire` topology from an existing run snapshot.
    nonisolated public static func extractDraft(from snapshot: SnapshotWire) -> PipelineWire {
        extractDraft(from: snapshot, dispatchedWorkers: [])
    }

    nonisolated static func extractDraft(from snapshot: SnapshotWire, dispatchedWorkers: Set<Int64>) -> PipelineWire {
        let sortedTasks = snapshot.tasks.filter { !dispatchedWorkers.contains($0.id) }.sorted { $0.id < $1.id }
        var slugByTaskID: [Int64: String] = [:]
        var usedSlugs: Set<String> = []

        for task in sortedTasks {
            let parsed = ParsedTaskInstruction.parse(task.instruction)
            let base = sanitizeNodeID(task.nodeKey ?? parsed.nodeSlug ?? task.agent)
            var candidate = base.isEmpty ? "step_\(task.id)" : base
            var suffix = 2
            while usedSlugs.contains(candidate) {
                candidate = "\(base)_\(suffix)"
                suffix += 1
            }
            usedSlugs.insert(candidate)
            slugByTaskID[task.id] = candidate
        }

        // Without worker bindings, reuse the expanded historical graph as fixed tasks.
        // In that case the old planner provides text and cannot be a direct integration input.
        let fixedPlanners = Set(sortedTasks.filter {
            dispatchedWorkers.isEmpty && $0.status == "completed" && ParsedTaskInstruction.parse($0.instruction).isDispatchPlanner
        }.map(\.id))
        let integrators = Set(sortedTasks.filter(\.isIntegrator).map(\.id))
        var parentsByChild: [Int64: [Int64]] = [:]
        for edge in snapshot.edges {
            if fixedPlanners.contains(edge.from) && integrators.contains(edge.to) { continue }
            parentsByChild[edge.to, default: []].append(edge.from)
        }

        let nodes: [PipelineNodeWire] = sortedTasks.map { task in
            let parsed = ParsedTaskInstruction.parse(task.instruction)
            let id = slugByTaskID[task.id] ?? "step_\(task.id)"
            let needs = (parentsByChild[task.id] ?? [])
                .sorted()
                .compactMap { slugByTaskID[$0] }
            let dispatch = needs.isEmpty && !fixedPlanners.contains(task.id) ? parsed.dispatch : nil
            let cleanInstruction = parsed.coreInstruction.trimmingCharacters(in: .whitespacesAndNewlines)
            return PipelineNodeWire(
                id: id,
                agent: task.agent,
                instruction: cleanInstruction.isEmpty ? "按共享约定执行当前阶段任务。" : cleanInstruction,
                needs: dispatch == nil ? needs : [],
                dispatch: dispatch,
                role: task.role
            )
        }
        return PipelineWire(nodes: nodes)
    }

    // MARK: Private Helpers

    private func ensureDirectory() throws {
        try FileManager.default.createDirectory(
            at: directoryURL,
            withIntermediateDirectories: true,
            attributes: [.posixPermissions: 0o700]
        )
    }

    private func commitIndex(_ updated: [SavedPipelineTemplate]) throws {
        if !isPreview {
            try ensureDirectory()
            let encoder = JSONEncoder()
            encoder.outputFormatting = [.prettyPrinted, .sortedKeys]
            let data = try encoder.encode(updated.map(\.meta))
            try data.write(to: indexURL, options: .atomic)
        }
        templates = updated
    }

    private func makeFileName(name: String, id: UUID) -> String {
        let asciiSlug = name.lowercased().map { ch -> Character in
            if ch.isASCII && (ch.isLetter || ch.isNumber) { return ch }
            return "-"
        }
        let collapsed = String(asciiSlug)
            .split(separator: "-", omittingEmptySubsequences: true)
            .joined(separator: "-")
        let prefix = collapsed.isEmpty ? "pipeline" : String(collapsed.prefix(24))
        let shortID = id.uuidString.prefix(8).lowercased()
        return "\(prefix)-\(shortID).json"
    }

    nonisolated private static func sanitizeNodeID(_ raw: String) -> String {
        let filtered = raw.filter { ch in
            ch.isASCII && (ch.isLetter || ch.isNumber || "-_.".contains(ch))
        }
        return filtered
    }
}

// MARK: - Local Topology Analysis & Preview Builder

public enum PipelineDraftAnalyzer {
    /// Returns all node IDs reachable downstream from `startID` (including `startID`).
    /// Used by the visual editor to forbid checking a `needs` target that would create a cycle.
    public static func downstreamAndSelf(of startID: String, in nodes: [PipelineNodeWire]) -> Set<String> {
        var childrenByParent: [String: [String]] = [:]
        for node in nodes {
            for parent in node.needs {
                childrenByParent[parent, default: []].append(node.id)
            }
        }
        var visited: Set<String> = [startID]
        var queue: [String] = [startID]
        while !queue.isEmpty {
            let cur = queue.removeFirst()
            for child in childrenByParent[cur] ?? [] where !visited.contains(child) {
                visited.insert(child)
                queue.append(child)
            }
        }
        return visited
    }

    /// Converts a `PipelineWire` draft into a `DAGLayoutResult` for live stage-spine visualization.
    public static func previewLayout(for pipeline: PipelineWire) -> DAGLayoutResult {
        var indexByID: [String: Int64] = [:]
        var tasks: [TaskWire] = []

        for (offset, node) in pipeline.nodes.enumerated() {
            let numericID = Int64(offset + 1)
            let cleanID = node.id.trimmingCharacters(in: .whitespacesAndNewlines)
            let effectiveID = cleanID.isEmpty ? "node_\(numericID)" : cleanID
            if indexByID[effectiveID] == nil {
                indexByID[effectiveID] = numericID
            }
            var rawInstruction = "Task [\(effectiveID)]\n\(node.instruction)"
            if let dispatch = node.dispatch {
                let roles = dispatch.agents.joined(separator: ", ")
                rawInstruction += "\n\nDispatch result contract\nReturn 1–\(dispatch.maxTasks) tasks. Choose each role from [\(roles)]."
            }
            tasks.append(
                TaskWire(
                    id: numericID,
                    agent: node.agent.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ? "agy" : node.agent,
                    instruction: rawInstruction,
                    status: "queued",
                    token: nil,
                    result: nil,
                    role: node.role ?? (node.dispatch == nil ? nil : "plan")
                )
            )
        }

        var edges: [EdgeWire] = []
        for (offset, node) in pipeline.nodes.enumerated() {
            let toID = Int64(offset + 1)
            for parentSlug in node.needs {
                if let fromID = indexByID[parentSlug], fromID != toID {
                    edges.append(EdgeWire(from: fromID, to: toID))
                }
            }
        }

        return DAGLayoutEngine.compute(tasks: tasks, edges: edges)
    }

    /// Fast client-side structural check mirroring core invariants; returns the topological stage count on success.
    public static func validateStructure(_ pipeline: PipelineWire) -> Result<Int, QiaoAPIError> {
        if let policy = pipeline.autoHeal, policy.maxRevisions > 5 {
            return .failure(QiaoAPIError(code: "invalid_auto_heal", message: "自动返工轮数上限为 5。"))
        }
        guard !pipeline.nodes.isEmpty else {
            return .failure(QiaoAPIError(code: "empty_pipeline", message: "管线至少需要包含 1 个节点。"))
        }

        guard pipeline.nodes.count <= 64 else {
            return .failure(QiaoAPIError(code: "too_many_nodes", message: "管线最多包含 64 个节点。"))
        }
        var planner: String?
        var nodeByID: [String: PipelineNodeWire] = [:]
        for node in pipeline.nodes {
            let id = node.id
            if id.isEmpty {
                return .failure(QiaoAPIError(code: "empty_node_id", message: "存在未填写 ID 的节点。"))
            }
            if nodeByID[id] != nil {
                return .failure(QiaoAPIError(code: "duplicate_node_id", message: "节点 ID「\(id)」重复，请确保唯一。"))
            }
            let agent = node.agent.trimmingCharacters(in: .whitespacesAndNewlines)
            if agent.isEmpty {
                return .failure(QiaoAPIError(code: "empty_agent", message: "节点「\(id)」未指定执行角色。"))
            }
            if agent == "aider" {
                return .failure(QiaoAPIError(code: "unsupported_agent", message: "角色「aider」仅用于发现展示，不支持编排执行。"))
            }
            for identifier in [id, node.agent] {
                guard identifier.utf8.count <= 128 && identifier.allSatisfy({
                    $0.isASCII && ($0.isLetter || $0.isNumber || "-_.".contains($0))
                }) else {
                    return .failure(QiaoAPIError(code: "invalid_id", message: "节点和角色 ID 只能含英文字母、数字、点、横线或下划线，最长 128 个字符。"))
                }
            }
            if node.instruction.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                return .failure(QiaoAPIError(code: "empty_instruction", message: "节点「\(id)」的角色指令不能为空。"))
            }
            if let message = node.runsOn?.validationMessage {
                return .failure(QiaoAPIError(code: "invalid_placement", message: "节点「\(id)」的" + message))
            }
            let desktop = TaskWire.desktopAgents.contains(node.agent)
            if desktop, let placement = node.runsOn, placement != PlacementWire() {
                return .failure(QiaoAPIError(code: "desktop_placement", message: "桌面节点「\(id)」只能在本机执行。"))
            }
            if desktop && (node.model != nil || node.reasoningEffort != nil) {
                return .failure(QiaoAPIError(code: "desktop_model", message: "桌面节点「\(id)」的模型与推理深度由宿主选择。"))
            }
            if (node.requireBrowser == true || node.requireComputerUse == true)
                && !(desktop && (node.isCodingRole || node.role == "report")) {
                return .failure(QiaoAPIError(code: "desktop_tools", message: "节点「\(id)」需要由桌面助手负责编码或汇报才能要求宿主工具。"))
            }
            nodeByID[id] = node
        }

        for node in pipeline.nodes {
            let id = node.id
            if Set(node.needs).count != node.needs.count {
                return .failure(QiaoAPIError(code: "duplicate_dependency", message: "节点「\(id)」重复引用了同一个上游。"))
            }
            for dep in node.needs {
                if dep == id {
                    return .failure(QiaoAPIError(code: "self_dependency", message: "节点「\(id)」不能依赖自身。"))
                }
                if nodeByID[dep] == nil {
                    return .failure(QiaoAPIError(code: "unknown_dependency", message: "节点「\(id)」引用了不存在的上游「\(dep)」。"))
                }
            }
            if let dispatch = node.dispatch {
                if planner != nil {
                    return .failure(QiaoAPIError(code: "multiple_planners", message: "一条管线只能有一个动态派发节点。"))
                }
                planner = id
                if !node.needs.isEmpty {
                    return .failure(QiaoAPIError(code: "dispatch_with_needs", message: "动态派发节点「\(id)」必须是起始根节点（不能有上游依赖）。"))
                }
                if node.agent == "integrator" || (node.role != nil && node.role != "plan") {
                    return .failure(QiaoAPIError(code: "dispatch_role", message: "动态派发节点「\(id)」必须由支持规划的代理担任。"))
                }
                if dispatch.agents.isEmpty {
                    return .failure(QiaoAPIError(code: "empty_dispatch_agents", message: "动态派发节点「\(id)」至少需要允许一个编码角色。"))
                }
                if dispatch.maxTasks < 1 || dispatch.maxTasks > 64 - pipeline.nodes.count {
                    return .failure(QiaoAPIError(code: "invalid_max_tasks", message: "至少需要预留 1 个动态任务，固定节点和预留任务合计不能超过 64。"))
                }
            }
        }

        if let planner, !pipeline.nodes.contains(where: { $0.needs.contains(planner) }) {
            return .failure(QiaoAPIError(code: "dispatch_no_successor", message: "动态派发节点「\(planner)」需要一个下游节点。"))
        }

        // Cycle check via DFS coloring (0 = unvisited, 1 = visiting, 2 = visited)
        var state: [String: Int] = [:]
        func hasCycle(_ id: String) -> Bool {
            state[id] = 1
            for parent in nodeByID[id]?.needs ?? [] {
                let s = state[parent] ?? 0
                if s == 1 { return true }
                if s == 0 && hasCycle(parent) { return true }
            }
            state[id] = 2
            return false
        }
        for id in nodeByID.keys {
            if (state[id] ?? 0) == 0 && hasCycle(id) {
                return .failure(QiaoAPIError(code: "cycle_detected", message: "管线依赖关系存在环路，请检查上游连接。"))
            }
        }

        for node in pipeline.nodes where node.agent == "integrator" {
            let codingParents = node.needs.allSatisfy { id in
                guard let parent = nodeByID[id] else { return false }
                if let dispatch = parent.dispatch {
                    // Rust validates the actual service registry, including custom MCP coding workers.
                    return dispatch.agents.allSatisfy { !["integrator", "aider", "chatgpt-web"].contains($0) }
                }
                return parent.isCodingRole && parent.agent != "integrator"
            }
            if node.needs.isEmpty || !codingParents {
                return .failure(QiaoAPIError(code: "integrator_no_coding", message: "集成节点「\(node.id)」的每个直接上游都必须交付代码，或只派发编码任务。"))
            }
        }

        let layout = previewLayout(for: pipeline)
        return .success(layout.columns.count)
    }
}
