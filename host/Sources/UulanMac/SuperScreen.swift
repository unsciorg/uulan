import CoreGraphics
import Foundation
import UulanAppleCore

/// 超级屏 on a Mac: a virtual display of the viewer's choosing that every real display mirrors, so
/// it is the only one the desktop has and macOS gathers all windows on it. The session streams it
/// (HostSessionAdapter.startSuperScreen); the real displays, showing it too, are black meanwhile
/// (PrivacyScreen.setDark). On a Mac without a display the virtual one standing in mirrors it.
///
/// Another size changes the virtual display in place: the real ones go on mirroring it, and no
/// window moves away.
///
/// The arrangement is changed for this app only: should it crash, macOS puts the user's back (and
/// the virtual display goes with the process).
final class SuperScreen {
    private struct Real {
        let id: CGDirectDisplayID
        /// The display it mirrored before (none: kCGNullDirectDisplay).
        let master: CGDirectDisplayID
        let bounds: CGRect
        let mode: CGDisplayMode?

        init(_ id: CGDirectDisplayID) {
            self.id = id
            master = CGDisplayMirrorsDisplay(id)
            bounds = CGDisplayBounds(id)
            mode = CGDisplayCopyDisplayMode(id)
        }

        /// It is as it was. (One that mirrors another is like that one.)
        var isBack: Bool {
            guard CGDisplayMirrorsDisplay(id) == master else { return false }
            guard master == kCGNullDirectDisplay, let was = mode, let now = CGDisplayCopyDisplayMode(id) else { return true }
            return CGDisplayBounds(id) == bounds && now.pixelWidth == was.pixelWidth && now.refreshRate == was.refreshRate
        }
    }

    private var screen: VirtualScreen?
    /// As they were before 超级屏 (the stand-in for a missing one among them).
    private let reals: [Real]
    /// Plugged in while it is on, as told in the log.
    private var late: [CGDirectDisplayID] = []
    let id: CGDirectDisplayID
    private(set) var spec: VirtualScreen.Spec
    /// The size picked for it: pixels, scale % (0 × 0: the viewer's screen).
    var size: (Int, Int, Int)

    /// Blocks until the windows' new home is the only display (about three seconds). `now`: called
    /// just before the desktop moves, when making the display (about a second) is over.
    init(_ spec: VirtualScreen.Spec, size: (Int, Int, Int), now: () -> Void) throws {
        self.spec = spec
        self.size = size
        reals = (VirtualScreen.realOnlineDisplays() + [VirtualScreen.shared].compactMap { $0 }).map(Real.init)
        // (macOS may remember it from the last time, and have them mirror it as soon as it is there.)
        PrivacyScreen.expect([Self.place(spec)], captured: true)
        // (Nothing else refers to it: it goes as soon as `end` lets go of it.)
        screen = VirtualScreen.make(spec)
        guard let virt = screen?.id else {
            PrivacyScreen.expect(reals.map(\.bounds), captured: true)
            throw HostError.capture("macOS 没有建出这块虚拟显示器")
        }
        id = virt
        let all = loose()
        now()
        PrivacyScreen.expect([Self.place(spec)])
        let st = gather(all)
        guard st == .success, gathered(all) else {
            end()
            throw HostError.capture("实体显示器没法镜像虚拟显示器（\(st.rawValue)）")
        }
        log("super screen: \(VirtualScreen.spec(of: virt) ?? spec) on display \(virt), mirrored by \(reals.map { "\($0.id)" }.joined(separator: ", "))")
    }

    /// Where it is on the desktop, as the only display.
    private static func place(_ spec: VirtualScreen.Spec) -> CGRect {
        CGRect(x: 0, y: 0, width: spec.logicalWidth, height: spec.logicalHeight)
    }

    /// Another size in place. False: it can't be had that way.
    func resize(to new: VirtualScreen.Spec, size: (Int, Int, Int)) -> Bool {
        if new != spec {
            PrivacyScreen.expect([Self.place(new)])
            guard screen?.resize(to: new, mirrored: true) == true else { return false }
        }
        spec = new
        self.size = size
        let out = loose()
        guard !out.isEmpty else { return true }
        log("super screen: at another size, \(out.map { "\($0)" }.joined(separator: ", ")) no longer mirrored it")
        return gather(out) == .success && gathered(out)
    }

    /// The displays that don't mirror the virtual one: each has a desktop of its own, where windows
    /// would get lost.
    private func loose() -> [CGDirectDisplayID] {
        let all = Set(reals.map(\.id) + VirtualScreen.realOnlineDisplays())
        return DisplayWake.onlineDisplays().filter { all.contains($0) && CGDisplayMirrorsDisplay($0) != id }
    }

    /// `others` are to mirror the virtual one, which makes it the main one.
    private func gather(_ others: [CGDirectDisplayID]) -> CGError {
        Self.configure { cfg in
            CGConfigureDisplayOrigin(cfg, id, 0, 0)
            for d in others { CGConfigureDisplayMirrorOfDisplay(cfg, d, id) }
        }
    }

    /// Blocks until they do. False: they don't, after 5 s.
    private func gathered(_ others: [CGDirectDisplayID]) -> Bool {
        Self.wait { CGDisplayIsMain(id) == 1 && others.allSatisfy { CGDisplayMirrorsDisplay($0) == id } }
    }

    /// Looked at while it is on: a real display plugged in since mirrors it too. False: the virtual
    /// one is gone.
    func keep() -> Bool {
        guard DisplayWake.isOnline(id) else { return false }
        let new = loose()
        if !new.isEmpty {
            let st = gather(new)
            if new != late {
                let what = st == .success ? "mirrors it too" : "can't mirror it (\(st.rawValue))"
                log("super screen: display \(new.map { "\($0)" }.joined(separator: ", ")) is there now, \(what)")
            }
        }
        late = new
        return true
    }

    /// The real displays as they were, the virtual one gone (macOS moves its windows to them).
    func end() {
        guard let gone = screen?.id else { return }
        let there = DisplayWake.onlineDisplays()
        let all = reals.filter { there.contains($0.id) }
        PrivacyScreen.expect(all.map(\.bounds))
        // The mirroring goes with it, and macOS arranges the displays as it knows them. (To undo the
        // mirroring first takes twice as long.)
        screen = nil
        let back = Self.wait {
            !DisplayWake.isOnline(gone) && all.allSatisfy { CGDisplayMirrorsDisplay($0.id) == $0.master && ($0.master != kCGNullDirectDisplay || CGDisplayIsActive($0.id) == 1) }
        }
        let other = all.count == reals.count ? all.filter { !$0.isBack } : []
        if !other.isEmpty {
            let st = Self.configure { cfg in
                for r in other {
                    CGConfigureDisplayMirrorOfDisplay(cfg, r.id, r.master)
                    guard r.master == kCGNullDirectDisplay else { continue }
                    if let mode = r.mode { CGConfigureDisplayWithDisplayMode(cfg, r.id, mode, nil) }
                    CGConfigureDisplayOrigin(cfg, r.id, Int32(r.bounds.minX), Int32(r.bounds.minY))
                }
            }
            log("super screen: \(other.map { "\($0.id)" }.joined(separator: ", ")) came back another way, \(st == .success ? "put right" : "and can't be put right (\(st.rawValue))")")
        }
        log("super screen: off, real displays \(back ? "back" : "not all back within 5 s")")
    }

    deinit { end() }

    private static func configure(_ change: (CGDisplayConfigRef?) -> Void) -> CGError {
        var cfg: CGDisplayConfigRef?
        let st = CGBeginDisplayConfiguration(&cfg)
        guard st == .success else { return st }
        change(cfg)
        return CGCompleteDisplayConfiguration(cfg, .forAppOnly)
    }

    /// Displays change asynchronously.
    private static func wait(_ cond: () -> Bool) -> Bool {
        let deadline = Date().addingTimeInterval(5)
        while !cond() {
            if Date() > deadline { return false }
            Thread.sleep(forTimeInterval: 0.02)
        }
        return true
    }
}
