import Foundation

/// Owned by a single bridge reader. The application only sees hello once
/// the local handshake has finished, so it cannot send video.enable early.
struct RWPMessageReader {
    let input: FileHandle
    private var buffer = Data()
    private var read = 0
    private var pendingHello: [String: Any]?
    private(set) var binaryFramesEnabled = false

    init(_ input: FileHandle) { self.input = input }

    typealias Message = (object: [String: Any], payload: Data?)
    mutating func next(enableBinaryFrames: () -> Void) throws -> Message? {
        while true {
            if read == buffer.endIndex {
                buffer.removeAll(keepingCapacity: true)
                read = 0
                let chunk = try readPipeChunk(from: input)
                if chunk.isEmpty { return nil }
                buffer.append(chunk)
            } else if read >= 65_536 {
                buffer = Data(buffer[read...])
                read = 0
            }
            let deadline = ProcessInfo.processInfo.systemUptime + 15
            if buffer[read] == 0 {
                guard binaryFramesEnabled else { throw HostError.message("未协商二进制帧") }
                return try binaryFrame(deadline: deadline)
            }
            // Search each byte once, even for multi-megabyte legacy frames.
            var scanned = read
            while true {
                if let newline = buffer[scanned...].firstIndex(of: 10) {
                    guard newline - read <= maximumLine else { throw HostError.message("协议消息过大") }
                    let line = buffer[read..<newline]
                    read = newline + 1
                    if line.isEmpty { break }
                    let object = try Self.parse(line)
                    let type = object["type"] as? String
                    if type == "local.binary_frame.ready" {
                        guard let hello = pendingHello, object.count == 2, Self.uniqueFields(line, count: 2)
                        else { throw HostError.message("二进制帧确认无效") }
                        pendingHello = nil
                        binaryFramesEnabled = true
                        return (hello, nil)
                    }
                    if type == "hello", (object["capabilities"] as? [String])?.contains("local.binary_frame.v1") == true {
                        guard pendingHello == nil, !binaryFramesEnabled else { throw HostError.message("重复协商二进制帧") }
                        pendingHello = object
                        enableBinaryFrames()
                        break
                    }
                    guard pendingHello == nil, !(binaryFramesEnabled && type == "frame")
                    else { throw HostError.message("二进制帧协商错误") }
                    return (object, nil)
                }
                scanned = buffer.endIndex
                guard scanned - read <= maximumLine else { throw HostError.message("协议消息未终止或过大") }
                try appendChunk(deadline: deadline)
            }
        }
    }

    private mutating func appendChunk(deadline: TimeInterval, remaining: Int = 65_536) throws {
        let chunk = try readPipeChunk(from: input, maximumCount: min(remaining, 65_536), deadline: deadline)
        guard !chunk.isEmpty else { throw POSIXError(.ECONNRESET) }
        buffer.append(chunk)
    }

    private mutating func fill(to end: Int, deadline: TimeInterval) throws {
        while buffer.endIndex < end { try appendChunk(deadline: deadline, remaining: end - buffer.endIndex) }
    }

    private mutating func binaryFrame(deadline: TimeInterval) throws -> Message {
        let metaStart = read + 12
        try fill(to: metaStart, deadline: deadline)
        let (metaLength, payloadLength) = buffer.withUnsafeBytes { bytes in
            (Int(UInt32(bigEndian: bytes.loadUnaligned(fromByteOffset: read + 4, as: UInt32.self))),
             Int(UInt32(bigEndian: bytes.loadUnaligned(fromByteOffset: read + 8, as: UInt32.self))))
        }
        guard buffer[read...].starts(with: [0, 0x50, 0x46, 0x42]),
              (1...65_536).contains(metaLength), (1...12 * 1024 * 1024).contains(payloadLength)
        else { throw HostError.message("二进制帧头无效") }
        let payloadStart = metaStart + metaLength, end = payloadStart + payloadLength
        try fill(to: payloadStart, deadline: deadline)
        let object = try Self.parse(buffer[metaStart..<payloadStart])
        guard object["type"] as? String == "frame", object["data"] == nil, object["png"] == nil,
              Self.uniqueFields(buffer[metaStart..<payloadStart], count: object.count)
        else { throw HostError.message("二进制帧元数据无效") }
        try fill(to: end, deadline: deadline)
        read = end
        return (object, Data(buffer[payloadStart..<end]))
    }

    private static func parse(_ bytes: Data) throws -> [String: Any] {
        guard let object = try JSONSerialization.jsonObject(with: bytes) as? [String: Any],
              object["type"] is String, unsignedInteger(object["version"]) == 1
        else { throw HostError.message("RWP 协议格式或版本错误") }
        return object
    }

    // JSONSerialization collapses duplicate keys, including escaped spellings.
    // After parsing, compare its dictionary size to the raw top-level field count.
    private static func uniqueFields(_ bytes: Data, count: Int) -> Bool {
        guard String(data: bytes, encoding: .utf8) != nil else { return false }
        var quoted = false, escaped = false, depth = 0, fields = 0
        var comma = false
        for byte in bytes {
            if quoted {
                if escaped { escaped = false }
                else if byte == 0x5c { escaped = true }
                else if byte == 0x22 { quoted = false }
            } else {
                switch byte {
                case 0: return false
                case 9, 10, 13, 32: continue
                case 0x22: quoted = true
                case 0x7b, 0x5b: depth += 1
                case 0x7d, 0x5d:
                    if comma { return false } // Foundation accepts trailing commas.
                    depth -= 1
                case 0x3a where depth == 1: fields += 1
                default: break
                }
                comma = byte == 0x2c
            }
        }
        return fields == count
    }
}
