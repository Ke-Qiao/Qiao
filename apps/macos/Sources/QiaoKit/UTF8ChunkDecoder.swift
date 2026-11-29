import Foundation

/// Shared UTF-8 boundary-safe decoder for streaming byte pages (`check_log`) and tail-sliced files (`driver.log`).
public struct UTF8ChunkDecoder: Sendable, Equatable {
    public private(set) var carry: [UInt8] = []

    public init() {}

    public mutating func reset() {
        carry.removeAll(keepingCapacity: false)
    }

    /// Appends a raw byte chunk, holding back any incomplete trailing multi-byte UTF-8 sequence
    /// in `carry` until the next chunk arrives.
    public mutating func append(_ chunk: [UInt8]) -> String {
        guard !chunk.isEmpty else { return "" }
        var buffer: [UInt8]
        if carry.isEmpty {
            buffer = chunk
        } else {
            buffer = carry
            buffer.append(contentsOf: chunk)
            carry.removeAll(keepingCapacity: true)
        }

        let splitIndex = Self.trailingIncompleteStartIndex(in: buffer[...])
        if splitIndex < buffer.count {
            carry = Array(buffer[splitIndex..<buffer.count])
        }
        guard splitIndex > 0 else { return "" }
        return String(decoding: buffer[0..<splitIndex], as: UTF8.self)
    }

    /// Flushes any remaining bytes in `carry` (e.g. when a stream closes permanently).
    public mutating func flush() -> String {
        guard !carry.isEmpty else { return "" }
        let remaining = carry
        carry.removeAll(keepingCapacity: false)
        return String(decoding: remaining, as: UTF8.self)
    }

    /// Decodes a tail-sliced `Data` buffer, skipping leading UTF-8 continuation bytes when `skipLeadingContinuations`
    /// is true and trimming any incomplete trailing sequence at EOF.
    public static func decodeTailSlice(_ data: Data, skipLeadingContinuations: Bool) -> String {
        guard !data.isEmpty else { return "" }
        let bytes = Array(data)
        var start = 0
        if skipLeadingContinuations {
            while start < bytes.count && (bytes[start] & 0b1100_0000) == 0b1000_0000 {
                start += 1
            }
        }
        guard start < bytes.count else { return "" }
        let slice = bytes[start..<bytes.count]
        let validEnd = trailingIncompleteStartIndex(in: slice)
        guard validEnd > start else { return "" }
        return String(decoding: bytes[start..<validEnd], as: UTF8.self)
    }

    /// Trims a string to at most `maxUTF8Bytes` from the end, aligned cleanly on a UTF-8 character boundary.
    public static func trimToTrailingUTF8Bytes(_ text: String, maxUTF8Bytes: Int) -> (text: String, wasTrimmed: Bool) {
        guard maxUTF8Bytes > 0 else { return ("", !text.isEmpty) }
        let utf8 = Array(text.utf8)
        guard utf8.count > maxUTF8Bytes else { return (text, false) }
        var start = utf8.count - maxUTF8Bytes
        while start < utf8.count && (utf8[start] & 0b1100_0000) == 0b1000_0000 {
            start += 1
        }
        return (String(decoding: utf8[start..<utf8.count], as: UTF8.self), true)
    }

    private static func trailingIncompleteStartIndex(in slice: ArraySlice<UInt8>) -> Int {
        let end = slice.endIndex
        let start = slice.startIndex
        let maxLookback = min(4, end - start)
        guard maxLookback > 0 else { return end }

        for back in 1...maxLookback {
            let idx = end - back
            let byte = slice[idx]
            if byte < 0x80 {
                return end
            }
            if (byte & 0b1100_0000) != 0b1000_0000 {
                let expectedLength: Int?
                if (byte & 0b1110_0000) == 0b1100_0000 {
                    expectedLength = 2
                } else if (byte & 0b1111_0000) == 0b1110_0000 {
                    expectedLength = 3
                } else if (byte & 0b1111_1000) == 0b1111_0000 {
                    expectedLength = 4
                } else {
                    expectedLength = nil
                }
                if let expectedLength, (end - idx) < expectedLength {
                    return idx
                }
                return end
            }
        }
        return end
    }
}
