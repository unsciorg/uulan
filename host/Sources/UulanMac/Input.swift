import AppKit
import CoreGraphics
import Foundation
import IOKit
import UulanAppleCore

/// Injects mouse/keyboard events received from the Windows client.
/// Needs Accessibility permission.
final class InputInjector {
    private let displayID: CGDirectDisplayID
    private let source: CGEventSource?
    private let lock = NSLock()

    private struct ActivePress {
        let eventNumber: Int64
        let clickState: Int64
    }

    private var activePresses: [UInt8: ActivePress] = [:]
    private var nextEventNumber: Int64 = 0
    private var draggedSinceDown = false

    private var pressedKeys: Set<UInt16> = []   // mac virtual keycodes
    private var modifiers: CGEventFlags = []
    private var lastPos = CGPoint.zero

    private var cachedBounds: CGRect
    private var lastBoundsRefreshUs: UInt64 = 0

    private var lastClickButton: UInt8 = 255
    private var lastClickTime: TimeInterval = 0
    private var lastClickPos = CGPoint.zero
    private var clickCount: Int64 = 0

    private var scrollAccX = 0.0
    private var scrollAccY = 0.0
    private let scrollScale: Double

    private static let modifierMask: CGEventFlags = [
        .maskShift, .maskControl, .maskAlternate, .maskCommand, .maskAlphaShift,
    ]

    init(displayID: CGDirectDisplayID, scrollScale: Double) {
        self.displayID = displayID
        self.scrollScale = scrollScale
        // Use combinedSessionState (fallback privateState) rather than hidSystemState so
        // synthetic drags do not conflict with physical HID button state on macOS 27+.
        source = CGEventSource(stateID: .combinedSessionState) ?? CGEventSource(stateID: .privateState)
        // Don't freeze the local mouse for 250 ms after each injected event.
        source?.localEventsSuppressionInterval = 0
        cachedBounds = CGDisplayBounds(displayID)
        lastBoundsRefreshUs = Clock.nowUs()
        lastPos = CGEvent(source: nil)?.location ?? .zero
    }

    /// Returns cached display bounds, refreshing lazily at most every 2 s to avoid
    /// calling CGDisplayBounds on every high-rate UDP mouseMove packet.
    private func displayBoundsLocked() -> CGRect {
        let now = Clock.nowUs()
        if now >= lastBoundsRefreshUs && (now - lastBoundsRefreshUs) >= 2_000_000 {
            cachedBounds = CGDisplayBounds(displayID)
            lastBoundsRefreshUs = now
        }
        return cachedBounds
    }

    private func pointLocked(_ x: UInt16, _ y: UInt16) -> CGPoint {
        let b = displayBoundsLocked()
        let px = b.origin.x + (Double(x) / 65535.0) * (b.width - 1)
        let py = b.origin.y + (Double(y) / 65535.0) * (b.height - 1)
        return CGPoint(x: px, y: py)
    }

    /// Exactly the modifiers the client holds. Nothing else is inherited from the event source:
    /// a stale Secondary-Fn bit (macOS sets it on arrows, F-keys, Home/End...) turned later letters
    /// into Globe shortcuts (Globe+D dictation, Globe+E emoji, Globe+M menu bar) and made system
    /// hotkeys such as Cmd+Space or Ctrl+Space stop matching.
    private func applyModifiersLocked(to ev: CGEvent) {
        ev.flags = ev.flags.intersection(.maskNonCoalesced).union(heldFlagsLocked(inherited: ev.flags))
    }

    /// The held modifiers as a real keyboard reports them: also which key it is (left or right;
    /// some apps tell press from release by that bit alone), and Caps Lock while it is on. The lock
    /// is the Mac's own state (its light), not a key we hold: without it every letter typed from the
    /// viewer stayed lowercase.
    private func heldFlagsLocked(inherited: CGEventFlags) -> CGEventFlags {
        var f = modifiers
        for kc in pressedKeys { f.formUnion(KeyMap.deviceFlag(kc)) }
        if capsLockOn() ?? inherited.contains(.maskAlphaShift) { f.insert(.maskAlphaShift) }
        return f
    }

    private var flagDiag = 0

    /// Keyboard events: the held modifiers plus the Fn / keypad bits a real keyboard sends for `kc`.
    private func applyKeyFlagsLocked(to ev: CGEvent, kc: UInt16) {
        let inherited = ev.flags.subtracting(Self.modifierMask).subtracting(.maskNonCoalesced)
        let auto = KeyMap.autoFlags(kc)
        let extra = inherited.subtracting(auto)
        if !extra.isEmpty && flagDiag < 40 {
            flagDiag += 1
            log("key flags: dropped inherited 0x\(String(extra.rawValue, radix: 16)) on mac key 0x\(String(kc, radix: 16))")
        }
        ev.flags = ev.flags.intersection(.maskNonCoalesced).union(heldFlagsLocked(inherited: ev.flags)).union(auto)
    }

    private func activeDragLocked() -> (button: UInt8, type: CGEventType, cgButton: CGMouseButton, press: ActivePress)? {
        if let p = activePresses[0] { return (0, .leftMouseDragged, .left, p) }
        if let p = activePresses[1] { return (1, .rightMouseDragged, .right, p) }
        if let (b, p) = activePresses.first {
            return (b, .otherMouseDragged, CGMouseButton(rawValue: UInt32(b)) ?? .center, p)
        }
        return nil
    }

    func mouseMove(x: UInt16, y: UInt16) {
        RemoteActivity.poke()
        lock.lock(); defer { lock.unlock() }
        let p = pointLocked(x, y)
        let drag = activeDragLocked()
        let type: CGEventType = drag?.type ?? .mouseMoved
        let btn: CGMouseButton = drag?.cgButton ?? .left
        guard let ev = CGEvent(mouseEventSource: source, mouseType: type, mouseCursorPosition: p, mouseButton: btn) else { return }
        applyModifiersLocked(to: ev)
        if let drag = drag {
            if p.x != lastPos.x || p.y != lastPos.y {
                draggedSinceDown = true
                clickCount = 0
            }
            ev.setIntegerValueField(.mouseEventNumber, value: drag.press.eventNumber)
            ev.setIntegerValueField(.mouseEventClickState, value: drag.press.clickState)
            if drag.button >= 2 { ev.setIntegerValueField(.mouseEventButtonNumber, value: Int64(drag.button)) }
        }
        ev.setIntegerValueField(.mouseEventDeltaX, value: Int64((p.x - lastPos.x).rounded()))
        ev.setIntegerValueField(.mouseEventDeltaY, value: Int64((p.y - lastPos.y).rounded()))
        ev.post(tap: .cgSessionEventTap)
        lastPos = p
    }

    /// Game mode: raw deltas from the client. The pointer moves by the delta (clamped to
    /// the display) and the event carries the delta, which is what games read.
    func mouseRelative(dx: Int16, dy: Int16) {
        RemoteActivity.poke()
        lock.lock(); defer { lock.unlock() }
        let b = displayBoundsLocked()
        var p = lastPos
        if !b.contains(p) { p = CGEvent(source: nil)?.location ?? CGPoint(x: b.midX, y: b.midY) }
        p.x = min(max(p.x + Double(dx), b.minX), b.maxX - 1)
        p.y = min(max(p.y + Double(dy), b.minY), b.maxY - 1)
        let drag = activeDragLocked()
        let type: CGEventType = drag?.type ?? .mouseMoved
        let btn: CGMouseButton = drag?.cgButton ?? .left
        guard let ev = CGEvent(mouseEventSource: source, mouseType: type, mouseCursorPosition: p, mouseButton: btn) else { return }
        applyModifiersLocked(to: ev)
        if let drag = drag {
            if dx != 0 || dy != 0 {
                draggedSinceDown = true
                clickCount = 0
            }
            ev.setIntegerValueField(.mouseEventNumber, value: drag.press.eventNumber)
            ev.setIntegerValueField(.mouseEventClickState, value: drag.press.clickState)
            if drag.button >= 2 { ev.setIntegerValueField(.mouseEventButtonNumber, value: Int64(drag.button)) }
        }
        ev.setIntegerValueField(.mouseEventDeltaX, value: Int64(dx))
        ev.setIntegerValueField(.mouseEventDeltaY, value: Int64(dy))
        ev.post(tap: .cgSessionEventTap)
        lastPos = p
    }

    /// `atCurrent`: game mode, press where the pointer already is.
    func mouseButton(_ button: UInt8, down: Bool, x: UInt16, y: UInt16, atCurrent: Bool = false) {
        RemoteActivity.poke()
        lock.lock(); defer { lock.unlock() }
        let p = atCurrent ? lastPos : pointLocked(x, y)
        let type: CGEventType
        let btn: CGMouseButton
        switch button {
        case 0: type = down ? .leftMouseDown : .leftMouseUp; btn = .left
        case 1: type = down ? .rightMouseDown : .rightMouseUp; btn = .right
        default: type = down ? .otherMouseDown : .otherMouseUp; btn = CGMouseButton(rawValue: UInt32(button)) ?? .center
        }
        if down {
            // Ignore duplicate down if this button is already held.
            if activePresses[button] != nil { return }
            // macOS doesn't derive click counts for synthetic events; apps need them for double-click.
            let now = ProcessInfo.processInfo.systemUptime
            let nextClick: Int64
            if !draggedSinceDown && button == lastClickButton && now - lastClickTime < NSEvent.doubleClickInterval
                && abs(p.x - lastClickPos.x) < 5 && abs(p.y - lastClickPos.y) < 5 {
                nextClick = clickCount + 1
            } else {
                nextClick = 1
            }
            let evNum = (nextEventNumber == Int64.max) ? 1 : (nextEventNumber + 1)
            guard let ev = CGEvent(mouseEventSource: source, mouseType: type, mouseCursorPosition: p, mouseButton: btn) else { return }
            nextEventNumber = evNum
            clickCount = nextClick
            draggedSinceDown = false
            lastClickButton = button
            lastClickTime = now
            lastClickPos = p
            let press = ActivePress(eventNumber: evNum, clickState: max(1, nextClick))
            applyModifiersLocked(to: ev)
            ev.setIntegerValueField(.mouseEventNumber, value: press.eventNumber)
            ev.setIntegerValueField(.mouseEventClickState, value: press.clickState)
            if button >= 2 { ev.setIntegerValueField(.mouseEventButtonNumber, value: Int64(button)) }
            activePresses[button] = press
            ev.post(tap: .cgSessionEventTap)
            lastPos = p
        } else {
            // Ignore stray up if this button is not currently held.
            guard let press = activePresses[button] else { return }
            guard let ev = CGEvent(mouseEventSource: source, mouseType: type, mouseCursorPosition: p, mouseButton: btn) else { return }
            applyModifiersLocked(to: ev)
            ev.setIntegerValueField(.mouseEventNumber, value: press.eventNumber)
            ev.setIntegerValueField(.mouseEventClickState, value: press.clickState)
            if button >= 2 { ev.setIntegerValueField(.mouseEventButtonNumber, value: Int64(button)) }
            ev.post(tap: .cgSessionEventTap)
            activePresses.removeValue(forKey: button)
            lastPos = p
        }
    }

    /// dx/dy in 1/120 wheel notches (Windows WHEEL_DELTA units).
    func scroll(dx: Int16, dy: Int16) {
        RemoteActivity.poke()
        lock.lock(); defer { lock.unlock() }
        scrollAccY += Double(dy) * scrollScale
        scrollAccX += Double(-dx) * scrollScale   // Windows +x = right, mac wheel2 + = left
        let iy = Int32(scrollAccY.rounded(.towardZero))
        let ix = Int32(scrollAccX.rounded(.towardZero))
        guard iy != 0 || ix != 0 else { return }
        scrollAccY -= Double(iy)
        scrollAccX -= Double(ix)
        guard let ev = CGEvent(scrollWheelEvent2Source: source, units: .pixel, wheelCount: 2,
                               wheel1: iy, wheel2: ix, wheel3: 0) else { return }
        applyModifiersLocked(to: ev)
        ev.post(tap: .cgSessionEventTap)
    }

    private var keyDiag = 0

    func key(scancode: UInt16, down: Bool, isRepeat: Bool) {
        RemoteActivity.poke()
        lock.lock(); defer { lock.unlock() }
        guard let kc = KeyMap.macKeyCode(scancode) else {
            if down { log("unmapped scancode 0x\(String(scancode, radix: 16))") }
            return
        }
        if kc == KeyMap.capsLock {
            // Synthetic caps-lock key events don't toggle the lock; flip it via IOHID.
            if down && !isRepeat { toggleCapsLock() }
            return
        }
        // A "repeat" for a key we never saw go down is a fresh press (its earlier key-up was lost).
        let isRepeat = isRepeat && pressedKeys.contains(kc)
        // Windows repeats a held Shift; a Mac keyboard never does, and an app that takes every
        // change of a modifier key as a press or release would see it let go.
        if down && KeyMap.modifierFlag(kc) != nil && pressedKeys.contains(kc) { return }
        if let flag = KeyMap.modifierFlag(kc) {
            if down { pressedKeys.insert(kc) } else { pressedKeys.remove(kc) }
            // A flag stays set while either the left or right key is held.
            let stillHeld = pressedKeys.contains { KeyMap.modifierFlag($0) == flag }
            if stillHeld { modifiers.insert(flag) } else { modifiers.remove(flag) }
        } else {
            if down { pressedKeys.insert(kc) } else { pressedKeys.remove(kc) }
        }
        guard let ev = CGEvent(keyboardEventSource: source, virtualKey: kc, keyDown: down) else { return }
        applyKeyFlagsLocked(to: ev, kc: kc)
        if isRepeat && keyDiag < 40 {
            // Diagnostics: repeats are what a lost key-up turns every later press into.
            keyDiag += 1
            log("key diag: sc=0x\(String(scancode, radix: 16)) mac=0x\(String(kc, radix: 16)) down=\(down) repeat=\(isRepeat) flags=0x\(String(ev.flags.rawValue, radix: 16)) held=\(pressedKeys.sorted().map { String($0, radix: 16) })")
        }
        if isRepeat { ev.setIntegerValueField(.keyboardEventAutorepeat, value: 1) }
        ev.post(tap: .cghidEventTap)
    }

    /// ⌘V where the focus is: files the viewer pasted are on the pasteboard by now. The viewer
    /// kept its V to itself; Command may still be held or not, the key carries it either way.
    func paste() {
        RemoteActivity.poke()
        lock.lock(); defer { lock.unlock() }
        let v: CGKeyCode = 0x09
        for down in [true, false] {
            guard let ev = CGEvent(keyboardEventSource: source, virtualKey: v, keyDown: down) else { continue }
            ev.flags = ev.flags.intersection(.maskNonCoalesced).union(.maskCommand)
            ev.post(tap: .cghidEventTap)
        }
    }

    /// Release everything (client lost focus / disconnected) so nothing gets stuck.
    /// Keeps `lock` held while posting synthetic mouse-ups so concurrent UDP mouseMove
    /// cannot interleave `.mouseMoved` before `.leftMouseUp`.
    func releaseAll() {
        lock.lock(); defer { lock.unlock() }
        let pos = lastPos
        let heldButtons = Array(activePresses)
        for (b, press) in heldButtons {
            let type: CGEventType = b == 0 ? .leftMouseUp : (b == 1 ? .rightMouseUp : .otherMouseUp)
            let btn = CGMouseButton(rawValue: UInt32(b)) ?? .left
            if let ev = CGEvent(mouseEventSource: source, mouseType: type, mouseCursorPosition: pos, mouseButton: btn) {
                applyModifiersLocked(to: ev)
                ev.setIntegerValueField(.mouseEventNumber, value: press.eventNumber)
                ev.setIntegerValueField(.mouseEventClickState, value: press.clickState)
                if b >= 2 { ev.setIntegerValueField(.mouseEventButtonNumber, value: Int64(b)) }
                ev.post(tap: .cgSessionEventTap)
            }
            activePresses.removeValue(forKey: b)
        }
        draggedSinceDown = false
        clickCount = 0

        let keys = pressedKeys
        pressedKeys.removeAll()
        modifiers = []
        for kc in keys {
            guard let ev = CGEvent(keyboardEventSource: source, virtualKey: kc, keyDown: false) else { continue }
            applyKeyFlagsLocked(to: ev, kc: kc)
            ev.post(tap: .cghidEventTap)
        }
    }

    /// The HID system, kept open: Caps Lock is asked for with every event (about 1.5 us).
    private lazy var hid: io_connect_t = {
        let service = IOServiceGetMatchingService(kIOMainPortDefault, IOServiceMatching("IOHIDSystem"))
        guard service != 0 else { return 0 }
        defer { IOObjectRelease(service) }
        var connect: io_connect_t = 0
        guard IOServiceOpen(service, mach_task_self_, 1 /* kIOHIDParamConnectType */, &connect) == KERN_SUCCESS else {
            log("Caps Lock state: can't open IOHIDSystem")
            return 0
        }
        return connect
    }()

    deinit {
        if hid != 0 { IOServiceClose(hid) }
    }

    private func capsLockOn() -> Bool? {
        var on = false
        guard hid != 0, IOHIDGetModifierLockState(hid, 1 /* kIOHIDCapsLockState */, &on) == KERN_SUCCESS else { return nil }
        return on
    }

    private func toggleCapsLock() {
        guard let on = capsLockOn() else { return }
        IOHIDSetModifierLockState(hid, 1, !on)
    }
}

/// PC Set-1 scancodes (as Windows reports them; 0xE0xx = extended) -> macOS virtual keycodes.
enum KeyMap {
    static let capsLock: UInt16 = 0x39

    static func modifierFlag(_ kc: UInt16) -> CGEventFlags? {
        switch kc {
        case 0x38, 0x3C: return .maskShift
        case 0x3B, 0x3E: return .maskControl
        case 0x3A, 0x3D: return .maskAlternate
        case 0x37, 0x36: return .maskCommand
        default: return nil
        }
    }

    /// The bit that says which of the two keys it is (NX_DEVICE...KEYMASK).
    static func deviceFlag(_ kc: UInt16) -> CGEventFlags {
        switch kc {
        case 0x3B: return CGEventFlags(rawValue: 0x0001)   // left Control
        case 0x38: return CGEventFlags(rawValue: 0x0002)   // left Shift
        case 0x3C: return CGEventFlags(rawValue: 0x0004)   // right Shift
        case 0x37: return CGEventFlags(rawValue: 0x0008)   // left Command
        case 0x36: return CGEventFlags(rawValue: 0x0010)   // right Command
        case 0x3A: return CGEventFlags(rawValue: 0x0020)   // left Option
        case 0x3D: return CGEventFlags(rawValue: 0x0040)   // right Option
        case 0x3E: return CGEventFlags(rawValue: 0x2000)   // right Control
        default: return []
        }
    }

    static func macKeyCode(_ sc: UInt16) -> UInt16? { table[sc] }

    /// Function-row and navigation keys carry Secondary-Fn on a real Mac keyboard.
    private static let fnKeys: Set<UInt16> = [
        0x7A, 0x78, 0x63, 0x76, 0x60, 0x61, 0x62, 0x64, 0x65, 0x6D, 0x67, 0x6F,   // F1-F12
        0x69, 0x6B, 0x71, 0x6A, 0x40, 0x4F, 0x50, 0x5A,                           // F13-F20
        0x7B, 0x7C, 0x7D, 0x7E,                                                   // arrows
        0x73, 0x77, 0x74, 0x79, 0x75, 0x72,                                       // Home End PgUp PgDn FwdDel Help
    ]
    /// Keypad keys (and arrows) carry NumericPad.
    private static let padKeys: Set<UInt16> = [
        0x41, 0x43, 0x45, 0x47, 0x4B, 0x4C, 0x4E, 0x51,
        0x52, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5B, 0x5C,
        0x7B, 0x7C, 0x7D, 0x7E,
    ]

    static func autoFlags(_ kc: UInt16) -> CGEventFlags {
        var f: CGEventFlags = []
        if fnKeys.contains(kc) { f.insert(.maskSecondaryFn) }
        if padKeys.contains(kc) { f.insert(.maskNumericPad) }
        return f
    }

    static let table: [UInt16: UInt16] = [
        0x01: 0x35,  // Esc
        0x02: 0x12, 0x03: 0x13, 0x04: 0x14, 0x05: 0x15, 0x06: 0x17,  // 1-5
        0x07: 0x16, 0x08: 0x1A, 0x09: 0x1C, 0x0A: 0x19, 0x0B: 0x1D,  // 6-0
        0x0C: 0x1B,  // -
        0x0D: 0x18,  // =
        0x0E: 0x33,  // Backspace
        0x0F: 0x30,  // Tab
        0x10: 0x0C, 0x11: 0x0D, 0x12: 0x0E, 0x13: 0x0F, 0x14: 0x11,  // Q W E R T
        0x15: 0x10, 0x16: 0x20, 0x17: 0x22, 0x18: 0x1F, 0x19: 0x23,  // Y U I O P
        0x1A: 0x21,  // [
        0x1B: 0x1E,  // ]
        0x1C: 0x24,  // Enter
        0x1D: 0x3B,  // Left Ctrl -> Control
        0x1E: 0x00, 0x1F: 0x01, 0x20: 0x02, 0x21: 0x03, 0x22: 0x05,  // A S D F G
        0x23: 0x04, 0x24: 0x26, 0x25: 0x28, 0x26: 0x25,              // H J K L
        0x27: 0x29,  // ;
        0x28: 0x27,  // '
        0x29: 0x32,  // `
        0x2A: 0x38,  // Left Shift
        0x2B: 0x2A,  // backslash
        0x2C: 0x06, 0x2D: 0x07, 0x2E: 0x08, 0x2F: 0x09, 0x30: 0x0B,  // Z X C V B
        0x31: 0x2D, 0x32: 0x2E,                                      // N M
        0x33: 0x2B,  // ,
        0x34: 0x2F,  // .
        0x35: 0x2C,  // /
        0x36: 0x3C,  // Right Shift
        0x37: 0x43,  // Keypad *
        0x38: 0x3A,  // Left Alt -> Option
        0x39: 0x31,  // Space
        0x3A: 0x39,  // Caps Lock
        0x3B: 0x7A, 0x3C: 0x78, 0x3D: 0x63, 0x3E: 0x76, 0x3F: 0x60,  // F1-F5
        0x40: 0x61, 0x41: 0x62, 0x42: 0x64, 0x43: 0x65, 0x44: 0x6D,  // F6-F10
        0x45: 0x47,  // Num Lock -> Keypad Clear
        0x46: 0x6B,  // Scroll Lock -> F14
        0x47: 0x59, 0x48: 0x5B, 0x49: 0x5C,  // KP 7 8 9
        0x4A: 0x4E,  // KP -
        0x4B: 0x56, 0x4C: 0x57, 0x4D: 0x58,  // KP 4 5 6
        0x4E: 0x45,  // KP +
        0x4F: 0x53, 0x50: 0x54, 0x51: 0x55,  // KP 1 2 3
        0x52: 0x52,  // KP 0
        0x53: 0x41,  // KP .
        0x56: 0x0A,  // ISO extra key
        0x57: 0x67, 0x58: 0x6F,  // F11 F12
        0x64: 0x69, 0x65: 0x6B, 0x66: 0x71, 0x67: 0x6A,  // F13-F16
        0x68: 0x40, 0x69: 0x4F, 0x6A: 0x50, 0x6B: 0x5A,  // F17-F20
        0x70: 0x68,  // JIS Kana
        0x73: 0x5E,  // JIS Ro (_)
        0x7B: 0x66,  // JIS Muhenkan -> Eisu
        0x7D: 0x5D,  // JIS Yen
        0x7E: 0x5F,  // KP , (JIS/BR)
        0xE01C: 0x4C,  // KP Enter
        0xE01D: 0x3E,  // Right Ctrl -> Right Control
        0xE020: 0x4A,  // Mute
        0xE02E: 0x49,  // Volume Down
        0xE030: 0x48,  // Volume Up
        0xE035: 0x4B,  // KP /
        0xE036: 0x3C,  // Right Shift: the Windows viewer up to 0.5.0 sends it as extended
        0xE037: 0x69,  // Print Screen -> F13
        0xE038: 0x3D,  // Right Alt -> Right Option
        0xE047: 0x73,  // Home
        0xE048: 0x7E,  // Up
        0xE049: 0x74,  // Page Up
        0xE04B: 0x7B,  // Left
        0xE04D: 0x7C,  // Right
        0xE04F: 0x77,  // End
        0xE050: 0x7D,  // Down
        0xE051: 0x79,  // Page Down
        0xE052: 0x72,  // Insert -> Help
        0xE053: 0x75,  // Delete -> Forward Delete
        0xE05B: 0x37,  // Left Win -> Command
        0xE05C: 0x36,  // Right Win -> Right Command
        0xE05D: 0x6E,  // Menu -> Contextual Menu
        0xE11D: 0x71,  // Pause -> F15
    ]
}
