import AVFAudio
import AudioToolbox
import CoreMedia
import Darwin
import Foundation

/// The test uses real sample buffers and system codecs, with no audio device,
/// capture permission, playback or recording of the user's login session.
private func audioSample(_ pcm: AVAudioPCMBuffer, start: Int) throws -> CMSampleBuffer {
    let rate = Int32(pcm.format.sampleRate)
    let timing = CMSampleTimingInfo(duration: CMTime(value: 1, timescale: rate),
        presentationTimeStamp: CMTime(value: Int64(start), timescale: rate), decodeTimeStamp: .invalid)
    let sample = try CMSampleBuffer(dataBuffer: nil, formatDescription: pcm.format.formatDescription,
                                   numSamples: Int(pcm.frameLength), sampleTimings: [timing], sampleSizes: [])
    try sample.setDataBuffer(fromAudioBufferList: pcm.audioBufferList)
    return sample
}

private func checkPartialFrames() throws {
    let encoder = try OpusAudioEncoder()
    var packets = 0
    for (rate, start, count, expected) in [(48_000, 0, 240, 0), (48_000, 4800, 240, 0),
                                            (48_000, 5040, 240, 1), (48_000, 5280, 240, 1),
                                            (44_100, 5071, 221, 1), (44_100, 5292, 220, 2)] {
        let format = AVAudioFormat(standardFormatWithSampleRate: Double(rate), channels: 2)!
        let pcm = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: 240)!
        pcm.frameLength = AVAudioFrameCount(count)
        for channel in 0..<2 { pcm.floatChannelData![channel].update(repeating: 0, count: Int(pcm.frameLength)) }
        try encoder.append(audioSample(pcm, start: start)) { _ in packets += 1 }
        precondition(packets == expected, "partial PCM retained across a discontinuity")
    }
}

private func testPackets(rate: Int, channels: Int, planar: Bool, integer: Bool) throws -> [Data] {
    let layout = AVAudioChannelLayout(layoutTag: channels == 6 ? kAudioChannelLayoutTag_MPEG_5_1_A :
        (channels == 1 ? kAudioChannelLayoutTag_Mono : kAudioChannelLayoutTag_Stereo))!
    let format = AVAudioFormat(commonFormat: integer ? .pcmFormatInt16 : .pcmFormatFloat32,
                               sampleRate: Double(rate), interleaved: !planar, channelLayout: layout)
    let encoder = try OpusAudioEncoder()
    var packets = [Data]()
    let chunks = [1, 67, 125, 883, 311, 19, 517]
    var start = 0, n = 0
    while start < rate / 5 {
        let count = min(chunks[n % chunks.count], rate / 5 - start)
        let pcm = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: AVAudioFrameCount(count))!
        pcm.frameLength = pcm.frameCapacity
        for channel in 0..<channels {
            for i in 0..<count {
                // Surround input carries only center-channel audio, so dropping
                // everything except the first two channels would fail this test.
                let level = channels <= 2 || channel == 2 ? 0.4 : 0
                let frequency = channels == 2 && channel == 1 ? 880.0 : 440.0
                let tone = level * sin(2 * .pi * frequency * Double(start + i) / Double(rate))
                if integer { pcm.int16ChannelData![channel][i * pcm.stride] = Int16(tone * 32767) }
                else { pcm.floatChannelData![channel][i * pcm.stride] = Float(tone) }
            }
        }
        try encoder.append(audioSample(pcm, start: start)) { packets.append($0) }
        start += count
        n += 1
        precondition(packets.count == start * 100 / rate, "PCM framing drifted across callbacks")
    }
    precondition(packets.count == 20)
    return packets
}

private func decodeAndCheck(_ packets: [Data], stereo: Bool) {
    var opus = AudioStreamBasicDescription(mSampleRate: 48_000, mFormatID: kAudioFormatOpus,
        mFormatFlags: 0, mBytesPerPacket: 0, mFramesPerPacket: 480, mBytesPerFrame: 0,
        mChannelsPerFrame: 2, mBitsPerChannel: 0, mReserved: 0)
    let input = AVAudioFormat(streamDescription: &opus)!
    let output = AVAudioFormat(standardFormatWithSampleRate: 48_000, channels: 2)!
    let decoder = AVAudioConverter(from: input, to: output)!
    let packet = AVAudioCompressedBuffer(format: input, packetCapacity: 1, maximumPacketSize: 1275)
    // Give the decoder enough room to expose a wrong (e.g. 20 ms) duration.
    let pcm = AVAudioPCMBuffer(pcmFormat: output, frameCapacity: 5760)!
    var signal = [[Float](), [Float]()]
    // Core Audio trims its initial decoder priming samples. Warm it up before
    // measuring the duration of every supplied Opus packet, including the first.
    for (index, data) in ([packets[0]] + packets).enumerated() {
        precondition((1...1275).contains(data.count))
        packet.packetCount = 1
        packet.byteLength = UInt32(data.count)
        data.copyBytes(to: packet.data.assumingMemoryBound(to: UInt8.self), count: data.count)
        packet.packetDescriptions!.pointee = AudioStreamPacketDescription(
            mStartOffset: 0, mVariableFramesInPacket: 0, mDataByteSize: packet.byteLength)
        var error: NSError?, supplied = false
        let status = decoder.convert(to: pcm, error: &error) { _, flag in
            if supplied { flag.pointee = .noDataNow; return nil }
            supplied = true
            flag.pointee = .haveData
            return packet
        }
        precondition(status != .error && error == nil && supplied)
        if index == 0 { continue }
        precondition(pcm.frameLength == 480)
        for channel in 0..<2 {
            signal[channel].append(contentsOf: UnsafeBufferPointer(start: pcm.floatChannelData![channel], count: 480))
        }
    }
    for channel in 0..<2 {
        let frequency = stereo && channel == 1 ? 880.0 : 440.0
        var real = 0.0, imaginary = 0.0
        for (i, sample) in signal[channel].enumerated() {
            let angle = Double(i) * 2 * .pi * frequency / 48_000
            real += Double(sample) * cos(angle)
            imaginary += Double(sample) * sin(angle)
        }
        precondition(hypot(real, imaginary) / Double(signal[channel].count) > 0.025,
                     "missing tone at \(frequency) Hz on channel \(channel)")
    }
}

@MainActor private final class AudioDesktop: DesktopSystem {
    var permitted = false
    override var recording: Bool { permitted }
    override var locked: Bool { false }
    override var trusted: Bool { false }
}

/// Substitute only the OS capture lifecycle. Audio still uses the production
/// broadcast, IPC sockets, timers, strict reader and writer.
private final class TestAudioSource: SystemAudioSource {
    private let lock = NSLock()
    private var output: AudioBroadcast?
    private var starts = 0, stops = 0
    private var failStart = false
    private var pauseStart = false
    private var pending: CheckedContinuation<Void, Never>?

    func attach(_ broadcast: AudioBroadcast) -> TestAudioSource {
        lock.withLock {
            precondition(output == nil, "overlapping audio captures")
            output = broadcast
        }
        return self
    }

    func start() async throws {
        let pause = try lock.withLock {
            starts += 1
            if failStart { failStart = false; throw NodeError.audio_unavailable }
            return pauseStart
        }
        if pause {
            // Like an in-progress system call, complete even after cancellation.
            await withCheckedContinuation { continuation in lock.withLock { pending = continuation } }
        }
    }

    func stop() async {
        lock.withLock { output = nil; stops += 1 }
    }

    func publish(_ data: Data, age: Double = 0) {
        let broadcast = lock.withLock { output! }
        broadcast.publish(data, created: ProcessInfo.processInfo.systemUptime - age)
    }

    func failNextStart() { lock.withLock { failStart = true } }
    var captures: Int { lock.withLock { starts } }

    func pauseNextStart() { lock.withLock { pauseStart = true } }
    func expectPending() {
        for _ in 0..<200 {
            if lock.withLock({ pending != nil }) { return }
            usleep(5_000)
        }
        fatalError("capture did not start")
    }
    func resumeStart() {
        let continuation = lock.withLock {
            pauseStart = false
            defer { pending = nil }
            return pending!
        }
        continuation.resume()
    }

    func expectStopped() {
        for _ in 0..<200 {
            if lock.withLock({ output == nil && starts == stops }) { return }
            usleep(5_000)
        }
        fatalError("last subscriber did not release capture")
    }
}

private final class AudioPeer {
    let wire: Wire

    init(_ path: String) throws {
        wire = Wire(try unixSocket(path, listening: false))
        var timeout = timeval(tv_sec: 3, tv_usec: 0)
        setsockopt(wire.fd, SOL_SOCKET, SO_RCVTIMEO, &timeout, socklen_t(MemoryLayout.size(ofValue: timeout)))
        try send("hello")
        let hello = try expect("hello")
        precondition((hello["capabilities"] as! [String]).contains("audio.system.opus.v1"))
    }

    func send(_ type: String, _ fields: [String: Any] = [:], version: Int = 1) throws {
        var body = fields
        body["type"] = type
        body["version"] = version
        var data = try JSONSerialization.data(withJSONObject: body)
        data.append(10)
        try FileHandle(fileDescriptor: wire.fd, closeOnDealloc: false).write(contentsOf: data)
    }

    @discardableResult func expect(_ type: String) throws -> [String: Any] {
        guard let body = try wire.read() else { fatalError("missing \(type)") }
        precondition(body["version"] as? Int == 1 && body["type"] as? String == type, "expected \(type)")
        return body
    }

    func expectError(_ code: String) throws {
        let body = try expect("error")
        precondition(body["code"] as? String == code, "expected \(code)")
    }

    func subscribe() throws {
        try send("audio.subscribe")
        let format = try expect("audio.format")
        precondition(format.count == 6 && format["codec"] as? String == "opus" &&
            format["sample_rate"] as? Int == 48_000 && format["channels"] as? Int == 2 &&
            format["frame_samples"] as? Int == 480)
    }

    func frame(_ sequence: Int, _ data: Data) throws {
        let body = try expect("audio.frame")
        precondition(body.count == 5 && body["sequence"] as? Int == sequence &&
            body["timestamp_ms"] as? UInt64 != nil && body["data"] as? String == data.base64EncodedString())
    }

    func ack(_ sequence: Int) throws {
        try send("audio.ack", ["sequence":sequence, "playback":["underruns":0]])
    }

    func readable(_ milliseconds: Int32) -> Bool {
        var fd = pollfd(fd: wire.fd, events: Int16(POLLIN), revents: 0)
        return poll(&fd, 1, milliseconds) > 0
    }

    func expectClosed() throws {
        precondition(readable(1_500), "connection remained open")
        let extra = try wire.read()
        precondition(extra == nil, "unexpected event before EOF")
    }
}

enum MacSystemAudioSmoke {
    @MainActor static func run() async throws {
        try checkPartialFrames()
        let packets = try testPackets(rate: 48_000, channels: 2, planar: false, integer: false)
        decodeAndCheck(packets, stereo: true)
        for (rate, channels, planar, integer) in [
            (48_000, 2, true, false), (48_000, 2, false, true), (48_000, 2, true, true),
            (44_100, 1, true, true), (96_000, 6, false, false)
        ] {
            let frames = try testPackets(rate: rate, channels: channels, planar: planar, integer: integer)
            decodeAndCheck(frames, stereo: channels == 2)
        }
        print("PASS: native Opus roundtrip, 120 packets at 480 samples/channel, odd planar/interleaved Float32/Int16 chunks, mono, surround and resampling")

        let directory = URL(fileURLWithPath: "/tmp/pf-audio-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: directory) }
        let desktop = AudioDesktop(), source = TestAudioSource()
        var terminated = false
        let node = try Node(directory, desktopSystem: desktop, systemAudio: SystemAudio(makeSource: source.attach)) {
            terminated = true
        }
        // Test the session guard independently of the video negotiation flag.
        var pair = [Int32](repeating: 0, count: 2)
        precondition(socketpair(AF_UNIX, SOCK_STREAM, 0, &pair) == 0)
        defer { Darwin.close(pair[1]) }
        let client = Client(Wire(pair[0]), local: false)
        let monitor = DesktopMonitor(displayID: 17, name: nil, width: 1920, height: 1080, primary: true)
        client.session = PublishedDesktop(monitor, publisher: node.publisher, system: desktop)
        node.publisher.sharing = true
        do {
            try await node.handle(["version":1,"type":"audio.subscribe"], client)
            fatalError("audio accepted on a leased connection")
        } catch NodeError.audio_unavailable {}
        node.publisher.sharing = false

        try node.listen("node.sock", local: false)
        try node.listen("management.sock", local: true)
        let remote = directory.appendingPathComponent("node.sock").path
        let local = directory.appendingPathComponent("management.sock").path
        let data = packets[0]
        try await Task.detached {
            let manager = try AudioPeer(local), video = try AudioPeer(remote)
            func share(_ enabled: Bool) throws {
                try manager.send("sharing.set", ["enabled":enabled])
                let info = try manager.expect("node.info")
                precondition(wireBoolean(info["sharing_enabled"]) == enabled)
            }
            try video.send("audio.subscribe")
            try video.expectError("sharing_disabled")
            try share(true)
            try video.send("audio.subscribe")
            try video.expectError("screen_recording_required")
            await MainActor.run { desktop.permitted = true }
            try video.send("video.enable", ["codec":"h264"])
            try video.expect("video.ready")
            try video.send("audio.subscribe")
            try video.expectError("audio_unavailable")
            precondition(source.captures == 0)
            print("PASS: audio capability, sharing and recording permission gates, dedicated session/video connections")

            let a = try AudioPeer(remote), b = try AudioPeer(remote)
            try a.subscribe()
            try a.expect("audio.heartbeat")
            source.publish(data, age: 0.100)
            precondition(!a.readable(40), "sent stale audio")
            source.publish(data)
            try a.frame(1, data)
            try a.ack(1)
            try b.subscribe()
            precondition(source.captures == 1)
            for sequence in 1...16 {
                source.publish(data)
                try b.frame(sequence, data)
                try a.frame(sequence + 1, data)
                try a.ack(sequence + 1)
            }
            source.publish(data)
            try a.frame(18, data)
            try a.ack(18)
            precondition(!b.readable(35), "credit exceeded")
            try b.ack(16)
            try b.ack(16)
            // Allow the independent socket reader to consume the cumulative ack.
            var resumed = false
            for sequence in 18...28 {
                source.publish(data)
                try a.frame(sequence + 1, data)
                try a.ack(sequence + 1)
                if b.readable(15) {
                    try b.frame(sequence, data)
                    try b.ack(sequence)
                    resumed = true
                    break
                }
            }
            precondition(resumed)
            try share(false)
            try a.expectClosed()
            try b.expectClosed()
            source.expectStopped()
            print("PASS: shared capture, per-peer sequences/credits, 60 ms age filter, idle heartbeat and immediate sharing-off EOF")

            try share(true)
            let steady = try AudioPeer(remote)
            try steady.subscribe()
            var heartbeat = false
            for sequence in 1...35 {
                source.publish(data)
                guard var message = try steady.wire.read() else { fatalError("missing active audio") }
                if message["type"] as? String == "audio.heartbeat" {
                    heartbeat = true
                    message = try steady.expect("audio.frame")
                }
                precondition(message["sequence"] as? Int == sequence)
                try steady.ack(sequence)
                if heartbeat { break }
                usleep(40_000)
            }
            precondition(heartbeat)
            let late = try AudioPeer(remote)
            try late.subscribe()
            source.publish(data)
            try late.frame(1, data)
            try late.ack(1)
            try late.ack(0)
            try late.expectError("audio_unavailable")
            try late.expectClosed()
            precondition(source.captures == 2)
            steady.wire.finish()
            source.expectStopped()
            for (type, sequence, version) in [
                ("audio.ack", 1 as Any, 1), ("audio.ack", -1, 1), ("audio.ack", false, 1),
                ("audio.ack", "0", 1), ("audio.ack", 0.5, 1), ("audio.ack", 0, 2),
                ("video.enable", 0, 1)
            ] {
                let peer = try AudioPeer(remote)
                try peer.subscribe()
                try peer.send(type, ["sequence":sequence], version: version)
                try peer.expectError("audio_unavailable")
                try peer.expectClosed()
                source.expectStopped()
            }
            print("PASS: active heartbeat, strict ack type/version/range/order, last-disconnect cleanup")

            let stalled = try AudioPeer(remote)
            try stalled.subscribe()
            let sent = ProcessInfo.processInfo.systemUptime
            source.publish(data)
            try stalled.frame(1, data)
            try stalled.ack(0)
            try stalled.expectClosed()
            precondition(ProcessInfo.processInfo.systemUptime - sent >= 0.49)
            source.expectStopped()

            source.failNextStart()
            let failed = try AudioPeer(remote)
            try failed.send("audio.subscribe")
            try failed.expectError("audio_unavailable")
            try failed.expectClosed()
            source.expectStopped()

            source.pauseNextStart()
            let starting = try AudioPeer(remote)
            try starting.send("audio.subscribe")
            source.expectPending()
            try share(false)
            try starting.expectClosed()
            try share(true)
            let next = try AudioPeer(remote)
            try next.send("audio.subscribe")
            precondition(!next.readable(30), "new stream started before previous teardown")
            source.resumeStart()
            try next.expect("audio.format")
            source.publish(data)
            try next.frame(1, data)
            await MainActor.run {
                desktop.permitted = false
                node.checkSessions()
                desktop.permitted = true
            }
            try next.expectClosed()
            source.expectStopped()
            print("PASS: sharing disabled during startup, serialized restart and recording permission revoked")

            let stopping = try AudioPeer(remote)
            try stopping.subscribe()
            try manager.send("node.shutdown")
            try manager.expect("node.stopping")
            try stopping.expectClosed()
            source.expectStopped()
        }.value
        precondition(terminated && !node.systemAudio.active)
        print("PASS: stalled receiver timeout, capture start failure, restart and node shutdown")
    }
}
