import Foundation
import SwiftUI

struct FriendlyDiagnostic: Equatable {
    enum Category: Equatable {
        case diskFull, rateLimit, proxyBlocked, authRequired, billingQuota, timeout
        case mergeConflict, missingTool, folderModifiedExternally, cancelled, unknown
    }

    enum Action: Equatable {
        case openSettings, resumeDriver, retryTask, none

        var title: String {
            switch self {
            case .openSettings: "打开设置"
            case .resumeDriver: "恢复运行"
            case .retryTask: "重试任务"
            case .none: ""
            }
        }
    }

    let category: Category
    let title: String
    let explanation: String
    let suggestion: String
    let recommendedAction: Action
    let technicalDetails: String
}

enum FriendlyDiagnostics {
    static func explain(_ rawError: String) -> FriendlyDiagnostic {
        let details = sanitized(rawError)
        let text = details.lowercased()
        func mentions(_ phrases: String...) -> Bool { phrases.contains(where: text.contains) }
        func matches(_ pattern: String) -> Bool { text.range(of: pattern, options: .regularExpression) != nil }
        // A path, stack frame line number or PID can contain the same digits as an HTTP status.
        func status(_ codes: String) -> Bool {
            matches(#"(?:\b(?:http(?:/\d(?:\.\d)?)?|status(?:[ _]?code)?|error(?: code)?)[ \t:=\"']+|(?m:^[ \t]*))(?:\#(codes))(?![\w./])"#)
        }
        func diagnostic(_ category: FriendlyDiagnostic.Category, _ title: String, _ explanation: String,
                        _ suggestion: String, _ action: FriendlyDiagnostic.Action) -> FriendlyDiagnostic {
            FriendlyDiagnostic(category: category, title: title, explanation: explanation, suggestion: suggestion,
                               recommendedAction: action, technicalDetails: details)
        }

        if mentions("disk quota exceeded", "no space left", "disk is full", "disk full", "database or disk is full")
            || matches(#"(?<![\w/.-])(?:enospc|edquot)\b"#) {
            return diagnostic(.diskFull, "磁盘空间不足", "保存这次工作时，可用的磁盘空间用完了。",
                              "请先清理磁盘空间，再继续运行。", .resumeDriver)
        }
        // Providers can report a billing failure inside an HTTP 429 response.
        if mentions("insufficient_quota", "insufficient quota", "payment required", "insufficient credit",
                    "insufficient organization credit", "credit balance", "out of credits", "billing quota",
                    "billing hard limit", "billing_hard_limit", "billing limit", "billing or credit") || status("402") {
            return diagnostic(.billingQuota, "服务账户余额或额度不足", "当前账户的可用额度不足以完成这次请求。",
                              "请在服务商账户中检查余额和用量上限，恢复额度后再重试。", .retryTask)
        }
        if mentions("usage limit", "hit your limit", "rate limit", "rate-limit", "rate_limit", "too many requests",
                    "at capacity", "overloaded", "try again at", "resource_exhausted", "resource exhausted")
            || status("429|529") {
            let retryTime = details.range(of: #"(?i)(?<=try again at )(?:\d{4}-\d{2}-\d{2}[T ])?[0-2]?\d:[0-5]\d(?::[0-5]\d)?(?:[ \t]*(?:am|pm))?(?:[ \t]*(?:utc|gmt|pst|pdt|est|edt|z)(?:[+-]\d{1,2}(?::?\d{2})?)?)?\b"#,
                                          options: .regularExpression).map { String(details[$0]) }
            let explanation = retryTime.map { "助手服务暂时限制了请求，服务商提示可在 \($0) 后重试。" }
                ?? "助手服务暂时无法接收更多请求。"
            return diagnostic(.rateLimit, "助手服务暂时繁忙或已达用量上限", explanation,
                              "请等服务恢复或用量重置后再重试。", .retryTask)
        }
        if mentions("proxy routing", "routing discovery", "proxy discovery", "worker_proxy", "worker proxy",
                    "http connect failed", "direct ip access", "proxy authentication", "proxyconnect", "connect to proxy",
                    "resolve proxy", "proxy connection", "tunnel connection failed") || status("407") {
            return diagnostic(.proxyBlocked, "助手无法通过代理连接", "连接助手服务时，网络代理未能转发请求。",
                              "请在设置的「代理与服务」中检查 Worker 代理。网络允许直连时，可选「直连」并点「应用」，然后恢复运行。", .openSettings)
        }
        if mentions("not logged in", "not authenticated", "unauthenticated", "unauthorized", "authentication failed",
                    "authentication required", "authentication_error", "please run /login", "login required",
                    "sign in", "sign-in", "log in", "invalid api key", "invalid_api_key", "api key is invalid",
                    "missing api key", "api key not found", "api key required", "no api key") || status("401") {
            return diagnostic(.authRequired, "助手需要登录", "助手服务未接受当前的登录信息。",
                              "请打开对应的助手重新登录，或更新它使用的密钥，然后重试。", .retryTask)
        }
        if mentions("timed out", "idle limit", "idle timeout", "wall-time", "wall time limit", "deadline exceeded",
                    "deadline expired", "etimedout") || matches(#"(?<![\w/.-])timeout(?![\w/.-])"#) {
            return diagnostic(.timeout, "任务等待超时", "助手未能在规定时间内完成工作。",
                              "可以重试；如果再次超时，可以在重试反馈中缩小任务范围。", .retryTask)
        }
        if mentions("modified externally", "changed externally", "added externally", "external modification",
                    "changed on disk", "changed in the original folder", "modified outside", "changed outside", "uncommitted change",
                    "uncommitted file", "would be overwritten by", "working tree is dirty", "worktree is dirty") {
            return diagnostic(.folderModifiedExternally, "项目文件已有其他修改", "项目里已有其他改动，继续写入可能覆盖它们。",
                              "请先核对并保留自己的改动，或将本次结果导出到新文件夹。", .none)
        }
        if mentions("merge conflict", "merge_conflict", "conflict (", "automatic merge failed", "unmerged paths",
                    "cannot fast-forward", "non-fast-forward", "not possible to fast-forward", "not a fast-forward")
            || matches(#"(?<![\w/.-])conflicted(?![\w/.-])"#) {
            return diagnostic(.mergeConflict, "文件改动需要协调", "两份改动无法直接合并。",
                              "请查看合并任务，让助手协调相互冲突的改动。", .none)
        }
        if mentions("cli unavailable", "command not found", "executable file not found", "executable not found",
                    "cli not found", "tool not found", "not found in path", "not found on path")
            || matches(#"\bexit(?:ed)?(?: with)?(?: exit)?(?: status| code)?[ :=]+127\b"#)
            || matches(#"\b(?:spawn(?:ing)?|launch(?:ing)?|execut(?:e|ing)|executable|command|running check)\s+[^\n:]+[: \t]+(?:enoent|not found|no such file or directory)\b"#)
            || matches(#"\b(?:codex|claude|claude-code|agy|git|qiao|cargo|swift|npm|pnpm|yarn|pytest|python3?|go|gradle|make)(?: cli)?[ :]+(?:not found|no such file or directory)\b"#) {
            return diagnostic(.missingTool, "找不到需要的工具", "Qiao 无法启动完成这项工作所需的本机工具。",
                              "请在「代理与服务」中查看工具状态，安装对应工具或检查其位置。", .openSettings)
        }
        if matches(#"(?<![\w/.-])cancel(?:l)?ed(?![\w/.-])"#) {
            return diagnostic(.cancelled, "工作已取消", "本次工作在完成前被取消了。",
                              "如果还需要这项工作，可以重新发起。", .none)
        }
        return diagnostic(.unknown, "工作未能完成", "Qiao 暂时无法判断停止的原因。",
                          details.isEmpty ? "可以重试这项工作。" : "可以查看技术详情，或重试这项工作。", .retryTask)
    }

    private static let redactions: [(NSRegularExpression, String)] = [
        // Keep line breaks and stack frames. Remove terminal controls before masking credentials.
        (#"\x1B\][^\x07\x1B]*(?:\x07|\x1B\\)|\x1B\[[0-?]*[ -/]*[@-~]|[\x00-\x08\x0B\x0C\x0E-\x1F\x7F]"#, ""),
        (#"(?is)-----BEGIN [^-]*PRIVATE KEY-----.*?(?:-----END [^-]*PRIVATE KEY-----|\z)"#, "[REDACTED]"),
        (#"(?i)([a-z][a-z0-9+.-]*://)[^/\s@]+@"#, "$1[REDACTED]@"),
        (#"(?i)\b(bearer|basic)[ \t]+[a-z0-9._~+/=-]+"#, "$1 [REDACTED]"),
        (#"(?i)\b(?:sk-|gh[pousr]_|github_pat_|xox[baprs]-|qsvc_|qclaim_|AIza|AKIA|ASIA)[a-z0-9._-]+|\beyJ[\w-]+\.[\w-]+\.[\w-]+\b"#, "[REDACTED]"),
        (#"(?i)((?:--[\w-]*(?:api[_-]?key|token|secret|password|passwd|credential)[ \t]+|[\"']?\b[\w.-]*(?:api[_-]?key|token|secret|password|passwd|credential)[\"']?[ \t]*[:=][ \t]*))(?:"(?:\\.|[^"\\])*(?:"|\z)|'(?:\\.|[^'\\])*(?:'|\z)|[^\s,;&\]}]+)"#, "$1[REDACTED]")
    ].map { (try! NSRegularExpression(pattern: $0.0), $0.1) }

    static func sanitized(_ text: String) -> String {
        redactions.reduce(text) { value, rule in
            rule.0.stringByReplacingMatches(in: value, range: NSRange(value.startIndex..., in: value),
                                            withTemplate: rule.1)
        }
    }
}

struct FriendlyErrorCard: View {
    let diagnostic: FriendlyDiagnostic
    var action: (() -> Void)? = nil
    var actionKind: FriendlyDiagnostic.Action? = nil
    var actionDisabled = false
    @State private var showsDetails = false

    var body: some View {
        VStack(alignment: .leading, spacing: Space.s) {
            Label(diagnostic.title, systemImage: "exclamationmark.circle.fill")
                .font(Typo.bodyEmphasis)
                .foregroundStyle(.orange)
            Text(diagnostic.explanation).font(Typo.body)
            Text(diagnostic.suggestion).font(Typo.callout).foregroundStyle(.secondary)
            let kind = actionKind ?? diagnostic.recommendedAction
            if let action, kind != .none {
                Button(kind.title, action: action)
                    .controlSize(.small)
                    .disabled(actionDisabled)
            }
            if !diagnostic.technicalDetails.isEmpty {
                detailsDisclosure
            }
        }
        .fixedSize(horizontal: false, vertical: true)
        .padding(Space.m)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(Color.orange.opacity(Tint.subtle), in: RoundedRectangle(cornerRadius: Radius.card))
    }

    private var detailsDisclosure: some View {
        DisclosureGroup("查看技术详情", isExpanded: $showsDetails) {
            if showsDetails {
                VStack(alignment: .leading, spacing: Space.s) {
                    Text(verbatim: diagnostic.technicalDetails)
                        .font(Typo.mono)
                        .textSelection(.enabled)
                        .frame(maxWidth: .infinity, alignment: .leading)
                    Button("复制") { Platform.copy(diagnostic.technicalDetails) }.buttonStyle(.link)
                }
                .padding(Space.s)
                .background(Palette.well, in: RoundedRectangle(cornerRadius: Radius.control))
            }
        }
        .font(Typo.caption)
    }
}
