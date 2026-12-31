import AppKit

@main struct TransportAsyncVideoSmoke {
    static func checkLocalFrames() throws {
        let hello = Data("{\"version\":1,\"type\":\"hello\",\"capabilities\":[\"local.binary_frame.v1\"]}\n".utf8)
        let ready = Data("{\"version\":1,\"type\":\"local.binary_frame.ready\"}\n".utf8)
        let control = Data("{\"version\":1,\"type\":\"video.ready\"}\n".utf8)
        func header(_ meta: Int, _ size: Int) -> Data {
            var data = Data([0, 0x50, 0x46, 0x42])
            for n in [meta, size] { withUnsafeBytes(of: UInt32(n).bigEndian) { data.append(contentsOf:$0) } }
            return data
        }
        let meta = Data(#"{"version":1,"type":"frame","seq":2,"extra":{"text":"\":{,}"}}"#.utf8)
        let payload = Data([0,10,255,0,0x50,0x46,0x42]) + Data(repeating: 10, count: 256 * 1024)
        let bytes = hello + ready + header(meta.count, payload.count) + meta + payload + control
        let pipe = Pipe()
        DispatchQueue.global().async {
            let out = pipe.fileHandleForWriting
            try! out.write(contentsOf: bytes.prefix(hello.count + ready.count - 1))
            try! out.write(contentsOf: bytes.dropFirst(hello.count + ready.count - 1))
            try! out.close()
        }
        var reader = RWPMessageReader(pipe.fileHandleForReading)
        var enables = 0
        let greeting = try reader.next { enables += 1 }!
        precondition(greeting.object["type"] as? String == "hello" && enables == 1 && reader.binaryFramesEnabled)
        let frame = try reader.next { fatalError("duplicate enable") }!
        precondition(frame.payload == payload && frame.object["seq"] as? Int == 2)
        let after = try reader.next { fatalError("duplicate enable") }!
        precondition(after.payload == nil && after.object["type"] as? String == "video.ready")

        func reject(_ data: Data) throws {
            let pipe = Pipe()
            try pipe.fileHandleForWriting.write(contentsOf: data)
            try pipe.fileHandleForWriting.close()
            var reader = RWPMessageReader(pipe.fileHandleForReading)
            do {
                while try reader.next(enableBinaryFrames: {}) != nil {}
                fatalError("invalid local message accepted")
            } catch HostError.message {}
            // An EOF error here would mean we tried to read the missing body
            // instead of rejecting its invalid header or metadata first.
        }
        try reject(Data([0]))
        try reject(hello + Data([0]))
        try reject(ready)
        try reject(hello + ready + ready)
        for invalid in [
            #"{"version":2,"type":"local.binary_frame.ready"}"#,
            #"{"version":true,"type":"local.binary_frame.ready"}"#,
            #"{"version":1,"type":"local.binary_frame.ready","seq":2}"#,
            #"{"version":1,"type":"local.binary_frame.ready","version":1}"#
        ] { try reject(hello + Data((invalid + "\n").utf8)) }
        var badMagic = header(1, 1)
        badMagic[3] ^= 1
        for bad in [badMagic, header(0,1), header(65_537,1), header(1,0), header(1,12 * 1024 * 1024 + 1)] {
            try reject(hello + ready + bad)
        }
        for invalid in [
            "[]", #"{"version":2,"type":"frame"}"#, #"{"version":1,"type":"hello"}"#,
            #"{"version":1,"type":"frame",}"#,
            #"{"version":1,"type":"frame","data":null}"#, #"{"version":1,"type":"frame","png":""}"#,
            #"{"version":1,"type":"frame","seq":1,"\u0073eq":2}"#
        ] {
            let body = Data(invalid.utf8)
            try reject(hello + ready + header(body.count, 12 * 1024 * 1024) + body)
        }
        print("PASS: ready boundary, exact raw payload, control after frame and early rejection of invalid local framing")
    }
    static func main() throws {
        try checkLocalFrames()
        let directory = URL(fileURLWithPath: CommandLine.arguments[1])
        let entered = DispatchSemaphore(value: 0), release = DispatchSemaphore(value: 0)
        let burstDecoded = DispatchSemaphore(value: 0)
        let host = RWPTransport(decode: { job in
            if job.object["frame_id"] as? Int == 7 { burstDecoded.signal() }
            if job.data.first == 0 {
                precondition(job.data.count == 3 * 262144, "fragmented base64 must survive cursor compaction")
                try Data().write(to: directory.appendingPathComponent("decoding"))
                entered.signal(); _ = release.wait(timeout: .now() + 5)
            }
            return CGContext(data: nil, width: 2, height: 2, bitsPerComponent: 8, bytesPerRow: 8,
                             space: CGColorSpaceCreateDeviceRGB(), bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue)!.makeImage()
        })
        let options = Options(app: nil, session: "fixture", native: NativeRoute(
            peer: "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa", state: directory.path,
            helper: directory.appendingPathComponent("bridge").path))
        try host.start(options)
        defer { release.signal(); host.disconnect() }
        precondition(entered.wait(timeout: .now() + 3) == .success)
        var events: [Incoming] = []
        let deadline = Date().addingTimeInterval(2)
        while Date() < deadline {
            let (next, failure) = host.drain(); precondition(failure == nil)
            events.append(contentsOf: next)
            if events.contains(where: { $0.object["type"] as? String == "frame" && $0.object["frame_id"] as? Int == 2 }) { break }
            Thread.sleep(forTimeInterval: 0.01)
        }
        precondition(events.contains { $0.object["type"] as? String == "clipboard.data" }, "control must pass while decoder 1 is blocked")
        let clicks = events.filter { $0.object["type"] as? String == "clipboard.click.result" }
        precondition(clicks.count == 2 && clicks[0].object["text"] as? String == "https://example.org/pf"
                     && clicks[1].object["text"] is NSNull, "both copy and ordinary click replies must reach the host in order")
        precondition(events.contains { $0.object["frame_id"] as? Int == 2 && $0.image != nil }, "recreated window decodes independently")
        release.signal(); Thread.sleep(forTimeInterval: 0.1)
        events.append(contentsOf: host.drain().0)
        precondition(!events.contains { $0.object["frame_id"] as? Int == 1 }, "stale completion cannot resurrect destroyed window")
        print("PASS: real bridge reader delivers control during blocked decode and rejects destroyed/reused-window completion")
        try Data().write(to: directory.appendingPathComponent("burst"))
        precondition(burstDecoded.wait(timeout: .now() + 3) == .success)
        let (burst, failure) = host.drain()
        precondition(failure == nil && burst.count == 2 && burst[0].object["text"] as? String == "during burst")
        precondition(burst[1].object["frame_id"] as? Int == 6 && burst[1].image != nil && burst[1].supersededFrameID == 5)
        print("PASS: transport retains the latest picture, cumulative skipped credit and control order")
    }
}
