import PhotosUI
import SwiftUI
import UulanAppleCore

// MARK: - 操作 Panel

/// A page of the panel. Each opens over the one before, in the same place: the panel never grows
/// sideways over the picture.
enum PanelPage: Hashable {
    case display, superScreen, codec, videoTransport, resolution
    case security
    case input
    case more, files, network, toolbar

    var title: String {
        switch self {
        case .display: return "显示"
        case .superScreen: return "超级屏"
        case .codec: return "编码"
        case .videoTransport: return "视频传输"
        case .resolution: return "传输分辨率上限"
        case .security: return "安全"
        case .input: return "鼠标与键盘"
        case .more: return "更多"
        case .files: return "文件传输"
        case .network: return "网络状态"
        case .toolbar: return "自动隐藏工具栏"
        }
    }
}

struct SessionPanel: View {
    @ObservedObject var viewModel: SessionViewModel

    @State private var path: [PanelPage] = []
    @State private var goingBack = false
    @State private var pickedPhoto: PhotosPickerItem?

    var body: some View {
        ZStack {
            page(path.last)
                .id(path.last)
                .transition(.asymmetric(
                    insertion: .move(edge: goingBack ? .leading : .trailing).combined(with: .opacity),
                    removal: .opacity
                ))
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .clipped()
        .environment(\.colorScheme, .dark)
        .accessibilityAction(.escape) { back() }
    }

    private func go(_ next: PanelPage) {
        goingBack = false
        withAnimation(.easeOut(duration: 0.2)) { path.append(next) }
    }

    private func back() {
        guard !path.isEmpty else {
            viewModel.showControlPanel = false
            return
        }
        goingBack = true
        withAnimation(.easeOut(duration: 0.2)) { _ = path.removeLast() }
    }

    @ViewBuilder private func page(_ p: PanelPage?) -> some View {
        VStack(spacing: 0) {
            if let p { PanelHeader(title: p.title, onBack: back) } else { statusLine }
            ScrollView(showsIndicators: false) {
                VStack(spacing: 10) {
                    switch p {
                    case nil: root
                    case .display: display
                    case .superScreen: superScreen
                    case .codec: codec
                    case .videoTransport: videoTransport
                    case .resolution: resolution
                    case .security: security
                    case .input: inputPage
                    case .more: more
                    case .files: files
                    case .network: network
                    case .toolbar: toolbar
                    }
                }
                .padding(.horizontal, 12)
                .padding(.bottom, 14)
            }
        }
    }

    // MARK: Root

    /// Whether whoever is at the other computer can see what is done there, and the way to change it.
    private var statusLine: some View {
        let (symbol, text, tint): (String, String, Color) = {
            switch viewModel.privacyState {
            case P.privacyOn: return ("checkmark.shield.fill", "隐私屏已开启，对方屏幕看不到操作", Color.green)
            case P.privacyDisplaysOff: return ("checkmark.shield.fill", "对方屏幕已熄灭", Color.green)
            default: return ("exclamationmark.shield.fill", "对方屏幕能看到你的操作", Color.orange)
            }
        }()
        return Button { go(.security) } label: {
            HStack(spacing: 6) {
                Image(systemName: symbol).foregroundStyle(tint)
                Text(text).foregroundStyle(Color.white.opacity(0.85))
                Image(systemName: "chevron.right")
                    .font(.system(size: 9, weight: .semibold))
                    .foregroundStyle(Color.white.opacity(0.45))
                Spacer(minLength: 0)
            }
            .font(.system(size: 12))
            .lineLimit(1)
            .padding(.horizontal, 16)
            .frame(height: 38)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
    }

    @ViewBuilder private var root: some View {
        ScrollView(.horizontal, showsIndicators: false) {
            HStack(spacing: 8) {
                PanelTile(symbol: "power", title: "退出远控", tint: PanelStyle.danger) {
                    viewModel.showControlPanel = false
                    viewModel.disconnect()
                }
                if ScreenOrientation.canRotate {
                    PanelTile(symbol: "rectangle.landscape.rotate", title: "旋转屏幕") {
                        ScreenOrientation.rotate()
                    }
                }
                PanelTile(
                    symbol: viewModel.settings.audio ? "speaker.wave.2.fill" : "speaker.slash.fill",
                    title: "声音",
                    active: viewModel.settings.audio,
                    enabled: !viewModel.isReconnecting
                ) { viewModel.toggleAudio() }
                PanelTile(symbol: "eye", title: "仅观看", active: viewModel.viewOnly) {
                    viewModel.toggleViewOnly()
                }
                fitTile
                PanelTile(symbol: "arrow.clockwise", title: "刷新画面") { viewModel.requestKeyframe() }
            }
            .padding(.horizontal, 12)
        }
        .padding(.horizontal, -12)

        PanelHeading(text: "操作")
        PanelCard {
            PanelToggle(
                title: "游戏模式",
                note: "指针锁在对方画面里，适合转视角的游戏",
                enabled: !viewModel.isReconnecting,
                isOn: viewModel.gameMode
            ) { viewModel.toggleGameMode() }
        }
        PanelCard {
            VStack(spacing: 8) {
                PanelSegments(
                    options: TouchInputMode.allCases.map { .init(value: $0, title: $0.label) },
                    selection: viewModel.inputMode
                ) { viewModel.inputMode = $0 }
                PanelNote(text: viewModel.inputMode.description)
                    .padding(.horizontal, 4)
            }
            .padding(10)
            if viewModel.inputMode == .trackpad {
                PanelToggle(title: "显示鼠标按键", isOn: viewModel.mobilePrefs.showMouseButtons) {
                    viewModel.mobilePrefs.showMouseButtons.toggle()
                }
            }
        }
        PanelCard {
            PanelRow(title: "显示") { go(.display) }
            PanelRow(title: "安全") { go(.security) }
            PanelRow(title: "鼠标与键盘") { go(.input) }
            PanelRow(title: "更多") { go(.more) }
        }
    }

    private var fitTile: some View {
        PanelTile(
            symbol: viewModel.isZoomed ? "arrow.down.right.and.arrow.up.left" : "arrow.up.left.and.arrow.down.right",
            title: viewModel.isZoomed ? "完整显示" : "铺满屏幕"
        ) {
            if viewModel.isZoomed { viewModel.onShowWhole?() } else { viewModel.onFillScreen?() }
        }
    }

    // MARK: 显示

    private func change(_ edit: (inout UulanConnectionSettings) -> Void) {
        var s = viewModel.settings
        edit(&s)
        if s != viewModel.settings { viewModel.applySettings(s) }
    }

    /// For the picture as it is sent now: a phone's is far smaller than the host's screen.
    private func mbps(_ q: UulanQuality) -> Int {
        var s = viewModel.settings
        s.quality = q
        let size = (width: Int(viewModel.streamSize.width), height: Int(viewModel.streamSize.height))
        return Int((Double(s.bitrateKbps(size: size)) / 1000).rounded())
    }

    @ViewBuilder private var display: some View {
        let s = viewModel.settings
        let ready = !viewModel.isReconnecting
        let custom = s.quality == .custom

        PanelHeading(text: "帧率与画质")
        PanelCard {
            VStack(spacing: 8) {
                PanelSegments(
                    options: UulanConnectionSettings.fpsChoices.map { .init(value: $0, title: "\($0)帧") },
                    selection: s.fps,
                    enabled: ready
                ) { f in change { $0.fps = f } }
                PanelSegments(
                    options: [.init(value: false, title: "预设画质"), .init(value: true, title: "自定义码率")],
                    selection: custom,
                    enabled: ready
                ) { on in change { $0.quality = on ? .custom : .ultra } }
                if !custom {
                    PanelSegments(
                        options: UulanQuality.allCases.filter { $0 != .custom }.map {
                            .init(value: $0, title: $0.label, detail: "\(mbps($0))M")
                        },
                        selection: s.quality,
                        enabled: ready
                    ) { q in change { $0.quality = q } }
                }
            }
            .padding(10)
            if custom {
                PanelSlider(
                    title: "码率上限",
                    value: Double(s.customMbps),
                    range: 2...400,
                    step: 2,
                    label: { "\(Int($0)) Mbit/s" }
                ) { v in change { $0.customMbps = Int(v) } }
                    .disabled(!ready)
            }
            PanelNote(text: "用流量时最多约 \(Int((Double(mbps(s.quality)) * 60 / 8).rounded())) MB/分钟，画面不动时少得多")
                .padding(.horizontal, 14)
                .padding(.bottom, 10)
        }

        if viewModel.info.displays.count > 0 {
            PanelHeading(text: "多显示屏管理")
            PanelCard {
                ForEach(viewModel.info.displays) { d in
                    PanelChoice(
                        title: viewModel.displayLabel(d.id),
                        detail: "\(d.width)×\(d.height)\(d.main ? " · 主屏" : "")",
                        chosen: d.id == viewModel.info.displayId,
                        enabled: ready
                    ) { viewModel.switchDisplay(to: d.id) }
                }
                if viewModel.can(P.capSuperScreen), !superScreens.isEmpty {
                    PanelRow(title: "超级屏", value: viewModel.superScreen >= 0 ? "已开启" : "关闭") { go(.superScreen) }
                }
            }
        }

        PanelHeading(text: "画面")
        PanelCard {
            PanelRow(title: "传输分辨率上限", value: s.maxResolution.shortLabel) { go(.resolution) }
            PanelRow(title: "编码", value: s.codec.label) { go(.codec) }
            PanelRow(title: "视频传输", value: s.videoTransport.label) { go(.videoTransport) }
            PanelToggle(
                title: "4:4:4 清晰文字",
                note: !hevc444Supported() ? "这台设备不能硬件解码" : (s.codec == .h264 ? "要用 HEVC 编码" : "小字和彩色文字更清楚，码率更高"),
                enabled: ready && hevc444Supported() && s.codec != .h264,
                isOn: s.chroma444
            ) { viewModel.toggleChroma444() }
            PanelToggle(
                title: "光标画进视频",
                enabled: ready,
                isOn: s.cursorInVideo
            ) { viewModel.toggleCursorInVideo() }
        }
        PanelNote(text: "画面按手机屏幕的大小传，放大后自动换成更清楚的一档，不用手动调分辨率。")
            .padding(.horizontal, 4)
    }

    private var superScreens: [(index: Int, label: String)] {
        MobileBridge.superScreens(hostOS: viewModel.info.hostOS)
    }

    @ViewBuilder private var superScreen: some View {
        PanelNote(text: "对方的窗口集中到一块选定大小的虚拟显示器上，实体显示器不出画面。再点一次恢复。")
            .padding(.horizontal, 4)
        PanelCard {
            ForEach(superScreens, id: \.index) { i, label in
                PanelChoice(title: label, chosen: viewModel.superScreen == i) {
                    viewModel.pickSuperScreen(i)
                }
            }
        }
    }

    @ViewBuilder private var codec: some View {
        PanelCard {
            ForEach(UulanCodecPref.allCases.filter { $0 != .hevc || hevcDecodeSupported() }) { c in
                PanelChoice(
                    title: c.label,
                    detail: c == .auto ? "两边都支持时用 HEVC" : nil,
                    chosen: c == viewModel.settings.codec,
                    enabled: !viewModel.isReconnecting
                ) { change { $0.codec = c } }
            }
        }
    }

    @ViewBuilder private var videoTransport: some View {
        PanelCard {
            ForEach(UulanVideoTransport.allCases) { t in
                PanelChoice(
                    title: t.label,
                    detail: t == .auto ? "默认 UDP，持续丢包时自动切到 TCP" : (t == .tcp ? "视频走 TCP（声音与鼠标仍在 UDP）" : "始终用 UDP"),
                    chosen: t == viewModel.settings.videoTransport,
                    enabled: !viewModel.isReconnecting
                ) { change { $0.videoTransport = t } }
            }
        }
    }

    @ViewBuilder private var resolution: some View {
        PanelCard {
            ForEach(UulanResolution.allCases) { r in
                PanelChoice(
                    title: r.label,
                    chosen: r == viewModel.settings.maxResolution,
                    enabled: !viewModel.isReconnecting
                ) { change { $0.maxResolution = r } }
            }
        }
        PanelNote(text: "一般不用限制。对方显卡编码太慢、帧率上不去时再选低一档。")
            .padding(.horizontal, 4)
    }

    // MARK: 安全

    @ViewBuilder private var security: some View {
        let cover = viewModel.can(P.capPrivacyCover)
        let dark = viewModel.can(P.capDisplaysOff)
        if cover || dark {
            PanelCard {
                if cover {
                    PanelToggle(
                        title: "隐私屏",
                        note: "对方屏幕盖黑，这边照常看到桌面",
                        enabled: viewModel.privacySupported,
                        isOn: viewModel.privacyState == P.privacyOn
                    ) { viewModel.togglePrivacy() }
                }
                if dark {
                    PanelToggle(
                        title: "熄屏",
                        note: "对方的显示器不出画面，断开后自动恢复",
                        enabled: viewModel.privacySupported,
                        isOn: viewModel.privacyState == P.privacyDisplaysOff
                    ) { viewModel.toggleDisplaysOff() }
                }
            }
        }
        if !viewModel.privacySupported || !(cover || dark) {
            PanelNote(text: "对方系统不支持隐私屏")
                .padding(.horizontal, 4)
        }
        if viewModel.can(P.capPrivacyImage) {
            PanelCard {
                PhotosPicker(selection: $pickedPhoto, matching: .images) {
                    HStack {
                        Text("隐私屏图片").foregroundStyle(.white)
                        Spacer()
                        Text(viewModel.hasPrivacyImage ? "更换" : "选择图片").foregroundStyle(PanelStyle.accentText)
                    }
                    .font(.system(size: 14))
                    .padding(.horizontal, 14)
                    .frame(minHeight: PanelStyle.rowHeight)
                    .contentShape(Rectangle())
                }
                .onChange(of: pickedPhoto) { item in
                    guard let item else { return }
                    pickedPhoto = nil
                    Task {
                        if let data = try? await item.loadTransferable(type: Data.self) {
                            await MainActor.run { viewModel.setPrivacyImage(data) }
                        }
                    }
                }
                if viewModel.hasPrivacyImage {
                    PanelRow(title: "恢复黑屏", goesOn: false, tint: .orange) { viewModel.setPrivacyImage(nil) }
                }
            }
        }
    }

    // MARK: 鼠标与键盘

    @ViewBuilder private var inputPage: some View {
        PanelHeading(text: "鼠标")
        PanelCard {
            PanelSlider(
                title: "指针速度",
                value: viewModel.mobilePrefs.pointerSensitivity,
                range: 0.25...2.5,
                step: 0.05,
                label: { String(format: "%.2f×", $0) }
            ) { viewModel.mobilePrefs.pointerSensitivity = $0 }
            PanelToggle(
                title: "自然滚动",
                note: "双指滑动时，画面跟着手指走",
                isOn: viewModel.mobilePrefs.naturalScroll
            ) { viewModel.mobilePrefs.naturalScroll.toggle() }
            PanelToggle(title: "震动反馈", isOn: viewModel.mobilePrefs.hapticFeedback) {
                viewModel.mobilePrefs.hapticFeedback.toggle()
            }
        }
        PanelHeading(text: "键盘")
        PanelCard {
            if viewModel.info.hostOS == P.osWindows {
                PanelToggle(title: "⌘ 与 Control 互换", isOn: viewModel.settings.swapCtrlCmd) {
                    viewModel.toggleSwapCmdCtrl()
                }
            }
            PanelRow(title: "释放所有按键", goesOn: false) { viewModel.releaseAllInput() }
        }
    }

    // MARK: 更多

    @ViewBuilder private var more: some View {
        PanelCard {
            PanelRow(title: "文件传输") { go(.files) }
            PanelRow(title: "网络状态", value: "\(viewModel.statsSnapshot.rttMs) ms") { go(.network) }
            PanelRow(title: "自动隐藏工具栏", value: viewModel.mobilePrefs.toolbarHiding.label) { go(.toolbar) }
        }
        PanelCard {
            PanelToggle(
                title: "剪贴板同步",
                enabled: !viewModel.isReconnecting,
                isOn: viewModel.settings.clipboard
            ) { viewModel.toggleClipboard() }
            PanelRow(title: "发送剪贴板文字", goesOn: false) { viewModel.sendClipboardNow() }
        }
        PanelCard {
            PanelToggle(title: "保持屏幕常亮", isOn: viewModel.mobilePrefs.keepScreenAwake) {
                viewModel.mobilePrefs.keepScreenAwake.toggle()
            }
        }
    }

    @ViewBuilder private var files: some View {
        PanelCard {
            PanelRow(title: "发送文件…", goesOn: false) {
                viewModel.showControlPanel = false
                DispatchQueue.main.asyncAfter(deadline: .now() + 0.2) { viewModel.showDocumentPicker = true }
            }
            PanelRow(title: "从对方下载…", goesOn: false) { viewModel.openRemoteFilesBrowser() }
            if viewModel.can(P.capFilePull) {
                PanelRow(title: "接收对方复制的文件", goesOn: false) { viewModel.pullRemoteCopiedFiles() }
            }
        }
        if !viewModel.transferRows.isEmpty {
            PanelCard {
                PanelRow(title: "取消所有传输", goesOn: false, tint: PanelStyle.danger) { viewModel.cancelAllTransfers() }
            }
        }
    }

    @ViewBuilder private var network: some View {
        let s = viewModel.statsSnapshot
        PanelCard {
            fact("往返延迟", "\(s.rttMs) ms")
            fact("画面", "\(s.width)×\(s.height)")
            fact("帧率", "\(s.fps) 帧")
            fact("码率", String(format: "%.1f Mbit/s", s.mbps))
            fact("编码", s.codecLabel)
            fact("传输", s.videoTcp ? "TCP" : "UDP")
            fact("对方", viewModel.info.hostName.isEmpty ? viewModel.info.peerIP : viewModel.info.hostName)
            fact("已连接", viewModel.formatElapsedDuration())
        }
        PanelCard {
            PanelToggle(title: "在画面旁显示统计", isOn: viewModel.showStats) { viewModel.showStats.toggle() }
        }
    }

    private func fact(_ name: String, _ value: String) -> some View {
        HStack {
            Text(name).foregroundStyle(.white)
            Spacer()
            Text(value).foregroundStyle(PanelStyle.secondary).monospacedDigit().lineLimit(1)
        }
        .font(.system(size: 13.5))
        .padding(.horizontal, 14)
        .frame(minHeight: 38)
        .accessibilityElement(children: .combine)
    }

    @ViewBuilder private var toolbar: some View {
        PanelCard {
            ForEach(ToolbarHiding.allCases) { h in
                PanelChoice(title: h.label, chosen: h == viewModel.mobilePrefs.toolbarHiding) {
                    viewModel.mobilePrefs.toolbarHiding = h
                }
            }
        }
        PanelNote(text: "收起后屏幕边上留一个小标签，点它工具栏就回来，几秒不用再自己收起。")
            .padding(.horizontal, 4)
    }
}
