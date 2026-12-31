import AppKit
import Foundation
import Network

// RWP/1 developer preview. CoreVideo surfaces use AVFoundation; PNGs use AppKit.
let maximumLine = 16 * 1024 * 1024
let maximumPixels = 8_000_000
let maximumVideoFPS = 90
func effectiveVideoFPS(requested: Int, publisherMax: Int = maximumVideoFPS) -> Int {
    min(requested, max(1, min(publisherMax, maximumVideoFPS)))
}
func unsignedInteger(_ value: Any?) -> UInt64? {
    guard let number = value as? NSNumber, CFGetTypeID(number) != CFBooleanGetTypeID() else { return nil }
    let string = number.stringValue
    guard !string.isEmpty, string.utf8.allSatisfy({ $0 >= 48 && $0 <= 57 }) else { return nil }
    return UInt64(string)
}

enum PictureMode: String { case adapt, source }

struct Options {
    let app: String?
    let session: String?
    var iconFromStdin = false
    var requestedVideoFPS = 60
    var pictureMode: PictureMode = .adapt
    var videoColor: VideoColor = .compatible
    var backgroundStart = false
    var applicationGroup: String?
    var sourceTarget: String?
    let native: NativeRoute
    static func parse(_ args: [String]) throws -> Options {
        var values: [String: String] = [:]
        var i = 0
        var iconFromStdin = false
        var backgroundStart = false
        let allowed: Set<String> = ["--app", "--session", "--native-peer", "--native-state", "--native-helper", "--fps", "--picture-mode", "--video-color", "--application-group", "--source-target"]
        while i < args.count {
            if args[i] == "--background-start" {
                guard !backgroundStart else { throw HostError.message("后台启动参数重复") }
                backgroundStart = true; i += 1; continue
            }
            if args[i] == "--icon-stdin" {
                guard !iconFromStdin else { throw HostError.message("图标参数重复") }
                iconFromStdin = true; i += 1; continue
            }
            guard allowed.contains(args[i]), i + 1 < args.count, values[args[i]] == nil else {
                throw HostError.message("参数格式错误；使用 --native-peer UUID --native-state DIR --native-helper PATH 和 --app APP_ID 或 --session SESSION_ID")
            }
            values[args[i]] = args[i + 1]; i += 2
        }
        guard let peer = values["--native-peer"], UUID(uuidString: peer)?.uuidString.lowercased() == peer,
              let state = values["--native-state"], state.hasPrefix("/"), !state.contains("\0"),
              let helper = values["--native-helper"], helper.hasPrefix("/"), !helper.contains("\0")
        else { throw HostError.message("必须指定已配对设备和本机网络组件。") }
        let native = NativeRoute(peer: peer, state: state, helper: helper)
        guard let fps = Int(values["--fps"] ?? "60"), [30, 60].contains(fps) else {
            throw HostError.message("帧率必须选择 30 或 60。")
        }
        guard let pictureMode = PictureMode(rawValue: values["--picture-mode"] ?? "adapt") else { throw HostError.message("画面尺寸模式无效") }
        guard let videoColor = VideoColor(rawValue: values["--video-color"] ?? "420") else { throw HostError.message("色彩模式无效") }
        let app = values["--app"], session = values["--session"]
        guard (app == nil) != (session == nil) else { throw HostError.message("必须且只能指定 --app 或 --session") }
        for id in [app, session, values["--source-target"]].compactMap({ $0 }) {
            guard id.count <= 128, id.range(of: "^[A-Za-z0-9][A-Za-z0-9_.-]*$", options: .regularExpression) != nil else {
                throw HostError.message("应用/会话 ID 无效")
            }
        }
        let group = values["--application-group"]
        if let group = group {
            guard session != nil, group.count == 64, group.utf8.allSatisfy({ (48...57).contains($0) || (97...102).contains($0) }) else {
                throw HostError.message("应用接收入口无效")
            }
        }
        return Options(app: app, session: session, iconFromStdin: iconFromStdin, requestedVideoFPS: fps, pictureMode: pictureMode, videoColor: videoColor,
                       backgroundStart: backgroundStart, applicationGroup: group, sourceTarget: values["--source-target"], native: native)
    }
}
enum HostError: Error { case message(String) }

struct Incoming {
    let object: [String: Any]
    let decodeGeneration: UInt64?
    var displayFrame: VideoFrame?
    // Local only. Skipped pictures return cumulative credit without claiming
    // presentation timing or accepting a feedback override from the wire.
    var supersededFrameID: UInt64?
    var pixels: Int { (displayFrame?.width ?? 0) * (displayFrame?.height ?? 0) }
    var image: CGImage? { displayFrame?.image }
    init(object: [String: Any], image: CGImage?) {
        self.init(object: object, frame: image.map { VideoFrame(image: $0) })
    }
    init(object: [String: Any], frame: VideoFrame?, generation: UInt64? = nil, superseded: Bool = false) {
        self.object = object; displayFrame = frame; decodeGeneration = generation
        if superseded { supersededFrameID = unsignedInteger(object["frame_id"]) }
    }
    var highestFrameID: UInt64 {
        max(supersededFrameID ?? 0, unsignedInteger(object["frame_id"]) ?? 0)
    }
}
struct TransportFailure {
    let message: String
    let retryable: Bool
}

/// The local QUIC bridge carries the bounded RWP stream and decoder lifecycle.
final class RWPTransport {
    private let process = Process()
    private let input = Pipe()
    private let output = Pipe()
    private let lock = NSLock()
    private var inbox: [Incoming] = []
    private var writes: [(data: Data, moveWindow: UInt32?)] = []
    private var writing = false
    private var closed = false
    private var failure: TransportFailure?
    private var queuedPixels = 0
    private var deliveryScheduled = false
    var onReadable: (() -> Void)?
    private let writer = DispatchQueue(label: "paneferry.rwp.writer")
    private var decodeQueue: VideoDecodeQueue!
    private var decodeGeneration: UInt64 = 0
    private var decodeMembers: [UInt32: UInt64] = [:]
    private var decodeGeometry: [UInt32: String] = [:]
    init(decode: ((VideoDecodeQueue.Job) throws -> CGImage?)? = nil) {
        decodeQueue = VideoDecodeQueue { [weak self] job, result, hardware in
            self?.decoded(job, result: result, hardware: hardware)
        }
        decodeQueue.decodeOverride = decode
    }
    private func decoded(_ job: VideoDecodeQueue.Job, result: Result<VideoFrame?, Error>, hardware: Bool) {
        lock.lock()
        guard !closed, decodeMembers[job.window] == job.generation,
              decodeGeometry[job.window] == videoGeometry(job.object) else { lock.unlock(); return }
        do {
            let image = try result.get()
            var lightweight = job.object
            lightweight["decode_completed_ns"] = DispatchTime.now().uptimeNanoseconds
            lightweight["hardware_decoder"] = hardware
            try enqueueLocked(Incoming(object: lightweight, frame: image, generation: job.generation,
                                       superseded: job.skipDisplay))
            lock.unlock()
        } catch {
            lock.unlock(); fail("视频解码失败，已停止接收。", retryable: false); disconnect()
        }
    }
    private func videoGeometry(_ value: [String: Any]) -> String {
        "\(unsignedInteger(value["geometry_revision"]) ?? 0)/\(unsignedInteger(value["width"]) ?? 0)/\(unsignedInteger(value["height"]) ?? 0)/\((value["visible"] as? Bool) ?? true)"
    }
    private func invalidateDecode(for object: [String: Any]) {
        let type = object["type"] as? String ?? ""
        lock.lock()
        if type == "session.snapshot" || type == "session.exited" {
            decodeMembers.removeAll(); decodeGeometry.removeAll()
            for value in object["windows"] as? [[String: Any]] ?? [] {
                if let number = unsignedInteger(value["window_id"]), number <= UInt32.max {
                    decodeGeneration &+= 1; decodeMembers[UInt32(number)] = decodeGeneration
                    decodeGeometry[UInt32(number)] = videoGeometry(value)
                }
            }
            lock.unlock(); decodeQueue.reset(); return
        }
        var invalidated: UInt32?
        if let number = unsignedInteger(object["window_id"]), number <= UInt32.max {
            let id = UInt32(number)
            if type == "window.destroyed" {
                decodeMembers.removeValue(forKey: id); decodeGeometry.removeValue(forKey: id); invalidated = id
            } else if type == "window.created" {
                decodeGeneration &+= 1; decodeMembers[id] = decodeGeneration
                decodeGeometry[id] = videoGeometry(object); invalidated = id
            } else if type == "window.metadata", decodeMembers[id] != nil {
                // Geometry can change without a new H.264 stream. Decode all
                // queued references, but reject obsolete display results below.
                if object["visible"] as? Bool == false && decodeGeometry[id] != videoGeometry(object) {
                    decodeGeneration &+= 1; decodeMembers[id] = decodeGeneration; invalidated = id
                }
                decodeGeometry[id] = videoGeometry(object)
            }
        }
        lock.unlock()
        if let id = invalidated { decodeQueue.invalidate(id) }
    }
    var alive: Bool { process.isRunning }
    var onDiagnostic: ((String) -> Void)?

    func start(_ options: Options) throws {
        process.executableURL = URL(fileURLWithPath: options.native.helper)
        process.arguments = ["bridge", "--socket", options.native.socket]
        process.standardInput = input; process.standardOutput = output; process.standardError = FileHandle.nullDevice
        // Do not expose remote stderr (which may contain private app data) in normal logs.
        process.terminationHandler = { [weak self] process in
            self?.fail("设备连接已结束（退出码 \(process.terminationStatus)）。远端会话不会因此主动终止；可用会话 ID 重新连接。")
        }
        try process.run()
        DispatchQueue(label: "paneferry.rwp.reader").async { [weak self] in self?.readLoop() }
    }

    private func fail(_ message: String, retryable: Bool = true) {
        lock.lock(); if failure == nil { failure = TransportFailure(message: message, retryable: retryable) }; signalReadableLocked(); lock.unlock()
    }
    func drain() -> ([Incoming], TransportFailure?) {
        lock.lock(); defer { lock.unlock() }
        let events = inbox; inbox.removeAll(keepingCapacity: true); queuedPixels = 0; deliveryScheduled = false
        let error = failure; failure = nil
        return (events, error)
    }
    private func enqueue(_ value: Incoming) throws {
        lock.lock(); defer { lock.unlock() }
        try enqueueLocked(value)
    }
    private func enqueueLocked(_ incoming: Incoming) throws {
        var value = incoming
        // Each generation belongs to one window lifetime. Append at the tail
        // so intervening controls still precede the latest decoded picture.
        if let generation = value.decodeGeneration,
           let index = inbox.firstIndex(where: {
               $0.decodeGeneration == generation &&
               unsignedInteger($0.object["geometry_revision"]) == unsignedInteger(value.object["geometry_revision"])
           }) {
            let older = inbox.remove(at: index)
            queuedPixels -= older.pixels
            value.supersededFrameID = max(older.highestFrameID, value.supersededFrameID ?? 0)
        }
        while queuedPixels + value.pixels > 16_000_000 {
            guard let index = inbox.firstIndex(where: { $0.displayFrame != nil }) else { break }
            queuedPixels -= inbox[index].pixels
            inbox[index].supersededFrameID = inbox[index].highestFrameID
            inbox[index].displayFrame = nil
        }
        guard inbox.count < 256 else { throw HostError.message("事件队列超过上限，已断开以避免内存持续增长") }
        inbox.append(value); queuedPixels += value.pixels
        signalReadableLocked()
    }
    private func signalReadableLocked() {
        guard !deliveryScheduled else { return }
        deliveryScheduled = true
        DispatchQueue.main.async { [weak self] in self?.onReadable?() }
    }
    private func readLoop() {
        var reader = RWPMessageReader(output.fileHandleForReading)
        var videoPixels: [UInt32: Int] = [:]
        var members=Set<UInt32>()
        do {
            while true {
                lock.lock(); let stop = closed; lock.unlock(); if stop { break }
                guard let (object, payload) = try reader.next(enableBinaryFrames: {
                    send(["type": "local.binary_frame.enable"])
                }) else { break }
                let allowedTypes: Set<String> = ["hello", "error", "video.ready", "video.activity.changed", "input.authorization", "session.started", "session.snapshot", "session.exited", "window.created", "window.metadata", "window.destroyed", "frame", "clipboard.data", "clipboard.bundle", "clipboard.click.result"]
                guard allowedTypes.contains(object["type"] as? String ?? "") else { throw HostError.message("未知 RWP 消息类型") }
                let eventType=object["type"] as? String ?? ""
                if eventType == "session.snapshot" || eventType == "session.exited" {
                    members=Set((object["windows"] as? [[String:Any]] ?? []).compactMap { unsignedInteger($0["window_id"]).flatMap { $0 <= UInt32.max ? UInt32($0):nil } })
                }
                if let number=unsignedInteger(object["window_id"]), number<=UInt32.max {
                    let id=UInt32(number)
                    if eventType == "window.created" { members.insert(id) }
                    if eventType == "window.destroyed" { members.remove(id) }
                    if eventType == "frame" && !members.contains(id) { continue }
                }
                invalidateDecode(for: object)
                if ["session.snapshot", "session.exited"].contains(eventType) { videoPixels.removeAll() }
                if object["type"] as? String == "window.destroyed" ||
                    (object["type"] as? String == "window.metadata" && (object["visible"] as? Bool) == false),
                    let id = unsignedInteger(object["window_id"]), id <= UInt32.max {
                    videoPixels.removeValue(forKey: UInt32(id))
                }
                if object["type"] as? String == "frame" {
                    guard let w = object["width"] as? Int, let h = object["height"] as? Int,
                          w > 0, h > 0, w <= 4096, h <= 4096, w * h <= maximumPixels
                    else { throw HostError.message("无效或过大的视频尺寸") }
                    guard object["codec"] as? String == "h264",
                          let id = unsignedInteger(object["window_id"]), id <= UInt32.max,
                          let revision = unsignedInteger(object["geometry_revision"]),
                              let stream = unsignedInteger(object["stream_id"]), stream > 0,
                              let ew = object["encoded_width"] as? Int, let eh = object["encoded_height"] as? Int,
                              let data = payload ?? (object["data"] as? String).flatMap({ Data(base64Encoded: $0) }),
                              data.count <= 12 * 1024 * 1024 else { throw HostError.message("无效 H.264 帧") }
                    guard let color = VideoColor(rawValue: object["color"] as? String ?? "420") else { throw VideoDecodeError.invalidFrame }
                    let expected = try color.dimensions(width: w, height: h)
                    guard ew == expected.0, eh == expected.1 else { throw VideoDecodeError.invalidFrame }
                    let windowID = UInt32(id)
                    guard videoPixels.filter({ $0.key != windowID }).values.reduce(0, +) + ew * eh <= 16_000_000 else {
                        throw HostError.message("视频解码像素总量超限")
                    }
                    videoPixels[windowID] = ew * eh
                    lock.lock(); let generation = decodeMembers[windowID]; lock.unlock()
                    guard let generation else { continue }
                    var lightweight = object; lightweight.removeValue(forKey: "data")
                    lightweight["received_ns"] = DispatchTime.now().uptimeNanoseconds
                    try decodeQueue.submit(VideoDecodeQueue.Job(window: windowID, generation: generation, revision: revision, stream: stream,
                        width: w, height: h, encodedWidth: ew, encodedHeight: eh, data: data, object: lightweight))
                } else {
                    try enqueue(Incoming(object: object, image: nil))
                }
            }
        } catch let error as POSIXError where error.code == .ECONNRESET {
            fail("设备连接已中断，请重新连接。")
        } catch { fail("RWP 数据读取失败，已停止接收。请检查版本和连接。", retryable: false) }
        disconnect()
    }
    func send(_ object: [String: Any]) {
        var message = object; message["version"] = 1
        guard let encoded = try? JSONSerialization.data(withJSONObject: message), encoded.count < maximumLine else { return }
        var line = encoded; line.append(10)
        lock.lock()
        guard !closed else { lock.unlock(); return }
        let moveWindow: UInt32? = object["type"] as? String == "input.pointer"
            && object["button"] as? Int == 0 && object["pressed"] as? Bool == false
            ? object["window_id"] as? UInt32 : nil
        if let moveWindow, writes.last?.moveWindow == moveWindow {
            writes[writes.count - 1] = (line, moveWindow)
        } else {
            guard writes.count < 256 else { lock.unlock(); fail("输入队列已满，连接停止，避免输入失序"); disconnect(); return }
            writes.append((line, moveWindow))
        }
        if writing { lock.unlock(); return }
        writing = true; lock.unlock()
        writer.async { [weak self] in self?.writeLoop() }
    }
    private func writeLoop() {
        while true {
            lock.lock()
            if closed || writes.isEmpty { writing = false; lock.unlock(); return }
            let next = writes.removeFirst().data; lock.unlock()
            do { try input.fileHandleForWriting.write(contentsOf: next) }
            catch { fail("向远端发送消息失败"); disconnect(); return }
        }
    }
    func disconnect() {
        lock.lock(); let wasClosed = closed; closed = true; writes.removeAll(); lock.unlock()
        if wasClosed { return }
        decodeQueue.close()
        try? input.fileHandleForWriting.close()
        try? output.fileHandleForReading.close()
        if process.isRunning { process.terminate() }
    }
}


final class AppDelegate: NSObject, NSApplicationDelegate, NSMenuItemValidation {
    let options: Options
    let networkLatency: NetworkLatency
    let applicationName = Bundle.main.object(forInfoDictionaryKey:"CFBundleDisplayName") as? String
        ?? Bundle.main.object(forInfoDictionaryKey:"CFBundleName") as? String ?? "窗渡 PaneFerry"
    let applicationIcon: NSImage?
    var transport = RWPTransport()
    var makeTransport: () -> RWPTransport = { RWPTransport() }
    var windows: [UInt32: HostedWindow] = [:]
    var receivedWindow = false
    var parents: [UInt32: UInt32] = [:]
    private var layingOutWindows = false
    private var childStacking: [UInt32: [UInt32]] = [:]
    var session: String?
    var lastSequence: UInt64 = 0
    private var lastVideoSequence: [UInt32: UInt64] = [:]
    var ready = false
    var connected = true
    var recovering = false
    var stopping = false
    var reconnectAttempt = 0
    var reconnectTimer: Timer?
    var handshakeTimer: Timer?
    var networkMonitor: NWPathMonitor?
    var terminationSignal: DispatchSourceSignal?
    let launchRequestID = UUID().uuidString
    var statusTimer: Timer?
    private var feedbackTimer: Timer?
    var statusItem: NSStatusItem?
    var rateMenuItem: NSMenuItem?
    var rateChoices: [NSMenuItem] = []
    var capabilities = Set<String>()
    var videoFPS = 60
    var requestedVideoFPS = 60
    var publisherMaxVideoFPS = maximumVideoFPS
    var configuredVideoFPS: Int?
    var sentVideoActivity: VideoActivity?
    var videoActivityTimer: Timer?
    var lastVideoFeedback: TimeInterval = 0
    private var lastSentVideoFeedbackID: UInt64 = 0
    private var videoTimingDeadline: TimeInterval = 0
    var pendingVideoFeedbackID: UInt64?
    var pendingVideoFeedbackTiming: VideoFeedbackTiming?
    let controllerClipboard: NSPasteboard
    var wireSink: (([String: Any]) -> Void)?
    var terminateHost: () -> Void = { NSApp.terminate(nil) }
    var disconnectSession: (() -> Void)?
    let notice = SessionNotice()
    var onFocus: (() -> Void)?
    var applicationMenu: NSMenu?
    var windowMenu: NSMenu?
    var desktopInputNotice: String?
    private func writeWire(_ message: [String: Any]) { if let sink = wireSink { sink(message) } else { transport.send(message) } }
    var clipboardCopyGate = ClipboardCopyGate()
    private var clickCopyEnabled = false
    private lazy var clipboardOrder = ClipboardOrder(board: controllerClipboard)
    private var clickPasteTimer: Timer?
    private var pasteWait: ClipboardOrder.Wait?
    private var clickPasteQueue: [[String: Any]] = []
    var clipboardBusy = false
    var clipboardReading = false
    var clipboardDeferred: [[String: Any]] = []
    var clipboardJob: UUID?
    var clipboardWindow: UInt32?
    var clipboardTransfer: ClipboardBulkTransfer?
    var clipboardTimer: Timer?
    var bulk: ClipboardBulkTransfer { ClipboardBulkTransfer(native: options.native) }
    init(options: Options, clipboard: NSPasteboard = .general, applicationIcon: NSImage? = nil) {
        self.options = options
        networkLatency = NetworkLatency.monitor(options.native)
        requestedVideoFPS = options.requestedVideoFPS
        self.applicationIcon = applicationIcon; controllerClipboard = clipboard; super.init()
    }
    func observeTerminationSignal() {
        signal(SIGTERM, SIG_IGN)
        let termination = DispatchSource.makeSignalSource(signal: SIGTERM, queue: .main)
        termination.setEventHandler { [weak self] in self?.terminateHost() }
        termination.resume(); terminationSignal = termination
    }
    func applicationDidFinishLaunching(_ notification: Notification) {
        startSession(managesApplication: true)
    }
    func startSession(managesApplication: Bool) {
        if managesApplication {
            observeTerminationSignal()
            NSApp.setActivationPolicy(.regular)
            if let icon = applicationIcon { NSApp.applicationIconImage = icon }
        }
        let mainMenu = NSMenu()
        let appItem = NSMenuItem(title:applicationName, action:nil, keyEquivalent:""); mainMenu.addItem(appItem)
        let menu = NSMenu(); appItem.submenu = menu
        menu.addItem(withTitle: "关于 \(applicationName)", action: #selector(showAbout), keyEquivalent: "").target = self
        menu.addItem(withTitle: "复制会话 ID", action: #selector(copySession), keyEquivalent: "").target = self
        menu.addItem(.separator())
        menu.addItem(withTitle: "断开并退出（保留远端应用）", action: #selector(NSApplication.terminate(_:)), keyEquivalent: "q")
        applicationMenu = mainMenu
        let editItem = NSMenuItem(); mainMenu.addItem(editItem)
        let editMenu = NSMenu(title: "编辑"); editItem.submenu = editMenu
        editMenu.addItem(withTitle: "剪切到控制端", action: #selector(SurfaceView.cut(_:)), keyEquivalent: "x")
        editMenu.addItem(withTitle: "复制到控制端", action: #selector(SurfaceView.copy(_:)), keyEquivalent: "c")
        editMenu.addItem(withTitle: "从控制端粘贴", action: #selector(SurfaceView.paste(_:)), keyEquivalent: "v")
        editMenu.addItem(.separator())
        editMenu.addItem(withTitle: "关闭窗口", action: #selector(NSWindow.performClose(_:)), keyEquivalent: "w")
        let displayItem = NSMenuItem(); mainMenu.addItem(displayItem)
        let displayMenu = NSMenu(title: "显示"); displayItem.submenu = displayMenu
        displayMenu.addItem(withTitle: "自动适应窗口", action: #selector(automaticResolution), keyEquivalent: "0")
        displayMenu.addItem(withTitle: "适应可用屏幕", action: #selector(fitScreen), keyEquivalent: "")
        displayMenu.addItem(withTitle: "全屏显示", action: #selector(fullScreen), keyEquivalent: "")
        displayMenu.addItem(withTitle: "设置分辨率…", action: #selector(setResolution), keyEquivalent: "")
        displayMenu.addItem(withTitle: "原始像素大小", action: #selector(actualPixels), keyEquivalent: "")
        for item in displayMenu.items { item.target = self }
        let rateItem = NSMenuItem(title: "帧率", action: nil, keyEquivalent: "")
        let rates = NSMenu(title: "帧率"); rateItem.submenu = rates
        for fps in [30, 60] {
            let choice = NSMenuItem(title: "\(fps) 帧/秒", action: #selector(selectVideoFPS(_:)), keyEquivalent: "")
            choice.tag = fps; choice.target = self; rates.addItem(choice); rateChoices.append(choice)
        }
        rateMenuItem = rateItem; displayMenu.addItem(rateItem); updateRateMenu()
        let windowItem = NSMenuItem(); mainMenu.addItem(windowItem)
        let windowMenu = NSMenu(title: "窗口"); windowItem.submenu = windowMenu; self.windowMenu = windowMenu
        windowMenu.addItem(withTitle: "最小化", action: #selector(NSWindow.performMiniaturize(_:)), keyEquivalent: "m")
        windowMenu.addItem(withTitle: "缩放", action: #selector(NSWindow.performZoom(_:)), keyEquivalent: "")
        windowMenu.addItem(.separator())
        windowMenu.addItem(withTitle: "前置全部窗口", action: #selector(NSApplication.arrangeInFront(_:)), keyEquivalent: "")
        if managesApplication {
            installMenu()
            statusItem = NSStatusBar.system.statusItem(withLength: NSStatusItem.variableLength)
            setStatusTitle("PaneFerry · 连接中"); statusItem?.menu = menu.copy() as? NSMenu
        }
        startConnection()
        let timer = Timer(timeInterval: 1, repeats: true) { [weak self] _ in self?.refreshStatus() }
        timer.tolerance = 0.1
        RunLoop.main.add(timer, forMode: .common); statusTimer = timer
        let monitor = NWPathMonitor(); networkMonitor = monitor
        monitor.pathUpdateHandler = { [weak self] path in
            DispatchQueue.main.async {
                guard let self = self, !self.stopping else { return }
                if path.status == .satisfied, self.recovering, !self.connected { self.startConnection() }
                else if path.status == .unsatisfied, self.connected { self.connectionLost() }
            }
        }
        monitor.start(queue: DispatchQueue(label: "paneferry.network"))
        NotificationCenter.default.addObserver(self, selector: #selector(screenParametersChanged),
                                               name: NSApplication.didChangeScreenParametersNotification, object: nil)
        for name in [NSApplication.didBecomeActiveNotification, NSApplication.didResignActiveNotification,
                     NSApplication.didHideNotification, NSApplication.didUnhideNotification] {
            NotificationCenter.default.addObserver(self, selector: #selector(videoActivityChanged), name: name, object: nil)
        }
        if !options.backgroundStart { NSApp.activate(ignoringOtherApps: true) }
    }
    func installMenu() { NSApp.mainMenu = applicationMenu; NSApp.windowsMenu = windowMenu }
    @objc func showAbout() {
        alert("窗渡 PaneFerry\n远端窗口跟随本机内容区的逻辑大小，已有应用沿用原缩放；收到的 H.264 画面等比显示。可在显示菜单选择 30 或 60 帧/秒上限，实际帧率随画面和连接状态变化。新应用和新画布使用普通 1× 分辨率。输入法在控制端组合，剪贴板只由主动操作触发。")
    }
    @objc func screenParametersChanged(_ notification: Notification) { refreshVideoFPS(); attachParents() }
    func updateRateMenu() {
        rateMenuItem?.title = ready && videoFPS < requestedVideoFPS
            ? "帧率：\(requestedVideoFPS) 帧/秒（远端上限 \(videoFPS)）" : "帧率：\(requestedVideoFPS) 帧/秒"
        for choice in rateChoices { choice.state = choice.tag == requestedVideoFPS ? .on : .off }
    }
    @objc func selectVideoFPS(_ sender: NSMenuItem) {
        guard [30, 60].contains(sender.tag) else { return }
        requestedVideoFPS = sender.tag
        refreshVideoFPS()
    }
    func refreshVideoFPS() {
        let selected = effectiveVideoFPS(requested: requestedVideoFPS, publisherMax: publisherMaxVideoFPS)
        videoFPS = selected
        updateRateMenu()
        refreshVideoActivity()
    }
    var currentVideoActivity: VideoActivity {
        if windows.isEmpty { return options.backgroundStart ? .background : .foreground }
        return VideoActivity.select(windows.values.map { host in
            (visible: host.remoteVisible && host.window.isVisible && !host.window.isMiniaturized &&
                host.window.occlusionState.contains(.visible),
             focused: NSApp.isActive && host.window.isKeyWindow)
        })
    }
    @objc func videoActivityChanged(_ notification: Notification) { refreshVideoActivity() }
    func refreshVideoActivity() {
        guard ready, connected, !stopping, capabilities.contains("video.qos") else { return }
        videoActivityTimer?.invalidate(); videoActivityTimer = nil
        if currentVideoActivity == .foreground { applyVideoActivity(.foreground); return }
        // Order-out/reparent operations briefly hide a live window. Coalesce
        // those transitions; foreground input never waits for this timer.
        let timer = Timer(timeInterval: 0.1, repeats: false) { [weak self] _ in
            guard let self = self else { return }
            self.videoActivityTimer = nil
            self.applyVideoActivity(self.currentVideoActivity)
        }
        videoActivityTimer = timer; RunLoop.main.add(timer, forMode: .common)
    }
    func applyVideoActivity(_ activity: VideoActivity) {
        guard ready, connected, !stopping, capabilities.contains("video.qos") else { return }
        let supportsPause = capabilities.contains("video.activity")
        let fps = supportsPause ? videoFPS : activity.fallbackFPS(videoFPS)
        if configuredVideoFPS != fps {
            send(["type":"video.configure", "max_fps":fps]); configuredVideoFPS = fps
        }
        if supportsPause && sentVideoActivity != activity {
            send(["type":"video.activity", "state":activity.rawValue])
        }
        sentVideoActivity = activity
    }
    func activeHost() -> HostedWindow? { windows.values.first { $0.window === NSApp.keyWindow } }
    @objc func automaticResolution() { activeHost()?.useAutomaticResolution() }
    @objc func fitScreen() { activeHost()?.fitToScreen() }
    @objc func actualPixels() { activeHost()?.showActualPixels() }
    @objc func fullScreen() { activeHost()?.window.toggleFullScreen(nil) }
    func validateMenuItem(_ menuItem: NSMenuItem) -> Bool {
        if menuItem.action == #selector(selectVideoFPS(_:)) {
            menuItem.state = menuItem.tag == requestedVideoFPS ? .on : .off
            return !ready || capabilities.contains("video.qos")
        }
        if menuItem.action == #selector(setResolution) { return activeHost()?.fixedCanvas != true }
        if menuItem.action == #selector(automaticResolution) {
            menuItem.state = activeHost()?.fixedPixels == nil ? .on : .off
            return activeHost() != nil
        }
        return true
    }
    @objc func setResolution() {
        guard let host = activeHost() else { return }
        if host.fixedCanvas { return }
        let dialog = NSAlert(); dialog.messageText = "设置远端窗口分辨率"
        dialog.informativeText = "输入远端实际渲染像素宽高，固定模式按比例显示。选择“自动适应窗口”可恢复跟随本机逻辑大小，保留应用现有缩放。上限 4096×2160、800 万像素。"
        let width = NSTextField(string: String(host.surface.remoteWidth)), height = NSTextField(string: String(host.surface.remoteHeight))
        let fields = NSStackView(views: [NSTextField(labelWithString: "宽"), width, NSTextField(labelWithString: "高"), height])
        fields.orientation = .horizontal; fields.spacing = 8; fields.frame = NSRect(x: 0, y: 0, width: 360, height: 28)
        dialog.accessoryView = fields; dialog.addButton(withTitle: "应用"); dialog.addButton(withTitle: "取消")
        guard dialog.runModal() == .alertFirstButtonReturn else { return }
        guard let w = Int(width.stringValue), let h = Int(height.stringValue), w >= 64, h >= 48, w <= 4096, h <= 2160, w * h <= maximumPixels else {
            alert("分辨率超出范围，请输入有效的像素宽高。"); return
        }
        host.fixedPixels = (w, h)
        host.windowDidResize(Notification(name: NSWindow.didResizeNotification))
    }
    @objc func copySession() {
        guard let session = session else { return }
        controllerClipboard.clearContents(); controllerClipboard.setString(session, forType: .string)
    }
    private func alert(_ message: String, key: String? = nil) {
        guard !stopping else { return }
        let parent = activeHost()?.window ?? windows.values.first { !$0.popup && $0.window.isVisible }?.window
        notice.present(title: applicationName, message: message, icon: applicationIcon, parent: parent,
            key: key, dismissed: key == nil ? nil : { [weak self] in
                // A startup failure may have no video window to close. Closing
                // its only notice must not leave an invisible session behind.
                if let self = self, self.windows.isEmpty { self.requestDisconnect() }
            }, disconnect: key == nil ? nil : { [weak self] in self?.requestDisconnect() })
    }
    func requestDisconnect() {
        guard !stopping else { return }
        if let disconnect = disconnectSession { disconnect() } else { terminateHost() }
    }
    func pump() {
        guard !stopping else { return }
        let (events, error) = transport.drain()
        for event in events { if !connected { break }; receive(event) }
        if let error = error, connected {
            if error.retryable { connectionLost() }
            else { stopRecovery(); alert(error.message, key: "transport:\(error.message)") }
        }
        flushVideoFeedback()
    }
    func refreshStatus() {
        guard ready, connected, !recovering, !stopping else { return }
        networkLatency.refresh()
        let latency = networkLatency.state
        for host in windows.values {
            host.networkLatency = latency
            host.updateSubtitle()
        }
    }
    // Feedback is cumulative across windows, whose decoders and display
    // callbacks may complete out of order. Never move either watermark back.
    private func advanceVideoFeedback(_ id: UInt64, timing: VideoFeedbackTiming? = nil, waitForCommit: Bool = false) {
        guard id > lastSentVideoFeedbackID, id >= (pendingVideoFeedbackID ?? 0) else { return }
        let now = ProcessInfo.processInfo.systemUptime
        // A negotiated timing report can wait briefly for Core Animation.
        // A newer picture must not postpone an existing deadline.
        if !waitForCommit { videoTimingDeadline = 0 }
        else if pendingVideoFeedbackID == nil { videoTimingDeadline = now + 0.004 }
        pendingVideoFeedbackID = id
        pendingVideoFeedbackTiming = timing
        flushVideoFeedback(now: now)
    }
    // One timer covers a burst, including its final still frame.
    func flushVideoFeedback(now: TimeInterval = ProcessInfo.processInfo.systemUptime) {
        guard !stopping, connected, let id = pendingVideoFeedbackID else { return }
        let earliest = lastVideoFeedback == 0 ? 0 : lastVideoFeedback + 1.0 / 120.0
        let remaining = max(earliest, videoTimingDeadline) - now
        if remaining > 0 {
            guard feedbackTimer == nil else { return }
            let timer = Timer(timeInterval: remaining, repeats: false) { [weak self] _ in
                self?.feedbackTimer = nil
                self?.flushVideoFeedback()
            }
            feedbackTimer = timer
            RunLoop.main.add(timer, forMode: .common)
            return
        }
        feedbackTimer?.invalidate(); feedbackTimer = nil
        pendingVideoFeedbackID = nil
        videoTimingDeadline = 0
        lastSentVideoFeedbackID = id
        lastVideoFeedback = now
        var feedback: [String: Any] = ["type": "video.feedback", "frame_id": id]
        if capabilities.contains("video.feedback.timing.v1"),
           let timing = pendingVideoFeedbackTiming, timing.frameID == id,
           let value = timing.wire(at: DispatchTime.now().uptimeNanoseconds) {
            feedback["timing"] = value
        }
        pendingVideoFeedbackTiming = nil
        send(feedback)
    }
    private func resetVideoFeedback() {
        feedbackTimer?.invalidate(); feedbackTimer = nil
        lastVideoFeedback = 0; lastSentVideoFeedbackID = 0; videoTimingDeadline = 0
        pendingVideoFeedbackID = nil; pendingVideoFeedbackTiming = nil
        for host in windows.values { host.surface.cancelPresentationFeedback() }
    }
    private func setStatusTitle(_ title: String) {
        if let button = statusItem?.button, button.title != title { button.title = title }
    }
    func startConnection() {
        guard !stopping else { return }
        notice.resetSuppression()
        reconnectTimer?.invalidate(); reconnectTimer = nil
        transport = makeTransport(); connected = true; ready = false; lastSequence = 0; capabilities.removeAll()
        let readableTransport = transport
        transport.onReadable = { [weak self, weak readableTransport] in
            guard let self = self, self.transport === readableTransport else { return }
            self.pump()
        }
        publisherMaxVideoFPS = maximumVideoFPS
        configuredVideoFPS = nil; sentVideoActivity = nil
        updateRateMenu()
        resetVideoFeedback()
        do {
            try transport.start(options)
            writeWire(["type": "hello"])
            let current = transport
            let timer = Timer(timeInterval: 15, repeats: false) { [weak self, weak current] _ in
                guard let self = self, self.transport === current, !self.stopping else { return }
                self.connectionLost()
            }
            handshakeTimer?.invalidate(); handshakeTimer = timer
            RunLoop.main.add(timer, forMode: .common)
        } catch { connectionLost() }
    }
    static func reconnectDelay(_ attempt: Int) -> TimeInterval { [1, 2, 4, 8, 15][min(max(0, attempt), 4)] }
    func pauseConnection() {
        resetVideoFeedback()
        clickCopyEnabled = false
        resetClickCopy()
        videoActivityTimer?.invalidate(); videoActivityTimer = nil
        connected = false; ready = false; transport.disconnect()
        handshakeTimer?.invalidate(); handshakeTimer = nil
        clipboardTransfer?.cancel(); clipboardTransfer=nil; clipboardWindow=nil
        clipboardJob = nil; clipboardTimer?.invalidate(); clipboardTimer = nil
        clipboardDeferred.removeAll(); clipboardBusy = false; clipboardReading = false; clipboardCopyGate = ClipboardCopyGate()
        for host in windows.values {
            host.networkLatency = .unavailable
            host.surface.transmit = nil; host.surface.releaseInput(); host.surface.unmarkText()
            host.resizeTimer?.invalidate(); host.resizeTimer = nil
        }
    }
    func connectionLost() {
        guard !stopping else { return }
        pauseConnection(); recovering = true
        guard reconnectTimer == nil else { return }
        for host in windows.values { host.window.subtitle = "连接中断，正在自动重连…" }
        setStatusTitle("PaneFerry · 正在重连")
        let delay = Self.reconnectDelay(reconnectAttempt); reconnectAttempt += 1
        let timer = Timer(timeInterval: delay, repeats: false) { [weak self] _ in self?.startConnection() }
        reconnectTimer = timer; RunLoop.main.add(timer, forMode: .common)
    }
    func stopRecovery() {
        pauseConnection(); recovering = false
        reconnectTimer?.invalidate(); reconnectTimer = nil
        setStatusTitle("PaneFerry · 已断开")
        for host in windows.values { host.window.subtitle = "已断开，请从启动器重新连接。" }
    }
    func finishSession() {
        guard !stopping else { return }
        stopping = true
        notice.dismiss()
        stopRecovery()
        statusTimer?.invalidate(); statusTimer = nil
        networkMonitor?.cancel(); networkMonitor = nil
        for host in windows.values { host.closeLocally() }
        windows.removeAll(); parents.removeAll()
        session = nil
        terminateHost()
    }
    private func beginClipboard(window: UInt32, timeout: TimeInterval, reading: Bool = false) -> UUID {
        clipboardWindow=window
        clipboardBusy = true; clipboardReading = reading
        let job = UUID(); clipboardJob = job
        clipboardTimer?.invalidate()
        clipboardTimer = Timer.scheduledTimer(withTimeInterval: timeout, repeats: false) { [weak self] _ in
            guard let self = self, self.clipboardJob == job else { return }; self.clipboardFailed()
        }
        return job
    }
    private func finishClipboard() {
        if clipboardReading, let job = clipboardJob { clipboardOrder.cancel(job: job) }
        clipboardTransfer?.cancel(); clipboardTransfer=nil; clipboardWindow=nil
        clipboardJob = nil; clipboardTimer?.invalidate(); clipboardTimer = nil; clipboardBusy = false; clipboardReading = false
        if connected { setStatusTitle("PaneFerry · 已连接") }
        let queued = clipboardDeferred; clipboardDeferred.removeAll()
        for message in queued { send(message) }
    }
    private func cancelClipboard() {
        clipboardDeferred.removeAll(); clipboardCopyGate=ClipboardCopyGate(); finishClipboard()
    }
    private func clipboardFailed() {
        cancelClipboard(); NSSound.beep(); setStatusTitle("PaneFerry · 剪贴板操作失败")
    }
    private func resetClickCopy() {
        clipboardOrder.cancel()
        clearPasteWait()
    }
    private func clearPasteWait() {
        clickPasteTimer?.invalidate(); clickPasteTimer = nil
        clickPasteQueue.removeAll()
        pasteWait = nil
    }
    private func checkPasteWait() {
        guard let pasteWait else { return }
        switch clipboardOrder.paste(wait: pasteWait) {
        case .waiting: break
        case .ready(let count): finishClickPaste(count: count)
        case .cancelled: finishClickPaste(count: nil)
        }
    }
    private func finishClickPaste(count: Int?) {
        let queued = clickPasteQueue
        clearPasteWait()
        // A local copy made *after* the paste gesture is not permission to
        // send the new contents. Still release queued keys and buttons.
        if count == nil { NSSound.beep() }
        for message in queued {
            if message["type"] as? String == "controller.paste" && controllerClipboard.changeCount != count { continue }
            if let id = message["window_id"] as? UInt32, windows[id] == nil { continue }
            send(message)
        }
    }
    private func pasteController(_ window: UInt32, count: Int) {
        do {
            guard capabilities.contains("clipboard.paste") else { throw ClipboardFailure.unsupported }
            guard controllerClipboard.changeCount == count,
                  let payload = try ControllerClipboard.read(controllerClipboard),
                  controllerClipboard.changeCount == count else { throw ClipboardFailure.unsupported }
            switch payload {
            case .text(let text): writeWire(["type":"clipboard.paste", "window_id":window, "text":text])
            case .bundle(let payload):
                guard capabilities.contains("clipboard.bundle") else { throw ClipboardFailure.unsupported }
                let job = beginClipboard(window: window, timeout: 310); let transfer = bulk; clipboardTransfer=transfer
                setStatusTitle("PaneFerry · 正在传输剪贴板")
                DispatchQueue.global(qos: .userInitiated).async { [weak self] in
                    let result = Result { try transfer.upload(payload) }
                    DispatchQueue.main.async {
                        guard let self = self, self.connected, self.clipboardJob == job, self.windows[window] != nil else { return }
                        switch result {
                        case .success(let id): self.writeWire(["type":"clipboard.paste.bundle", "window_id":window, "transfer_id":id]); self.finishClipboard()
                        case .failure: self.clipboardFailed()
                        }
                    }
                }
            }
        } catch { clipboardFailed() }
    }
    func send(_ message: [String: Any]) {
        guard connected else { return }
        let type = message["type"] as? String ?? ""
        if recovering && !["video.enable", "session.resume", "app.launch"].contains(type) { return }
        if type == "session.detach" { resetClickCopy() }
        if clickPasteTimer != nil && (type.hasPrefix("input.") || type.hasPrefix("clipboard.") ||
                                    type == "controller.paste" || type == "window.focus" || type.hasPrefix("window.close")) {
            if type == "input.pointer", message["button"] as? Int == 0,
               clickPasteQueue.last?["button"] as? Int == 0,
               clickPasteQueue.last?["window_id"] as? UInt32 == message["window_id"] as? UInt32 {
                clickPasteQueue.removeLast()
            }
            clickPasteQueue.append(message)
            if clickPasteQueue.count >= 64 { finishClickPaste(count: nil) }
            return
        }
        if type == "input.pointer", message["pressed"] as? Bool == true, (message["button"] as? Int ?? 0) > 0,
           let window = message["window_id"] as? UInt32 {
            windows[window]?.inputNotice = desktopInputNotice
        }
        if clipboardBusy {
            let window=message["window_id"] as? UInt32
            if type == "controller.paste", window == clipboardWindow, clipboardReading {
                clipboardDeferred=[message]; return
            }
            if type.hasPrefix("clipboard.") || type == "controller.paste" ||
               (window == clipboardWindow && (type.hasPrefix("input.") || type.hasPrefix("window.close"))) || type == "session.detach" {
                cancelClipboard()
            }
        }
        if type == "controller.paste", let window = message["window_id"] as? UInt32 {
            switch clipboardOrder.paste() {
            case .waiting(let wait):
                // Another host may be receiving the link. Check only during
                // this explicit paste, and release input in its original order.
                pasteWait = wait
                clickPasteQueue = [message]
                clickPasteTimer = Timer.scheduledTimer(withTimeInterval: 0.02, repeats: true) { [weak self] timer in
                    guard let self else { timer.invalidate(); return }
                    self.checkPasteWait()
                }
            case .ready(let count): pasteController(window, count: count)
            case .cancelled: NSSound.beep()
            }
            return
        }
        var wire = message
        let clicked = wire.removeValue(forKey: "controller_click") as? Bool == true
        if type == "input.pointer", clickCopyEnabled, message["button"] as? Int == 1,
           let window = message["window_id"] as? UInt32, windows[window] != nil,
           let pressed = message["pressed"] as? Bool {
            if pressed {
                clipboardOrder.press(window: window)
            } else if let id = clipboardOrder.release(window: window, clicked: clicked) {
                wire["copy_request_id"] = id
            }
        }
        if type.hasPrefix("clipboard.") { resetClickCopy() }
        if ["input.text.commit", "clipboard.paste", "clipboard.copy", "clipboard.cut"].contains(type) {
            guard capabilities.contains(type) else { NSSound.beep(); return }
            if ["clipboard.copy", "clipboard.cut"].contains(type), let id = message["request_id"] as? String,
               let window = message["window_id"] as? UInt32 {
                let rich = capabilities.contains("clipboard.bundle")
                let job = beginClipboard(window: window, timeout: rich ? 35 : 5, reading: true)
                do { try clipboardOrder.beginCopy(job: job, window: window, timeout: rich ? 345 : 5) }
                catch { clipboardFailed(); return }
                clipboardCopyGate.begin(id: id, window: window, timeout: rich ? 35 : 5)
                if rich { wire["type"] = "clipboard.copy.bundle"; wire["cut"] = type == "clipboard.cut" }
            }
        }
        // One attached session; bulk bytes travel in an independent transport stream.
        writeWire(wire)
    }
    func receive(_ incoming: Incoming) {
        guard !stopping else { return }
        let object = incoming.object
        guard let type = object["type"] as? String else { return }
        if type == "hello" {
            guard !ready else { return }
            capabilities = Set(object["capabilities"] as? [String] ?? [])
            guard capabilities.contains("native.h264") else {
                stopRecovery(); alert("远端不支持 H.264 视频，无法连接该窗口。", key: "native_h264_unavailable")
                return
            }
            if let limit = unsignedInteger(object["video_max_fps"]), (1...UInt64(maximumVideoFPS)).contains(limit) {
                publisherMaxVideoFPS = Int(limit)
            }
            refreshVideoFPS()
            ready = true
            updateRateMenu()
            var enable: [String: Any] = ["type":"video.enable", "codec":"h264"]
            if capabilities.contains("video.qos") {
                enable["max_fps"] = videoFPS
                enable["feedback"] = true
                configuredVideoFPS = videoFPS
            }
            let selectedColor = VideoColor.negotiate(options.videoColor, capabilities: capabilities)
            if selectedColor.isFull {
                enable["color"] = selectedColor.rawValue
            } else if options.videoColor.isFull {
                alert("远端尚不支持 4:4:4，本次使用兼容色彩模式。", key: "color_mode_unavailable")
            }
            send(enable)
            if let id = session ?? options.session { send(["type": "session.resume", "session_id": id]) }
            else if let app = options.app {
                var launch: [String: Any] = ["type": "app.launch", "app_id": app, "request_id": launchRequestID, "backend": "native"]
                if capabilities.contains("display.scale") {
                    launch["scale_factor"] = 1
                }
                send(launch)
            }
            return
        }
        if type == "video.ready" { setStatusTitle(VideoColor(rawValue: object["color"] as? String ?? "420")?.isFull == true ? "PaneFerry · 4:4:4 色彩" : "PaneFerry · H.264 视频"); return }
        if type == "video.activity.changed" { return }
        if type == "error" {
            // Display server error code, not an arbitrary message potentially containing app data.
            let code = object["code"] as? String ?? "unknown"
            if code == "resolution_limited" {
                if let number = unsignedInteger(object["window_id"]), number <= UInt32.max,
                   let host = windows[UInt32(number)] {
                    host.resolutionNotice = "超出远端采集范围，请缩小窗口或降低分辨率"
                } else {
                    stopRecovery(); alert("原窗口超过 Wayland 采集范围。请在 Ubuntu 缩小原窗口后重新连接。", key: code)
                }
                return
            }
            if ["window_size_unavailable", "window_resize_failed"].contains(code) {
                stopRecovery()
                alert(code == "window_size_unavailable" ? "应用窗口的尺寸约束超出采集范围，原会话已保留。" : "应用窗口未接受尺寸调整，请调整窗口设置后重新连接。", key: code)
                return
            }
            if ["wayland_binary_clipboard_unavailable", "wayland_cut_unavailable"].contains(code) {
                clipboardFailed()
                alert(code == "wayland_cut_unavailable" ? "当前 Wayland 窗口暂不支持远程剪切，请使用复制；远端内容未删除。" : "当前 Wayland 窗口仅支持文字剪贴板。", key: code)
                return
            }
            if code == "wayland_bridge_outdated" {
                stopRecovery(); alert("Ubuntu 仍在运行旧版窗口扩展。保存远端工作后，注销并重新登录以启用新版；当前应用不会自动关闭。", key: code); return
            }
            if ["wayland_bridge_unavailable", "wayland_bridge_failed", "wayland_capture_unavailable", "desktop_locked"].contains(code) {
                stopRecovery(); alert(code == "desktop_locked" ? "远端桌面已锁定或进入安全桌面，请在远端解锁或处理安全提示后重新连接。" : "Wayland 窗口连接未就绪。请确认 Ubuntu 已启用窗渡 GNOME 扩展，且 PipeWire 组件正常。", key: code)
                return
            }
            if code == "desktop_secrets_unavailable" {
                stopRecovery()
                alert("应用需要 Ubuntu 桌面密钥服务。请确认 Ubuntu 桌面已登录且已安装 xdg-dbus-proxy，再重新打开应用。", key: code)
                return
            }
            if ["desktop_authorization_pending", "desktop_authorization_denied", "desktop_input_paused", "desktop_input_unavailable"].contains(code) {
                // The authorization state event explains the action without a
                // blocking alert for every key pressed while consent is pending.
                if code != "desktop_authorization_pending" { NSSound.beep() }
                return
            }
            if ["input_focus_required", "input_unavailable", "input_unsupported"].contains(code) {
                let notice = code == "input_focus_required" ? "请在远端前台打开所选窗口；弹窗需另行处理" : code == "input_unavailable" ? "远端未接受输入，请检查应用权限" : "此按键暂不支持"
                if let host = activeHost() { host.inputNotice = notice; host.window.subtitle = notice }
                NSSound.beep(); return
            }
            if code == "window_unavailable" { return }
            if code == "session_controlled", recovering { connectionLost(); return }
            if ["session_expired", "session_exited"].contains(code) {
                finishSession(); return
            }
            if code == "wayland_text_unavailable" {
                // Missing text-input focus is a capability limit, not a lost
                // connection. Never open one blocking alert per typed character.
                if let number = unsignedInteger(object["window_id"]), number <= UInt32.max,
                   let host = windows[UInt32(number)] {
                    host.inputNotice = "当前输入框不支持直接输入，请使用粘贴"
                }
                setStatusTitle("PaneFerry · 请使用粘贴输入"); NSSound.beep(); return
            }
            if ["controller_text_failed", "clipboard_copy_failed", "clipboard_cut_failed", "clipboard_cut_unavailable"].contains(code) {
                setStatusTitle("PaneFerry · 输入或剪贴板失败")
                if code == "controller_text_failed" { NSSound.beep() } else { clipboardFailed() }; return
            }
            if handshakeTimer != nil { stopRecovery() }
            let safeCode = String(code.filter { $0.isASCII && ($0.isLetter || $0.isNumber || $0 == "_") }.prefix(80))
            alert("远端返回错误：" + safeCode, key: "remote:\(safeCode)"); return
        }
        if type == "session.started" || type == "session.snapshot" {
            guard let id = object["session_id"] as? String, id.count <= 128 else { return }
            if let session = session, session != id { return }
            session = id; recovering = false; reconnectAttempt = 0
            reconnectTimer?.invalidate(); reconnectTimer = nil; handshakeTimer?.invalidate(); handshakeTimer = nil
            setStatusTitle("PaneFerry · 已连接")
        }
        guard let currentSession = session, object["session_id"] as? String == currentSession else { return }
        guard let seq = unsignedInteger(object["seq"]) else { transport.disconnect(); return }
        if type == "frame" {
            guard let number = unsignedInteger(object["window_id"]), number <= UInt32.max else { return }
            let id = UInt32(number)
            guard seq > (lastVideoSequence[id] ?? 0) else { return }
            lastVideoSequence[id] = seq
            // Controls can overtake asynchronous video. Sequence order between
            // decoded windows is not wire order; lifecycle/revision checks below
            // still reject obsolete content.
            lastSequence = max(lastSequence, seq)
        } else {
            guard seq > lastSequence else { return }; lastSequence = seq
            if type == "session.snapshot" || type == "session.exited" { lastVideoSequence.removeAll() }
            if type == "window.destroyed", let number = unsignedInteger(object["window_id"]), number <= UInt32.max {
                lastVideoSequence.removeValue(forKey: UInt32(number))
            }
        }
        if type == "session.started" || type == "session.snapshot" {
            resetClickCopy()
            clickCopyEnabled = object["clipboard_click"] as? Bool == true
        }
        if type == "input.authorization" {
            let state = object["state"] as? String ?? "unavailable"
            switch state {
            case "ready": desktopInputNotice = nil
            case "pending": desktopInputNotice = "请在 Ubuntu 确认 窗渡 PaneFerry Agent 控制授权，并记住本次选择"
            case "denied": desktopInputNotice = "Ubuntu 已取消控制授权；重新连接可再次申请"
            case "paused": desktopInputNotice = "Ubuntu 暂停了输入控制，请检查远端锁屏状态"
            default: desktopInputNotice = "Ubuntu 输入授权连接不可用，请重新连接"
            }
            for host in windows.values { host.inputNotice = desktopInputNotice }
            setStatusTitle(desktopInputNotice == nil ? "PaneFerry · 已连接" : "PaneFerry · 等待 Ubuntu 授权")
            return
        }
        if type == "clipboard.click.result" {
            guard clickCopyEnabled, let id = object["request_id"] as? String,
                  let number = unsignedInteger(object["window_id"]), number <= UInt32.max,
                  windows[UInt32(number)] != nil, object["text"] is String || object["text"] is NSNull else { return }
            if clipboardOrder.resolve(id: id, window: UInt32(number), text: object["text"] as? String) {
                checkPasteWait()
            }
            return
        }
        if type == "clipboard.data" {
            guard let id = object["request_id"] as? String,
                  let number = unsignedInteger(object["window_id"]), number <= UInt32.max,
                  windows[UInt32(number)] != nil, let text = object["text"] as? String,
                  let accepted = clipboardCopyGate.accept(id: id, window: UInt32(number), text: text),
                  let job = clipboardJob else { return }
            do {
                let written = try clipboardOrder.finishCopy(job: job, window: UInt32(number)) {
                    controllerClipboard.clearContents()
                    guard controllerClipboard.setString(accepted, forType: .string) else { throw ClipboardFailure.invalid }
                }
                if !written { clipboardDeferred.removeAll() }
            } catch { clipboardFailed(); return }
            finishClipboard(); return
        }
        if type == "clipboard.bundle" {
            guard let id = object["request_id"] as? String,
                  let number = unsignedInteger(object["window_id"]), number <= UInt32.max, windows[UInt32(number)] != nil,
                  let transferID = object["transfer_id"] as? String, ClipboardBulkTransfer.validID(transferID),
                  clipboardCopyGate.claim(id: id, window: UInt32(number)), let job = clipboardJob else { return }
            clipboardTimer?.invalidate()
            clipboardTimer = Timer.scheduledTimer(withTimeInterval: 310, repeats: false) { [weak self] _ in
                guard let self = self, self.clipboardJob == job else { return }; self.clipboardFailed()
            }
            let transfer = bulk; clipboardTransfer=transfer
            let root = FileManager.default.urls(for: .cachesDirectory, in: .userDomainMask)[0].appendingPathComponent("LAN RemoteApp/Clipboard")
            let urls = controllerClipboard.readObjects(forClasses: [NSURL.self], options: [.urlReadingFileURLsOnly: true]) as? [URL] ?? []
            let pins = Set(urls.filter { $0.path.hasPrefix(root.path + "/") }.compactMap { $0.path.dropFirst(root.path.count + 1).split(separator: "/").first.map(String.init) })
            setStatusTitle("PaneFerry · 正在接收剪贴板")
            DispatchQueue.global(qos: .userInitiated).async { [weak self] in
                let result = Result { try transfer.download(transferID, into: root, protecting: pins) }
                DispatchQueue.main.async {
                    guard let self = self, self.connected, self.clipboardJob == job, self.windows[UInt32(number)] != nil else { return }
                    do {
                        let (directory, manifest) = try result.get()
                        let written = try self.clipboardOrder.finishCopy(job: job, window: UInt32(number)) {
                            try ControllerClipboard.write(directory, manifest: manifest, to: self.controllerClipboard)
                        }
                        if !written { self.clipboardDeferred.removeAll() }
                        self.finishClipboard()
                    } catch { self.clipboardFailed() }
                }
            }
            return
        }
        if type == "session.snapshot" {
            let snapshot = object["windows"] as? [[String: Any]] ?? []
            let retained = Set(snapshot.compactMap { unsignedInteger($0["window_id"]).flatMap { $0 <= UInt32.max ? UInt32($0) : nil } })
            if let window=clipboardWindow, !retained.contains(window) { cancelClipboard() }
            for id in Array(windows.keys) where !retained.contains(id) { windows.removeValue(forKey: id)?.closeLocally() }
            parents.removeAll()
            for item in snapshot { updateWindow(item, create: true) }
            attachParents()
            for host in windows.values where !host.popup { host.windowDidResize(Notification(name: NSWindow.didResizeNotification)) }
            if let host = activeHost(), host.remoteVisible { send(["type": "window.focus", "window_id": host.id]) }
            return
        }
        if type == "session.exited" {
            if !receivedWindow {
                stopRecovery()
                alert("应用在产生窗口前已退出，可能已转交给原桌面的实例。请刷新启动器的运行窗口列表后连接已有窗口。", key: "exited_before_window")
                return
            }
            finishSession(); return
        }
        guard let number = unsignedInteger(object["window_id"]), number <= UInt64(UInt32.max) else { return }
        let id = UInt32(number)
        switch type {
        case "window.created", "window.metadata":
            if updateWindow(object, create: type == "window.created") { attachParents() }
        case "window.destroyed":
            clipboardOrder.cancel(window: id)
            if clickPasteQueue.first?["window_id"] as? UInt32 == id { clearPasteWait() }
            if clipboardWindow == id { cancelClipboard() }
            windows.removeValue(forKey: id)?.closeLocally(); parents.removeValue(forKey: id)
            attachParents()
            refreshVideoFPS()
        case "frame":
            guard let host = windows[id],
                  let revision = unsignedInteger(object["geometry_revision"]), revision == host.revision else { return }
            let feedback = capabilities.contains("video.qos")
            if feedback, let skipped = incoming.supersededFrameID { advanceVideoFeedback(skipped) }
            guard let image = incoming.displayFrame,
                  image.width == host.surface.remoteWidth, image.height == host.surface.remoteHeight else { return }
            let mediaMode = VideoColor(rawValue: object["color"] as? String ?? "420")?.isFull == true ? "4:4:4 色彩" : "H.264 视频"
            let frameID = feedback ? unsignedInteger(object["frame_id"]) : nil
            let reportTiming = capabilities.contains("video.feedback.timing.v1")
            var onPresented: ((SurfaceView.Presentation) -> Void)?
            if let frameID, frameID > 0, image.sample == nil || reportTiming || VideoTiming.enabled {
                onPresented = { [weak self, weak host] result in
                    guard let self=self, let host=host, self.connected, self.windows[id] === host, host.revision == revision else { return }
                    guard result == .committed else { self.advanceVideoFeedback(frameID); return }
                    if let received = unsignedInteger(object["received_ns"]) { VideoTiming.record("mac.receive_to_commit", since: received) }
                    if let decoded = unsignedInteger(object["decode_completed_ns"]) { VideoTiming.record("mac.decode_to_commit", since: decoded) }
                    self.advanceVideoFeedback(frameID, timing: VideoFeedbackTiming(frameID: frameID,
                        received: unsignedInteger(object["received_ns"]),
                        decoding: unsignedInteger(object["decode_started_ns"]),
                        decoded: unsignedInteger(object["decode_completed_ns"]),
                        presented: DispatchTime.now().uptimeNanoseconds))
                }
            }
            let geometryChanged = host.present(image, mediaMode: mediaMode, onPresented: onPresented)
            if image.sample != nil, let frameID {
                advanceVideoFeedback(frameID, waitForCommit: reportTiming)
            }
            setStatusTitle("PaneFerry · \(mediaMode)")
            // Placement requires current pixels in both parent and child.
            if geometryChanged && !parents.isEmpty { attachParents() }
        default: break
        }
    }
    @discardableResult
    func updateWindow(_ object: [String: Any], create: Bool) -> Bool {
        guard let number = unsignedInteger(object["window_id"]), number <= UInt64(UInt32.max),
              let w = object["width"] as? Int, let h = object["height"] as? Int,
              w > 0, h > 0, w <= 4096, h <= 4096, w * h <= maximumPixels,
              let rev = unsignedInteger(object["geometry_revision"]) else { return false }
        let scaleValue = object["scale_factor"] == nil ? 1 : unsignedInteger(object["scale_factor"])
        guard let scale = scaleValue, scale <= 2, let rendering = RenderGeometry(scale: Int(scale)) else { transport.disconnect(); return false }
        let id = UInt32(number)
        guard let presentation = WindowPresentation.parse(object, width: w, height: h) else { return false }
        let parentID = unsignedInteger(object["parent_id"]).flatMap { $0 <= UInt32.max && $0 != id ? UInt32($0) : nil }
        let role = object["role"] as? String ?? "toplevel"
        let otherPixels = windows.filter { $0.key != id }.values.reduce(0) { $0 + $1.surface.remoteWidth * $1.surface.remoteHeight }
        guard otherPixels + w * h <= 16_000_000 else { transport.disconnect(); return false }
        let justCreated = windows[id] == nil
        if justCreated {
            guard create, windows.count < 64 else { return false }
            receivedWindow = true
            let host = HostedWindow(id: id, width: w, height: h, revision: rev, scale: Int(scale),
                popup: role == "popup" || (parentID != nil && presentation.overlay), disconnect: { [weak self] in
                    guard let self = self else { return }
                    self.requestDisconnect()
                }) { [weak self] in self?.send($0) }
            host.preserveSourceSize = options.pictureMode == .source
            host.desktopMode = object["surface_type"] as? String == "desktop"
            host.sessionMode = object["surface_type"] as? String == "session"
            windows[id] = host
            host.activateOnShow = !options.backgroundStart
            host.inputNotice = desktopInputNotice
            host.onScreenChange = { [weak self] in self?.refreshVideoFPS() }
            host.onLayoutChange = { [weak self] in self?.attachParents() }
            host.onActivityChange = { [weak self] in
                guard let self = self else { return }
                if self.activeHost() != nil { self.onFocus?() }
                self.refreshVideoActivity()
            }
        }
        guard let host = windows[id], rev >= host.revision else { return false }
        let layoutChanged = justCreated || parents[id] != parentID || host.presentation != presentation ||
            host.popup != (role == "popup" || (parentID != nil && presentation.overlay)) ||
            host.surface.remoteWidth != w || host.surface.remoteHeight != h || host.rendering.scale != rendering.scale
        host.networkLatency = networkLatency.state
        host.applyPresentation(presentation, related: parentID != nil, role: role)
        host.surface.transmit = { [weak self] in self?.send($0) }
        host.surface.requestControllerPaste = { [weak self] in self?.send(["type":"controller.paste", "window_id":id]) }
        host.surface.controllerTextEnabled = capabilities.contains("input.text.commit")
        host.surface.controllerPasteEnabled = capabilities.contains("clipboard.paste")
        host.surface.controllerCopyEnabled = capabilities.contains("clipboard.copy")
        host.surface.controllerCutEnabled = capabilities.contains("clipboard.cut")
        host.surface.remoteClipboardShortcuts = capabilities.contains("clipboard.remote-only")
        host.revision = rev
        host.scaleMode = object["scale_mode"] as? String ?? "unknown"
        host.window.title = String((object["title"] as? String ?? "Linux 应用").prefix(512))
        host.applyRemoteGeometry(width: w, height: h, rendering: rendering, initial: justCreated)
        if let parent = parentID { parents[id] = parent; host.relatedWindow = true }
        else { parents.removeValue(forKey: id); host.relatedWindow = false; host.window.parent?.removeChildWindow(host.window) }
        let visible = object["visible"] as? Bool ?? true
        let visibilityChanged = visible != host.remoteVisible
        host.applyRemoteVisibility(visible)
        if visibilityChanged { refreshVideoFPS() }
        if justCreated, visible, parentID == nil, !host.popup, !options.backgroundStart, options.pictureMode == .adapt, ["toplevel", "desktop"].contains(role) {
            DispatchQueue.main.async { [weak host] in host?.fitToScreen() }
        }
        return layoutChanged || visibilityChanged
    }
    func attachParents() {
        guard !layingOutWindows else { return }
        layingOutWindows = true
        defer { layingOutWindows = false }
        let ordered = windows.keys.sorted {
            let a = windows[$0]?.presentation?.order ?? 0, b = windows[$1]?.presentation?.order ?? 0
            return a == b ? $0 < $1 : a < b
        }
        // Some toolkits report every menu in a cascade as a direct transient
        // of the same owner. Keep that explicitly scoped menu scene in one
        // coordinate system when its first menu is shifted or locally scrolled.
        // This changes presentation only, never authorization or parent IDs.
        var menuAnchors: [UInt32: UInt32] = [:]
        for id in ordered {
            if let host = windows[id], host.popup, host.remoteVisible,
               ["menu", "popup"].contains(host.presentation?.kind ?? ""),
               let parent = parents[id], menuAnchors[parent] == nil {
                menuAnchors[parent] = id
            }
        }
        var visited = Set<UInt32>(), visiting = Set<UInt32>()
        @discardableResult func place(_ id: UInt32) -> Bool {
            guard let child = windows[id] else { return false }
            if visited.contains(id) { return child.window.isVisible && !child.window.isMiniaturized }
            guard visiting.insert(id).inserted else { return false }
            defer { visiting.remove(id); visited.insert(id) }
            guard let parentID = parents[id] else {
                if child.popup { child.window.orderOut(nil); return false }
                return child.remoteVisible && child.window.isVisible && !child.window.isMiniaturized
            }
            guard place(parentID), let parent = windows[parentID] else {
                child.window.parent?.removeChildWindow(child.window); child.window.orderOut(nil); return false
            }
            if child.window.parent !== parent.window {
                child.window.parent?.removeChildWindow(child.window)
                parent.window.addChildWindow(child.window, ordered: .above)
            }
            var offset = CGPoint.zero
            if child.popup, ["menu", "popup"].contains(child.presentation?.kind ?? ""),
               let anchorID = menuAnchors[parentID], anchorID != id, place(anchorID),
               let anchor = windows[anchorID] {
                offset = anchor.sceneDisplacement(relativeTo: parent)
            }
            child.place(relativeTo: parent, available: true, sceneOffset: offset)
            return child.window.isVisible
        }
        var stacking: [UInt32: [UInt32]] = [:]
        for id in ordered {
            guard place(id), let parentID = parents[id] else { continue }
            stacking[parentID, default: []].append(id)
        }
        // Reordering native windows for every video frame adds WindowServer
        // work even when the source hierarchy has not changed.
        for (parentID, ids) in stacking where childStacking[parentID] != ids {
            for (lower, upper) in zip(ids, ids.dropFirst()) {
                if let below = windows[lower], let above = windows[upper] {
                    above.window.order(.above, relativeTo: below.window.windowNumber)
                }
            }
        }
        childStacking = stacking
    }
    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool { false }
    func applicationShouldTerminate(_ sender: NSApplication) -> NSApplication.TerminateReply {
        detachSession { sender.reply(toApplicationShouldTerminate: true) }
        return .terminateLater
    }
    func detachSession(completion: @escaping () -> Void) {
        notice.dismiss()
        for host in windows.values { host.surface.releaseInput() }
        send(["type": "session.detach"])
        // An intentional detach can finish the bridge before AppKit completes quit.
        resetVideoFeedback()
        stopping = true; reconnectTimer?.invalidate(); reconnectTimer = nil; handshakeTimer?.invalidate(); handshakeTimer = nil
        networkMonitor?.cancel(); networkMonitor = nil
        connected = false; clipboardTransfer?.cancel(); clipboardTransfer=nil; clipboardJob = nil; clipboardTimer?.invalidate(); clipboardDeferred.removeAll()
        statusTimer?.invalidate(); statusTimer = nil
        // Give the serial write queue a brief opportunity, then close local transport only.
        // AppKit may enter a nested termination loop before this main-queue
        // callback returns. A run-loop timer can reply there; another main-queue
        // block cannot run until the outer callback has finished.
        let timer = Timer(timeInterval: 0.2, repeats: false) { [weak self] _ in
            self?.transport.disconnect()
            completion()
        }
        RunLoop.main.add(timer, forMode: .common)
    }
    func applicationWillTerminate(_ notification: Notification) { stopping = true; notice.dismiss(); NotificationCenter.default.removeObserver(self); networkMonitor?.cancel(); reconnectTimer?.invalidate(); handshakeTimer?.invalidate(); statusTimer?.invalidate(); resetVideoFeedback(); transport.disconnect() }
}

// WINDOWHOST_ENTRYPOINT
let application = NSApplication.shared
var applicationDelegate: NSObject?
do {
    let options = try Options.parse(Array(CommandLine.arguments.dropFirst()))
    let icon = options.iconFromStdin ? ApplicationIcon.read(from: .standardInput) : nil
    if options.applicationGroup != nil {
        let group = try ApplicationGroup(options: options, icon: icon ?? ApplicationIcon.fallback())
        applicationDelegate = group; application.delegate = group
    } else {
        let session = AppDelegate(options: options, applicationIcon: icon ?? ApplicationIcon.fallback())
        applicationDelegate = session; application.delegate = session
    }
    application.run()
} catch HostError.message(let message) {
    FileHandle.standardError.write(Data((message + "\n").utf8)); exit(2)
} catch {
    FileHandle.standardError.write(Data("无法启动 WindowHost\n".utf8)); exit(2)
}
