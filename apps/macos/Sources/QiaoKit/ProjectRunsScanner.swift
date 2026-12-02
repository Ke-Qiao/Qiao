import Darwin
import Foundation
import os

public enum ProjectRunsScanError: Error, LocalizedError, Sendable, Equatable {
    case unsupportedSubcommand
    case requiresProject
    case missingDirectory(String)
    case executionFailed(String)

    public var errorDescription: String? {
        switch self {
        case .unsupportedSubcommand:
            return "当前 qiao 版本不支持 project-runs 子命令。"
        case .requiresProject:
            return "当前 qiao 版本仅支持按项目扫描。"
        case .missingDirectory(let path):
            return "目录不存在：\(path)"
        case .executionFailed(let message):
            return message
        }
    }
}

public enum ProjectRunsScanner {
    /// Resolves symlinks and firmlinks via POSIX `realpath(3)` to match Rust `std::fs::canonicalize`
    /// (including `/var` -> `/private/var` and `/tmp` -> `/private/tmp`).
    public static func canonicalPath(_ rawPath: String) -> String {
        guard !rawPath.isEmpty else { return "" }
        let standardized = URL(fileURLWithPath: rawPath).standardizedFileURL.path(percentEncoded: false)

        // Fast path: full path exists on disk
        if let resolvedPtr = Darwin.realpath(standardized, nil) {
            defer { free(resolvedPtr) }
            return String(cString: resolvedPtr)
        }

        // Walk up to the nearest existing ancestor so not-yet-created leaf files under `/tmp` or `/var`
        // still canonicalize their existing parent prefix identically to `realpath`.
        var currentURL = URL(fileURLWithPath: standardized)
        var trailingComponents: [String] = []
        while currentURL.path(percentEncoded: false) != "/" && !currentURL.path(percentEncoded: false).isEmpty {
            let candidate = currentURL.path(percentEncoded: false)
            if let resolvedPtr = Darwin.realpath(candidate, nil) {
                defer { free(resolvedPtr) }
                var base = URL(fileURLWithPath: String(cString: resolvedPtr), isDirectory: true)
                for comp in trailingComponents.reversed() {
                    base.appendPathComponent(comp, isDirectory: false)
                }
                let result = base.standardizedFileURL.path(percentEncoded: false)
                return result.count > 1 && result.hasSuffix("/") ? String(result.dropLast()) : result
            }
            trailingComponents.append(currentURL.lastPathComponent)
            currentURL.deleteLastPathComponent()
        }

        return standardized.count > 1 && standardized.hasSuffix("/") ? String(standardized.dropLast()) : standardized
    }

    /// An omitted project requests a single scan of the entire library.
    public static func scan(
        executableURL: URL,
        projectPath: String?,
        libraryPath: String,
        catalogConfiguration: ModelCatalogConfiguration = .load()
    ) async throws -> ProjectRunsOverviewWire {
        let canonicalProject = projectPath.map(canonicalPath)
        let canonicalLibrary = canonicalPath(libraryPath)
        return try await Task.detached(priority: .utility) {
            try scanSync(
                executableURL: executableURL,
                canonicalProject: canonicalProject,
                canonicalLibrary: canonicalLibrary,
                catalogConfiguration: catalogConfiguration
            )
        }.value
    }

    private static func scanSync(
        executableURL: URL,
        canonicalProject: String?,
        canonicalLibrary: String,
        catalogConfiguration: ModelCatalogConfiguration
    ) throws -> ProjectRunsOverviewWire {
        var isDir: ObjCBool = false
        if let canonicalProject, !(FileManager.default.fileExists(atPath: canonicalProject, isDirectory: &isDir) && isDir.boolValue) {
            throw ProjectRunsScanError.missingDirectory(canonicalProject)
        }
        guard FileManager.default.fileExists(atPath: canonicalLibrary, isDirectory: &isDir), isDir.boolValue else {
            throw ProjectRunsScanError.missingDirectory(canonicalLibrary)
        }

        let proc = Process()
        proc.executableURL = executableURL
        proc.environment = catalogConfiguration.environment(inheriting: ProcessInfo.processInfo.environment)
        proc.arguments = ["project-runs", "--library", canonicalLibrary] + (canonicalProject.map { ["--project", $0] } ?? [])

        let outPipe = Pipe()
        let errPipe = Pipe()
        proc.standardOutput = outPipe
        proc.standardError = errPipe

        do {
            try proc.run()
        } catch {
            throw ProjectRunsScanError.executionFailed(error.localizedDescription)
        }

        // Drain stdout & stderr concurrently to prevent pipe buffer deadlock on large libraries
        let stderrBox = OSAllocatedUnfairLock(initialState: Data())
        let errGroup = DispatchGroup()
        errGroup.enter()
        DispatchQueue.global(qos: .utility).async {
            let errBytes = errPipe.fileHandleForReading.readDataToEndOfFile()
            stderrBox.withLock { $0 = errBytes }
            errGroup.leave()
        }
        let stdoutData = outPipe.fileHandleForReading.readDataToEndOfFile()
        errGroup.wait()
        proc.waitUntilExit()

        let stderrData = stderrBox.withLock { $0 }

        let stderrText = String(decoding: stderrData, as: UTF8.self).trimmingCharacters(in: .whitespacesAndNewlines)
        guard proc.terminationStatus == 0 else {
            if canonicalProject == nil, stderrText.contains("--project"),
               stderrText.localizedStandardContains("required") {
                throw ProjectRunsScanError.requiresProject
            }
            if stderrText.localizedStandardContains("unrecognized subcommand")
                || stderrText.localizedStandardContains("unexpected argument") {
                throw ProjectRunsScanError.unsupportedSubcommand
            }
            throw ProjectRunsScanError.executionFailed(stderrText.isEmpty ? "exit \(proc.terminationStatus)" : stderrText)
        }

        do {
            return try JSONDecoder().decode(ProjectRunsOverviewWire.self, from: stdoutData)
        } catch {
            throw ProjectRunsScanError.executionFailed(error.localizedDescription)
        }
    }
}
