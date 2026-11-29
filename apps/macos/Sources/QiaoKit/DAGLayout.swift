import Foundation

public struct DAGLayoutNode: Sendable, Equatable, Identifiable {
    public enum Kind: Sendable, Equatable {
        case task(TaskWire)
        case dispatchPlaceholder(plannerID: Int64, hint: String)
    }

    public let id: String
    public let taskID: Int64?
    public let column: Int
    public let row: Int
    public let kind: Kind
}

public struct DAGLayoutEdge: Sendable, Equatable, Identifiable {
    public let id: String
    public let fromNodeID: String
    public let toNodeID: String
    public let isCodingLineage: Bool
    public let isTransitive: Bool
    public let isPlaceholder: Bool
}

public enum DAGNavigationDirection: Sendable, Equatable {
    case up
    case down
    case left
    case right
}

public struct DAGLayoutResult: Sendable, Equatable {
    public let columns: [[DAGLayoutNode]]
    public let edges: [DAGLayoutEdge]

    public var isEmpty: Bool {
        columns.isEmpty
    }

    /// Pure topological keyboard navigation across selectable task nodes in a horizontal (Left -> Right) pipeline:
    /// `left`/`right` move between upstream/downstream stage columns; `up`/`down` move between parallel branches in the same column.
    public func neighborTaskID(from currentTaskID: Int64?, direction: DAGNavigationDirection) -> Int64? {
        let taskStages: [(stageIndex: Int, taskIDs: [Int64])] = columns.enumerated().compactMap { idx, nodes in
            let ids = nodes.compactMap(\.taskID)
            return ids.isEmpty ? nil : (idx, ids)
        }
        guard let firstStage = taskStages.first else { return nil }
        guard let currentTaskID,
              let stagePos = taskStages.firstIndex(where: { $0.taskIDs.contains(currentTaskID) }),
              let itemPos = taskStages[stagePos].taskIDs.firstIndex(of: currentTaskID) else {
            return firstStage.taskIDs.first
        }

        let currentStageIDs = taskStages[stagePos].taskIDs

        switch direction {
        case .up:
            return itemPos > 0 ? currentStageIDs[itemPos - 1] : currentTaskID
        case .down:
            return itemPos + 1 < currentStageIDs.count ? currentStageIDs[itemPos + 1] : currentTaskID
        case .left, .right:
            let nextStagePos = (direction == .right) ? (stagePos + 1) : (stagePos - 1)
            guard taskStages.indices.contains(nextStagePos) else { return currentTaskID }
            let targetIDs = taskStages[nextStagePos].taskIDs

            let connected = targetIDs.filter { cand in
                if direction == .right {
                    return hasDirectOrPlaceholderLink(from: currentTaskID, to: cand)
                } else {
                    return hasDirectOrPlaceholderLink(from: cand, to: currentTaskID)
                }
            }
            let candidates = connected.isEmpty ? targetIDs : connected
            let sourceY = Self.normalizedBranchPosition(index: itemPos, count: currentStageIDs.count)

            return candidates.min { a, b in
                let idxA = targetIDs.firstIndex(of: a) ?? 0
                let idxB = targetIDs.firstIndex(of: b) ?? 0
                let distA = abs(Self.normalizedBranchPosition(index: idxA, count: targetIDs.count) - sourceY)
                let distB = abs(Self.normalizedBranchPosition(index: idxB, count: targetIDs.count) - sourceY)
                if abs(distA - distB) < 1e-6 {
                    return idxA < idxB
                }
                return distA < distB
            }
        }
    }

    private func hasDirectOrPlaceholderLink(from parentID: Int64, to childID: Int64) -> Bool {
        let fromNode = "task-\(parentID)"
        let toNode = "task-\(childID)"
        if edges.contains(where: { !$0.isTransitive && $0.fromNodeID == fromNode && $0.toNodeID == toNode }) {
            return true
        }
        return edges.contains { inEdge in
            inEdge.isPlaceholder && inEdge.fromNodeID == fromNode && edges.contains { outEdge in
                outEdge.isPlaceholder && outEdge.fromNodeID == inEdge.toNodeID && outEdge.toNodeID == toNode
            }
        }
    }

    private static func normalizedBranchPosition(index: Int, count: Int) -> Double {
        guard count > 1 else { return 0.5 }
        return Double(index) / Double(count - 1)
    }
}

public enum DAGLayoutEngine {
    /// Builds a left-to-right topological column layout, including a virtual placeholder slot
    /// for unexpanded root `dispatch` planners and transitive-edge detection after expansion.
    public static func compute(tasks: [TaskWire], edges: [EdgeWire]) -> DAGLayoutResult {
        guard !tasks.isEmpty else {
            return DAGLayoutResult(columns: [], edges: [])
        }

        let taskByID = Dictionary(uniqueKeysWithValues: tasks.map { ($0.id, $0) })
        var parentsByChild: [Int64: [Int64]] = [:]
        var childrenByParent: [Int64: [Int64]] = [:]

        for edge in edges where taskByID[edge.from] != nil && taskByID[edge.to] != nil {
            parentsByChild[edge.to, default: []].append(edge.from)
            childrenByParent[edge.from, default: []].append(edge.to)
        }

        // Detect whether a root dispatch planner exists and has NOT yet expanded worker nodes.
        var unexpandedPlanner: (task: TaskWire, hint: String, directChildren: [Int64])?
        for task in tasks {
            let parsed = ParsedTaskInstruction.parse(task.instruction)
            let parents = parentsByChild[task.id] ?? []
            let children = childrenByParent[task.id] ?? []
            if parsed.isDispatchPlanner, parents.isEmpty, !children.isEmpty {
                // Before expansion, none of its children are dynamically created workers with children pointing to join.
                // Specifically, before expansion `task.status != "completed"`.
                if task.status != "completed" {
                    let hint = parsed.dispatchRangeHint ?? "按需动态派发工作节点"
                    unexpandedPlanner = (task, hint, children)
                }
                break
            }
        }

        // Longest-path rank calculation (DAG guaranteed acyclic by qiao-core)
        var rankByTask: [Int64: Int] = [:]
        func computeRank(_ id: Int64, visiting: inout Set<Int64>) -> Int {
            if let cached = rankByTask[id] { return cached }
            if visiting.contains(id) { return 0 }
            visiting.insert(id)
            let parents = parentsByChild[id] ?? []
            var rank = 0
            for parent in parents {
                let extra = (unexpandedPlanner?.task.id == parent) ? 2 : 1
                rank = max(rank, computeRank(parent, visiting: &visiting) + extra)
            }
            visiting.remove(id)
            rankByTask[id] = rank
            return rank
        }

        for task in tasks {
            var visiting: Set<Int64> = []
            _ = computeRank(task.id, visiting: &visiting)
        }

        let maxRank = rankByTask.values.max() ?? 0
        var rawColumns: [[DAGLayoutNode]] = Array(repeating: [], count: maxRank + 1)

        let sortedTasks = tasks.sorted { $0.id < $1.id }
        for task in sortedTasks {
            let col = rankByTask[task.id] ?? 0
            let row = rawColumns[col].count
            rawColumns[col].append(
                DAGLayoutNode(
                    id: "task-\(task.id)",
                    taskID: task.id,
                    column: col,
                    row: row,
                    kind: .task(task)
                )
            )
        }

        // Insert virtual dispatch placeholder at column 1 if planner is unexpanded
        if let planner = unexpandedPlanner, rawColumns.count > 1 {
            let placeholder = DAGLayoutNode(
                id: "dispatch-slot-\(planner.task.id)",
                taskID: nil,
                column: 1,
                row: rawColumns[1].count,
                kind: .dispatchPlaceholder(plannerID: planner.task.id, hint: planner.hint)
            )
            rawColumns[1].append(placeholder)
        }

        // Detect transitive edges (e.g. `plan -> integrator` once `plan -> worker -> integrator` exists)
        func canReachIndirectly(start: Int64, target: Int64) -> Bool {
            var queue: [(Int64, Int)] = [(start, 0)]
            var visited: Set<Int64> = []
            while !queue.isEmpty {
                let (current, depth) = queue.removeFirst()
                for next in childrenByParent[current] ?? [] {
                    if next == target && depth >= 1 {
                        return true
                    }
                    if !visited.contains(next) {
                        visited.insert(next)
                        queue.append((next, depth + 1))
                    }
                }
            }
            return false
        }

        var layoutEdges: [DAGLayoutEdge] = []
        for edge in edges {
            guard let fromTask = taskByID[edge.from], let toTask = taskByID[edge.to] else { continue }

            // If planner is unexpanded, route through placeholder instead of direct edge
            if let planner = unexpandedPlanner,
               edge.from == planner.task.id,
               planner.directChildren.contains(edge.to) {
                let slotID = "dispatch-slot-\(planner.task.id)"
                let firstID = "edge-slot-in-\(edge.from)"
                if !layoutEdges.contains(where: { $0.id == firstID }) {
                    layoutEdges.append(
                        DAGLayoutEdge(
                            id: firstID,
                            fromNodeID: "task-\(edge.from)",
                            toNodeID: slotID,
                            isCodingLineage: false,
                            isTransitive: false,
                            isPlaceholder: true
                        )
                    )
                }
                layoutEdges.append(
                    DAGLayoutEdge(
                        id: "edge-slot-out-\(edge.to)",
                        fromNodeID: slotID,
                        toNodeID: "task-\(edge.to)",
                        isCodingLineage: true,
                        isTransitive: false,
                        isPlaceholder: true
                    )
                )
                continue
            }

            let transitive = canReachIndirectly(start: edge.from, target: edge.to)
            let isCodingLineage = fromTask.isCodingRole && (toTask.isIntegrator || toTask.isCodingRole)
            layoutEdges.append(
                DAGLayoutEdge(
                    id: "edge-\(edge.from)-\(edge.to)",
                    fromNodeID: "task-\(edge.from)",
                    toNodeID: "task-\(edge.to)",
                    isCodingLineage: isCodingLineage,
                    isTransitive: transitive,
                    isPlaceholder: false
                )
            )
        }

        // Remove any empty intermediate columns if any
        let nonEmptyColumns = rawColumns.filter { !$0.isEmpty }.enumerated().map { newCol, items in
            items.enumerated().map { newRow, item in
                DAGLayoutNode(
                    id: item.id,
                    taskID: item.taskID,
                    column: newCol,
                    row: newRow,
                    kind: item.kind
                )
            }
        }

        return DAGLayoutResult(columns: nonEmptyColumns, edges: layoutEdges)
    }

    /// Mirrors `WITH RECURSIVE affected(id)` in `crates/core/src/review.rs` to preview `revise` blast radius.
    public static func affectedDescendants(of rootTaskID: Int64, edges: [EdgeWire]) -> Set<Int64> {
        var childrenByParent: [Int64: [Int64]] = [:]
        for edge in edges {
            childrenByParent[edge.from, default: []].append(edge.to)
        }
        var visited: Set<Int64> = [rootTaskID]
        var queue: [Int64] = [rootTaskID]
        while !queue.isEmpty {
            let current = queue.removeFirst()
            for child in childrenByParent[current] ?? [] where !visited.contains(child) {
                visited.insert(child)
                queue.append(child)
            }
        }
        return visited
    }
}
