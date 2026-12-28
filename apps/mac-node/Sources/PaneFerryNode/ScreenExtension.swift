import AppKit
import DisplayHardware
import ScreenCaptureKit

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
              CFGetTypeID(number) != CFBooleanGetTypeID(),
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
    private final class Offer {
        let id = UUID().uuidString.lowercased()
        let peer: UUID
        var deadline: TimeInterval?
        var display: PFExtensionDisplay?
        var client: Client?
        var attachment: DisplayAttachment?
        var capture: WindowCapture?
        var ready = false

        init(peer: UUID, now: TimeInterval) {
            self.peer = peer
            deadline = now + 120
        }
    }
    nonisolated static var available: Bool { PFExtensionDisplay.available }
    private var current: Offer?
    var hasSession: Bool { current?.client != nil || current?.display != nil }
    var activeDisplayID: CGDirectDisplayID? { current?.display?.displayID }
    private let width = 1920, height = 1080
    private let uptime: () -> TimeInterval

    init(uptime: @escaping () -> TimeInterval = { ProcessInfo.processInfo.systemUptime }) {
        self.uptime = uptime
    }

    // A request can arrive between maintenance ticks. Never return or
    // reattach an expired offer, even in that interval.
    private func expire(at now: TimeInterval) {
        if let deadline = current?.deadline, now >= deadline { stop() }
    }

    /// Give a 60 fps receiver two opportunities to get a fresh surface per
    /// frame. Keep the same display through reconnects, including on systems
    /// where WindowServer only accepts the original 60 Hz mode.
    nonisolated static func makeDisplay(width: UInt32, height: UInt32, fps: Int) -> PFExtensionDisplay? {
        if fps == 60, let display = PFExtensionDisplay(width: width, height: height, refreshRate: 120) {
            return display
        }
        return PFExtensionDisplay(width: width, height: height, refreshRate: 60)
    }

    func status(for peer: UUID) -> [String: Any] {
        let now = uptime()
        expire(at: now)
        var result: [String: Any] = ["type":"display.extension.status", "state":"idle", "offer":NSNull()]
        guard let offer = current else { return result }
        guard offer.peer == peer else { result["state"] = "busy"; return result }
        result["offer"] = offer.id
        if offer.ready { result["state"] = "active" }
        else if offer.client != nil { result["state"] = "connecting" }
        else if offer.display != nil { result["state"] = "reconnecting" }
        else if let deadline = offer.deadline {
            result["state"] = "pending"
            result["pending_ms"] = Int(ceil((deadline - now) * 1000))
        }
        return result
    }
    func offer(to peer: UUID, authorize: () throws -> Void = ScreenExtension.authorize) throws {
        expire(at: uptime())
        if let current {
            guard current.peer == peer else { throw NodeError.session_controlled }
            return
        }
        try authorize()
        current = Offer(peer: peer, now: uptime())
    }
    nonisolated static func authorize() throws {
        guard Self.available else { throw NodeError.display_extension_unavailable }
        guard !desktopLocked() else { throw NodeError.desktop_locked }
        guard CGPreflightScreenCaptureAccess() || CGRequestScreenCaptureAccess() else {
            throw NodeError.screen_recording_required
        }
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
        offer.capture?.stop()
        offer.capture = nil
        offer.ready = false
        offer.client = nil
        offer.deadline = uptime() + 20
    }
    func maintain() {
        expire(at: uptime())
        guard let offer = current else { return }
        if desktopLocked() || !CGPreflightScreenCaptureAccess() { stop(); return }
        if offer.ready, let display = offer.display,
           CGDisplayIsActive(display.displayID) == 0 || CGDisplayIsInMirrorSet(display.displayID) != 0 { stop() }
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
    func attach(peer: UUID, id: String, client: Client, attachment: DisplayAttachment? = nil) async throws {
        expire(at: uptime())
        guard let offer = current, offer.id == id, offer.peer == peer else { throw NodeError.session_expired }
        guard !client.local, client.session == nil, !client.extensionOnly, client.video else { throw NodeError.invalid_request }
        try DisplayAttachment.validate(attachment, after: offer.attachment, occupied: offer.client != nil)
        guard !desktopLocked(), CGPreflightScreenCaptureAccess() else { throw NodeError.screen_recording_required }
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
                offer.display = Self.makeDisplay(width: UInt32(width), height: UInt32(height), fps: client.rate.maximum())
            }
            guard let displayID = offer.display?.displayID, let refresh = offer.display?.configuredRefreshRate else {
                throw NodeError.display_extension_unavailable
            }
            // WindowServer can publish the display a few turns after creation.
            var target: SCDisplay?
            for _ in 0..<24 {
                let content = try await SCShareableContent.excludingDesktopWindows(false, onScreenWindowsOnly: true)
                guard current === offer, offer.client === client else { throw NodeError.session_expired }
                if CGDisplayIsActive(displayID) != 0 && CGDisplayIsInMirrorSet(displayID) == 0 {
                    target = content.displays.first { $0.displayID == displayID }
                }
                if target != nil { break }
                try await Task.sleep(nanoseconds: 100_000_000)
            }
            guard let target, current === offer else { throw NodeError.display_extension_unavailable }
            let token = UUID()
            let capture = WindowCapture(wire: client.wire, session: id, windowID: 1, width: width,
                                        height: height, revision: 1, token: token, rate: client.rate, displayID: displayID) { [weak self] in
                Task { @MainActor in
                    if self?.current?.capture?.token == token { self?.stop(reason: .capture_failed) }
                }
            }
            offer.capture = capture
            let window: [String:Any] = ["window_id":1, "title":"屏幕扩展", "role":"desktop", "surface_type":"desktop",
                                        "width":width, "height":height, "geometry_revision":1, "visible":true, "parent_id":NSNull()]
            client.wire.send(["type":"session.snapshot","mode":"extension","windows":[window]], session: id)
            try await capture.start(target, configuredRefreshRate: refresh)
            guard current === offer, offer.client === client else { capture.stop(); throw NodeError.session_expired }
            offer.ready = true
            offer.deadline = nil
        } catch {
            if current === offer, offer.client === client { stop(reason: error as? NodeError ?? .capture_failed) }
            throw error
        }
    }
}
