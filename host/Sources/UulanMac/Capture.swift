import CoreGraphics
import CoreMedia
import CoreVideo
import Foundation
import ScreenCaptureKit
import UulanAppleCore

/// Both capture paths deliver IOSurface-backed pixel buffers directly to VideoToolbox.
/// Source changes run on configQueue. The capture and audio queues only accept callbacks
/// from the current pair, including during privacy changes and display reconnects.
final class ScreenCapture: NSObject, SCStreamOutput, SCStreamDelegate {
    typealias FrameHandler = (_ buffer: CVPixelBuffer, _ pts: CMTime, _ captureUs: UInt64) -> Void
    /// Interleaved s16 chunks of at most `P.audioChunkFrames` frames.
    typealias AudioHandler = (_ pcm: [Int16], _ channels: Int, _ sampleRate: Int, _ captureUs: UInt64) -> Void
    var onAudio: AudioHandler?
    private let audioQueue = DispatchQueue(label: "uulan.audio", qos: .userInteractive)

    // With a display stream, SCStream carries only audio (or is nil). streamConfig
    // always describes the full video, including for resize and fallback.
    private var displayStream: DisplayStream?
    private var stream: SCStream?
    private var stopAudioTap: (() -> Void)?
    private var preferDisplayStream = false
    private var filterRevision: UInt64 = 0
    /// To be told whether the windows of the newest `setExcludedWindows` are left out.
    private var filterDone: [(Bool) -> Void] = []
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
    /// When > 0, frames are paced here to this interval (source at the display's rate) to avoid the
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
    /// Windows left out of the picture (the privacy screen). On configQueue.
    private var excludedIDs: [CGWindowID] = []
    /// Between `pause` and `resume`: nothing is captured, and the display may be gone. On configQueue.
    private var paused = false
    /// Active pixel format of the stream (420v, 444v, or 32BGRA fallback).
    private(set) var pixelFormat: OSType = kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange

    /// Capture started again after the stream had stopped (the encoder should send a keyframe).
    var onResumed: (() -> Void)?
    /// The stream was stopped from the system's screen-sharing menu: don't start it again.
    var onStoppedByUser: (() -> Void)?

    struct IntervalStats {
        let frames: Int
        /// How often the screen changed (nil: the capture can't tell).
        let desktop: Int?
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

    /// How SCK is asked for `targetFps`. Above half the display's rate: every refresh. A minimum
    /// interval there falls between 1 and 2 vblanks (1/90 or 1/100 collapse to 72 fps at 144 Hz);
    /// even the refresh interval itself loses one refresh in eight and hands each picture over
    /// 3 ms later (1/144 at 144 Hz, macOS 27).
    private static func frameInterval(targetFps: Int, displayHz: Int) -> CMTime {
        displayHz > 0 && targetFps > displayHz / 2 ? .zero : CMTime(value: 1, timescale: CMTimeScale(targetFps))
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
            throw HostError.capture("SCShareableContent failed: \(failure?.localizedDescription ?? "?") (grant uulan Screen Recording permission)")
        }
        return result
    }

    /// The cover stays transparent until every window is excluded. A whole-display
    /// stream cannot exclude windows, so switch sources before acknowledging the cover.
    /// Before `start`: for that. The next call takes over from one that is still at it: both are
    /// `done` when that is.
    func setExcludedWindows(_ ids: [CGWindowID], done: @escaping (Bool) -> Void) {
        configQueue.async {
            self.filterRevision &+= 1
            self.filterDone.append(done)
            self.setFilter(ids, revision: self.filterRevision, attempt: 1)
        }
    }

    private func setFilter(_ ids: [CGWindowID], revision: UInt64, attempt: Int) {
        guard revision == filterRevision else { return }
        let done = { [self] (ok: Bool) in
            let all = filterDone
            filterDone = []
            for d in all { d(ok) }
        }
        if paused || displayID == 0 {
            excludedIDs = ids   // `resume`, or `start`, leaves them out
            return done(true)
        }
        guard let cfg = streamConfig else { return done(false) }
        if ids == excludedIDs { return done(true) }
        let content = try? Self.shareableContent()
        let windows = content?.windows.filter { ids.contains($0.windowID) } ?? []
        if let display = content?.displays.first(where: { $0.displayID == displayID }), windows.count == ids.count {
            let old = excludedIDs
            excludedIDs = ids
            do {
                stopSources()
                try startSources(display: display, windows: windows, cfg: cfg)
                onResumed?()
                return done(true)
            } catch {
                log("capture: filter change failed: \(error)")
                excludedIDs = old
                scheduleRestart()
            }
        }
        if ids.isEmpty {
            excludedIDs = []
            return done(false)
        }
        // A window just ordered in takes a moment to be listed, a display that changes may be gone from
        // the list for one, or not to be captured.
        guard attempt < 50 else { return done(false) }
        configQueue.asyncAfter(deadline: .now() + 0.1) {
            self.setFilter(ids, revision: revision, attempt: attempt + 1)
        }
    }

    static func shareableDisplays() throws -> [SCDisplay] {
        try shareableContent().displays
    }

    /// The matrix captures in `format` are made with, to be asked for by name. macOS (27.3) listens for
    /// 4:2:0 only: 444v is always BT.601. What is sent is BT.709: region updates convert it as they pack
    /// it (uulan_hs_region_pack), for whole 4:4:4 pictures VideoToolbox does (VTSession.encode).
    static func matrix(of format: OSType) -> CFString {
        format == kCVPixelFormatType_444YpCbCr8BiPlanarVideoRange
            ? kCVImageBufferYCbCrMatrix_ITU_R_601_4 : kCVImageBufferYCbCrMatrix_ITU_R_709_2
    }

    /// Of `content`, the windows left out. Nil while they are not all listed (one just put up may take
    /// a moment).
    private func excludedWindows(in content: SCShareableContent) -> [SCWindow]? {
        let windows = content.windows.filter { excludedIDs.contains($0.windowID) }
        return windows.count == excludedIDs.count ? windows : nil
    }

    func start(display: SCDisplay, width: Int, height: Int, fps: Int, showCursor: Bool, audio: Bool = false, chroma444: Bool = false) throws {
        let deadline = Date().addingTimeInterval(5)
        while try !configQueue.sync(execute: { () -> Bool in
            // (A cover is up already. In between, its windows for a new layout can be announced.)
            guard let windows = excludedIDs.isEmpty ? [] : excludedWindows(in: try Self.shareableContent()) else { return false }
            displayID = display.displayID
            activeFps = max(10, fps)
            let hz = displayRefreshRate(displayID)
            preferDisplayStream = hz > 60 && activeFps > 60 &&
                ProcessInfo.processInfo.environment["UULAN_CAPTURE"] != "sck"
            func configuration(_ format: OSType) -> SCStreamConfiguration {
                let cfg = SCStreamConfiguration()
                cfg.width = width
                cfg.height = height
                cfg.pixelFormat = format
                if format != kCVPixelFormatType_32BGRA {
                    cfg.colorMatrix = Self.matrix(of: format)
                }
                cfg.colorSpaceName = CGColorSpace.sRGB
                cfg.showsCursor = showCursor
                cfg.queueDepth = 7
                if audio { Self.configureAudio(cfg) }
                return cfg
            }
            var cfg = configuration(chroma444 ? kCVPixelFormatType_444YpCbCr8BiPlanarVideoRange
                                              : kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange)
            do {
                try startSources(display: display, windows: windows, cfg: cfg)
            } catch where chroma444 {
                log("capture: 444v failed (\(error)), falling back to 32BGRA")
                cfg = configuration(kCVPixelFormatType_32BGRA)
                try startSources(display: display, windows: windows, cfg: cfg)
            }
            pixelFormat = cfg.pixelFormat
            streamConfig = cfg
            return true
        }) {
            guard Date() < deadline else { throw HostError.capture("the privacy windows are not listed") }
            Thread.sleep(forTimeInterval: 0.1)
        }
    }

    /// Stops capturing until `resume`: the display is about to go (one that vanishes under the
    /// capture looks like the user ending the sharing).
    func pause() {
        configQueue.sync {
            paused = true
            stopSources()
        }
    }

    var isPaused: Bool { configQueue.sync { paused } }

    /// Captures `display` from now on, at a new size. Waits for it and for the windows left out to
    /// be listed, up to 5 s. Still paused when it throws.
    func resume(on display: CGDirectDisplayID, width: Int, height: Int, fps: Int) throws {
        let deadline = Date().addingTimeInterval(5)
        var failure: Error = HostError.capture("display \(display) (or the privacy windows on it) not listed")
        while true {
            // (In between, new privacy windows for the new display can be announced.)
            let started = try configQueue.sync { () -> Bool in
                guard let cfg = streamConfig else { throw HostError.capture("stopped meanwhile") }
                guard let content = try? Self.shareableContent(),
                      let found = content.displays.first(where: { $0.displayID == display }),
                      let windows = excludedWindows(in: content) else { return false }
                displayID = display
                activeFps = max(10, fps)
                preferDisplayStream = displayRefreshRate(display) > 60 && activeFps > 60 &&
                    ProcessInfo.processInfo.environment["UULAN_CAPTURE"] != "sck"
                cfg.width = width
                cfg.height = height
                // Right after a change of the arrangement this can fail for a moment.
                do { try startSources(display: found, windows: windows, cfg: cfg) }
                catch { failure = error; return false }
                paused = false
                return true
            }
            if started { return }
            guard Date() < deadline else { throw failure }
            Thread.sleep(forTimeInterval: 0.1)
        }
    }

    private static func configureAudio(_ cfg: SCStreamConfiguration) {
        cfg.capturesAudio = true
        cfg.sampleRate = P.audioRate
        cfg.channelCount = 2
        cfg.excludesCurrentProcessAudio = true
    }

    /// An audio output alone still makes WindowServer render the configured display.
    /// Keep that work to one 2x2 frame a second, independent of the video rate.
    private static func audioOnlyConfig() -> SCStreamConfiguration {
        let cfg = SCStreamConfiguration()
        configureAudio(cfg)
        cfg.width = 2
        cfg.height = 2
        cfg.minimumFrameInterval = CMTime(value: 1, timescale: 1)
        cfg.queueDepth = 3
        cfg.showsCursor = false
        return cfg
    }

    /// Called with no active sources, on configQueue.
    private func startSources(display: SCDisplay, windows: [SCWindow], cfg: SCStreamConfiguration) throws {
        let hz = displayRefreshRate(displayID)
        cfg.minimumFrameInterval = Self.frameInterval(targetFps: activeFps, displayHz: hz)
        let filter = SCContentFilter(display: display, excludingWindows: windows)
        if preferDisplayStream && excludedIDs.isEmpty {
            do {
                let epoch = sessionEpoch
                guard let source = DisplayStream(display: displayID, width: cfg.width, height: cfg.height,
                                                 format: cfg.pixelFormat, cursor: cfg.showsCursor, queue: queue, frame: { [weak self] pb, time in
                    self?.displayFrame(pb, time: time, epoch: epoch)
                }, interrupted: { [weak self] reason in
                    self?.configQueue.async { [weak self] in self?.displayInterrupted(epoch: epoch, reason: reason) }
                }) else { throw HostError.capture("CGDisplayStream unavailable") }
                try activate(source, filter: filter, cfg: cfg, hz: hz)
                configQueue.asyncAfter(deadline: .now() + 1) { [weak self] in
                    self?.checkFirstFrame(epoch: epoch)
                }
                return
            } catch {
                log("capture: \(error), falling back to ScreenCaptureKit")
                preferDisplayStream = false
            }
        }
        try activate(nil, filter: filter, cfg: cfg, hz: hz)
    }

    /// AudioDeviceCreateIOProcIDWithBlock can wait for the first system audio permission
    /// prompt indefinitely. Neither the viewer handshake nor disconnect can wait for it.
    private static let tapSetup = DispatchQueue(label: "uulan.audio.setup", qos: .userInitiated)

    private func isCurrent(_ epoch: UInt64) -> Bool {
        lock.lock(); defer { lock.unlock() }
        return sessionEpoch == epoch
    }

    private func startSound(filter: SCContentFilter) {
        let epoch = sessionEpoch
        guard #available(macOS 14.2, *), let onAudio,
              ProcessInfo.processInfo.environment["UULAN_AUDIO"] != "sck" else {
            startSoundFallback(filter: filter)
            return
        }
        let current = { [weak self] in self?.isCurrent(epoch) == true }
        Self.tapSetup.async { [weak self, audioQueue, configQueue] in
            guard current() else { return }
            let tap = SystemAudioTap()
            do {
                try tap.start(queue: audioQueue, current: current) { pcm, channels, rate, time in
                    if current() { onAudio(pcm, channels, rate, time) }
                }
                configQueue.async { [weak self] in
                    guard let self, current() else { return } // released tap tears itself down
                    self.stopAudioTap = { tap.stop() }
                    log("capture: system sound via Core Audio")
                }
            } catch {
                configQueue.async { [weak self] in
                    guard let self, current() else { return }
                    log("capture: \(error), using ScreenCaptureKit for sound")
                    self.startSoundFallback(filter: filter)
                }
            }
        }
    }

    private func startSoundFallback(filter: SCContentFilter) {
        let s = SCStream(filter: filter, configuration: Self.audioOnlyConfig(), delegate: self)
        do {
            try s.addStreamOutput(self, type: .audio, sampleHandlerQueue: audioQueue)
            lock.lock()
            stream = s
            lock.unlock()
            try startStream(s)
            log("capture: system sound via ScreenCaptureKit")
        } catch {
            log("capture: audio-only stream failed (\(error)), switching to ScreenCaptureKit")
            preferDisplayStream = false
            stopSources()
            restart(attempt: 1)
        }
    }

    private func startStream(_ s: SCStream) throws {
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
            throw HostError.capture("startCapture failed: \(e.localizedDescription) (grant uulan Screen Recording permission)")
        }
    }

    private func activate(_ source: DisplayStream?, filter: SCContentFilter, cfg: SCStreamConfiguration, hz: Int) throws {
        var s: SCStream?
        if source == nil {
            let sc = SCStream(filter: filter, configuration: cfg, delegate: self)
            try sc.addStreamOutput(self, type: .screen, sampleHandlerQueue: queue)
            if cfg.capturesAudio { try sc.addStreamOutput(self, type: .audio, sampleHandlerQueue: audioQueue) }
            s = sc
        }
        let pace = source == nil ? Self.needsFractionalPacing(targetFps: activeFps, displayHz: hz) : activeFps < hz
        lock.lock()
        displayHz = hz
        pacingIntervalUs = pace ? 1_000_000 / UInt64(activeFps) : 0
        paceLastUs = 0
        stream = s
        displayStream = source
        lock.unlock()

        if let source {
            guard source.start() else {
                stopSources()
                throw HostError.capture("CGDisplayStream start failed")
            }
            if cfg.capturesAudio {
                let epoch = sessionEpoch
                configQueue.async { [weak self] in
                    guard let self, self.sessionEpoch == epoch else { return }
                    self.startSound(filter: filter)
                }
            }
        } else if let s {
            do { try startStream(s) }
            catch { stopSources(); throw error }
        }
        let format = cfg.pixelFormat == kCVPixelFormatType_444YpCbCr8BiPlanarVideoRange
            ? "444v" : (cfg.pixelFormat == kCVPixelFormatType_32BGRA ? "BGRA" : "420v")
        let backend = source.map { $0.usesRGB10 ? "CGDisplayStream (RGB10)" : "CGDisplayStream" } ?? "ScreenCaptureKit"
        log("capture: display \(displayID) (\(hz)Hz) -> \(cfg.width)x\(cfg.height) @\(activeFps)fps \(format) " +
            "via \(backend), pacing=\(pace ? "fractional" : "source"), cursor in video=\(cfg.showsCursor), audio=\(cfg.capturesAudio)")
    }

    /// Pace whole-display capture locally. Only reconfigure a video SCStream, never the
    /// lightweight stream used solely for sound.
    func updateFps(_ fps: Int) {
        let clamped = max(10, fps)
        configQueue.async { [weak self] in
            guard let self = self else { return }
            self.lock.lock()
            let s = self.stream
            let hz = self.displayHz
            if self.displayStream != nil {
                // CoreGraphics has no live rate change. Pace down locally, even below half-rate.
                if self.activeFps != clamped {
                    self.activeFps = clamped
                    self.pacingIntervalUs = clamped < hz ? 1_000_000 / UInt64(clamped) : 0
                    self.paceLastUs = 0
                }
                self.lock.unlock()
                return
            }
            let useFractional = Self.needsFractionalPacing(targetFps: clamped, displayHz: hz)
            let desiredPacing: UInt64 = useFractional ? (1_000_000 / UInt64(clamped)) : 0
            let already = self.activeFps == clamped && self.pacingIntervalUs == desiredPacing
            self.activeFps = clamped
            let newInterval = Self.frameInterval(targetFps: clamped, displayHz: hz)
            // Stepping between rates above half the display's (e.g. 100 <-> 144 fps on 144 Hz) keeps
            // SCK at .zero with zero hitch: only the pacing here changes.
            let same = self.streamConfig.map { CMTimeCompare($0.minimumFrameInterval, newInterval) == 0 } ?? false
            if useFractional || same {
                self.pacingIntervalUs = desiredPacing
                self.paceLastUs = 0
            }
            self.lock.unlock()
            guard let s = s, let cfg = self.streamConfig, !already, !same else { return }
            cfg.minimumFrameInterval = newInterval
            s.updateConfiguration(cfg) { [weak self] err in
                guard let self = self else { return }
                self.lock.lock()
                if self.stream === s && self.activeFps == clamped {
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
            guard let cfg = self.streamConfig, cfg.width != width || cfg.height != height else { return }
            self.lock.lock()
            let s = self.stream
            self.lastPixelBuffer = nil   // old size; never re-emit it to the new encoder
            self.skipped = nil
            self.lock.unlock()
            cfg.width = width
            cfg.height = height
            if self.displayStream != nil {
                // CGDisplayStream's dimensions are fixed for its lifetime.
                self.stopSources()
                self.restart(attempt: 1)
                return
            }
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
        guard lastFrameArrivalUs > 0, !reemitScheduled else {
            lock.unlock()
            return
        }
        let epoch = sessionEpoch
        let delay = Clock.nowUs() &- lastFrameArrivalUs >= idleThresholdUs ? 0 : 35
        reemitScheduled = true
        lock.unlock()
        queue.asyncAfter(deadline: .now() + .milliseconds(delay)) { [weak self] in
            self?.runDelayedReemit(epoch: epoch, idleThresholdUs: idleThresholdUs)
        }
    }

    private func runDelayedReemit(epoch: UInt64, idleThresholdUs: UInt64) {
        lock.lock()
        guard sessionEpoch == epoch else { lock.unlock(); return }
        reemitScheduled = false
        let now = Clock.nowUs()
        guard let pb = lastPixelBuffer, now >= lastFrameArrivalUs, now - lastFrameArrivalUs >= idleThresholdUs else {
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
        configQueue.sync {
            streamConfig = nil
            stopSources()
        }
    }

    /// Invalidate queued work before asking either source to stop. Keep PTS monotonic
    /// across switches: a fresh stream can timestamp its first frame before the last IDR.
    private func stopSources() {
        lock.lock()
        sessionEpoch &+= 1
        let s = stream, source = displayStream
        stream = nil
        displayStream = nil
        lastPixelBuffer = nil
        skipped = nil
        lastFrameArrivalUs = 0
        reemitScheduled = false
        lock.unlock()
        source?.stop()
        stopAudioTap?()
        stopAudioTap = nil
        guard let s else { return }
        let sem = DispatchSemaphore(value: 0)
        s.stopCapture { _ in sem.signal() }
        _ = sem.wait(timeout: .now() + 2)
    }

    func takeIntervalStats() -> IntervalStats {
        lock.lock()
        let s = delaySampler.take()
        let source = displayStream
        lock.unlock()
        return IntervalStats(frames: s.count, desktop: source?.takeChanges(), delaySumUs: s.sumUs, delayAvgUs: s.avgUs, delayP95Us: s.p95Us, delayMaxUs: s.maxUs)
    }

    // MARK: SCStreamOutput

    func stream(_ stream: SCStream, didOutputSampleBuffer sb: CMSampleBuffer, of type: SCStreamOutputType) {
        guard CMSampleBufferIsValid(sb) else { return }
        if type == .audio {
            lock.lock()
            let current = self.stream === stream
            lock.unlock()
            if current { handleAudio(sb) }
            return
        }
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
        guard self.stream === stream, displayStream == nil else { lock.unlock(); return }
        paceLocked(pb, pts: pts, captureUs: captureUs, arrivalUs: arrivalUs)
    }

    private func displayFrame(_ pb: CVPixelBuffer, time: UInt64, epoch: UInt64) {
        let arrivalUs = Clock.nowUs()
        let displayUs = time == 0 ? arrivalUs : Clock.machToUs(time)
        let pts = CMTime(value: CMTimeValue(displayUs), timescale: 1_000_000)
        lock.lock()
        guard sessionEpoch == epoch, displayStream != nil else { lock.unlock(); return }
        paceLocked(pb, pts: pts, captureUs: min(arrivalUs, displayUs), arrivalUs: arrivalUs)
    }

    private func paceLocked(_ pb: CVPixelBuffer, pts: CMTime, captureUs: UInt64, arrivalUs: UInt64) {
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
                // Flush a final change on a still desktop. At low targets (e.g. minimized)
                // wait for the next token too, or sparse updates would all get through.
                skipped = (pb, pts, captureUs)
                skips &+= 1
                let n = skips
                let wait = max(1_500_000 / max(displayHz, 1), Int((1 - paceTokens) * interval))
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
        let now = Clock.nowUs()
        if pacingIntervalUs > 0 && paceLastUs != 0 {
            let refill = Double(now &- paceLastUs) / Double(pacingIntervalUs)
            paceTokens = max(0, min(2, paceTokens + refill) - 1)
            paceLastUs = now
        }
        deliverLocked(pb, pts: pts, captureUs: captureUs, arrivalUs: now)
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

    // MARK: source recovery (configQueue)

    private func checkFirstFrame(epoch: UInt64) {
        guard sessionEpoch == epoch, displayStream != nil else { return }
        lock.lock()
        let missing = lastFrameArrivalUs == 0
        lock.unlock()
        guard missing else { return }
        fallbackFromDisplayStream()
    }

    private func fallbackFromDisplayStream() {
        log("capture: no usable CGDisplayStream frame, falling back to ScreenCaptureKit")
        preferDisplayStream = false
        stopSources()
        restart(attempt: 1)
    }

    private func displayInterrupted(epoch: UInt64, reason: DisplayStream.Interruption) {
        guard sessionEpoch == epoch, displayStream != nil else { return }
        if reason == .conversionFailed {
            fallbackFromDisplayStream()
            return
        }
        // There is no error code. Never re-open a stream stopped on an active
        // display: the user may have ended sharing in the system menu.
        let offline = CGDisplayIsOnline(displayID) == 0 || CGDisplayIsActive(displayID) == 0 || CGDisplayIsAsleep(displayID) != 0
        // A blank frame alone need not mean a disconnect (e.g. a transient blank).
        if reason == .stopped || offline { sourcesEnded(userStopped: !offline) }
    }

    func stream(_ stream: SCStream, didStopWithError error: Error) {
        configQueue.async { [weak self] in
            guard let self, self.stream === stream else { return }
            log("capture: ScreenCaptureKit stopped: \(error.localizedDescription)")
            if self.displayStream != nil { self.preferDisplayStream = false }
            self.lock.lock()
            self.stream = nil // already stopped
            self.lock.unlock()
            self.sourcesEnded(userStopped: (error as NSError).code == SCStreamError.Code.userStopped.rawValue)
        }
    }

    private func sourcesEnded(userStopped: Bool) {
        stopSources()
        if userStopped {
            streamConfig = nil
            log("capture: screen sharing ended")
            onStoppedByUser?()
        } else {
            scheduleRestart()
        }
    }

    private func scheduleRestart(attempt: Int = 1) {
        let epoch = sessionEpoch
        configQueue.asyncAfter(deadline: .now() + 1) { [weak self] in
            guard let self, self.sessionEpoch == epoch else { return }
            self.restart(attempt: attempt)
        }
    }

    /// Wait for the same display and all required exclusions. Size and rate may have
    /// changed in the meantime. A stopped session cancels pending retries.
    private func restart(attempt: Int) {
        guard let cfg = streamConfig, !paused, stream == nil, displayStream == nil else { return }
        do {
            let content = try Self.shareableContent()
            let windows = content.windows.filter { excludedIDs.contains($0.windowID) }
            guard let display = content.displays.first(where: { $0.displayID == displayID }),
                  windows.count == excludedIDs.count else {
                throw HostError.capture("waiting for display \(displayID) and its privacy windows")
            }
            try startSources(display: display, windows: windows, cfg: cfg)
            onResumed?()
        } catch {
            if attempt == 1 || attempt % 60 == 0 { log("capture: restart failed: \(error)") }
            scheduleRestart(attempt: attempt + 1)
        }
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
