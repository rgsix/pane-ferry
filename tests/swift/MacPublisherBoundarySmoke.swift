import AppKit
import Darwin
@main struct MacPublisherBoundarySmoke {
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
            let value = entries[3].publicValue(icons: AppIconCache { _ in nil })
            precondition(value["app_id"] as? String == "Copy" && value["session_id"] as? String == "session")
            precondition(value["width"] as? Int == 334 && value["height"] as? Int == 220)
            precondition(value["minimized"] as? Bool == true)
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
            }
            let denied = try request(publisher, "node.shutdown")
            precondition(denied["type"] as? String == "error" && denied["code"] as? String == "invalid_request")
            let publicInfo = try request(publisher, "node.info")
            precondition(publicInfo["type"] as? String == "node.info")
            precondition(publicInfo["bundle_path"] == nil && publicInfo["pid"] == nil)
            let info = try request(manager, "node.info")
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
        sender.finish(); receiver.finish()
    }
    @MainActor static func main() async throws {
        catalogBoundaries()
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
        precondition(app.publicValue(icons: icons)["icon_png"] as? String == "icon1")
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
