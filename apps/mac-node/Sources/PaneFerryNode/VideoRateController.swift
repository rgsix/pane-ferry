import Foundation

/// One rate controller per remote client. Feedback is cumulative across its windows.
final class VideoRateController {
    private let lock = NSLock()
    private var cap = 60
    private var target = 60
    private var feedback = false
    private var nextID: UInt64 = 1
    private var pending: [(id: UInt64, sent: TimeInterval)] = []
    private var delays: [TimeInterval] = []
    private var good = 0
    private var bad = 0
    private var lastChange = ProcessInfo.processInfo.systemUptime
    private var lastFeedback = ProcessInfo.processInfo.systemUptime

    func configure(cap: Int, feedback: Bool, now: TimeInterval = ProcessInfo.processInfo.systemUptime) {
        lock.withLock {
            self.cap = cap; target = cap; self.feedback = feedback
            pending.removeAll(); delays.removeAll(); good = 0; bad = 0
            lastChange = now; lastFeedback = now
        }
    }
    func configure(cap: Int, now: TimeInterval = ProcessInfo.processInfo.systemUptime) {
        lock.withLock {
            self.cap = cap; target = cap
            pending.removeAll(); delays.removeAll(); good = 0; bad = 0
            lastChange = now; lastFeedback = now
        }
    }
    func maximum() -> Int { lock.withLock { cap } }
    func desiredFPS(now: TimeInterval = ProcessInfo.processInfo.systemUptime) -> Int {
        lock.withLock { checkStall(now); return target }
    }
    /// Allow two frames in flight at full speed. For each additional frame
    /// wait one more slot, or longer if even the oldest frame is overdue.
    func windowSchedule(since last: TimeInterval, now: TimeInterval) -> TimeInterval {
        lock.withLock {
            checkStall(now)
            guard last != 0 else { return 0 }
            let interval = 1.0 / Double(target)
            var spacing = interval
            if feedback, let oldest = pending.first, interval < 0.25 {
                let budget = min(0.10, max(0.05, (delays.min() ?? 0) + 0.02))
                // Measure age at the nominal deadline. Rechecking a timer must
                // never push that same deadline further into the future.
                let overdue = last + interval - oldest.sent - budget
                let backlog = Double(max(0, pending.count - 2)) * interval
                spacing = min(0.25, interval + max(backlog, overdue))
            }
            return max(0, last + spacing - now)
        }
    }
    /// Pause before encoding, never after generating a dependent H.264 frame.
    /// At 60 Hz, five outstanding frames can simply be a steady 85 ms paint
    /// latency. Ramp up the interval only as the oldest frame falls behind.
    func displaySchedule(since last: TimeInterval, now: TimeInterval, sourceFPS: Int? = nil)
        -> (delay: TimeInterval, anchor: TimeInterval) {
        lock.withLock {
            checkStall(now)
            var interval = 1.0 / Double(target)
            var pressure = 0.0
            if feedback, let oldest = pending.first {
                // Allow refresh jitter above the recent latency floor. Bound
                // that allowance so a persistently stuck sink still backs off.
                let budget = min(0.20, max(0.12, (delays.min() ?? 0) + 0.06))
                pressure = min(1, max(0, (now - oldest.sent - budget) / 0.18))
                interval += pressure * (1.0 / Double(min(target, 15)) - interval)
            }
            // A native display already has a clock. Callback jitter is not
            // evidence of overload; another timer would miss a refresh.
            if last == 0 { return (0, now) }
            if let sourceFPS, target >= sourceFPS, pressure == 0 { return (0, now) }
            if sourceFPS == 120, target == 60, pressure == 0 {
                // A late timer must not shift every subsequent deadline. After
                // missing more than one source refresh, restart from this frame
                // so idle time cannot generate a burst of catch-up frames.
                let due = last + interval
                return (max(0, due - now), now > due + interval / 2 ? now : due)
            }
            // Allow a little scheduling jitter around the display refresh.
            return (max(0, 0.95 * interval - (now - last)), now)
        }
    }
    func sent(now: TimeInterval = ProcessInfo.processInfo.systemUptime) -> UInt64? {
        lock.withLock {
            guard feedback else { return nil }
            checkStall(now)
            // A static desktop may not produce a frame for minutes. Start
            // the feedback timeout with the first outstanding frame.
            if pending.isEmpty { lastFeedback = now }
            let id = nextID
            nextID = nextID &+ 1
            if nextID == 0 { nextID = 1 }
            if pending.count == 128 { pending.removeFirst() }
            pending.append((id, now))
            return id
        }
    }
    func acknowledgeDisplay(_ id: UInt64, now: TimeInterval = ProcessInfo.processInfo.systemUptime) -> Bool {
        acknowledge(id, now: now, display: true).accepted
    }
    /// Accepted feedback can release a delayed frame even when the long-term
    /// target hasn't changed and ScreenCaptureKit needs no reconfiguration.
    func acknowledge(_ id: UInt64, now: TimeInterval = ProcessInfo.processInfo.systemUptime, display: Bool = false)
        -> (accepted: Bool, changed: Bool) {
        lock.withLock {
            guard feedback, let index = pending.firstIndex(where: { $0.id == id }) else { return (false, false) }
            lastFeedback = now
            let delay = max(0, now - pending[index].sent)
            pending.removeFirst(index + 1)
            delays.append(delay)
            if delays.count > 24 { delays.removeFirst() }
            let excess = max(0, delay - (delays.min() ?? delay))
            if excess > 0.1 || (!display && pending.count > 4) {
                good = 0; bad += 1
                if bad >= 2 && now - lastChange >= 0.5 {
                    let previous = target
                    target = max(min(15, cap), display ? target * 9 / 10 : target * 3 / 4)
                    lastChange = now; bad = 0
                    return (true, target != previous)
                }
            } else if excess < 0.035 && (display || pending.count <= 2) {
                bad = 0; good += 1
                if good >= 4 && now - lastChange >= 0.5 {
                    let previous = target
                    target = min(cap, target + 5)
                    lastChange = now; good = 0
                    return (true, target != previous)
                }
            } else { good = 0; bad = 0 }
            return (true, false)
        }
    }
    private func checkStall(_ now: TimeInterval) {
        guard feedback, !pending.isEmpty, now - lastFeedback >= 1, now - lastChange >= 1 else { return }
        target = max(min(15, cap), target / 2)
        lastChange = now; good = 0; bad = 0; pending.removeAll()
    }
}
