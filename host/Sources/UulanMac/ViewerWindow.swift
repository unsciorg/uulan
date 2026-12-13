import AppKit
import CUulan
import AVFoundation
import CoreGraphics
import QuartzCore
import UniformTypeIdentifiers
import UulanAppleCore

/// Mac keyboard -> PC Set-1 scancodes (the inverse of KeyMap, which the host side uses).
enum ViewerKeys {
    static let toScancode: [UInt16: UInt16] = {
        var m: [UInt16: UInt16] = [:]
        for (sc, kc) in KeyMap.table where m[kc] == nil || sc < m[kc]! { m[kc] = sc }
        // Keys the PC side has twice: what the key on a Mac keyboard means.
        m[0x69] = 0xE037   // F13 sits where Print Screen is
        m[0x6B] = 0x46     // F14 -> Scroll Lock
        m[0x71] = 0xE11D   // F15 -> Pause
        m[0x72] = 0xE052   // Help -> Insert
        m[0x47] = 0x45     // keypad Clear -> Num Lock
        return m
    }()

    /// Device-dependent modifier bits (NX_DEVICE*KEYMASK) by keycode: tells press from release
    /// in flagsChanged.
    static let modifierBits: [UInt16: UInt] = [
        0x3B: 0x0001,   // left control
        0x38: 0x0002,   // left shift
        0x3C: 0x0004,   // right shift
        0x37: 0x0008,   // left command
        0x36: 0x0010,   // right command
        0x3A: 0x0020,   // left option
        0x3D: 0x0040,   // right option
        0x3E: 0x2000,   // right control
    ]

    /// Command <-> Control, so Cmd+C on this Mac is Ctrl+C on a Windows host.
    static func swapCmdCtrl(_ sc: UInt16) -> UInt16 {
        UulanScancode.swapCmdCtrl(sc)
    }
}

/// The video area: hosts the display layer, fullscreen edge chrome, click-through toast,
/// and maps mouse positions to 0..65535 over the picture.
final class ViewerView: NSView {
    weak var controller: ViewerController?
    let videoLayer: AVSampleBufferDisplayLayer
    let statsLayer = CATextLayer()
    let edgeChrome = EdgeChromeView(frame: .zero)
    let toastView = ToastView(frame: .zero)
    let transferBar = TransferBarView(frame: .zero)
    var streamSize = CGSize(width: 16, height: 9) {
        didSet { window?.invalidateCursorRects(for: self) }
    }
    var cursor: NSCursor = .arrow {
        didSet { window?.invalidateCursorRects(for: self) }
    }
    var suppressCursorRects = false {
        didSet { window?.invalidateCursorRects(for: self) }
    }
    private var tracking: NSTrackingArea?

    init(videoLayer: AVSampleBufferDisplayLayer) {
        self.videoLayer = videoLayer
        super.init(frame: .zero)
        wantsLayer = true
        layer?.backgroundColor = CGColor(gray: 0, alpha: 1)
        layer?.addSublayer(videoLayer)

        statsLayer.fontSize = 12
        statsLayer.font = NSFont.monospacedDigitSystemFont(ofSize: 12, weight: .medium)
        statsLayer.foregroundColor = CGColor(gray: 1, alpha: 1)
        statsLayer.backgroundColor = CGColor(gray: 0, alpha: 0.55)
        statsLayer.cornerRadius = 4
        statsLayer.isHidden = true
        layer?.addSublayer(statsLayer)

        edgeChrome.isHidden = true
        addSubview(edgeChrome)
        addSubview(toastView)
        addSubview(transferBar)
        registerForDraggedTypes([.fileURL])
    }

    required init?(coder: NSCoder) { fatalError() }

    // MARK: files dropped from Finder go to the other computer

    private func droppedPaths(_ info: NSDraggingInfo) -> [String] {
        let urls = info.draggingPasteboard.readObjects(forClasses: [NSURL.self],
                                                       options: [.urlReadingFileURLsOnly: true]) as? [URL]
        return (urls ?? []).map(\.path)
    }

    override func draggingEntered(_ info: NSDraggingInfo) -> NSDragOperation {
        guard !droppedPaths(info).isEmpty else { return [] }
        controller?.showToast("松开鼠标，把文件发送到对方电脑")
        return .copy
    }

    override func draggingUpdated(_ info: NSDraggingInfo) -> NSDragOperation {
        droppedPaths(info).isEmpty ? [] : .copy
    }

    override func performDragOperation(_ info: NSDraggingInfo) -> Bool {
        let paths = droppedPaths(info)
        guard !paths.isEmpty else { return false }
        controller?.filesChosen(paths)
        return true
    }

    override var acceptsFirstResponder: Bool { true }
    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }
    override func menu(for event: NSEvent) -> NSMenu? { nil }

    override func layout() {
        super.layout()
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        videoLayer.frame = bounds
        statsLayer.contentsScale = window?.backingScaleFactor ?? 2
        statsLayer.frame = CGRect(x: 8, y: bounds.height - 28, width: min(max(bounds.width - 16, 0), 640), height: 20)
        CATransaction.commit()
        edgeChrome.layoutInSuperview()
        toastView.layoutInSuperview()
        transferBar.layoutInSuperview()
    }

    /// Where the picture is drawn (aspect fit).
    var videoRect: CGRect {
        let b = bounds, s = streamSize
        guard s.width > 0, s.height > 0, b.width > 0, b.height > 0 else { return b }
        let k = min(b.width / s.width, b.height / s.height)
        let w = s.width * k, h = s.height * k
        return CGRect(x: b.minX + (b.width - w) / 2, y: b.minY + (b.height - h) / 2, width: w, height: h)
    }

    /// Event position -> 0..65535 over the stream, top-left origin.
    func remotePoint(_ e: NSEvent) -> (UInt16, UInt16) {
        let p = convert(e.locationInWindow, from: nil)
        let r = videoRect
        let fx = max(0, min(1, (p.x - r.minX) / max(r.width, 1)))
        let fy = max(0, min(1, (r.maxY - p.y) / max(r.height, 1)))
        return (UInt16(fx * 65535), UInt16(fy * 65535))
    }

    override func updateTrackingAreas() {
        if let t = tracking { removeTrackingArea(t) }
        let t = NSTrackingArea(rect: .zero, options: [.mouseMoved, .activeInKeyWindow, .inVisibleRect], owner: self, userInfo: nil)
        addTrackingArea(t)
        tracking = t
        super.updateTrackingAreas()
    }

    override func resetCursorRects() {
        guard !suppressCursorRects else { return }
        addCursorRect(videoRect, cursor: cursor)
    }

    override func mouseMoved(with e: NSEvent) { controller?.mouseMoved(e) }
    override func mouseDragged(with e: NSEvent) { controller?.mouseMoved(e) }
    override func rightMouseDragged(with e: NSEvent) { controller?.mouseMoved(e) }
    override func otherMouseDragged(with e: NSEvent) { controller?.mouseMoved(e) }
    override func mouseDown(with e: NSEvent) {
        controller?.mouseButton(e, 0, down: true)
    }
    override func mouseUp(with e: NSEvent) { controller?.mouseButton(e, 0, down: false) }
    override func rightMouseDown(with e: NSEvent) {
        controller?.mouseButton(e, 1, down: true)
    }
    override func rightMouseUp(with e: NSEvent) { controller?.mouseButton(e, 1, down: false) }
    override func otherMouseDown(with e: NSEvent) {
        controller?.mouseButton(e, UInt8(clamping: e.buttonNumber), down: true)
    }
    override func otherMouseUp(with e: NSEvent) { controller?.mouseButton(e, UInt8(clamping: e.buttonNumber), down: false) }
    override func scrollWheel(with e: NSEvent) { controller?.scroll(e) }
}

/// One viewer window: a session to a remote host, its video, sound, cursor, keyboard, clipboard,
/// native titlebar toolbar, fullscreen edge chrome, game mode, and in-place reconnect.
final class ViewerController: NSObject, NSWindowDelegate, NSMenuDelegate {
    private(set) var session: ViewerSession
    private let reconnectCoordinator: ViewerReconnectCoordinator

    let window: NSWindow
    private let view: ViewerView
    private let renderer: VideoRenderer
    private let toolbarController = ViewerToolbarController()
    private var audio: AudioPlayer?
    private var clipboard: ClipboardSync?
    /// Files copied on the host, on this Mac's pasteboard until something else is copied.
    private var hostFiles: RemoteClipFilesOffer?
    private var hostFilesChange = -1
    /// Staged paths cached per clip id so a second paste of the same clip avoids re-transfer.
    private var fetchedClipCache: [UInt32: [String]] = [:]
    /// Monotonic generation for host clipboard offers on the main thread; discards stale async offers.
    private var hostClipGen: UInt64 = 0
    private var announcedLocalFiles = false
    private let clipQueue = DispatchQueue(label: "uulan.viewer.clipboard", qos: .userInitiated)
    /// Keys whose down went to a paste here rather than to the host (legacy fallback only): their repeats and up too.
    private var swallowed = Set<UInt16>()

    private var uiModel = ViewerUIModel()
    private var shapes: [UInt32: (hotX: Int, hotY: Int, image: CGImage)] = [:]
    private var cursorId: UInt32?
    private var pressed = Set<UInt16>()
    private var monitor: Any?
    /// The keys macOS keeps for itself (⌘Tab, ⌃←/→, Mission Control...) never reach the window:
    /// while the viewer has the focus this event tap takes every key first and sends it to the
    /// host instead.
    private var keyTap: CFMachPort?
    private var keyTapSource: CFRunLoopSource?
    /// Told once per run of the app, not with every session.
    private static var keyTapWarned = false
    private var systemKeysOff = false
    private var appObservers: [NSObjectProtocol] = []
    private var workspaceObserver: NSObjectProtocol?
    private var viewportWork: DispatchWorkItem?
    private var lastViewport = (0, 0)
    private var statsTimer: Timer?
    private var lastStats = (time: UInt64(0), bytes: 0, frames: 0)
    private var lastStatsText = ""
    private var visible = true
    private var closed = false
    private var scrollAcc = (x: 0.0, y: 0.0)

    private(set) var isFullscreen = false
    private(set) var gameMode = false
    private var pendingMinimize = false
    private var mouseLocked = false
    private var cursorHidden = false
    private var ignoreNextWarpDelta = false
    private var menuOpen = false
    private var activeMenu: NSMenu?

    var swapCmdCtrl: Bool {
        didSet { if swapCmdCtrl != oldValue { releaseKeys() } }
    }
    var showStats = false {
        didSet { updateStatsDisplay() }
    }
    var showToolbar = true {
        didSet { updateChromeVisibility(); updateStatsDisplay() }
    }
    var edgePos: CGFloat = 0.5

    /// Called once, after the window closed: nil when the user closed it, else why it ended.
    var onClosed: ((String?) -> Void)?
    var onCommand: ((UInt32) -> Void)?
    var onEdgePos: ((CGFloat) -> Void)?
    var onWindowState: ((Bool, Bool) -> Void)?
    var onReconnected: ((ViewerInfo) -> Void)?
    var onReconnectFailed: ((String, Bool, ViewerInfo?) -> Void)?
    var onChromaChanged: ((Bool) -> Void)?
    /// The host's privacy screen state changed (P.privacy*), with what to tell the user.
    var onPrivacy: ((UInt8, String) -> Void)?
    /// Files / folders to send (dropped on the window or picked in the panel).
    var onFiles: (([String]) -> Void)?
    /// Picture picked for the host's privacy screen.
    var onPrivacyImage: ((String) -> Void)?
    /// 取消 on a row of the transfer bar ("send" / "recv").
    var onFileCancel: ((String) -> Void)?
    /// The host's paste key while files copied here are on the pasteboard: the paths and the
    /// pasteboard's change count (the same copy pasted again is pasted from what was sent).
    var onPasteFiles: (([String], Int) -> Void)?
    /// Files were copied on the host (the clip object of UULAN_EV_CLIPBOARD_FILES).
    var onHostCopied: (([String: Any]) -> Void)?
    /// Plain text arrived from the host (cancels any pending FileJob::Offer in MacSession).
    var onHostText: (() -> Void)?
    /// Ensures the viewer's file connection is open so the host can list/fetch local clipboard files.
    var onEnsureFileLink: (() -> Void)?
    /// The Rust session's handle for this window (uulan_files_fetch takes it).
    var viewerId: UInt64 = 0
    /// The host folder 从对方下载… showed last ("" its top level).
    private var browsePath = ""

    private var closeReason: String?
    private var lastAutoReconnectUs: UInt64 = 0
    private let startFullscreen: Bool
    private let targetDisplayID: CGDirectDisplayID?
    private let restoredFrame: NSRect?
    private let startZoomed: Bool
    private var lastNormalFrame: NSRect?
    var closedWindowPlace: [String: Any]?

    private static let invisibleCursor: NSCursor = {
        let img = NSImage(size: NSSize(width: 1, height: 1), flipped: false) { _ in true }
        return NSCursor(image: img, hotSpot: .zero)
    }()

    struct WindowPlacement {
        let displayID: CGDirectDisplayID?
        let rect: NSRect?
        let zoomed: Bool
    }

    init(session: ViewerSession, swapPref: Bool = true, showStats: Bool = false, fullscreen: Bool = false,
         showToolbar: Bool = true, edgePos: CGFloat = 0.5, placement: WindowPlacement? = nil) {
        self.session = session
        self.reconnectCoordinator = ViewerReconnectCoordinator(initialParams: session.params)
        let info = session.info
        // Cmd+C should mean Ctrl+C on Windows; a Mac host takes Command as it is.
        self.swapCmdCtrl = swapPref && info.hostOS == P.osWindows
        self.startFullscreen = fullscreen
        self.showToolbar = showToolbar
        self.edgePos = max(0.0, min(1.0, edgePos))
        self.targetDisplayID = placement?.displayID
        self.restoredFrame = placement?.rect
        self.startZoomed = placement?.zoomed ?? false

        renderer = VideoRenderer(hevc: info.hevc, chroma444: info.chroma444) { [weak session] in session?.requestKeyframeThrottled() }
        view = ViewerView(videoLayer: renderer.layer)
        let sw = CGFloat(max(info.width, 16)), sh = CGFloat(max(info.height, 9))
        view.streamSize = CGSize(width: sw, height: sh)

        let targetScreen = Self.screen(for: placement?.displayID) ?? NSScreen.main ?? NSScreen.screens[0]
        let vf = targetScreen.visibleFrame
        let k = min(1, vf.width * 0.85 / sw, (vf.height - 28) * 0.85 / sh)
        let rect = NSRect(x: 0, y: 0, width: (sw * k).rounded(), height: (sh * k).rounded())
        window = NSWindow(contentRect: rect, styleMask: [.titled, .closable, .miniaturizable, .resizable],
                          backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        window.title = info.hostName
        window.toolbar = toolbarController.toolbar
        window.toolbarStyle = .unifiedCompact
        window.contentView = view
        window.contentAspectRatio = NSSize(width: sw, height: sh)
        window.contentMinSize = NSSize(width: 320, height: 320 * sh / sw)
        window.collectionBehavior = [.fullScreenPrimary]
        window.acceptsMouseMovedEvents = true
        window.backgroundColor = .black
        super.init()

        window.delegate = self
        view.controller = self
        self.showStats = showStats

        toolbarController.onCommand = { [weak self] id in self?.emitCommand(id) }
        toolbarController.onMenu = { [weak self] kind, anchor in self?.popupMenu(kind: kind, anchor: anchor) }

        view.edgeChrome.onMenu = { [weak self] kind, anchor in self?.popupMenu(kind: kind, anchor: anchor) }
        view.transferBar.onCancel = { [weak self] dir in self?.onFileCancel?(dir) }
        view.edgeChrome.onEdgePosChanged = { [weak self] pos in
            guard let self else { return }
            self.edgePos = pos
            self.onEdgePos?(pos)
        }

        wireSessionCallbacks(session)
        applyCursor()
        updateChromeVisibility()
        updateStatsDisplay()
    }

    private static func screen(for displayID: CGDirectDisplayID?) -> NSScreen? {
        guard let displayID, displayID != 0 else { return nil }
        return NSScreen.screens.first {
            ($0.deviceDescription[NSDeviceDescriptionKey("NSScreenNumber")] as? NSNumber)?.uint32Value == displayID
        }
    }

    func show() {
        if let restoredFrame {
            window.setFrame(restoredFrame, display: false)
        } else {
            let targetScreen = Self.screen(for: targetDisplayID) ?? NSScreen.main ?? NSScreen.screens[0]
            let vf = targetScreen.visibleFrame
            let sz = window.frame.size
            let x = (vf.minX + max(0, (vf.width - sz.width) / 2)).rounded()
            let y = (vf.minY + max(0, (vf.height - sz.height) / 2)).rounded()
            window.setFrameOrigin(NSPoint(x: x, y: y))
        }
        lastNormalFrame = window.frame
        NSApp.activate(ignoringOtherApps: true)
        window.makeKeyAndOrderFront(nil)
        window.makeFirstResponder(view)
        if startFullscreen {
            DispatchQueue.main.async { [weak self] in self?.toggleFullScreen() }
        } else if startZoomed && !window.isZoomed {
            window.zoom(nil)
        }

        monitor = NSEvent.addLocalMonitorForEvents(matching: [.keyDown, .keyUp, .flagsChanged]) { [weak self] e in
            guard let self, !self.closed, !self.menuOpen, e.window === self.window, self.window.isKeyWindow else { return e }
            return self.handleKey(e) ? nil : e
        }
        installKeyTap()
        updateSystemKeys()
        let nc = NotificationCenter.default
        appObservers.append(nc.addObserver(forName: NSApplication.didBecomeActiveNotification, object: nil, queue: .main) { [weak self] _ in
            self?.updateSystemKeys()
        })
        appObservers.append(nc.addObserver(forName: NSApplication.didResignActiveNotification, object: nil, queue: .main) { [weak self] _ in
            self?.updateSystemKeys()
            self?.releaseKeys()
            self?.unlockMouse()
        })
        workspaceObserver = NSWorkspace.shared.notificationCenter.addObserver(
            forName: NSWorkspace.activeSpaceDidChangeNotification, object: nil, queue: .main
        ) { [weak self] _ in
            guard let self else { return }
            if !self.window.isKeyWindow || !self.window.isOnActiveSpace { self.unlockMouse() }
        }

        session.start()
        if session.info.fileClipBidir {
            clipboard?.checkExistingFilesNow(skipChangeCount: hostFilesChange)
        }
        lastStats = (Clock.nowUs(), 0, 0)
        statsTimer = Timer.scheduledTimer(withTimeInterval: 1, repeats: true) { [weak self] _ in self?.updateStats() }
        scheduleViewport(delay: 0.05)
        let codec = ViewerCodecLabel.label(hevc: session.info.hevc, chroma444: session.info.chroma444)
        log("viewer: connected to \(session.info.hostName) (\(session.info.osName)) \(session.info.width)x\(session.info.height) " +
            "@ \(session.info.fps) fps, \(session.info.kbps / 1000) Mbit/s, \(codec)")
    }

    // MARK: UI model, menus, toast, combos (from Rust session_ui)

    func applyUI(json: String) {
        guard !closed, let model = ViewerUIModel.parse(json: json) else { return }
        uiModel = model
        showStats = model.showStats
        showToolbar = model.showToolbar
        edgePos = model.edgePos
        swapCmdCtrl = model.swapCtrlCmd
        toolbarController.update(model: model)
        view.edgeChrome.update(model: model, statsText: lastStatsText)
        updateChromeVisibility()
        updateStatsDisplay()
    }

    func showToast(_ text: String) {
        guard !closed else { return }
        view.toastView.show(text)
    }

    /// The batches under way (files::Transfers::to_json from Rust) for the transfer bar.
    func setTransfers(json: String) {
        guard !closed, let rows = TransferRowModel.parseArray(json: json) else { return }
        view.transferBar.update(rows)
    }

    func filesChosen(_ paths: [String]) {
        guard !closed, !paths.isEmpty else { return }
        onFiles?(paths)
    }

    /// The open panel (files and folders, several at once) as a sheet on the viewer window.
    func pickFiles() {
        guard !closed, !menuOpen else { return }
        let panel = NSOpenPanel()
        panel.canChooseFiles = true
        panel.canChooseDirectories = true
        panel.allowsMultipleSelection = true
        panel.prompt = "发送"
        panel.message = "选择要发送到对方电脑的文件或文件夹"
        menuOpen = true
        releaseKeys()
        unlockMouse()
        panel.beginSheetModal(for: window) { [weak self] resp in
            guard let self else { return }
            self.menuOpen = false
            if !self.closed {
                self.window.makeFirstResponder(self.view)
                if self.gameMode && self.window.isKeyWindow { self.lockMouse() }
            }
            if resp == .OK { self.filesChosen(panel.urls.map(\.path)) }
        }
    }

    /// Single picture picker for the host's privacy screen, as a sheet on the viewer window.
    func pickPrivacyImage() {
        guard !closed, !menuOpen else { return }
        let panel = NSOpenPanel()
        panel.canChooseFiles = true
        panel.canChooseDirectories = false
        panel.allowsMultipleSelection = false
        panel.allowedContentTypes = [.png, .jpeg, .bmp, .gif, .tiff]
        panel.prompt = "用作隐私屏"
        panel.message = "选择开启隐私屏时在对方电脑显示的画面"
        menuOpen = true
        releaseKeys()
        unlockMouse()
        panel.beginSheetModal(for: window) { [weak self] resp in
            guard let self else { return }
            self.menuOpen = false
            if !self.closed {
                self.window.makeFirstResponder(self.view)
                if self.gameMode && self.window.isKeyWindow { self.lockMouse() }
            }
            if resp == .OK, let url = panel.url { self.onPrivacyImage?(url.path) }
        }
    }

    /// 从对方下载…: the host's files in a sheet on the viewer window; what is picked comes to Downloads.
    func browseFiles() {
        guard !closed, !menuOpen else { return }
        menuOpen = true
        releaseKeys()
        unlockMouse()
        let sheet = RemoteFilesSheet(viewerId: viewerId, hostName: session.info.hostName, start: browsePath)
        sheet.onDownload = { [weak self] label in self?.showToast("正在请对方发送\(label)…") }
        sheet.present(on: window) { [weak self] last in
            guard let self else { return }
            self.menuOpen = false
            self.browsePath = last
            if !self.closed {
                self.window.makeFirstResponder(self.view)
                if self.gameMode && self.window.isKeyWindow { self.lockMouse() }
            }
        }
    }

    /// Sends a remote key combo verbatim (press in order, release in reverse), bypassing swapCmdCtrl.
    func sendCombo(_ scancodes: [UInt16]) {
        guard !closed, !scancodes.isEmpty else { return }
        for sc in scancodes { session.key(sc, down: true) }
        for sc in scancodes.reversed() { session.key(sc, down: false) }
    }

    func openFullMenu() {
        guard !closed else { return }
        if isFullscreen {
            if !view.edgeChrome.isHidden {
                popupMenu(kind: "full", anchor: view.edgeChrome)
            } else {
                popupMenu(kind: "full", at: NSPoint(x: view.bounds.midX, y: view.bounds.height - 8), in: view)
            }
        } else if let moreBtn = toolbarController.buttonView(for: "more"), moreBtn.window === window {
            popupMenu(kind: "full", anchor: moreBtn)
        } else {
            popupMenu(kind: "full", at: NSPoint(x: max(16, view.bounds.width - 220), y: view.bounds.height - 8), in: view)
        }
    }

    /// Below `anchor`; from the fullscreen floating button on the right half of the screen, the
    /// menu's right edge lines up with the button's (it opens to the left).
    private func popupMenu(kind: String, anchor: NSView) {
        let pt = NSPoint(x: 0, y: anchor.isFlipped ? anchor.bounds.height + 4 : -4)
        let fab = anchor === view.edgeChrome
        let right = fab && view.edgeChrome.frame.midX > view.bounds.midX
        popupMenu(kind: kind, at: pt, in: anchor, rightEdge: right ? anchor.bounds.width : nil, fromFab: fab)
    }

    private func popupMenu(kind: String, at point: NSPoint, in anchor: NSView, rightEdge: CGFloat? = nil, fromFab: Bool = false) {
        guard !closed, !menuOpen, let entries = uiModel.menus[kind], !entries.isEmpty else { return }
        let menu = ViewerMenuBuilder.build(entries: entries, target: self, action: #selector(menuItemClicked(_:)), delegate: self, dark: isFullscreen)
        menuOpen = true
        activeMenu = menu
        releaseKeys()
        unlockMouse()
        if fromFab { view.edgeChrome.setMenuOpen(true) }

        var at = point
        if let r = rightEdge { at.x = r - menu.size.width }
        _ = menu.popUp(positioning: nil, at: at, in: anchor)

        activeMenu = nil
        menuOpen = false
        if fromFab { view.edgeChrome.setMenuOpen(false) }
        if !closed {
            window.makeFirstResponder(view)
            if gameMode && window.isKeyWindow { lockMouse() }
        }
    }

    @objc private func menuItemClicked(_ sender: NSMenuItem) {
        let tag = sender.tag
        guard tag > 0 else { return }
        emitCommand(UInt32(tag))
    }

    private func emitCommand(_ id: UInt32) {
        if let onCommand {
            onCommand(id)
            return
        }
        // Fallback if opened without a Rust UI controller.
        switch id {
        case 1500: toggleFullScreen()
        case 1501: setGameMode(!gameMode)
        case 1507: showStats.toggle()
        case 1508: showToolbar.toggle()
        case 1700: minimize()
        case 1701: window.performClose(nil)
        case 1702: refresh()
        default: break
        }
    }

    // MARK: game mode & mouse lock

    func setGameMode(_ on: Bool) {
        guard !closed else { return }
        let changed = (gameMode != on)
        gameMode = on
        view.suppressCursorRects = on
        if on {
            if window.isKeyWindow && !menuOpen { lockMouse() }
        } else {
            unlockMouse()
            applyCursor()
        }
        updateChromeVisibility()
        updateStatsDisplay()
        if changed {
            onWindowState?(isFullscreen, gameMode)
        }
    }

    private func warpCursorToCenter() {
        let viewCenter = view.convert(NSPoint(x: view.bounds.midX, y: view.bounds.midY), to: nil)
        let screenPt = window.convertPoint(toScreen: viewCenter)
        let primaryH = CGDisplayBounds(CGMainDisplayID()).height
        let cgPt = CGPoint(x: screenPt.x, y: primaryH - screenPt.y)
        ignoreNextWarpDelta = true
        CGWarpMouseCursorPosition(cgPt)
    }

    private func lockMouse() {
        guard !closed, gameMode, window.isKeyWindow, !menuOpen else { return }
        warpCursorToCenter()
        if !mouseLocked {
            CGAssociateMouseAndMouseCursorPosition(0)
            mouseLocked = true
        }
        if !cursorHidden {
            NSCursor.hide()
            cursorHidden = true
        }
    }

    private func unlockMouse() {
        if mouseLocked {
            CGAssociateMouseAndMouseCursorPosition(1)
            mouseLocked = false
        }
        if cursorHidden {
            NSCursor.unhide()
            cursorHidden = false
        }
    }

    // MARK: live clipboard toggle & in-place reconnect

    private func withdrawLocalFilesIfNeeded() {
        guard announcedLocalFiles else { return }
        announcedLocalFiles = false
        let vid = viewerId
        let sess = session
        clipQueue.async {
            ViewerSession.clearViewerFiles(viewerId: vid)
            sess.withdrawClipboardFiles()
        }
    }

    private func startClipboard(checkExistingFiles: Bool) {
        clipboard?.stop()
        let bidir = session.info.fileClipBidir
        let c = ClipboardSync(
            send: { [weak self] text in
                guard let self, !self.closed else { return }
                self.hostClipGen &+= 1
                self.hostFiles?.withdraw()
                self.hostFiles = nil
                self.hostFilesChange = -1
                let wasFiles = self.announcedLocalFiles
                self.announcedLocalFiles = false
                let vid = self.viewerId
                let sess = self.session
                self.clipQueue.async {
                    if wasFiles { ViewerSession.clearViewerFiles(viewerId: vid) }
                    sess.clipboard(text)
                }
            },
            sendFiles: bidir ? { [weak self] paths in
                guard let self, !self.closed else { return }
                self.hostClipGen &+= 1
                self.hostFiles?.withdraw()
                self.hostFiles = nil
                self.hostFilesChange = -1
                self.announcedLocalFiles = true
                self.onEnsureFileLink?()
                let vid = self.viewerId
                let sess = self.session
                self.clipQueue.async {
                    guard let clipJson = ViewerSession.offerViewerFiles(viewerId: vid, paths: paths) else { return }
                    sess.clipboardFiles(clipJson)
                }
            } : nil,
            sendImage: bidir ? { [weak self] png in
                guard let self, !self.closed else { return }
                self.hostClipGen &+= 1
                self.hostFiles?.withdraw()
                self.hostFiles = nil
                self.hostFilesChange = -1
                self.announcedLocalFiles = true
                self.onEnsureFileLink?()
                let vid = self.viewerId
                let sess = self.session
                self.clipQueue.async {
                    ViewerSession.clearViewerFiles(viewerId: vid)
                    guard let clipJson = ViewerSession.offerViewerImage(viewerId: vid, png: png) else {
                        log("viewer: the copied picture is too big to sync (\(png.count) bytes)")
                        sess.withdrawClipboardFiles()
                        return
                    }
                    sess.clipboardFiles(clipJson)
                }
            } : nil,
            onWithdrawLocalFiles: bidir ? { [weak self] in
                guard let self, !self.closed else { return }
                self.hostClipGen &+= 1
                self.hostFiles?.withdraw()
                self.hostFiles = nil
                self.hostFilesChange = -1
                self.withdrawLocalFilesIfNeeded()
            } : nil,
            onLocalOverwrite: { [weak self] in
                guard let self else { return }
                self.hostClipGen &+= 1
                self.hostFiles?.withdraw()
                self.hostFiles = nil
                self.hostFilesChange = -1
            }
        )
        c.start(checkExistingFiles: checkExistingFiles && bidir, skipChangeCount: hostFilesChange)
        clipboard = c
    }

    func setClipboardEnabled(_ on: Bool) {
        guard !closed else { return }
        if on {
            if clipboard == nil {
                startClipboard(checkExistingFiles: true)
            }
        } else {
            withdrawLocalFilesIfNeeded()
            withdrawFiles()
            clipboard?.stop()
            clipboard = nil
        }
    }

    private func wireSessionCallbacks(_ s: ViewerSession) {
        s.onFrame = { [renderer] f in renderer.push(f) }
        if s.info.audio {
            let a = AudioPlayer(session: s)
            if a.start() { audio = a }
        }
        if s.info.clipboard {
            startClipboard(checkExistingFiles: viewerId != 0)
        }
        s.onEvent = { [weak self, weak s] ev in
            DispatchQueue.main.async {
                guard let self, let s, self.session === s else { return }
                self.handle(ev)
            }
        }
    }

    private func detachCurrentSession() {
        let old = session
        old.onFrame = nil
        old.onEvent = nil
        releaseKeys()
        audio?.stop()
        audio = nil
        withdrawLocalFilesIfNeeded()
        withdrawFiles()
        fetchedClipCache.removeAll()
        clipboard?.stop()
        clipboard = nil
        old.close()
    }

    private func attachNewSession(_ next: ViewerSession) {
        session = next
        let info = next.info
        renderer.reset(hevc: info.hevc, chroma444: info.chroma444) { [weak next] in next?.requestKeyframeThrottled() }
        let sw = CGFloat(max(info.width, 16)), sh = CGFloat(max(info.height, 9))
        view.streamSize = CGSize(width: sw, height: sh)
        if !isFullscreen {
            window.contentAspectRatio = NSSize(width: sw, height: sh)
            window.contentMinSize = NSSize(width: 320, height: 320 * sh / sw)
        }
        window.title = info.hostName
        shapes.removeAll()
        cursorId = nil
        lastViewport = (0, 0)
        lastStats = (Clock.nowUs(), 0, 0)

        wireSessionCallbacks(next)
        applyCursor()
        next.start()
        scheduleViewport(delay: 0.05)
        if !visible { next.visibility(false) }
        if gameMode && window.isKeyWindow && !menuOpen { lockMouse() }
        let codec = ViewerCodecLabel.label(hevc: info.hevc, chroma444: info.chroma444)
        log("viewer: reconnected to \(info.hostName) (\(info.osName)) \(info.width)x\(info.height) " +
            "@ \(info.fps) fps, \(info.kbps / 1000) Mbit/s, \(codec)")
    }

    /// Reconnects in place without closing the window; rolls back to lastGoodParams on failure.
    /// Panel pixels and scale of the display this window is currently on (for virtual displays).
    private func windowScreen() -> (width: Int, height: Int, scale: Int)? {
        if let n = window.screen?.deviceDescription[NSDeviceDescriptionKey("NSScreenNumber")] as? NSNumber {
            return ViewerSession.screenInfo(for: CGDirectDisplayID(n.uint32Value))
        }
        return nil
    }

    func reconnect(to newParams: ViewerParams) {
        guard !closed else { return }
        var params = newParams
        if let sc = windowScreen() {
            params.screen = sc
        }
        let px = view.convertToBacking(view.bounds).size
        let vp: (width: Int, height: Int)? = (px.width >= 64 && px.height >= 64)
            ? (width: Int(px.width.rounded()), height: Int(px.height.rounded()))
            : nil
        reconnectCoordinator.reconnect(
            to: params,
            viewport: vp,
            detachCurrent: { self.detachCurrentSession() },
            attachSession: { [weak self] next in self?.attachNewSession(next) },
            onReconnected: { [weak self] info in self?.onReconnected?(info) },
            onRollbackSucceeded: { [weak self] errMsg in
                guard let self else { return }
                self.onReconnectFailed?(errMsg, true, self.session.info)
            },
            onFatalFailure: { [weak self] errMsg in
                self?.onReconnectFailed?(errMsg, false, nil)
                self?.disconnected("新设置无法生效且恢复连接失败：\(errMsg)")
            }
        )
    }

    private func autoReconnect(reason: String) {
        guard !closed else { return }
        let sc = windowScreen()
        let px = view.convertToBacking(view.bounds).size
        let vp: (width: Int, height: Int)? = (px.width >= 64 && px.height >= 64)
            ? (width: Int(px.width.rounded()), height: Int(px.height.rounded()))
            : nil
        view.toastView.show("连接中断，正在重连…（\(reason)）", duration: 6.0)
        reconnectCoordinator.reconnectAuto(
            tries: 3,
            screen: sc,
            viewport: vp,
            detachCurrent: { self.detachCurrentSession() },
            attachSession: { [weak self] next in self?.attachNewSession(next) },
            onReconnected: { [weak self] info in
                self?.onReconnected?(info)
                self?.showToast("已重新连接")
            },
            onFatalFailure: { [weak self] errMsg in
                self?.disconnected("连接已断开：\(reason)\n重连失败：\(errMsg)")
            }
        )
    }

    // MARK: session events (main thread)

    private func handle(_ ev: ViewerEvent) {
        guard !closed else { return }
        switch ev {
        case let .cursorShape(id, hx, hy, w, h, bgra):
            // A new shape is also the current one; CursorSet only re-selects a cached shape.
            if let img = Self.cursorImage(w: w, h: h, bgra: bgra) {
                shapes[id] = (hx, hy, img)
                cursorId = id
                applyCursor()
            }
        case let .cursorSet(id):
            cursorId = id
            applyCursor()
        case let .clipboard(text):
            hostClipGen &+= 1
            hostFiles?.withdraw()
            hostFiles = nil
            hostFilesChange = -1
            if announcedLocalFiles {
                announcedLocalFiles = false
                let vid = viewerId
                clipQueue.async { ViewerSession.clearViewerFiles(viewerId: vid) }
            }
            onHostText?()
            clipboard?.apply(text)
        case let .clipboardFiles(json):
            guard clipboard != nil, session.info.fileClip,
                  var clip = (try? JSONSerialization.jsonObject(with: Data(json.utf8))) as? [String: Any]
            else { return }
            hostClipGen &+= 1
            clip["gen"] = hostClipGen
            onHostCopied?(clip)
        case let .privacy(state, note):
            onPrivacy?(state, note)
        case let .notice(text):
            // Long enough to read (about 7 characters a second), 4 to 12 s.
            view.toastView.show(text, duration: min(max(Double(text.count) * 0.15, 4), 12))
        case let .streamSize(w, h, _):
            view.streamSize = CGSize(width: max(w, 1), height: max(h, 1))
            applyCursor()
        case .transfer:
            break
        case let .chroma(enabled):
            updateStats()
            onChromaChanged?(enabled)
        case let .closed(reason):
            let flags = session.closeFlags
            if flags.retryRecommended && !flags.byHostBye {
                let now = Clock.nowUs()
                if lastAutoReconnectUs == 0 || now &- lastAutoReconnectUs >= 10_000_000 {
                    lastAutoReconnectUs = now
                    autoReconnect(reason: reason)
                    return
                }
                disconnected("连接已断开：\(reason)")
                return
            }
            disconnected(reason)
        }
    }

    /// Straight-alpha BGRA (what both hosts send) -> CGImage.
    private static func cursorImage(w: Int, h: Int, bgra: [UInt8]) -> CGImage? {
        guard w > 0, h > 0, bgra.count == w * h * 4, let provider = CGDataProvider(data: Data(bgra) as CFData) else { return nil }
        let info = CGBitmapInfo(rawValue: CGImageAlphaInfo.first.rawValue | CGBitmapInfo.byteOrder32Little.rawValue)
        return CGImage(width: w, height: h, bitsPerComponent: 8, bitsPerPixel: 32, bytesPerRow: w * 4,
                       space: CGColorSpace(name: CGColorSpace.sRGB) ?? CGColorSpaceCreateDeviceRGB(), bitmapInfo: info,
                       provider: provider, decode: nil, shouldInterpolate: true, intent: .defaultIntent)
    }

    /// Host cursors come in stream pixels: scale them like the picture.
    private func applyCursor() {
        guard !gameMode else { return }
        let c: NSCursor
        if session.info.cursorInVideo {
            c = Self.invisibleCursor
        } else if let id = cursorId, let s = shapes[id] {
            let k = view.videoRect.width / max(view.streamSize.width, 1)
            let size = NSSize(width: max(1, CGFloat(s.image.width) * k), height: max(1, CGFloat(s.image.height) * k))
            c = NSCursor(image: NSImage(cgImage: s.image, size: size),
                         hotSpot: NSPoint(x: CGFloat(s.hotX) * k, y: CGFloat(s.hotY) * k))
        } else {
            c = .arrow
        }
        view.cursor = c
        let p = view.convert(window.mouseLocationOutsideOfEventStream, from: nil)
        if window.isKeyWindow && view.videoRect.contains(p) {
            // Don't override arrow cursor when hovering over the fullscreen edge chrome or the transfer bar.
            if (view.edgeChrome.isHidden || !view.edgeChrome.frame.contains(p)) && !view.transferBar.covers(p) {
                c.set()
            }
        }
    }

    /// The host ended the session (or the network did): the app's main window shows why.
    private func disconnected(_ reason: String) {
        log("viewer: \(reason)")
        audio?.stop()
        closeReason = reason
        window.close()
    }

    /// Ends the session from the app (its 断开 button or the menu).
    func close() { window.close() }

    // MARK: input

    private func handleKey(_ e: NSEvent) -> Bool {
        switch e.type {
        case .flagsChanged:
            if e.keyCode == 0x39 {
                // Caps Lock reports each toggle once: a tap toggles it on the host too.
                sendKey(0x3A, down: true)
                sendKey(0x3A, down: false)
            } else if let bit = ViewerKeys.modifierBits[e.keyCode], let sc = ViewerKeys.toScancode[e.keyCode] {
                sendKey(sc, down: e.modifierFlags.rawValue & bit != 0)
            }
            return true
        case .keyDown:
            if hotkey(e) { return true }
            if session.info.fileClipBidir {
                if !e.isARepeat, clipboard != nil, let sc0 = ViewerKeys.toScancode[e.keyCode],
                   session.isPaste(swapCmdCtrl ? ViewerKeys.swapCmdCtrl(sc0) : sc0) {
                    // Flush any brand-new local copy before forwarding the paste key so T_CLIPBOARD
                    // precedes T_KEY on the wire without intercepting Cmd+V / Ctrl+V.
                    clipboard?.checkNow()
                    let sem = DispatchSemaphore(value: 0)
                    clipQueue.async { sem.signal() }
                    _ = sem.wait(timeout: .now() + .milliseconds(300))
                }
            } else if swallowed.contains(e.keyCode) || pasteFiles(e) {
                return true
            }
            if let sc = ViewerKeys.toScancode[e.keyCode] { sendKey(sc, down: true, isRepeat: e.isARepeat) }
            return true
        case .keyUp:
            if swallowed.remove(e.keyCode) != nil { return true }
            if let sc = ViewerKeys.toScancode[e.keyCode] { sendKey(sc, down: false) }
            return true
        default:
            return false
        }
    }

    /// macOS's own shortcuts (⌘Tab, Spaces, Mission Control) are off while the viewer has the
    /// focus, so they reach it (and the host) as ordinary keys; back on the
    /// moment it isn't. The event tap covers the same keys; this covers what a tap can't see.
    private func updateSystemKeys() {
        let off = !closed && NSApp.isActive && window.isKeyWindow
        guard off != systemKeysOff else { return }
        systemKeysOff = off
        SystemHotkeys.set(enabled: !off)
        // The permission may have been given since (System Settings had the focus meanwhile).
        if off { installKeyTap() }
    }

    /// The event tap (Accessibility permission; without it the system shortcuts stay on this Mac).
    private func installKeyTap() {
        guard keyTap == nil, !closed else { return }
        let mask = [CGEventType.keyDown, .keyUp, .flagsChanged].reduce(CGEventMask(0)) { $0 | CGEventMask(1 << $1.rawValue) }
        guard let tap = CGEvent.tapCreate(tap: .cghidEventTap, place: .headInsertEventTap, options: .defaultTap,
                                          eventsOfInterest: mask, callback: viewerKeyTap,
                                          userInfo: Unmanaged.passUnretained(self).toOpaque())
        else {
            if !Self.keyTapWarned {
                Self.keyTapWarned = true
                log("viewer: no event tap (Accessibility permission?): ⌘Tab and Space shortcuts stay on this Mac")
                showToast("⌘Tab、切换桌面等系统快捷键可能仍由这台 Mac 处理：请在「系统设置 › 隐私与安全性 › 辅助功能」里允许 uulan，再点回这个窗口")
            }
            return
        }
        let src = CFMachPortCreateRunLoopSource(nil, tap, 0)
        CFRunLoopAddSource(CFRunLoopGetMain(), src, .commonModes)
        CGEvent.tapEnable(tap: tap, enable: true)
        keyTap = tap
        keyTapSource = src
    }

    private func removeKeyTap() {
        if let tap = keyTap {
            CGEvent.tapEnable(tap: tap, enable: false)
            CFMachPortInvalidate(tap)
        }
        if let src = keyTapSource { CFRunLoopRemoveSource(CFRunLoopGetMain(), src, .commonModes) }
        keyTap = nil
        keyTapSource = nil
    }

    /// A key seen by the event tap: true when it went to the host (and goes no further here).
    /// Only while the viewer is the window being typed into (fullscreen or not); otherwise the
    /// key is this Mac's as usual.
    fileprivate func tapKey(_ type: CGEventType, _ event: CGEvent) -> Bool {
        if type == .tapDisabledByTimeout || type == .tapDisabledByUserInput {
            if let tap = keyTap { CGEvent.tapEnable(tap: tap, enable: true) }
            return false
        }
        guard !closed, !menuOpen, NSApp.isActive, window.isKeyWindow, window.attachedSheet == nil,
              event.getIntegerValueField(.eventSourceUnixProcessID) != Int64(getpid()),
              let e = NSEvent(cgEvent: event)
        else { return false }
        return handleKey(e)
    }

    /// The host's paste key (⌘V, or Ctrl+V on Windows) while files copied on this Mac are on the
    /// pasteboard: they go over and are pasted there, and the key stays here.
    private func pasteFiles(_ e: NSEvent) -> Bool {
        guard !e.isARepeat, clipboard != nil, session.info.fileClip, let sc0 = ViewerKeys.toScancode[e.keyCode] else { return false }
        guard session.isPaste(swapCmdCtrl ? ViewerKeys.swapCmdCtrl(sc0) : sc0) else { return false }
        let pb = NSPasteboard.general
        // Files copied on the host: the host pastes them itself.
        guard pb.changeCount != hostFilesChange,
              let urls = pb.readObjects(forClasses: [NSURL.self], options: [.urlReadingFileURLsOnly: true]) as? [URL],
              !urls.isEmpty
        else { return false }
        swallowed.insert(e.keyCode)
        onPasteFiles?(urls.map(\.path), pb.changeCount)
        return true
    }

    /// Files copied on the host (ls_viewer_offer_files; `json`: its clip object): offered on this
    /// Mac's pasteboard, fetched when something pastes them.
    func offerFiles(json: String) {
        guard !closed, clipboard != nil,
              let o = (try? JSONSerialization.jsonObject(with: Data(json.utf8))) as? [String: Any],
              let gen = (o["gen"] as? NSNumber)?.uint64Value, gen == hostClipGen,
              let clip = (o["id"] as? NSNumber)?.uint32Value,
              let tops = o["tops"] as? [[Any]], !tops.isEmpty
        else { return }
        hostFiles?.withdraw()
        let vid = viewerId
        if o["image"] as? Bool == true {
            // A picture: fetched now and put on the pasteboard as one, like a local copy.
            hostFiles = nil
            hostFilesChange = -1
            DispatchQueue.global(qos: .userInitiated).async { [weak self] in
                let r = ViewerSession.fetchViewerClip(viewerId: vid, clip: clip)
                DispatchQueue.main.async {
                    guard let self, !self.closed, gen == self.hostClipGen else { return }
                    switch r {
                    case let .success(paths) where !paths.isEmpty:
                        if self.clipboard?.applyImage(pngPath: paths[0]) == true {
                            log("viewer: put the picture copied on the host on the pasteboard")
                        }
                    case let .failure(err):
                        self.showToast("没有拿到对方复制的图片：\(err)")
                    default:
                        break
                    }
                }
            }
            return
        }
        let offer = RemoteClipFilesOffer(
            clipId: clip,
            count: tops.count,
            preCachedPaths: fetchedClipCache[clip],
            fetcher: { cid in ViewerSession.fetchViewerClip(viewerId: vid, clip: cid) },
            onFetched: { [weak self] cid, paths in
                DispatchQueue.main.async { self?.fetchedClipCache[cid] = paths }
            },
            onError: { [weak self] err in
                self?.showToast("粘贴失败：\(err)")
            }
        )
        let pb = NSPasteboard.general
        pb.clearContents()
        pb.writeObjects(offer.items)
        hostFiles = offer
        hostFilesChange = pb.changeCount
        clipboard?.markOwn(stagedFiles: true)
        log("viewer: offered \(o["label"] as? String ?? "\(tops.count) item(s)") copied on the host")
    }

    /// The host's copied files can't be fetched any more (session over, too big): off the pasteboard.
    func withdrawFiles() {
        hostClipGen &+= 1
        guard let offer = hostFiles else { return }
        offer.withdraw()
        let pb = NSPasteboard.general
        if pb.changeCount == hostFilesChange { pb.clearContents() }
        hostFiles = nil
        hostFilesChange = -1
    }

    private func sendKey(_ sc0: UInt16, down: Bool, isRepeat: Bool = false) {
        let sc = swapCmdCtrl ? ViewerKeys.swapCmdCtrl(sc0) : sc0
        if down {
            pressed.insert(sc)
            session.key(sc, down: true, isRepeat: isRepeat)
        } else if pressed.remove(sc) != nil {
            session.key(sc, down: false)
        }
    }

    /// Control+Option+Shift + F / G / O / T / S / M / Q stay on this Mac (same 7 hotkeys as Windows).
    private func hotkey(_ e: NSEvent) -> Bool {
        guard e.modifierFlags.intersection([.control, .option, .shift, .command]) == [.control, .option, .shift] else { return false }
        let cmdId: UInt32?
        switch e.keyCode {
        case 0x03: cmdId = 1500   // F: Fullscreen
        case 0x05: cmdId = 1501   // G: Game mode
        case 0x1F: cmdId = 0      // O: OpenMenu (local)
        case 0x11: cmdId = 1508   // T: Toggle fullscreen edge toolbar
        case 0x01: cmdId = 1507   // S: Stats
        case 0x2E: cmdId = 1700   // M: Minimize
        case 0x0C: cmdId = 1701   // Q: Disconnect
        default: return false
        }
        guard !e.isARepeat else { return true }
        releaseKeys()
        if let id = cmdId {
            if id == 0 {
                openFullMenu()
            } else {
                emitCommand(id)
            }
        }
        return true
    }

    private func releaseKeys() {
        for sc in pressed { session.key(sc, down: false) }
        pressed.removeAll()
        swallowed.removeAll()
        session.releaseAll()
    }

    func mouseMoved(_ e: NSEvent) {
        if mouseLocked {
            if ignoreNextWarpDelta {
                ignoreNextWarpDelta = false
                return
            }
            let dx = Int16(clamping: Int(e.deltaX.rounded()))
            let dy = Int16(clamping: Int(e.deltaY.rounded()))
            if dx != 0 || dy != 0 { session.mouseRelative(dx: dx, dy: dy) }
            return
        }
        let p = view.convert(e.locationInWindow, from: nil)
        if (!view.edgeChrome.isHidden && view.edgeChrome.frame.contains(p)) || view.transferBar.covers(p) {
            return
        }
        let (x, y) = view.remotePoint(e)
        session.mouseMove(x, y)
    }

    func mouseButton(_ e: NSEvent, _ b: UInt8, down: Bool) {
        guard b < 5 else { return }
        if mouseLocked {
            session.mouseButton(b, down: down, 0, 0, atCurrent: true)
            return
        }
        let (x, y) = view.remotePoint(e)
        session.mouseButton(b, down: down, x, y, atCurrent: false)
    }

    /// To 1/120 notches: a wheel line is one notch; trackpad pixels use the inverse of the Mac
    /// host's 0.4 px per unit, so Mac -> Mac scrolls 1:1.
    func scroll(_ e: NSEvent) {
        let k = e.hasPreciseScrollingDeltas ? 2.5 : 120.0
        scrollAcc.x += -Double(e.scrollingDeltaX) * k
        scrollAcc.y += Double(e.scrollingDeltaY) * k
        let ix = Int16(clamping: Int(scrollAcc.x.rounded(.towardZero)))
        let iy = Int16(clamping: Int(scrollAcc.y.rounded(.towardZero)))
        scrollAcc.x -= Double(ix)
        scrollAcc.y -= Double(iy)
        if ix != 0 || iy != 0 { session.scroll(dx: ix, dy: iy) }
    }

    // MARK: window & chrome

    func toggleFullScreen() { window.toggleFullScreen(nil) }

    /// In macOS fullscreen, `miniaturize(nil)` is a no-op: exit fullscreen first, then minimize.
    func minimize() {
        guard !closed else { return }
        if isFullscreen {
            pendingMinimize = true
            window.toggleFullScreen(nil)
        } else {
            window.miniaturize(nil)
        }
    }

    func refresh() { session.requestKeyframe() }

    private func updateChromeVisibility() {
        let showEdge = isFullscreen && showToolbar && !gameMode
        view.edgeChrome.isHidden = !showEdge
        if showEdge {
            view.edgeChrome.layoutInSuperview()
        }
    }

    private func updateStatsDisplay() {
        toolbarController.updateStats(lastStatsText, showStats: showStats, gameMode: gameMode)
        view.edgeChrome.updateStats(lastStatsText, showStats: showStats)
        // Fallback top-left overlay only in fullscreen when edge tab is absent (hidden or game mode).
        let useFallbackOverlay = showStats && isFullscreen && (!showToolbar || gameMode) && !lastStatsText.isEmpty
        view.statsLayer.isHidden = !useFallbackOverlay
        if useFallbackOverlay {
            view.statsLayer.string = " \(lastStatsText) "
        }
    }

    private func scheduleViewport(delay: Double = 0.3) {
        viewportWork?.cancel()
        let w = DispatchWorkItem { [weak self] in self?.sendViewport() }
        viewportWork = w
        DispatchQueue.main.asyncAfter(deadline: .now() + delay, execute: w)
    }

    /// The host streams at most the window's size in physical pixels.
    private func sendViewport() {
        guard !closed else { return }
        let px = view.convertToBacking(view.bounds).size
        let v = (Int(px.width.rounded()), Int(px.height.rounded()))
        guard v.0 > 0, v.1 > 0, v != lastViewport else { return }
        lastViewport = v
        session.viewport(v.0, v.1)
    }

    private func updateStats() {
        guard !closed else { return }
        let st = session.stats()
        let now = Clock.nowUs()
        let dt = max(Double(now &- lastStats.time) / 1e6, 0.001)
        let fps = Double(max(0, st.frames - lastStats.frames)) / dt
        let mbps = Double(max(0, st.bytes - lastStats.bytes)) * 8 / dt / 1e6
        lastStats = (now, st.bytes, st.frames)
        _ = renderer.takeShown()

        let w = Int(view.streamSize.width)
        let h = Int(view.streamSize.height)
        lastStatsText = ViewerStatsFormatter.format(
            width: w,
            height: h,
            hevc: session.info.hevc,
            chroma444: session.info.chroma444,
            fps: fps,
            rttUs: st.rttUs,
            mbps: mbps,
            videoTcp: st.videoTcp
        )
        updateStatsDisplay()
    }

    // MARK: NSWindowDelegate

    func window(_ window: NSWindow, willUseFullScreenPresentationOptions proposedOptions: NSApplication.PresentationOptions) -> NSApplication.PresentationOptions {
        // Hide Dock and menu bar completely without edge auto-popup so screen edges stay usable for remote OS UI.
        [.fullScreen, .hideDock, .hideMenuBar]
    }

    func windowWillEnterFullScreen(_ notification: Notification) {
        if !isFullscreen && !window.isZoomed {
            lastNormalFrame = window.frame
        }
        window.toolbar?.isVisible = false
    }

    func windowDidFailToEnterFullScreen(_ window: NSWindow) {
        window.toolbar?.isVisible = true
    }

    func windowDidEnterFullScreen(_ notification: Notification) {
        isFullscreen = true
        updateChromeVisibility()
        updateStatsDisplay()
        scheduleViewport(delay: 0.05)
        if gameMode && window.isKeyWindow && !menuOpen { lockMouse() }
        onWindowState?(true, gameMode)
    }

    func windowDidExitFullScreen(_ notification: Notification) {
        isFullscreen = false
        window.toolbar?.isVisible = true
        let sw = max(view.streamSize.width, 16), sh = max(view.streamSize.height, 9)
        window.contentAspectRatio = NSSize(width: sw, height: sh)
        window.contentMinSize = NSSize(width: 320, height: 320 * sh / sw)
        updateChromeVisibility()
        updateStatsDisplay()
        scheduleViewport(delay: 0.05)
        if gameMode && window.isKeyWindow && !menuOpen { lockMouse() }
        onWindowState?(false, gameMode)
        if pendingMinimize {
            pendingMinimize = false
            window.miniaturize(nil)
        }
    }

    func windowDidMove(_ notification: Notification) {
        if !isFullscreen && !window.isZoomed {
            lastNormalFrame = window.frame
        }
    }

    func windowDidResize(_ notification: Notification) {
        if !isFullscreen && !window.isZoomed {
            lastNormalFrame = window.frame
        }
        scheduleViewport()
        applyCursor()
        view.edgeChrome.layoutInSuperview()
        view.toastView.layoutInSuperview()
        view.transferBar.layoutInSuperview()
    }

    func windowDidChangeBackingProperties(_ notification: Notification) {
        scheduleViewport()
        applyCursor()
    }

    func windowDidChangeOcclusionState(_ notification: Notification) {
        let v = window.occlusionState.contains(.visible)
        if v != visible {
            visible = v
            session.visibility(v)
        }
    }

    func windowWillMiniaturize(_ notification: Notification) {
        releaseKeys()
        unlockMouse()
    }

    func windowDidBecomeKey(_ notification: Notification) {
        updateSystemKeys()
        if gameMode && !menuOpen { lockMouse() }
        clipboard?.checkNow()
    }

    func windowDidResignKey(_ notification: Notification) {
        updateSystemKeys()
        releaseKeys()
        unlockMouse()
    }

    func windowWillClose(_ notification: Notification) {
        guard !closed else { return }
        closed = true
        closedWindowPlace = MacDisplayPlacement.capture(
            window: window,
            normalFrame: (!isFullscreen && !window.isZoomed) ? window.frame : (lastNormalFrame ?? window.frame),
            zoomed: !isFullscreen && window.isZoomed,
            fallbackScreen: Self.screen(for: targetDisplayID)
        )
        if let s = window.attachedSheet { window.endSheet(s) }
        reconnectCoordinator.cancel()
        unlockMouse()
        if let m = monitor { NSEvent.removeMonitor(m) }
        monitor = nil
        removeKeyTap()
        updateSystemKeys()
        for o in appObservers { NotificationCenter.default.removeObserver(o) }
        appObservers.removeAll()
        if let wo = workspaceObserver {
            NSWorkspace.shared.notificationCenter.removeObserver(wo)
            workspaceObserver = nil
        }
        statsTimer?.invalidate()
        statsTimer = nil
        viewportWork?.cancel()
        session.onFrame = nil
        session.onEvent = nil
        session.close()
        audio?.stop()
        audio = nil
        clipboard?.stop()
        clipboard = nil
        withdrawLocalFilesIfNeeded()
        withdrawFiles()
        fetchedClipCache.removeAll()
        log("viewer: closed \(session.info.hostName)")
        // Not from inside the window's own close: the registry holds the last reference to us.
        let cb = onClosed
        onClosed = nil
        DispatchQueue.main.async { cb?(self.closeReason) }
    }

    deinit {
        unlockMouse()
        removeKeyTap()
        if systemKeysOff { SystemHotkeys.set(enabled: true) }
    }
}

/// The window server's global hot keys (⌘Tab, ⌃←/→, Mission Control, Spotlight...), turned off
/// for this process's session the way virtual machine apps do (a private call, looked up at run
/// time; nothing happens if it isn't there). The window server turns them back on when this
/// process ends.
enum SystemHotkeys {
    private typealias MainConnection = @convention(c) () -> Int32
    private typealias SetMode = @convention(c) (Int32, Int32) -> Int32

    private static let calls: (MainConnection, SetMode)? = {
        guard let conn = dlsym(UnsafeMutableRawPointer(bitPattern: -2), "_CGSDefaultConnection"),
              let set = dlsym(UnsafeMutableRawPointer(bitPattern: -2), "CGSSetGlobalHotKeyOperatingMode")
        else { return nil }
        return (unsafeBitCast(conn, to: MainConnection.self), unsafeBitCast(set, to: SetMode.self))
    }()

    static func set(enabled: Bool) {
        guard let (conn, set) = calls else { return }
        // 0: on; 2: off except Universal Access (the accessibility shortcuts keep working).
        let r = set(conn(), enabled ? 0 : 2)
        if r != 0 { log("viewer: system shortcuts \(enabled ? "on" : "off"): error \(r)") }
    }
}

/// The viewer's event tap callback (runs on the main run loop).
private func viewerKeyTap(_: CGEventTapProxy, type: CGEventType, event: CGEvent,
                          refcon: UnsafeMutableRawPointer?) -> Unmanaged<CGEvent>? {
    guard let refcon else { return Unmanaged.passUnretained(event) }
    let vw = Unmanaged<ViewerController>.fromOpaque(refcon).takeUnretainedValue()
    return vw.tapKey(type, event) ? nil : Unmanaged.passUnretained(event)
}
