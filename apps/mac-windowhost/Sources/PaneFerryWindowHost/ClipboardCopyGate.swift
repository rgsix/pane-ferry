import AppKit
import CryptoKit
import Darwin

/// Only a matching explicit copy/cut reply may update the controller clipboard.
struct ClipboardCopyGate {
    private var pending: (id: String, window: UInt32, deadline: Date)?
    mutating func begin(id: String, window: UInt32, now: Date = Date(), timeout: TimeInterval = 5) {
        pending = (id, window, now.addingTimeInterval(timeout))
    }
    mutating func claim(id: String, window: UInt32, now: Date = Date()) -> Bool {
        guard let request = pending, request.deadline > now, request.id == id, request.window == window else { return false }
        pending = nil; return true
    }
    mutating func accept(id: String, window: UInt32, text: String, now: Date = Date()) -> String? {
        guard claim(id: id, window: window, now: now) else { return nil }
        guard !text.isEmpty, text.utf8.count <= controllerTextLimit, !text.contains("\0") else { return nil }
        return text
    }
}

/// All WindowHost processes for the same pasteboard share only request metadata.
/// Each session still verifies its own replies and owns its own wire connection.
final class ClipboardOrder {
    private struct Request: Codable, Equatable {
        let owner: UUID
        let id: String
        let window: UInt32
        let deadline: TimeInterval
        let explicit: Bool
    }

    private struct State: Codable, Equatable {
        var count: Int
        var epoch = UUID()
        var revision = UUID()
        var pending: [Request] = []

        mutating func cancel(where condition: (Request) -> Bool) {
            let before = pending.count
            pending.removeAll(where: condition)
            if pending.count != before { revision = UUID() }
        }
    }

    struct Wait {
        fileprivate let revision: UUID
        fileprivate let deadline: TimeInterval
    }

    enum Paste {
        case ready(Int)
        case waiting(Wait)
        case cancelled
    }

    private let board: NSPasteboard
    private let owner = UUID()
    private let file: URL
    private var down: (window: UInt32, epoch: UUID, started: TimeInterval)?

    init(board: NSPasteboard) {
        self.board = board
        let digest = SHA256.hash(data: Data(board.name.rawValue.utf8))
        let key = digest.map { String(format: "%02x", $0) }.joined()
        file = FileManager.default.temporaryDirectory.appendingPathComponent("paneferry-order-\(key)")
    }

    /// Serialize the generation check and write across independently launched
    /// hosts. A copy made by another Mac app starts a new epoch for all of them.
    private func update<T>(_ body: (inout State) throws -> T) throws -> T {
        let fd = open(file.path, O_RDWR | O_CREAT | O_CLOEXEC | O_NOFOLLOW, 0o600)
        guard fd >= 0 else { throw ClipboardFailure.invalid }
        defer { Darwin.close(fd) }
        var info = stat()
        guard fstat(fd, &info) == 0, info.st_uid == geteuid(), info.st_mode & S_IFMT == S_IFREG,
              info.st_mode & 0o077 == 0, info.st_nlink == 1 else { throw ClipboardFailure.invalid }
        // Bound contention even if a peer is suspended while holding the lock.
        for attempt in 0...10 {
            if flock(fd, LOCK_EX | LOCK_NB) == 0 { break }
            guard errno == EWOULDBLOCK, attempt < 10 else { throw ClipboardFailure.invalid }
            usleep(500)
        }
        let handle = FileHandle(fileDescriptor: fd, closeOnDealloc: false)
        let bytes = try handle.read(upToCount: 32768) ?? Data()
        let old = try? JSONDecoder().decode(State.self, from: bytes)
        let count = board.changeCount
        var state = old ?? State(count: count)
        if state.count != count { state = State(count: count) }
        let result = try body(&state)
        if state != old {
            let data = try JSONEncoder().encode(state)
            try handle.seek(toOffset: 0)
            try handle.write(contentsOf: data)
            try handle.truncate(atOffset: UInt64(data.count))
        }
        return result
    }

    func press(window: UInt32, now: TimeInterval = ProcessInfo.processInfo.systemUptime) {
        down = try? update { (window, $0.epoch, now) }
    }

    func release(window: UInt32, clicked: Bool, now: TimeInterval = ProcessInfo.processInfo.systemUptime) -> String? {
        defer { down = nil }
        guard clicked, let down, down.window == window, now - down.started <= 2 else { return nil }
        let id = UUID().uuidString
        return try? update { state in
            guard state.epoch == down.epoch else { return nil }
            state.pending.removeAll { $0.deadline <= now }
            guard state.pending.count < 64 else { return nil }
            state.revision = UUID()
            state.pending.append(Request(owner: owner, id: id, window: window, deadline: now + 1, explicit: false))
            return id
        }
    }

    func beginCopy(job: UUID, window: UInt32, timeout: TimeInterval) throws {
        let deadline = ProcessInfo.processInfo.systemUptime + timeout
        try update { state in
            state.revision = UUID()
            state.pending = [Request(owner: owner, id: job.uuidString, window: window,
                                     deadline: deadline, explicit: true)]
        }
    }

    func paste(wait: Wait? = nil, now: TimeInterval = ProcessInfo.processInfo.systemUptime) -> Paste {
        (try? update { state -> Paste in
            if let wait, wait.revision != state.revision || now >= wait.deadline { return .cancelled }
            if wait == nil { state.cancel { $0.deadline <= now } }
            guard let last = state.pending.last else { return .ready(state.count) }
            return .waiting(wait ?? Wait(revision: state.revision, deadline: min(last.deadline, now + 1)))
        }) ?? .cancelled
    }

    func resolve(id: String, window: UInt32, text: String?) -> Bool {
        if let text, text.isEmpty || text.utf8.count > controllerTextLimit || text.contains("\0") { return false }
        return (try? accept(id: id, window: window, explicit: false, changed: text != nil) {
            if let text {
                board.clearContents()
                guard board.setString(text, forType: .string) else { throw ClipboardFailure.invalid }
            }
        }) ?? false
    }

    func finishCopy(job: UUID, window: UInt32, write: () throws -> Void) throws -> Bool {
        try accept(id: job.uuidString, window: window, explicit: true, changed: true, write: write)
    }

    private func accept(id: String, window: UInt32, explicit: Bool, changed: Bool,
                        write: () throws -> Void) throws -> Bool {
        try update { state in
            guard let index = state.pending.firstIndex(where: {
                $0.id == id && $0.owner == owner && $0.window == window && $0.explicit == explicit
            }), ProcessInfo.processInfo.systemUptime < state.pending[index].deadline else { return false }
            if changed {
                guard board.changeCount == state.count else { return false }
                try write()
                state.count = board.changeCount
                state.pending.removeFirst(index + 1)
            } else {
                // A click in a paste target only settles its own request.
                state.pending.remove(at: index)
            }
            return true
        }
    }

    func cancel(window: UInt32? = nil, job: UUID? = nil) {
        if job == nil && (window == nil || down?.window == window) { down = nil }
        try? update { state in
            state.cancel { request in
                request.owner == owner && (window == nil || request.window == window) &&
                    (job == nil || request.id == job?.uuidString)
            }
        }
    }
}
