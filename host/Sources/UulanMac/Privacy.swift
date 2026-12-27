import AppKit
import Foundation
import UulanAppleCore

/// Privacy screen on the Mac host: a black window (or the picture the viewer sent) over every
/// screen, so people at this Mac see nothing of the remote session, left out of the capture
/// (SCContentFilter excludingWindows) so the viewer still sees the desktop. Above everything
/// (shielding level), never key, mouse goes through it (injected clicks reach the windows below).
/// The mouse pointer is hidden here while it is up (the viewer draws its own). Main thread only.
///
/// 熄屏 (`setDark`): the displays' gamma tables go to zero as well, so nothing they show is seen,
/// the pointer and system banners included. Screen capture is taken before the gamma tables, so
/// the stream doesn't change. macOS puts the tables back when this process ends.
///
/// ⌃⌥P typed on this Mac's own keyboard (not the viewer's injected input) asks for all of it to
/// go (`onHotkey`): it is there for the people at this Mac, who can always get their screen back.
final class PrivacyScreen {
    static let shared = PrivacyScreen()

    /// ⌃⌥P was typed here (main thread).
    var onHotkey: (() -> Void)?

    private var windows: [CoverWindow] = []
    /// Covered whether or not a display is there now: where they were when the cover went up (one that
    /// comes back is covered from its first picture), or are about to be (`expect`).
    private var places: [CGRect] = []
    private var screenObserver: NSObjectProtocol?
    private var image: CGImage?
    private var hidePointer = false
    private var pointerHidden = false
    private var keyTap: CFMachPort?
    private var keyTapSource: CFRunLoopSource?
    private var eatenP = false
    private var darkTimer: Timer?
    private var watchesDisplays = false
    /// The displays changed a moment ago: until then macOS may load their own gamma tables again.
    private var unsettledUntil = Date.distantPast

    var isShown: Bool { !windows.isEmpty }
    /// The displays are blacked out (熄屏).
    private(set) var isDark = false

    /// Window numbers to leave out of the capture (which doesn't list one that is on no screen).
    var windowIDs: [CGWindowID] {
        let screens = Self.screens()
        return windows.filter { w in screens.contains(where: w.place.intersects) }.map { CGWindowID($0.windowNumber) }
    }

    /// Puts the windows up, fully transparent until `reveal()` (so no black frame is captured
    /// before the capture filter leaves them out). Returns their window IDs. `hidePointer`: hide
    /// the mouse pointer while it is up (not when the pointer is drawn into the video: it would
    /// be gone from the stream too).
    func prepare(hidePointer: Bool, imageData: Data?) -> [CGWindowID] {
        self.hidePointer = hidePointer
        if windows.isEmpty {
            image = decodeImage(imageData)
            places = Self.screens()
            build()
        }
        observeScreens()
        installHotkey()
        return windowIDs
    }

    /// Replaces (or clears, when nil) the picture on the running privacy windows right away.
    func updateImage(_ data: Data?) {
        image = decodeImage(data)
        guard isShown else { return }
        for w in windows {
            w.contentView = makeContent(size: w.frame.size)
        }
        log("privacy screen updated (\(image != nil ? "picture" : "black windows"))")
    }

    func reveal() {
        guard isShown else { return }
        for w in windows { w.alphaValue = 1 }
        updatePointer()
    }

    /// Up already, and another session goes on with it (`hidePointer`: as for `prepare`).
    func goOn(hidePointer: Bool) {
        self.hidePointer = hidePointer
        updatePointer()
    }

    /// The displays are about to change: where they will be (as CGDisplayBounds tells it) is covered
    /// already, too. Windows that follow the change are half a second to two seconds late. `captured`:
    /// the picture goes on meanwhile, and new windows are seen only once they are left out of it. Any
    /// thread; returns when they are up.
    static func expect(_ frames: [CGRect], captured: Bool = false) {
        onMainWait(1, ()) {
            guard shared.isShown else { return }
            shared.places = frames
            shared.build()
            if !captured { shared.reveal() }
            shared.onLayoutChange?(shared.windowIDs)
        }
    }

    private func updatePointer() {
        guard hidePointer != pointerHidden else { return }
        if hidePointer {
            pointerHidden = PointerHider.hide()
            if !pointerHidden { log("privacy screen: couldn't hide the mouse pointer here") }
        } else {
            PointerHider.show()
            pointerHidden = false
        }
    }

    func hide() {
        setDark(false)
        hidePointer = false
        updatePointer()
        eatenP = false
        removeHotkey()
        if let o = screenObserver { NotificationCenter.default.removeObserver(o) }
        screenObserver = nil
        for w in windows { w.orderOut(nil) }
        windows.removeAll()
        image = nil
    }

    /// 熄屏 on or off. False when no display could be blacked out.
    @discardableResult
    func setDark(_ on: Bool) -> Bool {
        darkTimer?.invalidate()
        darkTimer = nil
        guard on else {
            if isDark {
                CGDisplayRestoreColorSyncSettings()
                isDark = false
                log("displays back (gamma restored)")
            }
            return true
        }
        let was = isDark, n = darken()
        // (A Mac without a display shows nothing anyway. One plugged in later goes dark, too.)
        isDark = n > 0 || VirtualScreen.realOnlineDisplays().isEmpty
        guard isDark else { return false }
        staysDark()
        guard !was else { return true }
        if !watchesDisplays {
            watchesDisplays = CGDisplayRegisterReconfigurationCallback(displaysChanged, nil) == .success
        }
        log("displays dark (gamma zero) on \(n) display(s)")
        return true
    }

    /// Night Shift, True Tone or a display coming back reset the tables: keeps them at zero. After a
    /// change of the displays macOS does so several times within seconds, and what they show would be
    /// seen until the next look: looks at every frame then.
    private func staysDark() {
        darkTimer?.invalidate()
        let settled = unsettledUntil < Date()
        darkTimer = Timer.scheduledTimer(withTimeInterval: settled ? 1 : 0.016, repeats: false) { [weak self] _ in
            guard let self, self.isDark else { return }
            _ = self.darken()
            self.staysDark()
        }
    }

    fileprivate func displaysChange() {
        guard isDark else { return }
        unsettledUntil = Date().addingTimeInterval(5)
        _ = darken()
        staysDark()
    }

    /// Zero gamma tables on the real displays (not the virtual one the session may stream),
    /// those mirroring it for 超级屏 too.
    private func darken() -> Int {
        let zero: [CGGammaValue] = [0, 0]
        var n = 0
        for id in VirtualScreen.realOnlineDisplays() where CGSetDisplayTransferByTable(id, 2, zero, zero, zero) == .success {
            n += 1
        }
        return n
    }

    private func decodeImage(_ data: Data?) -> CGImage? {
        guard let data, !data.isEmpty else { return nil }
        guard let img = NSImage(data: data), let cg = img.cgImage(forProposedRect: nil, context: nil, hints: nil) else {
            log("privacy screen: can't decode the viewer's picture; black instead")
            return nil
        }
        return cg
    }

    private func makeContent(size: NSSize) -> NSView {
        let content = NSView(frame: NSRect(origin: .zero, size: size))
        if let image {
            // The picture filling the screen (cropped to its shape), the hint small at the bottom.
            content.wantsLayer = true
            content.layer?.backgroundColor = NSColor.black.cgColor
            content.layer?.contents = image
            content.layer?.contentsGravity = .resizeAspectFill
            content.layer?.masksToBounds = true
            let hint = label(Self.hint, size: 13, white: 0.85)
            hint.shadow = {
                let s = NSShadow()
                s.shadowColor = .black
                s.shadowBlurRadius = 3
                s.shadowOffset = NSSize(width: 0, height: -1)
                return s
            }()
            place(hint, in: content, y: 18)
        } else {
            let main = label("此 Mac 正在被远程操作（uulan 隐私屏）", size: 22, white: 0.32)
            let mid = (content.bounds.height - main.frame.height) / 2
            place(main, in: content, y: mid)
            place(label(Self.hint, size: 13, white: 0.24), in: content, y: mid - 32)
        }
        return content
    }

    /// A window over every screen, and in all of `places`. Those that aren't needed where they are move:
    /// they are left out of the capture, so a new layout is covered at once. More of them are transparent
    /// until `reveal()`.
    private func build() {
        var all: [CGRect] = []
        for r in Self.screens() + places where !all.contains(where: { $0.contains(r) }) {
            all.removeAll(where: r.contains)
            all.append(r)
        }
        var idle = windows.filter { !all.contains($0.place) }
        for place in all {
            let near = idle.firstIndex { $0.place.intersects(place) } ?? idle.indices.first
            let w = windows.first { $0.place == place } ?? near.map { idle.remove(at: $0) } ?? makeWindow()
            if !windows.contains(w) { windows.append(w) }
            if w.contentView?.frame.size != place.size || w.contentView?.subviews.isEmpty != false {
                w.contentView = makeContent(size: place.size)
            }
            w.place = place
            w.orderFrontRegardless()
        }
        for w in idle { w.orderOut(nil) }
        windows.removeAll(where: idle.contains)
    }

    /// Where the screens are, as CGDisplayBounds tells it.
    private static func screens() -> [CGRect] { NSScreen.screens.map { CoverWindow.flipped($0.frame) } }

    private func makeWindow() -> CoverWindow {
        let w = CoverWindow(contentRect: .zero, styleMask: [.borderless], backing: .buffered, defer: false)
        w.isReleasedWhenClosed = false
        // (macOS 27 lets a new window grow to its size, for 0.3 s.)
        w.animationBehavior = .none
        w.backgroundColor = .black
        w.isOpaque = true
        w.hasShadow = false
        w.ignoresMouseEvents = true
        w.level = NSWindow.Level(rawValue: Int(CGShieldingWindowLevel()))
        w.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary, .stationary, .ignoresCycle]
        w.sharingType = .none
        w.alphaValue = 0
        return w
    }

    static let hint = "在这台 Mac 上按 ⌃⌥P（Control+Option+P）可以关掉隐私屏"

    private func label(_ text: String, size: CGFloat, white: CGFloat) -> NSTextField {
        let l = NSTextField(labelWithString: text)
        l.font = .systemFont(ofSize: size)
        l.textColor = NSColor(white: white, alpha: 1)
        l.sizeToFit()
        return l
    }

    /// Centred across `content`, `y` points from its bottom.
    private func place(_ v: NSView, in content: NSView, y: CGFloat) {
        v.frame.origin = NSPoint(x: (content.bounds.width - v.frame.width) / 2, y: y)
        v.autoresizingMask = [.minXMargin, .maxXMargin, .maxYMargin]
        content.addSubview(v)
    }

    /// A screen added or rearranged while it is up: the windows follow; the session leaves new ones
    /// out of the capture, then calls `reveal()`.
    private func observeScreens() {
        guard screenObserver == nil else { return }
        screenObserver = NotificationCenter.default.addObserver(
            forName: NSApplication.didChangeScreenParametersNotification, object: nil, queue: .main
        ) { [weak self] _ in
            guard let self, self.isShown else { return }
            self.build()
            self.displaysChange()
            self.onLayoutChange?(self.windowIDs)
        }
    }

    /// The window IDs after the screens changed (new ones are transparent until `reveal()`).
    var onLayoutChange: (([CGWindowID]) -> Void)?

    // MARK: - ⌃⌥P

    private func installHotkey() {
        guard keyTap == nil else { return }
        let mask = CGEventMask(1 << CGEventType.keyDown.rawValue) | CGEventMask(1 << CGEventType.keyUp.rawValue)
        guard let tap = CGEvent.tapCreate(tap: .cghidEventTap, place: .headInsertEventTap, options: .defaultTap,
                                          eventsOfInterest: mask, callback: privacyKeyTap,
                                          userInfo: Unmanaged.passUnretained(self).toOpaque())
        else {
            log("privacy screen: no ⌃⌥P here (event tap refused: Accessibility permission?)")
            return
        }
        let src = CFMachPortCreateRunLoopSource(nil, tap, 0)
        CFRunLoopAddSource(CFRunLoopGetMain(), src, .commonModes)
        CGEvent.tapEnable(tap: tap, enable: true)
        keyTap = tap
        keyTapSource = src
    }

    private func removeHotkey() {
        if let tap = keyTap {
            CGEvent.tapEnable(tap: tap, enable: false)
            CFMachPortInvalidate(tap)
        }
        if let src = keyTapSource { CFRunLoopRemoveSource(CFRunLoopGetMain(), src, .commonModes) }
        keyTap = nil
        keyTapSource = nil
    }

    fileprivate func keyEvent(_ type: CGEventType, _ event: CGEvent) -> Bool {
        if type == .tapDisabledByTimeout || type == .tapDisabledByUserInput {
            if let tap = keyTap { CGEvent.tapEnable(tap: tap, enable: true) }
            return false
        }
        // The viewer's input is posted by this process.
        if event.getIntegerValueField(.eventSourceUnixProcessID) == Int64(getpid()) { return false }
        let p: Int64 = 0x23 // kVK_ANSI_P
        guard event.getIntegerValueField(.keyboardEventKeycode) == p else { return false }
        if type == .keyUp && eatenP {
            eatenP = false
            return true
        }
        let f = event.flags
        guard type == .keyDown, f.contains(.maskControl), f.contains(.maskAlternate), !f.contains(.maskCommand)
        else { return false }
        if !eatenP && event.getIntegerValueField(.keyboardEventAutorepeat) == 0 {
            DispatchQueue.main.async { [weak self] in self?.onHotkey?() }
        }
        eatenP = true
        return true
    }
}

/// One of the cover's windows. It stays where it is put: when the displays change, AppKit moves windows
/// along with the screen it takes them to be on, and one that is on none next to another.
private final class CoverWindow: NSWindow {
    /// From the top left, as CGDisplayBounds tells it: there it stays whatever becomes the main display.
    var place = CGRect.zero { didSet { setFrame(Self.flipped(place), display: alphaValue > 0) } }

    override func constrainFrameRect(_: NSRect, to _: NSScreen?) -> NSRect { Self.flipped(place) }

    /// From the top left to AppKit's from the bottom left, or back.
    static func flipped(_ r: CGRect) -> CGRect {
        CGRect(x: r.minX, y: (NSScreen.screens.first?.frame.maxY ?? 0) - r.maxY, width: r.width, height: r.height)
    }
}

/// Called on whichever thread changed the displays, or the main one: several times for one change.
private func displaysChanged(_: CGDirectDisplayID, _: CGDisplayChangeSummaryFlags, _: UnsafeMutableRawPointer?) {
    if Thread.isMainThread {
        PrivacyScreen.shared.displaysChange()
    } else {
        DispatchQueue.main.async { PrivacyScreen.shared.displaysChange() }
    }
}

/// The event tap's callback: ⌃⌥P goes no further.
private func privacyKeyTap(_: CGEventTapProxy, type: CGEventType, event: CGEvent,
                           refcon: UnsafeMutableRawPointer?) -> Unmanaged<CGEvent>? {
    guard let refcon else { return Unmanaged.passUnretained(event) }
    let ps = Unmanaged<PrivacyScreen>.fromOpaque(refcon).takeUnretainedValue()
    return ps.keyEvent(type, event) ? nil : Unmanaged.passUnretained(event)
}

/// Hides the mouse pointer while uulan isn't the app in front: CGDisplayHideCursor only works
/// for the frontmost app unless the window server connection says it sets the cursor in the
/// background (a private property, looked up at run time). macOS shows it again when this
/// process ends.
enum PointerHider {
    private typealias MainConnection = @convention(c) () -> Int32
    private typealias SetProperty = @convention(c) (Int32, Int32, CFString, CFTypeRef) -> Int32

    private static let background: Bool = {
        guard let conn = dlsym(UnsafeMutableRawPointer(bitPattern: -2), "_CGSDefaultConnection"),
              let set = dlsym(UnsafeMutableRawPointer(bitPattern: -2), "CGSSetConnectionProperty")
        else { return false }
        let c = unsafeBitCast(conn, to: MainConnection.self)()
        let r = unsafeBitCast(set, to: SetProperty.self)(c, c, "SetsCursorInBackground" as CFString, kCFBooleanTrue)
        return r == 0
    }()

    static func hide() -> Bool {
        guard background else { return false }
        return CGDisplayHideCursor(CGMainDisplayID()) == .success
    }

    static func show() {
        _ = CGDisplayShowCursor(CGMainDisplayID())
    }
}
