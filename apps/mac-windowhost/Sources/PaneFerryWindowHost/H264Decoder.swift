import Foundation
import CoreGraphics
import CoreImage
import CoreMedia
import VideoToolbox


/// One decoder per window. All access units are decoded in order on its bounded video worker;
/// only decoded display images may be coalesced. Dropping a P-frame would corrupt later frames.
final class H264Decoder {
    private(set) var hardwareAccelerated = false
    private var session: VTDecompressionSession?
    private var format: CMVideoFormatDescription?
    private var stream: UInt64?
    private var color: VideoColor?
    private let atlas = ChromaAtlas()
    private var sps = Data(), pps = Data()
    private let resultLock = NSLock()
    private var output: CVImageBuffer?

    deinit { reset() }
    private func reset() {
        if let session = session { VTDecompressionSessionInvalidate(session) }
        session = nil; format = nil; sps.removeAll(); pps.removeAll(); hardwareAccelerated = false
    }
    // Return byte offsets into the original Annex B access unit. Only the
    // parameter sets outlive this decode, so they alone need owned Data.
    static func nalUnits(_ data: Data) throws -> [Range<Int>] {
        try data.withUnsafeBytes { (bytes: UnsafeRawBufferPointer) in
            guard bytes.count >= 4 else { throw VideoDecodeError.invalidFrame }
            var units: [Range<Int>] = []
            var begin = 0, index = 0
            func appendUnit(endingAt end: Int) throws {
                guard end > begin, bytes[begin] & 0x80 == 0, units.count < 1024 else {
                    throw VideoDecodeError.invalidFrame
                }
                units.append(begin..<end)
            }
            while index + 2 < bytes.count {
                guard bytes[index] == 0, bytes[index + 1] == 0 else { index += 1; continue }
                let prefix: Int
                if bytes[index + 2] == 1 { prefix = 3 }
                else if index + 3 < bytes.count && bytes[index + 2] == 0 && bytes[index + 3] == 1 { prefix = 4 }
                else { index += 1; continue }
                if begin != 0 { try appendUnit(endingAt: index) }
                else if index != 0 { throw VideoDecodeError.invalidFrame }
                index += prefix
                begin = index
            }
            guard begin > 0 else { throw VideoDecodeError.invalidFrame }
            try appendUnit(endingAt: bytes.count)
            return units
        }
    }
    private func sampleBlock(_ data: Data) throws -> CMBlockBuffer {
        var units = try Self.nalUnits(data)
        var nextSPS: Data?, nextPPS: Data?
        var size = 0, hasPicture = false
        try data.withUnsafeBytes { (bytes: UnsafeRawBufferPointer) in
            units.removeAll { range in
                switch bytes[range.lowerBound] & 31 {
                case 7:
                    if nextSPS == nil { nextSPS = Data(bytes[range]) }
                    return true
                case 8:
                    if nextPPS == nil { nextPPS = Data(bytes[range]) }
                    return true
                case 9: return true
                case 1, 5: hasPicture = true
                default: break
                }
                size += 4 + range.count
                return false
            }
            guard hasPicture else { throw VideoDecodeError.invalidFrame }
        }
        let newSPS = nextSPS ?? sps, newPPS = nextPPS ?? pps
        guard !newSPS.isEmpty, !newPPS.isEmpty else { throw VideoDecodeError.invalidFrame }
        if newSPS != sps || newPPS != pps {
            reset(); sps = newSPS; pps = newPPS
        }
        var block: CMBlockBuffer?
        var status = CMBlockBufferCreateWithMemoryBlock(allocator: kCFAllocatorDefault, memoryBlock: nil,
            blockLength: size, blockAllocator: kCFAllocatorDefault, customBlockSource: nil,
            offsetToData: 0, dataLength: size, flags: kCMBlockBufferAssureMemoryNowFlag, blockBufferOut: &block)
        guard status == noErr, let block else { throw VideoDecodeError.decoder(status) }
        var pointer: UnsafeMutablePointer<Int8>?, contiguous = 0
        status = CMBlockBufferGetDataPointer(block, atOffset: 0, lengthAtOffsetOut: &contiguous,
            totalLengthOut: nil, dataPointerOut: &pointer)
        guard status == noErr, let pointer, contiguous == size else { throw VideoDecodeError.decoder(status) }
        // Write length-prefixed AVCC directly into CoreMedia-owned memory.
        data.withUnsafeBytes { (bytes: UnsafeRawBufferPointer) in
            var destination = UnsafeMutableRawPointer(pointer)
            for range in units {
                var length = UInt32(range.count).bigEndian
                withUnsafeBytes(of: &length) { destination.copyMemory(from: $0.baseAddress!, byteCount: 4) }
                destination += 4
                destination.copyMemory(from: bytes.baseAddress! + range.lowerBound, byteCount: range.count)
                destination += range.count
            }
        }
        return block
    }
    func decode(_ data: Data, streamID: UInt64, width: Int, height: Int, encodedWidth: Int, encodedHeight: Int) throws -> CGImage? {
        try decodeFrame(data, streamID: streamID, width: width, height: height, encodedWidth: encodedWidth, encodedHeight: encodedHeight)?.image
    }
    func decodeFrame(_ data: Data, streamID: UInt64, width: Int, height: Int, encodedWidth: Int, encodedHeight: Int,
                     colorMode: VideoColor = .compatible, skipDisplay: Bool = false) throws -> VideoFrame? {
        let expected = try colorMode.dimensions(width: width, height: height)
        guard encodedWidth == expected.0, encodedHeight == expected.1,
              data.count <= 12 * 1024 * 1024 else { throw VideoDecodeError.invalidFrame }
        if stream != streamID { reset(); stream = streamID; color = colorMode }
        guard color == colorMode else { throw VideoDecodeError.invalidFrame }
        let block = try sampleBlock(data)
        if session == nil { try createSession(encodedWidth: encodedWidth, encodedHeight: encodedHeight) }
        guard let format = format, let session = session else { throw VideoDecodeError.invalidFrame }
        let dimensions = CMVideoFormatDescriptionGetDimensions(format)
        guard dimensions.width == encodedWidth, dimensions.height == encodedHeight else { throw VideoDecodeError.invalidFrame }
        var sample: CMSampleBuffer?
        var size = CMBlockBufferGetDataLength(block)
        var status = CMSampleBufferCreateReady(allocator: kCFAllocatorDefault, dataBuffer: block, formatDescription: format,
            sampleCount: 1, sampleTimingEntryCount: 0, sampleTimingArray: nil, sampleSizeEntryCount: 1,
            sampleSizeArray: &size, sampleBufferOut: &sample)
        guard status == noErr, let sample = sample else { throw VideoDecodeError.decoder(status) }
        resultLock.lock(); output = nil; resultLock.unlock()
        status = VTDecompressionSessionDecodeFrame(session, sampleBuffer: sample, flags: [], frameRefcon: nil, infoFlagsOut: nil)
        guard status == noErr else { throw VideoDecodeError.decoder(status) }
        status = VTDecompressionSessionWaitForAsynchronousFrames(session)
        guard status == noErr else { throw VideoDecodeError.decoder(status) }
        resultLock.lock(); let pixelBuffer = output; output = nil; resultLock.unlock()
        guard let pixelBuffer = pixelBuffer,
              CVPixelBufferGetWidth(pixelBuffer) == encodedWidth, CVPixelBufferGetHeight(pixelBuffer) == encodedHeight
        else { throw VideoDecodeError.invalidFrame }
        // The decoded picture is now available to subsequent P-frames. Avoid
        // unpacking the atlas or building a display sample for obsolete pixels.
        if skipDisplay { return nil }
        let display = colorMode.isFull ? try atlas.unpack(pixelBuffer, width: width, height: height, colorMode: colorMode) : pixelBuffer
        return try VideoFrame(buffer: display, width: width, height: height)
    }
    private func createSession(encodedWidth: Int, encodedHeight: Int) throws {
        let status = sps.withUnsafeBytes { spsBytes in
            pps.withUnsafeBytes { ppsBytes in
                let pointers = [spsBytes.bindMemory(to: UInt8.self).baseAddress!, ppsBytes.bindMemory(to: UInt8.self).baseAddress!]
                let sizes = [sps.count, pps.count]
                return pointers.withUnsafeBufferPointer { pointerBuffer in
                    sizes.withUnsafeBufferPointer { sizeBuffer in
                        CMVideoFormatDescriptionCreateFromH264ParameterSets(allocator: kCFAllocatorDefault,
                            parameterSetCount: 2, parameterSetPointers: pointerBuffer.baseAddress!,
                            parameterSetSizes: sizeBuffer.baseAddress!, nalUnitHeaderLength: 4, formatDescriptionOut: &format)
                    }
                }
            }
        }
        guard status == noErr, let format = format else { throw VideoDecodeError.decoder(status) }
        let dimensions = CMVideoFormatDescriptionGetDimensions(format)
        guard dimensions.width == encodedWidth, dimensions.height == encodedHeight else { throw VideoDecodeError.invalidFrame }
        var callback = VTDecompressionOutputCallbackRecord(decompressionOutputCallback: { refcon, _, status, _, image, _, _ in
            guard status == noErr, let refcon = refcon else { return }
            let decoder = Unmanaged<H264Decoder>.fromOpaque(refcon).takeUnretainedValue()
            decoder.resultLock.lock(); decoder.output = image; decoder.resultLock.unlock()
        }, decompressionOutputRefCon: Unmanaged.passUnretained(self).toOpaque())
        let attributes: [CFString: Any] = [kCVPixelBufferPixelFormatTypeKey: kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
            kCVPixelBufferWidthKey: encodedWidth, kCVPixelBufferHeightKey: encodedHeight,
            kCVPixelBufferMetalCompatibilityKey: true, kCVPixelBufferIOSurfacePropertiesKey: [:]]
        let specification: [CFString: Any] = [kVTVideoDecoderSpecification_EnableHardwareAcceleratedVideoDecoder: true]
        let result = VTDecompressionSessionCreate(allocator: kCFAllocatorDefault, formatDescription: format,
            decoderSpecification: specification as CFDictionary, imageBufferAttributes: attributes as CFDictionary,
            outputCallback: &callback, decompressionSessionOut: &session)
        guard result == noErr, let session else { throw VideoDecodeError.decoder(result) }
        VTSessionSetProperty(session, key: kVTDecompressionPropertyKey_RealTime, value: kCFBooleanTrue)
        var accelerated: Unmanaged<CFTypeRef>?
        if VTSessionCopyProperty(session, key: kVTDecompressionPropertyKey_UsingHardwareAcceleratedVideoDecoder,
                                 allocator: kCFAllocatorDefault, valueOut: &accelerated) == noErr {
            hardwareAccelerated = accelerated?.takeRetainedValue() as? Bool ?? false
        }
    }
}
