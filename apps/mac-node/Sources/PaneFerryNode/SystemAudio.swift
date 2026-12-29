import AudioToolbox
import CoreMedia
import Foundation
import ScreenCaptureKit

/// One encoder per active frame size, confined to the serial sample queue.
final class OpusAudioEncoder {
    static let rate = 48_000
    static let defaultFrames = 480
    static let lowLatencyFrames = 240
    static let maxBytes = 1_275
    static func supports(_ frames: Int) -> Bool {
        frames == lowLatencyFrames || frames == defaultFrames
    }
    static func ageLimit(for frames: Int) -> TimeInterval {
        frames == lowLatencyFrames ? 0.040 : 0.050
    }
    let frames: Int
    private let converter: AudioConverterRef
    private var frame = [SIMD2<Float>]()
    private var previous = SIMD2<Float>.zero
    private var inputRate = 0.0
    private var nextPTS = Double.nan
    private var phase = 0.0
    // Core Audio can advertise a 1276-byte maximum. Check the actual packet
    // against the smaller wire limit after conversion.
    private var compressed = [UInt8](repeating: 0, count: 2_048)

    init(frames: Int = OpusAudioEncoder.defaultFrames) throws {
        guard Self.supports(frames) else { throw NodeError.invalid_request }
        self.frames = frames
        var input = AudioStreamBasicDescription(mSampleRate: Double(Self.rate), mFormatID: kAudioFormatLinearPCM,
            mFormatFlags: kAudioFormatFlagsNativeFloatPacked, mBytesPerPacket: 8, mFramesPerPacket: 1,
            mBytesPerFrame: 8, mChannelsPerFrame: 2, mBitsPerChannel: 32, mReserved: 0)
        var output = AudioStreamBasicDescription(mSampleRate: Double(Self.rate), mFormatID: kAudioFormatOpus,
            mFormatFlags: 0, mBytesPerPacket: 0, mFramesPerPacket: UInt32(frames),
            mBytesPerFrame: 0, mChannelsPerFrame: 2, mBitsPerChannel: 0, mReserved: 0)
        var ref: AudioConverterRef?
        guard AudioConverterNew(&input, &output, &ref) == noErr, let ref else { throw NodeError.audio_unavailable }
        converter = ref
        var bitrate: UInt32 = 128_000
        _ = AudioConverterSetProperty(ref, kAudioConverterEncodeBitRate, UInt32(MemoryLayout.size(ofValue: bitrate)), &bitrate)
        frame.reserveCapacity(frames)
    }

    deinit { AudioConverterDispose(converter) }

    func append(_ sample: CMSampleBuffer, emit: (Data) -> Void) throws {
        guard let format = sample.formatDescription?.audioStreamBasicDescription,
              format.mFormatID == kAudioFormatLinearPCM,
              (8_000...192_000).contains(format.mSampleRate),
              (1...32).contains(format.mChannelsPerFrame),
              format.mFormatFlags & kAudioFormatFlagIsBigEndian == 0 else { throw NodeError.audio_unavailable }
        let channels = Int(format.mChannelsPerFrame)
        let float = format.mFormatFlags & kAudioFormatFlagIsFloat != 0
        let width = float ? 4 : 2
        let count = sample.numSamples
        guard format.mBitsPerChannel == width * 8, float || format.mFormatFlags & kAudioFormatFlagIsSignedInteger != 0,
              count > 0 else { throw NodeError.audio_unavailable }
        // A paused output device can leave a partial frame. Don't splice old
        // samples into the first packet after a gap or rate change.
        let pts = sample.presentationTimeStamp.seconds
        let discontinuity = inputRate != format.mSampleRate || pts - nextPTS > Self.ageLimit(for: frames)
        if discontinuity {
            frame.removeAll(keepingCapacity: true)
            inputRate = format.mSampleRate
            phase = 0
        }
        nextPTS = pts + Double(count) / inputRate
        try sample.withAudioBufferList { buffers, _ in
            let planar = buffers.count == channels
            let stride = planar ? 1 : channels
            guard planar || buffers.count == 1, format.mBytesPerFrame == width * stride,
                  buffers.allSatisfy({ $0.mNumberChannels == stride && $0.mData != nil &&
                      count <= Int($0.mDataByteSize) / (width * stride) }) else { throw NodeError.audio_unavailable }
            for i in 0..<count {
                func read(_ channel: Int) -> Float {
                    let data = buffers[planar ? channel : 0].mData!
                    let offset = (planar ? i : i * channels + channel) * width
                    if float { return data.loadUnaligned(fromByteOffset: offset, as: Float.self) }
                    return Float(data.loadUnaligned(fromByteOffset: offset, as: Int16.self)) / 32_768
                }
                let stereo = Self.stereo(channels, read)
                if inputRate == Double(Self.rate) {
                    try push(stereo, emit: emit)
                } else {
                    // Linear interpolation with a fractional position shared across callbacks.
                    if discontinuity && i == 0 { previous = stereo }
                    phase += Double(Self.rate)
                    while phase >= inputRate {
                        phase -= inputRate
                        let weight = Float(phase / Double(Self.rate))
                        try push(stereo + (previous - stereo) * weight, emit: emit)
                    }
                    previous = stereo
                }
            }
        }
    }

    private static func stereo(_ channels: Int, _ read: (Int) -> Float) -> SIMD2<Float> {
        if channels == 1 { return SIMD2(repeating: read(0)) }
        var pair = SIMD2(read(0), read(1))
        if channels == 2 { return pair }
        // Quad surround or L/R, center, optional LFE, then surround pairs.
        // Omit the LFE and normalize the remaining mix.
        var weight: Float = 1
        if channels != 4 {
            pair += SIMD2(repeating: read(2) * 0.707)
            weight += 0.707
        }
        let firstSurround = channels == 4 ? 2 : (channels == 5 ? 3 : 4)
        for i in stride(from: firstSurround, to: channels, by: 2) {
            pair += SIMD2(read(i), read(min(i + 1, channels - 1))) * 0.707
            weight += 0.707
        }
        return pair / weight
    }

    private func push(_ stereo: SIMD2<Float>, emit: (Data) -> Void) throws {
        frame.append(stereo)
        guard frame.count == frames else { return }
        defer { frame.removeAll(keepingCapacity: true) }
        var packets: UInt32 = 1
        var description = AudioStreamPacketDescription()
        let status = frame.withUnsafeMutableBytes { pcm in
            var input = AudioBuffer(mNumberChannels: 2, mDataByteSize: UInt32(pcm.count), mData: pcm.baseAddress)
            return compressed.withUnsafeMutableBytes { bytes in
                var output = AudioBufferList(mNumberBuffers: 1, mBuffers: AudioBuffer(
                    mNumberChannels: 2, mDataByteSize: UInt32(bytes.count), mData: bytes.baseAddress))
                return AudioConverterFillComplexBuffer(converter, { _, count, buffers, _, context in
                    let source = context!.assumingMemoryBound(to: AudioBuffer.self)
                    guard source.pointee.mData != nil else { count.pointee = 0; return kAudio_ParamError }
                    buffers.pointee = AudioBufferList(mNumberBuffers: 1, mBuffers: source.pointee)
                    count.pointee = source.pointee.mDataByteSize / 8
                    source.pointee.mData = nil
                    return noErr
                }, &input, &packets, &output, &description)
            }
        }
        let length = Int(description.mDataByteSize)
        guard status == noErr, packets == 1, description.mStartOffset == 0,
              (1...Self.maxBytes).contains(length) else { throw NodeError.audio_unavailable }
        emit(Data(compressed.prefix(length)))
    }
}

/// All methods are called under the broadcast lock. Wire owns the actual socket I/O.
private final class AudioSubscriber {
    let wire: Wire
    let frameSamples: Int
    private let maxOutstanding: Int
    private let ageLimit: TimeInterval
    private var started: TimeInterval = 0
    private var heartbeat: TimeInterval = 0
    private var lastAck: UInt64 = 0, lastSent: UInt64 = 0, sequence: UInt64 = 0
    private var outstanding = [(sequence: UInt64, sent: TimeInterval)]()

    let id: UUID
    let initialMode: AudioMode
    private let takeover: AudioTakeoverController

    init(_ client: Client, mode: AudioMode, frameSamples: Int, takeover: AudioTakeoverController) {
        id = client.id
        wire = client.wire
        self.frameSamples = frameSamples
        maxOutstanding = frameSamples == OpusAudioEncoder.lowLatencyFrames ? 10 : 8
        ageLimit = OpusAudioEncoder.ageLimit(for: frameSamples)
        initialMode = mode
        self.takeover = takeover
    }

    func change(_ mode: AudioMode) {
        takeover.request(mode, from: id, notify: notify)
    }

    private func notify(_ mode: AudioMode, _ reason: String?) {
        if !wire.sendAudio(["type":"audio.state", "mode":mode.rawValue, "reason":reason as Any? ?? NSNull()]) {
            wire.finish()
        }
    }

    func begin() {
        started = ProcessInfo.processInfo.systemUptime
        heartbeat = started
        takeover.request(initialMode, from: id, format: { [self] granted, supported in
            if !wire.sendAudio(["type":"audio.format", "codec":"opus", "sample_rate":OpusAudioEncoder.rate,
                                "channels":2, "frame_samples":frameSamples,
                                "mode":granted.rawValue, "takeover_supported":supported]) { wire.finish() }
        }, notify: notify)
    }

    func send(_ data: String, created: TimeInterval, now: TimeInterval) {
        // Keep gaps after a drop so receivers can apply short Opus loss concealment.
        if lastSent != 0 { sequence += 1 }
        let expiry = created + ageLimit
        guard outstanding.count < maxOutstanding, now <= expiry else { return }
        if lastSent == 0 { sequence = 1 }
        let timestamp = UInt64(max(0, created - started) * 1000)
        guard wire.sendAudio(["type":"audio.frame", "sequence":sequence, "timestamp_ms":timestamp,
                              "data":data], expiresAt: expiry) else { wire.finish(); return }
        lastSent = sequence
        outstanding.append((sequence, now))
    }

    private func stalled(_ now: TimeInterval) -> Bool {
        guard let oldest = outstanding.first else { return false }
        return now - oldest.sent > 0.500
    }

    func acknowledge(_ ack: UInt64) throws {
        guard ack >= lastAck, ack <= lastSent, !stalled(ProcessInfo.processInfo.systemUptime)
        else { throw NodeError.audio_unavailable }
        lastAck = ack
        while let first = outstanding.first, first.sequence <= ack { outstanding.removeFirst() }
    }

    func maintain(_ now: TimeInterval) {
        if stalled(now) { takeover.disconnect(id); wire.finish(); return }
        if now - heartbeat >= 1 {
            heartbeat = now
            if !wire.sendAudio(["type":"audio.heartbeat"]) { wire.finish() }
        }
    }
}

/// A capture generation. Samples are encoded and distributed synchronously on
/// the SCK queue. No asynchronous per-packet tasks or unbounded sample queues.
final class AudioBroadcast {
    private let lock = NSLock()
    private var subscribers = [UUID: AudioSubscriber]()
    private var ready = false, failed = false

    private let takeover: AudioTakeoverController

    init(_ takeover: AudioTakeoverController) { self.takeover = takeover }

    func add(_ client: Client, mode: AudioMode, frameSamples: Int) throws {
        try lock.withLock {
            guard !failed else { throw NodeError.audio_unavailable }
            guard OpusAudioEncoder.supports(frameSamples) else { throw NodeError.invalid_request }
            let subscriber = AudioSubscriber(client, mode: mode, frameSamples: frameSamples, takeover: takeover)
            subscribers[client.id] = subscriber
            if ready { subscriber.begin() }
        }
    }

    // Release independently of AppKit (e.g. a busy main thread on EOF).
    @discardableResult func remove(_ id: UUID) -> Bool {
        lock.withLock {
            takeover.disconnect(id)
            subscribers.removeValue(forKey: id)
            return subscribers.isEmpty
        }
    }

    func handle(_ request: [String: Any], from id: UUID) throws {
        if request["type"] as? String == "audio.mode" {
            // Wire.read already validated version and type.
            try lock.withLock {
                guard ready, !failed, let subscriber = subscribers[id] else { throw NodeError.audio_unavailable }
                guard request.count == 3, let mode = try? AudioMode.parse(request["mode"]) else {
                    subscriber.wire.sendAudio(["type":"error", "code":"invalid_request"])
                    return
                }
                subscriber.change(mode)
            }
            return
        }
        guard request["type"] as? String == "audio.ack",
              let version = request["version"] as? NSNumber, CFGetTypeID(version) != CFBooleanGetTypeID(),
              version.stringValue == "1",
              request.keys.allSatisfy({ ["version", "type", "sequence", "playback"].contains($0) }),
              request["playback"] == nil || request["playback"] is [String: Any],
              let number = request["sequence"] as? NSNumber, CFGetTypeID(number) != CFBooleanGetTypeID(),
              let ack = UInt64(number.stringValue) else { throw NodeError.audio_unavailable }
        try lock.withLock {
            guard ready, !failed, let subscriber = subscribers[id] else { throw NodeError.audio_unavailable }
            try subscriber.acknowledge(ack)
        }
    }

    func demandedFrameSizes() -> Set<Int> {
        lock.withLock {
            guard ready, !failed else { return [] }
            return Set(subscribers.values.map(\.frameSamples))
        }
    }

    func publish(_ packet: Data, frameSamples: Int, created: TimeInterval) {
        lock.withLock {
            guard ready, !failed else { return }
            let now = ProcessInfo.processInfo.systemUptime
            let data = packet.base64EncodedString()
            for subscriber in subscribers.values where subscriber.frameSamples == frameSamples {
                subscriber.send(data, created: created, now: now)
            }
        }
    }

    func fail() { lock.withLock { failed = true } }

    func run() async throws {
        try lock.withLock {
            guard !failed else { throw NodeError.audio_unavailable }
            ready = true
            for subscriber in subscribers.values { subscriber.begin() }
        }
        while true {
            try await Task.sleep(nanoseconds: 50_000_000)
            try lock.withLock {
                guard !failed else { throw NodeError.audio_unavailable }
                let now = ProcessInfo.processInfo.systemUptime
                for subscriber in subscribers.values { subscriber.maintain(now) }
            }
        }
    }

    func close(error: Bool = false) {
        lock.withLock {
            failed = true
            for subscriber in subscribers.values {
                takeover.disconnect(subscriber.id)
                let wire = subscriber.wire
                if error {
                    wire.sendAudio(["type":"error", "code":"audio_unavailable"])
                    DispatchQueue.global().async { wire.flushAndFinish() }
                } else { wire.finish() }
            }
            subscribers.removeAll()
        }
    }
}

protocol SystemAudioSource: AnyObject {
    func start() async throws
    func stop() async
}

/// Used only on the source's serial sample queue. Drop partial PCM along with
/// an idle encoder so a later subscriber cannot inherit an old packet tail.
final class SystemAudioEncoders {
    private var encoders = [Int: OpusAudioEncoder]()

    func append(_ sample: CMSampleBuffer, to output: AudioBroadcast) throws {
        let created = ProcessInfo.processInfo.systemUptime
        let demand = output.demandedFrameSizes()
        for frames in [OpusAudioEncoder.lowLatencyFrames, OpusAudioEncoder.defaultFrames] {
            guard demand.contains(frames) else {
                encoders.removeValue(forKey: frames)
                continue
            }
            if encoders[frames] == nil { encoders[frames] = try OpusAudioEncoder(frames: frames) }
            try encoders[frames]?.append(sample) { packet in
                output.publish(packet, frameSamples: frames, created: created)
            }
        }
    }
}

private final class ScreenAudioSource: NSObject, SystemAudioSource, SCStreamOutput, SCStreamDelegate {
    private let output: AudioBroadcast
    private let queue = DispatchQueue(label: "paneferry.system-audio", qos: .userInitiated)
    private var stream: SCStream?
    private let encoders = SystemAudioEncoders()

    init(_ output: AudioBroadcast) { self.output = output }

    func start() async throws {
        let content = try await SCShareableContent.excludingDesktopWindows(false, onScreenWindowsOnly: true)
        try Task.checkCancellation()
        guard let display = content.displays.first(where: { $0.displayID == CGMainDisplayID() })
        else { throw NodeError.audio_unavailable }
        let config = SCStreamConfiguration()
        config.width = 2
        config.height = 2
        config.minimumFrameInterval = CMTime(value: 1, timescale: 1)
        config.queueDepth = 3
        config.showsCursor = false
        config.capturesAudio = true
        config.sampleRate = OpusAudioEncoder.rate
        config.channelCount = 2
        config.excludesCurrentProcessAudio = true
        if #available(macOS 15, *) { config.captureMicrophone = false }
        let filter = SCContentFilter(display: display, excludingWindows: [])
        let stream = SCStream(filter: filter, configuration: config, delegate: self)
        try stream.addStreamOutput(self, type: .audio, sampleHandlerQueue: queue)
        self.stream = stream
        try Task.checkCancellation()
        try await stream.startCapture()
    }

    func stop() async {
        guard let stream else { return }
        self.stream = nil
        try? await stream.stopCapture()
        try? stream.removeStreamOutput(self, type: .audio)
    }

    func stream(_ stream: SCStream, didOutputSampleBuffer sample: CMSampleBuffer, of type: SCStreamOutputType) {
        guard type == .audio, sample.isValid, sample.dataReadiness == .ready, sample.numSamples > 0 else { return }
        do { try encoders.append(sample, to: output) }
        catch { output.fail() }
    }

    func stream(_ stream: SCStream, didStopWithError error: Error) { output.fail() }
}

/// The last disconnect cancels startup as well as a running stream. A new
/// generation waits for stopCapture to finish before starting its own stream.
@MainActor final class SystemAudio {
    private let makeSource: (AudioBroadcast) -> SystemAudioSource
    private var current: AudioBroadcast?
    private var worker: Task<Void, Never>?
    var active: Bool { current != nil }

    let takeover: AudioTakeoverController

    init(directory: URL, backend: AudioOutputBackend = CoreAudioOutputBackend(),
         makeSource: @escaping (AudioBroadcast) -> SystemAudioSource = { ScreenAudioSource($0) }) {
        takeover = AudioTakeoverController(directory: directory, backend: backend)
        self.makeSource = makeSource
    }

    func subscribe(_ client: Client, mode: AudioMode, frameSamples: Int = OpusAudioEncoder.defaultFrames) throws {
        let output = current ?? AudioBroadcast(takeover)
        try output.add(client, mode: mode, frameSamples: frameSamples)
        client.audio = output
        current = output
        startIfNeeded()
    }

    private func startIfNeeded() {
        guard worker == nil, let output = current else { return }
        worker = Task {
            defer {
                worker = nil
                startIfNeeded()
            }
            guard !Task.isCancelled else { return }
            let source = makeSource(output)
            do {
                try await source.start()
                try Task.checkCancellation()
                try await output.run()
            } catch {
                if current === output {
                    current = nil
                    output.close(error: true)
                }
            }
            await source.stop()
        }
    }

    func disconnected(_ client: Client) {
        if let current, client.audio === current, current.remove(client.id) { stop() }
    }

    func stop() {
        current?.close()
        current = nil
        worker?.cancel()
    }
}
