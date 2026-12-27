import AppKit
import CoreGraphics
import CoreMedia
import CoreVideo
import CUulan
import Darwin
import Foundation
import ScreenCaptureKit
import UulanAppleCore

// The Mac host's adapters. The session itself (handshake, UDP, adaptation, privacy screen and
// clipboard policy, files) runs in the shared Rust engine (crates/host-core, client/src/mac/host.rs);
// what is here only reads, writes or injects on this Mac: capture + encode, input, the pointer,
// the pasteboard, the privacy windows. Rust calls the `ls_hs_*` functions below with the
// session's id; results go back through `uulan_hs_*` (uulan.h). Any thread unless noted.
//
// Nothing here waits on the main thread without a time limit: the engine can call in from the
// main thread (the app's 断开 button) while one of its threads is in here.

private final class ResultBox<T> {
    private let lock = NSLock()
    private var value: T
    init(_ v: T) { value = v }
    func set(_ v: T) { lock.lock(); value = v; lock.unlock() }
    func get() -> T { lock.lock(); defer { lock.unlock() }; return value }
}

/// Runs `f` on the main thread and waits for it, at most `timeout` s (then `fallback`).
func onMainWait<T>(_ timeout: Double = 3, _ fallback: T, _ f: @escaping () -> T) -> T {
    if Thread.isMainThread { return f() }
    let box = ResultBox(fallback)
    let sem = DispatchSemaphore(value: 0)
    DispatchQueue.main.async {
        box.set(f())
        sem.signal()
    }
    guard sem.wait(timeout: .now() + timeout) == .success else { return fallback }
    return box.get()
}

private func onMain(_ f: @escaping () -> Void) {
    if Thread.isMainThread { f() } else { DispatchQueue.main.async(execute: f) }
}

private func jsonCString(_ obj: [String: Any]) -> UnsafeMutablePointer<CChar>? { jsonCString(any: obj) }

// Rust threads (host-discovery on every LAN probe, and the session) have no
// Objective-C autorelease pool. JSONSerialization parks its writer and a 4 KB
// buffer there; without a pool they stay for the life of the process.
private func jsonCString(any obj: Any) -> UnsafeMutablePointer<CChar>? {
    autoreleasepool {
        guard let data = try? JSONSerialization.data(withJSONObject: obj) else { return nil }
        return strdup(String(decoding: data, as: UTF8.self))
    }
}

private func errorJSON(_ error: Error, when: String) -> UnsafeMutablePointer<CChar>? {
    jsonCString(["error": "\(error)", "viewer": ViewerReason.forError(error, when: when)])
}

private let sessionsLock = NSLock()
private var sessions: [UInt64: HostSessionAdapter] = [:]

private func session(_ id: UInt64) -> HostSessionAdapter? {
    sessionsLock.lock(); defer { sessionsLock.unlock() }
    return sessions[id]
}

/// Between two sessions of a viewer that connects again: what stays on this Mac beside the cover
/// and the dark displays (PrivacyScreen keeps those). Rust says when it has waited long enough.
private struct KeptPrivacy {
    let superScreen: SuperScreen?
    let home: CFUUID?
    /// The display the session was for, and all of them (before 超级屏).
    let display: DisplayInfo
    let displays: [DisplayInfo]
    /// 超级屏 is on where a virtual display stands in for a real one: held on to, for after it.
    let standIn: Bool
    let awake = DisplayAwake(label: "the viewer is connecting again")
}

/// Under `sessionsLock`.
private var keptPrivacy: KeptPrivacy?

private func takeKept() -> KeptPrivacy? {
    sessionsLock.lock(); defer { sessionsLock.unlock() }
    defer { keptPrivacy = nil }
    return keptPrivacy
}

/// One viewer's session on this Mac: the display, and the adapters the engine asked for.
final class HostSessionAdapter {
    /// Where the picture comes from, as the engine's `Place`.
    enum Place: UInt32 {
        /// The display the session is for.
        case home = 1
        /// Another one of this Mac's.
        case other = 2
        /// A virtual one, standing in while this Mac has none.
        case virtual = 3
    }

    let id: UInt64
    let token: UInt32
    let peer: String
    /// The display the session started for (it can go, and 超级屏 streams another meanwhile), and
    /// all there were then.
    let display: DisplayInfo
    let displays: [DisplayInfo]
    fileprivate var displayID: CGDirectDisplayID { display.id }
    /// The display the session is for, by what macOS knows it by: plugged in anew it can have
    /// another id. Nil for one that started without a real display.
    private let home: CFUUID?
    /// The viewer's screen (pixels, scale %) and frame rate: what a virtual display for it is like.
    private let viewerScreen: (Int, Int, Int)?
    private let viewerFps: Int
    /// The virtual display standing in for a real one.
    private let standIn: VirtualScreen.Spec
    private let secondScreen: Bool
    /// Swift's clock (Clock.nowUs) minus the engine's: timestamps sent to Rust drop it.
    private let clockOffset: UInt64

    private let lock = NSLock()
    private var stopped = false
    private var holdsVirtualScreen = false
    /// 副屏, ended by a person: its display needn't wait for a reconnect.
    private var leaving = false
    private var awdl: AwdlGuard.Hold?
    private var awake: DisplayAwake?
    private var lockObservers: [NSObjectProtocol] = []
    private var layoutObserver: NSObjectProtocol?

    // video
    private var capture: ScreenCapture?
    /// The display in the picture. Nil while the picture stands still: its display is gone and no
    /// other has taken over yet.
    private var streamed: CGDirectDisplayID?
    private var encoder: FrameEncoder?
    private let sink = EncoderSink()
    private var output: VideoEncoder.Output?
    private var hasDownscaler = false
    private var hevc = false
    /// Region updates (RegionEncoder) instead of plain video.
    private var regions = false
    private var chroma444 = false
    private var cursorInVideo = false
    private var nativeW = 0, nativeH = 0, widthPts = 0
    private var curW = 0, curH = 0, curFps = 0, curKbps = 0
    /// Held while the encoder is replaced (`resize`, `moveVideo`), outside `lock`.
    private let replacing = NSLock()
    private var superScreen: SuperScreen?
    private var audioOn = false

    // input, pointer, pasteboard
    private var input: InputInjector?
    private var cursor: CursorMonitor?
    private var clipboard: ClipboardSync?
    /// One queue, so a copy announced later never overtakes an earlier one (counting copied
    /// files can take a moment).
    private let clipQueue = DispatchQueue(label: "uulan.host.clipboard", qos: .userInitiated)
    private var announcedLocalFiles = false
    /// Bumped by every copy from either side: a picture fetched for an older one is dropped.
    private var remoteClipGen: UInt64 = 0
    // Main thread:
    private var remoteFiles: RemoteClipFilesOffer?
    private var remoteFilesChange = -1
    private var remoteClipCache: [UInt32: [String]] = [:]

    private static let macPasteLimit: UInt64 = 1 << 30

    /// `superScreen`: 超级屏 is on already, the session before left it.
    init(id: UInt64, token: UInt32, peer: String, display: DisplayInfo, displays: [DisplayInfo], home: CFUUID?,
         superScreen: SuperScreen?, viewerScreen: (Int, Int, Int)?, viewerFps: Int, standIn: VirtualScreen.Spec, secondScreen: Bool) {
        self.id = id
        self.token = token
        self.peer = peer
        self.display = display
        self.displays = displays
        self.home = home
        self.superScreen = superScreen
        self.viewerScreen = viewerScreen
        self.viewerFps = viewerFps
        self.standIn = standIn
        self.secondScreen = secondScreen
        clockOffset = Clock.nowUs() &- uulan_hs_now_us()
    }

    static func uuid(_ display: CGDirectDisplayID) -> CFUUID? {
        CGDisplayCreateUUIDFromDisplayID(display)?.takeRetainedValue()
    }

    private var isLive: Bool {
        lock.lock(); defer { lock.unlock() }
        return !stopped
    }

    // MARK: open / close

    /// Keeps the session's Wi-Fi off AWDL and the displays awake, and tells the viewer about
    /// the lock screen (which can't be captured).
    func begin(fd: Int32, holdsVirtual: Bool) {
        let hold = AwdlGuard.shared.hold(fd: fd, label: "session for \(peer)")
        let keepAwake = DisplayAwake(label: "remote session from \(peer)")
        let dnc = DistributedNotificationCenter.default()
        let id = self.id, token = self.token
        let lockObs = dnc.addObserver(
            forName: NSNotification.Name("com.apple.screenIsLocked"), object: nil, queue: .main
        ) { [weak self] _ in
            guard let self, self.isLive else { return }
            log("host: macOS screen locked during session")
            let msg = "对方 Mac 已锁屏：受系统安全限制，锁屏界面无法被普通应用捕获，请在那台 Mac 上解锁后继续"
            msg.withCString { uulan_host_notice(token, $0) }
        }
        let unlockObs = dnc.addObserver(
            forName: NSNotification.Name("com.apple.screenIsUnlocked"), object: nil, queue: .main
        ) { [weak self] _ in
            guard let self, self.isLive else { return }
            log("host: macOS screen unlocked, requesting keyframe")
            uulan_hs_keyframe(id)
        }
        let layoutObs = NotificationCenter.default.addObserver(
            forName: NSApplication.didChangeScreenParametersNotification, object: nil, queue: .main
        ) { _ in uulan_hs_displays_changed(id) }
        lock.lock()
        awdl = hold
        awake = keepAwake
        holdsVirtualScreen = holdsVirtual
        lockObservers = [lockObs, unlockObs]
        layoutObserver = layoutObs
        lock.unlock()
    }

    func close() {
        lock.lock()
        if stopped { lock.unlock(); return }
        stopped = true
        let cap = capture, enc = encoder, inj = input, cm = cursor, cb = clipboard, aw = awdl, ka = awake
        let virtual = holdsVirtualScreen, now = leaving, obs = lockObservers, layout = layoutObserver, gathered = superScreen
        capture = nil; encoder = nil; input = nil; cursor = nil; clipboard = nil; awdl = nil; awake = nil
        holdsVirtualScreen = false; lockObservers = []; layoutObserver = nil; superScreen = nil; streamed = nil
        lock.unlock()
        for o in obs { DistributedNotificationCenter.default().removeObserver(o) }
        if let layout { NotificationCenter.default.removeObserver(layout) }
        cm?.stop()
        cb?.stop()
        withdrawRemoteFiles(clearPasteboard: true)
        onMain { [self] in remoteClipCache.removeAll() }
        sink.set(nil)
        cap?.stop()
        enc?.invalidate()
        inj?.releaseAll()
        aw?.release()
        ka?.release()
        gathered?.end()
        if virtual { VirtualScreen.release(now: now) }
    }

    func leave() {
        lock.lock(); leaving = true; lock.unlock()
    }

    // MARK: video

    /// Capture at the session size (`base`), encode at the stream size; for 4:2:0 the sink
    /// area-averages the picture down (crisp, ~+4 ms), otherwise WindowServer scales it.
    func startVideo(hevc: Bool, chroma444 want444: Bool, cursorInVideo: Bool, audio: Bool, regions: UInt32) throws -> [String: Any] {
        lock.lock()
        let wanted = superScreen?.id ?? displayID
        lock.unlock()
        // Right after a wake ScreenCaptureKit can take a moment to list the display again.
        var displays = try ScreenCapture.shareableDisplays()
        for _ in 0..<15 where !displays.contains(where: { $0.displayID == wanted }) {
            Thread.sleep(forTimeInterval: 0.2)
            displays = try ScreenCapture.shareableDisplays()
        }
        // (Never another display in place of a second screen's own.)
        guard let display = displays.first(where: { $0.displayID == wanted }) ?? (secondScreen ? nil : displays.first) else {
            throw HostError.capture(secondScreen ? "屏幕录制服务没有列出刚建的副屏" : "no displays (ScreenCaptureKit lists none)")
        }
        let id = self.id
        let (pw, ph) = displayPixelSize(display.displayID)
        var plan = [UInt32](repeating: 0, count: 6)
        guard uulan_hs_plan(id, UInt32(pw), UInt32(ph), VirtualScreen.spec(of: display.displayID) != nil, &plan) else {
            throw HostError.capture("session stopped during startup")
        }
        let (baseW, baseH) = (Int(plan[0]), Int(plan[1]))
        let (w, h) = (Int(plan[2]), Int(plan[3]))
        let fps = Int(plan[4]), kbps = Int(plan[5])

        let offset = clockOffset
        let conv = { (us: UInt64) -> UInt64 in us > offset ? us - offset : 0 }
        let output: VideoEncoder.Output = { data, key, cap, encDone, fid in
            data.withUnsafeBufferPointer { b in
                uulan_hs_frame(id, b.baseAddress, b.count, key, conv(cap), conv(encDone), fid)
            }
        }
        var enc = try makeEncoder(width: w, height: h, fps: fps, kbps: kbps, hevc: hevc, chroma444: want444,
                                  regions: regions != 0, firstFrameId: 1, output: output)
        var actual444 = enc.chroma444
        var regionsOn = enc is RegionEncoder
        sink.set(enc)
        let inj = InputInjector(displayID: display.displayID, scrollScale: 0.4)

        let sink = self.sink
        let scaler = actual444 ? nil : Downscaler()
        let cap = ScreenCapture { pb, pts, us in
            guard let enc = sink.get() else { return }
            if CVPixelBufferGetWidth(pb) == enc.width && CVPixelBufferGetHeight(pb) == enc.height {
                enc.submit(pb, pts: pts, captureUs: us)
            } else if CVPixelBufferGetPixelFormatType(pb) == kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
                      let small = scaler?.scale(pb, width: enc.width, height: enc.height) {
                enc.submit(small, pts: pts, captureUs: us)
            }
        }
        cap.onResumed = { uulan_hs_keyframe(id) }
        cap.onStoppedByUser = {
            DispatchQueue.global(qos: .userInitiated).async {
                uulan_hs_fail(id, "screen capture stopped from the screen-sharing menu", ViewerReason.stoppedFromMenu, false)
            }
        }
        if audio {
            cap.onAudio = { [weak self] pcm, ch, rate, us in
                guard let self, self.audioWanted else { return }
                pcm.withUnsafeBufferPointer { b in
                    uulan_hs_audio(id, b.baseAddress, b.count, UInt8(clamping: ch), UInt32(rate), conv(us))
                }
            }
        }
        goOnCovered(cap, hidePointer: !cursorInVideo)
        do {
            try cap.start(display: display, width: baseW, height: baseH, fps: fps, showCursor: cursorInVideo,
                          audio: audio, chroma444: actual444)
            if regionsOn && actual444 && cap.pixelFormat == kCVPixelFormatType_32BGRA {
                // No planar samples for comparison. Keep the normal BGRA
                // path and acknowledge plain video before accepting any frames.
                sink.set(nil)
                enc.invalidate()
                enc = try makeEncoder(width: w, height: h, fps: fps, kbps: kbps, hevc: hevc, chroma444: true,
                                      regions: false, firstFrameId: 1, output: output)
                actual444 = enc.chroma444
                regionsOn = false
                sink.set(enc)
                cap.reemitLastFrameIfIdle()
            }
        } catch {
            sink.set(nil)
            cap.stop()
            enc.invalidate()
            throw error
        }

        lock.lock()
        let late = stopped
        if !late {
            capture = cap
            encoder = enc
            input = inj
            self.output = output
            self.hevc = hevc
            self.chroma444 = actual444
            self.regions = regionsOn
            self.cursorInVideo = cursorInVideo
            self.hasDownscaler = scaler != nil
            streamed = display.displayID
            nativeW = pw; nativeH = ph; widthPts = Int(CGDisplayBounds(display.displayID).width)
            curW = w; curH = h; curFps = fps; curKbps = kbps
        }
        lock.unlock()
        if late {
            sink.set(nil)
            cap.stop()
            enc.invalidate()
            throw HostError.capture("session stopped during startup")
        }
        if (w, h) != (baseW, baseH) && captureScales(cap) {
            cap.updateSize(width: w, height: h)
        }
        let codec = (hevc ? "HEVC" : "H.264") + (actual444 ? " 4:4:4" : "") + (regionsOn ? " regions" : "")
        return [
            "native": [pw, ph], "base": [baseW, baseH], "size": [w, h],
            "hevc": hevc, "chroma_444": actual444, "regions": regionsOn,
            "encoder": "VideoToolbox \(codec)", "adapter": self.display.name,
        ]
    }

    /// The encoder for the stream; region updates fall back to plain video (the viewer takes both).
    private func makeEncoder(width w: Int, height h: Int, fps: Int, kbps: Int, hevc: Bool, chroma444: Bool, regions: Bool,
                             firstFrameId: UInt32, output: @escaping VideoEncoder.Output) throws -> FrameEncoder {
        let id = self.id
        let offset = clockOffset
        var enc: FrameEncoder?
        if regions {
            do {
                enc = try RegionEncoder(id: id, width: w, height: h, fps: fps, bitrateKbps: kbps, hevc: hevc, chroma444: chroma444,
                                        firstFrameId: firstFrameId,
                                        engineUs: { $0 > offset ? $0 - offset : 0 })
            } catch where firstFrameId == 1 || !chroma444 {
                // Later on a 4:4:4 viewer expects these pictures, not plain 4:4:4 ones.
                log("region updates unavailable (\(error)), plain video instead")
            }
        }
        let e = try enc ?? VideoEncoder(width: w, height: h, fps: fps, bitrateKbps: kbps, hevc: hevc, chroma444: chroma444,
                                        firstFrameId: firstFrameId, output: output)
        e.sendBacklogUs = { uulan_hs_backlog_us(id) }
        return e
    }

    /// Whether WindowServer scales the capture to the stream size (rather than the sink).
    private func captureScales(_ cap: ScreenCapture) -> Bool {
        Downscaler.fastScale || chroma444 || !hasDownscaler || cap.pixelFormat != kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange
    }

    private var audioWanted: Bool {
        lock.lock(); defer { lock.unlock() }
        return audioOn
    }

    func setAudio(_ on: Bool) {
        lock.lock(); audioOn = on; lock.unlock()
    }

    func setRate(fps: Int, kbps: Int) {
        lock.lock()
        let cap = capture, enc = encoder
        let fpsChanged = fps != curFps
        curFps = fps; curKbps = kbps
        lock.unlock()
        if fpsChanged { cap?.updateFps(fps) }
        enc?.updateRate(fps: fps, bitrateKbps: kbps)
    }

    /// A new encoder at `w`×`h`, frame ids going on; the engine hears (uulan_hs_announce) before
    /// its first frame can be sent.
    func resize(width w: Int, height h: Int, fps: Int, kbps: Int) throws {
        replacing.lock()
        defer { replacing.unlock() }
        lock.lock()
        let old = self.encoder, cap = self.capture, output = self.output, hevc = self.hevc, want444 = self.chroma444
        let regions = self.regions
        lock.unlock()
        guard let old, let cap, let output else { return }
        // Stop feeding the old encoder, let it finish, and continue its frame ids.
        sink.set(nil)
        old.invalidate()
        let firstId = old.nextId
        // On failure the engine ends the session.
        let enc = try makeEncoder(width: w, height: h, fps: fps, kbps: kbps, hevc: hevc, chroma444: want444,
                                  regions: regions, firstFrameId: firstId, output: output)
        let id = self.id
        lock.lock()
        if stopped { lock.unlock(); enc.invalidate(); return }
        encoder = enc
        // (4:2:0 tries region updates again at the next size.)
        if enc.chroma444 { self.regions = enc is RegionEncoder }
        chroma444 = enc.chroma444
        curW = w; curH = h; curFps = fps; curKbps = kbps
        lock.unlock()
        uulan_hs_announce(id, firstId, enc.chroma444)
        cap.updateFps(fps)
        if captureScales(cap) {
            cap.updateSize(width: w, height: h)
        }
        sink.set(enc)
    }

    /// Nothing is captured until `moveVideo`: the display in the picture is gone, or about to go.
    private func pauseVideo(_ cap: ScreenCapture) {
        lock.lock(); streamed = nil; lock.unlock()
        cap.pause()
    }

    /// The (paused) capture goes on with `display`: a new encoder at its full size, frame ids going
    /// on; the engine hears (uulan_hs_switched) before its first frame, and fits the size to the
    /// viewer's window next.
    private func moveVideo(to display: CGDirectDisplayID) throws {
        replacing.lock()
        defer { replacing.unlock() }
        lock.lock()
        let old = self.encoder, cap = self.capture, output = self.output, hevc = self.hevc, want444 = self.chroma444
        let regions = self.regions, fps = curFps, kbps = curKbps
        lock.unlock()
        guard let old, let cap, let output else { throw HostError.capture("no video to move") }
        let id = self.id
        let (pw, ph) = displayPixelSize(display)
        var plan = [UInt32](repeating: 0, count: 6)
        guard uulan_hs_plan(id, UInt32(pw), UInt32(ph), VirtualScreen.spec(of: display) != nil, &plan) else { throw HostError.capture("the session is over") }
        let (w, h) = (Int(plan[0]), Int(plan[1]))
        sink.set(nil)
        old.invalidate()
        let firstId = old.nextId
        let enc = try makeEncoder(width: w, height: h, fps: fps, kbps: kbps, hevc: hevc, chroma444: want444,
                                  regions: regions, firstFrameId: firstId, output: output)
        let inj = InputInjector(displayID: display, scrollScale: 0.4)
        lock.lock()
        if stopped { lock.unlock(); enc.invalidate(); throw HostError.capture("the session is over") }
        let before = input
        encoder = enc
        input = inj
        if enc.chroma444 { self.regions = enc is RegionEncoder }
        chroma444 = enc.chroma444
        nativeW = pw; nativeH = ph; widthPts = Int(CGDisplayBounds(display).width)
        curW = w; curH = h
        lock.unlock()
        before?.releaseAll()
        uulan_hs_switched(id, firstId, UInt32(pw), UInt32(ph), UInt32(w), UInt32(h), enc.chroma444)
        sink.set(enc)
        try cap.resume(on: display, width: w, height: h, fps: fps)
        lock.lock(); streamed = display; lock.unlock()
    }

    // MARK: displays that come and go

    /// The display the session is for, if it is there.
    private func homeDisplay() -> CGDirectDisplayID? {
        if VirtualScreen.forced { return DisplayWake.isOnline(displayID) ? displayID : nil }
        guard let home else { return nil }
        let there = VirtualScreen.streamableDisplays()
        return there.first { $0 == displayID && Self.uuid($0) == home } ?? there.first { Self.uuid($0) == home }
    }

    private func mainDisplay() -> CGDirectDisplayID? {
        let there = VirtualScreen.streamableDisplays()
        return there.first { CGDisplayIsMain($0) != 0 } ?? there.first
    }

    /// The virtual one this session holds in place of a real one, if it is there.
    private func standInDisplay() -> CGDirectDisplayID? {
        lock.lock()
        let holds = holdsVirtualScreen
        lock.unlock()
        guard holds, let v = VirtualScreen.shared, DisplayWake.isOnline(v) else { return nil }
        return v
    }

    /// Where the picture comes from (nil: that display is gone), and whether the display the session
    /// is for and any real one are there. One in the picture that changed its mode is streamed anew
    /// at its new size: the stream would show it squeezed in. Nil for a second screen, whose picture
    /// stays on the display made for it.
    func look() -> (on: Place?, home: Bool, real: Bool)? {
        if secondScreen { return nil }
        let there = VirtualScreen.streamableDisplays(), home = homeDisplay()
        lock.lock()
        let now = streamed, cap = capture, was = (nativeW, nativeH, widthPts)
        lock.unlock()
        var on: Place?
        if let now {
            if now == home {
                on = .home
            } else if there.contains(now) {
                on = .other
            } else if VirtualScreen.isStandIn(now) && DisplayWake.isOnline(now) {
                on = .virtual
            }
        }
        if let now, on != nil, let cap {
            let (w, h) = displayPixelSize(now), points = Int(CGDisplayBounds(now).width)
            if (w, h, points) != was {
                log("display \(now) is \(w)x\(h) now, \(points) points wide; was \(was.0)x\(was.1), \(was.2)")
                pauseVideo(cap)
                do { try moveVideo(to: now) } catch { log("it could not be streamed anew: \(error)") }
            }
        }
        return (on, home != nil, !there.isEmpty)
    }

    /// The picture goes on from there: `virtual` makes that one first, the others let it go. Blocks
    /// until it does.
    func goTo(_ place: Place) throws {
        lock.lock()
        let cap = capture
        lock.unlock()
        guard let cap else { throw HostError.capture("no video to move") }
        if place == .virtual {
            // (Held already: macOS has dropped it.)
            dropVirtualScreen()
            let made = VirtualScreen.acquire(standIn)
            lock.lock()
            let late = stopped
            holdsVirtualScreen = !late && made != nil
            lock.unlock()
            guard !late else {
                if made != nil { VirtualScreen.release() }
                throw HostError.capture("the session is over")
            }
            // Rather macOS's placeholder than no picture.
            guard let to = made ?? VirtualScreen.activeDisplays().first(where: VirtualScreen.isPlaceholder) else {
                throw HostError.capture("macOS 没有建出虚拟显示器")
            }
            pauseVideo(cap)
            try moveVideo(to: to)
            return
        }
        let find = { [self] in place == .home ? homeDisplay() : mainDisplay() }
        guard find() != nil else { throw HostError.capture("显示器又断开了") }
        // The virtual one goes first: macOS moves its windows to the real one, which shows them all
        // when the picture is there.
        pauseVideo(cap)
        dropVirtualScreen()
        guard let to = find() else { throw HostError.capture("显示器又断开了") }
        try moveVideo(to: to)
    }

    private func dropVirtualScreen() {
        lock.lock()
        let had = holdsVirtualScreen
        holdsVirtualScreen = false
        lock.unlock()
        if had { VirtualScreen.release(now: true) }
    }

    func requestKeyframe() {
        lock.lock()
        let enc = encoder, cap = capture
        lock.unlock()
        enc?.requestKeyframe()
        cap?.reemitLastFrameIfIdle()
    }

    /// captured, encoded, superseded, dropped, keyframes, then waiting for the encoder, in the
    /// encoder and the capture delay (count, sum, avg, p95, max each), then how often the screen
    /// changed plus one (0: the capture can't tell).
    func stats() -> [UInt64] {
        lock.lock()
        let enc = encoder, cap = capture
        lock.unlock()
        var a = [UInt64](repeating: 0, count: 21)
        if let c = cap?.takeIntervalStats() {
            a[0] = UInt64(c.frames)
            a[20] = c.desktop.map { UInt64($0) + 1 } ?? 0
            a[15] = UInt64(c.frames); a[16] = c.delaySumUs; a[17] = c.delayAvgUs; a[18] = c.delayP95Us; a[19] = c.delayMaxUs
        }
        if let e = enc?.takeIntervalStats() {
            a[1] = UInt64(e.encoded); a[2] = UInt64(e.superseded); a[3] = UInt64(e.dropped); a[4] = UInt64(e.keyframes)
            for (i, s) in [(5, e.encQueue), (10, e.encode)] {
                a[i] = UInt64(s.count); a[i + 1] = s.sumUs; a[i + 2] = s.avgUs; a[i + 3] = s.p95Us; a[i + 4] = s.maxUs
            }
        }
        return a
    }

    func stopVideo() {
        lock.lock()
        let cap = capture, enc = encoder
        capture = nil; encoder = nil
        lock.unlock()
        sink.set(nil)
        cap?.stop()
        enc?.invalidate()
    }

    // MARK: input

    var injector: InputInjector? {
        lock.lock(); defer { lock.unlock() }
        return input
    }

    // MARK: pointer

    /// `scale`: stream pixels per display pixel; CursorMonitor wants them per point.
    private func pointScale(_ scale: Float) -> Double {
        lock.lock(); defer { lock.unlock() }
        return Double(scale) * Double(max(1, nativeW)) / Double(max(1, widthPts))
    }

    func startCursor(scale: Float) {
        let id = self.id
        let cm = CursorMonitor(scale: pointScale(scale)) { t, p in
            p.withUnsafeBufferPointer { b in uulan_hs_send(id, t, b.baseAddress, b.count) }
        }
        lock.lock()
        let late = stopped
        if !late { cursor = cm }
        lock.unlock()
        if !late { cm.start() }
    }

    func setCursorScale(_ scale: Float) {
        let s = pointScale(scale)
        lock.lock(); let cm = cursor; lock.unlock()
        cm?.updateScale(s)
    }

    func stopCursor() {
        lock.lock(); let cm = cursor; cursor = nil; lock.unlock()
        cm?.stop()
    }

    // MARK: pasteboard

    func startClipboard(files: Bool) {
        let id = self.id
        let cb = ClipboardSync(
            send: { [weak self] text in
                guard let self else { return }
                self.withdrawRemoteFiles(clearPasteboard: false)
                _ = self.takeAnnouncedLocalFiles()
                self.clipQueue.async { text.withCString { uulan_hs_copied_text(id, $0) } }
            },
            sendFiles: !files ? nil : { [weak self] paths in
                guard let self else { return }
                self.withdrawRemoteFiles(clearPasteboard: false)
                self.setAnnouncedLocalFiles(true)
                guard let data = try? JSONSerialization.data(withJSONObject: paths) else { return }
                let json = String(decoding: data, as: UTF8.self)
                self.clipQueue.async { json.withCString { uulan_hs_copied_files(id, $0) } }
            },
            sendImage: !files ? nil : { [weak self] png in
                guard let self else { return }
                self.withdrawRemoteFiles(clearPasteboard: false)
                self.setAnnouncedLocalFiles(true)
                self.clipQueue.async {
                    png.withUnsafeBytes { b in
                        uulan_hs_copied_image(id, b.bindMemory(to: UInt8.self).baseAddress, b.count)
                    }
                }
            },
            onWithdrawLocalFiles: !files ? nil : { [weak self] in
                guard let self else { return }
                self.withdrawRemoteFiles(clearPasteboard: false)
                if self.takeAnnouncedLocalFiles() {
                    self.clipQueue.async { uulan_hs_copied_clear(id) }
                }
            },
            onLocalOverwrite: { [weak self] in
                self?.withdrawRemoteFiles(clearPasteboard: false)
            }
        )
        lock.lock()
        let late = stopped
        if !late { clipboard = cb }
        lock.unlock()
        if !late { cb.start() }
    }

    func stopClipboard() {
        lock.lock(); let cb = clipboard; clipboard = nil; lock.unlock()
        cb?.stop()
        withdrawRemoteFiles(clearPasteboard: true)
    }

    private var clip: ClipboardSync? {
        lock.lock(); defer { lock.unlock() }
        return clipboard
    }

    func applyText(_ text: String) {
        withdrawRemoteFiles()
        _ = takeAnnouncedLocalFiles()
        clip?.apply(text)
    }

    /// The viewer copied a picture: the generation its PNG must still have when it arrives.
    func beginImage() -> UInt64 {
        withdrawRemoteFiles(clearPasteboard: false)
        _ = takeAnnouncedLocalFiles()
        return bumpRemoteClipGen()
    }

    func applyImage(gen: UInt64, png: Data) {
        guard isLive, gen == currentRemoteClipGen() else { return }
        if clip?.applyImage(png: png) == true {
            log("host: put the picture copied on the viewer on the pasteboard")
        }
    }

    /// Files copied on the viewer: offered on the pasteboard, fetched over the file connection
    /// when something pastes them.
    func offerFiles(_ clip: [String: Any]) {
        let tops = clip["tops"] as? [[Any]] ?? []
        guard !tops.isEmpty, let clipId = (clip["id"] as? NSNumber)?.uint32Value, clipId != 0 else {
            withdrawRemoteFiles()
            return
        }
        let label = clip["label"] as? String ?? "\(tops.count) 项"
        let token = self.token
        if let total = (clip["total"] as? NSNumber)?.uint64Value, total > Self.macPasteLimit {
            withdrawRemoteFiles()
            let msg = "复制的\(label)（\(Self.formatBytes(total))）超过 Mac 访达直接粘贴上限（1 GB），请拖拽到窗口或使用「发送文件…」"
            log("host: \(msg)")
            msg.withCString { uulan_host_notice(token, $0) }
            return
        }
        let gen = bumpRemoteClipGen()
        DispatchQueue.main.async { [weak self] in
            guard let self, self.isLive, gen == self.currentRemoteClipGen(), let cb = self.clip else { return }
            self.remoteFiles?.withdraw()
            let offer = RemoteClipFilesOffer(
                clipId: clipId,
                count: tops.count,
                preCachedPaths: self.remoteClipCache[clipId],
                fetcher: { cid in ViewerSession.fetchHostClip(token: token, clip: cid) },
                onFetched: { [weak self] cid, paths in
                    DispatchQueue.main.async { self?.remoteClipCache[cid] = paths }
                },
                onError: { err in
                    "粘贴失败：\(err)".withCString { uulan_host_notice(token, $0) }
                }
            )
            let pb = NSPasteboard.general
            offer.put(on: pb)
            self.remoteFiles = offer
            self.remoteFilesChange = pb.changeCount
            cb.markOwn(stagedFiles: true)
            log("host: offered \(label) copied on viewer (clip \(clipId))")
        }
    }

    /// Files the viewer pasted, staged here: onto the pasteboard (not announced back); Rust
    /// presses ⌘V once this returns.
    func pasteFiles(_ paths: [String]) {
        let cb = clip
        _ = onMainWait(3, false) { [self] () -> Bool in
            withdrawRemoteFiles(clearPasteboard: false)
            let pb = NSPasteboard.general
            pb.clearContents()
            pb.writeObjects(paths.map { URL(fileURLWithPath: $0) as NSURL })
            cb?.markOwn(stagedFiles: true)
            log("pasting \(paths.count) item(s) from the viewer")
            return true
        }
    }

    /// What is copied here, for the viewer to fetch: {"paths": [...]} or {"error": "..."}.
    func copiedFiles() -> [String: Any] {
        onMainWait(3, ["error": "对方 Mac 没有及时读出剪贴板，请再试一次"] as [String: Any]) { [self] () -> [String: Any] in
            // The viewer's own files, offered here: not to be sent back.
            if remoteFilesChange >= 0 && NSPasteboard.general.changeCount == remoteFilesChange {
                return ["error": "对方剪贴板里现在是你这台电脑刚复制的文件：要传给对方，直接在对方 Mac 里按 ⌘V 粘贴；要接收对方的文件，先在对方访达里选中它按 ⌘C"]
            }
            let urls = NSPasteboard.general.readObjects(forClasses: [NSURL.self],
                                                        options: [.urlReadingFileURLsOnly: true]) as? [URL]
            let paths = (urls ?? []).map(\.path)
            log("viewer asked for the copied files: \(paths.count) item(s)")
            return ["paths": paths]
        }
    }

    func withdrawRemoteFiles(clearPasteboard: Bool = true) {
        _ = bumpRemoteClipGen()
        onMain { [weak self] in
            guard let self else { return }
            self.remoteFiles?.withdraw()
            self.remoteFiles = nil
            if clearPasteboard && self.remoteFilesChange >= 0 {
                let pb = NSPasteboard.general
                if pb.changeCount == self.remoteFilesChange {
                    pb.clearContents()
                }
            }
            self.remoteFilesChange = -1
        }
    }

    private func bumpRemoteClipGen() -> UInt64 {
        lock.lock(); defer { lock.unlock() }
        remoteClipGen &+= 1
        return remoteClipGen
    }

    private func currentRemoteClipGen() -> UInt64 {
        lock.lock(); defer { lock.unlock() }
        return remoteClipGen
    }

    private func setAnnouncedLocalFiles(_ v: Bool) {
        lock.lock(); announcedLocalFiles = v; lock.unlock()
    }

    private func takeAnnouncedLocalFiles() -> Bool {
        lock.lock(); defer { lock.unlock() }
        let was = announcedLocalFiles
        announcedLocalFiles = false
        return was
    }

    private static func formatBytes(_ b: UInt64) -> String {
        let d = Double(b)
        if d < 1024 { return "\(b) B" }
        if d < 1024 * 1024 { return String(format: "%.1f KB", d / 1024) }
        if d < 1024 * 1024 * 1024 { return String(format: "%.1f MB", d / 1024 / 1024) }
        return String(format: "%.2f GB", d / 1024 / 1024 / 1024)
    }

    // MARK: privacy screen

    /// Puts the windows up, left out of the capture. Nil when it worked, else why not.
    func cover(image: Data?) -> String? {
        lock.lock()
        let cap = capture, hidePointer = !cursorInVideo
        lock.unlock()
        guard let cap else { return "no capture to leave the windows out of" }
        let sem = DispatchSemaphore(value: 0)
        let result = ResultBox<String?>("timed out putting the windows up")
        let gaveUp = ResultBox(false)
        // Main thread.
        let finish = { (r: String?) in
            if gaveUp.get() {
                // Too late: the engine took it as failed, so the cover must not stay up.
                if r == nil { Self.hideCover(cap) }
                return
            }
            result.set(r)
            sem.signal()
        }
        onMain {
            let ps = PrivacyScreen.shared
            Self.leaveNewWindowsOut(of: cap)
            ps.onHotkey = { uulan_hs_privacy_hotkey() }
            cap.setExcludedWindows(ps.prepare(hidePointer: hidePointer, imageData: image)) { ok in
                DispatchQueue.main.async {
                    if ok {
                        ps.reveal()
                        finish(nil)
                    } else {
                        Self.hideCover(cap)
                        finish("could not leave the windows out of the capture")
                    }
                }
            }
        }
        if sem.wait(timeout: .now() + 5) == .timedOut {
            // The main thread decides: finish() either ran before this or sees gaveUp.
            return onMainWait(3, result.get()) { () -> String? in
                gaveUp.set(true)
                return result.get()
            }
        }
        return result.get()
    }

    /// The capture that leaves the cover's windows out. On the main thread.
    private static weak var coveredFrom: ScreenCapture?

    /// The cover's windows for a new layout are seen once `cap` leaves them out. Main thread.
    private static func leaveNewWindowsOut(of cap: ScreenCapture) {
        let ps = PrivacyScreen.shared
        coveredFrom = cap
        ps.onLayoutChange = { ids in
            cap.setExcludedWindows(ids) { ok in
                DispatchQueue.main.async {
                    // (Else its session is over: the cover is off, or the next one's.)
                    guard coveredFrom === cap else { return }
                    if ok {
                        ps.reveal()
                    } else {
                        // The new windows would show in the stream: take the cover down.
                        log("privacy screen: could not leave the new windows out of the capture")
                        uulan_hs_privacy_hotkey()
                    }
                }
            }
        }
    }

    fileprivate static func hideCover(_ cap: ScreenCapture?) {
        let ps = PrivacyScreen.shared
        ps.hide()
        coveredFrom = nil
        ps.onLayoutChange = nil
        ps.onHotkey = nil
        cap?.setExcludedWindows([]) { _ in }
    }

    func uncover() {
        lock.lock(); let cap = capture; lock.unlock()
        onMain { Self.hideCover(cap) }
    }

    /// The session ends, but its viewer is connecting again: the cover, the dark displays and 超级屏
    /// stay as they are for the next one (`ls_hs_open`). Nil: there is no cover.
    fileprivate func leavePrivacy() -> KeptPrivacy? {
        let covered = onMainWait(3, false) { () -> Bool in
            let ps = PrivacyScreen.shared
            guard ps.isShown else { return false }
            // (Nothing is captured meanwhile.)
            Self.coveredFrom = nil
            ps.onLayoutChange = { _ in ps.reveal() }
            ps.reveal()
            return true
        }
        guard covered else { return nil }
        lock.lock(); defer { lock.unlock() }
        let standIn = superScreen != nil && holdsVirtualScreen
        defer {
            superScreen = nil
            if standIn { holdsVirtualScreen = false }
        }
        return KeptPrivacy(superScreen: superScreen, home: home, display: display, displays: displays, standIn: standIn)
    }

    /// If the session before left its cover up: left out of `cap`, which is about to start.
    private func goOnCovered(_ cap: ScreenCapture, hidePointer: Bool) {
        onMainWait(3, ()) {
            let ps = PrivacyScreen.shared
            guard ps.isShown else { return }
            Self.leaveNewWindowsOut(of: cap)
            ps.goOn(hidePointer: hidePointer)
            cap.setExcludedWindows(ps.windowIDs) { _ in }
        }
    }

    func setPrivacyImage(_ image: Data?) {
        onMain { PrivacyScreen.shared.updateImage(image) }
    }

    /// 熄屏 on or off; whether the displays are dark now.
    func setDark(_ on: Bool) -> Bool {
        onMainWait(3, false) { () -> Bool in
            let ps = PrivacyScreen.shared
            ps.setDark(on)
            return ps.isDark
        }
    }

    /// 超级屏: the real displays dark, all windows on one virtual display `size` big (pixels, scale
    /// %; 0 × 0: the viewer's screen), streamed instead. On already: at another size now. When it
    /// throws it is off, and the displays are lit.
    func startSuperScreen(_ size: (Int, Int, Int)) throws {
        lock.lock()
        let cap = capture, old = superScreen
        lock.unlock()
        guard let cap else { throw HostError.capture("no video to move") }
        let spec = Self.superSpec(size, viewerScreen, viewerFps)
        // Dark first: nothing of the change shows here.
        guard setDark(true) else { throw HostError.capture("the displays did not go dark") }
        do {
            if let old, old.keep() {
                let same = old.spec == spec
                if !same { pauseVideo(cap) }
                if old.resize(to: spec, size: size) {
                    if !same { try moveVideo(to: old.id) }
                    return
                }
            }
            // (Its virtual display is gone, or can't be that size: another one.)
            old?.end()
            let s = try SuperScreen(spec, size: size) { pauseVideo(cap) }
            lock.lock()
            let late = stopped
            if !late { superScreen = s }
            lock.unlock()
            guard !late else { s.end(); throw HostError.capture("the session is over") }
            try moveVideo(to: s.id)
        } catch {
            endSuperScreen(stream: true)
            _ = setDark(false)
            throw error
        }
    }

    fileprivate static func superSpec(_ size: (Int, Int, Int), _ viewer: (Int, Int, Int)?, _ fps: Int) -> VirtualScreen.Spec {
        VirtualScreen.spec(screen: size.0 > 0 && size.1 > 0 ? size : viewer, reqW: 0, reqH: 0, fps: fps)
    }

    /// The displays back as they were, and (`stream`: the session goes on) the video on the
    /// session's own again.
    func endSuperScreen(stream: Bool) {
        lock.lock()
        let s = superScreen, cap = capture
        superScreen = nil
        lock.unlock()
        // (A failed start has paused the capture, too.)
        guard s != nil || cap?.isPaused == true else { return }
        if let cap { pauseVideo(cap) }
        s?.end()
        guard stream, cap != nil else { return }
        do {
            if let v = standInDisplay(), VirtualScreen.forced || mainDisplay() == nil {
                // (The viewer may have come back on another screen meanwhile.)
                VirtualScreen.fit(standIn)
                try moveVideo(to: v)
            } else {
                try goTo(homeDisplay() != nil ? .home : mainDisplay() != nil ? .other : .virtual)
            }
        } catch {
            log("super screen: the session's display could not be streamed again: \(error)")
            uulan_hs_fail(id, "super screen off: \(error)", ViewerReason.forError(error, when: "恢复显示器时"), true)
        }
    }

    /// Looked at once in a while during 超级屏: false if its virtual display is gone.
    func keepSuperScreen() -> Bool {
        lock.lock()
        let s = superScreen
        lock.unlock()
        return s?.keep() ?? true
    }
}

// MARK: - C interface (Rust → Swift)

/// The displays: JSON [{id, w, h, main, name}] (main first).
@_cdecl("ls_hs_displays")
public func ls_hs_displays() -> UnsafeMutablePointer<CChar>? { jsonCString(any: jsonList(DisplayInfo.all())) }

private func jsonList(_ displays: [DisplayInfo]) -> [[String: Any]] {
    displays.map { ["id": Int($0.id), "w": $0.pixelWidth, "h": $0.pixelHeight, "main": $0.isMain, "name": $0.name] }
}

/// A viewer's session: wakes the display it wants (or makes a virtual one if this Mac has none)
/// and picks it. `goOn`: with what `ls_hs_privacy_keep` kept. `deviceId` not NULL: a second screen
/// (副屏), on a virtual display of that device's. JSON {display_id, displays} (as ls_hs_displays) or
/// {error, status} (free with ls_free).
@_cdecl("ls_hs_open")
public func ls_hs_open(_ id: UInt64, _ token: UInt32, _ fd: Int32, _ peer: UnsafePointer<CChar>?, _ displayId: UInt32,
                       _ reqW: UInt32, _ reqH: UInt32, _ fps: UInt32, _ sw: UInt16, _ sh: UInt16, _ sc: UInt16,
                       _ goOn: Bool, _ deviceId: UnsafePointer<CChar>?, _ deviceName: UnsafePointer<CChar>?)
    -> UnsafeMutablePointer<CChar>? {
    let peerStr = peer.map { String(cString: $0) } ?? "?"
    let kept = goOn ? takeKept() : nil
    var gathered = kept?.superScreen
    let device = deviceId.map { VirtualScreen.Device(id: String(cString: $0), name: deviceName.map { String(cString: $0) } ?? "") }
    // A display asleep on idle can't be captured: wake it, as a key press at the Mac would.
    let first = gathered?.id ?? displayId
    if DisplayWake.sleeping(first) {
        if let waited = DisplayWake.wake(first) {
            log(String(format: "display was asleep: woke it in %.0f ms", waited * 1000))
        } else {
            log("display was asleep and did not wake within 5 s")
        }
    }
    // No display of its own (its monitor dropped off in deep standby, or is unplugged): stream a
    // virtual one the size of the viewer's screen, not macOS's 1080p 60 Hz placeholder.
    let screen: (Int, Int, Int)? = sw > 0 && sh > 0 ? (Int(sw), Int(sh), Int(sc)) : nil
    let standIn = VirtualScreen.spec(screen: screen, reqW: Int(reqW), reqH: Int(reqH), fps: Int(fps))
    let open = { (display: DisplayInfo, displays: [DisplayInfo], home: CFUUID?, virtual: Bool) -> UnsafeMutablePointer<CChar>? in
        let s = HostSessionAdapter(id: id, token: token, peer: peerStr, display: display, displays: displays, home: home,
                                   superScreen: gathered, viewerScreen: screen, viewerFps: Int(fps), standIn: standIn,
                                   secondScreen: device != nil)
        s.begin(fd: fd, holdsVirtual: virtual)
        sessionsLock.lock(); sessions[id] = s; sessionsLock.unlock()
        kept?.awake.release()
        return jsonCString(["display_id": Int(display.id), "displays": jsonList(displays)])
    }
    if let s = gathered, let kept {
        // (Another monitor of the viewer's, or another frame rate: the virtual display follows.)
        let spec = HostSessionAdapter.superSpec(s.size, screen, Int(fps))
        do {
            if !s.keep() { throw HostError.capture("its virtual display is gone") }
            if !s.resize(to: spec, size: s.size) { throw HostError.capture("its virtual display can't be \(spec)") }
            // For after it, the viewer may have picked another display.
            let other = kept.displays.first { $0.id == displayId && DisplayWake.isOnline($0.id) }
            return open(other ?? kept.display, kept.displays, other.map { HostSessionAdapter.uuid($0.id) } ?? kept.home, kept.standIn)
        } catch {
            log("super screen: off, \(error)")
            gathered = nil
            s.end()
            onMainWait(3, ()) { PrivacyScreen.shared.setDark(false) }
            if kept.standIn { VirtualScreen.release() }
        }
    }
    var virtualId: CGDirectDisplayID?
    if let device {
        let spec = SecondScreen.spec(screen: screen ?? (1920, 1080, 100), fps: Int(fps), device: device)
        virtualId = VirtualScreen.acquire(spec)
        guard virtualId != nil else {
            log("second screen: no virtual display for \(spec)")
            return jsonCString(["error": ViewerReason.noVirtualDisplay, "status": 3])
        }
    } else if VirtualScreen.realDisplays().isEmpty || VirtualScreen.forced {
        virtualId = VirtualScreen.acquire(standIn)
        if let v = virtualId {
            log("no display of its own: streaming virtual display \(v) (viewer screen \(screen.map { "\($0.0)x\($0.1) @\($0.2)%" } ?? "unknown"))")
        }
    }
    let displays = DisplayInfo.all()
    let chosen = virtualId.flatMap { v in displays.first { $0.id == v } }
        ?? displays.first { $0.id == displayId } ?? displays.first { $0.isMain } ?? displays.first
    guard let chosen else {
        if virtualId != nil { VirtualScreen.release() }
        if kept != nil { onMain { HostSessionAdapter.hideCover(nil) } }
        log("failed to start: no display (online \(DisplayWake.onlineDisplays().count))")
        return jsonCString(["error": ViewerReason.noDisplay, "status": 3])
    }
    // (It is for a virtual one only when testing: that one stays.)
    let real = VirtualScreen.spec(of: chosen.id) == nil || VirtualScreen.forced
    return open(chosen, displays, real ? HostSessionAdapter.uuid(chosen.id) : nil, virtualId != nil)
}

/// Which displays are there and where the picture comes from: bit 0 the session is there, 1 the
/// display it is for, 2 any real one; from bit 8 the picture's `Place` (0: its display is gone).
@_cdecl("ls_hs_look")
public func ls_hs_look(_ id: UInt64) -> UInt32 {
    guard let l = session(id)?.look() else { return 0 }
    return 1 | (l.home ? 2 : 0) | (l.real ? 4 : 0) | ((l.on?.rawValue ?? 0) << 8)
}

/// The picture goes on from `place`. Blocks until it does. NULL, or JSON {error, viewer}.
@_cdecl("ls_hs_go_to")
public func ls_hs_go_to(_ id: UInt64, _ place: UInt32) -> UnsafeMutablePointer<CChar>? {
    guard let s = session(id), let to = HostSessionAdapter.Place(rawValue: place) else {
        return jsonCString(["error": "the session is over", "viewer": ViewerReason.replaced])
    }
    do {
        try s.goTo(to)
        return nil
    } catch {
        return errorJSON(error, when: "切换显示器时")
    }
}

/// The session is over: everything it holds is let go.
@_cdecl("ls_hs_close")
public func ls_hs_close(_ id: UInt64) {
    sessionsLock.lock()
    let s = sessions.removeValue(forKey: id)
    sessionsLock.unlock()
    s?.close()
}

/// Capture + encode. JSON {native, base, size: [w, h], hevc, chroma_444, encoder, adapter} or
/// {error, viewer}.
@_cdecl("ls_hs_video_start")
public func ls_hs_video_start(_ id: UInt64, _ hevc: Bool, _ chroma444: Bool, _ cursorInVideo: Bool, _ audio: Bool,
                              _ regions: UInt32) -> UnsafeMutablePointer<CChar>? {
    guard let s = session(id) else { return jsonCString(["error": "session stopped during startup", "viewer": ViewerReason.replaced]) }
    do {
        return jsonCString(try s.startVideo(hevc: hevc, chroma444: chroma444, cursorInVideo: cursorInVideo, audio: audio,
                                            regions: regions))
    } catch {
        log("failed to start: \(error)")
        return errorJSON(error, when: "开始推流时")
    }
}

@_cdecl("ls_hs_video_rate")
public func ls_hs_video_rate(_ id: UInt64, _ fps: UInt32, _ kbps: UInt32) {
    session(id)?.setRate(fps: Int(fps), kbps: Int(kbps))
}

/// NULL, or JSON {error, viewer}.
@_cdecl("ls_hs_video_resize")
public func ls_hs_video_resize(_ id: UInt64, _ w: UInt32, _ h: UInt32, _ fps: UInt32, _ kbps: UInt32) -> UnsafeMutablePointer<CChar>? {
    do {
        try session(id)?.resize(width: Int(w), height: Int(h), fps: Int(fps), kbps: Int(kbps))
        return nil
    } catch {
        return errorJSON(error, when: "推流中途")
    }
}

@_cdecl("ls_hs_video_keyframe")
public func ls_hs_video_keyframe(_ id: UInt64) { session(id)?.requestKeyframe() }

@_cdecl("ls_hs_video_stats")
public func ls_hs_video_stats(_ id: UInt64, _ out: UnsafeMutablePointer<UInt64>, _ n: Int) {
    let a = session(id)?.stats() ?? []
    for i in 0..<min(n, a.count) { out[i] = a[i] }
}

@_cdecl("ls_hs_video_stop")
public func ls_hs_video_stop(_ id: UInt64) { session(id)?.stopVideo() }

@_cdecl("ls_hs_key")
public func ls_hs_key(_ id: UInt64, _ keyCode: UInt16, _ down: Bool, _ isRepeat: Bool) {
    session(id)?.injector?.key(keyCode: keyCode, down: down, isRepeat: isRepeat)
}

@_cdecl("ls_hs_button")
public func ls_hs_button(_ id: UInt64, _ button: UInt8, _ down: Bool, _ x: UInt16, _ y: UInt16, _ atCurrent: Bool) {
    session(id)?.injector?.mouseButton(button, down: down, x: x, y: y, atCurrent: atCurrent)
}

@_cdecl("ls_hs_scroll")
public func ls_hs_scroll(_ id: UInt64, _ dx: Int16, _ dy: Int16, _ precise: Bool) {
    session(id)?.injector?.scroll(dx: dx, dy: dy, precise: precise)
}

@_cdecl("ls_hs_move")
public func ls_hs_move(_ id: UInt64, _ x: UInt16, _ y: UInt16) { session(id)?.injector?.mouseMove(x: x, y: y) }

@_cdecl("ls_hs_rel")
public func ls_hs_rel(_ id: UInt64, _ dx: Int16, _ dy: Int16) { session(id)?.injector?.mouseRelative(dx: dx, dy: dy) }

@_cdecl("ls_hs_release_all")
public func ls_hs_release_all(_ id: UInt64) { session(id)?.injector?.releaseAll() }

@_cdecl("ls_hs_paste")
public func ls_hs_paste(_ id: UInt64) { session(id)?.injector?.paste() }

@_cdecl("ls_hs_cursor_start")
public func ls_hs_cursor_start(_ id: UInt64, _ scale: Float) { session(id)?.startCursor(scale: scale) }

@_cdecl("ls_hs_cursor_scale")
public func ls_hs_cursor_scale(_ id: UInt64, _ scale: Float) { session(id)?.setCursorScale(scale) }

@_cdecl("ls_hs_cursor_stop")
public func ls_hs_cursor_stop(_ id: UInt64) { session(id)?.stopCursor() }

/// The audio is captured with the video: this only turns sending it on or off.
@_cdecl("ls_hs_audio")
public func ls_hs_audio(_ id: UInt64, _ on: Bool) { session(id)?.setAudio(on) }

@_cdecl("ls_hs_clip_start")
public func ls_hs_clip_start(_ id: UInt64, _ files: Bool) { session(id)?.startClipboard(files: files) }

@_cdecl("ls_hs_clip_text")
public func ls_hs_clip_text(_ id: UInt64, _ text: UnsafePointer<CChar>) {
    session(id)?.applyText(String(cString: text))
}

/// `clip_json`: {id, label, files, total, tops: [[name, is_dir]], image}.
@_cdecl("ls_hs_clip_offer")
public func ls_hs_clip_offer(_ id: UInt64, _ clipJson: UnsafePointer<CChar>) {
    guard let clip = (try? JSONSerialization.jsonObject(with: Data(String(cString: clipJson).utf8))) as? [String: Any] else { return }
    session(id)?.offerFiles(clip)
}

@_cdecl("ls_hs_clip_withdraw")
public func ls_hs_clip_withdraw(_ id: UInt64) { session(id)?.withdrawRemoteFiles() }

@_cdecl("ls_hs_clip_begin_image")
public func ls_hs_clip_begin_image(_ id: UInt64) -> UInt64 { session(id)?.beginImage() ?? 0 }

@_cdecl("ls_hs_clip_image")
public func ls_hs_clip_image(_ id: UInt64, _ gen: UInt64, _ png: UnsafePointer<UInt8>?, _ len: Int) {
    guard let png, len > 0 else { return }
    session(id)?.applyImage(gen: gen, png: Data(bytes: png, count: len))
}

/// Blocks until the files are on the pasteboard (at most 3 s).
@_cdecl("ls_hs_clip_paste_files")
public func ls_hs_clip_paste_files(_ id: UInt64, _ pathsJson: UnsafePointer<CChar>) {
    guard let paths = (try? JSONSerialization.jsonObject(with: Data(String(cString: pathsJson).utf8))) as? [String],
          !paths.isEmpty else { return }
    session(id)?.pasteFiles(paths)
}

@_cdecl("ls_hs_clip_stop")
public func ls_hs_clip_stop(_ id: UInt64) { session(id)?.stopClipboard() }

/// JSON {"paths": [...]} or {"error": "..."}.
@_cdecl("ls_hs_copied_files")
public func ls_hs_copied_files(_ id: UInt64) -> UnsafeMutablePointer<CChar>? {
    jsonCString(session(id)?.copiedFiles() ?? ["error": "会话已结束"])
}

/// Blocks until the cover is up (at most 5 s). `img`: the picture, or NULL / 0 for black.
/// JSON {how} or {error}.
@_cdecl("ls_hs_privacy_cover")
public func ls_hs_privacy_cover(_ id: UInt64, _ img: UnsafePointer<UInt8>?, _ len: Int) -> UnsafeMutablePointer<CChar>? {
    guard let s = session(id) else { return jsonCString(["error": "session ended"]) }
    let image = img.flatMap { len > 0 ? Data(bytes: $0, count: len) : nil }
    if let why = s.cover(image: image) {
        return jsonCString(["error": why])
    }
    return jsonCString(["how": image != nil ? "picture" : "black windows"])
}

@_cdecl("ls_hs_privacy_uncover")
public func ls_hs_privacy_uncover(_ id: UInt64) { session(id)?.uncover() }

@_cdecl("ls_hs_privacy_image")
public func ls_hs_privacy_image(_ id: UInt64, _ img: UnsafePointer<UInt8>?, _ len: Int) {
    session(id)?.setPrivacyImage(img.flatMap { len > 0 ? Data(bytes: $0, count: len) : nil })
}

/// What the session took over (`ls_hs_open`): bit 0 the cover is up, 1 the displays are dark.
@_cdecl("ls_hs_privacy_on")
public func ls_hs_privacy_on() -> UInt32 {
    onMainWait(3, 0) { (PrivacyScreen.shared.isShown ? 1 : 0) | (PrivacyScreen.shared.isDark ? 2 : 0) }
}

/// The session is about to end and its viewer about to come back: what is on stays on for the next
/// one. False: nothing is.
@_cdecl("ls_hs_privacy_keep")
public func ls_hs_privacy_keep(_ id: UInt64) -> Bool {
    guard let kept = session(id)?.leavePrivacy() else { return false }
    sessionsLock.lock(); keptPrivacy = kept; sessionsLock.unlock()
    return true
}

/// The viewer didn't come back, or wants none of it: everything as it was. (Nothing to do once
/// ls_hs_open took it over.)
@_cdecl("ls_hs_privacy_drop")
public func ls_hs_privacy_drop() {
    guard let kept = takeKept() else { return }
    kept.superScreen?.end()
    if kept.standIn { VirtualScreen.release() }
    onMain { HostSessionAdapter.hideCover(nil) }
    kept.awake.release()
}

/// 熄屏: whether the displays are dark now (off: true once they are back).
@_cdecl("ls_hs_privacy_dark")
public func ls_hs_privacy_dark(_ id: UInt64, _ on: Bool) -> Bool {
    guard let s = session(id) else { return !on }
    let dark = s.setDark(on)
    return on ? dark : !dark
}

/// 超级屏 on a virtual display `w`×`h` at `scale` % (0 × 0: the viewer's screen). Blocks until it is
/// streamed. JSON {} or {error, viewer}.
@_cdecl("ls_hs_super_screen")
public func ls_hs_super_screen(_ id: UInt64, _ w: UInt16, _ h: UInt16, _ scale: UInt16) -> UnsafeMutablePointer<CChar>? {
    guard let s = session(id) else { return jsonCString(["error": "the session is over", "viewer": ViewerReason.replaced]) }
    do {
        try s.startSuperScreen((Int(w), Int(h), Int(scale)))
        return jsonCString([:])
    } catch {
        return errorJSON(error, when: "开启超级屏时")
    }
}

/// Looked at about once a second during 超级屏: a display plugged in since joins in. False: the
/// virtual display is gone.
@_cdecl("ls_hs_super_screen_keep")
public func ls_hs_super_screen_keep(_ id: UInt64) -> Bool { session(id)?.keepSuperScreen() ?? true }

/// 超级屏 off (if it is on). `stream`: the session goes on, on its own display again.
@_cdecl("ls_hs_super_screen_off")
public func ls_hs_super_screen_off(_ id: UInt64, _ stream: Bool) { session(id)?.endSuperScreen(stream: stream) }

/// A second screen's session: where the displays are, JSON {main, others, screen} of
/// [left, top, right, bottom]; NULL if its own is the only one.
@_cdecl("ls_hs_desk")
public func ls_hs_desk(_ id: UInt64) -> UnsafeMutablePointer<CChar>? {
    session(id).flatMap { SecondScreen.desk($0.displayID) }.flatMap(jsonCString)
}

/// Moves it there. NULL, or JSON {error, viewer}.
@_cdecl("ls_hs_place")
public func ls_hs_place(_ id: UInt64, _ x: Int32, _ y: Int32) -> UnsafeMutablePointer<CChar>? {
    guard let s = session(id) else { return nil }
    do {
        try SecondScreen.place(s.displayID, x: Int(x), y: Int(y))
        return nil
    } catch {
        return errorJSON(error, when: "移动副屏时")
    }
}

/// It was ended by a person: its display goes with the session.
@_cdecl("ls_hs_leave")
public func ls_hs_leave(_ id: UInt64) { session(id)?.leave() }

enum HostError: Error, CustomStringConvertible {
    case socket(String)
    case capture(String)
    case encoder(String)

    var description: String {
        switch self {
        case .socket(let s), .capture(let s), .encoder(let s): return s
        }
    }
}

func ipString(_ sAddr: UInt32) -> String {
    var a = in_addr(s_addr: sAddr)
    var buf = [CChar](repeating: 0, count: Int(INET_ADDRSTRLEN))
    inet_ntop(AF_INET, &a, &buf, socklen_t(INET_ADDRSTRLEN))
    return String(cString: buf)
}

/// Holds the current encoder for the capture callback.
final class EncoderSink {
    private let lock = NSLock()
    private var enc: FrameEncoder?
    func set(_ e: FrameEncoder?) { lock.lock(); enc = e; lock.unlock() }
    func get() -> FrameEncoder? { lock.lock(); defer { lock.unlock() }; return enc }
}
