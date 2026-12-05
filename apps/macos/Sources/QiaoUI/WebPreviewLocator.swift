import AppKit
import Foundation
import QiaoKit
import SwiftUI

enum WebPreviewLocator {
    static func locate(worktree: URL, changedPaths: [String] = []) -> URL? {
        guard worktree.isFileURL, (worktree.host ?? "").isEmpty,
              worktree.query == nil, worktree.fragment == nil else { return nil }
        let rootPath = worktree.path(percentEncoded: false)
        guard rootPath.hasPrefix("/"), rootPath != "/", !rootPath.hasPrefix("//"),
              !rootPath.utf8.contains(0) else { return nil }
        let components = rootPath.split(separator: "/")
        guard !components.contains("."), !components.contains("..") else { return nil }
        var root = URL(filePath: "/", directoryHint: .isDirectory)
        for (index, component) in components.enumerated() {
            root.append(component: String(component), directoryHint: .notDirectory)
            let kind = fileType(root)
            if kind == .typeDirectory { continue }
            // macOS system root symlinks (/var -> private/var, /tmp -> private/tmp, /etc -> private/etc)
            // remain present even after URL.resolvingSymlinksInPath().
            if index == 0, kind == .typeSymbolicLink, ["var", "tmp", "etc"].contains(String(component)) {
                continue
            }
            return nil
        }

        let html = changedPaths.filter {
            ["html", "htm"].contains(($0 as NSString).pathExtension.lowercased())
        }
        let isIndex: (String) -> Bool = { ($0 as NSString).lastPathComponent.lowercased() == "index.html" }
        candidate: for path in html.filter(isIndex) + html.filter({ !isIndex($0) }) + ["index.html"] {
            let parts = path.split(separator: "/", omittingEmptySubsequences: false)
            guard !parts.contains(""), !parts.contains("."), !parts.contains(".."),
                  !path.contains("\\"), !path.utf8.contains(0), let name = parts.last else { continue }
            var directory = root
            for part in parts.dropLast() {
                directory.append(component: String(part), directoryHint: .notDirectory)
                guard fileType(directory) == .typeDirectory else { continue candidate }
            }
            let file = directory.appending(component: String(name), directoryHint: .notDirectory)
            if fileType(file) == .typeRegular { return file }
        }
        return nil
    }

    // Inspect the entry itself (including each directory), without following symbolic links.
    private static func fileType(_ url: URL) -> FileAttributeType? {
        (try? FileManager.default.attributesOfItem(atPath: url.path(percentEncoded: false)))?[.type] as? FileAttributeType
    }
}

struct WebPreviewSource: Equatable, Sendable {
    let runID: UUID
    let taskID: Int64
    let attempt: UInt32
    let commit: String?
    let worktree: URL
    let project: URL?
    let touchedPaths: [String]
    let diff: String

    @MainActor init?(store: WorkbenchStore, task: TaskWire) {
        guard task.isReviewableGitTask, let runID = store.selectedRunID,
              store.snapshot?.tasks.contains(task) == true else { return nil }
        let change: GitChangeRecord?
        if case .gitChange(let result) = ParsedTaskResult.parse(raw: task.result, agent: task.agent, status: task.status, role: task.role) {
            change = result
        } else {
            change = nil
        }
        let latest = store.taskAttempts[task.id]?.last
        if let latest, latest.status != "completed" { return nil }
        let review = store.taskReviews[task.id]
        let work = store.liveTaskWork[task.id]
        let number = latest?.number ?? review?.attempt ?? work?.attempt ?? 1
        if let review {
            guard review.taskID == task.id, review.attempt == number else { return nil }
            if let change, change.commit != review.commit { return nil }
        }
        let live = work.flatMap {
            $0.taskID == task.id && $0.attempt == number && $0.worktreeExists ? $0 : nil
        }
        if let recorded = latest?.worktree, let change, recorded != change.worktree { return nil }
        guard let path = latest?.worktree ?? change?.worktree ?? live?.worktreePath,
              path.hasPrefix("/") else { return nil }
        self.runID = runID
        taskID = task.id
        attempt = number
        commit = change?.commit ?? review?.commit
        worktree = URL(filePath: path, directoryHint: .isDirectory)
        let original = store.snapshot?.project?.root ?? change?.project.root ?? store.selectedRun?.projectPath
        project = original.map { URL(filePath: $0, directoryHint: .isDirectory) }
        if let live, live.worktreePath == path {
            touchedPaths = live.touchedFiles.filter { $0.kind != .deleted }.map(\.path)
        } else {
            touchedPaths = []
        }
        diff = review?.diff ?? ""
    }

    func locate() async -> URL? {
        if let project,
           project.resolvingSymlinksInPath().pathComponents == worktree.resolvingSymlinksInPath().pathComponents {
            return nil
        }
        let document = await DiffParser.shared.parse(diff)
        let reviewedPaths = document.files.filter { !$0.isDeleted }.map(\.path)
        return WebPreviewLocator.locate(worktree: worktree, changedPaths: reviewedPaths + touchedPaths)
    }
}

extension View {
    /// Attach the lookup to the panel so a missing preview occupies no space in its action row.
    func findWebPreview(_ source: WebPreviewSource?, available: Binding<WebPreviewSource?>) -> some View {
        task(id: source) {
            available.wrappedValue = nil
            guard let source, await source.locate() != nil, !Task.isCancelled else { return }
            available.wrappedValue = source
        }
    }
}

struct WebPreviewButton: View {
    let store: WorkbenchStore
    let task: TaskWire
    @Binding var available: WebPreviewSource?

    var body: some View {
        if let source = available, source == WebPreviewSource(store: store, task: task) {
            Button {
                Task {
                    let file = await source.locate()
                    guard WebPreviewSource(store: store, task: task) == source else { return }
                    guard let file else {
                        available = nil
                        store.bannerErrorMessage = "预览的网页文件已不可用。"
                        return
                    }
                    if !NSWorkspace.shared.open(file) {
                        store.bannerErrorMessage = "无法打开这个网页文件。"
                    }
                }
            } label: {
                Label("在浏览器预览网页", systemImage: "globe")
            }
        }
    }
}
