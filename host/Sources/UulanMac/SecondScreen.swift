import CoreGraphics
import Foundation
import UulanAppleCore

/// 副屏: this Mac's desktop extended onto the viewer's device. The session streams a virtual
/// display of that device's own (VirtualScreen, held like any other); where it goes beside the
/// real ones is the engine's decision (crates/host-core/src/second_screen.rs), and here is only
/// where the displays are and how one is moved.
enum SecondScreen {
    /// The display for a device that asks for `screen` (pixels, scale: 200 = HiDPI, 100 = 1x; made
    /// for its screen by `second_screen::monitor`). Its own serial, so macOS keeps nothing of
    /// another device's for it.
    static func spec(screen: (Int, Int, Int), fps: Int, device: VirtualScreen.Device) -> VirtualScreen.Spec {
        let hiDPI = screen.2 >= 175
        let (sw, sh) = (Double(max(1, screen.0)), Double(max(1, screen.1)))
        var fit = min(1, 7680 / max(sw, sh), 4320 / min(sw, sh))
        // More pixels than this come up as 1080p at 1x (VirtualScreen.spec).
        if !hiDPI { fit = min(fit, (5120 * 2000 / (sw * sh)).squareRoot()) }
        var w = max(640, Int(sw * fit)) & ~1
        let h = max(480, Int(sh * fit)) & ~1
        w = VirtualScreen.usableWidth(w, hiDPI: hiDPI)
        let hz = fps > 120 ? 144 : (fps > 60 ? 120 : 60)
        return VirtualScreen.Spec(pixelWidth: w, pixelHeight: h, hiDPI: hiDPI, hz: hz, device: device)
    }

    /// The real display the others are placed around: the main one, unless the person made the
    /// second screen that.
    private static func home(_ reals: [CGDirectDisplayID]) -> CGDirectDisplayID? {
        reals.first { CGDisplayIsMain($0) != 0 } ?? reals.first
    }

    /// {main, others, screen}: [left, top, right, bottom] in global points. Nil: `ours` is the only one.
    static func desk(_ ours: CGDirectDisplayID) -> [String: Any]? {
        let reals = VirtualScreen.realDisplays().filter { $0 != ours }
        guard let main = home(reals) else { return nil }
        let box = { (id: CGDirectDisplayID) -> [Int] in
            let b = CGDisplayBounds(id)
            return [Int(b.minX), Int(b.minY), Int(b.maxX), Int(b.maxY)]
        }
        return ["main": box(main), "others": reals.filter { $0 != main }.map(box), "screen": box(ours)]
    }

    /// Moves `ours` to (x, y) in global points and waits until it is there.
    static func place(_ ours: CGDirectDisplayID, x: Int, y: Int) throws {
        let reals = VirtualScreen.realDisplays().filter { $0 != ours }
        guard let main = home(reals) else { return }
        // The display at the origin is the main one: a real one, whichever was.
        let zero = CGDisplayBounds(main).origin
        var cfg: CGDisplayConfigRef?
        var st = CGBeginDisplayConfiguration(&cfg)
        guard st == .success else { throw HostError.capture("the arrangement can't be changed (\(st.rawValue))") }
        if zero != .zero {
            for id in reals {
                let o = CGDisplayBounds(id).origin
                CGConfigureDisplayOrigin(cfg, id, Int32(o.x - zero.x), Int32(o.y - zero.y))
            }
        }
        let to = CGPoint(x: Double(x) - zero.x, y: Double(y) - zero.y)
        CGConfigureDisplayOrigin(cfg, ours, Int32(to.x), Int32(to.y))
        st = CGCompleteDisplayConfiguration(cfg, .forSession)
        guard st == .success else { throw HostError.capture("the arrangement was not taken (\(st.rawValue))") }
        // It takes effect asynchronously; macOS may put it a little elsewhere, so edges meet.
        let deadline = Date().addingTimeInterval(2)
        while CGDisplayBounds(ours).origin != to && Date() < deadline {
            Thread.sleep(forTimeInterval: 0.02)
        }
    }
}
