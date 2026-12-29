import AppKit
import DisplayHardware
import ScreenCaptureKit

struct DesktopMonitor {
    let displayID: CGDirectDisplayID
    let name: String
    let width: Int, height: Int
    let primary: Bool

    init(displayID: CGDirectDisplayID, name: String?, width: Int, height: Int, primary: Bool) {
        self.displayID = displayID
        let label = name?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        self.name = label.isEmpty || label.utf8.count > 128 ? "显示器 \(displayID)" : label
        self.width = width
        self.height = height
        self.primary = primary
    }

    var id: String { "display-\(displayID)" }
    var publicValue: [String: Any] {
        ["id":id, "name":name, "width":width, "height":height, "primary":primary]
    }

    // The directory describes the source pixels. Only the NV12 canvas is scaled.
    var canvas: (width: Int, height: Int) {
        let scale = min(1, 4096 / Double(max(width, height)),
                        sqrt(Double(pixelLimit) / (Double(width) * Double(height))))
        func edge(_ size: Int) -> Int { max(2, Int(Double(size) * scale) & ~1) }
        return (edge(width), edge(height))
    }
}

// Also checked on the SCK callback queue. A mirror source can publish its own
// image. A mirror secondary and PaneFerry's private output cannot. Check the
// descriptor from DisplayHardware.m even while WindowServer is unplugging it.
func desktopDisplayAvailable(_ id: CGDirectDisplayID) -> Bool {
    guard id != kCGNullDirectDisplay, CGDisplayIsActive(id) != 0, CGDisplayIsOnline(id) != 0,
          !(CGDisplayIsInMirrorSet(id) != 0 && CGDisplayMirrorsDisplay(id) != kCGNullDirectDisplay)
    else { return false }
    return CGDisplayVendorNumber(id) != 0x5046 || ![1, 2].contains(CGDisplayModelNumber(id))
}

/// OS operations for a desktop session. The boundary probe supplies a display
/// inventory and an event sink without recording or operating the real desktop.
@MainActor class DesktopSystem {
    weak var screenExtension: ScreenExtension?
    var extensionID: CGDirectDisplayID? { screenExtension?.activeDisplayID }
    var isolationID: CGDirectDisplayID?
    func makeIsolation() -> ExtensionDisplay? {
        // Use a fresh serial per hot-plug so macOS WindowServer does not
        // auto-teleport previously isolated windows back onto this output.
        let serial = UInt32.random(in: 2...UInt32.max)
        // 1680 x 1050 points at 2x fits even a full-screen window under the
        // encoder's 8 MP limit. PFExtensionDisplay itself falls back to 1x
        // on mode rejection. Also cover failure to create the larger output.
        return PFExtensionDisplay(width:3360, height:2100, refreshRate:60, hiDPI:true,
                                  name:"窗渡并发隔离屏", productID:2, serialNum:serial)
            ?? PFExtensionDisplay(width:1920, height:1080, refreshRate:60, hiDPI:false,
                                  name:"窗渡并发隔离屏", productID:2, serialNum:serial)
    }
    func isolationScreen(_ id: CGDirectDisplayID) -> WindowScreen? {
        guard id == isolationID, id != extensionID, id != mainDisplayID,
              CGDisplayIsActive(id) != 0, CGDisplayIsOnline(id) != 0, CGDisplayIsInMirrorSet(id) == 0,
              CGDisplayVendorNumber(id) == 0x5046, CGDisplayModelNumber(id) == 2,
              let screen = WindowScreen.screens(only: id).first, !screen.visible.isEmpty,
              !WindowScreen.screens().contains(where: { $0.physical && $0.bounds.intersects(screen.bounds) })
        else { return nil }
        return screen
    }
    func physicalScreen(_ frame: CGRect) -> WindowScreen? { WindowScreen.current(frame) }
    func recoveryScreen(_ frame: CGRect) -> WindowScreen? { WindowScreen.recovery(frame) }
    func resolveWindow(_ key: WindowIdentity) throws -> AdaptiveTarget? { try AXTarget.resolve(key) }
    var recording: Bool { CGPreflightScreenCaptureAccess() }
    var locked: Bool { desktopLocked() }
    var trusted: Bool { AXIsProcessTrusted() }
    func active(_ id: CGDirectDisplayID) -> Bool { desktopDisplayAvailable(id) }
    var mainDisplayID: CGDirectDisplayID { CGMainDisplayID() }
    func bounds(_ id: CGDirectDisplayID) -> CGRect { CGDisplayBounds(id) }
    func post(_ event: CGEvent) { event.post(tap: .cghidEventTap) }

    func authorizeExtension() throws {
        guard ScreenExtension.available else { throw NodeError.display_extension_unavailable }
        guard !locked else { throw NodeError.desktop_locked }
        guard recording || CGRequestScreenCaptureAccess() else { throw NodeError.screen_recording_required }
    }
    func makeExtension(_ mode: ExtensionMode, fps: Int) -> ExtensionDisplay? {
        ScreenExtension.makeDisplay(width: UInt32(mode.width), height: UInt32(mode.height),
                                    fps: fps, hiDPI: mode.scale == 2)
    }
    func extensionActive(_ id: CGDirectDisplayID) -> Bool {
        id == extensionID && CGDisplayIsActive(id) != 0 && CGDisplayIsOnline(id) != 0 &&
            CGDisplayIsInMirrorSet(id) == 0
    }
    final func extensionInputBounds(_ id: CGDirectDisplayID) -> CGRect? {
        guard id != kCGNullDirectDisplay, extensionActive(id) else { return nil }
        let main = mainDisplayID
        let rect = bounds(id), primary = bounds(main)
        guard id != main, !rect.isInfinite, !primary.isEmpty,
              rect.width >= 1, rect.height >= 1, !rect.isEmpty,
              !rect.intersects(primary) else { return nil }
        return rect
    }

    func startExtension(_ capture: WindowCapture, display: ExtensionDisplay,
                        beforeStart: () throws -> Void) async throws {
        try await capture.startExtension(configuredRefreshRate: display.configuredRefreshRate,
                                         scale: display.mode.scale, beforeStart: beforeStart)
    }

    func displays() throws -> [DesktopMonitor] {
        var count: UInt32 = 0
        guard CGGetActiveDisplayList(0, nil, &count) == .success else { throw NodeError.desktop_monitor_unavailable }
        guard count > 0 else { return [] }
        var ids = [CGDirectDisplayID](repeating: 0, count: Int(count))
        guard CGGetActiveDisplayList(UInt32(ids.count), &ids, &count) == .success else {
            throw NodeError.desktop_monitor_unavailable
        }
        var names = [CGDirectDisplayID: String]()
        for screen in NSScreen.screens {
            if let number = screen.deviceDescription[NSDeviceDescriptionKey("NSScreenNumber")] as? NSNumber {
                names[number.uint32Value] = screen.localizedName
            }
        }
        return ids.prefix(Int(count)).map { id in
            let mode = CGDisplayCopyDisplayMode(id)
            return DesktopMonitor(displayID: id, name: names[id],
                                  width: mode?.pixelWidth ?? CGDisplayPixelsWide(id),
                                  height: mode?.pixelHeight ?? CGDisplayPixelsHigh(id),
                                  primary: CGDisplayIsMain(id) != 0)
        }
    }

    func start(_ capture: WindowCapture, beforeStart: () throws -> Void) async throws {
        let content = try await SCShareableContent.excludingDesktopWindows(false, onScreenWindowsOnly: true)
        guard let display = content.displays.first(where: { $0.displayID == capture.windowID }) else {
            throw NodeError.session_exited
        }
        try beforeStart()
        try await capture.start(display, configuredRefreshRate: 0)
    }

    final func ensureView() throws {
        guard recording else { throw NodeError.screen_recording_required }
        guard !locked else { throw NodeError.desktop_locked }
    }

    final func eligible(_ id: CGDirectDisplayID) -> Bool {
        id != kCGNullDirectDisplay && id != extensionID && id != isolationID && active(id)
    }

    final func monitors() throws -> [DesktopMonitor] {
        try ensureView()
        let eligible = try displays().filter {
            self.eligible($0.displayID) && (1...8192).contains($0.width) && (1...8192).contains($0.height)
        }.sorted {
            $0.primary != $1.primary ? $0.primary : $0.displayID < $1.displayID
        }
        return Array(eligible.prefix(16))
    }
}

// CGDisplayBounds is in global, top-left-origin points, including for displays
// above or to the left of the main one. Keep the cursor inside the chosen screen.
func desktopScreenPoint(x: Int, y: Int, width: Int, height: Int, displayBounds: CGRect) -> CGPoint {
    func offset(_ value: Int, _ pixels: Int, _ extent: CGFloat) -> CGFloat {
        guard pixels > 1, extent > 1, value > 0 else { return 0 }
        if value >= pixels - 1 { return extent - 1 }
        return min(extent - 1, CGFloat(value) * extent / CGFloat(pixels))
    }
    return CGPoint(x: displayBounds.minX + offset(x, width, displayBounds.width),
                   y: displayBounds.minY + offset(y, height, displayBounds.height))
}

// The caller authorizes the display and determines the point. Each connection
// owns its button sequence. Extension pointers never inherit desktop modifiers.
@MainActor struct DisplayPointer {
    private var buttons = Set<Int>()
    private var clicks = MouseClickSequence()
    private var lastPoint = CGPoint.zero

    mutating func send(at point: CGPoint, button: Int, pressed: Bool, flags: CGEventFlags = [],
                       post: (CGEvent) -> Void) throws {
        if button >= 4 {
            guard pressed else { return }
            guard let scroll = CGEvent(scrollWheelEvent2Source: nil, units: .line, wheelCount: 2,
                                       wheel1: button == 4 ? 3 : button == 5 ? -3 : 0,
                                       wheel2: button == 6 ? 3 : button == 7 ? -3 : 0, wheel3: 0)
            else { throw NodeError.input_unsupported }
            scroll.location = point
            scroll.flags = flags
            post(scroll)
            return
        }
        let active = button == 0 ? [1, 3, 2].first(where: buttons.contains) ?? 0 : button
        let mouse: CGMouseButton
        let type: CGEventType
        switch active {
        case 1:
            mouse = .left
            type = button == 0 ? .leftMouseDragged : pressed ? .leftMouseDown : .leftMouseUp
        case 2:
            mouse = .center
            type = button == 0 ? .otherMouseDragged : pressed ? .otherMouseDown : .otherMouseUp
        case 3:
            mouse = .right
            type = button == 0 ? .rightMouseDragged : pressed ? .rightMouseDown : .rightMouseUp
        default:
            mouse = .left
            type = .mouseMoved
        }
        guard let event = CGEvent(mouseEventSource: nil, mouseType: type, mouseCursorPosition: point, mouseButton: mouse)
        else { throw NodeError.input_unsupported }
        if button != 0 {
            guard let click = clicks.event(button: button, pressed: pressed, point: point,
                                           now: ProcessInfo.processInfo.systemUptime, interval: NSEvent.doubleClickInterval)
            else { return }
            event.setIntegerValueField(.mouseEventNumber, value: Int64(click.number))
            event.setIntegerValueField(.mouseEventClickState, value: Int64(click.count))
            if pressed { buttons.insert(button) } else { buttons.remove(button) }
        }
        event.flags = flags
        lastPoint = point
        post(event)
    }

    mutating func release(within bounds: CGRect? = nil, flags: CGEventFlags = [], post: (CGEvent) -> Void) {
        var point = lastPoint
        if let bounds {
            // The user may have rearranged the displays during a drag.
            point.x = max(bounds.minX, min(point.x, bounds.maxX - 1))
            point.y = max(bounds.minY, min(point.y, bounds.maxY - 1))
        }
        for button in buttons {
            try? send(at: point, button: button, pressed: false, flags: flags, post: post)
        }
        self = DisplayPointer()
    }
}

@MainActor final class PublishedDesktop: PublishedSession, PublishedInput {
    let id = UUID().uuidString.replacingOccurrences(of: "-", with: "").lowercased()
    var controller: UUID?
    private(set) var monitor: DesktopMonitor
    private weak var publisher: Publisher?
    private let system: DesktopSystem
    private var mouse = DisplayPointer()
    private var keys = Set<String>()

    init(_ monitor: DesktopMonitor, publisher: Publisher, system: DesktopSystem) {
        self.monitor = monitor
        self.publisher = publisher
        self.system = system
    }

    var displayID: CGDirectDisplayID { monitor.displayID }
    var monitorID: String? { monitor.id }
    var appID: String { "desktop-\(monitor.id)" }
    func hasWindow(_ id: UInt32) -> Bool { displayID == id }
    func valid() -> Bool { system.eligible(displayID) }
    func ensureView() throws {
        guard publisher?.sharing == true else { throw NodeError.sharing_disabled }
        try system.ensureView()
        guard valid() else { throw NodeError.session_exited }
    }
    func refreshMonitor() throws {
        try ensureView()
        guard let current = try system.monitors().first(where: { $0.displayID == displayID }) else {
            throw NodeError.session_exited
        }
        monitor = current
    }
    var metadata: [String: Any] {
        let size = monitor.canvas
        return ["window_id":displayID, "parent_id":NSNull(), "title":monitor.name,
                "role":"desktop", "surface_type":"desktop", "x":0, "y":0,
                "width":size.width, "height":size.height, "scale_factor":1,
                "scale_mode":"source", "visible":true, "geometry_revision":1]
    }
    func ensureInput() throws {
        try ensureView()
        guard controller != nil else { throw NodeError.session_exited }
        guard system.trusted else { throw NodeError.accessibility_required }
    }

    func pointer(_ x: Int, _ y: Int, _ button: Int, _ pressed: Bool) throws {
        try ensureInput()
        let size = monitor.canvas
        guard (0..<size.width).contains(x), (0..<size.height).contains(y), (0...7).contains(button) else {
            throw NodeError.invalid_request
        }
        let bounds = system.bounds(displayID)
        guard !bounds.isEmpty else { throw NodeError.session_exited }
        let point = desktopScreenPoint(x: x, y: y, width: size.width, height: size.height, displayBounds: bounds)
        try mouse.send(at: point, button: button, pressed: pressed, flags: modifierFlags(keys), post: system.post)
    }

    func keyEvent(_ key: String, _ pressed: Bool) throws {
        try ensureInput()
        try postKey(key.count == 1 ? key.lowercased() : key, pressed)
    }
    private func postKey(_ key: String, _ pressed: Bool) throws {
        let code = try logicalKeyCode(key)
        guard pressed || keys.contains(key) else { return }
        guard let event = CGEvent(keyboardEventSource: nil, virtualKey: code, keyDown: pressed)
        else { throw NodeError.input_unsupported }
        if pressed { keys.insert(key) } else { keys.remove(key) }
        event.flags = modifierFlags(keys)
        system.post(event)
    }
    func text(_ text: String) throws {
        try ensureInput()
        try sendTextEvents(text, post: system.post)
    }
    func shortcut(_ code: CGKeyCode) throws {
        try ensureInput()
        try sendCommandShortcut(code, post: system.post)
    }
    func release() {
        // Only balance downs we actually posted, even on lock, unplug or revocation.
        mouse.release(flags: modifierFlags(keys), post: system.post)
        for key in keys { try? postKey(key, false) }
        keys.removeAll()
    }
}

extension Node {
    func desktopMonitors() throws -> [DesktopMonitor] {
        guard publisher.sharing else { throw NodeError.sharing_disabled }
        return try desktopSystem.monitors()
    }

    func startDesktop(_ monitorID: String, request: String) throws -> PublishedDesktop {
        guard identifier(monitorID), identifier(request) else { throw NodeError.invalid_request }
        guard let monitor = try desktopMonitors().first(where: { $0.id == monitorID }) else {
            throw NodeError.desktop_monitor_unavailable
        }
        let appID = "desktop-\(monitorID)"
        if let prior = try publisher.priorSession(request, appID: appID, as: PublishedDesktop.self) {
            return prior
        }
        let session: PublishedDesktop
        if let existing = publisher.sessions.values.first(where: { $0.monitorID == monitorID && $0.valid() }) as? PublishedDesktop {
            session = existing
        } else {
            guard publisher.sessions.count + publisher.pendingLaunches.count < 16 else { throw NodeError.session_limit }
            session = PublishedDesktop(monitor, publisher: publisher, system: desktopSystem)
        }
        publisher.register(session, request: request, appID: appID)
        return session
    }

    func startDesktopCapture(_ session: PublishedDesktop, _ client: Client) async throws {
        try session.refreshMonitor()
        let id = session.displayID, size = session.monitor.canvas, token = UUID()
        guard dimensions(size.width, size.height) else { throw NodeError.desktop_monitor_unavailable }
        let capture = WindowCapture(wire: client.wire, session: session.id, windowID: id,
                                    width: size.width, height: size.height, revision: 1, token: token,
                                    rate: client.rate, displayID: id, displayAvailable: desktopDisplayAvailable) { [weak client] in
            Task { @MainActor in
                guard let client, client.captures[id]?.token == token, client.session === session else { return }
                client.wire.send(["type":"error", "code":session.valid() ? "capture_failed" : "session_exited",
                                  "window_id":id], session: session.id)
                client.detach()
                client.wire.finish()
            }
        }
        client.captures[id] = capture
        // Resolving an SCDisplay can suspend long enough for sharing to be
        // revoked or for this client to lose its lease. Snapshot precedes video.
        try await desktopSystem.start(capture) {
            try session.ensureView()
            guard owns(session, client), client.captures[id] === capture else { throw NodeError.session_exited }
            guard client.wire.send(["type":"session.snapshot", "mode":"desktop", "monitor_id":session.monitor.id,
                                    "windows":[session.metadata]], session: session.id) else { throw NodeError.session_exited }
        }
        try session.ensureView()
        guard owns(session, client), client.captures[id] === capture else {
            capture.stop()
            throw NodeError.session_exited
        }
    }
}
