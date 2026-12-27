import UIKit

final class AppDelegate: NSObject, UIApplicationDelegate {
    func application(
        _ application: UIApplication,
        supportedInterfaceOrientationsFor window: UIWindow?
    ) -> UIInterfaceOrientationMask {
        ScreenOrientation.mask
    }
}

/// Turns the session sideways (as it starts) or upright (旋转屏幕), whatever the phone's own rotation
/// lock says.
@MainActor
enum ScreenOrientation {
    /// What the app may turn to right now.
    private(set) static var mask: UIInterfaceOrientationMask = .all

    private static var scene: UIWindowScene? {
        let scenes = UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }
        return scenes.first { $0.activationState == .foregroundActive } ?? scenes.first
    }

    private static var window: UIWindow? {
        scene.flatMap { s in s.windows.first { $0.isKeyWindow } ?? s.windows.first }
    }

    /// iPad windows follow the device; there is nothing to turn.
    static var canRotate: Bool { UIDevice.current.userInterfaceIdiom == .phone }

    /// Landscape with the camera cut-out on the right, where the quick rail is. (The safe area is the
    /// same on both sides, so it doesn't tell.)
    static var cutoutOnRight: Bool {
        scene?.effectiveGeometry.interfaceOrientation == .landscapeLeft
    }

    /// The window in pixels, turned as the session will start: what the first picture is asked for at.
    static var sessionPixels: (width: Int, height: Int)? {
        guard let w = window else { return nil }
        let k = w.screen.scale
        let size = (width: Int((w.bounds.width * k).rounded()), height: Int((w.bounds.height * k).rounded()))
        guard size.width >= 64, size.height >= 64 else { return nil }
        return canRotate ? (max(size.width, size.height), min(size.width, size.height)) : size
    }

    /// A session starts sideways, as computer screens are, however the phone is held.
    static func startSession(upright: Bool) {
        guard canRotate else { return }
        turn(to: upright ? .portrait : .landscape)
    }

    /// Turns to the other orientation and stays there until the next turn or `reset`.
    static func rotate() {
        guard let w = window else { return }
        turn(to: w.bounds.width > w.bounds.height ? .portrait : .landscape)
    }

    /// The session is over: upright, and the phone turns by itself again. (Only freed, the app would
    /// stay sideways until the phone is moved.)
    static func reset() {
        guard mask != .all else { return }
        apply(.all, turnTo: .portrait)
    }

    private static func turn(to next: UIInterfaceOrientationMask) {
        apply(next, turnTo: next)
    }

    private static func apply(_ allowed: UIInterfaceOrientationMask, turnTo next: UIInterfaceOrientationMask) {
        mask = allowed
        var vc = window?.rootViewController
        while let v = vc {
            v.setNeedsUpdateOfSupportedInterfaceOrientations()
            vc = v.presentedViewController
        }
        scene?.requestGeometryUpdate(.iOS(interfaceOrientations: next)) { _ in }
    }
}
