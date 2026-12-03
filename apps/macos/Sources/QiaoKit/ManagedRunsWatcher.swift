import CoreServices
import Darwin
import Foundation

/// Watches database creation within the two levels inspected by the CLI.
final class ManagedRunsWatcher {
    private final class Handler {
        let root: String
        let onChange: @Sendable () -> Void

        init(root: String, onChange: @escaping @Sendable () -> Void) {
            self.root = root
            self.onChange = onChange
        }
    }

    private var stream: FSEventStreamRef?
    private var rootSource: DispatchSourceFileSystemObject?

    init?(directory: URL, onChange: @escaping @Sendable () -> Void) {
        let root = ProjectRunsScanner.canonicalPath(directory.path)
        let handler = Handler(root: root, onChange: onChange)
        defer { withExtendedLifetime(handler) {} }
        var context = FSEventStreamContext(
            version: 0, info: Unmanaged.passUnretained(handler).toOpaque(),
            retain: { info in
                _ = Unmanaged<Handler>.fromOpaque(info!).retain()
                return info
            }, release: { info in Unmanaged<Handler>.fromOpaque(info!).release() }, copyDescription: nil
        )
        // The stream coalesces bursts of filesystem activity over 300 ms.
        let stream = FSEventStreamCreate(nil, { _, info, count, paths, flags, _ in
            guard let info else { return }
            let handler = Unmanaged<Handler>.fromOpaque(info).takeUnretainedValue()
            let cPaths = paths.assumingMemoryBound(to: UnsafePointer<CChar>.self)
            for index in 0..<count {
                let event = flags[index]
                if event & UInt32(kFSEventStreamEventFlagMustScanSubDirs) != 0 {
                    handler.onChange()
                    break
                }
                let changes = kFSEventStreamEventFlagItemCreated | kFSEventStreamEventFlagItemRemoved | kFSEventStreamEventFlagItemRenamed
                guard event & UInt32(changes) != 0 else { continue }
                let path = URL(fileURLWithPath: String(cString: cPaths[index]))
                let parent = path.deletingLastPathComponent()
                let isRunFolder = event & UInt32(kFSEventStreamEventFlagItemIsDir) != 0 && parent.path == handler.root
                let isDatabase = ["db", "sqlite", "sqlite3"].contains(path.pathExtension.lowercased())
                    && (parent.path == handler.root || parent.deletingLastPathComponent().path == handler.root)
                if isRunFolder || isDatabase {
                    handler.onChange()
                    break
                }
            }
        }, &context, [root] as CFArray, FSEventStreamEventId(kFSEventStreamEventIdSinceNow),
            0.3, FSEventStreamCreateFlags(kFSEventStreamCreateFlagFileEvents))
        if let stream {
            FSEventStreamSetDispatchQueue(stream, .global(qos: .utility))
            if FSEventStreamStart(stream) {
                self.stream = stream
                return
            }
            FSEventStreamInvalidate(stream)
            FSEventStreamRelease(stream)
        }

        // A sandbox may deny fseventsd. Kernel directory notifications still see new run folders.
        let fd = open(root, O_EVTONLY | O_CLOEXEC | O_NOFOLLOW)
        guard fd >= 0 else { return nil }
        let queue = DispatchQueue(label: "io.qiao.managed-runs-watch", qos: .utility)
        let source = DispatchSource.makeFileSystemObjectSource(fileDescriptor: fd, eventMask: .write, queue: queue)
        let timer = DispatchSource.makeTimerSource(queue: queue)
        timer.setEventHandler(handler: onChange)
        source.setEventHandler { timer.schedule(deadline: .now() + .milliseconds(300)) }
        source.setCancelHandler {
            timer.cancel()
            close(fd)
        }
        timer.activate()
        source.activate()
        rootSource = source
    }

    deinit {
        rootSource?.cancel()
        if let stream {
            FSEventStreamStop(stream)
            FSEventStreamInvalidate(stream)
            FSEventStreamRelease(stream)
        }
    }
}
