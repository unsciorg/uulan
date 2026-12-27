import AppKit
import UulanAppleCore

/// The little a second screen (副屏) says over the picture, one line of it at a time: at the edge
/// where the host's pointer comes in, an arrow (at the start and when it was moved); and, when
/// someone clicks or types here while input here is off, whose keyboard and mouse to use, with the
/// two things they may want instead.
final class SecondScreenCard: NSView {
    private let arrow = NSImageView()
    private let text = NSTextField(labelWithString: "")
    private let allow = NSButton(title: "允许在这里操作", target: nil, action: nil)
    private let end = NSButton(title: "结束", target: nil, action: nil)
    private var edge: SecondScreenPlace.Edge?
    private var hideTimer: Timer?

    var onAllow: (() -> Void)?
    var onEnd: (() -> Void)?

    override init(frame frameRect: NSRect) {
        super.init(frame: frameRect)
        wantsLayer = true
        appearance = NSAppearance(named: .darkAqua)
        layer?.backgroundColor = NSColor(white: 0.08, alpha: 0.90).cgColor
        layer?.borderColor = NSColor(white: 1.0, alpha: 0.16).cgColor
        layer?.borderWidth = 0.5
        layer?.cornerRadius = 12
        isHidden = true
        alphaValue = 0

        arrow.contentTintColor = NSColor(red: 0.42, green: 0.65, blue: 1.0, alpha: 1)
        addSubview(arrow)
        text.font = .systemFont(ofSize: 15, weight: .medium)
        text.textColor = .white
        text.lineBreakMode = .byTruncatingTail
        addSubview(text)
        for (b, action) in [(allow, #selector(allowClicked)), (end, #selector(endClicked))] {
            b.bezelStyle = .rounded
            b.controlSize = .large
            b.refusesFirstResponder = true
            b.target = self
            b.action = action
            addSubview(b)
        }
    }

    required init?(coder: NSCoder) { fatalError() }

    /// Only in the way of the mouse while it has buttons.
    override func hitTest(_ point: NSPoint) -> NSView? {
        isHidden || allow.isHidden ? nil : super.hitTest(point)
    }

    // A click beside the buttons does nothing (it isn't one on the picture).
    override func mouseDown(with event: NSEvent) {}
    override func rightMouseDown(with event: NSEvent) {}

    @objc private func allowClicked() { hide(); onAllow?() }
    @objc private func endClicked() { hide(); onEnd?() }

    /// Where the pointer comes in.
    func showEnter(_ p: SecondScreenPlace) {
        edge = p.entersBy
        show(p.enter, buttons: false, seconds: 7)
    }

    func showHandsOff(_ p: SecondScreenPlace) {
        edge = nil
        show(p.handsOff, buttons: true, seconds: 5)
    }

    private func show(_ s: String, buttons: Bool, seconds: TimeInterval) {
        text.stringValue = s
        allow.isHidden = !buttons
        end.isHidden = !buttons
        let symbol: String? = switch edge {
        case .left: "arrow.right"
        case .right: "arrow.left"
        case .top: "arrow.down"
        case .bottom: "arrow.up"
        case nil: nil
        }
        arrow.isHidden = symbol == nil
        arrow.image = symbol.flatMap {
            NSImage(systemSymbolName: $0, accessibilityDescription: nil)?
                .withSymbolConfiguration(.init(pointSize: 20, weight: .bold))
        }
        layoutInSuperview()
        isHidden = false
        NSAnimationContext.runAnimationGroup { ctx in
            ctx.duration = 0.15
            animator().alphaValue = 1
        }
        nudge()
        hideTimer?.invalidate()
        hideTimer = Timer.scheduledTimer(withTimeInterval: seconds, repeats: false) { [weak self] _ in self?.hide() }
    }

    /// The arrow goes the way the pointer comes, a few times.
    private func nudge() {
        guard let edge, !NSWorkspace.shared.accessibilityDisplayShouldReduceMotion else { return }
        arrow.wantsLayer = true
        let sideways = edge == .left || edge == .right
        let a = CABasicAnimation(keyPath: sideways ? "transform.translation.x" : "transform.translation.y")
        a.fromValue = edge == .left || edge == .bottom ? -5 : 5
        a.toValue = edge == .left || edge == .bottom ? 3 : -3
        a.duration = 0.6
        a.autoreverses = true
        a.repeatCount = 5
        a.timingFunction = CAMediaTimingFunction(name: .easeInEaseOut)
        arrow.layer?.add(a, forKey: "nudge")
    }

    func hide() {
        hideTimer?.invalidate()
        hideTimer = nil
        guard !isHidden else { return }
        NSAnimationContext.runAnimationGroup({ ctx in
            ctx.duration = 0.25
            animator().alphaValue = 0
        }, completionHandler: { [weak self] in
            guard let self, self.hideTimer == nil else { return }
            self.isHidden = true
        })
    }

    /// All in one line; an arrow up or down goes above or below the words, towards its edge.
    func layoutInSuperview() {
        guard let parent = superview else { return }
        let area = parent.bounds
        text.sizeToFit()
        for b in [allow, end] { b.sizeToFit() }
        let gap: CGFloat = 12, pad = NSSize(width: 18, height: 12), icon = NSSize(width: 26, height: 24)
        let buttons = allow.isHidden ? 0 : gap + allow.frame.width + gap + end.frame.width
        let sideways = edge == .left || edge == .right, upright = edge == .top || edge == .bottom
        let textW = min(text.frame.width, max(60, area.width - 40 - buttons - (sideways ? icon.width + gap : 0) - pad.width * 2))
        let textH = text.frame.height
        let inner = NSSize(
            width: textW + buttons + (sideways ? icon.width + gap : 0),
            height: upright ? textH + 6 + icon.height : max(textH, allow.isHidden ? 0 : allow.frame.height)
        )
        let size = NSSize(width: ceil(inner.width + pad.width * 2), height: ceil(inner.height + pad.height * 2))

        var x = pad.width
        if edge == .left {
            arrow.frame = NSRect(origin: NSPoint(x: x, y: ((size.height - icon.height) / 2).rounded()), size: icon)
            x += icon.width + gap
        }
        let textY = edge == .bottom ? pad.height + icon.height + 6 : edge == .top ? pad.height : ((size.height - textH) / 2).rounded()
        text.frame = NSRect(x: x, y: textY, width: textW, height: textH)
        x += textW + gap
        if edge == .right {
            arrow.frame = NSRect(origin: NSPoint(x: x, y: ((size.height - icon.height) / 2).rounded()), size: icon)
        }
        if upright {
            let y = edge == .bottom ? pad.height : size.height - pad.height - icon.height
            arrow.frame = NSRect(origin: NSPoint(x: ((size.width - icon.width) / 2).rounded(), y: y), size: icon)
        }
        for b in [allow, end] where !b.isHidden {
            b.setFrameOrigin(NSPoint(x: x, y: ((size.height - b.frame.height) / 2).rounded()))
            x += b.frame.width + gap
        }

        let margin: CGFloat = 10
        let mid = NSPoint(x: ((area.width - size.width) / 2).rounded(), y: ((area.height - size.height) / 2).rounded())
        let at: NSPoint = switch edge {
        case .left: NSPoint(x: margin, y: mid.y)
        case .right: NSPoint(x: area.width - size.width - margin, y: mid.y)
        case .top: NSPoint(x: mid.x, y: area.height - size.height - margin)
        case .bottom: NSPoint(x: mid.x, y: margin)
        case nil: NSPoint(x: mid.x, y: max(24, (area.height * 0.08).rounded()))
        }
        frame = NSRect(origin: at, size: size)
    }

    deinit { hideTimer?.invalidate() }
}
