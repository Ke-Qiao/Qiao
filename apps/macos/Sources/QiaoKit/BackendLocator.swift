import Foundation

public enum BackendLocator {
    public static let userDefaultsKey = "qiaoExecutablePathOverride"

    /// Resolves the `qiao` CLI executable path across custom settings, environment, app bundle, Cargo workspace, and PATH.
    public static func resolve(customPath: String? = nil) -> URL? {
        let overridePath = customPath ?? UserDefaults.standard.string(forKey: userDefaultsKey)
        if let overridePath, !overridePath.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            let expanded = (overridePath as NSString).expandingTildeInPath
            if isExecutableFile(atPath: expanded) {
                return URL(fileURLWithPath: expanded)
            }
        }

        if let envBin = ProcessInfo.processInfo.environment["QIAO_BIN"], isExecutableFile(atPath: envBin) {
            return URL(fileURLWithPath: envBin)
        }

        // 1. Embedded inside Qiao.app bundle (`Contents/Helpers/qiao` or `Contents/MacOS/qiao-cli`)
        let bundleURL = Bundle.main.bundleURL
        let embeddedCandidates = [
            bundleURL.appendingPathComponent("Contents/Helpers/qiao").path,
            Bundle.main.executableURL?.deletingLastPathComponent().appendingPathComponent("qiao-cli").path
        ].compactMap { $0 }
        for candidate in embeddedCandidates where isExecutableFile(atPath: candidate) {
            return URL(fileURLWithPath: candidate)
        }

        // 2. Ancestor Cargo workspace target (`target/release/qiao`, `target/debug/qiao`) for `swift run` & `swift test`
        var searchRoots: [URL] = [
            URL(fileURLWithPath: FileManager.default.currentDirectoryPath),
            URL(fileURLWithPath: #filePath).deletingLastPathComponent()
        ]
        if let execDir = Bundle.main.executableURL?.deletingLastPathComponent() {
            searchRoots.append(execDir)
        }

        for start in searchRoots {
            var cursor = start
            for _ in 0..<8 {
                let releaseBin = cursor.appendingPathComponent("target/release/qiao").path
                if isExecutableFile(atPath: releaseBin) {
                    return URL(fileURLWithPath: releaseBin)
                }
                let debugBin = cursor.appendingPathComponent("target/debug/qiao").path
                if isExecutableFile(atPath: debugBin) {
                    return URL(fileURLWithPath: debugBin)
                }
                let parent = cursor.deletingLastPathComponent()
                if parent.path == cursor.path { break }
                cursor = parent
            }
        }

        // 3. Standard user & system binary locations
        let home = FileManager.default.homeDirectoryForCurrentUser.path
        var standardCandidates = [
            "\(home)/.cargo/bin/qiao",
            "\(home)/.local/bin/qiao",
            "/opt/homebrew/bin/qiao",
            "/usr/local/bin/qiao"
        ]
        if let pathEnv = ProcessInfo.processInfo.environment["PATH"] {
            for dir in pathEnv.split(separator: ":") {
                standardCandidates.append("\(dir)/qiao")
            }
        }

        for candidate in standardCandidates where isExecutableFile(atPath: candidate) {
            return URL(fileURLWithPath: candidate)
        }

        return nil
    }

    public static func isExecutableFile(atPath path: String) -> Bool {
        var isDir: ObjCBool = false
        guard FileManager.default.fileExists(atPath: path, isDirectory: &isDir), !isDir.boolValue else {
            return false
        }
        return FileManager.default.isExecutableFile(atPath: path)
    }

    /// Read a short diagnostic response without blocking the UI or starting a run.
    static func diagnosticOutput(from executable: URL, arguments: [String]) async -> Data? {
        let overrides = AgentBinaryOverrides.load()
        return await Task.detached(priority: .utility) {
            let process = Process()
            let output = Pipe()
            process.executableURL = executable
            process.arguments = arguments
            process.environment = overrides.environment(inheriting: ProcessInfo.processInfo.environment)
            process.standardInput = FileHandle.nullDevice
            process.standardOutput = output
            process.standardError = FileHandle.nullDevice
            do {
                try process.run()
                let data = output.fileHandleForReading.readDataToEndOfFile()
                process.waitUntilExit()
                return process.terminationStatus == 0 ? data : nil
            } catch { return nil }
        }.value
    }
}
