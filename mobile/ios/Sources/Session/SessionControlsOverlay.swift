import SwiftUI
import UulanAppleCore

// MARK: - Session Controls Overlay

/// Everything over the picture: the quick rail, the 操作 panel, the mouse buttons, the keyboard dock,
/// and what only informs (stats, notices, transfers).
struct SessionControlsOverlay: View {
    @ObservedObject var viewModel: SessionViewModel

    @State private var keyboardHeight: CGFloat = 0
    @State private var dockHeight: CGFloat = 0
    /// A rail that hides itself is out for now (see ToolbarHiding).
    @State private var railOut = false
    @State private var railWork: DispatchWorkItem?
    @State private var cutoutOnRight = ScreenOrientation.cutoutOnRight

    var body: some View {
        GeometryReader { safe in
            let insets = safe.safeAreaInsets
            GeometryReader { full in
                content(Layout(
                    size: full.size,
                    insets: insets,
                    cutoutOnRight: cutoutOnRight,
                    railShown: railShown,
                    panelOpen: viewModel.showControlPanel,
                    dockOpen: viewModel.showKeyboard,
                    dockHeight: dockHeight,
                    keyboardHeight: viewModel.keyboardTab == .ime ? keyboardHeight : 0
                ))
            }
            .ignoresSafeArea()
        }
        .ignoresSafeArea(.keyboard)
    }

    // MARK: Where things go

    /// All in the coordinates of the whole screen.
    private struct Layout: Equatable {
        let size: CGSize
        let insets: EdgeInsets
        let cutoutOnRight: Bool
        let railShown: Bool
        let panelOpen: Bool
        let dockOpen: Bool
        let dockHeight: CGFloat
        let keyboardHeight: CGFloat

        var wide: Bool { size.width > size.height }

        /// The rail with the part of it under the screen's rounded edge or the camera.
        var railWidth: CGFloat { QuickRail.sideWidth - (cutoutOnRight ? 14 : 0) + railInset }
        var railInset: CGFloat { cutoutOnRight ? insets.trailing : 0 }
        var railHeight: CGFloat { QuickRail.bottomHeight + insets.bottom }

        var panelWidth: CGFloat { min(340, max(300, size.width * 0.36)) }
        var panelHeight: CGFloat { min(size.height * 0.58, 560) }

        /// What lies over the picture. The panel does not count sideways: it opens over the picture,
        /// which stays where it is.
        var coveredRight: CGFloat { wide && railShown && !dockOpen ? railWidth : 0 }
        var coveredBottom: CGFloat {
            if dockOpen { return dockHeight + keyboardHeight }
            if wide || !railShown { return 0 }
            return railHeight + (panelOpen ? panelHeight : 0)
        }

        /// The black beside the picture on the left.
        func leftMargin(streamSize: CGSize) -> CGFloat {
            let pw = max(streamSize.width, 16)
            let ph = max(streamSize.height, 9)
            guard size.width > 0, size.height > 0 else { return 0 }
            let w = pw * min(size.width / pw, size.height / ph)
            let centred = (size.width - w) / 2
            return coveredRight > 0 ? min(centred, max(0, size.width - coveredRight - w)) : centred
        }
    }

    private var railHides: Bool {
        switch viewModel.mobilePrefs.toolbarHiding {
        case .never: return false
        case .inGameMode: return viewModel.gameMode
        case .always: return true
        }
    }

    private var railShown: Bool { !railHides || railOut || viewModel.showControlPanel }

    /// Out for a few seconds after each use, longer while the panel is open.
    private func keepRailOut() {
        railWork?.cancel()
        guard railHides else { return }
        railOut = true
        let work = DispatchWorkItem { railOut = false }
        railWork = work
        DispatchQueue.main.asyncAfter(deadline: .now() + 5, execute: work)
    }

    // MARK: Layers

    private func content(_ l: Layout) -> some View {
        let margin = l.leftMargin(streamSize: viewModel.streamSize)
        // Beside the picture where there is black; a zoomed picture has none left.
        let statsBeside = viewModel.showStats && margin >= 72 && !viewModel.isZoomed

        return ZStack(alignment: .topLeading) {
            if statsBeside {
                statsColumn(l, width: margin)
            }

            if viewModel.inputMode == .trackpad, viewModel.mobilePrefs.showMouseButtons,
               !viewModel.viewOnly, !viewModel.showControlPanel {
                MouseButtonsOverlay(
                    viewModel: viewModel,
                    size: l.size,
                    coveredRight: l.wide ? l.railWidth : 0,
                    coveredBottom: l.coveredBottom
                )
            }

            topLine(l, showStats: viewModel.showStats && !statsBeside)
            toast(l, below: statsBeside ? 8 : 38)
            transfers(l)

            if viewModel.showControlPanel {
                // A tap beside the panel puts it away, and only that: it is not a click over there.
                Color.black.opacity(0.001)
                    .contentShape(Rectangle())
                    .onTapGesture { viewModel.showControlPanel = false }
                    .accessibilityHidden(true)
            }

            if !viewModel.showKeyboard {
                rail(l)
                panel(l)
            }

            if viewModel.showKeyboard {
                dock(l)
            }
        }
        .frame(width: l.size.width, height: l.size.height, alignment: .topLeading)
        .onAppear { report(l) }
        .onChange(of: l) { report($0) }
        .onChange(of: viewModel.showControlPanel) { open in
            if open { railWork?.cancel() } else { keepRailOut() }
        }
        .onReceive(NotificationCenter.default.publisher(for: UIDevice.orientationDidChangeNotification)) { _ in
            // The window has turned a moment after the device has.
            for wait in [0.05, 0.5] {
                DispatchQueue.main.asyncAfter(deadline: .now() + wait) {
                    cutoutOnRight = ScreenOrientation.cutoutOnRight
                }
            }
        }
        .onChange(of: l.size) { _ in cutoutOnRight = ScreenOrientation.cutoutOnRight }
        .onReceive(NotificationCenter.default.publisher(for: UIResponder.keyboardWillChangeFrameNotification)) { note in
            guard let rect = note.userInfo?[UIResponder.keyboardFrameEndUserInfoKey] as? CGRect else { return }
            keyboardHeight = max(0, UIScreen.main.bounds.height - rect.minY)
        }
        .onReceive(NotificationCenter.default.publisher(for: UIResponder.keyboardWillHideNotification)) { _ in
            keyboardHeight = 0
        }
        .animation(.easeOut(duration: 0.22), value: viewModel.showControlPanel)
        .animation(.easeOut(duration: 0.22), value: viewModel.showKeyboard)
        .animation(.easeOut(duration: 0.22), value: keyboardHeight)
        .animation(.easeOut(duration: 0.2), value: railShown)
        .animation(.easeInOut(duration: 0.18), value: viewModel.toastMessage)
        .animation(.easeInOut(duration: 0.18), value: viewModel.transferRows.isEmpty)
    }

    /// Tells the picture what covers it (after this view update: it is published).
    private func report(_ l: Layout) {
        DispatchQueue.main.async {
            if abs(viewModel.coveredRightPoints - l.coveredRight) > 0.5 { viewModel.coveredRightPoints = l.coveredRight }
            if abs(viewModel.coveredBottomPoints - l.coveredBottom) > 0.5 { viewModel.coveredBottomPoints = l.coveredBottom }
        }
    }

    @ViewBuilder private func rail(_ l: Layout) -> some View {
        if railShown {
            QuickRail(viewModel: viewModel, horizontal: !l.wide, onUse: keepRailOut)
                .padding(.trailing, l.wide ? l.railInset : 0)
                .padding(.vertical, l.wide ? 6 : 0)
                .padding(.bottom, l.wide ? 0 : l.insets.bottom)
                .frame(width: l.wide ? l.railWidth : l.size.width, height: l.wide ? l.size.height : l.railHeight)
                .background(PanelStyle.rail)
                .frame(width: l.size.width, height: l.size.height, alignment: l.wide ? .trailing : .bottom)
                .transition(.move(edge: l.wide ? .trailing : .bottom))
        } else {
            QuickRailHandle(horizontal: !l.wide) {
                viewModel.triggerLightHaptic()
                keepRailOut()
            }
            .padding(.trailing, l.wide ? l.railInset : 0)
            .padding(.bottom, l.wide ? 0 : max(l.insets.bottom - 8, 4))
            .frame(width: l.size.width, height: l.size.height, alignment: l.wide ? .trailing : .bottom)
            .transition(.opacity)
        }
    }

    @ViewBuilder private func panel(_ l: Layout) -> some View {
        if viewModel.showControlPanel {
            Group {
                if l.wide {
                    SessionPanel(viewModel: viewModel)
                        .padding(.vertical, 4)
                        .frame(width: l.panelWidth, height: l.size.height)
                        .background(PanelStyle.ground)
                        .padding(.trailing, l.railWidth)
                } else {
                    SessionPanel(viewModel: viewModel)
                        .padding(.top, 6)
                        .frame(width: l.size.width, height: l.panelHeight)
                        .background(PanelStyle.ground)
                        .clipShape(RoundedCorners(radius: 18, corners: [.topLeft, .topRight]))
                        .padding(.bottom, l.railHeight)
                }
            }
            .frame(width: l.size.width, height: l.size.height, alignment: l.wide ? .trailing : .bottom)
            .transition(.move(edge: l.wide ? .trailing : .bottom).combined(with: .opacity))
        }
    }

    private func dock(_ l: Layout) -> some View {
        KeyboardDock(
            viewModel: viewModel,
            upright: !l.wide,
            shortcutsHeight: l.wide ? l.size.height * 0.46 : min(320, l.size.height * 0.38),
            leading: l.insets.leading,
            trailing: l.insets.trailing
        )
        .padding(.bottom, l.keyboardHeight > 0 ? 0 : l.insets.bottom)
        .background(PanelStyle.ground.opacity(l.keyboardHeight > 0 ? 0 : 1))
        .background(GeometryReader { g in
            Color.clear
                .onAppear { dockHeight = g.size.height }
                .onChange(of: g.size.height) { dockHeight = $0 }
        })
        .padding(.bottom, l.keyboardHeight)
        .frame(width: l.size.width, height: l.size.height, alignment: .bottom)
        .transition(.move(edge: .bottom).combined(with: .opacity))
    }

    private func topLine(_ l: Layout, showStats: Bool) -> some View {
        HStack(alignment: .top, spacing: 8) {
            if showStats && !viewModel.statsText.isEmpty {
                Text(viewModel.statsText)
                    .font(.system(size: 11.5, weight: .medium).monospacedDigit())
                    .lineLimit(1)
                    .minimumScaleFactor(0.7)
                    .foregroundStyle(.white)
                    .padding(.horizontal, 10)
                    .padding(.vertical, 5)
                    .background(Color.black.opacity(0.62), in: Capsule())
                    .allowsHitTesting(false)
            }
            Spacer(minLength: 0)
            // (Sideways, an open panel or keyboard leaves no room for it.)
            if viewModel.zoomScale > 1.05, !l.wide || !(l.panelOpen || l.dockOpen) {
                Button { viewModel.onShowWhole?() } label: {
                    Label(
                        String(format: "%.1f×", viewModel.zoomScale),
                        systemImage: "arrow.down.right.and.arrow.up.left"
                    )
                    .font(.system(size: 12, weight: .medium).monospacedDigit())
                    .foregroundStyle(.white)
                    .padding(.horizontal, 11)
                    .frame(height: 30)
                    .background(Color.black.opacity(0.62), in: Capsule())
                    .padding(5)
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .accessibilityLabel("完整显示")
            }
        }
        .padding(.top, l.wide ? 6 : max(l.insets.top, 8))
        .padding(.leading, max(l.insets.leading, 12))
        .padding(.trailing, l.wide ? max(l.coveredRight, l.insets.trailing, 12) + 6 : 8)
        .frame(width: l.size.width)
    }

    @ViewBuilder private func toast(_ l: Layout, below: CGFloat) -> some View {
        if let text = viewModel.toastMessage, !text.isEmpty {
            let covered = l.wide ? (l.panelOpen ? l.railWidth + l.panelWidth : l.coveredRight) : 0
            Text(text)
                .font(.system(size: 13, weight: .medium))
                .foregroundStyle(.white)
                .multilineTextAlignment(.center)
                .padding(.horizontal, 14)
                .padding(.vertical, 8)
                .background(Color.black.opacity(0.84), in: RoundedRectangle(cornerRadius: 10))
                .padding(.horizontal, 24)
                .frame(width: max(0, l.size.width - covered))
                .padding(.top, max(l.insets.top, 12) + below)
                .allowsHitTesting(false)
                .transition(.opacity)
        }
    }

    @ViewBuilder private func transfers(_ l: Layout) -> some View {
        if !viewModel.transferRows.isEmpty {
            TransferBarOverlay(rows: viewModel.transferRows) { viewModel.cancelTransfer(dir: $0) }
                .padding(.horizontal, 16)
                .padding(.trailing, l.coveredRight)
                .padding(.bottom, max(l.coveredBottom, l.insets.bottom, 8) + 6)
                .frame(width: l.size.width, height: l.size.height, alignment: .bottom)
        }
    }

    private func statsColumn(_ l: Layout, width: CGFloat) -> some View {
        let s = viewModel.statsSnapshot
        var lines = [
            viewModel.formatElapsedDuration(),
            "\(s.fps) fps",
            String(format: "%.1f Mbps", s.mbps),
            "RTT \(s.rttMs)ms",
        ]
        if s.height > 0 { lines.append("\(s.width)×\(s.height)") }
        if !s.codecLabel.isEmpty { lines.append(s.codecLabel) }
        // In the corner above the camera, clear of the screen's rounding.
        let inset: CGFloat = 16

        return VStack(alignment: .leading, spacing: 2.5) {
            ForEach(lines, id: \.self) { line in
                Text(line)
                    .font(.system(size: 10, design: .monospaced))
                    .foregroundStyle(Color.white.opacity(0.85))
                    .lineLimit(1)
                    .minimumScaleFactor(0.7)
            }
        }
        .frame(width: max(0, width - inset - 4), alignment: .leading)
        .padding(.leading, inset)
        .padding(.top, 24)
        .allowsHitTesting(false)
    }
}

struct RoundedCorners: Shape {
    let radius: CGFloat
    let corners: UIRectCorner

    func path(in rect: CGRect) -> Path {
        Path(UIBezierPath(
            roundedRect: rect,
            byRoundingCorners: corners,
            cornerRadii: CGSize(width: radius, height: radius)
        ).cgPath)
    }
}

// MARK: - Bottom Translucent Transfer Bar

struct TransferBarOverlay: View {
    let rows: [TransferRowModel]
    let onCancel: (String) -> Void

    var body: some View {
        VStack(spacing: 8) {
            ForEach(rows) { row in
                VStack(alignment: .leading, spacing: 5) {
                    HStack(spacing: 10) {
                        Text(row.title)
                            .font(.system(size: 13, weight: .medium))
                            .foregroundStyle(.white)
                            .lineLimit(1)
                            .truncationMode(.middle)
                        Spacer()
                        Button {
                            onCancel(row.dir)
                        } label: {
                            Text(row.cancelling ? "正在取消" : "取消")
                                .font(.system(size: 12, weight: .medium))
                                .padding(.horizontal, 10)
                                .padding(.vertical, 4)
                                .background(Color.white.opacity(row.cancelling ? 0.08 : 0.16), in: RoundedRectangle(cornerRadius: 6))
                                .foregroundStyle(row.cancelling ? Color.white.opacity(0.45) : .white)
                        }
                        .disabled(row.cancelling)
                    }

                    if let fraction = row.fraction {
                        ProgressView(value: max(0, min(1, fraction)))
                            .progressViewStyle(.linear)
                            .tint(.accentColor)
                    } else {
                        ProgressView()
                            .progressViewStyle(.linear)
                            .tint(.accentColor)
                    }

                    Text(row.detail)
                        .font(.system(size: 11).monospacedDigit())
                        .foregroundStyle(Color.white.opacity(0.65))
                        .lineLimit(1)
                        .truncationMode(.tail)
                }
            }
        }
        .padding(.horizontal, 14)
        .padding(.vertical, 10)
        .frame(maxWidth: 460)
        .background(Color(white: 0.08).opacity(0.90), in: RoundedRectangle(cornerRadius: 12))
        .overlay(
            RoundedRectangle(cornerRadius: 12)
                .stroke(Color.white.opacity(0.16), lineWidth: 0.5)
        )
        .environment(\.colorScheme, .dark)
    }
}
