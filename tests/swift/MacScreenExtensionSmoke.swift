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
        ["receiver_id": id, "attempt": -1], ["receiver_id": id, "attempt": 1.1], ["receiver_id": id, "attempt": 1.0]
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

private func checkModes() throws {
    func parsed(_ fields: [String:Any]) throws -> ExtensionMode {
        try ExtensionMode.parse(fields) ?? .standard
    }
    for (fields, expected): ([String:Any], ExtensionMode) in [
        ([:], .standard), (["scale": 2], .init(width: 1920, height: 1080, scale: 2)),
        (["width": 1601], .init(width: 1600, height: 1080, scale: 1)),
        (["height": 1201], .init(width: 1920, height: 1200, scale: 1)),
        (["width": 16, "height": 9], .init(width: 640, height: 360, scale: 1)),
        (["width": 16, "height": 9, "scale": 2], .init(width: 1280, height: 720, scale: 2)),
        (["width": 9, "height": 16, "scale": 2], .init(width: 720, height: 1280, scale: 2)),
        (["width": 2561, "height": 1601, "scale": 2], .init(width: 2560, height: 1600, scale: 2))
    ] {
        let mode = try parsed(fields)
        precondition(mode == expected)
    }
    for (w,h) in [(3840,2160), (7680,4320), (4000,1200), (4096,8192), (Int.max,Int.max),
                   (Int.max,1), (1,Int.max), (1,1)] {
        for scale in 1...2 {
            let mode = try parsed(["width":w, "height":h, "scale":scale])
            precondition(dimensions(mode.width, mode.height) && mode.width <= 3840 && mode.height <= 2160)
            precondition(mode.width >= 640 && mode.height >= 360 && mode.width % 2 == 0 && mode.height % 2 == 0)
            if w < Int.max && h < Int.max {
                precondition(abs(mode.width * h - mode.height * w) < 2 * max(w,h))
            }
        }
    }
    for key in ["width", "height", "scale"] {
        for bad: Any in [true, false, "2", NSNull(), 2.0, 0.5, -1, 0, UInt64.max] {
            try expectError(.invalid_request) { _ = try parsed([key: bad]) }
        }
    }
    try expectError(.invalid_request) { _ = try parsed(["scale":3]) }
    print("PASS default, partial, odd, portrait, HiDPI, bounded and malformed modes")
}

private final class TestDisplay: ExtensionDisplay {
    let displayID: CGDirectDisplayID = 33
    let mode: ExtensionMode
    let configuredRefreshRate = 60.0
    init(_ mode: ExtensionMode) { self.mode = mode }
    func activateMode() -> Bool { true }
}

@MainActor private final class ExtensionFixture: DesktopSystem {
    var creations = [ExtensionMode]()
    var fallback = false
    override var recording: Bool { true }
    override var locked: Bool { false }
    override func authorizeExtension() throws {}
    override func makeExtension(_ mode: ExtensionMode, fps: Int) -> ExtensionDisplay? {
        creations.append(mode)
        return TestDisplay(fallback ? ExtensionMode(width: mode.width, height: mode.height, scale: 1) : mode)
    }
    override func extensionActive(_ id: CGDirectDisplayID) -> Bool { id == extensionID }
    override func startExtension(_ capture: WindowCapture, display: ExtensionDisplay,
                                 beforeStart: () throws -> Void) async throws {
        try beforeStart()
    }
}

private func connection(local: Bool = false) -> (Client, Wire) {
    var pair = [Int32](repeating: -1, count: 2)
    precondition(socketpair(AF_UNIX, SOCK_STREAM, 0, &pair) == 0)
    var timeout = timeval(tv_sec: 2, tv_usec: 0)
    setsockopt(pair[1], SOL_SOCKET, SO_RCVTIMEO, &timeout, socklen_t(MemoryLayout.size(ofValue: timeout)))
    let client = Client(Wire(pair[0]), local: local)
    client.video = !local
    return (client, Wire(pair[1]))
}

@MainActor private func reject(_ error: NodeError, _ node: Node, _ client: Client, _ request: [String:Any]) async throws {
    do { try await node.handle(request, client) }
    catch let value as NodeError where value == error { return }
    preconditionFailure("accepted invalid request")
}

@MainActor private func checkNegotiation() async throws {
    let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
    defer { try? FileManager.default.removeItem(at: directory) }
    let system = ExtensionFixture(), peer = UUID()
    let node = try Node(directory, desktopSystem: system)
    defer { close(node.instanceLock) }
    let source = node.screenExtension
    for (index, fields): (Int, [String:Any]) in [
        [:], ["width":2561, "height":1601, "scale":2], ["scale":2]
    ].enumerated() {
        system.fallback = index == 2
        try source.offer(to: peer)
        let id = source.status(for: peer)["offer"] as! String
        var request: [String:Any] = ["type":"display.extension.attach", "offer":id, "peer_id":peer.uuidString,
                                     "receiver_id":UUID().uuidString.lowercased(), "attempt":1]
        request.merge(fields) { _,new in new }
        let (client, reader) = connection()
        for bad: [String:Any] in [["allow_input":true], ["extra":0], ["width":true], ["scale":2.0]] {
            try await reject(.invalid_request, node, client, request.merging(bad) { _,new in new })
        }
        try await node.handle(request, client)
        let first = try reader.read()!
        precondition(first["mode"] as? String == "extension" && first["session_id"] as? String == id)
        let window = (first["windows"] as! [[String:Any]])[0]
        let expected: ExtensionMode = index == 1 ? .init(width:2560, height:1600, scale:2) : .standard
        for (key, value) in expected.metadata {
            precondition(window[key] as? Int == value as? Int && source.status(for: peer)[key] as? Int == value as? Int)
        }
        precondition(window["input_enabled"] as? Bool == false)
        precondition(source.status(for: UUID())["width"] == nil)
        let (next, second) = connection()
        request["attempt"] = 2
        request["width"] = 1024
        request["height"] = 768
        request["scale"] = 1
        try await node.handle(request, next)
        source.disconnected(client)
        let reconnect = try second.read()!
        let resumed = (reconnect["windows"] as! [[String:Any]])[0]
        precondition((window as NSDictionary).isEqual(to: resumed))
        precondition(system.creations.count == index + 1 && source.status(for: peer)["state"] as? String == "active")
        source.stop()
    }
    precondition(system.creations.last?.scale == 2)
    print("PASS legacy and custom attach, actual 1x fallback, reconnect retains display and snapshot")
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
    _ = try await device!.waitForMode { true }
    precondition(active() == before.union([id]) && CGDisplayIsInMirrorSet(id) == 0)
    precondition(CGDisplayPixelsWide(id) == 1920 && CGDisplayPixelsHigh(id) == 1080)
    precondition(device!.mode == .standard && device!.logicalWidth == 1920 && device!.logicalHeight == 1080)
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
    device = ScreenExtension.makeDisplay(width: 2560, height: 1600, fps: 60, hiDPI: true)
    guard let second = device?.displayID else { throw NodeError.display_extension_unavailable }
    _ = try await device!.waitForMode { true }
    guard let mode = CGDisplayCopyDisplayMode(second) else { throw NodeError.display_extension_unavailable }
    precondition(mode.pixelWidth == 2560 && mode.pixelHeight == 1600)
    precondition(mode.width == Int(device!.logicalWidth) && mode.height == Int(device!.logicalHeight))
    print("PASS WindowServer custom display at \(device!.mode.scale)x")
    device = nil
    for _ in 0..<50 where active().contains(second) { try await Task.sleep(nanoseconds: 50_000_000) }
    precondition(active() == before)
}

// Exercise the real virtual-output capture without saving any pixels.
@MainActor private func checkCapture(mode: ExtensionMode? = nil) async throws {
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
    let expected = mode ?? .standard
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
                        object?["width"] as? Int == expected.width && object?["height"] as? Int == expected.height &&
                        object?["encoded_width"] as? Int == expected.width && object?["encoded_height"] as? Int == expected.height &&
                        object?["key_frame"] as? Bool == true && object?["frame_id"] as? Int == 1
                }
            }
        }
        return false
    }
    do { try await source.attach(peer: peer, id: id, client: client, mode: mode) }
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
            if CGPreflightScreenCaptureAccess() {
                try await checkCapture()
                try await checkCapture(mode: ExtensionMode(width:2560, height:1600, scale:2))
            }
            else { print("SKIP live ScreenCaptureKit test requires existing Screen Recording permission") }
        }
    }
    @MainActor static func main() async throws {
        try checkOffers()
        try checkReceiverContinuity()
        try checkModes()
        try await checkNegotiation()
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
