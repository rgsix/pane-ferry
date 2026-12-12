import AppKit
@main
struct ClipboardOrderingSmoke {
    static func main() {
        _ = NSApplication.shared
        verifyButtonCopy()
        let board = NSPasteboard.withUniqueName(); defer { board.releaseGlobally() }
        let app = AppDelegate(options: Options(app: nil, session: "fixture", native: NativeRoute(peer: "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa", state: "/tmp/fixture", helper: "/tmp/fixture/bridge")), clipboard: board)
        app.capabilities = ["clipboard.copy", "clipboard.cut", "clipboard.paste", "clipboard.bundle"]
        app.session = "fixture"
        let host = HostedWindow(id: 42, width: 640, height: 480, revision: 1, scale: 1, popup: false, disconnect: {}) { _ in }
        app.windows[42] = host
        var sent: [[String: Any]] = []; app.wireSink = { sent.append($0) }
        func set(_ text: String) { board.clearContents(); board.setString(text, forType: .string) }
        func reply(_ id: String, _ text: String, _ sequence: Int) {
            app.receive(Incoming(object: ["type":"clipboard.data", "request_id":id, "window_id":42, "session_id":"fixture", "seq":sequence, "text":text], image:nil))
        }
        set("old")
        app.send(["type":"clipboard.cut", "window_id":UInt32(42), "request_id":"cut"])
        app.send(["type":"controller.paste", "window_id":UInt32(42)])
        precondition(sent.count == 1 && sent[0]["type"] as? String == "clipboard.copy.bundle" && app.clipboardBusy)
        reply("wrong", "unsolicited", 1)
        precondition(board.string(forType:.string) == "old" && sent.count == 1)
        reply("cut", "new selected text", 2)
        precondition(!app.clipboardBusy && board.string(forType:.string) == "new selected text")
        precondition(sent.count == 2 && sent[1]["type"] as? String == "clipboard.paste" && sent[1]["text"] as? String == "new selected text", "fast cut then paste must use the newly received payload")
        app.send(["type":"clipboard.copy", "window_id":UInt32(42), "request_id":"failed"])
        app.send(["type":"controller.paste", "window_id":UInt32(42)])
        let beforeFailure = sent.count
        app.receive(Incoming(object:["type":"error", "code":"clipboard_copy_failed"], image:nil))
        precondition(sent.count == beforeFailure && !app.clipboardBusy, "failed copy must cancel its queued paste instead of pasting stale contents")
        app.send(["type":"clipboard.copy", "window_id":UInt32(42), "request_id":"late"])
        set("copied locally later")
        reply("late", "older remote reply", 3)
        precondition(board.string(forType:.string) == "copied locally later", "a late remote reply cannot overwrite a newer local clipboard change")
        app.receive(Incoming(object:["type":"error", "code":"wayland_text_unavailable", "window_id":42], image:nil))
        precondition(app.connected && host.inputNotice?.contains("粘贴") == true)
        precondition(board.string(forType:.string) == "copied locally later", "unsupported text cannot alter the clipboard or disconnect")
        app.send(["type":"input.pointer", "window_id":UInt32(42), "button":1, "pressed":true])
        precondition(host.inputNotice == nil, "selecting a different input field clears the contextual notice")
        app.send(["type":"clipboard.copy", "window_id":UInt32(42), "request_id":"unrelated"])
        let count=sent.count
        app.send(["type":"input.key.logical", "window_id":UInt32(43), "key":"a", "pressed":true])
        precondition(sent.count==count+1 && app.clipboardBusy, "another window input must not wait for clipboard")
        app.receive(Incoming(object:["type":"window.destroyed", "window_id":42, "session_id":"fixture", "seq":4], image:nil))
        precondition(!app.clipboardBusy && app.clipboardJob==nil && app.clipboardDeferred.isEmpty, "destroyed target must cancel its job")
        reply("unrelated", "stale", 5)
        precondition(board.string(forType:.string)=="copied locally later")
        host.closeLocally(); app.clipboardTimer?.invalidate()
        print("PASS: actual AppDelegate cut→paste ordering, unsolicited response rejection, failed-copy paste cancellation and newer local clipboard preservation")
    }
    static func verifyButtonCopy() {
        let board = NSPasteboard.withUniqueName()
        defer { board.releaseGlobally() }
        let app = AppDelegate(options: Options(app: nil, session: "fixture", native: NativeRoute(peer: "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa", state: "/tmp/fixture", helper: "/tmp/fixture/bridge")), clipboard: board)
        app.capabilities = ["clipboard.paste", "clipboard.copy"]
        let window: UInt32 = 42
        let host = HostedWindow(id: window, width: 640, height: 480, revision: 1, scale: 1, popup: false, disconnect: {}) { _ in }
        app.windows[window] = host
        var sent: [[String:Any]] = []
        app.wireSink = { sent.append($0) }
        var seq = 0
        func event(_ object: [String: Any]) {
            var value = object
            seq += 1
            value["seq"] = seq
            value["session_id"] = "fixture"
            app.receive(Incoming(object: value, image: nil))
        }
        func set(_ text: String) { board.clearContents(); board.setString(text, forType: .string) }
        func press() { app.send(["type":"input.pointer","window_id":window,"x":30,"y":20,"button":1,"pressed":true]) }
        func release(_ clicked: Bool = true) -> String? {
            app.send(["type":"input.pointer","window_id":window,"x":30,"y":20,"button":1,"pressed":false,"controller_click":clicked])
            precondition(sent.last?["controller_click"] == nil)
            return sent.last?["copy_request_id"] as? String
        }
        func click() -> String { press(); return release()! }
        func reply(_ id: String, _ text: String, target: Int = 42) {
            event(["type":"clipboard.click.result","request_id":id,"window_id":target,"text":text])
        }
        func paste() { app.send(["type":"controller.paste","window_id":window]) }
        event(["type":"session.started"])
        set("Mac A")
        press(); precondition(release() == nil, "old peers never receive new fields")
        event(["type":"session.started","clipboard_click":true])
        var longPress = ClipboardClickGate()
        longPress.press(window: window, count: board.changeCount, now: 10)
        precondition(longPress.release(window: window, clicked: true, count: board.changeCount, now: 12.1) == nil)
        precondition(longPress.pasteDelay(count: board.changeCount, now: 12.2) == 0)
        precondition(release() == nil)
        press(); precondition(release(false) == nil, "synthetic mouse-up must not grant access")
        paste()
        precondition(sent.last?["text"] as? String == "Mac A")
        let url = "https://example.org/中文"
        let button = click()
        let n = sent.count
        paste()
        app.send(["type":"input.key","window_id":window,"keysym":UInt32(0xff0d),"pressed":true])
        precondition(sent.count == n, "paste and the following key cannot race the button reply")
        reply(button, url, target: 7)
        reply("bogus", url)
        reply(button, String(repeating: "x", count: 8193))
        precondition(board.string(forType: .string) == "Mac A" && sent.count == n)
        reply(button, url)
        precondition(board.string(forType: .string) == url, "Mac apps must see the new link")
        precondition(sent[n]["text"] as? String == url && sent[n+1]["type"] as? String == "input.key",
                     "Ubuntu paste must use the same link before the next key")
        reply(button, "duplicate")
        precondition(board.string(forType: .string) == url)
        let slow = click(), field = click()
        paste()
        let waiting = sent.count
        event(["type":"clipboard.click.result","request_id":field,"window_id":42,"text":NSNull()])
        precondition(sent.count == waiting, "a plain click cannot discard a copy still being read")
        reply(slow, "new URL")
        precondition(sent.last?["text"] as? String == "new URL")
        let old = click()
        set("new local")
        reply(old, "too late")
        paste()
        precondition(sent.last?["text"] as? String == "new local")
        press(); set("local during press"); precondition(release() == nil)
        let first = click(), second = click()
        reply(second, "second"); reply(first, "first")
        precondition(board.string(forType: .string) == "second")
        let a = click(), b = click()
        reply(a, "first"); reply(b, "second again")
        precondition(board.string(forType: .string) == "second again")
        let superseded = click()
        app.send(["type":"clipboard.copy","window_id":window,"request_id":"explicit"])
        reply(superseded, "stale")
        precondition(app.clipboardBusy && board.string(forType: .string) == "second again")
        event(["type":"clipboard.data","request_id":"explicit","window_id":42,"text":"explicit text"])
        let plain = click()
        paste()
        let queued = sent.count
        RunLoop.current.run(until: Date().addingTimeInterval(0.45))
        precondition(sent.count == queued, "elapsed time alone must never authorize stale paste")
        event(["type":"clipboard.click.result","request_id":plain,"window_id":42,"text":NSNull()])
        precondition(sent.last?["text"] as? String == "explicit text", "plain clicks leave paste working")
        let delayed = click()
        paste()
        let beforeLate = sent.count
        set("local after paste")
        reply(delayed, "older")
        RunLoop.current.run(until: Date().addingTimeInterval(1.1))
        precondition(sent.count == beforeLate && board.string(forType: .string) == "local after paste")
        reply(delayed, "expired")
        let closed = click()
        event(["type":"window.destroyed","window_id":42])
        reply(closed, "gone")
        precondition(board.string(forType: .string) == "local after paste")
        host.closeLocally()
        print("PASS: private Mac pasteboard, browser button → immediate Ubuntu paste, local wins, ordering, replay and close")
    }
}
