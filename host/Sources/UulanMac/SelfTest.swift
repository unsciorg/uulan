import AppKit
import CoreGraphics
import CoreMedia
import CUulan
import Darwin
import Foundation
import UulanAppleCore
import VideoToolbox

// `uulan --selftest [SECONDS]` (tools/selftest-mac.sh): this Mac's host and viewer against each
// other over 127.0.0.1, in one process, with no window. A temporary host on port 47910 with a
// random password captures and encodes the main display like a real session; the viewer side is
// ViewerSession (the Rust connection) with a VideoToolbox decoder instead of the window. No
// keyboard / mouse input, clipboard or privacy screen: those would act on this Mac for real.
// The report goes to stdout, everything else to ~/Library/Logs/uulan/selftest.log.

@_cdecl("ls_selftest")
public func ls_selftest(_ seconds: Int32) -> Int32 {
    if getenv("UULAN_SELFTEST_CHILD") == nil, let code = respawnResponsibleForSelf() {
        return code
    }
    return SelfTest(seconds: max(2, Int(seconds))).runOnMainThread()
}

@_silgen_name("responsibility_spawnattrs_setdisclaim")
private func responsibility_spawnattrs_setdisclaim(_ attr: UnsafeMutablePointer<posix_spawnattr_t?>, _ disclaim: Int32) -> Int32

/// Screen Recording is checked against the process "responsible" for us: started from a terminal
/// (or an editor, an agent), that's the terminal, which usually doesn't have it. Run again as our
/// own responsible process (what Chromium does for its helpers), so uulan.app's permission counts.
/// nil: couldn't, go on in this process.
private func respawnResponsibleForSelf() -> Int32? {
    guard let exe = Bundle.main.executablePath else { return nil }
    var attr: posix_spawnattr_t?
    guard posix_spawnattr_init(&attr) == 0 else { return nil }
    defer { posix_spawnattr_destroy(&attr) }
    guard responsibility_spawnattrs_setdisclaim(&attr, 1) == 0 else { return nil }
    setenv("UULAN_SELFTEST_CHILD", "1", 1)
    let argv: [UnsafeMutablePointer<CChar>?] = CommandLine.arguments.map { strdup($0) } + [nil]
    defer { argv.forEach { free($0) } }
    var pid: pid_t = 0
    guard posix_spawn(&pid, exe, nil, &attr, argv, environ) == 0 else { return nil }
    var status: Int32 = 0
    while waitpid(pid, &status, 0) < 0 && errno == EINTR {}
    // WIFEXITED / WEXITSTATUS
    return status & 0x7f == 0 ? (status >> 8) & 0xff : 2
}

private final class SelfTest {
    let seconds: Int
    let port: UInt16 = 47910
    let password = String(format: "%08x%08x", arc4random(), arc4random())
    private var logDir = ""
    private var logPath = ""
    private var reportFd = STDOUT_FILENO
    private var passed = 0
    private var failed = 0
    private let lock = NSLock()

    init(seconds: Int) { self.seconds = seconds }

    /// The host delivers status on the main queue and its capture may need the main run loop:
    /// the test runs on its own thread while this one spins the run loop.
    func runOnMainThread() -> Int32 {
        openLog()
        var code: Int32 = 2
        let done = DispatchSemaphore(value: 0)
        let t = Thread { [self] in
            code = run()
            done.signal()
        }
        t.name = "uulan.selftest"
        t.start()
        let deadline = Date().addingTimeInterval(Double(seconds) + 90)
        while done.wait(timeout: .now()) == .timedOut {
            if Date() > deadline {
                say("✗ 超时：自测没有按时结束（详见 \(logPath)）")
                return 2
            }
            RunLoop.main.run(mode: .default, before: Date(timeIntervalSinceNow: 0.05))
        }
        return code
    }

    // MARK: report

    private func openLog() {
        logDir = FileManager.default.homeDirectoryForCurrentUser.appendingPathComponent("Library/Logs/uulan").path
        try? FileManager.default.createDirectory(atPath: logDir, withIntermediateDirectories: true)
        logPath = logDir + "/selftest.log"
        let fd = open(logPath, O_WRONLY | O_CREAT | O_TRUNC, 0o644)
        guard fd >= 0 else { return }
        fflush(stdout)
        reportFd = dup(STDOUT_FILENO)
        dup2(fd, STDOUT_FILENO)
        dup2(fd, STDERR_FILENO)
        if fd > STDERR_FILENO { close(fd) }
    }

    private func say(_ s: String) {
        print("selftest: \(s)")
        let line = s + "\n"
        line.withCString { _ = write(reportFd, $0, strlen($0)) }
    }

    private func check(_ ok: Bool, _ what: String, _ detail: String = "") {
        if ok { passed += 1 } else { failed += 1 }
        say("\(ok ? "✓" : "✗") \(what)\(detail.isEmpty ? "" : "：\(detail)")")
    }

    private func note(_ s: String) { say("  \(s)") }

    private func finish() -> Int32 {
        if failed == 0 {
            say("通过（\(passed) 项）")
        } else {
            say("失败 \(failed) 项（共 \(passed + failed) 项），详细日志 \(logPath)")
        }
        return failed == 0 ? 0 : 1
    }

    /// Polls `cond` every 10 ms for up to `timeout` s.
    @discardableResult
    private func wait(_ timeout: Double, _ cond: () -> Bool) -> Bool {
        let end = Clock.nowUs() + UInt64(timeout * 1e6)
        while !cond() {
            if Clock.nowUs() >= end { return cond() }
            usleep(10_000)
        }
        return true
    }

    private func ms(since t: UInt64) -> Int { Int((Clock.nowUs() &- t) / 1000) }

    private var hostHasSession: Bool? { TestHost.hasSession }

    private func params(password pw: String? = nil, port p: UInt16? = nil, hevc: Bool,
                        clipboard: Bool = false, chroma444: Bool = false, regions: Bool = false,
                        videoTransport: String = "Auto") -> ViewerParams {
        var v = ViewerParams(host: "127.0.0.1", password: pw ?? password)
        v.port = p ?? port
        v.fps = 60
        v.kbps = 20_000
        v.hevc = hevc
        v.audio = true
        v.clipboard = clipboard
        v.chroma444 = chroma444
        v.regions = regions
        v.videoTransport = videoTransport
        return v
    }

    /// A one-code dark ramp should keep its intermediate shades. Check both
    /// channel order and the phase of the pattern across repeated captures.
    private func checkDisplayConversion() {
        guard let converter = DisplayConverter(width: 64, height: 8) else {
            note("RGB10 转换不可用，将由 ScreenCaptureKit 采集")
            return
        }
        let title = "RGB10 转换保留深灰层次、色度和静止像素"
        let attrs = [kCVPixelBufferIOSurfacePropertiesKey as String: [:]] as CFDictionary
        var buffer: CVPixelBuffer?
        guard CVPixelBufferCreate(nil, 64, 8, kCVPixelFormatType_ARGB2101010LEPacked, attrs, &buffer) == kCVReturnSuccess,
              let buffer, let surface = CVPixelBufferGetIOSurface(buffer)?.takeUnretainedValue() else {
            check(false, title)
            return
        }
        defer { withExtendedLifetime(buffer) {} }
        let gray = (126...131).map { UInt32($0) * 0x100401 }
        let bars = gray + [0x3ff00000, 0x000003ff] // red, blue
        CVPixelBufferLockBaseAddress(buffer, [])
        let base = CVPixelBufferGetBaseAddress(buffer)!.assumingMemoryBound(to: UInt32.self)
        let stride = CVPixelBufferGetBytesPerRow(buffer) / 4
        for y in 0..<8 {
            for x in 0..<64 { base[y * stride + x] = 0xc0000000 | bars[x / 8] }
        }
        CVPixelBufferUnlockBaseAddress(buffer, [])
        func samples() -> [UInt8]? {
            guard let pb = converter.convert(surface) else { return nil }
            CVPixelBufferLockBaseAddress(pb, .readOnly)
            defer { CVPixelBufferUnlockBaseAddress(pb, .readOnly) }
            var bytes = [UInt8]()
            for plane in 0...1 {
                let addr = CVPixelBufferGetBaseAddressOfPlane(pb, plane)!
                let pitch = CVPixelBufferGetBytesPerRowOfPlane(pb, plane)
                for y in 0..<(8 >> plane) { bytes += UnsafeRawBufferPointer(start: addr + y * pitch, count: 64) }
            }
            return bytes
        }
        guard let data = samples(), data == samples() else { check(false, title); return }
        let shades = gray.indices.allSatisfy { i in
            var sum = 0
            for y in 0..<8 { for x in 0..<8 { sum += Int(data[y * 64 + i * 8 + x]) } }
            return abs(Double(sum) / 64 - (16 + 219 * Double(i + 126) / 1023)) < 0.05
        }
        let uv = data.dropFirst(512)
        check(shades && uv.prefix(48).allSatisfy { $0 == 128 } && data[512 + 49] == 240 && data[512 + 56] == 240, title)
    }

    // MARK: the test

    private func run() -> Int32 {
        let hevc = VTIsHardwareDecodeSupported(kCMVideoCodecType_HEVC)
        say("uulan 本机自测：被控端和控制端都在这台 Mac 上，经 127.0.0.1:\(port) 连接（\(hevc ? "HEVC" : "H.264")）")
        guard CGPreflightScreenCaptureAccess() else {
            check(false, "屏幕录制权限", "uulan.app 没有（系统设置 › 隐私与安全性 › 屏幕录制）")
            return finish()
        }
        checkDisplayConversion()
        let telemetryLog = logDir + "/selftest-telemetry.jsonl"
        unlink(telemetryLog)
        if let err = TestHost.start(port: port, password: password, telemetryLog: telemetryLog) {
            check(false, "启动被控端", err)
            return finish()
        }
        defer { TestHost.stop() }

        // Connection errors the user sees.
        do {
            _ = try ViewerSession.connect(params(password: "wrong-\(password)", hevc: hevc))
            check(false, "密码错误时报错", "居然连上了")
        } catch {
            check("\(error)".contains("密码不对"), "密码错误时报错", "「\(error)」")
        }
        do {
            _ = try ViewerSession.connect(params(port: port + 9, hevc: hevc))
            check(false, "端口没人监听时报错", "居然连上了")
        } catch {
            check("\(error)".contains("拒绝了连接"), "端口没人监听时报错", "「\(error)」")
        }

        // A high-refresh display exercises the whole-display path, including IDR, resize,
        // minimizing and audio. Session B still exercises ScreenCaptureKit at 60 fps.
        var displayParams = params(hevc: hevc)
        displayParams.fps = min(144, displayRefreshRate(CGMainDisplayID()))

        // Session A: the stream.
        var t0 = Clock.nowUs()
        var a: ViewerSession?
        do {
            a = try ViewerSession.connect(displayParams)
        } catch {
            check(false, "连接", "\(error)")
            return finish()
        }
        // A scope of its own: `sa` must not outlive it (the release check below).
        var b: ViewerSession?
        do {
            let sa = a!
            let i = sa.info
            check(i.width > 0 && i.height > 0 && !i.displays.isEmpty && i.peerIP == "127.0.0.1" && i.hostOS == P.osMac,
                  "连接", "\(ms(since: t0)) ms，\(i.width)×\(i.height) @\(i.fps) \(i.hevc ? "HEVC" : "H.264") " +
                  "\(i.kbps / 1000) Mbit/s，显示器 \(i.displays.count) 个，被控端「\(i.hostName)」")
            let pa = Probe(hevc: i.hevc)
            pa.attach(sa)
            t0 = Clock.nowUs()
            sa.start()
            let first = wait(5) { pa.read { $0.firstFrameUs != 0 } }
            check(first && pa.read { $0.firstKey }, "第一帧",
                  first ? "\((pa.read { $0.firstFrameUs } &- t0) / 1000) ms，\(pa.read { $0.firstKey } ? "关键帧" : "不是关键帧")"
                        : "5 s 内没收到")
            let decoded = wait(3) { pa.decoder.snapshot().decoded > 0 }
            let d0 = pa.decoder.snapshot()
            check(decoded && d0.w == i.width && d0.h == i.height, "解码", "\(d0.w)×\(d0.h)，失败 \(d0.errors) 次")
            let cursor = wait(3) { pa.read { $0.cursorShapes } > 0 }
            check(cursor, "光标形状", "收到 \(pa.read { $0.cursorShapes }) 个")

            // The host forces at most one keyframe per 400 ms, and the stream started with one.
            Thread.sleep(forTimeInterval: 0.5)
            let k0 = pa.read { $0.keyframes }
            t0 = Clock.nowUs()
            sa.requestKeyframe()
            let key = wait(2) { pa.read { $0.keyframes } > k0 }
            check(key, "请求关键帧", key ? "\((pa.read { $0.lastKeyUs } &- t0) / 1000) ms 后收到" : "2 s 内没收到")

            let (f0, b0) = pa.read { ($0.frames, $0.bytes) }
            t0 = Clock.nowUs()
            streamMs.from = Int64(Date().timeIntervalSince1970 * 1000)
            Thread.sleep(forTimeInterval: Double(seconds))
            streamMs.to = Int64(Date().timeIntervalSince1970 * 1000)
            let dt = Double(Clock.nowUs() &- t0) / 1e6
            let (f1, b1) = pa.read { ($0.frames, $0.bytes) }
            let st = sa.stats()
            note(String(format: "画面：%d s 内 %d 帧（桌面静止时帧少），%.1f Mbit/s，RTT %.2f ms",
                        seconds, f1 - f0, Double(b1 - b0) * 8 / dt / 1e6, Double(st.rttUs) / 1000))
            check(st.frames > 0 && st.bytes > 0 && st.rttUs > 0, "统计",
                  "累计 \(st.frames) 帧、\(st.bytes / 1024) KB，RTT \(st.rttUs) µs")

            // The window gets smaller: the host re-sizes the stream.
            let n0 = pa.read { $0.sizes.count }
            sa.viewport(1280, 720)
            let resized = wait(5) {
                if pa.read({ $0.sizes.count }) > n0 { return true }
                sa.requestKeyframeThrottled()   // a still desktop sends no frames by itself
                return false
            }
            if resized, let (w, h, firstId) = pa.read({ $0.sizes.last }) {
                let ok = w <= 1280 && h <= 720 && wait(3) {
                    let d = pa.decoder.snapshot()
                    return d.w == w && d.h == h
                }
                let d = pa.decoder.snapshot()
                check(ok, "窗口变小后改尺寸", "\(w)×\(h)，从第 \(firstId) 帧起；解码 \(d.w)×\(d.h)")
            } else {
                check(false, "窗口变小后改尺寸", "5 s 内没收到新尺寸")
            }

            // Minimized and back.
            sa.visibility(false)
            Thread.sleep(forTimeInterval: 0.6)
            sa.visibility(true)
            let k1 = pa.read { $0.keyframes }
            sa.requestKeyframe()
            check(wait(2) { pa.read { $0.keyframes } > k1 }, "最小化后恢复", "恢复后请求的关键帧收到了")

            if i.audio {
                if wait(1, { sa.audioFormat() != nil }), let (rate, ch) = sa.audioFormat() {
                    var buf = [Int16](repeating: 0, count: 480 * max(ch, 1))
                    let n = buf.withUnsafeMutableBufferPointer { sa.audioPop($0.baseAddress!, $0.count, prebufferMs: 0) }
                    check(rate == 48_000 && ch > 0, "声音", "\(rate) Hz × \(ch)，取到 \(n) 个采样")
                } else {
                    note("声音：没收到声音包（这台 Mac 没在放声音时可能就没有），不算失败")
                }
            } else {
                note("声音：被控端没同意传声音")
            }
            check(pa.decoder.snapshot().errors == 0, "解码没有出错", "共解码 \(pa.decoder.snapshot().decoded) 帧")

            // Session B replaces A.
            do {
                b = try ViewerSession.connect(params(hevc: hevc))
            } catch {
                check(false, "第二个控制端连接", "\(error)")
            }
            let pb = Probe(hevc: hevc)
            if let sb = b {
                pb.attach(sb)
                sb.start()
                let replaced = wait(3) { !pa.read { $0.closed }.isEmpty }
                let why = pa.read { $0.closed.first } ?? ""
                check(replaced && why.contains("顶替"), "被新连接顶替", replaced ? "旧会话收到「\(why)」" : "3 s 内旧会话没收到断开")
                check(wait(5) { pb.read { $0.firstFrameUs != 0 } }, "新会话出画面")
                // The host ends B.
                TestHost.disconnect()
                let ended = wait(3) { !pb.read { $0.closed }.isEmpty }
                let why2 = pb.read { $0.closed.first } ?? ""
                check(ended && why2.contains("被控端那边断开"), "被控端断开", ended ? "收到「\(why2)」" : "3 s 内没收到断开")
            }
            sa.close()
            b?.close()
        }

        // Session C: the viewer hangs up.
        var c: ViewerSession?
        do {
            // No auxiliary SCStream to keep the video alive or handle idle IDRs.
            displayParams.audio = false
            displayParams.cursorInVideo = true
            c = try ViewerSession.connect(displayParams)
        } catch {
            check(false, "第三个控制端连接", "\(error)")
        }
        if let sc = c {
            let pc = Probe(hevc: hevc)
            pc.attach(sc)
            sc.start()
            let first = wait(5) { pc.read { $0.firstFrameUs != 0 } && self.hostHasSession == true }
            check(first && !sc.info.audio, "关闭声音后收到画面")
            Thread.sleep(forTimeInterval: 0.5)
            let keys = pc.read { $0.keyframes }
            sc.requestKeyframe()
            check(wait(2) { pc.read { $0.keyframes } > keys }, "关闭声音后请求关键帧")
            t0 = Clock.nowUs()
            sc.close()
            let hostEnded = wait(3) { self.hostHasSession == false }
            check(hostEnded, "控制端断开", hostEnded ? "被控端 \(ms(since: t0)) ms 后结束会话" : "被控端 3 s 内没结束会话")
            Thread.sleep(forTimeInterval: 0.5)
            check(pc.read { $0.closed.isEmpty }, "主动断开后不再报断开")
        }

        // Every ViewerSession is freed once its connection threads have ended.
        let alive = { [weak a, weak b, weak c] in [a, b, c].compactMap { $0 }.count }
        a = nil
        b = nil
        c = nil
        let freed = wait(3) { alive() == 0 }
        check(freed, "会话对象释放", freed ? "3 个都释放了" : "还剩 \(alive()) 个")

        // Session D: bidirectional virtual file clipboard loopback (C->H and H->C).
        runBidirFileClipTest(hevc: hevc)

        // Sessions E: whole pictures of each codec, 4:2:0 and 4:4:4 (HEVC only).
        for (codec, c444) in hevc ? [(true, true), (true, false), (false, false)] : [(false, false)] {
            runWholePicturesTest(hevc: codec, chroma444: c444)
        }

        // Sessions F: region updates composed as the viewer window does, of each codec, 4:2:0 and 4:4:4.
        for codec in hevc ? [true, false] : [false] {
            for c444 in [false, true] { runRegionsTest(hevc: codec, chroma444: c444) }
        }

        runTcpVideoTest(hevc: hevc)

        TestHost.stop()   // writes out the telemetry log
        latency(telemetryLog)
        return finish()
    }

    /// How far a colour may come out of the stream from what the screen showed: rounding and the codec.
    private static let colourLimit = 4.0

    private func runWholePicturesTest(hevc: Bool, chroma444: Bool) {
        let name = ViewerCodecLabel.label(hevc: hevc, chroma444: chroma444)
        guard !chroma444 || hevc444Supported() && EncoderTrial.hevc444 else {
            note("\(name)：本机硬件不支持，跳过")
            return
        }
        let scene = DispatchQueue.main.sync { RegionScene() }
        defer { DispatchQueue.main.sync { scene.close() } }
        var e: ViewerSession?
        do {
            e = try ViewerSession.connect(params(hevc: hevc, chroma444: chroma444))
        } catch {
            check(false, "\(name) 会话连接", "\(error)")
            return
        }
        guard let se = e else { return }
        let i = se.info
        check(i.hevc == hevc && i.chroma444 == chroma444, "\(name) 协商", "hevc=\(i.hevc) chroma444=\(i.chroma444)")

        let pe = Probe(hevc: hevc, chroma444: chroma444)
        pe.attach(se)
        se.start()
        defer {
            se.close()
            _ = wait(3) { self.hostHasSession == false }
        }
        let gotFrame = wait(5) { pe.read { $0.firstFrameUs != 0 } }
        let decoded = wait(3) { pe.decoder.snapshot().decoded > 0 }
        let snap = pe.decoder.snapshot()
        let fmt444 = snap.pixelFormat == kCVPixelFormatType_444YpCbCr8BiPlanarVideoRange
        check(gotFrame && decoded && snap.errors == 0 && snap.w == i.width && snap.h == i.height && fmt444 == chroma444,
              "\(name) 硬编硬解出帧",
              "\(snap.w)×\(snap.h)，解码 \(snap.decoded) 帧，失败 \(snap.errors) 次，4:4:4=\(fmt444)")
        var off = 255.0
        let same = wait(3) {
            if let p = pe.decoder.last() { off = scene.colourError(in: p) }
            return off <= Self.colourLimit
        }
        check(same, "\(name) 颜色", String(format: "和屏幕上的颜色最多差 %.1f 级", off))
    }

    /// A window of moving stripes and a block changing shade makes the host send region updates
    /// (moves and atlases); the composed picture of the still window has to match the keyframe
    /// asked for afterwards.
    private func runRegionsTest(hevc: Bool, chroma444: Bool) {
        let name = ViewerCodecLabel.label(hevc: hevc, chroma444: chroma444, regions: true)
        guard EncoderTrial.regions(hevc: hevc) else {
            note("\(name)：本机的编码器做不了，跳过")
            return
        }
        guard regionUpdatesSupported() else {
            note("\(name)：本机不支持（要 Metal），跳过")
            return
        }
        let scene = DispatchQueue.main.sync { RegionScene() }
        defer { DispatchQueue.main.sync { scene.close() } }
        var f: ViewerSession?
        do {
            // At a rate whole pictures can't keep up with: otherwise the host may send only those.
            var v = params(hevc: hevc, chroma444: chroma444, regions: true)
            v.fps = min(144, displayRefreshRate(CGMainDisplayID()))
            f = try ViewerSession.connect(v)
        } catch {
            check(false, "\(name)会话连接", "\(error)")
            return
        }
        guard let sf = f else { return }
        let i = sf.info
        check(i.hevc == hevc && i.regions && i.chroma444 == chroma444, "\(name)协商",
              "hevc=\(i.hevc) regions=\(i.regions) chroma444=\(i.chroma444)")
        guard i.regions, let probe = try? RegionProbe(hevc: i.hevc, chroma444: i.chroma444) else { sf.close(); return }
        // What the viewer's window has, too, on screen in a small one.
        let renderer = VideoRenderer(hevc: i.hevc, chroma444: i.chroma444, regions: RegionParser.rust()) { [weak sf] in
            sf?.requestKeyframeThrottled()
        }
        DispatchQueue.main.sync { scene.show(renderer.layer) }
        sf.onFrame = { probe.push($0); renderer.push($0) }
        sf.start()
        defer {
            sf.close()
            _ = wait(3) { self.hostHasSession == false }
        }
        guard wait(5, { probe.snapshot().composed > 0 }) else {
            check(false, "\(name)出画面", "5 s 内没拼出画面")
            return
        }
        DispatchQueue.main.sync { scene.animate(true) }
        // (The host may never choose moves for a 4:2:0 stream here: RegionComposeTests has those.)
        wait(8) { let s = probe.snapshot(); return s.regions >= 60 && s.patches > 0 && (s.moves > 0 || !chroma444) }
        DispatchQueue.main.sync { scene.animate(false) }
        // Still: the host sharpens what it sent blurred, then sends nothing.
        var (seen, since) = (-1, Clock.nowUs())
        wait(4) {
            let n = probe.snapshot().composed
            if n != seen { (seen, since) = (n, Clock.nowUs()) }
            return Clock.nowUs() &- since > 700_000
        }
        let st = probe.snapshot()
        check(st.regions > 0 && st.patches > 0 && (st.moves > 0 || !chroma444) && st.errors == 0, "\(name)拼合",
              "局部更新 \(st.regions) 帧（移动块 \(st.moves) 个，补丁 \(st.patches) 个，4:4:4 打包 \(st.packed) 帧），" +
              "整帧 \(st.plain) 帧，出错 \(st.errors) 次")
        guard let (composed, id) = probe.last() else { return }
        sf.requestKeyframe()
        guard wait(3, { probe.key(after: id) != nil }), let key = probe.key(after: id) else {
            check(false, "\(name)与关键帧一致", "3 s 内没收到关键帧")
            return
        }
        let rect = scene.rect(inStream: (i.width, i.height))
        let (mean, worst, at) = RegionProbe.compare(composed, key, rect)
        check(mean < 3 && worst < 16, "\(name)与关键帧一致",
              String(format: "测试窗口 %d×%d 内亮度平均差 %.2f，最差 32×32 块 %.1f（在 %d,%d）",
                     rect.width, rect.height, mean, worst, at.0, at.1))
        let (after, whole) = (scene.colourError(in: composed), scene.colourError(in: key))
        check(max(after, whole) <= Self.colourLimit, "\(name)颜色",
              String(format: "和屏幕上的颜色最多差：拼合后 %.1f 级，关键帧 %.1f 级", after, whole))
        guard #available(macOS 14.4, *) else { return }
        // The layer shows it at the display's next refresh.
        var shown: CVPixelBuffer?
        var off = (255.0, 255.0)
        let same = wait(2) {
            shown = renderer.layer.sampleBufferRenderer.displayedPixelBuffer()
            guard let shown, CVPixelBufferGetWidth(shown) == i.width, CVPixelBufferGetHeight(shown) == i.height else { return false }
            let (m, w, _) = RegionProbe.compare(shown, key, rect)
            off = (m, w)
            return m < 3 && w < 16
        }
        let (count, failures) = renderer.takeShown()
        check(same && count > 0 && failures == 0, "\(name)上屏",
              shown == nil ? "读不到窗口里显示的画面（送显 \(count) 帧，失败 \(failures) 次）"
                  : String(format: "送显 %d 帧，失败 %d 次；窗口里的画面和关键帧平均差 %.2f，最差块 %.1f", count, failures, off.0, off.1))
    }

    private func runTcpVideoTest(hevc: Bool) {
        var e: ViewerSession?
        do {
            e = try ViewerSession.connect(params(hevc: hevc, videoTransport: "Tcp"))
        } catch {
            check(false, "TCP 视频会话连接", "\(error)")
            return
        }
        guard let se = e else { return }
        let i = se.info
        check(i.videoTcp, "TCP 视频通道协商", "videoTcp=\(i.videoTcp)")

        let pe = Probe(hevc: i.hevc)
        pe.attach(se)
        se.start()
        defer {
            se.close()
            _ = wait(3) { self.hostHasSession == false }
        }
        let gotFrame = wait(5) { pe.read { $0.firstFrameUs != 0 } }
        let decoded = wait(3) { pe.decoder.snapshot().decoded > 0 }
        let snap = pe.decoder.snapshot()
        let st = se.stats()
        check(gotFrame && decoded && snap.errors == 0 && snap.w == i.width && snap.h == i.height && st.videoTcp,
              "TCP 视频解码出帧",
              "\(snap.w)×\(snap.h)，解码 \(snap.decoded) 帧，失败 \(snap.errors) 次，videoTcp=\(st.videoTcp)")
    }

    private func runBidirFileClipTest(hevc: Bool) {
        let fm = FileManager.default
        let workDir = fm.temporaryDirectory.appendingPathComponent("uulan-selftest-clip-\(UUID().uuidString)")
        let srcDir = workDir.appendingPathComponent("src")
        let subDir = srcDir.appendingPathComponent("测试目录/空子目录")
        try? fm.createDirectory(at: subDir, withIntermediateDirectories: true)
        defer { try? fm.removeItem(at: workDir) }

        let fileA = srcDir.appendingPathComponent("中文文件.txt")
        let fileB = srcDir.appendingPathComponent("测试目录/nested.bin")
        let fileEmpty = srcDir.appendingPathComponent("empty.bin")
        let dataA = Data("你好 uulan 双向文件剪贴板！".utf8)
        let dataB = Data((0..<(64 * 1024)).map { UInt8($0 & 0xFF) })
        let dataEmpty = Data()
        try? dataA.write(to: fileA)
        try? dataB.write(to: fileB)
        try? dataEmpty.write(to: fileEmpty)

        // What the viewer copies is kept for the test instead of going on this Mac's pasteboard.
        var hostClips: [(UInt32, [String: Any])] = []
        let clipLock = NSLock()
        TestHost.watchClips(true)
        defer { TestHost.watchClips(false) }
        let pollClips = {
            let got = TestHost.takeClips()
            clipLock.lock(); hostClips += got; clipLock.unlock()
        }

        var d: ViewerSession?
        do {
            d = try ViewerSession.connect(params(hevc: hevc, clipboard: true))
        } catch {
            check(false, "双向剪贴板会话连接", "\(error)")
            return
        }
        guard let sd = d else { return }
        let pd = Probe(hevc: hevc)
        pd.attach(sd)
        sd.start()
        defer {
            sd.close()
            _ = wait(3) { self.hostHasSession == false }
        }
        guard wait(5, { pd.read { $0.firstFrameUs != 0 } && self.hostHasSession == true }) else {
            check(false, "双向剪贴板会话就绪", "5 s 内未就绪")
            return
        }
        check(sd.info.clipboard && sd.info.fileClip && sd.info.fileClipBidir,
              "双向文件剪贴板能力协商",
              "fileClip=\(sd.info.fileClip) fileClipBidir=\(sd.info.fileClipBidir)")

        let viewerId: UInt64 = 9001
        do {
            try ViewerSession.connectViewerFileLink(viewerId: viewerId, host: "127.0.0.1", port: port, token: sd.info.token)
        } catch {
            check(false, "文件连接建立", "\(error)")
            return
        }
        defer {
            ViewerSession.closeViewerFileLink(viewerId: viewerId)
        }

        let srcPaths = [fileA.path, fileEmpty.path, srcDir.appendingPathComponent("测试目录").path]

        // 1. C -> H: Viewer offers local files -> Host decodes, lists, fetches, verifies contents.
        if let c2hJson = ViewerSession.offerViewerFiles(viewerId: viewerId, paths: srcPaths),
           let c2hObj = (try? JSONSerialization.jsonObject(with: Data(c2hJson.utf8))) as? [String: Any],
           let c2hId = (c2hObj["id"] as? NSNumber)?.uint32Value {
            sd.clipboardFiles(c2hJson)
            let gotHostAnnounce = wait(3) {
                pollClips()
                clipLock.lock(); defer { clipLock.unlock() }
                return hostClips.contains { $0.0 == sd.info.token && (($0.1["id"] as? NSNumber)?.uint32Value == c2hId) }
            }
            check(gotHostAnnounce, "C→H 文件通告到达被控端", "clip \(c2hId)")

            if case let .success(entries) = ViewerSession.listHostClip(token: sd.info.token, clip: c2hId) {
                let rels = Set(entries.compactMap { $0["rel"] as? String })
                let hasAll = rels.contains("中文文件.txt") && rels.contains("empty.bin") &&
                    rels.contains("测试目录/nested.bin") && rels.contains("测试目录/空子目录")
                check(hasAll, "C→H 被控端列出文件清单", "共 \(entries.count) 项")
            } else {
                check(false, "C→H 被控端列出文件清单", "listHostClip 失败")
            }

            if case let .success(fetched) = ViewerSession.fetchHostClip(token: sd.info.token, clip: c2hId), fetched.count == 3 {
                let f0 = try? Data(contentsOf: URL(fileURLWithPath: fetched[0]))
                let f1 = try? Data(contentsOf: URL(fileURLWithPath: fetched[1]))
                let f2 = try? Data(contentsOf: URL(fileURLWithPath: fetched[2]).appendingPathComponent("nested.bin"))
                var isDir: ObjCBool = false
                let emptyDirOk = fm.fileExists(atPath: URL(fileURLWithPath: fetched[2]).appendingPathComponent("空子目录").path, isDirectory: &isDir) && isDir.boolValue
                check(f0 == dataA && f1 == dataEmpty && f2 == dataB && emptyDirOk,
                      "C→H 拉取文件与目录内容一致",
                      "返回 \(fetched.count) 个顶层项")
            } else {
                check(false, "C→H 拉取文件与目录内容一致", "fetchHostClip 失败")
            }
        } else {
            check(false, "C→H 登记控制端 ClipShelf", "offerViewerFiles 返回空")
        }

        // 2. H -> C: Host announces files -> Viewer receives ClipboardFiles, lists, fetches, verifies contents.
        TestHost.copyFiles(srcPaths)
        let gotViewerAnnounce = wait(3) { !pd.read { $0.clipFiles }.isEmpty }
        if gotViewerAnnounce,
           let h2cJson = pd.read({ $0.clipFiles.last }),
           let h2cObj = (try? JSONSerialization.jsonObject(with: Data(h2cJson.utf8))) as? [String: Any],
           let h2cId = (h2cObj["id"] as? NSNumber)?.uint32Value {
            check(true, "H→C 文件通告到达控制端", "clip \(h2cId)")

            if case let .success(entries) = ViewerSession.listViewerClip(viewerId: viewerId, clip: h2cId) {
                let rels = Set(entries.compactMap { $0["rel"] as? String })
                let hasAll = rels.contains("中文文件.txt") && rels.contains("empty.bin") &&
                    rels.contains("测试目录/nested.bin") && rels.contains("测试目录/空子目录")
                check(hasAll, "H→C 控制端列出文件清单", "共 \(entries.count) 项")
            } else {
                check(false, "H→C 控制端列出文件清单", "listViewerClip 失败")
            }

            // 3. Isolated NSPasteboard: RemoteClipFilesOffer + ClipboardSync anti-loopback + 2nd paste cache.
            let isoPb = NSPasteboard.withUniqueName()
            defer { isoPb.releaseGlobally() }
            var syncLoopCount = 0
            var fetchCount = 0
            let cbSync = ClipboardSync(
                pasteboard: isoPb,
                send: { _ in syncLoopCount += 1 },
                sendFiles: { _ in syncLoopCount += 1 }
            )
            let tops = h2cObj["tops"] as? [[Any]] ?? []
            let offer = RemoteClipFilesOffer(
                clipId: h2cId,
                count: tops.count,
                fetcher: { cid in
                    fetchCount += 1
                    return ViewerSession.fetchViewerClip(viewerId: viewerId, clip: cid)
                },
                onError: { _ in }
            )
            // Another session's watcher on the same pasteboard: it must not read (and so fetch) them.
            let otherSync = ClipboardSync(
                pasteboard: isoPb,
                send: { _ in syncLoopCount += 1 },
                sendFiles: { _ in syncLoopCount += 1 }
            )
            DispatchQueue.main.sync {
                cbSync.start()
                otherSync.start()
                offer.put(on: isoPb)
                cbSync.markOwn(stagedFiles: true)
                cbSync.checkNow()
                otherSync.checkNow()
                otherSync.checkExistingFilesNow()
                otherSync.stop()
            }
            check(syncLoopCount == 0 && fetchCount == 0,
                  "剪贴板延迟承诺与防回环",
                  "通告回环=\(syncLoopCount) 提前拉取=\(fetchCount)")

            // First paste triggers fetch; second paste hits cache without re-fetching.
            var paste1: [URL] = []
            var paste2: [URL] = []
            DispatchQueue.main.sync {
                paste1 = (isoPb.readObjects(forClasses: [NSURL.self], options: [.urlReadingFileURLsOnly: true]) as? [URL]) ?? []
                paste2 = (isoPb.readObjects(forClasses: [NSURL.self], options: [.urlReadingFileURLsOnly: true]) as? [URL]) ?? []
            }
            let pastedA = paste1.first.flatMap { try? Data(contentsOf: $0) }
            let pastedB = paste1.count >= 3 ? (try? Data(contentsOf: paste1[2].appendingPathComponent("nested.bin"))) : nil
            check(paste1.count == 3 && paste1.map(\.path) == paste2.map(\.path) && fetchCount == 1 && pastedA == dataA && pastedB == dataB,
                  "H→C 剪贴板拉取与二次粘贴命中缓存",
                  "第1次 \(paste1.count) 项，第2次 \(paste2.count) 项，实际拉取次数 \(fetchCount)")

            DispatchQueue.main.sync {
                cbSync.stop()
            }
            let cleared = (isoPb.pasteboardItems ?? []).isEmpty
            check(cleared, "会话结束自动撤回剪贴板承诺")
            checkWeType()
        } else {
            check(false, "H→C 文件通告到达控制端", "3 s 内未收到 ClipboardFiles")
        }

        // 4. Explicit withdrawal C->H.
        pollClips()
        let beforeWithdraw = hostClips.count
        sd.withdrawClipboardFiles()
        let gotWithdraw = wait(3) {
            pollClips()
            clipLock.lock(); defer { clipLock.unlock() }
            return hostClips.dropFirst(beforeWithdraw).contains {
                $0.0 == sd.info.token && (($0.1["tops"] as? [[Any]])?.isEmpty == true)
            }
        }
        check(gotWithdraw, "C→H 撤回剪贴板承诺")
    }

    /// Wall-clock ms of session A's streaming phase.
    private var streamMs: (from: Int64, to: Int64) = (0, 0)

    /// Medians over the host's 500 ms telemetry intervals while A was streaming: what the viewer
    /// reported (capture -> received, capture -> handed to the decoder) and the host's own times.
    /// 微信输入法 turns the picture just synced into a file in its cache: not sent back, and a picture
    /// again here; another picture from it is synced as one.
    private func checkWeType() {
        func png(_ level: UInt8, _ type: NSBitmapImageRep.FileType = .png) -> Data {
            let r = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: 60, pixelsHigh: 40, bitsPerSample: 8,
                                     samplesPerPixel: 4, hasAlpha: true, isPlanar: false,
                                     colorSpaceName: .deviceRGB, bytesPerRow: 240, bitsPerPixel: 32)!
            for i in 0..<9600 { r.bitmapData![i] = i % 4 == 3 ? 255 : i % 4 == 0 ? level : UInt8(i / 240) }
            return r.representation(using: type, properties: [:])!
        }
        let root = FileManager.default.temporaryDirectory.appendingPathComponent("uulan-selftest-\(UUID().uuidString)")
        let cache = root.appendingPathComponent("WeType/dsclp")
        defer { try? FileManager.default.removeItem(at: root) }
        let pb = NSPasteboard.withUniqueName()
        defer { pb.releaseGlobally() }
        var files = 0, pictures: [Data] = []
        let sync = ClipboardSync(pasteboard: pb, send: { _ in }, sendFiles: { _ in files += 1 }, sendImage: { pictures.append($0) })
        var back: Data?, stillFile = false
        DispatchQueue.main.sync {
            try? FileManager.default.createDirectory(at: cache, withIntermediateDirectories: true)
            func put(_ d: Data, _ name: String) {
                let u = cache.appendingPathComponent(name)
                try? d.write(to: u)
                pb.clearContents()
                pb.writeObjects([u as NSURL])
                sync.checkNow()
            }
            sync.start()
            pb.clearContents()
            pb.setData(png(90), forType: .png)
            sync.checkNow()
            put(png(90, .tiff), "1.tiff")  // the same, encoded anew
            back = pb.data(forType: .png)
            stillFile = pb.types?.contains(.fileURL) ?? false
            put(png(200), "2.png")
            sync.stop()
        }
        check(files == 0 && pictures == [png(90), png(200)] && back == png(90) && !stillFile,
              "微信输入法把图片换成文件后放回图片",
              "文件通告 \(files) 图片通告 \(pictures.count) 放回=\(back == png(90)) 仍是文件=\(stillFile)")
    }

    private func latency(_ path: String) {
        guard let text = try? String(contentsOfFile: path, encoding: .utf8) else {
            check(false, "延迟", "没有遥测记录 \(path)")
            return
        }
        var e2e: [Double] = [], e2e95: [Double] = [], rx: [Double] = [], enc: [Double] = [], tx: [Double] = []
        for line in text.split(separator: "\n") {
            guard let o = (try? JSONSerialization.jsonObject(with: Data(line.utf8))) as? [String: Any],
                  o["event"] as? String == "interval", let ts = (o["ts_ms"] as? NSNumber)?.int64Value,
                  ts >= streamMs.from, ts <= streamMs.to,
                  let c = o["client"] as? [String: Any], let h = o["host"] as? [String: Any] else { continue }
            func ms(_ d: [String: Any], _ k: String) -> Double? { (d[k] as? NSNumber).map { $0.doubleValue / 1000 } }
            if let v = ms(c, "e2e_avg_us"), v > 0 { e2e.append(v) }
            if let v = ms(c, "e2e_p95_us"), v > 0 { e2e95.append(v) }
            if let v = ms(c, "cap_to_rx_avg_us"), v > 0 { rx.append(v) }
            if let v = ms(h, "encode_avg_us"), v > 0 { enc.append(v) }
            if let v = ms(h, "cap_to_tx_avg_us"), v > 0 { tx.append(v) }
        }
        func median(_ a: [Double]) -> Double {
            let s = a.sorted()
            return s.isEmpty ? 0 : s[s.count / 2]
        }
        let m = median(e2e)
        // Loopback: capture + 4K encode + reassembly. Far more means frames wait somewhere.
        check(!e2e.isEmpty && m < 50, "延迟", String(
            format: "%d 个 500 ms 区间的中位数：采集→交给解码 %.1f ms（p95 %.1f），采集→收到 %.1f，采集→发出 %.1f，编码 %.1f",
            e2e.count, m, median(e2e95), median(rx), median(tx), median(enc)))
    }
}

/// The host as the app runs it: the Rust engine with this library's adapters.
private enum TestHost {
    /// Nil, or why it couldn't start.
    static func start(port: UInt16, password: String, telemetryLog: String) -> String? {
        guard let e = uulan_hs_test_start(port, password, telemetryLog) else { return nil }
        defer { uulan_free_string(e) }
        return String(cString: e)
    }

    static func stop() { uulan_hs_test_stop() }
    static func disconnect() { uulan_hs_test_disconnect() }
    static var hasSession: Bool { uulan_hs_test_has_session() }
    static func watchClips(_ on: Bool) { uulan_hs_test_watch_clips(on) }

    /// Files the viewer copied (or withdrew: no tops) since the last call: (session token, clip).
    static func takeClips() -> [(UInt32, [String: Any])] {
        guard let p = uulan_hs_test_take_clips() else { return [] }
        defer { uulan_free_string(p) }
        let list = (try? JSONSerialization.jsonObject(with: Data(String(cString: p).utf8))) as? [[String: Any]] ?? []
        return list.compactMap { e in
            guard let t = (e["token"] as? NSNumber)?.uint32Value, let c = e["clip"] as? [String: Any] else { return nil }
            return (t, c)
        }
    }

    /// As if `paths` were copied on this Mac during the session.
    static func copyFiles(_ paths: [String]) {
        guard let data = try? JSONSerialization.data(withJSONObject: paths) else { return }
        String(decoding: data, as: UTF8.self).withCString { uulan_hs_test_copy_files($0) }
    }
}

/// What one session delivered.
private final class Probe {
    private let lock = NSLock()
    var frames = 0
    var keyframes = 0
    var bytes = 0
    var firstFrameUs: UInt64 = 0
    var firstKey = false
    var lastKeyUs: UInt64 = 0
    var cursorShapes = 0
    var sizes: [(Int, Int, UInt32)] = []
    var clipFiles: [String] = []
    var closed: [String] = []
    let decoder: SelfTestDecoder

    init(hevc: Bool, chroma444: Bool = false) {
        decoder = SelfTestDecoder(hevc: hevc, chroma444: chroma444)
    }

    func read<T>(_ f: (Probe) -> T) -> T {
        lock.lock(); defer { lock.unlock() }
        return f(self)
    }

    func attach(_ s: ViewerSession) {
        s.onFrame = { [self] f in
            let now = Clock.nowUs()
            lock.lock()
            frames += 1
            bytes += f.data.count
            if firstFrameUs == 0 {
                firstFrameUs = now
                firstKey = f.key
            }
            if f.key {
                keyframes += 1
                lastKeyUs = now
            }
            lock.unlock()
            decoder.decode(f)
        }
        s.onEvent = { [self] ev in
            lock.lock(); defer { lock.unlock() }
            switch ev {
            case .cursorShape: cursorShapes += 1
            case let .clipboardFiles(json): clipFiles.append(json)
            case let .streamSize(w, h, first): sizes.append((w, h, first))
            case let .closed(why): closed.append(why)
            default: break
            }
        }
    }
}

/// VideoToolbox decode without a display (the window's AVSampleBufferDisplayLayer needs one).
private final class SelfTestDecoder {
    private let queue = DispatchQueue(label: "uulan.selftest.decode", qos: .userInteractive)
    private let builder: SampleBuilder
    private var session: VTDecompressionSession?
    private var format: CMVideoFormatDescription?
    private let lock = NSLock()
    private let chroma444: Bool
    private var decoded = 0
    private var errors = 0
    private var size = (0, 0)
    private var pixelFormat: OSType = 0
    private var latest: CVPixelBuffer?

    init(hevc: Bool, chroma444: Bool = false) {
        self.chroma444 = chroma444
        builder = SampleBuilder(hevc: hevc, chroma444: chroma444)
    }

    func snapshot() -> (decoded: Int, errors: Int, w: Int, h: Int, pixelFormat: OSType) {
        lock.lock(); defer { lock.unlock() }
        return (decoded, errors, size.0, size.1, pixelFormat)
    }

    /// The last picture.
    func last() -> CVPixelBuffer? {
        lock.lock(); defer { lock.unlock() }
        return latest
    }

    private func failed() {
        lock.lock(); errors += 1; lock.unlock()
    }

    /// Any thread. Decodes on a queue of its own, as the window's VideoRenderer does: the
    /// connection's receive thread must not wait for the decoder.
    func decode(_ f: VideoFrame) {
        queue.async { [self] in decodeNow(f) }
    }

    private func decodeNow(_ f: VideoFrame) {
        guard let sb = builder.build(f), let fmt = builder.format else { return }
        if session == nil || format.map({ !CMFormatDescriptionEqual($0, otherFormatDescription: fmt) }) ?? true {
            if let s = session { VTDecompressionSessionInvalidate(s) }
            session = nil
            var s: VTDecompressionSession?
            let fmtType = chroma444
                ? kCVPixelFormatType_444YpCbCr8BiPlanarVideoRange
                : kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange
            let attrs = [kCVPixelBufferPixelFormatTypeKey: fmtType] as CFDictionary
            guard VTDecompressionSessionCreate(allocator: nil, formatDescription: fmt, decoderSpecification: nil,
                                               imageBufferAttributes: attrs, outputCallback: nil,
                                               decompressionSessionOut: &s) == noErr, let s else {
                failed()
                return
            }
            session = s
            format = fmt
        }
        guard let s = session else { return }
        let st = VTDecompressionSessionDecodeFrame(s, sampleBuffer: sb, flags: [], infoFlagsOut: nil) { [self] status, _, image, _, _ in
            lock.lock(); defer { lock.unlock() }
            if status == noErr, let image {
                decoded += 1
                size = (CVPixelBufferGetWidth(image), CVPixelBufferGetHeight(image))
                pixelFormat = CVPixelBufferGetPixelFormatType(image)
                latest = image
            } else {
                errors += 1
            }
        }
        if st != noErr { failed() }
    }

    deinit {
        if let s = session { VTDecompressionSessionInvalidate(s) }
    }
}

/// The region-update session's frames composed by the viewer's own compositor.
private final class RegionProbe {
    private let queue = DispatchQueue(label: "uulan.selftest.regions", qos: .userInteractive)
    private let compositor: RegionCompositor
    private let parser = RegionParser.rust()
    private let lock = NSLock()
    private var stats = (composed: 0, plain: 0, regions: 0, moves: 0, patches: 0, packed: 0, errors: 0)
    private var latest: (CVPixelBuffer, UInt32)?
    private var latestKey: (CVPixelBuffer, UInt32)?

    init(hevc: Bool, chroma444: Bool) throws {
        compositor = try RegionCompositor(hevc: hevc, chroma444: chroma444, parser: parser)
    }

    func push(_ f: VideoFrame) {
        queue.async { [self] in apply(f) }
    }

    private func apply(_ f: VideoFrame) {
        let size = latest.map { (CVPixelBufferGetWidth($0.0), CVPixelBufferGetHeight($0.0)) }
        let u = f.isRegion ? size.flatMap { parser.decode(f.data, $0.0, $0.1, f.id) } : nil
        do {
            let picture = try compositor.apply(f)
            lock.lock()
            latest = (picture, f.id)
            if f.key { latestKey = (picture, f.id) }
            stats.composed += 1
            if let u {
                stats.regions += 1
                stats.moves += u.moves.count
                stats.patches += u.copies.count
                if u.packed444 { stats.packed += 1 }
            } else if !f.isRegion {
                stats.plain += 1
            }
            lock.unlock()
        } catch {
            log("selftest: region frame \(f.id) rejected: \(error)")
            compositor.invalidate()
            lock.lock(); stats.errors += 1; lock.unlock()
        }
    }

    func snapshot() -> (composed: Int, plain: Int, regions: Int, moves: Int, patches: Int, packed: Int, errors: Int) {
        lock.lock(); defer { lock.unlock() }
        return stats
    }

    /// The last picture and its frame id.
    func last() -> (CVPixelBuffer, UInt32)? {
        queue.sync {}
        lock.lock(); defer { lock.unlock() }
        return latest
    }

    /// The last keyframe's picture, if it came after frame `id` (others may have followed it).
    func key(after id: UInt32) -> CVPixelBuffer? {
        lock.lock(); defer { lock.unlock() }
        return latestKey.flatMap { $0.1 > id ? $0.0 : nil }
    }

    /// Luma differences inside `r`: the mean, and the worst 32×32 block's mean and where it is.
    static func compare(_ a: CVPixelBuffer, _ b: CVPixelBuffer, _ r: (x: Int, y: Int, width: Int, height: Int))
        -> (Double, Double, (Int, Int)) {
        func luma(_ pb: CVPixelBuffer) -> (Int, Int) -> Int {
            CVPixelBufferLockBaseAddress(pb, .readOnly)
            if CVPixelBufferGetPixelFormatType(pb) == kCVPixelFormatType_32BGRA {
                let base = CVPixelBufferGetBaseAddress(pb)!.assumingMemoryBound(to: UInt8.self)
                let stride = CVPixelBufferGetBytesPerRow(pb)
                return { x, y in
                    let p = base + y * stride + 4 * x
                    return (19 * Int(p[0]) + 183 * Int(p[1]) + 54 * Int(p[2])) >> 8
                }
            }
            let base = CVPixelBufferGetBaseAddressOfPlane(pb, 0)!.assumingMemoryBound(to: UInt8.self)
            let stride = CVPixelBufferGetBytesPerRowOfPlane(pb, 0)
            return { x, y in Int(base[y * stride + x]) }
        }
        defer {
            CVPixelBufferUnlockBaseAddress(a, .readOnly)
            CVPixelBufferUnlockBaseAddress(b, .readOnly)
        }
        let (la, lb) = (luma(a), luma(b))
        var total = 0, worst = 0.0, at = (0, 0)
        for by in stride(from: r.y, to: r.y + r.height - 31, by: 32) {
            for bx in stride(from: r.x, to: r.x + r.width - 31, by: 32) {
                var sum = 0
                for y in by..<by + 32 { for x in bx..<bx + 32 { sum += abs(la(x, y) - lb(x, y)) } }
                total += sum
                if Double(sum) / 1024 > worst { worst = Double(sum) / 1024; at = (bx, by) }
            }
        }
        let n = (r.width / 32) * (r.height / 32) * 1024
        return (n > 0 ? Double(total) / Double(n) : 0, worst, at)
    }
}

/// A gray window on the main display: stripes scrolling up, a block changing shade and a row of
/// colours that stay.
private final class RegionScene {
    private let window: NSWindow
    private let stripes = CALayer()
    private let block = CALayer()
    private var timer: Timer?
    private var tick = 0
    private static let size = CGSize(width: 480, height: 320)
    /// In sRGB. The greys show a wrong gamma, the others a wrong matrix, too.
    private static let colours: [[Double]] = [
        [32, 32, 32], [64, 64, 64], [128, 128, 128], [192, 192, 192], [220, 50, 40], [40, 180, 70], [40, 80, 200], [224, 172, 140],
    ]
    private static func place(ofColour i: Int) -> CGRect { CGRect(x: 16 + 56 * i, y: 12, width: 48, height: 32) }

    init() {
        let screen = NSScreen.screens[0].frame
        let frame = NSRect(x: screen.minX + 160, y: screen.minY + 160, width: Self.size.width, height: Self.size.height)
        window = NSWindow(contentRect: frame, styleMask: .borderless, backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        window.level = .floating
        window.ignoresMouseEvents = true
        window.backgroundColor = NSColor(white: 0.5, alpha: 1)
        let view = NSView(frame: NSRect(origin: .zero, size: Self.size))
        view.wantsLayer = true
        view.layer!.masksToBounds = true
        stripes.contents = Self.stripesImage()
        stripes.frame = CGRect(x: 0, y: 0, width: Self.size.width, height: 2400)
        stripes.contentsGravity = .resize
        view.layer!.addSublayer(stripes)
        block.frame = CGRect(x: 320, y: 96, width: 128, height: 128)
        block.backgroundColor = CGColor(gray: 0.2, alpha: 1)
        view.layer!.addSublayer(block)
        for (i, c) in Self.colours.enumerated() {
            let l = CALayer()
            l.frame = Self.place(ofColour: i)
            l.backgroundColor = CGColor(srgbRed: c[0] / 255, green: c[1] / 255, blue: c[2] / 255, alpha: 1)
            view.layer!.addSublayer(l)
        }
        window.contentView = view
        window.orderFrontRegardless()
    }

    /// Lines of text-like dashes in shades of gray.
    private static func stripesImage() -> CGImage? {
        let (w, h) = (Int(size.width), 2400)
        guard let ctx = CGContext(data: nil, width: w, height: h, bitsPerComponent: 8, bytesPerRow: w,
                                  space: CGColorSpaceCreateDeviceGray(), bitmapInfo: CGImageAlphaInfo.none.rawValue) else { return nil }
        ctx.setFillColor(gray: 0.92, alpha: 1)
        ctx.fill(CGRect(x: 0, y: 0, width: w, height: h))
        var seed: UInt32 = 12345
        func next(_ n: Int) -> Int { seed = seed &* 1_103_515_245 &+ 12345; return Int(seed >> 16) % n }
        for line in stride(from: 8, to: h - 16, by: 20) {
            var x = 12
            while x < w - 40 {
                let len = 8 + next(48)
                ctx.setFillColor(gray: CGFloat(next(5)) * 0.12, alpha: 1)
                ctx.fill(CGRect(x: x, y: line, width: min(len, w - 12 - x), height: 10))
                x += len + 6 + next(10)
            }
        }
        return ctx.makeImage()
    }

    func animate(_ on: Bool) {
        timer?.invalidate()
        timer = nil
        guard on else { return }
        timer = Timer.scheduledTimer(withTimeInterval: 1.0 / Double(displayRefreshRate(CGMainDisplayID())), repeats: true) { [weak self] _ in self?.step() }
    }

    private func step() {
        tick += 1
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        stripes.frame.origin.y = -CGFloat((tick * 6) % 2000)
        block.backgroundColor = CGColor(gray: CGFloat(tick % 40) / 40, alpha: 1)
        CATransaction.commit()
    }

    /// The window in stream pixels (the main display streamed at `size`), a margin left out.
    func rect(inStream size: (Int, Int)) -> (x: Int, y: Int, width: Int, height: Int) {
        let r = place(CGRect(origin: .zero, size: Self.size), inStream: size).insetBy(dx: 8, dy: 8)
        return (Int(r.minX.rounded()), Int(r.minY.rounded()), Int(r.width.rounded()), Int(r.height.rounded()))
    }

    /// Part of the window (in points from its bottom left) in stream pixels.
    private func place(_ r: CGRect, inStream size: (Int, Int)) -> CGRect {
        let bounds = CGDisplayBounds(CGMainDisplayID())
        let f = window.frame
        let (sx, sy) = (Double(size.0) / bounds.width, Double(size.1) / bounds.height)
        let top = NSScreen.screens[0].frame.height - f.minY - r.maxY - bounds.minY
        return CGRect(x: (f.minX - bounds.minX + r.minX) * sx, y: top * sy, width: r.width * sx, height: r.height * sy)
    }

    /// How far the row of colours in a picture of the stream is from what it was drawn with: the
    /// worst channel of them all, in levels of 255.
    func colourError(in pb: CVPixelBuffer) -> Double {
        let size = (CVPixelBufferGetWidth(pb), CVPixelBufferGetHeight(pb))
        CVPixelBufferLockBaseAddress(pb, .readOnly)
        defer { CVPixelBufferUnlockBaseAddress(pb, .readOnly) }
        let format = CVPixelBufferGetPixelFormatType(pb)
        func plane(_ i: Int) -> (UnsafePointer<UInt8>, Int) {
            let base = CVPixelBufferIsPlanar(pb) ? CVPixelBufferGetBaseAddressOfPlane(pb, i) : CVPixelBufferGetBaseAddress(pb)
            let stride = CVPixelBufferIsPlanar(pb) ? CVPixelBufferGetBytesPerRowOfPlane(pb, i) : CVPixelBufferGetBytesPerRow(pb)
            return (UnsafePointer(base!.assumingMemoryBound(to: UInt8.self)), stride)
        }
        func rgb(_ x: Int, _ y: Int) -> [Double] {
            let (first, stride) = plane(0)
            if format == kCVPixelFormatType_32BGRA { return (0..<3).map { Double(first[y * stride + 4 * x + 2 - $0]) } }
            // BT.709, studio range (PROTOCOL.md).
            let half = format == kCVPixelFormatType_444YpCbCr8BiPlanarVideoRange ? 1 : 2
            let (chroma, width) = plane(1)
            let at = y / half * width + x / half * 2
            let l = (Double(first[y * stride + x]) - 16) / 219
            let (cb, cr) = ((Double(chroma[at]) - 128) / 224, (Double(chroma[at + 1]) - 128) / 224)
            return [l + 1.5748 * cr, l - 0.187324 * cb - 0.468124 * cr, l + 1.8556 * cb].map { $0 * 255 }
        }
        return Self.colours.enumerated().map { i, want in
            // The mean of 8×8 pixels in the middle.
            let r = place(Self.place(ofColour: i), inStream: size)
            var mean = [0.0, 0.0, 0.0]
            for p in 0..<64 {
                for (c, v) in rgb(Int(r.midX) - 4 + p % 8, Int(r.midY) - 4 + p / 8).enumerated() { mean[c] += v / 64 }
            }
            return zip(mean, want).map { abs($0 - $1) }.max()!
        }.max()!
    }

    private var viewer: NSWindow?

    /// `layer` in a small window of its own, next to the scene.
    func show(_ layer: CALayer) {
        let w = NSWindow(contentRect: NSRect(x: window.frame.maxX + 16, y: window.frame.minY, width: 96, height: 54),
                         styleMask: .borderless, backing: .buffered, defer: false)
        w.isReleasedWhenClosed = false
        w.level = .floating
        w.ignoresMouseEvents = true
        let view = NSView(frame: NSRect(x: 0, y: 0, width: 96, height: 54))
        view.wantsLayer = true
        layer.frame = view.bounds
        view.layer!.addSublayer(layer)
        w.contentView = view
        w.orderFrontRegardless()
        viewer = w
    }

    func close() {
        animate(false)
        viewer?.close()
        viewer = nil
        window.orderOut(nil)
        window.close()
    }
}
