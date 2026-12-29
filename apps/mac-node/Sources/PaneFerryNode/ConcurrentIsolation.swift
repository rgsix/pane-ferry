import AppKit

enum LaunchMode: String {
    case desktop, isolated
}

/// One private output per host, one lease per published root. Only a lease
/// permits resizing on this output. It never grants whole-display input.
@MainActor final class ConcurrentIsolation {
    private struct Lease {
        let identity: WindowIdentity
        let title: String, appName: String
        var deadline: TimeInterval?
    }

    private let path: URL
    private let system: DesktopSystem
    private let windows: AdaptiveWindows
    private let now: () -> TimeInterval
    private var display: ExtensionDisplay?
    private var leases = [String: Lease]()
    private(set) var moving = Set<UInt32>()
    private(set) var generation: UInt64 = 0
    private(set) var enabled: Bool
    var onEnd: ((String) -> Void)?
    var offered: Bool { enabled && ScreenExtension.available }
    var busy: Bool { !leases.isEmpty || !moving.isEmpty }

    init(directory: URL, system: DesktopSystem, windows: AdaptiveWindows,
         now: @escaping () -> TimeInterval = { ProcessInfo.processInfo.systemUptime }) {
        self.system = system
        self.windows = windows
        self.now = now
        path = directory.appendingPathComponent("isolation.json")
        let settings = (try? Data(contentsOf: path)).flatMap { try? JSONSerialization.jsonObject(with: $0) as? [String:Any] }
        enabled = wireBoolean(settings?["enabled"]) == true
    }

    func setEnabled(_ value: Bool) throws {
        guard !value || ScreenExtension.available else { throw NodeError.display_extension_unavailable }
        try savePrivate(["enabled":value], to:path)
        enabled = value
        if !value { reclaim() }
    }

    func addInfo(to info: inout [String:Any]) {
        info["isolation_available"] = ScreenExtension.available
        info["isolation_enabled"] = enabled
        info["isolated_window_count"] = leases.count
        info["isolated_windows"] = leases.values.sorted { $0.identity.window_id < $1.identity.window_id }.map {
            ["window_id":$0.identity.window_id, "title":$0.title, "app_name":$0.appName] as [String:Any]
        }
    }

    func authorize(_ ticket: UInt64) throws {
        guard offered else { throw NodeError.launch_mode_unavailable }
        guard ticket == generation else { throw NodeError.session_expired }
        try system.ensureView()
        guard system.trusted else { throw NodeError.accessibility_required }
    }

    private func unplugIfIdle() {
        if !busy {
            display = nil
            system.isolationID = nil
        }
    }

    private var screen: WindowScreen? {
        guard let display else { return nil }
        return system.isolationScreen(display.displayID)
    }

    private func prepareDisplay(_ ticket: UInt64) async throws {
        if display == nil {
            display = system.makeIsolation()
            system.isolationID = display?.displayID
        }
        guard let display else { throw NodeError.display_extension_unavailable }
        let mode = try await display.waitForMode { ticket == generation && self.display === display }
        // NSScreen can lag CGDisplayIsActive after a hot plug.
        for _ in 0..<20 {
            try authorize(ticket)
            if let screen, screen.density == CGFloat(mode.scale),
               screen.bounds.width * screen.density == CGFloat(mode.width),
               screen.bounds.height * screen.density == CGFloat(mode.height) { return }
            try await Task.sleep(nanoseconds: 50_000_000)
        }
        throw NodeError.display_extension_unavailable
    }

    // AX and WindowServer can expose different Spaces for a few frames. Never
    // reuse an AX element across a suspension, or retry a revoked permission.
    private func withWindow<T>(_ key: WindowIdentity, ticket: UInt64, allowed: () -> Bool,
                               _ action: (AdaptiveTarget) throws -> T) async throws -> T {
        for attempt in 0..<15 {
            if attempt > 0 { try await Task.sleep(nanoseconds:50_000_000) }
            try authorize(ticket)
            do {
                guard allowed(), let current = try windows.currentTarget(key) else { throw NodeError.window_unavailable }
                return try action(current)
            } catch NodeError.window_unavailable where attempt < 14 { continue }
        }
        throw NodeError.window_unavailable
    }

    func move(_ session: String, identity key: WindowIdentity, title: String, appName: String,
              ticket: UInt64, confirmed: (WindowScreen) -> Bool = { _ in true },
              allowed: () -> Bool) async throws {
        try authorize(ticket)
        let id = key.window_id
        guard leases[session] == nil, !leases.values.contains(where: { $0.identity.window_id == id }),
              moving.insert(id).inserted else { throw NodeError.session_controlled }
        defer { moving.remove(id); unplugIfIdle() }
        let before = try await withWindow(key, ticket:ticket, allowed:allowed) { current in
            try windows.finishPendingIsolation(key)
            let actual = try current.read()
            guard !actual.fullscreen else { throw NodeError.unsupported_fullscreen }
            guard system.physicalScreen(actual.frame) != nil else { throw NodeError.window_unavailable }
            return actual.frame
        }
        try await prepareDisplay(ticket)
        var original: CGRect?
        var resizeOnly: CGRect?
        var returnedLocally = false
        do {
            try await withWindow(key, ticket:ticket, allowed:allowed) { current in
                guard !returnedLocally, let destination = screen else { throw NodeError.window_unavailable }
                let actual = try current.read()
                guard !actual.fullscreen else { throw NodeError.unsupported_fullscreen }
                if original != nil && destination.containsWindow(actual.frame) {
                    guard confirmed(destination) else { throw NodeError.window_unavailable }
                    return
                }
                let alreadyOnDestination = system.physicalScreen(actual.frame) == nil
                    && destination.bounds.contains(CGPoint(x:actual.frame.midX, y:actual.frame.midY))
                if system.physicalScreen(actual.frame) != nil {
                    // AX may have accepted just our resize while the Space
                    // switch is pending. Still reject an unrelated local drag.
                    guard actual.frame.matchesWindowFrame(original ?? before, tolerance:12) ||
                            resizeOnly.map({ actual.frame.matchesWindowFrame($0, tolerance:12) }) == true else {
                        returnedLocally = original != nil && !destination.bounds.intersects(actual.frame)
                        throw NodeError.window_unavailable
                    }
                } else {
                    // Accept either a retry of our own partial move or macOS
                    // WindowServer auto-remembering the isolation output on hot-plug.
                    guard alreadyOnDestination else { throw NodeError.window_unavailable }
                }
                let home = original ?? (alreadyOnDestination ? before : actual.frame)
                if original == nil {
                    try windows.beginIsolation(session, identity:key, frame:home)
                    original = home
                }
                var desired = destination.fittingVisibleArea(home)
                resizeOnly = CGRect(origin:home.origin, size:desired.size)
                desired.origin = CGPoint(x: (destination.visible.midX - desired.width / 2).rounded(),
                                         y: (destination.visible.midY - desired.height / 2).rounded())
                let placed = try current.apply(desired, on:destination)
                guard destination.containsWindow(placed), confirmed(destination) else { throw NodeError.window_unavailable }
            }
        } catch {
            windows.endIsolation(session, id:id, local:returnedLocally)
            throw error
        }
        // attach:false is a bounded handoff, never an indefinite reservation.
        leases[session] = Lease(identity:key, title:String(decoding:title.utf8.prefix(512), as:UTF8.self),
                                appName:String(decoding:appName.utf8.prefix(256), as:UTF8.self),
                                deadline:now() + 20)
    }

    func resizeScreen(_ session: String, frame: CGRect) -> WindowScreen? {
        guard leases[session] != nil, let screen, screen.bounds.intersects(frame),
              system.physicalScreen(frame) == nil else { return nil }
        return screen
    }

    func ensureControl(_ session: String, frame: CGRect) throws {
        guard leases[session] != nil, let screen, screen.bounds.intersects(frame) else {
            maintain(session)
            throw NodeError.session_exited
        }
    }

    func resume(_ session: String) throws {
        try authorize(generation)
        maintain(session)
        guard leases[session] != nil else { throw NodeError.session_exited }
        leases[session]?.deadline = nil
    }

    func disconnect(_ session: String, grace: Bool) {
        if grace { leases[session]?.deadline = now() + 20 }
        else { end(session) }
    }

    private func end(_ session: String, local: Bool? = nil) {
        guard let lease = leases.removeValue(forKey:session) else { return }
        // A local drag can finish between maintenance ticks, even immediately
        // before a remote detach or a click on Reclaim.
        let returned = local ?? isOnPhysicalDisplay(lease)
        onEnd?(session)
        windows.endIsolation(session, id:lease.identity.window_id, local:returned)
        unplugIfIdle()
    }

    private func isOnPhysicalDisplay(_ lease: Lease) -> Bool {
        guard let screen, let target = try? windows.currentTarget(lease.identity),
              let actual = try? target.read(), !actual.fullscreen else { return false }
        return !screen.bounds.intersects(actual.frame) && system.physicalScreen(actual.frame) != nil
    }

    func reclaim() {
        // Invalidate launches still waiting for NSWorkspace or WindowServer.
        generation &+= 1
        for session in leases.keys { end(session) }
        display = nil
        system.isolationID = nil
    }

    private func maintain(_ session: String) {
        guard let lease = leases[session] else { return }
        guard let screen,
              let target = try? windows.currentTarget(lease.identity),
              let actual = try? target.read() else { end(session, local:false); return }
        if !actual.fullscreen && !screen.bounds.intersects(actual.frame) && system.physicalScreen(actual.frame) != nil {
            end(session, local:true)
        } else if lease.deadline.map({ now() >= $0 }) == true || !screen.bounds.intersects(actual.frame) {
            end(session, local:false)
        }
    }

    func maintain() {
        guard busy else { return }
        guard offered, !system.locked, system.recording, system.trusted else {
            reclaim()
            return
        }
        for session in leases.keys { maintain(session) }
    }
}
