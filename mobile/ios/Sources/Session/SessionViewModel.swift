import AVFoundation
import Combine
import CoreGraphics
import Foundation
import SwiftUI
import UIKit
import UniformTypeIdentifiers
import UulanAppleCore

struct RemoteCursorShape {
    let hotX: Int
    let hotY: Int
    let image: CGImage
}

struct MobileStatsSnapshot {
    var width: Int = 0
    var height: Int = 0
    var codecLabel: String = ""
    var fps: Int = 0
    var rttMs: Int = 0
    var mbps: Double = 0.0
    var videoTcp: Bool = false
}

@MainActor
final class SessionViewModel: ObservableObject {
    @Published private(set) var info: ViewerInfo
    @Published var settings: UulanConnectionSettings
    @Published var mobilePrefs: MobileControlPrefs {
        didSet {
            UIApplication.shared.isIdleTimerDisabled = keepsAwake && !isClosed
            onMobilePrefsChanged(mobilePrefs)
        }
    }
    @Published var inputMode: TouchInputMode
    /// 仅观看: the picture goes on, nothing is sent to the host.
    @Published private(set) var viewOnly = false
    @Published var showStats: Bool {
        didSet { onSettingsChanged(settings, showStats) }
    }
    @Published private(set) var statsText: String = ""
    @Published private(set) var statsSnapshot = MobileStatsSnapshot()
    @Published private(set) var elapsedSeconds: Int = 0
    @Published private(set) var isReconnecting = false
    @Published var coveredRightPoints: CGFloat = 0
    @Published var coveredBottomPoints: CGFloat = 0
    @Published private(set) var privacyState: UInt8 = P.privacyOff
    @Published private(set) var privacySupported = true
    /// 超级屏: the index (see MobileBridge.superScreens) that is on, or -1.
    @Published private(set) var superScreen = -1
    @Published var gameMode = false
    @Published var hasPrivacyImage: Bool = MobileBridge.hasPrivacyImage()
    @Published private(set) var toastMessage: String?
    @Published private(set) var transferRows: [TransferRowModel] = []
    @Published private(set) var streamSize: CGSize
    @Published var zoomScale: CGFloat = 1.0

    @Published var showControlPanel = false
    /// The keyboard dock at the bottom, on one of its two tabs.
    @Published var showKeyboard = false
    @Published var keyboardTab: KeyboardTab = .ime
    @Published var stickyModifiers: Set<UInt16> = []
    @Published var showRemoteFilesSheet = false
    @Published var showDocumentPicker = false
    @Published var browsePath: String = ""

    /// 副屏: this device only shows the computer's extra display. Nil: it controls the computer.
    @Published private(set) var secondScreen: SecondScreenUse?
    /// Where the screen is and what to say about it, once the computer has it.
    @Published private(set) var place: SecondScreenPlace?
    /// Counts touches (clicks, keys) made here while input is off.
    @Published private(set) var handsOffCount = 0
    /// Touches, the mouse and the keyboard here go to the computer.
    var inputOn: Bool { secondScreen?.input ?? true }

    /// Callback invoked whenever the remote cursor shape or selection updates.
    var onCursorUpdated: ((RemoteCursorShape?, CGSize) -> Void)?
    /// 完整显示 / 铺满屏幕 on the video view.
    var onShowWhole: (() -> Void)?
    var onFillScreen: (() -> Void)?
    /// The on-screen mouse buttons, routed to RemoteDisplayUIView (it knows where the pointer is).
    var onMouseMove: ((CGPoint, CFTimeInterval) -> Void)?
    var onMouseButton: ((UInt8, Bool) -> Void)?
    var onMouseWheel: ((Int16) -> Void)?

    let renderer: VideoRenderer
    private(set) var session: ViewerSession
    private let reconnectCoordinator: ViewerReconnectCoordinator
    private var audio: AudioPlayer?

    let viewerId: UInt64
    private static var nextViewerId: UInt64 = 1
    private var fileLinkToken: UInt32 = 0
    private let fileQueue = DispatchQueue(label: "uulan.ios.files", qos: .userInitiated)

    private var cursorShapes: [UInt32: RemoteCursorShape] = [:]
    private var cursorId: UInt32?
    private var isClosed = false
    private var statsTimer: Timer?
    private var toastTimer: Timer?
    private var lastStats = (time: Clock.nowUs(), bytes: 0, frames: 0)
    private var lastViewport: (Int, Int) = (0, 0)
    private var currentViewportPixels: (Int, Int) = (0, 0)

    private var pasteboardObserver: NSObjectProtocol?
    private var foregroundObserver: NSObjectProtocol?
    private var backgroundObserver: NSObjectProtocol?
    private var didEnterBackgroundObserver: NSObjectProtocol?
    private var audioInterruptionObserver: NSObjectProtocol?
    private var audioRouteObserver: NSObjectProtocol?
    private var isInBackground = false
    private var lastAutoReconnectUs: UInt64 = 0
    private var pendingAutoReconnectReason: String?
    private var stagedSendURLs: [URL] = []
    private var lastPasteboardChangeCount: Int = UIPasteboard.general.changeCount
    private var lastAppliedRemoteText: String?
    /// Counts clipboard changes on either side: a picture still being fetched is dropped when it moves.
    private var hostClipGen: UInt64 = 0

    private let onSecondScreenChanged: (SecondScreenUse) -> Void
    private let onSettingsChanged: (UulanConnectionSettings, Bool) -> Void
    private let onMobilePrefsChanged: (MobileControlPrefs) -> Void
    private let onClosed: (String?) -> Void
    private var closeReason: String?

    /// Where the user's own input goes: nowhere while only watching.
    var input: ViewerSession? { viewOnly ? nil : session }

    /// Zoomed in past the whole picture.
    var isZoomed: Bool { zoomScale > 1.02 }

    /// A second screen is looked at without being touched.
    private var keepsAwake: Bool { mobilePrefs.keepScreenAwake || secondScreen != nil }

    var swapCmdCtrl: Bool {
        settings.swapCtrlCmd && info.hostOS == P.osWindows
    }

    init(
        session: ViewerSession,
        initialSettings: UulanConnectionSettings,
        mobilePrefs: MobileControlPrefs,
        showStats: Bool,
        secondScreen: SecondScreenUse? = nil,
        onSecondScreenChanged: @escaping (SecondScreenUse) -> Void = { _ in },
        onSettingsChanged: @escaping (UulanConnectionSettings, Bool) -> Void,
        onMobilePrefsChanged: @escaping (MobileControlPrefs) -> Void,
        onClosed: @escaping (String?) -> Void
    ) {
        self.session = session
        self.info = session.info
        self.settings = initialSettings
        self.mobilePrefs = mobilePrefs
        self.secondScreen = secondScreen
        self.onSecondScreenChanged = onSecondScreenChanged
        // A second screen is touched where it is meant.
        self.inputMode = secondScreen == nil ? mobilePrefs.defaultInputMode : .directTouch
        self.showStats = showStats
        self.streamSize = CGSize(width: max(session.info.width, 16), height: max(session.info.height, 9))
        self.reconnectCoordinator = ViewerReconnectCoordinator(initialParams: session.params)
        self.onSettingsChanged = onSettingsChanged
        self.onMobilePrefsChanged = onMobilePrefsChanged
        self.onClosed = onClosed

        Self.nextViewerId &+= 1
        self.viewerId = Self.nextViewerId

        self.renderer = VideoRenderer(hevc: session.info.hevc, chroma444: session.info.chroma444) { [weak session] in
            session?.requestKeyframeThrottled()
        }

        setupObservers()
        wireSession(session)
        session.start()
        if let secondScreen { session.setInput(secondScreen.input) }
        MobileBridge.bindViewer(viewerId: viewerId, sessionHandle: session.rawHandle)
        if secondScreen == nil, session.info.fileBrowse || session.info.fileClip {
            ensureFileLinkAsync()
        }
        startStatsTimer()
        UIApplication.shared.isIdleTimerDisabled = keepsAwake
    }

    deinit {
        if let o = pasteboardObserver { NotificationCenter.default.removeObserver(o) }
        if let o = foregroundObserver { NotificationCenter.default.removeObserver(o) }
        if let o = backgroundObserver { NotificationCenter.default.removeObserver(o) }
        if let o = didEnterBackgroundObserver { NotificationCenter.default.removeObserver(o) }
        if let o = audioInterruptionObserver { NotificationCenter.default.removeObserver(o) }
        if let o = audioRouteObserver { NotificationCenter.default.removeObserver(o) }
        statsTimer?.invalidate()
        toastTimer?.invalidate()
    }

    // MARK: - Session Lifecycle

    private func setupObservers() {
        let nc = NotificationCenter.default
        pasteboardObserver = nc.addObserver(forName: UIPasteboard.changedNotification, object: nil, queue: .main) { [weak self] _ in
            Task { @MainActor in self?.syncLocalClipboardIfChanged() }
        }
        foregroundObserver = nc.addObserver(forName: UIApplication.didBecomeActiveNotification, object: nil, queue: .main) { [weak self] _ in
            Task { @MainActor in
                guard let self, !self.isClosed else { return }
                self.isInBackground = false
                if let pendingReason = self.pendingAutoReconnectReason {
                    self.pendingAutoReconnectReason = nil
                    self.attemptAutoReconnect(reason: pendingReason)
                    return
                }
                self.session.visibility(true)
                self.session.requestKeyframeThrottled()
                self.syncLocalClipboardIfChanged()
            }
        }
        backgroundObserver = nc.addObserver(forName: UIApplication.willResignActiveNotification, object: nil, queue: .main) { [weak self] _ in
            Task { @MainActor in
                guard let self, !self.isClosed else { return }
                self.releaseStickyModifiersAndAllKeys()
                self.session.visibility(false)
            }
        }
        didEnterBackgroundObserver = nc.addObserver(forName: UIApplication.didEnterBackgroundNotification, object: nil, queue: .main) { [weak self] _ in
            Task { @MainActor in
                guard let self, !self.isClosed else { return }
                self.isInBackground = true
            }
        }
        audioInterruptionObserver = nc.addObserver(forName: AVAudioSession.interruptionNotification, object: nil, queue: .main) { [weak self] note in
            let typeRaw = note.userInfo?[AVAudioSessionInterruptionTypeKey] as? UInt
            let type = typeRaw.flatMap(AVAudioSession.InterruptionType.init(rawValue:))
            Task { @MainActor in
                guard let self, !self.isClosed else { return }
                if type == .ended {
                    self.restartAudioIfNeeded()
                }
            }
        }
        audioRouteObserver = nc.addObserver(forName: AVAudioSession.routeChangeNotification, object: nil, queue: .main) { [weak self] note in
            let reasonRaw = note.userInfo?[AVAudioSessionRouteChangeReasonKey] as? UInt
            let reason = reasonRaw.flatMap(AVAudioSession.RouteChangeReason.init(rawValue:))
            Task { @MainActor in
                guard let self, !self.isClosed else { return }
                if reason == .newDeviceAvailable || reason == .oldDeviceUnavailable || reason == .categoryChange {
                    self.restartAudioIfNeeded()
                }
            }
        }
    }

    private func restartAudioIfNeeded() {
        guard !isClosed, session.info.audio else { return }
        audio?.stop()
        audio = nil
        let player = AudioPlayer(session: session)
        if player.start() {
            audio = player
        }
    }

    private func wireSession(_ s: ViewerSession) {
        s.onFrame = { [renderer] f in renderer.push(f) }
        if s.info.audio {
            let player = AudioPlayer(session: s)
            if player.start() {
                audio = player
            }
        }
        s.onEvent = { [weak self, weak s] ev in
            DispatchQueue.main.async {
                guard let self, let s, self.session === s, !self.isClosed else { return }
                self.handleEvent(ev)
            }
        }
    }

    /// `comingBack`: for a reconnect, which goes on with what this returns.
    private func detachCurrentSession(comingBack: Bool) -> String? {
        let old = session
        old.onFrame = nil
        old.onEvent = nil
        releaseStickyModifiersAndAllKeys()
        audio?.stop()
        audio = nil
        let vid = viewerId
        fileLinkToken = 0
        fileQueue.async { ViewerSession.closeViewerFileLink(viewerId: vid) }
        if comingBack { return old.leave() }
        old.close()
        return nil
    }

    private func attachNewSession(_ next: ViewerSession) {
        session = next
        info = next.info
        renderer.reset(hevc: next.info.hevc, chroma444: next.info.chroma444) { [weak next] in
            next?.requestKeyframeThrottled()
        }
        streamSize = CGSize(width: max(next.info.width, 16), height: max(next.info.height, 9))
        cursorShapes.removeAll()
        cursorId = nil
        onCursorUpdated?(nil, streamSize)
        lastViewport = (0, 0)
        lastStats = (Clock.nowUs(), 0, 0)
        privacyState = P.privacyOff
        privacySupported = true
        transferRows = []

        wireSession(next)
        next.start()
        if let secondScreen { next.setInput(secondScreen.input) }
        let vid = viewerId
        // Holds the session until the bind has run: fileQueue may still be busy with a long
        // fetch, and a session freed in the meantime left a dangling handle here.
        fileQueue.async { [next] in
            MobileBridge.bindViewer(viewerId: vid, sessionHandle: next.rawHandle)
        }
        if secondScreen == nil, next.info.fileBrowse || next.info.fileClip {
            ensureFileLinkAsync()
        }
        if currentViewportPixels.0 > 0, currentViewportPixels.1 > 0 {
            updateViewportPixels(width: currentViewportPixels.0, height: currentViewportPixels.1)
        }
    }

    func disconnect(reason: String? = nil) {
        guard !isClosed else { return }
        isClosed = true
        pendingAutoReconnectReason = nil
        closeReason = reason
        reconnectCoordinator.cancel()
        statsTimer?.invalidate()
        statsTimer = nil
        toastTimer?.invalidate()
        toastTimer = nil
        UIApplication.shared.isIdleTimerDisabled = false
        cleanupStagedSendURLs()
        ScreenOrientation.reset()
        // Ended here by the person: the computer takes the display away at once.
        if reason == nil, secondScreen != nil { session.endSecondScreen() }
        _ = detachCurrentSession(comingBack: false)
        onClosed(closeReason)
    }

    // MARK: - Events

    private func handleEvent(_ ev: ViewerEvent) {
        switch ev {
        case let .cursorShape(id, hx, hy, w, h, bgra):
            if let img = Self.cursorImage(w: w, h: h, bgra: bgra) {
                cursorShapes[id] = RemoteCursorShape(hotX: hx, hotY: hy, image: img)
                cursorId = id
                onCursorUpdated?(cursorShapes[id], streamSize)
            }
        case let .cursorSet(id):
            cursorId = id
            onCursorUpdated?(cursorShapes[id], streamSize)
        case let .clipboard(text):
            applyRemoteClipboard(text)
        case let .clipboardFiles(json):
            if let obj = (try? JSONSerialization.jsonObject(with: Data(json.utf8))) as? [String: Any] {
                onHostCopied(obj)
            }
        case let .privacy(state, note):
            privacyState = state
            privacySupported = (state != P.privacyUnsupported)
            superScreen = session.superScreenCurrent
            // The note comes from the shared Rust code (it also falls back for older hosts).
            if !note.isEmpty { showToast(note, duration: min(max(Double(note.count) * 0.15, 3.5), 10.0)) }
        case let .notice(text):
            showToast(text, duration: min(max(Double(text.count) * 0.15, 3.5), 10.0))
        case let .streamSize(w, h, _):
            streamSize = CGSize(width: max(w, 1), height: max(h, 1))
            if let id = cursorId {
                onCursorUpdated?(cursorShapes[id], streamSize)
            } else {
                onCursorUpdated?(nil, streamSize)
            }
        case let .transfer(json):
            if let rows = TransferRowModel.parseArray(json: json) {
                transferRows = rows
                if rows.isEmpty {
                    cleanupStagedSendURLs()
                }
            }
        case let .chroma(chroma444):
            info = session.info
            statsSnapshot.codecLabel = ViewerCodecLabel.label(hevc: info.hevc, chroma444: info.chroma444)
            if !statsText.isEmpty {
                statsText = ViewerStatsFormatter.format(
                    width: statsSnapshot.width,
                    height: statsSnapshot.height,
                    hevc: info.hevc,
                    chroma444: info.chroma444,
                    fps: Double(statsSnapshot.fps),
                    rttUs: UInt64(max(0, statsSnapshot.rttMs)) * 1000,
                    mbps: statsSnapshot.mbps,
                    videoTcp: statsSnapshot.videoTcp
                )
            }
            if !chroma444 {
                showToast("对方已从 4:4:4 降级为 4:2:0", duration: 4.0)
            }
        case let .secondScreen(next):
            place = next
        case let .closed(reason):
            let flags = session.closeFlags
            if flags.retryRecommended && !flags.byHostBye {
                if isInBackground {
                    pendingAutoReconnectReason = reason
                    return
                }
                attemptAutoReconnect(reason: reason)
                return
            }
            disconnect(reason: reason)
        }
    }

    private func attemptAutoReconnect(reason: String) {
        guard !isClosed, !isReconnecting else { return }
        let now = Clock.nowUs()
        guard lastAutoReconnectUs == 0 || now &- lastAutoReconnectUs >= 10_000_000 else {
            disconnect(reason: reason)
            return
        }
        lastAutoReconnectUs = now
        isReconnecting = true
        showToast("连接中断，正在重连…（\(reason)）", duration: 6.0)
        reconnectCoordinator.reconnectAuto(
            tries: 3,
            screen: secondScreen == nil ? ViewerSession.localScreen : nil,
            viewport: knownViewport,
            detachCurrent: { [weak self] in self?.detachCurrentSession(comingBack: true) },
            attachSession: { [weak self] next in self?.attachNewSession(next) },
            onReconnected: { [weak self] _ in
                guard let self else { return }
                self.isReconnecting = false
                self.showToast("已重新连接")
            },
            onFatalFailure: { [weak self] errMsg in
                guard let self else { return }
                self.isReconnecting = false
                self.disconnect(reason: "\(reason)\n重连失败：\(errMsg)")
            }
        )
    }

    private static func cursorImage(w: Int, h: Int, bgra: [UInt8]) -> CGImage? {
        guard w > 0, h > 0, bgra.count == w * h * 4,
              let provider = CGDataProvider(data: Data(bgra) as CFData) else { return nil }
        let bitmapInfo = CGBitmapInfo(rawValue: CGImageAlphaInfo.first.rawValue | CGBitmapInfo.byteOrder32Little.rawValue)
        return CGImage(
            width: w,
            height: h,
            bitsPerComponent: 8,
            bitsPerPixel: 32,
            bytesPerRow: w * 4,
            space: CGColorSpace(name: CGColorSpace.sRGB) ?? CGColorSpaceCreateDeviceRGB(),
            bitmapInfo: bitmapInfo,
            provider: provider,
            decode: nil,
            shouldInterpolate: true,
            intent: .defaultIntent
        )
    }

    func currentCursor() -> RemoteCursorShape? {
        cursorId.flatMap { cursorShapes[$0] }
    }

    // MARK: - Viewport & Stats

    /// The picture's area for the host. A second screen's display has its size already.
    private var knownViewport: (width: Int, height: Int)? {
        secondScreen == nil && currentViewportPixels.0 >= 64 ? currentViewportPixels : nil
    }

    func updateViewportPixels(width: Int, height: Int) {
        guard !isClosed, secondScreen == nil, width >= 64, height >= 64 else { return }
        currentViewportPixels = (width, height)
        let next = (width, height)
        guard next != lastViewport else { return }
        lastViewport = next
        session.viewport(width, height)
    }

    private func startStatsTimer() {
        lastStats = (Clock.nowUs(), 0, 0)
        statsTimer = Timer.scheduledTimer(withTimeInterval: 1.0, repeats: true) { [weak self] _ in
            Task { @MainActor in self?.refreshStats() }
        }
    }

    private func refreshStats() {
        guard !isClosed else { return }
        elapsedSeconds += 1
        let st = session.stats()
        let now = Clock.nowUs()
        let dt = max(Double(now &- lastStats.time) / 1e6, 0.001)
        let fps = Double(max(0, st.frames - lastStats.frames)) / dt
        let mbps = Double(max(0, st.bytes - lastStats.bytes)) * 8 / dt / 1e6
        lastStats = (now, st.bytes, st.frames)
        _ = renderer.takeShown()

        let w = Int(streamSize.width)
        let h = Int(streamSize.height)
        statsSnapshot = MobileStatsSnapshot(
            width: w,
            height: h,
            codecLabel: ViewerCodecLabel.label(hevc: info.hevc, chroma444: info.chroma444),
            fps: Int(fps.rounded()),
            rttMs: Int(st.rttUs / 1000),
            mbps: mbps,
            videoTcp: st.videoTcp
        )

        statsText = ViewerStatsFormatter.format(
            width: w,
            height: h,
            hevc: info.hevc,
            chroma444: info.chroma444,
            fps: fps,
            rttUs: st.rttUs,
            mbps: mbps,
            videoTcp: st.videoTcp
        )
    }

    func formatElapsedDuration() -> String {
        let sec = max(0, elapsedSeconds)
        let h = sec / 3600
        let m = (sec % 3600) / 60
        let s = sec % 60
        return String(format: "%02d:%02d:%02d", h, m, s)
    }

    // MARK: - Stream Settings & In-Place Reconnect

    func applySettings(
        _ newSettings: UulanConnectionSettings,
        displayId: UInt32? = nil,
        gameModeOverride: Bool? = nil,
        use: SecondScreenUse? = nil,
        pendingToast: String = "正在应用新设置…",
        doneToast: String? = nil
    ) {
        guard !isClosed, !isReconnecting else { return }
        let prevSettings = settings
        let prevUse = secondScreen
        let prevGameMode = gameMode
        var effective = newSettings
        if !hevcDecodeSupported() && effective.codec == .hevc {
            effective.codec = .auto
        }
        if !hevc444Supported() || effective.codec == .h264 {
            effective.chroma444 = false
        }
        let targetGameMode = gameModeOverride ?? gameMode
        settings = effective
        gameMode = targetGameMode
        let targetDisplay = displayId ?? info.displayId
        let native = info.displays.first(where: { $0.id == targetDisplay }).map { ($0.width, $0.height) }
            ?? (info.width > 0 && info.height > 0 ? (info.width, info.height) : nil)
        var newParams = effective.toViewerParams(
            host: session.params.host,
            port: session.params.port,
            password: session.params.password,
            displayId: targetDisplay,
            nativeSize: native
        )
        newParams.cursorInVideo = effective.cursorInVideo || targetGameMode
        if let use = use ?? secondScreen {
            guard let p = MobileBridge.secondScreenParams(
                settings: effective, text: use.text, host: session.params.host, port: session.params.port,
                password: session.params.password, hostOS: info.hostOS,
                screen: OwnScreen.size(portrait: use.portrait), deviceName: UIDevice.current.name
            ) else { return }
            newParams = p
            secondScreen = use
        }
        isReconnecting = true
        showToast(pendingToast, duration: 6.0)
        reconnectCoordinator.reconnect(
            to: newParams,
            viewport: knownViewport,
            detachCurrent: { [weak self] in self?.detachCurrentSession(comingBack: true) },
            attachSession: { [weak self] next in self?.attachNewSession(next) },
            onReconnected: { [weak self] newInfo in
                guard let self else { return }
                self.isReconnecting = false
                self.onSettingsChanged(effective, self.showStats)
                if let use = self.secondScreen { self.onSecondScreenChanged(use) }
                self.showToast(doneToast ?? "已切换到 \(newInfo.width)×\(newInfo.height) @ \(newInfo.fps) fps")
            },
            onRollbackSucceeded: { [weak self] _ in
                guard let self else { return }
                self.isReconnecting = false
                self.settings = prevSettings
                self.gameMode = prevGameMode
                self.secondScreen = prevUse
                self.onSettingsChanged(prevSettings, self.showStats)
                self.showToast("新设置无法生效，已恢复原设置", duration: 4.0)
            },
            onFatalFailure: { [weak self] errMsg in
                self?.isReconnecting = false
                self?.disconnect(reason: "新设置无法生效且恢复连接失败：\(errMsg)")
            }
        )
    }

    // MARK: - Second Screen (副屏)

    /// Worked here while input is off: SecondScreenView says so.
    func handsOff() {
        handsOffCount &+= 1
    }

    func setInput(_ on: Bool) {
        guard var use = secondScreen, use.input != on else { return }
        use.input = on
        secondScreen = use
        session.setInput(on)
        onSecondScreenChanged(use)
    }

    /// The host answers with `.secondScreen`, which moves the mark in the panel.
    func moveSecondScreen(to side: Int) {
        session.moveSecondScreen(UInt8(clamping: side))
    }

    func changeSecondScreen(pending: String, done: String, _ change: (inout SecondScreenUse) -> Void) {
        guard var use = secondScreen else { return }
        change(&use)
        guard use != secondScreen else { return }
        applySettings(settings, use: use, pendingToast: pending, doneToast: done)
    }

    func toggleGameMode() {
        guard !isClosed, !isReconnecting else { return }
        let next = !gameMode
        if !settings.cursorInVideo {
            applySettings(
                settings,
                gameModeOverride: next,
                pendingToast: next ? "正在开启游戏模式…" : "正在关闭游戏模式…",
                doneToast: next ? "已开启游戏模式" : "已关闭游戏模式"
            )
        } else {
            gameMode = next
            showToast(next ? "已开启游戏模式" : "已关闭游戏模式")
        }
    }

    func toggleViewOnly() {
        guard !isClosed else { return }
        if !viewOnly {
            showKeyboard = false
            releaseStickyModifiersAndAllKeys()
        }
        viewOnly.toggle()
        showToast(viewOnly ? "仅观看：不会操作对方电脑" : "已恢复操作")
    }

    /// "显示屏 1（XG27UCGR）"
    func displayLabel(_ displayId: UInt32) -> String {
        guard let idx = info.displays.firstIndex(where: { $0.id == displayId }) else { return "显示屏 \(displayId)" }
        let name = info.displays[idx].name
        return name.isEmpty ? "显示屏 \(idx + 1)" : "显示屏 \(idx + 1)（\(name)）"
    }

    func switchDisplay(to displayId: UInt32) {
        guard displayId != info.displayId, !isReconnecting else { return }
        let label = displayLabel(displayId)
        applySettings(
            settings,
            displayId: displayId,
            pendingToast: "正在切换到 \(label)…",
            doneToast: "已切换到 \(label)"
        )
    }

    func switchDisplayBySwipe(deltaY: CGFloat, threshold: CGFloat = 48) {
        let displays = info.displays
        guard displays.count > 1, !isReconnecting, abs(deltaY) >= threshold else { return }
        let curIdx = displays.firstIndex(where: { $0.id == info.displayId }) ?? 0
        let nextIdx = deltaY < 0
            ? (curIdx + 1) % displays.count
            : (curIdx - 1 + displays.count) % displays.count
        let target = displays[nextIdx]
        triggerMediumHaptic()
        switchDisplay(to: target.id)
    }

    func sendShowDesktop() {
        let codes: [UInt16] = info.hostOS == P.osWindows
            ? [UulanScancode.lWin, UulanScancode.d]
            : [UulanScancode.f11] // (⌘F3 is another key on a Mac keyboard than F3: injected it does nothing.)
        sendKeySequence(codes)
    }

    func sendShowAllWindows() {
        let codes: [UInt16] = info.hostOS == P.osWindows
            ? [UulanScancode.lWin, UulanScancode.tab]
            : [UulanScancode.lCtrl, UulanScancode.up]
        sendKeySequence(codes)
    }

    private func sendKeySequence(_ scancodes: [UInt16]) {
        guard !isClosed, !viewOnly, !scancodes.isEmpty else { return }
        releaseStickyModifiersAndAllKeys()
        for sc in scancodes {
            session.key(sc, down: true)
        }
        for sc in scancodes.reversed() {
            session.key(sc, down: false)
        }
        triggerLightHaptic()
    }

    func toggleAudio() {
        var next = settings
        next.audio.toggle()
        applySettings(next)
    }

    func toggleClipboard() {
        var next = settings
        next.clipboard.toggle()
        applySettings(next)
    }

    func toggleCursorInVideo() {
        var next = settings
        next.cursorInVideo.toggle()
        applySettings(next)
    }

    func toggleChroma444() {
        var next = settings
        next.chroma444.toggle()
        applySettings(next)
    }

    func toggleSwapCmdCtrl() {
        settings.swapCtrlCmd.toggle()
        onSettingsChanged(settings, showStats)
        releaseStickyModifiersAndAllKeys()
    }

    func togglePrivacy() {
        let on = privacyState == P.privacyOn
        showToast(on ? "正在关闭隐私屏…" : "正在开启隐私屏…")
        session.privacy(on ? P.privacyModeOff : P.privacyModeCover)
    }

    /// What the host can do (P.cap*); the shared Rust code fills it in for older hosts.
    func can(_ cap: UInt32) -> Bool { info.caps & cap != 0 }

    /// 超级屏: the host's displays dark, with a virtual monitor of size `index` (again: off).
    func pickSuperScreen(_ index: Int) {
        let note = session.superScreen(pick: index)
        if !note.isEmpty { showToast(note) }
    }

    /// 熄屏: the host's displays go dark (or come back).
    func toggleDisplaysOff() {
        let on = privacyState == P.privacyDisplaysOff
        showToast(on ? "正在恢复对方的显示器…" : "正在关闭对方的显示器（熄屏要几秒）…")
        session.privacy(on ? P.privacyModeOff : P.privacyModeDisplaysOff)
    }

    /// Saves a picture picked on iOS (normalised to JPEG, <= 3840 px) and syncs it to the host.
    func setPrivacyImage(_ rawData: Data?) {
        guard let rawData, !rawData.isEmpty else {
            if let err = MobileBridge.setPrivacyImage(nil) {
                showToast(err)
                return
            }
            hasPrivacyImage = false
            session.syncPrivacyImage()
            showToast("隐私屏已恢复为黑屏")
            return
        }
        guard let jpeg = Self.encodePrivacyJPEG(rawData) else {
            showToast("读取图片失败，请选择其他图片")
            return
        }
        if let err = MobileBridge.setPrivacyImage(jpeg) {
            showToast(err)
            return
        }
        hasPrivacyImage = true
        session.syncPrivacyImage()
        showToast("隐私屏图片已更新（开启隐私屏时将在对方电脑显示）")
    }

    /// At most 4K, and in sRGB: a photo is often in Display P3, and a Windows host doesn't look at the
    /// profile that says so (it came out pale there).
    static func encodePrivacyJPEG(_ data: Data) -> Data? {
        guard let img = UIImage(data: data) else { return nil }
        let maxSide: CGFloat = 3840
        let pxW = img.size.width * img.scale
        let pxH = img.size.height * img.scale
        let k = min(1, maxSide / max(pxW, pxH, 1))
        let size = CGSize(width: max(1, (pxW * k).rounded()), height: max(1, (pxH * k).rounded()))
        let fmt = UIGraphicsImageRendererFormat()
        fmt.scale = 1
        fmt.preferredRange = .standard
        return UIGraphicsImageRenderer(size: size, format: fmt).jpegData(withCompressionQuality: 0.9) { _ in
            img.draw(in: CGRect(origin: .zero, size: size))
        }
    }

    /// 释放所有按键: for a key or button the host thinks is still down.
    func releaseAllInput() {
        releaseStickyModifiersAndAllKeys()
        showToast("已释放所有按键")
    }

    func requestKeyframe() {
        session.requestKeyframe()
        showToast("已刷新画面")
    }

    // MARK: - Keyboard, Combos & Modifiers

    func sendCombo(_ combo: UulanRemoteCombo) {
        guard !isClosed, !viewOnly, !combo.scancodes.isEmpty else { return }
        releaseStickyModifiersAndAllKeys()
        for sc in combo.scancodes {
            session.key(sc, down: true)
        }
        for sc in combo.scancodes.reversed() {
            session.key(sc, down: false)
        }
        triggerLightHaptic()
    }

    func toggleStickyModifier(_ scancode: UInt16) {
        guard !viewOnly else { return }
        if stickyModifiers.contains(scancode) {
            stickyModifiers.remove(scancode)
            session.key(scancode, down: false)
        } else {
            stickyModifiers.insert(scancode)
            session.key(scancode, down: true)
        }
        triggerLightHaptic()
    }

    func sendSpecialKey(_ scancode: UInt16) {
        guard !viewOnly else { return }
        let mapped = swapCmdCtrl ? UulanScancode.swapCmdCtrl(scancode) : scancode
        session.key(mapped, down: true)
        session.key(mapped, down: false)
        releaseStickyModifiers()
        triggerLightHaptic()
    }

    func sendSoftCharacter(_ ch: Character) {
        guard let (sc, needsShift) = MobileBridge.scancode(for: ch) else {
            // Non-ASCII (e.g. Chinese IME committed text): sync via clipboard + paste fallback or direct clipboard notice.
            return
        }
        let shifted = needsShift && !stickyModifiers.contains(UulanScancode.lShift) && !stickyModifiers.contains(UulanScancode.rShift)
        if shifted {
            session.key(UulanScancode.lShift, down: true)
        }
        session.key(sc, down: true)
        session.key(sc, down: false)
        if shifted {
            session.key(UulanScancode.lShift, down: false)
        }
        releaseStickyModifiers()
    }

    func sendCommittedText(_ text: String) {
        guard !viewOnly, !text.isEmpty else { return }
        if text.allSatisfy({ MobileBridge.scancode(for: $0) != nil }) {
            for ch in text {
                sendSoftCharacter(ch)
            }
            return
        }
        // CJK / emoji text from iOS IME: push to remote clipboard and paste!
        guard settings.clipboard && info.clipboard else {
            showToast("请先开启剪贴板同步以输入中文/符号")
            return
        }
        lastAppliedRemoteText = text
        session.clipboard(text)
        let mod = info.hostOS == P.osMac ? UulanScancode.lWin : UulanScancode.lCtrl
        session.key(mod, down: true)
        session.key(UulanScancode.v, down: true)
        session.key(UulanScancode.v, down: false)
        session.key(mod, down: false)
    }

    func releaseStickyModifiers() {
        guard !stickyModifiers.isEmpty else { return }
        for sc in stickyModifiers {
            session.key(sc, down: false)
        }
        stickyModifiers.removeAll()
    }

    func releaseStickyModifiersAndAllKeys() {
        releaseStickyModifiers()
        session.releaseAll()
    }

    // MARK: - Clipboard

    private func syncLocalClipboardIfChanged() {
        guard !isClosed, settings.clipboard, info.clipboard else { return }
        let pb = UIPasteboard.general
        guard pb.changeCount != lastPasteboardChangeCount else { return }
        lastPasteboardChangeCount = pb.changeCount
        hostClipGen &+= 1
        if !pb.hasStrings && pb.hasImages && info.fileClipBidir {
            sendLocalImage(pb)
            return
        }
        guard let text = pb.string, !text.isEmpty else { return }
        if text == lastAppliedRemoteText { return }
        lastAppliedRemoteText = text
        session.clipboard(text)
    }

    /// A picture copied on this phone (Photos' Copy, a screenshot's Copy and Delete): kept for the
    /// host as PNG and announced, so it pastes there like one copied there.
    private func sendLocalImage(_ pb: UIPasteboard) {
        let png = pb.data(forPasteboardType: UTType.png.identifier) ?? pb.image?.pngData()
        guard let png, !png.isEmpty else { return }
        let vid = viewerId
        let sess = session
        ensureFileLinkAsync { [weak self] ok in
            guard let self, ok, !self.isClosed else { return }
            self.fileQueue.async {
                ViewerSession.clearViewerFiles(viewerId: vid)
                if let clipJson = ViewerSession.offerViewerImage(viewerId: vid, png: png) {
                    sess.clipboardFiles(clipJson)
                } else {
                    sess.withdrawClipboardFiles()
                    DispatchQueue.main.async { self.showToast("图片太大，没有同步到对方") }
                }
            }
        }
    }

    /// Something was copied on the host (files or a picture; empty: withdrawn). A picture is
    /// fetched and put on this phone's pasteboard; files not too big are received right away.
    private func onHostCopied(_ clip: [String: Any]) {
        hostClipGen &+= 1
        guard settings.clipboard, let tops = clip["tops"] as? [[Any]], !tops.isEmpty,
              let clipId = (clip["id"] as? NSNumber)?.uint32Value, clipId != 0 else { return }
        let label = clip["label"] as? String ?? "\(tops.count) 项"
        if clip["image"] as? Bool == true {
            let gen = hostClipGen
            let vid = viewerId
            ensureFileLinkAsync { [weak self] ok in
                guard let self, ok else { return }
                self.fileQueue.async {
                    let r = ViewerSession.fetchViewerClip(viewerId: vid, clip: clipId)
                    var png: Data?
                    if case let .success(paths) = r, let p = paths.first {
                        png = FileManager.default.contents(atPath: p)
                        try? FileManager.default.removeItem(atPath: p)
                    }
                    DispatchQueue.main.async {
                        guard !self.isClosed, gen == self.hostClipGen, let png, !png.isEmpty else { return }
                        UIPasteboard.general.setData(png, forPasteboardType: UTType.png.identifier)
                        self.lastPasteboardChangeCount = UIPasteboard.general.changeCount
                        self.showToast("已复制对方的图片，可直接粘贴")
                    }
                }
            }
            return
        }
        let total = (clip["total"] as? NSNumber)?.uint64Value
        if let total, total <= Self.autoReceiveLimit {
            pullRemoteCopiedFiles(quiet: true)
            showToast("正在接收对方复制的\(label)…")
        } else {
            showToast("对方复制了\(label)（较大），可在「操作 › 更多 › 文件传输」中接收", duration: 4.5)
        }
    }

    /// Files copied on the host up to this size are received without asking.
    private static let autoReceiveLimit: UInt64 = 100 << 20

    private func applyRemoteClipboard(_ text: String) {
        guard settings.clipboard else { return }
        hostClipGen &+= 1
        lastAppliedRemoteText = text
        UIPasteboard.general.string = text
        lastPasteboardChangeCount = UIPasteboard.general.changeCount
    }

    func sendClipboardNow() {
        guard settings.clipboard, info.clipboard else {
            showToast("剪贴板同步未开启")
            return
        }
        guard let text = UIPasteboard.general.string, !text.isEmpty else {
            showToast("本机剪贴板为空")
            return
        }
        lastAppliedRemoteText = text
        session.clipboard(text)
        showToast("已发送本机文本剪贴板")
    }

    // MARK: - File Transfers

    private func ensureFileLinkAsync(completion: ((Bool) -> Void)? = nil) {
        let host = info.peerIP.isEmpty ? session.params.host : info.peerIP
        let port = session.params.port
        let token = info.token
        let vid = viewerId
        if fileLinkToken == token && token != 0 {
            completion?(true)
            return
        }
        fileQueue.async { [weak self] in
            do {
                try ViewerSession.connectViewerFileLink(viewerId: vid, host: host, port: port, token: token)
                DispatchQueue.main.async {
                    self?.fileLinkToken = token
                    completion?(true)
                }
            } catch {
                DispatchQueue.main.async {
                    completion?(false)
                }
            }
        }
    }

    func openRemoteFilesBrowser() {
        guard info.fileBrowse else {
            showToast("对方的 uulan 版本较旧，不能浏览它的文件；请先更新对方，或在对方电脑上复制文件后用「接收对方复制的文件」", duration: 5.0)
            return
        }
        ensureFileLinkAsync { [weak self] ok in
            guard let self else { return }
            if ok {
                self.showControlPanel = false
                self.showRemoteFilesSheet = true
            } else {
                self.showToast("无法建立文件传输连接")
            }
        }
    }

    func sendPickedFileURLs(_ urls: [URL]) {
        guard !urls.isEmpty else { return }
        let tmpRoot = FileManager.default.temporaryDirectory.standardizedFileURL.path
        for url in urls where url.standardizedFileURL.path.hasPrefix(tmpRoot) {
            stagedSendURLs.append(url)
        }
        ensureFileLinkAsync { [weak self] ok in
            guard let self else { return }
            guard ok else {
                self.cleanupStagedSendURLs()
                self.showToast("无法建立文件传输连接")
                return
            }
            let paths = urls.map(\.path)
            let vid = self.viewerId
            self.fileQueue.async {
                let sent = MobileBridge.sendFiles(viewerId: vid, paths: paths)
                DispatchQueue.main.async {
                    if sent {
                        let name = urls.first?.lastPathComponent ?? "文件"
                        let label = urls.count == 1 ? "「\(name)」" : "「\(name)」等 \(urls.count) 项"
                        self.showToast("正在发送\(label)…")
                    } else {
                        self.cleanupStagedSendURLs()
                        self.showToast("发送失败：文件连接未就绪")
                    }
                }
            }
        }
    }

    private func cleanupStagedSendURLs() {
        guard !stagedSendURLs.isEmpty else { return }
        let urls = stagedSendURLs
        stagedSendURLs.removeAll()
        for url in urls {
            try? FileManager.default.removeItem(at: url)
        }
    }

    func pullRemoteCopiedFiles(quiet: Bool = false) {
        ensureFileLinkAsync { [weak self] ok in
            guard let self else { return }
            guard ok else {
                self.showToast("无法建立文件传输连接")
                return
            }
            self.session.filePull()
            if !quiet { self.showToast("正在请求对方发送复制的文件…") }
        }
    }

    func cancelTransfer(dir: String) {
        let vid = viewerId
        fileQueue.async {
            if dir == "recv" {
                _ = MobileBridge.cancelRecv(viewerId: vid)
            } else {
                _ = MobileBridge.cancelSend(viewerId: vid)
            }
        }
    }

    func cancelAllTransfers() {
        let vid = viewerId
        fileQueue.async {
            _ = MobileBridge.cancelAll(viewerId: vid)
        }
    }

    // MARK: - Helpers

    func showToast(_ message: String, duration: TimeInterval? = nil) {
        toastTimer?.invalidate()
        toastMessage = message
        let secs = duration ?? (message.hasSuffix("…") ? 6.0 : 2.2)
        toastTimer = Timer.scheduledTimer(withTimeInterval: secs, repeats: false) { [weak self] _ in
            Task { @MainActor in
                self?.toastMessage = nil
            }
        }
    }

    func triggerLightHaptic() {
        guard mobilePrefs.hapticFeedback else { return }
        let gen = UIImpactFeedbackGenerator(style: .light)
        gen.impactOccurred()
    }

    func triggerMediumHaptic() {
        guard mobilePrefs.hapticFeedback else { return }
        let gen = UIImpactFeedbackGenerator(style: .medium)
        gen.impactOccurred()
    }
}
