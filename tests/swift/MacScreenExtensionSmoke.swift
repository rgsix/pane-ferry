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
    var sendFrame = false
    var isLocked = false, canControl = true, active = true
    var events = [CGEvent]()
    var rect = CGRect(x: -1280, y: 100, width: 1280, height: 800)
    override var mainDisplayID: CGDirectDisplayID { 42 }
    override var recording: Bool { true }
    override var locked: Bool { isLocked }
    override var trusted: Bool { canControl }
    override func post(_ event: CGEvent) { events.append(event) }
    override func bounds(_ id: CGDirectDisplayID) -> CGRect {
        id == mainDisplayID ? CGRect(x: 0, y: 0, width: 1920, height: 1080) : rect
    }
    override func authorizeExtension() throws {}
    override func makeExtension(_ mode: ExtensionMode, fps: Int) -> ExtensionDisplay? {
        creations.append(mode)
        return TestDisplay(fallback ? ExtensionMode(width: mode.width, height: mode.height, scale: 1) : mode)
    }
    override func extensionActive(_ id: CGDirectDisplayID) -> Bool { active && id == extensionID }
    override func startExtension(_ capture: WindowCapture, display: ExtensionDisplay,
                                 beforeStart: () throws -> Void) async throws {
        try beforeStart()
        guard sendFrame else { return }
        // Exercise the production encoder even on CI without recording access.
        var buffer: CVPixelBuffer?
        let mode = display.mode
        guard CVPixelBufferCreate(nil, mode.width, mode.height, kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
                                  [kCVPixelBufferIOSurfacePropertiesKey:[:]] as CFDictionary, &buffer) == kCVReturnSuccess,
              let buffer, CVPixelBufferLockBaseAddress(buffer, []) == kCVReturnSuccess else { throw NodeError.capture_failed }
        for plane in 0..<2 {
            let length = CVPixelBufferGetBytesPerRowOfPlane(buffer, plane) * CVPixelBufferGetHeightOfPlane(buffer, plane)
            memset(CVPixelBufferGetBaseAddressOfPlane(buffer, plane), plane == 0 ? 16 : 128, length)
        }
        CVPixelBufferUnlockBaseAddress(buffer, [])
        capture.enqueue(buffer, revision: 1)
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

@MainActor private func checkTouch() async throws {
    let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
    defer { try? FileManager.default.removeItem(at: directory) }
    let system = ExtensionFixture(), peer = UUID(), other = UUID()
    let node = try Node(directory, desktopSystem: system)
    defer { close(node.instanceLock) }
    let source = node.screenExtension
    let (local, replies) = connection(local: true), (remote, queries) = connection()
    let (client, stream) = connection()
    let invite: [String:Any] = ["type":"display.extension.offer", "peer_id":peer.uuidString]
    let enabled = invite.merging(["allow_input":true]) { _,new in new }
    func manage(_ request: [String:Any]) async throws -> [String:Any] {
        try await node.handle(request, local)
        return try replies.read()!
    }
    try await reject(.invalid_request, node, remote, enabled)
    for bad: Any in [0, 1, "true", NSNull(), 1.0] {
        try await reject(.invalid_request, node, local, invite.merging(["allow_input":bad]) { _,new in new })
    }
    system.canControl = false
    try await reject(.accessibility_required, node, local, enabled)
    let pending = try await manage(invite)
    precondition(pending["allow_input"] as? Bool == false)
    let id = pending["offer"] as! String
    func toggle(_ allow: Bool) -> [String:Any] {
        ["type":"display.extension.input", "peer_id":peer.uuidString, "offer":id, "allow_input":allow]
    }
    try await reject(.accessibility_required, node, local, toggle(true))
    try await reject(.invalid_request, node, remote, toggle(true))
    try await reject(.invalid_request, node, local, toggle(true).filter { $0.key != "allow_input" })
    try await reject(.invalid_request, node, local, toggle(true).merging(["allow_input":1]) { _,new in new })
    system.canControl = true
    try await reject(.session_expired, node, local, toggle(true).merging(["peer_id":other.uuidString]) { _,new in new })
    try await reject(.session_expired, node, local, toggle(true).merging(["offer":"old"]) { _,new in new })
    let repeated = try await manage(enabled)
    precondition(repeated["allow_input"] as? Bool == false)
    let on = try await manage(toggle(true))
    precondition(on["allow_input"] as? Bool == true && on["state"] as? String == "pending")
    for target in [peer, other] {
        try await node.handle(["type":"display.extension.query", "peer_id":target.uuidString], remote)
        let reply = try queries.read()!
        precondition(reply["allow_input"] as? Bool == (target == peer) && reply["state"] == nil)
    }
    _ = try await manage(toggle(false))
    let receiver = UUID().uuidString.lowercased()
    func attach(_ attempt: Int) -> [String:Any] {
        ["type":"display.extension.attach", "peer_id":peer.uuidString, "offer":id, "receiver_id":receiver,
         "attempt":attempt, "width":2560, "height":1600, "scale":2]
    }
    func pointer(_ button: Int, _ pressed: Bool, _ x: Int = 1280, _ y: Int = 800) -> [String:Any] {
        ["type":"input.pointer", "window_id":1, "x":x, "y":y, "button":button, "pressed":pressed]
    }
    try await node.handle(attach(1), client)
    let snapshot = try stream.read()!
    precondition((snapshot["windows"] as! [[String:Any]])[0]["input_enabled"] as? Bool == false)
    try await reject(.input_unsupported, node, client, pointer(1,true))
    try await reject(.invalid_request, node, client, toggle(true))
    func notification(_ allow: Bool, _ seq: Int) throws {
        let event = try stream.read()!
        precondition(event["type"] as? String == "display.extension.input" && event["allow_input"] as? Bool == allow)
        precondition(event["session_id"] as? String == id && event["seq"] as? Int == seq)
    }
    _ = try await manage(toggle(true))
    try notification(true, 2)
    _ = try await manage(toggle(true))
    let status = try await manage(["type":"display.extension.local", "peer_id":peer.uuidString])
    precondition(status["allow_input"] as? Bool == true && status["logical_width"] as? Int == 1280)
    for kind in ["input.key.logical","input.text.commit","clipboard.paste","clipboard.copy","clipboard.cut",
                 "clipboard.inline.copy","clipboard.inline.paste","window.focus","window.close.request","window.configure"] {
        try await reject(.invalid_request, node, client, ["type":kind, "window_id":1])
    }
    for bad: [String:Any] in [["window_id":2], ["window_id":true], ["x":true], ["y":1.0], ["pressed":1],
                              ["button":false], ["button":8], ["button":-1], ["copy_request_id":"forged"]] {
        try await reject(.invalid_request, node, client, pointer(1,true).merging(bad) { _,new in new })
    }
    system.isLocked = true
    try await reject(.desktop_locked, node, client, pointer(1,true))
    system.isLocked = false
    system.canControl = false
    try await reject(.accessibility_required, node, client, pointer(1,true))
    source.maintain()
    try notification(false, 3)
    system.canControl = true
    try await reject(.input_unsupported, node, client, pointer(1,true))
    _ = try await manage(toggle(true))
    try notification(true, 4)
    system.active = false
    try await reject(.input_unsupported, node, client, pointer(1,true))
    system.active = true
    let original = system.rect
    for unsafe in [CGRect.zero, CGRect.null, CGRect.infinite, CGRect(x:-1, y:0, width:10, height:10)] {
        system.rect = unsafe
        try await reject(.input_unsupported, node, client, pointer(1,true))
    }
    system.rect = original
    precondition(system.events.isEmpty)
    print("PASS local-only grants, default read-only, strict schema, lock, AX loss and overlapping display rejection")

    try await node.handle(pointer(0,false,Int.min,Int.min), client)
    precondition(system.events.last?.location == original.origin)
    for (button, drag) in [(1,CGEventType.leftMouseDragged),(2,.otherMouseDragged),(3,.rightMouseDragged)] {
        try await node.handle(pointer(button,true), client)
        precondition(system.events.last?.location == CGPoint(x:-640, y:500))
        try await node.handle(pointer(0,false,Int.max,Int.max), client)
        precondition(system.events.last?.type == drag && system.events.last?.location == CGPoint(x:-1,y:899))
        try await node.handle(pointer(button,false), client)
    }
    for button in 4...7 {
        let before = system.events.count
        try await node.handle(pointer(button,true,Int.max,Int.min), client)
        try await node.handle(pointer(button,false), client)
        let event = system.events.last!
        precondition(system.events.count == before + 1 && event.type == .scrollWheel)
        let axis: CGEventField = button <= 5 ? .scrollWheelEventDeltaAxis1 : .scrollWheelEventDeltaAxis2
        precondition(event.getIntegerValueField(axis) == (button % 2 == 0 ? 3 : -3))
        precondition(event.location == CGPoint(x:-1,y:100))
    }
    for button in 1...3 { try await node.handle(pointer(button,true), client) }
    precondition(system.events.allSatisfy { original.contains($0.location) && $0.flags.isEmpty })
    system.rect = CGRect(x: 0, y: -800, width: 1280, height: 800)
    _ = try await manage(toggle(false))
    try notification(false, 5)
    let released = system.events.suffix(3)
    precondition(Set(released.map { $0.type.rawValue }) == Set([CGEventType.leftMouseUp,.otherMouseUp,.rightMouseUp].map { $0.rawValue }))
    precondition(released.allSatisfy { system.rect.contains($0.location) })
    try await reject(.input_unsupported, node, client, pointer(1,true))
    _ = try await manage(toggle(true))
    try notification(true, 6)
    try await node.handle(pointer(3,true), client)
    let (next, readNext) = connection()
    try await node.handle(attach(2), next)
    precondition(system.events.last?.type == .rightMouseUp)
    try await reject(.input_unsupported, node, client, pointer(1,true))
    let second = try readNext.read()!
    precondition((second["windows"] as! [[String:Any]])[0]["input_enabled"] as? Bool == true)
    try await node.handle(pointer(1,true), next)
    source.disconnected(client)
    precondition(system.events.last?.type == .leftMouseDown)
    source.disconnected(next)
    precondition(system.events.last?.type == .leftMouseUp)
    let (last, lastReader) = connection()
    try await node.handle(attach(3), last)
    _ = try lastReader.read()
    try await node.handle(pointer(2,true), last)
    source.stop()
    precondition(system.events.last?.type == .otherMouseUp)
    precondition(source.status(for: peer)["allow_input"] as? Bool == false)
    print("PASS bounded move, clicks, drags and four scroll directions, balanced disable, replace, disconnect and stop")

    let fresh = try await manage(enabled)
    let freshID = fresh["offer"] as! String
    precondition(fresh["allow_input"] as? Bool == true && freshID != id)
    let (legacy, oldReader) = connection()
    try await node.handle(["type":"display.extension.attach","peer_id":peer.uuidString,"offer":freshID], legacy)
    _ = try oldReader.read()
    try source.setInput(peer: peer, id: freshID, allow: false)
    source.stop()
    let exit = try oldReader.read()!
    precondition(exit["type"] as? String == "session.exited" && exit["seq"] as? Int == 2)
    print("PASS legacy frame-only stream does not receive unexpected control messages")
}

// This probe owns the panel. Exercise real WindowServer layout without AX
// access to any other application or a screen recording permission prompt.
@MainActor private final class PanelSystem: DesktopSystem {
    override var trusted: Bool { true }
    override var recording: Bool { true }
}

@MainActor private final class PanelTarget: AdaptiveTarget {
    let panel: NSPanel
    let identity: WindowIdentity
    init(_ panel: NSPanel) {
        self.panel = panel
        identity = WindowIdentity(pid:getpid(), started:ProcessIdentity.read(getpid())!.identity.started,
                                  bundle_id:"test.panel", window_id:UInt32(panel.windowNumber))
    }
    func flipped(_ frame: CGRect) -> CGRect {
        CGRect(x:frame.minX, y:CGDisplayBounds(CGMainDisplayID()).height - frame.maxY,
               width:frame.width, height:frame.height)
    }
    func read() -> (frame: CGRect, fullscreen: Bool) { (flipped(panel.frame), false) }
    func apply(_ frame: CGRect, on screen: WindowScreen?) -> CGRect {
        panel.setFrame(flipped(frame), display:true)
        return read().frame
    }
}

// Use the production routing and event constructors with a local sink. This
// never posts to another process or needs an accessibility permission prompt.
@MainActor private func checkPanelInput(_ target: PanelTarget) async throws {
    let frame = target.read().frame, id = target.identity.window_id
    var events = [CGEvent](), focused = 0
    func route(_ kind: String, _ fields: [String:Any]) async throws {
        try await focusApplicationInput(kind, fields, mode:.isolated, alreadyActive:false,
            withinProcess:{ focused += 1 }, foreground:{ fatalError("activated during isolated input") })
    }
    for (type, button, down) in [(NSEvent.EventType.leftMouseDown, 1, true), (.leftMouseDragged, 0, false),
                                 (.leftMouseUp, 1, false), (.scrollWheel, 4, true)] {
        try await route("input.pointer", ["button":button, "pressed":down])
        let point = CGPoint(x:frame.width/2, y:frame.height/2)
        let event = type == .scrollWheel
            ? windowScrollEvent(windowID:id, frame:frame, location:point, flags:[], vertical:3, horizontal:0)
            : windowMouseEvent(type, windowID:id, frame:frame, location:point, flags:[],
                               button:.left, number:1, pressure:down ? 1 : 0)
        guard let event, NSEvent(cgEvent:event)?.windowNumber == Int(id) else { throw NodeError.input_unsupported }
        events.append(event)
    }
    for down in [true,false] {
        try await route("input.key.logical", ["key":"a", "pressed":down])
        events.append(CGEvent(keyboardEventSource:nil, virtualKey:try logicalKeyCode("a"), keyDown:down)!)
    }
    try await route("input.text.commit", ["text":"测试"])
    try sendTextEvents("测试") { events.append($0) }
    precondition(focused == 4 && events.map(\.type) == [
        .leftMouseDown, .leftMouseDragged, .leftMouseUp, .scrollWheel, .keyDown, .keyUp, .keyDown, .keyUp
    ])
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
    panel.orderOut(nil)
    let system = PanelSystem(), target = PanelTarget(panel)
    let dir = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
    try privateDirectory(dir)
    defer { try? FileManager.default.removeItem(at:dir) }
    let windows = try AdaptiveWindows(directory:dir, resolve:{ $0 == target.identity ? target : nil })
    let isolation = ConcurrentIsolation(directory:dir, system:system, windows:windows)
    try isolation.setEnabled(true)
    guard let physical = WindowScreen.screens().first(where:{ $0.physical }) else {
        throw NodeError.desktop_monitor_unavailable
    }
    let original = target.apply(CGRect(x:physical.visible.midX - 240, y:physical.visible.midY - 160,
                                       width:480, height:320), on:physical)
    var lastOutput: CGDirectDisplayID = 0
    for round in 1...3 {
        let session = "fixture-\(round)"
        try await isolation.move(session, identity:target.identity, title:"Panel", appName:"Fixture",
                                 ticket:isolation.generation, allowed:{ true })
        guard let isolatedID = system.isolationID else { throw NodeError.display_extension_unavailable }
        try isolation.resume(session)
        panel.orderFront(nil)
        precondition(CGDisplayBounds(isolatedID).contains(target.read().frame))
        guard let mode = CGDisplayCopyDisplayMode(isolatedID) else { throw NodeError.display_extension_unavailable }
        let scale = mode.pixelWidth / mode.width
        precondition([1,2].contains(scale) && mode.pixelHeight == mode.height * scale)
        let pixels = PublishedWindow.captureGeometry(target.read().frame, budget:pixelLimit, screens:WindowScreen.screens())
        precondition(pixels == (480 * scale, 320 * scale, scale))
        print("PASS isolation round \(round), \(mode.pixelWidth)x\(mode.pixelHeight) at \(scale)x, window \(pixels.width)x\(pixels.height)")
        let resized = try windows.configure(session, target:target, width:360 * scale, height:520 * scale, force:false,
                                            screen:{ isolation.resizeScreen(session, frame:$0) })
        precondition(resized == .active && target.read().frame.size == CGSize(width:360, height:520))
        let monitors = try system.monitors()
        precondition(!monitors.contains(where:{ $0.displayID == isolatedID || $0.displayID == id }))
        precondition(id != isolatedID && active() == before.union([id, isolatedID]))
        for (output, model) in [(id, UInt32(1)), (isolatedID, UInt32(2))] {
            precondition(CGDisplayVendorNumber(output) == 0x5046 && CGDisplayModelNumber(output) == model)
            precondition(CGDisplaySerialNumber(output) == model && !desktopDisplayAvailable(output))
        }
        try isolation.ensureControl(session, frame:target.read().frame)
        try await checkPanelInput(target)
        isolation.disconnect(session, grace:false)
        precondition(!isolation.busy)
        let ledger = try Data(contentsOf:dir.appendingPathComponent("mobile_window_restore.json"))
        let remaining = try JSONSerialization.jsonObject(with:ledger) as! [Any]
        precondition(remaining.isEmpty)
        lastOutput = isolatedID
        precondition(target.read().frame == original && system.isolationID == nil)
    }
    panel.orderOut(nil)
    panel.close()
    for _ in 0..<50 where active().contains(lastOutput) { try await Task.sleep(nanoseconds: 50_000_000) }
    precondition(active() == before.union([id]))
    print("PASS simultaneous output identities, desktop exclusion, three panel isolation, input, resize and detach cycles")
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

// The same assertions cover a synthetic frame and optional live capture.
@MainActor private func checkCapture(mode: ExtensionMode? = nil, synthetic: Bool = false) async throws {
    var sockets = [Int32](repeating: -1, count: 2)
    precondition(socketpair(AF_UNIX, SOCK_STREAM, 0, &sockets) == 0)
    let client = Client(Wire(sockets[0]), local: false), reader = sockets[1]
    client.video = true
    client.rate.configure(cap: 60, feedback: true)
    defer { close(reader) }
    let fixture = ExtensionFixture()
    fixture.sendFrame = true
    let source = ScreenExtension(system: synthetic ? fixture : nil), peer = UUID()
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
                    let window = (object?["windows"] as? [[String:Any]])?.first
                    snapshot = object?["mode"] as? String == "extension" &&
                        window?["width"] as? Int == expected.width && window?["height"] as? Int == expected.height &&
                        (!synthetic || window?["scale"] as? Int == expected.scale)
                } else if object?["type"] as? String == "frame" {
                    guard let text = object?["data"] as? String, let h264 = Data(base64Encoded: text),
                          h264.count > 5, h264.starts(with: [0,0,0,1]), h264[4] & 31 == 7, h264[5] == 66
                    else { return false }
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
    print("PASS \(synthetic ? "synthetic NV12" : "ScreenCaptureKit") \(expected.width)x\(expected.height) H.264 Baseline keyframe and disconnect")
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
    @MainActor static func boundaries() async throws {
        try checkOffers()
        try checkReceiverContinuity()
        try checkModes()
        try await checkNegotiation()
        try await checkTouch()
        try await checkCapture(mode: ExtensionMode(width:2560, height:1600, scale:2), synthetic: true)
    }
    @MainActor static func main() {
        // Enter AppKit from synchronous main. Nesting app.run() inside a
        // resumed main-queue task can starve the very probe it schedules.
        let env = ProcessInfo.processInfo.environment
        let live = env["PANEFERRY_TEST_VIRTUAL_DISPLAY"] == "1" || env["PANEFERRY_TEST_EXTENSION_CAPTURE"] == "1"
        Task { @MainActor in
            do { try await boundaries(); try await checks() }
            catch { fputs("Display smoke failed: \(error)\n", stderr); exit(1) }
            exit(0)
        }
        guard live else { dispatchMain() }
        let app = NSApplication.shared
        app.setActivationPolicy(.accessory)
        app.run()
    }
}
