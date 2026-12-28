import Foundation
import CoreVideo
import CoreMedia
import Darwin
@main struct MacEncoderGenerationSmoke {
    static func binaryFrame(_ fd: Int32, seq: Int, frameID: Int) throws -> Data {
        let input = FileHandle(fileDescriptor: fd, closeOnDealloc: false)
        func read(_ count: Int) throws -> Data {
            var result = Data()
            while result.count < count {
                guard let bytes = try input.read(upToCount: count - result.count), !bytes.isEmpty else {
                    fatalError("truncated binary frame")
                }
                result.append(bytes)
            }
            return result
        }
        let header = try read(12)
        precondition(header.starts(with: [0, 0x50, 0x46, 0x42]))
        let meta = header[4..<8].reduce(0) { $0 * 256 + Int($1) }
        let size = header[8..<12].reduce(0) { $0 * 256 + Int($1) }
        precondition((1...65_536).contains(meta) && (1...12 * 1024 * 1024).contains(size))
        let object = try JSONSerialization.jsonObject(with: read(meta)) as! [String: Any]
        precondition(object["type"] as? String == "frame" && object["version"] as? Int == 1)
        precondition(object["seq"] as? Int == seq && object["frame_id"] as? Int == frameID)
        precondition(object["session_id"] as? String == "test" && object["data"] == nil && object["png"] == nil)
        return try read(size)
    }
    static func checkBlockLayout() {
        let avcc: [UInt8] = [0,0,0,2,0x65,0x42,0,0,0,1,0x41]
        for chunks in [[avcc], [Array(avcc.prefix(3)), Array(avcc.dropFirst(3))]] {
            var block: CMBlockBuffer?
            precondition(CMBlockBufferCreateEmpty(allocator: nil, capacity: 2, flags: 0, blockBufferOut: &block) == noErr)
            for bytes in chunks {
                let start = CMBlockBufferGetDataLength(block!)
                precondition(CMBlockBufferAppendMemoryBlock(block!, memoryBlock: nil, length: bytes.count,
                    blockAllocator: kCFAllocatorDefault, customBlockSource: nil, offsetToData: 0,
                    dataLength: bytes.count, flags: kCMBlockBufferAssureMemoryNowFlag) == noErr)
                precondition(bytes.withUnsafeBytes {
                    CMBlockBufferReplaceDataBytes(with: $0.baseAddress!, blockBuffer: block!,
                        offsetIntoDestination: start, dataLength: bytes.count)
                } == noErr)
            }
            precondition(CMBlockBufferIsRangeContiguous(block!, atOffset: 0, length: avcc.count) == (chunks.count == 1))
            var annexB = Data()
            precondition(WindowCapture.appendNALUnits(block!, to: &annexB))
            precondition(annexB == Data([0,0,0,1,0x65,0x42,0,0,0,1,0x41]))
        }
    }
    static func checkWindowBurst(_ image: CVPixelBuffer) throws {
        var sockets = [Int32](repeating: 0, count: 2)
        precondition(socketpair(AF_UNIX, SOCK_STREAM, 0, &sockets) == 0)
        let source = Wire(sockets[0]), sink = Wire(sockets[1])
        let rate = VideoRateController()
        rate.configure(cap: 60, feedback: true)
        let window = WindowCapture(wire: source, session: "window", windowID: 1, width: 640, height: 480,
                                   revision: 1, token: UUID(), rate: rate) { fatalError("window failure") }
        defer { window.stop(); source.finish(); sink.finish() }
        func readable(_ milliseconds: Int32) -> Bool {
            var fd = pollfd(fd: sink.fd, events: Int16(POLLIN), revents: 0)
            return poll(&fd, 1, milliseconds) == 1
        }
        window.enqueue(image, revision: 1)
        let first = try sink.read()!
        let stream = first["stream_id"] as! NSNumber
        // Other windows share the same feedback window. Fill it to the
        // 250 ms ceiling, then leave just one valid image at the end.
        let backlog = (0..<15).map { _ in rate.sent()! }
        for _ in 0..<8 { window.enqueue(image, revision: 0) }
        window.enqueue(image, revision: 1)
        precondition(!readable(50), "backpressure must apply before encoding")
        let feedback = rate.acknowledge(backlog.last!)
        precondition(feedback.accepted && !feedback.changed)
        window.wakeAfterFeedback()
        precondition(readable(140), "valid feedback must wake the frame before the timer")
        let second = try sink.read()!
        precondition(second["frame_id"] as? UInt64 == backlog.last! + 1)
        precondition(second["stream_id"] as? NSNumber == stream)

        // Without feedback or another callback the timer must still deliver
        // the resting frame, even when every earlier sample was superseded.
        for _ in 0..<15 { _ = rate.sent() }
        for _ in 0..<8 { window.enqueue(image, revision: 0) }
        window.enqueue(image, revision: 1)
        precondition(readable(1000), "missing final window update")
        let last = try sink.read()!
        precondition(last["stream_id"] as? NSNumber == stream && last["key_frame"] as? Bool == false)
        window.enqueue(image, revision: 1)
        window.requestKeyframe()
        let refresh = try sink.read()!
        precondition(refresh["stream_id"] as? NSNumber == stream && refresh["key_frame"] as? Bool == true)
        let bytes = [UInt8](Data(base64Encoded: refresh["data"] as! String)!)
        precondition(bytes.indices.dropLast(4).contains { i in
            bytes[i...i+3].elementsEqual([0, 0, 0, 1]) && bytes[i+4] & 0x1f == 5
        }, "refresh must contain an IDR slice")
        precondition(!readable(300), "a delayed frame already sent as an IDR must not be sent twice")
        print("PASS: NV12 window, feedback wakeup, final update without feedback and in-place IDR")
    }
    static func main() async throws {
        checkBlockLayout()
        precondition(WindowCapture.displayFPS(reported: 0, configured: 120) == 120)
        precondition(WindowCapture.displayFPS(reported: nil, configured: 60) == 60)
        precondition(WindowCapture.displayFPS(reported: 59.94, configured: 120) == 60)
        precondition(WindowCapture.displayFPS(reported: 119.88, configured: 120) == 120)
        precondition(WindowCapture.captureInterval(fps:60, nativeFPS:60) == .zero)
        precondition(WindowCapture.captureInterval(fps:60, nativeFPS:120) == .zero)
        precondition(WindowCapture.captureInterval(fps:30, nativeFPS:120) == CMTime(value:1,timescale:30))
        precondition(WindowCapture.captureInterval(fps:60, nativeFPS:nil) == CMTime(value:1,timescale:60))
        precondition(WindowCapture.captureInterval(fps:30, nativeFPS:60) == CMTime(value:1,timescale:30))
        var sockets=[Int32](repeating:0,count:2)
        precondition(socketpair(AF_UNIX,SOCK_STREAM,0,&sockets)==0)
        let writer=Wire(sockets[0]), reader=Wire(sockets[1])
        let rate=VideoRateController(); rate.configure(cap:60,feedback:false)
        let capture=WindowCapture(wire:writer,session:"test",windowID:1,width:639,height:480,revision:1,token:UUID(),rate:rate) { fatalError("encoder failure") }
        var image:CVPixelBuffer?
        precondition(CVPixelBufferCreate(nil,640,480,kCVPixelFormatType_32BGRA,[kCVPixelBufferIOSurfacePropertiesKey:[:]] as CFDictionary,&image)==kCVReturnSuccess)
        capture.encode(image!)
        let first=try reader.read()!
        precondition(first["key_frame"] as? Bool == true)
        precondition(Data(base64Encoded: first["data"] as! String)!.starts(with: [0,0,0,1]))
        // 639 and 640 have identical padded codec dimensions. Revision still
        // needs a new independent stream for receiver decoder replacement.
        try await capture.update(width:640,height:480,revision:2)
        capture.encode(image!)
        let second=try reader.read()!
        precondition(second["key_frame"] as? Bool == true)
        precondition((first["stream_id"] as! NSNumber) != (second["stream_id"] as! NSNumber))
        precondition(second["geometry_revision"] as? Int == 2 && second["width"] as? Int == 640)
        capture.encode(image!)
        let third=try reader.read()!
        precondition((third["stream_id"] as! NSNumber) == (second["stream_id"] as! NSNumber))
        let payload = Data([0, 10, 255, 123, 0, 0x50, 0x46, 0x42])
        var prepared = writer.prepareFrame(["type":"frame"], session:"test", payload:payload)!
        func upgrade() throws {
            try writer.enableBinaryFrames(["version":1,"type":"local.binary_frame.enable"])
            let ready = try reader.read()!
            precondition(ready.count == 2 && ready["type"] as? String == "local.binary_frame.ready")
            precondition(writer.usesBinaryFrames && !reader.usesBinaryFrames)
        }
        try upgrade()
        rate.configure(cap:60,feedback:true)
        precondition(writer.enqueue(&prepared, rate:rate))
        let raced = try binaryFrame(reader.fd, seq:4, frameID:1)
        precondition(raced == payload, "an upgrade during frame preparation must win at enqueue")
        try upgrade()
        capture.encode(image!)
        let raw = try binaryFrame(reader.fd, seq:5, frameID:2)
        precondition(raw.starts(with:[0,0,0,1]))
        precondition(writer.send(["type":"window.destroyed","window_id":1]))
        let after = try reader.read()!
        precondition(after["seq"] as? Int == 6)
        print("PASS: ordered ready without seq, upgrade during preparation and raw VideoToolbox output")
        capture.stop(); writer.finish(); reader.finish()
        print("PASS actual VideoToolbox IDR generation across odd/even equal padded dimensions")

        precondition(socketpair(AF_UNIX,SOCK_STREAM,0,&sockets)==0)
        let source=Wire(sockets[0]), sink=Wire(sockets[1])
        let displayRate=VideoRateController()
        displayRate.configure(cap: 5, feedback: true)
        let display=WindowCapture(wire:source,session:"display",windowID:1,width:640,height:480,
                                  revision:1,token:UUID(),rate:displayRate,displayID:1) { fatalError("display failure") }
        var timeout = timeval(tv_sec: 4, tv_usec: 0)
        setsockopt(sockets[1], SOL_SOCKET, SO_RCVTIMEO, &timeout, socklen_t(MemoryLayout.size(ofValue: timeout)))
        var nv12: CVPixelBuffer?
        precondition(CVPixelBufferCreate(nil,640,480,kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
            [kCVPixelBufferIOSurfacePropertiesKey:[:]] as CFDictionary,&nv12)==kCVReturnSuccess)
        try checkWindowBurst(nv12!)
        display.enqueue(nv12!, revision:1, pts:CMTime(value:1,timescale:60))
        let initial = try sink.read()!
        precondition(initial["frame_id"] as? Int == 1)
        // A burst ending just after a refresh must produce one final update
        // without requiring another capture callback to kick the queue.
        for i in 2...13 { display.enqueue(nv12!, revision:1, pts:CMTime(value:Int64(i),timescale:60)) }
        // An old or duplicate callback must not overwrite the last valid
        // frame. The stale revision would otherwise make encode discard it.
        display.enqueue(nv12!, revision:0, pts:CMTime(value:12,timescale:60))
        display.enqueue(nv12!, revision:0, pts:CMTime(value:13,timescale:60))
        let last = try sink.read()!
        precondition(last["frame_id"] as? Int == 2)
        display.stop(); source.finish(); sink.finish()
        print("PASS: native refresh, NV12 display, reordered callbacks and final update after motion stops")
    }
}
