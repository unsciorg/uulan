import AppKit
import CUulan
import Darwin
import Foundation
import ScreenCaptureKit
import UulanAppleCore

struct HostOptions {
    var port: UInt16 = 47800
    var maxFps = 144
    var maxBitrateKbps = 400_000
    var scrollScale = 0.4
    var telemetryLogPath: String = TelemetryLogger.defaultPath
}

/// What the menu bar shows about the active session.
struct SessionStatus {
    let peer: String
    let width: Int
    let height: Int
    let fps: Int
    let kbps: Int
    let hevc: Bool
    let displayName: String
    let audio: Bool
}

/// TCP control server. One active session at a time; a new connection replaces the old one.
final class ControlServer {
    private let opts: HostOptions
    private let udp: UdpServer
    private let telemetryLogger: TelemetryLogger
    private let lock = NSLock()
    private var current: Session?
    private var _password: String
    private var _enabled = true

    /// Called on the main queue whenever a session starts (non-nil) or ends (nil).
    var onStatus: ((SessionStatus?) -> Void)?

    /// File transfer lives in Rust (crates/core/src/files.rs); without these (the command-line
    /// host) file connections are answered "not available". Any thread.
    /// A checked file connection: the handler owns `fd` from then on and answers FILE_HELLO.
    var onFileConnection: ((_ fd: Int32, _ token: UInt32) -> Void)?
    /// The viewer asked for the files copied on this Mac (`paths` may be empty).
    /// `paths` nil: what is on the pasteboard are the files the viewer itself copied.
    var onFilePull: ((_ token: UInt32, _ paths: [String]?) -> Void)?
    /// The viewer announced copied files (CLIP_FILES); optional hook for tests (when set,
    /// the host does not touch NSPasteboard.general).
    var onClipboardFiles: ((_ token: UInt32, _ clip: [String: Any]) -> Void)?
    /// The session with `token` ended (its file connection goes with it).
    var onSessionEnd: ((_ token: UInt32) -> Void)?

    /// Files the viewer pasted arrived (Rust): onto the pasteboard, then ⌘V in the current session.
    func pasteFiles(_ paths: [String]) {
        lock.lock()
        let s = current
        lock.unlock()
        s?.pasteFiles(paths)
    }

    /// Announces files on the current session's clipboard (used by SelfTest without touching NSPasteboard.general).
    func announceClipboardFiles(_ paths: [String]) {
        lock.lock()
        let s = current
        lock.unlock()
        s?.announceFiles(paths)
    }

    init(opts: HostOptions, udp: UdpServer, password: String) {
        self.opts = opts
        self.udp = udp
        self.telemetryLogger = TelemetryLogger(path: opts.telemetryLogPath)
        _password = password
    }

    var password: String {
        get { lock.lock(); defer { lock.unlock() }; return _password }
        set { lock.lock(); _password = newValue; lock.unlock() }
    }

    /// Off: new connections are closed at once and the current session ends.
    var enabled: Bool {
        get { lock.lock(); defer { lock.unlock() }; return _enabled }
        set {
            lock.lock(); _enabled = newValue; lock.unlock()
            if !newValue { disconnectCurrent() }
        }
    }

    func disconnectCurrent() {
        lock.lock()
        let s = current
        lock.unlock()
        s?.stop(reason: "disconnected on this Mac", bye: P.byeClosedOnHost)
    }

    func shutdown() {
        disconnectCurrent()
        telemetryLogger.close()
    }

    func start() throws {
        let fd = socket(AF_INET, SOCK_STREAM, 0)
        guard fd >= 0 else { throw HostError.socket("tcp socket: \(errno)") }
        var one: Int32 = 1
        setsockopt(fd, SOL_SOCKET, SO_REUSEADDR, &one, socklen_t(MemoryLayout<Int32>.size))
        var addr = sockaddr_in()
        addr.sin_len = UInt8(MemoryLayout<sockaddr_in>.size)
        addr.sin_family = sa_family_t(AF_INET)
        addr.sin_port = opts.port.bigEndian
        addr.sin_addr.s_addr = INADDR_ANY
        let r = withUnsafePointer(to: &addr) {
            $0.withMemoryRebound(to: sockaddr.self, capacity: 1) {
                bind(fd, $0, socklen_t(MemoryLayout<sockaddr_in>.size))
            }
        }
        guard r == 0 else { throw bindFailed("TCP", port: opts.port, errno: errno) }
        guard listen(fd, 4) == 0 else { throw HostError.socket("listen: \(errno)") }

        let t = Thread { [weak self] in
            while true {
                var peer = sockaddr_in()
                var len = socklen_t(MemoryLayout<sockaddr_in>.size)
                let cfd = withUnsafeMutablePointer(to: &peer) {
                    $0.withMemoryRebound(to: sockaddr.self, capacity: 1) { accept(fd, $0, &len) }
                }
                if cfd < 0 { continue }
                guard let self = self else { close(cfd); return }
                guard self.enabled else { close(cfd); continue }
                self.handle(fd: cfd, peer: peer)
            }
        }
        t.name = "uulan.tcp.accept"
        t.start()
    }

    private func handle(fd: Int32, peer: sockaddr_in) {
        var one: Int32 = 1
        setsockopt(fd, IPPROTO_TCP, TCP_NODELAY, &one, socklen_t(MemoryLayout<Int32>.size))
        setsockopt(fd, SOL_SOCKET, SO_NOSIGPIPE, &one, socklen_t(MemoryLayout<Int32>.size))
        log("TCP connection from \(ipString(peer.sin_addr.s_addr))")
        let t = Thread { [self] in
            // The first message says what the connection is: a session (Hello) or the file
            // connection of the current one (FILE_HELLO).
            var tv = timeval(tv_sec: 10, tv_usec: 0)
            setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &tv, socklen_t(MemoryLayout<timeval>.size))
            let first = readMessage(fd)
            tv = timeval(tv_sec: 0, tv_usec: 0)
            setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &tv, socklen_t(MemoryLayout<timeval>.size))
            guard let (type, payload) = first else { close(fd); return }
            if type == P.fileHello {
                fileConnection(fd: fd, peerIP: peer.sin_addr.s_addr, payload: payload)
                return
            }
            if type == P.videoHello {
                videoConnection(fd: fd, peerIP: peer.sin_addr.s_addr, payload: payload)
                return
            }
            let s = Session(fd: fd, peerIP: peer.sin_addr.s_addr, opts: opts, udp: udp,
                            telemetryLogger: telemetryLogger, server: self)
            s.run(first: (type, payload))
        }
        t.name = "uulan.session"
        t.qualityOfService = .userInteractive
        t.start()
    }

    private func fileConnection(fd: Int32, peerIP: UInt32, payload: [UInt8]) {
        var r = Reader(payload)
        let token = r.u32()
        lock.lock()
        let s = current
        lock.unlock()
        let reply = { (status: UInt8) in
            var w = Writer(capacity: 6)
            w.u32(2); w.u8(P.fileHello); w.u8(status)
            _ = w.bytes.withUnsafeBytes { Darwin.send(fd, $0.baseAddress!, w.bytes.count, 0) }
            Darwin.shutdown(fd, SHUT_RDWR)
            Darwin.close(fd)
        }
        guard let s, let token, s.token == token, s.peerIP == peerIP, s.isLive else {
            log("file connection from \(ipString(peerIP)) refused: no such session")
            reply(1); return
        }
        guard let handler = onFileConnection else { reply(2); return }
        log("file connection from \(ipString(peerIP))")
        handler(fd, token)
    }

    private func videoConnection(fd: Int32, peerIP: UInt32, payload: [UInt8]) {
        var r = Reader(payload)
        let token = r.u32()
        lock.lock()
        let s = current
        lock.unlock()
        guard let s, let token, s.token == token, s.peerIP == peerIP, s.isLive else {
            log("TCP video connection from \(ipString(peerIP)) refused: no such session")
            var w = Writer(capacity: 6)
            w.u32(2); w.u8(P.videoHello); w.u8(1)
            _ = w.bytes.withUnsafeBytes { Darwin.send(fd, $0.baseAddress!, w.bytes.count, 0) }
            Darwin.shutdown(fd, SHUT_RDWR)
            Darwin.close(fd)
            return
        }
        log("TCP video connection from \(ipString(peerIP))")
        s.attachTcpVideo(fd: fd)
    }

    /// Called by a session once its password checked out: it becomes the active one.
    fileprivate func activate(_ s: Session) {
        lock.lock()
        let old = current
        current = s
        lock.unlock()
        if old !== s { old?.stop(reason: "replaced by new connection", bye: P.byeReplaced) }
    }

    fileprivate func sessionEnded(_ s: Session) {
        onSessionEnd?(s.token)
    }

    fileprivate func filePull(_ s: Session, _ paths: [String]?) {
        onFilePull?(s.token, paths)
    }

    fileprivate func clipboardFiles(_ s: Session, _ clip: [String: Any]) -> Bool {
        guard let cb = onClipboardFiles else { return false }
        cb(s.token, clip)
        return true
    }

    fileprivate func publish(_ s: Session, _ status: SessionStatus?) {
        lock.lock()
        let isCurrent = current === s
        if status == nil && isCurrent { current = nil }
        lock.unlock()
        guard isCurrent else { return }
        DispatchQueue.main.async { self.onStatus?(status) }
    }
}

final class Session {
    private let fd: Int32
    fileprivate let peerIP: UInt32
    private let opts: HostOptions
    private let udp: UdpServer
    private let telemetryLogger: TelemetryLogger
    private weak var server: ControlServer?
    fileprivate let token = UInt32.random(in: 1...UInt32.max)
    /// This session put the privacy screen up (main thread).
    private var privacyActive = false
    /// Whether the capture filter has already excluded the privacy windows (main thread).
    private var privacyReady = false
    /// Desired 熄屏 state for the active privacy screen (main thread).
    private var privacyDark = false
    /// Picture sent by the viewer for this session's privacy screen (main thread).
    private var privacyImageData: Data?
    /// Reassembly buffer for an in-flight P.privacyImage transfer (control read thread).
    private var privacyImageRx: (total: Int, buf: Data)?
    /// The viewer asked for the pointer in the video: the privacy screen leaves it visible here
    /// (hiding it would take it out of the stream too).
    private var cursorInVideo = false

    /// Started and not stopped yet.
    fileprivate var isLive: Bool {
        stateLock.lock(); defer { stateLock.unlock() }
        return started && !stopped
    }

    private let writeLock = NSLock()
    private let fdLock = NSLock()
    private let stateLock = NSLock()
    private let telemetryLock = NSLock()

    private var sendClosed = false
    private var fdClosed = false
    private var stopped = false
    private var started = false
    private var capture: ScreenCapture?
    private var encoder: VideoEncoder?
    private var tcpVideo: TcpVideoSender?
    private var input: InputInjector?
    private var cursor: CursorMonitor?
    private var clipboard: ClipboardSync?
    private var fileClipBidir = false
    /// Main thread only: viewer's copied files offered lazily on this Mac's pasteboard.
    private var remoteFiles: RemoteClipFilesOffer?
    private var remoteFilesChange = -1
    private var remoteClipCache: [UInt32: [String]] = [:]
    /// Protected by `stateLock`: monotonic generation for remote clipboard offers & local file flag.
    private var remoteClipGen: UInt64 = 0
    private var announcedLocalFiles = false
    private var awdl: AwdlGuard.Hold?
    private var awake: DisplayAwake?
    /// Holds a VirtualScreen.acquire (released in stop).
    private var holdsVirtualScreen = false

    // Session metadata for status updates & telemetry.
    private var telemetryEnabled = false
    private var sessionWidth = 0
    private var sessionHeight = 0
    private var sessionHevc = false
    private var sessionChroma444 = false
    private var sessionDisplayName = ""
    private var sessionAudio = false

    // Adaptive controller & 500 ms metrics queue (accessed exclusively on `metricsQueue` after start).
    private let metricsQueue = DispatchQueue(label: "uulan.session.metrics", qos: .utility)
    private let clipQueue = DispatchQueue(label: "uulan.session.clipboard", qos: .userInitiated)
    private var metricsTimer: DispatchSourceTimer?
    private var adaptive: AdaptiveController?
    /// Client window is minimized (metricsQueue only): capture and encode at `P.hiddenFps`.
    private var hidden = false

    // Stream size (metricsQueue only after start). `base` is what the session negotiated; the
    // stream shrinks to the client's window (`viewport`) and, on a congested link, by
    // `congestScales[congestLevel]` — always keeping the display's aspect ratio.
    private var nativeW = 0, nativeH = 0, baseW = 0, baseH = 0, curW = 0, curH = 0
    private var displayWidthPts = 0
    /// Stream pixels per display point at the stream's current size: how big the pointer is drawn.
    private var cursorScale: Double { Double(curW) / Double(max(1, displayWidthPts)) }
    private var viewportW = 0, viewportH = 0
    private static let congestScales: [Double] = [1.0, 0.75, 0.5]
    private var congestLevel = 0
    private var netBadWindows: [Bool] = []
    private var cleanSecs = 0
    private var congestHoldUntilUs: UInt64 = 0
    private var lastResizeUs: UInt64 = 0
    private var resizeScheduled = false
    private var encoderOutput: VideoEncoder.Output?
    private let encoderSink = EncoderSink()
    private var hasDownscaler = false
    private var lockObservers: [NSObjectProtocol] = []
    private var lastForcedKeyUs: UInt64 = 0
    private var pace = PaceController()
    private var tickIndex = 0
    private var oneSecAccum = OneSecMetrics()
    private var oneSecEncSumUs: UInt64 = 0
    private var oneSecClientReports = 0

    // 5-second stdout rollup (metricsQueue only).
    private var fiveSecCapFrames = 0
    private var fiveSecCapDelaySum: UInt64 = 0
    private var fiveSecCapDelayMax: UInt64 = 0
    private var fiveSecEncFrames = 0
    private var fiveSecEncDropped = 0
    private var fiveSecEncKeyframes = 0
    private var fiveSecEncSum: UInt64 = 0
    private var fiveSecEncMax: UInt64 = 0
    private var fiveSecPipeSum: UInt64 = 0
    private var fiveSecPipeMax: UInt64 = 0
    private var fiveSecUdpBytes = 0
    private var fiveSecUdpRetrans = 0
    private var fiveSecUdpErrors = 0
    private var fiveSecClientE2eP95: UInt32 = 0
    private var fiveSecClientDecodeP95: UInt32 = 0
    private var fiveSecClientPresentP95: UInt32 = 0
    private var fiveSecHasClient = false

    // Incoming client telemetry state (guarded by `telemetryLock`).
    private var prevTelemetry: ClientTelemetry?
    private var lastTelemetrySeq: UInt32 = 0
    private var hasPrevTelemetry = false
    private var lastTelemetryReceivedUs: UInt64 = 0
    private var pendingTelemetryDeltas: [ClientTelemetryDelta] = []

    init(fd: Int32, peerIP: UInt32, opts: HostOptions, udp: UdpServer,
         telemetryLogger: TelemetryLogger, server: ControlServer) {
        self.fd = fd
        self.peerIP = peerIP
        self.opts = opts
        self.udp = udp
        self.telemetryLogger = telemetryLogger
        self.server = server
    }

    deinit {
        closeFd()
    }

    func run(first: (UInt8, [UInt8])) {
        // LIFO: stop() shuts down the socket and drains writers before closeFd() recycles fd.
        defer { closeFd() }
        defer { stop(reason: "connection closed") }
        let (type, payload) = first
        guard type == P.hello else { return }
        var r = Reader(payload)
        guard let version = r.u16() else { sendAck(status: 3, reason: ViewerReason.badHello); return }
        guard version == P.version else {
            log("client protocol v\(version), host v\(P.version): rejected")
            sendAck(status: 2, reason: ViewerReason.versionMismatch(viewer: version)); return
        }
        guard let reqW = r.u16(), let reqH = r.u16(), let reqFps = r.u16(), let reqKbps = r.u32(),
              let codec = r.u8(), let flags = r.u8(), let displayId = r.u32(),
              let pwLen = r.u16(), let pwBytes = r.bytes(Int(pwLen)) else {
            log("malformed Hello: rejected")
            sendAck(status: 3, reason: ViewerReason.badHello); return
        }
        // Trailers (older viewers stop before either): the window's viewport (u16 w, h; 0x0 = none;
        // not used here), then the viewer's screen (u16 w, h, scale in percent).
        _ = r.u16(); _ = r.u16()
        var viewerScreen: (Int, Int, Int)?
        if let sw = r.u16(), let sh = r.u16(), let sc = r.u16(), sw > 0, sh > 0 {
            viewerScreen = (Int(sw), Int(sh), Int(sc))
        }
        guard let server = server, constantTimeEqual(pwBytes, Array(server.password.utf8)) else {
            log("wrong password from \(ipString(peerIP))")
            sendAck(status: 1); return
        }
        var sndTv = timeval(tv_sec: 2, tv_usec: 0)
        setsockopt(fd, SOL_SOCKET, SO_SNDTIMEO, &sndTv, socklen_t(MemoryLayout<timeval>.size))
        server.activate(self)

        let hevc = codec == 1
        let negotiatedFps = max(10, min(opts.maxFps, Int(reqFps)))
        let negotiatedKbps = max(2_000, min(opts.maxBitrateKbps, Int(reqKbps)))
        var granted = flags & (P.flagCursorInVideo | P.flagAudio | P.flagClipboard | P.flagTelemetry)
        // Copied files go over the file connection, which only the Rust app answers.
        if granted & P.flagClipboard != 0 && server.onFileConnection != nil {
            granted |= flags & P.flagFileClip
            if granted & P.flagFileClip != 0 {
                granted |= flags & P.flagFileClipBidir
            }
        }
        if server.onFileConnection != nil {
            granted |= flags & P.flagFileBrowse
        }
        fileClipBidir = (granted & P.flagFileClipBidir) != 0
        let telemEnabled = (granted & P.flagTelemetry) != 0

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
            let spec = VirtualScreen.spec(screen: viewerScreen, reqW: Int(reqW), reqH: Int(reqH), fps: negotiatedFps)
            virtualId = VirtualScreen.acquire(spec)
            if let v = virtualId {
                stateLock.lock()
                let late = stopped
                if !late { holdsVirtualScreen = true }
                stateLock.unlock()
                if late {
                    VirtualScreen.release()
                    return
                }
                log("no display of its own: streaming virtual display \(v) (viewer screen \(viewerScreen.map { "\($0.0)x\($0.1) @\($0.2)%" } ?? "unknown"))")
            }
        }
        let displays = DisplayInfo.all()
        let chosen = virtualId.flatMap { v in displays.first { $0.id == v } }
            ?? displays.first { $0.id == displayId } ?? displays.first { $0.isMain } ?? displays.first
        guard let chosen = chosen else {
            log("failed to start: no display (online \(DisplayWake.onlineDisplays().count))")
            sendAck(status: 3, reason: ViewerReason.noDisplay); return
        }

        let want444 = (flags & P.flagChroma444) != 0
        let result: (width: Int, height: Int, activeFps: Int, activeKbps: Int, chroma444: Bool, revision: UInt32)
        do {
            result = try startPipeline(
                display: chosen, reqW: Int(reqW), reqH: Int(reqH),
                reqFps: Int(reqFps), negotiatedFps: negotiatedFps, negotiatedKbps: negotiatedKbps,
                hevc: hevc, chroma444: want444, flags: granted, telemetryEnabled: telemEnabled
            )
        } catch {
            log("failed to start: \(error)")
            sendAck(status: 3, reason: ViewerReason.forError(error, when: "开始推流时"))
            return
        }
        if result.chroma444 { granted |= P.flagChroma444 }

        var w = Writer()
        w.u8(0); w.u32(token); w.u16(udp.port)
        w.u16(UInt16(result.width)); w.u16(UInt16(result.height))
        w.u16(UInt16(result.activeFps)); w.u32(UInt32(result.activeKbps)); w.u8(hevc ? 1 : 0)
        w.u8(granted)
        w.u32(chosen.id)
        DisplayInfo.encode(displays, into: &w)
        w.str8(computerName())
        w.u8(P.osMac)   // trailer: host OS (older clients stop reading before it)
        send(P.helloAck, w.bytes)
        if telemEnabled {
            send(P.streamTargets, StreamTargetsPacket.encode(
                reason: P.reasonInit, fps: UInt16(result.activeFps),
                kbps: UInt32(result.activeKbps), revision: result.revision
            ))
        }
        let peerStr = ipString(peerIP)
        let hold = AwdlGuard.shared.hold(fd: fd, label: "session for \(peerStr)")
        let keepAwake = DisplayAwake(label: "remote session from \(peerStr)")
        stateLock.lock()
        started = true
        let late = stopped
        if !late { awdl = hold; awake = keepAwake }
        stateLock.unlock()
        if late {
            hold?.release()
            keepAwake.release()
            return
        }
        // Start TCP-producing background monitors only after HelloAck is on the wire,
        // so CursorShape (0x07) / Clipboard / StreamTargets can never overtake HelloAck.
        startSessionServices(flags: granted)

        log("session started for \(peerStr): \(chosen.name) \(result.width)x\(result.height)@\(result.activeFps)fps " +
            "(cap \(negotiatedFps)) \(result.activeKbps)kbps (cap \(negotiatedKbps)) " +
            "\(hevc ? (result.chroma444 ? "HEVC 4:4:4" : "HEVC") : "H.264") audio=\(granted & P.flagAudio != 0) clipboard=\(granted & P.flagClipboard != 0) telemetry=\(telemEnabled)")
        telemetryLogger.logEvent([
            "event": "session_start",
            "peer": peerStr,
            "display": chosen.name,
            "width": result.width,
            "height": result.height,
            "codec": hevc ? (result.chroma444 ? "HEVC_444" : "HEVC") : "H264",
            "chroma_444": result.chroma444,
            "negotiated_fps": negotiatedFps,
            "negotiated_kbps": negotiatedKbps,
            "target_fps": result.activeFps,
            "target_kbps": result.activeKbps,
            "telemetry_enabled": telemEnabled,
        ])
        server.publish(self, SessionStatus(
            peer: peerStr, width: result.width, height: result.height,
            fps: result.activeFps, kbps: result.activeKbps,
            hevc: hevc, displayName: chosen.name, audio: granted & P.flagAudio != 0
        ))

        while let (t, p) = readMessage() {
            dispatch(t, p)
        }
    }

    private func startPipeline(
        display info: DisplayInfo, reqW: Int, reqH: Int,
        reqFps: Int, negotiatedFps: Int, negotiatedKbps: Int,
        hevc: Bool, chroma444: Bool, flags: UInt8, telemetryEnabled: Bool
    ) throws -> (width: Int, height: Int, activeFps: Int, activeKbps: Int, chroma444: Bool, revision: UInt32) {
        // Right after a wake ScreenCaptureKit can take a moment to list the display again.
        var displays = try ScreenCapture.shareableDisplays()
        for _ in 0..<15 where !displays.contains(where: { $0.displayID == info.id }) {
            Thread.sleep(forTimeInterval: 0.2)
            displays = try ScreenCapture.shareableDisplays()
        }
        guard let display = displays.first(where: { $0.displayID == info.id }) ?? displays.first else {
            throw HostError.capture("no displays (ScreenCaptureKit lists none)")
        }
        let (pw, ph) = displayPixelSize(display.displayID)
        // 0x0 = native. Otherwise fit inside the display's aspect ratio; never upscale.
        var w = pw, h = ph
        if reqW > 0 && reqH > 0 {
            let s = min(Double(reqW) / Double(pw), Double(reqH) / Double(ph), 1.0)
            w = Int(Double(pw) * s)
            h = Int(Double(ph) * s)
        }
        w &= ~1
        h &= ~1
        let cursorInVideo = flags & P.flagCursorInVideo != 0
        self.cursorInVideo = cursorInVideo
        let audio = flags & P.flagAudio != 0

        let ctrl = AdaptiveController(
            width: w, height: h, hevc: hevc,
            reqFps: reqFps, negotiatedFps: negotiatedFps, negotiatedKbps: negotiatedKbps
        )
        let activeFps = ctrl.currentFps
        let activeKbps = ctrl.currentKbps

        self.telemetryEnabled = telemetryEnabled
        self.sessionWidth = w
        self.sessionHeight = h
        self.nativeW = pw; self.nativeH = ph
        self.displayWidthPts = display.width
        self.baseW = w; self.baseH = h
        self.curW = w; self.curH = h
        self.sessionHevc = hevc
        self.sessionDisplayName = info.name
        self.sessionAudio = audio
        self.adaptive = ctrl
        self.pace = PaceController()

        udp.setPaceMbps(pace.mbps)
        udp.beginSession(token: token, peerIP: peerIP, telemetryEnabled: telemetryEnabled)
        let udp = self.udp
        let sessionToken = self.token
        let output: VideoEncoder.Output = { [weak self] data, key, cap, encDone, fid in
            if let tv = self?.currentTcpVideo() {
                tv.sendFrame(data, key: key, captureUs: cap, encodeDoneUs: encDone, frameId: fid)
            } else {
                udp.sendFrame(data, key: key, captureUs: cap, encodeDoneUs: encDone, frameId: fid, token: sessionToken)
            }
        }
        self.encoderOutput = output
        let enc = try VideoEncoder(
            width: w, height: h, fps: activeFps, bitrateKbps: activeKbps,
            hevc: hevc, chroma444: hevc && chroma444, output: output
        )
        let actual444 = enc.chroma444
        self.sessionChroma444 = actual444
        enc.sendBacklogUs = { [weak self, udp] in
            if let tv = self?.currentTcpVideo() {
                return tv.videoBacklogUs()
            }
            return udp.videoBacklogUs()
        }
        encoderSink.set(enc)
        let inj = InputInjector(displayID: display.displayID, scrollScale: opts.scrollScale)
        udp.onMouseMove = { x, y in inj.mouseMove(x: x, y: y) }
        udp.onMouseRelative = { dx, dy in inj.mouseRelative(dx: dx, dy: dy) }
        udp.onClientReady = { [weak self] in self?.triggerKeyframe() }
        udp.onTelemetry = { [weak self] t in self?.handleTelemetry(t) }

        let sink = encoderSink
        // Capture stays at the base size; a smaller (window-sized) stream is area-averaged down here
        // for 4:2:0. For 4:4:4 or 32BGRA fallback, SCK handles scaling directly.
        let scaler = actual444 ? nil : Downscaler()
        hasDownscaler = scaler != nil
        let cap = ScreenCapture { pb, pts, us in
            guard let enc = sink.get() else { return }
            if CVPixelBufferGetWidth(pb) == enc.width && CVPixelBufferGetHeight(pb) == enc.height {
                enc.submit(pb, pts: pts, captureUs: us)
            } else if CVPixelBufferGetPixelFormatType(pb) == kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
                      let small = scaler?.scale(pb, width: enc.width, height: enc.height) {
                enc.submit(small, pts: pts, captureUs: us)
            }
        }
        cap.onResumed = { [weak self] in self?.triggerKeyframe() }
        cap.onStoppedByUser = { [weak self] in
            DispatchQueue.global(qos: .userInitiated).async {
                self?.stop(reason: "screen capture stopped from the screen-sharing menu",
                           hostError: (ViewerReason.stoppedFromMenu, retry: false))
            }
        }
        if audio {
            cap.onAudio = { pcm, ch, rate, us in
                udp.sendAudio(pcm, channels: ch, sampleRate: rate, captureUs: us, token: sessionToken)
            }
        }
        do {
            try cap.start(display: display, width: w, height: h, fps: activeFps, showCursor: cursorInVideo, audio: audio, chroma444: actual444)
        } catch {
            enc.invalidate()
            udp.endSession(token: sessionToken)
            throw error
        }

        stateLock.lock()
        let alreadyStopped = stopped
        if !alreadyStopped {
            encoder = enc
            input = inj
            capture = cap
        }
        stateLock.unlock()
        if alreadyStopped {
            cap.stop()
            enc.invalidate()
            udp.endSession(token: sessionToken)
            throw HostError.capture("session stopped during startup")
        }

        return (w, h, activeFps, activeKbps, actual444, ctrl.revision)
    }

    private func startSessionServices(flags: UInt8) {
        let cursorInVideo = flags & P.flagCursorInVideo != 0
        let cm: CursorMonitor? = cursorInVideo ? nil : CursorMonitor(scale: cursorScale) { [weak self] t, p in
            self?.send(t, p)
        }
        let cb: ClipboardSync? = (flags & P.flagClipboard == 0) ? nil : ClipboardSync(
            // One queue, so a copy announced later never overtakes an earlier one (counting
            // copied files can take a moment).
            send: { [weak self] text in
                guard let self else { return }
                self.withdrawRemoteFiles(clearPasteboard: false)
                let wasFiles = self.takeAnnouncedLocalFiles()
                self.clipQueue.async { [weak self] in
                    if wasFiles { uulan_host_clear_files() }
                    var w = Writer(capacity: text.utf8.count + 1)
                    w.u8(P.clipText); w.raw(text.utf8)
                    self?.send(P.clipboard, w.bytes)
                }
            },
            sendFiles: flags & P.flagFileClip == 0 ? nil : { [weak self] paths in
                guard let self else { return }
                self.withdrawRemoteFiles(clearPasteboard: false)
                self.setAnnouncedLocalFiles(true)
                self.clipQueue.async { [weak self] in self?.announceFiles(paths) }
            },
            sendImage: flags & P.flagFileClip == 0 ? nil : { [weak self] png in
                guard let self else { return }
                self.withdrawRemoteFiles(clearPasteboard: false)
                self.setAnnouncedLocalFiles(true)
                self.clipQueue.async { [weak self] in self?.announceImage(png) }
            },
            onWithdrawLocalFiles: flags & P.flagFileClip == 0 ? nil : { [weak self] in
                guard let self else { return }
                self.withdrawRemoteFiles(clearPasteboard: false)
                if self.takeAnnouncedLocalFiles() {
                    self.clipQueue.async { [weak self] in
                        uulan_host_clear_files()
                        self?.announceFiles([])
                    }
                }
            },
            onLocalOverwrite: { [weak self] in
                self?.withdrawRemoteFiles(clearPasteboard: false)
            }
        )

        let timer = DispatchSource.makeTimerSource(queue: metricsQueue)
        timer.schedule(deadline: .now() + .milliseconds(500), repeating: .milliseconds(500))
        timer.setEventHandler { [weak self] in self?.onMetricsTick() }

        let dnc = DistributedNotificationCenter.default()
        let lockObs = dnc.addObserver(
            forName: NSNotification.Name("com.apple.screenIsLocked"), object: nil, queue: .main
        ) { [weak self] _ in
            guard let self, self.isLive else { return }
            log("host: macOS screen locked during session")
            let msg = "对方 Mac 已锁屏：受系统安全限制，锁屏界面无法被普通应用捕获，请在那台 Mac 上解锁后继续"
            msg.withCString { uulan_host_notice(self.token, $0) }
        }
        let unlockObs = dnc.addObserver(
            forName: NSNotification.Name("com.apple.screenIsUnlocked"), object: nil, queue: .main
        ) { [weak self] _ in
            guard let self, self.isLive else { return }
            log("host: macOS screen unlocked, requesting keyframe")
            self.triggerKeyframe()
        }

        stateLock.lock()
        let alreadyStopped = stopped
        if !alreadyStopped {
            cursor = cm
            clipboard = cb
            metricsTimer = timer
            lockObservers = [lockObs, unlockObs]
        }
        stateLock.unlock()

        if alreadyStopped {
            dnc.removeObserver(lockObs)
            dnc.removeObserver(unlockObs)
            timer.cancel()
            timer.resume()
            return
        }
        cm?.start()
        cb?.start()
        timer.resume()
    }

    fileprivate func attachTcpVideo(fd: Int32) {
        let sender = TcpVideoSender(
            fd: fd,
            onReady: { [weak self] in
                guard let self else { return }
                log("TCP video channel ready")
                self.metricsQueue.async { [weak self] in
                    guard let self, let ctrl = self.adaptive else { return }
                    self.stateLock.lock()
                    let cap = self.capture, enc = self.encoder
                    self.stateLock.unlock()
                    if let cap, let enc, let change = ctrl.clampForTcp(capKbps: P.tcpVideoStartKbps) {
                        self.applyRateChange(change, cap: cap, enc: enc)
                    }
                }
                self.triggerKeyframe()
            },
            onNeedKeyframe: { [weak self] in
                self?.triggerKeyframe()
            }
        )
        stateLock.lock()
        if stopped {
            stateLock.unlock()
            sender.close()
            return
        }
        let old = tcpVideo
        tcpVideo = sender
        stateLock.unlock()
        old?.close()
        if !sender.start() {
            stateLock.lock()
            if tcpVideo === sender { tcpVideo = nil }
            stateLock.unlock()
        }
    }

    private func currentTcpVideo() -> TcpVideoSender? {
        stateLock.lock()
        let tv = tcpVideo
        stateLock.unlock()
        return (tv != nil && !tv!.isClosed) ? tv : nil
    }

    private func triggerKeyframe() {
        stateLock.lock()
        let enc = encoder
        let cap = capture
        // A keyframe is many times a normal frame; on a lossy link back-to-back requests would
        // pile them up and make the loss worse. One forced keyframe per 400 ms is plenty.
        let now = Clock.nowUs()
        if lastForcedKeyUs != 0 && now &- lastForcedKeyUs < 400_000 {
            stateLock.unlock()
            return
        }
        lastForcedKeyUs = now
        stateLock.unlock()
        enc?.requestKeyframe()
        cap?.reemitLastFrameIfIdle()
    }

    private func handleTelemetry(_ t: ClientTelemetry) {
        let nowUs = Clock.nowUs()
        telemetryLock.lock()
        if hasPrevTelemetry {
            // Ignore duplicate or out-of-order seq (tolerate u32 wraparound).
            let diff = t.seq &- lastTelemetrySeq
            if diff == 0 || diff > (1 << 31) {
                telemetryLock.unlock()
                return
            }
        }
        let delta: ClientTelemetryDelta
        if let prev = prevTelemetry {
            delta = ClientTelemetryDelta(
                raw: t, receivedUs: nowUs,
                dFramesRx: t.framesRx &- prev.framesRx,
                dFramesRendered: t.framesRendered &- prev.framesRendered,
                dDropsNet: t.dropsNet &- prev.dropsNet,
                dDropsDecode: t.dropsDecode &- prev.dropsDecode,
                dNacksSent: t.nacksSent &- prev.nacksSent,
                dKeyframeReqs: t.keyframeReqs &- prev.keyframeReqs,
                dPktsExpected: t.pktsExpected &- prev.pktsExpected,
                dPktsMissingOrig: t.pktsMissingOrig &- prev.pktsMissingOrig,
                dPktsExpectedBig: t.pktsExpectedBig &- prev.pktsExpectedBig,
                dPktsMissingBig: t.pktsMissingBig &- prev.pktsMissingBig
            )
        } else {
            delta = ClientTelemetryDelta(
                raw: t, receivedUs: nowUs,
                dFramesRx: t.framesRx,
                dFramesRendered: t.framesRendered,
                dDropsNet: t.dropsNet,
                dDropsDecode: t.dropsDecode,
                dNacksSent: t.nacksSent,
                dKeyframeReqs: t.keyframeReqs,
                dPktsExpected: t.pktsExpected,
                dPktsMissingOrig: t.pktsMissingOrig,
                dPktsExpectedBig: t.pktsExpectedBig,
                dPktsMissingBig: t.pktsMissingBig
            )
        }
        prevTelemetry = t
        lastTelemetrySeq = t.seq
        hasPrevTelemetry = true
        lastTelemetryReceivedUs = nowUs
        pendingTelemetryDeltas.append(delta)
        telemetryLock.unlock()
    }

    /// Runs every 500 ms on `metricsQueue`.
    /// A client that went away without closing the connection (it slept, lost the network) would
    /// otherwise keep the session, and the display awake, forever.
    private static let clientSilenceLimitUs: UInt64 = 20_000_000

    private func onMetricsTick() {
        if currentTcpVideo() == nil, let silent = udp.clientSilenceUs(token: token), silent > Self.clientSilenceLimitUs {
            DispatchQueue.global(qos: .userInitiated).async { [weak self] in
                self?.stop(reason: "nothing from the client for \(silent / 1_000_000) s",
                           hostError: (ViewerReason.clientSilent(seconds: silent / 1_000_000), retry: true))
            }
            return
        }
        stateLock.lock()
        let cap = capture, enc = encoder
        stateLock.unlock()
        guard let cap = cap, let enc = enc, let ctrl = adaptive else { return }

        let c = cap.takeIntervalStats()
        let e = enc.takeIntervalStats()
        let u = udp.takeIntervalStats()
        let tv = currentTcpVideo()
        let tvs = tv?.takeIntervalStats()
        let useTcpVideo = tvs != nil
        let txSendQueue = tvs?.sendQueue ?? u.sendQueue
        let txCapToTx = tvs?.capToTx ?? u.capToTx
        let txBytes = (tvs?.bytes ?? 0) + u.bytes
        let txErrors = (tvs?.sendErrors ?? 0) + u.sendErrors
        let txTcpDrops = tvs?.dropped ?? 0

        telemetryLock.lock()
        let deltas = pendingTelemetryDeltas
        if !deltas.isEmpty { pendingTelemetryDeltas.removeAll(keepingCapacity: true) }
        let lastRxUs = lastTelemetryReceivedUs
        telemetryLock.unlock()
        let nowUs = Clock.nowUs()

        let latestDelta = deltas.last

        // Log 500 ms interval JSONL.
        let hostDict: [String: Any] = [
            "cap_fps": Double(c.frames) * 2.0,
            "cap_delay_avg_us": c.delayAvgUs,
            "cap_delay_p95_us": c.delayP95Us,
            "enc_fps": Double(e.encoded) * 2.0,
            "enc_queue_avg_us": e.encQueue.avgUs,
            "enc_queue_p95_us": e.encQueue.p95Us,
            "encode_avg_us": e.encode.avgUs,
            "encode_p95_us": e.encode.p95Us,
            "enc_superseded": e.superseded,
            "enc_dropped": e.dropped,
            "keyframes": e.keyframes,
            "send_queue_avg_us": txSendQueue.avgUs,
            "send_queue_p95_us": txSendQueue.p95Us,
            "tx_pace_avg_us": u.txPace.avgUs,
            "tx_pace_p95_us": u.txPace.p95Us,
            "cap_to_tx_avg_us": txCapToTx.avgUs,
            "cap_to_tx_p95_us": txCapToTx.p95Us,
            "send_kbps": Double(txBytes) * 8.0 * 2.0 / 1000.0,
            "retransmits": u.retransmits,
            "tcp_video": useTcpVideo,
            "tcp_drops": txTcpDrops,
            "send_errors": txErrors,
            "pace_mbps": pace.mbps,
        ]
        var event: [String: Any] = [
            "event": "interval",
            "target_fps": ctrl.currentFps,
            "target_kbps": ctrl.currentKbps,
            "host": hostDict,
        ]
        if let d = latestDelta {
            let raw = d.raw
            var dFramesRx: UInt32 = 0, dFramesRendered: UInt32 = 0
            var dDropsNet: UInt32 = 0, dDropsDecode: UInt32 = 0
            var dNacksSent: UInt32 = 0, dKeyframeReqs: UInt32 = 0
            var dPktsExpected: UInt32 = 0, dPktsMissingOrig: UInt32 = 0
            var dPktsExpectedBig: UInt32 = 0, dPktsMissingBig: UInt32 = 0
            var mftMax: UInt16 = 0, decQMax: UInt16 = 0
            for item in deltas {
                dFramesRx &+= item.dFramesRx
                dFramesRendered &+= item.dFramesRendered
                dDropsNet &+= item.dDropsNet
                dDropsDecode &+= item.dDropsDecode
                dNacksSent &+= item.dNacksSent
                dKeyframeReqs &+= item.dKeyframeReqs
                dPktsExpected &+= item.dPktsExpected
                dPktsMissingOrig &+= item.dPktsMissingOrig
                dPktsExpectedBig &+= item.dPktsExpectedBig
                dPktsMissingBig &+= item.dPktsMissingBig
                mftMax = max(mftMax, item.raw.mftQueuedMax)
                decQMax = max(decQMax, item.raw.decodeQueueMax)
            }
            let netTransitEstAvgUs: Int64 = (raw.clockValid && raw.capToRxAvgUs > 0)
                ? max(0, Int64(raw.capToRxAvgUs) - Int64(txCapToTx.avgUs)) : 0
            let lossPct = dPktsExpected > 0 ? (Double(dPktsMissingOrig) * 100.0 / Double(dPktsExpected)) : 0.0
            event["client"] = [
                "seq": raw.seq,
                "last_frame_id": raw.lastFrameId,
                "interval_ms": raw.intervalMs,
                "clock_valid": raw.clockValid,
                "vsync": raw.vsync,
                "tearing": raw.tearing,
                "rtt_min_us": raw.rttMinUs,
                "rtt_p95_us": raw.rttP95Us,
                "cap_to_rx_avg_us": raw.capToRxAvgUs,
                "cap_to_rx_p95_us": raw.capToRxP95Us,
                "net_transit_est_avg_us": netTransitEstAvgUs,
                "reasm_avg_us": raw.reasmAvgUs,
                "reasm_p95_us": raw.reasmP95Us,
                "queue_avg_us": raw.queueAvgUs,
                "queue_p95_us": raw.queueP95Us,
                "decode_avg_us": raw.decodeAvgUs,
                "decode_p95_us": raw.decodeP95Us,
                "present_avg_us": raw.presentAvgUs,
                "present_p95_us": raw.presentP95Us,
                "e2e_avg_us": raw.e2eAvgUs,
                "e2e_p95_us": raw.e2eP95Us,
                "d_frames_rx": dFramesRx,
                "d_frames_rendered": dFramesRendered,
                "d_drops_net": dDropsNet,
                "d_drops_decode": dDropsDecode,
                "d_nacks_sent": dNacksSent,
                "d_keyframe_reqs": dKeyframeReqs,
                "d_pkts_expected": dPktsExpected,
                "d_pkts_missing_orig": dPktsMissingOrig,
                "d_pkts_expected_big": dPktsExpectedBig,
                "d_pkts_missing_big": dPktsMissingBig,
                "loss_pct": lossPct,
                "mft_queued_max": mftMax,
                "decode_queue_max": decQMax,
            ] as [String: Any]
        }
        telemetryLogger.logEvent(event)

        // Accumulate into 1-second adaptive bucket.
        oneSecAccum.capFrames += c.frames
        oneSecAccum.encFrames += e.encoded
        oneSecAccum.encSuperseded += e.superseded
        oneSecAccum.encQueueP95Us = max(oneSecAccum.encQueueP95Us, e.encQueue.p95Us)
        oneSecEncSumUs &+= e.encode.sumUs
        oneSecAccum.encodeP95Us = max(oneSecAccum.encodeP95Us, e.encode.p95Us)
        oneSecAccum.sendQueueP95Us = max(oneSecAccum.sendQueueP95Us, txSendQueue.p95Us)
        oneSecAccum.sendErrors += txErrors
        oneSecAccum.tcpVideo = oneSecAccum.tcpVideo || useTcpVideo
        oneSecAccum.tcpDrops += txTcpDrops
        oneSecClientReports += deltas.count
        for item in deltas {
            let raw = item.raw
            if raw.rttMinUs > 0 {
                oneSecAccum.rttMinUs = oneSecAccum.rttMinUs == 0
                    ? UInt64(raw.rttMinUs) : min(oneSecAccum.rttMinUs, UInt64(raw.rttMinUs))
            }
            oneSecAccum.rttP95Us = max(oneSecAccum.rttP95Us, UInt64(raw.rttP95Us))
            oneSecAccum.queueP95Us = max(oneSecAccum.queueP95Us, UInt64(raw.queueP95Us))
            oneSecAccum.decodeP95Us = max(oneSecAccum.decodeP95Us, UInt64(raw.decodeP95Us))
            oneSecAccum.dropsNet &+= item.dDropsNet
            oneSecAccum.dropsDecode &+= item.dDropsDecode
            oneSecAccum.pktsExpected &+= item.dPktsExpected
            oneSecAccum.pktsMissingOrig &+= item.dPktsMissingOrig
            oneSecAccum.pktsExpectedBig &+= item.dPktsExpectedBig
            oneSecAccum.pktsMissingBig &+= item.dPktsMissingBig
            oneSecAccum.decodeQueueMax = max(oneSecAccum.decodeQueueMax, raw.decodeQueueMax)
        }

        // Accumulate into 5-second stdout rollup.
        fiveSecCapFrames += c.frames
        fiveSecCapDelaySum &+= c.delaySumUs
        fiveSecCapDelayMax = max(fiveSecCapDelayMax, c.delayMaxUs)
        fiveSecEncFrames += e.encoded
        fiveSecEncDropped += e.dropped
        fiveSecEncKeyframes += e.keyframes
        fiveSecEncSum &+= e.encode.sumUs
        fiveSecEncMax = max(fiveSecEncMax, e.encode.maxUs)
        fiveSecPipeSum &+= e.pipeline.sumUs
        fiveSecPipeMax = max(fiveSecPipeMax, e.pipeline.maxUs)
        fiveSecUdpBytes += txBytes
        fiveSecUdpRetrans += u.retransmits + txTcpDrops
        fiveSecUdpErrors += txErrors
        if let d = latestDelta {
            fiveSecHasClient = true
            fiveSecClientE2eP95 = max(fiveSecClientE2eP95, d.raw.e2eP95Us)
            fiveSecClientDecodeP95 = max(fiveSecClientDecodeP95, d.raw.decodeP95Us)
            fiveSecClientPresentP95 = max(fiveSecClientPresentP95, d.raw.presentP95Us)
        }

        tickIndex += 1

        // 1 Hz adaptive evaluation (every 2 ticks).
        if tickIndex % 2 == 0 {
            let rxAgeUs = nowUs >= lastRxUs ? (nowUs - lastRxUs) : 0
            oneSecAccum.clientFresh = telemetryEnabled && oneSecClientReports > 0 && lastRxUs > 0 && rxAgeUs <= 2_000_000
            oneSecAccum.encodeAvgUs = oneSecAccum.encFrames > 0 ? (oneSecEncSumUs / UInt64(oneSecAccum.encFrames)) : 0
            var metrics = oneSecAccum
            oneSecAccum = OneSecMetrics()
            oneSecEncSumUs = 0
            oneSecClientReports = 0

            // Pacing first: loss on large frames usually means a slower hop (Wi-Fi, a 100 Mbit
            // port, a NIC ring) dropping line-rate bursts, which a gentler send rate fixes
            // without lowering the picture quality.
            let oldPace = pace.mbps
            if let newPace = pace.tick(
                expected: metrics.pktsExpected, missing: metrics.pktsMissingOrig,
                expectedBig: metrics.pktsExpectedBig, missingBig: metrics.pktsMissingBig,
                fresh: metrics.clientFresh, nowUs: nowUs
            ) {
                udp.setPaceMbps(newPace)
                log("pace \(oldPace) -> \(newPace) Mbps (large-frame loss \(metrics.pktsMissingBig)/\(metrics.pktsExpectedBig) pkts, all \(metrics.pktsMissingOrig)/\(metrics.pktsExpected))")
                telemetryLogger.logEvent([
                    "event": "pace_change", "old_mbps": oldPace, "new_mbps": newPace,
                    "pkts_expected": metrics.pktsExpected, "pkts_missing": metrics.pktsMissingOrig,
                    "pkts_expected_big": metrics.pktsExpectedBig, "pkts_missing_big": metrics.pktsMissingBig,
                    "drops_net": metrics.dropsNet,
                ])
            }
            metrics.paceAtFloor = pace.bitrateMayCut(nowUs: nowUs)

            if let change = ctrl.tick(metrics, nowUs: nowUs) {
                applyRateChange(change, cap: cap, enc: enc)
            }
            updateCongestLevel(metrics: metrics, ctrl: ctrl, nowUs: nowUs)
        }

        // 5 s stdout summary (every 10 ticks).
        if tickIndex % 10 == 0 {
            let capAvgMs = Double(fiveSecCapDelaySum) / Double(max(fiveSecCapFrames, 1)) / 1000.0
            let capMaxMs = Double(fiveSecCapDelayMax) / 1000.0
            let encAvgMs = Double(fiveSecEncSum) / Double(max(fiveSecEncFrames, 1)) / 1000.0
            let encMaxMs = Double(fiveSecEncMax) / 1000.0
            let pipeAvgMs = Double(fiveSecPipeSum) / Double(max(fiveSecEncFrames, 1)) / 1000.0
            let pipeMaxMs = Double(fiveSecPipeMax) / 1000.0
            let sendMbps = Double(fiveSecUdpBytes) * 8.0 / 5.0 / 1_000_000.0

            var line = String(
                format: "target %dfps/%dkbps | capture %.0f fps (SCK %.1f/%.1f ms) | encode %.0f fps avg %.1f max %.1f ms (drop %d, key %d) | display→enc %.1f/%.1f ms | send %.1f Mbps, retx %d, err %d",
                ctrl.currentFps, ctrl.currentKbps,
                Double(fiveSecCapFrames) / 5.0, capAvgMs, capMaxMs,
                Double(fiveSecEncFrames) / 5.0, encAvgMs, encMaxMs, fiveSecEncDropped, fiveSecEncKeyframes,
                pipeAvgMs, pipeMaxMs,
                sendMbps, fiveSecUdpRetrans, fiveSecUdpErrors
            )
            if fiveSecHasClient {
                line += String(
                    format: " | client p95 e2e %.1f dec %.1f pres %.1f ms",
                    Double(fiveSecClientE2eP95) / 1000.0,
                    Double(fiveSecClientDecodeP95) / 1000.0,
                    Double(fiveSecClientPresentP95) / 1000.0
                )
            }
            log(line)
            resetFiveSecStats()
        }
    }

    private func resetFiveSecStats() {
        fiveSecCapFrames = 0; fiveSecCapDelaySum = 0; fiveSecCapDelayMax = 0
        fiveSecEncFrames = 0; fiveSecEncDropped = 0; fiveSecEncKeyframes = 0
        fiveSecEncSum = 0; fiveSecEncMax = 0; fiveSecPipeSum = 0; fiveSecPipeMax = 0
        fiveSecUdpBytes = 0; fiveSecUdpRetrans = 0; fiveSecUdpErrors = 0
        fiveSecClientE2eP95 = 0; fiveSecClientDecodeP95 = 0; fiveSecClientPresentP95 = 0
        fiveSecHasClient = false
    }

    /// Minimized client: nobody is looking, so capture/encode at `P.hiddenFps` with the bitrate
    /// scaled down to match; restore the adaptive targets when the window comes back.
    private func setHidden(_ h: Bool) {
        stateLock.lock()
        let cap = capture, enc = encoder
        stateLock.unlock()
        guard h != hidden, let cap = cap, let enc = enc, let ctrl = adaptive else { return }
        hidden = h
        if h {
            let kbps = max(2_000, effectiveKbps(ctrl.currentKbps) * P.hiddenFps / max(1, ctrl.currentFps))
            cap.updateFps(P.hiddenFps)
            enc.updateRate(fps: P.hiddenFps, bitrateKbps: kbps)
            log("client window minimized: \(P.hiddenFps) fps / \(kbps) kbps")
        } else {
            cap.updateFps(ctrl.currentFps)
            enc.updateRate(fps: ctrl.currentFps, bitrateKbps: effectiveKbps(ctrl.currentKbps))
            log("client window restored: \(ctrl.currentFps) fps / \(ctrl.currentKbps) kbps")
        }
    }

    /// The controller's bitrate is for the session size; a smaller stream needs less.
    private func effectiveKbps(_ kbps: Int) -> Int {
        guard baseW > 0, baseH > 0 else { return kbps }
        let ratio = Double(curW * curH) / Double(baseW * baseH)
        // sqrt: a smaller picture gets more bits per pixel, so text stays crisp.
        return max(2_000, Int(Double(kbps) * max(0.5, min(1.0, ratio.squareRoot()))))
    }

    /// Wi-Fi: when the link stays congested although the bitrate was already cut, lower the
    /// resolution one step (x0.75, then x0.5) instead of starving every frame of bits; step back
    /// up after 30 s without congestion.
    /// Clean seconds count on a still screen too: it used to take 30 busy seconds in a row, which
    /// a desktop rarely has, so a lowered resolution stayed for the rest of the session.
    private func updateCongestLevel(metrics m: OneSecMetrics, ctrl: AdaptiveController, nowUs: UInt64) {
        guard !hidden else { return }
        let active = m.encFrames >= 10
        if active {
            netBadWindows.append(ctrl.lastNetBad)
            if netBadWindows.count > 8 { netBadWindows.removeFirst() }
        }
        if ctrl.lastNetBad {
            cleanSecs = 0
        } else if active || m.clientFresh {
            cleanSecs += 1
        }
        guard nowUs >= congestHoldUntilUs else { return }
        let bad = netBadWindows.filter { $0 }.count
        let bitrateCut = ctrl.currentKbps <= ctrl.initialKbps * 6 / 10
        if active && bad >= 4 && bitrateCut && congestLevel + 1 < Self.congestScales.count {
            congestLevel += 1
            netBadWindows.removeAll()
            congestHoldUntilUs = nowUs &+ 10_000_000
            updateStreamSize(reason: "congestion")
        } else if congestLevel > 0 && cleanSecs >= 30 {
            congestLevel -= 1
            cleanSecs = 0
            congestHoldUntilUs = nowUs &+ 10_000_000
            updateStreamSize(reason: "recovered")
        }
    }

    /// Picks the stream size from the session size, the client's window and the congestion step,
    /// keeping the display's aspect ratio, and switches the encoder when it changes (metricsQueue).
    private func updateStreamSize(reason: String) {
        guard nativeW > 0, nativeH > 0, baseW > 0 else { return }
        var s = Double(baseW) / Double(nativeW)
        if viewportW > 0 && viewportH > 0 {
            s = min(s, Double(viewportW) / Double(nativeW), Double(viewportH) / Double(nativeH))
        }
        s *= Self.congestScales[congestLevel]
        s = max(s, 640.0 / Double(nativeW))   // never below ~640 px wide
        // Even sizes only (4:2:0); match the client's letterbox math so the picture lands 1:1.
        var w = Int((Double(nativeW) * s).rounded(.down)) & ~1
        var h = Int((Double(w) * Double(nativeH) / Double(nativeW)).rounded(.down)) & ~1
        w = min(w, baseW); h = min(h, baseH)
        if w == curW && h == curH { return }
        // Ignore tiny changes while the window is being dragged around (unless back to full size).
        if w != baseW && abs(w - curW) < max(32, curW / 20) { return }
        let now = Clock.nowUs()
        if lastResizeUs != 0 && now &- lastResizeUs < 1_000_000 {
            if !resizeScheduled {
                resizeScheduled = true
                metricsQueue.asyncAfter(deadline: .now() + .milliseconds(1_000)) { [weak self] in
                    self?.resizeScheduled = false
                    self?.updateStreamSize(reason: reason)
                }
            }
            return
        }
        resizeStream(width: w, height: h, reason: reason)
    }

    private func resizeStream(width w: Int, height h: Int, reason: String) {
        stateLock.lock()
        let old = encoder, cap = capture
        stateLock.unlock()
        guard let old = old, let cap = cap, let output = encoderOutput, let ctrl = adaptive else { return }
        // Stop feeding the old encoder, let it finish, and continue its frame ids.
        encoderSink.set(nil)
        old.invalidate()
        let firstId = old.nextId
        let (oldW, oldH) = (curW, curH)
        curW = w; curH = h
        let fps = hidden ? P.hiddenFps : ctrl.currentFps
        let enc: VideoEncoder
        do {
            enc = try VideoEncoder(width: w, height: h, fps: fps, bitrateKbps: effectiveKbps(ctrl.currentKbps),
                                   hevc: sessionHevc, chroma444: sessionChroma444, firstFrameId: firstId, output: output)
        } catch {
            log("resize to \(w)x\(h) failed: \(error)")
            curW = oldW; curH = oldH
            stop(reason: "encoder restart failed",
                 hostError: (ViewerReason.forError(error, when: "推流中途"), retry: true))
            return
        }
        enc.sendBacklogUs = { [weak self, udp] in
            if let tv = self?.currentTcpVideo() {
                return tv.videoBacklogUs()
            }
            return udp.videoBacklogUs()
        }
        if sessionChroma444 && !enc.chroma444 {
            // VideoToolbox refused 4:4:4 at this size: the stream is 4:2:0 from here on (capture
            // stays 444v, the encoder converts it).
            log("4:4:4 not available at \(w)x\(h): streaming 4:2:0")
            sessionChroma444 = false
            send(P.chroma, [0])
        }
        stateLock.lock()
        if stopped { stateLock.unlock(); enc.invalidate(); return }
        encoder = enc
        let cm = cursor
        stateLock.unlock()
        // Tell the client before the first frame of the new size can arrive.
        var wr = Writer(capacity: 8)
        wr.u16(UInt16(w)); wr.u16(UInt16(h)); wr.u32(firstId)
        send(P.streamSize, wr.bytes)
        cm?.updateScale(cursorScale)
        // Default for 4:2:0: capture keeps the base size and the sink area-averages it (crisp, ~+4 ms).
        // For 4:4:4, 32BGRA fallback, --fast-scale, or if Metal Downscaler is unavailable: let WindowServer scale during capture.
        if Downscaler.fastScale || sessionChroma444 || !hasDownscaler || cap.pixelFormat != kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange {
            cap.updateSize(width: w, height: h)
        }
        encoderSink.set(enc)
        lastResizeUs = Clock.nowUs()
        sessionWidth = w; sessionHeight = h
        log("stream \(oldW)x\(oldH) -> \(w)x\(h) (\(reason); window \(viewportW)x\(viewportH), congestion step \(congestLevel))")
        telemetryLogger.logEvent([
            "event": "stream_resize", "reason": reason, "width": w, "height": h,
            "viewport_w": viewportW, "viewport_h": viewportH, "congest_level": congestLevel,
        ])
    }

    private func applyRateChange(_ change: RateChange, cap: ScreenCapture, enc: VideoEncoder) {
        if hidden {
            // Keep the low minimized rate; setHidden(false) applies the new targets later.
        } else {
            if change.newFps != change.oldFps {
                cap.updateFps(change.newFps)
            }
            enc.updateRate(fps: change.newFps, bitrateKbps: effectiveKbps(change.newKbps))
        }
        if telemetryEnabled {
            send(P.streamTargets, StreamTargetsPacket.encode(
                reason: change.reason, fps: UInt16(change.newFps),
                kbps: UInt32(change.newKbps), revision: change.revision
            ))
        }
        let reasonName = StreamTargetsPacket.reasonName(change.reason)
        log("adapt [\(reasonName)] rev=\(change.revision): \(change.oldFps)fps/\(change.oldKbps)kbps -> \(change.newFps)fps/\(change.newKbps)kbps (net_cap \(change.netCapKbps)kbps)")
        telemetryLogger.logEvent([
            "event": "rate_change",
            "reason": reasonName,
            "reason_code": change.reason,
            "old_fps": change.oldFps,
            "old_kbps": change.oldKbps,
            "new_fps": change.newFps,
            "new_kbps": change.newKbps,
            "net_cap_kbps": change.netCapKbps,
            "revision": change.revision,
        ])
        server?.publish(self, SessionStatus(
            peer: ipString(peerIP), width: sessionWidth, height: sessionHeight,
            fps: change.newFps, kbps: change.newKbps,
            hevc: sessionHevc, displayName: sessionDisplayName, audio: sessionAudio
        ))
    }

    private func dispatch(_ type: UInt8, _ payload: [UInt8]) {
        stateLock.lock()
        let inj = input, cb = clipboard
        stateLock.unlock()
        var r = Reader(payload)
        switch type {
        case P.key:
            guard let sc = r.u16(), let f = r.u8() else { return }
            inj?.key(scancode: sc, down: f & 1 != 0, isRepeat: f & 2 != 0)
        case P.mouseButton:
            guard let b = r.u8(), let d = r.u8(), let x = r.u16(), let y = r.u16() else { return }
            inj?.mouseButton(b, down: d & 1 != 0, x: x, y: y, atCurrent: d & 2 != 0)
        case P.scroll:
            guard let dx = r.i16(), let dy = r.i16() else { return }
            inj?.scroll(dx: dx, dy: dy)
        case P.requestKeyframe:
            triggerKeyframe()
        case P.viewport:
            guard let vw = r.u16(), let vh = r.u16() else { return }
            metricsQueue.async { [weak self] in
                guard let self = self else { return }
                self.viewportW = Int(vw); self.viewportH = Int(vh)
                self.updateStreamSize(reason: "window")
            }
        case P.smallPackets:
            let on = r.u8() == 1
            log("viewer asked for \(on ? "small" : "full-size") video packets")
            udp.setSmallPackets(token: token, on: on)
            triggerKeyframe()
        case P.visibility:
            guard let v = r.u8() else { return }
            metricsQueue.async { [weak self] in self?.setHidden(v == 0) }
        case P.releaseAll:
            inj?.releaseAll()
        case P.clipboard:
            guard let fmt = r.u8() else { return }
            if fmt == P.clipText {
                guard let bytes = r.bytes(r.remaining), let text = String(bytes: bytes, encoding: .utf8) else { return }
                withdrawRemoteFiles()
                if takeAnnouncedLocalFiles() {
                    clipQueue.async { uulan_host_clear_files() }
                }
                cb?.apply(text)
            } else if fmt == P.clipFiles {
                guard fileClipBidir else { return }
                let bytes = r.bytes(r.remaining) ?? []
                guard let clip = ViewerSession.decodeClip(bytes) else { return }
                handleRemoteClipFiles(clip)
            } else if fmt == P.clipImage {
                guard fileClipBidir else { return }
                let bytes = r.bytes(r.remaining) ?? []
                guard let clip = ViewerSession.decodeClip(bytes),
                      let id = (clip["id"] as? NSNumber)?.uint32Value, id != 0 else { return }
                handleRemoteImage(id)
            }
        case P.privacy:
            setPrivacy(r.u8() ?? P.privacyModeOff)
        case P.privacyImage:
            handlePrivacyImage(&r)
        case P.filePull:
            DispatchQueue.main.async { [weak self] in
                guard let self else { return }
                // Do not pull back virtual files offered by the viewer itself.
                if self.remoteFilesChange >= 0 && NSPasteboard.general.changeCount == self.remoteFilesChange {
                    self.server?.filePull(self, nil)
                    return
                }
                let urls = NSPasteboard.general.readObjects(forClasses: [NSURL.self],
                                                            options: [.urlReadingFileURLsOnly: true]) as? [URL]
                let paths = (urls ?? []).map(\.path)
                log("viewer asked for the copied files: \(paths.count) item(s)")
                self.server?.filePull(self, paths)
            }
        default:
            break
        }
    }

    // MARK: - copied files

    /// Files copied on this Mac (clipQueue): Rust keeps them for the viewer to fetch and gives the
    /// Clipboard message that announces them.
    fileprivate func announceFiles(_ paths: [String]) {
        guard isLive, let data = try? JSONSerialization.data(withJSONObject: paths) else { return }
        var len = 0
        guard let p = String(decoding: data, as: UTF8.self).withCString({ uulan_host_offer_files($0, &len) }) else { return }
        let bytes = Array(UnsafeBufferPointer(start: p, count: len))
        uulan_free_bytes(p, len)
        send(P.clipboard, bytes)
    }

    /// A picture copied on this Mac (clipQueue): Rust keeps its PNG for the viewer to fetch.
    fileprivate func announceImage(_ png: Data) {
        guard isLive else { return }
        uulan_host_clear_files()
        var len = 0
        let p = png.withUnsafeBytes { buf in
            uulan_host_offer_image(buf.bindMemory(to: UInt8.self).baseAddress, buf.count, &len)
        }
        guard let p else {
            log("host: the copied picture is too big to sync (\(png.count) bytes)")
            announceFiles([])  // the viewer drops what it offered before
            return
        }
        let bytes = Array(UnsafeBufferPointer(start: p, count: len))
        uulan_free_bytes(p, len)
        send(P.clipboard, bytes)
    }

    /// A picture copied on the viewer: fetched right away and put on this Mac's pasteboard, so it
    /// pastes like one copied here.
    private func handleRemoteImage(_ clipId: UInt32) {
        withdrawRemoteFiles(clearPasteboard: false)
        if takeAnnouncedLocalFiles() {
            clipQueue.async { uulan_host_clear_files() }
        }
        let gen = bumpRemoteClipGen()
        let sessionToken = token
        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            // The viewer announces it as soon as its file connection is up: it may not be
            // registered here yet.
            var r = ViewerSession.fetchHostClip(token: sessionToken, clip: clipId)
            for _ in 0..<10 {
                guard case .failure = r, let s = self, s.isLive, gen == s.currentRemoteClipGen() else { break }
                Thread.sleep(forTimeInterval: 0.3)
                r = ViewerSession.fetchHostClip(token: sessionToken, clip: clipId)
            }
            guard let self, self.isLive, gen == self.currentRemoteClipGen() else { return }
            switch r {
            case let .success(paths) where !paths.isEmpty:
                self.stateLock.lock()
                let cb = self.clipboard
                self.stateLock.unlock()
                if cb?.applyImage(pngPath: paths[0]) == true {
                    log("host: put the picture copied on the viewer on the pasteboard (clip \(clipId))")
                }
            case let .failure(err):
                log("host: picture copied on the viewer: fetch failed: \(err)")
            default:
                break
            }
        }
    }

    /// Files the viewer pasted (legacy fallback), staged here: onto the pasteboard (not announced back), then ⌘V.
    fileprivate func pasteFiles(_ paths: [String]) {
        stateLock.lock()
        let cb = clipboard, inj = input
        stateLock.unlock()
        DispatchQueue.main.async {
            self.withdrawRemoteFiles(clearPasteboard: false)
            let pb = NSPasteboard.general
            pb.clearContents()
            pb.writeObjects(paths.map { URL(fileURLWithPath: $0) as NSURL })
            cb?.markOwn(stagedFiles: true)
            log("pasting \(paths.count) item(s) from the viewer")
            inj?.paste()
        }
    }

    private static let macPasteLimit: UInt64 = 1 << 30

    private static func formatBytes(_ b: UInt64) -> String {
        let d = Double(b)
        if d < 1024 { return "\(b) B" }
        if d < 1024 * 1024 { return String(format: "%.1f KB", d / 1024) }
        if d < 1024 * 1024 * 1024 { return String(format: "%.1f MB", d / 1024 / 1024) }
        return String(format: "%.2f GB", d / 1024 / 1024 / 1024)
    }

    private func bumpRemoteClipGen() -> UInt64 {
        stateLock.lock(); defer { stateLock.unlock() }
        remoteClipGen &+= 1
        return remoteClipGen
    }

    private func currentRemoteClipGen() -> UInt64 {
        stateLock.lock(); defer { stateLock.unlock() }
        return remoteClipGen
    }

    private func setAnnouncedLocalFiles(_ v: Bool) {
        stateLock.lock(); announcedLocalFiles = v; stateLock.unlock()
    }

    private func takeAnnouncedLocalFiles() -> Bool {
        stateLock.lock(); defer { stateLock.unlock() }
        let was = announcedLocalFiles
        announcedLocalFiles = false
        return was
    }

    private func handleRemoteClipFiles(_ clip: [String: Any]) {
        if server?.clipboardFiles(self, clip) == true { return }
        let tops = clip["tops"] as? [[Any]] ?? []
        if tops.isEmpty {
            withdrawRemoteFiles()
            return
        }
        guard let clipId = (clip["id"] as? NSNumber)?.uint32Value, clipId != 0 else { return }
        let label = clip["label"] as? String ?? "\(tops.count) 项"
        if let total = (clip["total"] as? NSNumber)?.uint64Value, total > Self.macPasteLimit {
            withdrawRemoteFiles()
            let msg = "复制的\(label)（\(Self.formatBytes(total))）超过 Mac 访达直接粘贴上限（1 GB），请拖拽到窗口或使用「文件 › 发送文件…」"
            log("host: \(msg)")
            msg.withCString { uulan_host_notice(token, $0) }
            return
        }
        let gen = bumpRemoteClipGen()
        let sessionToken = token
        DispatchQueue.main.async { [weak self] in
            guard let self, self.isLive, gen == self.currentRemoteClipGen() else { return }
            self.stateLock.lock()
            let cb = self.clipboard
            self.stateLock.unlock()
            guard let cb else { return }
            self.remoteFiles?.withdraw()
            let cached = self.remoteClipCache[clipId]
            let offer = RemoteClipFilesOffer(
                clipId: clipId,
                count: tops.count,
                preCachedPaths: cached,
                fetcher: { cid in ViewerSession.fetchHostClip(token: sessionToken, clip: cid) },
                onFetched: { [weak self] cid, paths in
                    DispatchQueue.main.async { self?.remoteClipCache[cid] = paths }
                },
                onError: { err in
                    "粘贴失败：\(err)".withCString { uulan_host_notice(sessionToken, $0) }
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

    private func withdrawRemoteFiles(clearPasteboard: Bool = true) {
        _ = bumpRemoteClipGen()
        let work = { [weak self] in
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
        if Thread.isMainThread { work() } else { DispatchQueue.main.async(execute: work) }
    }

    // MARK: - privacy screen

    /// Reassembles P.privacyImage chunks from the viewer (control read thread) and live-updates
    /// the privacy screen if it is already up.
    private func handlePrivacyImage(_ r: inout Reader) {
        guard let total32 = r.u32(), let offset32 = r.u32() else { return }
        let total = Int(total32), offset = Int(offset32)
        let chunk = r.b[r.pos...]
        let maxBytes = 64 << 20
        if total == 0 {
            privacyImageRx = nil
            DispatchQueue.main.async { [weak self] in
                guard let self else { return }
                self.privacyImageData = nil
                if self.privacyActive { PrivacyScreen.shared.updateImage(nil) }
            }
            return
        }
        guard total <= maxBytes, offset + chunk.count <= total else {
            privacyImageRx = nil
            return
        }
        if offset == 0 {
            privacyImageRx = (total, Data(capacity: min(total, 4 << 20)))
        }
        guard var rx = privacyImageRx, rx.total == total, rx.buf.count == offset else {
            privacyImageRx = nil
            return
        }
        rx.buf.append(contentsOf: chunk)
        if rx.buf.count == total {
            let done = rx.buf
            privacyImageRx = nil
            DispatchQueue.main.async { [weak self] in
                guard let self else { return }
                self.privacyImageData = done
                if self.privacyActive { PrivacyScreen.shared.updateImage(done) }
            }
        } else {
            privacyImageRx = rx
        }
    }

    /// `mode`: P.privacyMode* (anything else is off). `atHost`: ⌃⌥P typed at this Mac turned it
    /// off (the viewer is told so).
    private func setPrivacy(_ mode: UInt8, atHost: Bool = false) {
        DispatchQueue.main.async { [weak self] in
            guard let self else { return }
            let ps = PrivacyScreen.shared
            self.stateLock.lock()
            let cap = self.capture, dead = self.stopped
            self.stateLock.unlock()
            let dark = mode == P.privacyModeDisplaysOff
            // The state to answer once the cover is up: 熄屏 if the displays went dark (else the
            // viewer says it fell back to the cover).
            let applyDark = { () -> UInt8 in
                ps.setDark(self.privacyDark)
                return ps.isDark ? P.privacyDisplaysOff : P.privacyOn
            }
            if (mode != P.privacyModeCover && !dark) || dead {
                if self.privacyActive {
                    self.privacyActive = false
                    self.privacyReady = false
                    self.privacyDark = false
                    ps.hide()
                    ps.onLayoutChange = nil
                    ps.onHotkey = nil
                    cap?.setExcludedWindows([]) { _ in }
                    log(atHost ? "privacy screen off (⌃⌥P typed here)" : "privacy screen off")
                }
                if !dead { self.send(P.privacy, [atHost ? P.privacyOffAtHost : P.privacyOff]) }
                return
            }
            self.privacyDark = dark
            if self.privacyActive {
                if self.privacyReady { self.send(P.privacy, [applyDark()]) }
                return
            }
            guard let cap else { self.send(P.privacy, [P.privacyUnsupported]); return }
            self.privacyActive = true
            self.privacyReady = false
            let fail = { [weak self] (why: String) in
                guard let self else { return }
                log("privacy screen unavailable: \(why)")
                self.privacyActive = false
                self.privacyReady = false
                self.privacyDark = false
                ps.hide()
                ps.onLayoutChange = nil
                ps.onHotkey = nil
                cap.setExcludedWindows([]) { _ in }
                if self.isLive { self.send(P.privacy, [P.privacyUnsupported]) }
            }
            ps.onLayoutChange = { [weak self] ids in
                cap.setExcludedWindows(ids) { ok in
                    DispatchQueue.main.async {
                        guard let self, self.privacyActive else { return }
                        ok ? ps.reveal() : fail("could not leave the new windows out of the capture")
                    }
                }
            }
            ps.onHotkey = { [weak self] in self?.setPrivacy(P.privacyModeOff, atHost: true) }
            let hidePtr = !self.cursorInVideo
            let imgData = self.privacyImageData
            cap.setExcludedWindows(ps.prepare(hidePointer: hidePtr, imageData: imgData)) { [weak self] ok in
                DispatchQueue.main.async {
                    guard let self, self.privacyActive else { return }
                    guard ok else { return fail("could not leave the windows out of the capture") }
                    guard self.isLive else {
                        self.privacyActive = false
                        self.privacyReady = false
                        self.privacyDark = false
                        ps.hide()
                        ps.onLayoutChange = nil
                        ps.onHotkey = nil
                        return
                    }
                    self.privacyReady = true
                    ps.reveal()
                    log("privacy screen on (\(self.privacyImageData != nil ? "picture" : "black windows"))")
                    self.send(P.privacy, [applyDark()])
                }
            }
        }
    }

    /// `hostError`: what went wrong here, told to the viewer (P.hostError) before the close.
    func stop(reason: String, bye: UInt8 = 0, hostError: (String, retry: Bool)? = nil) {
        stateLock.lock()
        if stopped { stateLock.unlock(); return }
        stopped = true
        let wasStarted = started
        let cap = capture, enc = encoder, tv = tcpVideo, inj = input, cm = cursor, cb = clipboard, mt = metricsTimer, aw = awdl
        let ka = awake
        let virtualScreen = holdsVirtualScreen
        let obs = lockObservers
        capture = nil; encoder = nil; tcpVideo = nil; input = nil; cursor = nil; clipboard = nil; metricsTimer = nil; awdl = nil
        awake = nil
        holdsVirtualScreen = false
        lockObservers = []
        stateLock.unlock()

        for o in obs { DistributedNotificationCenter.default().removeObserver(o) }

        mt?.cancel()
        cm?.stop()
        cb?.stop()
        withdrawRemoteFiles(clearPasteboard: true)
        _ = takeAnnouncedLocalFiles()
        DispatchQueue.main.async { [weak self] in
            self?.remoteClipCache.removeAll()
        }
        cap?.stop()
        enc?.invalidate()
        tv?.close()
        inj?.releaseAll()
        udp.endSession(token: token)
        if let (text, retry) = hostError, wasStarted {
            send(P.hostError, [retry ? P.hostErrorRetry : 0] + Array(text.utf8))
        }
        if bye != 0 && wasStarted { send(P.bye, [bye]) }
        fdLock.lock()
        if !fdClosed { shutdown(fd, SHUT_RDWR) }
        fdLock.unlock()
        writeLock.lock()
        sendClosed = true
        writeLock.unlock()
        aw?.release()
        ka?.release()
        if virtualScreen { VirtualScreen.release() }
        DispatchQueue.main.async { [self] in
            guard privacyActive else { return }
            privacyActive = false
            privacyReady = false
            privacyDark = false
            PrivacyScreen.shared.hide()
            PrivacyScreen.shared.onLayoutChange = nil
            PrivacyScreen.shared.onHotkey = nil
            log("privacy screen off (session ended)")
        }
        if wasStarted { server?.sessionEnded(self) }
        if wasStarted {
            telemetryLogger.logEvent([
                "event": "session_end",
                "reason": reason,
            ])
            telemetryLogger.flushSync()
            server?.publish(self, nil)
            log("session ended (\(reason))")
        }
    }

    // MARK: - TCP framing

    private func closeFd() {
        writeLock.lock()
        sendClosed = true
        writeLock.unlock()
        fdLock.lock()
        if !fdClosed {
            fdClosed = true
            close(fd)
        }
        fdLock.unlock()
    }

    private func readMessage() -> (UInt8, [UInt8])? { UulanMac.readMessage(fd) }

    func send(_ type: UInt8, _ payload: [UInt8]) {
        var w = Writer(capacity: payload.count + 5)
        w.u32(UInt32(payload.count + 1))
        w.u8(type)
        w.raw(payload)
        writeLock.lock()
        defer { writeLock.unlock() }
        guard !sendClosed else { return }
        var sent = 0
        let total = w.bytes.count
        while sent < total {
            let r = w.bytes.withUnsafeBytes { Darwin.send(fd, $0.baseAddress! + sent, total - sent, 0) }
            if r <= 0 { return }
            sent += r
        }
    }

    /// A refused HelloAck: the status, then why in words (older viewers read only the status).
    private func sendAck(status: UInt8, reason: String = "") {
        var w = Writer()
        w.u8(status)
        w.raw(reason.utf8)
        send(P.helloAck, w.bytes)
    }
}

private func readExact(_ fd: Int32, _ n: Int) -> [UInt8]? {
    var buf = [UInt8](repeating: 0, count: n)
    var got = 0
    while got < n {
        let r = buf.withUnsafeMutableBytes { recv(fd, $0.baseAddress! + got, n - got, 0) }
        if r <= 0 { return nil }
        got += r
    }
    return buf
}

/// One framed TCP message: u32 length (type byte included), u8 type, payload.
func readMessage(_ fd: Int32) -> (UInt8, [UInt8])? {
    guard let lenBytes = readExact(fd, 4) else { return nil }
    let len = Int(lenBytes[0]) | Int(lenBytes[1]) << 8 | Int(lenBytes[2]) << 16 | Int(lenBytes[3]) << 24
    guard len >= 1, len <= 1 << 20, let body = readExact(fd, len) else { return nil }
    return (body[0], Array(body[1...]))
}

private func constantTimeEqual(_ a: [UInt8], _ b: [UInt8]) -> Bool {
    guard a.count == b.count else { return false }
    var diff: UInt8 = 0
    for i in 0..<a.count { diff |= a[i] ^ b[i] }
    return diff == 0
}

/// The encoder the capture callback feeds; swapped when the stream size changes.
final class EncoderSink {
    private let lock = NSLock()
    private var enc: VideoEncoder?
    func set(_ e: VideoEncoder?) { lock.lock(); enc = e; lock.unlock() }
    func get() -> VideoEncoder? { lock.lock(); defer { lock.unlock() }; return enc }
}
