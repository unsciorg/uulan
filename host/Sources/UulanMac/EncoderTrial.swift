import CoreMedia
import CoreVideo
import Foundation
import UulanAppleCore
import VideoToolbox

/// What the encoders of an Intel Mac can do, found out by trying them. They differ from Mac to Mac
/// (the T2 chip, the Intel GPU, an AMD one), and VideoToolbox opens sessions that then fail every
/// picture (Chromium: HEVC on a T2, now and then) or take no QP per picture (Chromium: HEVC on any
/// Intel Mac). Apple silicon is known: one media engine that does everything.
///
/// Tried once a process, when first asked or by `run`, ahead of the first session (a second or so).
/// UULAN_TRIAL_FAILS, a list of "regions" and "hevc", plays a Mac that can't.
enum EncoderTrial {
    #if arch(x86_64)
    private static let fails = (ProcessInfo.processInfo.environment["UULAN_TRIAL_FAILS"] ?? "").split(separator: ",")
    private static let hevcAtlases = atlases(hevc: true)
    private static let h264Atlases = atlases(hevc: false)

    /// Region updates of this codec: their atlases need a QP per picture. (Left to the encoder's own
    /// rate control every block differs a little from what is around it: a grid.)
    static func regions(hevc: Bool) -> Bool { hevc ? hevcAtlases : h264Atlases }

    /// What a 1080p picture takes.
    private static let speed: (hevc: Double?, h264: Double?) = {
        let s = (hevc: fails.contains("hevc") ? nil : typicalMs(hevc: true), h264: typicalMs(hevc: false))
        let text = { (ms: Double?) in ms.map { String(format: "%.1f ms", $0) } ?? "none" }
        log("encoder trial: 1080p HEVC \(text(s.hevc)), H.264 \(text(s.h264))")
        return s
    }()

    static var hevc: Bool { speed.hevc != nil }

    /// HEVC doesn't take clearly longer than H.264 (an Intel GPU's does, on the units that draw the
    /// desktop). Otherwise it is the better picture.
    static var hevcFast: Bool {
        guard let hevc = speed.hevc else { return false }
        return speed.h264.map { hevc <= max(8, $0 * 1.5) } ?? true
    }

    static let hevc444: Bool = {
        guard let s = try? VTSession.open(width: 1280, height: 720, hevc: true, chroma444: true, fps: 60, kbps: 20_000, use: .video) else { return false }
        s.close()
        return true
    }()

    static func run() {
        _ = speed
        log("encoder trial: region updates in HEVC \(regions(hevc: true) ? "yes" : "no"), in H.264 \(regions(hevc: false) ? "yes" : "no")")
    }

    private static func atlases(hevc: Bool) -> Bool {
        guard !fails.contains("regions"),
              let s = try? VTSession.open(width: 512, height: 384, hevc: hevc, chroma444: false, fps: 60, kbps: 4_000, use: .atlas)
        else { return false }
        s.close()
        return true
    }

    /// The median time of a 1080p picture that scrolls, one at a time. nil: no such encoder.
    private static func typicalMs(hevc: Bool) -> Double? {
        let (w, h) = (1920, 1080)
        guard let s = try? VTSession.open(width: w, height: h, hevc: hevc, chroma444: false, fps: 60, kbps: 20_000, use: .video) else { return nil }
        defer { s.close() }
        let pictures = (0..<2).compactMap { lines(w, h, shift: $0 * 3) }
        guard pictures.count == 2 else { return nil }
        let start = CMClockGetTime(CMClockGetHostTimeClock())
        var took: [Double] = []
        for i in 0..<12 {
            let t0 = Clock.nowUs()
            let pts = CMTimeAdd(start, CMTime(value: CMTimeValue(i), timescale: 60))
            guard s.encoded(pictures[i % 2], pts: pts, key: i == 0, qp: 0, within: 1) else { return nil }
            if i > 2 { took.append(Double(Clock.nowUs() - t0) / 1000) }
        }
        return took.sorted()[took.count / 2]
    }

    /// Something like lines of text, `shift` rows down.
    private static func lines(_ w: Int, _ h: Int, shift: Int) -> CVPixelBuffer? {
        guard let pb = VTSession.blank(w, h, kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange) else { return nil }
        CVPixelBufferLockBaseAddress(pb, [])
        defer { CVPixelBufferUnlockBaseAddress(pb, []) }
        guard let y = CVPixelBufferGetBaseAddressOfPlane(pb, 0)?.assumingMemoryBound(to: UInt8.self) else { return nil }
        let stride = CVPixelBufferGetBytesPerRowOfPlane(pb, 0)
        for row in 0..<h {
            let r = row + shift
            for x in 0..<w {
                let cell = UInt32(truncatingIfNeeded: (r / 2) &* 7_919 &+ x / 2) &* 2_654_435_761
                y[row * stride + x] = r % 20 < 13 && cell >> 30 == 0 ? 40 : 225
            }
        }
        return pb
    }
    #else
    static func regions(hevc: Bool) -> Bool { true }
    static let hevc = true, hevcFast = true, hevc444 = true
    static func run() {}
    #endif
}

#if arch(x86_64)
extension VTSession {
    /// An encoder that has shown that it works. For HEVC the GPU's before the T2's, as Chromium
    /// does, then whichever VideoToolbox picks; with and then without low-latency rate control.
    static func open(width: Int, height: Int, hevc: Bool, chroma444: Bool, fps: Int, kbps: Int, use: Use) throws -> VTSession {
        let gpu = "com.apple.videotoolbox.videoencoder.hevc.gva"
        var failure: Error = HostError.encoder("no \(hevc ? "HEVC" : "H.264") encoder")
        for lowLatency in use == .atlas ? [true] : hevc ? [false] : [true, false] {
            for id in hevc && encoderIDs.contains(gpu) ? [gpu, nil] : [nil] {
                do {
                    let s = try VTSession(width: width, height: height, hevc: hevc, chroma444: chroma444, fps: fps, kbps: kbps, use: use,
                                          lowLatency: lowLatency, encoderID: id)
                    if (use != .atlas || s.fixedQP) && s.works(width, height, use) { return s }
                    s.close()
                    failure = HostError.encoder("the \(width)x\(height) \(s.codecName) encoder (\(s.mode.rawValue)\(id.map { _ in ", GPU" } ?? "")) does not work")
                } catch {
                    failure = error
                }
                log("encoder: \(failure), trying another")
            }
        }
        throw failure
    }

    private static let encoderIDs: Set<String> = {
        var list: CFArray?
        VTCopyVideoEncoderList(nil, &list)
        let all = list as? [[CFString: Any]] ?? []
        return Set(all.compactMap { $0[kVTVideoEncoderList_EncoderID] as? String })
    }()

    /// Two pictures, earlier than any capture to come, sent nowhere (the next is an IDR). One that
    /// keeps the second to itself is flushed after each from now on.
    private func works(_ w: Int, _ h: Int, _ use: Use) -> Bool {
        let format = chroma444 ? kCVPixelFormatType_444YpCbCr8BiPlanarVideoRange : kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange
        guard let pb = Self.blank(w, h, format) else { return false }
        let start = CMTimeSubtract(CMClockGetTime(CMClockGetHostTimeClock()), CMTime(value: 1, timescale: 1))
        // A session given a QP once needs one for every picture.
        let qp = use == .atlas ? 24 : 0
        guard encoded(pb, pts: start, key: true, qp: qp, within: 2, flush: true) else { return false }
        let next = CMTimeAdd(start, CMTime(value: 1, timescale: 10))
        if encoded(pb, pts: next, key: false, qp: qp, within: 0.25) { return true }
        log("encoder: \(codecName) holds pictures back, flushing it after each")
        flushEach()
        return encoded(pb, pts: CMTimeAdd(next, CMTime(value: 1, timescale: 10)), key: true, qp: qp, within: 2)
    }

    /// Whether `picture` comes out, in `seconds` at most.
    func encoded(_ picture: CVPixelBuffer, pts: CMTime, key: Bool, qp: Int, within seconds: Double, flush: Bool = false) -> Bool {
        final class Result { let done = DispatchSemaphore(value: 0); var ok = false }
        let r = Result()
        let st = encode(picture, pts: pts, key: key, qp: qp) { r.ok = $0 != nil; r.done.signal() }
        guard st == noErr else { return false }
        if flush { drain() }
        return r.done.wait(timeout: .now() + seconds) == .success && r.ok
    }

    static func blank(_ w: Int, _ h: Int, _ format: OSType) -> CVPixelBuffer? {
        var pb: CVPixelBuffer?
        let attrs = [kCVPixelBufferIOSurfacePropertiesKey as String: [:] as [String: Any]] as CFDictionary
        CVPixelBufferCreate(nil, w, h, format, attrs, &pb)
        return pb
    }
}
#else
extension VTSession {
    static func open(width: Int, height: Int, hevc: Bool, chroma444: Bool, fps: Int, kbps: Int, use: Use) throws -> VTSession {
        try VTSession(width: width, height: height, hevc: hevc, chroma444: chroma444, fps: fps, kbps: kbps, use: use)
    }
}
#endif

@_cdecl("ls_host_probe")
public func ls_host_probe() {
    #if arch(x86_64)
    log("uulan for Intel Macs")
    #else
    log("uulan for Apple silicon")
    #endif
    for d in DisplayInfo.all() { log("display \(d.id): \(d.name) \(d.pixelWidth)x\(d.pixelHeight)\(d.isMain ? " (main)" : "")") }
    var list: CFArray?
    VTCopyVideoEncoderList(nil, &list)
    for e in list as? [[CFString: Any]] ?? [] where e[kVTVideoEncoderList_IsHardwareAccelerated] as? Bool == true {
        log("encoder: \(e[kVTVideoEncoderList_DisplayName] ?? "?") \(e[kVTVideoEncoderList_EncoderID] ?? "")")
    }
    #if arch(x86_64)
    EncoderTrial.run()
    log("encoder trial: HEVC 4:4:4 \(EncoderTrial.hevc444 ? "yes" : "no")")
    #endif
}

/// At host start: the first session needn't wait for the trial.
@_cdecl("ls_hs_try_encoders")
public func ls_hs_try_encoders() { EncoderTrial.run() }

/// ENC_* in client/src/mac/host.rs. Waits for the trial (its times would suffer from a session's
/// pictures).
@_cdecl("ls_hs_encoders")
public func ls_hs_encoders() -> UInt32 {
    (EncoderTrial.hevc ? 1 : 0) | (EncoderTrial.hevcFast ? 2 : 0) | (EncoderTrial.regions(hevc: true) ? 4 : 0)
        | (EncoderTrial.regions(hevc: false) ? 8 : 0)
}
