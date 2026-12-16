import CoreMedia
import CoreVideo
import CUulan
import Foundation
import UulanAppleCore
import VideoToolbox

/// HEVC region updates (crates/core/src/regions.rs): the engine (uulan_hs_region_*) decides
/// what each capture becomes (nothing, moved blocks, a few blocks inline, the changed blocks
/// packed into a small atlas picture, or the whole capture) and when an encoder must start with an
/// IDR. This keeps the capture sent last and the VideoToolbox encoders, the full-size one and up
/// to three atlas sizes, and does as told, a capture at a time on its own thread.
///
/// Whole captures (plain video, when region updates would cost more) are pipelined as
/// VideoEncoder does: up to two in flight, the second handed over just before the first is done,
/// finished in the encoder's output callback. Anything else waits for them (the engine says so).
///
/// Blocks the viewer got blurred (an atlas picture's QP, a masked picture's rate control) are sent
/// again sharp once they stop changing: on the engine's timer (uulan_hs_region_refine_due), from
/// the capture sent last, the screen may be still (no captures come then).
final class RegionEncoder: FrameEncoder {
    let width: Int
    let height: Int
    let chroma444 = false
    var sendBacklogUs: (() -> UInt64)?

    private let id: UInt64
    /// Swift's clock to the engine's.
    private let engineUs: (UInt64) -> UInt64

    private let lock = NSLock()
    private var pending: (CVPixelBuffer, CMTime, UInt64, UInt64)?   // (pb, pts, captureUs, enqueuedUs)
    private var forceKey = true
    private var fps: Int
    private var kbps: Int
    private var running = true
    private var invalidated = false
    private var wakePending = false
    private var nextFrameId: UInt32
    private let wake = DispatchSemaphore(value: 0)
    private let stoppedSem = DispatchSemaphore(value: 0)

    // The full-size encoder's pictures in flight and its pace (lock), as VideoEncoder's.
    private var inFlight = 0
    private var lastSubmitUs: UInt64 = 0
    private var lastDoneUs: UInt64 = 0
    private var svcEstUs: UInt64 = 0
    /// The full-size encoder failed in its callback: the encode thread opens a new one.
    private var fullBroken = false

    // Stats (lock).
    private var statEncoded = 0
    private var statDropped = 0
    private var statSuperseded = 0
    private var statKeyframes = 0
    private var encQueueSampler = StageSampler(capacity: 512)
    private var encodeSampler = StageSampler(capacity: 512)
    private var pipelineSampler = StageSampler(capacity: 512)

    // The encode thread's:
    private var full: Track?
    private var atlases: [UInt32: Track] = [:]
    private var pools: [UInt32: CVPixelBufferPool] = [:]
    /// The capture the viewer's canvas is at (the engine's base).
    private var previous: CVPixelBuffer?
    /// When to send blurred blocks again (Clock µs; 0: nothing blurred).
    private var refineAtUs: UInt64 = 0

    var nextId: UInt32 {
        lock.lock(); defer { lock.unlock() }
        return nextFrameId
    }

    init(id: UInt64, width: Int, height: Int, fps: Int, bitrateKbps: Int, firstFrameId: UInt32 = 1,
         engineUs: @escaping (UInt64) -> UInt64) throws {
        guard width > 0, height > 0, width <= 8192, height <= 8192, width % 2 == 0, height % 2 == 0 else {
            throw HostError.encoder("HEVC regions: unsupported size \(width)x\(height)")
        }
        self.id = id
        self.width = width
        self.height = height
        self.fps = fps
        self.kbps = bitrateKbps
        self.nextFrameId = max(1, firstFrameId)
        self.engineUs = engineUs
        // Fail now (the session falls back) rather than on the first picture.
        full = try Track(width: width, height: height, fps: fps, kbps: bitrateKbps, atlas: false)
        log("encoder: HEVC regions \(width)x\(height)@\(fps) \(bitrateKbps)kbps")
        let t = Thread { [weak self] in self?.run() }
        t.name = "uulan.regions"
        t.qualityOfService = .userInteractive
        t.start()
    }

    func submit(_ pixelBuffer: CVPixelBuffer, pts: CMTime, captureUs: UInt64) {
        guard CVPixelBufferGetWidth(pixelBuffer) == width, CVPixelBufferGetHeight(pixelBuffer) == height,
              CVPixelBufferGetPixelFormatType(pixelBuffer) == kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange else { return }
        let enqueuedUs = Clock.nowUs()
        lock.lock()
        guard running else { lock.unlock(); return }
        if pending != nil {
            statDropped += 1
            statSuperseded += 1
        }
        pending = (pixelBuffer, pts, captureUs, enqueuedUs)
        let signal = !wakePending
        wakePending = true
        lock.unlock()
        if signal { wake.signal() }
    }

    func updateRate(fps: Int?, bitrateKbps: Int?) {
        lock.lock()
        if let fps { self.fps = fps }
        if let bitrateKbps { kbps = bitrateKbps }
        lock.unlock()
    }

    func requestKeyframe() {
        lock.lock()
        forceKey = true
        lock.unlock()
    }

    func takeIntervalStats() -> VideoEncoder.IntervalStats {
        lock.lock()
        defer {
            statEncoded = 0; statDropped = 0; statSuperseded = 0; statKeyframes = 0
            lock.unlock()
        }
        return VideoEncoder.IntervalStats(
            encoded: statEncoded, dropped: statDropped, superseded: statSuperseded, keyframes: statKeyframes,
            encQueue: encQueueSampler.take(), encode: encodeSampler.take(), pipeline: pipelineSampler.take())
    }

    func invalidate() {
        lock.lock()
        if invalidated { lock.unlock(); return }
        invalidated = true
        running = false
        pending = nil
        let signal = !wakePending
        wakePending = true
        lock.unlock()
        if signal { wake.signal() }
        _ = stoppedSem.wait(timeout: .now() + 2)
    }

    // MARK: the encode thread

    private func run() {
        defer { stoppedSem.signal() }
        var timeoutUs = 0
        while true {
            if timeoutUs > 0 {
                _ = wake.wait(timeout: .now() + .microseconds(timeoutUs))
            } else {
                wake.wait()
            }
            timeoutUs = 0
            // A slow link: keep `pending` fresh and encode it once the backlog drains.
            let backlogged = (sendBacklogUs?() ?? 0) > VideoEncoder.backlogLimitUs
            lock.lock()
            wakePending = false
            guard running else { lock.unlock(); break }
            var job: (CVPixelBuffer, CMTime, UInt64, UInt64)?
            if backlogged && pending != nil {
                timeoutUs = 2_000
            } else if pending != nil && inFlight < 2 {
                // With a picture in flight, the next goes to the encoder just before that one is
                // done (until then a fresher capture may take its place).
                let lead = VideoEncoder.jitLeadUs
                var due: UInt64 = 0
                if inFlight == 1 && lead > 0 && svcEstUs > lead {
                    due = max(lastSubmitUs, lastDoneUs) &+ svcEstUs &- lead
                }
                let now = Clock.nowUs()
                if now >= due {
                    job = pending
                    pending = nil
                } else {
                    timeoutUs = Int(min(due - now, 50_000))
                }
            }
            let force = job != nil && forceKey
            if force { forceKey = false }
            let (fps, kbps) = (self.fps, self.kbps)
            lock.unlock()
            if let (pb, pts, cap, enq) = job {
                encode(pb, pts: pts, captureUs: cap, enqueuedUs: enq, force: force, fps: fps, kbps: kbps)
            }
            // Blurred blocks to send again, or that may be due later: the engine's timer.
            var now = Clock.nowUs()
            if refineAtUs != 0 && now >= refineAtUs && !backlogged {
                refineAtUs = 0
                if let pb = previous {
                    let pts = CMClockGetTime(CMClockGetHostTimeClock())
                    encode(pb, pts: pts, captureUs: now, enqueuedUs: now, force: false, fps: fps, kbps: kbps, refine: true)
                }
                now = Clock.nowUs()
            }
            if refineAtUs == 0 {
                let due = uulan_hs_region_refine_due(id)
                if due > 0 { refineAtUs = now + due }
            }
            if refineAtUs != 0 {
                let left = refineAtUs > now ? Int(min(refineAtUs - now, 1_000_000)) : 1_000
                timeoutUs = timeoutUs > 0 ? min(timeoutUs, left) : left
            }
        }
        full?.close()   // its last pictures come out first
        full = nil
        for t in atlases.values { t.close() }
        atlases.removeAll()
        pools.removeAll()
        previous = nil
    }

    /// `refine`: not a capture but the capture sent last (`pb`), for the blurred blocks to send
    /// again (uulan_hs_region_refine).
    private func encode(_ pb: CVPixelBuffer, pts: CMTime, captureUs: UInt64, enqueuedUs: UInt64, force: Bool, fps: Int, kbps: Int,
                        refine: Bool = false) {
        let startUs = Clock.nowUs()
        // ScreenCaptureKit hands the same buffer again when asked for a frame while idle.
        if pb === previous && !force && !refine { return }
        let prev = refine ? nil : previous
        // Locked when the engine asks for the pixels: that waits for the GPU to finish the
        // picture, and a whole capture goes to VideoToolbox as it is (it waits itself).
        var curLocked = false, prevLocked = false
        var cur = UulanNv12(), old = prev.map { _ in UulanNv12() }
        func lockPictures() -> Bool {
            curLocked = CVPixelBufferLockBaseAddress(pb, .readOnly) == kCVReturnSuccess
            guard curLocked else { return false }
            cur = Self.planes(pb)
            if let prev {
                prevLocked = CVPixelBufferLockBaseAddress(prev, .readOnly) == kCVReturnSuccess
                old = prevLocked ? Self.planes(prev) : nil
            }
            return true
        }
        func unlock() {
            if curLocked { CVPixelBufferUnlockBaseAddress(pb, .readOnly); curLocked = false }
            if prevLocked, let prev { CVPixelBufferUnlockBaseAddress(prev, .readOnly); prevLocked = false }
        }
        defer { unlock() }
        if refine && !lockPictures() { return }

        var plan = [UInt32](repeating: 0, count: 10)
        func ask(busy: Bool) -> UInt8 {
            let fid = nextId
            if refine {
                return withUnsafePointer(to: &cur) { c in
                    uulan_hs_region_refine(id, c, UInt16(width), UInt16(height), UInt32(kbps), fid, busy, &plan)
                }
            }
            return withUnsafePointer(to: &cur) { c in
                if var o = old {
                    return withUnsafePointer(to: &o) { p in
                        uulan_hs_region_plan(id, p, c, UInt16(width), UInt16(height), force, UInt32(kbps), engineUs(captureUs), fid, busy, &plan)
                    }
                }
                return uulan_hs_region_plan(id, nil, c, UInt16(width), UInt16(height), force, UInt32(kbps), engineUs(captureUs), fid, busy, &plan)
            }
        }
        /// A full-size encoder that failed in its callback is opened again (its pictures in
        /// flight come out, or fail, first).
        func mend() -> Bool {
            lock.lock()
            let broken = fullBroken
            fullBroken = false
            lock.unlock()
            if broken {
                full?.close()
                full = nil
            }
            return broken
        }
        lock.lock()
        var busy = inFlight > 0
        lock.unlock()
        busy = busy && !mend()
        var step = ask(busy: busy)
        if step == 3 {
            // Region updates are against the picture sent last: the ones in flight go out first.
            full?.drain()
            _ = mend()
            busy = false
            step = ask(busy: false)
        }
        if step == 4 {
            guard lockPictures() else { return }
            step = ask(busy: busy)
        }
        old = nil
        switch step {
        case 1:
            sent(pb, key: false, captureUs: captureUs, enqueuedUs: enqueuedUs, startUs: startUs, encodeUs: nil)
            return
        case 2:
            break
        default:
            return
        }

        // Atlas encoders the engine let go.
        for k in 0..<2 where plan[4 + 2 * k] != 0 {
            closeAtlas(plan[4 + 2 * k] << 16 | plan[5 + 2 * k])
        }
        var key = plan[3] != 0
        var rate = Int(plan[2])
        var picture = pb
        var qp = 0
        var track: Track?
        var atlasSize: UInt32 = 0
        if plan[0] != 0 {
            atlasSize = plan[0] << 16 | plan[1]
            if let t = atlasTrack(atlasSize, fps: fps, kbps: rate), let a = packAtlas(atlasSize, from: &cur) {
                qp = Int(plan[8])
                track = t
                picture = a
            } else {
                // The whole capture with the full-size encoder; the viewer pastes only the blocks.
                closeAtlas(atlasSize)
                atlasSize = 0
                var o = [UInt32](repeating: 0, count: 2)
                guard uulan_hs_region_unavailable(id, &o) else { return }
                key = o[0] != 0
                rate = Int(o[1])
            }
        }
        // VideoToolbox reads the pictures itself.
        unlock()
        if track == nil {
            if full == nil {
                full = try? Track(width: width, height: height, fps: fps, kbps: kbps, atlas: false)
            }
            track = full
        }
        guard let track else {
            uulan_hs_region_failed(id)
            return
        }
        let encStart = Clock.nowUs()
        if atlasSize == 0 {
            let submitted = submitFull(track, picture, pts: pts, key: key, fps: fps, kbps: rate, captureUs: captureUs,
                                       enqueuedUs: enqueuedUs, startUs: startUs, submitUs: encStart)
            if submitted && plan[9] != 0, let prev {
                estimate(prev, pb)
            }
            return
        }
        guard let au = track.encode(picture, pts: pts, key: key, fps: fps, kbps: rate, qp: qp) else {
            uulan_hs_region_failed(id)
            drop(track, atlasSize)
            return
        }
        // An atlas picture: nothing in flight, the frame id is the next.
        let doneUs = Clock.nowUs()
        let ok = au.bytes.withUnsafeBufferPointer { b in
            uulan_hs_region_finish(id, b.baseAddress, b.count, au.key, engineUs(captureUs), engineUs(doneUs), nextId)
        }
        guard ok else {
            log("HEVC regions: atlas encoder skipped an IDR, starting it over")
            drop(track, atlasSize)
            return
        }
        sent(pb, key: false, captureUs: captureUs, enqueuedUs: enqueuedUs, startUs: startUs, encodeUs: doneUs - encStart)
    }

    /// A plain picture is with the encoder: the engine compares it with the capture before it
    /// meanwhile, for what region updates would have sent.
    private func estimate(_ prev: CVPixelBuffer, _ cur: CVPixelBuffer) {
        guard CVPixelBufferLockBaseAddress(cur, .readOnly) == kCVReturnSuccess else { return }
        defer { CVPixelBufferUnlockBaseAddress(cur, .readOnly) }
        guard CVPixelBufferLockBaseAddress(prev, .readOnly) == kCVReturnSuccess else { return }
        defer { CVPixelBufferUnlockBaseAddress(prev, .readOnly) }
        var c = Self.planes(cur)
        var p = Self.planes(prev)
        uulan_hs_region_estimate(id, &p, &c, UInt16(width), UInt16(height))
    }

    /// The whole capture (plain, or masked) to the full-size encoder, finished in its callback:
    /// the next capture is planned against this one meanwhile. False: not taken.
    @discardableResult
    private func submitFull(_ track: Track, _ pb: CVPixelBuffer, pts: CMTime, key: Bool, fps: Int, kbps: Int,
                            captureUs: UInt64, enqueuedUs: UInt64, startUs: UInt64, submitUs: UInt64) -> Bool {
        previous = pb
        lock.lock()
        inFlight += 1
        lastSubmitUs = submitUs
        encQueueSampler.record(startUs > enqueuedUs ? startUs - enqueuedUs : 0)
        lock.unlock()
        let ok = track.submit(pb, pts: pts, key: key, fps: fps, kbps: kbps) { [weak self] au in
            self?.landed(au, captureUs: captureUs, submitUs: submitUs)
        }
        guard !ok else { return true }
        // Not taken: the pictures before it come out, then this one is the engine's oldest.
        track.drain()
        lock.lock()
        inFlight -= 1
        lock.unlock()
        uulan_hs_region_failed(id)
        drop(track, 0)
        previous = nil
        return false
    }

    /// A whole capture came out of the full-size encoder (VideoToolbox's thread, in order).
    private func landed(_ au: (bytes: [UInt8], key: Bool)?, captureUs: UInt64, submitUs: UInt64) {
        let doneUs = Clock.nowUs()
        lock.lock()
        // Engine time: from when it could start (submitted, or the one before done).
        let begin = max(submitUs, lastDoneUs)
        if let au, !au.key, doneUs > begin, doneUs - begin < 50_000 {
            svcEstUs = svcEstUs == 0 ? doneUs - begin : (svcEstUs * 4 + doneUs - begin) / 5
        }
        lastDoneUs = doneUs
        let fid = nextFrameId
        lock.unlock()
        var ok = false
        if let au {
            ok = au.bytes.withUnsafeBufferPointer { b in
                uulan_hs_region_finish(id, b.baseAddress, b.count, au.key, engineUs(captureUs), engineUs(doneUs), fid)
            }
            if !ok { log("HEVC regions: full-size encoder skipped an IDR, starting it over") }
        } else {
            uulan_hs_region_failed(id)
        }
        let now = Clock.nowUs()
        lock.lock()
        // Still in flight while it was finished: a capture planned meanwhile waited for it.
        inFlight -= 1
        if ok, let au {
            nextFrameId &+= 1
            statEncoded += 1
            if au.key { statKeyframes += 1 }
            encodeSampler.record(doneUs > submitUs ? doneUs - submitUs : 0)
            pipelineSampler.record(now > captureUs ? now - captureUs : 0)
        } else {
            fullBroken = true
        }
        let signal = running && pending != nil && !wakePending
        if signal { wakePending = true }
        lock.unlock()
        if signal { wake.signal() }
    }

    /// The packet went out: `pb` is the base now.
    private func sent(_ pb: CVPixelBuffer, key: Bool, captureUs: UInt64, enqueuedUs: UInt64, startUs: UInt64, encodeUs: UInt64?) {
        previous = pb
        let now = Clock.nowUs()
        lock.lock()
        nextFrameId &+= 1
        statEncoded += 1
        if key { statKeyframes += 1 }
        encQueueSampler.record(startUs > enqueuedUs ? startUs - enqueuedUs : 0)
        if let encodeUs { encodeSampler.record(encodeUs) }
        pipelineSampler.record(now > captureUs ? now - captureUs : 0)
        lock.unlock()
    }

    private func drop(_ track: Track, _ atlasSize: UInt32) {
        if atlasSize != 0 {
            closeAtlas(atlasSize)
        } else if track === full {
            full?.close()
            full = nil
        }
    }

    private static func planes(_ pb: CVPixelBuffer) -> UulanNv12 {
        UulanNv12(
            y: CVPixelBufferGetBaseAddressOfPlane(pb, 0)?.assumingMemoryBound(to: UInt8.self),
            y_stride: CVPixelBufferGetBytesPerRowOfPlane(pb, 0),
            uv: CVPixelBufferGetBaseAddressOfPlane(pb, 1)?.assumingMemoryBound(to: UInt8.self),
            uv_stride: CVPixelBufferGetBytesPerRowOfPlane(pb, 1))
    }

    // MARK: atlases

    private func atlasTrack(_ size: UInt32, fps: Int, kbps: Int) -> Track? {
        if let t = atlases[size] { return t }
        let (w, h) = (Int(size >> 16), Int(size & 0xFFFF))
        do {
            let t = try Track(width: w, height: h, fps: fps, kbps: kbps, atlas: true)
            atlases[size] = t
            return t
        } catch {
            log("HEVC regions: atlas \(w)x\(h) encoder unavailable (\(error)), whole captures for now")
            return nil
        }
    }

    private func closeAtlas(_ size: UInt32) {
        atlases.removeValue(forKey: size)?.close()
        pools[size] = nil
    }

    /// An atlas picture with the changed blocks of `cur`.
    private func packAtlas(_ size: UInt32, from cur: inout UulanNv12) -> CVPixelBuffer? {
        if pools[size] == nil {
            let attrs: [String: Any] = [
                kCVPixelBufferPixelFormatTypeKey as String: kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
                kCVPixelBufferWidthKey as String: Int(size >> 16),
                kCVPixelBufferHeightKey as String: Int(size & 0xFFFF),
                kCVPixelBufferIOSurfacePropertiesKey as String: [:] as [String: Any],
            ]
            var pool: CVPixelBufferPool?
            guard CVPixelBufferPoolCreate(nil, nil, attrs as CFDictionary, &pool) == kCVReturnSuccess else { return nil }
            pools[size] = pool
        }
        var buffer: CVPixelBuffer?
        guard let pool = pools[size], CVPixelBufferPoolCreatePixelBuffer(nil, pool, &buffer) == kCVReturnSuccess,
              let atlas = buffer, CVPixelBufferLockBaseAddress(atlas, []) == kCVReturnSuccess else { return nil }
        defer { CVPixelBufferUnlockBaseAddress(atlas, []) }
        var a = Self.planes(atlas)
        let ok = withUnsafePointer(to: &cur) { c in
            withUnsafePointer(to: &a) { uulan_hs_region_pack(id, c, UInt16(width), UInt16(height), $0) }
        }
        return ok ? atlas : nil
    }

    // MARK: one stream

    /// One HEVC 4:2:0 session encoding a picture at a time.
    private final class Track {
        private let session: VTCompressionSession
        private var fps: Int
        private var kbps: Int
        /// The encoder takes a QP per picture (low-latency rate control only).
        private let fixedQP: Bool

        /// `atlas`: low-latency rate control, so each picture can have the QP the engine asks for.
        init(width: Int, height: Int, fps: Int, kbps: Int, atlas: Bool) throws {
            let made = try VTSession.make(width: width, height: height, hevc: true, chroma444: false, fps: fps, kbps: kbps,
                                          lowLatency: atlas)
            session = made.session
            if atlas {
                // Each atlas picture refers to the one before only. Low-latency rate control
                // otherwise keeps 15 (a DPB of 16, two sub-layers): 20 decoder surfaces a size.
                let st = VTSessionSetProperty(session, key: kVTCompressionPropertyKey_ReferenceBufferCount, value: NSNumber(value: 1))
                if st != noErr { log("HEVC regions: \(width)x\(height) atlas encoder keeps its references (\(st))") }
            }
            var v: CFTypeRef?
            fixedQP = made.lowLatency
                && VTSessionCopyProperty(session, key: kVTCompressionPropertyKey_SupportsBaseFrameQP, allocator: nil, valueOut: &v) == noErr
                && (v as? Bool) == true
            if atlas && !fixedQP {
                log("HEVC regions: \(width)x\(height) atlas encoder takes no QP, its rate control instead")
            }
            self.fps = fps
            self.kbps = kbps
        }

        func encode(_ pb: CVPixelBuffer, pts: CMTime, key: Bool, fps: Int, kbps: Int, qp: Int) -> (bytes: [UInt8], key: Bool)? {
            VTSession.setRate(session, from: self.kbps, to: kbps)
            self.kbps = kbps
            if fps != self.fps {
                VTSession.setFps(session, fps)
                self.fps = fps
            }
            final class Box { var au: (bytes: [UInt8], key: Bool)? }
            let box = Box()
            var options: [String: Any] = [:]
            if key { options[kVTEncodeFrameOptionKey_ForceKeyFrame as String] = true }
            // Once given, every picture of the session needs it.
            if fixedQP && qp > 0 { options[kVTEncodeFrameOptionKey_BaseFrameQP as String] = qp }
            let props: CFDictionary? = options.isEmpty ? nil : options as CFDictionary
            let st = VTCompressionSessionEncodeFrame(
                session, imageBuffer: pb, presentationTimeStamp: pts, duration: .invalid,
                frameProperties: props, infoFlagsOut: nil
            ) { status, flags, sbuf in
                guard status == noErr, !flags.contains(.frameDropped), let sbuf else { return }
                box.au = VTSession.annexB(sbuf, hevc: true)
            }
            guard st == noErr else {
                log("HEVC regions: VTCompressionSessionEncodeFrame failed: \(st)")
                return nil
            }
            // The picture now, not after the next ones.
            VTCompressionSessionCompleteFrames(session, untilPresentationTimeStamp: pts)
            return box.au
        }

        /// Hands `pb` over and returns: `done` gets its access unit (nil: none) on VideoToolbox's
        /// thread, pictures in order. False: not taken (`done` isn't called).
        func submit(_ pb: CVPixelBuffer, pts: CMTime, key: Bool, fps: Int, kbps: Int,
                    done: @escaping ((bytes: [UInt8], key: Bool)?) -> Void) -> Bool {
            VTSession.setRate(session, from: self.kbps, to: kbps)
            self.kbps = kbps
            if fps != self.fps {
                VTSession.setFps(session, fps)
                self.fps = fps
            }
            let props: CFDictionary? = key ? [kVTEncodeFrameOptionKey_ForceKeyFrame as String: true] as CFDictionary : nil
            let st = VTCompressionSessionEncodeFrame(
                session, imageBuffer: pb, presentationTimeStamp: pts, duration: .invalid,
                frameProperties: props, infoFlagsOut: nil
            ) { status, flags, sbuf in
                guard status == noErr, !flags.contains(.frameDropped), let sbuf else { return done(nil) }
                done(VTSession.annexB(sbuf, hevc: true))
            }
            if st != noErr { log("HEVC regions: VTCompressionSessionEncodeFrame failed: \(st)") }
            return st == noErr
        }

        /// Returns once the pictures handed over have come out.
        func drain() {
            VTCompressionSessionCompleteFrames(session, untilPresentationTimeStamp: .invalid)
        }

        func close() {
            VTCompressionSessionCompleteFrames(session, untilPresentationTimeStamp: .invalid)
            VTCompressionSessionInvalidate(session)
        }
    }
}
