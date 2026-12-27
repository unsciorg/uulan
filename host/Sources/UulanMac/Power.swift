import CoreGraphics
import Foundation
import IOKit.pwr_mgt
import UulanAppleCore

/// While a viewer is connected the display must not sleep on idle: the person at the other end
/// is looking at it even when they don't touch anything, and a sleeping display drops out of
/// ScreenCaptureKit (the stream stops with "no display to capture"). Also keeps the Mac from
/// idle-sleeping and the screen saver / lock from starting. Released when the session ends.
final class DisplayAwake {
    private let lock = NSLock()
    private var id: IOPMAssertionID = 0
    private var held = false

    init(label: String) {
        var aid: IOPMAssertionID = 0
        let r = IOPMAssertionCreateWithName(
            kIOPMAssertionTypePreventUserIdleDisplaySleep as CFString,
            IOPMAssertionLevel(kIOPMAssertionLevelOn),
            "uulan: \(label)" as CFString, &aid)
        if r == kIOReturnSuccess {
            id = aid
            held = true
        } else {
            log("power: could not keep the display awake (IOPMAssertionCreateWithName \(r))")
        }
    }

    func release() {
        lock.lock()
        let wasHeld = held
        held = false
        lock.unlock()
        if wasHeld { IOPMAssertionRelease(id) }
    }

    deinit { release() }
}

/// Remote input is posted at the session event tap, which the HID system doesn't see: on its own
/// it neither resets the idle timer nor wakes a display that went to sleep. Declare it as user
/// activity (at most once a second, off the input path).
enum RemoteActivity {
    private static let lock = NSLock()
    private static var lastUs: UInt64 = 0
    private static var id: IOPMAssertionID = 0
    private static let queue = DispatchQueue(label: "uulan.power", qos: .userInitiated)

    static func poke() {
        let now = Clock.nowUs()
        lock.lock()
        if lastUs != 0 && now &- lastUs < 1_000_000 {
            lock.unlock()
            return
        }
        lastUs = now
        lock.unlock()
        queue.async {
            var aid = id   // reusing the id updates the same assertion instead of piling up new ones
            IOPMAssertionDeclareUserActivity("uulan: remote input" as CFString, kIOPMUserActiveLocal, &aid)
            id = aid
        }
    }
}

/// A display that went to sleep on idle drops out of CGGetActiveDisplayList and ScreenCaptureKit,
/// so a viewer connecting while the screen is off got "can't start capture" until something else
/// woke it (someone at the Mac, or another remote tool). Wake it first, as a key press would.
enum DisplayWake {
    private static var id: IOPMAssertionID = 0
    private static let lock = NSLock()

    /// Declares user activity (powers the displays on, resets the idle timer) and waits until
    /// `display` (0 = the main one) is awake, at most `timeout`. Returns the seconds it waited;
    /// nil if it was still asleep at the deadline.
    @discardableResult
    static func wake(_ display: CGDirectDisplayID, timeout: TimeInterval = 5) -> TimeInterval? {
        lock.lock()
        var aid = id
        IOPMAssertionDeclareUserActivity("uulan: viewer connected" as CFString, kIOPMUserActiveLocal, &aid)
        id = aid
        lock.unlock()
        let start = Date()
        while sleeping(display) {
            if Date().timeIntervalSince(start) >= timeout { return nil }
            Thread.sleep(forTimeInterval: 0.05)
        }
        return Date().timeIntervalSince(start)
    }

    /// `display` (0 or not connected = the main one) is asleep, or every display is. False on a
    /// Mac with no display at all: there is nothing to wake.
    static func sleeping(_ display: CGDirectDisplayID) -> Bool {
        let online = onlineDisplays()
        if online.isEmpty { return false }
        var active: UInt32 = 0
        CGGetActiveDisplayList(0, nil, &active)
        if active == 0 { return true }
        let target = online.contains(display) ? display : CGMainDisplayID()
        return CGDisplayIsAsleep(target) != 0
    }

    static func onlineDisplays() -> [CGDirectDisplayID] {
        var n: UInt32 = 0
        CGGetOnlineDisplayList(0, nil, &n)
        var ids = [CGDirectDisplayID](repeating: 0, count: Int(n))
        CGGetOnlineDisplayList(n, &ids, &n)
        return Array(ids.prefix(Int(n)))
    }

    /// (CGDisplayIsOnline doesn't tell: for a display that is gone it returns -1.)
    static func isOnline(_ id: CGDirectDisplayID) -> Bool { onlineDisplays().contains(id) }
}
