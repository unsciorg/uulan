import SwiftUI
import UIKit
import UulanAppleCore

// MARK: - On-screen Mouse Buttons (鼠标指针 mode)

/// Left and right buttons in the middle below, the middle button and a wheel at the right: held with
/// one thumb while another finger moves the pointer, they drag. A finger that slides off a button it
/// holds moves the pointer too, so one hand can drag as well.
struct MouseButtonsOverlay: View {
    @ObservedObject var viewModel: SessionViewModel
    let size: CGSize
    /// What lies over the picture at the right (the rail) and at the bottom (keyboard, bottom bar).
    let coveredRight: CGFloat
    let coveredBottom: CGFloat

    private let diameter: CGFloat = 50
    private let wheelSize = CGSize(width: 28, height: 112)

    var body: some View {
        let open = CGSize(width: size.width - coveredRight, height: size.height - coveredBottom)
        let wide = size.width > size.height
        let half = diameter / 2 + 11
        let rowY = min(size.height * (wide ? 0.73 : 0.72), open.height - diameter / 2 - 14)
        let sideY = wide
            ? min(size.height * 0.5, open.height / 2)
            : min(rowY, open.height - wheelSize.height / 2 - 14)
        let wheelX = open.width - wheelSize.width / 2 - 12
        let middleX = wheelX - wheelSize.width / 2 - 12 - diameter / 2
        // Upright there is no room beside the picture's middle: all in one row, the thumbs' way round.
        let pairX = wide ? size.width / 2 : min(size.width * 0.3, middleX - diameter * 2 - 11)

        ZStack {
            MouseButton(part: .left, onMove: move, onButton: { press(0, $0) })
                .position(x: pairX - half, y: rowY)
            MouseButton(part: .right, onMove: move, onButton: { press(1, $0) })
                .position(x: pairX + half, y: rowY)
            MouseButton(part: .middle, onMove: move, onButton: { press(2, $0) })
                .position(x: middleX, y: sideY)
            WheelStrip(size: wheelSize) { viewModel.onMouseWheel?($0) }
                .position(x: wheelX, y: sideY)
        }
        .frame(width: size.width, height: size.height)
    }

    private func move(_ delta: CGPoint, _ dt: CFTimeInterval) {
        viewModel.onMouseMove?(delta, dt)
    }

    private func press(_ button: UInt8, _ down: Bool) {
        if down { viewModel.triggerLightHaptic() }
        viewModel.onMouseButton?(button, down)
    }
}

private struct MouseButton: View {
    let part: MouseGlyph.Part
    let onMove: (CGPoint, CFTimeInterval) -> Void
    let onButton: (Bool) -> Void

    @State private var pressed = false
    @State private var sliding = false

    var body: some View {
        MouseGlyph(part: part)
            .frame(width: 17, height: 24)
            .frame(width: 50, height: 50)
            .background(Color(white: pressed ? 0.75 : 0.35).opacity(pressed ? 0.7 : 0.55), in: Circle())
            .overlay(Circle().stroke(Color.white.opacity(0.28), lineWidth: 0.75))
            .overlay(TouchPad { touch in
                switch touch {
                case .down:
                    pressed = true
                    sliding = false
                    onButton(true)
                case let .move(delta, total, dt):
                    // A thumb that only presses never sits quite still.
                    if !sliding && hypot(total.x, total.y) < 10 { return }
                    sliding = true
                    onMove(delta, dt)
                case .up:
                    pressed = false
                    onButton(false)
                }
            })
            .accessibilityElement()
            .accessibilityLabel(part.label)
            .accessibilityAddTraits(.isButton)
    }
}

/// A mouse seen from above with the part this button stands for in blue.
struct MouseGlyph: View {
    enum Part {
        case left, right, middle

        var label: String {
            switch self {
            case .left: return "鼠标左键"
            case .right: return "鼠标右键"
            case .middle: return "鼠标中键"
            }
        }
    }

    let part: Part

    var body: some View {
        Canvas { ctx, size in
            let line: CGFloat = 1.4
            let r = CGRect(origin: .zero, size: size).insetBy(dx: line / 2, dy: line / 2)
            let body = Path(roundedRect: r, cornerRadius: r.width / 2)
            let split = r.minY + r.height * 0.42
            let blue = GraphicsContext.Shading.color(PanelStyle.accentText)
            if part != .middle {
                var inside = ctx
                inside.clip(to: body)
                let x = part == .left ? r.minX : r.midX
                inside.fill(Path(CGRect(x: x, y: r.minY, width: r.width / 2, height: split - r.minY)), with: blue)
            }
            let white = GraphicsContext.Shading.color(.white)
            ctx.stroke(body, with: white, lineWidth: line)
            var lines = Path()
            lines.move(to: CGPoint(x: r.minX, y: split))
            lines.addLine(to: CGPoint(x: r.maxX, y: split))
            lines.move(to: CGPoint(x: r.midX, y: r.minY))
            lines.addLine(to: CGPoint(x: r.midX, y: split))
            ctx.stroke(lines, with: white, lineWidth: line)
            if part == .middle {
                let w = r.width * 0.36
                let wheel = CGRect(x: r.midX - w / 2, y: r.minY + r.height * 0.12, width: w, height: r.height * 0.26)
                ctx.fill(Path(roundedRect: wheel, cornerRadius: w / 2), with: blue)
            }
        }
    }
}

/// A wheel that springs back: held up or down it scrolls, the further the faster.
private struct WheelStrip: View {
    let size: CGSize
    let onWheel: (Int16) -> Void

    @State private var pull: CGFloat = 0
    @State private var ticker = WheelTicker()

    var body: some View {
        let knob: CGFloat = 40
        let travel = (size.height - knob) / 2 - 3
        Capsule()
            .fill(Color(white: 0.35).opacity(0.55))
            .overlay(Capsule().stroke(Color.white.opacity(0.28), lineWidth: 0.75))
            .overlay {
                VStack(spacing: 4) {
                    Image(systemName: "arrowtriangle.up.fill")
                    Circle().frame(width: 4, height: 4)
                    Image(systemName: "arrowtriangle.down.fill")
                }
                .font(.system(size: 7))
                .foregroundStyle(Color(white: 0.35))
                .frame(width: size.width - 5, height: knob)
                .background(Color.white.opacity(0.92), in: Capsule())
                .offset(y: pull * travel)
            }
            .frame(width: size.width, height: size.height)
            .overlay(TouchPad { touch in
                switch touch {
                case .down:
                    ticker.start(onWheel)
                case let .move(_, total, _):
                    pull = max(-1, min(1, total.y / travel))
                    ticker.pull = pull
                case .up:
                    ticker.stop()
                    withAnimation(.spring(response: 0.25, dampingFraction: 0.7)) { pull = 0 }
                }
            })
            .onDisappear { ticker.stop() }
            .accessibilityElement()
            .accessibilityLabel("鼠标滚轮")
    }
}

private final class WheelTicker {
    /// -1 (all the way up) ... 1.
    var pull: CGFloat = 0
    private var link: CADisplayLink?
    private var last: CFTimeInterval = 0
    private var rest: Double = 0
    private var send: ((Int16) -> Void)?

    func start(_ send: @escaping (Int16) -> Void) {
        stop()
        self.send = send
        let l = CADisplayLink(target: self, selector: #selector(tick(_:)))
        l.add(to: .main, forMode: .common)
        link = l
    }

    func stop() {
        link?.invalidate()
        link = nil
        send = nil
        pull = 0
        last = 0
        rest = 0
    }

    @objc private func tick(_ l: CADisplayLink) {
        let dt = last == 0 ? 0 : min(l.timestamp - last, 0.1)
        last = l.timestamp
        let t = Double(abs(pull))
        guard t > 0.12 else { return }
        let notchesPerSecond = 2 + 26 * t * t
        rest += (pull < 0 ? 1 : -1) * notchesPerSecond * 120 * dt
        let units = Int16(clamping: Int(rest))
        if units != 0 {
            rest -= Double(units)
            send?(units)
        }
    }
}

// MARK: - Touches as they come

private enum PadTouch {
    case down
    /// Since the last one, since the finger came down, and the time since the last one.
    case move(delta: CGPoint, total: CGPoint, dt: CFTimeInterval)
    /// Lifted, or taken away by the system: a button never stays down.
    case up
}

/// One finger's touches from UIKit: a SwiftUI gesture that is cancelled says nothing, which would
/// leave the mouse button down on the host.
private struct TouchPad: UIViewRepresentable {
    let onTouch: (PadTouch) -> Void

    func makeUIView(context: Context) -> TouchPadView { TouchPadView() }

    func updateUIView(_ view: TouchPadView, context: Context) { view.onTouch = onTouch }

    static func dismantleUIView(_ view: TouchPadView, coordinator: ()) { view.end() }
}

private final class TouchPadView: UIView {
    var onTouch: ((PadTouch) -> Void)?
    private var finger: UITouch?
    private var downAt: CGPoint = .zero
    private var lastAt: CGPoint = .zero
    private var lastTime: CFTimeInterval = 0

    override func touchesBegan(_ touches: Set<UITouch>, with event: UIEvent?) {
        guard finger == nil, let t = touches.first else { return }
        finger = t
        downAt = t.location(in: nil)
        lastAt = downAt
        lastTime = t.timestamp
        onTouch?(.down)
    }

    override func touchesMoved(_ touches: Set<UITouch>, with event: UIEvent?) {
        guard let t = finger, touches.contains(t) else { return }
        let p = t.location(in: nil)
        let delta = CGPoint(x: p.x - lastAt.x, y: p.y - lastAt.y)
        let dt = max(0.001, t.timestamp - lastTime)
        lastAt = p
        lastTime = t.timestamp
        onTouch?(.move(delta: delta, total: CGPoint(x: p.x - downAt.x, y: p.y - downAt.y), dt: dt))
    }

    override func touchesEnded(_ touches: Set<UITouch>, with event: UIEvent?) {
        if let t = finger, touches.contains(t) { end() }
    }

    override func touchesCancelled(_ touches: Set<UITouch>, with event: UIEvent?) {
        if let t = finger, touches.contains(t) { end() }
    }

    func end() {
        guard finger != nil else { return }
        finger = nil
        onTouch?(.up)
    }
}
