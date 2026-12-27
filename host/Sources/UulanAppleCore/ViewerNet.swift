import Foundation
import CoreGraphics
#if os(macOS)
import CUulan
#endif

// Viewer side of the protocol: Apple clients (macOS & iOS/iPadOS) controlling a uulan host.
// The connection itself (TCP control, UDP reassembly with NACK, clock sync, telemetry, input,
// the sound jitter queue) runs in Rust (`uulan_core::net`), wrapped via `UulanViewerFFI`.

public enum UulanEventKind {
    public static let cursorShape: UInt32 = 1
    public static let cursorSet: UInt32 = 2
    public static let clipboard: UInt32 = 3
    public static let privacy: UInt32 = 4
    public static let streamSize: UInt32 = 5
    public static let closed: UInt32 = 6
    public static let clipboardFiles: UInt32 = 7
    public static let notice: UInt32 = 8
    public static let transfer: UInt32 = 9
    public static let chroma: UInt32 = 10
    public static let secondScreen: UInt32 = 11
}

public struct ViewerCloseFlags: Equatable, Sendable {
    public let retryRecommended: Bool
    public let byHostBye: Bool

    public init(rawFlags: UInt32 = 0) {
        self.retryRecommended = (rawFlags & 1) != 0
        self.byHostBye = (rawFlags & 2) != 0
    }
}

/// A display the remote host offers (HelloAck).
public struct RemoteDisplay: Equatable, Identifiable, Hashable, Sendable {
    public let id: UInt32
    public let width: Int
    public let height: Int
    public let main: Bool
    public let name: String

    public init(id: UInt32, width: Int, height: Int, main: Bool, name: String) {
        self.id = id
        self.width = width
        self.height = height
        self.main = main
        self.name = name
    }
}

public struct ViewerParams: Equatable, Sendable {
    public var host: String
    public var port: UInt16
    public var password: String
    /// 0 = the display's native size (the window's viewport limits it afterwards).
    public var width: Int
    public var height: Int
    public var fps: Int
    public var kbps: Int
    public var hevc: Bool
    /// Without `hevc`: HEVC all the same if the host's encoder is as fast with it.
    public var preferHevc: Bool
    public var audio: Bool
    public var clipboard: Bool
    public var chroma444: Bool
    /// Video transport mode: "Auto", "Udp", or "Tcp".
    public var videoTransport: String
    /// 0 = the host's main display.
    public var displayId: UInt32
    /// Ask the host to draw its pointer into the video (no local cursor).
    public var cursorInVideo: Bool
    /// The window's video area in physical pixels on an in-place reconnect: sent after the
    /// password, so the host starts the stream at that size (hosts that don't know it ignore it).
    public var viewport: (width: Int, height: Int)?
    /// The monitor the session window is shown on (physical pixels and scale in percent). Nil
    /// falls back to `ViewerSession.localScreen` / the main display.
    public var screen: (width: Int, height: Int, scale: Int)?
    /// Ask for region updates (composed here: ViewerRegions.swift; they bring 4:4:4 without a
    /// 4:4:4 decoder).
    public var regions: Bool
    /// An in-place reconnect goes on with this of the connection before (`ViewerSession.leave`).
    public var resume: String?
    /// Be the host's second screen (副屏), under this device's name; `screen` is then the monitor
    /// asked for (`uulan_mobile_second_screen_params`).
    public var secondScreen: String?

    public init(
        host: String,
        port: UInt16 = 47800,
        password: String,
        width: Int = 0,
        height: Int = 0,
        fps: Int = 60,
        kbps: Int = 50_000,
        hevc: Bool = false,
        preferHevc: Bool = false,
        audio: Bool = true,
        clipboard: Bool = true,
        chroma444: Bool = false,
        videoTransport: String = "Auto",
        displayId: UInt32 = 0,
        cursorInVideo: Bool = false,
        viewport: (width: Int, height: Int)? = nil,
        screen: (width: Int, height: Int, scale: Int)? = nil,
        regions: Bool = false,
        secondScreen: String? = nil
    ) {
        self.host = host
        self.port = port
        self.password = password
        self.width = width
        self.height = height
        self.fps = fps
        self.kbps = kbps
        self.hevc = hevc
        self.preferHevc = preferHevc
        self.audio = audio
        self.clipboard = clipboard
        self.chroma444 = chroma444
        self.videoTransport = videoTransport
        self.displayId = displayId
        self.cursorInVideo = cursorInVideo
        self.viewport = viewport
        self.screen = screen
        self.regions = regions
        self.secondScreen = secondScreen
    }

    /// From the JSON the shared Rust code makes (session::SessionRequest, uulan_mobile_second_screen_params).
    public init?(json obj: [String: Any]) {
        guard let host = obj["host"] as? String, let password = obj["password"] as? String else { return nil }
        func int(_ k: String, _ d: Int) -> Int { (obj[k] as? NSNumber)?.intValue ?? d }
        func bool(_ k: String, _ d: Bool) -> Bool { (obj[k] as? NSNumber)?.boolValue ?? d }
        self.init(host: host, port: UInt16(clamping: int("port", 47800)), password: password)
        width = int("width", 0)
        height = int("height", 0)
        fps = int("fps", 60)
        kbps = int("kbps", 50_000)
        hevc = bool("hevc", false)
        preferHevc = bool("prefer_hevc", false)
        audio = bool("audio", true)
        clipboard = bool("clipboard", true)
        chroma444 = bool("chroma_444", false)
        videoTransport = obj["video_transport"] as? String ?? "Auto"
        regions = bool("regions", false)
        displayId = UInt32(clamping: int("display_id", 0))
        cursorInVideo = bool("cursor_in_video", false)
        let sw = int("screen_w", 0), sh = int("screen_h", 0)
        if sw > 0 && sh > 0 {
            screen = (sw, sh, max(100, int("screen_scale", 100)))
        }
        let vw = int("viewport_w", 0), vh = int("viewport_h", 0)
        if vw > 0 && vh > 0 { viewport = (vw, vh) }
        secondScreen = obj["second_screen"] as? String
    }

    public static func == (lhs: ViewerParams, rhs: ViewerParams) -> Bool {
        lhs.host == rhs.host &&
            lhs.port == rhs.port &&
            lhs.password == rhs.password &&
            lhs.width == rhs.width &&
            lhs.height == rhs.height &&
            lhs.fps == rhs.fps &&
            lhs.kbps == rhs.kbps &&
            lhs.hevc == rhs.hevc &&
            lhs.preferHevc == rhs.preferHevc &&
            lhs.audio == rhs.audio &&
            lhs.clipboard == rhs.clipboard &&
            lhs.chroma444 == rhs.chroma444 &&
            lhs.videoTransport == rhs.videoTransport &&
            lhs.displayId == rhs.displayId &&
            lhs.cursorInVideo == rhs.cursorInVideo &&
            lhs.viewport?.width == rhs.viewport?.width &&
            lhs.viewport?.height == rhs.viewport?.height &&
            lhs.screen?.width == rhs.screen?.width &&
            lhs.screen?.height == rhs.screen?.height &&
            lhs.screen?.scale == rhs.screen?.scale &&
            lhs.regions == rhs.regions &&
            lhs.secondScreen == rhs.secondScreen
    }
}

public struct ViewerInfo: Equatable, Sendable {
    public var token: UInt32 = 0
    public var udpPort: UInt16 = 0
    public var width = 0
    public var height = 0
    public var fps = 0
    public var kbps = 0
    public var hevc = false
    public var chroma444 = false
    public var videoTransport = "Auto"
    public var videoTcp = false
    /// The host sends region updates (composed by VideoRenderer).
    public var regions = false
    public var audio = false
    public var clipboard = false
    /// Files copied on either side paste on the other (P.flagFileClip).
    public var fileClip = false
    /// Bidirectional virtual file clipboard (P.flagFileClipBidir).
    public var fileClipBidir = false
    /// The host's files can be browsed and downloaded (从对方下载…).
    public var fileBrowse = false
    /// The host draws its pointer into the video (P.flagCursorInVideo granted): hide our own.
    /// Hosts that can't keep sending pointer shapes, so the viewer draws the pointer instead.
    public var cursorInVideo = false
    /// The host takes loss / RTT reports (U_TELEMETRY) and adapts the bitrate to them.
    public var telemetry = false
    public var displayId: UInt32 = 0
    public var displays: [RemoteDisplay] = []
    public var hostName = ""
    /// The host's device id ("" from a host older than it).
    public var hostId = ""
    public var hostOS: UInt8 = P.osMac
    /// What the host can do (CAP_* bits in crates/core/src/proto.rs; older hosts: by OS).
    public var caps: UInt32 = 0
    /// The host's IPv4 address as connected to (the file connection goes there too).
    public var peerIP = ""

    public var osName: String { hostOS == P.osWindows ? "Windows" : "Mac" }

    public init() {}
}

public struct VideoFrame: Sendable {
    public let id: UInt32
    public let key: Bool
    public let data: [UInt8]

    public init(id: UInt32, key: Bool, data: [UInt8]) {
        self.id = id
        self.key = key
        self.data = data
    }
}

public enum ViewerEvent {
    case cursorShape(id: UInt32, hotX: Int, hotY: Int, w: Int, h: Int, bgra: [UInt8])
    case cursorSet(UInt32)
    case clipboard(String)
    /// Files were copied on the host: JSON {id, label, files, total, tops}.
    case clipboardFiles(String)
    /// The host's privacy screen state (P.privacyOff / On / Unsupported / DisplaysOff / OffAtHost),
    /// and what to tell the user about it (may be empty).
    case privacy(UInt8, String)
    /// Something the user should read (the host is on its lock screen…): shown as a toast.
    case notice(String)
    /// The stream changed size; frames from `first` on are encoded at w×h (sent right before it).
    case streamSize(w: Int, h: Int, first: UInt32)
    /// Real-time file transfer progress JSON array (UULAN_EV_TRANSFER).
    case transfer(String)
    /// The host's chroma subsampling changed mid-session (UULAN_EV_CHROMA).
    case chroma(Bool)
    /// This is the host's second screen, there (sent at the start and whenever it is moved).
    case secondScreen(SecondScreenPlace)
    /// The session is over (host closed it, network error). Sent once, not after close().
    case closed(String)
}

/// Where this device is as the host's second screen, and what to tell the person about it
/// (UULAN_EV_SECOND_SCREEN; the words are the same on every device: uulan_core::second_screen).
public struct SecondScreenPlace: Equatable, Sendable {
    /// second_screen::Side::code; 0: the host has no display of its own.
    public let side: UInt8
    /// Shown at the edge where the pointer comes in, once the picture is there and when it was moved
    /// (side 0: anywhere, there is no such edge).
    public let enter: String
    /// Shown when someone works the screen while input here is off, and when it was turned on.
    public let handsOff: String
    public let inputOn: String

    public init(side: UInt8, json: String) {
        let o = (try? JSONSerialization.jsonObject(with: Data(json.utf8))) as? [String: Any] ?? [:]
        func s(_ k: String) -> String { o[k] as? String ?? "" }
        self.side = side
        enter = s("enter")
        (handsOff, inputOn) = (s("hands_off"), s("input_on"))
    }

    public enum Edge: Sendable { case left, right, top, bottom }

    /// The edge of this screen the pointer comes in by (second_screen::Side::enters).
    public var entersBy: Edge? {
        switch side {
        case 1: return .left
        case 2: return .right
        case 3: return .bottom
        case 4: return .top
        default: return nil
        }
    }
}

public struct ViewerError: Error, CustomStringConvertible {
    public let description: String
    public init(_ s: String) { description = s }
}

/// Counters for the stats overlay since the connection started. Read with `ViewerSession.stats()`.
public struct ViewerStats: Sendable {
    public var frames = 0
    public var bytes = 0
    public var rttUs: UInt64 = 0
    /// Percent of the packets that did not come the first time, since the last `stats()`.
    public var loss = 0.0
    public var videoTcp = false

    public init(frames: Int = 0, bytes: Int = 0, rttUs: UInt64 = 0, loss: Double = 0, videoTcp: Bool = false) {
        self.frames = frames
        self.bytes = bytes
        self.rttUs = rttUs
        self.loss = loss
        self.videoTcp = videoTcp
    }
}

/// Cross-platform FFI adapter so `UulanAppleCore` binds to `CUulan` on macOS and
/// `UulanMobileFFI` on iOS without duplicating `ViewerSession` logic.
public struct UulanViewerFFI {
    public typealias FrameCallback = @convention(c) (UnsafeMutableRawPointer?, UnsafePointer<UInt8>?, Int, UInt32, Bool) -> Void
    public typealias EventCallback = @convention(c) (UnsafeMutableRawPointer?, UInt32, UInt32, UInt32, UInt32, UInt32, UInt32, UnsafePointer<UInt8>?, Int) -> Void
    public typealias ReleaseCallback = @convention(c) (UnsafeMutableRawPointer?) -> Void

    public var connect: (_ paramsJson: String) -> Result<OpaquePointer, ViewerError>
    public var info: (_ handle: OpaquePointer) -> String?
    public var start: (_ handle: OpaquePointer, _ ctx: UnsafeMutableRawPointer, _ onFrame: @escaping FrameCallback, _ onEvent: @escaping EventCallback, _ onRelease: @escaping ReleaseCallback) -> Void
    public var close: (_ handle: OpaquePointer) -> Void
    /// Closes it to connect again right away: `ViewerParams.resume` for that.
    public var leave: (_ handle: OpaquePointer) -> String? = { _ in nil }
    public var freeHandle: (_ handle: OpaquePointer) -> Void

    public var key: (_ handle: OpaquePointer, _ scancode: UInt16, _ down: Bool) -> Void
    public var isPaste: (_ handle: OpaquePointer, _ scancode: UInt16) -> Bool
    public var mouseMove: (_ handle: OpaquePointer, _ x: UInt16, _ y: UInt16) -> Void
    public var mouseRelative: (_ handle: OpaquePointer, _ dx: Int32, _ dy: Int32) -> Void
    public var mouseButton: (_ handle: OpaquePointer, _ button: UInt8, _ down: Bool, _ x: UInt16, _ y: UInt16, _ atCurrent: Bool) -> Void
    public var scroll: (_ handle: OpaquePointer, _ dx: Int16, _ dy: Int16, _ flags: UInt8) -> Void
    public var releaseAll: (_ handle: OpaquePointer) -> Void
    public var clipboard: (_ handle: OpaquePointer, _ text: String) -> Void
    public var clipboardFiles: (_ handle: OpaquePointer, _ clipJson: String) -> Void
    public var withdrawClipboardFiles: (_ handle: OpaquePointer) -> Void
    public var viewport: (_ handle: OpaquePointer, _ width: UInt32, _ height: UInt32) -> Void
    public var visible: (_ handle: OpaquePointer, _ visible: Bool) -> Void
    /// P.privacyMode*: 0 off, 1 black cover, 2 displays dark (熄屏).
    public var privacy: (_ handle: OpaquePointer, _ mode: UInt8) -> Void
    /// 超级屏: displays dark, with a virtual monitor of this size (pixels, scale %) on a Windows host.
    public var superScreen: (_ handle: OpaquePointer, _ w: UInt16, _ h: UInt16, _ scale: UInt16) -> Void
    /// 超级屏 size `index` of the shared list (uulan_mobile_super_screens; again: off): the note to show.
    public var superScreenPick: (_ handle: OpaquePointer, _ index: Int) -> String = { _, _ in "" }
    /// The index of the 超级屏 size that is on, or -1.
    public var superScreenCurrent: (_ handle: OpaquePointer) -> Int = { _ in -1 }
    /// 副屏: whether touches, the mouse and the keyboard here work the host (off at the start).
    public var setInput: (_ handle: OpaquePointer, _ on: Bool) -> Void = { _, _ in }
    /// 副屏: to that side of the host's main display (second_screen::Side::code).
    public var moveSecondScreen: (_ handle: OpaquePointer, _ side: UInt8) -> Void = { _, _ in }
    /// 副屏: ended by the person (before `close`): the host takes the display away at once.
    public var endSecondScreen: (_ handle: OpaquePointer) -> Void = { _ in }
    /// Syncs the viewer's saved privacy-screen picture to the host (live-updates if shown).
    public var syncPrivacyImage: (_ handle: OpaquePointer) -> Void
    public var filePull: (_ handle: OpaquePointer) -> Void
    public var requestKeyframe: (_ handle: OpaquePointer, _ throttled: Bool) -> Void
    public var stats: (_ handle: OpaquePointer) -> ViewerStats
    public var audioFormat: (_ handle: OpaquePointer) -> (rate: Int, channels: Int)?
    public var audioPop: (_ handle: OpaquePointer, _ out: UnsafeMutablePointer<Int16>, _ count: Int, _ prebufferMs: UInt32) -> Int

    public var clipDecode: (_ bytes: [UInt8]) -> String?
    public var offerViewerFiles: (_ viewerId: UInt64, _ pathsJson: String) -> String?
    /// A picture copied here (PNG bytes) -> the clip JSON to announce ("image": true), nil when too big.
    public var offerViewerImage: (_ viewerId: UInt64, _ png: [UInt8]) -> String? = { _, _ in nil }
    public var clearViewerFiles: (_ viewerId: UInt64) -> Void
    public var connectViewerFileLink: (_ viewerId: UInt64, _ host: String, _ port: UInt16, _ token: UInt32) -> Result<Void, ViewerError>
    public var closeViewerFileLink: (_ viewerId: UInt64) -> Void
    public var fetchViewerClip: (_ viewerId: UInt64, _ clip: UInt32) -> String?
    public var listViewerClip: (_ viewerId: UInt64, _ clip: UInt32) -> String?
    public var fetchHostClip: (_ token: UInt32, _ clip: UInt32) -> String?
    public var listHostClip: (_ token: UInt32, _ clip: UInt32) -> String?

    public init(
        connect: @escaping (_ paramsJson: String) -> Result<OpaquePointer, ViewerError>,
        info: @escaping (_ handle: OpaquePointer) -> String?,
        start: @escaping (_ handle: OpaquePointer, _ ctx: UnsafeMutableRawPointer, _ onFrame: @escaping FrameCallback, _ onEvent: @escaping EventCallback, _ onRelease: @escaping ReleaseCallback) -> Void,
        close: @escaping (_ handle: OpaquePointer) -> Void,
        freeHandle: @escaping (_ handle: OpaquePointer) -> Void,
        key: @escaping (_ handle: OpaquePointer, _ scancode: UInt16, _ down: Bool) -> Void,
        isPaste: @escaping (_ handle: OpaquePointer, _ scancode: UInt16) -> Bool,
        mouseMove: @escaping (_ handle: OpaquePointer, _ x: UInt16, _ y: UInt16) -> Void,
        mouseRelative: @escaping (_ handle: OpaquePointer, _ dx: Int32, _ dy: Int32) -> Void,
        mouseButton: @escaping (_ handle: OpaquePointer, _ button: UInt8, _ down: Bool, _ x: UInt16, _ y: UInt16, _ atCurrent: Bool) -> Void,
        scroll: @escaping (_ handle: OpaquePointer, _ dx: Int16, _ dy: Int16, _ flags: UInt8) -> Void,
        releaseAll: @escaping (_ handle: OpaquePointer) -> Void,
        clipboard: @escaping (_ handle: OpaquePointer, _ text: String) -> Void,
        clipboardFiles: @escaping (_ handle: OpaquePointer, _ clipJson: String) -> Void,
        withdrawClipboardFiles: @escaping (_ handle: OpaquePointer) -> Void,
        viewport: @escaping (_ handle: OpaquePointer, _ width: UInt32, _ height: UInt32) -> Void,
        visible: @escaping (_ handle: OpaquePointer, _ visible: Bool) -> Void,
        privacy: @escaping (_ handle: OpaquePointer, _ mode: UInt8) -> Void,
        superScreen: @escaping (_ handle: OpaquePointer, _ w: UInt16, _ h: UInt16, _ scale: UInt16) -> Void = { _, _, _, _ in },
        syncPrivacyImage: @escaping (_ handle: OpaquePointer) -> Void = { _ in },
        filePull: @escaping (_ handle: OpaquePointer) -> Void,
        requestKeyframe: @escaping (_ handle: OpaquePointer, _ throttled: Bool) -> Void,
        stats: @escaping (_ handle: OpaquePointer) -> ViewerStats,
        audioFormat: @escaping (_ handle: OpaquePointer) -> (rate: Int, channels: Int)?,
        audioPop: @escaping (_ handle: OpaquePointer, _ out: UnsafeMutablePointer<Int16>, _ count: Int, _ prebufferMs: UInt32) -> Int,
        clipDecode: @escaping (_ bytes: [UInt8]) -> String? = { _ in nil },
        offerViewerFiles: @escaping (_ viewerId: UInt64, _ pathsJson: String) -> String? = { _, _ in nil },
        clearViewerFiles: @escaping (_ viewerId: UInt64) -> Void = { _ in },
        connectViewerFileLink: @escaping (_ viewerId: UInt64, _ host: String, _ port: UInt16, _ token: UInt32) -> Result<Void, ViewerError> = { _, _, _, _ in .failure(ViewerError("文件连接未初始化")) },
        closeViewerFileLink: @escaping (_ viewerId: UInt64) -> Void = { _ in },
        fetchViewerClip: @escaping (_ viewerId: UInt64, _ clip: UInt32) -> String? = { _, _ in nil },
        listViewerClip: @escaping (_ viewerId: UInt64, _ clip: UInt32) -> String? = { _, _ in nil },
        fetchHostClip: @escaping (_ token: UInt32, _ clip: UInt32) -> String? = { _, _ in nil },
        listHostClip: @escaping (_ token: UInt32, _ clip: UInt32) -> String? = { _, _ in nil }
    ) {
        self.connect = connect
        self.info = info
        self.start = start
        self.close = close
        self.freeHandle = freeHandle
        self.key = key
        self.isPaste = isPaste
        self.mouseMove = mouseMove
        self.mouseRelative = mouseRelative
        self.mouseButton = mouseButton
        self.scroll = scroll
        self.releaseAll = releaseAll
        self.clipboard = clipboard
        self.clipboardFiles = clipboardFiles
        self.withdrawClipboardFiles = withdrawClipboardFiles
        self.viewport = viewport
        self.visible = visible
        self.privacy = privacy
        self.superScreen = superScreen
        self.syncPrivacyImage = syncPrivacyImage
        self.filePull = filePull
        self.requestKeyframe = requestKeyframe
        self.stats = stats
        self.audioFormat = audioFormat
        self.audioPop = audioPop
        self.clipDecode = clipDecode
        self.offerViewerFiles = offerViewerFiles
        self.clearViewerFiles = clearViewerFiles
        self.connectViewerFileLink = connectViewerFileLink
        self.closeViewerFileLink = closeViewerFileLink
        self.fetchViewerClip = fetchViewerClip
        self.listViewerClip = listViewerClip
        self.fetchHostClip = fetchHostClip
        self.listHostClip = listHostClip
    }

    #if os(macOS)
    private static func takeCString(_ p: UnsafeMutablePointer<CChar>?) -> String? {
        guard let p else { return nil }
        defer { uulan_free_string(p) }
        return String(cString: p)
    }

    public static let macOSDefault: UulanViewerFFI = {
        var ffi = UulanViewerFFI(
            connect: { json in
                var err: UnsafeMutablePointer<CChar>?
                guard let h = uulan_net_connect(json, &err) else {
                    return .failure(ViewerError(takeCString(err) ?? "连接失败"))
                }
                return .success(h)
            },
            info: { h in takeCString(uulan_net_info(h)) },
            start: { h, ctx, onFrame, onEvent, onRelease in
                uulan_net_start(h, ctx, onFrame, onEvent, onRelease)
            },
            close: { h in uulan_net_close(h) },
            freeHandle: { h in uulan_net_free(h) },
            key: { h, sc, down in uulan_net_key(h, sc, down) },
            isPaste: { h, sc in uulan_net_is_paste(h, sc) },
            mouseMove: { h, x, y in uulan_net_mouse_move(h, x, y) },
            mouseRelative: { h, dx, dy in uulan_net_mouse_relative(h, dx, dy) },
            mouseButton: { h, b, down, x, y, atCurrent in uulan_net_mouse_button(h, b, down, x, y, atCurrent) },
            scroll: { h, dx, dy, flags in uulan_net_scroll(h, dx, dy, flags) },
            releaseAll: { h in uulan_net_release_all(h) },
            clipboard: { h, text in uulan_net_clipboard(h, text) },
            clipboardFiles: { h, clipJson in uulan_net_clipboard_files(h, clipJson) },
            withdrawClipboardFiles: { h in uulan_net_withdraw_clipboard_files(h) },
            viewport: { h, w, hgt in uulan_net_viewport(h, w, hgt) },
            visible: { h, vis in uulan_net_visible(h, vis) },
            privacy: { h, mode in uulan_net_privacy_mode(h, mode) },
            superScreen: { h, w, hgt, scale in uulan_net_super_screen(h, w, hgt, scale) },
            syncPrivacyImage: { h in uulan_net_sync_privacy_image(h) },
            filePull: { h in uulan_net_file_pull(h) },
            requestKeyframe: { h, throttled in uulan_net_request_keyframe(h, throttled) },
            stats: { h in
                var frames: UInt64 = 0, bytes: UInt64 = 0, rtt: UInt64 = 0
                uulan_net_stats(h, &frames, &bytes, &rtt)
                return ViewerStats(frames: Int(frames), bytes: Int(bytes), rttUs: rtt, loss: uulan_net_loss(h), videoTcp: uulan_net_video_tcp(h))
            },
            audioFormat: { h in
                var rate: UInt32 = 0, ch: UInt16 = 0
                return uulan_net_audio_format(h, &rate, &ch) ? (Int(rate), Int(ch)) : nil
            },
            audioPop: { h, out, n, prebufferMs in
                uulan_net_audio_pop(h, out, n, prebufferMs)
            },
            clipDecode: { bytes in
                bytes.withUnsafeBufferPointer { buf in
                    takeCString(uulan_clip_decode(buf.baseAddress, buf.count))
                }
            },
            offerViewerFiles: { viewerId, json in
                takeCString(uulan_viewer_offer_files(viewerId, json))
            },
            clearViewerFiles: { viewerId in
                uulan_viewer_clear_files(viewerId)
            },
            connectViewerFileLink: { viewerId, host, port, token in
                var err: UnsafeMutablePointer<CChar>?
                guard uulan_viewer_file_connect(viewerId, host, port, token, &err) else {
                    return .failure(ViewerError(takeCString(err) ?? "无法建立文件连接"))
                }
                return .success(())
            },
            closeViewerFileLink: { viewerId in
                uulan_viewer_file_close(viewerId)
            },
            fetchViewerClip: { viewerId, clip in
                takeCString(uulan_files_fetch(viewerId, clip))
            },
            listViewerClip: { viewerId, clip in
                takeCString(uulan_files_list_clip(viewerId, clip))
            },
            fetchHostClip: { token, clip in
                takeCString(uulan_host_files_fetch(token, clip))
            },
            listHostClip: { token, clip in
                takeCString(uulan_host_files_list(token, clip))
            }
        )
        ffi.superScreenPick = { h, index in
            takeCString(uulan_net_super_screen_pick(h, UInt32(max(index, 0)))) ?? ""
        }
        ffi.superScreenCurrent = { h in Int(uulan_net_super_screen_current(h)) }
        ffi.leave = { h in takeCString(uulan_net_leave(h)) }
        ffi.setInput = { h, on in uulan_net_set_input(h, on) }
        ffi.moveSecondScreen = { h, side in uulan_net_move_second_screen(h, side) }
        ffi.endSecondScreen = { h in uulan_net_end_second_screen(h) }
        return ffi
    }()
    #endif

    public static var shared: UulanViewerFFI = {
        #if os(macOS)
        var f = macOSDefault
        f.offerViewerImage = { viewerId, png in
            png.withUnsafeBufferPointer { takeCString(uulan_viewer_offer_image(viewerId, $0.baseAddress, $0.count)) }
        }
        return f
        #else
        return unconfigured
        #endif
    }()

    public static let unconfigured = UulanViewerFFI(
        connect: { _ in .failure(ViewerError("FFI 未初始化")) },
        info: { _ in nil },
        start: { _, ctx, _, _, release in release(ctx) },
        close: { _ in },
        freeHandle: { _ in },
        key: { _, _, _ in },
        isPaste: { _, _ in false },
        mouseMove: { _, _, _ in },
        mouseRelative: { _, _, _ in },
        mouseButton: { _, _, _, _, _, _ in },
        scroll: { _, _, _, _ in },
        releaseAll: { _ in },
        clipboard: { _, _ in },
        clipboardFiles: { _, _ in },
        withdrawClipboardFiles: { _ in },
        viewport: { _, _, _ in },
        visible: { _, _ in },
        privacy: { _, _ in },
        filePull: { _ in },
        requestKeyframe: { _, _ in },
        stats: { _ in ViewerStats() },
        audioFormat: { _ in nil },
        audioPop: { _, _, _, _ in 0 }
    )
}

public final class ViewerSession {
    /// Optional platform hook invoked when a session starts (e.g. AWDL guard on macOS).
    /// Returns a cleanup closure invoked once when the session ends.
    public static var onSessionStarted: ((_ tcpFd: Int32, _ host: String) -> (() -> Void)?)?
    /// The screen this device shows sessions on: physical pixels and scale in percent, sent in
    /// Hello so a Mac host with no display of its own (monitor off or unplugged) makes a virtual
    /// one this size. iOS sets it at launch from UIScreen; on macOS nil means the main display.
    public static var localScreen: (width: Int, height: Int, scale: Int)?

    #if os(macOS)
    /// Panel pixels and effective scale in percent for a macOS display (used for Hello's screen trailer).
    public static func screenInfo(for id: CGDirectDisplayID) -> (width: Int, height: Int, scale: Int)? {
        // What macOS draws, not the panel's own pixels: in a scaled mode ("looks like 2304x1296" on
        // a 4K panel) that is 4608x2592, scaled to the panel at the end. A stream of that size goes
        // the way this Mac's own windows go; one of the panel's size is scaled up first (edges
        // 20-30 % softer).
        guard let cur = CGDisplayCopyDisplayMode(id), cur.width > 0 else { return nil }
        return (cur.pixelWidth, cur.pixelHeight, cur.pixelWidth * 100 / cur.width)
    }
    #endif

    private static func screenForHello() -> (width: Int, height: Int, scale: Int)? {
        if let s = localScreen { return s }
        #if os(macOS)
        return screenInfo(for: CGMainDisplayID())
        #else
        return nil
        #endif
    }

    public let params: ViewerParams
    public var info: ViewerInfo {
        lock.lock(); defer { lock.unlock() }
        return _info
    }
    public var closeFlags: ViewerCloseFlags {
        lock.lock(); defer { lock.unlock() }
        return _closeFlags
    }
    public var rawHandle: OpaquePointer { h }

    /// Video access units in decode order, starting at a keyframe. Called on the connection's
    /// receive thread: queue the frame and return, never wait (NACK timing runs on that thread).
    public var onFrame: ((VideoFrame) -> Void)? {
        get { lock.lock(); defer { lock.unlock() }; return _onFrame }
        set { lock.lock(); _onFrame = newValue; lock.unlock() }
    }
    /// Control events (event thread).
    public var onEvent: ((ViewerEvent) -> Void)? {
        get { lock.lock(); defer { lock.unlock() }; return _onEvent }
        set { lock.lock(); _onEvent = newValue; lock.unlock() }
    }

    private let h: OpaquePointer
    private let tcpFd: Int32
    private let ffi: UulanViewerFFI
    private let lock = NSLock()
    private var _info: ViewerInfo
    private var _closeFlags = ViewerCloseFlags()
    private var _onFrame: ((VideoFrame) -> Void)?
    private var _onEvent: ((ViewerEvent) -> Void)?
    private var started = false
    private var stopped = false
    private var sessionHold: (() -> Void)?

    private init(params: ViewerParams, info: ViewerInfo, handle: OpaquePointer, tcpFd: Int32, ffi: UulanViewerFFI) {
        self.params = params
        self._info = info
        self.h = handle
        self.tcpFd = tcpFd
        self.ffi = ffi
    }

    deinit {
        lock.lock()
        let hold = sessionHold
        sessionHold = nil
        stopped = true
        _onFrame = nil
        _onEvent = nil
        lock.unlock()
        hold?()
        ffi.close(h)
        ffi.freeHandle(h)
    }

    /// Blocking: TCP connect + Hello/HelloAck + UDP socket. Call `start()` after setting the callbacks.
    public static func connect(_ p: ViewerParams, ffi: UulanViewerFFI = UulanViewerFFI.shared) throws -> ViewerSession {
        // Region updates bring 4:4:4 without a 4:4:4 decoder (Rust asks again in 4:2:0 if the host
        // grants 4:4:4 without them).
        let regions = p.regions && regionUpdatesSupported()
        var req: [String: Any] = [
            "host": p.host, "port": Int(p.port), "password": p.password,
            "width": p.width, "height": p.height, "fps": p.fps, "kbps": p.kbps, "hevc": p.hevc,
            "prefer_hevc": p.preferHevc,
            "audio": p.audio, "clipboard": p.clipboard,
            "chroma_444": p.chroma444 && (regions || p.hevc && hevc444Supported()),
            "video_transport": p.videoTransport,
            "regions": regions, "decodes_444": hevc444Supported(),
            "display_id": Int(p.displayId), "cursor_in_video": p.cursorInVideo,
        ]
        if let v = p.viewport, v.width > 0, v.height > 0 {
            req["viewport_w"] = v.width
            req["viewport_h"] = v.height
        }
        if let sc = p.screen ?? screenForHello(), sc.width > 0, sc.height > 0 {
            req["screen_w"] = sc.width
            req["screen_h"] = sc.height
            req["screen_scale"] = max(100, sc.scale)
        }
        if let r = p.resume { req["resume"] = r }
        if let name = p.secondScreen { req["second_screen"] = name }
        guard let data = try? JSONSerialization.data(withJSONObject: req),
              let json = String(data: data, encoding: .utf8) else { throw ViewerError("参数无效") }
        let handle: OpaquePointer
        switch ffi.connect(json) {
        case let .success(h):
            handle = h
        case let .failure(err):
            throw err
        }
        guard let text = ffi.info(handle),
              let o = (try? JSONSerialization.jsonObject(with: Data(text.utf8))) as? [String: Any] else {
            ffi.close(handle)
            ffi.freeHandle(handle)
            throw ViewerError("被控端回应异常")
        }
        func int(_ k: String) -> Int { (o[k] as? NSNumber)?.intValue ?? 0 }
        func bool(_ k: String) -> Bool { (o[k] as? NSNumber)?.boolValue ?? false }
        var info = ViewerInfo()
        info.token = UInt32(truncatingIfNeeded: int("token"))
        info.udpPort = UInt16(truncatingIfNeeded: int("udp_port"))
        info.width = int("width")
        info.height = int("height")
        info.fps = int("fps")
        info.kbps = int("kbps")
        info.hevc = bool("hevc")
        info.chroma444 = bool("chroma_444")
        info.videoTransport = o["video_transport"] as? String ?? "Auto"
        info.videoTcp = bool("video_tcp")
        info.regions = bool("regions")
        info.audio = bool("audio")
        info.clipboard = bool("clipboard")
        info.fileClip = bool("file_clip")
        info.fileClipBidir = bool("file_clip_bidir")
        info.fileBrowse = bool("file_browse")
        info.cursorInVideo = bool("cursor_in_video")
        info.telemetry = bool("telemetry")
        info.displayId = UInt32(truncatingIfNeeded: int("display_id"))
        info.displays = (o["displays"] as? [[String: Any]] ?? []).map { d in
            RemoteDisplay(id: (d["id"] as? NSNumber)?.uint32Value ?? 0,
                          width: (d["width"] as? NSNumber)?.intValue ?? 0,
                          height: (d["height"] as? NSNumber)?.intValue ?? 0,
                          main: (d["main"] as? NSNumber)?.boolValue ?? false,
                          name: d["name"] as? String ?? "")
        }
        info.hostName = o["host_name"] as? String ?? ""
        info.hostId = o["host_id"] as? String ?? ""
        info.hostOS = UInt8(truncatingIfNeeded: int("host_os"))
        info.caps = UInt32(truncatingIfNeeded: int("caps"))
        info.peerIP = o["peer_ip"] as? String ?? ""
        return ViewerSession(params: p, info: info, handle: handle, tcpFd: Int32(truncatingIfNeeded: int("tcp_fd")), ffi: ffi)
    }

    public func start() {
        lock.lock()
        if stopped || started {
            lock.unlock()
            return
        }
        started = true
        lock.unlock()

        let hold = Self.onSessionStarted?(tcpFd, params.host)

        lock.lock()
        if stopped {
            lock.unlock()
            hold?()
            return
        }
        sessionHold = hold
        lock.unlock()

        // The two callback threads keep this object alive until both have ended.
        let ctx = Unmanaged.passRetained(self).toOpaque()
        ffi.start(h, ctx, viewerFrameCallback, viewerEventCallback, viewerReleaseCallback)
    }

    /// Ends the session: the host sees the TCP connection close at once. No `.closed` event follows.
    public func close() {
        guard stop() else { return }
        ffi.close(h)
    }

    /// The same, to connect again right away: the host's privacy screen stays as it is meanwhile.
    /// Returns `ViewerParams.resume` for that. (Also after `.closed`.)
    public func leave() -> String? {
        _ = stop()
        return ffi.leave(h)
    }

    /// False: it had ended already.
    private func stop() -> Bool {
        lock.lock()
        let was = stopped
        stopped = true
        let hold = sessionHold
        sessionHold = nil
        lock.unlock()
        hold?()
        return !was
    }

    fileprivate func deliver(_ ev: ViewerEvent, closeRawFlags: UInt32 = 0) {
        let cb: ((ViewerEvent) -> Void)?
        switch ev {
        case .closed:
            lock.lock()
            let was = stopped
            stopped = true
            _closeFlags = ViewerCloseFlags(rawFlags: closeRawFlags)
            let hold = sessionHold
            sessionHold = nil
            cb = was ? nil : _onEvent
            lock.unlock()
            hold?()
            if was { return }
        case let .chroma(c444):
            lock.lock()
            _info.chroma444 = c444
            cb = stopped ? nil : _onEvent
            lock.unlock()
        default:
            lock.lock()
            cb = stopped ? nil : _onEvent
            lock.unlock()
        }
        cb?(ev)
    }

    public func stats() -> ViewerStats {
        ffi.stats(h)
    }

    // MARK: input (any thread)

    /// `sc`: PC Set-1 scancode (0xE0xx = extended). Repeats are recognised on the Rust side.
    public func key(_ sc: UInt16, down: Bool, isRepeat: Bool = false) { ffi.key(h, sc, down) }

    /// Would this key down (as sent, after any Ctrl/Cmd swap) paste on the host, given the keys held?
    public func isPaste(_ sc: UInt16) -> Bool { ffi.isPaste(h, sc) }

    /// 0..65535 over the stream.
    public func mouseMove(_ x: UInt16, _ y: UInt16) { ffi.mouseMove(h, x, y) }

    /// Game mode: relative mouse delta.
    public func mouseRelative(dx: Int16, dy: Int16) { ffi.mouseRelative(h, Int32(dx), Int32(dy)) }

    /// 0 left, 1 right, 2 middle, 3 back, 4 forward. `atCurrent`: game mode (click at current pointer).
    public func mouseButton(_ b: UInt8, down: Bool, _ x: UInt16, _ y: UInt16, atCurrent: Bool = false) {
        ffi.mouseButton(h, b, down, x, y, atCurrent)
    }

    /// 1/120 notch units; dy > 0 scrolls up, dx > 0 scrolls right. `precise`: continuous
    /// scrolling (trackpad, touch), which the host passes on without smoothing it again.
    /// `coasting`: what a trackpad goes on with after the fingers have left it.
    public func scroll(dx: Int16, dy: Int16, precise: Bool, coasting: Bool = false) {
        ffi.scroll(h, dx, dy, precise ? (coasting ? P.scrollPrecise | P.scrollCoasting : P.scrollPrecise) : 0)
    }

    public func releaseAll() { ffi.releaseAll(h) }

    public func clipboard(_ text: String) { ffi.clipboard(h, text) }

    public func clipboardFiles(_ clipJson: String) { ffi.clipboardFiles(h, clipJson) }

    public func withdrawClipboardFiles() { ffi.withdrawClipboardFiles(h) }

    // MARK: bidirectional file clipboard FFI helpers

    public static func decodeClip(_ bytes: [UInt8], ffi: UulanViewerFFI = UulanViewerFFI.shared) -> [String: Any]? {
        guard let jsonStr = ffi.clipDecode(bytes),
              let obj = (try? JSONSerialization.jsonObject(with: Data(jsonStr.utf8))) as? [String: Any]
        else { return nil }
        return obj
    }

    public static func offerViewerFiles(viewerId: UInt64, paths: [String], ffi: UulanViewerFFI = UulanViewerFFI.shared) -> String? {
        guard !paths.isEmpty,
              let data = try? JSONSerialization.data(withJSONObject: paths),
              let json = String(data: data, encoding: .utf8)
        else { return nil }
        return ffi.offerViewerFiles(viewerId, json)
    }

    public static func offerViewerImage(viewerId: UInt64, png: Data, ffi: UulanViewerFFI = UulanViewerFFI.shared) -> String? {
        png.isEmpty ? nil : ffi.offerViewerImage(viewerId, [UInt8](png))
    }

    public static func clearViewerFiles(viewerId: UInt64, ffi: UulanViewerFFI = UulanViewerFFI.shared) {
        ffi.clearViewerFiles(viewerId)
    }

    public static func connectViewerFileLink(viewerId: UInt64, host: String, port: UInt16, token: UInt32, ffi: UulanViewerFFI = UulanViewerFFI.shared) throws {
        if case let .failure(err) = ffi.connectViewerFileLink(viewerId, host, port, token) {
            throw err
        }
    }

    public static func closeViewerFileLink(viewerId: UInt64, ffi: UulanViewerFFI = UulanViewerFFI.shared) {
        ffi.closeViewerFileLink(viewerId)
    }

    public static func fetchViewerClip(viewerId: UInt64, clip: UInt32, ffi: UulanViewerFFI = UulanViewerFFI.shared) -> Result<[String], ViewerError> {
        parseClipFetchResult(ffi.fetchViewerClip(viewerId, clip))
    }

    public static func listViewerClip(viewerId: UInt64, clip: UInt32, ffi: UulanViewerFFI = UulanViewerFFI.shared) -> Result<[[String: Any]], ViewerError> {
        parseClipListResult(ffi.listViewerClip(viewerId, clip))
    }

    public static func fetchHostClip(token: UInt32, clip: UInt32, ffi: UulanViewerFFI = UulanViewerFFI.shared) -> Result<[String], ViewerError> {
        parseClipFetchResult(ffi.fetchHostClip(token, clip))
    }

    public static func listHostClip(token: UInt32, clip: UInt32, ffi: UulanViewerFFI = UulanViewerFFI.shared) -> Result<[[String: Any]], ViewerError> {
        parseClipListResult(ffi.listHostClip(token, clip))
    }

    private static func parseClipFetchResult(_ text: String?) -> Result<[String], ViewerError> {
        let o = text.flatMap { (try? JSONSerialization.jsonObject(with: Data($0.utf8))) as? [String: Any] }
        if let paths = o?["paths"] as? [String], !paths.isEmpty {
            return .success(paths)
        }
        return .failure(ViewerError(o?["error"] as? String ?? "对方电脑没有回应"))
    }

    private static func parseClipListResult(_ text: String?) -> Result<[[String: Any]], ViewerError> {
        let o = text.flatMap { (try? JSONSerialization.jsonObject(with: Data($0.utf8))) as? [String: Any] }
        if let entries = o?["entries"] as? [[String: Any]] {
            return .success(entries)
        }
        return .failure(ViewerError(o?["error"] as? String ?? "对方电脑没有回应"))
    }

    /// The window's video area in physical pixels.
    public func viewport(_ width: Int, _ height: Int) {
        ffi.viewport(h, UInt32(clamping: max(width, 0)), UInt32(clamping: max(height, 0)))
    }

    public func visibility(_ visible: Bool) { ffi.visible(h, visible) }

    /// P.privacyMode*: 0 off, 1 black cover, 2 displays dark (熄屏).
    public func privacy(_ mode: UInt8) { ffi.privacy(h, mode) }

    /// 超级屏: displays dark, with a virtual monitor of this size (pixels, scale %) on a Windows host.
    public func superScreen(_ width: UInt16, _ height: UInt16, scale: UInt16) { ffi.superScreen(h, width, height, scale) }

    /// 超级屏 size `index` (picked again: off), through the shared state in Rust: the note to show.
    public func superScreen(pick index: Int) -> String { ffi.superScreenPick(h, index) }

    /// The index of the 超级屏 size that is on, or -1.
    public var superScreenCurrent: Int { ffi.superScreenCurrent(h) }

    /// 副屏: whether what is done here goes to the host (off in every new connection).
    public func setInput(_ on: Bool) { ffi.setInput(h, on) }

    /// 副屏: to that side of the host's main display.
    public func moveSecondScreen(_ side: UInt8) { ffi.moveSecondScreen(h, side) }

    /// 副屏: the person ended it. Waits up to 0.2 s for the host to be told; call `close()` after.
    public func endSecondScreen() { ffi.endSecondScreen(h) }

    /// Syncs the viewer's saved privacy-screen picture to the host right away.
    public func syncPrivacyImage() { ffi.syncPrivacyImage(h) }

    public func filePull() { ffi.filePull(h) }

    public func requestKeyframe() { ffi.requestKeyframe(h, false) }

    /// At most one request per 200 ms, shared by reassembly and the decoder.
    public func requestKeyframeThrottled() { ffi.requestKeyframe(h, true) }

    // MARK: sound (audio render thread)

    /// The host's sound format, once the first packet arrived.
    public func audioFormat() -> (rate: Int, channels: Int)? {
        ffi.audioFormat(h)
    }

    /// Fills `n` interleaved samples (silence where there is nothing); waits for `prebufferMs`
    /// after an underrun. Returns how many were real.
    public func audioPop(_ out: UnsafeMutablePointer<Int16>, _ n: Int, prebufferMs: UInt32) -> Int {
        ffi.audioPop(h, out, n, prebufferMs)
    }
}

// C callbacks from the Rust session's threads; `ctx` is the retained ViewerSession.

private func viewerFrameCallback(_ ctx: UnsafeMutableRawPointer?, _ data: UnsafePointer<UInt8>?, _ len: Int,
                                 _ id: UInt32, _ key: Bool) {
    guard let ctx, let data else { return }
    let s = Unmanaged<ViewerSession>.fromOpaque(ctx).takeUnretainedValue()
    guard let cb = s.onFrame else { return }
    cb(VideoFrame(id: id, key: key, data: Array(UnsafeBufferPointer(start: data, count: len))))
}

private func viewerEventCallback(_ ctx: UnsafeMutableRawPointer?, _ kind: UInt32, _ a: UInt32, _ b: UInt32,
                                 _ c: UInt32, _ d: UInt32, _ e: UInt32, _ data: UnsafePointer<UInt8>?, _ len: Int) {
    guard let ctx else { return }
    let s = Unmanaged<ViewerSession>.fromOpaque(ctx).takeUnretainedValue()
    let bytes = data.map { Array(UnsafeBufferPointer(start: $0, count: len)) } ?? []
    switch kind {
    case UulanEventKind.cursorShape:
        s.deliver(.cursorShape(id: a, hotX: Int(b), hotY: Int(c), w: Int(d), h: Int(e), bgra: bytes))
    case UulanEventKind.cursorSet:
        s.deliver(.cursorSet(a))
    case UulanEventKind.clipboard:
        s.deliver(.clipboard(String(decoding: bytes, as: UTF8.self)))
    case UulanEventKind.clipboardFiles:
        s.deliver(.clipboardFiles(String(decoding: bytes, as: UTF8.self)))
    case UulanEventKind.privacy:
        s.deliver(.privacy(UInt8(truncatingIfNeeded: a), String(decoding: bytes, as: UTF8.self)))
    case UulanEventKind.notice:
        s.deliver(.notice(String(decoding: bytes, as: UTF8.self)))
    case UulanEventKind.streamSize:
        s.deliver(.streamSize(w: Int(a), h: Int(b), first: c))
    case UulanEventKind.transfer:
        s.deliver(.transfer(String(decoding: bytes, as: UTF8.self)))
    case UulanEventKind.chroma:
        s.deliver(.chroma(a != 0))
    case UulanEventKind.secondScreen:
        s.deliver(.secondScreen(SecondScreenPlace(side: UInt8(truncatingIfNeeded: a), json: String(decoding: bytes, as: UTF8.self))))
    case UulanEventKind.closed:
        s.deliver(.closed(String(decoding: bytes, as: UTF8.self)), closeRawFlags: a)
    default:
        break
    }
}

private func viewerReleaseCallback(_ ctx: UnsafeMutableRawPointer?) {
    guard let ctx else { return }
    Unmanaged<ViewerSession>.fromOpaque(ctx).release()
}
