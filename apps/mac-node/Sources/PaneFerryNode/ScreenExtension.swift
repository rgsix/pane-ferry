import AppKit
import DisplayHardware

// Foundation bridges booleans and integral doubles to Int. RWP accepts
// integer JSON tokens only, including for coordinates and button numbers.
func extensionInteger(_ value: Any?) -> Int? {
    guard let number = value as? NSNumber, CFGetTypeID(number) != CFBooleanGetTypeID(),
          !CFNumberIsFloatType(number) else { return nil }
    return Int(number.stringValue)
}

struct ExtensionMode: Equatable {
    let width: Int, height: Int, scale: Int
    static let standard = ExtensionMode(width: 1920, height: 1080, scale: 1)

    static func parse(_ request: [String:Any]) throws -> Self? {
        guard request["width"] != nil || request["height"] != nil || request["scale"] != nil else { return nil }
        func positive(_ key: String, _ fallback: Int) throws -> Int {
            guard let value = request[key] else { return fallback }
            guard let n = extensionInteger(value), n > 0 else { throw NodeError.invalid_request }
            return n
        }
        let w = Double(try positive("width", standard.width))
        let h = Double(try positive("height", standard.height))
        let scale = try positive("scale", standard.scale)
        guard scale == 1 || scale == 2 else { throw NodeError.invalid_request }
        let (minW, minH) = scale == 1 ? (640, 360) : (w < h ? (720, 1280) : (1280, 720))
        // Calculate in Double before multiplying untrusted dimensions. Only
        // convert back to Int after imposing the wire and NV12 limits.
        let lower = max(Double(minW) / w, Double(minH) / h)
        let upper = min(3840 / w, 2160 / h, sqrt(Double(pixelLimit) / (w * h)))
        let factor = min(upper, max(1, lower))
        return Self(width: max(minW, Int(w * factor) & ~1),
                    height: max(minH, Int(h * factor) & ~1), scale: scale)
    }

    var metadata: [String:Any] {
        ["width":width, "height":height, "scale":scale, "logical_width":width / scale, "logical_height":height / scale]
    }
}

protocol ExtensionDisplay: AnyObject {
    var displayID: CGDirectDisplayID { get }
    var mode: ExtensionMode { get }
    var configuredRefreshRate: Double { get }
    func activateMode() -> Bool
}

extension ExtensionDisplay {
    @MainActor func waitForMode(owned: () -> Bool) async throws -> ExtensionMode {
        // The display can be listed as active before its modes are visible.
        for _ in 0..<24 {
            guard owned() else { throw NodeError.session_expired }
            if activateMode() { return mode }
            try await Task.sleep(nanoseconds: 100_000_000)
        }
        throw NodeError.display_extension_unavailable
    }
}

extension PFExtensionDisplay: ExtensionDisplay {
    var mode: ExtensionMode {
        ExtensionMode(width: Int(pixelWidth), height: Int(pixelHeight), scale: hiDPI ? 2 : 1)
    }
}

// One receiver process keeps its identity across transports. A delayed attach
// must not displace a newer connection, even for the same paired device.
struct DisplayAttachment {
    let receiver: UUID
    let attempt: UInt64

    static func receiverID(_ request: [String: Any]) throws -> UUID? {
        guard let value = request["receiver_id"] else { return nil }
        guard let text = value as? String, let id = UUID(uuidString: text),
              text == id.uuidString.lowercased() else { throw NodeError.invalid_request }
        return id
    }
    static func parse(_ request: [String: Any]) throws -> Self? {
        guard request["receiver_id"] != nil || request["attempt"] != nil else { return nil }
        guard let receiver = try receiverID(request), let number = request["attempt"] as? NSNumber,
              CFGetTypeID(number) != CFBooleanGetTypeID(), !CFNumberIsFloatType(number),
              let attempt = UInt64(number.stringValue), attempt > 0 else { throw NodeError.invalid_request }
        return Self(receiver: receiver, attempt: attempt)
    }
    static func validate(_ next: Self?, after previous: Self?, occupied: Bool) throws {
        if let previous {
            guard let next, next.receiver == previous.receiver, next.attempt > previous.attempt
            else { throw NodeError.session_controlled }
        } else if occupied {
            // A legacy stream has no receiver identity to prove continuity.
            throw NodeError.session_controlled
        }
    }
}

/// A local offer grants one paired device access to a newly created output.
/// The offer is kept outside the application/session catalogue.
@MainActor final class ScreenExtension {
    @MainActor private final class Offer {
        let id = UUID().uuidString.lowercased()
        let peer: UUID
        var deadline: TimeInterval?
        var display: ExtensionDisplay?
        var mode: ExtensionMode?
        var client: Client?
        var attachment: DisplayAttachment?
        var capture: WindowCapture?
        var ready = false
        var allowInput: Bool
        var notifyInput = false
        var mouse = DisplayPointer()

        init(peer: UUID, now: TimeInterval, allowInput: Bool) {
            self.peer = peer
            self.allowInput = allowInput
            deadline = now + 120
        }
    }
    nonisolated static var available: Bool { PFExtensionDisplay.available }
    private var current: Offer?
    var hasSession: Bool { current?.client != nil || current?.display != nil }
    var activeDisplayID: CGDirectDisplayID? { current?.display?.displayID }
    private let system: DesktopSystem
    private let uptime: () -> TimeInterval

    init(system: DesktopSystem? = nil, uptime: @escaping () -> TimeInterval = { ProcessInfo.processInfo.systemUptime }) {
        self.system = system ?? DesktopSystem()
        self.uptime = uptime
        self.system.screenExtension = self
    }

    // A request can arrive between maintenance ticks. Never return or
    // reattach an expired offer, even in that interval.
    private func expire(at now: TimeInterval) {
        if let deadline = current?.deadline, now >= deadline { stop() }
    }

    /// Give a 60 fps receiver two opportunities to get a fresh surface per
    /// frame. Keep the same display through reconnects, including on systems
    /// where WindowServer only accepts the original 60 Hz mode.
    nonisolated static func makeDisplay(width: UInt32, height: UInt32, fps: Int, hiDPI: Bool = false) -> PFExtensionDisplay? {
        if fps == 60, let display = PFExtensionDisplay(width: width, height: height, refreshRate: 120, hiDPI: hiDPI) {
            return display
        }
        return PFExtensionDisplay(width: width, height: height, refreshRate: 60, hiDPI: hiDPI)
    }

    func status(for peer: UUID) -> [String: Any] {
        let now = uptime()
        expire(at: now)
        var result: [String: Any] = ["type":"display.extension.status", "state":"idle", "offer":NSNull(), "allow_input":false]
        guard let offer = current else { return result }
        guard offer.peer == peer else { result["state"] = "busy"; return result }
        result["offer"] = offer.id
        result["allow_input"] = offer.allowInput
        if let mode = offer.mode { result.merge(mode.metadata) { _, new in new } }
        if offer.ready { result["state"] = "active" }
        else if offer.client != nil { result["state"] = "connecting" }
        else if offer.display != nil { result["state"] = "reconnecting" }
        else if let deadline = offer.deadline {
            result["state"] = "pending"
            result["pending_ms"] = Int(ceil((deadline - now) * 1000))
        }
        return result
    }
    func offer(to peer: UUID, allowInput: Bool = false, authorize: (() throws -> Void)? = nil) throws {
        expire(at: uptime())
        if let current {
            guard current.peer == peer else { throw NodeError.session_controlled }
            return
        }
        if allowInput { try ensureTouchPermission() }
        try (authorize ?? system.authorizeExtension)()
        current = Offer(peer: peer, now: uptime(), allowInput: allowInput)
    }
    private func ensureTouchPermission() throws {
        guard !system.locked else { throw NodeError.desktop_locked }
        guard system.trusted else { throw NodeError.accessibility_required }
    }
    func setInput(peer: UUID, id: String, allow: Bool) throws {
        expire(at: uptime())
        guard let offer = current, offer.peer == peer, offer.id == id else { throw NodeError.session_expired }
        if allow { try ensureTouchPermission() }
        updateInput(offer, allow: allow)
    }
    private func updateInput(_ offer: Offer, allow: Bool) {
        guard allow != offer.allowInput else { return }
        if !allow { releaseButtons(offer) }
        offer.allowInput = allow
        if offer.notifyInput {
            offer.client?.wire.send(["type":"display.extension.input", "allow_input":allow], session: offer.id)
        }
    }
    private func releaseButtons(_ offer: Offer) {
        // Never inject a synthetic up on the primary screen, after revocation
        // or into a locked session. Always discard this connection's state.
        guard offer.allowInput, !system.locked, system.trusted, let display = offer.display,
              let bounds = system.extensionInputBounds(display.displayID) else {
            offer.mouse = DisplayPointer()
            return
        }
        offer.mouse.release(within: bounds, post: system.post)
    }
    func pointer(_ request: [String:Any], client: Client) throws {
        guard let offer = current, offer.ready, offer.client === client, offer.allowInput,
              let display = offer.display, let mode = offer.mode else { throw NodeError.input_unsupported }
        guard extensionInteger(request["window_id"]) == 1,
              let x = extensionInteger(request["x"]), let y = extensionInteger(request["y"]),
              let button = extensionInteger(request["button"]), (0...7).contains(button),
              let pressed = wireBoolean(request["pressed"]) else { throw NodeError.invalid_request }
        try ensureTouchPermission()
        guard system.recording, let bounds = system.extensionInputBounds(display.displayID)
        else { throw NodeError.input_unsupported }
        let point = desktopScreenPoint(x: x, y: y, width: mode.width, height: mode.height, displayBounds: bounds)
        try offer.mouse.send(at: point, button: button, pressed: pressed, post: system.post)
    }
    func stop(peer: UUID, id: String) throws {
        guard let offer = current else { return }
        guard offer.peer == peer, offer.id == id else { throw NodeError.session_expired }
        stop()
    }
    func release(peer: UUID, id: String, receiver: UUID?, client: Client) throws {
        guard let offer = current, offer.attachment?.receiver == receiver,
              !client.extensionOnly || offer.client === client else { throw NodeError.session_expired }
        try stop(peer: peer, id: id)
    }
    func stop(reason: NodeError? = nil) {
        guard let offer = current else { return }
        releaseButtons(offer)
        current = nil
        offer.capture?.stop()
        offer.capture = nil
        if let reason {
            offer.client?.wire.send(["type":"error", "code":reason.rawValue], session: offer.id)
        } else {
            offer.client?.wire.send(["type":"session.exited"], session: offer.id)
        }
        offer.client = nil
        offer.display = nil
    }
    func disconnected(_ client: Client) {
        guard let offer = current, offer.client === client else { return }
        releaseButtons(offer)
        offer.notifyInput = false
        offer.capture?.stop()
        offer.capture = nil
        offer.ready = false
        offer.client = nil
        offer.deadline = uptime() + 20
    }
    func maintain() {
        expire(at: uptime())
        guard let offer = current else { return }
        if system.locked || !system.recording { stop(); return }
        if offer.allowInput && !system.trusted { updateInput(offer, allow: false) }
        if offer.ready, let display = offer.display, !system.extensionActive(display.displayID) { stop() }
    }
    func keyframe(_ client: Client, window: UInt32?) throws {
        guard window == 1, let offer = current, offer.client === client else { throw NodeError.window_unavailable }
        offer.capture?.requestKeyframe()
    }
    func feedback(_ client: Client, frame: UInt64) throws {
        guard let offer = current, offer.client === client else { throw NodeError.session_expired }
        // The display encoder paces its newest raw frame. Reconfiguring
        // ScreenCaptureKit at every rate change would interrupt capture.
        offer.capture?.acknowledgeDisplay(frame)
    }
    func attach(peer: UUID, id: String, client: Client, attachment: DisplayAttachment? = nil,
                mode: ExtensionMode? = nil) async throws {
        expire(at: uptime())
        guard let offer = current, offer.id == id, offer.peer == peer else { throw NodeError.session_expired }
        guard !client.local, client.session == nil, !client.extensionOnly, client.video else { throw NodeError.invalid_request }
        try DisplayAttachment.validate(attachment, after: offer.attachment, occupied: offer.client != nil)
        try system.ensureView()
        // A restarted peer may reconnect before the old QUIC stream expires.
        // Retire its capture and wire, retaining the same virtual display.
        if let old = offer.client {
            disconnected(old)
            old.wire.finish()
        }
        offer.attachment = attachment
        offer.client = client
        client.extensionOnly = true
        offer.deadline = uptime() + 10
        do {
            if offer.display == nil {
                offer.display = system.makeExtension(mode ?? .standard, fps: client.rate.maximum())
            }
            guard let display = offer.display else {
                throw NodeError.display_extension_unavailable
            }
            if offer.mode == nil {
                let confirmed = try await display.waitForMode { current === offer && offer.client === client }
                guard current === offer, offer.client === client else { throw NodeError.session_expired }
                offer.mode = confirmed
            }
            guard let actual = offer.mode else { throw NodeError.display_extension_unavailable }
            let token = UUID()
            let capture = WindowCapture(wire: client.wire, session: id, windowID: 1, width: actual.width,
                                        height: actual.height, revision: 1, token: token, rate: client.rate,
                                        displayID: display.displayID) { [weak self] in
                Task { @MainActor in
                    if self?.current?.capture?.token == token { self?.stop(reason: .capture_failed) }
                }
            }
            offer.capture = capture
            try await system.startExtension(capture, display: display) {
                try system.ensureView()
                guard current === offer, offer.client === client else { throw NodeError.session_expired }
                var window: [String:Any] = ["window_id":1, "title":"屏幕扩展", "role":"desktop", "surface_type":"desktop",
                                            "geometry_revision":1, "visible":true, "parent_id":NSNull(),
                                            "input_enabled":offer.allowInput]
                window.merge(actual.metadata) { _, new in new }
                guard client.wire.send(["type":"session.snapshot","mode":"extension","windows":[window]], session: id)
                else { throw NodeError.session_expired }
                // Legacy Windows and Linux streams reject any non-frame after
                // the snapshot. A mode-aware attachment can consume updates.
                offer.notifyInput = mode != nil
            }
            guard current === offer, offer.client === client else { capture.stop(); throw NodeError.session_expired }
            offer.ready = true
            offer.deadline = nil
        } catch {
            if current === offer, offer.client === client { stop(reason: error as? NodeError ?? .capture_failed) }
            throw error
        }
    }
}
