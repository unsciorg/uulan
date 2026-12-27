import SwiftUI
import UulanAppleCore

/// This device as the computer's second screen (副屏): only the picture, all of the time. A tap
/// brings the rail out and puts it away, as over a video; with touches going to the computer a small
/// tab on the edge does. Nothing here explains: the rail says how things are (触控已关), the
/// arrangement is drawn, and an arrow marks the edge the pointer comes in by.
struct SecondScreenView: View {
    @ObservedObject var viewModel: SessionViewModel

    /// The panel beside the rail: 位置 or 设置, and what 设置 goes on to. Empty: closed.
    @State private var path: [ScreenPage] = []
    @State private var goingBack = false
    @State private var railOut = false
    @State private var railWork: DispatchWorkItem?
    @State private var lastTap = Date.distantPast
    @State private var entering = false
    @State private var enterWork: DispatchWorkItem?
    @State private var turning: Task<Void, Never>?
    @State private var cutoutOnRight = ScreenOrientation.cutoutOnRight

    private var railShown: Bool { railOut || !path.isEmpty }

    var body: some View {
        GeometryReader { safe in
            let insets = safe.safeAreaInsets
            GeometryReader { full in
                content(size: full.size, insets: insets)
                    .onAppear { follow(portrait: full.size.height > full.size.width) }
                    .onChange(of: full.size) {
                        cutoutOnRight = ScreenOrientation.cutoutOnRight
                        follow(portrait: $0.height > $0.width)
                    }
            }
            .ignoresSafeArea()
        }
        .environment(\.colorScheme, .dark)
        .onAppear(perform: showEntrance)
        .onDisappear {
            turning?.cancel()
            railWork?.cancel()
            enterWork?.cancel()
        }
        .onChange(of: viewModel.secondScreen?.portrait) { p in
            if let p { ScreenOrientation.startSession(upright: p) }
        }
        .onChange(of: viewModel.place?.side) { _ in showEntrance() }
        .onChange(of: viewModel.handsOffCount) { _ in tapped() }
    }

    // MARK: Coming and going

    /// Two fingers are one tap.
    private func tapped() {
        let again = Date().timeIntervalSince(lastTap) < 0.3
        lastTap = Date()
        guard !again else { return }
        if railOut { railOut = false } else { keepRailOut() }
    }

    /// Out for a few seconds after each use, longer while the panel is open.
    private func keepRailOut() {
        railWork?.cancel()
        railOut = true
        let work = DispatchWorkItem { railOut = false }
        railWork = work
        DispatchQueue.main.asyncAfter(deadline: .now() + 5, execute: work)
    }

    private func closePanel() {
        path = []
        keepRailOut()
    }

    /// Once the computer has the screen, and each time it was moved.
    private func showEntrance() {
        guard viewModel.place != nil else { return }
        enterWork?.cancel()
        entering = true
        let work = DispatchWorkItem { entering = false }
        enterWork = work
        DispatchQueue.main.asyncAfter(deadline: .now() + 7, execute: work)
    }

    /// An iPad was turned (or while it was connecting): the computer's display takes that shape, once
    /// it stays that way.
    private func follow(portrait: Bool) {
        guard OwnScreen.turnsWithDevice else { return }
        turning?.cancel()
        turning = Task { @MainActor in
            repeat {
                try? await Task.sleep(nanoseconds: 700_000_000)
            } while !Task.isCancelled && viewModel.isReconnecting
            if !Task.isCancelled {
                viewModel.changeSecondScreen(pending: "正在换方向…", done: "已换方向") { $0.portrait = portrait }
            }
        }
    }

    // MARK: Layers

    private func content(size: CGSize, insets: EdgeInsets) -> some View {
        let wide = size.width > size.height
        let margins = OwnScreen.margins(portrait: !wide)
        // As in a session that controls the computer (SessionControlsOverlay).
        let railInset = cutoutOnRight ? insets.trailing : 0
        let railWidth = QuickRail.sideWidth - (cutoutOnRight ? 14 : 0) + railInset
        let railHeight = QuickRail.bottomHeight + insets.bottom
        let panelWidth = min(340, max(300, size.width * 0.36))
        let edge: Alignment = wide ? .trailing : .bottom

        return ZStack(alignment: .topLeading) {
            Color.black
            RemoteDisplayRepresentable(viewModel: viewModel)
                .padding(margins)

            if entering, path.isEmpty, let place = viewModel.place {
                EntranceMark(text: place.enter, edge: place.entersBy)
                    .padding(10)
                    .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: alignment(place.entersBy))
                    .padding(margins)
                    .allowsHitTesting(false)
                    .transition(.opacity)
            }

            if let toast = viewModel.toastMessage, !toast.isEmpty {
                Text(toast)
                    .font(.system(size: 13, weight: .medium))
                    .foregroundStyle(.white)
                    .multilineTextAlignment(.center)
                    .padding(.horizontal, 14)
                    .padding(.vertical, 8)
                    .background(Color.black.opacity(0.84), in: RoundedRectangle(cornerRadius: 10))
                    .padding(.horizontal, 24)
                    .frame(width: max(0, size.width - (wide && !path.isEmpty ? railWidth + panelWidth : 0)))
                    .padding(.top, max(insets.top, 12) + 8)
                    .allowsHitTesting(false)
                    .transition(.opacity)
            }

            if !path.isEmpty {
                // A tap beside the panel puts it away, and only that.
                Color.black.opacity(0.001)
                    .contentShape(Rectangle())
                    .onTapGesture(perform: closePanel)
                    .accessibilityHidden(true)
            }

            if railShown {
                rail(horizontal: !wide)
                    .padding(.trailing, wide ? railInset : 0)
                    .padding(.vertical, wide ? 6 : 0)
                    .padding(.bottom, wide ? 0 : insets.bottom)
                    .frame(width: wide ? railWidth : size.width, height: wide ? size.height : railHeight)
                    .background(PanelStyle.rail)
                    .frame(width: size.width, height: size.height, alignment: edge)
                    .transition(.move(edge: wide ? .trailing : .bottom))
            } else if viewModel.inputOn {
                // Touches go to the computer: they can't bring the rail out.
                QuickRailHandle(horizontal: !wide) {
                    viewModel.triggerLightHaptic()
                    keepRailOut()
                }
                .padding(.trailing, wide ? railInset : 0)
                .padding(.bottom, wide ? 0 : max(insets.bottom - 8, 4))
                .frame(width: size.width, height: size.height, alignment: edge)
                .transition(.opacity)
            }

            if let page = path.last {
                panel(page)
                    .padding(.top, wide ? 4 : 6)
                    .frame(width: wide ? panelWidth : size.width, height: wide ? size.height : min(size.height * 0.5, 440))
                    .background(PanelStyle.ground)
                    .clipShape(RoundedCorners(radius: wide ? 0 : 18, corners: [.topLeft, .topRight]))
                    .padding(edge == .trailing ? .trailing : .bottom, wide ? railWidth : railHeight)
                    .frame(width: size.width, height: size.height, alignment: edge)
                    .transition(.move(edge: wide ? .trailing : .bottom).combined(with: .opacity))
            }
        }
        .frame(width: size.width, height: size.height, alignment: .topLeading)
        .animation(.easeOut(duration: 0.2), value: railShown)
        .animation(.easeOut(duration: 0.22), value: path.isEmpty)
        .animation(.easeInOut(duration: 0.25), value: entering)
        .animation(.easeInOut(duration: 0.18), value: viewModel.toastMessage)
    }

    private func alignment(_ e: SecondScreenPlace.Edge?) -> Alignment {
        switch e {
        case .left: return .leading
        case .right: return .trailing
        case .top: return .top
        case .bottom, nil: return .bottom
        }
    }

    private func rail(horizontal: Bool) -> some View {
        let layout = horizontal ? AnyLayout(HStackLayout(spacing: 0)) : AnyLayout(VStackLayout(spacing: 0))
        func button(
            _ symbol: String, _ label: String, active: Bool = false, tint: Color = .white, action: @escaping () -> Void
        ) -> RailButton {
            RailButton(symbol: symbol, label: label, horizontal: horizontal, active: active, tint: tint) {
                viewModel.triggerLightHaptic()
                keepRailOut()
                action()
            }
        }
        return layout {
            button("hand.tap", viewModel.inputOn ? "触控已开" : "触控已关", active: viewModel.inputOn) {
                viewModel.setInput(!viewModel.inputOn)
            }
            if (viewModel.place?.side ?? 0) != 0 {
                button("rectangle.split.2x1", "位置", active: path.first == .place) { toggle(.place) }
            }
            button("slider.horizontal.3", "设置", active: path.first == .settings) { toggle(.settings) }
            button("power", "结束", tint: PanelStyle.danger) { viewModel.disconnect() }
        }
        .contentShape(Rectangle())
    }

    private func toggle(_ page: ScreenPage) {
        goingBack = false
        path = path.first == page ? [] : [page]
    }

    private func go(_ page: ScreenPage) {
        goingBack = false
        withAnimation(.easeOut(duration: 0.2)) { path.append(page) }
    }

    private func back() {
        goingBack = true
        withAnimation(.easeOut(duration: 0.2)) { _ = path.removeLast() }
    }

    private func panel(_ page: ScreenPage) -> some View {
        VStack(spacing: 0) {
            PanelHeader(title: page.title, onBack: path.count > 1 ? back : nil)
            ScrollView(showsIndicators: false) {
                VStack(spacing: 10) {
                    switch page {
                    case .place: place
                    case .settings: settings
                    case .quality: quality
                    }
                }
                .padding(.horizontal, 12)
                .padding(.bottom, 14)
            }
        }
        .id(page)
        .transition(.asymmetric(
            insertion: .move(edge: goingBack ? .leading : .trailing).combined(with: .opacity),
            removal: .opacity
        ))
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .clipped()
        .accessibilityAction(.escape, closePanel)
    }

    // MARK: Pages

    /// A pick closes the panel: the arrow then shows the new way in.
    private var place: some View {
        PlacePicture(
            host: viewModel.info.hostName,
            sides: MobileBridge.secondScreenLabels.sides,
            current: Int(viewModel.place?.side ?? 0)
        ) { side in
            viewModel.triggerLightHaptic()
            viewModel.moveSecondScreen(to: side)
            path = []
            railOut = false
        }
        .padding(.top, 8)
    }

    @ViewBuilder private var settings: some View {
        let ready = !viewModel.isReconnecting
        let use = viewModel.secondScreen
        PanelHeading(text: "文字大小")
        PanelSegments(
            options: MobileBridge.secondScreenLabels.textSizes.map { .init(value: $0.id, title: $0.label) },
            selection: use?.text ?? "normal",
            enabled: ready
        ) { id in
            viewModel.changeSecondScreen(pending: "正在调整文字大小…", done: "已调整文字大小") { $0.text = id }
        }
        PanelCard {
            if ScreenOrientation.canRotate {
                PanelRow(title: "旋转屏幕", goesOn: false, enabled: ready) {
                    viewModel.changeSecondScreen(pending: "正在换方向…", done: "已换方向") { $0.portrait.toggle() }
                }
            }
            PanelRow(title: ScreenPage.quality.title, value: "\(viewModel.settings.fps)帧") { go(.quality) }
        }
    }

    @ViewBuilder private var quality: some View {
        let s = viewModel.settings
        let ready = !viewModel.isReconnecting
        PanelHeading(text: "帧率")
        PanelSegments(
            options: UulanConnectionSettings.fpsChoices.map { .init(value: $0, title: "\($0)帧") },
            selection: s.fps,
            enabled: ready
        ) { f in change { $0.fps = f } }
        PanelHeading(text: "画质")
        PanelSegments(
            options: UulanQuality.allCases.filter { $0 != .custom || s.quality == .custom }.map { .init(value: $0, title: $0.label) },
            selection: s.quality,
            enabled: ready
        ) { q in change { $0.quality = q } }
        PanelHeading(text: "编码")
        PanelSegments(
            options: UulanCodecPref.allCases.filter { $0 != .hevc || hevcDecodeSupported() }.map { .init(value: $0, title: $0.label) },
            selection: s.codec,
            enabled: ready
        ) { c in change { $0.codec = c } }
        if hevc444Supported() && s.codec != .h264 {
            PanelCard {
                PanelToggle(title: "4:4:4 清晰文字", enabled: ready, isOn: s.chroma444) { change { $0.chroma444.toggle() } }
            }
        }
        PanelNote(text: viewModel.statsText)
            .padding(.horizontal, 4)
    }

    private func change(_ edit: (inout UulanConnectionSettings) -> Void) {
        var s = viewModel.settings
        edit(&s)
        if s != viewModel.settings { viewModel.applySettings(s) }
    }
}

private enum ScreenPage: Hashable {
    case place, settings, quality

    var title: String {
        switch self {
        case .place: return "位置"
        case .settings: return "设置"
        case .quality: return "画质"
        }
    }
}

/// At the edge the computer's pointer comes in by: an arrow that goes its way, a few times.
private struct EntranceMark: View {
    let text: String
    let edge: SecondScreenPlace.Edge?

    @State private var on = false
    @Environment(\.accessibilityReduceMotion) private var still

    private var sideways: Bool { edge == .left || edge == .right }

    var body: some View {
        let layout = sideways ? AnyLayout(HStackLayout(spacing: 12)) : AnyLayout(VStackLayout(spacing: 6))
        layout {
            if edge == .left || edge == .top { arrow }
            Text(text)
                .font(.system(size: 16, weight: .medium))
                .foregroundStyle(.white)
            if edge == .right || edge == .bottom { arrow }
        }
        .padding(.horizontal, 18)
        .padding(.vertical, 12)
        .background(Color.black.opacity(0.84), in: RoundedRectangle(cornerRadius: 14, style: .continuous))
        .onAppear {
            guard !still else { return }
            withAnimation(.easeInOut(duration: 0.6).repeatCount(9, autoreverses: true)) { on = true }
        }
    }

    private var arrow: some View {
        let (name, dx, dy): (String, CGFloat, CGFloat) = {
            switch edge {
            case .left: return ("arrow.right", 1, 0)
            case .right: return ("arrow.left", -1, 0)
            case .top: return ("arrow.down", 0, 1)
            default: return ("arrow.up", 0, -1)
            }
        }()
        let by: CGFloat = still ? 0 : (on ? 3 : -5)
        return Image(systemName: name)
            .font(.system(size: 22, weight: .bold))
            .foregroundStyle(PanelStyle.accentText)
            .offset(x: dx * by, y: dy * by)
            .accessibilityHidden(true)
    }
}

/// The computer's own screen in the middle, the one with the keyboard; this one beside it. A tap on
/// an empty place moves it there.
private struct PlacePicture: View {
    let host: String
    let sides: [(code: Int, label: String)]
    let current: Int
    let onPick: (Int) -> Void

    private static let gap: CGFloat = 5

    var body: some View {
        // second_screen::Side::code: 1 right, 2 left, 3 above, 4 below.
        VStack(spacing: Self.gap) {
            spot(3)
            HStack(spacing: Self.gap) {
                spot(2)
                VStack(spacing: 5) {
                    Text(host)
                        .font(.system(size: 12, weight: .medium))
                        .lineLimit(1)
                    Image(systemName: "keyboard")
                        .font(.system(size: 13))
                        .foregroundStyle(PanelStyle.secondary)
                }
                .foregroundStyle(.white)
                .padding(.horizontal, 6)
                .frame(width: 100, height: 64)
                .background(PanelStyle.card, in: RoundedRectangle(cornerRadius: 8))
                .overlay(RoundedRectangle(cornerRadius: 8).stroke(Color.white.opacity(0.45), lineWidth: 1))
                spot(1)
            }
            spot(4)
        }
        .frame(maxWidth: .infinity)
    }

    private func spot(_ code: Int) -> some View {
        let here = code == current
        let label = sides.first { $0.code == code }?.label ?? ""
        let shape = RoundedRectangle(cornerRadius: 8)
        return Button { onPick(code) } label: {
            Text(here ? "这块屏" : "")
                .font(.system(size: 12, weight: .semibold))
                .foregroundStyle(.white)
                .frame(width: 80, height: 52)
                .background(here ? PanelStyle.accent : Color.white.opacity(0.03), in: shape)
                .overlay {
                    if !here {
                        shape.stroke(Color.white.opacity(0.4), style: StrokeStyle(lineWidth: 1, dash: [4, 3]))
                    }
                }
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .allowsHitTesting(!here)
        .accessibilityLabel(here ? "这块屏在\(label)" : "放到\(label)")
        .accessibilityAddTraits(here ? .isSelected : [])
    }
}
