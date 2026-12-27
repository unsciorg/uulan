import CoreAudio
import Foundation
import UulanAppleCore

/// Capture system output without starting a second WindowServer display capture.
/// Private, unmuted mix of all processes except uulan (avoid echo in a two-way session).
@available(macOS 14.2, *)
final class SystemAudioTap {
    private var tap: AudioObjectID = 0
    private var device: AudioObjectID = 0
    private var proc: AudioDeviceIOProcID?

    private func check(_ status: OSStatus, _ operation: String) throws {
        if status != noErr { throw HostError.capture("Core Audio \(operation) failed (\(status))") }
    }

    func start(queue: DispatchQueue, current: () -> Bool, output: @escaping ScreenCapture.AudioHandler) throws {
        var address = AudioObjectPropertyAddress(mSelector: kAudioHardwarePropertyTranslatePIDToProcessObject,
                                                 mScope: kAudioObjectPropertyScopeGlobal, mElement: kAudioObjectPropertyElementMain)
        var pid = getpid(), me: AudioObjectID = 0
        var size = UInt32(MemoryLayout.size(ofValue: me))
        try check(AudioObjectGetPropertyData(AudioObjectID(kAudioObjectSystemObject), &address,
                                             UInt32(MemoryLayout.size(ofValue: pid)), &pid, &size, &me), "process lookup")
        guard me != 0 else { throw HostError.capture("no audio process to exclude") }
        let desc = CATapDescription(stereoGlobalTapButExcludeProcesses: [me])
        desc.name = "uulan"
        desc.isPrivate = true
        desc.muteBehavior = .unmuted
        try check(AudioHardwareCreateProcessTap(desc, &tap), "tap")
        let config: [String: Any] = [
            kAudioAggregateDeviceNameKey: "uulan",
            kAudioAggregateDeviceUIDKey: UUID().uuidString,
            kAudioAggregateDeviceIsPrivateKey: true,
            kAudioAggregateDeviceTapAutoStartKey: true,
            kAudioAggregateDeviceTapListKey: [[kAudioSubTapUIDKey: desc.uuid.uuidString,
                                               kAudioSubTapDriftCompensationKey: true]],
        ]
        try check(AudioHardwareCreateAggregateDevice(config as CFDictionary, &device), "aggregate device")

        // The viewer expects 48 kHz. Let ScreenCaptureKit resample other device formats.
        address.mSelector = kAudioDevicePropertyStreamFormat
        address.mScope = kAudioObjectPropertyScopeInput
        var fmt = AudioStreamBasicDescription()
        size = UInt32(MemoryLayout.size(ofValue: fmt))
        try check(AudioObjectGetPropertyData(device, &address, 0, nil, &size, &fmt), "input format")
        guard fmt.mSampleRate == Double(P.audioRate), fmt.mFormatID == kAudioFormatLinearPCM,
              fmt.mChannelsPerFrame == 2, fmt.mBytesPerFrame == 8, fmt.mBitsPerChannel == 32,
              fmt.mFormatFlags & kAudioFormatFlagIsFloat != 0,
              fmt.mFormatFlags & (kAudioFormatFlagIsNonInterleaved | kAudioFormatFlagIsBigEndian) == 0 else {
            throw HostError.capture("unexpected tap format (\(fmt.mSampleRate) Hz, \(fmt.mChannelsPerFrame) channels)")
        }

        guard current() else { return }
        let relay = AudioRelay(queue: queue, output: output)
        try check(AudioDeviceCreateIOProcIDWithBlock(&proc, device, nil) { _, list, time, _, _ in
            guard list.pointee.mNumberBuffers == 1 else { return }
            let input = list.pointee.mBuffers
            guard input.mNumberChannels == 2, let data = input.mData else { return }
            let ticks = time.pointee.mFlags.contains(.hostTimeValid) ? time.pointee.mHostTime : 0
            relay.enqueue(data, frames: Int(input.mDataByteSize) / 8,
                          captureUs: ticks == 0 ? Clock.nowUs() : Clock.machToUs(ticks))
        }, "I/O callback")
        guard current() else { return }
        try check(AudioDeviceStart(device, proc), "start")
    }

    func stop() {
        if let proc {
            AudioDeviceStop(device, proc)
            AudioDeviceDestroyIOProcID(device, proc)
            self.proc = nil
        }
        if device != 0 { AudioHardwareDestroyAggregateDevice(device); device = 0 }
        if tap != 0 { AudioHardwareDestroyProcessTap(tap); tap = 0 }
    }

    deinit { stop() }
}

/// The device owns the samples only until its callback returns. Copy into bounded storage
/// and convert/send on the serial audio queue, off the real-time thread.
private final class AudioRelay {
    private static let maxFrames = 4096
    private final class Block {
        var samples = [Float](repeating: 0, count: maxFrames * 2)
    }
    /// 85 ms at the usual 512 frames a callback: what doesn't fit while the queue is held up is lost.
    private static let capacity = 8
    private let blocks = (0..<capacity).map { _ in Block() }
    private let available = DispatchSemaphore(value: capacity)
    private var next = 0
    private let queue: DispatchQueue
    private let output: ScreenCapture.AudioHandler

    init(queue: DispatchQueue, output: @escaping ScreenCapture.AudioHandler) {
        self.queue = queue
        self.output = output
    }

    // One producer (the device) and one FIFO consumer.
    func enqueue(_ data: UnsafeRawPointer, frames: Int, captureUs: UInt64) {
        guard frames > 0, frames <= Self.maxFrames, available.wait(timeout: .now()) == .success else { return }
        let block = blocks[next]
        next = (next + 1) % blocks.count
        block.samples.withUnsafeMutableBytes { $0.baseAddress!.copyMemory(from: data, byteCount: frames * 8) }
        queue.async { [self] in
            defer { available.signal() }
            for start in stride(from: 0, to: frames, by: P.audioChunkFrames) {
                let end = min(start + P.audioChunkFrames, frames)
                let pcm = block.samples[(start * 2)..<(end * 2)].map { Int16(max(-1, min(1, $0)) * 32767) }
                output(pcm, 2, P.audioRate, captureUs + UInt64(start * 1_000_000 / P.audioRate))
            }
        }
    }
}
