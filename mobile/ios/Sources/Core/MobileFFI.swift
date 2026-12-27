import Foundation
import UulanAppleCore
import UulanMobileFFI

// MARK: - Discovered & Saved Config Models (matching uulan_mobile.h JSON)

struct DiscoveredHost: Identifiable, Equatable, Codable {
    var addr: String
    var port: UInt16
    var version: Int
    var name: String
    var os: UInt8
    var via: String?
    var macVia: String?
    var displays: [DiscoveredDisplay]
    /// "yes", "no" (it lacks what it takes) or "old" (its uulan is).
    var secondScreen: String?

    var id: String { "\(addr):\(port)" }
    var isWindows: Bool { os == P.osWindows }
    var osLabel: String { isWindows ? "Windows" : "macOS" }

    enum CodingKeys: String, CodingKey {
        case addr, port, version, name, os, via
        case macVia = "mac_via"
        case displays
        case secondScreen = "second_screen"
    }

    init(
        addr: String,
        port: UInt16 = 47800,
        version: Int = 2,
        name: String,
        os: UInt8 = P.osMac,
        via: String? = nil,
        macVia: String? = nil,
        displays: [DiscoveredDisplay] = []
    ) {
        self.addr = addr
        self.port = port
        self.version = version
        self.name = name
        self.os = os
        self.via = via
        self.macVia = macVia
        self.displays = displays
    }
}

struct DiscoveredDisplay: Identifiable, Equatable, Codable {
    var id: UInt32
    var width: Int
    var height: Int
    var main: Bool
    var name: String
}

struct SavedHostEntry: Identifiable, Equatable, Codable {
    var addr: String
    var port: UInt16
    var name: String
    var password: String
    var displayId: UInt32
    var lastUsed: UInt64
    var os: UInt8?

    var id: String { "\(addr):\(port)" }
    var isWindows: Bool { os == P.osWindows }

    enum CodingKeys: String, CodingKey {
        case addr, port, name, password
        case displayId = "display_id"
        case lastUsed = "last_used"
        case os
    }

    init(
        addr: String,
        port: UInt16 = 47800,
        name: String = "",
        password: String = "",
        displayId: UInt32 = 0,
        lastUsed: UInt64 = 0,
        os: UInt8? = nil
    ) {
        self.addr = addr
        self.port = port
        self.name = name
        self.password = password
        self.displayId = displayId
        self.lastUsed = lastUsed
        self.os = os
    }
}

struct DesktopConfigSettings: Equatable, Codable {
    /// 新名字：以前存的 resolution 默认是 2K，分不清是不是自己选的，不再沿用。
    var maxResolution: String = "Native"
    var fps: Int = 120
    var quality: String = "Ultra"
    var customMbps: Int = 80
    var codec: String = "Auto"
    var chroma444: Bool = false
    var videoTransport: String = "Auto"
    var audio: Bool = true
    var clipboard: Bool = true
    var cursorInVideo: Bool = false
    var swapCtrlCmd: Bool = true
    var fullscreen: Bool = false
    var vsync: Bool = false
    var showStats: Bool = true
    var showToolbar: Bool = true
    var edgePos: Double = 0.5
    var secondScreenText: String = "normal"
    var secondScreenInput: Bool = false

    enum CodingKeys: String, CodingKey {
        case maxResolution = "max_resolution"
        case fps, quality
        case customMbps = "custom_mbps"
        case codec
        case chroma444 = "chroma_444"
        case videoTransport = "video_transport"
        case audio, clipboard
        case cursorInVideo = "cursor_in_video"
        case swapCtrlCmd = "swap_ctrl_cmd"
        case fullscreen, vsync
        case showStats = "show_stats"
        case showToolbar = "show_toolbar"
        case edgePos = "edge_pos"
        case secondScreenText = "second_screen_text"
        case secondScreenInput = "second_screen_input"
    }

    init() {}

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        maxResolution = try c.decodeIfPresent(String.self, forKey: .maxResolution) ?? "Native"
        fps = try c.decodeIfPresent(Int.self, forKey: .fps) ?? 120
        quality = try c.decodeIfPresent(String.self, forKey: .quality) ?? "Ultra"
        customMbps = try c.decodeIfPresent(Int.self, forKey: .customMbps) ?? 80
        codec = try c.decodeIfPresent(String.self, forKey: .codec) ?? "Auto"
        chroma444 = try c.decodeIfPresent(Bool.self, forKey: .chroma444) ?? false
        videoTransport = try c.decodeIfPresent(String.self, forKey: .videoTransport) ?? "Auto"
        audio = try c.decodeIfPresent(Bool.self, forKey: .audio) ?? true
        clipboard = try c.decodeIfPresent(Bool.self, forKey: .clipboard) ?? true
        cursorInVideo = try c.decodeIfPresent(Bool.self, forKey: .cursorInVideo) ?? false
        swapCtrlCmd = try c.decodeIfPresent(Bool.self, forKey: .swapCtrlCmd) ?? true
        fullscreen = try c.decodeIfPresent(Bool.self, forKey: .fullscreen) ?? false
        vsync = try c.decodeIfPresent(Bool.self, forKey: .vsync) ?? false
        showStats = try c.decodeIfPresent(Bool.self, forKey: .showStats) ?? true
        showToolbar = try c.decodeIfPresent(Bool.self, forKey: .showToolbar) ?? true
        edgePos = try c.decodeIfPresent(Double.self, forKey: .edgePos) ?? 0.5
        secondScreenText = try c.decodeIfPresent(String.self, forKey: .secondScreenText) ?? "normal"
        secondScreenInput = try c.decodeIfPresent(Bool.self, forKey: .secondScreenInput) ?? false
    }

    var connectionSettings: UulanConnectionSettings {
        var s = UulanConnectionSettings()
        s.maxResolution = UulanResolution(rawValue: maxResolution) ?? .native
        s.fps = fps
        s.quality = UulanQuality(rawValue: quality) ?? .ultra
        s.customMbps = customMbps
        s.codec = UulanCodecPref(rawValue: codec) ?? .auto
        s.chroma444 = chroma444
        s.videoTransport = UulanVideoTransport(rawValue: videoTransport) ?? .auto
        s.audio = audio
        s.clipboard = clipboard
        s.cursorInVideo = cursorInVideo
        s.swapCtrlCmd = swapCtrlCmd
        return s
    }

    mutating func apply(_ s: UulanConnectionSettings) {
        maxResolution = s.maxResolution.rawValue
        fps = s.fps
        quality = s.quality.rawValue
        customMbps = s.customMbps
        codec = s.codec.rawValue
        chroma444 = s.chroma444
        videoTransport = s.videoTransport.rawValue
        audio = s.audio
        clipboard = s.clipboard
        cursorInVideo = s.cursorInVideo
        swapCtrlCmd = s.swapCtrlCmd
    }
}

struct DesktopHostConfig: Equatable, Codable {
    var enabled: Bool = false
    var password: String = ""
    var port: UInt16 = 47800
}

struct DesktopUiConfig: Equatable, Codable {
    var closeToTray: Bool = true
    var hideDuringSession: Bool = true
    var appearance: String = "System"

    enum CodingKeys: String, CodingKey {
        case closeToTray = "close_to_tray"
        case hideDuringSession = "hide_during_session"
        case appearance
    }

    init() {}

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        closeToTray = try c.decodeIfPresent(Bool.self, forKey: .closeToTray) ?? true
        hideDuringSession = try c.decodeIfPresent(Bool.self, forKey: .hideDuringSession) ?? true
        appearance = try c.decodeIfPresent(String.self, forKey: .appearance) ?? "System"
    }
}

struct UulanMobileConfig: Equatable, Codable {
    var settings: DesktopConfigSettings = DesktopConfigSettings()
    var hosts: [SavedHostEntry] = []
    var host: DesktopHostConfig = DesktopHostConfig()
    var ui: DesktopUiConfig = DesktopUiConfig()

    init() {}

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        settings = try c.decodeIfPresent(DesktopConfigSettings.self, forKey: .settings) ?? DesktopConfigSettings()
        hosts = try c.decodeIfPresent([SavedHostEntry].self, forKey: .hosts) ?? []
        host = try c.decodeIfPresent(DesktopHostConfig.self, forKey: .host) ?? DesktopHostConfig()
        ui = try c.decodeIfPresent(DesktopUiConfig.self, forKey: .ui) ?? DesktopUiConfig()
    }
}

// MARK: - Mobile FFI Bridge

enum MobileBridge {
    private static var initialized = false
    private static let lock = NSLock()

    static var downloadDirectoryURL: URL {
        let docs = FileManager.default.urls(for: .documentDirectory, in: .userDomainMask).first
            ?? FileManager.default.temporaryDirectory
        return docs.appendingPathComponent("Downloads", isDirectory: true)
    }

    static var dataDirectoryURL: URL {
        let support = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask).first
            ?? FileManager.default.temporaryDirectory
        return support.appendingPathComponent("uulan", isDirectory: true)
    }

    static func initialize() {
        lock.lock()
        defer { lock.unlock() }
        guard !initialized else { return }
        initialized = true

        try? FileManager.default.createDirectory(at: dataDirectoryURL, withIntermediateDirectories: true)
        try? FileManager.default.createDirectory(at: downloadDirectoryURL, withIntermediateDirectories: true)

        UulanViewerFFI.shared = makeViewerFFI()
        uulan_mobile_init(dataDirectoryURL.path, downloadDirectoryURL.path)
    }

    private static func takeString(_ p: UnsafeMutablePointer<CChar>?) -> String? {
        guard let p else { return nil }
        defer { uulan_free_string(p) }
        return String(cString: p)
    }

    private static func makeViewerFFI() -> UulanViewerFFI {
        var ffi = UulanViewerFFI(
            connect: { json in
                var err: UnsafeMutablePointer<CChar>?
                guard let h = uulan_net_connect(json, &err) else {
                    return .failure(ViewerError(takeString(err) ?? "连接失败"))
                }
                return .success(h)
            },
            info: { h in takeString(uulan_net_info(h)) },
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
                    takeString(uulan_clip_decode(buf.baseAddress, buf.count))
                }
            },
            offerViewerFiles: { viewerId, json in
                takeString(uulan_viewer_offer_files(viewerId, json))
            },
            clearViewerFiles: { viewerId in
                uulan_viewer_clear_files(viewerId)
            },
            connectViewerFileLink: { viewerId, host, port, token in
                var err: UnsafeMutablePointer<CChar>?
                guard uulan_viewer_file_connect(viewerId, host, port, token, &err) else {
                    return .failure(ViewerError(takeString(err) ?? "无法建立文件连接"))
                }
                return .success(())
            },
            closeViewerFileLink: { viewerId in
                uulan_viewer_file_close(viewerId)
            },
            fetchViewerClip: { viewerId, clip in
                takeString(uulan_files_fetch(viewerId, clip))
            },
            listViewerClip: { viewerId, clip in
                takeString(uulan_files_list_clip(viewerId, clip))
            }
        )
        ffi.offerViewerImage = { viewerId, png in
            png.withUnsafeBufferPointer { takeString(uulan_viewer_offer_image(viewerId, $0.baseAddress, $0.count)) }
        }
        ffi.superScreenPick = { h, index in
            takeString(uulan_net_super_screen_pick(h, UInt32(max(index, 0)))) ?? ""
        }
        ffi.superScreenCurrent = { h in Int(uulan_net_super_screen_current(h)) }
        ffi.leave = { h in takeString(uulan_net_leave(h)) }
        ffi.setInput = { h, on in uulan_net_set_input(h, on) }
        ffi.moveSecondScreen = { h, side in uulan_net_move_second_screen(h, side) }
        ffi.endSecondScreen = { h in uulan_net_end_second_screen(h) }
        return ffi
    }

    // MARK: - Config & Discovery

    static func loadConfig() -> UulanMobileConfig {
        initialize()
        guard let text = takeString(uulan_mobile_config_load()),
              let data = text.data(using: .utf8),
              let cfg = try? JSONDecoder().decode(UulanMobileConfig.self, from: data)
        else { return UulanMobileConfig() }
        return cfg
    }

    @discardableResult
    static func saveConfig(_ config: UulanMobileConfig) -> Bool {
        initialize()
        guard let data = try? JSONEncoder().encode(config),
              let json = String(data: data, encoding: .utf8)
        else { return false }
        return uulan_mobile_config_save(json)
    }

    static func discover(port: UInt16 = 47800, saved: [SavedHostEntry] = [], timeoutMs: UInt32 = 800) -> [DiscoveredHost] {
        initialize()
        let savedPairs = saved.map { ["addr": $0.addr, "port": Int($0.port)] as [String: Any] }
        let savedJson: String? = (try? JSONSerialization.data(withJSONObject: savedPairs)).flatMap { String(data: $0, encoding: .utf8) }
        let raw: String?
        if let savedJson {
            raw = savedJson.withCString { ptr in takeString(uulan_mobile_discover(port, ptr, timeoutMs)) }
        } else {
            raw = takeString(uulan_mobile_discover(port, nil, timeoutMs))
        }
        guard let raw, let data = raw.data(using: .utf8),
              let hosts = try? JSONDecoder().decode([DiscoveredHost].self, from: data)
        else { return [] }
        return hosts
    }

    /// 超级屏's sizes for a host with this OS, from the shared Rust list: index there and label; the
    /// first is this device's own screen.
    static func superScreens(hostOS: UInt8) -> [(index: Int, label: String)] {
        hostOS == P.osWindows ? windowsSuperScreens : macSuperScreens
    }
    private static let macSuperScreens = loadSuperScreens(P.osMac)
    private static let windowsSuperScreens = loadSuperScreens(P.osWindows)
    private static func loadSuperScreens(_ hostOS: UInt8) -> [(index: Int, label: String)] {
        guard let raw = takeString(uulan_mobile_super_screens(hostOS)),
              let arr = (try? JSONSerialization.jsonObject(with: Data(raw.utf8))) as? [[String: Any]]
        else { return [] }
        return arr.compactMap { s in
            guard let index = s["index"] as? Int, let label = s["label"] as? String else { return nil }
            return (index, label)
        }
    }

    // MARK: - 副屏

    /// What the choices are called (shared with the desktop apps: crates/core/src/second_screen.rs).
    static let secondScreenLabels: SecondScreenLabels = {
        initialize()
        return SecondScreenLabels(json: takeString(uulan_mobile_second_screen_labels()) ?? "{}")
    }()

    /// The params for being `host`'s second screen. `screen`: this screen's pixels the way it is held, and its scale.
    static func secondScreenParams(
        settings: UulanConnectionSettings, text: String, host: String, port: UInt16, password: String, hostOS: UInt8,
        screen: (width: Int, height: Int, scale: Int), deviceName: String
    ) -> ViewerParams? {
        var all = DesktopConfigSettings()
        all.apply(settings)
        all.secondScreenText = text
        guard let data = try? JSONEncoder().encode(all), let json = String(data: data, encoding: .utf8),
              let raw = takeString(uulan_mobile_second_screen_params(
                  json, password, hostOS, UInt32(screen.width), UInt32(screen.height), UInt32(screen.scale),
                  deviceName, hevcDecodeSupported()
              )),
              var obj = (try? JSONSerialization.jsonObject(with: Data(raw.utf8))) as? [String: Any]
        else { return nil }
        obj["host"] = host
        obj["port"] = Int(port)
        return ViewerParams(json: obj)
    }

    /// The OS of a host that was typed in and never connected to: asks it.
    static func hostOS(addr: String, port: UInt16) -> UInt8? {
        discover(saved: [SavedHostEntry(addr: addr, port: port)], timeoutMs: 700)
            .first { $0.addr == addr && $0.port == port }?.os
    }

    /// A hardware key (USB HID usage, `UIKey.keyCode`) -> PC Set-1 scancode (crates/core/src/keymap.rs).
    static func scancode(hidUsage: UInt16) -> UInt16? {
        let sc = uulan_key_from_hid(hidUsage)
        return sc == 0 ? nil : sc
    }

    /// A character typed on the soft keyboard -> (scancode, needs Shift), US layout.
    static func scancode(for ch: Character) -> (scancode: UInt16, shift: Bool)? {
        let scalars = ch == "\r\n" ? "\n".unicodeScalars : ch.unicodeScalars
        guard scalars.count == 1, let u = scalars.first else { return nil }
        var shift = false
        let sc = uulan_key_for_char(u.value, &shift)
        return sc == 0 ? nil : (sc, shift)
    }

    static func combos(hostOS: UInt8) -> [UulanRemoteCombo] {
        initialize()
        if let raw = takeString(uulan_mobile_combos(hostOS)),
           let arr = (try? JSONSerialization.jsonObject(with: Data(raw.utf8))) as? [[String: Any]] {
            let parsed = arr.compactMap { o -> UulanRemoteCombo? in
                guard let idx = (o["index"] as? NSNumber)?.intValue,
                      let label = o["label"] as? String,
                      let keys = o["keys"] as? String,
                      let scs = o["scancodes"] as? [NSNumber] else { return nil }
                return UulanRemoteCombo(id: idx, label: label, keys: keys, scancodes: scs.map(\.uint16Value))
            }
            if !parsed.isEmpty { return parsed }
        }
        return UulanRemoteCombos.combos(forHostOS: hostOS)
    }

    /// 检查更新（纯判断，不联网）：{"update": {...} | null} 或 {"error": "..."}。
    static func updateCheck(releasesJSON: String, current: String) -> String {
        takeString(uulan_mobile_update_check(releasesJSON, "ios", current)) ?? #"{"error":"检查更新失败"}"#
    }

    // MARK: - File Connection & Transfers

    static func bindViewer(viewerId: UInt64, sessionHandle: OpaquePointer?) {
        guard let sessionHandle else { return }
        uulan_viewer_bind_net(viewerId, sessionHandle)
    }

    static func listDirectory(viewerId: UInt64, path: String, hidden: Bool = false) -> RemoteDirectoryListing? {
        guard let raw = path.withCString({ takeString(uulan_files_list_dir(viewerId, $0, hidden)) }) else {
            return nil
        }
        return RemoteDirectoryListing.parse(json: raw)
    }

    static func downloadFiles(viewerId: UInt64, paths: [String]) -> Bool {
        guard !paths.isEmpty,
              let data = try? JSONSerialization.data(withJSONObject: paths),
              let json = String(data: data, encoding: .utf8)
        else { return false }
        return json.withCString { uulan_files_download(viewerId, $0) }
    }

    static func sendFiles(viewerId: UInt64, paths: [String]) -> Bool {
        guard !paths.isEmpty,
              let data = try? JSONSerialization.data(withJSONObject: paths),
              let json = String(data: data, encoding: .utf8)
        else { return false }
        return json.withCString { uulan_files_send(viewerId, $0) }
    }

    static func cancelSend(viewerId: UInt64) -> Bool {
        uulan_files_cancel_send(viewerId)
    }

    static func cancelRecv(viewerId: UInt64) -> Bool {
        uulan_files_cancel_recv(viewerId)
    }

    static func cancelAll(viewerId: UInt64) -> Bool {
        uulan_files_cancel_all(viewerId)
    }

    static func setPrivacyImage(_ data: Data?) -> String? {
        guard let data, !data.isEmpty else {
            return takeString(uulan_set_privacy_image(nil, 0))
        }
        return data.withUnsafeBytes { buf in
            takeString(uulan_set_privacy_image(buf.baseAddress?.assumingMemoryBound(to: UInt8.self), buf.count))
        }
    }

    static func hasPrivacyImage() -> Bool {
        uulan_has_privacy_image()
    }

    static func transferStatus(viewerId: UInt64) -> [TransferRowModel] {
        guard let json = takeString(uulan_files_transfer_status(viewerId)),
              let rows = TransferRowModel.parseArray(json: json)
        else { return [] }
        return rows
    }
}
