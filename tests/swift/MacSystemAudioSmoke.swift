import AVFAudio
import AudioToolbox
import CoreMedia
import Darwin
import Foundation
import LibOpus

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

private func testPackets(rate: Int, channels: Int, planar: Bool, integer: Bool, frames: Int = 480) throws -> [Data] {
    let layout = AVAudioChannelLayout(layoutTag: channels == 6 ? kAudioChannelLayoutTag_MPEG_5_1_A :
        (channels == 1 ? kAudioChannelLayoutTag_Mono : kAudioChannelLayoutTag_Stereo))!
    let format = AVAudioFormat(commonFormat: integer ? .pcmFormatInt16 : .pcmFormatFloat32,
                               sampleRate: Double(rate), interleaved: !planar, channelLayout: layout)
    let encoder = try OpusAudioEncoder(frames: frames)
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
        precondition(packets.count == start * 48_000 / rate / frames, "PCM framing drifted across callbacks")
    }
    precondition(packets.count == 9_600 / frames)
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
    checkSignal(signal, stereo: stereo)
}

private func crossDecode(_ packets: [Data], frames: Int, stereo: Bool) {
    var error: Int32 = 0
    guard let decoder = opus_decoder_create(48_000, 2, &error), error == OPUS_OK else {
        fatalError("libopus decoder initialization failed")
    }
    defer { opus_decoder_destroy(decoder) }
    var pcm = [Float](repeating: 0, count: 5760 * 2)
    var signal = [[Float](), [Float]()]
    for packet in packets {
        precondition((1...1275).contains(packet.count))
        let count = packet.withUnsafeBytes { bytes in
            opus_decode_float(decoder, bytes.bindMemory(to: UInt8.self).baseAddress,
                              Int32(bytes.count), &pcm, 5760, 0)
        }
        precondition(count == frames, "libopus decoded \(count) samples/channel, expected \(frames)")
        for i in 0..<frames {
            signal[0].append(pcm[i * 2])
            signal[1].append(pcm[i * 2 + 1])
        }
    }
    checkSignal(signal, stereo: stereo)
}

private func checkSignal(_ signal: [[Float]], stereo: Bool) {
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

    func publish(_ data: Data, frames: Int = 480, age: Double = 0) {
        let broadcast = lock.withLock { output! }
        broadcast.publish(data, frameSamples: frames, created: ProcessInfo.processInfo.systemUptime - age)
    }

    func expectDemand(_ expected: Set<Int>) {
        for _ in 0..<200 {
            if lock.withLock({ output?.demandedFrameSizes() }) == expected { return }
            usleep(5_000)
        }
        fatalError("unexpected frame size demand")
    }

    func capture(_ sample: CMSampleBuffer, with encoders: SystemAudioEncoders) throws {
        try encoders.append(sample, to: lock.withLock { output! })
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

private final class TestAudioOutput: AudioOutputBackend {
    private let lock = NSLock()
    private let journal: URL
    private var selected = "speaker"
    private var devices: [String: AudioOutputState]
    private var unavailable = false
    private var listener: (() -> Void)?
    private(set) var writes = 0
    var failNextWrite = false

    init(_ directory: URL, mute: [UInt32] = [0]) {
        journal = directory.appendingPathComponent("audio_takeover_restore.json")
        devices = ["speaker": AudioOutputState(uid: "speaker", mute: mute, volume: 0.625),
                   "usb": AudioOutputState(uid: "usb", mute: [0], volume: 0.5)]
    }

    func defaultOutput() throws -> AudioOutputState {
        try lock.withLock {
            guard !unavailable else { throw NodeError.audio_unavailable }
            return devices[selected]!
        }
    }

    func output(uid: String) throws -> AudioOutputState {
        try lock.withLock {
            guard let device = devices[uid] else { throw NodeError.audio_unavailable }
            return device
        }
    }

    func apply(_ target: AudioOutputState, replacing current: AudioOutputState) throws {
        let attrs = try FileManager.default.attributesOfItem(atPath: journal.path)
        precondition((attrs[.posixPermissions] as? NSNumber)?.intValue == 0o600)
        let previous = try JSONDecoder().decode(AudioOutputState.self, from: Data(contentsOf: journal))
        precondition(previous.uid == target.uid)
        try lock.withLock {
            precondition(devices[target.uid] == current)
            writes += 1
            devices[target.uid] = target
            listener?() // delivered asynchronously like CoreAudio's own-write notification
            if failNextWrite { failNextWrite = false; throw NodeError.audio_unavailable }
        }
    }

    func observe(_ output: AudioOutputState, on queue: DispatchQueue, changed: @escaping () -> Void) throws {
        lock.withLock { listener = { queue.async { changed() } } }
    }

    func stopObserving() { lock.withLock { listener = nil } }
    func setUnavailable(_ value: Bool) { lock.withLock { unavailable = value } }
    func change(device: String = "speaker", mute: [UInt32]? = nil, volume: Float? = nil) {
        lock.withLock {
            selected = device
            if let mute { devices[device]!.mute = mute }
            if let volume { devices[device]!.volume = volume }
            listener?()
        }
    }

    func expect(_ muted: Bool) {
        let actual = lock.withLock { devices["speaker"]! }
        precondition((actual.mute.isEmpty ? actual.volume == 0 : actual.mute.allSatisfy { $0 == 1 }) == muted)
        precondition(FileManager.default.fileExists(atPath: journal.path) == muted)
    }
}

private func checkRecovery(_ directory: URL) throws {
    try privateDirectory(directory)
    let journal = directory.appendingPathComponent("audio_takeover_restore.json")
    for mute: [UInt32] in [[0], [1], [1, 0], []] {
        let output = TestAudioOutput(directory, mute: mute)
        let saved = try output.defaultOutput()
        let controller = AudioTakeoverController(directory: directory, backend: output)
        let id = UUID()
        controller.request(.takeover, from: id) { mode, reason in
            precondition(mode == .takeover && reason == nil)
        }
        output.expect(true)
        controller.disconnect(UUID())
        precondition(controller.active)
        controller.disconnect(id)
        let restored = try output.defaultOutput()
        precondition(restored == saved && !FileManager.default.fileExists(atPath: journal.path))
        if mute == [1] { precondition(output.writes == 0) }

        // Simulate a crash after the write, then a different default at startup.
        try savePrivateData(JSONEncoder().encode(saved), to: journal)
        try output.apply(saved.silent, replacing: saved)
        output.change(device: "usb")
        let usb = try output.defaultOutput()
        _ = AudioTakeoverController(directory: directory, backend: output)
        let original = try output.output(uid: saved.uid), now = try output.defaultOutput()
        precondition(original == saved && now == usb && !FileManager.default.fileExists(atPath: journal.path))
    }
    let output = TestAudioOutput(directory, mute: [])
    let controller = AudioTakeoverController(directory: directory, backend: output)
    output.failNextWrite = true
    controller.request(.takeover, from: UUID()) { mode, reason in
        precondition(mode == .listen && reason == "unsupported")
    }
    output.expect(false)
    controller.request(.takeover, from: UUID()) { mode, reason in
        precondition(mode == .takeover || reason == "local_override")
    }
    output.change(volume: 0.25)
    precondition(!controller.active)
    let changed = try output.defaultOutput()
    precondition(changed.volume == 0.25)
    let missing = AudioOutputState(uid: "disconnected", mute: [0], volume: nil)
    try savePrivateData(JSONEncoder().encode(missing), to: journal)
    let pending = AudioTakeoverController(directory: directory, backend: output)
    precondition(!pending.supported && FileManager.default.fileExists(atPath: journal.path))
    try FileManager.default.removeItem(at: journal)
    print("PASS: private write-ahead audio journal, UID recovery, pre-muted/channel/volume restore, failed write and local slider override")
}

private final class AudioPeer {
    let wire: Wire

    init(_ path: String) throws {
        wire = Wire(try unixSocket(path, listening: false))
        var timeout = timeval(tv_sec: 3, tv_usec: 0)
        setsockopt(wire.fd, SOL_SOCKET, SO_RCVTIMEO, &timeout, socklen_t(MemoryLayout.size(ofValue: timeout)))
        try send("hello")
        let hello = try expect("hello")
        let caps = hello["capabilities"] as! [String]
        precondition(caps.contains("audio.system.opus.v1") && caps.contains("audio.takeover.v1") &&
                     caps.contains("audio.low_latency.v1"))
    }

    func send(_ type: String, _ fields: [String: Any] = [:], version: Int = 1) throws {
        var body = fields
        body["type"] = type
        body["version"] = version
        var data = try JSONSerialization.data(withJSONObject: body)
        data.append(10)
        try FileHandle(fileDescriptor: wire.fd, closeOnDealloc: false).write(contentsOf: data)
    }

    func checkSubscriptionSchema() throws {
        for bad in [NSNull(), 0, 120, 960, -240, "240", true, false, 240.5] as [Any] {
            try send("audio.subscribe", ["frame_samples": bad])
            try expectError("invalid_request")
        }
        // JSONSerialization may serialize a Double with an integral value as
        // an integer. Use raw syntax for these otherwise ambiguous inputs.
        for literal in ["240.0", "4.8e2"] {
            let line = "{\"type\":\"audio.subscribe\",\"version\":1,\"frame_samples\":\(literal)}\n"
            try FileHandle(fileDescriptor: wire.fd, closeOnDealloc: false).write(contentsOf: Data(line.utf8))
            try expectError("invalid_request")
        }
        try send("audio.subscribe", ["mode":"listen", "frame_samples":240, "extra":true])
        try expectError("invalid_request")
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

    func state(_ mode: String, _ reason: String? = nil) throws {
        let event = try expect("audio.state")
        precondition(event["mode"] as? String == mode)
        precondition(reason == nil ? event["reason"] is NSNull : event["reason"] as? String == reason)
    }

    func subscribe(_ mode: String? = nil, granted: String? = nil, frames: Int? = nil) throws {
        var fields = [String: Any]()
        fields["mode"] = mode
        fields["frame_samples"] = frames
        try send("audio.subscribe", fields)
        let format = try expect("audio.format")
        precondition(format.count == 8 && format["mode"] as? String == (granted ?? mode ?? "listen") &&
            wireBoolean(format["takeover_supported"]) == true && format["codec"] as? String == "opus" &&
            format["sample_rate"] as? Int == 48_000 && format["channels"] as? Int == 2 &&
            format["frame_samples"] as? Int == (frames ?? 480))
    }

    func frame(_ sequence: Int, _ data: Data) throws {
        let body = try expect("audio.frame")
        precondition(body.count == 5 && body["sequence"] as? Int == sequence &&
            body["timestamp_ms"] as? UInt64 != nil && body["data"] as? String == data.base64EncodedString())
    }

    func encodedFrame(_ sequence: Int, frames: Int) throws {
        let body = try expect("audio.frame")
        let data = Data(base64Encoded: body["data"] as! String)!
        precondition((1...1275).contains(data.count))
        let samples = data.withUnsafeBytes { bytes in
            opus_packet_get_nb_samples(bytes.bindMemory(to: UInt8.self).baseAddress!, Int32(bytes.count), 48_000)
        }
        precondition(body["sequence"] as? Int == sequence && samples == frames)
        try ack(sequence)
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

private func checkMixedSubscriptions(_ remote: String, _ source: TestAudioSource, short: Data) throws {
    let before = source.captures
    let normal = try AudioPeer(remote), fast = try AudioPeer(remote)
    let encoders = SystemAudioEncoders()
    var start = 0
    func capture(_ count: Int) throws {
        let format = AVAudioFormat(standardFormatWithSampleRate: 48_000, channels: 2)!
        let pcm = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: AVAudioFrameCount(count))!
        pcm.frameLength = pcm.frameCapacity
        for channel in 0..<2 { pcm.floatChannelData![channel].update(repeating: 0.1, count: count) }
        try source.capture(audioSample(pcm, start: start), with: encoders)
        start += count
    }

    try normal.subscribe(frames: 480)
    source.expectDemand([480])
    try capture(480)
    try normal.encodedFrame(1, frames: 480)
    try fast.subscribe("listen", frames: 240)
    source.expectDemand([240, 480])
    try capture(480)
    try normal.encodedFrame(2, frames: 480)
    try fast.encodedFrame(1, frames: 240)
    try fast.encodedFrame(2, frames: 240)
    normal.wire.finish()
    source.expectDemand([240])
    try capture(240)
    try fast.encodedFrame(3, frames: 240)

    // A new legacy encoder must start empty after the 5 ms-only interval.
    let legacy = try AudioPeer(remote)
    try legacy.subscribe()
    source.expectDemand([240, 480])
    try capture(240)
    try fast.encodedFrame(4, frames: 240)
    precondition(!legacy.readable(15))
    try capture(240)
    try fast.encodedFrame(5, frames: 240)
    try legacy.encodedFrame(1, frames: 480)
    precondition(source.captures == before + 1)

    // A state reply on the same ordered reader is a fence for prior ACKs.
    try fast.send("audio.mode", ["mode":"listen"])
    try fast.state("listen")
    source.publish(short, frames: 240, age: 0.045)
    for sequence in 7...16 {
        source.publish(short, frames: 240)
        try fast.frame(sequence, short)
    }
    source.publish(short, frames: 240)
    precondition(!fast.readable(20), "5 ms credit exceeded")
    try fast.ack(16)
    try fast.send("audio.mode", ["mode":"listen"])
    try fast.state("listen")
    source.publish(short, frames: 240)
    try fast.frame(18, short)
    try fast.ack(18)
    precondition(!legacy.readable(15), "5 ms frames escaped to legacy subscriber")
    fast.wire.finish()
    legacy.wire.finish()
    source.expectStopped()
    print("PASS: shared 240/480 capture, lazy encoders, per-size Opus routing, 10-packet credit and 40 ms expiry")
}

enum MacSystemAudioSmoke {
    @MainActor static func run() async throws {
        try checkPartialFrames()
        do {
            _ = try OpusAudioEncoder(frames: 120)
            fatalError("unsupported Opus frame size")
        } catch NodeError.invalid_request {}
        let packets = try testPackets(rate: 48_000, channels: 2, planar: false, integer: false)
        decodeAndCheck(packets, stereo: true)
        crossDecode(packets, frames: 480, stereo: true)
        let shortPackets = try testPackets(rate: 48_000, channels: 2, planar: false, integer: false, frames: 240)
        crossDecode(shortPackets, frames: 240, stereo: true)
        for (rate, channels, planar, integer) in [
            (48_000, 2, true, false), (48_000, 2, false, true), (48_000, 2, true, true),
            (44_100, 1, true, true), (96_000, 6, false, false)
        ] {
            let frames = try testPackets(rate: rate, channels: channels, planar: planar, integer: integer)
            decodeAndCheck(frames, stereo: channels == 2)
            let short = try testPackets(rate: rate, channels: channels, planar: planar, integer: integer, frames: 240)
            crossDecode(short, frames: 240, stereo: channels == 2)
        }
        print("PASS: AudioToolbox Opus, 120 native 480-sample packets, libopus cross-decode at 240/480 samples/channel, stereo tones, odd chunks, mono, surround and resampling")

        let directory = URL(fileURLWithPath: "/tmp/pf-audio-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: directory) }
        try checkRecovery(directory)
        let desktop = AudioDesktop(), source = TestAudioSource(), output = TestAudioOutput(directory)
        var terminated = false
        let node = try Node(directory, desktopSystem: desktop, systemAudio: SystemAudio(directory: directory, backend: output, makeSource: source.attach)) {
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
            try a.checkSubscriptionSchema()
            precondition(source.captures == 0)
            try a.subscribe()
            try a.expect("audio.heartbeat")
            source.publish(data, age: 0.055)
            precondition(!a.readable(40), "sent stale audio")
            source.publish(data)
            try a.frame(1, data)
            try a.ack(1)
            try b.subscribe()
            precondition(source.captures == 1)
            for sequence in 1...8 {
                source.publish(data)
                try b.frame(sequence, data)
                try a.frame(sequence + 1, data)
                try a.ack(sequence + 1)
            }
            source.publish(data)
            try a.frame(10, data)
            try a.ack(10)
            precondition(!b.readable(35), "credit exceeded")
            try b.ack(8)
            try b.ack(8)
            // Allow the independent socket reader to consume the cumulative ack.
            var resumed = false
            for sequence in 10...20 {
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
            print("PASS: strict audio.subscribe, shared capture, per-peer sequences, 8-packet credit, 50 ms expiry, idle heartbeat and sharing-off EOF")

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
            try checkMixedSubscriptions(remote, source, short: shortPackets[0])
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

            try video.send("audio.reclaim")
            try video.expectError("invalid_request")
            let owner = try AudioPeer(remote), listener = try AudioPeer(remote)
            for bad in ["invalid", true, NSNull()] as [Any] {
                try owner.send("audio.subscribe", ["mode":bad])
                try owner.expectError("invalid_request")
            }
            try owner.subscribe("takeover")
            output.expect(true)
            try manager.send("node.info")
            let status = try manager.expect("node.info")
            precondition(wireBoolean(status["audio_takeover_active"]) == true &&
                         wireBoolean(status["audio_takeover_supported"]) == true)
            try listener.subscribe("takeover", granted: "listen")
            try listener.state("listen", "busy")
            source.publish(data)
            try listener.frame(1, data)
            try listener.ack(1)
            try owner.frame(1, data)
            try owner.ack(1)
            try owner.send("audio.mode", ["mode":"listen"])
            try owner.state("listen")
            output.expect(false)
            try listener.send("audio.mode", ["mode":"takeover"])
            try listener.state("takeover")
            output.change(mute: [0])
            try listener.state("listen", "local_override")
            output.expect(false)
            try owner.send("audio.mode", ["mode":"takeover"])
            try owner.state("takeover")
            output.change(device: "usb")
            try owner.state("listen", "local_override")
            output.expect(false)
            output.change()
            try owner.send("audio.mode", ["mode":"takeover"])
            try owner.state("takeover")
            try manager.send("audio.reclaim")
            let reclaimed = try manager.expect("node.info")
            precondition(wireBoolean(reclaimed["audio_takeover_active"]) == false)
            try owner.state("listen", "reclaimed")
            output.expect(false)
            output.setUnavailable(true)
            try owner.send("audio.mode", ["mode":"takeover"])
            try owner.state("listen", "unsupported")
            output.setUnavailable(false)
            try owner.send("audio.mode")
            try owner.expectError("invalid_request")
            source.publish(data)
            try owner.frame(2, data)
            try owner.ack(2)
            try listener.frame(2, data)
            try listener.ack(2)
            try owner.send("audio.mode", ["mode":"takeover"])
            try owner.state("takeover")
            owner.wire.finish()
            for _ in 0..<100 {
                if !FileManager.default.fileExists(atPath: directory.appendingPathComponent("audio_takeover_restore.json").path) { break }
                usleep(5_000)
            }
            output.expect(false)
            try listener.send("audio.mode", ["mode":"takeover"])
            try listener.state("takeover")
            try share(false)
            try listener.expectClosed()
            source.expectStopped()
            output.expect(false)
            try share(true)
            print("PASS: takeover hot switch, busy, local unmute/output switch, local-only reclaim, unsupported, continuous frames and disconnect/sharing restore")

            let stalled = try AudioPeer(remote)
            try stalled.subscribe("takeover")
            let sent = ProcessInfo.processInfo.systemUptime
            source.publish(data)
            try stalled.frame(1, data)
            try stalled.ack(0)
            try stalled.expectClosed()
            precondition(ProcessInfo.processInfo.systemUptime - sent >= 0.49)
            source.expectStopped()

            output.expect(false)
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
            try stopping.subscribe("takeover")
            try manager.send("node.shutdown")
            try manager.expect("node.stopping")
            try stopping.expectClosed()
            output.expect(false)
            source.expectStopped()
        }.value
        precondition(terminated && !node.systemAudio.active)
        print("PASS: stalled receiver timeout, capture start failure, restart and node shutdown")
    }
}
