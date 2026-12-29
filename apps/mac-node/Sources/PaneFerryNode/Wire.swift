import Foundation
import Darwin

let wireLimit = 16 * 1024 * 1024
let pixelLimit = 8_000_000
enum NodeError: String, Error {
    case invalid_request, sharing_disabled, screen_recording_required, accessibility_required
    case app_not_approved, session_exited, session_controlled, session_expired
    case request_id_conflict, session_limit, window_unavailable, input_unsupported
    case clipboard_copy_failed, clipboard_invalid, desktop_locked, capture_failed, audio_unavailable
    case display_extension_unavailable, desktop_monitor_unavailable
    case launch_mode_unavailable, unsupported_fullscreen
}
func identifier(_ value: String) -> Bool {
    !value.isEmpty && value.utf8.count <= 100 && value.utf8.allSatisfy {
        (48...57).contains($0) || (65...90).contains($0) || (97...122).contains($0) || $0 == 45 || $0 == 95
    }
}
func dimensions(_ width: Int, _ height: Int) -> Bool {
    width > 0 && height > 0 && width <= 4096 && height <= 4096 && width * height <= pixelLimit
}
func privateDirectory(_ path: URL) throws {
    try FileManager.default.createDirectory(at: path, withIntermediateDirectories: true,
                                          attributes: [.posixPermissions: 0o700])
    let values = try path.resourceValues(forKeys: [.isDirectoryKey, .isSymbolicLinkKey])
    guard values.isDirectory == true, values.isSymbolicLink != true else { throw NodeError.invalid_request }
    guard chmod(path.path, 0o700) == 0 else { throw NodeError.invalid_request }
}
func savePrivate(_ value: Any, to path: URL) throws {
    let data = try JSONSerialization.data(withJSONObject: value, options: [.sortedKeys])
    try savePrivateData(data, to: path)
}
func savePrivateData(_ data: Data, to path: URL) throws {
    let temporary = path.deletingLastPathComponent().appendingPathComponent(".save-\(UUID().uuidString)")
    guard FileManager.default.createFile(atPath: temporary.path, contents: data, attributes: [.posixPermissions: 0o600]) else { throw NodeError.invalid_request }
    defer { try? FileManager.default.removeItem(at: temporary) }
    guard rename(temporary.path, path.path) == 0 else { throw NodeError.invalid_request }
}

final class Wire {
    let fd: Int32
    private let lock = NSLock()
    private var ended = false, sequence: UInt64 = 0
    private var buffer = Data()
    private let writer = DispatchQueue(label: "paneferry.publisher.writer")
    private struct Record {
        let prefix: Data, payload: Data
        var audioExpiry: TimeInterval?
        var count: Int { prefix.count + payload.count }
    }
    private var pending = [Record](), queuedBytes = 0, writing = false
    private var binaryFrames = false
    var usesBinaryFrames: Bool { lock.withLock { binaryFrames } }
    init(_ fd: Int32) {
        self.fd = fd
        var yes: Int32 = 1; setsockopt(fd, SOL_SOCKET, SO_NOSIGPIPE, &yes, socklen_t(MemoryLayout.size(ofValue: yes)))
        var timeout = timeval(tv_sec: 3, tv_usec: 0)
        setsockopt(fd, SOL_SOCKET, SO_SNDTIMEO, &timeout, socklen_t(MemoryLayout.size(ofValue: timeout)))
    }
    deinit { finish(); Darwin.close(fd) }
    func finish() { lock.lock(); defer { lock.unlock() }; if !ended { ended = true; shutdown(fd, SHUT_RDWR) } }
    // Drain terminal control replies (shutdown or host reclaim). A stalled reader must
    // neither block termination nor slow down normal capture disconnections.
    func flushAndFinish() {
        let drained = DispatchSemaphore(value: 0)
        writer.async { drained.signal() }
        _ = drained.wait(timeout: .now() + .milliseconds(250))
        finish()
    }
    struct Prepared {
        fileprivate var data: Data
        fileprivate var payload = Data()
        fileprivate var metadataSize = 0
        fileprivate init?(_ message: [String: Any], session: String) {
            var body = message
            body["version"] = 1; body["session_id"] = session; body.removeValue(forKey: "seq")
            guard var json = try? JSONSerialization.data(withJSONObject: body),
                  json.count < wireLimit, json.last == 0x7d else { return nil }
            // Leave room for the two ordered integer fields and the closing
            // brace. All strings, including session IDs, go through Foundation.
            json.removeLast()
            json.reserveCapacity(json.count + 64)
            data = json
        }
    }
    func prepareFrame(_ frame: [String: Any], session: String, payload: Data) -> Prepared? {
        guard frame["type"] as? String == "frame", frame["data"] == nil, frame["png"] == nil,
              frame["frame_id"] == nil, (1...12 * 1024 * 1024).contains(payload.count),
              var message = Prepared(frame, session: session) else { return nil }
        message.payload = payload
        message.metadataSize = message.data.count
        // Keep the original bytes until ordered enqueue. The connection can
        // upgrade while we are preparing a legacy frame outside both locks.
        if !usesBinaryFrames {
            message.data.reserveCapacity(message.data.count + (payload.count + 2) / 3 * 4 + 80)
            message.data.append(contentsOf: ",\"data\":\"".utf8)
            message.data.append(payload.base64EncodedData())
            message.data.append(0x22)
        }
        return message
    }
    func enableBinaryFrames(_ request: [String: Any]) throws {
        guard request.count == 2, request["type"] as? String == "local.binary_frame.enable",
              let version = request["version"] as? NSNumber, CFGetTypeID(version) != CFBooleanGetTypeID(),
              version.stringValue == "1" else { throw NodeError.invalid_request }
        let ready = Data("{\"version\":1,\"type\":\"local.binary_frame.ready\"}\n".utf8)
        lock.lock(); defer { lock.unlock() }
        guard !ended, appendLocked(Record(prefix: ready, payload: Data())) else { throw NodeError.capture_failed }
        binaryFrames = true
    }
    @discardableResult func send(_ message: [String: Any], session: String = "") -> Bool {
        guard message["type"] as? String != "frame", var prepared = Prepared(message, session: session) else { return false }
        return enqueue(&prepared)
    }
    // Device audio carries its own sequence, independent of video session metadata.
    @discardableResult func sendAudio(_ message: [String: Any], expiresAt: TimeInterval? = nil) -> Bool {
        var body = message
        body["version"] = 1
        guard var data = try? JSONSerialization.data(withJSONObject: body) else { return false }
        data.append(10)
        return lock.withLock {
            !ended && appendLocked(Record(prefix: data, payload: Data(), audioExpiry: expiresAt))
        }
    }
    func enqueue(_ message: inout Prepared, rate: VideoRateController? = nil) -> Bool {
        lock.lock(); defer { lock.unlock() }
        guard !ended else { return false }
        let binary = binaryFrames && !message.payload.isEmpty
        if binary && message.data.count != message.metadataSize {
            message.data = Data(message.data.prefix(message.metadataSize))
        }
        message.data.append(contentsOf: ",\"seq\":\(sequence + 1)".utf8)
        if let id = rate?.sent() { message.data.append(contentsOf: ",\"frame_id\":\(id)".utf8) }
        message.data.append(0x7d)
        if binary {
            guard message.data.count <= 65_536 else { return false }
            var prefix = Data([0, 0x50, 0x46, 0x42])
            for length in [message.data.count, message.payload.count] {
                withUnsafeBytes(of: UInt32(length).bigEndian) { prefix.append(contentsOf: $0) }
            }
            prefix.append(message.data)
            sequence += 1
            return appendLocked(Record(prefix: prefix, payload: message.payload))
        }
        message.data.append(10)
        guard message.data.count <= wireLimit else { return false }
        sequence += 1
        return appendLocked(Record(prefix: message.data, payload: Data()))
    }
    private func appendLocked(_ record: Record) -> Bool {
        guard pending.count < 128, queuedBytes + record.count <= 32 * 1024 * 1024 else {
            ended=true; pending.removeAll(); shutdown(fd, SHUT_RDWR); return false
        }
        queuedBytes += record.count; pending.append(record)
        if !writing { writing=true; writer.async { [self] in drain() } }
        return true
    }
    private func drain() {
        while true {
            lock.lock()
            guard !ended, !pending.isEmpty else { pending.removeAll(); queuedBytes=0; writing=false; lock.unlock(); return }
            let record=pending.removeFirst(); lock.unlock()
            let now = ProcessInfo.processInfo.systemUptime
            let deadline = now + (record.audioExpiry == nil ? 3 : 0.250)
            let success = write(record.prefix, until: deadline, expiresAt: record.audioExpiry)
                && write(record.payload, until: deadline)
            lock.lock(); queuedBytes-=record.count; lock.unlock()
            if !success { finish() }
        }
    }
    private func write(_ data: Data, until deadline: TimeInterval, expiresAt: TimeInterval? = nil) -> Bool {
        data.withUnsafeBytes { bytes in
            var offset = 0
            while offset < bytes.count {
                let now = ProcessInfo.processInfo.systemUptime
                // Recheck after backpressure, but never truncate a partial JSON line.
                if offset == 0, let expiresAt, now > expiresAt { return true }
                if now >= deadline { return false }
                let count = Darwin.send(fd, bytes.baseAddress!.advanced(by: offset), bytes.count - offset, MSG_DONTWAIT)
                if count > 0 { offset += count; continue }
                if count < 0 && errno == EINTR { continue }
                if count < 0 && (errno == EAGAIN || errno == EWOULDBLOCK) {
                    var descriptor = pollfd(fd: fd, events: Int16(POLLOUT), revents: 0)
                    let wait = offset == 0 ? min(expiresAt ?? deadline, deadline) : deadline
                    let timeout = Int32(min(100, ceil((wait - now) * 1000)))
                    if poll(&descriptor, 1, timeout) < 0 && errno != EINTR { return false }
                    continue
                }
                return false
            }
            return true
        }
    }
    func read() throws -> [String: Any]? {
        var scanned = 0
        var deadline = ProcessInfo.processInfo.systemUptime + 15
        while true {
            guard buffer.first != 0 else { throw NodeError.invalid_request }
            if let index = buffer.dropFirst(scanned).firstIndex(of: 10) {
                let line = buffer.prefix(upTo: index); buffer.removeSubrange(...index)
                guard line.count <= wireLimit,
                      let body = try JSONSerialization.jsonObject(with: line) as? [String: Any],
                      let version=body["version"] as? NSNumber,CFGetTypeID(version) != CFBooleanGetTypeID(),version.stringValue == "1",
                      let type = body["type"] as? String,
                      line.count <= 65536 || type == "clipboard.inline.paste" else { throw NodeError.invalid_request }
                // Neither scalar in this exact two-field handshake can contain
                // a colon. Foundation otherwise hides duplicate object keys.
                if type == "local.binary_frame.enable" && (body.count != 2 || line.lazy.filter({ $0 == 0x3a }).count != 2) {
                    throw NodeError.invalid_request
                }
                return body
            }
            guard buffer.count < wireLimit else { throw NodeError.invalid_request }
            // Large clipboard lines arrive in chunks; each byte only needs to
            // be searched once. A new read() starts at any buffered next line.
            scanned = buffer.count
            if !buffer.isEmpty {
                let remaining = deadline - ProcessInfo.processInfo.systemUptime
                guard remaining > 0 else { throw NodeError.invalid_request }
                var descriptor = pollfd(fd: fd, events: Int16(POLLIN), revents: 0)
                let result = poll(&descriptor, 1, Int32(ceil(remaining * 1000)))
                if result < 0 && errno == EINTR { continue }
                guard result > 0 else { throw NodeError.invalid_request }
            }
            var bytes = [UInt8](repeating: 0, count: 65536)
            let count = Darwin.read(fd, &bytes, bytes.count)
            if count == 0 { if buffer.isEmpty { return nil }; throw NodeError.invalid_request }
            if count < 0 { if errno == EINTR { continue }; return nil }
            if buffer.isEmpty { deadline = ProcessInfo.processInfo.systemUptime + 15 }
            buffer.append(contentsOf: bytes.prefix(count))
        }
    }
}

func unixSocket(_ path: String, listening: Bool) throws -> Int32 {
    let fd = socket(AF_UNIX, SOCK_STREAM, 0)
    guard fd >= 0 else { throw NodeError.invalid_request }
    var address = sockaddr_un(); address.sun_family = sa_family_t(AF_UNIX)
    let bytes = Array(path.utf8CString)
    guard bytes.count <= MemoryLayout.size(ofValue: address.sun_path) else { Darwin.close(fd); throw NodeError.invalid_request }
    withUnsafeMutableBytes(of: &address.sun_path) { $0.copyBytes(from: bytes.map { UInt8(bitPattern: $0) }) }
    let result = withUnsafePointer(to: &address) { pointer in pointer.withMemoryRebound(to: sockaddr.self, capacity: 1) {
        listening ? bind(fd, $0, socklen_t(MemoryLayout<sockaddr_un>.size)) : connect(fd, $0, socklen_t(MemoryLayout<sockaddr_un>.size))
    }}
    guard result == 0 else { Darwin.close(fd); throw NodeError.invalid_request }
    if listening { guard chmod(path, 0o600) == 0, listen(fd, 16) == 0 else { Darwin.close(fd); throw NodeError.invalid_request } }
    return fd
}
