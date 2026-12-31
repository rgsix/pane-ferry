import AppKit
import AVFoundation

let controllerTextLimit = 8 * 1024

final class SurfaceView: NSView, NSTextInputClient {
    var remoteID: UInt32 = 0
    var overlay = false { didSet { if overlay != oldValue { updateTrackingAreas() } } }
    var scrollOverflowLocally = false { didSet { preciseScrollRemainder = .zero } }
    var remoteWidth = 1
    var remoteHeight = 1
    enum Presentation { case committed, superseded }
    private var completion: ((Presentation) -> Void)?
    private(set) var displayFrame: VideoFrame?
    func present(_ frame: VideoFrame?, onPresented: ((Presentation) -> Void)? = nil) {
        let oldValue = displayFrame
        let previous = completion
        displayFrame = frame
        completion = onPresented
        previous?(.superseded)
        presentVideo()
        // AVSampleBufferDisplayLayer commits independently. Clear a previous
        // bitmap once, then leave the black backing and IME overlay alone.
        if displayFrame?.pixelBuffer == nil || oldValue?.pixelBuffer == nil {
            needsDisplay = true
        }
    }
    func cancelPresentationFeedback() { completion = nil }
    var image: CGImage? {
        get { displayFrame?.image }
        set { present(newValue.map { VideoFrame(image: $0) }) }
    }
    private var videoCanvas: VideoCanvas?
    private var textOverlay: MarkedTextOverlay?
    var transmit: (([String: Any]) -> Void)?
    var controllerTextEnabled = true
    var controllerPasteEnabled = true
    var controllerCopyEnabled = true
    var controllerCutEnabled = false
    var remoteClipboardShortcuts = false
    var requestControllerPaste: (() -> Void)?
    var readControllerClipboard: () -> String? = { NSPasteboard.general.string(forType: .string) }
    private var markedText = NSAttributedString(string: "")
    private var markedSelection = NSRange(location: 0, length: 0)
    private var commandEvent: NSEvent?
    private var insertionPoint = NSPoint(x: 20, y: 20)
    private var keys: [UInt16: UInt32] = [:]
    private var heldModifiers: Set<UInt32> = []
    private var heldButtons: Set<Int> = []
    private var primaryDown: (x: Int, y: Int)?
    private var lastPointer = (x: 0, y: 0)
    private var preciseScrollRemainder = CGPoint.zero
    private var tracking: NSTrackingArea?
    var imageRect: CGRect {
        // Metadata can precede its repaint. Fit the pixels actually on screen,
        // not the new geometry, or a resize would distort the previous frame.
        RenderGeometry.imageRect(in: bounds, width: displayFrame?.width ?? remoteWidth, height: displayFrame?.height ?? remoteHeight)
    }
    override var isFlipped: Bool { true }
    override var acceptsFirstResponder: Bool { true }
    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { overlay || super.acceptsFirstMouse(for: event) }
    override func draw(_ dirtyRect: NSRect) {
        NSColor.black.setFill(); dirtyRect.fill()
        if let frame = displayFrame, frame.pixelBuffer == nil, let image = frame.image {
            NSImage(cgImage: image, size: NSSize(width: CGFloat(image.width), height: CGFloat(image.height)))
                .draw(in: imageRect, from: .zero, operation: .copy, fraction: 1, respectFlipped: true, hints: [.interpolation: NSImageInterpolation.high])
            frameWasPresented(frame)
        }
        if textOverlay == nil { drawMarkedText() }
    }
    private func drawMarkedText() {
        if hasMarkedText() {
            let preview = NSAttributedString(string: markedText.string, attributes: [
                .font: NSFont.systemFont(ofSize: 16), .foregroundColor: NSColor.labelColor,
                .backgroundColor: NSColor.textBackgroundColor, .underlineStyle: NSUnderlineStyle.single.rawValue])
            preview.draw(at: insertionPoint)
        }
    }
    // A presentation commit is sufficient for video feedback. Tests may inspect
    // the renderer's displayed buffer separately; this is not a panel scanout.
    func frameWasPresented(_ frame: VideoFrame) {
        guard displayFrame === frame else { return }
        let completed = completion; completion = nil; completed?(.committed)
    }
    func displayedPixelBuffer() -> CVPixelBuffer? {
        if #available(macOS 14.4, *) { return videoCanvas?.display.sampleBufferRenderer.displayedPixelBuffer() }
        return nil
    }
    private func presentVideo() {
        guard let frame = displayFrame, let sample = frame.sample else {
            videoCanvas?.isHidden = true
            videoCanvas?.display.flushAndRemoveImage()
            return
        }
        if videoCanvas == nil {
            let canvas = VideoCanvas(frame: imageRect)
            addSubview(canvas)
            let overlay = MarkedTextOverlay(frame: bounds)
            overlay.autoresizingMask = [.width, .height]
            overlay.paint = { [weak self] in self?.drawMarkedText() }
            addSubview(overlay)
            videoCanvas = canvas; textOverlay = overlay
        }
        guard let canvas = videoCanvas else { return }
        CATransaction.begin(); CATransaction.setDisableActions(true)
        let rect = imageRect
        if canvas.frame != rect { canvas.frame = rect }
        if canvas.isHidden { canvas.isHidden = false }
        if canvas.display.frame != canvas.bounds { canvas.display.frame = canvas.bounds }
        if completion != nil {
            CATransaction.setCompletionBlock { [weak self, weak frame] in
                DispatchQueue.main.async {
                    guard let self = self, let frame = frame else { return }
                    self.frameWasPresented(frame)
                }
            }
        }
        if #available(macOS 14.0, *) {
            let renderer = canvas.display.sampleBufferRenderer
            if renderer.status == .failed { renderer.flush() }
            renderer.enqueue(sample)
        } else {
            if canvas.display.status == .failed { canvas.display.flush() }
            canvas.display.enqueue(sample)
        }
        CATransaction.commit()
    }
    override func layout() {
        super.layout()
        // AppKit can relayout a layer-backed view when it becomes active.
        // Video geometry must follow the content rect immediately; Core
        // Animation's default bounds/position animation would zoom old pixels
        // inside an otherwise unchanged native window.
        CATransaction.begin(); CATransaction.setDisableActions(true)
        videoCanvas?.frame = imageRect
        if let canvas = videoCanvas { canvas.display.frame = canvas.bounds }
        textOverlay?.frame = bounds
        CATransaction.commit()
    }
    override func updateTrackingAreas() {
        if let tracking = tracking { removeTrackingArea(tracking) }
        // Attached menus keep keyboard focus in their owner, but still need
        // hover events to open submenus and highlight the pointed item.
        let activity: NSTrackingArea.Options = overlay ? .activeInActiveApp : .activeInKeyWindow
        tracking = NSTrackingArea(rect: .zero, options: [activity, .mouseMoved, .mouseEnteredAndExited, .inVisibleRect], owner: self, userInfo: nil)
        addTrackingArea(tracking!); super.updateTrackingAreas()
    }
    private var hasCurrentInputGeometry: Bool {
        guard let frame = displayFrame else { return true }
        return frame.width == remoteWidth && frame.height == remoteHeight
    }
    private func pointer(_ event: NSEvent, button: Int, pressed: Bool) {
        if !hasCurrentInputGeometry {
            // Do not click an old layout while the application is repainting.
            // Releases must still arrive so an in-progress drag cannot stick.
            if button > 0, !pressed, heldButtons.remove(button) != nil {
                transmit?(["type": "input.pointer", "window_id": remoteID,
                           "x": min(lastPointer.x, remoteWidth - 1), "y": min(lastPointer.y, remoteHeight - 1),
                           "button": button, "pressed": false])
            }
            return
        }
        let point = convert(event.locationInWindow, from: nil)
        let rect = imageRect
        if !rect.contains(point) && (button == 0 ? heldButtons.isEmpty : !heldButtons.contains(button)) {
            return
        }
        let x = max(0, min(remoteWidth - 1, Int((point.x - rect.minX) / max(rect.width, 1) * CGFloat(remoteWidth))))
        let y = max(0, min(remoteHeight - 1, Int((point.y - rect.minY) / max(rect.height, 1) * CGFloat(remoteHeight))))
        lastPointer = (x, y)
        if button == 1 && pressed { primaryDown = (x, y) }
        if let start = primaryDown, abs(x - start.x) > 6 || abs(y - start.y) > 6 { primaryDown = nil }
        var message: [String: Any] = ["type": "input.pointer", "window_id": remoteID, "x": x, "y": y, "button": button, "pressed": pressed]
        if button == 1 && !pressed {
            // Internal marker only. Synthetic releases (focus loss, resize,
            // detach) must not request clipboard data.
            if primaryDown != nil && heldButtons.contains(1) && rect.contains(point) { message["controller_click"] = true }
            primaryDown = nil
        }
        if button > 0 { if pressed { heldButtons.insert(button) } else { heldButtons.remove(button) } }
        transmit?(message)
    }
    override func mouseDown(with event: NSEvent) {
        window?.makeFirstResponder(self)
        insertionPoint = convert(event.locationInWindow, from: nil)
        inputContext?.discardMarkedText(); unmarkText()
        pointer(event, button: 1, pressed: true)
    }
    override func mouseUp(with event: NSEvent) { pointer(event, button: 1, pressed: false) }
    override func rightMouseDown(with event: NSEvent) { pointer(event, button: 3, pressed: true) }
    override func rightMouseUp(with event: NSEvent) { pointer(event, button: 3, pressed: false) }
    override func otherMouseDown(with event: NSEvent) { pointer(event, button: 2, pressed: true) }
    override func otherMouseUp(with event: NSEvent) { pointer(event, button: 2, pressed: false) }
    override func mouseMoved(with event: NSEvent) { pointer(event, button: 0, pressed: false) }
    override func mouseDragged(with event: NSEvent) { pointer(event, button: 0, pressed: false) }
    override func rightMouseDragged(with event: NSEvent) { pointer(event, button: 0, pressed: false) }
    override func otherMouseDragged(with event: NSEvent) { pointer(event, button: 0, pressed: false) }
    override func scrollWheel(with event: NSEvent) {
        if scrollOverflowLocally, let viewport = enclosingScrollView {
            // The complete remote image remains the document. AppKit converts
            // subsequent pointer events through the scrolled clip view, so the
            // source receives the pixel actually visible under the pointer.
            viewport.scrollWheel(with: event)
            return
        }
        guard transmit != nil, hasCurrentInputGeometry, imageRect.contains(convert(event.locationInWindow, from: nil)) else {
            preciseScrollRemainder = .zero
            return
        }
        let vertical = event.scrollingDeltaY
        let horizontal = event.scrollingDeltaX
        guard vertical.isFinite, horizontal.isFinite else { return }
        let isVertical = abs(vertical) >= abs(horizontal)
        let delta = isVertical ? vertical : horizontal
        let steps: CGFloat
        if event.hasPreciseScrollingDeltas {
            if event.phase.contains(.began) { preciseScrollRemainder = .zero }
            // A remote wheel step typically moves several lines. Accumulate
            // precise deltas across the gesture and its momentum.
            let pointsPerStep: CGFloat = 40
            let axis = isVertical ? \CGPoint.y : \CGPoint.x
            let total = preciseScrollRemainder[keyPath: axis] + delta
            steps = abs(total) / pointsPerStep
            preciseScrollRemainder[keyPath: axis] = total.truncatingRemainder(dividingBy: pointsPerStep)
            if event.phase.contains(.cancelled) || !event.momentumPhase.intersection([.ended, .cancelled]).isEmpty {
                preciseScrollRemainder = .zero
            }
        } else {
            preciseScrollRemainder = .zero
            steps = delta == 0 ? 0 : max(1, abs(delta))
        }
        let count = Int(min(5, steps))
        let button = isVertical ? (delta > 0 ? 4 : 5) : (delta > 0 ? 6 : 7)
        for _ in 0..<count {
            pointer(event, button: button, pressed: true)
            pointer(event, button: button, pressed: false)
        }
    }
    private func key(_ symbol: UInt32, _ down: Bool) { transmit?(["type": "input.key", "window_id": remoteID, "keysym": symbol, "pressed": down]) }
    override func keyDown(with event: NSEvent) {
        let shortcut = event.modifierFlags.intersection([.command, .control])
        if !shortcut.isEmpty {
            // AppKit can swallow keyUp while Command is held. Complete each
            // Command shortcut here; local repeat events supply further strokes.
            let command = event.modifierFlags.contains(.command)
            if command { releaseKeyboard() }
            defer { if command { releaseKeyboard() } }
            if command && event.isARepeat && [7, 8].contains(event.keyCode) { return }
            if event.keyCode == 9 { paste(nil); return }
            if event.modifierFlags.contains(.command) && event.keyCode == 8 { copy(nil); return }
            if event.modifierFlags.contains(.command) && event.keyCode == 7 { cut(nil); return }
            rawKeyDown(event); return
        }
        commandEvent = event
        interpretKeyEvents([event])
        commandEvent = nil
    }
    override func keyUp(with event: NSEvent) {
        if let symbol = keys.removeValue(forKey: event.keyCode) { key(symbol, false) }
        if keys.isEmpty { releaseKeyboard() } else { syncModifiers(event.modifierFlags) }
    }
    override func flagsChanged(with event: NSEvent) {
        // Modifiers used by the controller IME must never toggle the remote IME.
        if !keys.isEmpty { syncModifiers(event.modifierFlags) }
    }
    private func rawKeyDown(_ event: NSEvent) {
        syncModifiers(event.modifierFlags)
        guard let symbol = keys[event.keyCode] ?? Self.keysym(event) else { NSSound.beep(); return }
        keys[event.keyCode] = symbol; key(symbol, true)
    }
    override func doCommand(by selector: Selector) {
        if let event = commandEvent { rawKeyDown(event) }
    }
    func insertText(_ string: Any, replacementRange: NSRange) {
        let text = (string as? NSAttributedString)?.string ?? (string as? String ?? "")
        unmarkText(); releaseKeyboard()
        guard controllerTextEnabled, !text.isEmpty, text.utf8.count <= controllerTextLimit, !text.contains("\0") else { NSSound.beep(); return }
        transmit?(["type": "input.text.commit", "window_id": remoteID, "text": text])
    }
    func setMarkedText(_ string: Any, selectedRange: NSRange, replacementRange: NSRange) {
        let value = (string as? NSAttributedString) ?? NSAttributedString(string: string as? String ?? "")
        guard value.string.utf8.count <= controllerTextLimit else { NSSound.beep(); return }
        markedText = value; markedSelection = selectedRange
        (textOverlay ?? self).needsDisplay = true
        inputContext?.invalidateCharacterCoordinates()
    }
    func unmarkText() {
        let redraw = hasMarkedText()
        markedText = NSAttributedString(string: ""); markedSelection = NSRange(location: 0, length: 0)
        if redraw { (textOverlay ?? self).needsDisplay = true }
    }
    func hasMarkedText() -> Bool { markedText.length > 0 }
    func markedRange() -> NSRange { hasMarkedText() ? NSRange(location: 0, length: markedText.length) : NSRange(location: NSNotFound, length: 0) }
    func selectedRange() -> NSRange { markedSelection }
    func validAttributesForMarkedText() -> [NSAttributedString.Key] { [] }
    func attributedSubstring(forProposedRange range: NSRange, actualRange: NSRangePointer?) -> NSAttributedString? {
        let valid = NSIntersectionRange(range, NSRange(location: 0, length: markedText.length))
        guard valid.length > 0 else { return nil }
        actualRange?.pointee = valid; return markedText.attributedSubstring(from: valid)
    }
    func characterIndex(for point: NSPoint) -> Int { NSNotFound }
    func firstRect(forCharacterRange range: NSRange, actualRange: NSRangePointer?) -> NSRect {
        actualRange?.pointee = markedRange()
        let rect = convert(NSRect(x: insertionPoint.x, y: insertionPoint.y, width: 1, height: 22), to: nil)
        return window?.convertToScreen(rect) ?? .zero
    }
    @objc func paste(_ sender: Any?) {
        if remoteClipboardShortcuts { remoteShortcut(118); return }
        if let request = requestControllerPaste {
            inputContext?.discardMarkedText(); unmarkText(); releaseKeyboard(); request(); return
        }
        guard controllerPasteEnabled, let text = readControllerClipboard(), !text.isEmpty,
              text.utf8.count <= controllerTextLimit, !text.contains("\0") else { NSSound.beep(); return }
        inputContext?.discardMarkedText(); unmarkText(); releaseKeyboard()
        transmit?(["type": "clipboard.paste", "window_id": remoteID, "text": text])
    }
    @objc func copy(_ sender: Any?) {
        if remoteClipboardShortcuts { remoteShortcut(99); return }
        guard controllerCopyEnabled else { NSSound.beep(); return }
        releaseKeyboard()
        transmit?(["type": "clipboard.copy", "window_id": remoteID, "request_id": UUID().uuidString])
    }
    @objc func cut(_ sender: Any?) {
        if remoteClipboardShortcuts { remoteShortcut(120); return }
        releaseKeyboard()
        guard controllerCutEnabled else { NSSound.beep(); return }
        inputContext?.discardMarkedText(); unmarkText()
        transmit?(["type": "clipboard.cut", "window_id": remoteID, "request_id": UUID().uuidString])
    }
    private func remoteShortcut(_ symbol: UInt32) {
        inputContext?.discardMarkedText(); unmarkText(); releaseKeyboard()
        key(0xffe3, true); key(symbol, true); key(symbol, false); key(0xffe3, false)
    }
    private func syncModifiers(_ flags: NSEvent.ModifierFlags) {
        var target = Set<UInt32>()
        if flags.contains(.shift) { target.insert(0xffe1) }
        if flags.contains(.control) || flags.contains(.command) { target.insert(0xffe3) }
        if flags.contains(.option) { target.insert(0xffe9) }
        for symbol in heldModifiers.subtracting(target) { key(symbol, false) }
        for symbol in target.subtracting(heldModifiers) { key(symbol, true) }
        heldModifiers = target
    }
    func releaseInput() {
        // Metadata can shrink the remote surface before focus is lost. The
        // publisher validates release coordinates too, so an old out-of-bounds
        // position would leave its mouse button held after local cleanup.
        let x = max(0, min(lastPointer.x, remoteWidth - 1))
        let y = max(0, min(lastPointer.y, remoteHeight - 1))
        for button in heldButtons { transmit?(["type": "input.pointer", "window_id": remoteID, "x": x, "y": y, "button": button, "pressed": false]) }
        heldButtons.removeAll()
        preciseScrollRemainder = .zero
        releaseKeyboard()
        inputContext?.discardMarkedText(); unmarkText()
    }
    private func releaseKeyboard() {
        for symbol in Set(keys.values) { key(symbol, false) }; keys.removeAll()
        for symbol in heldModifiers { key(symbol, false) }; heldModifiers.removeAll()
    }
    static func keysym(_ event: NSEvent) -> UInt32? {
        let special: [UInt16: UInt32] = [36: 0xff0d, 48: 0xff09, 51: 0xff08, 53: 0xff1b, 117: 0xffff,
            123: 0xff51, 124: 0xff53, 125: 0xff54, 126: 0xff52, 115: 0xff50, 119: 0xff57,
            116: 0xff55, 121: 0xff56, 76: 0xff8d,
            122: 0xffbe, 120: 0xffbf, 99: 0xffc0, 118: 0xffc1, 96: 0xffc2, 97: 0xffc3,
            98: 0xffc4, 100: 0xffc5, 101: 0xffc6, 109: 0xffc7, 103: 0xffc8, 111: 0xffc9]
        if let symbol = special[event.keyCode] { return symbol }
        // Physical symbols are only used for shortcuts; ordinary text uses the controller IME.
        let ansi: [UInt16: String] = [0:"a",1:"s",2:"d",3:"f",4:"h",5:"g",6:"z",7:"x",8:"c",9:"v",11:"b",
            12:"q",13:"w",14:"e",15:"r",16:"y",17:"t",18:"1",19:"2",20:"3",21:"4",22:"6",23:"5",24:"=",25:"9",26:"7",27:"-",28:"8",29:"0",
            30:"]",31:"o",32:"u",33:"[",34:"i",35:"p",37:"l",38:"j",39:"'",40:"k",41:";",42:"\\",43:",",44:"/",45:"n",46:"m",47:".",49:" ",50:"`"]
        return ansi[event.keyCode]?.unicodeScalars.first?.value
    }
}


private final class VideoCanvas: NSView {
    let display = AVSampleBufferDisplayLayer()
    override init(frame: NSRect) {
        super.init(frame: frame)
        wantsLayer = true
        display.videoGravity = .resize
        layer?.masksToBounds = true
        layer?.addSublayer(display)
    }
    required init?(coder: NSCoder) { fatalError("init(coder:) has not been implemented") }
    override func hitTest(_ point: NSPoint) -> NSView? { nil }
}
private final class MarkedTextOverlay: NSView {
    var paint: (() -> Void)?
    override var isFlipped: Bool { true }
    override func hitTest(_ point: NSPoint) -> NSView? { nil }
    override func draw(_ dirtyRect: NSRect) { paint?() }
}
