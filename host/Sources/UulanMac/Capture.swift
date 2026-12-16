import CoreGraphics
import CoreMedia
import CoreVideo
import Foundation
import ScreenCaptureKit
import UulanAppleCore

/// ScreenCaptureKit capture that asks WindowServer for scaled 4:2:0 YUV directly,
/// so scaling and color conversion run on the GPU and the buffer can go straight
/// to VideoToolbox (zero copy).
final class ScreenCapture: NSObject, SCStreamOutput, SCStreamDelegate {
    typealias FrameHandler = (_ buffer: CVPixelBuffer, _ pts: CMTime, _ captureUs: UInt64) -> Void
    /// Interleaved s16 chunks of at most `P.audioChunkFrames` frames.
    typealias AudioHandler = (_ pcm: [Int16], _ channels: Int, _ sampleRate: Int, _ captureUs: UInt64) -> Void
    var onAudio: AudioHandler?
    private let audioQueue = DispatchQueue(label: "uulan.audio", qos: .userInteractive)

    private var stream: SCStream?
    private var streamConfig: SCStreamConfiguration?
    private let queue = DispatchQueue(label: "uulan.capture", qos: .userInteractive)
    private let configQueue = DispatchQueue(label: "uulan.capture.cfg", qos: .userInitiated)
    private let onFrame: FrameHandler

    private let lock = NSLock()
    private var delaySampler = StageSampler(capacity: 512)
    private var lastPixelBuffer: CVPixelBuffer?
    private var lastFrameArrivalUs: UInt64 = 0
    private var lastSubmittedPts: CMTime = .invalid
    private var displayHz: Int = 60
    private var activeFps: Int = 60
    /// When > 0, frames are paced here to this interval (SCK at the display's rate) to avoid the
    /// 144 Hz -> 72 fps cadence collapse (targetFps strictly between displayHz/2 and displayHz),
    /// or as fallback.
    private var pacingIntervalUs: UInt64 = 0
    /// Fractional pacing: a token bucket (frames allowed now) and when it was last topped up.
    private var paceTokens = 0.0
    private var paceLastUs: UInt64 = 0
    /// The capture pacing left out last, unless another came since: what the screen shows if it
    /// stops changing there.
    private var skipped: (CVPixelBuffer, CMTime, UInt64)?
    private var skips: UInt64 = 0
    private var sessionEpoch: UInt64 = 0
    private var reemitScheduled = false
    /// The display being captured, to start again on after the stream stops (a display that
    /// sleeps or is switched off drops out of ScreenCaptureKit).
    private var displayID: CGDirectDisplayID = 0
    /// Windows left out of the picture (the privacy screen); kept for restarts. Under `lock`.
    private var excludedIDs: [CGWindowID] = []
    /// Active pixel format of the stream (420v, 444v, or 32BGRA fallback).
    private(set) var pixelFormat: OSType = kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange

    /// Capture started again after the stream had stopped (the encoder should send a keyframe).
    var onResumed: (() -> Void)?
    /// The stream was stopped from the system's screen-sharing menu: don't start it again.
    var onStoppedByUser: (() -> Void)?

    struct IntervalStats {
        let frames: Int
        let delaySumUs: UInt64
        let delayAvgUs: UInt64
        let delayP95Us: UInt64
        let delayMaxUs: UInt64
    }

    init(onFrame: @escaping FrameHandler) {
        self.onFrame = onFrame
    }

    private static func needsFractionalPacing(targetFps: Int, displayHz: Int) -> Bool {
        displayHz > 0 && targetFps > (displayHz / 2) && targetFps < displayHz
    }

    static func shareableContent() throws -> SCShareableContent {
        let sem = DispatchSemaphore(value: 0)
        var result: SCShareableContent?
        var failure: Error?
        SCShareableContent.getExcludingDesktopWindows(false, onScreenWindowsOnly: true) { content, error in
            result = content
            failure = error
            sem.signal()
        }
        if sem.wait(timeout: .now() + 10) == .timedOut {
            throw HostError.capture("SCShareableContent timed out")
        }
        guard let result else {
            throw HostError.capture("SCShareableContent failed: \(failure?.localizedDescription ?? "?")")
        }
        return result
    }

    /// `display` minus the excluded windows (those that ScreenCaptureKit lists yet: a window that
    /// was just ordered in can take a moment). Returns the filter and how many were found.
    private func makeFilter(display: SCDisplay, content: SCShareableContent?) -> (SCContentFilter, Int) {
        lock.lock()
        let ids = excludedIDs
        lock.unlock()
        guard !ids.isEmpty, let content else { return (SCContentFilter(display: display, excludingWindows: []), 0) }
        let wins = content.windows.filter { ids.contains($0.windowID) }
        return (SCContentFilter(display: display, excludingWindows: wins), wins.count)
    }

    /// Leaves the windows `ids` out of the capture from now on (empty: none). `done` (on the
    /// config queue) gets true once the running stream has the new filter with all of them out.
    func setExcludedWindows(_ ids: [CGWindowID], done: @escaping (Bool) -> Void) {
        lock.lock()
        excludedIDs = ids
        let id = displayID
        lock.unlock()
        func attempt(_ n: Int) {
            lock.lock()
            let s = stream
            lock.unlock()
            // No stream right now (display asleep): restart() applies the filter.
            guard let s else { done(true); return }
            guard let content = try? Self.shareableContent(),
                  let display = content.displays.first(where: { $0.displayID == id }) else {
                done(false); return
            }
            let (filter, found) = makeFilter(display: display, content: content)
            if found < ids.count && n < 20 {
                configQueue.asyncAfter(deadline: .now() + 0.1) { attempt(n + 1) }
                return
            }
            s.updateContentFilter(filter) { err in
                if let err { log("capture: filter update failed: \(err.localizedDescription)") }
                done(err == nil && found == ids.count)
            }
        }
        configQueue.async { attempt(1) }
    }

    static func shareableDisplays() throws -> [SCDisplay] {
        let sem = DispatchSemaphore(value: 0)
        var result: [SCDisplay] = []
        var failure: Error?
        SCShareableContent.getExcludingDesktopWindows(false, onScreenWindowsOnly: true) { content, error in
            if let content = content { result = content.displays } else { failure = error }
            sem.signal()
        }
        if sem.wait(timeout: .now() + 10) == .timedOut {
            throw HostError.capture("SCShareableContent timed out")
        }
        if let failure = failure {
            throw HostError.capture("SCShareableContent failed: \(failure.localizedDescription) " +
                "(grant uulan Screen Recording permission)")
        }
        return result
    }

    func start(display: SCDisplay, width: Int, height: Int, fps: Int, showCursor: Bool, audio: Bool = false, chroma444: Bool = false) throws {
        let hz = displayRefreshRate(display.displayID)
        let clampedFps = max(10, fps)
        let useFractional = Self.needsFractionalPacing(targetFps: clampedFps, displayHz: hz)

        lock.lock()
        let excluding = !excludedIDs.isEmpty
        lock.unlock()
        let content: SCShareableContent? = excluding ? (try? Self.shareableContent()) : nil
        let (filter, _) = makeFilter(display: display, content: content)

        func makeConfig(pixelFormat: OSType) -> SCStreamConfiguration {
            let cfg = SCStreamConfiguration()
            cfg.width = width
            cfg.height = height
            // On e.g. 144 Hz displays, minimumFrameInterval=1/90 or 1/100 falls between 1 and 2 vblanks
            // and collapses SCK to 72 fps. Capture at native refresh (.zero) and pace fractionally instead.
            cfg.minimumFrameInterval = useFractional ? .zero : CMTime(value: 1, timescale: CMTimeScale(clampedFps))
            cfg.pixelFormat = pixelFormat
            if pixelFormat != kCVPixelFormatType_32BGRA {
                cfg.colorMatrix = kCVImageBufferYCbCrMatrix_ITU_R_709_2
            }
            cfg.colorSpaceName = CGColorSpace.sRGB
            cfg.showsCursor = showCursor
            cfg.queueDepth = 7   // keep >= 6 for 144Hz headroom + 1 retained surface for static-screen IDR + 1 skipped
            cfg.capturesAudio = audio
            if audio {
                cfg.sampleRate = P.audioRate
                cfg.channelCount = 2
                cfg.excludesCurrentProcessAudio = true
            }
            return cfg
        }

        func attemptStart(_ fmt: OSType) throws -> (SCStream, SCStreamConfiguration) {
            let cfg = makeConfig(pixelFormat: fmt)
            // Reset frame state BEFORE startCapture so early SCK callbacks cannot race startup cleanup.
            lock.lock()
            sessionEpoch &+= 1
            displayID = display.displayID
            displayHz = hz
            activeFps = clampedFps
            pixelFormat = fmt
            pacingIntervalUs = useFractional ? (1_000_000 / UInt64(clampedFps)) : 0
            paceLastUs = 0
            lastPixelBuffer = nil
            skipped = nil
            lastFrameArrivalUs = 0
            lastSubmittedPts = .invalid
            reemitScheduled = false
            lock.unlock()

            let s = SCStream(filter: filter, configuration: cfg, delegate: self)
            try s.addStreamOutput(self, type: .screen, sampleHandlerQueue: queue)
            if audio {
                try s.addStreamOutput(self, type: .audio, sampleHandlerQueue: audioQueue)
            }
            let sem = DispatchSemaphore(value: 0)
            var startError: Error?
            s.startCapture { err in
                startError = err
                sem.signal()
            }
            if sem.wait(timeout: .now() + 10) == .timedOut {
                throw HostError.capture("startCapture timed out")
            }
            if let e = startError {
                throw HostError.capture("startCapture failed: \(e.localizedDescription) " +
                    "(grant uulan Screen Recording permission)")
            }
            return (s, cfg)
        }

        let s: SCStream
        let cfg: SCStreamConfiguration
        if chroma444 {
            do {
                (s, cfg) = try attemptStart(kCVPixelFormatType_444YpCbCr8BiPlanarVideoRange)
            } catch {
                log("capture: 444v failed (\(error)), falling back to 32BGRA")
                (s, cfg) = try attemptStart(kCVPixelFormatType_32BGRA)
            }
        } else {
            (s, cfg) = try attemptStart(kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange)
        }

        lock.lock()
        stream = s
        lock.unlock()
        configQueue.sync {
            self.streamConfig = cfg
        }
        let fmtLabel = cfg.pixelFormat == kCVPixelFormatType_444YpCbCr8BiPlanarVideoRange
            ? "444v"
            : (cfg.pixelFormat == kCVPixelFormatType_32BGRA ? "BGRA" : "420v")
        log("capture: display \(display.displayID) (\(hz)Hz) -> \(width)x\(height) @\(clampedFps)fps \(fmtLabel) " +
            "pacing=\(useFractional ? "fractional" : "sck"), cursor in video=\(showCursor), audio=\(audio)")
    }

    /// Dynamically updates capture FPS via SCStream.updateConfiguration on a serial queue,
    /// using phase-preserving fractional pacing when targetFps falls between displayHz/2 and displayHz
    /// (or as fallback if updateConfiguration fails).
    func updateFps(_ fps: Int) {
        let clamped = max(10, fps)
        configQueue.async { [weak self] in
            guard let self = self else { return }
            self.lock.lock()
            let s = self.stream
            let hz = self.displayHz
            let useFractional = Self.needsFractionalPacing(targetFps: clamped, displayHz: hz)
            let desiredPacing: UInt64 = useFractional ? (1_000_000 / UInt64(clamped)) : 0
            let already = self.activeFps == clamped && self.pacingIntervalUs == desiredPacing
            self.activeFps = clamped
            if useFractional {
                self.pacingIntervalUs = desiredPacing
                self.paceLastUs = 0
            }
            self.lock.unlock()
            guard let s = s, let cfg = self.streamConfig, !already else { return }
            let newInterval = useFractional ? CMTime.zero : CMTime(value: 1, timescale: CMTimeScale(clamped))
            // Stepping between fractional rates (e.g. 90 <-> 100 fps on 144 Hz) keeps SCK at .zero with zero hitch.
            if useFractional && CMTimeCompare(cfg.minimumFrameInterval, newInterval) == 0 {
                return
            }
            cfg.minimumFrameInterval = newInterval
            s.updateConfiguration(cfg) { [weak self] err in
                guard let self = self else { return }
                self.lock.lock()
                if self.activeFps == clamped {
                    if let err = err {
                        self.pacingIntervalUs = 1_000_000 / UInt64(clamped)
                        self.paceLastUs = 0
                        self.lock.unlock()
                        log("capture: updateConfiguration(@\(clamped)fps) failed (\(err.localizedDescription)), using fractional pacing fallback")
                        return
                    } else if !useFractional {
                        self.pacingIntervalUs = 0
                        self.paceLastUs = 0
                    }
                }
                self.lock.unlock()
            }
        }
    }

    /// Changes the output size (WindowServer scales on the GPU). Frames of the old size that are
    /// still in flight are dropped by the encoder's size check.
    func updateSize(width: Int, height: Int) {
        configQueue.async { [weak self] in
            guard let self = self else { return }
            self.lock.lock()
            let s = self.stream
            self.lastPixelBuffer = nil   // old size; never re-emit it to the new encoder
            self.skipped = nil
            self.lock.unlock()
            guard let cfg = self.streamConfig else { return }
            cfg.width = width
            cfg.height = height
            guard let s = s else { return }   // stopped: restarted later with this size
            s.updateConfiguration(cfg) { err in
                if let err = err { log("capture: resize to \(width)x\(height) failed: \(err.localizedDescription)") }
            }
        }
    }

    /// Re-emits the most recently captured IOSurface with a fresh monotonic PTS if the screen
    /// has been idle (>= idleThresholdUs). If a frame arrived < idleThresholdUs ago, schedules
    /// one coalesced 35 ms delayed recheck so a keyframe request just before screen idle still recovers.
    func reemitLastFrameIfIdle(idleThresholdUs: UInt64 = 30_000) {
        lock.lock()
        guard stream != nil, lastFrameArrivalUs > 0 else {
            lock.unlock()
            return
        }
        let now = Clock.nowUs()
        if let pb = lastPixelBuffer, now >= lastFrameArrivalUs, now - lastFrameArrivalUs >= idleThresholdUs {
            let pts = nextMonotonicPtsLocked()
            lastFrameArrivalUs = now
            lock.unlock()
            queue.async { [weak self] in self?.onFrame(pb, pts, now) }
            return
        }
        if !reemitScheduled {
            reemitScheduled = true
            let epoch = sessionEpoch
            lock.unlock()
            queue.asyncAfter(deadline: .now() + .milliseconds(35)) { [weak self] in
                self?.runDelayedReemit(epoch: epoch, idleThresholdUs: idleThresholdUs)
            }
        } else {
            lock.unlock()
        }
    }

    private func runDelayedReemit(epoch: UInt64, idleThresholdUs: UInt64) {
        lock.lock()
        reemitScheduled = false
        guard sessionEpoch == epoch, stream != nil, let pb = lastPixelBuffer, lastFrameArrivalUs > 0 else {
            lock.unlock()
            return
        }
        let now = Clock.nowUs()
        guard now >= lastFrameArrivalUs, now - lastFrameArrivalUs >= idleThresholdUs else {
            lock.unlock()
            return
        }
        let pts = nextMonotonicPtsLocked()
        lastFrameArrivalUs = now
        lock.unlock()
        onFrame(pb, pts, now)
    }

    private func nextMonotonicPtsLocked() -> CMTime {
        var pts = CMClockGetTime(CMClockGetHostTimeClock())
        if lastSubmittedPts.isValid && CMTimeCompare(pts, lastSubmittedPts) <= 0 {
            pts = CMTimeAdd(lastSubmittedPts, CMTime(value: 1, timescale: 1000))
        }
        lastSubmittedPts = pts
        return pts
    }

    func stop() {
        lock.lock()
        sessionEpoch &+= 1
        let s = stream
        stream = nil
        lastPixelBuffer = nil
        skipped = nil
        lastFrameArrivalUs = 0
        lastSubmittedPts = .invalid
        pacingIntervalUs = 0
        paceLastUs = 0
        reemitScheduled = false
        lock.unlock()
        configQueue.sync {
            self.streamConfig = nil
        }
        guard let s = s else { return }
        let sem = DispatchSemaphore(value: 0)
        s.stopCapture { _ in sem.signal() }
        _ = sem.wait(timeout: .now() + 2)
    }

    func takeIntervalStats() -> IntervalStats {
        lock.lock()
        let s = delaySampler.take()
        lock.unlock()
        return IntervalStats(frames: s.count, delaySumUs: s.sumUs, delayAvgUs: s.avgUs, delayP95Us: s.p95Us, delayMaxUs: s.maxUs)
    }

    // MARK: SCStreamOutput

    func stream(_ stream: SCStream, didOutputSampleBuffer sb: CMSampleBuffer, of type: SCStreamOutputType) {
        guard CMSampleBufferIsValid(sb) else { return }
        if type == .audio { handleAudio(sb); return }
        guard type == .screen else { return }
        guard let atts = CMSampleBufferGetSampleAttachmentsArray(sb, createIfNecessary: false) as? [[SCStreamFrameInfo: Any]],
              let info = atts.first,
              let rawStatus = info[.status] as? Int,
              let status = SCFrameStatus(rawValue: rawStatus),
              status == .complete,
              let pb = CMSampleBufferGetImageBuffer(sb) else { return }

        // displayTime can be a future scanout timestamp (~3 ms ahead of arrivalUs); clamp so
        // capture delay and E2E telemetry never under-report.
        let arrivalUs = Clock.nowUs()
        var captureUs = arrivalUs
        if let dt = info[.displayTime] as? UInt64 { captureUs = min(arrivalUs, Clock.machToUs(dt)) }
        let pts = CMSampleBufferGetPresentationTimeStamp(sb)

        lock.lock()
        if pacingIntervalUs > 0 {
            // One frame per interval on average, up to two in a row: a refresh the screen skipped
            // (content slower than the display, e.g. 100 Hz on 144 Hz) leaves its share to the
            // next frames instead of a fixed schedule dropping them too. 500 us jitter tolerance:
            // exact 144 Hz vblank multiples have only 0.5-1.7 us of margin at 90/100/120 fps.
            let interval = Double(pacingIntervalUs)
            let refill = paceLastUs == 0 ? 2 : Double(arrivalUs &- paceLastUs) / interval
            paceTokens = min(2, paceTokens + refill)
            paceLastUs = arrivalUs
            if paceTokens < 1 - 500 / interval {
                // The last one before the screen goes still has no next frame to make up for it:
                // sent after all if none comes within a refresh and a half.
                skipped = (pb, pts, captureUs)
                skips &+= 1
                let n = skips, wait = 1_500_000 / max(displayHz, 1)
                lock.unlock()
                queue.asyncAfter(deadline: .now() + .microseconds(wait)) { [weak self] in self?.sendSkipped(n) }
                return
            }
            paceTokens -= 1
        }
        skipped = nil
        deliverLocked(pb, pts: pts, captureUs: captureUs, arrivalUs: arrivalUs)
    }

    /// On `queue`: the capture left out as number `n`, if it is still the newest.
    private func sendSkipped(_ n: UInt64) {
        lock.lock()
        guard n == skips, let (pb, pts, captureUs) = skipped else { lock.unlock(); return }
        skipped = nil
        paceTokens = max(0, paceTokens - 1)
        deliverLocked(pb, pts: pts, captureUs: captureUs, arrivalUs: Clock.nowUs())
    }

    /// With `lock` held, which it releases: `pb` is the newest picture, handed on.
    private func deliverLocked(_ pb: CVPixelBuffer, pts wanted: CMTime, captureUs: UInt64, arrivalUs: UInt64) {
        var pts = wanted
        lastPixelBuffer = pb
        lastFrameArrivalUs = arrivalUs
        if lastSubmittedPts.isValid && CMTimeCompare(pts, lastSubmittedPts) <= 0 {
            pts = CMTimeAdd(lastSubmittedPts, CMTime(value: 1, timescale: 1000))
        }
        lastSubmittedPts = pts
        delaySampler.record(arrivalUs > captureUs ? arrivalUs - captureUs : 0)
        lock.unlock()

        onFrame(pb, pts, captureUs)
    }

    /// Converts whatever SCK delivers (normally float32 planar stereo) to s16 interleaved
    /// and hands it out in 5 ms chunks that fit one UDP packet.
    private func handleAudio(_ sb: CMSampleBuffer) {
        guard let onAudio = onAudio,
              let fmt = CMSampleBufferGetFormatDescription(sb),
              let asbdPtr = CMAudioFormatDescriptionGetStreamBasicDescription(fmt) else { return }
        let asbd = asbdPtr.pointee
        let frames = CMSampleBufferGetNumSamples(sb)
        let srcCh = Int(asbd.mChannelsPerFrame)
        guard frames > 0, srcCh > 0 else { return }

        var needed = 0
        CMSampleBufferGetAudioBufferListWithRetainedBlockBuffer(
            sb, bufferListSizeNeededOut: &needed, bufferListOut: nil, bufferListSize: 0,
            blockBufferAllocator: nil, blockBufferMemoryAllocator: nil, flags: 0, blockBufferOut: nil)
        guard needed > 0 else { return }
        let raw = UnsafeMutableRawPointer.allocate(byteCount: needed, alignment: 16)
        defer { raw.deallocate() }
        let ablPtr = raw.bindMemory(to: AudioBufferList.self, capacity: 1)
        var block: CMBlockBuffer?
        let st = CMSampleBufferGetAudioBufferListWithRetainedBlockBuffer(
            sb, bufferListSizeNeededOut: nil, bufferListOut: ablPtr, bufferListSize: needed,
            blockBufferAllocator: nil, blockBufferMemoryAllocator: nil,
            flags: kCMSampleBufferFlag_AudioBufferList_Assure16ByteAlignment, blockBufferOut: &block)
        guard st == noErr else { return }
        let abl = UnsafeMutableAudioBufferListPointer(ablPtr)

        let isFloat = asbd.mFormatFlags & kAudioFormatFlagIsFloat != 0
        let planar = asbd.mFormatFlags & kAudioFormatFlagIsNonInterleaved != 0
        let outCh = min(2, srcCh)
        func sample(_ frame: Int, _ ch: Int) -> Int16 {
            let bufIdx = planar ? ch : 0
            guard bufIdx < abl.count, let data = abl[bufIdx].mData else { return 0 }
            let idx = planar ? frame : frame * srcCh + ch
            if isFloat {
                let v = data.assumingMemoryBound(to: Float32.self)[idx]
                return Int16(max(-1, min(1, v)) * 32767)
            }
            return data.assumingMemoryBound(to: Int16.self)[idx]
        }

        var t = UInt64(max(0, CMTimeGetSeconds(CMSampleBufferGetPresentationTimeStamp(sb))) * 1_000_000)
        let rate = Int(asbd.mSampleRate)
        var start = 0
        while start < frames {
            let n = min(P.audioChunkFrames, frames - start)
            var pcm = [Int16](repeating: 0, count: n * outCh)
            for f in 0..<n {
                for c in 0..<outCh { pcm[f * outCh + c] = sample(start + f, c) }
            }
            onAudio(pcm, outCh, rate, t)
            t += UInt64(n) * 1_000_000 / UInt64(max(rate, 1))
            start += n
        }
    }

    // MARK: SCStreamDelegate

    func stream(_ stream: SCStream, didStopWithError error: Error) {
        let code = (error as NSError).code
        lock.lock()
        guard self.stream === stream else {
            lock.unlock()
            return
        }
        self.stream = nil
        lastPixelBuffer = nil
        skipped = nil
        lastFrameArrivalUs = 0
        let epoch = sessionEpoch
        lock.unlock()
        if code == SCStreamError.Code.userStopped.rawValue {
            log("capture stopped from the screen-sharing menu (\(error.localizedDescription))")
            onStoppedByUser?()
            return
        }
        log("capture stopped: \(error.localizedDescription) (\(code)); starting again once the display is back")
        let since = Clock.nowUs()
        configQueue.asyncAfter(deadline: .now() + 1) { [weak self] in
            self?.restart(epoch: epoch, since: since, attempt: 1)
        }
    }

    /// On `configQueue`, once a second until the display is back (or the session ends): a new
    /// stream with the current configuration (size and frame rate may have changed meanwhile).
    private func restart(epoch: UInt64, since: UInt64, attempt: Int) {
        lock.lock()
        let wanted = sessionEpoch == epoch && stream == nil
        let id = displayID
        let fps = activeFps
        lock.unlock()
        guard wanted, let cfg = streamConfig else { return }
        func again() {
            configQueue.asyncAfter(deadline: .now() + 1) { [weak self] in
                self?.restart(epoch: epoch, since: since, attempt: attempt + 1)
            }
        }
        guard let content = try? Self.shareableContent(),
              let display = content.displays.first(where: { $0.displayID == id }) else {
            if attempt == 1 || attempt % 60 == 0 { log("capture: waiting for display \(id) to come back") }
            again()
            return
        }
        let hz = displayRefreshRate(id)
        let fractional = Self.needsFractionalPacing(targetFps: fps, displayHz: hz)
        cfg.minimumFrameInterval = fractional ? .zero : CMTime(value: 1, timescale: CMTimeScale(fps))
        let s = SCStream(filter: makeFilter(display: display, content: content).0, configuration: cfg, delegate: self)
        do {
            try s.addStreamOutput(self, type: .screen, sampleHandlerQueue: queue)
            if cfg.capturesAudio { try s.addStreamOutput(self, type: .audio, sampleHandlerQueue: audioQueue) }
        } catch {
            log("capture: restart failed: \(error.localizedDescription)")
            again()
            return
        }
        let sem = DispatchSemaphore(value: 0)
        var startError: Error?
        s.startCapture { err in
            startError = err
            sem.signal()
        }
        if sem.wait(timeout: .now() + 10) == .timedOut || startError != nil {
            if attempt == 1 || attempt % 60 == 0 {
                log("capture: restart failed: \(startError?.localizedDescription ?? "timed out")")
            }
            s.stopCapture { _ in }
            again()
            return
        }
        lock.lock()
        guard sessionEpoch == epoch, stream == nil else {
            lock.unlock()
            s.stopCapture { _ in }
            return
        }
        stream = s
        displayHz = hz
        pacingIntervalUs = fractional ? 1_000_000 / UInt64(fps) : 0
        paceLastUs = 0
        lastPixelBuffer = nil
        skipped = nil
        lastFrameArrivalUs = 0
        lock.unlock()
        let secs = Double(Clock.nowUs() &- since) / 1e6
        log(String(format: "capture: running again after %.1f s (%dx%d @%dfps)", secs, cfg.width, cfg.height, fps))
        onResumed?()
    }
}

/// Native pixel size of a display (backing store, e.g. 3840x2160 for 4K HiDPI).
func displayPixelSize(_ id: CGDirectDisplayID) -> (Int, Int) {
    if let mode = CGDisplayCopyDisplayMode(id) {
        return (mode.pixelWidth, mode.pixelHeight)
    }
    // Our virtual display: this process may not see its mode (VirtualScreen.configure).
    if let s = VirtualScreen.spec(of: id) {
        return (s.pixelWidth, s.pixelHeight)
    }
    return (Int(CGDisplayPixelsWide(id)), Int(CGDisplayPixelsHigh(id)))
}

/// Nominal refresh rate of a display in Hz (fallback 60 if unreported).
func displayRefreshRate(_ id: CGDirectDisplayID) -> Int {
    if let mode = CGDisplayCopyDisplayMode(id), mode.refreshRate > 1.0 {
        return Int(mode.refreshRate.rounded())
    }
    return VirtualScreen.spec(of: id)?.hz ?? 60
}
