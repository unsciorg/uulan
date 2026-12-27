import AppKit
import Foundation
import ServiceManagement
import SystemConfiguration
import UulanAppleCore
import VideoToolbox

// C interface for the Rust `uulan` app (client/src/mac). The app owns NSApplication (GPUI);
// this library adds the host and the viewer windows to it. Strings are UTF-8 C strings; the
// ones returned here are malloc'd and freed with ls_free. Events go to a C callback as one JSON
// object each, from any thread.

public typealias LSEventCallback = @convention(c) (UnsafeMutableRawPointer?, UnsafePointer<CChar>?) -> Void

private func cString(_ s: String) -> UnsafeMutablePointer<CChar>? { strdup(s) }

private func emit(_ cb: LSEventCallback, _ ctx: UnsafeMutableRawPointer?, _ obj: [String: Any]) {
    guard let data = try? JSONSerialization.data(withJSONObject: obj) else { return }
    String(decoding: data, as: UTF8.self).withCString { cb(ctx, $0) }
}

private func onMain(_ f: @escaping () -> Void) {
    if Thread.isMainThread { f() } else { DispatchQueue.main.async(execute: f) }
}

@_cdecl("ls_free")
public func ls_free(_ p: UnsafeMutablePointer<CChar>?) { free(p) }

/// `selftest`: `uulan --selftest`, a second process next to the running app: it must not take
/// over host.log or touch the app's AWDL state (SelfTest.swift has its own log).
@_cdecl("ls_init")
public func ls_init(_ selftest: Bool) {
    setvbuf(stdout, nil, _IOLBF, 0)
    ViewerSession.onSessionStarted = { fd, host in
        guard let hold = AwdlGuard.shared.hold(fd: fd, label: "connection to \(host)") else { return nil }
        return { hold.release() }
    }
    guard !selftest else { return }
    redirectOutputIfDetached()
    AwdlGuard.shared.restoreLeftover()
}

/// Started as uulan.app (Finder, a login item, `open`), stdout / stderr lead nowhere: they
/// go to ~/Library/Logs/uulan/host.log instead (the previous run's kept as host.old.log).
/// Started from a terminal they stay where they are.
private func redirectOutputIfDetached() {
    guard isatty(STDERR_FILENO) == 0, Bundle.main.bundleURL.pathExtension == "app" else { return }
    let dir = FileManager.default.homeDirectoryForCurrentUser.appendingPathComponent("Library/Logs/uulan")
    try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
    let path = dir.appendingPathComponent("host.log").path
    _ = rename(path, dir.appendingPathComponent("host.old.log").path)
    let fd = open(path, O_WRONLY | O_CREAT | O_TRUNC | O_APPEND, 0o644)
    guard fd >= 0 else { return }
    dup2(fd, STDOUT_FILENO)
    dup2(fd, STDERR_FILENO)
    if fd > STDERR_FILENO { close(fd) }
}

@_cdecl("ls_computer_name")
public func ls_computer_name() -> UnsafeMutablePointer<CChar>? { cString(computerName()) }

/// "192.168.1.20 (en0)\n10.0.0.5 (en1)"
@_cdecl("ls_local_addresses")
public func ls_local_addresses() -> UnsafeMutablePointer<CChar>? { cString(localIPv4s().joined(separator: "\n")) }

/// Wired / Wi-Fi interfaces by BSD name: "en0=1\nen1=2" (1 wired, 2 Wi-Fi).
@_cdecl("ls_interface_kinds")
public func ls_interface_kinds() -> UnsafeMutablePointer<CChar>? {
    var lines: [String] = []
    if let all = SCNetworkInterfaceCopyAll() as? [SCNetworkInterface] {
        for i in all {
            guard let bsd = SCNetworkInterfaceGetBSDName(i) as String?, let type = SCNetworkInterfaceGetInterfaceType(i) else { continue }
            if CFEqual(type, kSCNetworkInterfaceTypeIEEE80211) { lines.append("\(bsd)=2") }
            else if CFEqual(type, kSCNetworkInterfaceTypeEthernet) { lines.append("\(bsd)=1") }
        }
    }
    return cString(lines.joined(separator: "\n"))
}

@_cdecl("ls_hevc_decode_supported")
public func ls_hevc_decode_supported() -> Bool { VTIsHardwareDecodeSupported(kCMVideoCodecType_HEVC) }

@_cdecl("ls_hevc_444_supported")
public func ls_hevc_444_supported() -> Bool { hevc444Supported() }

@_cdecl("ls_monitors_json")
public func ls_monitors_json() -> UnsafeMutablePointer<CChar>? {
    let read = { () -> String in MacDisplayPlacement.monitorsJSON() }
    return cString(Thread.isMainThread ? read() : DispatchQueue.main.sync(execute: read))
}

enum MacDisplayPlacement {
    static func displayID(of screen: NSScreen) -> CGDirectDisplayID {
        (screen.deviceDescription[NSDeviceDescriptionKey("NSScreenNumber")] as? NSNumber)
            .map { CGDirectDisplayID($0.uint32Value) } ?? 0
    }

    static func monitorID(for displayID: CGDirectDisplayID) -> String {
        let v = CGDisplayVendorNumber(displayID)
        let m = CGDisplayModelNumber(displayID)
        let ser = CGDisplaySerialNumber(displayID)
        return ser != 0
            ? String(format: "%08x-%08x-%08x", v, m, ser)
            : String(format: "%08x-%08x-%08x", v, m, displayID)
    }

    private static func primaryHeight() -> CGFloat {
        NSScreen.screens.first?.frame.height ?? CGDisplayBounds(CGMainDisplayID()).height
    }

    static func toTopDownRect(_ r: NSRect, primaryH: CGFloat) -> [Int] {
        [
            Int(r.minX.rounded()),
            Int((primaryH - r.maxY).rounded()),
            Int(r.maxX.rounded()),
            Int((primaryH - r.minY).rounded()),
        ]
    }

    static func fromTopDownRect(_ arr: [Int], primaryH: CGFloat) -> NSRect? {
        guard arr.count == 4 else { return nil }
        let (l, t, r, b) = (arr[0], arr[1], arr[2], arr[3])
        guard r > l, b > t else { return nil }
        return NSRect(x: CGFloat(l), y: primaryH - CGFloat(b), width: CGFloat(r - l), height: CGFloat(b - t))
    }

    static func monitorsJSON() -> String {
        let screens = NSScreen.screens
        let primaryH = primaryHeight()
        let mainID = CGMainDisplayID()
        let list: [[String: Any]] = screens.enumerated().map { idx, s in
            let did = displayID(of: s)
            let sc = ViewerSession.screenInfo(for: did)
            var d: [String: Any] = [
                "id": monitorID(for: did),
                "display_id": Int(did),
                "rect": toTopDownRect(s.frame, primaryH: primaryH),
                "work": toTopDownRect(s.visibleFrame, primaryH: primaryH),
                "primary": (did != 0 && did == mainID) || (mainID == 0 && idx == 0),
            ]
            if let sc {
                d["screen_w"] = sc.width
                d["screen_h"] = sc.height
                d["screen_scale"] = max(100, sc.scale)
                // Beside the camera, where a fullscreen window doesn't go.
                d["screen_top"] = Int((s.safeAreaInsets.top * CGFloat(sc.scale) / 100).rounded())
            }
            return d
        }
        guard let data = try? JSONSerialization.data(withJSONObject: list) else { return "[]" }
        return String(decoding: data, as: UTF8.self)
    }

    static func capture(window: NSWindow, normalFrame: NSRect, zoomed: Bool, fallbackScreen: NSScreen?) -> [String: Any]? {
        let screens = NSScreen.screens
        let scr = window.screen ?? fallbackScreen ?? screens.first
        guard let scr else { return nil }
        let did = displayID(of: scr)
        let primaryH = primaryHeight()
        return [
            "monitor": monitorID(for: did),
            "monitor_rect": toTopDownRect(scr.frame, primaryH: primaryH),
            "work": toTopDownRect(scr.visibleFrame, primaryH: primaryH),
            "rect": toTopDownRect(normalFrame, primaryH: primaryH),
            "maximized": zoomed,
        ]
    }

    static func parsePlacement(_ obj: [String: Any]?) -> ViewerController.WindowPlacement? {
        guard let obj else { return nil }
        let did = (obj["display_id"] as? NSNumber).map { CGDirectDisplayID($0.uint32Value) }
        let rectArr = (obj["rect"] as? [NSNumber])?.map(\.intValue)
        let rect = rectArr.flatMap { fromTopDownRect($0, primaryH: primaryHeight()) }
        let zoomed = (obj["maximized"] as? Bool) ?? false
        return ViewerController.WindowPlacement(displayID: did, rect: rect, zoomed: zoomed)
    }
}

// MARK: permissions

/// Bit 0: Screen Recording, bit 1: Accessibility.
@_cdecl("ls_permissions")
public func ls_permissions() -> UInt32 {
    (HostPermissions.screenRecording ? 1 : 0) | (HostPermissions.accessibility ? 2 : 0)
}

/// `uulan --host`: the main thread waits here until the process ends. In an NSApplication, like the
/// app's: without one, changes of the displays don't reach this process (macOS 27: it goes on seeing
/// the arrangement it knew, and the privacy screen's windows don't follow).
@_cdecl("ls_run_main_loop")
public func ls_run_main_loop() {
    // (Over SSH with nobody signed in there is no window server, which AppKit insists on.)
    guard CGSessionCopyCurrentDictionary() != nil else { return CFRunLoopRun() }
    let app = NSApplication.shared
    app.setActivationPolicy(.accessory)
    app.run()
}

@_cdecl("ls_request_permissions")
public func ls_request_permissions() { onMain { HostPermissions.request() } }

/// 0 Screen Recording, 1 Accessibility.
@_cdecl("ls_open_permission_settings")
public func ls_open_permission_settings(_ kind: Int32) { onMain { HostPermissions.openSettings(kind) } }

// MARK: 开机启动

/// The app itself as a login item. Not a launch agent (v1.0.0): registering one starts a second
/// uulan on the spot, and turning it off kills the uulan it started at login.
private var loginItem: SMAppService { .mainApp }

/// 开机启动: 1 on, 0 off, 2 turned off in System Settings (needs the user there), -1 not offered
/// (not an app bundle).
@_cdecl("ls_autostart")
public func ls_autostart() -> Int32 {
    guard Bundle.main.bundlePath.hasSuffix(".app") else { return -1 }
    switch loginItem.status {
    case .enabled: return 1
    case .requiresApproval: return 2
    // notFound: never turned on on this Mac.
    case .notRegistered, .notFound: return 0
    @unknown default: return 0
    }
}

/// Turns 开机启动 on or off. NULL when done, else what to tell the user (free with ls_free).
@_cdecl("ls_set_autostart")
public func ls_set_autostart(_ on: Bool) -> UnsafeMutablePointer<CChar>? {
    let item = loginItem
    let registered = item.status == .enabled || item.status == .requiresApproval
    do {
        if on {
            if item.status != .enabled { try item.register() }
        } else if registered {
            try item.unregister()
        }
    } catch {
        if !(on && item.status == .requiresApproval) {
            log("autostart: \(on ? "register" : "unregister") failed: \(error)")
            return cString("开机启动没有改成：\(error.localizedDescription)")
        }
    }
    if on && item.status == .requiresApproval {
        SMAppService.openSystemSettingsLoginItems()
        return cString("请在「系统设置 › 通用 › 登录项与扩展」里打开 uulan，开机启动才会生效")
    }
    return nil
}

/// Whether macOS started the app as a login item: the Apple event that opened it says so. Only
/// while the app finishes launching, on the main thread.
@_cdecl("ls_started_at_login")
public func ls_started_at_login() -> Bool {
    guard let e = NSAppleEventManager.shared().currentAppleEvent, e.eventID == AEEventID(kAEOpenApplication) else { return false }
    return e.paramDescriptor(forKeyword: AEKeyword(keyAEPropData))?.enumCodeValue == OSType(keyAELaunchedAsLogInItem)
}

// MARK: viewer

/// One viewer window per handle, from "connecting" to closed. Main thread only after init.
private final class ViewerSlot {
    let cb: LSEventCallback
    let ctx: UnsafeMutableRawPointer?
    var controller: ViewerController?
    var cancelled = false
    var finished = false

    init(cb: LSEventCallback, ctx: UnsafeMutableRawPointer?) {
        self.cb = cb
        self.ctx = ctx
    }

    /// Emits a non-terminal event; suppressed once `finish()` has freed Rust's ctx.
    func emitEvent(_ obj: [String: Any]) {
        guard !finished else { return }
        emit(cb, ctx, obj)
    }

    /// The last event for this handle; ctx may be freed once it returns.
    func finish(_ error: String?, fullscreen: Bool? = nil, windowPlace: [String: Any]? = nil) {
        guard !finished else { return }
        finished = true
        var o: [String: Any] = ["event": "closed", "error": error ?? NSNull()]
        if let fullscreen { o["fullscreen"] = fullscreen }
        if let windowPlace { o["window_place"] = windowPlace }
        emit(cb, ctx, o)
    }
}

private var viewerSlots: [UInt64: ViewerSlot] = [:]   // main thread only
private var nextViewer: UInt64 = 1
private let viewerIdLock = NSLock()

private func infoEventPayload(_ event: String, _ i: ViewerInfo) -> [String: Any] {
    [
        "event": event,
        "host_name": i.hostName,
        "host_id": i.hostId,
        "host_os": Int(i.hostOS),
        "caps": Int(i.caps),
        "display_id": Int(i.displayId),
        "displays": i.displays.map { ["id": Int($0.id), "name": $0.name, "width": $0.width, "height": $0.height, "main": $0.main] },
        "width": i.width,
        "height": i.height,
        "fps": i.fps,
        "kbps": i.kbps,
        "hevc": i.hevc,
        "chroma_444": i.chroma444,
        "video_transport": i.videoTransport,
        "video_tcp": i.videoTcp,
        "regions": i.regions,
        "token": Int(i.token),
        "peer_ip": i.peerIP,
        "file_clip_bidir": i.fileClipBidir,
        "file_browse": i.fileBrowse,
    ]
}

private func resolveViewer(_ id: UInt64) -> ViewerController? {
    if id != 0 { return viewerSlots[id]?.controller }
    let all = viewerSlots.values.compactMap { $0.controller }
    if let v = all.first(where: { $0.window.isKeyWindow }) ?? all.first(where: { $0.window.isMainWindow }) {
        return v
    }
    if let w = NSApp.orderedWindows.first(where: { win in all.contains { $0.window === win } }) {
        return all.first { $0.window === w }
    }
    return all.first
}

/// Connects (in the background) and opens a viewer window. Params JSON: host, port, password,
/// width, height, fps, kbps, hevc, audio, clipboard, display_id, cursor_in_video, keys,
/// show_stats, fullscreen, show_toolbar, edge_side, edge_pos; for a second screen (副屏) also
/// second_screen (this device's name) and screen_input. Events: second_screen, connected, reconnected,
/// reconnect_failed, cmd, edge_pos, window_state, privacy, files, file_cancel, paste_files,
/// host_copied, then exactly one closed. Any thread.
@_cdecl("ls_viewer_open")
public func ls_viewer_open(_ json: UnsafePointer<CChar>, _ cb: LSEventCallback, _ ctx: UnsafeMutableRawPointer?) -> UInt64 {
    viewerIdLock.lock()
    let id = nextViewer
    nextViewer += 1
    viewerIdLock.unlock()

    let text = String(cString: json)
    let slot = ViewerSlot(cb: cb, ctx: ctx)
    guard let obj = (try? JSONSerialization.jsonObject(with: Data(text.utf8))) as? [String: Any],
          let p = ViewerParams(json: obj)
    else {
        slot.finish("参数错误")
        return id
    }
    func bool(_ k: String, _ d: Bool) -> Bool { (obj[k] as? NSNumber)?.boolValue ?? d }
    let keys = (obj["keys"] as? [NSNumber]).flatMap { UulanKeyMap($0.map(\.intValue)) } ?? .direct
    let stats = bool("show_stats", false)
    let fullscreen = bool("fullscreen", false)
    let showToolbar = bool("show_toolbar", true)
    let edge = (obj["edge_side"] as? String).flatMap(ViewerEdge.init(rawValue:)) ?? .top
    let edgePos = CGFloat((obj["edge_pos"] as? NSNumber)?.doubleValue ?? 0.5)
    let placeObj = obj["window_place"] as? [String: Any]

    onMain { viewerSlots[id] = slot }
    DispatchQueue.global(qos: .userInitiated).async {
        let session: ViewerSession
        do {
            session = try ViewerSession.connect(p)
        } catch {
            log("viewer: connect \(p.host):\(p.port) failed: \(error)")
            onMain {
                viewerSlots[id] = nil
                slot.finish("\(error)")
            }
            return
        }
        onMain {
            if slot.cancelled {
                session.close()
                viewerSlots[id] = nil
                slot.finish(nil)
                return
            }
            let i = session.info
            let c = ViewerController(session: session, keys: keys, showStats: stats, fullscreen: fullscreen,
                                     showToolbar: showToolbar, edge: edge, edgePos: edgePos,
                                     placement: MacDisplayPlacement.parsePlacement(placeObj),
                                     screenInput: bool("screen_input", false))
            // Register controller BEFORE emitting "connected" so immediate ls_viewer_set_ui finds it.
            slot.controller = c
            c.viewerId = id
            c.onCommand = { cmdId in
                slot.emitEvent(["event": "cmd", "id": Int(cmdId)])
            }
            c.onEdgePos = { edge, pos in
                slot.emitEvent(["event": "edge_pos", "side": edge.rawValue, "pos": Double(pos)])
            }
            c.onWindowState = { fs, next, game in
                slot.emitEvent(["event": "window_state", "fullscreen": fs, "next_fullscreen": next, "game": game])
            }
            c.onReconnected = { newInfo in
                slot.emitEvent(infoEventPayload("reconnected", newInfo))
            }
            c.onReconnectFailed = { err, restored, restoredInfo in
                var payload: [String: Any] = ["event": "reconnect_failed", "error": err, "restored": restored]
                if let restoredInfo {
                    payload["info"] = infoEventPayload("reconnected", restoredInfo)
                }
                slot.emitEvent(payload)
            }
            c.onChromaChanged = { enabled in
                slot.emitEvent(["event": "chroma", "chroma_444": enabled])
            }
            c.onSecondScreen = { side in
                slot.emitEvent(["event": "second_screen", "side": Int(side)])
            }
            c.onPrivacy = { state, note in
                slot.emitEvent(["event": "privacy", "state": Int(state), "note": note])
            }
            c.onFiles = { paths in
                slot.emitEvent(["event": "files", "paths": paths])
            }
            c.onPrivacyImage = { path in
                slot.emitEvent(["event": "privacy_image", "path": path])
            }
            c.onFileCancel = { dir in
                slot.emitEvent(["event": "file_cancel", "dir": dir])
            }
            c.onPasteFiles = { paths, key in
                slot.emitEvent(["event": "paste_files", "paths": paths, "key": key])
            }
            c.onHostCopied = { clip in
                slot.emitEvent(["event": "host_copied", "clip": clip])
            }
            c.onHostText = {
                slot.emitEvent(["event": "host_text"])
            }
            c.onEnsureFileLink = {
                slot.emitEvent(["event": "ensure_file_link"])
            }
            c.onClosed = { [weak c] reason in
                viewerSlots[id] = nil
                slot.finish(reason, fullscreen: c?.prefersFullscreen, windowPlace: c?.closedWindowPlace)
                slot.controller = nil
            }
            slot.emitEvent(infoEventPayload("connected", i))
            c.show()
        }
    }
    return id
}

/// Pushes session_ui::ui_json(&st) to the open viewer window (menus, toolbar, panel, toggles).
@_cdecl("ls_viewer_set_ui")
public func ls_viewer_set_ui(_ id: UInt64, _ ui_json: UnsafePointer<CChar>) {
    let text = String(cString: ui_json)
    onMain {
        resolveViewer(id)?.applyUI(json: text)
    }
}

/// Reconnects an open viewer window in place with new stream params (rolling back on failure).
@_cdecl("ls_viewer_reconnect")
public func ls_viewer_reconnect(_ id: UInt64, _ params_json: UnsafePointer<CChar>) {
    let text = String(cString: params_json)
    onMain {
        guard let v = resolveViewer(id),
              let obj = (try? JSONSerialization.jsonObject(with: Data(text.utf8))) as? [String: Any],
              let p = ViewerParams(json: obj)
        else { return }
        v.reconnect(to: p)
    }
}

/// Shows a centered click-through translucent toast inside the viewer window.
@_cdecl("ls_viewer_toast")
public func ls_viewer_toast(_ id: UInt64, _ text: UnsafePointer<CChar>) {
    let s = String(cString: text)
    onMain {
        resolveViewer(id)?.showToast(s)
    }
}

/// The transfer bar's rows (files::Transfers::to_json): the file batches under way.
@_cdecl("ls_viewer_transfers")
public func ls_viewer_transfers(_ id: UInt64, _ rows_json: UnsafePointer<CChar>) {
    let s = String(cString: rows_json)
    onMain {
        resolveViewer(id)?.setTransfers(json: s)
    }
}

/// Files copied on the host (clip JSON as in UULAN_EV_CLIPBOARD_FILES), with the file connection
/// ready to fetch them: offered on this Mac's pasteboard.
@_cdecl("ls_viewer_offer_files")
public func ls_viewer_offer_files(_ id: UInt64, _ clip_json: UnsafePointer<CChar>) {
    let s = String(cString: clip_json)
    onMain {
        guard id != 0 else { return }
        resolveViewer(id)?.offerFiles(json: s)
    }
}

/// The host's copied files can no longer be pasted here: off the pasteboard, if still on it.
@_cdecl("ls_viewer_withdraw_files")
public func ls_viewer_withdraw_files(_ id: UInt64) {
    onMain {
        guard id != 0 else { return }
        resolveViewer(id)?.withdrawFiles()
    }
}

/// Sends a JSON array of Set-1 scancodes (press in order, release in reverse), bypassing the key map.
@_cdecl("ls_viewer_send_combo")
public func ls_viewer_send_combo(_ id: UInt64, _ scancodes_json: UnsafePointer<CChar>) {
    let text = String(cString: scancodes_json)
    onMain {
        guard let v = resolveViewer(id),
              let arr = (try? JSONSerialization.jsonObject(with: Data(text.utf8))) as? [NSNumber]
        else { return }
        v.sendCombo(arr.map { $0.uint16Value })
    }
}

/// Ends the session and closes its window (or cancels the connection attempt).
@_cdecl("ls_viewer_close")
public func ls_viewer_close(_ id: UInt64) {
    onMain {
        guard let slot = viewerSlots[id] else { return }
        if let c = slot.controller { c.close() } else { slot.cancelled = true }
    }
}

/// The viewer window the app menu's 远程 commands act on: the key one, else the main one, else
/// the frontmost (0: none open). Any thread.
@_cdecl("ls_viewer_active")
public func ls_viewer_active() -> UInt64 {
    let read = { resolveViewer(0)?.viewerId ?? 0 }
    return Thread.isMainThread ? read() : DispatchQueue.main.sync(execute: read)
}

/// Sends a viewer command for the given id, or for the frontmost viewer when id is 0.
@_cdecl("ls_viewer_command")
public func ls_viewer_command(_ id: UInt64, _ cmd: UnsafePointer<CChar>) {
    let c = String(cString: cmd)
    onMain {
        guard let v = resolveViewer(id) else { return }
        switch c {
        case "fullscreen": v.toggleFullScreen()
        case "minimize": v.minimize()
        case "refresh": v.refresh()
        case "close": v.close()
        case "menu_full": v.openFullMenu()
        case "game_on": v.setGameMode(true)
        case "game_off": v.setGameMode(false)
        case "game": v.setGameMode(!v.gameMode)
        case "clipboard_on": v.setClipboardEnabled(true)
        case "clipboard_off": v.setClipboardEnabled(false)
        case "stats_on": v.showStats = true
        case "stats_off": v.showStats = false
        case "stats": v.showStats.toggle()
        case "toolbar_on": v.showToolbar = true
        case "toolbar_off": v.showToolbar = false
        case "toolbar": v.showToolbar.toggle()
        case "privacy_on": v.session.privacy(P.privacyModeCover)
        case "privacy_off": v.session.privacy(P.privacyModeOff)
        case "privacy_dark": v.session.privacy(P.privacyModeDisplaysOff)
        case _ where c.hasPrefix("super_screen "): // "super_screen 3440 1440 100"
            let n = c.split(separator: " ").dropFirst().compactMap { UInt16($0) }
            if n.count == 3 { v.session.superScreen(n[0], n[1], scale: n[2]) }
        case "input_on": v.setScreenInput(true)
        case "input_off": v.setScreenInput(false)
        case _ where c.hasPrefix("place "): // "place 1" (second_screen::Side::code)
            if let side = UInt8(c.dropFirst(6)) { v.moveSecondScreen(side) }
        case "sync_privacy_image": v.session.syncPrivacyImage()
        case "pick_privacy_image": v.pickPrivacyImage()
        case "file_pull": v.session.filePull()
        case "pick_files": v.pickFiles()
        case "browse_files": v.browseFiles()
        default: log("viewer: unknown command \(c)")
        }
    }
}
