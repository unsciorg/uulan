import AVFoundation
import QuartzCore
import SwiftUI
import UIKit
import UulanAppleCore

// MARK: - Soft Keyboard Proxy (UIKeyInput)

/// Hidden `UIKeyInput` view so `RemoteDisplayUIView` can receive hardware keyboard events
/// (`pressesBegan`/`pressesEnded`) without summoning the iOS software keyboard unless requested.
final class SoftKeyboardProxyView: UIView, UIKeyInput {
    var onInsertText: ((String) -> Void)?
    var onDeleteBackward: (() -> Void)?
    var onDismiss: (() -> Void)?

    override var canBecomeFirstResponder: Bool { true }
    var hasText: Bool { true }

    var autocorrectionType: UITextAutocorrectionType = .no
    var autocapitalizationType: UITextAutocapitalizationType = .none
    var spellCheckingType: UITextSpellCheckingType = .no
    var smartQuotesType: UITextSmartQuotesType = .no
    var smartDashesType: UITextSmartDashesType = .no
    var smartInsertDeleteType: UITextSmartInsertDeleteType = .no
    var keyboardAppearance: UIKeyboardAppearance = .dark

    func insertText(_ text: String) {
        onInsertText?(text)
    }

    func deleteBackward() {
        onDeleteBackward?()
    }

    override func resignFirstResponder() -> Bool {
        let ok = super.resignFirstResponder()
        if ok { onDismiss?() }
        return ok
    }
}

// MARK: - UIViewRepresentable Wrapper

struct RemoteDisplayRepresentable: UIViewRepresentable {
    @ObservedObject var viewModel: SessionViewModel

    func makeUIView(context: Context) -> RemoteDisplayUIView {
        let view = RemoteDisplayUIView(viewModel: viewModel)
        return view
    }

    func updateUIView(_ uiView: RemoteDisplayUIView, context: Context) {
        uiView.syncState(from: viewModel)
    }
}

// MARK: - RemoteDisplayUIView

final class RemoteDisplayUIView: UIView, UIGestureRecognizerDelegate, UIPointerInteractionDelegate {
    private let viewModel: SessionViewModel
    private let videoContainer = UIView()
    private let zoomContentView = UIView()
    private let videoLayer: AVSampleBufferDisplayLayer
    private let cursorLayer = CALayer()
    let softKeyboardProxy = SoftKeyboardProxyView(frame: CGRect(x: 0, y: 0, width: 1, height: 1))

    private var streamSize: CGSize {
        didSet { if streamSize != oldValue { setNeedsLayout() } }
    }
    private var currentCursor: RemoteCursorShape?
    /// Normalized remote pointer position in 0...65535.
    private var cursorNormalized = CGPoint(x: 32768, y: 32768)
    private var hasReceivedCursorPos = false

    private var zoomScale: CGFloat = 1.0
    private var panOffset: CGPoint = .zero
    private var coveredRight: CGFloat = 0
    private var coveredBottom: CGFloat = 0

    private enum TwoFingerIntent {
        case undecided
        case scroll
        case pinch
    }
    private var twoFingerIntent: TwoFingerIntent = .undecided
    private var activeTwoFingerCount = 0
    private var twoFingerInitialSpread: CGFloat = 0
    private var twoFingerInitialCenter: CGPoint = .zero
    private var twoFingerLastCenter: CGPoint = .zero
    private var pinchAnchorSpread: CGFloat = 1
    private var pinchAnchorScale: CGFloat = 1.0
    private var pinchAnchorCenter: CGPoint = .zero
    private var pinchAnchorPan: CGPoint = .zero
    private var lastTrackpadTimestamp: CFTimeInterval = 0

    private weak var activeDirectTouch: UITouch?
    private var directDownPoint: CGPoint = .zero
    private var directLastPoint: CGPoint = .zero
    private var directMoved = false
    private var directHeld = false
    private var directPanMode = false
    private var directLeftDown = false
    private var directRightClicked = false
    private var directLongPressWork: DispatchWorkItem?
    private var dragActive = false
    private var indirectButtonHeld: UInt8?
    private var pressedHardwareKeys: Set<UInt16> = []
    private var scrollAccumulator = CGPoint.zero
    private var relativeRest = CGPoint.zero

    private var lastReportedViewport: (Int, Int) = (0, 0)
    private var viewportWork: DispatchWorkItem?
    /// The bounds the current zoom and pan were made for.
    private var laidOutSize: CGSize = .zero
    private var laidOutVideoRect: CGRect = .zero
    private var isSoftKeyboardPresented = false

    // Gesture recognizers
    private var trackpadPanGR: UIPanGestureRecognizer!
    private var singleTapGR: UITapGestureRecognizer!
    private var doubleTapGR: UITapGestureRecognizer!
    private var doubleTapDragGR: UILongPressGestureRecognizer!
    private var holdDragGR: UILongPressGestureRecognizer!
    private var twoFingerTapGR: UITapGestureRecognizer!
    private var threeFingerTapGR: UITapGestureRecognizer!
    private var twoFingerPanGR: UIPanGestureRecognizer!
    private var pinchGR: UIPinchGestureRecognizer!
    private var pointerScrollGR: UIPanGestureRecognizer!
    private var hoverGR: UIHoverGestureRecognizer!

    init(viewModel: SessionViewModel) {
        self.viewModel = viewModel
        self.videoLayer = viewModel.renderer.layer
        self.streamSize = viewModel.streamSize
        super.init(frame: .zero)

        backgroundColor = .black
        isMultipleTouchEnabled = true
        clipsToBounds = true

        videoContainer.backgroundColor = .black
        videoContainer.clipsToBounds = true
        videoContainer.isUserInteractionEnabled = false
        addSubview(videoContainer)

        zoomContentView.backgroundColor = .black
        zoomContentView.clipsToBounds = true
        videoContainer.addSubview(zoomContentView)

        videoLayer.videoGravity = .resizeAspect
        videoLayer.backgroundColor = CGColor(gray: 0, alpha: 1)
        zoomContentView.layer.addSublayer(videoLayer)

        cursorLayer.contentsGravity = .resize
        cursorLayer.isHidden = true
        cursorLayer.zPosition = 10
        zoomContentView.layer.addSublayer(cursorLayer)

        softKeyboardProxy.alpha = 0.01
        softKeyboardProxy.onInsertText = { [weak self] text in
            self?.viewModel.sendCommittedText(text)
        }
        softKeyboardProxy.onDeleteBackward = { [weak self] in
            self?.viewModel.sendSpecialKey(UulanScancode.backspace)
        }
        softKeyboardProxy.onDismiss = { [weak self] in
            guard let self else { return }
            self.isSoftKeyboardPresented = false
            if self.viewModel.showKeyboard, self.viewModel.keyboardTab == .ime {
                DispatchQueue.main.async {
                    self.viewModel.showKeyboard = false
                }
            }
            self.becomeFirstResponder()
        }
        addSubview(softKeyboardProxy)

        setupGestures()
        setupViewModelHooks()
    }

    required init?(coder: NSCoder) { fatalError("init(coder:) has not been implemented") }

    override var canBecomeFirstResponder: Bool { true }

    override func didMoveToWindow() {
        super.didMoveToWindow()
        if window != nil && !viewModel.showKeyboard {
            becomeFirstResponder()
        }
    }

    private func setupViewModelHooks() {
        viewModel.onCursorUpdated = { [weak self] shape, size in
            guard let self else { return }
            self.currentCursor = shape
            self.takeStreamSize(size)
            self.layoutCursorLayer()
        }
        viewModel.onShowWhole = { [weak self] in
            self?.resetZoom(animated: true)
        }
        viewModel.onFillScreen = { [weak self] in
            self?.fillScreen()
        }
        viewModel.onMouseMove = { [weak self] delta, dt in
            self?.moveCursorByTrackpadDelta(delta, dtSeconds: dt)
        }
        viewModel.onMouseButton = { [weak self] btn, down in
            guard let self else { return }
            let (x, y) = self.currentCursorPair()
            self.viewModel.input?.mouseButton(btn, down: down, x, y, atCurrent: self.viewModel.gameMode)
        }
        // The strip's ▲ is up whatever 自然滚轮 says: that is about fingers on the picture.
        viewModel.onMouseWheel = { [weak self] dy in
            self?.viewModel.input?.scroll(dx: 0, dy: dy, precise: true)
        }
    }

    func syncState(from vm: SessionViewModel) {
        takeStreamSize(vm.streamSize)
        // A second screen with input off only looks at touches to say so (touchesBegan).
        let listens = vm.inputOn
        if !listens { resetDirectTouchState() }
        let isTrackpad = vm.inputMode != .directTouch && listens
        trackpadPanGR.isEnabled = isTrackpad
        doubleTapDragGR.isEnabled = isTrackpad
        holdDragGR.isEnabled = isTrackpad
        threeFingerTapGR.isEnabled = isTrackpad
        doubleTapGR.isEnabled = isTrackpad
        singleTapGR.isEnabled = isTrackpad
        for gr in [twoFingerTapGR, twoFingerPanGR, pinchGR, pointerScrollGR, hoverGR] as [UIGestureRecognizer] {
            gr.isEnabled = listens
        }

        let wantsIme = vm.showKeyboard && vm.keyboardTab == .ime
        if wantsIme && !isSoftKeyboardPresented {
            isSoftKeyboardPresented = true
            softKeyboardProxy.becomeFirstResponder()
        } else if !wantsIme && isSoftKeyboardPresented {
            isSoftKeyboardPresented = false
            softKeyboardProxy.resignFirstResponder()
            becomeFirstResponder()
        }

        var layoutDirty = false
        if vm.coveredRightPoints != coveredRight {
            coveredRight = vm.coveredRightPoints
            layoutDirty = true
        }
        if vm.coveredBottomPoints != coveredBottom {
            let growing = vm.coveredBottomPoints > coveredBottom
            coveredBottom = vm.coveredBottomPoints
            if growing, vm.showKeyboard {
                bringCursorIntoSight()
            }
            layoutDirty = true
        }
        if layoutDirty {
            setNeedsLayout()
            // The keyboard or a panel comes in: the picture glides out of its way.
            UIView.animate(withDuration: 0.25, delay: 0, options: [.beginFromCurrentState, .allowUserInteraction]) {
                self.layoutIfNeeded()
            }
        }

        layoutCursorLayer()
    }

    private func takeStreamSize(_ size: CGSize) {
        guard streamSize != size, size.width > 0, size.height > 0 else { return }
        let sameShape = abs(size.width / size.height - streamSize.width / max(streamSize.height, 1)) < 0.03
        streamSize = size
        // Another display: a zoom made for the other one's shape means nothing here.
        if !sameShape && zoomScale > 1 { resetZoom(animated: false) }
        setNeedsLayout()
    }

    override func safeAreaInsetsDidChange() {
        super.safeAreaInsetsDidChange()
        setNeedsLayout()
    }

    // MARK: - Layout & Safe Area

    override func layoutSubviews() {
        super.layoutSubviews()
        let targetRect = bounds
        let turned = laidOutSize != .zero && laidOutSize != targetRect.size
        let seen = turned && zoomScale > 1.02 ? sightCentre() : nil
        let oldWidth = laidOutVideoRect.width * zoomScale
        videoContainer.frame = targetRect
        zoomContentView.bounds = CGRect(origin: .zero, size: targetRect.size)
        zoomContentView.center = CGPoint(x: targetRect.width / 2, y: targetRect.height / 2)
        if let seen {
            // Turned (or resized) while zoomed in: things keep their size on the glass, around the
            // same spot, instead of a zoom that meant something else in the old shape.
            zoomScale = max(1, min(maxZoom, oldWidth / max(videoRect.width, 1)))
            if zoomScale < 1.04 { zoomScale = 1 }
            centreSight(on: seen)
            publishZoom()
        }
        laidOutSize = targetRect.size
        laidOutVideoRect = videoRect
        clampPanOffset()
        applyZoomTransform()

        CATransaction.begin()
        CATransaction.setDisableActions(true)
        videoLayer.frame = videoRect
        CATransaction.commit()

        layoutCursorLayer()

        if turned {
            reportViewport()
        } else if lastReportedViewport == (0, 0), viewportWork == nil {
            // Asked for when connecting, for the phone held sideways; it may still be turning.
            reportViewport(after: 1.5)
        }
    }

    // MARK: - What the host is asked for

    /// The pixels the picture takes at this zoom: the view's own, times the zoom. The host sends the
    /// smallest stream that fills them and never more than its screen has. With the view's own alone,
    /// a phone held upright got a 1080-wide picture and enlarged that when zoomed in: a blur.
    private var wantedViewport: (Int, Int) {
        let k = (window?.screen.scale ?? UIScreen.main.scale) * max(zoomScale, 1)
        return (Int((bounds.width * k).rounded()), Int((bounds.height * k).rounded()))
    }

    private func reportViewport() {
        viewportWork?.cancel()
        viewportWork = nil
        let (w, h) = wantedViewport
        guard w >= 64, h >= 64, (w, h) != lastReportedViewport else { return }
        lastReportedViewport = (w, h)
        viewModel.updateViewportPixels(width: w, height: h)
    }

    /// After the fingers have left: each new size starts the stream over with a keyframe, so not on
    /// every step of a pinch. More detail soon; less after a while, as one often zooms back in.
    private func zoomSettled() {
        viewportWork?.cancel()
        viewportWork = nil
        let next = wantedViewport
        guard next != lastReportedViewport else { return }
        reportViewport(after: next.0 > lastReportedViewport.0 ? 0.2 : 1.5)
    }

    private func reportViewport(after delay: TimeInterval) {
        let work = DispatchWorkItem { [weak self] in self?.reportViewport() }
        viewportWork = work
        DispatchQueue.main.asyncAfter(deadline: .now() + delay, execute: work)
    }

    private var videoRect: CGRect {
        let b = zoomContentView.bounds
        let s = streamSize
        guard s.width > 0, s.height > 0, b.width > 0, b.height > 0 else { return b }
        let k = min(b.width / s.width, b.height / s.height)
        let w = s.width * k
        let h = s.height * k
        let centeredX = (b.width - w) / 2
        let left: CGFloat
        if coveredRight > 0 {
            let minSafeLeft = safeAreaInsets.left
            let ideal = min(centeredX, b.width - coveredRight - w)
            left = max(0, max(min(minSafeLeft, max(0, b.width - coveredRight - w)), ideal))
        } else {
            left = centeredX
        }
        return CGRect(x: left, y: (b.height - h) / 2, width: w, height: h)
    }

    private func layoutCursorLayer() {
        // Only when the host actually draws its pointer into the video; hosts that can't keep
        // sending pointer shapes, and hiding ours would leave no pointer at all.
        let showCursor = !viewModel.info.cursorInVideo
            && !viewModel.gameMode
            && viewModel.mobilePrefs.showTouchCursor
            && !viewModel.viewOnly
            && (hasReceivedCursorPos || viewModel.inputMode == .trackpad)
        guard showCursor else {
            cursorLayer.isHidden = true
            return
        }
        let vr = videoRect
        guard vr.width > 0, vr.height > 0 else { return }

        let cx = vr.minX + (cursorNormalized.x / 65535.0) * vr.width
        let cy = vr.minY + (cursorNormalized.y / 65535.0) * vr.height
        let zoom = max(zoomScale, 1.0)

        CATransaction.begin()
        CATransaction.setDisableActions(true)
        cursorLayer.isHidden = false
        if let shape = currentCursor {
            let maxSide = max(CGFloat(shape.image.width), CGFloat(shape.image.height), 1.0)
            let naturalScale = vr.width / max(streamSize.width, 1.0)
            let clampedScale = min(max(naturalScale, 14.0 / maxSide), 22.0 / maxSide) / zoom
            let cw = max(8.0 / zoom, CGFloat(shape.image.width) * clampedScale)
            let ch = max(8.0 / zoom, CGFloat(shape.image.height) * clampedScale)
            let hx = CGFloat(shape.hotX) * clampedScale
            let hy = CGFloat(shape.hotY) * clampedScale
            cursorLayer.contents = shape.image
            cursorLayer.contentsScale = window?.screen.scale ?? UIScreen.main.scale
            cursorLayer.cornerRadius = 0
            cursorLayer.backgroundColor = nil
            cursorLayer.borderWidth = 0
            cursorLayer.frame = CGRect(x: cx - hx, y: cy - hy, width: cw, height: ch)
        } else {
            // Crisp fallback pointer until host sends its first CursorShape.
            let size: CGFloat = 12.0 / zoom
            cursorLayer.contents = nil
            cursorLayer.backgroundColor = UIColor.white.withAlphaComponent(0.92).cgColor
            cursorLayer.borderColor = UIColor.black.withAlphaComponent(0.75).cgColor
            cursorLayer.borderWidth = 1.2 / zoom
            cursorLayer.cornerRadius = size / 2
            cursorLayer.frame = CGRect(x: cx - size / 2, y: cy - size / 2, width: size, height: size)
        }
        CATransaction.commit()
    }

    // MARK: - Coordinate Mapping

    private func normalizedPoint(forViewPoint p: CGPoint) -> (UInt16, UInt16) {
        let pInZoom = convert(p, to: zoomContentView)
        let r = videoRect
        let fx = max(0, min(1, (pInZoom.x - r.minX) / max(r.width, 1)))
        let fy = max(0, min(1, (pInZoom.y - r.minY) / max(r.height, 1)))
        let nx = (fx * 65535.0).rounded()
        let ny = (fy * 65535.0).rounded()
        cursorNormalized = CGPoint(x: nx, y: ny)
        hasReceivedCursorPos = true
        layoutCursorLayer()
        return (UInt16(clamping: Int(nx)), UInt16(clamping: Int(ny)))
    }

    private func currentCursorPair() -> (UInt16, UInt16) {
        (
            UInt16(clamping: Int(cursorNormalized.x.rounded())),
            UInt16(clamping: Int(cursorNormalized.y.rounded()))
        )
    }

    private func moveCursorByTrackpadDelta(_ delta: CGPoint, dtSeconds: CFTimeInterval = 0.016) {
        if viewModel.gameMode {
            let sens = CGFloat(viewModel.mobilePrefs.pointerSensitivity) * 1.8
            relativeRest.x += delta.x * sens
            relativeRest.y += delta.y * sens
            let ix = Int16(clamping: Int(relativeRest.x))
            let iy = Int16(clamping: Int(relativeRest.y))
            if ix != 0 || iy != 0 {
                relativeRest.x -= CGFloat(ix)
                relativeRest.y -= CGFloat(iy)
                viewModel.input?.mouseRelative(dx: ix, dy: iy)
            }
            return
        }
        let r = videoRect
        let scale = max(zoomScale, 1.0)
        let dtMs = max(1.0, dtSeconds * 1000.0)
        let speedPtPerMs = hypot(delta.x, delta.y) / dtMs
        let gain = (0.55 + min(1.05, speedPtPerMs * 0.65)) * CGFloat(viewModel.mobilePrefs.pointerSensitivity)
        let dxNorm = (delta.x * gain) / max(r.width * scale, 1.0) * 65535.0
        let dyNorm = (delta.y * gain) / max(r.height * scale, 1.0) * 65535.0
        cursorNormalized.x = max(0, min(65535, cursorNormalized.x + dxNorm))
        cursorNormalized.y = max(0, min(65535, cursorNormalized.y + dyNorm))
        hasReceivedCursorPos = true
        layoutCursorLayer()
        if zoomScale > 1.02 || coveredBottom > 0 { bringCursorIntoSight() }
        let (nx, ny) = currentCursorPair()
        viewModel.input?.mouseMove(nx, ny)
    }

    // MARK: - Zoom & Pan

    /// The largest zoom: 4×, or what it takes to fill the view (an upright phone and a wide screen).
    private var maxZoom: CGFloat { min(8, max(4, fillZoom)) }

    /// The zoom at which the picture covers the whole view, with no black left.
    private var fillZoom: CGFloat {
        let r = videoRect
        guard r.width > 0, r.height > 0 else { return 1 }
        return max(bounds.width / r.width, bounds.height / r.height, 1)
    }

    /// The part of the view nothing lies over.
    private var openRect: CGRect {
        CGRect(x: 0, y: 0, width: max(1, bounds.width - coveredRight), height: max(1, bounds.height - coveredBottom))
    }

    /// A spot of the picture (0...1 both ways) in this view, at the current zoom and pan.
    private func viewPoint(ofSpot spot: CGPoint) -> CGPoint {
        let r = videoRect
        let c = CGPoint(x: bounds.width / 2, y: bounds.height / 2)
        return CGPoint(
            x: c.x + (r.minX + spot.x * r.width - c.x) * zoomScale + panOffset.x,
            y: c.y + (r.minY + spot.y * r.height - c.y) * zoomScale + panOffset.y
        )
    }

    /// The spot of the picture in the middle of the view as it was last laid out.
    private func sightCentre() -> CGPoint {
        let r = laidOutVideoRect
        guard r.width > 0, r.height > 0, zoomScale > 0 else { return CGPoint(x: 0.5, y: 0.5) }
        let c = CGPoint(x: laidOutSize.width / 2, y: laidOutSize.height / 2)
        return CGPoint(
            x: max(0, min(1, (c.x - panOffset.x / zoomScale - r.minX) / r.width)),
            y: max(0, min(1, (c.y - panOffset.y / zoomScale - r.minY) / r.height))
        )
    }

    private func centreSight(on spot: CGPoint) {
        let p = viewPoint(ofSpot: spot)
        let open = openRect
        panOffset.x += open.midX - p.x
        panOffset.y += open.midY - p.y
    }

    /// The picture follows the pointer: moved just enough to keep it (and some room around it) in the
    /// open part of the view.
    private func bringCursorIntoSight() {
        guard bounds.width > 0, bounds.height > 0, !viewModel.gameMode else { return }
        let open = openRect
        let p = viewPoint(ofSpot: CGPoint(x: cursorNormalized.x / 65535, y: cursorNormalized.y / 65535))
        let mx = min(48, open.width / 4)
        let my = min(48, open.height / 4)
        let dx = max(open.minX + mx - p.x, 0) + min(open.maxX - mx - p.x, 0)
        let dy = max(open.minY + my - p.y, 0) + min(open.maxY - my - p.y, 0)
        guard dx != 0 || dy != 0 else { return }
        panOffset.x += dx
        panOffset.y += dy
        clampPanOffset()
        applyZoomTransform()
    }

    private func clampPanOffset() {
        let b = videoContainer.bounds
        guard b.width > 0, b.height > 0 else {
            panOffset = .zero
            return
        }
        let vr = videoRect
        let sw = vr.width * zoomScale
        let sh = vr.height * zoomScale
        let openW = max(1.0, b.width - coveredRight)
        let openH = max(1.0, b.height - coveredBottom)
        let scaledLeft0 = b.width / 2.0 + (vr.minX - b.width / 2.0) * zoomScale
        let scaledTop0 = b.height / 2.0 + (vr.minY - b.height / 2.0) * zoomScale

        if sw <= openW {
            let centered = (b.width - sw) / 2.0
            let targetLeft = coveredRight > 0 ? min(centered, max(0.0, openW - sw)) : centered
            panOffset.x = targetLeft - scaledLeft0
        } else {
            let targetLeft = min(0.0, max(openW - sw, scaledLeft0 + panOffset.x))
            panOffset.x = targetLeft - scaledLeft0
        }

        if sh <= openH {
            let centered = (b.height - sh) / 2.0
            let targetTop = coveredBottom > 0 ? min(centered, max(0.0, openH - sh)) : centered
            panOffset.y = targetTop - scaledTop0
        } else {
            let targetTop = min(0.0, max(openH - sh, scaledTop0 + panOffset.y))
            panOffset.y = targetTop - scaledTop0
        }
    }

    private func applyZoomTransform() {
        zoomContentView.transform = CGAffineTransform(translationX: panOffset.x, y: panOffset.y)
            .scaledBy(x: zoomScale, y: zoomScale)
        layoutCursorLayer()
    }

    func resetZoom(animated: Bool) {
        setZoom(1, around: CGPoint(x: 0.5, y: 0.5), animated: animated)
    }

    /// 铺满屏幕: no black bars, with the pointer (or the middle) in view.
    private func fillScreen() {
        let spot = hasReceivedCursorPos && !viewModel.gameMode
            ? CGPoint(x: cursorNormalized.x / 65535, y: cursorNormalized.y / 65535)
            : CGPoint(x: 0.5, y: 0.5)
        setZoom(min(fillZoom, maxZoom), around: spot, animated: true)
    }

    private func setZoom(_ next: CGFloat, around spot: CGPoint, animated: Bool) {
        let apply = {
            self.zoomScale = next
            self.centreSight(on: spot)
            self.clampPanOffset()
            self.applyZoomTransform()
        }
        if animated {
            UIView.animate(withDuration: 0.2, animations: apply)
        } else {
            apply()
        }
        publishZoom()
        zoomSettled()
    }

    /// (Not while SwiftUI is updating views, which is when a layout pass may run.)
    private func publishZoom() {
        let z = zoomScale
        guard viewModel.zoomScale != z else { return }
        DispatchQueue.main.async { self.viewModel.zoomScale = z }
    }

    // MARK: - Gestures Setup

    private func setupGestures() {
        let directTouch = [NSNumber(value: UITouch.TouchType.direct.rawValue)]

        // Trackpad: 1-finger pan moves cursor
        trackpadPanGR = UIPanGestureRecognizer(target: self, action: #selector(handleTrackpadPan(_:)))
        trackpadPanGR.minimumNumberOfTouches = 1
        trackpadPanGR.maximumNumberOfTouches = 1
        trackpadPanGR.allowedTouchTypes = directTouch
        trackpadPanGR.delegate = self
        addGestureRecognizer(trackpadPanGR)

        // Trackpad: 1-finger tap -> left click
        singleTapGR = UITapGestureRecognizer(target: self, action: #selector(handleSingleTap(_:)))
        singleTapGR.numberOfTapsRequired = 1
        singleTapGR.numberOfTouchesRequired = 1
        singleTapGR.allowedTouchTypes = directTouch
        singleTapGR.delegate = self
        addGestureRecognizer(singleTapGR)

        // Trackpad: double tap -> double left click
        doubleTapGR = UITapGestureRecognizer(target: self, action: #selector(handleDoubleTap(_:)))
        doubleTapGR.numberOfTapsRequired = 2
        doubleTapGR.numberOfTouchesRequired = 1
        doubleTapGR.allowedTouchTypes = directTouch
        doubleTapGR.delegate = self
        addGestureRecognizer(doubleTapGR)

        // Trackpad: double-tap and hold -> drag
        doubleTapDragGR = UILongPressGestureRecognizer(target: self, action: #selector(handleDrag(_:)))
        doubleTapDragGR.numberOfTapsRequired = 1
        doubleTapDragGR.minimumPressDuration = 0.14
        doubleTapDragGR.allowableMovement = 25
        doubleTapDragGR.allowedTouchTypes = directTouch
        doubleTapDragGR.delegate = self
        addGestureRecognizer(doubleTapDragGR)

        // Trackpad: hold still, then move -> drag. Moving first is a pointer move instead: the
        // pan recognizes once the finger leaves allowableMovement, and this one fails.
        holdDragGR = UILongPressGestureRecognizer(target: self, action: #selector(handleDrag(_:)))
        holdDragGR.numberOfTapsRequired = 0
        holdDragGR.minimumPressDuration = 0.5
        holdDragGR.allowableMovement = 10
        holdDragGR.allowedTouchTypes = directTouch
        holdDragGR.delegate = self
        addGestureRecognizer(holdDragGR)

        // A lifted finger fails the holds at once, so taps aren't delayed by these.
        singleTapGR.require(toFail: doubleTapGR)
        singleTapGR.require(toFail: doubleTapDragGR)
        singleTapGR.require(toFail: holdDragGR)
        doubleTapGR.require(toFail: doubleTapDragGR)
        doubleTapGR.require(toFail: holdDragGR)

        // Both modes: 2-finger tap -> right click
        twoFingerTapGR = UITapGestureRecognizer(target: self, action: #selector(handleTwoFingerTap(_:)))
        twoFingerTapGR.numberOfTapsRequired = 1
        twoFingerTapGR.numberOfTouchesRequired = 2
        twoFingerTapGR.allowedTouchTypes = directTouch
        twoFingerTapGR.delegate = self
        addGestureRecognizer(twoFingerTapGR)

        // Trackpad: 3-finger tap -> middle click
        threeFingerTapGR = UITapGestureRecognizer(target: self, action: #selector(handleThreeFingerTap(_:)))
        threeFingerTapGR.numberOfTapsRequired = 1
        threeFingerTapGR.numberOfTouchesRequired = 3
        threeFingerTapGR.allowedTouchTypes = directTouch
        threeFingerTapGR.delegate = self
        addGestureRecognizer(threeFingerTapGR)

        // Both modes: 2-finger pan -> scroll (at 1x) or pan zoomed viewport (at >1x)
        twoFingerPanGR = UIPanGestureRecognizer(target: self, action: #selector(handleTwoFingerPan(_:)))
        twoFingerPanGR.minimumNumberOfTouches = 2
        twoFingerPanGR.maximumNumberOfTouches = 2
        twoFingerPanGR.allowedTouchTypes = directTouch
        twoFingerPanGR.delegate = self
        addGestureRecognizer(twoFingerPanGR)

        // Both modes: pinch -> 1x..maxZoom
        pinchGR = UIPinchGestureRecognizer(target: self, action: #selector(handlePinch(_:)))
        pinchGR.allowedTouchTypes = directTouch
        pinchGR.delegate = self
        addGestureRecognizer(pinchGR)

        // iPadOS hardware trackpad / mouse scroll wheel
        pointerScrollGR = UIPanGestureRecognizer(target: self, action: #selector(handlePointerScroll(_:)))
        pointerScrollGR.minimumNumberOfTouches = 0
        pointerScrollGR.maximumNumberOfTouches = 0
        pointerScrollGR.allowedScrollTypesMask = [.continuous, .discrete]
        pointerScrollGR.allowedTouchTypes = [NSNumber(value: UITouch.TouchType.indirectPointer.rawValue)]
        pointerScrollGR.delegate = self
        addGestureRecognizer(pointerScrollGR)

        // iPadOS hardware pointer hover
        hoverGR = UIHoverGestureRecognizer(target: self, action: #selector(handleHover(_:)))
        addGestureRecognizer(hoverGR)

        // Hide system pointer when local remote cursor is active
        addInteraction(UIPointerInteraction(delegate: self))
    }

    func gestureRecognizer(_ gestureRecognizer: UIGestureRecognizer, shouldRecognizeSimultaneouslyWith otherGestureRecognizer: UIGestureRecognizer) -> Bool {
        if (gestureRecognizer === pinchGR && otherGestureRecognizer === twoFingerPanGR)
            || (gestureRecognizer === twoFingerPanGR && otherGestureRecognizer === pinchGR) {
            return true
        }
        return false
    }

    // MARK: - Trackpad & Touch Gesture Handlers

    @objc private func handleTrackpadPan(_ gr: UIPanGestureRecognizer) {
        let now = CACurrentMediaTime()
        let delta = gr.translation(in: self)
        gr.setTranslation(.zero, in: self)
        if gr.state == .began {
            lastTrackpadTimestamp = now
            return
        }
        if gr.state == .changed {
            let dt = max(0.001, now - lastTrackpadTimestamp)
            lastTrackpadTimestamp = now
            if viewModel.viewOnly {
                panPicture(by: delta)
            } else {
                moveCursorByTrackpadDelta(delta, dtSeconds: dt)
            }
        }
    }

    private func panPicture(by delta: CGPoint) {
        panOffset.x += delta.x
        panOffset.y += delta.y
        clampPanOffset()
        applyZoomTransform()
    }

    @objc private func handleSingleTap(_ gr: UITapGestureRecognizer) {
        guard gr.state == .ended else { return }
        let (x, y) = currentCursorPair()
        viewModel.input?.mouseButton(0, down: true, x, y, atCurrent: viewModel.gameMode)
        viewModel.input?.mouseButton(0, down: false, x, y, atCurrent: viewModel.gameMode)
        viewModel.triggerLightHaptic()
    }

    @objc private func handleDoubleTap(_ gr: UITapGestureRecognizer) {
        guard gr.state == .ended else { return }
        let (x, y) = currentCursorPair()
        viewModel.input?.mouseButton(0, down: true, x, y, atCurrent: viewModel.gameMode)
        viewModel.input?.mouseButton(0, down: false, x, y, atCurrent: viewModel.gameMode)
        viewModel.input?.mouseButton(0, down: true, x, y, atCurrent: viewModel.gameMode)
        viewModel.input?.mouseButton(0, down: false, x, y, atCurrent: viewModel.gameMode)
        viewModel.triggerLightHaptic()
    }

    private var lastDragLocation: CGPoint = .zero

    /// Left-button drag: double-tap and hold, or hold still (doubleTapDragGR / holdDragGR).
    @objc private func handleDrag(_ gr: UILongPressGestureRecognizer) {
        let loc = gr.location(in: self)
        switch gr.state {
        case .began:
            dragActive = true
            lastDragLocation = loc
            lastTrackpadTimestamp = CACurrentMediaTime()
            let (x, y) = currentCursorPair()
            viewModel.input?.mouseButton(0, down: true, x, y, atCurrent: viewModel.gameMode)
            viewModel.triggerMediumHaptic()
        case .changed:
            let now = CACurrentMediaTime()
            let dt = max(0.001, now - lastTrackpadTimestamp)
            lastTrackpadTimestamp = now
            let delta = CGPoint(x: loc.x - lastDragLocation.x, y: loc.y - lastDragLocation.y)
            lastDragLocation = loc
            moveCursorByTrackpadDelta(delta, dtSeconds: dt)
        case .ended, .cancelled, .failed:
            if dragActive {
                dragActive = false
                let (x, y) = currentCursorPair()
                viewModel.input?.mouseButton(0, down: false, x, y, atCurrent: viewModel.gameMode)
            }
        default:
            break
        }
    }

    @objc private func handleTwoFingerTap(_ gr: UITapGestureRecognizer) {
        guard gr.state == .ended else { return }
        let (x, y) = (viewModel.inputMode == .directTouch && !viewModel.gameMode)
            ? normalizedPoint(forViewPoint: gr.location(in: self))
            : currentCursorPair()
        viewModel.input?.mouseButton(1, down: true, x, y, atCurrent: viewModel.gameMode)
        viewModel.input?.mouseButton(1, down: false, x, y, atCurrent: viewModel.gameMode)
        viewModel.triggerLightHaptic()
    }

    @objc private func handleThreeFingerTap(_ gr: UITapGestureRecognizer) {
        guard gr.state == .ended else { return }
        let (x, y) = currentCursorPair()
        viewModel.input?.mouseButton(2, down: true, x, y, atCurrent: viewModel.gameMode)
        viewModel.input?.mouseButton(2, down: false, x, y, atCurrent: viewModel.gameMode)
        viewModel.triggerLightHaptic()
    }

    private func twoFingerGeometry(from gr: UIGestureRecognizer) -> (center: CGPoint, spread: CGFloat)? {
        guard gr.numberOfTouches >= 2 else { return nil }
        let p0 = gr.location(ofTouch: 0, in: self)
        let p1 = gr.location(ofTouch: 1, in: self)
        return (
            center: CGPoint(x: (p0.x + p1.x) / 2.0, y: (p0.y + p1.y) / 2.0),
            spread: hypot(p0.x - p1.x, p0.y - p1.y)
        )
    }

    private func beginTwoFingerIfNeeded(from gr: UIGestureRecognizer) {
        guard twoFingerInitialSpread <= 0, let geom = twoFingerGeometry(from: gr) else { return }
        viewportWork?.cancel()
        viewportWork = nil
        twoFingerIntent = .undecided
        twoFingerInitialSpread = geom.spread
        twoFingerInitialCenter = geom.center
        twoFingerLastCenter = geom.center
        pinchAnchorSpread = max(geom.spread, 1.0)
        pinchAnchorScale = zoomScale
        pinchAnchorCenter = geom.center
        pinchAnchorPan = panOffset
    }

    private func evaluateTwoFingerIntent(center: CGPoint, spread: CGFloat) {
        guard twoFingerIntent == .undecided else { return }
        let baseSpread = max(twoFingerInitialSpread, 1.0)
        let spreadDelta = abs(spread - twoFingerInitialSpread)
        let ratio = spread / baseSpread
        let centerMove = hypot(center.x - twoFingerInitialCenter.x, center.y - twoFingerInitialCenter.y)

        if spreadDelta >= 24.0 && abs(ratio - 1.0) >= 0.16 && spreadDelta >= centerMove * 0.7 {
            twoFingerIntent = .pinch
            pinchAnchorSpread = max(spread, 1.0)
            pinchAnchorScale = zoomScale
            pinchAnchorCenter = center
            pinchAnchorPan = panOffset
        } else if centerMove >= 10.0 && spreadDelta < centerMove * 0.65 {
            if zoomScale > 1.02 {
                twoFingerIntent = .pinch
                pinchAnchorSpread = max(spread, 1.0)
                pinchAnchorScale = zoomScale
                pinchAnchorCenter = center
                pinchAnchorPan = panOffset
            } else {
                twoFingerIntent = .scroll
                twoFingerLastCenter = center
                scrollAccumulator = .zero
            }
        }
    }

    private func endTwoFingerRecognizer() {
        activeTwoFingerCount = max(0, activeTwoFingerCount - 1)
        guard activeTwoFingerCount == 0 else { return }
        if zoomScale < 1.04 && twoFingerIntent == .pinch {
            resetZoom(animated: true)
        } else {
            zoomSettled()
        }
        twoFingerIntent = .undecided
        twoFingerInitialSpread = 0
        scrollAccumulator = .zero
    }

    @objc private func handleTwoFingerPan(_ gr: UIPanGestureRecognizer) {
        switch gr.state {
        case .began:
            activeTwoFingerCount += 1
            beginTwoFingerIfNeeded(from: gr)
            if let geom = twoFingerGeometry(from: gr) {
                twoFingerLastCenter = geom.center
            }
        case .changed:
            beginTwoFingerIfNeeded(from: gr)
            let geom = twoFingerGeometry(from: gr)
            let center = geom?.center ?? gr.location(in: self)
            let spread = geom?.spread ?? twoFingerInitialSpread
            evaluateTwoFingerIntent(center: center, spread: spread)

            if twoFingerIntent == .scroll {
                let rawDx = center.x - twoFingerLastCenter.x
                let rawDy = center.y - twoFingerLastCenter.y
                twoFingerLastCenter = center
                let absDx = abs(rawDx)
                let absDy = abs(rawDy)
                let dx = absDy > absDx * 2.5 ? 0 : rawDx
                let dy = absDx > absDy * 2.5 ? 0 : rawDy
                sendScrollDelta(dx: dx, dy: dy, factor: 2.0)
            } else if twoFingerIntent == .pinch, pinchGR.state != .changed, geom != nil {
                let ratio = max(spread, 1.0) / max(pinchAnchorSpread, 1.0)
                let next = max(1.0, min(maxZoom, pinchAnchorScale * ratio))
                zoomScale = next
                panOffset = CGPoint(
                    x: pinchAnchorPan.x + (center.x - pinchAnchorCenter.x),
                    y: pinchAnchorPan.y + (center.y - pinchAnchorCenter.y)
                )
                clampPanOffset()
                applyZoomTransform()
                viewModel.zoomScale = next
            }
        case .ended, .cancelled, .failed:
            endTwoFingerRecognizer()
        default:
            break
        }
    }

    @objc private func handlePinch(_ gr: UIPinchGestureRecognizer) {
        switch gr.state {
        case .began:
            activeTwoFingerCount += 1
            beginTwoFingerIfNeeded(from: gr)
        case .changed:
            beginTwoFingerIfNeeded(from: gr)
            guard let geom = twoFingerGeometry(from: gr) else { return }
            evaluateTwoFingerIntent(center: geom.center, spread: geom.spread)
            guard twoFingerIntent == .pinch else { return }
            let ratio = max(geom.spread, 1.0) / max(pinchAnchorSpread, 1.0)
            let next = max(1.0, min(maxZoom, pinchAnchorScale * ratio))
            zoomScale = next
            panOffset = CGPoint(
                x: pinchAnchorPan.x + (geom.center.x - pinchAnchorCenter.x),
                y: pinchAnchorPan.y + (geom.center.y - pinchAnchorCenter.y)
            )
            clampPanOffset()
            applyZoomTransform()
            viewModel.zoomScale = next
        case .ended, .cancelled, .failed:
            endTwoFingerRecognizer()
        default:
            break
        }
    }

    private func sendScrollDelta(dx: CGFloat, dy: CGFloat, factor: CGFloat) {
        let sign: CGFloat = viewModel.mobilePrefs.naturalScroll ? 1.0 : -1.0
        scrollAccumulator.x += -dx * factor * sign
        scrollAccumulator.y += dy * factor * sign
        let ix = Int16(clamping: Int(scrollAccumulator.x.rounded(.towardZero)))
        let iy = Int16(clamping: Int(scrollAccumulator.y.rounded(.towardZero)))
        scrollAccumulator.x -= CGFloat(ix)
        scrollAccumulator.y -= CGFloat(iy)
        if ix != 0 || iy != 0 {
            viewModel.input?.scroll(dx: ix, dy: iy, precise: true)
        }
    }

    // MARK: - Direct Touch & Indirect Pointer (iPad Mouse / Trackpad)

    private func cancelDirectLongPress() {
        directLongPressWork?.cancel()
        directLongPressWork = nil
    }

    private func resetDirectTouchState() {
        cancelDirectLongPress()
        if directLeftDown {
            directLeftDown = false
            let (x, y) = currentCursorPair()
            viewModel.input?.mouseButton(0, down: false, x, y, atCurrent: viewModel.gameMode)
        }
        activeDirectTouch = nil
        directMoved = false
        directHeld = false
        directPanMode = false
        directRightClicked = false
    }

    override func touchesBegan(_ touches: Set<UITouch>, with event: UIEvent?) {
        super.touchesBegan(touches, with: event)
        guard viewModel.inputOn else {
            viewModel.handsOff()
            return
        }
        for touch in touches where touch.type == .indirectPointer {
            let (x, y) = normalizedPoint(forViewPoint: touch.location(in: self))
            let btn: UInt8 = (event?.buttonMask.contains(.secondary) == true) ? 1 : 0
            indirectButtonHeld = btn
            viewModel.input?.mouseButton(btn, down: true, x, y, atCurrent: viewModel.gameMode)
            return
        }

        guard viewModel.inputMode == .directTouch else { return }
        if (event?.touches(for: self)?.count ?? 1) > 1 {
            resetDirectTouchState()
            return
        }
        guard let touch = touches.first(where: { $0.type == .direct }) else { return }
        resetDirectTouchState()
        let pt = touch.location(in: self)
        activeDirectTouch = touch
        directDownPoint = pt
        directLastPoint = pt
        directPanMode = (zoomScale > 1.02 && !viewModel.gameMode) || viewModel.viewOnly

        if !directPanMode && !viewModel.gameMode {
            let (x, y) = normalizedPoint(forViewPoint: pt)
            viewModel.input?.mouseMove(x, y)
        }

        let work = DispatchWorkItem { [weak self] in
            guard let self, self.activeDirectTouch != nil, !self.directMoved else { return }
            self.viewModel.triggerMediumHaptic()
            if self.directPanMode {
                self.directHeld = true
            } else {
                self.directRightClicked = true
                let (x, y) = self.viewModel.gameMode
                    ? self.currentCursorPair()
                    : self.normalizedPoint(forViewPoint: self.directDownPoint)
                self.viewModel.input?.mouseButton(1, down: true, x, y, atCurrent: self.viewModel.gameMode)
                self.viewModel.input?.mouseButton(1, down: false, x, y, atCurrent: self.viewModel.gameMode)
            }
        }
        directLongPressWork = work
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.5, execute: work)
    }

    override func touchesMoved(_ touches: Set<UITouch>, with event: UIEvent?) {
        super.touchesMoved(touches, with: event)
        if let touch = touches.first(where: { $0.type == .indirectPointer }) {
            let loc = touch.location(in: self)
            let (x, y) = normalizedPoint(forViewPoint: loc)
            viewModel.input?.mouseMove(x, y)
            return
        }

        guard let active = activeDirectTouch, touches.contains(active) else { return }
        if (event?.touches(for: self)?.count ?? 1) > 1 {
            resetDirectTouchState()
            return
        }
        let pt = active.location(in: self)
        if !directMoved && hypot(pt.x - directDownPoint.x, pt.y - directDownPoint.y) > 8.0 {
            directMoved = true
            cancelDirectLongPress()
            if directRightClicked {
                directLastPoint = pt
                return
            }
            if !directPanMode || directHeld {
                if !viewModel.gameMode {
                    let (x, y) = normalizedPoint(forViewPoint: directDownPoint)
                    viewModel.input?.mouseMove(x, y)
                    viewModel.input?.mouseButton(0, down: true, x, y, atCurrent: false)
                } else {
                    let (x, y) = currentCursorPair()
                    viewModel.input?.mouseButton(0, down: true, x, y, atCurrent: true)
                }
                directLeftDown = true
            }
        }
        if directMoved && !directRightClicked {
            let delta = CGPoint(x: pt.x - directLastPoint.x, y: pt.y - directLastPoint.y)
            if directPanMode && !directHeld {
                panPicture(by: delta)
            } else if viewModel.gameMode {
                moveCursorByTrackpadDelta(delta)
            } else {
                let (x, y) = normalizedPoint(forViewPoint: pt)
                viewModel.input?.mouseMove(x, y)
            }
        }
        directLastPoint = pt
    }

    override func touchesEnded(_ touches: Set<UITouch>, with event: UIEvent?) {
        super.touchesEnded(touches, with: event)
        if let touch = touches.first(where: { $0.type == .indirectPointer }), let btn = indirectButtonHeld {
            indirectButtonHeld = nil
            let (x, y) = normalizedPoint(forViewPoint: touch.location(in: self))
            viewModel.input?.mouseButton(btn, down: false, x, y, atCurrent: viewModel.gameMode)
            return
        }

        guard let active = activeDirectTouch, touches.contains(active) else { return }
        cancelDirectLongPress()
        let pt = active.location(in: self)
        if directLeftDown {
            directLeftDown = false
            let (x, y) = viewModel.gameMode ? currentCursorPair() : normalizedPoint(forViewPoint: pt)
            viewModel.input?.mouseButton(0, down: false, x, y, atCurrent: viewModel.gameMode)
        } else if !directMoved && !directRightClicked {
            if directHeld {
                let (x, y) = normalizedPoint(forViewPoint: pt)
                viewModel.input?.mouseButton(1, down: true, x, y, atCurrent: viewModel.gameMode)
                viewModel.input?.mouseButton(1, down: false, x, y, atCurrent: viewModel.gameMode)
            } else {
                let (x, y) = viewModel.gameMode ? currentCursorPair() : normalizedPoint(forViewPoint: pt)
                if !viewModel.gameMode {
                    viewModel.input?.mouseMove(x, y)
                }
                viewModel.input?.mouseButton(0, down: true, x, y, atCurrent: viewModel.gameMode)
                viewModel.input?.mouseButton(0, down: false, x, y, atCurrent: viewModel.gameMode)
                viewModel.triggerLightHaptic()
            }
        }
        activeDirectTouch = nil
        directMoved = false
        directHeld = false
        directPanMode = false
        directRightClicked = false
    }

    override func touchesCancelled(_ touches: Set<UITouch>, with event: UIEvent?) {
        super.touchesCancelled(touches, with: event)
        if let btn = indirectButtonHeld {
            indirectButtonHeld = nil
            let (x, y) = currentCursorPair()
            viewModel.input?.mouseButton(btn, down: false, x, y, atCurrent: viewModel.gameMode)
        }
        resetDirectTouchState()
    }

    @objc private func handleHover(_ gr: UIHoverGestureRecognizer) {
        if gr.state == .began || gr.state == .changed {
            guard !viewModel.gameMode else { return }
            let (x, y) = normalizedPoint(forViewPoint: gr.location(in: self))
            viewModel.input?.mouseMove(x, y)
        }
    }

    @objc private func handlePointerScroll(_ gr: UIPanGestureRecognizer) {
        let delta = gr.translation(in: self)
        gr.setTranslation(.zero, in: self)
        if gr.state == .changed || gr.state == .began {
            sendScrollDelta(dx: delta.x, dy: delta.y, factor: 2.5)
        } else {
            scrollAccumulator = .zero
        }
    }

    // MARK: - UIPointerInteractionDelegate

    func pointerInteraction(_ interaction: UIPointerInteraction, styleFor region: UIPointerRegion) -> UIPointerStyle? {
        // Hide the iPadOS system dot while drawing the remote host's real hardware cursor.
        (!viewModel.info.cursorInVideo && viewModel.mobilePrefs.showTouchCursor) ? UIPointerStyle.hidden() : nil
    }

    // MARK: - iPad Hardware Keyboard (HID Scancode Mapping)

    override func pressesBegan(_ presses: Set<UIPress>, with event: UIPressesEvent?) {
        var handled = false
        for press in presses {
            guard let key = press.key else { continue }
            let usage = UInt16(truncatingIfNeeded: key.keyCode.rawValue)
            guard let rawSc = MobileBridge.scancode(hidUsage: usage) else { continue }
            handled = true
            guard viewModel.inputOn else {
                viewModel.handsOff()
                break
            }
            if rawSc == UulanScancode.capsLock {
                viewModel.input?.key(UulanScancode.capsLock, down: true)
                viewModel.input?.key(UulanScancode.capsLock, down: false)
                continue
            }
            let sc = viewModel.swapCmdCtrl ? UulanScancode.swapCmdCtrl(rawSc) : rawSc
            pressedHardwareKeys.insert(sc)
            viewModel.input?.key(sc, down: true)
        }
        if !handled {
            super.pressesBegan(presses, with: event)
        }
    }

    override func pressesEnded(_ presses: Set<UIPress>, with event: UIPressesEvent?) {
        var handled = false
        for press in presses {
            guard let key = press.key else { continue }
            let usage = UInt16(truncatingIfNeeded: key.keyCode.rawValue)
            guard let rawSc = MobileBridge.scancode(hidUsage: usage) else { continue }
            handled = true
            if rawSc == UulanScancode.capsLock { continue }
            let sc = viewModel.swapCmdCtrl ? UulanScancode.swapCmdCtrl(rawSc) : rawSc
            if pressedHardwareKeys.remove(sc) != nil {
                viewModel.input?.key(sc, down: false)
            }
        }
        if !handled {
            super.pressesEnded(presses, with: event)
        }
    }

    override func pressesCancelled(_ presses: Set<UIPress>, with event: UIPressesEvent?) {
        releaseAllHardwareKeys()
        super.pressesCancelled(presses, with: event)
    }

    override func resignFirstResponder() -> Bool {
        releaseAllHardwareKeys()
        return super.resignFirstResponder()
    }

    private func releaseAllHardwareKeys() {
        for sc in pressedHardwareKeys {
            viewModel.session.key(sc, down: false)
        }
        pressedHardwareKeys.removeAll()
        viewModel.session.releaseAll()
    }
}
