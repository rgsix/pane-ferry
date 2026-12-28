import Darwin
import Foundation

/// FileHandle.read(upToCount:) may wait to fill its buffer on a pipe. A single
/// POSIX read returns as soon as QUIC bridge has any bytes, including a short hello.
func readPipeChunk(from handle: FileHandle, maximumCount: Int = 65_536, deadline: TimeInterval? = nil) throws -> Data {
    precondition(maximumCount > 0)
    var data = Data(count: maximumCount)
    while true {
        if let deadline {
            let remaining = deadline - ProcessInfo.processInfo.systemUptime
            guard remaining > 0 else { throw POSIXError(.ETIMEDOUT) }
            var descriptor = pollfd(fd: handle.fileDescriptor, events: Int16(POLLIN), revents: 0)
            let result = poll(&descriptor, 1, Int32(ceil(remaining * 1000)))
            if result < 0 && errno == EINTR { continue }
            guard result > 0 else { throw POSIXError(.ETIMEDOUT) }
        }
        let count = data.withUnsafeMutableBytes { bytes in
            Darwin.read(handle.fileDescriptor, bytes.baseAddress!, bytes.count)
        }
        if count >= 0 {
            data.count = count
            return data
        }
        if errno != EINTR { throw POSIXError(POSIXErrorCode(rawValue: errno) ?? .EIO) }
    }
}
