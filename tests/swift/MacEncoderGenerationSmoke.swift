import Foundation
import CoreVideo
import Darwin
@main struct MacEncoderGenerationSmoke {
    static func main() async throws {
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
        display.enqueue(image!, revision:1)
        let initial = try sink.read()!
        precondition(initial["frame_id"] as? Int == 1)
        // A burst ending just after a refresh must produce one final update
        // without requiring another capture callback to kick the queue.
        for _ in 0..<12 { display.enqueue(image!, revision:1) }
        let last = try sink.read()!
        precondition(last["frame_id"] as? Int == 2)
        display.stop(); source.finish(); sink.finish()
        print("PASS: coalesced display burst presents the final update after motion stops")
    }
}
