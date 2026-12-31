import Foundation
import CoreGraphics

@main struct AsyncVideoDecodeSmoke {
    static func queuedReferences() throws {
        let fixture = try Data(contentsOf: URL(fileURLWithPath: CommandLine.arguments[1]))
        let packets = (try JSONSerialization.jsonObject(with: fixture) as! [String: Any])["frames"] as! [String]
        let ready = DispatchSemaphore(value: 0), resume = DispatchSemaphore(value: 0)
        let done = DispatchSemaphore(value: 0)
        var credits: [Int] = [], displayed: [Int] = []
        let queue = VideoDecodeQueue { job, result, _ in
            let frame = try! result.get()
            let id = job.object["frame_id"] as! Int
            if id == 0 {
                // Hold the lane after the IDR until all dependent P-frames are queued.
                ready.signal()
                precondition(resume.wait(timeout: .now() + 5) == .success)
                return
            }
            credits.append(id)
            precondition(job.skipDisplay == (id < 4))
            if let frame {
                precondition(frame.sample != nil && frame.width == 640 && frame.height == 480)
                displayed.append(id)
            }
            if id == 5 { done.signal() }
        }
        defer { queue.close() }
        for id in 0...5 {
            try queue.submit(.init(window: 1, generation: 1, revision: id == 5 ? 2 : 1, stream: 1,
                width: 640, height: 480, encodedWidth: 640, encodedHeight: 480,
                data: Data(base64Encoded: packets[id])!, object: ["frame_id": id]))
            if id == 0 { precondition(ready.wait(timeout: .now() + 5) == .success) }
        }
        resume.signal()
        precondition(done.wait(timeout: .now() + 5) == .success)
        precondition(credits == [1, 2, 3, 4, 5] && displayed == [4, 5])
        print("PASS: four dependent P-frames decoded in order, only the latest per geometry creates a display sample")
    }
    static func main() throws {
        try queuedReferences()
        let entered = DispatchSemaphore(value: 0), release = DispatchSemaphore(value: 0)
        let other = DispatchSemaphore(value: 0), finished = DispatchSemaphore(value: 0)
        let lock = NSLock()
        var delivered: [UInt64] = []
        let queue = VideoDecodeQueue { job, result, _ in
            if case .failure = result { preconditionFailure("unexpected decode error") }
            lock.lock(); delivered.append(job.generation); lock.unlock()
            if job.window == 2 { other.signal() }
            if job.generation == 3 { finished.signal() }
        }
        queue.decodeOverride = { job in
            if job.generation == 1 { entered.signal(); _ = release.wait(timeout: .now() + 5) }
            return nil
        }
        func job(_ window: UInt32, _ generation: UInt64, bytes: Int = 1) -> VideoDecodeQueue.Job {
            .init(window: window, generation: generation, revision: 1, stream: 1, width: 2, height: 2, encodedWidth: 2, encodedHeight: 2,
                  data: Data(repeating: 0, count: bytes), object: [:])
        }
        try queue.submit(job(1, 1))
        precondition(entered.wait(timeout: .now() + 2) == .success)
        // Another stream must decode while stream 1's driver is blocked.
        try queue.submit(job(2, 2))
        precondition(other.wait(timeout: .now() + 2) == .success)
        queue.invalidate(1)
        try queue.submit(job(1, 3))
        precondition(finished.wait(timeout: .now() + 2) == .success)
        release.signal()
        Thread.sleep(forTimeInterval: 0.1)
        lock.lock(); let result = delivered; lock.unlock()
        precondition(result == [2, 3], "retired in-flight work cannot publish into a reused ID")
        queue.close()

        let hold = DispatchSemaphore(value: 0), started = DispatchSemaphore(value: 0)
        let bounded = VideoDecodeQueue { _, _, _ in }
        bounded.decodeOverride = { _ in started.signal(); _ = hold.wait(timeout: .now() + 5); return nil }
        try bounded.submit(job(1, 1, bytes: 12 * 1024 * 1024))
        precondition(started.wait(timeout: .now() + 2) == .success)
        try bounded.submit(job(1, 1, bytes: 12 * 1024 * 1024))
        do { try bounded.submit(job(1, 1)); preconditionFailure("unbounded compressed queue") }
        catch VideoDecodeError.invalidFrame { }
        bounded.close(); hold.signal()
        print("PASS: stalled decode isolation, retired/reused stream cancellation and in-flight compressed-byte budget")
    }
}
