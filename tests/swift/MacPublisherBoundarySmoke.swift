import AppKit
import Darwin

private final class IsolationDisplay: ExtensionDisplay {
    let displayID: UInt32 = 34
    let mode = ExtensionMode.standard
    let configuredRefreshRate = 60.0
    var ready = true
    func activateMode() -> Bool { ready }
}

@MainActor private final class DesktopFixture: DesktopSystem {
    var target: AdaptiveTarget?
    var omittedReads = 0
    override func resolveWindow(_ key: WindowIdentity) throws -> AdaptiveTarget? {
        if omittedReads > 0 { omittedReads -= 1; throw NodeError.window_unavailable }
        return target
    }
    weak var output: IsolationDisplay?
    var creations = 0, immediatelyReady = true
    var plugged: (() -> Void)?
    let physical = WindowScreen(bounds:CGRect(x:-1280, y:0, width:1280, height:900),
                                visible:CGRect(x:-1280, y:25, width:1280, height:875), scale:2, physical:true)
    var virtual = WindowScreen(bounds:CGRect(x:0, y:0, width:1920, height:1080),
                               visible:CGRect(x:0, y:25, width:1920, height:1055), scale:1, physical:false)
    override func makeIsolation() -> ExtensionDisplay? {
        creations += 1
        let new = IsolationDisplay()
        new.ready = immediatelyReady
        output = new
        plugged?()
        return new
    }
    override func isolationScreen(_ id: CGDirectDisplayID) -> WindowScreen? {
        id == output?.displayID && id == isolationID ? virtual : nil
    }
    override func recoveryScreen(_ frame: CGRect) -> WindowScreen? { physical }
    override func physicalScreen(_ frame: CGRect) -> WindowScreen? { WindowScreen.containing(frame, in:[physical, virtual]) }
    var canRecord = true, isLocked = false, canControl = true
    var inactive: Set<UInt32> = [6]
    var inventory = [
        DesktopMonitor(displayID: 17, name: "Right", width: 1920, height: 1080, primary: false),
        DesktopMonitor(displayID: 6, name: "Inactive", width: 800, height: 600, primary: false),
        DesktopMonitor(displayID: 42, name: "Main", width: 3840, height: 2160, primary: true),
        DesktopMonitor(displayID: 9, name: nil, width: 2560, height: 1440, primary: false),
        DesktopMonitor(displayID: 33, name: "Virtual", width: 1920, height: 1080, primary: false),
        DesktopMonitor(displayID: 34, name: "Isolation", width: 1920, height: 1080, primary: false)
    ]
    var events = [CGEvent]()
    var resolving: (() -> Void)?
    var virtualID: CGDirectDisplayID? = 33
    override var extensionID: CGDirectDisplayID? { virtualID }
    override var recording: Bool { canRecord }
    override var locked: Bool { isLocked }
    override var trusted: Bool { canControl }
    override func active(_ id: CGDirectDisplayID) -> Bool { !inactive.contains(id) }
    override func bounds(_ id: CGDirectDisplayID) -> CGRect {
        CGRect(x: -1280, y: 100, width: 1280, height: 720)
    }
    override func displays() throws -> [DesktopMonitor] { inventory }
    override func post(_ event: CGEvent) { events.append(event) }
    override func start(_ capture: WindowCapture, beforeStart: () throws -> Void) async throws {
        resolving?()
        try beforeStart()
    }
}

@MainActor private final class AdaptiveSession: PublishedSession {
    let id: String, appID = "editor", monitorID: String? = nil
    let launchMode: LaunchMode
    init(_ mode: LaunchMode = .desktop, id: String = "app") { launchMode = mode; self.id = id }
    var controller: UUID?
    func valid() -> Bool { true }
    func hasWindow(_ id: UInt32) -> Bool { id == 7 }
    func release() {}
}

@MainActor private final class AdaptiveFixture: AdaptiveTarget {
    var identity = WindowIdentity(pid: 123, started: 456, bundle_id: "org.fixture", window_id: 7)
    var frame = CGRect(x: -800, y: 300, width: 760, height: 480)
    var fullscreen = false, minWidth: CGFloat = 0, changes = 0, delayed = false
    var beforeApply: (() -> Void)?
    var afterApply: ((WindowScreen?) -> Void)?
    func read() throws -> (frame: CGRect, fullscreen: Bool) { (frame, fullscreen) }
    func apply(_ request: CGRect, on screen: WindowScreen?) throws -> CGRect {
        precondition(!fullscreen)
        beforeApply?()
        changes += 1
        if !delayed {
            frame = request
            frame.size.width = max(frame.width, minWidth)
            frame = screen?.bounded(frame) ?? frame
        }
        afterApply?(screen)
        return frame
    }
}

@MainActor private func adaptiveBoundaries() throws {
    let bounds = CGRect(x: -1280, y: 130, width: 1280, height: 720)
    let visible = CGRect(x: -1280, y: 155, width: 1280, height: 650)
    let retina = WindowScreen(bounds: bounds, visible: visible, scale: 2, physical: true)
    let normal = WindowScreen(bounds: bounds, visible: visible, scale: 1, physical: true)
    let virtual = WindowScreen(bounds: CGRect(x: 0, y: 0, width: 1920, height: 1080),
                               visible: bounds, scale: 1, physical: false)
    let target = AdaptiveFixture(), original = target.frame, key = target.identity
    precondition(WindowScreen.containing(original, in: [virtual, retina])?.density == 2)
    precondition(WindowScreen.containing(virtual.bounds, in: [virtual, retina]) == nil)
    let logical = CGRect(x:0, y:0, width:1680, height:1050)
    let isolated = WindowScreen(bounds:logical, visible:logical, scale:2, physical:false)
    precondition(WindowScreen.containing(logical, in:[normal, isolated]) == nil)
    precondition(PublishedWindow.captureGeometry(logical, budget:pixelLimit, screens:[normal, isolated]) == (3360,2100,2))
    precondition(PublishedWindow.captureGeometry(logical, budget:pixelLimit, screens:[retina, virtual]) == (1680,1050,1))
    let capped = PublishedWindow.captureGeometry(logical, budget:1_000_000, screens:[isolated])
    precondition(capped.width * capped.height <= 1_000_000 && capped.scale == 2)
    precondition(retina.fit(original, width: 900, height: 600).size == CGSize(width: 450, height: 300))
    precondition(normal.fit(original, width: 900, height: 600) == CGRect(x: -900, y: 205, width: 900, height: 600))
    precondition(retina.fit(original, width: 1, height: 1).size == CGSize(width: 320, height: 240))
    precondition(normal.fit(original, width: 3840, height: 2000) == visible)
    let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
    defer { try? FileManager.default.removeItem(at: directory) }
    try privateDirectory(directory)
    let path = directory.appendingPathComponent("mobile_window_restore.json")
    var clock: TimeInterval = 0
    func store() throws -> AdaptiveWindows {
        try AdaptiveWindows(directory: directory, now: { clock }, resolve: { _ in target })
    }
    var windows = try store()
    func resize(_ force: Bool = false) throws -> AdaptiveState {
        try windows.configure("app", target: target, width: 900, height: 600, force: force, screen: { _ in retina })
    }
    func check(_ state: AdaptiveState?, _ expected: AdaptiveState?, line: UInt = #line) { precondition(state == expected, "adaptive state", line: line) }
    target.fullscreen = true
    try check(resize(true), .fullscreen)
    precondition(target.changes == 0 && windows.ids("app").isEmpty)
    target.fullscreen = false
    target.minWidth = 570
    try check(resize(), .active)
    let mode = try FileManager.default.attributesOfItem(atPath: path.path)[.posixPermissions] as! NSNumber
    precondition(mode.intValue == 0o600 && target.frame.width == 570)
    let saved = try Data(contentsOf: path)
    clock += 1
    try check(windows.maintain("app", id: 7), nil)
    target.frame.origin.x += 13
    try check(windows.maintain("app", id: 7), .pausedLocal)
    try check(resize(), .pausedLocal)
    precondition(target.changes == 1)
    try check(resize(true), .active)
    target.frame.size.height += 20
    try check(resize(), .pausedLocal)
    let unchanged = try Data(contentsOf: path)
    precondition(saved == unchanged)
    try check(windows.restore("other", id: 7), nil)
    target.fullscreen = true
    try check(windows.restore("app", id: 7), .fullscreen)
    target.fullscreen = false
    target.minWidth = 1000
    do {
        _ = try windows.restore("app", id: 7)
        fatalError("cleared an unconfirmed restore")
    } catch NodeError.window_unavailable {}
    precondition(windows.ids("app") == [7])
    target.minWidth = 570
    try check(windows.restore("app", id: 7), .restored)
    try check(windows.restore("app", id: 7), nil)
    precondition(target.frame == original)
    target.delayed = true
    try check(resize(), .active)
    target.delayed = false
    target.frame.size = CGSize(width: 620, height: 300)
    clock += 0.15
    try check(windows.maintain("app", id: 7), nil)
    clock += 1
    try check(windows.maintain("app", id: 7), nil)
    windows.disconnect("app", grace: true)
    clock += 19
    windows.resume("app")
    clock += 5
    windows.expire()
    precondition(target.frame != original)
    windows.disconnect("app", grace: true)
    clock += 20
    windows.expire()
    precondition(target.frame == original)
    try check(resize(), .active)
    var pair = [Int32](repeating: -1, count: 2)
    precondition(socketpair(AF_UNIX, SOCK_STREAM, 0, &pair) == 0)
    let client = Client(Wire(pair[0]), local: false), reader = Wire(pair[1])
    let session = AdaptiveSession()
    client.adaptive = windows
    client.session = session
    session.controller = client.id
    client.adaptiveState(.active, id: 7, session: "app")
    client.adaptiveRequested = true
    client.adaptiveState(.pausedLocal, id: 7, session: "app")
    client.adaptiveState(.restored, id: 7, session: "app")
    let first = try reader.read()!, second = try reader.read()!
    precondition(first["state"] as? String == "paused_local" && first["session_id"] as? String == "app")
    precondition(first["seq"] as? Int == 1 && second["seq"] as? Int == 2)
    client.detach()
    precondition(!client.adaptiveRequested)
    precondition(target.frame == original)
    try check(resize(), .active)
    windows = try store()
    precondition(target.frame == original && windows.ids("").isEmpty)
    for mismatch in [
        WindowIdentity(pid: 124, started: 456, bundle_id: key.bundle_id, window_id: 7),
        WindowIdentity(pid: 123, started: 567, bundle_id: key.bundle_id, window_id: 7),
        WindowIdentity(pid: 123, started: 456, bundle_id: "org.other", window_id: 7),
        WindowIdentity(pid: 123, started: 456, bundle_id: key.bundle_id, window_id: 8)
    ] {
        target.identity = key
        target.frame = original
        try check(resize(), .active)
        target.identity = mismatch
        let before = target.changes
        windows = try store()
        precondition(before == target.changes && windows.ids("").isEmpty)
    }
    let cleaned = try JSONSerialization.jsonObject(with: Data(contentsOf: path)) as! [Any]
    precondition(cleaned.isEmpty)
    print("PASS: physical display scale, App constraints, fullscreen, takeover, grace and exact crash recovery")
}

@MainActor private func isolationBoundaries() async throws {
    let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
    defer { try? FileManager.default.removeItem(at:directory) }
    try privateDirectory(directory)
    let path = directory.appendingPathComponent("mobile_window_restore.json")
    let system = DesktopFixture(), target = AdaptiveFixture(), second = AdaptiveFixture()
    let original = target.frame, identity = target.identity
    second.identity = WindowIdentity(pid:321, started:654, bundle_id:"org.second", window_id:8)
    var clock: TimeInterval = 0
    func load() throws -> AdaptiveWindows {
        try AdaptiveWindows(directory:directory, now:{ clock }, recoveryScreen:system.recoveryScreen,
                            resolve:{ $0.window_id == 7 ? target : second })
    }
    var ledger = try load()
    func service() -> ConcurrentIsolation {
        ConcurrentIsolation(directory:directory, system:system, windows:ledger, now:{ clock })
    }
    var owner = service()
    precondition(!owner.enabled && !owner.offered && !owner.busy)
    guard ScreenExtension.available else { return }
    func move(_ session: String = "one", _ window: AdaptiveFixture? = nil) async throws {
        try await owner.move(session, identity:(window ?? target).identity, title:"Title", appName:"Editor",
                             ticket:owner.generation, allowed:{ true })
    }
    do { try await move(); fatalError("enabled without consent") } catch NodeError.launch_mode_unavailable {}
    try owner.setEnabled(true)
    owner = service()
    precondition(owner.offered && system.creations == 0)
    target.fullscreen = true
    do { try await move(); fatalError("moved native fullscreen") } catch NodeError.unsupported_fullscreen {}
    precondition(system.creations == 0 && target.changes == 0)
    target.fullscreen = false
    target.beforeApply = {
        let saved = try! Data(contentsOf:path)
        let first = (try! JSONSerialization.jsonObject(with:saved) as! [[String:Any]])[0]
        precondition(first["x"] as? CGFloat == original.minX && first["y"] as? CGFloat == original.minY)
        precondition(first["width"] as? CGFloat == original.width && first["height"] as? CGFloat == original.height)
        target.beforeApply = nil
    }
    try await move()
    try owner.resume("one")
    let baseline = target.frame
    precondition(system.virtual.visible.contains(baseline) && ledger.ids("one").isEmpty)
    func adapt() throws {
        let saved = try Data(contentsOf:path)
        let result = try ledger.configure("one", target:target, width:420, height:600, force:false,
                                          screen:{ owner.resizeScreen("one", frame:$0) })
        precondition(result == .active && system.virtual.visible.contains(target.frame))
        let data = try Data(contentsOf:path)
        precondition(!saved.isEmpty && data == saved)
    }
    try adapt()
    let restored = try ledger.restore("one", id:7)
    precondition(restored == .restored && target.frame == baseline && ledger.ids("one").isEmpty)
    try adapt()
    try await move("two", second)
    var info = [String:Any]()
    owner.addInfo(to:&info)
    precondition(info["isolated_window_count"] as? Int == 2 && system.creations == 1)
    let array = info["isolated_windows"] as! [[String:Any]]
    precondition(array[0]["window_id"] as? UInt32 == 7 && array[0]["app_name"] as? String == "Editor")
    owner.disconnect("two", grace:false)
    precondition(second.frame == original && system.output != nil)
    owner.disconnect("one", grace:true)
    clock += 19
    try owner.resume("one")
    clock += 21
    owner.maintain()
    precondition(owner.busy && system.output != nil)
    owner.disconnect("one", grace:true)
    clock += 20
    owner.maintain()
    precondition(!owner.busy && system.output == nil && target.frame == original)
    try await move()
    try adapt()
    let dragged = CGRect(x:-1120, y:70, width:470, height:580)
    target.frame = dragged
    var ended = [String]()
    owner.onEnd = { ended.append($0) }
    owner.maintain()
    ledger.releaseAll()
    precondition(ended == ["one"] && target.frame == dragged && system.output == nil)
    let cleared = try JSONSerialization.jsonObject(with:Data(contentsOf:path)) as! [Any]
    precondition(cleared.isEmpty)
    target.frame = original
    try await move()
    clock += 20 // prepared without a controller
    do { try owner.resume("one"); fatalError("resumed expired handoff") } catch NodeError.session_exited {}
    precondition(system.output == nil && target.frame == original)
    try await move()
    try adapt()
    target.delayed = true
    owner.reclaim()
    precondition(system.output == nil && target.frame != original && owner.enabled)
    target.delayed = false
    clock += 5
    ledger.expire()
    precondition(target.frame == original)
    try await move()
    try adapt()
    ledger = try load() // crash while both layers are active
    owner = service()
    precondition(target.frame == original && system.output == nil)
    try await move()
    target.identity = WindowIdentity(pid:identity.pid, started:777, bundle_id:identity.bundle_id, window_id:7)
    let previous = target.changes
    ledger = try load()
    owner = service()
    precondition(target.changes == previous)
    target.identity = identity
    target.frame = original
    try await move()
    system.isLocked = true
    owner.maintain()
    precondition(system.output == nil && target.frame == original)
    system.isLocked = false
    try await move()
    try owner.setEnabled(false)
    precondition(!service().offered && system.output == nil && target.frame == original)
    try owner.setEnabled(true)
    system.immediatelyReady = false
    let pending = Task { @MainActor in try await move() }
    for _ in 0..<50 where !owner.busy { try await Task.sleep(nanoseconds:1_000_000) }
    precondition(owner.busy)
    owner.reclaim()
    do { try await pending.value; fatalError("late display after reclaim") } catch NodeError.session_expired {}
    precondition(system.output == nil && !owner.busy && target.frame == original)
    print("PASS: isolation opt-in, fullscreen, multi-lease grace, local drag, crash, lock, reclaim and delayed hot plug")
}

@MainActor private func repeatedIsolation() async throws {
    guard ScreenExtension.available else { return }
    let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
    defer { try? FileManager.default.removeItem(at:directory) }
    let system = DesktopFixture(), target = AdaptiveFixture()
    system.target = target
    let node = try Node(directory, desktopSystem:system)
    defer { close(node.instanceLock) }
    node.publisher.sharing = true
    let owner = node.isolation, ledger = node.adaptive, original = target.frame
    try owner.setEnabled(true)
    var captureLag = 0
    func move(_ session: String) async throws {
        try await owner.move(session, identity:target.identity, title:"Terminal", appName:"Fixture",
                             ticket:owner.generation, confirmed:{ _ in
            if captureLag > 0 { captureLag -= 1; return false }
            return true
        }, allowed:{ true })
    }
    func emptyLedger() throws -> Bool {
        let data = try Data(contentsOf:directory.appendingPathComponent("mobile_window_restore.json"))
        return (try JSONSerialization.jsonObject(with:data) as! [Any]).isEmpty
    }
    for round in 1...4 {
        let session = "round-\(round)"
        // The first attach is exact. A later hot plug nudges the same window,
        // AX reports the old position twice and the app rounds to a cell grid.
        let offset: CGFloat = round == 1 ? 0 : 6
        system.plugged = { target.frame.origin.x += offset }
        var attempts = 0
        target.beforeApply = {
            attempts += 1
            target.delayed = round > 1 && attempts < 3
        }
        target.afterApply = { screen in
            if screen?.physical == true {
                target.frame.origin.x -= offset
                target.frame.size.height = original.height + (round % 2 == 0 ? 14 : 0)
            } else if !target.delayed && round > 1 {
                target.frame.origin.x = system.virtual.bounds.minX - 2
            }
        }
        try await move(session)
        precondition(attempts == (round == 1 ? 1 : 3))
        let app = AdaptiveSession(.isolated, id:session)
        var sockets = [Int32](repeating:-1, count:2)
        precondition(socketpair(AF_UNIX, SOCK_STREAM, 0, &sockets) == 0)
        defer { close(sockets[1]) }
        let client = Client(Wire(sockets[0]), local:false)
        node.publisher.register(app, request:"attach-\(round)", appID:app.appID)
        client.adaptive = ledger
        client.isolation = owner
        client.session = app
        app.controller = client.id
        try owner.resume(session)
        try owner.ensureControl(session, frame:target.frame)
        target.beforeApply = nil
        try await node.handle(["type":"session.detach"], client)
        let empty = try emptyLedger()
        precondition(client.session == nil && node.publisher.sessions.isEmpty)
        precondition(empty && !owner.busy && system.isolationID == nil && target.frame.minX == original.minX)
    }
    system.plugged = nil
    target.afterApply = nil
    target.frame = original
    system.omittedReads = 1
    captureLag = 2
    let writesBefore = target.changes
    try await move("lag")
    precondition(captureLag == 0 && target.changes == writesBefore + 1)
    owner.disconnect("lag", grace:false)
    try await move("deferred")
    target.delayed = true
    owner.disconnect("deferred", grace:false)
    let pending = try emptyLedger()
    precondition(!pending)
    target.delayed = false
    try await move("immediate-retry") // before the periodic 5 s recovery deadline
    try await Task.sleep(nanoseconds:100_000_000)
    try owner.ensureControl("immediate-retry", frame:target.frame)
    owner.disconnect("immediate-retry", grace:false)
    let cleared = try emptyLedger()
    precondition(cleared && target.frame == original)

    try await move("async-restore")
    target.delayed = true
    owner.disconnect("async-restore", grace:false)
    target.delayed = false
    for _ in 0..<40 where target.frame != original { try await Task.sleep(nanoseconds:5_000_000) }
    let settled = try emptyLedger()
    precondition(settled && target.frame == original)

    let full = system.virtual
    system.virtual = WindowScreen(bounds:full.bounds, visible:CGRect(x:0, y:25, width:640, height:400),
                                  scale:full.scale, physical:false)
    target.afterApply = { _ in
        target.frame.origin = original.origin // first write changed only the size
        target.afterApply = nil
    }
    try await move("resize-first")
    precondition(target.frame == system.virtual.visible)
    owner.disconnect("resize-first", grace:false)
    precondition(target.frame == original)
    system.virtual = full

    system.plugged = { target.frame.origin.x -= 25 }
    do { try await move("drag"); fatalError("overrode a local drag") }
    catch NodeError.window_unavailable {}
    precondition(!owner.busy && target.frame.minX == original.minX - 25)
    system.plugged = nil
    target.frame = original
    target.afterApply = { screen in
        if screen?.physical == false { target.frame.origin.x = -80 }
    }
    do { try await move("outside"); fatalError("accepted physical display overlap") }
    catch NodeError.window_unavailable {}
    precondition(!owner.busy && target.frame == original)
    target.afterApply = nil
    target.delayed = true
    let late = Task { @MainActor in try await move("revoked") }
    let writes = target.changes
    for _ in 0..<50 where target.changes == writes { try await Task.sleep(nanoseconds:1_000_000) }
    owner.reclaim()
    target.delayed = false
    do { try await late.value; fatalError("reacquired after reclaim") } catch NodeError.session_expired {}
    ledger.expire()
    let ended = try emptyLedger()
    precondition(ended && !owner.busy && target.frame == original && system.isolationID == nil)
    print("PASS: repeated detach, hot-plug drift, delayed AX placement, aligned restores, overlap and reclaim")
}

@MainActor private func isolatedInputBoundaries() async throws {
    var foreground = 0, internalFocus = 0
    let window = AXUIElementCreateSystemWide()
    func readOnlyFocus() {
        var writes = 0
        requestInProcessFocus(window, pid:getpid()) { element, attribute, value in
            writes += 1
            if writes == 1 {
                precondition(CFEqual(element,window) && attribute as String == kAXMainAttribute)
                precondition(CFEqual(value,kCFBooleanTrue))
                return .attributeUnsupported
            }
            var pid: pid_t = 0
            precondition(AXUIElementGetPid(element, &pid) == .success && pid == getpid())
            precondition(attribute as String == kAXFocusedWindowAttribute && CFEqual(value,window))
            return .cannotComplete
        }
        precondition(writes == 2)
        internalFocus += 1
    }
    func input(_ type: String, _ fields: [String:Any] = [:], mode: LaunchMode = .isolated) async throws {
        try await focusApplicationInput(type, fields, mode:mode, alreadyActive:false,
                                        withinProcess:readOnlyFocus, foreground:{ foreground += 1 })
    }
    for button in [1, 0, 2, 3, 4, 5, 6, 7] {
        for pressed in [true, false] { try await input("input.pointer", ["pressed":pressed, "button":button]) }
    }
    try await input("input.key.logical", ["pressed":true])
    try await input("input.key.logical", ["pressed":false])
    try await input("input.text.commit")
    for kind in ["clipboard.paste","clipboard.copy","clipboard.cut","clipboard.inline.paste","clipboard.inline.copy"] {
        try await input(kind)
    }
    try await input("window.focus")
    try await input("window.focus", ["activate":false])
    precondition(foreground == 0 && internalFocus == 16)
    try await input("window.focus", ["activate":true])
    try await input("input.text.commit")
    precondition(foreground == 1 && internalFocus == 17)
    try await input("input.text.commit", mode:.desktop)
    precondition(foreground == 2)
    print("PASS: PID-only ordinary input and clipboard routing, single explicit activation, unchanged desktop focus")
}

@MainActor private func isolationManagement() async throws {
    guard ScreenExtension.available else { return }
    let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
    defer { try? FileManager.default.removeItem(at:directory) }
    let system = DesktopFixture(), target = AdaptiveFixture(), original = target.frame
    system.target = target
    let node = try Node(directory, desktopSystem:system)
    defer { close(node.instanceLock) }
    func pair(local: Bool) -> (Client, Wire) {
        var sockets = [Int32](repeating:-1, count:2)
        precondition(socketpair(AF_UNIX, SOCK_STREAM, 0, &sockets) == 0)
        var timeout = timeval(tv_sec:2, tv_usec:0)
        setsockopt(sockets[1], SOL_SOCKET, SO_RCVTIMEO, &timeout, socklen_t(MemoryLayout.size(ofValue:timeout)))
        return (Client(Wire(sockets[0]), local:local), Wire(sockets[1]))
    }
    let (manager, replies) = pair(local:true)
    func manage(_ request: [String:Any]) async throws -> [String:Any] {
        try await node.handle(request, manager)
        return try replies.read()!
    }
    var counter = 0
    for action in ["reclaim", "disable", "sharing", "lock", "drag", "exit", "detach"] {
        node.publisher.sharing = true
        system.isLocked = false
        target.frame = original
        _ = try await manage(["type":"isolation.set","enabled":true])
        let app = AdaptiveSession(.isolated)
        let (client, reader) = pair(local:false)
        node.clients[client.id] = client
        counter += 1
        let requestID = "request-\(counter)"
        try await node.isolation.move(app.id, identity:target.identity, title:"Title", appName:"Editor",
                                      ticket:node.isolation.generation, allowed:{ true })
        node.publisher.register(app, request:requestID, appID:app.appID)
        try node.isolation.resume(app.id)
        client.adaptive = node.adaptive
        client.isolation = node.isolation
        app.controller = client.id
        client.session = app
        let info = try await manage(["type":"node.info"])
        precondition(info["isolated_window_count"] as? Int == 1)
        let list = try await manage(["type":"session.list"])["sessions"] as! [[String:Any]]
        precondition(list.count == 1 && list[0]["launch_mode"] as? String == "isolated")
        let replay = try node.publisher.priorSession(requestID, appID:app.appID, mode:.isolated, as:AdaptiveSession.self)
        precondition(replay === app)
        do {
            _ = try node.publisher.priorSession(requestID, appID:app.appID, as:AdaptiveSession.self)
            fatalError("same ID accepted with a different mode")
        } catch NodeError.request_id_conflict {}
        do { _ = try await manage(["type":"node.shutdown"]); fatalError("stopped busy node") }
        catch NodeError.session_controlled {}
        let dragged = CGRect(x:-1000, y:100, width:500, height:300)
        switch action {
        case "reclaim": _ = try await manage(["type":"isolation.reclaim"])
        case "disable": _ = try await manage(["type":"isolation.set","enabled":false])
        case "sharing": _ = try await manage(["type":"sharing.set","enabled":false])
        case "lock": system.isLocked = true; node.checkSessions()
        case "drag": target.frame = dragged; node.checkSessions()
        case "exit": node.applicationWillTerminate(Notification(name:NSApplication.willTerminateNotification))
        default: try await node.handle(["type":"session.detach"], client)
        }
        if action != "detach" {
            let event = try reader.read()!
            precondition(event["type"] as? String == "session.exited" && event["session_id"] as? String == app.id)
        }
        precondition(client.session == nil && node.publisher.sessions.isEmpty && system.output == nil)
        precondition(target.frame == (action == "drag" ? dragged : original))
        let after = try await manage(["type":"node.info"])
        precondition(after["isolated_window_count"] as? Int == 0 && after["isolation_enabled"] as? Bool == (action != "disable"))
        node.clients.removeValue(forKey:client.id)
    }
    print("PASS: management reclaim, disable, stop sharing, lock, takeover, termination and detach retire isolated sessions")
}

@main struct MacPublisherBoundarySmoke {
    static func desktopGeometry() {
        let main = CGRect(x: 0, y: 0, width: 1440, height: 900)
        let secondary = CGRect(x: -1280, y: 130, width: 1280, height: 720)
        let above = CGRect(x: 340, y: -1080, width: 1920, height: 1080)
        for bounds in [main, secondary, above] {
            func point(_ x: Int, _ y: Int) -> CGPoint {
                desktopScreenPoint(x: x, y: y, width: 2560, height: 1440, displayBounds: bounds)
            }
            precondition(point(0, 0) == bounds.origin && point(-1, -100) == bounds.origin)
            precondition(point(1280, 720) == CGPoint(x: bounds.midX, y: bounds.midY))
            precondition(point(2559, 1439) == CGPoint(x: bounds.maxX - 1, y: bounds.maxY - 1))
            precondition(point(Int.max, Int.min) == CGPoint(x: bounds.maxX - 1, y: bounds.minY))
        }
        for (w, h) in [(1920,1080), (3840,2160), (2160,3840), (8192,2048), (3455,2233)] {
            let canvas = DesktopMonitor(displayID: 1, name: "Display", width: w, height: h, primary: true).canvas
            precondition(dimensions(canvas.width, canvas.height))
            precondition(canvas.width % 2 == 0 && canvas.height % 2 == 0)
            precondition(abs(canvas.width * h - canvas.height * w) < 2 * max(w, h))
            if w == 1920 { precondition(canvas == (1920, 1080)) }
        }
        print("PASS: desktop pixel budget, even canvas and clamped multi-display coordinates")
    }

    @MainActor static func desktopBoundaries() async throws {
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: directory) }
        let system = DesktopFixture()
        let node = try Node(directory, desktopSystem: system)
        defer { close(node.instanceLock) }
        func pair() -> (Client, Wire) {
            var fds = [Int32](repeating: -1, count: 2)
            precondition(socketpair(AF_UNIX, SOCK_STREAM, 0, &fds) == 0)
            var timeout = timeval(tv_sec: 2, tv_usec: 0)
            setsockopt(fds[1], SOL_SOCKET, SO_RCVTIMEO, &timeout, socklen_t(MemoryLayout.size(ofValue: timeout)))
            return (Client(Wire(fds[0]), local: false), Wire(fds[1]))
        }
        let (client, reader) = pair(), (other, secondReader) = pair()
        node.clients = [client.id:client, other.id:other]
        defer { client.detach(); other.detach() }
        func reject(_ expected: NodeError, _ body: [String: Any], on connection: Client? = nil) async throws {
            do {
                try await node.handle(body, connection ?? client)
                fatalError("accepted \(body["type"]!)")
            } catch let error as NodeError { precondition(error == expected, "expected \(expected), got \(error)") }
        }
        func start(_ monitor: String, _ request: String) -> [String: Any] {
            ["type":"desktop.start", "monitor_id":monitor, "request_id":request]
        }
        let list = ["type":"desktop.list"], first = start("display-9", "first")
        try await reject(.sharing_disabled, list)
        try await reject(.sharing_disabled, first)
        node.publisher.sharing = true
        system.canRecord = false
        try await reject(.screen_recording_required, list)
        try await reject(.screen_recording_required, first)
        system.canRecord = true
        system.isLocked = true
        try await reject(.desktop_locked, list)
        try await reject(.desktop_locked, first)
        system.isLocked = false
        system.isolationID = 34
        let filtered = try system.monitors()
        precondition(filtered.map(\.id) == ["display-42", "display-9", "display-17"])
        precondition(filtered[0].primary && filtered[1].name == "显示器 9")
        precondition(system.active(33) && !system.eligible(33))
        try await node.handle(list, client)
        let directoryReply = try reader.read()!
        let entries = directoryReply["monitors"] as! [[String: Any]]
        precondition(directoryReply["type"] as? String == "desktop.list" && directoryReply["unavailable_reason"] is NSNull)
        precondition(entries.compactMap { $0["id"] as? String } == filtered.map(\.id))
        precondition(entries[0]["width"] as? Int == 3840 && entries[0]["height"] as? Int == 2160)
        for bad in ["", "../1", "x!", String(repeating: "x", count: 101)] {
            try await reject(.invalid_request, start(bad, "ok"))
            try await reject(.invalid_request, start("display-9", bad))
        }
        try await reject(.invalid_request, ["type":"desktop.list", "window_id":9])
        for bad: Any in [NSNull(), "true", 1, 0] {
            try await reject(.invalid_request, ["type":"window.list", "include_icons":bad])
            try await reject(.invalid_request, ["type":"window.focus", "window_id":9, "activate":bad])
            try await reject(.invalid_request, ["type":"window.attach", "request_id":"attach", "id":"window-1-2-3", "isolated":bad])
        }
        for bad: Any in [NSNull(), true, "auto", "unknown"] {
            try await reject(.invalid_request, ["type":"app.launch","backend":"native","app_id":"unknown","request_id":"launch","launch_mode":bad])
        }
        try await reject(.launch_mode_unavailable, ["type":"app.launch","backend":"native","app_id":"unknown",
                                                     "request_id":"launch","launch_mode":"isolated","attach":false])
        try await reject(.window_unavailable, ["type":"window.attach","id":"window-1-2-3","request_id":"existing","attach":false])
        try await reject(.invalid_request, ["type":"window.attach","id":"desktop-1","request_id":"existing","attach":false])
        try await reject(.invalid_request, ["type":"window.attach","id":"window-1-2-3","request_id":"existing","pid":1])
        try await reject(.invalid_request, first.merging(["command":"run"]) { $1 })
        for unavailable in ["display-0", "display-6", "display-33", "display-34", "display-999", "window-9"] {
            try await reject(.desktop_monitor_unavailable, start(unavailable, "missing"))
        }
        other.extensionOnly = true
        try await reject(.invalid_request, first, on: other)
        other.extensionOnly = false
        let video: [String: Any] = ["type":"video.enable", "codec":"h264", "feedback":true]
        try await node.handle(video, client)
        _ = try reader.read()
        try await node.handle(first, client)
        let started = try reader.read()!, id = started["session_id"] as! String
        precondition(started["type"] as? String == "session.started" && started["mode"] as? String == "desktop")
        precondition(started["monitor_id"] as? String == "display-9" && client.session == nil)
        for retry in [first, start("display-9", "second")] {
            try await node.handle(retry, client)
            let reply = try reader.read()!
            precondition(reply["session_id"] as? String == id && node.publisher.sessions.count == 1)
        }
        try await reject(.request_id_conflict, start("display-42", "first"))
        try await reject(.request_id_conflict, ["type":"app.launch", "app_id":"desktop-display-9",
                                               "request_id":"first", "backend":"native"])
        let resume = ["type":"session.resume", "session_id":id]
        system.resolving = { system.isLocked = true }
        try await reject(.desktop_locked, resume)
        precondition(client.session == nil && client.captures.isEmpty)
        system.isLocked = false
        system.resolving = { system.virtualID = 9 }
        try await reject(.session_exited, resume)
        precondition(client.session == nil && client.captures.isEmpty)
        system.virtualID = 33
        system.resolving = nil
        try await node.handle(resume, client)
        let snapshot = try reader.read()!, windows = snapshot["windows"] as! [[String: Any]]
        precondition(snapshot["type"] as? String == "session.snapshot" && snapshot["mode"] as? String == "desktop")
        precondition(windows.count == 1 && windows[0]["window_id"] as? UInt32 == 9)
        precondition(windows[0]["role"] as? String == "desktop" && windows[0]["surface_type"] as? String == "desktop")
        precondition(windows[0]["scale_mode"] as? String == "source" && windows[0]["visible"] as? Bool == true)
        try await node.handle(["type":"session.list"], client)
        let sessions = try reader.read()!["sessions"] as! [[String: Any]]
        precondition(sessions.count == 1 && sessions[0]["controlled"] as? Bool == true)
        precondition(sessions[0]["app_id"] as? String == "desktop-display-9" && sessions[0]["mode"] as? String == "desktop")
        precondition(sessions[0]["monitor_id"] as? String == "display-9" && sessions[0]["display"] as? Int == 0)
        try await node.handle(video, other)
        _ = try secondReader.read()
        try await reject(.session_controlled, resume, on: other)
        let frame = client.rate.sent()!
        try await node.handle(["type":"video.feedback", "frame_id":frame], client)
        precondition(!client.rate.acknowledgeDisplay(frame), "desktop feedback must reach the display pacer")
        node.checkSessions()
        precondition(!node.discovering && client.captures[9] != nil)
        print("PASS: desktop discovery, permissions, strict IDs, request replay, exclusive resume and feedback")

        let window: UInt32 = 9
        try await node.handle(["type":"window.focus", "window_id":window], client)
        try await reject(.input_unsupported, ["type":"window.focus", "window_id":window, "activate":true])
        try await reject(.input_unsupported, ["type":"window.configure", "window_id":window, "width":800, "height":600])
        try await reject(.input_unsupported, ["type":"window.restore"])
        let configure: [String:Any] = ["type":"window.configure", "window_id":window, "width":800, "height":600, "adaptive":true]
        try await reject(.input_unsupported, configure)
        for key in ["adaptive", "force", "unexpected"] {
            for bad: Any in [1 as Any, "true", NSNull()] {
                var invalid = configure
                invalid[key] = bad
                try await reject(.invalid_request, invalid)
            }
        }
        try await reject(.invalid_request, ["type":"window.restore", "window_id":NSNull()])
        try await reject(.invalid_request, ["type":"window.restore", "all":true])
        try await reject(.input_unsupported, ["type":"window.close.request", "window_id":window])
        try await reject(.window_unavailable, ["type":"window.focus", "window_id":UInt32(42)])
        let ctrl: [String: Any] = ["type":"input.key.logical", "window_id":window, "key":"Control_L", "pressed":true]
        system.canControl = false
        try await reject(.accessibility_required, ctrl)
        try await reject(.accessibility_required, ["type":"clipboard.paste", "window_id":window, "text":"ignored"])
        system.canControl = true
        precondition(system.events.isEmpty)
        let desktop = client.session as! PublishedDesktop
        for code: CGKeyCode in [9, 8, 7] {
            try desktop.shortcut(code)
            let pair = system.events.suffix(2)
            precondition(pair.map(\.type) == [.keyDown, .keyUp])
            precondition(pair.allSatisfy {
                $0.flags.contains(.maskCommand) && $0.getIntegerValueField(.keyboardEventKeycode) == Int64(code)
            })
        }
        try await reject(.invalid_request, ["type":"input.pointer", "window_id":window,
                                           "x":2560, "y":720, "button":1, "pressed":true])
        try await node.handle(ctrl, client)
        func pointer(_ button: Int, _ pressed: Bool) async throws {
            try await node.handle(["type":"input.pointer", "window_id":window, "x":1280, "y":720,
                                   "button":button, "pressed":pressed], client)
        }
        for (button, drag) in [(1, CGEventType.leftMouseDragged), (2, .otherMouseDragged), (3, .rightMouseDragged)] {
            try await pointer(button, true)
            try await pointer(0, false)
            let event = system.events.last!
            precondition(event.type == drag && event.flags.contains(.maskCommand))
            precondition(event.location == CGPoint(x: -640, y: 460))
            try await pointer(button, false)
        }
        for button in 4...7 {
            try await pointer(button, true)
            let event = system.events.last!
            precondition(event.type == .scrollWheel && event.location == CGPoint(x: -640, y: 460))
            let axis: CGEventField = button < 6 ? .scrollWheelEventDeltaAxis1 : .scrollWheelEventDeltaAxis2
            precondition(event.getIntegerValueField(axis) == (button.isMultiple(of: 2) ? 3 : -3))
        }
        let count = system.events.count
        try await node.handle(["type":"input.text.commit", "window_id":window, "text":String(repeating:"a", count:15) + "😀"], client)
        precondition(system.events.count == count + 4)
        try await pointer(1, true)
        try await node.handle(["type":"session.detach"], client)
        precondition(client.session == nil && client.captures.isEmpty && node.publisher.sessions[id]?.controller == nil)
        precondition(system.events.dropLast().last?.type == .leftMouseUp && !system.events.last!.flags.contains(.maskCommand))
        try await node.handle(resume, other)
        _ = try secondReader.read()
        system.inactive.insert(window)
        try await reject(.session_exited, ctrl, on: other)
        node.checkSessions()
        precondition(other.session == nil && other.captures.isEmpty && node.publisher.sessions[id] == nil)
        system.inactive.remove(window)
        try await reject(.session_exited, first)
        print("PASS: desktop-only input, fixed geometry, drag, scroll, UTF-16, detach, reconnect and unplug")

        system.inventory = (100...115).map {
            DesktopMonitor(displayID: UInt32($0), name: nil, width: 1920, height: 1080, primary: false)
        }
        for monitor in system.inventory { _ = try node.startDesktop(monitor.id, request: monitor.id) }
        let reused = try node.startDesktop("display-100", request: "at-limit")
        precondition(reused.displayID == 100 && node.publisher.sessions.count == 16)
        system.inventory.append(DesktopMonitor(displayID: 116, name: nil, width: 1024, height: 768, primary: true))
        try await reject(.session_limit, start("display-116", "new"))
        print("PASS: desktop session limit and reuse at capacity")
    }
    @MainActor static func catalogBoundaries() {
        func allowed(_ path: String, _ info: [String: Any] = [:], id: String = "test.example") -> Bool {
            isPublishableAppBundle(url: URL(fileURLWithPath: path, isDirectory: true), info: info, bundleID: id)
        }
        let appPath = "/Applications/Example.app"
        for path in [appPath, "/Users/test/Applications/Editor.APP", "/System/Applications/Calendar.app",
                     "/System/Applications/Utilities/Terminal.app"] {
            precondition(allowed(path), path)
        }
        for path in ["/Applications/Widget.appex", "/Applications/Service.xpc", "/Applications/Tool.framework",
                     "/Applications/Lark.app/Contents/Frameworks/Lark Helper.app",
                     "/Applications/WeChat.APP/Contents/PlugIns/Mini Program.app",
                     "/System/Library/CoreServices/CursorUIViewService.app",
                     "/Library/Application Support/Vendor/Agent.app"] {
            precondition(!allowed(path), path)
        }
        precondition(!allowed(appPath, id: "io.lanremoteapp.host.fixture"))
        precondition(!allowed(appPath, ["NSExtension": [String: Any]()]))
        for key in ["LSUIElement", "LSBackgroundOnly", "NSUIElement"] {
            for flag: Any in [true, NSNumber(value: 2), "1", "TrUe", " YES "] {
                precondition(!allowed(appPath, [key: flag]))
            }
            for flag: Any in [false, NSNumber(value: 0), "0", "false", "no"] {
                precondition(allowed(appPath, [key: flag]))
            }
        }
        func fixture(_ name: String, _ path: String, bundle: String = "example") -> PublishedApp {
            PublishedApp(id: name, name: name, url: URL(fileURLWithPath: path), bundleID: bundle)
        }
        let installed = fixture("Editor", appPath), copy = fixture("Copy", "/Volumes/Test/Example.app")
        let user = fixture("User", "/Users/test/Applications/Example.app")
        let other = fixture("Browser", "/Applications/Browser.app", bundle: "browser")
        func catalog(_ apps: [PublishedApp], running: Set<String> = []) -> Set<String> {
            Set(applicationCatalog(apps, runningPaths: running,
                userApplications: URL(fileURLWithPath: "/Users/test/Applications")).keys)
        }
        precondition(catalog([copy, user]) == ["User"])
        precondition(catalog([user, installed, other, copy]) == ["Editor", "Browser"])
        precondition(catalog([copy, other, installed, user]) == ["Editor", "Browser"])
        precondition(catalog([installed, user, copy], running: [copy.url.path]) == ["Copy"])

        func window(_ id: UInt32, _ app: PublishedApp, _ title: String, visible: Bool = true,
                    width: CGFloat = 800, height: CGFloat = 600, session: String? = "session", openable: Bool = true) -> WindowListEntry {
            WindowListEntry(id: "w-\(id)", windowID: id, app: app, title: title, isOnScreen: visible,
                size: CGSize(width: width, height: height), sessionID: session, controlled: false, openable: openable)
        }
        let list = [
            window(1, installed, "  \n"), window(2, installed, "", visible: false),
            window(3, installed, "Notes", visible: false), window(4, other, "", visible: false),
            window(5, other, "", width: 199), window(6, other, " ", height: 119),
            window(7, other, "\t", width: 200, height: 120), window(8, other, ""),
            window(9, user, "Z"), window(10, user, "A", width: 101, height: 60),
            window(11, copy, "Hidden", visible: false, width: 333.6, height: 220.4)
        ]
        precondition(filterDisplayableWindows(Array(list.prefix(6))).map(\.windowID) == [3])
        precondition(filterDisplayableWindows(Array(list.prefix(7))).map(\.windowID) == [7, 3])
        for order in [list, Array(list.reversed())] {
            let entries = filterDisplayableWindows(order)
            precondition(entries.map(\.windowID) == [8, 10, 9, 11, 3])
            let icons = AppIconCache { _ in nil }
            precondition(entries[0].publicValue(icons: icons)["focused"] as? Bool == false)
            precondition(entries[0].publicValue(icons: icons, focusedWindowID: 8)["focused"] as? Bool == true)
            precondition(entries[1].publicValue(icons: icons, focusedWindowID: 8)["focused"] as? Bool == false)
            let value = entries[3].publicValue(icons: icons, focusedWindowID: 11)
            precondition(value["app_id"] as? String == "Copy" && value["session_id"] as? String == "session")
            precondition(value["width"] as? Int == 334 && value["height"] as? Int == 220)
            precondition(value["minimized"] as? Bool == true)
            precondition(value["focused"] as? Bool == false)
        }
        // Off-screen unopenable splash windows and off-screen duplicates of on-screen
        // titles are dropped when they have no active session; real unique minimized
        // windows and active sessions are preserved.
        let dedup = [
            window(20, other, "Feed", visible: true, session: nil),
            window(21, other, "Feed", visible: false, session: nil),
            window(22, other, "Splash", visible: false, session: nil, openable: false),
            window(23, other, "Docked", visible: false, width: 400, height: 300, session: nil),
            window(24, other, "Docked", visible: false, width: 900, height: 600, session: nil),
            window(25, other, "Feed", visible: false, session: "active-session", openable: false)
        ]
        precondition(filterDisplayableWindows(dedup).map(\.windowID) == [20, 24, 25])
        // Stacked identical-frame windows (e.g. maximized browser windows) must match by
        // exact CGWindowID first and fall back to unique title when window ID is unavailable.
        let stacked = CGRect(x: 0, y: 38, width: 1470, height: 818)
        let byID = [
            AXWindowCandidate(windowID: 83, frame: stacked, title: "Same"),
            AXWindowCandidate(windowID: 205, frame: stacked, title: "Same")
        ]
        precondition(matchAXWindowIndex(candidates: byID, targetWindowID: 205, targetFrame: stacked, targetTitle: "Same") == 1)
        let byTitle = [
            AXWindowCandidate(windowID: nil, frame: stacked, title: "Tab A"),
            AXWindowCandidate(windowID: nil, frame: stacked, title: "Tab B")
        ]
        precondition(matchAXWindowIndex(candidates: byTitle, targetWindowID: 205, targetFrame: stacked, targetTitle: "Tab B") == 1)
        precondition(matchAXWindowIndex(candidates: byTitle, targetWindowID: 205, targetFrame: stacked, targetTitle: nil) == nil)
        print("PASS: app bundle filtering, duplicate selection, window visibility, order and metadata")
    }

    static func readRequest(_ json: String, count: Int = 1) throws -> [String: Any]? {
        var sockets = [Int32](repeating: 0, count: 2)
        precondition(socketpair(AF_UNIX, SOCK_STREAM, 0, &sockets) == 0)
        let wire = Wire(sockets[0]), peer = sockets[1]
        var noSignal: Int32 = 1
        setsockopt(peer, SOL_SOCKET, SO_NOSIGPIPE, &noSignal, socklen_t(MemoryLayout.size(ofValue: noSignal)))
        let data = Data((json + "\n").utf8)
        let finished = DispatchSemaphore(value: 0)
        DispatchQueue.global().async {
            defer { Darwin.close(peer); finished.signal() }
            data.withUnsafeBytes { bytes in
                var offset = 0
                while offset < bytes.count {
                    let count = Darwin.send(peer, bytes.baseAddress!.advanced(by: offset), bytes.count-offset, 0)
                    if count > 0 { offset += count }
                    else if count < 0 && errno == EINTR { continue }
                    else { break }
                }
            }
        }
        defer { wire.finish(); finished.wait() }
        var result: [String: Any]?
        for _ in 0..<count { result = try wire.read() }
        return result
    }
    @MainActor static func nodeManagementBoundaries() async throws {
        // Use short, isolated paths within Darwin's sockaddr_un limit.
        let directory = URL(fileURLWithPath: "/tmp/pf-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: directory) }
        var terminated = false
        let node = try Node(directory) { terminated = true }
        let remote = directory.appendingPathComponent("node.sock").path
        let local = directory.appendingPathComponent("management.sock").path
        try node.listen("node.sock", local: false)
        try node.listen("management.sock", local: true)
        let peer = UUID()
        try node.screenExtension.offer(to: peer, authorize: {})
        try await Task.detached {
            func request(_ wire: Wire, _ type: String, fields: [String: Any] = [:]) throws -> [String: Any] {
                var body = fields
                body["type"] = type
                body["version"] = 1
                var data = try JSONSerialization.data(withJSONObject: body)
                data.append(10)
                try FileHandle(fileDescriptor: wire.fd, closeOnDealloc: false).write(contentsOf: data)
                guard let response = try wire.read() else { fatalError("missing \(type) response") }
                return response
            }
            let publisher = Wire(try unixSocket(remote, listening: false))
            let manager = Wire(try unixSocket(local, listening: false))
            for wire in [publisher, manager] {
                let hello = try request(wire, "hello")
                precondition(hello["type"] as? String == "hello")
                let capabilities = Set(hello["capabilities"] as! [String])
                precondition(capabilities.isDisjoint(with:["app.launch_mode","window.concurrent.v1"]))
                precondition(capabilities.isSuperset(of: ["desktop.list", "desktop.start", "window.list", "window.list.lite.v1", "session.resume", "window.adaptive.v1"]))
                for capability in ["display.extension.source.v1", "display.extension.mode.v1", "display.extension.touch.v1"] {
                    precondition(capabilities.contains(capability) == ScreenExtension.available)
                }
            }
            let target = ["peer_id":peer.uuidString]
            let pending = try request(manager, "display.extension.local", fields: target)
            let id = pending["offer"] as! String
            precondition(pending["state"] as? String == "pending" && wireBoolean(pending["allow_input"]) == false)
            let grant: [String:Any] = ["peer_id":peer.uuidString, "offer":id, "allow_input":true]
            for wire in [publisher, manager] {
                let invalid = try request(wire, "display.extension.input",
                                          fields: wire === publisher ? grant : grant.merging(["allow_input":1]) { _,new in new })
                precondition(invalid["type"] as? String == "error" && invalid["code"] as? String == "invalid_request")
            }
            let query = try request(publisher, "display.extension.query", fields: target)
            precondition(query["offer"] as? String == id && query["state"] == nil && wireBoolean(query["allow_input"]) == false)
            print("PASS: extension hello, management-only grants and strict booleans over publisher sockets")
            let denied = try request(publisher, "node.shutdown")
            precondition(denied["type"] as? String == "error" && denied["code"] as? String == "invalid_request")
            let publicInfo = try request(publisher, "node.info")
            precondition(publicInfo["type"] as? String == "node.info")
            precondition(publicInfo["bundle_path"] == nil && publicInfo["pid"] == nil)
            for key in ["isolation_available","isolation_enabled","isolated_window_count","isolated_windows"] {
                precondition(publicInfo[key] == nil)
            }
            for (wire, kind, fields): (Wire, String, [String:Any]) in [
                (publisher,"isolation.set",["enabled":true]), (publisher,"isolation.reclaim",[:]),
                (manager,"isolation.set",["enabled":1]), (manager,"isolation.reclaim",["window_id":7])
            ] {
                let response = try request(wire, kind, fields:fields)
                precondition(response["code"] as? String == "invalid_request")
            }
            let info = try request(manager, "node.info")
            precondition(wireBoolean(info["isolation_available"]) == ScreenExtension.available)
            precondition(wireBoolean(info["isolation_enabled"]) == false && info["isolated_window_count"] as? Int == 0)
            if ScreenExtension.available {
                let updated = try request(manager, "isolation.set", fields:["enabled":true])
                precondition(wireBoolean(updated["isolation_enabled"]) == true)
                let fresh = Wire(try unixSocket(remote, listening:false))
                let hello = try request(fresh, "hello")
                let caps = Set(hello["capabilities"] as! [String])
                precondition(caps.isSuperset(of:["app.launch_mode","window.concurrent.v1"]))
                fresh.finish()
            }
            print("PASS: concurrent capabilities only after local opt-in, strict schemas and management privacy")
            precondition(info["bundle_path"] as? String == Bundle.main.bundleURL.resolvingSymlinksInPath().standardizedFileURL.path)
            precondition(info["pid"] as? Int == Int(getpid()))
            let malformed = try request(manager, "node.shutdown", fields: ["force": true])
            precondition(malformed["code"] as? String == "invalid_request")
            let stopping = try request(manager, "node.shutdown")
            precondition(stopping["type"] as? String == "node.stopping")
            let end = try manager.read(), disconnected = try publisher.read()
            precondition(end == nil && disconnected == nil)
        }.value
        precondition(terminated && node.screenExtension.status(for: peer)["state"] as? String == "idle")
        precondition(!FileManager.default.fileExists(atPath: remote) && !FileManager.default.fileExists(atPath: local))
        let lock = open(directory.appendingPathComponent(".service.lock").path, O_RDWR)
        defer { close(lock) }
        precondition(lock >= 0 && flock(lock, LOCK_EX | LOCK_NB) == 0)
        print("PASS: management-only node identity and shutdown, final reply, socket cleanup and lock release")
    }
    static func wireBoundaries() throws {
        let hello = try readRequest(#"{"type":"hello","version":1}"#)
        precondition(hello?["type"] as? String == "hello")
        let buffered = try readRequest(#"{"type":"hello","version":1}"# + "\n" + #"{"type":"next","version":1}"#, count: 2)
        precondition(buffered?["type"] as? String == "next", "each read must scan any buffered next request")
        for version in ["true", "1.5", "1.9", "-1", "2", #""1""#] {
            do {
                _ = try readRequest("{\"type\":\"hello\",\"version\":\(version)}")
                fatalError("invalid protocol version accepted: \(version)")
            } catch NodeError.invalid_request {}
        }
        let prefix = #"{"type":"clipboard.inline.paste","version":1,"padding":""#
        let suffix = #""}"#
        let maximum = prefix + String(repeating: "a", count: wireLimit - 1 - prefix.utf8.count - suffix.utf8.count) + suffix
        let maximumRequest = try readRequest(maximum)
        precondition(maximumRequest != nil)
        do {
            _ = try readRequest(prefix + String(repeating: "a", count: wireLimit) + suffix)
            fatalError("oversized clipboard request accepted")
        } catch NodeError.invalid_request {}
        var sockets=[Int32](repeating:0,count:2)
        precondition(socketpair(AF_UNIX,SOCK_STREAM,0,&sockets)==0)
        let blocked=Wire(sockets[0])
        let started=ProcessInfo.processInfo.systemUptime
        var large = blocked.prepareFrame(["type":"frame"], session: "test", payload: Data(repeating: 1, count: 2*1024*1024))!
        precondition(blocked.enqueue(&large))
        // The peer intentionally never reads; a second control send and finish
        // must not wait for the socket's three-second write timeout.
        precondition(blocked.send(["type":"window.destroyed","window_id":1]))
        blocked.finish()
        precondition(ProcessInfo.processInfo.systemUptime-started<1)
        Darwin.close(sockets[1])
        precondition(socketpair(AF_UNIX, SOCK_STREAM, 0, &sockets) == 0)
        let sender = Wire(sockets[0]), receiver = Wire(sockets[1])
        for invalid: [String: Any] in [
            ["type":"local.binary_frame.enable"], ["type":"local.binary_frame.enable","version":true],
            ["type":"local.binary_frame.enable","version":2], ["type":"local.binary_frame.enable","version":1,"seq":0],
            ["type":"local.binary_frame.enable","version":1,"session_id":"test"]
        ] {
            do { try sender.enableBinaryFrames(invalid); fatalError("invalid upgrade accepted") }
            catch NodeError.invalid_request {}
        }
        do {
            _ = try readRequest(#"{"type":"local.binary_frame.enable","version":2,"version":1}"#)
            fatalError("duplicate enable fields accepted")
        } catch NodeError.invalid_request {}
        precondition(!sender.usesBinaryFrames)
        let payload = Data([0, 10, 255, 0, 0x50, 0x46, 0x42])
        precondition(sender.prepareFrame(["type":"frame"], session:"test", payload:Data()) == nil)
        precondition(sender.prepareFrame(["type":"frame","data":"AA=="], session:"test", payload:payload) == nil)
        let sharedRate = VideoRateController()
        sharedRate.configure(cap: 60, feedback: true)
        DispatchQueue.concurrentPerform(iterations: 48) { i in
            if i.isMultiple(of: 2) {
                var frame = sender.prepareFrame(["type":"frame"], session: "test", payload: payload)!
                precondition(sender.enqueue(&frame, rate: sharedRate))
            } else {
                precondition(sender.send(["type":"window.metadata","seq":999], session: "test"))
            }
        }
        var frameCount = 0
        for expected in 1...48 {
            let message = try receiver.read()!
            precondition(message["seq"] as? Int == expected && message["session_id"] as? String == "test")
            if message["type"] as? String == "frame" {
                frameCount += 1
                precondition(message["frame_id"] as? Int == frameCount && message["data"] as? String == payload.base64EncodedString())
            }
        }
        precondition(frameCount == 24)
        print("PASS: strict binary enable and legacy JSON/Base64 until negotiated")
        for (frames, limit) in [(240, 0.040), (480, 0.050)] {
            precondition(OpusAudioEncoder.ageLimit(for: frames) == limit)
            let frame: [String: Any] = ["type":"audio.frame", "sequence":1, "timestamp_ms":0, "data":"AQID"]
            precondition(sender.sendAudio(frame, expiresAt: ProcessInfo.processInfo.systemUptime - 0.001))
            precondition(sender.sendAudio(["type":"audio.heartbeat"]))
            precondition(sender.sendAudio(frame, expiresAt: ProcessInfo.processInfo.systemUptime + 1))
            let control = try receiver.read(), fresh = try receiver.read()
            precondition(control?["type"] as? String == "audio.heartbeat" && control?["seq"] == nil)
            precondition(fresh?["type"] as? String == "audio.frame" && fresh?["sequence"] as? Int == 1)
        }
        print("PASS: expired audio skipped by the socket writer without disturbing control or video")
        sender.finish(); receiver.finish()
    }
    @MainActor static func main() async throws {
        try await MacSystemAudioSmoke.run()
        try adaptiveBoundaries()
        try await isolationBoundaries()
        try await repeatedIsolation()
        try await isolatedInputBoundaries()
        try await isolationManagement()
        catalogBoundaries()
        desktopGeometry()
        try await desktopBoundaries()
        try wireBoundaries()
        let identity=ProcessIdentity.read(getpid())!.identity
        precondition(identity.current && identity.descends(from:identity))
        let reused=ProcessIdentity(pid:identity.pid,started:identity.started+1,executable:identity.executable)
        precondition(!reused.current && !reused.descends(from:identity) && !identity.descends(from:reused), "PID reuse cannot inherit membership")
        precondition(!identity.belongs(to:URL(fileURLWithPath:"/unrelated.app"),root:reused))
        precondition(receivedApplication(URL(fileURLWithPath:"/Applications/Firefox.app"),"io.lanremoteapp.host.fixture"))
        precondition(receivedApplication(URL(fileURLWithPath:"/Users/test/Library/Application Support/io.lanremoteapp.launcher/WindowHosts/generation/Firefox.app"),"org.mozilla.firefox"))
        precondition(receivedApplication(URL(fileURLWithPath:"/System/Library/CoreServices/SecurityAgent.app"),"com.apple.SecurityAgent"))
        precondition(!receivedApplication(URL(fileURLWithPath:"/Applications/Safari.app"),"com.apple.Safari"))
        precondition(dimensions(2560,1664));precondition(identifier("window-42"))
        for value in ["", "../Safari", "a;id",String(repeating:"a",count:101)] { precondition(!identifier(value)) }
        for (w,h) in [(0,1),(4096,4096),(4097,1),(-1,100)] { precondition(!dimensions(w,h)) }
        let cache=FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at:cache) }
        let bundle = cache.appendingPathComponent("Fixture.app")
        try privateDirectory(bundle)
        var renders = 0
        let icons = AppIconCache { _ in renders += 1; return "icon\(renders)" }
        let app = PublishedApp(id: "fixture", name: "Fixture", url: bundle, bundleID: "test.fixture")
        let entry = WindowListEntry(id: "w-42", windowID: 42, app: app, title: "Fixture", isOnScreen: true,
                                    size: CGSize(width: 800, height: 600), sessionID: nil, controlled: false)
        let lite = entry.publicValue(icons: nil, focusedWindowID: 42)
        precondition(lite["icon_png"] is NSNull && lite["focused"] as? Bool == true && renders == 0)
        precondition(entry.publicValue(icons: icons)["icon_png"] as? String == "icon1")
        precondition(app.publicValue(icons: icons)["icon_png"] as? String == "icon1")
        precondition(app.publicValue(icons:icons)["launch_modes"] == nil)
        precondition(app.publicValue(icons:icons, concurrent:true)["launch_modes"] as? [String] == ["desktop", "isolated"])
        precondition(icons.png(for: bundle) == "icon1" && renders == 1)
        try FileManager.default.setAttributes([.modificationDate: Date(timeIntervalSince1970: 10)], ofItemAtPath: bundle.path)
        precondition(icons.png(for: bundle) == "icon2" && renders == 2)
        print("PASS: ordered concurrent video/control messages and icon cache invalidation")
        let pinned=UUID().uuidString, expired=UUID().uuidString
        for id in [pinned,expired] {
            try privateDirectory(cache.appendingPathComponent(id))
            try Data([1]).write(to:cache.appendingPathComponent(id).appendingPathComponent("file"))
        }
        try prepareClipboardCache(cache,incoming:1,protecting:[pinned],now:Date().addingTimeInterval(8*86400))
        precondition(FileManager.default.fileExists(atPath:cache.appendingPathComponent(pinned).path))
        precondition(!FileManager.default.fileExists(atPath:cache.appendingPathComponent(expired).path))
        var data=Data([137,80,78,71,13,10,26,10,0,0,0,13,73,72,68,82,0,0,0,10,0,0,0,10])
        try checkPNG(data);data[16]=127
        do {try checkPNG(data);fatalError("oversized image accepted")} catch NodeError.clipboard_invalid {}
        let frame=CGRect(x:-800,y:180,width:800,height:592),point=CGPoint(x:104,y:70)
        let event=windowMouseEvent(.leftMouseDown,windowID:42,frame:frame,location:point,flags:.maskShift,button:.left,number:17,pressure:1)!
        let native=NSEvent(cgEvent:event)!
        typealias GetWindowLocation=@convention(c)(CGEvent)->CGPoint
        let getLocation=unsafeBitCast(dlsym(UnsafeMutableRawPointer(bitPattern:-2),"CGEventGetWindowLocation")!,to:GetWindowLocation.self)
        precondition(native.windowNumber==42 && event.location==CGPoint(x:-696,y:250) && getLocation(event)==point)
        precondition(native.modifierFlags.contains(.shift) && native.eventNumber==17)
        var clicks=MouseClickSequence()
        for index in 1...3 {
            let down=clicks.event(button:1,pressed:true,point:.zero,now:Double(index)*0.1,interval:0.5)!
            let up=clicks.event(button:1,pressed:false,point:.zero,now:Double(index)*0.1+0.01,interval:0.5)!
            precondition(down.number==up.number && down.count==index && up.count==index)
        }
        precondition(clicks.event(button:1,pressed:false,point:.zero,now:1,interval:0.5)==nil)
        precondition(clicks.event(button:1,pressed:true,point:CGPoint(x:50,y:0),now:0.4,interval:0.5)!.count==1)
        let double=windowMouseEvent(.leftMouseDown,windowID:42,frame:frame,location:point,flags:[],button:.left,number:18,pressure:1,clickCount:2)!
        precondition(NSEvent(cgEvent:double)!.clickCount==2)
        let scrollEvent=windowScrollEvent(windowID:42,frame:frame,location:point,flags:[],vertical:3,horizontal:0)!
        let scroll=NSEvent(cgEvent:scrollEvent)!
        precondition(scroll.windowNumber==42 && scroll.scrollingDeltaY==3 && getLocation(scrollEvent)==point)
        let rate=VideoRateController()
        rate.configure(cap:90,feedback:true,now:0)
        precondition(rate.maximum()==90 && rate.desiredFPS(now:0)==90)
        let firstFrame=rate.sent(now:0.1)!
        precondition(!rate.acknowledge(firstFrame,now:0.15).changed)
        let slowFrame=rate.sent(now:0.2)!
        precondition(!rate.acknowledge(slowFrame,now:0.5).changed)
        let slowerFrame=rate.sent(now:0.55)!
        precondition(rate.acknowledge(slowerFrame,now:0.9).changed && rate.desiredFPS(now:0.9)==67)
        _=rate.sent(now:1.0)
        precondition(rate.desiredFPS(now:2.1)==33, "feedback stall must reduce capture rate")
        rate.configure(cap:60,feedback:false,now:3)
        precondition(rate.sent(now:3.1)==nil && rate.desiredFPS(now:3.1)==60)
        precondition(abs(rate.windowSchedule(since:3.1,now:3.1) - 1.0/60) < 1e-9)
        checkWindowPacing()
        // 120 Hz capture should tolerate a skipped source refresh and late
        // wakeups without accumulating drift or sending duplicate frames.
        var slot = rate.displaySchedule(since: 0, now: 3.2, sourceFPS: 120)
        precondition(slot.delay == 0 && slot.anchor == 3.2)
        for index in 1...30 {
            let deadline = 3.2 + Double(index) / 60
            let early = rate.displaySchedule(since: slot.anchor, now: deadline - 0.005, sourceFPS: 120)
            precondition(abs(early.delay - 0.005) < 1e-9)
            slot = rate.displaySchedule(since: slot.anchor, now: deadline + 0.003, sourceFPS: 120)
            precondition(slot.delay == 0 && abs(slot.anchor - deadline) < 1e-9)
        }
        let resumed = rate.displaySchedule(since: slot.anchor, now: 3.95, sourceFPS: 120)
        precondition(resumed.delay == 0 && resumed.anchor == 3.95)
        precondition(rate.displaySchedule(since: resumed.anchor, now: 3.96, sourceFPS: 120).delay > 0)
        rate.configure(cap:60,feedback:true,now:4)
        let afterIdle = rate.sent(now:25)!
        precondition(rate.desiredFPS(now:25.02)==60, "idle desktop must not trigger a stall")
        precondition(!rate.acknowledge(afterIdle,now:25.03).changed)
        let outstanding = (0..<5).map { rate.sent(now:25.1+Double($0)/60)! }
        precondition(rate.displaySchedule(since:25.18,now:25.19,sourceFPS:60).delay == 0,
                     "a native refresh arriving early must not arm another 60 Hz timer")
        precondition(rate.displaySchedule(since:25.18,now:25.19,sourceFPS:120).delay > 0)
        precondition(rate.displaySchedule(since:25.18,now:25.19).delay > 0)
        precondition(rate.displaySchedule(since:25.17,now:25.19).delay == 0)
        let growing = rate.displaySchedule(since:25.28,now:25.30).delay
        precondition(growing > 0 && growing < 0.04)
        precondition(rate.displaySchedule(since:25.28,now:25.30,sourceFPS:60).delay == growing,
                     "native refresh still backs off for real receiver pressure")
        precondition(rate.displaySchedule(since:25.28,now:25.30,sourceFPS:120).delay == growing)
        precondition(!rate.acknowledgeDisplay(outstanding.last!+1,now:25.31))
        precondition(rate.displaySchedule(since:25.40,now:25.42).delay > 0.04, "unknown frames cannot retire work")
        precondition(rate.acknowledgeDisplay(outstanding.last!,now:25.421))
        precondition(rate.displaySchedule(since:25.40,now:25.421).delay==0, "painted frame clears older work")
        precondition(!rate.acknowledgeDisplay(outstanding.first!,now:25.43))
        for latency in [0.083, 0.084, 0.085, 0.100] {
            rate.configure(cap:60,feedback:true,now:0)
            var arrivals: [(time: Double, id: UInt64)] = []
            for index in 0..<240 {
                let now = 1 + Double(index) / 60
                while let first = arrivals.first, first.time <= now {
                    precondition(rate.acknowledgeDisplay(first.id, now:first.time))
                    arrivals.removeFirst()
                }
                precondition(rate.displaySchedule(since:now - 1.0/60,now:now).delay==0,
                             "constant paint latency must not cause a 15 Hz pause")
                arrivals.append((now + latency, rate.sent(now:now)!))
            }
            precondition(rate.desiredFPS(now:5)==60)
        }
        precondition(rate.desiredFPS(now:6.1)==30, "missing display feedback must still back off")
        precondition(rate.displaySchedule(since:6.1,now:6.12,sourceFPS:60).delay > 0)
        precondition(rate.displaySchedule(since:6.1,now:6.12,sourceFPS:120).delay > 0)
        for step in 0..<4 {
            let now = 6.7 + Double(step) * 0.04
            precondition(rate.acknowledgeDisplay(rate.sent(now:now)!, now:now+0.02))
        }
        precondition(rate.desiredFPS(now:6.9)==35, "fresh display feedback must allow recovery")
        print("PASS: display pacing, feedback after idle and stale IDs")
        print("PASS: Mac publisher exclusion, identifiers, frame and image budgets")
        try await nodeManagementBoundaries()
    }

    static func checkWindowPacing() {
        let rate = VideoRateController()
        rate.configure(cap: 60, feedback: true, now: 0)
        precondition(rate.windowSchedule(since: 0, now: 1) == 0)
        let frames = (0..<3).map { rate.sent(now: 1 + Double($0) / 60)! }
        let wait = rate.windowSchedule(since: 1.035, now: 1.055)
        precondition(wait > 0 && wait < 0.02, "three outstanding frames must slow the next encode")
        precondition(!rate.acknowledge(frames.last! + 1, now: 1.055).accepted)
        precondition(rate.windowSchedule(since: 1.035, now: 1.055) == wait)
        let feedback = rate.acknowledge(frames.last!, now: 1.055)
        precondition(feedback.accepted && !feedback.changed)
        precondition(rate.windowSchedule(since: 1.035, now: 1.055) == 0)
        precondition(!rate.acknowledge(frames.first!, now: 1.056).accepted)
        _ = rate.sent(now: 2)
        let overdue = rate.windowSchedule(since: 2.15, now: 2.17)
        precondition(overdue > 0 && overdue < 0.23)
        precondition(rate.windowSchedule(since: 2.15, now: 2.171 + overdue) == 0,
                     "a timer must not keep moving its own deadline")
        precondition(rate.windowSchedule(since: 2.5, now: 2.5) == 0.25)
        precondition(rate.windowSchedule(since: 2.5, now: 2.75) == 0)
        precondition(rate.windowSchedule(since: 3, now: 3.1) == 0 && rate.desiredFPS(now: 3.1) == 30)
        rate.configure(cap: 2, feedback: true, now: 4)
        for _ in 0..<4 { _ = rate.sent(now: 4) }
        precondition(rate.windowSchedule(since: 4, now: 4) == 0.5, "respect caps below 4 fps")
        print("PASS: window pacing, cumulative feedback, bounded deadlines and stall recovery")
    }
}
