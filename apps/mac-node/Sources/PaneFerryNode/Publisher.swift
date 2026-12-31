import AppKit
import ScreenCaptureKit
import ApplicationServices
import CryptoKit
import Darwin

struct PublishedApp {
    let id:String, name:String, url:URL, bundleID:String
    @MainActor func publicValue(icons: AppIconCache, concurrent: Bool = false) -> [String:Any] {
        var entry: [String:Any] = ["id":id,"name":name,"description":"Mac 本机应用","source":"desktop","icon_png":icons.png(for: url) ?? NSNull()]
        if concurrent { entry["launch_modes"] = ["desktop","isolated"] }
        return entry
    }
}
@MainActor final class AppIconCache {
    private var entries: [URL: (modified: Date, png: String?)] = [:]
    private let render: (URL) -> String?
    init(render: @escaping (URL) -> String? = renderIcon) { self.render = render }

    func png(for url: URL) -> String? {
        // URLs from the directory enumerator may cache resource values.
        // Read the live modification time before reusing a rendered icon.
        guard let attrs = try? FileManager.default.attributesOfItem(atPath: url.path),
              let modified = attrs[.modificationDate] as? Date else {
            entries.removeValue(forKey: url)
            return nil
        }
        if let entry = entries[url], entry.modified == modified { return entry.png }
        let png = render(url)
        if entries.count >= 512, entries[url] == nil, let oldest = entries.keys.first {
            entries.removeValue(forKey: oldest)
        }
        entries[url] = (modified, png)
        return png
    }
}
private func renderIcon(_ url:URL) -> String? {
    let image=NSWorkspace.shared.icon(forFile:url.path)
    for size in [64,48,32] {
        guard let bitmap=NSBitmapImageRep(bitmapDataPlanes:nil,pixelsWide:size,pixelsHigh:size,bitsPerSample:8,samplesPerPixel:4,
            hasAlpha:true,isPlanar:false,colorSpaceName:.deviceRGB,bytesPerRow:0,bitsPerPixel:0) else { continue }
        NSGraphicsContext.saveGraphicsState();NSGraphicsContext.current=NSGraphicsContext(bitmapImageRep:bitmap)
        image.draw(in:NSRect(x:0,y:0,width:size,height:size));NSGraphicsContext.restoreGraphicsState()
        if let data=bitmap.representation(using:.png,properties:[:]),data.count<=12*1024 { return data.base64EncodedString() }
    }
    return nil
}
func receivedApplication(_ url:URL, _ bundleID:String) -> Bool {
    let path=url.resolvingSymlinksInPath().standardized.path
    return bundleID.hasPrefix("io.lanremoteapp.") || bundleID.hasPrefix("local.lanremoteapp.")
        || path.contains("/io.lanremoteapp.launcher/WindowHosts/")
        || bundleID == "com.apple.loginwindow" || bundleID == "com.apple.SecurityAgent"
}
func plistFlag(_ value: Any?) -> Bool {
    if let number = value as? NSNumber { return number.boolValue }
    guard let string = value as? String else { return false }
    return ["1", "true", "yes"].contains(string.trimmingCharacters(in: .whitespacesAndNewlines).lowercased())
}

func isPublishableAppBundle(url: URL, info: [String: Any], bundleID: String) -> Bool {
    guard !bundleID.isEmpty, !receivedApplication(url, bundleID),
          !(info["NSExtension"] is [String: Any]),
          !["LSUIElement", "LSBackgroundOnly", "NSUIElement"].contains(where: { plistFlag(info[$0]) })
    else { return false }
    // Check both the directory entry and its destination, including aliases to helpers.
    for location in [url.standardizedFileURL, url.resolvingSymlinksInPath().standardizedFileURL] {
        let path = location.path.lowercased()
        guard location.pathExtension.lowercased() == "app", !path.contains(".app/"),
              !path.hasPrefix("/system/library/"), !path.hasPrefix("/library/application support/")
        else { return false }
    }
    return true
}

func applicationCatalog(_ candidates: [PublishedApp], runningPaths: Set<String>, userApplications: URL) -> [String: PublishedApp] {
    // scan() must still match the actual running bundle by path, never by bundle ID alone.
    func priority(_ app: PublishedApp) -> (Int, Int, String) {
        let path = app.url.path
        let installed = path.hasPrefix("/Applications/") || path.hasPrefix(userApplications.path + "/")
        return (runningPaths.contains(path) ? 0 : 1, installed ? 0 : 1, path)
    }
    var seen = Set<String>(), result = [String: PublishedApp]()
    for app in candidates.sorted(by: { priority($0) < priority($1) }) where seen.insert(app.bundleID).inserted {
        result[app.id] = app
        if result.count >= 512 { break }
    }
    return result
}

func installedApps() -> [String:PublishedApp] {
    let userApplications = FileManager.default.homeDirectoryForCurrentUser.appendingPathComponent("Applications")
    let roots=[URL(fileURLWithPath:"/Applications"),URL(fileURLWithPath:"/System/Applications"),
        URL(fileURLWithPath:"/System/Applications/Utilities"),userApplications]
    var urls=Set<URL>()
    for root in roots {
        guard let iterator=FileManager.default.enumerator(at:root,includingPropertiesForKeys:[.isDirectoryKey],options:[.skipsHiddenFiles,.skipsPackageDescendants]) else { continue }
        for case let url as URL in iterator where url.pathExtension.lowercased() == "app" { urls.insert(url) }
    }
    var runningPaths = Set<String>()
    for app in NSWorkspace.shared.runningApplications where app.activationPolicy == .regular {
        guard let url = app.bundleURL, url.pathExtension.lowercased() == "app" else { continue }
        urls.insert(url)
        runningPaths.insert(url.path)
    }
    let candidates = urls.compactMap { url -> PublishedApp? in
        guard let bundle = Bundle(url: url), let id = bundle.bundleIdentifier, let info = bundle.infoDictionary,
              isPublishableAppBundle(url: url, info: info, bundleID: id) else { return nil }
        let hash=SHA256.hash(data:Data((id+"\n"+url.resolvingSymlinksInPath().path).utf8)).prefix(16).map{String(format:"%02x",$0)}.joined()
        let key="desktop-\(hash)"
        let name=(bundle.object(forInfoDictionaryKey:"CFBundleDisplayName") as? String)
            ?? (bundle.object(forInfoDictionaryKey:"CFBundleName") as? String) ?? url.deletingPathExtension().lastPathComponent
        return PublishedApp(id:key,name:String(name.prefix(256)),url:url,bundleID:id)
    }
    return applicationCatalog(candidates, runningPaths: runningPaths, userApplications: userApplications)
}

struct WindowListEntry {
    let id: String, windowID: UInt32, app: PublishedApp, title: String, isOnScreen: Bool, size: CGSize
    let sessionID: String?, controlled: Bool, openable: Bool
    init(id: String, windowID: UInt32, app: PublishedApp, title: String, isOnScreen: Bool, size: CGSize,
         sessionID: String?, controlled: Bool, openable: Bool = true) {
        self.id = id; self.windowID = windowID; self.app = app; self.title = title
        self.isOnScreen = isOnScreen; self.size = size; self.sessionID = sessionID
        self.controlled = controlled; self.openable = openable
    }
    var trimmedTitle: String { title.trimmingCharacters(in: .whitespacesAndNewlines) }
    var hasTitle: Bool { !trimmedTitle.isEmpty }

    @MainActor func publicValue(icons: AppIconCache?, focusedWindowID: CGWindowID? = nil) -> [String: Any] {
        ["id":id, "window_id":windowID, "app_id":app.id, "name":app.name, "title":String(title.prefix(512)),
         "width":Int(size.width.rounded()), "height":Int(size.height.rounded()),
         "icon_png":icons?.png(for:app.url) ?? NSNull(), "minimized":!isOnScreen,
         "focused":isOnScreen && windowID == focusedWindowID,
         "controlled":controlled, "session_id":sessionID ?? NSNull()]
    }
}

private typealias AXUIElementGetWindowFn = @convention(c) (AXUIElement, UnsafeMutablePointer<CGWindowID>) -> AXError
private let axUIElementGetWindow: AXUIElementGetWindowFn? = {
    guard let symbol = dlsym(UnsafeMutableRawPointer(bitPattern: -2), "_AXUIElementGetWindow") else { return nil }
    return unsafeBitCast(symbol, to: AXUIElementGetWindowFn.self)
}()

func axWindowID(_ element: AXUIElement) -> UInt32? {
    guard let getID = axUIElementGetWindow else { return nil }
    var id: CGWindowID = 0
    return getID(element, &id) == .success && id != 0 ? id : nil
}

struct AXWindowCandidate {
    let windowID: UInt32?, frame: CGRect?, title: String?
}

/// Resolve an AX window by exact CGWindowID first, then unique frame match,
/// disambiguating stacked identical-frame windows by non-empty title.
func matchAXWindowIndex(
    candidates: [AXWindowCandidate],
    targetWindowID: UInt32,
    targetFrame: CGRect,
    targetTitle: String?
) -> Int? {
    let idMatches = candidates.indices.filter { candidates[$0].windowID == targetWindowID }
    if idMatches.count == 1 { return idMatches[0] }
    let frameMatches = candidates.indices.filter {
        guard let frame = candidates[$0].frame else { return false }
        return abs(frame.minX - targetFrame.minX) < 3 && abs(frame.minY - targetFrame.minY) < 3
            && abs(frame.width - targetFrame.width) < 3 && abs(frame.height - targetFrame.height) < 3
    }
    if frameMatches.count == 1 { return frameMatches[0] }
    if frameMatches.count > 1, let expected = targetTitle?.trimmingCharacters(in: .whitespacesAndNewlines), !expected.isEmpty {
        let titleMatches = frameMatches.filter {
            candidates[$0].title?.trimmingCharacters(in: .whitespacesAndNewlines) == expected
        }
        if titleMatches.count == 1 { return titleMatches[0] }
    }
    return nil
}

/// Snapshot AX window metadata once per PID so window.list can tell real
/// minimized/other-Space windows apart from hidden orderOut/backing windows.
final class AXWindowSnapshot {
    private let trusted = AXIsProcessTrusted()
    private var candidatesByPID = [pid_t: [AXWindowCandidate]]()

    // Only the frontmost application's exact AX window ID establishes focus.
    @MainActor func focusedWindowID() -> CGWindowID? {
        guard trusted, let frontmost = NSWorkspace.shared.frontmostApplication else { return nil }
        let app = AXUIElementCreateApplication(frontmost.processIdentifier)
        AXUIElementSetMessagingTimeout(app, 0.1)
        var value: CFTypeRef?
        guard AXUIElementCopyAttributeValue(app, kAXFocusedWindowAttribute as CFString, &value) == .success,
              let value, CFGetTypeID(value) == AXUIElementGetTypeID() else { return nil }
        return axWindowID(value as! AXUIElement)
    }

    func isOpenable(pid: pid_t, windowID: UInt32, frame: CGRect, title: String?) -> Bool {
        guard trusted else { return true }
        let candidates: [AXWindowCandidate]
        if let cached = candidatesByPID[pid] {
            candidates = cached
        } else {
            let app = AXUIElementCreateApplication(pid)
            var values: CFTypeRef?
            var loaded = [AXWindowCandidate]()
            if AXUIElementCopyAttributeValue(app, kAXWindowsAttribute as CFString, &values) == .success,
               let windows = values as? [AXUIElement] {
                for window in windows {
                    var p: CFTypeRef?, s: CFTypeRef?, t: CFTypeRef?
                    var rect: CGRect?
                    if AXUIElementCopyAttributeValue(window, kAXPositionAttribute as CFString, &p) == .success,
                       AXUIElementCopyAttributeValue(window, kAXSizeAttribute as CFString, &s) == .success,
                       let p = p, let s = s,
                       CFGetTypeID(p) == AXValueGetTypeID(), CFGetTypeID(s) == AXValueGetTypeID() {
                        var point = CGPoint.zero, size = CGSize.zero
                        AXValueGetValue(p as! AXValue, .cgPoint, &point)
                        AXValueGetValue(s as! AXValue, .cgSize, &size)
                        rect = CGRect(origin: point, size: size)
                    }
                    let axTitle = AXUIElementCopyAttributeValue(window, kAXTitleAttribute as CFString, &t) == .success
                        ? (t as? String) : nil
                    loaded.append(AXWindowCandidate(windowID: axWindowID(window), frame: rect, title: axTitle))
                }
            }
            candidatesByPID[pid] = loaded
            candidates = loaded
        }
        return matchAXWindowIndex(
            candidates: candidates,
            targetWindowID: windowID,
            targetFrame: frame,
            targetTitle: title
        ) != nil
    }
}

// Presentation only. scan() must retain the full set for child discovery and session refresh.
func filterDisplayableWindows(_ windows: [WindowListEntry]) -> [WindowListEntry] {
    struct TitleKey: Hashable { let appID: String; let title: String }
    let titled = windows.filter { $0.hasTitle && ($0.isOnScreen || $0.sessionID != nil || $0.openable) }
    let onScreenTitled = titled.filter(\.isOnScreen)
    let onScreenKeys = Set(onScreenTitled.map { TitleKey(appID: $0.app.id, title: $0.trimmedTitle) })
    var offScreenKeep = [WindowListEntry]()
    var offScreenByKey = [TitleKey: WindowListEntry]()
    for window in titled where !window.isOnScreen {
        if window.sessionID != nil {
            offScreenKeep.append(window)
            continue
        }
        let key = TitleKey(appID: window.app.id, title: window.trimmedTitle)
        if onScreenKeys.contains(key) { continue }
        if let other = offScreenByKey[key] {
            let area = window.size.width * window.size.height
            let otherArea = other.size.width * other.size.height
            if area < otherArea || (area == otherArea && window.windowID > other.windowID) { continue }
        }
        offScreenByKey[key] = window
    }
    let keptTitled = onScreenTitled + offScreenKeep + offScreenByKey.values
    let titledApps = Set(keptTitled.map { $0.app.id })
    var fallbacks = [String: WindowListEntry]()
    for window in windows where window.isOnScreen && !titledApps.contains(window.app.id)
        && window.size.width >= 200 && window.size.height >= 120 {
        if let other = fallbacks[window.app.id] {
            let area = window.size.width * window.size.height
            let otherArea = other.size.width * other.size.height
            if area < otherArea || (area == otherArea && window.windowID > other.windowID) { continue }
        }
        fallbacks[window.app.id] = window
    }
    return (keptTitled + fallbacks.values).sorted {
        if $0.isOnScreen != $1.isOnScreen { return $0.isOnScreen }
        return ($0.app.name, $0.title, $0.windowID) < ($1.app.name, $1.title, $1.windowID)
    }
}
struct Target {
    let window:SCWindow, application:NSRunningApplication, app:PublishedApp
    let identity:ProcessIdentity, rootEligible:Bool
    var id:String { "window-\(window.windowID)-\(identity.pid)-\(identity.started)" }
    var windowIdentity: WindowIdentity {
        WindowIdentity(pid:identity.pid, started:identity.started,
                       bundle_id:application.bundleIdentifier ?? "", window_id:window.windowID)
    }
}
// PID delivery needs both screen and window-local coordinates. AppKit's factory
// supplies the receiving-window header; CGEventSetLocation alone overwrites the
// hit-test location. Resolve the window-local setter at runtime and fail closed
// if this OS does not support it. Events are never posted to a global event tap.
private typealias SetWindowLocation=@convention(c)(CGEvent,CGPoint)->Void
private let setWindowLocation:SetWindowLocation? = {
    guard let symbol=dlsym(UnsafeMutableRawPointer(bitPattern:-2),"CGEventSetWindowLocation") else { return nil }
    return unsafeBitCast(symbol,to:SetWindowLocation.self)
}()
func targetPointerEvent(_ event:CGEvent,windowID:UInt32,frame:CGRect,location:CGPoint) -> CGEvent? {
    guard let setLocation=setWindowLocation else { return nil }
    event.setIntegerValueField(.mouseEventWindowUnderMousePointer,value:Int64(windowID))
    event.setIntegerValueField(.mouseEventWindowUnderMousePointerThatCanHandleThisEvent,value:Int64(windowID))
    event.location=CGPoint(x:frame.minX+location.x,y:frame.minY+location.y)
    setLocation(event,location)
    return event
}
func windowMouseEvent(_ type:NSEvent.EventType,windowID:UInt32,frame:CGRect,location:CGPoint,flags:CGEventFlags,button:CGMouseButton,number:Int,pressure:Float,clickCount:Int=1) -> CGEvent? {
    let base=CGPoint(x:location.x,y:frame.height-location.y)
    guard let native=NSEvent.mouseEvent(with:type,location:base,modifierFlags:NSEvent.ModifierFlags(rawValue:UInt(flags.rawValue)),
        timestamp:ProcessInfo.processInfo.systemUptime,windowNumber:Int(windowID),context:nil,eventNumber:number,clickCount:clickCount,pressure:pressure),
        let event=native.cgEvent else { return nil }
    event.setIntegerValueField(.mouseEventButtonNumber,value:Int64(button.rawValue))
    event.setIntegerValueField(.mouseEventSubtype,value:3)
    return targetPointerEvent(event,windowID:windowID,frame:frame,location:location)
}
func windowScrollEvent(windowID:UInt32,frame:CGRect,location:CGPoint,flags:CGEventFlags,vertical:Int32,horizontal:Int32) -> CGEvent? {
    guard let event=CGEvent(scrollWheelEvent2Source:nil,units:.line,wheelCount:2,wheel1:vertical,wheel2:horizontal,wheel3:0) else { return nil }
    // Scroll has no NSEvent factory; this is the receiving-window header filled
    // by that factory for mouse events, separate from the hit-test window tags.
    guard let windowField=CGEventField(rawValue:51) else { return nil }
    event.setIntegerValueField(windowField,value:Int64(windowID));event.flags=flags
    return targetPointerEvent(event,windowID:windowID,frame:frame,location:location)
}
struct MouseClickSequence {
    private var serial=0, lastButton=0, lastCount=0
    private var lastTime:TimeInterval = -Double.infinity
    private var lastPoint=CGPoint.zero
    private var held=[Int:(number:Int,count:Int)]()
    mutating func event(button:Int, pressed:Bool, point:CGPoint, now:TimeInterval, interval:TimeInterval) -> (number:Int,count:Int)? {
        if !pressed { return held.removeValue(forKey:button) }
        if let existing=held[button] { return existing }
        serial=serial%Int(Int32.max)+1
        let repeated=button==lastButton && now>=lastTime && now-lastTime<=interval && hypot(point.x-lastPoint.x,point.y-lastPoint.y)<=4
        let count=repeated ? min(3,lastCount+1):1
        lastButton=button;lastCount=count;lastTime=now;lastPoint=point
        held[button]=(serial,count);return held[button]
    }
}
// Event construction is shared. Only the authorized target chooses the delivery API.
func modifierFlags(_ keys: Set<String>) -> CGEventFlags {
    var result=CGEventFlags()
    if keys.contains("Control_L") || keys.contains("Control_R") { result.insert(.maskCommand) }
    if keys.contains("Super_L") || keys.contains("Super_R") { result.insert(.maskControl) }
    if keys.contains("Alt_L") || keys.contains("Alt_R") { result.insert(.maskAlternate) }
    if keys.contains("Shift_L") || keys.contains("Shift_R") { result.insert(.maskShift) }
    return result
}
private let logicalKeys:[String:CGKeyCode] = ["a":0,"s":1,"d":2,"f":3,"h":4,"g":5,"z":6,"x":7,"c":8,"v":9,"b":11,"q":12,"w":13,"e":14,"r":15,"y":16,"t":17,
    "1":18,"2":19,"3":20,"4":21,"6":22,"5":23,"equal":24,"9":25,"7":26,"minus":27,"8":28,"0":29,"bracketright":30,"o":31,"u":32,"bracketleft":33,"i":34,"p":35,
    "Return":36,"l":37,"j":38,"apostrophe":39,"k":40,"semicolon":41,"backslash":42,"comma":43,"slash":44,"n":45,"m":46,"period":47,"Tab":48,"space":49,"grave":50,
    "BackSpace":51,"Escape":53,"Super_L":59,"Super_R":62,"Control_L":55,"Control_R":54,"Shift_L":56,"Shift_R":60,"Alt_L":58,"Alt_R":61,
    "Left":123,"Right":124,"Down":125,"Up":126,"Home":115,"End":119,"Page_Up":116,"Page_Down":121,"Delete":117,"F1":122,"F2":120,"F3":99,"F4":118,"F5":96,"F6":97,"F7":98,"F8":100,"F9":101,"F10":109,"F11":103,"F12":111]
func logicalKeyCode(_ key: String) throws -> CGKeyCode {
    guard let code = logicalKeys[key.lowercased()] ?? logicalKeys[key] else { throw NodeError.input_unsupported }
    return code
}
func sendTextEvents(_ text: String, post: (CGEvent) -> Void) throws {
    guard !text.isEmpty, text.utf8.count <= 8192, !text.contains("\0") else { throw NodeError.invalid_request }
    let utf16=Array(text.utf16)
    var start=0
    while start<utf16.count {
        var end=min(start+16,utf16.count)
        if end<utf16.count && (0xD800...0xDBFF).contains(utf16[end-1]) { end-=1 }
        let part=Array(utf16[start..<end]);start=end
        for down in [true,false] {
            guard let event=CGEvent(keyboardEventSource:nil,virtualKey:0,keyDown:down) else { throw NodeError.input_unsupported }
            event.flags=[];part.withUnsafeBufferPointer { event.keyboardSetUnicodeString(stringLength:part.count,unicodeString:$0.baseAddress!) }
            post(event)
        }
    }
}
func sendCommandShortcut(_ code: CGKeyCode, post: (CGEvent) -> Void) throws {
    guard let down = CGEvent(keyboardEventSource: nil, virtualKey: code, keyDown: true),
          let up = CGEvent(keyboardEventSource: nil, virtualKey: code, keyDown: false) else {
        throw NodeError.input_unsupported
    }
    for event in [down, up] {
        event.flags = .maskCommand
        post(event)
    }
}

@MainActor protocol PublishedInput: AnyObject {
    func ensureInput() throws
    func pointer(_ x: Int, _ y: Int, _ button: Int, _ pressed: Bool) throws
    func keyEvent(_ key: String, _ pressed: Bool) throws
    func text(_ text: String) throws
    func shortcut(_ code: CGKeyCode) throws
}

// A verified window can receive PID-targeted events even when its app
// implements AXMain or AXFocusedWindow as a read-only attribute. Never
// raise the window or activate the application as a fallback here.
@MainActor func requestInProcessFocus(
    _ window: AXUIElement, pid: pid_t,
    set: (AXUIElement, CFString, CFTypeRef) -> AXError = AXUIElementSetAttributeValue
) {
    _ = set(window, kAXMainAttribute as CFString, kCFBooleanTrue)
    _ = set(AXUIElementCreateApplication(pid), kAXFocusedWindowAttribute as CFString, window)
}

final class PublishedWindow: PublishedInput {
    var target:Target
    let parentID:UInt32?, rootApplication:NSRunningApplication
    var revision:UInt64=1
    var width=1, height=1, backingScale=1
    var keys=Set<String>(), buttons=Set<Int>()
    var pointerSerial=0
    var clicks=MouseClickSequence()
    var measuredFrame = CGRect.zero
    var lastFrame:CGRect
    init(_ target:Target,parentID:UInt32? = nil,rootApplication:NSRunningApplication? = nil) {
        self.target=target;self.parentID=parentID;self.rootApplication=rootApplication ?? target.application
        lastFrame=target.window.frame
        measure(budget: pixelLimit)
    }
    func measure(budget: Int) {
        measuredFrame = lastFrame
        (width, height, backingScale) = Self.captureGeometry(lastFrame, budget:budget, screens:WindowScreen.screens())
    }
    static func captureGeometry(_ frame: CGRect, budget: Int, screens: [WindowScreen]) -> (width:Int, height:Int, scale:Int) {
        let density = WindowScreen.backingScreen(frame, in:screens)?.density ?? 1
        let scale = min(density, 4096 / max(1, frame.width, frame.height),
                        sqrt(Double(min(pixelLimit, budget)) / max(1, frame.width * frame.height)))
        return (max(1, Int(frame.width * scale)), max(1, Int(frame.height * scale)), density >= 1.5 ? 2 : 1)
    }
    var metadata:[String:Any] {
        ["type":"window.created","window_id":target.window.windowID,"parent_id":parentID as Any? ?? NSNull(),"title":String((target.window.title ?? target.app.name).prefix(512)),
         "role":parentID == nil ? "toplevel":"dialog","x":0,"y":0,"width":width,"height":height,"scale_factor":backingScale,"scale_mode":"source","geometry_revision":revision,"visible":target.window.isOnScreen]
    }
    func valid() -> Bool {
        guard !target.application.isTerminated, target.identity.current,
              !receivedApplication(target.application.bundleURL ?? target.app.url,target.application.bundleIdentifier ?? "") else { return false }
        guard let list=CGWindowListCopyWindowInfo([.optionIncludingWindow,.excludeDesktopElements],target.window.windowID) as? [[String:Any]],
            let value=list.first, value[kCGWindowOwnerPID as String] as? Int32 == target.application.processIdentifier,
            let bounds=value[kCGWindowBounds as String] as? [String:Any],
            let frame=CGRect(dictionaryRepresentation:bounds as CFDictionary) else { return false }
        lastFrame=frame
        return true
    }
    func axWindow() throws -> AXUIElement {
        guard valid(), AXIsProcessTrusted() else { throw NodeError.accessibility_required }
        let app=AXUIElementCreateApplication(target.application.processIdentifier)
        var values:CFTypeRef?
        guard AXUIElementCopyAttributeValue(app,kAXWindowsAttribute as CFString,&values) == .success,
              let windows=values as? [AXUIElement] else { throw NodeError.window_unavailable }
        let candidates = windows.map { window -> AXWindowCandidate in
            var p: CFTypeRef?, s: CFTypeRef?, t: CFTypeRef?
            var rect: CGRect?
            if AXUIElementCopyAttributeValue(window, kAXPositionAttribute as CFString, &p) == .success,
               AXUIElementCopyAttributeValue(window, kAXSizeAttribute as CFString, &s) == .success,
               let p = p, let s = s,
               CFGetTypeID(p) == AXValueGetTypeID(), CFGetTypeID(s) == AXValueGetTypeID() {
                var point = CGPoint.zero, size = CGSize.zero
                AXValueGetValue(p as! AXValue, .cgPoint, &point)
                AXValueGetValue(s as! AXValue, .cgSize, &size)
                rect = CGRect(origin: point, size: size)
            }
            let axTitle = AXUIElementCopyAttributeValue(window, kAXTitleAttribute as CFString, &t) == .success
                ? (t as? String) : nil
            return AXWindowCandidate(windowID: axWindowID(window), frame: rect, title: axTitle)
        }
        guard let index = matchAXWindowIndex(
            candidates: candidates,
            targetWindowID: target.window.windowID,
            targetFrame: lastFrame,
            targetTitle: target.window.title
        ) else { throw NodeError.window_unavailable }
        return windows[index]
    }
    func focusInProcess() throws {
        let target = try AXTarget(self, exact:true)
        requestInProcessFocus(target.window, pid:target.identity.pid)
    }
    func focus(allowRootFallback: Bool) throws -> NSRunningApplication {
        let window=try axWindow()
        guard allowRootFallback || axWindowID(window) == target.window.windowID else { throw NodeError.window_unavailable }
        // Accessory apps may own their own key window and Edit menu. Activating
        // only the main process makes their text shortcuts miss that responder.
        var activation = target.application
        if !activation.activate(options:[]) {
            guard allowRootFallback, activation !== rootApplication else { throw NodeError.window_unavailable }
            activation = rootApplication
            activation.activate(options:[])
        }
        let app=AXUIElementCreateApplication(target.application.processIdentifier)
        AXUIElementSetAttributeValue(app,kAXFocusedWindowAttribute as CFString,window)
        guard AXUIElementPerformAction(window,kAXRaiseAction as CFString) == .success else { throw NodeError.window_unavailable }
        return activation
    }
    func release() {
        for key in keys { try? keyEvent(key,false) }; keys.removeAll()
        for button in buttons { try? pointer(0,0,button,false) }; buttons.removeAll()
    }
    func ensureInput() throws {
        guard valid() else { throw NodeError.session_exited }
        guard AXIsProcessTrusted() else { throw NodeError.accessibility_required }
        guard !desktopLocked() else { throw NodeError.desktop_locked }
    }
    func pointer(_ x:Int,_ y:Int,_ button:Int,_ pressed:Bool) throws {
        if pressed || button == 0 { try ensureInput() }
        else { guard valid() else { throw NodeError.session_exited } }
        guard x>=0,y>=0,x<width,y<height,(0...7).contains(button) else { throw NodeError.invalid_request }
        let point=CGPoint(x:Double(x)*lastFrame.width/Double(width),y:Double(y)*lastFrame.height/Double(height))
        pointerSerial=pointerSerial%Int(Int32.max)+1
        if (4...7).contains(button) {
            if pressed {
                guard let moved=windowMouseEvent(.mouseMoved,windowID:target.window.windowID,frame:lastFrame,location:point,flags:flags,button:.left,number:pointerSerial,pressure:0),
                    let event=windowScrollEvent(windowID:target.window.windowID,frame:lastFrame,location:point,flags:flags,vertical:button==4 ? 3 : button==5 ? -3 : 0,horizontal:button==6 ? 3 : button==7 ? -3 : 0) else { throw NodeError.input_unsupported }
                moved.postToPid(target.application.processIdentifier)
                event.postToPid(target.application.processIdentifier)
            };return
        }
        let active=button==0 ? (buttons.contains(1) ? 1 : buttons.contains(3) ? 3 : buttons.contains(2) ? 2 : 0) : button
        let mouse:CGMouseButton = active==3 ? .right : active==2 ? .center : .left
        let type:NSEvent.EventType = button==0 ? (active==1 ? .leftMouseDragged : active==3 ? .rightMouseDragged : active==2 ? .otherMouseDragged : .mouseMoved)
            : button==1 ? (pressed ? .leftMouseDown:.leftMouseUp) : button==3 ? (pressed ? .rightMouseDown:.rightMouseUp) : (pressed ? .otherMouseDown:.otherMouseUp)
        let click:(number:Int,count:Int)
        if button>0 {
            guard let value=clicks.event(button:button,pressed:pressed,point:point,now:ProcessInfo.processInfo.systemUptime,interval:NSEvent.doubleClickInterval) else { return }
            click=value
        } else { click=(pointerSerial,0) }
        guard let event=windowMouseEvent(type,windowID:target.window.windowID,frame:lastFrame,location:point,flags:flags,button:mouse,number:click.number,pressure:pressed || (button==0 && active != 0) ? 1:0,clickCount:click.count) else { throw NodeError.input_unsupported }
        event.postToPid(target.application.processIdentifier)
        if button>0 { if pressed { buttons.insert(button) } else { buttons.remove(button) } }
    }
    var flags:CGEventFlags {
        modifierFlags(keys)
    }
    func keyEvent(_ key:String,_ pressed:Bool) throws {
        if pressed { try ensureInput() } else { guard valid() else { throw NodeError.session_exited } }
        let code = try logicalKeyCode(key)
        if pressed { keys.insert(key) } else { keys.remove(key) }
        guard let event=CGEvent(keyboardEventSource:nil,virtualKey:code,keyDown:pressed) else { throw NodeError.input_unsupported }
        event.flags=flags;event.postToPid(target.application.processIdentifier)
    }
    func text(_ text:String) throws {
        try ensureInput()
        try sendTextEvents(text) { $0.postToPid(target.application.processIdentifier) }
    }
    func shortcut(_ code:CGKeyCode) throws {
        // The caller has already selected the session's focus policy.
        try ensureInput()
        try sendCommandShortcut(code) { $0.postToPid(target.application.processIdentifier) }
    }
}
func desktopLocked() -> Bool {
    let session=CGSessionCopyCurrentDictionary() as? [String:Any]
    return session?["CGSSessionScreenIsLocked"] as? Bool == true || session?["kCGSessionOnConsoleKey"] as? Bool == false
}

@MainActor protocol PublishedSession: AnyObject {
    var id: String { get }
    var appID: String { get }
    var controller: UUID? { get set }
    var monitorID: String? { get }
    var launchMode: LaunchMode { get }
    func valid() -> Bool
    func hasWindow(_ id: UInt32) -> Bool
    func release()
}

extension PublishedSession {
    var launchMode: LaunchMode { .desktop }

    var listEntry: [String: Any] {
        var entry: [String: Any] = ["session_id":id, "app_id":appID, "backend":"native",
                                    "display":0, "controlled":controller != nil]
        if let monitorID {
            entry["mode"] = "desktop"
            entry["monitor_id"] = monitorID
            entry["window_count"] = 1
        } else {
            entry["launch_mode"] = launchMode.rawValue
        }
        return entry
    }
}

final class PublishedApplication: PublishedSession {
    let id=UUID().uuidString.replacingOccurrences(of:"-",with:"").lowercased()
    let appID:String, root:PublishedWindow
    let launchMode: LaunchMode
    let monitorID: String? = nil
    var controller:UUID?, windows:[UInt32:PublishedWindow]
    var seen:[String:Bool], retired=Set<UInt32>()
    init(_ target:Target,appID:String,initial:[Target], launchMode: LaunchMode = .desktop) {
        self.launchMode = launchMode
        self.appID=appID;root=PublishedWindow(target)
        windows=[target.window.windowID:root]
        seen=Dictionary(uniqueKeysWithValues:initial.map{($0.id,$0.window.isOnScreen)})
    }
    var target:Target { root.target }
    var metadata:[[String:Any]] {
        [root.metadata] + windows.values.filter{$0 !== root}.sorted{$0.target.window.windowID<$1.target.window.windowID}.map{$0.metadata}
    }
    func valid() -> Bool { root.valid() }
    func hasWindow(_ id: UInt32) -> Bool { member(id) != nil }
    func member(_ id:UInt32) -> PublishedWindow? {
        guard valid(),let member=windows[id],member.valid(),member.target.identity.belongs(to:target.app.url,root:target.identity) else { return nil }
        return member
    }
    func release() { for window in windows.values { window.release() } }
}

@MainActor final class Publisher {
    let directory:URL, deviceID:String
    var sharing=false, apps=[String:PublishedApp](), targets=[String:Target]()
    private(set) var sessions = [String: PublishedSession]()
    var applications: [PublishedApplication] { sessions.values.compactMap { $0 as? PublishedApplication } }
    private var requests = [String: (appID: String, mode: LaunchMode, sessionID: String)]()
    // Only window.list grants this bounded set of targets. Capture scans can
    // temporarily omit a live window while WindowServer removes a display.
    var listedWindows = [String:Target]()
    private(set) var pendingLaunches = Set<String>()
    init(directory:URL) throws {
        self.directory=directory;try privateDirectory(directory)
        let path=directory.appendingPathComponent("device-id")
        if let value=try? String(contentsOf:path,encoding:.utf8),UUID(uuidString:value) != nil { deviceID=value }
        else { let value=UUID().uuidString.lowercased();try value.write(to:path,atomically:true,encoding:.utf8);chmod(path.path,0o600);deviceID=value }
        sharing=(try? Data(contentsOf:directory.appendingPathComponent("sharing.json"))).flatMap{try? JSONSerialization.jsonObject(with:$0) as? [String:Bool]}?["enabled"] ?? false
    }
    func info() -> [String:Any] {
        ["type":"node.info","device_id":deviceID,"name":Host.current().localizedName ?? "Mac","platform":"macos",
         "publishing_supported":true,"receiving_supported":true,"sharing_enabled":sharing,
         "permissions":["screen_recording":CGPreflightScreenCaptureAccess(),"accessibility":AXIsProcessTrusted(),"desktop_unlocked":!desktopLocked()],
         "session_count":sessions.count]
    }
    func scan() async throws -> [Target] {
        guard sharing else { throw NodeError.sharing_disabled }
        guard CGPreflightScreenCaptureAccess() else { throw NodeError.screen_recording_required }
        let content=try await SCShareableContent.excludingDesktopWindows(true,onScreenWindowsOnly:false)
        let current=apps.isEmpty ? installedApps() : apps
        let roots=NSWorkspace.shared.runningApplications.compactMap { application -> (NSRunningApplication,PublishedApp,ProcessIdentity)? in
            guard application.activationPolicy == .regular,let url=application.bundleURL,
                  let entry=current.values.first(where:{$0.url.resolvingSymlinksInPath()==url.resolvingSymlinksInPath()}),
                  !receivedApplication(url,application.bundleIdentifier ?? ""),let identity=ProcessIdentity.read(application.processIdentifier)?.identity else { return nil }
            return (application,entry,identity)
        }
        var owners=[pid_t:(NSRunningApplication,PublishedApp,ProcessIdentity,Bool)]()
        var rejected=Set<pid_t>()
        var result=[Target]()
        for window in content.windows where window.windowLayer == 0 && window.frame.width>=100 && window.frame.height>=60 {
            guard let owner=window.owningApplication,!rejected.contains(owner.processID) else { continue }
            if owners[owner.processID] == nil {
                guard let app=NSRunningApplication(processIdentifier:owner.processID),let url=app.bundleURL,
                      !receivedApplication(url,app.bundleIdentifier ?? ""),let identity=ProcessIdentity.read(owner.processID)?.identity,
                      let root=roots.first(where:{identity.belongs(to:$0.1.url,root:$0.2)}) else { rejected.insert(owner.processID);continue }
                owners[owner.processID]=(app,root.1,identity,identity==root.2)
            }
            guard let (app,entry,identity,eligible)=owners[owner.processID] else { continue }
            result.append(Target(window:window,application:app,app:entry,identity:identity,rootEligible:eligible))
            if result.count>=512 { break }
        }
        targets=Dictionary(uniqueKeysWithValues:result.map{($0.id,$0)});return result
    }
    /// Only an OS accessibility parent chain establishes a child relationship.
    /// Recent input and executable identity alone do not grant window access.
    private func explicitParent(_ target:Target, in session:PublishedApplication) -> UInt32? {
        guard let child=try? PublishedWindow(target).axWindow() else { return nil }
        let approved=session.windows.compactMap { id,member -> (UInt32,AXUIElement)? in
            guard let element=try? member.axWindow() else { return nil };return (id,element)
        }
        var current=child
        for _ in 0..<16 {
            var value:CFTypeRef?
            guard AXUIElementCopyAttributeValue(current,kAXParentAttribute as CFString,&value) == .success,
                  let value=value, CFGetTypeID(value)==AXUIElementGetTypeID() else { return nil }
            let parent=value as! AXUIElement
            if CFEqual(parent,current) { return nil }
            if let match=approved.first(where:{CFEqual($0.1,parent)}) { return match.0 }
            current=parent
        }
        return nil
    }
    func refresh(_ session:PublishedApplication,from list:[Target]) -> (added:[UInt32],removed:[UInt32],changed:[UInt32]) {
        var added=[UInt32](),removed=[UInt32](),changed=[UInt32]()
        let latest=Dictionary(uniqueKeysWithValues:list.map{($0.id,$0)})
        session.retired.formIntersection(Set(list.map{$0.window.windowID}))
        for (id,member) in session.windows where member !== session.root {
            if !member.valid() {
                member.release();session.windows.removeValue(forKey:id);session.retired.insert(id);removed.append(id)
            }
        }
        // Retire descendants with a disappeared parent; a later snapshot must
        // never reference an absent parent or revive the old capture identity.
        for _ in 0..<16 {
            let orphaned=session.windows.filter{$0.value.parentID.map{session.windows[$0]==nil} ?? false}
            if orphaned.isEmpty { break }
            for (id,member) in orphaned {
                member.release();session.windows.removeValue(forKey:id);session.retired.insert(id);removed.append(id)
            }
        }
        for (id,member) in session.windows {
            if let target=latest[member.target.id] {
                if member.target.window.isOnScreen != target.window.isOnScreen || member.target.window.title != target.window.title { changed.append(id) }
                member.target=target
            }
        }
        let applications = self.applications
        for target in list where target.window.isOnScreen && session.seen[target.id] != true {
            let id=target.window.windowID
            guard session.windows[id]==nil,session.windows.count<16,!session.retired.contains(id),
                  target.identity.belongs(to:session.target.app.url,root:session.target.identity),
                  !applications.contains(where:{$0 !== session && $0.windows[id] != nil && $0.valid()}),
                  let parent=explicitParent(target,in:session) else { continue }
            let member=PublishedWindow(target,parentID:parent,rootApplication:session.target.application)
            guard session.windows.values.reduce(0,{$0+$1.width*$1.height})+member.width*member.height<=16_000_000 else { continue }
            session.windows[id]=member;added.append(id)
        }
        session.seen=Dictionary(uniqueKeysWithValues:list.map{($0.id,$0.window.isOnScreen)})
        return (added,removed,changed)
    }
    // Both launch paths share one request history and one session budget.
    // Keep tombstones so a retry cannot silently acquire a different target.
    func priorSession<T: PublishedSession>(_ request: String, appID: String, mode: LaunchMode = .desktop, as: T.Type) throws -> T? {
        guard sharing else { throw NodeError.sharing_disabled }
        guard identifier(appID),identifier(request) else { throw NodeError.invalid_request }
        guard !pendingLaunches.contains(request) else { throw NodeError.request_id_conflict }
        if let previous = requests[request] {
            guard previous.appID == appID, previous.mode == mode else { throw NodeError.request_id_conflict }
            guard let session = sessions[previous.sessionID], session.valid() else { throw NodeError.session_exited }
            guard let match = session as? T else { throw NodeError.request_id_conflict }
            return match
        }
        guard requests.count + pendingLaunches.count < 4096 else { throw NodeError.session_limit }
        sessions = sessions.filter { $0.value.controller != nil || $0.value.valid() }
        return nil
    }
    func register(_ session: PublishedSession, request: String, appID: String) {
        sessions[session.id] = session
        requests[request] = (appID, session.launchMode, session.id)
    }
    func retire(_ id: String) {
        sessions.removeValue(forKey:id)
    }
    func retireMissingDisplays() {
        for (id, session) in sessions where session.monitorID != nil && session.controller == nil && !session.valid() {
            sessions.removeValue(forKey: id)
        }
    }
    private func launchTarget(_ appID: String, mode: LaunchMode, windows: [Target]) -> Target? {
        let candidates = windows.filter { $0.rootEligible && $0.app.id == appID }
        let current = applications.filter { $0.valid() }
        // A busy, unrelated window must not mask another usable root of
        // this app. Prefer a lease in the requested mode, then a free root.
        return candidates.first { candidate in
            current.contains { $0.launchMode == mode && $0.target.id == candidate.id }
        } ?? candidates.first { candidate in
            !current.contains { $0.windows[candidate.window.windowID] != nil }
        } ?? candidates.first
    }
    func launch(_ appID:String, _ request:String, mode:LaunchMode, windowOnly:Bool,
                isolation:ConcurrentIsolation) async throws -> PublishedApplication {
        isolation.maintain()
        if let session = try priorSession(request, appID:appID, mode:mode, as:PublishedApplication.self) {
            return session
        }
        let ticket = isolation.generation
        if mode == .isolated { try isolation.authorize(ticket) }
        guard sessions.count + pendingLaunches.count < 16 else { throw NodeError.session_limit }
        pendingLaunches.insert(request)
        defer { pendingLaunches.remove(request) }
        var target: Target?
        if windowOnly || appID.hasPrefix("window-") {
            guard let listed = listedWindows[appID] else { throw NodeError.window_unavailable }
            target = targets[appID] ?? listed
        }
        if target == nil {
            if apps[appID]==nil { apps=installedApps() }
            guard let app=apps[appID],!receivedApplication(app.url,app.bundleID),Bundle(url:app.url)?.bundleIdentifier==app.bundleID else { throw NodeError.app_not_approved }
            if mode == .isolated {
                // Avoid a reopen event that could activate a running app.
                target = launchTarget(appID, mode:mode, windows:try await scan())
                try isolation.authorize(ticket)
                guard sharing else { throw NodeError.sharing_disabled }
            }
            if target == nil {
                let config=NSWorkspace.OpenConfiguration();config.activates=false
                _ = try await NSWorkspace.shared.openApplication(at:app.url,configuration:config)
                for _ in 0..<40 {
                    let windows = try await scan()
                    if let found = launchTarget(appID, mode:mode, windows:windows) { target=found;break }
                    try await Task.sleep(nanoseconds:100_000_000)
                }
            }
        }
        guard sharing else { throw NodeError.sharing_disabled }
        if mode == .isolated { try isolation.authorize(ticket) }
        guard let target else { throw NodeError.window_unavailable }
        let window = target.window.windowID
        guard !isolation.moving.contains(window) else { throw NodeError.session_controlled }
        let existing = applications.first { $0.windows[window]?.target.id == target.id && $0.valid() }
        if let existing {
            if existing.launchMode == mode {
                register(existing, request:request, appID:appID)
                return existing
            }
            // Never steal a live controller or take a grace-period isolation
            // lease back to the desktop on an ordinary launch.
            guard existing.controller == nil, existing.launchMode == .desktop, existing.root.target.id == target.id
            else { throw NodeError.session_controlled }
        }
        guard target.rootEligible else { throw NodeError.window_unavailable }
        let session=PublishedApplication(target,appID:appID,initial:Array(targets.values), launchMode:mode)
        if mode == .isolated {
            guard !target.windowIdentity.bundle_id.isEmpty else { throw NodeError.window_unavailable }
            // AX can finish before CGWindowList. Confirm the capture's actual
            // owner and display inside the bounded retry, before measuring it.
            try await isolation.move(session.id, identity:target.windowIdentity, title:target.window.title ?? "",
                                     appName:target.app.name, ticket:ticket, confirmed:{ destination in
                guard session.valid() else { return false }
                let frame = session.root.lastFrame
                return destination.bounds.contains(CGPoint(x:frame.midX, y:frame.midY))
            }) {
                self.sharing && (!appID.hasPrefix("window-") || self.listedWindows[appID] != nil) &&
                    session.valid() && existing?.controller == nil &&
                    !self.applications.contains { $0 !== existing && $0.windows[window] != nil && $0.valid() }
            }
            if let existing { retire(existing.id) }
            session.root.measure(budget:pixelLimit)
        } else {
            guard session.valid() else { throw NodeError.window_unavailable }
        }
        register(session, request: request, appID: appID)
        return session
    }
}
