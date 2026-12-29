import AudioToolbox
import CoreAudio
import Foundation

final class CoreAudioOutputBackend: AudioOutputBackend {
    private typealias Address = AudioObjectPropertyAddress
    private let system = AudioObjectID(kAudioObjectSystemObject)
    private let defaultAddress = Address(mSelector: kAudioHardwarePropertyDefaultOutputDevice,
        mScope: kAudioObjectPropertyScopeGlobal, mElement: kAudioObjectPropertyElementMain)
    private let volumeAddress = Address(mSelector: kAudioHardwareServiceDeviceProperty_VirtualMainVolume,
        mScope: kAudioDevicePropertyScopeOutput, mElement: kAudioObjectPropertyElementMain)
    private var listeners = [() -> Void]()

    private func muteAddress(_ element: UInt32) -> Address {
        Address(mSelector: kAudioDevicePropertyMute, mScope: kAudioDevicePropertyScopeOutput, mElement: element)
    }

    private func check(_ status: OSStatus) throws {
        guard status == noErr else { throw NodeError.audio_unavailable }
    }

    private func read(_ object: AudioObjectID, _ address: Address) throws -> UInt32 {
        var address = address, value: UInt32 = 0
        var size = UInt32(MemoryLayout<UInt32>.size)
        try check(AudioObjectGetPropertyData(object, &address, 0, nil, &size, &value))
        return value
    }

    private func uid(_ object: AudioObjectID) throws -> String {
        var address = Address(mSelector: kAudioDevicePropertyDeviceUID,
            mScope: kAudioObjectPropertyScopeGlobal, mElement: kAudioObjectPropertyElementMain)
        var value: Unmanaged<CFString>?
        var size = UInt32(MemoryLayout.size(ofValue: value))
        try check(AudioObjectGetPropertyData(object, &address, 0, nil, &size, &value))
        guard let value else { throw NodeError.audio_unavailable }
        return value.takeRetainedValue() as String
    }

    private func resolve(_ name: String) throws -> AudioObjectID {
        var address = Address(mSelector: kAudioHardwarePropertyTranslateUIDToDevice,
            mScope: kAudioObjectPropertyScopeGlobal, mElement: kAudioObjectPropertyElementMain)
        let value = name as CFString
        var object = AudioObjectID(kAudioObjectUnknown)
        var size = UInt32(MemoryLayout.size(ofValue: object))
        try withUnsafePointer(to: value) { pointer in
            try check(AudioObjectGetPropertyData(system, &address, UInt32(MemoryLayout<CFString>.size),
                                                 pointer, &size, &object))
        }
        guard object != kAudioObjectUnknown, try uid(object) == name else { throw NodeError.audio_unavailable }
        return object
    }

    private func writable(_ object: AudioObjectID, _ property: Address) -> Bool {
        var property = property, flag = DarwinBoolean(false)
        return AudioObjectHasProperty(object, &property) &&
            AudioObjectIsPropertySettable(object, &property, &flag) == noErr && flag.boolValue
    }

    func defaultOutput() throws -> AudioOutputState {
        let device: AudioObjectID = try read(system, defaultAddress)
        guard device != kAudioObjectUnknown else { throw NodeError.audio_unavailable }
        return try snapshot(device)
    }

    func output(uid: String) throws -> AudioOutputState { try snapshot(resolve(uid)) }

    private func snapshot(_ device: AudioObjectID) throws -> AudioOutputState {
        let channels: [UInt32]
        if writable(device, muteAddress(0)) { channels = [0] }
        else if writable(device, muteAddress(1)), writable(device, muteAddress(2)) { channels = [1, 2] }
        else { channels = [] }
        let mute: [UInt32] = try channels.map { try read(device, muteAddress($0)) }
        // Virtual volume is a Float32. Observe it also on devices with mute
        // so a local slider change yields without overwriting the new level.
        let bits: UInt32? = try? read(device, volumeAddress)
        guard !mute.isEmpty || (bits != nil && writable(device, volumeAddress)) else {
            throw NodeError.audio_unavailable
        }
        return try AudioOutputState(uid: uid(device), mute: mute, volume: bits.map(Float.init(bitPattern:)))
    }

    func apply(_ target: AudioOutputState, replacing current: AudioOutputState) throws {
        let device = try resolve(target.uid)
        guard try snapshot(device) == current else { throw NodeError.audio_unavailable }
        func set(_ property: Address, _ bits: UInt32) throws {
            var property = property, bits = bits
            guard try uid(device) == target.uid, writable(device, property) else { throw NodeError.audio_unavailable }
            try check(AudioObjectSetPropertyData(device, &property, 0, nil, UInt32(MemoryLayout<UInt32>.size), &bits))
        }
        if target.mute.isEmpty, let level = target.volume {
            try set(volumeAddress, level.bitPattern)
        } else {
            for i in target.mute.indices where current.mute[i] != target.mute[i] {
                try set(muteAddress(target.mute.count == 1 ? 0 : UInt32(i + 1)), target.mute[i])
            }
        }
        guard try snapshot(device) == target else { throw NodeError.audio_unavailable }
    }

    func observe(_ output: AudioOutputState, on queue: DispatchQueue, changed: @escaping () -> Void) throws {
        let device = try resolve(output.uid)
        func listen(_ object: AudioObjectID, _ property: Address) throws {
            var address = property
            let block: AudioObjectPropertyListenerBlock = { _, _ in changed() }
            try check(AudioObjectAddPropertyListenerBlock(object, &address, queue, block))
            listeners.append {
                var address = property
                AudioObjectRemovePropertyListenerBlock(object, &address, queue, block)
            }
        }
        try listen(system, defaultAddress)
        if output.volume != nil { try listen(device, volumeAddress) }
        for i in output.mute.indices {
            try listen(device, muteAddress(output.mute.count == 1 ? 0 : UInt32(i + 1)))
        }
    }

    func stopObserving() {
        listeners.forEach { $0() }
        listeners.removeAll()
    }

    deinit { stopObserving() }
}
