import AppKit
import DisplayHardware

private func expectError(_ expected: NodeError, _ perform: () throws -> Void) throws {
    do { try perform() }
    catch let error as NodeError where error == expected { return }
    preconditionFailure("Missing expected error \(expected)")
}

@MainActor private func checkOffers() throws {
    var now: TimeInterval = 5
    let source = ScreenExtension(uptime: { now }), peer = UUID(), other = UUID()
    try source.offer(to: peer, authorize: {})
    let id = source.status(for: peer)["offer"] as! String
    precondition(source.status(for: peer)["state"] as? String == "pending")
    precondition(source.status(for: peer)["pending_ms"] as? Int == 120_000)
    precondition(source.status(for: other)["offer"] is NSNull)
    precondition(source.status(for: other)["pending_ms"] == nil)
    now += 73
    try source.offer(to: peer, authorize: { throw NodeError.invalid_request })
    precondition(source.status(for: peer)["offer"] as? String == id)
    precondition(source.status(for: peer)["pending_ms"] as? Int == 47_000)
    try expectError(.session_controlled) { try source.offer(to: other, authorize: {}) }
    try expectError(.session_expired) { try source.stop(peer: other, id: id) }
    var sockets = [Int32](repeating: -1, count: 2)
    precondition(socketpair(AF_UNIX, SOCK_STREAM, 0, &sockets) == 0)
    defer { close(sockets[1]) }
    let unrelated = Client(Wire(sockets[0]), local: false)
    try expectError(.session_expired) { try source.feedback(unrelated, frame: 1) }
    try source.stop(peer: peer, id: id)
    try source.offer(to: peer, authorize: {})
    try expectError(.session_expired) { try source.stop(peer: peer, id: id) }
    precondition(source.status(for: peer)["offer"] as? String != id)
    now += 120
    precondition(source.status(for: peer)["state"] as? String == "idle")
    precondition(source.status(for: peer)["pending_ms"] == nil)
    try source.offer(to: peer, authorize: {})
    let old = source.status(for: peer)["offer"] as! String
    now += 121
    try source.offer(to: peer, authorize: {})
    precondition(source.status(for: peer)["pending_ms"] as? Int == 120_000)
    try expectError(.session_expired) { try source.stop(peer: peer, id: old) }
    print("PASS pending lifetime, expiry and fresh invitation without waiting for maintenance")
    print("PASS device-bound offers and stale cancellation")
}

private func checkReceiverContinuity() throws {
    let id = UUID().uuidString.lowercased()
    let legacy = try DisplayAttachment.parse([:])
    precondition(legacy == nil)
    for invalid: [String: Any] in [
        ["attempt": 1], ["receiver_id": id], ["receiver_id": "x", "attempt": 2],
        ["receiver_id": id, "attempt": true], ["receiver_id": id, "attempt": 0],
        ["receiver_id": id, "attempt": -1], ["receiver_id": id, "attempt": 1.1]
    ] {
        try expectError(.invalid_request) { _ = try DisplayAttachment.parse(invalid) }
    }
    let first = try DisplayAttachment.parse(["receiver_id": id, "attempt": 1])!
    let next = try DisplayAttachment.parse(["receiver_id": id, "attempt": 3])!
    let other = DisplayAttachment(receiver: UUID(), attempt: 4)
    try DisplayAttachment.validate(first, after: nil, occupied: false)
    try DisplayAttachment.validate(next, after: first, occupied: true)
    try DisplayAttachment.validate(next, after: first, occupied: false)
    for stale in [first, next, other, legacy] {
        try expectError(.session_controlled) {
            try DisplayAttachment.validate(stale, after: next, occupied: true)
        }
    }
    try expectError(.session_controlled) {
        try DisplayAttachment.validate(first, after: next, occupied: false)
    }
    try expectError(.session_controlled) {
        try DisplayAttachment.validate(first, after: nil, occupied: true)
    }
    try DisplayAttachment.validate(legacy, after: nil, occupied: false)
    print("PASS same-receiver reattachment, stale attempts, legacy exclusivity and invalid identities")
}

@MainActor private func checkWindowServer() async throws {
    func active() -> Set<CGDirectDisplayID> {
        var list = [CGDirectDisplayID](repeating: 0, count: 64), count: UInt32 = 0
        precondition(CGGetActiveDisplayList(64, &list, &count) == .success)
        return Set(list.prefix(Int(count)))
    }
    let before = active()
    precondition(!before.isEmpty && PFExtensionDisplay.available)
    var device = ScreenExtension.makeDisplay(width: 1920, height: 1080, fps: 60)
    let id = device!.displayID
    for _ in 0..<50 where !active().contains(id) { try await Task.sleep(nanoseconds: 50_000_000) }
    precondition(active() == before.union([id]) && CGDisplayIsInMirrorSet(id) == 0)
    precondition(CGDisplayPixelsWide(id) == 1920 && CGDisplayPixelsHigh(id) == 1080)
    let hz = WindowCapture.displayFPS(reported: CGDisplayCopyDisplayMode(id)?.refreshRate,
                                      configured: device!.configuredRefreshRate)
    precondition(hz == 60 || hz == 120)
    func virtualScreen() -> NSScreen? {
        NSScreen.screens.first {
            ($0.deviceDescription[NSDeviceDescriptionKey("NSScreenNumber")] as? NSNumber)?.uint32Value == id
        }
    }
    for _ in 0..<60 where virtualScreen() == nil { try await Task.sleep(nanoseconds: 50_000_000) }
    guard let screen = virtualScreen() else { throw NodeError.display_extension_unavailable }
    let panel = NSPanel(contentRect: NSRect(x: 0, y: 0, width: 160, height: 100),
                        styleMask: [.nonactivatingPanel, .borderless], backing: .buffered, defer: false)
    panel.isReleasedWhenClosed = false
    panel.setFrameOrigin(NSPoint(x: screen.visibleFrame.midX, y: screen.visibleFrame.midY))
    panel.orderFront(nil)
    precondition(panel.screen == screen)
    panel.close()
    device = nil
    for _ in 0..<50 where active().contains(id) { try await Task.sleep(nanoseconds: 50_000_000) }
    precondition(active() == before)
    print("PASS independent WindowServer display at \(hz!) Hz, window placement and removal")
}

// Exercise the real virtual-output capture without saving any pixels.
@MainActor private func checkCapture() async throws {
    var sockets = [Int32](repeating: -1, count: 2)
    precondition(socketpair(AF_UNIX, SOCK_STREAM, 0, &sockets) == 0)
    let client = Client(Wire(sockets[0]), local: false), reader = sockets[1]
    client.video = true
    client.rate.configure(cap: 60, feedback: true)
    defer { close(reader) }
    let source = ScreenExtension(), peer = UUID()
    try source.offer(to: peer)
    defer { source.stop() }
    let id = source.status(for: peer)["offer"] as! String
    let frame = Task.detached { () throws -> Bool in
        var timeout = timeval(tv_sec: 8, tv_usec: 0)
        setsockopt(reader, SOL_SOCKET, SO_RCVTIMEO, &timeout, socklen_t(MemoryLayout.size(ofValue: timeout)))
        var pending = Data(), buffer = [UInt8](repeating: 0, count: 65536), snapshot = false
        while pending.count < wireLimit {
            let count = read(reader, &buffer, buffer.count)
            guard count > 0 else { return false }
            pending.append(contentsOf: buffer.prefix(count))
            while let newline = pending.firstIndex(of: 10) {
                let object = try JSONSerialization.jsonObject(with: pending.prefix(upTo: newline)) as? [String: Any]
                pending.removeSubrange(...newline)
                guard object?["session_id"] as? String == id else { return false }
                if object?["type"] as? String == "session.snapshot" {
                    snapshot = object?["mode"] as? String == "extension"
                } else if object?["type"] as? String == "frame" {
                    return snapshot && object?["codec"] as? String == "h264" &&
                        object?["width"] as? Int == 1920 && object?["height"] as? Int == 1080 &&
                        object?["key_frame"] as? Bool == true && object?["frame_id"] as? Int == 1
                }
            }
        }
        return false
    }
    do { try await source.attach(peer: peer, id: id, client: client) }
    catch { shutdown(reader, SHUT_RDWR); _ = try? await frame.value; throw error }
    let received = try await frame.value
    precondition(received)
    try source.feedback(client, frame: 1)
    source.disconnected(client)
    try expectError(.session_expired) { try source.feedback(client, frame: 1) }
    precondition(source.status(for: peer)["state"] as? String == "reconnecting")
    try source.stop(peer: peer, id: id)
    precondition(source.status(for: peer)["state"] as? String == "idle")
    print("PASS ScreenCaptureKit virtual display, H.264 keyframe and disconnect")
}

@main struct ScreenExtensionSmoke {
    @MainActor static func checks() async throws {
        let env = ProcessInfo.processInfo.environment
        if env["PANEFERRY_TEST_VIRTUAL_DISPLAY"] == "1" { try await checkWindowServer() }
        if env["PANEFERRY_TEST_EXTENSION_CAPTURE"] == "1" {
            if CGPreflightScreenCaptureAccess() { try await checkCapture() }
            else { print("SKIP live ScreenCaptureKit test requires existing Screen Recording permission") }
        }
    }
    @MainActor static func main() throws {
        try checkOffers()
        try checkReceiverContinuity()
        let env = ProcessInfo.processInfo.environment
        guard env["PANEFERRY_TEST_VIRTUAL_DISPLAY"] == "1" || env["PANEFERRY_TEST_EXTENSION_CAPTURE"] == "1" else { return }
        let app = NSApplication.shared
        app.setActivationPolicy(.accessory)
        Task { @MainActor in
            do { try await checks() }
            catch { fputs("Display smoke failed: \(error)\n", stderr); exit(1) }
            app.terminate(nil)
        }
        app.run()
    }
}
