import PhotosUI
import SwiftUI
import UulanAppleCore

// MARK: - Session Controls Overlay (Left Margin Stats, Right Quick Rail, Sidebar, Floating Ball, Transfer Bar)

struct SessionControlsOverlay: View {
    @ObservedObject var viewModel: SessionViewModel

    @State private var ballEdgeIsRight = true
    @State private var ballVerticalFraction: CGFloat = 0.42
    @State private var dragOffset: CGSize = .zero
    @State private var bottomBarHeight: CGFloat = 0
    @State private var keyboardHeight: CGFloat = 0

    private let railWidth: CGFloat = 68
    /// Landscape: the quick rail is folded into a small tab on the right edge.
    @AppStorage("quickRailCollapsed") private var railCollapsed = false

    var body: some View {
        GeometryReader { geo in
            let isLandscape = geo.size.width > geo.size.height
            let sidebarWidth = sidebarWidth(for: geo.size)
            // The picture moves aside for the open rail where there is room; the folded tab
            // floats over it.
            let effectiveCoveredRight: CGFloat = viewModel.showControlPanel
                ? sidebarWidth
                : (isLandscape && !railCollapsed ? railWidth + geo.safeAreaInsets.trailing : 0)
            let leftMarginPt = leftMarginWidth(
                viewSize: geo.size,
                streamSize: viewModel.streamSize,
                coveredRight: effectiveCoveredRight
            )
            let showLeftMarginStats = viewModel.showStats && leftMarginPt >= 68

            ZStack {
                // Left-margin vertical telemetry (when horizontal black margin >= 68pt)
                if showLeftMarginStats {
                    leftMarginStatsColumn(
                        geo: geo,
                        marginWidth: leftMarginPt
                    )
                    .allowsHitTesting(false)
                }

                // Top stats pill (fallback) & zoom reset pill
                VStack(spacing: 0) {
                    HStack(alignment: .top, spacing: 8) {
                        if viewModel.showStats && !showLeftMarginStats && !viewModel.statsText.isEmpty {
                            Text(viewModel.statsText)
                                .font(.system(size: 11.5, weight: .medium).monospacedDigit())
                                .foregroundStyle(.white)
                                .padding(.horizontal, 10)
                                .padding(.vertical, 5)
                                .background(Color.black.opacity(0.62), in: Capsule())
                                .overlay(Capsule().stroke(Color.white.opacity(0.16), lineWidth: 0.5))
                                .allowsHitTesting(false)
                        }

                        Spacer()

                        if viewModel.zoomScale > 1.05 {
                            Button {
                                viewModel.onResetZoom?()
                            } label: {
                                Label(String(format: "%.1fx 还原", viewModel.zoomScale), systemImage: "arrow.down.right.and.arrow.up.left")
                                    .font(.system(size: 11.5, weight: .medium).monospacedDigit())
                                    .foregroundStyle(.white)
                                    .padding(.horizontal, 10)
                                    .padding(.vertical, 5)
                                    .background(Color.black.opacity(0.68), in: Capsule())
                                    .overlay(Capsule().stroke(Color.white.opacity(0.18), lineWidth: 0.5))
                            }
                        }
                    }
                    .padding(.top, max(geo.safeAreaInsets.top, 8) + 4)
                    .padding(.leading, max(geo.safeAreaInsets.leading, 12))
                    .padding(.trailing, max(geo.safeAreaInsets.trailing, 12) + effectiveCoveredRight)

                    Spacer()
                }
                .ignoresSafeArea()

                // Centered click-through toast (avoids right rail/sidebar)
                if let toast = viewModel.toastMessage, !toast.isEmpty {
                    VStack {
                        Text(toast)
                            .font(.system(size: 13, weight: .medium))
                            .foregroundStyle(.white)
                            .multilineTextAlignment(.center)
                            .padding(.horizontal, 14)
                            .padding(.vertical, 8)
                            .background(Color.black.opacity(0.84), in: RoundedRectangle(cornerRadius: 10))
                            .overlay(
                                RoundedRectangle(cornerRadius: 10)
                                    .stroke(Color.white.opacity(0.16), lineWidth: 0.5)
                            )
                            .padding(.top, max(geo.safeAreaInsets.top, 12) + (showLeftMarginStats ? 8 : 38))
                            .padding(.leading, 24)
                            .padding(.trailing, 24 + effectiveCoveredRight)
                        Spacer()
                    }
                    .ignoresSafeArea()
                    .allowsHitTesting(false)
                    .transition(.opacity)
                }

                // Bottom transfer bar & optional soft keyboard modifier bar
                VStack(spacing: 8) {
                    Spacer()

                    if !viewModel.transferRows.isEmpty {
                        TransferBarOverlay(
                            rows: viewModel.transferRows,
                            onCancel: { dir in viewModel.cancelTransfer(dir: dir) }
                        )
                        .padding(.horizontal, 16)
                    }

                    if viewModel.showKeyboard || viewModel.showModifierBar {
                        SoftKeyboardBar(viewModel: viewModel)
                            .padding(.horizontal, 10)
                    }
                }
                .background(
                    GeometryReader { barGeo in
                        Color.clear
                            .onAppear { bottomBarHeight = barGeo.size.height }
                            .onChange(of: barGeo.size.height) { next in bottomBarHeight = next }
                    }
                )
                .padding(.trailing, effectiveCoveredRight)
                .padding(.bottom, max(geo.safeAreaInsets.bottom, 8) + 6)

                if viewModel.showVirtualMouse && viewModel.inputMode == .directTouch && !viewModel.gameMode {
                    VStack {
                        Spacer()
                        HStack {
                            VirtualMouseOverlay(
                                onMoveDelta: { delta, dt in viewModel.onVirtualMouseMove?(delta, dt) },
                                onButton: { btn, down in viewModel.onVirtualMouseButton?(btn, down) },
                                onWheel: { dy in viewModel.onVirtualMouseWheel?(dy) }
                            )
                            Spacer()
                        }
                    }
                    .padding(.leading, max(geo.safeAreaInsets.leading, 12))
                    .padding(.bottom, max(geo.safeAreaInsets.bottom, 12) + bottomBarHeight + 12)
                }

                // Landscape: see-through quick rail on the right edge, or its folded tab
                // Portrait: edge-snapping floating ball (when sidebar collapsed)
                if !viewModel.showControlPanel {
                    if isLandscape {
                        HStack(spacing: 0) {
                            Spacer()
                            if railCollapsed {
                                QuickRailHandle {
                                    viewModel.triggerLightHaptic()
                                    railCollapsed = false
                                }
                            } else {
                                RightQuickRail(viewModel: viewModel, width: railWidth) {
                                    viewModel.triggerLightHaptic()
                                    railCollapsed = true
                                }
                            }
                        }
                        .padding(.trailing, geo.safeAreaInsets.trailing)
                        .padding(.vertical, max(geo.safeAreaInsets.top, geo.safeAreaInsets.bottom, 8))
                        .ignoresSafeArea()
                    } else {
                        floatingBall(in: geo)
                    }
                }

                // Right-docked compact sidebar control panel (stays open until user taps "收起")
                if viewModel.showControlPanel {
                    HStack(spacing: 0) {
                        Spacer()
                        SessionControlSidebar(
                            viewModel: viewModel,
                            width: sidebarWidth,
                            safeInsets: geo.safeAreaInsets,
                            keyboardHeight: keyboardHeight
                        )
                    }
                    .ignoresSafeArea()
                    .transition(.move(edge: .trailing).combined(with: .opacity))
                }
            }
            .onAppear {
                syncCoveredRight(effectiveCoveredRight)
                syncCoveredBottom()
            }
            .onChange(of: effectiveCoveredRight) { next in
                syncCoveredRight(next)
            }
            .onChange(of: bottomBarHeight) { _ in syncCoveredBottom() }
            .onChange(of: keyboardHeight) { _ in syncCoveredBottom() }
            .onReceive(NotificationCenter.default.publisher(for: UIResponder.keyboardWillChangeFrameNotification)) { note in
                if let rect = note.userInfo?[UIResponder.keyboardFrameEndUserInfoKey] as? CGRect {
                    let screenH = UIScreen.main.bounds.height
                    keyboardHeight = max(0, screenH - rect.minY)
                }
            }
            .onReceive(NotificationCenter.default.publisher(for: UIResponder.keyboardWillHideNotification)) { _ in
                keyboardHeight = 0
            }
            .animation(.easeInOut(duration: 0.2), value: viewModel.showControlPanel)
            .animation(.easeInOut(duration: 0.18), value: viewModel.toastMessage)
            .animation(.easeInOut(duration: 0.18), value: viewModel.transferRows.isEmpty)
        }
    }

    private func syncCoveredRight(_ value: CGFloat) {
        if abs(viewModel.coveredRightPoints - value) > 0.5 {
            DispatchQueue.main.async {
                viewModel.coveredRightPoints = value
            }
        }
    }

    private func syncCoveredBottom() {
        let hasBar = viewModel.showKeyboard || viewModel.showModifierBar
        let total = (hasBar ? bottomBarHeight : 0) + (viewModel.showKeyboard ? keyboardHeight : 0)
        if abs(viewModel.coveredBottomPoints - total) > 0.5 {
            DispatchQueue.main.async {
                viewModel.coveredBottomPoints = total
            }
        }
    }

    private func sidebarWidth(for size: CGSize) -> CGFloat {
        if size.width > size.height {
            return min(260, max(220, size.width * 0.36))
        } else {
            return min(280, max(230, size.width * 0.72))
        }
    }

    private func leftMarginWidth(viewSize: CGSize, streamSize: CGSize, coveredRight: CGFloat) -> CGFloat {
        let vw = viewSize.width
        let vh = viewSize.height
        guard vw > 0, vh > 0 else { return 0 }
        let pw = max(streamSize.width, 16)
        let ph = max(streamSize.height, 9)
        let scale = min(vw / pw, vh / ph)
        let w = pw * scale
        let centeredX = (vw - w) / 2
        return coveredRight > 0 ? min(centeredX, max(0, vw - coveredRight - w)) : centeredX
    }

    private func leftMarginStatsColumn(geo: GeometryProxy, marginWidth: CGFloat) -> some View {
        let s = viewModel.statsSnapshot
        let resTag = s.height > 0 ? "\(s.height)P" : (s.width > 0 ? "\(s.width)×\(s.height)" : "")
        var lines: [String] = [
            viewModel.formatElapsedDuration(),
            "UDP LAN",
            "\(s.fps) fps",
            String(format: "%.1f Mbps", s.mbps),
            "RTT \(s.rttMs)ms",
        ]
        if !resTag.isEmpty { lines.append(resTag) }
        if !s.codecLabel.isEmpty { lines.append(s.codecLabel) }

        return VStack(alignment: .leading, spacing: 0) {
            VStack(alignment: .leading, spacing: 2.5) {
                ForEach(Array(lines.enumerated()), id: \.offset) { _, line in
                    Text(line)
                        .font(.system(size: 10, weight: .regular, design: .monospaced))
                        .foregroundStyle(Color.white.opacity(0.85))
                        .lineLimit(1)
                }
            }
            .frame(width: max(0, marginWidth - max(geo.safeAreaInsets.leading, 10) - 4), alignment: .leading)
            .padding(.leading, max(geo.safeAreaInsets.leading, 10))
            .padding(.trailing, 4)
            .padding(.top, max(geo.safeAreaInsets.top, 16))

            Spacer()
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .ignoresSafeArea()
    }

    private func floatingBall(in geo: GeometryProxy) -> some View {
        let size: CGFloat = 44
        let minX = max(geo.safeAreaInsets.leading, 8) + size / 2
        let maxX = geo.size.width - max(geo.safeAreaInsets.trailing, 8) - size / 2
        let minY = max(geo.safeAreaInsets.top, 16) + size / 2 + 28
        let maxY = max(minY + 1, geo.size.height - max(geo.safeAreaInsets.bottom, 16) - size / 2 - 56)

        let baseX = ballEdgeIsRight ? maxX : minX
        let baseY = minY + (maxY - minY) * ballVerticalFraction

        let curX = min(max(baseX + dragOffset.width, minX), maxX)
        let curY = min(max(baseY + dragOffset.height, minY), maxY)

        return Button {
            viewModel.triggerLightHaptic()
            viewModel.showControlPanel = true
        } label: {
            ZStack {
                Circle()
                    .fill(Color(white: 0.12).opacity(0.88))
                    .overlay(Circle().stroke(Color.white.opacity(0.24), lineWidth: 0.75))
                    .shadow(color: .black.opacity(0.45), radius: 6, x: 0, y: 2)
                Image(systemName: "line.3.horizontal")
                    .font(.system(size: 16, weight: .semibold))
                    .foregroundStyle(.white)
            }
            .frame(width: size, height: size)
        }
        .position(x: curX, y: curY)
        .gesture(
            DragGesture(minimumDistance: 6)
                .onChanged { value in
                    dragOffset = value.translation
                }
                .onEnded { value in
                    let finalX = baseX + value.translation.width
                    let finalY = min(max(baseY + value.translation.height, minY), maxY)
                    withAnimation(.spring(response: 0.28, dampingFraction: 0.8)) {
                        ballEdgeIsRight = finalX >= geo.size.width / 2
                        ballVerticalFraction = (finalY - minY) / max(1, maxY - minY)
                        dragOffset = .zero
                    }
                }
        )
    }
}

// MARK: - Landscape Right Quick Rail (Multi-Display Swipe + 4 Quick Actions)

/// A rectangle rounded on its leading side only: a panel docked to the trailing edge.
private struct LeadingRoundedShape: Shape {
    var radius: CGFloat

    func path(in rect: CGRect) -> Path {
        Path(UIBezierPath(
            roundedRect: rect,
            byRoundingCorners: [.topLeft, .bottomLeft],
            cornerRadii: CGSize(width: radius, height: radius)
        ).cgPath)
    }
}

/// The landscape quick rail folded away: a small see-through tab on the right edge.
private struct QuickRailHandle: View {
    let onExpand: () -> Void

    var body: some View {
        Button(action: onExpand) {
            Image(systemName: "chevron.left")
                .font(.system(size: 14, weight: .semibold))
                .foregroundStyle(.white)
                .frame(width: 24, height: 76)
                .background(Color.black.opacity(0.5), in: LeadingRoundedShape(radius: 12))
                .overlay(LeadingRoundedShape(radius: 12).stroke(Color.white.opacity(0.18), lineWidth: 0.5))
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityLabel("展开快捷栏")
    }
}

/// A see-through panel on the right edge (the picture shows through), folded into
/// QuickRailHandle by its last button.
private struct RightQuickRail: View {
    @ObservedObject var viewModel: SessionViewModel
    let width: CGFloat
    let onCollapse: () -> Void

    @State private var swipeTriggered = false

    private var displays: [RemoteDisplay] { viewModel.info.displays }
    private var currentIndex: Int {
        displays.firstIndex(where: { $0.id == viewModel.info.displayId }) ?? 0
    }

    var body: some View {
        VStack(spacing: 2) {
            if displays.count > 1 {
                Button {
                    viewModel.switchDisplayBySwipe(deltaY: -64)
                } label: {
                    HStack(spacing: 3) {
                        ForEach(Array(displays.indices), id: \.self) { idx in
                            Circle()
                                .fill(idx == currentIndex ? Color.white : Color.white.opacity(0.4))
                                .frame(width: idx == currentIndex ? 6 : 4, height: idx == currentIndex ? 6 : 4)
                        }
                        Text("\(currentIndex + 1)/\(displays.count) ↕")
                            .font(.system(size: 10, weight: .medium).monospacedDigit())
                            .foregroundStyle(Color.white.opacity(0.8))
                    }
                    .padding(.vertical, 5)
                    .padding(.horizontal, 4)
                    .background(Color.white.opacity(0.08), in: RoundedRectangle(cornerRadius: 8))
                }
                .buttonStyle(.plain)
            }

            railButton(
                systemName: "slider.horizontal.3",
                label: "操作",
                active: false
            ) {
                viewModel.triggerLightHaptic()
                viewModel.showControlPanel = true
            }

            railButton(
                systemName: "keyboard",
                label: "键盘",
                active: viewModel.showKeyboard || viewModel.showModifierBar
            ) {
                viewModel.triggerLightHaptic()
                if viewModel.showKeyboard || viewModel.showModifierBar {
                    viewModel.showKeyboard = false
                    viewModel.showModifierBar = false
                } else {
                    viewModel.showModifierBar = true
                    viewModel.showKeyboard = true
                }
            }

            railButton(
                systemName: "desktopcomputer",
                label: "显示桌面",
                active: false
            ) {
                viewModel.sendShowDesktop()
            }

            railButton(
                systemName: "rectangle.3.group",
                label: "展示所有\n窗口",
                active: false
            ) {
                viewModel.sendShowAllWindows()
            }


            Button(action: onCollapse) {
                HStack(spacing: 2) {
                    Text("收起")
                    Image(systemName: "chevron.right")
                }
                .font(.system(size: 11, weight: .medium))
                .foregroundStyle(Color.white.opacity(0.8))
                .frame(maxWidth: .infinity)
                .padding(.vertical, 6)
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
        }
        .padding(.vertical, 6)
        .padding(.horizontal, 4)
        .frame(width: width)
        .background(Color.black.opacity(0.5), in: LeadingRoundedShape(radius: 16))
        .overlay(LeadingRoundedShape(radius: 16).stroke(Color.white.opacity(0.18), lineWidth: 0.5))
        .contentShape(Rectangle())
        .highPriorityGesture(
            DragGesture(minimumDistance: 12)
                .onChanged { value in
                    guard displays.count > 1, !swipeTriggered else { return }
                    let dy = value.translation.height
                    if abs(dy) >= 48 {
                        swipeTriggered = true
                        viewModel.switchDisplayBySwipe(deltaY: dy)
                    }
                }
                .onEnded { _ in
                    swipeTriggered = false
                }
        )
    }

    private func railButton(
        systemName: String,
        label: String,
        active: Bool,
        action: @escaping () -> Void
    ) -> some View {
        Button(action: action) {
            VStack(spacing: 5) {
                Image(systemName: systemName)
                    .font(.system(size: 19, weight: .regular))
                    .foregroundStyle(active ? .white : Color.white.opacity(0.9))
                Text(label)
                    .font(.system(size: 11, weight: .regular))
                    .lineSpacing(1.5)
                    .multilineTextAlignment(.center)
                    .foregroundStyle(active ? .white : Color.white.opacity(0.85))
                    .lineLimit(2)
            }
            .frame(maxWidth: .infinity)
            .padding(.vertical, 8)
            .background(active ? Color.white.opacity(0.2) : Color.clear, in: RoundedRectangle(cornerRadius: 12))
        }
        .buttonStyle(.plain)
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

// MARK: - Right Compact Control Sidebar (Stays open until user taps "收起")

struct SessionControlSidebar: View {
    @ObservedObject var viewModel: SessionViewModel
    let width: CGFloat
    let safeInsets: EdgeInsets
    let keyboardHeight: CGFloat

    @State private var combos: [UulanRemoteCombo] = []
    @State private var showCombos = false
    @State private var pickedPrivacyPhoto: PhotosPickerItem?

    private var codecDetailLabel: String {
        ViewerCodecLabel.label(hevc: viewModel.info.hevc, chroma444: viewModel.info.chroma444)
    }

    var body: some View {
        VStack(spacing: 0) {
            // Header with explicit collapse button
            HStack(spacing: 8) {
                VStack(alignment: .leading, spacing: 2) {
                    Text("控制面板")
                        .font(.system(size: 16, weight: .semibold))
                        .foregroundStyle(.white)
                    Text("\(viewModel.info.hostName.isEmpty ? viewModel.info.peerIP : viewModel.info.hostName) · \(codecDetailLabel)")
                        .font(.system(size: 11).monospacedDigit())
                        .foregroundStyle(Color.white.opacity(0.65))
                        .lineLimit(1)
                }

                Spacer()

                Button {
                    viewModel.triggerLightHaptic()
                    viewModel.showControlPanel = false
                } label: {
                    HStack(spacing: 4) {
                        Text("收起")
                            .font(.system(size: 12, weight: .medium))
                        Image(systemName: "chevron.right")
                            .font(.system(size: 11, weight: .semibold))
                    }
                    .foregroundStyle(.white)
                    .padding(.horizontal, 10)
                    .padding(.vertical, 6)
                    .background(Color.white.opacity(0.14), in: RoundedRectangle(cornerRadius: 8))
                }
            }
            .padding(.horizontal, 12)
            .padding(.top, max(safeInsets.top, 10) + 2)
            .padding(.bottom, 8)

            Divider().overlay(Color.white.opacity(0.12))

            ScrollView(.vertical, showsIndicators: false) {
                VStack(alignment: .leading, spacing: 12) {
                    quickSection
                    if viewModel.info.displays.count > 1 {
                        displaysSection
                    }
                    streamSection
                    advancedSection
                    combosSection
                    filesSection

                    Button(role: .destructive) {
                        viewModel.showControlPanel = false
                        viewModel.disconnect()
                    } label: {
                        Label("断开连接", systemImage: "power")
                            .font(.system(size: 14, weight: .semibold))
                            .frame(maxWidth: .infinity)
                            .padding(.vertical, 10)
                            .background(Color.red.opacity(0.24), in: RoundedRectangle(cornerRadius: 10))
                            .foregroundStyle(Color(red: 1.0, green: 0.55, blue: 0.55))
                    }
                    .padding(.top, 4)
                }
                .padding(.horizontal, 10)
                .padding(.top, 10)
                .padding(.bottom, max(safeInsets.bottom, keyboardHeight, 12) + 8)
            }
        }
        .padding(.trailing, max(safeInsets.trailing, 0))
        .frame(width: width)
        .frame(maxHeight: .infinity)
        .background(Color(red: 0.08, green: 0.09, blue: 0.12).opacity(0.96))
        .clipShape(RoundedRectangle(cornerRadius: 16, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: 16, style: .continuous)
                .stroke(Color.white.opacity(0.12), lineWidth: 0.5)
        )
        .environment(\.colorScheme, .dark)
        .onAppear {
            combos = MobileBridge.combos(hostOS: viewModel.info.hostOS)
        }
    }

    private var quickSection: some View {
        sidebarGroup("快速操作") {
            Picker("操控模式", selection: $viewModel.inputMode) {
                ForEach(TouchInputMode.allCases) { mode in
                    Text(mode.shortLabel).tag(mode)
                }
            }
            .pickerStyle(.segmented)
            .padding(.horizontal, 10)
            .padding(.vertical, 8)

            VStack(alignment: .leading, spacing: 4) {
                HStack {
                    Text("指针灵敏度")
                        .font(.system(size: 13))
                    Spacer()
                    Text(String(format: "%.2fx", viewModel.mobilePrefs.pointerSensitivity))
                        .font(.system(size: 12).monospacedDigit())
                        .foregroundStyle(Color.accentColor)
                }
                Slider(value: $viewModel.mobilePrefs.pointerSensitivity, in: 0.25...2.5, step: 0.05)
            }
            .padding(.horizontal, 10)
            .padding(.vertical, 6)

            Toggle("自然滚轮", isOn: $viewModel.mobilePrefs.naturalScroll)
                .font(.system(size: 13))
                .padding(.horizontal, 10)
                .padding(.vertical, 5)

            Toggle("键盘与修饰键条", isOn: Binding(
                get: { viewModel.showKeyboard || viewModel.showModifierBar },
                set: { on in
                    viewModel.showKeyboard = on
                    viewModel.showModifierBar = on
                }
            ))
            .font(.system(size: 13))
            .padding(.horizontal, 10)
            .padding(.vertical, 5)

            if viewModel.inputMode == .directTouch {
                Toggle("虚拟鼠标浮窗", isOn: $viewModel.showVirtualMouse)
                    .font(.system(size: 13))
                    .padding(.horizontal, 10)
                    .padding(.vertical, 5)
            }

            if viewModel.zoomScale > 1.02 {
                sidebarActionRow(
                    title: String(format: "重置缩放（%.1fx）", viewModel.zoomScale),
                    icon: "arrow.down.right.and.arrow.up.left"
                ) {
                    viewModel.onResetZoom?()
                }
            }
        }
    }

    private var displaysSection: some View {
        sidebarGroup("显示器切换") {
            ForEach(Array(viewModel.info.displays.enumerated()), id: \.element.id) { idx, d in
                Button {
                    viewModel.switchDisplay(to: d.id)
                } label: {
                    HStack {
                        VStack(alignment: .leading, spacing: 1) {
                            Text(d.name.isEmpty ? "显示屏 \(idx + 1)" : "显示屏 \(idx + 1) (\(d.name))")
                                .font(.system(size: 13))
                                .foregroundStyle(.white)
                                .lineLimit(1)
                            Text("\(d.width)×\(d.height)\(d.main ? "（主）" : "")")
                                .font(.system(size: 11))
                                .foregroundStyle(.secondary)
                        }
                        Spacer()
                        if d.id == viewModel.info.displayId {
                            Image(systemName: "checkmark")
                                .font(.system(size: 12, weight: .semibold))
                                .foregroundStyle(Color.accentColor)
                        }
                    }
                    .padding(.horizontal, 10)
                    .padding(.vertical, 7)
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
            }
        }
    }

    private var streamSection: some View {
        sidebarGroup("画质与重连") {
            sidebarMenuPicker(
                title: "分辨率",
                valueLabel: viewModel.settings.resolution.label,
                options: UulanResolution.allCases.map { ($0, $0.label) },
                selection: viewModel.settings.resolution
            ) { next in
                var s = viewModel.settings
                s.resolution = next
                viewModel.applySettings(s)
            }

            sidebarMenuPicker(
                title: "帧率",
                valueLabel: "\(viewModel.settings.fps) fps",
                options: UulanConnectionSettings.fpsChoices.map { ($0, "\($0) fps") },
                selection: viewModel.settings.fps
            ) { next in
                var s = viewModel.settings
                s.fps = next
                viewModel.applySettings(s)
            }

            sidebarMenuPicker(
                title: "画质",
                valueLabel: viewModel.settings.quality == .custom
                    ? "自定义 \(viewModel.settings.customMbps)M"
                    : viewModel.settings.quality.label,
                options: UulanQuality.allCases.map { ($0, $0.label) },
                selection: viewModel.settings.quality
            ) { next in
                var s = viewModel.settings
                s.quality = next
                viewModel.applySettings(s)
            }

            let hevcAvail = hevcDecodeSupported()
            let codecOptions: [(UulanCodecPref, String)] = UulanCodecPref.allCases.compactMap { c in
                if c == .hevc && !hevcAvail { return nil }
                return (c, c.label)
            }
            sidebarMenuPicker(
                title: "编码",
                valueLabel: (!hevcAvail && viewModel.settings.codec == .hevc)
                    ? "HEVC（不支持硬解）"
                    : viewModel.settings.codec.label,
                options: codecOptions,
                selection: viewModel.settings.codec
            ) { next in
                var s = viewModel.settings
                s.codec = next
                viewModel.applySettings(s)
            }

            sidebarMenuPicker(
                title: "视频传输",
                valueLabel: viewModel.settings.videoTransport.label,
                options: UulanVideoTransport.allCases.map { ($0, $0.label) },
                selection: viewModel.settings.videoTransport
            ) { next in
                var s = viewModel.settings
                s.videoTransport = next
                viewModel.applySettings(s)
            }

            let allow444 = hevc444Supported() && viewModel.settings.codec != .h264
            if allow444 {
                Toggle("4:4:4 清晰文字", isOn: Binding(
                    get: { viewModel.settings.chroma444 },
                    set: { on in
                        var s = viewModel.settings
                        s.chroma444 = on
                        viewModel.applySettings(s)
                    }
                ))
                .font(.system(size: 13))
                .padding(.horizontal, 10)
                .padding(.vertical, 5)
            } else {
                HStack {
                    Text("4:4:4 清晰文字")
                        .font(.system(size: 13))
                        .foregroundStyle(.secondary)
                    Spacer()
                    Text(viewModel.settings.codec == .h264 ? "仅 H.265 支持" : "不支持硬解")
                        .font(.system(size: 11))
                        .foregroundStyle(.secondary)
                }
                .padding(.horizontal, 10)
                .padding(.vertical, 7)
            }

            Toggle("声音", isOn: Binding(
                get: { viewModel.settings.audio },
                set: { _ in viewModel.toggleAudio() }
            ))
            .font(.system(size: 13))
            .padding(.horizontal, 10)
            .padding(.vertical, 5)

            Toggle("剪贴板同步", isOn: Binding(
                get: { viewModel.settings.clipboard },
                set: { _ in viewModel.toggleClipboard() }
            ))
            .font(.system(size: 13))
            .padding(.horizontal, 10)
            .padding(.vertical, 5)

            Toggle("光标画进视频", isOn: Binding(
                get: { viewModel.settings.cursorInVideo },
                set: { _ in viewModel.toggleCursorInVideo() }
            ))
            .font(.system(size: 13))
            .padding(.horizontal, 10)
            .padding(.vertical, 5)
        }
    }

    private var advancedSection: some View {
        sidebarGroup("高级与状态") {
            if viewModel.can(P.capPrivacyCover) {
                Toggle("隐私屏", isOn: Binding(
                    get: { viewModel.privacyState == P.privacyOn },
                    set: { _ in viewModel.togglePrivacy() }
                ))
                .disabled(!viewModel.privacySupported)
                .font(.system(size: 13))
                .padding(.horizontal, 10)
                .padding(.vertical, 5)
            }
            if viewModel.can(P.capDisplaysOff) {
                Toggle("熄屏", isOn: Binding(
                    get: { viewModel.privacyState == P.privacyDisplaysOff },
                    set: { _ in viewModel.toggleDisplaysOff() }
                ))
                .disabled(!viewModel.privacySupported)
                .font(.system(size: 13))
                .padding(.horizontal, 10)
                .padding(.vertical, 5)
            }
            if viewModel.can(P.capSuperScreen), !MobileBridge.superScreenLabels.isEmpty {
                Menu {
                    ForEach(Array(MobileBridge.superScreenLabels.enumerated()), id: \.offset) { i, label in
                        Button {
                            viewModel.pickSuperScreen(i)
                        } label: {
                            if viewModel.superScreen == i {
                                Label(label, systemImage: "checkmark")
                            } else {
                                Text(label)
                            }
                        }
                    }
                } label: {
                    HStack {
                        Text("超级屏")
                            .font(.system(size: 13))
                            .foregroundStyle(.white)
                        Spacer()
                        Text(viewModel.superScreen >= 0 ? "已开启" : "选择尺寸")
                            .font(.system(size: 12))
                            .foregroundStyle(Color.accentColor)
                    }
                    .padding(.horizontal, 10)
                    .padding(.vertical, 6)
                }
            }
            if !viewModel.privacySupported {
                Text("对方系统不支持隐私屏")
                    .font(.system(size: 11))
                    .foregroundStyle(.secondary)
                    .padding(.horizontal, 10)
                    .padding(.bottom, 4)
            }

            Toggle("游戏模式", isOn: Binding(
                get: { viewModel.gameMode },
                set: { _ in viewModel.toggleGameMode() }
            ))
            .font(.system(size: 13))
            .padding(.horizontal, 10)
            .padding(.vertical, 5)

            if viewModel.can(P.capPrivacyImage) {
                let hasPrivacyImg = viewModel.hasPrivacyImage
                PhotosPicker(selection: $pickedPrivacyPhoto, matching: .images) {
                    HStack {
                        Text("隐私屏图片")
                            .font(.system(size: 13))
                            .foregroundStyle(.white)
                        Spacer()
                        Text(hasPrivacyImg ? "更换图片" : "选择图片")
                            .font(.system(size: 12))
                            .foregroundStyle(Color.accentColor)
                    }
                    .padding(.horizontal, 10)
                    .padding(.vertical, 6)
                }
                .onChange(of: pickedPrivacyPhoto) { item in
                    guard let item else { return }
                    pickedPrivacyPhoto = nil
                    Task {
                        if let data = try? await item.loadTransferable(type: Data.self) {
                            await MainActor.run { viewModel.setPrivacyImage(data) }
                        }
                    }
                }

                if viewModel.hasPrivacyImage {
                    Button {
                        viewModel.setPrivacyImage(nil)
                    } label: {
                        HStack {
                            Text("恢复隐私屏黑屏")
                                .font(.system(size: 13))
                                .foregroundStyle(.orange)
                            Spacer()
                        }
                        .padding(.horizontal, 10)
                        .padding(.vertical, 5)
                    }
                }
            }

            Toggle("统计浮窗", isOn: $viewModel.showStats)
                .font(.system(size: 13))
                .padding(.horizontal, 10)
                .padding(.vertical, 5)

            if viewModel.info.hostOS == P.osWindows {
                Toggle("⌘ ↔ Control", isOn: Binding(
                    get: { viewModel.settings.swapCtrlCmd },
                    set: { _ in viewModel.toggleSwapCmdCtrl() }
                ))
                .font(.system(size: 13))
                .padding(.horizontal, 10)
                .padding(.vertical, 5)
            }

            sidebarActionRow(title: "刷新画面", icon: "arrow.clockwise") {
                viewModel.requestKeyframe()
            }

            sidebarActionRow(title: "发送文本剪贴板", icon: "doc.on.clipboard") {
                viewModel.sendClipboardNow()
            }
        }
    }

    private var combosSection: some View {
        sidebarGroup("组合键") {
            Button {
                withAnimation(.easeInOut(duration: 0.16)) {
                    showCombos.toggle()
                }
            } label: {
                HStack {
                    Text("常用组合键（\(viewModel.info.osName)）")
                        .font(.system(size: 13))
                        .foregroundStyle(.white)
                    Spacer()
                    Image(systemName: showCombos ? "chevron.up" : "chevron.down")
                        .font(.system(size: 11, weight: .semibold))
                        .foregroundStyle(.secondary)
                }
                .padding(.horizontal, 10)
                .padding(.vertical, 8)
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)

            if showCombos {
                ForEach(combos) { combo in
                    Button {
                        viewModel.sendCombo(combo)
                    } label: {
                        HStack {
                            Text(combo.label)
                                .font(.system(size: 12))
                                .foregroundStyle(.white)
                            Spacer()
                            Text(combo.keys)
                                .font(.system(size: 11, design: .monospaced))
                                .foregroundStyle(.secondary)
                        }
                        .padding(.horizontal, 10)
                        .padding(.vertical, 6)
                        .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                }
            }
        }
    }

    private var filesSection: some View {
        sidebarGroup("文件互传") {
            sidebarActionRow(title: "发送文件…", icon: "square.and.arrow.up") {
                viewModel.showControlPanel = false
                DispatchQueue.main.asyncAfter(deadline: .now() + 0.2) {
                    viewModel.showDocumentPicker = true
                }
            }
            sidebarActionRow(title: "从对方下载…", icon: "folder") {
                viewModel.openRemoteFilesBrowser()
            }
            if viewModel.can(P.capFilePull) {
                sidebarActionRow(title: "接收复制的文件", icon: "tray.and.arrow.down") {
                    viewModel.pullRemoteCopiedFiles()
                }
            }
            if !viewModel.transferRows.isEmpty {
                sidebarActionRow(title: "取消所有传输", icon: "xmark.circle") {
                    viewModel.cancelAllTransfers()
                }
            }
        }
    }

    private func sidebarGroup<Content: View>(_ title: String, @ViewBuilder content: () -> Content) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            Text(title)
                .font(.system(size: 11, weight: .medium))
                .foregroundStyle(Color.white.opacity(0.55))
                .padding(.horizontal, 4)

            VStack(spacing: 0) {
                content()
            }
            .background(Color.white.opacity(0.07), in: RoundedRectangle(cornerRadius: 12))
        }
    }

    private func sidebarActionRow(title: String, icon: String, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            HStack(spacing: 8) {
                Image(systemName: icon)
                    .font(.system(size: 13))
                    .foregroundStyle(Color.accentColor)
                    .frame(width: 18)
                Text(title)
                    .font(.system(size: 13))
                    .foregroundStyle(.white)
                Spacer()
            }
            .padding(.horizontal, 10)
            .padding(.vertical, 8)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
    }

    private func sidebarMenuPicker<T: Hashable>(
        title: String,
        valueLabel: String,
        options: [(T, String)],
        selection: T,
        onSelect: @escaping (T) -> Void
    ) -> some View {
        Menu {
            ForEach(options, id: \.0) { value, label in
                Button {
                    if value != selection {
                        onSelect(value)
                    }
                } label: {
                    if value == selection {
                        Label(label, systemImage: "checkmark")
                    } else {
                        Text(label)
                    }
                }
            }
        } label: {
            HStack {
                Text(title)
                    .font(.system(size: 13))
                    .foregroundStyle(.white)
                Spacer()
                Text(valueLabel)
                    .font(.system(size: 12))
                    .foregroundStyle(Color.white.opacity(0.65))
                    .lineLimit(1)
                Image(systemName: "chevron.up.chevron.down")
                    .font(.system(size: 10))
                    .foregroundStyle(Color.white.opacity(0.45))
            }
            .padding(.horizontal, 10)
            .padding(.vertical, 8)
            .contentShape(Rectangle())
        }
    }
}
