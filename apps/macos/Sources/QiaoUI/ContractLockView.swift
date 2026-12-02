import QiaoKit
import SwiftUI

struct ContractPresentation {
    let lock: ContractLockWire?
    let violations: [ContractViolationWire]
    let hasPathViolation: Bool
    let redUnexpectedlyPassed: Bool

    init(task: TaskWire, attempt: AttemptWire?, report: ContractLocksWire?) {
        let currentAttempt = attempt.flatMap { $0.status == task.status ? $0.number : nil }
        lock = task.status == "completed" ? report?.locks.first { lock in
            lock.contractTaskID == task.id && lock.active && (currentAttempt == nil || lock.attempt == currentAttempt)
        } : nil
        let failed = task.status == "failed"
        violations = failed ? report?.violations.filter {
            $0.taskID == task.id && $0.attempt == currentAttempt
        } ?? [] : []
        hasPathViolation = failed && (!violations.isEmpty || task.result?.contains("contract_path_violation") == true)
        redUnexpectedlyPassed = failed && task.result?.contains("contract_red_check_unexpectedly_passed") == true
    }
}

extension WorkbenchStore {
    func contractPresentation(for task: TaskWire) -> ContractPresentation {
        ContractPresentation(task: task, attempt: taskAttempts[task.id]?.last, report: contractLocks)
    }
}

struct ContractBadges: View {
    let evidence: ContractPresentation

    var body: some View {
        if let lock = evidence.lock {
            if !lock.lockedPaths.isEmpty {
                EvidenceCapsule(title: "契约已锁定", symbol: "lock.fill", tint: .teal)
            }
            if lock.redVerified {
                EvidenceCapsule(title: "红灯已验", symbol: "circle.fill", tint: .red)
            }
        }
        if evidence.hasPathViolation {
            EvidenceCapsule(title: "违反契约锁", symbol: "lock.trianglebadge.exclamationmark.fill", tint: .red)
        }
        if evidence.redUnexpectedlyPassed {
            EvidenceCapsule(title: "红灯校验意外通过", symbol: "exclamationmark.circle.fill", tint: .red)
        }
    }
}

struct ContractLockView: View {
    let evidence: ContractPresentation

    var body: some View {
        if let lock = evidence.lock {
            Callout(tint: .teal, symbol: "lock.shield") {
                HStack { ContractBadges(evidence: evidence) }
                Text("契约提交 \(lock.commitOID.prefix(7)) · 第 \(lock.attempt) 次尝试").font(.caption)
                if let code = lock.redExitCode, lock.redVerified {
                    Text("红灯校验按预期失败，退出码 \(code)。").font(.caption)
                }
                ForEach(lock.lockedPaths, id: \.self) { path in
                    Text(verbatim: path).font(.callout.monospaced()).textSelection(.enabled)
                }
            }
        }
        if evidence.hasPathViolation {
            Callout(tint: .red, symbol: "lock.trianglebadge.exclamationmark.fill") {
                Text("改动触及锁定路径").font(.headline)
                Text("contract_path_violation").font(.caption.monospaced()).textSelection(.enabled)
                ForEach(Array(evidence.violations.enumerated()), id: \.offset) { _, violation in
                    Text("契约节点 #\(violation.contractTaskID) · 契约尝试 \(violation.contractAttempt)").font(.caption)
                    ForEach(violation.paths, id: \.self) { path in
                        Text(verbatim: path).font(.callout.monospaced()).textSelection(.enabled)
                    }
                }
            }
        }
        if evidence.redUnexpectedlyPassed {
            Callout(tint: .red, symbol: "exclamationmark.circle") {
                Text("红灯校验意外通过").font(.headline)
                Text("契约提交上的校验命令退出码为 0。下游实现正在等待有效的红灯。").font(.callout)
            }
        }
    }
}

struct ContractGateEditor: View {
    @Binding var node: PipelineNodeWire
    @State private var pathsText: String
    @State private var commandText: String
    @State private var expanded: Bool

    init(node: Binding<PipelineNodeWire>) {
        _node = node
        let value = node.wrappedValue
        _pathsText = State(initialValue: Self.displayPaths(value.contractLockPaths ?? []))
        _commandText = State(initialValue: PipelinePresets.displayCommand(value.verifyRedCheck ?? []))
        _expanded = State(initialValue: value.lockCreatedPaths == true || value.contractLockPaths?.isEmpty == false || value.verifyRedCheck != nil)
    }

    // JSON arrays also represent literal commas and leading or trailing spaces in imported Git paths.
    static func displayPaths(_ paths: [String]) -> String {
        if paths.contains(where: { $0.contains(",") || $0 != $0.trimmingCharacters(in: .whitespaces) }),
           let data = try? JSONEncoder().encode(paths) {
            return String(decoding: data, as: UTF8.self)
        }
        return paths.joined(separator: "\n")
    }

    static func parsePaths(_ text: String) -> [String]? {
        if let paths = try? JSONDecoder().decode([String].self, from: Data(text.utf8)) {
            return paths.isEmpty ? nil : paths
        }
        let paths = text.split { $0 == "," || $0.isNewline }
            .map { $0.trimmingCharacters(in: .whitespaces) }.filter { !$0.isEmpty }
        return paths.isEmpty ? nil : paths
    }

    var body: some View {
        DisclosureGroup("契约锁与红绿测试闸门", isExpanded: $expanded) {
            VStack(alignment: .leading, spacing: 10) {
                Toggle("锁定此节点产物路径", isOn: Binding(
                    get: { node.lockCreatedPaths == true }, set: { node.lockCreatedPaths = $0 ? true : nil }
                ))
                .toggleStyle(.switch)
                LabeledContent("锁定路径") {
                    TextField("tests/contract/**，多项用英文逗号或换行分隔", text: Binding(
                        get: { pathsText }, set: { text in
                            pathsText = text
                            node.contractLockPaths = Self.parsePaths(text)
                        }
                    ), axis: .vertical)
                    .lineLimit(1...5)
                }
                LabeledContent("红灯校验命令") {
                    TextField("可选，如 sh tests/contract/check.sh", text: Binding(
                        get: { commandText }, set: { text in
                            commandText = text
                            let argv = PipelinePresets.tokenizeCommand(text)
                            node.verifyRedCheck = argv.isEmpty ? nil : argv
                        }
                    ))
                }
            }
            .font(.callout)
            .textFieldStyle(.roundedBorder)
            .controlSize(.small)
            .padding(10)
            .background(Palette.well, in: RoundedRectangle(cornerRadius: Radius.row))
        }
    }
}
