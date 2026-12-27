import CoreGraphics
import CVirtualDisplay
import Foundation
import UulanAppleCore

/// A display of the host's own making for a Mac that has none: its monitor went into deep
/// standby and dropped off the bus (waking can't bring it back), or it's unplugged. macOS then
/// shows a 1920x1080 60 Hz placeholder, which sessions would otherwise stream. This one takes
/// the viewer's screen size and scale (Hello's screen trailer) and goes away 15 s after the last
/// session using it ends (a reconnect in between keeps it, and the windows on it), or at once
/// when a real display is back during one.
///
/// Also the display a second screen (副屏: SecondScreen.swift) shows, beside the Mac's own.
final class VirtualScreen {
    /// Whose second screen it is.
    struct Device: Equatable {
        var id: String
        var name: String
    }

    struct Spec: Equatable, CustomStringConvertible {
        var pixelWidth: Int
        var pixelHeight: Int
        var hiDPI: Bool
        var hz: Int
        var device: Device?

        /// What System Settings calls it.
        var name: String { device.map { "\($0.name.isEmpty ? "uulan" : $0.name) 副屏" } ?? "uulan 虚拟屏幕" }

        var logicalWidth: Int { hiDPI ? pixelWidth / 2 : pixelWidth }
        var logicalHeight: Int { hiDPI ? pixelHeight / 2 : pixelHeight }
        /// macOS remembers a display's resolution and arrangement by vendor, product and serial: one per
        /// spec (distinguishing 60 / 120 / 144 Hz), so another spec's never comes back.
        var serial: UInt32 {
            // A second screen: one per device, too (FNV-1a).
            if let device {
                let key = "\(device.id) \(pixelWidth)x\(pixelHeight) \(hiDPI) \(hz)"
                return key.utf8.reduce(0x811C_9DC5) { ($0 ^ UInt32($1)) &* 0x0100_0193 }
            }
            let hzBits: UInt32 = hz > 120 ? 2 : (hz > 60 ? 1 : 0)
            return (hiDPI ? 1 << 31 : 0) | (hzBits << 29) | (UInt32(pixelWidth & 0x7FFF) << 14) | UInt32(pixelHeight & 0x3FFF)
        }

        var description: String {
            "\(pixelWidth)x\(pixelHeight)" + (hiDPI ? " (HiDPI, looks like \(logicalWidth)x\(logicalHeight))" : "") + " \(hz)Hz"
        }
    }

    /// EDID vendor of ours: not a valid PNP ID, so no real monitor has it.
    static let vendor: UInt32 = 0x7575
    // macOS's placeholder for no display: vendor 'unkn', model 'virt'.
    private static let placeholderVendor: UInt32 = 0x756E_6B6E
    private static let placeholderModel: UInt32 = 0x7669_7274

    private static let lock = NSLock()
    private static var current: VirtualScreen?
    private static var users = 0
    private static var removal: DispatchWorkItem?
    private static let queue = DispatchQueue(label: "uulan.virtual-screen")
    /// The displays this process made, by id (a lock of its own: `lock` may be held then).
    private static let specsLock = NSLock()
    private static var specs: [CGDirectDisplayID: Spec] = [:]

    private let handle: UnsafeMutableRawPointer
    let id: CGDirectDisplayID
    /// As it was made: macOS remembers the arrangement it had then with it.
    private let made: Spec
    private(set) var requestedSpec: Spec
    /// What it came to be (the rate can be lower).
    private(set) var spec: Spec

    /// UULAN_VIRTUAL_DISPLAY=always: sessions stream the virtual display even with real ones
    /// around (it extends the desktop). For testing it, and the multi-display work it's meant for.
    static let forced = ProcessInfo.processInfo.environment["UULAN_VIRTUAL_DISPLAY"] == "always"

    /// Test hook: UULAN_TEST_UNPLUGGED=path: while a file is there, the real displays count as
    /// unplugged.
    private static let testUnplugged = ProcessInfo.processInfo.environment["UULAN_TEST_UNPLUGGED"]

    /// Neither macOS's placeholder nor ours (by id as well: this process may not see what a display
    /// it made says about itself).
    private static func isReal(_ id: CGDirectDisplayID) -> Bool {
        spec(of: id) == nil && !isPlaceholder(id) && CGDisplayVendorNumber(id) != vendor
            && testUnplugged.map { !FileManager.default.fileExists(atPath: $0) } != false
    }

    /// The displays the Mac really has: active, neither macOS's placeholder nor ours.
    static func realDisplays() -> [CGDirectDisplayID] { activeDisplays().filter(isReal) }

    /// Those and the ones asleep or mirroring another display (超级屏 mirrors them all: not active then).
    static func realOnlineDisplays() -> [CGDirectDisplayID] { DisplayWake.onlineDisplays().filter(isReal) }

    /// The real displays a session can stream, those asleep included: not the ones that only repeat
    /// another. (One that repeats the stand-in, once that has gone.)
    static func streamableDisplays() -> [CGDirectDisplayID] {
        let standIn = shared
        return realOnlineDisplays().filter { id in
            let master = CGDisplayMirrorsDisplay(id)
            return CGDisplayIsActive(id) != 0 || master == kCGNullDirectDisplay || master == standIn
        }
    }

    /// Not a display of the Mac's own: one this process made, or macOS's placeholder.
    static func isStandIn(_ id: CGDirectDisplayID) -> Bool { spec(of: id) != nil || isPlaceholder(id) }

    static func isPlaceholder(_ id: CGDirectDisplayID) -> Bool {
        CGDisplayVendorNumber(id) == placeholderVendor && CGDisplayModelNumber(id) == placeholderModel
    }

    static func activeDisplays() -> [CGDirectDisplayID] {
        var n: UInt32 = 0
        CGGetActiveDisplayList(0, nil, &n)
        var ids = [CGDirectDisplayID](repeating: 0, count: Int(n))
        CGGetActiveDisplayList(n, &ids, &n)
        return Array(ids.prefix(Int(n)))
    }

    /// The display for a viewer showing the session on `screen` (pixels, scale in percent);
    /// whatever stream size it asked for; without one (older viewers), that size (`reqW`/`reqH`),
    /// else 1920x1080. Supports 60 / 120 / 144 Hz.
    static func spec(screen: (Int, Int, Int)?, reqW: Int, reqH: Int, fps: Int) -> Spec {
        let (sw, sh, scale) = screen ?? (reqW >= 640 && reqH >= 480 ? (reqW, reqH, 100) : (1920, 1080, 100))
        // At most 8K; even sizes, so a HiDPI mode is exactly half.
        let fit = min(1, 7680 / Double(sw), 4320 / Double(sh))
        var w = max(640, Int(Double(sw) * fit)) & ~1
        let h = max(480, Int(Double(sh) * fit)) & ~1
        // At 100% (a screen without scaling, or a 超级屏 picked without HiDPI) all the room its
        // pixels give, if macOS shows that many at 1x: 5120x2000 it does, 4608x2592 and 5120x2160
        // come up as 1080p (macOS 27.3).
        let plain = screen != nil && scale <= 100 && w * h <= 5120 * 2000
        // 2x HiDPI for Retina / phone scales (>= 175%, so 2K@150% isn't forced down to 1280x720)
        // and past 3440x1800, keeping logical height usable on ultrawides like 3840x1080.
        let hiDPI = (scale >= 175 && w / 2 >= 960 && h / 2 >= 540)
            || ((w > 3440 || h > 1800) && h / 2 >= 600 && !plain)
        w = usableWidth(w, hiDPI: hiDPI)
        let hz = fps > 120 ? 144 : (fps > 60 ? 120 : 60)
        return Spec(pixelWidth: w, pixelHeight: h, hiDPI: hiDPI, hz: hz)
    }

    /// A virtual display exactly 3840 or 4096 points wide never comes online (macOS 27.3,
    /// whatever its height, scale and rate); two points less does.
    static func usableWidth(_ w: Int, hiDPI: Bool) -> Int {
        let points = hiDPI ? 2 : 1
        return w == 3840 * points || w == 4096 * points ? w - 2 * points : w
    }

    /// The virtual display for a session starting while the Mac has no display of its own, or for a
    /// second screen: made, or the one still there from the last session (at `spec` now, unless another
    /// session has it), if that was for the same device.
    /// Held until `release()`. Nil if it can't be made.
    static func acquire(_ spec: Spec) -> CGDirectDisplayID? {
        lock.lock()
        defer { lock.unlock() }
        removal?.cancel()
        removal = nil
        // (Gone if macOS dropped it.)
        if let cur = current, activeDisplays().contains(cur.id), cur.spec.device == spec.device, users > 0 || cur.resize(to: spec) {
            users += 1
            return cur.id
        }
        if let old = current {
            current = nil
            log("virtual display \(old.id) removed (remade as \(spec))")
        }
        guard let made = VirtualScreen(spec, spec.device == nil ? .standIn : .secondScreen) else { return nil }
        current = made
        users += 1
        return made.id
    }

    /// The one a session has `acquire`d, for a viewer whose screen is another one by now.
    static func fit(_ spec: Spec) {
        lock.lock()
        defer { lock.unlock() }
        if users <= 1 { _ = current?.resize(to: spec) }
    }

    /// A session that `acquire`d ended: the display goes 15 s after the last one. `now`: at once, and
    /// this returns when it is gone (macOS moves its windows to a real one).
    static func release(now: Bool = false) {
        lock.lock()
        users = max(0, users - 1)
        guard users == 0, let id = current?.id else { lock.unlock(); return }
        if now {
            current = nil
            lock.unlock()
            let deadline = Date().addingTimeInterval(5)
            while activeDisplays().contains(id) && Date() < deadline { Thread.sleep(forTimeInterval: 0.05) }
            log("virtual display \(id) removed (no longer needed)")
            return
        }
        defer { lock.unlock() }
        let work = DispatchWorkItem {
            lock.lock()
            defer { lock.unlock() }
            guard users == 0, let cur = current else { return }
            current = nil
            log("virtual display \(cur.id) removed (no session)")
        }
        removal = work
        queue.asyncAfter(deadline: .now() + 15, execute: work)
    }

    /// The one sessions share, if there is one.
    static var shared: CGDirectDisplayID? {
        lock.lock()
        defer { lock.unlock() }
        return current?.id
    }

    /// A display of its own (超级屏: SuperScreen), not the one sessions share; gone with the object.
    static func make(_ spec: Spec) -> VirtualScreen? { VirtualScreen(spec, .superScreen) }

    /// Products of their own to macOS, which remembers what mirrored a display: the real ones do 超级屏, and
    /// must not do the same to a stand-in when they come back. (1 was both, until 2026-12-23.)
    private enum Product: UInt32 { case standIn = 2, superScreen, secondScreen }

    private init?(_ spec: Spec, _ product: Product) {
        var displayId: CGDirectDisplayID = 0
        var actualHz: UInt32 = 0
        guard let handle = uulan_vd_create(
            spec.name, UInt32(spec.pixelWidth), UInt32(spec.pixelHeight), spec.hiDPI, UInt32(spec.hz),
            Self.vendor, product.rawValue, spec.serial, &displayId, &actualHz
        ) else {
            log("virtual display: could not be made (\(spec))")
            return nil
        }
        var effectiveSpec = spec
        if actualHz > 0 && Int(actualHz) != spec.hz {
            effectiveSpec.hz = Int(actualHz)
            log("virtual display \(displayId): requested \(spec.hz)Hz, fell back to \(actualHz)Hz")
        }
        self.handle = handle
        self.id = displayId
        self.made = effectiveSpec
        self.requestedSpec = spec
        self.spec = effectiveSpec
        Self.specsLock.lock(); Self.specs[displayId] = effectiveSpec; Self.specsLock.unlock()
        // It comes online asynchronously.
        let deadline = Date().addingTimeInterval(3)
        while !Self.activeDisplays().contains(id) && Date() < deadline {
            Thread.sleep(forTimeInterval: 0.05)
        }
        guard Self.activeDisplays().contains(id) else {
            log("virtual display \(id) did not come online within 3 s")
            return nil
        }
        let mode = Self.configure(id, effectiveSpec)
        log("virtual display \(id) made: \(effectiveSpec), mode \(mode)")
    }

    deinit {
        Self.specsLock.lock(); Self.specs[id] = nil; Self.specsLock.unlock()
        uulan_vd_destroy(handle)
    }

    /// Another size, scale or rate in place: windows, arrangement and what mirrors it (`mirrored`:
    /// others do) stay. Blocks until it is there (half a second to a second). False: it can't, and is
    /// as it was, or gone.
    func resize(to new: Spec, mirrored: Bool = false) -> Bool {
        guard new != requestedSpec else { return true }
        let from = Date(), was = spec
        let back = mirrored && (new.pixelWidth, new.pixelHeight, new.hiDPI) == (made.pixelWidth, made.pixelHeight, made.hiDPI)
        var hz: UInt32 = 0
        guard uulan_vd_resize(handle, UInt32(new.pixelWidth), UInt32(new.pixelHeight), new.hiDPI, UInt32(new.hz),
                              back ? UInt32(made.hz) : 0, &hz) else {
            log("virtual display \(id): can't change from \(was) to \(new)")
            return false
        }
        requestedSpec = new
        spec = new
        if hz > 0 { spec.hz = Int(hz) }
        Self.specsLock.lock(); Self.specs[id] = spec; Self.specsLock.unlock()
        let deadline = from.addingTimeInterval(3)
        let there = { [self] in
            let size = CGDisplayBounds(id).size
            return Int(size.width) == new.logicalWidth && Int(size.height) == new.logicalHeight
        }
        while !there() && Date() < deadline { Thread.sleep(forTimeInterval: 0.01) }
        log(String(format: "virtual display %u: %@ now, was %@ (%.0f ms%@)", id, "\(spec)", "\(was)",
                   Date().timeIntervalSince(from) * 1000, there() ? "" : ", not seen here yet"))
        return true
    }

    /// Makes the display the main one if macOS's placeholder is still around (not when there are
    /// real displays: forced). Its mode needs nothing: it has only the one asked for. Returns what
    /// it shows, for the log.
    private static func configure(_ id: CGDirectDisplayID, _ spec: Spec) -> String {
        if CGDisplayIsMain(id) == 0 && activeDisplays().allSatisfy({ $0 == id || isPlaceholder($0) }) {
            var cfg: CGDisplayConfigRef?
            if CGBeginDisplayConfiguration(&cfg) == .success {
                // The main display is the one at the origin.
                CGConfigureDisplayOrigin(cfg, id, 0, 0)
                for other in activeDisplays() where other != id {
                    CGConfigureDisplayOrigin(cfg, other, Int32(spec.logicalWidth), 0)
                }
                CGCompleteDisplayConfiguration(cfg, .forSession)
            }
        }
        let main = CGDisplayIsMain(id) != 0 ? ", main" : ""
        guard let now = CGDisplayCopyDisplayMode(id) else { return "not listed in this process\(main)" }
        return "\(now.pixelWidth)x\(now.pixelHeight) as \(now.width)x\(now.height) \(Int(now.refreshRate))Hz\(main)"
    }

    /// The spec of a display this process made, if `id` is one (for when CoreGraphics doesn't
    /// list its mode here).
    static func spec(of id: CGDirectDisplayID) -> Spec? {
        specsLock.lock()
        defer { specsLock.unlock() }
        return specs[id]
    }
}
