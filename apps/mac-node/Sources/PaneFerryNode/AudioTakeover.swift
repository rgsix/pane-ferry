import Foundation

enum AudioMode: String {
    case listen, takeover

    static func parse(_ value: Any?) throws -> Self {
        guard let name = value as? String, let mode = Self(rawValue: name) else { throw NodeError.invalid_request }
        return mode
    }
}

/// One mute value denotes the main element, two denote left/right. Only
/// devices without a writable mute use the virtual main volume for silence.
struct AudioOutputState: Codable, Equatable {
    let uid: String
    var mute: [UInt32]
    var volume: Float?

    var valid: Bool {
        !uid.isEmpty && mute.count <= 2 && mute.allSatisfy { $0 <= 1 } &&
            (!mute.isEmpty || volume != nil) && (volume.map { (0...1).contains($0) } ?? true)
    }

    var silent: Self {
        var result = self
        if mute.isEmpty { result.volume = 0 }
        else { result.mute = mute.map { _ in 1 } }
        return result
    }
}

protocol AudioOutputBackend: AnyObject {
    func defaultOutput() throws -> AudioOutputState
    func output(uid: String) throws -> AudioOutputState
    func apply(_ target: AudioOutputState, replacing current: AudioOutputState) throws
    func observe(_ output: AudioOutputState, on queue: DispatchQueue, changed: @escaping () -> Void) throws
    func stopObserving()
}

/// Serialize hardware notifications, host management and all readers. The
/// callback only enqueues wire records and never enters the broadcast lock.
final class AudioTakeoverController {
    typealias Notify = (AudioMode, String?) -> Void
    private struct Holder {
        let id: UUID
        let original: AudioOutputState
        let notify: Notify
    }

    private let queue = DispatchQueue(label: "paneferry.audio-takeover")
    private let backend: AudioOutputBackend
    private let journal: URL
    private var holder: Holder?

    init(directory: URL, backend: AudioOutputBackend = CoreAudioOutputBackend()) {
        self.backend = backend
        journal = directory.appendingPathComponent("audio_takeover_restore.json")
        queue.sync { recover() }
    }

    var active: Bool { queue.sync { holder != nil } }
    var supported: Bool { queue.sync { canTakeOver } }
    private var canTakeOver: Bool {
        holder != nil || (!FileManager.default.fileExists(atPath: journal.path) &&
            (try? backend.defaultOutput().valid) == true)
    }

    func request(_ mode: AudioMode, from id: UUID, format: ((AudioMode, Bool) -> Void)? = nil,
                 notify: @escaping Notify) {
        queue.sync {
            var reason: String?
            if mode == .listen {
                if holder?.id == id { release() }
            } else if let holder {
                if holder.id != id { reason = "busy" }
                else if overridden(holder) { release(); reason = "local_override" }
            } else {
                do {
                    try acquire(id, notify: notify)
                } catch {
                    backend.stopObserving()
                    reason = "unsupported"
                }
            }
            let granted: AudioMode = holder?.id == id ? .takeover : .listen
            format?(granted, reason != "unsupported" && canTakeOver)
            if format == nil || reason != nil { notify(granted, reason) }
        }
    }

    func disconnect(_ id: UUID) {
        queue.sync { if holder?.id == id { release() } }
    }

    func reclaim() {
        queue.sync {
            guard let current = holder else { recover(); return }
            release()
            current.notify(.listen, "reclaimed")
        }
    }

    private func acquire(_ id: UUID, notify: @escaping Notify) throws {
        recover()
        guard !FileManager.default.fileExists(atPath: journal.path) else { throw NodeError.audio_unavailable }
        let original = try backend.defaultOutput()
        guard original.valid else { throw NodeError.audio_unavailable }
        try savePrivateData(JSONEncoder().encode(original), to: journal)
        var attempted = false
        defer {
            if holder == nil {
                // A local change between snapshot and listener installation
                // belongs to the user. Only roll back a write we attempted.
                if attempted { restore(original) }
                else { try? FileManager.default.removeItem(at: journal) }
            }
        }
        try backend.observe(original, on: queue) { [weak self] in
            guard let self, let current = self.holder, self.overridden(current) else { return }
            self.release()
            current.notify(.listen, "local_override")
        }
        guard try backend.defaultOutput() == original else { throw NodeError.audio_unavailable }
        if original != original.silent {
            attempted = true
            try backend.apply(original.silent, replacing: original)
        }
        guard try backend.defaultOutput() == original.silent else { throw NodeError.audio_unavailable }
        holder = Holder(id: id, original: original, notify: notify)
    }

    private func overridden(_ current: Holder) -> Bool {
        // A delayed notification from our own write sees exactly this state.
        (try? backend.defaultOutput()) != current.original.silent
    }

    private func release() {
        guard let current = holder else { return }
        backend.stopObserving()
        holder = nil
        restore(current.original)
    }

    private func recover() {
        guard let data = try? Data(contentsOf: journal),
              let saved = try? JSONDecoder().decode(AudioOutputState.self, from: data) else { return }
        restore(saved)
    }

    // Restore only our own writes, including a partially applied channel pair.
    // Never undo an explicit local unmute/volume adjustment, even after a crash.
    private func restore(_ original: AudioOutputState) {
        do {
            guard original.valid else { throw NodeError.audio_unavailable }
            let now = try backend.output(uid: original.uid)
            guard now.uid == original.uid, now.mute.count == original.mute.count else {
                throw NodeError.audio_unavailable
            }
            var target = now
            if original.mute.isEmpty {
                if now.volume == 0 { target.volume = original.volume }
            } else {
                for i in now.mute.indices where now.mute[i] == 1 { target.mute[i] = original.mute[i] }
            }
            if target != now { try backend.apply(target, replacing: now) }
            try FileManager.default.removeItem(at: journal)
        } catch {
            // A disconnected device can return. Keep the original journal and
            // refuse to overwrite it until recovery succeeds.
            fputs("PaneFerry: audio output restoration pending\n", stderr)
        }
    }
}
