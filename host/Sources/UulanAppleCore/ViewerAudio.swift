import AVFoundation
import Foundation

/// Plays the host's sound (48 kHz s16 PCM). The jitter queue is the session's (Rust AudioQueue,
/// shared by every viewer: how much it holds, lost packets, the clocks); this only pulls from it on
/// the render thread.
public final class AudioPlayer {
    private let engine = AVAudioEngine()
    private var node: AVAudioSourceNode?
    private let session: ViewerSession
    private let rate = 48_000
    private static let prebufferMs: UInt32 = 30
    /// Interleaved s16 as the host sends it (render thread only).
    private var scratch = [Int16](repeating: 0, count: 8192)
    private let stateLock = NSLock()
    private var active = false
    private var observers: [NSObjectProtocol] = []

    public init(session: ViewerSession) {
        self.session = session
    }

    deinit {
        stop()
    }

    @discardableResult
    public func start() -> Bool {
        stateLock.lock()
        if active {
            stateLock.unlock()
            return true
        }
        stateLock.unlock()

        installObservers()
        let ok = startEngine()
        stateLock.lock()
        active = ok
        stateLock.unlock()
        if !ok {
            removeObservers()
        }
        return ok
    }

    public func stop() {
        stateLock.lock()
        let wasActive = active
        active = false
        stateLock.unlock()

        removeObservers()
        if wasActive || node != nil || engine.isRunning {
            engine.stop()
            engine.reset()
            if let n = node {
                engine.detach(n)
                node = nil
            }
            #if os(iOS)
            try? AVAudioSession.sharedInstance().setActive(false, options: .notifyOthersOnDeactivation)
            #endif
        }
    }

    private func startEngine() -> Bool {
        #if os(iOS)
        let audioSession = AVAudioSession.sharedInstance()
        do {
            try audioSession.setCategory(.playback, mode: .default, options: [.mixWithOthers])
            try audioSession.setPreferredSampleRate(Double(rate))
            try audioSession.setPreferredIOBufferDuration(0.005)
            try audioSession.setActive(true)
        } catch {
            log("viewer: AVAudioSession activation failed: \(error)")
        }
        #endif
        guard let fmt = AVAudioFormat(standardFormatWithSampleRate: Double(rate), channels: 2) else { return false }
        if let old = node {
            engine.stop()
            engine.detach(old)
            node = nil
        }
        let n = AVAudioSourceNode(format: fmt) { [weak self] _, _, frameCount, abl -> OSStatus in
            let list = UnsafeMutableAudioBufferListPointer(abl)
            guard let self else {
                Self.zeroBuffers(Int(frameCount), list)
                return noErr
            }
            self.render(Int(frameCount), list)
            return noErr
        }
        node = n
        engine.attach(n)
        engine.connect(n, to: engine.mainMixerNode, format: fmt)
        do {
            try engine.start()
            return true
        } catch {
            log("viewer: audio output failed: \(error)")
            engine.detach(n)
            node = nil
            return false
        }
    }

    private func restartEngineIfActive() {
        stateLock.lock()
        let shouldRun = active
        stateLock.unlock()
        guard shouldRun else { return }
        _ = startEngine()
    }

    private func installObservers() {
        guard observers.isEmpty else { return }
        let nc = NotificationCenter.default
        observers.append(nc.addObserver(
            forName: .AVAudioEngineConfigurationChange, object: engine, queue: .main
        ) { [weak self] _ in
            self?.restartEngineIfActive()
        })
        #if os(iOS)
        let audioSession = AVAudioSession.sharedInstance()
        observers.append(nc.addObserver(
            forName: AVAudioSession.interruptionNotification, object: audioSession, queue: .main
        ) { [weak self] note in
            guard let self,
                  let raw = note.userInfo?[AVAudioSessionInterruptionTypeKey] as? UInt,
                  let type = AVAudioSession.InterruptionType(rawValue: raw) else { return }
            if type == .ended {
                self.restartEngineIfActive()
            }
        })
        observers.append(nc.addObserver(
            forName: AVAudioSession.routeChangeNotification, object: audioSession, queue: .main
        ) { [weak self] _ in
            self?.restartEngineIfActive()
        })
        #endif
    }

    private func removeObservers() {
        let nc = NotificationCenter.default
        for o in observers { nc.removeObserver(o) }
        observers.removeAll()
    }

    private static func zeroBuffers(_ frames: Int, _ abl: UnsafeMutableAudioBufferListPointer) {
        for i in 0..<abl.count {
            if let p = abl[i].mData?.assumingMemoryBound(to: Float.self) {
                for j in 0..<frames { p[j] = 0 }
            }
        }
    }

    private func render(_ frames: Int, _ abl: UnsafeMutableAudioBufferListPointer) {
        guard abl.count >= 2,
              let l = abl[0].mData?.assumingMemoryBound(to: Float.self),
              let r = abl[1].mData?.assumingMemoryBound(to: Float.self) else {
            Self.zeroBuffers(frames, abl)
            return
        }
        guard let (sr, ch) = session.audioFormat(), sr == rate, ch > 0, ch <= scratch.count else {
            for i in 0..<frames { l[i] = 0; r[i] = 0 }
            return
        }
        var done = 0
        while done < frames {
            let n = min(frames - done, scratch.count / ch)
            scratch.withUnsafeMutableBufferPointer { p in
                _ = session.audioPop(p.baseAddress!, n * ch, prebufferMs: Self.prebufferMs)
                for i in 0..<n {
                    let a = p[i * ch]
                    l[done + i] = Float(a) / 32768
                    r[done + i] = Float(ch > 1 ? p[i * ch + 1] : a) / 32768
                }
            }
            done += n
        }
    }
}
