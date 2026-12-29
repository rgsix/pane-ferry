import AppKit

extension CGRect {
    func matchesWindowFrame(_ other: CGRect, tolerance: CGFloat) -> Bool {
        abs(minX - other.minX) <= tolerance && abs(minY - other.minY) <= tolerance &&
        abs(width - other.width) <= tolerance && abs(height - other.height) <= tolerance
    }
}

// AX and CGWindow use global top-left points. AppKit's visibleFrame uses
// bottom-left points, including on screens above or left of the main display.
struct WindowScreen {
    let bounds: CGRect, visible: CGRect, scale: CGFloat
    let physical: Bool

    @MainActor static func screens(only displayID: CGDirectDisplayID? = nil) -> [WindowScreen] {
        NSScreen.screens.compactMap { screen -> WindowScreen? in
            guard let number = screen.deviceDescription[NSDeviceDescriptionKey("NSScreenNumber")] as? NSNumber else { return nil }
            guard displayID == nil || displayID == number.uint32Value else { return nil }
            let id = number.uint32Value, bounds = CGDisplayBounds(id), usable = screen.visibleFrame
            let visible = CGRect(x: bounds.minX + usable.minX - screen.frame.minX,
                                 y: bounds.minY + screen.frame.maxY - usable.maxY,
                                 width: usable.width, height: usable.height)
            return WindowScreen(bounds: bounds, visible: visible, scale: screen.backingScaleFactor,
                                physical: desktopDisplayAvailable(id))
        }
    }

    @MainActor static func current(_ frame: CGRect) -> WindowScreen? {
        containing(frame, in: screens())
    }

    @MainActor static func recovery(_ original: CGRect) -> WindowScreen? {
        let physical = screens().filter { $0.physical && !$0.visible.isEmpty }
        return containing(original, in: physical) ?? physical.first
    }

    func fittingVisibleArea(_ frame: CGRect) -> CGRect {
        bounded(CGRect(origin: frame.origin,
                       size: CGSize(width: min(frame.width, visible.width), height: min(frame.height, visible.height))))
    }

    static func containing(_ frame: CGRect, in screens: [WindowScreen]) -> WindowScreen? {
        guard let best = backingScreen(frame, in:screens), best.physical, !best.visible.isEmpty else { return nil }
        return best
    }

    // Capture follows the window's backing pixels even on a private output.
    // This lookup alone must never authorize moving or publishing a display.
    static func backingScreen(_ frame: CGRect, in screens: [WindowScreen]) -> WindowScreen? {
        func area(_ screen: WindowScreen) -> CGFloat {
            let overlap = screen.bounds.intersection(frame)
            return overlap.isNull ? 0 : overlap.width * overlap.height
        }
        guard let best = screens.max(by: { area($0) < area($1) }), area(best) > 0 else { return nil }
        return best
    }

    var density: CGFloat { scale.isFinite && scale > 0 ? scale : 1 }

    func containsWindow(_ frame: CGRect) -> Bool {
        !frame.isEmpty && bounds.contains(CGPoint(x:frame.midX, y:frame.midY)) &&
            bounds.insetBy(dx:-4, dy:-4).contains(frame)
    }

    func fit(_ frame: CGRect, width: Int, height: Int) -> CGRect {
        let size = CGSize(width: min(visible.width, max(320, (CGFloat(width) / density).rounded())),
                          height: min(visible.height, max(240, (CGFloat(height) / density).rounded())))
        return bounded(CGRect(origin: frame.origin, size: size))
    }

    func bounded(_ frame: CGRect) -> CGRect {
        CGRect(x: max(visible.minX, min(frame.minX, visible.maxX - frame.width)),
               y: max(visible.minY, min(frame.minY, visible.maxY - frame.height)),
               width: frame.width, height: frame.height)
    }
}

struct WindowIdentity: Equatable, Codable {
    let pid: pid_t, started: UInt64, bundle_id: String, window_id: UInt32
}

@MainActor protocol AdaptiveTarget {
    var identity: WindowIdentity { get }
    func read() throws -> (frame: CGRect, fullscreen: Bool)
    func apply(_ frame: CGRect, on screen: WindowScreen?) throws -> CGRect
}

@MainActor struct AXTarget: AdaptiveTarget {
    let identity: WindowIdentity
    let window: AXUIElement

    init(_ member: PublishedWindow, exact: Bool) throws {
        identity = member.target.windowIdentity
        guard !exact || !identity.bundle_id.isEmpty else { throw NodeError.window_unavailable }
        window = try member.axWindow()
        guard !exact || axWindowID(window) == identity.window_id else { throw NodeError.window_unavailable }
    }

    private init(_ key: WindowIdentity, _ element: AXUIElement) {
        identity = key
        window = element
    }

    // Never use title, frame similarity, or PID alone for recovery.
    static func resolve(_ key: WindowIdentity) throws -> AXTarget? {
        guard ProcessIdentity.read(key.pid)?.identity.started == key.started,
              let app = NSRunningApplication(processIdentifier: key.pid),
              app.bundleIdentifier == key.bundle_id, !app.isTerminated else { return nil }
        // Recovery also runs on lock. This resolver only reads or restores
        // previously leased geometry. Input has its own unlocked-session gate.
        guard AXIsProcessTrusted() else { throw NodeError.accessibility_required }
        let owner = AXUIElementCreateApplication(key.pid)
        var values: CFTypeRef?
        guard AXUIElementCopyAttributeValue(owner, kAXWindowsAttribute as CFString, &values) == .success,
              let windows = values as? [AXUIElement] else { throw NodeError.window_unavailable }
        guard let element = windows.first(where: { axWindowID($0) == key.window_id }) else {
            // AX can temporarily omit a live window, especially on lock.
            guard !desktopLocked(),
                  let list = CGWindowListCopyWindowInfo(.optionIncludingWindow, key.window_id) as? [[String:Any]],
                  !list.contains(where: { $0[kCGWindowOwnerPID as String] as? Int32 == key.pid })
            else { throw NodeError.window_unavailable }
            return nil
        }
        return AXTarget(key, element)
    }

    func read() throws -> (frame: CGRect, fullscreen: Bool) {
        var origin: CFTypeRef?, size: CFTypeRef?, full: CFTypeRef?
        var point = CGPoint.zero, extent = CGSize.zero
        let status = AXUIElementCopyAttributeValue(window, "AXFullScreen" as CFString, &full)
        guard status == .success || status == .attributeUnsupported || status == .noValue,
              AXUIElementCopyAttributeValue(window, kAXPositionAttribute as CFString, &origin) == .success,
              AXUIElementCopyAttributeValue(window, kAXSizeAttribute as CFString, &size) == .success,
              let origin, let size, CFGetTypeID(origin) == AXValueGetTypeID(), CFGetTypeID(size) == AXValueGetTypeID(),
              AXValueGetValue(origin as! AXValue, .cgPoint, &point), AXValueGetValue(size as! AXValue, .cgSize, &extent),
              point.x.isFinite, point.y.isFinite, extent.width.isFinite, extent.height.isFinite,
              extent.width > 0, extent.height > 0 else { throw NodeError.window_unavailable }
        return (CGRect(origin: point, size: extent), wireBoolean(full) == true)
    }

    func apply(_ frame: CGRect, on screen: WindowScreen?) throws -> CGRect {
        func move(_ position: CGPoint) throws {
            var point = position
            guard let value = AXValueCreate(.cgPoint, &point),
                  AXUIElementSetAttributeValue(window, kAXPositionAttribute as CFString, value) == .success
            else { throw NodeError.window_unavailable }
        }
        var before = try read()
        guard !before.fullscreen else { throw NodeError.input_unsupported }
        // Switch Spaces before resizing, then position again using the size
        // actually accepted by the application (e.g. its terminal cell grid).
        if before.frame.origin != frame.origin && screen != nil {
            try move(frame.origin)
            before = try read()
            guard !before.fullscreen else { throw NodeError.input_unsupported }
        }
        var size = frame.size
        if before.frame.size != size {
            guard let value = AXValueCreate(.cgSize, &size),
                  AXUIElementSetAttributeValue(window, kAXSizeAttribute as CFString, value) == .success
            else { throw NodeError.window_unavailable }
        }
        let actual = try read()
        guard !actual.fullscreen else { throw NodeError.input_unsupported }
        let position = screen?.bounded(CGRect(origin: frame.origin, size: actual.frame.size)).origin ?? frame.origin
        if actual.frame.origin != position { try move(position) }
        let placed = try read()
        guard !placed.fullscreen else { throw NodeError.input_unsupported }
        return placed.frame
    }
}

enum AdaptiveState: String {
    case active, restored, pausedLocal = "paused_local", fullscreen = "unsupported_fullscreen"
}

@MainActor final class AdaptiveWindows {
    private struct Original: Codable {
        let pid: pid_t, started: UInt64, bundle_id: String, window_id: UInt32
        let x, y, width, height: CGFloat
        let timestamp: TimeInterval
        let isolated: Bool? // Absent in pre-isolation ledgers.
        var identity: WindowIdentity { WindowIdentity(pid: pid, started: started, bundle_id: bundle_id, window_id: window_id) }
        var frame: CGRect { CGRect(x: x, y: y, width: width, height: height) }

        init(_ key: WindowIdentity, _ frame: CGRect, isolated: Bool? = nil) {
            self.isolated = isolated
            pid = key.pid; started = key.started; bundle_id = key.bundle_id; window_id = key.window_id
            x = frame.minX; y = frame.minY; width = frame.width; height = frame.height
            timestamp = Date().timeIntervalSince1970
        }
    }
    private struct Entry {
        let saved: Original, session: String
        var expected: CGRect
        // The optional, in-display resize baseline is never written to disk.
        var adaptiveOriginal: CGRect?
        var relinquished = false
        var paused = false, fullscreen = false
        var deadline: TimeInterval?
        var settling: (until: TimeInterval, size: CGSize)?
    }
    private let path: URL
    private let resolve: @MainActor (WindowIdentity) throws -> AdaptiveTarget?
    private let now: () -> TimeInterval
    private let recoveryScreen: @MainActor (CGRect) -> WindowScreen?
    private var entries = [UInt32: Entry]()

    init(directory: URL, now: @escaping () -> TimeInterval = { ProcessInfo.processInfo.systemUptime },
         recoveryScreen: @escaping @MainActor (CGRect) -> WindowScreen? = { WindowScreen.recovery($0) },
         resolve: @escaping @MainActor (WindowIdentity) throws -> AdaptiveTarget? = { try AXTarget.resolve($0) }) throws {
        self.path = directory.appendingPathComponent("mobile_window_restore.json")
        self.resolve = resolve
        self.now = now
        self.recoveryScreen = recoveryScreen
        if FileManager.default.fileExists(atPath: path.path) {
            let originals = try JSONDecoder().decode([Original].self, from: Data(contentsOf: path))
            for saved in originals where saved.width > 0 && saved.height > 0 && saved.pid > 0 && !saved.bundle_id.isEmpty {
                entries[saved.window_id] = Entry(saved: saved, session: "", expected: saved.frame, deadline: 0)
            }
            releaseAll()
        }
    }

    private func persist() throws {
        let data = try JSONEncoder().encode(entries.values.map(\.saved))
        try savePrivateData(data, to: path)
    }

    func ids(_ session: String) -> [UInt32] {
        entries.compactMap { $0.value.session == session && $0.value.adaptiveOriginal != nil ? $0.key : nil }
    }

    /// Persist one physical original before AX changes position or size.
    func beginIsolation(_ session: String, identity: WindowIdentity, frame: CGRect) throws {
        let id = identity.window_id
        guard entries[id] == nil else { throw NodeError.session_controlled }
        entries[id] = Entry(saved: Original(identity, frame, isolated: true), session: session, expected: frame)
        do { try persist() } catch { entries.removeValue(forKey: id); throw error }
    }

    func endIsolation(_ session: String, id: UInt32, local: Bool) {
        guard let entry = entries[id], entry.session == session, entry.saved.isolated == true else { return }
        entries[id]?.relinquished = local
        entries[id]?.deadline = 0
        expire()
        // A Space change can complete just after the synchronous detach.
        // Keep the durable fallback, but reconcile promptly without blocking
        // the main actor or touching a subsequent lease of the same window.
        guard entries[id] != nil else { return }
        Task { @MainActor [weak self] in
            for _ in 0..<2 {
                do { try await Task.sleep(nanoseconds:40_000_000) }
                catch { return }
                guard let self, let pending = self.entries[id], pending.session == session,
                      pending.saved.timestamp == entry.saved.timestamp, pending.deadline != nil else { return }
                _ = try? self.restore(session, id:id, ending:true)
            }
        }
    }

    /// Detach may have raced an asynchronous AX readback. Reconcile only an
    /// ended lease for this exact window before taking a new physical baseline.
    func finishPendingIsolation(_ key: WindowIdentity) throws {
        let id = key.window_id
        guard let entry = entries[id], entry.saved.isolated == true,
              entry.deadline != nil, entry.saved.identity == key else { return }
        if try restore(entry.session, id:id, ending:true) == .fullscreen {
            throw NodeError.unsupported_fullscreen
        }
    }

    func currentTarget(_ identity: WindowIdentity) throws -> AdaptiveTarget? {
        guard let target = try resolve(identity), target.identity == identity else { return nil }
        return target
    }

    private func observe(_ entry: inout Entry, frame: CGRect, fullscreen: Bool) -> AdaptiveState? {
        if fullscreen {
            if entry.fullscreen { return nil }
            entry.fullscreen = true
            return .fullscreen
        }
        let leftFullscreen = entry.fullscreen
        entry.fullscreen = false
        if entry.paused { return leftFullscreen ? .pausedLocal : nil }
        let base = entry.expected
        let moved = abs(base.minX - frame.minX) > 12 || abs(base.minY - frame.minY) > 12
        if let pending = entry.settling, !moved, now() <= pending.until {
            // Only calibrate axes still awaiting the requested change. Never
            // absorb a concurrent drag, or a change in an unrelated dimension.
            if pending.size.width != base.width { entry.expected.size.width = frame.width }
            if pending.size.height != base.height { entry.expected.size.height = frame.height }
            if frame.size != base.size { entry.settling = nil }
        }
        if moved || abs(entry.expected.width - frame.width) > 12 || abs(entry.expected.height - frame.height) > 12 {
            entry.paused = true
            return .pausedLocal
        }
        return leftFullscreen ? .active : nil
    }

    func maintain(_ session: String, id: UInt32) throws -> AdaptiveState? {
        guard var entry = entries[id], entry.session == session, entry.adaptiveOriginal != nil,
              let target = try currentTarget(entry.saved.identity) else { return nil }
        let actual = try target.read()
        let state = observe(&entry, frame: actual.frame, fullscreen: actual.fullscreen)
        entries[id] = entry
        return state
    }

    func configure(_ session: String, target: AdaptiveTarget, width: Int, height: Int,
                   force: Bool, screen: (CGRect) -> WindowScreen?) throws -> AdaptiveState {
        let key = target.identity, id = key.window_id
        let actual = try target.read()
        if var entry = entries[id] {
            guard entry.saved.identity == key, entry.session == session else { throw NodeError.session_controlled }
            if entry.adaptiveOriginal != nil {
                _ = observe(&entry, frame: actual.frame, fullscreen: actual.fullscreen)
            }
            entries[id] = entry
            if entry.paused && !force && !actual.fullscreen { return .pausedLocal }
        }
        if actual.fullscreen { return .fullscreen }
        guard let screen = screen(actual.frame) else { throw NodeError.window_unavailable }
        if entries[id] == nil {
            guard screen.physical else { throw NodeError.window_unavailable }
            entries[id] = Entry(saved: Original(key, actual.frame), session: session, expected: actual.frame)
            do { try persist() } catch { entries.removeValue(forKey: id); throw error }
        }
        if entries[id]?.adaptiveOriginal == nil { entries[id]?.adaptiveOriginal = actual.frame }
        let desired = screen.fit(actual.frame, width: width, height: height)
        let accepted = try target.apply(desired, on: screen)
        entries[id]?.expected = accepted
        entries[id]?.paused = false
        entries[id]?.settling = accepted.size == actual.frame.size && accepted.size != desired.size ? (now() + 0.25, desired.size) : nil
        return .active
    }

    func restore(_ session: String, id: UInt32, within: WindowScreen? = nil, ending: Bool = false) throws -> AdaptiveState? {
        guard let entry = entries[id], entry.session == session else { return nil }
        let inIsolation = !ending && entry.saved.isolated == true
        if inIsolation && entry.adaptiveOriginal == nil { return nil }
        var result: AdaptiveState?
        if !entry.relinquished, let target = try currentTarget(entry.saved.identity) {
            let before = try target.read()
            guard !before.fullscreen else { return .fullscreen }
            var original = entry.saved.frame
            var screen: WindowScreen?
            if inIsolation, let baseline = entry.adaptiveOriginal {
                if let within, !within.bounds.intersects(before.frame) { throw NodeError.window_unavailable }
                screen = within
                original = within?.fittingVisibleArea(baseline) ?? baseline
            } else if entry.saved.isolated == true {
                guard let destination = recoveryScreen(original), destination.physical else {
                    throw NodeError.window_unavailable
                }
                screen = destination
                original = destination.fittingVisibleArea(original)
            }
            // A grid-aligned window can be one cell off after changing DPI.
            // Only allow that tolerance on the intended display. Never discard
            // an original on an unconfirmed move, or reapply one already home.
            func confirmed(_ frame: CGRect) -> Bool {
                guard entry.saved.isolated == true, let screen else {
                    return frame.matchesWindowFrame(original, tolerance:1)
                }
                return screen.bounds.contains(CGPoint(x:frame.midX, y:frame.midY)) &&
                    frame.matchesWindowFrame(original, tolerance:16)
            }
            if !ending || !confirmed(before.frame) {
                let actual = try target.apply(original, on:screen)
                guard confirmed(actual) else { throw NodeError.window_unavailable }
            }
            result = .restored
        }
        if inIsolation {
            entries[id]?.adaptiveOriginal = nil
            entries[id]?.paused = false
            entries[id]?.settling = nil
            return result
        }
        entries.removeValue(forKey: id)
        do { try persist() } catch { entries[id] = entry; throw error }
        return result
    }

    func disconnect(_ session: String, grace: Bool) {
        for id in ids(session) where entries[id]?.saved.isolated != true {
            entries[id]?.deadline = now() + (grace ? 20 : 0)
        }
        if !grace { expire() }
    }

    func resume(_ session: String) {
        expire()
        for id in ids(session) { entries[id]?.deadline = nil }
    }

    func expire() {
        for (id, entry) in entries where entry.deadline.map({ $0 <= now() }) == true {
            // Temporarily unavailable AX permissions or native fullscreen:
            // keep the original on disk until we can restore it safely.
            entries[id]?.deadline = now() + 5
            _ = try? restore(entry.session, id: id, ending: true)
        }
    }

    func releaseAll() {
        for id in entries.keys { entries[id]?.deadline = 0 }
        expire()
    }
}
