import CoreMedia
import CoreVideo
import Foundation
import UulanAppleCore
import VideoToolbox

/// VideoToolbox encoder set up for latency, not compression ratio:
/// low-latency rate control, real-time, no reordering, MaxFrameDelayCount = 0.
/// Frames come straight from ScreenCaptureKit as IOSurface-backed 420v buffers,
/// so the CPU never touches pixels.
final class VideoEncoder: FrameEncoder {
    typealias Output = (_ annexB: [UInt8], _ key: Bool, _ captureUs: UInt64, _ encodeDoneUs: UInt64, _ frameId: UInt32) -> Void

    let width: Int
    let height: Int
    let hevc: Bool
    let chroma444: Bool
    private var session: VTCompressionSession?
    private let output: Output

    private let lock = NSLock()
    private var inFlight = 0
    private var forceKeyGen: UInt64 = 1
    private var inFlightKeyGen: UInt64 = 0
    private var satisfiedKeyGen: UInt64 = 0
    private var nextFrameId: UInt32 = 1

    // Current rate targets (owned by encode thread once started).
    private var currentFps: Int
    private var currentKbps: Int
    private var pendingRate: (fps: Int?, kbps: Int?)?

    // Stats (guarded by lock).
    private var statEncoded = 0
    private var statDropped = 0
    private var statSuperseded = 0
    private var statKeyframes = 0
    private var encQueueSampler = StageSampler(capacity: 512)
    private var encodeSampler = StageSampler(capacity: 512)
    private var pipelineSampler = StageSampler(capacity: 512)

    private(set) var lowLatencyMode = false

    /// Just-in-time second submission. The media engine encodes one frame at a time, so a second
    /// frame handed to VT right away only waits in its queue and is ~one encode time stale by the
    /// time it starts (e.g. 4K HEVC measured ~103 fps at ~23 ms capture->output). Holding it in `pending`
    /// until the in-flight frame is `jitLeadUs` from done lets capture replace it with a fresher one
    /// while keeping the engine busy (measured ~99 fps at ~14 ms). 0 = submit immediately.
    static var jitLeadUs: UInt64 = 2_000
    private var lastSubmitUs: UInt64 = 0     // guarded by lock
    private var lastDoneUs: UInt64 = 0       // guarded by lock
    private var svcEstUs: UInt64 = 0         // guarded by lock; EWMA of engine time per frame

    // "Newest frame wins" hand-off from the capture queue. In low-latency mode
    // VTCompressionSessionEncodeFrame blocks until the frame is encoded, so it must
    // never run on ScreenCaptureKit's callback queue (that stalls capture).
    private var pending: (CVPixelBuffer, CMTime, UInt64, UInt64)?   // (pb, pts, captureUs, enqueuedUs)
    private var wakePending = false
    private let wake = DispatchSemaphore(value: 0)
    private let stoppedSem = DispatchSemaphore(value: 0)
    private var running = true
    private var invalidated = false
    private var thread: Thread?

    /// Low-latency rate control is used for H.264 up to ~4 MP. Above that (4K) and for HEVC,
    /// the regular real-time encoder with a flush after every frame is faster on Apple
    /// silicon (4K HEVC ~10 ms vs ~24 ms) and still has zero frames of pipeline delay.
    private(set) var flushEachFrame = false

    /// Video bytes waiting to be sent, in microseconds at the pacing rate (see `backlogLimitUs`).
    var sendBacklogUs: (() -> UInt64)?
    /// Hold new frames while more than this is waiting to go out (a slow link): the freshest
    /// capture is encoded once it drains instead of stacking up latency. Wired links never get here.
    static let backlogLimitUs: UInt64 = 25_000

    /// Frame id of the next encoded frame (ids continue across encoders when the size changes).
    var nextId: UInt32 {
        lock.lock(); defer { lock.unlock() }
        return nextFrameId
    }

    init(width: Int, height: Int, fps: Int, bitrateKbps: Int, hevc: Bool, chroma444: Bool = false, firstFrameId: UInt32 = 1,
         output: @escaping Output) throws {
        self.width = width
        self.height = height
        self.hevc = hevc
        self.nextFrameId = max(1, firstFrameId)
        self.currentFps = fps
        self.currentKbps = bitrateKbps
        self.output = output

        // Low-latency rate control for H.264 up to ~4 MP (see `flushEachFrame`).
        let made: VTSession.Made
        do {
            made = try VTSession.make(width: width, height: height, hevc: hevc, chroma444: chroma444, fps: fps,
                                      kbps: bitrateKbps, lowLatency: !hevc && width * height <= 2560 * 1600)
        } catch {
            self.chroma444 = false
            throw error
        }
        session = made.session
        lowLatencyMode = made.lowLatency
        // HEVC with RealTime + AllowFrameReordering=false runs async pipelined (inFlight <= 2)
        // without 3-frame buffering; H.264 still needs a flush per frame here.
        flushEachFrame = !made.lowLatency && !hevc
        self.chroma444 = made.chroma444
        let modeName = lowLatencyMode ? "low-latency" : (flushEachFrame ? "flush-each-frame" : "async-pipelined")
        let codecName = hevc ? (made.chroma444 ? "HEVC 4:4:4" : "HEVC") : "H.264"
        log("encoder: \(codecName) \(width)x\(height)@\(fps) \(bitrateKbps)kbps hw=\(made.hardware) mode=\(modeName)")
        startThread()
    }

    /// Called from the capture queue; never blocks.
    func submit(_ pixelBuffer: CVPixelBuffer, pts: CMTime, captureUs: UInt64) {
        // Captures still in flight from before a size change: VT would rescale them; skip.
        guard CVPixelBufferGetWidth(pixelBuffer) == width, CVPixelBufferGetHeight(pixelBuffer) == height else { return }
        let enqueuedUs = Clock.nowUs()
        lock.lock()
        guard running else {
            lock.unlock()
            return
        }
        if pending != nil {
            statDropped += 1
            statSuperseded += 1
        }
        pending = (pixelBuffer, pts, captureUs, enqueuedUs)
        let shouldSignal = inFlight < 2 && !wakePending
        if shouldSignal { wakePending = true }
        lock.unlock()
        if shouldSignal { wake.signal() }
    }

    /// Dynamically updates target FPS and/or bitrate on the encode thread between submissions
    /// without recreating the VTCompressionSession or forcing an IDR.
    func updateRate(fps: Int?, bitrateKbps: Int?) {
        lock.lock()
        guard running else {
            lock.unlock()
            return
        }
        let prev = pendingRate
        pendingRate = (fps: fps ?? prev?.fps, kbps: bitrateKbps ?? prev?.kbps)
        let shouldSignal = !wakePending
        if shouldSignal { wakePending = true }
        lock.unlock()
        if shouldSignal { wake.signal() }
    }

    private func startThread() {
        let stoppedSem = self.stoppedSem
        let t = Thread { [weak self] in
            defer { stoppedSem.signal() }
            var timeoutUs = 0
            while true {
                guard let self = self else { return }
                if timeoutUs > 0 {
                    _ = self.wake.wait(timeout: .now() + .microseconds(timeoutUs))
                } else {
                    self.wake.wait()
                }
                timeoutUs = 0
                let backlogged = (self.sendBacklogUs?() ?? 0) > Self.backlogLimitUs
                self.lock.lock()
                self.wakePending = false
                let run = self.running
                let rateUpdate = self.pendingRate
                self.pendingRate = nil
                // When async pipelined (inFlight <= 2), hold `pending` if 2 frames are already in flight
                // so Capture can keep overwriting it with the freshest frame, and handleOutput wakes us
                // the instant a slot opens.
                var job: (CVPixelBuffer, CMTime, UInt64, UInt64)?
                if run && backlogged && self.pending != nil {
                    timeoutUs = 2_000   // keep `pending` fresh; retry when the link drains
                } else if run && self.inFlight < 2 && self.pending != nil {
                    let lead = Self.jitLeadUs
                    var due: UInt64 = 0
                    if self.inFlight == 1 && lead > 0 && self.svcEstUs > lead {
                        // The in-flight frame started when it was submitted or when the one
                        // before it finished, whichever was later.
                        due = max(self.lastSubmitUs, self.lastDoneUs) &+ self.svcEstUs &- lead
                    }
                    let now = Clock.nowUs()
                    if now >= due {
                        job = self.pending
                        self.pending = nil
                    } else {
                        timeoutUs = Int(min(due - now, 50_000))
                    }
                }
                self.lock.unlock()
                if !run {
                    if let s = self.session {
                        VTCompressionSessionCompleteFrames(s, untilPresentationTimeStamp: .invalid)
                        VTCompressionSessionInvalidate(s)
                        self.session = nil
                    }
                    return
                }
                if let ru = rateUpdate {
                    self.applyRateOnEncodeThread(fps: ru.fps, bitrateKbps: ru.kbps)
                }
                if let (pb, pts, cap, enq) = job {
                    self.encode(pb, pts: pts, captureUs: cap, enqueuedUs: enq)
                }
            }
        }
        t.name = "uulan.encode"
        t.qualityOfService = .userInteractive
        t.start()
        thread = t
    }

    private func applyRateOnEncodeThread(fps: Int?, bitrateKbps: Int?) {
        guard let session = session else { return }
        if let newKbps = bitrateKbps, newKbps != currentKbps {
            VTSession.setRate(session, from: currentKbps, to: newKbps)
            currentKbps = newKbps
        }
        if let newFps = fps, newFps != currentFps {
            _ = VTSessionSetProperty(session, key: kVTCompressionPropertyKey_ExpectedFrameRate, value: NSNumber(value: newFps))
            currentFps = newFps
        }
    }

    func requestKeyframe() {
        lock.lock()
        forceKeyGen &+= 1
        lock.unlock()
    }

    private func encode(_ pixelBuffer: CVPixelBuffer, pts: CMTime, captureUs: UInt64, enqueuedUs: UInt64) {
        guard let session = session else { return }
        let submitUs = Clock.nowUs()
        let encQueueUs = submitUs > enqueuedUs ? submitUs - enqueuedUs : 0
        lock.lock()
        // Never queue > 2 in-flight frames in VT.
        if inFlight >= 2 {
            statDropped += 1
            lock.unlock()
            return
        }
        inFlight += 1
        lastSubmitUs = submitUs
        let reqGen = forceKeyGen
        let needKey = (reqGen != satisfiedKeyGen) && (reqGen != inFlightKeyGen)
        if needKey { inFlightKeyGen = reqGen }
        encQueueSampler.record(encQueueUs)
        lock.unlock()

        let props: CFDictionary? = needKey
            ? [kVTEncodeFrameOptionKey_ForceKeyFrame as String: true] as CFDictionary : nil
        let st = VTCompressionSessionEncodeFrame(
            session, imageBuffer: pixelBuffer, presentationTimeStamp: pts, duration: .invalid,
            frameProperties: props, infoFlagsOut: nil
        ) { [weak self] status, flags, sbuf in
            self?.handleOutput(status: status, flags: flags, sbuf: sbuf, captureUs: captureUs, submitUs: submitUs, reqKeyGen: reqGen, requestedKey: needKey)
        }
        if st == noErr && flushEachFrame {
            // Forces the encoder to emit this frame now instead of holding ~3 frames.
            VTCompressionSessionCompleteFrames(session, untilPresentationTimeStamp: pts)
        }
        if st != noErr {
            lock.lock()
            inFlight -= 1
            if needKey && inFlightKeyGen == reqGen { inFlightKeyGen = 0 }
            let shouldSignal = running && pending != nil && !wakePending
            if shouldSignal { wakePending = true }
            lock.unlock()
            if shouldSignal { wake.signal() }
            log("VTCompressionSessionEncodeFrame failed: \(st)")
        }
    }

    private func handleOutput(status: OSStatus, flags: VTEncodeInfoFlags, sbuf: CMSampleBuffer?, captureUs: UInt64, submitUs: UInt64, reqKeyGen: UInt64, requestedKey: Bool) {
        // Timestamp VT completion immediately before Annex-B conversion.
        let vtDoneUs = Clock.nowUs()
        lock.lock()
        inFlight -= 1
        let validOut = (status == noErr && !flags.contains(.frameDropped) && sbuf != nil)
        // Engine time for this frame: from when it could start (submitted, or previous done).
        let startUs = max(submitUs, lastDoneUs)
        let svcUs = vtDoneUs > startUs ? vtDoneUs - startUs : 0
        if validOut && !requestedKey && svcUs > 0 && svcUs < 50_000 {
            svcEstUs = svcEstUs == 0 ? svcUs : (svcEstUs * 4 + svcUs) / 5
        }
        lastDoneUs = vtDoneUs
        if !validOut && requestedKey && inFlightKeyGen == reqKeyGen {
            // Rearm keyframe retry on VT drop/error.
            inFlightKeyGen = 0
        }
        let shouldWake = running && inFlight < 2 && pending != nil && !wakePending
        if shouldWake { wakePending = true }
        lock.unlock()
        if shouldWake { wake.signal() }

        guard validOut, let sbuf = sbuf, let (out, isKey) = VTSession.annexB(sbuf, hevc: hevc) else { return }

        let handoffUs = Clock.nowUs()
        let encUs = vtDoneUs > submitUs ? vtDoneUs - submitUs : 0
        let pipeUs = handoffUs > captureUs ? handoffUs - captureUs : 0

        lock.lock()
        if isKey {
            if reqKeyGen > satisfiedKeyGen { satisfiedKeyGen = reqKeyGen }
            if inFlightKeyGen == reqKeyGen { inFlightKeyGen = 0 }
        } else if requestedKey && inFlightKeyGen == reqKeyGen {
            // VT ignored ForceKeyFrame; allow next frame to retry.
            inFlightKeyGen = 0
        }
        let fid = nextFrameId
        nextFrameId &+= 1
        statEncoded += 1
        if isKey { statKeyframes += 1 }
        encodeSampler.record(encUs)
        pipelineSampler.record(pipeUs)
        lock.unlock()

        output(out, isKey, captureUs, handoffUs, fid)
    }

    struct IntervalStats {
        let encoded: Int
        let dropped: Int
        let superseded: Int
        let keyframes: Int
        let encQueue: StageSummary
        let encode: StageSummary
        let pipeline: StageSummary
    }

    func takeIntervalStats() -> IntervalStats {
        lock.lock()
        let encoded = statEncoded
        let dropped = statDropped
        let superseded = statSuperseded
        let keyframes = statKeyframes
        statEncoded = 0
        statDropped = 0
        statSuperseded = 0
        statKeyframes = 0
        let eq = encQueueSampler.take()
        let enc = encodeSampler.take()
        let pipe = pipelineSampler.take()
        lock.unlock()
        return IntervalStats(
            encoded: encoded, dropped: dropped, superseded: superseded, keyframes: keyframes,
            encQueue: eq, encode: enc, pipeline: pipe
        )
    }

    func invalidate() {
        lock.lock()
        if invalidated {
            lock.unlock()
            return
        }
        invalidated = true
        running = false
        pending = nil
        pendingRate = nil
        let shouldSignal = !wakePending
        if shouldSignal { wakePending = true }
        lock.unlock()
        if shouldSignal { wake.signal() }
        // Wait for the encode thread to complete & invalidate the VTCompressionSession safely.
        _ = stoppedSem.wait(timeout: .now() + 2)
    }
}
