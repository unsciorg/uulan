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
                        clipboard: Bool = false, chroma444: Bool = false, videoTransport: String = "Auto") -> ViewerParams {
        var v = ViewerParams(host: "127.0.0.1", password: pw ?? password)
        v.port = p ?? port
        v.fps = 60
        v.kbps = 20_000
        v.hevc = hevc
        v.audio = true
        v.clipboard = clipboard
        v.chroma444 = chroma444
        v.videoTransport = videoTransport
        return v
    }

    // MARK: the test

    private func run() -> Int32 {
        let hevc = VTIsHardwareDecodeSupported(kCMVideoCodecType_HEVC)
        say("uulan 本机自测：被控端和控制端都在这台 Mac 上，经 127.0.0.1:\(port) 连接（\(hevc ? "HEVC" : "H.264")）")
        guard CGPreflightScreenCaptureAccess() else {
            check(false, "屏幕录制权限", "uulan.app 没有（系统设置 › 隐私与安全性 › 屏幕录制）")
            return finish()
        }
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

        // Session A: the stream.
        var t0 = Clock.nowUs()
        var a: ViewerSession?
        do {
            a = try ViewerSession.connect(params(hevc: hevc))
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
            c = try ViewerSession.connect(params(hevc: hevc))
        } catch {
            check(false, "第三个控制端连接", "\(error)")
        }
        if let sc = c {
            let pc = Probe(hevc: hevc)
            pc.attach(sc)
            sc.start()
            wait(5) { pc.read { $0.firstFrameUs != 0 } && self.hostHasSession == true }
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

        // Session E: HEVC 4:4:4 end-to-end hardware encode & decode loopback.
        runHevc444Test(hevc: hevc)
        runTcpVideoTest(hevc: hevc)

        TestHost.stop()   // writes out the telemetry log
        latency(telemetryLog)
        return finish()
    }

    private func runHevc444Test(hevc: Bool) {
        guard hevc && hevc444Supported() else {
            note("HEVC 4:4:4：本机硬件不支持 HEVC 4:4:4，跳过")
            return
        }
        var e: ViewerSession?
        do {
            e = try ViewerSession.connect(params(hevc: true, chroma444: true))
        } catch {
            check(false, "HEVC 4:4:4 会话连接", "\(error)")
            return
        }
        guard let se = e else { return }
        let i = se.info
        check(i.hevc && i.chroma444, "HEVC 4:4:4 协商", "hevc=\(i.hevc) chroma444=\(i.chroma444)")

        let pe = Probe(hevc: true, chroma444: true)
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
        check(gotFrame && decoded && snap.errors == 0 && snap.w == i.width && snap.h == i.height && fmt444,
              "HEVC 4:4:4 硬编硬解出帧",
              "\(snap.w)×\(snap.h)，解码 \(snap.decoded) 帧，失败 \(snap.errors) 次，4:4:4=\(fmt444)")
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
            DispatchQueue.main.sync {
                cbSync.start()
                isoPb.clearContents()
                isoPb.writeObjects(offer.items)
                cbSync.markOwn(stagedFiles: true)
                cbSync.checkNow()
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

    init(hevc: Bool, chroma444: Bool = false) {
        self.chroma444 = chroma444
        builder = SampleBuilder(hevc: hevc, chroma444: chroma444)
    }

    func snapshot() -> (decoded: Int, errors: Int, w: Int, h: Int, pixelFormat: OSType) {
        lock.lock(); defer { lock.unlock() }
        return (decoded, errors, size.0, size.1, pixelFormat)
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
