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
private func onMainWait<T>(_ timeout: Double = 3, _ fallback: T, _ f: @escaping () -> T) -> T {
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

/// One viewer's session on this Mac: the display, and the adapters the engine asked for.
final class HostSessionAdapter {
    let id: UInt64
    let token: UInt32
    let peer: String
    let displayID: CGDirectDisplayID
    let displayName: String
    /// Swift's clock (Clock.nowUs) minus the engine's: timestamps sent to Rust drop it.
    private let clockOffset: UInt64

    private let lock = NSLock()
    private var stopped = false
    private var holdsVirtualScreen = false
    private var awdl: AwdlGuard.Hold?
    private var awake: DisplayAwake?
    private var lockObservers: [NSObjectProtocol] = []

    // video
    private var capture: ScreenCapture?
    private var encoder: FrameEncoder?
    private let sink = EncoderSink()
    private var output: VideoEncoder.Output?
    private var hasDownscaler = false
    private var hevc = false
    /// HEVC region updates (RegionEncoder) instead of plain video.
    private var regions = false
    private var chroma444 = false
    private var cursorInVideo = false
    private var nativeW = 0, nativeH = 0, widthPts = 0
    private var curW = 0, curH = 0, curFps = 0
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

    init(id: UInt64, token: UInt32, peer: String, display: DisplayInfo) {
        self.id = id
        self.token = token
        self.peer = peer
        self.displayID = display.id
        self.displayName = display.name
        clockOffset = Clock.nowUs() &- uulan_hs_now_us()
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
        lock.lock()
        awdl = hold
        awake = keepAwake
        holdsVirtualScreen = holdsVirtual
        lockObservers = [lockObs, unlockObs]
        lock.unlock()
    }

    func close() {
        lock.lock()
        if stopped { lock.unlock(); return }
        stopped = true
        let cap = capture, enc = encoder, inj = input, cm = cursor, cb = clipboard, aw = awdl, ka = awake
        let virtual = holdsVirtualScreen, obs = lockObservers
        capture = nil; encoder = nil; input = nil; cursor = nil; clipboard = nil; awdl = nil; awake = nil
        holdsVirtualScreen = false; lockObservers = []
        lock.unlock()
        for o in obs { DistributedNotificationCenter.default().removeObserver(o) }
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
        if virtual { VirtualScreen.release() }
    }

    // MARK: video

    /// Capture at the session size (`base`), encode at the stream size; for 4:2:0 the sink
    /// area-averages the picture down (crisp, ~+4 ms), otherwise WindowServer scales it.
    func startVideo(hevc: Bool, chroma444 want444: Bool, cursorInVideo: Bool, audio: Bool, regions: UInt32) throws -> [String: Any] {
        // Right after a wake ScreenCaptureKit can take a moment to list the display again.
        var displays = try ScreenCapture.shareableDisplays()
        for _ in 0..<15 where !displays.contains(where: { $0.displayID == displayID }) {
            Thread.sleep(forTimeInterval: 0.2)
            displays = try ScreenCapture.shareableDisplays()
        }
        guard let display = displays.first(where: { $0.displayID == displayID }) ?? displays.first else {
            throw HostError.capture("no displays (ScreenCaptureKit lists none)")
        }
        let id = self.id
        let (pw, ph) = displayPixelSize(display.displayID)
        var plan = [UInt32](repeating: 0, count: 6)
        guard uulan_hs_plan(id, UInt32(pw), UInt32(ph), &plan) else {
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
        let enc = try makeEncoder(width: w, height: h, fps: fps, kbps: kbps, hevc: hevc, chroma444: hevc && want444,
                                  regions: hevc && regions != 0, firstFrameId: 1, output: output)
        let actual444 = enc.chroma444
        let regionsOn = enc is RegionEncoder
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
        do {
            try cap.start(display: display, width: baseW, height: baseH, fps: fps, showCursor: cursorInVideo,
                          audio: audio, chroma444: actual444)
        } catch {
            sink.set(nil)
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
            nativeW = pw; nativeH = ph; widthPts = display.width
            curW = w; curH = h; curFps = fps
        }
        lock.unlock()
        if late {
            sink.set(nil)
            cap.stop()
            enc.invalidate()
            throw HostError.capture("session stopped during startup")
        }
        if (w, h) != (baseW, baseH) && sckScales(cap) {
            cap.updateSize(width: w, height: h)
        }
        let codec = hevc ? (regionsOn ? "HEVC regions" : actual444 ? "HEVC 4:4:4" : "HEVC") : "H.264"
        return [
            "native": [pw, ph], "base": [baseW, baseH], "size": [w, h],
            "hevc": hevc, "chroma_444": actual444, "regions": regionsOn,
            "encoder": "VideoToolbox \(codec)", "adapter": displayName,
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
                enc = try RegionEncoder(id: id, width: w, height: h, fps: fps, bitrateKbps: kbps, firstFrameId: firstFrameId,
                                        engineUs: { $0 > offset ? $0 - offset : 0 })
            } catch {
                log("HEVC regions unavailable (\(error)), plain HEVC instead")
            }
        }
        let e = try enc ?? VideoEncoder(width: w, height: h, fps: fps, bitrateKbps: kbps, hevc: hevc, chroma444: chroma444,
                                        firstFrameId: firstFrameId, output: output)
        e.sendBacklogUs = { uulan_hs_backlog_us(id) }
        return e
    }

    /// Whether WindowServer scales the capture to the stream size (rather than the sink).
    private func sckScales(_ cap: ScreenCapture) -> Bool {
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
        curFps = fps
        lock.unlock()
        if fpsChanged { cap?.updateFps(fps) }
        enc?.updateRate(fps: fps, bitrateKbps: kbps)
    }

    /// A new encoder at `w`×`h`, frame ids going on; the engine hears (uulan_hs_announce) before
    /// its first frame can be sent.
    func resize(width w: Int, height h: Int, fps: Int, kbps: Int) throws {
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
        chroma444 = enc.chroma444
        curW = w; curH = h; curFps = fps
        lock.unlock()
        uulan_hs_announce(id, firstId, enc.chroma444)
        if sckScales(cap) {
            cap.updateSize(width: w, height: h)
        }
        sink.set(enc)
    }

    func requestKeyframe() {
        lock.lock()
        let enc = encoder, cap = capture
        lock.unlock()
        enc?.requestKeyframe()
        cap?.reemitLastFrameIfIdle()
    }

    /// captured, encoded, superseded, dropped, keyframes, then waiting for the encoder, in the
    /// encoder and the capture delay (count, sum, avg, p95, max each).
    func stats() -> [UInt64] {
        lock.lock()
        let enc = encoder, cap = capture
        lock.unlock()
        var a = [UInt64](repeating: 0, count: 20)
        if let c = cap?.takeIntervalStats() {
            a[0] = UInt64(c.frames)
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
            let msg = "复制的\(label)（\(Self.formatBytes(total))）超过 Mac 访达直接粘贴上限（1 GB），请拖拽到窗口或使用「文件 › 发送文件…」"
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
            pb.clearContents()
            pb.writeObjects(offer.items)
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
        let id = self.id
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
            ps.onLayoutChange = { ids in
                cap.setExcludedWindows(ids) { ok in
                    DispatchQueue.main.async {
                        if ok {
                            ps.reveal()
                        } else {
                            // The new windows would show in the stream: take the cover down.
                            log("privacy screen: could not leave the new windows out of the capture")
                            uulan_hs_privacy_hotkey(id)
                        }
                    }
                }
            }
            ps.onHotkey = { uulan_hs_privacy_hotkey(id) }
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

    private static func hideCover(_ cap: ScreenCapture?) {
        let ps = PrivacyScreen.shared
        ps.hide()
        ps.onLayoutChange = nil
        ps.onHotkey = nil
        cap?.setExcludedWindows([]) { _ in }
    }

    func uncover() {
        lock.lock(); let cap = capture; lock.unlock()
        onMain { Self.hideCover(cap) }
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
}

// MARK: - C interface (Rust → Swift)

/// The displays: JSON [{id, w, h, main, name}] (main first).
@_cdecl("ls_hs_displays")
public func ls_hs_displays() -> UnsafeMutablePointer<CChar>? {
    let list: [[String: Any]] = DisplayInfo.all().map {
        ["id": Int($0.id), "w": $0.pixelWidth, "h": $0.pixelHeight, "main": $0.isMain, "name": $0.name]
    }
    return jsonCString(any: list)
}

/// A viewer's session: wakes the display it wants (or makes a virtual one if this Mac has none)
/// and picks it. JSON {display_id, name} or {error, status} (free with ls_free).
@_cdecl("ls_hs_open")
public func ls_hs_open(_ id: UInt64, _ token: UInt32, _ fd: Int32, _ peer: UnsafePointer<CChar>?, _ displayId: UInt32,
                       _ reqW: UInt32, _ reqH: UInt32, _ fps: UInt32, _ sw: UInt16, _ sh: UInt16, _ sc: UInt16)
    -> UnsafeMutablePointer<CChar>? {
    let peerStr = peer.map { String(cString: $0) } ?? "?"
    // A display asleep on idle can't be captured: wake it, as a key press at the Mac would.
    if DisplayWake.sleeping(displayId) {
        if let waited = DisplayWake.wake(displayId) {
            log(String(format: "display was asleep: woke it in %.0f ms", waited * 1000))
        } else {
            log("display was asleep and did not wake within 5 s")
        }
    }
    // No display of its own (its monitor dropped off in deep standby, or is unplugged): stream a
    // virtual one the size of the viewer's screen, not macOS's 1080p 60 Hz placeholder.
    var virtualId: CGDirectDisplayID?
    if VirtualScreen.realDisplays().isEmpty || VirtualScreen.forced {
        let screen: (Int, Int, Int)? = sw > 0 && sh > 0 ? (Int(sw), Int(sh), Int(sc)) : nil
        let spec = VirtualScreen.spec(screen: screen, reqW: Int(reqW), reqH: Int(reqH), fps: Int(fps))
        virtualId = VirtualScreen.acquire(spec)
        if let v = virtualId {
            log("no display of its own: streaming virtual display \(v) (viewer screen \(screen.map { "\($0.0)x\($0.1) @\($0.2)%" } ?? "unknown"))")
        }
    }
    let displays = DisplayInfo.all()
    let chosen = virtualId.flatMap { v in displays.first { $0.id == v } }
        ?? displays.first { $0.id == displayId } ?? displays.first { $0.isMain } ?? displays.first
    guard let chosen else {
        if virtualId != nil { VirtualScreen.release() }
        log("failed to start: no display (online \(DisplayWake.onlineDisplays().count))")
        return jsonCString(["error": ViewerReason.noDisplay, "status": 3])
    }
    let s = HostSessionAdapter(id: id, token: token, peer: peerStr, display: chosen)
    s.begin(fd: fd, holdsVirtual: virtualId != nil)
    sessionsLock.lock(); sessions[id] = s; sessionsLock.unlock()
    return jsonCString(["display_id": Int(chosen.id), "name": chosen.name])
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
public func ls_hs_scroll(_ id: UInt64, _ dx: Int16, _ dy: Int16) { session(id)?.injector?.scroll(dx: dx, dy: dy) }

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

/// 熄屏: whether the displays are dark now (off: true once they are back).
@_cdecl("ls_hs_privacy_dark")
public func ls_hs_privacy_dark(_ id: UInt64, _ on: Bool) -> Bool {
    guard let s = session(id) else { return !on }
    let dark = s.setDark(on)
    return on ? dark : !dark
}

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
