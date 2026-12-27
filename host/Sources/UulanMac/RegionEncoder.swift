import CoreMedia
import CoreVideo
import CUulan
import Foundation
import UulanAppleCore
import VideoToolbox

/// Region updates (crates/core/src/regions.rs): the engine (uulan_hs_region_*) decides
/// what each capture becomes (nothing, moved blocks, a few blocks inline, the changed blocks
/// packed into a small atlas picture, or the whole capture) and when an encoder must start with an
/// IDR. This keeps the capture sent last and the VideoToolbox encoders, the full-size one and one per
/// atlas size (all opened ahead), and does as told, a capture at a time on its own thread.
///
/// The codec is the encoders' business (VTSession): any that gives an access unit per picture will do.
/// Every encoder is a 4:2:0 one, for 4:4:4 captures too: the engine packs those into the NV12 pictures
/// (the changed blocks with full chroma, or the whole of one without).
///
/// Two tickets at most, including full-size pictures, atlas pictures and ready packets. Compare
/// with the newest submitted source. VT callbacks publish in FIFO order under the output lock,
/// even across sessions and when a callback runs before submit returns.
///
/// Blocks the viewer got blurred (an atlas picture's QP, a masked picture's rate control) are sent
/// again sharp once they stop changing: when the engine says (uulan_hs_region_refine_poll), from
/// the capture sent last, the screen may be still (no captures come then). The engine also says when
/// to plan the next capture while a picture is being encoded (uulan_hs_region_admit).
final class RegionEncoder: FrameEncoder {
    let width: Int
    let height: Int
    let chroma444: Bool
    var sendBacklogUs: (() -> UInt64)?

    private let id: UInt64
    private let hevc: Bool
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
    /// Captures handed in since the last one planned (the engine compares them with what it
    /// encodes: plain pictures falling short of the target frame rate).
    private var pendingOffered: UInt32 = 0
    /// Deadline (Clock µs) until which replacing `pending` is intentional coalescing (region
    /// ASIC pacing, slow link, full-IDR base wait), not the encoder falling behind.
    private var paceHoldUntilUs: UInt64 = 0
    /// Earliest time (Clock µs) `pending` was allowed to start, so `encQueue` excludes intentional
    /// pacing sleep.
    private var paceReadyUs: UInt64 = 0
    /// The atlas encoders, by size: opened ahead (`warm`), and kept while the engine uses others
    /// (it asks for an IDR when it comes back to one).
    private var atlases: [UInt32: Track] = [:]
    private var estimating = false
    private var nextFrameId: UInt32
    private let wake = DispatchSemaphore(value: 0)
    private let stoppedSem = DispatchSemaphore(value: 0)

    private typealias AccessUnit = (bytes: [UInt8], key: Bool)
    private final class Ticket {
        let source: CVPixelBuffer
        let captureUs: UInt64
        let submitUs: UInt64
        let atlasPixels: Int
        let prepareUs: UInt64
        var atlas: Bool { atlasPixels > 0 }
        let dual: Bool
        let readyPacket: Bool
        let refine: Bool
        // Callback writes once, under outputLock. nil AU means failure, nil result means pending.
        var result: (au: AccessUnit?, doneUs: UInt64)?
        var secondResult: (au: AccessUnit?, doneUs: UInt64)?

        init(_ pb: CVPixelBuffer, captureUs: UInt64, submitUs: UInt64, readyPacket: Bool, refine: Bool,
             atlasPixels: Int = 0, prepareUs: UInt64 = 0, dual: Bool = false) {
            self.prepareUs = prepareUs
            self.dual = dual
            source = pb
            self.captureUs = captureUs
            self.submitUs = submitUs
            self.atlasPixels = atlasPixels
            self.readyPacket = readyPacket
            self.refine = refine
        }
    }

    // Output lock before capture lock. Never hold either across a VT call, pixel comparison,
    // or a session drain. Callbacks can publish while the planner works on the next picture.
    private let outputLock = NSLock()
    private var broken = false
    private var previous: CVPixelBuffer?  // committed source, separate from the speculative tail
    private var flight: [Ticket] = []
    private var waitForBase = false

    // Stats (lock).
    private var statEncoded = 0
    private var statDropped = 0
    private var statSuperseded = 0
    /// Captures that needed no picture (unchanged screen).
    private var statStill = 0
    /// Captures replaced while held on purpose (see `paceHoldUntilUs`).
    private var statCoalesced = 0
    private var statAsicMpps = 0
    private var statKeyframes = 0
    private var statRefined = 0
    private var statOverlap = 0
    private var statPlanningOverlap = 0
    private var statAtlas = 0
    private var statDual = 0
    private var statAtlasPixels = 0
    private var statSerialWait = 0
    private var statJitWait = 0
    private var encQueueSampler = StageSampler(capacity: 512)
    private var encodeSampler = StageSampler(capacity: 512)
    private var pipelineSampler = StageSampler(capacity: 512)

    // The encode thread's:
    private var full: Track?
    private var pools: [UInt32: CVPixelBufferPool] = [:]
    /// When each atlas encoder was last used (Clock µs).
    private var atlasUse: [UInt32: UInt64] = [:]
    private var warmedUs: UInt64 = 0
    /// The next planned capture is likely a region update (else a plain picture).
    private var lastPlanRegion = false
    /// The last planned capture went as a picture of plain video.
    private var lastPlanVideo = false
    private let closer = DispatchQueue(label: "uulan.regions.close", qos: .utility)
    private let estimateQueue = DispatchQueue(label: "uulan.regions.estimate", qos: .userInitiated)

    var nextId: UInt32 {
        lock.lock(); defer { lock.unlock() }
        return nextFrameId
    }

    init(id: UInt64, width: Int, height: Int, fps: Int, bitrateKbps: Int, hevc: Bool, chroma444: Bool, firstFrameId: UInt32 = 1,
         engineUs: @escaping (UInt64) -> UInt64) throws {
        guard width > 0, height > 0, width <= 8192, height <= 8192, width % 2 == 0, height % 2 == 0 else {
            throw HostError.encoder("regions: unsupported size \(width)x\(height)")
        }
        guard EncoderTrial.regions(hevc: hevc) else {
            throw HostError.encoder("this Mac's \(hevc ? "HEVC" : "H.264") encoder takes no QP per picture")
        }
        self.id = id
        self.hevc = hevc
        self.chroma444 = chroma444
        self.width = width
        self.height = height
        self.fps = fps
        self.kbps = bitrateKbps
        self.nextFrameId = max(1, firstFrameId)
        self.engineUs = engineUs
        // Fail now (the session falls back) rather than on the first picture.
        full = try openTrack(width, height, fps: fps, kbps: bitrateKbps, .base)
        log("encoder: \(hevc ? "HEVC" : "H.264")\(chroma444 ? " 4:4:4" : "") regions \(width)x\(height)@\(fps) \(bitrateKbps)kbps")
        let t = Thread { [weak self] in self?.run() }
        t.name = "uulan.regions"
        t.qualityOfService = .userInteractive
        warm(fps: fps)
        t.start()
    }

    func submit(_ pixelBuffer: CVPixelBuffer, pts: CMTime, captureUs: UInt64) {
        guard CVPixelBufferGetWidth(pixelBuffer) == width, CVPixelBufferGetHeight(pixelBuffer) == height,
              CVPixelBufferGetPixelFormatType(pixelBuffer) == (chroma444 ? Self.yuv444 : Self.yuv420) else { return }
        let enqueuedUs = Clock.nowUs()
        lock.lock()
        guard running else { lock.unlock(); return }
        if pending != nil {
            if paceHoldUntilUs != 0 && enqueuedUs <= paceHoldUntilUs {
                statCoalesced += 1
            } else {
                statDropped += 1
                statSuperseded += 1
            }
        }
        pending = (pixelBuffer, pts, captureUs, enqueuedUs)
        pendingOffered &+= 1
        let signal = !wakePending
        wakePending = true
        lock.unlock()
        uulan_hs_region_arrived(id)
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
        // Captures handled: sent (refinements carry no capture) or unchanged.
        let captures = statEncoded - statRefined, dual = statDual, still = statStill
        let (pixels, serial, jit, coalesced) = (statAtlasPixels, statSerialWait, statJitWait, statCoalesced)
        let (refined, atlas, overlap, second, asicMpps) = (statRefined, statAtlas, statPlanningOverlap, statOverlap, statAsicMpps)
        defer {
            statRefined = 0; statOverlap = 0; statPlanningOverlap = 0; statAtlas = 0; statDual = 0
            statAtlasPixels = 0; statSerialWait = 0; statJitWait = 0; statStill = 0; statCoalesced = 0
            statEncoded = 0; statDropped = 0; statSuperseded = 0; statKeyframes = 0
            lock.unlock()
            if atlas > 0 || refined > 0 {
                log("regions pipeline: captures=\(captures) still=\(still) refinements=\(refined) atlas=\(atlas) overlapPlan=\(overlap) secondAtlas=\(second) dual=\(dual) atlasPixels=\(pixels) serialWait=\(serial) jitWait=\(jit) coalesced=\(coalesced) asicMpps=\(asicMpps)")
            }
        }
        return VideoEncoder.IntervalStats(
            encoded: captures + still, dropped: statDropped, superseded: statSuperseded, keyframes: statKeyframes,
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
        let work = uulan_work_join()
        defer { uulan_work_leave(work) }
        var timeoutUs = 0
        while true {
            if timeoutUs > 0 {
                _ = wake.wait(timeout: .now() + .microseconds(timeoutUs))
            } else {
                wake.wait()
            }
            timeoutUs = 0
            lock.lock()
            wakePending = false
            let live = running
            lock.unlock()
            guard live else { break }
            let backlogUs = sendBacklogUs?() ?? 0
            let backlogged = backlogUs > VideoEncoder.backlogLimitUs
            outputLock.lock()
            if broken {
                outputLock.unlock()
                recover()
                outputLock.lock()
            }
            lock.lock()
            let admitUs = Clock.nowUs()
            let holdHorizon = max(12_000, Self.frameUs(self.fps) * 2)
            var job: (CVPixelBuffer, CMTime, UInt64, UInt64)?
            var offered: UInt32 = 0
            var jobReadyUs: UInt64 = 0
            if pending == nil {
                paceHoldUntilUs = 0
                paceReadyUs = 0
            } else if backlogged {
                // A slow link, not the encoder: keep the freshest capture until it drains.
                timeoutUs = 2_000
                paceReadyUs = admitUs + 2_000
                paceHoldUntilUs = admitUs + 6_000
            } else if waitForBase {
                // A full IDR resets the atlas references: a dependency, not an overload.
                paceReadyUs = admitUs
                paceHoldUntilUs = admitUs + holdHorizon
            } else if flight.count >= 2 {
                paceHoldUntilUs = 0
                paceReadyUs = 0
            } else {
                // Feed the ASIC just in time: the next capture starts planning so that it is
                // submitted as the picture in flight leaves the hardware (adaptive pixel
                // bandwidth model), never queued behind it inside VideoToolbox.
                // 0: now; > 0: in that many µs; < 0: once the picture in flight is done.
                var admission: Int64 = 0
                if !forceKey, let first = flight.first, !first.readyPacket {
                    let px = first.atlas ? first.atlasPixels : width * height
                    admission = uulan_hs_region_admit(id, UInt64(px), first.dual ? 2 : 1, first.submitUs, lastPlanRegion,
                                                      admitUs, UInt32(max(1, self.fps)), backlogUs)
                }
                if admission == 0 {
                    job = pending
                    pending = nil
                    offered = pendingOffered
                    pendingOffered = 0
                    jobReadyUs = paceReadyUs
                    paceHoldUntilUs = 0
                    paceReadyUs = 0
                    if flight.first?.atlas == true { statPlanningOverlap += 1 }
                } else if admission > 0 {
                    let clamped = Int(min(max(admission, 200), 50_000))
                    timeoutUs = clamped
                    paceReadyUs = admitUs + UInt64(clamped)
                    // Coalescing under ASIC bandwidth pacing is expected in region mode; in plain
                    // mode keep reporting sustained full-screen deficits so the adaptive controller
                    // can step fps when full-frame video cannot reach the target.
                    paceHoldUntilUs = lastPlanVideo ? 0 : (paceReadyUs + 4_000)
                    if flight.first?.atlas == true { statJitWait += 1 }
                } else {
                    // Queued work past the model, or a stall: the encoder really is behind.
                    paceHoldUntilUs = 0
                    paceReadyUs = 0
                    statSerialWait += 1
                }
            }
            let force = job != nil && forceKey
            if force { forceKey = false }
            let (fps, kbps) = (self.fps, self.kbps)
            lock.unlock()
            outputLock.unlock()
            if let (pb, pts, cap, enq) = job {
                let effectiveEnq = jobReadyUs > enq ? jobReadyUs : enq
                uulan_work_begin(work, Self.burstUs)
                defer { uulan_work_end(work) }
                encode(pb, pts: pts, captureUs: cap, enqueuedUs: effectiveEnq, force: force, fps: fps, kbps: kbps, offered: offered)
            }
            // No speculative refinement: it reads the committed quality map. A completion
            // wakes us even when capture has stopped. Fresh captures have priority.
            outputLock.lock()
            let idle = flight.isEmpty && !broken
            let committed = previous
            outputLock.unlock()
            if !idle { continue }
            var refine = uulan_hs_region_refine_poll(id, isPending, backlogged)
            if refine == 0 {
                if let pb = committed {
                    let now = Clock.nowUs()
                    let pts = CMClockGetTime(CMClockGetHostTimeClock())
                    encode(pb, pts: pts, captureUs: now, enqueuedUs: now, force: false, fps: fps, kbps: kbps, offered: 0, refine: true)
                }
                // With an encoder: its output wakes us, then the engine knows what is left.
                outputLock.lock()
                let encoding = !flight.isEmpty || broken
                outputLock.unlock()
                if encoding { continue }
                refine = uulan_hs_region_refine_poll(id, isPending, backlogged)
            }
            if refine != UInt64.max {
                let left = Int(min(max(refine, 1_000), 1_000_000))
                timeoutUs = timeoutUs > 0 ? min(timeoutUs, left) : left
            }
        }
        closeTracks()
        estimateQueue.sync {}
        outputLock.lock()
        if broken || !flight.isEmpty { uulan_hs_region_failed(id) }
        flight.removeAll()
        previous = nil
        outputLock.unlock()
    }

    private func closeTracks() {
        full?.close()
        full = nil
        lock.lock()
        let opened = atlases.values
        atlases = [:]
        lock.unlock()
        for t in opened { t.close() }
        pools.removeAll()
        atlasUse.removeAll()
        closer.sync {}
    }

    /// How long comparing a capture and packing what changed may take.
    private static let burstUs: UInt64 = 2_500

    static let yuv420 = kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange
    static let yuv444 = kCVPixelFormatType_444YpCbCr8BiPlanarVideoRange

    /// A picture's time at `fps` (µs), as the engine's pacing counts it: for how long a capture
    /// held back on purpose is expected to be replaced.
    private static func frameUs(_ fps: Int) -> UInt64 {
        max(4_000, 1_000_000 / UInt64(max(1, fps)))
    }

    /// A capture is waiting to be planned.
    private var isPending: Bool {
        lock.lock(); defer { lock.unlock() }
        return pending != nil
    }

    /// `refine`: not a capture but the capture sent last (`pb`), for the blurred blocks to send
    /// again (uulan_hs_region_refine). `offered`: captures handed in since the last one planned.
    private func encode(_ pb: CVPixelBuffer, pts: CMTime, captureUs: UInt64, enqueuedUs: UInt64, force: Bool, fps: Int, kbps: Int,
                        offered: UInt32, refine: Bool = false) {
        let startUs = Clock.nowUs()
        // ScreenCaptureKit hands the same buffer again when asked for a frame while idle.
        outputLock.lock()
        let prev = refine ? nil : (flight.last?.source ?? previous)
        // The sum stays constant as older jobs publish during the comparison. If one fails,
        // its dependants are discarded and no frame id is consumed.
        let fid = nextId &+ UInt32(flight.count)
        outputLock.unlock()
        if pb === prev && !force {
            noteStill()
            return
        }
        // Locked when the engine asks for the pixels: that waits for the GPU to finish the
        // picture, and a whole capture goes to VideoToolbox as it is (it waits itself).
        var curLocked = false, prevLocked = false
        var cur = UulanBiPlanar(), old = prev.map { _ in UulanBiPlanar() }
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

        var plan = [UInt32](repeating: 0, count: 14)
        var unnoted = offered
        func ask() -> UInt8 {
            if refine {
                return withUnsafePointer(to: &cur) { c in
                    uulan_hs_region_refine(id, c, UInt16(width), UInt16(height), UInt32(kbps), fid, &plan)
                }
            }
            let n = unnoted
            let step = withUnsafePointer(to: &cur) { c -> UInt8 in
                let targetFps = UInt32(max(1, fps))
                if var o = old {
                    return withUnsafePointer(to: &o) { p in
                        uulan_hs_region_plan(id, p, c, UInt16(width), UInt16(height), force, UInt32(kbps), targetFps, n,
                                             engineUs(captureUs), fid, &plan)
                    }
                }
                return uulan_hs_region_plan(id, nil, c, UInt16(width), UInt16(height), force, UInt32(kbps), targetFps, n,
                                            engineUs(captureUs), fid, &plan)
            }
            if step != 3 { unnoted = 0 }
            return step
        }
        var step = ask()
        if step == 4 {
            guard lockPictures() else { return }
            step = ask()
        }
        old = nil
        if !refine {
            // What the next capture will likely be, for how early it starts planning.
            switch step {
            case 1, 5: (lastPlanRegion, lastPlanVideo) = (true, false)
            case 2: (lastPlanRegion, lastPlanVideo) = (plan[9] & 1 == 0, plan[9] & 2 != 0)
            default: break
            }
        }
        switch step {
        case 0:
            if !refine { noteStill() }
            return
        case 1:
            outputLock.lock()
            sent(pb, key: false, captureUs: captureUs, refine: refine, encodeUs: nil)
            outputLock.unlock()
            recordQueue(startUs, enqueuedUs)
            return
        case 2, 5:
            break
        case 3:
            // A full IDR may invalidate every atlas. Keep only the freshest capture until
            // that callback lands, without forcing VT to flush or blocking capture.
            if !refine {
                outputLock.lock()
                waitForBase = !flight.isEmpty
                lock.lock()
                pendingOffered &+= unnoted
                if running && pending == nil {
                    pending = (pb, pts, captureUs, enqueuedUs)
                    paceHoldUntilUs = Clock.nowUs() + max(12_000, Self.frameUs(fps) * 2)
                } else {
                    statCoalesced += 1
                }
                forceKey = forceKey || force
                lock.unlock()
                outputLock.unlock()
            }
            return
        default:
            return
        }

        recordQueue(startUs, enqueuedUs)
        if step == 5 {
            let now = Clock.nowUs()
            let packet = Ticket(pb, captureUs: captureUs, submitUs: now, readyPacket: true, refine: refine)
            outputLock.lock()
            flight.append(packet)
            outputLock.unlock()
            completed(packet, ([], false))
            return
        }

        var key = plan[3] != 0
        var rate = Int(plan[2])
        var picture = pb
        var qp = 0
        var track: Track?
        var atlasSize: UInt32 = 0
        var extra: (Track, CVPixelBuffer)?
        if plan[0] != 0 {
            atlasSize = plan[0] << 16 | plan[1]
            let otherSize = plan[10] << 16 | plan[11]
            // Prepare both inputs first. A failed allocation can still take the masked route
            // without advancing either compression session's reference pictures.
            if let t = atlasTrack(atlasSize, fps: fps, kbps: rate, pair: otherSize),
               let a = pack(atlasSize, from: &cur, second: false) {
                qp = Int(plan[8])
                track = t
                picture = a
                if otherSize != 0,
                   let t2 = atlasTrack(otherSize, fps: fps, kbps: Int(plan[12]), pair: atlasSize),
                   let a2 = pack(otherSize, from: &cur, second: true) {
                    extra = (t2, a2)
                }
            }
            if track == nil || (otherSize != 0 && extra == nil) {
                closeAtlas(atlasSize)
                if otherSize != 0 { closeAtlas(otherSize) }
                track = nil
                picture = pb
                qp = 0
                atlasSize = 0
                var o = [UInt32](repeating: 0, count: 2)
                guard uulan_hs_region_unavailable(id, &o) else { recover(); return }
                key = o[0] != 0
                rate = Int(o[1])
            }
        }
        if track == nil {
            if full == nil {
                full = try? openTrack(width, height, fps: fps, kbps: kbps, .base)
            }
            track = full
            if chroma444 {
                if (curLocked || lockPictures()), let whole = pack(UInt32(width) << 16 | UInt32(height), from: &cur, second: false) {
                    picture = whole
                } else {
                    track = nil
                }
            }
        }
        // VideoToolbox reads the pictures itself.
        unlock()
        let submitUs = Clock.nowUs()
        let pixels = atlasSize == 0 ? 0 : Int(plan[0] * plan[1] + plan[10] * plan[11])
        let ticket = Ticket(pb, captureUs: captureUs, submitUs: submitUs, readyPacket: false, refine: refine,
                            atlasPixels: pixels, prepareUs: submitUs - startUs, dual: extra != nil)
        outputLock.lock()
        if broken {
            // Keep the most recent capture for recovery, never submit it against a lost base.
            flight.append(ticket)
            outputLock.unlock()
            return
        }
        if ticket.atlas {
            lock.lock()
            statAtlas += 1
            statAtlasPixels += pixels
            if ticket.dual { statDual += 1 }
            if flight.first?.atlas == true { statOverlap += 1 }
            lock.unlock()
        }
        flight.append(ticket)
        outputLock.unlock()
        guard let track else { completed(ticket, nil); return }
        track.submit(picture, pts: pts, key: key, fps: fps, kbps: rate, qp: qp) { [weak self] au in
            self?.completed(ticket, au)
        }
        if let (t2, a2) = extra {
            t2.submit(a2, pts: pts, key: plan[13] != 0, fps: fps, kbps: Int(plan[12]), qp: qp) { [weak self] au in
                self?.completed(ticket, au, second: true)
            }
        }
        if plan[9] & 1 != 0, let prev { scheduleEstimate(prev, pb) }
    }

    /// Runs the plain-mode shadow comparison off the encode thread (at most one in flight so CPU
    /// analysis never stalls full-size submissions).
    private func scheduleEstimate(_ prev: CVPixelBuffer, _ cur: CVPixelBuffer) {
        lock.lock()
        guard running, !estimating else { lock.unlock(); return }
        estimating = true
        lock.unlock()
        estimateQueue.async { [weak self] in
            defer {
                if let self {
                    self.lock.lock()
                    self.estimating = false
                    self.lock.unlock()
                }
            }
            self?.estimate(prev, cur)
        }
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

    private func noteStill() {
        lock.lock()
        statStill += 1
        lock.unlock()
    }

    private func recordQueue(_ startUs: UInt64, _ enqueuedUs: UInt64) {
        lock.lock()
        encQueueSampler.record(startUs > enqueuedUs ? startUs - enqueuedUs : 0)
        lock.unlock()
    }

    private func completed(_ ticket: Ticket, _ au: AccessUnit?, second: Bool = false) {
        let now = Clock.nowUs()
        outputLock.lock()
        guard !broken, (second ? ticket.secondResult : ticket.result) == nil else { outputLock.unlock(); return }
        if second { ticket.secondResult = (au, now) } else { ticket.result = (au, now) }
        // An early callback for one half must not advance the canvas or wake the scheduler.
        if ticket.dual && (ticket.result == nil || ticket.secondResult == nil) {
            outputLock.unlock()
            return
        }
        publishReady()
        outputLock.unlock()
        lock.lock()
        let signal = running && !wakePending
        if signal { wakePending = true }
        lock.unlock()
        if signal { wake.signal() }
    }

    /// Under outputLock. Only the head can publish, even if a smaller atlas finishes first.
    private func publishReady() {
        while let first = flight.first, let result = first.result {
            if first.dual && first.secondResult == nil { return }
            guard let au = result.au, !first.dual || first.secondResult?.au != nil else { broken = true; return }
            let extra: AccessUnit = first.secondResult?.au ?? ([], false)
            let doneUs = max(result.doneUs, first.secondResult?.doneUs ?? 0)
            let ok = au.bytes.withUnsafeBufferPointer { b in
                extra.bytes.withUnsafeBufferPointer { other in
                    uulan_hs_region_finish(id, b.baseAddress, b.count, au.key, other.baseAddress, other.count, extra.key,
                                           engineUs(first.captureUs), engineUs(doneUs), nextId)
                }
            }
            guard ok else { broken = true; return }
            flight.removeFirst()
            waitForBase = false
            let fullSize = !first.atlas && !first.readyPacket
            // The hardware's own time (not the wait behind an earlier picture in VT): what the
            // throughput model learns from and what the adaptive controller sees as encode time.
            var busyUs: UInt64?
            if !first.readyPacket {
                lock.lock()
                let target = fps
                lock.unlock()
                var mpps: UInt32 = 0
                busyUs = uulan_hs_region_observe(id, UInt64(first.atlas ? first.atlasPixels : width * height), first.dual ? 2 : 1,
                                                 first.prepareUs, first.submitUs, doneUs, au.key || extra.key,
                                                 (first.atlas || chroma444) && !first.refine, UInt32(max(1, target)), &mpps)
                lock.lock()
                statAsicMpps = Int(mpps)
                lock.unlock()
            }
            if first.refine {
                uulan_hs_region_refined(id, first.prepareUs + (doneUs > first.submitUs ? doneUs - first.submitUs : 0))
            }
            sent(first.source, key: fullSize && au.key, captureUs: first.captureUs, refine: first.refine,
                 encodeUs: busyUs)
        }
    }

    /// A later ticket may already have changed another VT session's reference chain.
    /// Reopen all sessions and require a full IDR. Discarded tickets never consume frame ids.
    private func recover() {
        // Called only by the planner. Old callbacks must finish before accepting new jobs.
        outputLock.lock()
        broken = true
        outputLock.unlock()
        closeTracks()
        estimateQueue.sync {}
        outputLock.lock()
        defer { outputLock.unlock() }
        log("regions: discarding \(flight.count) ticket(s), restarting with a full IDR")
        lock.lock()
        statDropped += flight.count
        // The screen may already be idle. Retry a lost atlas chain once as a full IDR.
        // Never loop on an unavailable full-size encoder, or displace a newer capture.
        if running, pending == nil, flight.first?.atlas == true, let last = flight.last {
            pending = (last.source, CMClockGetTime(CMClockGetHostTimeClock()), last.captureUs, Clock.nowUs())
            pendingOffered = max(pendingOffered, 1)
        }
        paceHoldUntilUs = 0
        paceReadyUs = 0
        forceKey = true
        let fps = self.fps
        lock.unlock()
        flight.removeAll()
        waitForBase = false
        previous = nil
        // The engine forgets the pictures in flight too, not what the encoders can do.
        uulan_hs_region_failed(id)
        broken = false
        // Failing again and again: no new set each time, they open as they are needed.
        if Clock.nowUs() > warmedUs + 5_000_000 { warm(fps: fps) }
    }

    private func sent(_ pb: CVPixelBuffer, key: Bool, captureUs: UInt64, refine: Bool, encodeUs: UInt64?) {
        previous = pb
        let now = Clock.nowUs()
        lock.lock()
        nextFrameId &+= 1
        statEncoded += 1
        if refine { statRefined += 1 }
        if key { statKeyframes += 1 }
        if !refine {
            if let encodeUs { encodeSampler.record(encodeUs) }
            pipelineSampler.record(now > captureUs ? now - captureUs : 0)
        }
        lock.unlock()
    }

    private static func planes(_ pb: CVPixelBuffer) -> UulanBiPlanar {
        let full = CVPixelBufferGetPixelFormatType(pb) == yuv444
        return UulanBiPlanar(
            y: CVPixelBufferGetBaseAddressOfPlane(pb, 0)?.assumingMemoryBound(to: UInt8.self),
            y_stride: CVPixelBufferGetBytesPerRowOfPlane(pb, 0),
            uv: CVPixelBufferGetBaseAddressOfPlane(pb, 1)?.assumingMemoryBound(to: UInt8.self),
            uv_stride: CVPixelBufferGetBytesPerRowOfPlane(pb, 1),
            chroma_444: full,
            bt601: full)   // (ScreenCapture.matrix)
    }

    // MARK: atlases

    /// Opens the atlas encoders on a thread of its own: the first low-latency session of a process
    /// takes 300 ms (once seconds), the others a few, and the first picture of each several times
    /// what the next ones do. The engine makes do with plain pictures until then. They stay open:
    /// opening one when it is needed holds a capture up for 15 to 40 ms, while open ones slow a
    /// whole 4K picture by about half a millisecond (M4), however many there are.
    private func warm(fps: Int) {
        warmedUs = Clock.nowUs()
        uulan_hs_region_ready(id, false)
        var out = [UInt32](repeating: 0, count: 16)
        let n = Int(uulan_hs_region_atlases(id, UInt16(width), UInt16(height), &out))
        let t = Thread { [weak self] in
            for k in 0..<n {
                guard let self, self.isRunning else { return }
                let (w, h) = (Int(out[2 * k]), Int(out[2 * k + 1]))
                guard let t = try? self.openTrack(w, h, fps: fps, kbps: 4_000, .atlas) else { continue }
                t.prime(width: w, height: h)
                self.keep(t, out[2 * k] << 16 | out[2 * k + 1])
            }
            guard let self, self.isRunning else { return }
            uulan_hs_region_ready(self.id, true)
        }
        t.name = "uulan.regions.open"
        t.qualityOfService = .userInitiated
        t.start()
    }

    private var isRunning: Bool {
        lock.lock(); defer { lock.unlock() }
        return running
    }

    /// `t`, just opened, for `size`: or the one open already.
    @discardableResult
    private func keep(_ t: Track, _ size: UInt32) -> Track {
        lock.lock()
        let kept = running ? atlases[size] ?? t : t
        if running { atlases[size] = kept }
        lock.unlock()
        if kept !== t { t.close() }
        return kept
    }

    /// `pair`: the other atlas of the same picture, never closed for this one.
    private func atlasTrack(_ size: UInt32, fps: Int, kbps: Int, pair: UInt32 = 0) -> Track? {
        atlasUse[size] = Clock.nowUs()
        lock.lock()
        let open = atlases[size]
        lock.unlock()
        if let open { return open }
        let (w, h) = (Int(size >> 16), Int(size & 0xFFFF))
        do {
            return keep(try openTrack(w, h, fps: fps, kbps: kbps, .atlas), size)
        } catch {
            // macOS may allow no more sessions: close all but the engine's three (the ones used
            // last, it never asks them for a P picture after this) and try once more.
            lock.lock()
            let spare = atlases.keys.filter { $0 != size && $0 != pair }
                .sorted { (atlasUse[$0] ?? 0) > (atlasUse[$1] ?? 0) }.dropFirst(2)
            lock.unlock()
            if !spare.isEmpty {
                for k in spare { closeAtlas(k) }
                closer.sync {}
                if let t = try? openTrack(w, h, fps: fps, kbps: kbps, .atlas) { return keep(t, size) }
            }
            log("regions: atlas \(w)x\(h) encoder unavailable (\(error)), whole captures for now")
            return nil
        }
    }

    /// Off this thread: closing drains the session's pictures (their callbacks publish as usual).
    private func closeAtlas(_ size: UInt32) {
        lock.lock()
        let t = atlases.removeValue(forKey: size)
        lock.unlock()
        if let t { closer.async { t.close() } }
        pools[size] = nil
        atlasUse[size] = nil
    }

    fileprivate static func attributes(_ w: Int, _ h: Int) -> CFDictionary {
        [
            kCVPixelBufferPixelFormatTypeKey as String: kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
            kCVPixelBufferWidthKey as String: w,
            kCVPixelBufferHeightKey as String: h,
            kCVPixelBufferIOSurfacePropertiesKey as String: [:] as [String: Any],
        ] as CFDictionary
    }

    /// The NV12 picture the engine makes of `cur` for an encoder of this size: an atlas with the
    /// changed blocks, or (the full-size one's) all of it.
    private func pack(_ size: UInt32, from cur: inout UulanBiPlanar, second: Bool) -> CVPixelBuffer? {
        if pools[size] == nil {
            var pool: CVPixelBufferPool?
            guard CVPixelBufferPoolCreate(nil, nil, Self.attributes(Int(size >> 16), Int(size & 0xFFFF)), &pool) == kCVReturnSuccess else { return nil }
            pools[size] = pool
        }
        var buffer: CVPixelBuffer?
        guard let pool = pools[size], CVPixelBufferPoolCreatePixelBuffer(nil, pool, &buffer) == kCVReturnSuccess,
              let atlas = buffer, CVPixelBufferLockBaseAddress(atlas, []) == kCVReturnSuccess else { return nil }
        defer { CVPixelBufferUnlockBaseAddress(atlas, []) }
        var a = Self.planes(atlas)
        let ok = withUnsafePointer(to: &cur) { c in
            withUnsafePointer(to: &a) { uulan_hs_region_pack(id, c, UInt16(width), UInt16(height), $0, second) }
        }
        return ok ? atlas : nil
    }

    // MARK: one stream

    private func openTrack(_ w: Int, _ h: Int, fps: Int, kbps: Int, _ use: VTSession.Use) throws -> Track {
        // Always 4:2:0 (see above).
        let session = try VTSession.open(width: w, height: h, hevc: hevc, chroma444: false, fps: fps, kbps: kbps, use: use)
        if use == .atlas && !session.fixedQP {
            log("regions: \(w)x\(h) atlas encoder takes no QP, its rate control instead")
        }
        return Track(session, fps: fps, kbps: kbps)
    }

    /// One encoder's stream, a picture at a time.
    private final class Track {
        private let session: VTSession
        // One that blocks while it encodes gets a queue. Serial per session preserves
        // reference order while the planner compares the next capture on its own thread.
        private let submissions: DispatchQueue?
        private let fps: Int
        private let kbps: Int
        /// The encoder's clock: its rate control goes by the timestamps, and spends what it saved
        /// while it got no pictures (region updates went instead) at twice the bitrate, for seconds.
        /// So it is told of no pause longer than this.
        private static let longestPause = CMTime(value: 1, timescale: 2)
        private var clock = CMTime.invalid
        private var lastPts = CMTime.invalid

        init(_ session: VTSession, fps: Int, kbps: Int) {
            self.session = session
            submissions = session.blocks ? DispatchQueue(label: "uulan.regions.track", qos: .userInteractive) : nil
            self.fps = fps
            self.kbps = kbps
        }

        /// A first picture through the encoder, sent nowhere (the next is an IDR).
        func prime(width: Int, height: Int) {
            var buffer: CVPixelBuffer?
            guard CVPixelBufferCreate(nil, width, height, kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
                                      RegionEncoder.attributes(width, height), &buffer) == kCVReturnSuccess, let pb = buffer else { return }
            // Earlier than any capture still to come.
            let pts = CMTimeSubtract(CMClockGetTime(CMClockGetHostTimeClock()), CMTime(value: 1, timescale: 1))
            let out = DispatchSemaphore(value: 0)
            submit(pb, pts: pts, key: true, fps: fps, kbps: kbps, qp: 24) { _ in out.signal() }
            _ = out.wait(timeout: .now() + 5)
        }

        func submit(_ pb: CVPixelBuffer, pts: CMTime, key: Bool, fps: Int, kbps: Int, qp: Int,
                    done: @escaping (AccessUnit?) -> Void) {
            if let submissions {
                submissions.async { self.encode(pb, pts: pts, key: key, fps: fps, kbps: kbps, qp: qp, done: done) }
            } else {
                encode(pb, pts: pts, key: key, fps: fps, kbps: kbps, qp: qp, done: done)
            }
        }

        private func encode(_ pb: CVPixelBuffer, pts: CMTime, key: Bool, fps: Int, kbps: Int, qp: Int,
                            done: @escaping (AccessUnit?) -> Void) {
            session.setRate(kbps)
            session.setFps(fps)
            clock = lastPts.isValid ? CMTimeAdd(clock, CMTimeMinimum(CMTimeSubtract(pts, lastPts), Self.longestPause)) : pts
            lastPts = pts
            let session = self.session
            let st = session.encode(pb, pts: clock, key: key, qp: qp) { done($0.flatMap(session.annexB)) }
            if st != noErr {
                log("regions: VTCompressionSessionEncodeFrame failed: \(st)")
                done(nil)
            }
        }

        func close() {
            submissions?.sync {}
            session.close()
        }
    }
}
