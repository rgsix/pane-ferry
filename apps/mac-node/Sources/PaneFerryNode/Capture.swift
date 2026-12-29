import Foundation
import ScreenCaptureKit
import VideoToolbox
import CoreMedia
import OSLog

/// SCK delivers the approved window or display. Coalesce raw frames before encoding;
/// encoded access units remain ordered, with a fresh IDR on every attachment.
final class WindowCapture: NSObject, SCStreamOutput, SCStreamDelegate {
    private var stream: SCStream?
    private let sampleQueue = DispatchQueue(label: "paneferry.capture", qos: .userInteractive)
    private let queue = DispatchQueue(label: "paneferry.encode", qos: .userInteractive)
    // Owned by the serial encoder queue, including cancellation on feedback.
    private var delayedDrain: DispatchWorkItem?
    private let rawLock = NSLock()
    private var latest: (CVPixelBuffer, UInt64)?
    private var reconfiguring = false
    private var newest: (CVPixelBuffer, UInt64)?, scheduled = false, stopped = false, reportedFailure = false
    private var lastCaptureAt: TimeInterval = 0
    private var lastDisplayPTS: CMTime?
    private var nativeFPS: Int?
    private let timing: DisplayTiming?
    private var encoder: VTCompressionSession?
    private var encodedSize = CGSize.zero
    private var encoderCap = 0
    private var encodedRevision: UInt64 = 0
    private var frameNumber: Int64 = 0
    private var forceKeyframe = false
    private var streamID = UInt64.random(in: 1...UInt64.max)
    let wire: Wire, session: String, windowID: UInt32, rate: VideoRateController
    let token: UUID
    private let failed: () -> Void
    private let metadataLock = NSLock()
    private var revision: UInt64
    private var width: Int, height: Int
    private let displayID: CGDirectDisplayID?
    private let displayAvailable: (CGDirectDisplayID) -> Bool
    init(wire: Wire, session: String, windowID: UInt32, width: Int, height: Int, revision: UInt64, token: UUID,
         rate: VideoRateController, displayID: CGDirectDisplayID? = nil,
         displayAvailable: @escaping (CGDirectDisplayID) -> Bool = {
             CGDisplayIsActive($0) != 0 && CGDisplayIsInMirrorSet($0) == 0
         }, failed: @escaping () -> Void) {
        self.wire=wire; self.session=session; self.windowID=windowID; self.width=width; self.height=height; self.revision=revision
        self.token=token; self.rate=rate; self.failed=failed; self.displayID=displayID
        self.displayAvailable = displayAvailable
        timing = displayID == nil ? nil : DisplayTiming()
    }
    deinit {
        if let encoder { VTCompressionSessionInvalidate(encoder) }
    }
    func start(_ window: SCWindow) async throws {
        try await start(filter: SCContentFilter(desktopIndependentWindow: window))
    }
    func start(_ display: SCDisplay, configuredRefreshRate: Double) async throws {
        guard display.displayID == displayID, displayAvailable(display.displayID) else { throw NodeError.capture_failed }
        nativeFPS = Self.displayFPS(reported: CGDisplayCopyDisplayMode(display.displayID)?.refreshRate,
                                    configured: configuredRefreshRate)
        try await start(filter: SCContentFilter(display: display, excludingWindows: []))
    }
    @MainActor func startExtension(configuredRefreshRate: Double, scale: Int, beforeStart: () throws -> Void) async throws {
        guard let displayID else { throw NodeError.display_extension_unavailable }
        let (pixelsWide, pixelsHigh) = metadataLock.withLock { (width, height) }
        // WindowServer may publish an output before its selected mode becomes
        // active. SCDisplay sizes can be logical points, never use them for NV12.
        for _ in 0..<24 {
            let content = try await SCShareableContent.excludingDesktopWindows(false, onScreenWindowsOnly: true)
            guard !rawLock.withLock({ stopped }) else { throw NodeError.session_expired }
            if displayAvailable(displayID), let mode = CGDisplayCopyDisplayMode(displayID),
               mode.pixelWidth == pixelsWide, mode.pixelHeight == pixelsHigh,
               mode.width * scale == pixelsWide, mode.height * scale == pixelsHigh,
               let display = content.displays.first(where: { $0.displayID == displayID }) {
                try beforeStart()
                try await start(display, configuredRefreshRate: configuredRefreshRate)
                return
            }
            try await Task.sleep(nanoseconds: 100_000_000)
        }
        throw NodeError.display_extension_unavailable
    }
    static func displayFPS(reported: Double?, configured: Double) -> Int? {
        // WindowServer can already list the virtual output while its mode
        // still reports 0 Hz. Only the mode we successfully applied is known.
        let hz = reported.flatMap { $0 > 0 && $0 <= 240 ? $0 : nil } ?? configured
        return hz > 0 && hz <= 240 ? Int(hz.rounded(.up)) : nil
    }
    private func start(filter: SCContentFilter) async throws {
        let configuration = config()
        let stream = SCStream(filter: filter, configuration: configuration, delegate: self)
        try stream.addStreamOutput(self, type: .screen, sampleHandlerQueue: sampleQueue)
        self.stream=stream
        try await stream.startCapture()
        if rawLock.withLock({ stopped }) { try? await stream.stopCapture() }
    }
    private func config() -> SCStreamConfiguration {
        metadataLock.lock(); let w=width, h=height; metadataLock.unlock()
        let result=SCStreamConfiguration(); result.width=w+w%2; result.height=h+h%2
        let fps = rate.desiredFPS()
        result.minimumFrameInterval = Self.captureInterval(fps: fps, nativeFPS: nativeFPS)
        // Capture NV12 directly for the H.264 encoder on both paths.
        result.queueDepth = displayID == nil ? 3 : 5
        result.pixelFormat = kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange
        result.showsCursor=displayID != nil; result.capturesAudio=false
        if #available(macOS 14.0, *) { result.ignoreShadowsSingleWindow=true }
        return result
    }
    static func captureInterval(fps: Int, nativeFPS: Int?) -> CMTime {
        // When we have two refreshes per output slot, let both reach the
        // latest-frame queue. Throttling SCK too would discard the spare one.
        if let nativeFPS, fps >= nativeFPS || (fps == 60 && nativeFPS == 120) { return .zero }
        return CMTime(value: 1, timescale: Int32(fps))
    }
    func update(width: Int, height: Int, revision: UInt64) async throws {
        rawLock.withLock { reconfiguring=true; newest=nil; latest=nil }
        defer { rawLock.withLock { reconfiguring=false } }
        metadataLock.withLock { self.width=width; self.height=height; self.revision=revision }
        try await stream?.updateConfiguration(config())
    }
    func updateRate() async throws { try await stream?.updateConfiguration(config()) }
    func requestKeyframe() {
        queue.async { [self] in
            forceKeyframe = true
            let image = rawLock.withLock {
                // An immediate IDR also consumes any copy waiting for its slot.
                newest = nil
                return stopped ? nil : latest
            }
            if let image {
                lastCaptureAt = ProcessInfo.processInfo.systemUptime
                encode(image.0, expectedRevision: image.1)
            }
        }
    }
    func stop() {
        rawLock.lock(); stopped=true; newest=nil; latest=nil; rawLock.unlock()
        if let stream=stream { Task { try? await stream.stopCapture() } }; stream=nil
        queue.async { [self] in
            delayedDrain?.cancel(); delayedDrain = nil
            if let encoder=encoder { VTCompressionSessionInvalidate(encoder) }; encoder=nil
        }
    }
    func stream(_ stream: SCStream, didStopWithError error: Error) {
        reportFailure()
    }
    private func reportFailure() {
        rawLock.lock(); let report = !stopped && !reportedFailure; reportedFailure=true; rawLock.unlock()
        if report { failed() }
    }
    func stream(_ stream: SCStream, didOutputSampleBuffer sampleBuffer: CMSampleBuffer, of type: SCStreamOutputType) {
        guard type == .screen, sampleBuffer.isValid, let image=sampleBuffer.imageBuffer,
              let attachments=CMSampleBufferGetSampleAttachmentsArray(sampleBuffer, createIfNecessary: false) as? [[SCStreamFrameInfo:Any]],
              attachments.first?[.status] as? Int == SCFrameStatus.complete.rawValue else { return }
        let received = ProcessInfo.processInfo.systemUptime
        if let displayID, !displayAvailable(displayID) { reportFailure(); return }
        timing?.captured(since: received)
        enqueue(image, revision: metadataLock.withLock { revision }, pts: sampleBuffer.presentationTimeStamp)
    }
    func enqueue(_ image: CVPixelBuffer, revision capturedRevision: UInt64, pts: CMTime = .invalid) {
        rawLock.lock()
        guard !stopped && !reconfiguring else { rawLock.unlock(); return }
        if displayID != nil, pts.isNumeric {
            // A stale or duplicate source timestamp cannot replace a newer picture.
            if let lastDisplayPTS, pts <= lastDisplayPTS { rawLock.unlock(); return }
            lastDisplayPTS = pts
        }
        newest=(image,capturedRevision); latest=newest
        let schedule = !scheduled; scheduled=true; rawLock.unlock()
        if schedule { queue.async { [self] in drain() } }
    }
    func acknowledgeDisplay(_ frame: UInt64) {
        guard displayID != nil, rate.acknowledgeDisplay(frame) else { return }
        wakeAfterFeedback()
    }
    func wakeAfterFeedback() {
        queue.async { [self] in
            guard let wait = delayedDrain else { return }
            wait.cancel(); delayedDrain = nil
            drain()
        }
    }
    private func drain() {
        while true {
            rawLock.lock()
            guard let image = newest, !stopped else { scheduled=false; rawLock.unlock(); return }
            let began = ProcessInfo.processInfo.systemUptime
            let slot = displayID == nil
                ? (delay: rate.windowSchedule(since: lastCaptureAt, now: began), anchor: began)
                : rate.displaySchedule(since: lastCaptureAt, now: began, sourceFPS: nativeFPS)
            if slot.delay > 0 {
                // Keep exactly one pending image, including the last update
                // before an idle period. Callbacks can replace it while we wait.
                rawLock.unlock()
                let wait = DispatchWorkItem { [weak self] in
                    self?.delayedDrain = nil
                    self?.drain()
                }
                delayedDrain = wait
                queue.asyncAfter(deadline: .now() + slot.delay, execute: wait)
                return
            }
            lastCaptureAt = slot.anchor
            newest = nil
            rawLock.unlock()
            encode(image.0, expectedRevision:image.1)
            timing?.encoded(since: began, target: rate.desiredFPS(), source: nativeFPS)
        }
    }
    func encode(_ image: CVPixelBuffer, expectedRevision: UInt64? = nil) {
        let w=CVPixelBufferGetWidth(image), h=CVPixelBufferGetHeight(image)
        metadataLock.lock(); let width=width, height=height, revision=revision; metadataLock.unlock()
        guard expectedRevision == nil || expectedRevision == revision else { return }
        guard w == width+width%2, h == height+height%2, dimensions(width,height) else { return }
        let cap=rate.maximum()
        if encodedSize != CGSize(width:w,height:h) || encoder == nil || encoderCap != cap || encodedRevision != revision {
            if let encoder=encoder { VTCompressionSessionInvalidate(encoder) }; encoder=nil
            streamID=UInt64.random(in:1...UInt64.max); frameNumber=0
            let result=VTCompressionSessionCreate(allocator:nil,width:Int32(w),height:Int32(h),codecType:kCMVideoCodecType_H264,
                encoderSpecification:[kVTVideoEncoderSpecification_EnableHardwareAcceleratedVideoEncoder:true] as CFDictionary,
                imageBufferAttributes:nil,compressedDataAllocator:nil,outputCallback:{ refcon,_,status,_,sample in
                    guard let refcon=refcon else { return }
                    let capture=Unmanaged<WindowCapture>.fromOpaque(refcon).takeUnretainedValue()
                    guard status == noErr, let sample=sample else { capture.reportFailure(); return }
                    capture.output(sample)
                },refcon:Unmanaged.passUnretained(self).toOpaque(),compressionSessionOut:&encoder)
            guard result == noErr, let encoder=encoder else { reportFailure(); return }
            let avgBitRate = min(12_000_000, max(3_000_000, w * h * 2 * cap / 60))
            for (key,value) in [(kVTCompressionPropertyKey_RealTime,kCFBooleanTrue as Any),
                                (kVTCompressionPropertyKey_AllowFrameReordering,kCFBooleanFalse as Any),
                                // Baseline guarantees zero B-frame reordering even on decoders (such as
                                // Qualcomm OMX.qcom.video.decoder.avc) that buffer 8+ frames on Main profile
                                // when VideoToolbox omits VUI max_num_reorder_frames=0.
                                (kVTCompressionPropertyKey_ProfileLevel,kVTProfileLevel_H264_Baseline_AutoLevel as Any),
                                (kVTCompressionPropertyKey_AverageBitRate,NSNumber(value:avgBitRate) as Any),
                                (kVTCompressionPropertyKey_MaxKeyFrameInterval,NSNumber(value:cap) as Any),
                                (kVTCompressionPropertyKey_ExpectedFrameRate,NSNumber(value:cap) as Any)] {
                guard VTSessionSetProperty(encoder,key:key,value:value as CFTypeRef) == noErr else { reportFailure(); return }
            }
            let optional: [(CFString, CFTypeRef)] = [
                (kVTCompressionPropertyKey_MaxFrameDelayCount, NSNumber(value: 0)),
                (kVTCompressionPropertyKey_DataRateLimits, [avgBitRate * 3 / 2 / 8, 1] as CFArray)
            ]
            for (key, value) in optional {
                let status = VTSessionSetProperty(encoder, key: key, value: value)
                guard status == noErr || status == kVTPropertyNotSupportedErr else { reportFailure(); return }
            }
            guard VTCompressionSessionPrepareToEncodeFrames(encoder) == noErr else { reportFailure(); return }
            encodedSize=CGSize(width:w,height:h)
            encoderCap=cap; encodedRevision=revision
        }
        // Metadata is embedded with the frame's submission, never read from a
        // later resize in the asynchronous encoder callback.
        let info=FrameInfo(width:width,height:height,revision:revision,stream:streamID)
        pendingInfo=info
        if let encoder=encoder {
            let needKeyframe = frameNumber == 0 || forceKeyframe
            forceKeyframe = false
            let submitted=VTCompressionSessionEncodeFrame(encoder,imageBuffer:image,presentationTimeStamp:CMTime(value:frameNumber,timescale:Int32(cap)),
                duration:CMTime(value:1,timescale:Int32(cap)),frameProperties:needKeyframe ? [kVTEncodeFrameOptionKey_ForceKeyFrame:true] as CFDictionary : nil,
                sourceFrameRefcon:nil,infoFlagsOut:nil)
            guard submitted == noErr, VTCompressionSessionCompleteFrames(encoder,untilPresentationTimeStamp:.invalid) == noErr else { reportFailure(); return }
        }
        frameNumber += 1
    }
    private struct FrameInfo { let width:Int, height:Int; let revision:UInt64, stream:UInt64 }
    private var pendingInfo: FrameInfo?
    private func output(_ sample: CMSampleBuffer) {
        guard let info=pendingInfo, let format=sample.formatDescription, let block=sample.dataBuffer else { reportFailure(); return }
        let attachments=CMSampleBufferGetSampleAttachmentsArray(sample,createIfNecessary:false) as? [[CFString:Any]]
        let keyframe=attachments?.first?[kCMSampleAttachmentKey_NotSync] as? Bool != true
        var result=Data()
        if keyframe {
            for index in 0..<2 {
                var pointer: UnsafePointer<UInt8>?, count=0
                guard CMVideoFormatDescriptionGetH264ParameterSetAtIndex(format,parameterSetIndex:index,parameterSetPointerOut:&pointer,
                    parameterSetSizeOut:&count,parameterSetCountOut:nil,nalUnitHeaderLengthOut:nil) == noErr,
                    let pointer=pointer, count>0 else { reportFailure(); return }
                result.append(contentsOf:[0,0,0,1]);result.append(pointer,count:count)
            }
        }
        guard Self.appendNALUnits(block, to: &result) else { reportFailure(); return }
        let sending = ProcessInfo.processInfo.systemUptime
        let frame: [String:Any] = ["type":"frame","window_id":windowID,"geometry_revision":info.revision,"codec":"h264",
            "width":info.width,"height":info.height,"encoded_width":info.width+info.width%2,"encoded_height":info.height+info.height%2,
            "stream_id":info.stream,"key_frame":keyframe]
        guard var prepared = wire.prepareFrame(frame, session: session, payload: result) else { reportFailure(); return }
        // Atomically order the final enqueue against stop/window.destroyed.
        let sent = rawLock.withLock { !stopped && wire.enqueue(&prepared, rate: rate) }
        if sent { timing?.submitted(since: sending) }
    }
    static func appendNALUnits(_ block: CMBlockBuffer, to result: inout Data) -> Bool {
        let length = CMBlockBufferGetDataLength(block)
        guard length > 0, length < 12 * 1024 * 1024 else { return false }
        result.reserveCapacity(result.count + length)
        func append(_ bytes: UnsafeRawBufferPointer) -> Bool {
            var offset = 0
            while offset + 4 <= length {
                let size = Int(UInt32(bigEndian: bytes.loadUnaligned(fromByteOffset: offset, as: UInt32.self)))
                offset += 4
                guard size > 0, size <= length - offset else { return false }
                result.append(contentsOf: [0, 0, 0, 1])
                result.append(bytes.baseAddress!.advanced(by: offset).assumingMemoryBound(to: UInt8.self), count: size)
                offset += size
            }
            return offset == length
        }
        var pointer: UnsafeMutablePointer<Int8>?, contiguous = 0
        if CMBlockBufferGetDataPointer(block, atOffset: 0, lengthAtOffsetOut: &contiguous,
            totalLengthOut: nil, dataPointerOut: &pointer) == noErr, let pointer, contiguous == length {
            return withExtendedLifetime(block) { append(UnsafeRawBufferPointer(start: pointer, count: length)) }
        }
        var copy = Data(count: length)
        return copy.withUnsafeMutableBytes { bytes in
            guard CMBlockBufferCopyDataBytes(block, atOffset: 0, dataLength: length,
                destination: bytes.baseAddress!) == noErr else { return false }
            return append(UnsafeRawBufferPointer(bytes))
        }
    }
}

/// Aggregate durations only. No frame data, device or session identifiers.
private final class DisplayTiming {
    private static let logger = Logger(subsystem: "io.lanremoteapp.node", category: "DisplayTiming")
    private let lock = NSLock()
    private var start = ProcessInfo.processInfo.systemUptime
    private var captured = 0, submitted = 0, slowChecks = 0, slowEncodes = 0
    private var checkTime = 0.0, encodeTime = 0.0, submitTime = 0.0

    func captured(since received: TimeInterval) {
        let elapsed = ProcessInfo.processInfo.systemUptime - received
        lock.withLock {
            captured += 1
            checkTime += elapsed
            if elapsed > 1.0/60 { slowChecks += 1 }
        }
    }
    func submitted(since sending: TimeInterval) {
        lock.withLock {
            submitted += 1
            submitTime += ProcessInfo.processInfo.systemUptime - sending
        }
    }
    func encoded(since began: TimeInterval, target: Int, source: Int?) {
        let now = ProcessInfo.processInfo.systemUptime
        lock.withLock {
            encodeTime += now - began
            if now - began > 1.0/60 { slowEncodes += 1 }
            guard now - start >= 5 else { return }
            let summary = "ms=\(Int((now-start)*1000)) source_hz=\(source ?? 0) target=\(target) complete=\(captured) submitted=\(submitted) " +
                "check_us=\(Int(checkTime*1e6)/max(1,captured)) encode_incl_submit_us=\(Int(encodeTime*1e6)/max(1,submitted)) " +
                "submit_us=\(Int(submitTime*1e6)/max(1,submitted)) slow_checks=\(slowChecks) slow_encodes=\(slowEncodes)"
            Self.logger.notice("display \(summary, privacy: .public)")
            start = now
            captured = 0; submitted = 0; slowChecks = 0; slowEncodes = 0
            checkTime = 0; encodeTime = 0; submitTime = 0
        }
    }
}
