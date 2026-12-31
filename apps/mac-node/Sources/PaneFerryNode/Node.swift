import AppKit
import ScreenCaptureKit
import Darwin

private func validVideoRate(_ value: Any?) -> Int? {
    guard let number=value as? NSNumber,CFGetTypeID(number) != CFBooleanGetTypeID(),
          let rate=Int(number.stringValue),(1...90).contains(rate) else { return nil }
    return rate
}
private func validFrameID(_ value: Any?) -> UInt64? {
    guard let number=value as? NSNumber,CFGetTypeID(number) != CFBooleanGetTypeID(),
          let id=UInt64(number.stringValue),id>0 else { return nil }
    return id
}
func wireBoolean(_ value: Any?) -> Bool? {
    guard let number=value as? NSNumber,CFGetTypeID(number) == CFBooleanGetTypeID() else { return nil }
    return number.boolValue
}

private func wireUInt32(_ value: Any?) -> UInt32? {
    guard let number = value as? NSNumber, CFGetTypeID(number) != CFBooleanGetTypeID() else { return nil }
    return UInt32(number.stringValue)
}

// Pointer events already carry an exact receiving-window header, including
// during drags. Avoid AX round trips on each motion and button release.
@MainActor func focusApplicationInput(_ type: String, _ request: [String:Any], mode: LaunchMode,
                                     alreadyActive: Bool, withinProcess: () throws -> Void,
                                     foreground: () async throws -> Void) async throws {
    let button = request["button"] as? Int ?? 0
    let pressed = wireBoolean(request["pressed"]) == true
    let pointerDown = type == "input.pointer" && pressed && button != 0
    let needsFocus = type == "window.focus" || type.hasPrefix("clipboard.") ||
        (type == "input.key.logical" && pressed) || type == "input.text.commit"
    if mode == .isolated {
        if type == "window.focus" && wireBoolean(request["activate"]) == true {
            try await foreground()
        } else if needsFocus || pointerDown {
            try withinProcess()
        }
    } else if needsFocus || (pointerDown && (!(4...7).contains(button) || !alreadyActive)) {
        try await foreground()
    }
}

final class Client {
    let id=UUID(),wire:Wire,local:Bool
    let rate=VideoRateController()
    var audio: AudioBroadcast?
    var extensionOnly = false
    var adaptiveRequested = false
    weak var adaptive: AdaptiveWindows?
    weak var isolation: ConcurrentIsolation?
    @MainActor func adaptiveState(_ state: AdaptiveState, id: UInt32, session: String) {
        guard adaptiveRequested, self.session?.id == session, self.session?.controller == self.id else { return }
        wire.send(["type":"window.adaptive.state", "window_id":id, "state":state.rawValue], session:session)
    }
    var session:PublishedSession?,captures=[UInt32:WindowCapture](),video=false,attaching=false
    init(_ wire:Wire,local:Bool) { self.wire=wire;self.local=local }
    @MainActor func detach(grace: Bool = false) {
        for capture in captures.values { capture.stop() }
        captures.removeAll()
        if let session, session.controller == id {
            session.release()
            session.controller = nil
            adaptive?.disconnect(session.id, grace:grace)
            isolation?.disconnect(session.id, grace:grace)
        }
        adaptiveRequested = false
        session = nil
    }
}
@MainActor final class Node: NSObject, NSApplicationDelegate {
    let publisher:Publisher
    let adaptive: AdaptiveWindows
    let isolation: ConcurrentIsolation
    private let icons = AppIconCache()
    let desktopSystem: DesktopSystem
    let screenExtension: ScreenExtension
    let systemAudio: SystemAudio
    let instanceLock:Int32
    private var listeners = [String: Int32]()
    private var stopping = false
    private let terminate: @MainActor () -> Void
    var clients=[UUID:Client](),timer:Timer?,discovering=false
    init(_ directory: URL, desktopSystem: DesktopSystem? = nil, systemAudio: SystemAudio? = nil,
         terminate: @escaping @MainActor () -> Void = {
        // AppKit may not complete termination in a headless login session.
        DispatchQueue.global().asyncAfter(deadline: .now() + .milliseconds(300)) { _exit(0) }
        NSApplication.shared.terminate(nil)
    }) throws {
        self.terminate = terminate
        self.desktopSystem = desktopSystem ?? DesktopSystem()
        self.screenExtension = ScreenExtension(system: self.desktopSystem)
        try privateDirectory(directory)
        instanceLock=open(directory.appendingPathComponent(".service.lock").path,O_RDWR|O_CREAT|O_NOFOLLOW,0o600)
        guard instanceLock>=0,flock(instanceLock,LOCK_EX|LOCK_NB)==0 else { throw NodeError.invalid_request }
        self.systemAudio = systemAudio ?? SystemAudio(directory: directory)
        publisher=try Publisher(directory:directory)
        adaptive = try AdaptiveWindows(directory:directory, recoveryScreen:self.desktopSystem.recoveryScreen,
                                       resolve:self.desktopSystem.resolveWindow)
        isolation = ConcurrentIsolation(directory:directory, system:self.desktopSystem, windows:adaptive)
        super.init()
        isolation.onEnd = { [weak self] id in
            guard let self, let session = self.publisher.sessions[id] else { return }
            self.publisher.retire(id)
            guard let owner = session.controller, let client = self.clients[owner], client.session === session else { return }
            client.detach()
            client.wire.send(["type":"session.exited"], session:id)
            client.wire.flushAndFinish()
        }
    }
    func applicationWillTerminate(_ notification: Notification) {
        systemAudio.stop()
        releaseWindows()
    }
    func releaseWindows() {
        isolation.reclaim()
        adaptive.releaseAll()
    }
    private var capabilities: [String] {
        var values = ["local.binary_frame.v1","native.h264","video.keyframe","video.qos","node.info","platform.macos",
                      "audio.system.opus.v1","audio.takeover.v1","audio.low_latency.v1",
                      "input.key.logical","input.text.commit","clipboard.inline","session.resume","session.list",
                      "app.discovery","window.list","window.list.lite.v1","window.adaptive.v1","desktop.list","desktop.start"]
        if ScreenExtension.available {
            values += ["display.extension.source.v1", "display.extension.feedback.v1", "display.extension.resume.v1",
                       "display.extension.mode.v1", "display.extension.touch.v1"]
        }
        if isolation.offered { values += ["app.launch_mode", "window.concurrent.v1"] }
        return values
    }
    func applicationDidFinishLaunching(_ notification:Notification) {
        do { try listen("node.sock",local:false);try listen("management.sock",local:true) }
        catch { fputs("窗渡 PaneFerry: local service already running or unavailable\n",stderr);NSApplication.shared.terminate(nil);return }
        timer=Timer.scheduledTimer(withTimeInterval:0.5,repeats:true){ [weak self] _ in
            MainActor.assumeIsolated { self?.checkSessions() }
        }
    }
    func listen(_ name:String,local:Bool) throws {
        let path=publisher.directory.appendingPathComponent(name).path
        if let fd=try? unixSocket(path,listening:false) { close(fd);throw NodeError.invalid_request }
        unlink(path)
        let listener=try unixSocket(path,listening:true)
        listeners[path] = listener
        let node=self
        DispatchQueue.global().async {
            while true {
                let fd = accept(listener, nil, nil)
                if fd < 0 {
                    if errno == EBADF || errno == EINVAL || errno == ENOTSOCK { break }
                    if errno != EINTR && errno != ECONNABORTED { usleep(50_000) }
                    continue
                }
                var uid:uid_t=0,gid:gid_t=0
                guard getpeereid(fd,&uid,&gid)==0,uid==geteuid() else { close(fd);continue }
                let wire=Wire(fd),client=Client(wire,local:local)
                DispatchQueue.global().async {
                    do {
                        guard let hello=try wire.read(),hello["type"] as? String == "hello",hello.count==2 else { throw NodeError.invalid_request }
                        let capabilities = DispatchQueue.main.sync { node.capabilities }
                        wire.send(["type":"hello","capabilities":capabilities,"video_max_fps":90])
                        while let request=try wire.read() {
                            let finished=DispatchSemaphore(value:0)
                            Task { @MainActor in
                                defer { finished.signal() }
                                guard !node.stopping else { wire.finish(); return }
                                if node.clients[client.id]==nil {
                                    guard node.clients.count<16 else { wire.finish();return }
                                    node.clients[client.id]=client
                                }
                                do { try await node.handle(request,client) }
                                catch {
                                    var response:[String:Any]=["type":"error","code":(error as? NodeError)?.rawValue ?? "capture_failed"]
                                    if request["type"] as? String == "audio.subscribe" { wire.sendAudio(response); return }
                                    if let window=request["window_id"] as? UInt32,client.session?.hasWindow(window) == true { response["window_id"]=window }
                                    wire.send(response,session:client.session?.id ?? "")
                                }
                            }
                            finished.wait()
                            // After subscription the reader belongs exclusively to audio.
                            // Process up to 200 acknowledgments/s without waiting for AppKit.
                            if let audio = client.audio {
                                defer { audio.remove(client.id) }
                                while let message = try wire.read() { try audio.handle(message, from: client.id) }
                                break
                            }
                        }
                    } catch {
                        if client.audio != nil {
                            wire.sendAudio(["type":"error","code":"audio_unavailable"])
                            wire.flushAndFinish()
                        } else { wire.send(["type":"error","code":"invalid_request"]) }
                    }
                    wire.finish()
                    Task { @MainActor in
                        node.systemAudio.disconnected(client)
                        node.screenExtension.disconnected(client)
                        client.detach(grace:true)
                        node.clients.removeValue(forKey:client.id)
                    }
                }
            }
        }
    }
    // Keep controlled and resumable sessions. The catalogue can retain dead
    // entries until the next launch, and app.launch can suspend before inserting.
    private var localSessionCount: Int {
        let sessions = publisher.sessions.values.filter { $0.controller != nil || $0.valid() }
        return sessions.count + publisher.pendingLaunches.count + (screenExtension.hasSession ? 1 : 0)
    }
    private func stop(_ client: Client) throws {
        // An incoming session may have started since the launcher's node.info.
        guard localSessionCount == 0, !isolation.busy else { throw NodeError.session_controlled }
        stopping = true
        timer?.invalidate()
        systemAudio.stop()
        screenExtension.stop()
        for other in clients.values {
            other.detach()
            if other !== client { other.wire.finish() }
        }
        for (path, listener) in listeners {
            shutdown(listener, SHUT_RDWR)
            close(listener)
            unlink(path)
        }
        listeners.removeAll()
        client.wire.send(["type":"node.stopping"])
        client.wire.flushAndFinish()
        releaseWindows()
        close(instanceLock)
        terminate()
    }
    func owns(_ session:PublishedSession,_ client:Client) -> Bool {
        publisher.sharing && session.controller==client.id && client.session===session && session.valid()
    }
    func checkSessions() {
        if systemAudio.active && (!publisher.sharing || desktopSystem.locked || !desktopSystem.recording) {
            systemAudio.stop()
        }
        screenExtension.maintain()
        if publisher.sharing { isolation.maintain() }
        else if isolation.busy { isolation.reclaim() }
        adaptive.expire()
        for client in clients.values {
            guard let session=client.session else { continue }
            let failure: NodeError
            if !publisher.sharing { failure = .sharing_disabled }
            else if desktopSystem.locked { failure = .desktop_locked }
            else if !desktopSystem.recording { failure = .screen_recording_required }
            else if !session.valid() { failure = .session_exited }
            else {
                if let app = session as? PublishedApplication {
                    for id in adaptive.ids(app.id) {
                        if let state = try? adaptive.maintain(app.id, id:id) {
                            client.adaptiveState(state, id:id, session:app.id)
                        }
                        if let member = app.member(id), member.measuredFrame != member.lastFrame {
                            Task { @MainActor in try? await self.updateWindow(member, app, client) }
                        }
                    }
                }
                continue
            }
            client.wire.send(["type":"error","code":failure.rawValue],session:session.id)
            client.detach();client.wire.finish()
        }
        publisher.retireMissingDisplays()
        guard !discovering,publisher.sharing,clients.values.contains(where:{$0.session is PublishedApplication && !$0.attaching}) else { return }
        discovering=true
        Task { @MainActor in
            defer { discovering=false }
            guard let list=try? await publisher.scan() else { return }
            for client in Array(clients.values) {
                guard !client.attaching,let session=client.session as? PublishedApplication,owns(session,client) else { continue }
                let change=publisher.refresh(session,from:list)
                for id in change.removed {
                    _ = try? adaptive.restore(session.id, id:id)
                    client.captures.removeValue(forKey:id)?.stop()
                    client.wire.send(["type":"window.destroyed","window_id":id],session:session.id)
                }
                for id in change.changed {
                    guard let member=session.member(id) else { continue }
                    var metadata=member.metadata;metadata["type"]="window.metadata"
                    client.wire.send(metadata,session:session.id)
                }
                for id in change.added {
                    guard owns(session,client),let member=session.member(id) else { continue }
                    client.wire.send(member.metadata,session:session.id)
                    do { try await startCapture(member,session,client) }
                    catch { captureFailed(id,session,client) }
                }
            }
        }
    }
    func captureFailed(_ id:UInt32,_ session:PublishedApplication,_ client:Client) {
        guard owns(session,client),let member=session.windows[id] else { return }
        client.captures.removeValue(forKey:id)?.stop()
        if member.valid() {
            client.wire.send(["type":"error","code":"capture_failed","window_id":id],session:session.id)
        }
        if id==session.target.window.windowID { client.detach();client.wire.finish() }
        else {
            _ = try? adaptive.restore(session.id, id:id)
            session.windows.removeValue(forKey:id)?.release();session.retired.insert(id)
            client.wire.send(["type":"window.destroyed","window_id":id],session:session.id)
        }
    }
    func startCapture(_ member:PublishedWindow,_ session:PublishedApplication,_ client:Client) async throws {
        let id=member.target.window.windowID,token=UUID()
        guard client.captures[id] == nil else { return }
        let capture=WindowCapture(wire:client.wire,session:session.id,windowID:id,width:member.width,height:member.height,revision:member.revision,token:token,rate:client.rate) { [weak self,weak client] in
            Task { @MainActor in
                guard let self=self,let client=client,client.captures[id]?.token==token else { return }
                self.captureFailed(id,session,client)
            }
        }
        client.captures[id]=capture
        do {
            try await capture.start(member.target.window)
            guard owns(session,client),session.member(id)===member,client.captures[id]===capture else { capture.stop();throw NodeError.window_unavailable }
        } catch { capture.stop();throw error }
    }
    func attach(_ session:PublishedSession,_ client:Client,snapshot:Bool) async throws {
        guard publisher.sharing else { throw NodeError.sharing_disabled }
        guard session.valid() else { throw NodeError.session_exited }
        guard session.controller==nil else { throw NodeError.session_controlled }
        guard client.session==nil,client.video else { throw NodeError.invalid_request }
        try desktopSystem.ensureView()
        if let app = session as? PublishedApplication {
            guard !isolation.moving.contains(app.target.window.windowID) else { throw NodeError.session_controlled }
            if app.launchMode == .isolated { try isolation.resume(session.id) }
        }
        session.controller=client.id;client.session=session
        client.adaptive = adaptive
        client.isolation = isolation
        adaptive.resume(session.id)
        client.attaching=true;defer { client.attaching=false }
        do {
            if let desktop = session as? PublishedDesktop {
                try await startDesktopCapture(desktop, client)
                return
            }
            guard let session = session as? PublishedApplication else { throw NodeError.session_exited }
            let list=try await publisher.scan()
            guard owns(session,client) else { throw NodeError.session_exited }
            _ = publisher.refresh(session,from:list)
            for member in session.windows.values where member.valid() && member.measuredFrame != member.lastFrame {
                measure(member, session)
            }
            if snapshot { client.wire.send(["type":"session.snapshot","launch_mode":session.launchMode.rawValue,"windows":session.metadata],session:session.id) }
            else { for metadata in session.metadata { client.wire.send(metadata,session:session.id) } }
            try await startCapture(session.root,session,client)
            for member in Array(session.windows.values) where member !== session.root {
                guard owns(session,client) else { throw NodeError.session_exited }
                do { try await startCapture(member,session,client) }
                catch { captureFailed(member.target.window.windowID,session,client) }
            }
        } catch { client.detach();throw error }
    }
    func focusForInput(_ session:PublishedApplication,_ member:PublishedWindow,_ client:Client) async throws {
        let activation = try member.focus(allowRootFallback:session.launchMode == .desktop)
        for _ in 0..<30 {
            guard owns(session,client),session.member(member.target.window.windowID)===member else { throw NodeError.window_unavailable }
            try member.ensureInput()
            if activation.isActive { return }
            try await Task.sleep(nanoseconds:10_000_000)
        }
        throw NodeError.window_unavailable
    }
    private func measure(_ member: PublishedWindow, _ session: PublishedApplication) {
        let others = session.windows.values.filter { $0 !== member }.reduce(0) { $0 + $1.width * $1.height }
        member.measure(budget: max(1, 16_000_000 - others))
        member.revision += 1
    }

    private func updateWindow(_ member: PublishedWindow, _ session: PublishedApplication, _ client: Client) async throws {
        let id = member.target.window.windowID
        guard owns(session,client), session.member(id) === member else { throw NodeError.window_unavailable }
        measure(member, session)
        var meta = member.metadata
        meta["type"] = "window.metadata"
        client.wire.send(meta, session:session.id)
        try await client.captures[id]?.update(width:member.width, height:member.height, revision:member.revision)
    }

    private func nodeInfo(_ client: Client) -> [String:Any] {
        var info = publisher.info()
        info["audio_takeover_active"] = systemAudio.takeover.active
        info["audio_takeover_supported"] = systemAudio.takeover.supported
        info["display_extension_source"] = ScreenExtension.available
        if client.local {
            info["bundle_path"] = Bundle.main.bundleURL.resolvingSymlinksInPath().standardizedFileURL.path
            info["pid"] = Int(ProcessInfo.processInfo.processIdentifier)
            info["session_count"] = localSessionCount
            isolation.addInfo(to:&info)
        }
        return info
    }

    func handle(_ request:[String:Any],_ client:Client) async throws {
        guard let type=request["type"] as? String else { throw NodeError.invalid_request }
        if let audio = client.audio { try audio.handle(request, from: client.id); return }
        if type == "local.binary_frame.enable" {
            try client.wire.enableBinaryFrames(request)
            return
        }
        // Strict request schema. Protocol extensions are negotiated, not silently
        // treated as input or executable/path arguments.
        let schemas:[String:Set<String>] = [
            "display.extension.local":["peer_id"], "display.extension.query":["peer_id"], "display.extension.shutdown":[],
            "display.extension.offer":["peer_id","allow_input"], "display.extension.stop":["peer_id","offer"],
            "display.extension.input":["peer_id","offer","allow_input"],
            "display.extension.attach":["peer_id","offer","receiver_id","attempt","width","height","scale"],
            "display.extension.release":["peer_id","offer","receiver_id"],
            "node.info":[],"node.shutdown":[],"permissions.request":[],"sharing.set":["enabled"],"app.list":[],"window.list":["include_icons"],"session.list":[],
            "isolation.set":["enabled"],"isolation.reclaim":[],
            "audio.subscribe":["mode","frame_samples"],"audio.reclaim":[],
            "desktop.list":[], "desktop.start":["monitor_id","request_id"],
            "video.enable":["codec","max_fps","feedback"],"video.configure":["max_fps"],"video.feedback":["frame_id"],"video.keyframe":["window_id"],
            "app.launch":["app_id","request_id","backend","attach","scale_factor","launch_mode"],"session.resume":["session_id"],"session.detach":[],
            "window.attach":["id","request_id","isolated","attach"],
            "window.focus":["window_id","activate"],"window.close.request":["window_id"],"window.configure":["window_id","width","height","adaptive","force"],"window.restore":["window_id"],
            "input.pointer":["window_id","x","y","button","pressed"],"input.key.logical":["window_id","key","pressed"],
            "input.text.commit":["window_id","text"],"clipboard.paste":["window_id","text"],"clipboard.copy":["window_id","request_id"],
            "clipboard.cut":["window_id","request_id"],"clipboard.inline.paste":["window_id","bundle"],"clipboard.inline.copy":["window_id","request_id","cut"]]
        guard let schema=schemas[type],Set(request.keys).subtracting(["type","version"]).isSubset(of:schema) else { throw NodeError.invalid_request }
        for key in ["attach","isolated","activate","include_icons"] where request[key] != nil && wireBoolean(request[key]) == nil {
            throw NodeError.invalid_request
        }
        if type == "window.focus" {
            guard wireUInt32(request["window_id"]) != nil else { throw NodeError.invalid_request }
            if wireBoolean(request["activate"]) == true, client.session?.launchMode != .isolated {
                throw NodeError.input_unsupported
            }
        }
        if type == "window.configure" {
            for key in ["adaptive", "force"] where request[key] != nil && wireBoolean(request[key]) == nil {
                throw NodeError.invalid_request
            }
            guard wireBoolean(request["force"]) != true || wireBoolean(request["adaptive"]) == true,
                  wireUInt32(request["window_id"]) != nil,
                  let width = wireUInt32(request["width"]), let height = wireUInt32(request["height"]),
                  dimensions(Int(width), Int(height)) else { throw NodeError.invalid_request }
        }
        if type == "window.restore", request["window_id"] != nil, wireUInt32(request["window_id"]) == nil {
            throw NodeError.invalid_request
        }
        if client.extensionOnly {
            if type == "input.pointer" { try screenExtension.pointer(request, client: client); return }
            if type == "video.keyframe" { try screenExtension.keyframe(client, window: request["window_id"] as? UInt32); return }
            if type == "video.feedback" {
                guard let frame = validFrameID(request["frame_id"]) else { throw NodeError.invalid_request }
                try screenExtension.feedback(client, frame: frame)
                return
            }
            guard type == "display.extension.release" else { throw NodeError.invalid_request }
        }
        if type.hasPrefix("display.extension.") {
            if type == "display.extension.shutdown" {
                guard client.local else { throw NodeError.invalid_request }
                screenExtension.stop()
                client.wire.send(["type":"display.extension.stopped"])
                return
            }
            guard let value = request["peer_id"] as? String, let peer = UUID(uuidString: value) else { throw NodeError.invalid_request }
            let localAction = ["display.extension.local","display.extension.offer","display.extension.input",
                               "display.extension.stop"].contains(type)
            guard localAction == client.local else { throw NodeError.invalid_request }
            switch type {
            case "display.extension.offer":
                let allow = request["allow_input"] == nil ? false : wireBoolean(request["allow_input"])
                guard let allow else { throw NodeError.invalid_request }
                try screenExtension.offer(to: peer, allowInput: allow)
            case "display.extension.input":
                guard let id = request["offer"] as? String, let allow = wireBoolean(request["allow_input"])
                else { throw NodeError.invalid_request }
                try screenExtension.setInput(peer: peer, id: id, allow: allow)
            case "display.extension.attach":
                try await screenExtension.attach(peer: peer, id: request["offer"] as? String ?? "",
                                                 client: client, attachment: DisplayAttachment.parse(request),
                                                 mode: ExtensionMode.parse(request))
                return
            case "display.extension.release":
                try screenExtension.release(peer: peer, id: request["offer"] as? String ?? "",
                                            receiver: DisplayAttachment.receiverID(request), client: client)
            case "display.extension.stop":
                try screenExtension.stop(peer: peer, id: request["offer"] as? String ?? "")
            default: break
            }
            var status = screenExtension.status(for: peer)
            if !client.local { status.removeValue(forKey: "state") }
            client.wire.send(status)
            return
        }
        switch type {
        case "audio.reclaim":
            guard client.local else { throw NodeError.invalid_request }
            systemAudio.takeover.reclaim()
            client.wire.send(nodeInfo(client))
        case "audio.subscribe":
            let mode = try request["mode"].map { try AudioMode.parse($0) } ?? .listen
            let frames = try request["frame_samples"].map { value -> Int in
                guard let number = value as? NSNumber, CFGetTypeID(number) != CFBooleanGetTypeID(),
                      !CFNumberIsFloatType(number), let frames = Int(number.stringValue),
                      OpusAudioEncoder.supports(frames) else { throw NodeError.invalid_request }
                return frames
            } ?? OpusAudioEncoder.defaultFrames
            guard publisher.sharing else { throw NodeError.sharing_disabled }
            guard client.session == nil, !client.video else { throw NodeError.audio_unavailable }
            try desktopSystem.ensureView()
            try systemAudio.subscribe(client, mode: mode, frameSamples: frames)
        case "node.info":
            client.wire.send(nodeInfo(client))
        case "isolation.set":
            guard client.local, let enabled = wireBoolean(request["enabled"]) else { throw NodeError.invalid_request }
            try isolation.setEnabled(enabled)
            client.wire.send(nodeInfo(client))
        case "isolation.reclaim":
            guard client.local else { throw NodeError.invalid_request }
            isolation.reclaim()
            client.wire.send(nodeInfo(client))
        case "node.shutdown":
            guard client.local else { throw NodeError.invalid_request }
            try stop(client)
        case "permissions.request":
            guard client.local else { throw NodeError.invalid_request }
            _ = CGRequestScreenCaptureAccess()
            _ = AXIsProcessTrustedWithOptions([kAXTrustedCheckOptionPrompt.takeUnretainedValue() as String:true] as CFDictionary)
            client.wire.send(nodeInfo(client))
        case "sharing.set":
            guard client.local,let enabled=wireBoolean(request["enabled"]) else { throw NodeError.invalid_request }
            try savePrivate(["enabled":enabled],to:publisher.directory.appendingPathComponent("sharing.json"));publisher.sharing=enabled
            if !enabled {
                systemAudio.stop()
                screenExtension.stop()
                isolation.reclaim()
                publisher.listedWindows.removeAll()
            }
            checkSessions();client.wire.send(nodeInfo(client))
        case "app.list":
            guard publisher.sharing else { throw NodeError.sharing_disabled }
            publisher.apps=installedApps()
            let concurrent = isolation.offered
            let apps = publisher.apps.values.sorted { ($0.name, $0.id) < ($1.name, $1.id) }.map { $0.publicValue(icons:icons, concurrent:concurrent) }
            client.wire.send(["type":"app.list","apps":apps,"discovery_supported":true,"discovery_error":NSNull()])
        case "window.list":
            let targets=try await publisher.scan()
            let axSnapshot = AXWindowSnapshot()
            let applications = publisher.applications
            let entries = targets.compactMap { target -> WindowListEntry? in
                let session=applications.first{$0.windows[target.window.windowID]?.target.id==target.id && $0.valid()}
                guard target.rootEligible || session != nil else { return nil }
                let openable = target.window.isOnScreen || session != nil
                    || axSnapshot.isOpenable(
                        pid: target.application.processIdentifier,
                        windowID: target.window.windowID,
                        frame: target.window.frame,
                        title: target.window.title
                    )
                return WindowListEntry(id: target.id, windowID: target.window.windowID, app: target.app,
                    title: target.window.title ?? "", isOnScreen: target.window.isOnScreen, size: target.window.frame.size,
                    sessionID: session?.id, controlled: session?.controller != nil, openable: openable)
            }
            guard publisher.sharing else { throw NodeError.sharing_disabled }
            let listed = filterDisplayableWindows(entries).prefix(128)
            let listedIDs = Set(listed.map(\.id))
            publisher.listedWindows = Dictionary(uniqueKeysWithValues:
                targets.filter { listedIDs.contains($0.id) }.map { ($0.id, $0) })
            let focusedWindowID = axSnapshot.focusedWindowID()
            let windowIcons = wireBoolean(request["include_icons"]) == false ? nil : icons
            let windows = listed.map { $0.publicValue(icons:windowIcons, focusedWindowID:focusedWindowID) }
            client.wire.send(["type":"window.list","windows":windows,"unavailable_reason":NSNull()])
        case "desktop.list":
            let monitors = try desktopMonitors().map(\.publicValue)
            client.wire.send(["type":"desktop.list", "monitors":monitors, "unavailable_reason":NSNull()])
        case "desktop.start":
            guard let monitor = request["monitor_id"] as? String, let id = request["request_id"] as? String else {
                throw NodeError.invalid_request
            }
            let session = try startDesktop(monitor, request: id)
            client.wire.send(["type":"session.started", "backend":"native", "display":0, "scale_factor":1,
                              "mode":"desktop", "monitor_id":monitor], session: session.id)
        case "session.list":
            let sessions = publisher.sessions.values.filter {
                if let desktop = $0 as? PublishedDesktop { return (try? desktop.ensureView()) != nil }
                return $0.valid()
            }.map(\.listEntry)
            client.wire.send(["type":"session.list","sessions":sessions])
        case "video.enable":
            guard client.session==nil,request["codec"] as? String == "h264" else { throw NodeError.invalid_request }
            let rate = request["max_fps"] == nil ? 60 : validVideoRate(request["max_fps"])
            let feedback = request["feedback"] == nil ? false : wireBoolean(request["feedback"])
            guard let rate,let feedback else { throw NodeError.invalid_request }
            client.rate.configure(cap:rate,feedback:feedback)
            client.video=true;client.wire.send(["type":"video.ready","codec":"h264","max_fps":rate])
        case "video.keyframe":
            guard let id=request["window_id"] as? UInt32,let session=client.session,owns(session,client),session.hasWindow(id),let capture=client.captures[id] else { throw NodeError.window_unavailable }
            capture.requestKeyframe()
        case "video.configure":
            guard client.video,let rate=validVideoRate(request["max_fps"]) else { throw NodeError.invalid_request }
            client.rate.configure(cap:rate)
            for capture in client.captures.values { try? await capture.updateRate() }
        case "video.feedback":
            guard client.video,let frame=validFrameID(request["frame_id"]) else { throw NodeError.invalid_request }
            guard let session=client.session,owns(session,client) else { return }
            if let desktop = session as? PublishedDesktop {
                client.captures[desktop.displayID]?.acknowledgeDisplay(frame)
                return
            }
            let feedback = client.rate.acknowledge(frame)
            guard feedback.accepted else { return }
            for capture in client.captures.values { capture.wakeAfterFeedback() }
            if feedback.changed {
                for capture in client.captures.values { try? await capture.updateRate() }
            }
        case "app.launch", "window.attach":
            let windowOnly = type == "window.attach"
            guard let app = request[windowOnly ? "id" : "app_id"] as? String, let id = request["request_id"] as? String,
                  windowOnly ? app.hasPrefix("window-") : request["backend"] as? String == "native"
            else { throw NodeError.invalid_request }
            let mode: LaunchMode
            if windowOnly { mode = wireBoolean(request["isolated"]) == true ? .isolated : .desktop }
            else if let field = request["launch_mode"] {
                guard let name = field as? String, let value = LaunchMode(rawValue:name) else { throw NodeError.invalid_request }
                mode = value
            } else { mode = .desktop }
            let stream = wireBoolean(request["attach"]) != false
            if mode == .isolated && stream && (!client.video || client.session != nil) { throw NodeError.invalid_request }
            let session = try await publisher.launch(app, id, mode:mode, windowOnly:windowOnly, isolation:isolation)
            client.wire.send(["type":"session.started","backend":"native","display":0,"scale_factor":session.root.backingScale,
                              "launch_mode":session.launchMode.rawValue],session:session.id)
            if stream { try await attach(session,client,snapshot:false) }
        case "session.resume":
            guard let id=request["session_id"] as? String,identifier(id),let session=publisher.sessions[id] else { throw NodeError.session_expired }
            try await attach(session,client,snapshot:true)
        case "session.detach":client.detach();client.wire.finish()
        case "window.restore":
            guard publisher.sharing else { throw NodeError.sharing_disabled }
            guard let current = client.session, current.controller == client.id else { throw NodeError.window_unavailable }
            guard let session = current as? PublishedApplication else { throw NodeError.input_unsupported }
            let requested = wireUInt32(request["window_id"])
            var failure: Error?
            for id in adaptive.ids(session.id) where requested == nil || requested == id {
                guard owns(session,client) else { throw NodeError.session_exited }
                do {
                    guard let member = session.member(id) else { throw NodeError.window_unavailable }
                    try member.ensureInput()
                    var destination: WindowScreen?
                    if session.launchMode == .isolated {
                        try isolation.ensureControl(session.id, frame:session.root.lastFrame)
                        guard let screen = isolation.resizeScreen(session.id, frame:member.lastFrame)
                        else { throw NodeError.window_unavailable }
                        destination = screen
                    }
                    if let state = try adaptive.restore(session.id, id:id, within:destination) {
                        client.adaptiveState(state, id:id, session:session.id)
                        if state == .restored { try await updateWindow(member, session, client) }
                    }
                } catch { failure = error }
            }
            if let failure { throw failure }
        default:
            guard publisher.sharing else { throw NodeError.sharing_disabled }
            guard let session = client.session, session.controller == client.id,
                  let window = request["window_id"] as? UInt32 else { throw NodeError.window_unavailable }
            // Only the concrete session acquired by session.resume can select
            // global delivery. Display IDs and CGWindowIDs may overlap.
            if let desktop = session as? PublishedDesktop {
                guard desktop.hasWindow(window) else { throw NodeError.window_unavailable }
                switch type {
                case "window.focus": try desktop.ensureView()
                case "window.configure", "window.close.request": throw NodeError.input_unsupported
                default:
                    if type.hasPrefix("clipboard.") { try desktop.ensureInput() }
                    try await handleInput(type, request, client, desktop, window, desktop) {
                        desktop.hasWindow(window)
                    }
                }
                return
            }
            guard let session = session as? PublishedApplication, let member = session.member(window) else {
                throw NodeError.window_unavailable
            }
            try member.ensureInput()
            if session.launchMode == .isolated {
                try isolation.ensureControl(session.id, frame:session.root.lastFrame)
            }
            try await focusApplicationInput(type, request, mode:session.launchMode,
                alreadyActive:member.target.application.isActive || session.target.application.isActive,
                withinProcess:member.focusInProcess, foreground:{ try await self.focusForInput(session,member,client) })
            switch type {
            case "window.focus":break
            case "window.close.request":
                let window=try member.axWindow();var button:CFTypeRef?
                guard AXUIElementCopyAttributeValue(window,kAXCloseButtonAttribute as CFString,&button) == .success,let button=button,CFGetTypeID(button)==AXUIElementGetTypeID() else { throw NodeError.window_unavailable }
                AXUIElementPerformAction(button as! AXUIElement,kAXPressAction as CFString)
            case "window.configure":
                guard let width=request["width"] as? Int, let height=request["height"] as? Int,
                      session.windows.values.filter({$0 !== member}).reduce(0,{$0+$1.width*$1.height})+width*height<=16_000_000
                else { throw NodeError.invalid_request }
                let automatic = wireBoolean(request["adaptive"]) == true
                if automatic { client.adaptiveRequested = true }
                let target = try AXTarget(member, exact:automatic || session.launchMode == .isolated)
                func resizeScreen(_ frame: CGRect) -> WindowScreen? {
                    if session.launchMode == .isolated { return isolation.resizeScreen(session.id, frame:frame) }
                    return WindowScreen.current(frame)
                }
                if automatic {
                    let state = try adaptive.configure(session.id, target:target, width:width, height:height,
                                                       force:wireBoolean(request["force"]) == true, screen:resizeScreen)
                    client.adaptiveState(state, id:window, session:session.id)
                    guard state == .active else { return }
                    // AX can return before the application processes its minimum size.
                    try await Task.sleep(nanoseconds: 100_000_000)
                    guard owns(session,client) else { throw NodeError.session_exited }
                    if let change = try adaptive.maintain(session.id, id:window) {
                        client.adaptiveState(change, id:window, session:session.id)
                    }
                } else {
                    let before = try target.read()
                    guard !before.fullscreen, let screen = resizeScreen(before.frame) else { throw NodeError.input_unsupported }
                    let desired = screen.fit(before.frame, width:width, height:height)
                    guard before.frame != desired else { return }
                    _ = try target.apply(desired, on:screen)
                }
                try await updateWindow(member, session, client)
            default:
                try await handleInput(type, request, client, session, window, member) {
                    session.member(window) === member &&
                        [member.target.identity.pid, session.target.identity.pid].contains(
                            NSWorkspace.shared.frontmostApplication?.processIdentifier ?? -1)
                }
            }
        }
    }

    private func handleInput(_ type: String, _ request: [String: Any], _ client: Client,
                             _ session: PublishedSession, _ window: UInt32, _ member: PublishedInput,
                             copyAllowed: () -> Bool) async throws {
        switch type {
        case "input.pointer":
            guard let x=request["x"] as? Int,let y=request["y"] as? Int,let button=request["button"] as? Int,let pressed=request["pressed"] as? Bool else { throw NodeError.invalid_request }
            try member.pointer(x,y,button,pressed)
        case "input.key.logical":
            guard let key=request["key"] as? String,key.count<=32,let pressed=request["pressed"] as? Bool else { throw NodeError.invalid_request }
            try member.keyEvent(key,pressed)
        case "input.text.commit":guard let text=request["text"] as? String else { throw NodeError.invalid_request };try member.text(text)
        case "clipboard.paste":
            guard let text=request["text"] as? String else { throw NodeError.clipboard_invalid }
            try writeClipboard(["kind":"text","text":text],directory:publisher.directory);try member.shortcut(9)
            try await Task.sleep(nanoseconds:80_000_000)
        case "clipboard.inline.paste":
            guard let body=request["bundle"] as? [String:Any] else { throw NodeError.clipboard_invalid }
            try writeClipboard(body,directory:publisher.directory);try member.shortcut(9)
            try await Task.sleep(nanoseconds:80_000_000)
        case "clipboard.copy","clipboard.cut","clipboard.inline.copy":
            guard let id=request["request_id"] as? String,identifier(id) else { throw NodeError.invalid_request }
            // Never mistake a concurrent local copy for a background reply.
            if session.launchMode == .isolated && !copyAllowed() { throw NodeError.clipboard_copy_failed }
            let generation=NSPasteboard.general.changeCount
            try member.shortcut(type=="clipboard.cut" || request["cut"] as? Bool == true ? 7:8)
            for _ in 0..<40 {
                try await Task.sleep(nanoseconds:10_000_000)
                if NSPasteboard.general.changeCount != generation { break }
            }
            guard NSPasteboard.general.changeCount != generation else { throw NodeError.clipboard_copy_failed }
            guard owns(session, client), copyAllowed() else { throw NodeError.clipboard_copy_failed }
            try member.ensureInput()
            let bundle=try readClipboard()
            if type=="clipboard.inline.copy" { client.wire.send(["type":"clipboard.inline.data","window_id":window,"request_id":id,"bundle":bundle],session:session.id) }
            else { guard let text=bundle["text"] as? String else { throw NodeError.clipboard_invalid };client.wire.send(["type":"clipboard.data","window_id":window,"request_id":id,"text":text],session:session.id) }
        default: throw NodeError.invalid_request
        }
    }
}
