import Foundation

/// Incremental byte-offset reader for `check_log` pages (16 KiB per request, retaining up to 256 KiB).
public struct CheckLogStreamState: Sendable, Equatable {
    public enum Availability: Sendable, Equatable {
        case loading
        case available
        case unavailable
        case failed(String)
    }

    public let taskID: Int64
    public private(set) var attempt: UInt32
    public private(set) var nextOffset: UInt64 = 0
    public private(set) var totalSize: UInt64 = 0
    public private(set) var text: String = ""
    public private(set) var isTrimmed: Bool = false
    public private(set) var availability: Availability = .loading
    public private(set) var reachedTerminalEOF: Bool = false

    private var decoder = UTF8ChunkDecoder()

    public static let defaultPageBytes = 16 * 1024
    public static let maxRetainedBytes = 256 * 1024
    public static let maxPagesPerTick = 16

    public init(taskID: Int64, attempt: UInt32) {
        self.taskID = taskID
        self.attempt = attempt
    }

    public var canContinueAutoPolling: Bool {
        if case .failed = availability { return false }
        return !reachedTerminalEOF
    }

    /// Resets offsets and buffers when switching to a new attempt or when the user clicks "重新读取".
    public mutating func reset(forAttempt newAttempt: UInt32) {
        attempt = newAttempt
        nextOffset = 0
        totalSize = 0
        text = ""
        isTrimmed = false
        availability = .loading
        reachedTerminalEOF = false
        decoder.reset()
    }

    /// Advances the stream using the provided `fetchPage` closure.
    /// Returns `false` only if the backend reported an unsupported `check_log` operation (`invalid_request`).
    @discardableResult
    public mutating func poll(
        isTaskTerminal: Bool,
        pageBytes: Int = Self.defaultPageBytes,
        fetchPage: @Sendable (_ taskID: Int64, _ attempt: UInt32, _ offset: UInt64, _ limit: Int) async throws -> CheckLogPageWire
    ) async -> Bool {
        guard canContinueAutoPolling else { return true }

        var pagesRead = 0
        while pagesRead < Self.maxPagesPerTick {
            pagesRead += 1
            do {
                let page = try await fetchPage(taskID, attempt, nextOffset, pageBytes)
                if !page.available {
                    availability = .unavailable
                    let taskDone = isTaskTerminal || ["completed", "failed", "blocked", "abandoned"].contains(page.status)
                    if taskDone {
                        reachedTerminalEOF = true
                    }
                    return true
                }

                availability = .available
                totalSize = page.size
                if !page.data.isEmpty {
                    let appended = decoder.append(page.data)
                    if !appended.isEmpty {
                        text.append(appended)
                        let trimmed = UTF8ChunkDecoder.trimToTrailingUTF8Bytes(text, maxUTF8Bytes: Self.maxRetainedBytes)
                        text = trimmed.text
                        if trimmed.wasTrimmed {
                            isTrimmed = true
                        }
                    }
                }
                nextOffset = page.nextOffset

                if page.hasMore {
                    continue
                } else {
                    let terminal = isTaskTerminal || ["completed", "failed", "blocked", "abandoned"].contains(page.status)
                    if terminal {
                        let tail = decoder.flush()
                        if !tail.isEmpty {
                            text.append(tail)
                        }
                        reachedTerminalEOF = true
                    }
                    return true
                }
            } catch let apiError as QiaoAPIError {
                if apiError.code == "invalid_request" && apiError.message.localizedStandardContains("unknown variant") {
                    return false
                }
                availability = .failed(apiError.message)
                return true
            } catch {
                availability = .failed(error.localizedDescription)
                return true
            }
        }
        return true
    }
}
