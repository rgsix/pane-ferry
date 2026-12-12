import Foundation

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

/// Match only a real primary click and the new offer produced by that click.
/// The board generation is local to the Mac. Comparing clocks across machines
/// would let a delayed packet overwrite a later copy.
struct ClipboardClickGate {
    private struct Request {
        let id: String
        let window: UInt32
        let started: TimeInterval
    }
    private var down: (window: UInt32, count: Int, started: TimeInterval)?
    private var pending: [Request] = []
    private var generation: Int?

    mutating func press(window: UInt32, count: Int, now: TimeInterval = ProcessInfo.processInfo.systemUptime) {
        if generation != count { pending.removeAll() }
        generation = count
        down = (window, count, now)
    }

    mutating func release(window: UInt32, clicked: Bool, count: Int,
                          now: TimeInterval = ProcessInfo.processInfo.systemUptime) -> String? {
        defer { down = nil }
        guard clicked, let down, down.window == window, down.count == count,
              now - down.started <= 2 else { return nil }
        pending.removeAll { now - $0.started >= 1 }
        if pending.count >= 8 { pending.removeFirst() }
        let id = UUID().uuidString
        pending.append(Request(id: id, window: window, started: now))
        return id
    }

    func pasteDelay(count: Int, now: TimeInterval = ProcessInfo.processInfo.systemUptime) -> TimeInterval {
        guard generation == count, let latest = pending.last else { return 0 }
        return max(0, latest.started + 1 - now)
    }

    mutating func resolve(id: String, window: UInt32, text: String?, count: Int,
                         now: TimeInterval = ProcessInfo.processInfo.systemUptime,
                         write: (String) -> Int) -> Bool {
        guard let index = pending.firstIndex(where: { $0.id == id && $0.window == window }),
              now - pending[index].started < 1, generation == count else { return false }
        if let text = text, text.isEmpty || text.utf8.count > controllerTextLimit || text.contains("\0") { return false }
        // A plain click only settles itself. A new copy supersedes older offers.
        guard let text else {
            pending.remove(at: index)
            return true
        }
        pending.removeFirst(index + 1)
        let updated = write(text)
        generation = updated
        if down?.count == count { down?.count = updated }
        return true
    }

    mutating func close(window: UInt32) {
        pending.removeAll { $0.window == window }
        if down?.window == window { down = nil }
    }
}
