import Foundation
import Darwin

// ApplicationBroker only needs the host's error type; no AppKit, publisher,
// pairing state or user application is needed for this socket regression.
enum HostError: Error { case message(String) }

@main struct ApplicationBrokerSmoke {
    static func until(_ condition: () -> Bool, timeout: TimeInterval = 2) {
        let deadline = ProcessInfo.processInfo.systemUptime + timeout
        while !condition(), ProcessInfo.processInfo.systemUptime < deadline {
            RunLoop.main.run(until: Date().addingTimeInterval(0.005))
        }
        precondition(condition(), "broker did not complete within its deadline")
    }
    static func cpuTime() -> Double {
        var usage = rusage()
        precondition(getrusage(RUSAGE_SELF, &usage) == 0)
        return Double(usage.ru_utime.tv_sec + usage.ru_stime.tv_sec)
            + Double(usage.ru_utime.tv_usec + usage.ru_stime.tv_usec) / 1_000_000
    }
    final class Probe {
        let client: BrokerClient
        private var peer: Int32
        var messages: [[String: Any]] = []
        var closed = false

        init(_ name: String, blocking: Bool = false) {
            let path = URL(fileURLWithPath: CommandLine.arguments[1]).appendingPathComponent(name).path
            let listener = socket(AF_UNIX, SOCK_STREAM, 0)
            let peerFD = socket(AF_UNIX, SOCK_STREAM, 0)
            peer = peerFD
            precondition(listener >= 0 && peerFD >= 0)
            defer { close(listener); unlink(path) }
            var address = sockaddr_un(); address.sun_family = sa_family_t(AF_UNIX)
            let bytes = Array(path.utf8) + [0]
            precondition(bytes.count <= MemoryLayout.size(ofValue: address.sun_path))
            withUnsafeMutableBytes(of: &address.sun_path) { $0.copyBytes(from: bytes) }
            let bound = withUnsafePointer(to: &address) {
                $0.withMemoryRebound(to: sockaddr.self, capacity: 1) {
                    bind(listener, $0, socklen_t(MemoryLayout<sockaddr_un>.size))
                }
            }
            precondition(bound == 0 && chmod(path, 0o600) == 0 && listen(listener, 1) == 0)
            precondition(fcntl(listener, F_SETFL, O_NONBLOCK) == 0)
            let connected = withUnsafePointer(to: &address) {
                $0.withMemoryRebound(to: sockaddr.self, capacity: 1) {
                    Darwin.connect(peerFD, $0, socklen_t(MemoryLayout<sockaddr_un>.size))
                }
            }
            precondition(connected == 0)
            let accepted = accept(listener, nil, nil)
            precondition(accepted >= 0)
            let flags = fcntl(accepted, F_GETFL)
            // A socketpair would miss Darwin's inherited nonblocking flag.
            precondition(flags & O_NONBLOCK != 0, "fixture must use a real accepted Darwin socket")
            if blocking { precondition(fcntl(accepted, F_SETFL, flags & ~O_NONBLOCK) == 0) }
            client = BrokerClient(fd: accepted)
            var timeout = timeval(tv_sec: 1, tv_usec: 0)
            precondition(setsockopt(peer, SOL_SOCKET, SO_RCVTIMEO, &timeout,
                                   socklen_t(MemoryLayout<timeval>.size)) == 0)
        }
        func start() {
            client.start(request: { [weak self] message in
                guard let self = self else { return }
                self.messages.append(message)
                self.client.reply(["version": 1, "session": message["session"] ?? "fixture"])
            }, closed: { [weak self] in self?.closed = true })
        }
        func send(_ text: String) {
            let bytes = Array(text.utf8)
            bytes.withUnsafeBytes { raw in
                var offset = 0
                while offset < raw.count {
                    let written = Darwin.send(peer, raw.baseAddress!.advanced(by: offset), raw.count - offset, 0)
                    precondition(written > 0); offset += written
                }
            }
        }
        func reply() -> [String: Any] {
            var data = Data(), byte: UInt8 = 0
            while data.count <= 4096 {
                precondition(recv(peer, &byte, 1, 0) == 1, "broker reply did not arrive")
                if byte == 10 { return try! JSONSerialization.jsonObject(with: data) as! [String: Any] }
                data.append(byte)
            }
            preconditionFailure("oversized reply")
        }
        func checkBackpressure() {
            let payload = String(repeating: "x", count: 1_048_576)
            client.reply(["payload": payload])
            client.shutdown()
            // Force a partial send before the peer starts draining.
            Thread.sleep(forTimeInterval: 0.05)
            var data = Data(), buffer = [UInt8](repeating: 0, count: 16_384)
            while data.last != 10 {
                let count = recv(peer, &buffer, buffer.count, 0)
                precondition(count > 0, "temporary backpressure truncated the reply")
                data.append(contentsOf: buffer.prefix(count))
            }
            let reply = try! JSONSerialization.jsonObject(with: data) as! [String: String]
            precondition(reply["payload"] == payload)
        }
        func disconnect() { if peer >= 0 { close(peer); peer = -1 } }
        deinit { client.shutdown(); disconnect() }
    }
    static func main() {
        let idle = Probe("idle.sock"); idle.start()
        idle.send("{\"version\":1,")
        RunLoop.main.run(until: Date().addingTimeInterval(0.03))
        precondition(idle.messages.isEmpty, "partial requests must not be dispatched")
        idle.send("\"session\":\"idle\"}\n")
        until { idle.messages.count == 1 }
        precondition(idle.reply()["session"] as? String == "idle")
        let before = cpuTime()
        RunLoop.main.run(until: Date().addingTimeInterval(0.8))
        let idleCPU = cpuTime() - before
        print("Idle watcher CPU seconds over 0.8 s:", idleCPU); fflush(stdout)
        precondition(idleCPU < 0.20, "an idle accepted socket must wait, not burn a CPU core")
        precondition(!idle.closed, "an idle session watcher must remain attached")
        idle.send("extra\n")
        until { idle.closed }
        precondition(idle.messages.count == 1, "watchers cannot submit a second request")

        let shutdown = Probe("shutdown.sock"); shutdown.start()
        shutdown.send("{\"session\":\"shutdown\"}\n")
        until { shutdown.messages.count == 1 }; _ = shutdown.reply()
        let stopped = ProcessInfo.processInfo.systemUptime
        shutdown.client.shutdown()
        until { shutdown.closed }
        precondition(ProcessInfo.processInfo.systemUptime - stopped < 0.5,
                     "shutdown must wake an idle watcher immediately")

        let blocking = Probe("blocking.sock", blocking: true); blocking.start()
        blocking.send("{\"session\":\"blocking\"}\n")
        until { blocking.messages.count == 1 }; _ = blocking.reply()
        blocking.disconnect(); until { blocking.closed }

        let slow = Probe("backpressure.sock"); slow.start()
        slow.checkBackpressure(); until { slow.closed }

        let oversized = Probe("large.sock"); oversized.start()
        oversized.send(String(repeating: "x", count: 4097))
        until { oversized.closed }; precondition(oversized.messages.isEmpty)

        let partial = Probe("partial.sock"); partial.start(); partial.send("{")
        let started = ProcessInfo.processInfo.systemUptime
        until({ partial.closed }, timeout: 6.5)
        let elapsed = ProcessInfo.processInfo.systemUptime - started
        precondition(elapsed >= 4.5 && elapsed < 6.5 && partial.messages.isEmpty,
                     "an incomplete handshake must expire even if the peer stays connected")
        print("PASS: real accepted sockets, fragmented handshake, idle CPU, retained watchers, prompt shutdown, peer EOF, blocking sockets, size limit and handshake deadline")
    }
}
