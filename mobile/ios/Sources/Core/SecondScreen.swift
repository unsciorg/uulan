import SwiftUI
import UIKit

/// The names shared with the desktop apps (crates/core/src/second_screen.rs).
struct SecondScreenLabels {
    let control: String
    let screen: String
    /// Side code and name, in the order to offer them.
    let sides: [(code: Int, label: String)]
    /// SecondScreenUse.text and its name.
    let textSizes: [(id: String, label: String)]

    init(json: String) {
        let o = (try? JSONSerialization.jsonObject(with: Data(json.utf8))) as? [String: Any] ?? [:]
        func list(_ k: String) -> [[String: Any]] { o[k] as? [[String: Any]] ?? [] }
        control = o["control"] as? String ?? ""
        screen = o["screen"] as? String ?? ""
        sides = list("sides").compactMap { s in
            guard let code = (s["code"] as? NSNumber)?.intValue, let label = s["label"] as? String else { return nil }
            return (code, label)
        }
        textSizes = list("text_sizes").compactMap { t in
            guard let id = t["id"] as? String, let label = t["label"] as? String else { return nil }
            return (id, label)
        }
    }
}

extension DiscoveredHost {
    /// Why it can't take a second screen now, or nil.
    var noSecondScreen: String? {
        switch secondScreen {
        case "old": return "当副屏要先更新那台电脑上的 uulan"
        case "no": return "当副屏要先在那台电脑的「副屏」页装好驱动"
        default: return nil
        }
    }
}

/// The part of this device's own screen that a second screen fills: all of an iPad; on an iPhone
/// what is between the camera (and the rounded corners) and the other end.
@MainActor
enum OwnScreen {
    /// The home bar's strip at the foot of an iPhone held upright.
    private static let homeBar: CGFloat = 34

    /// The camera's strip, the same however the phone is held.
    private static let camera: CGFloat = {
        guard UIDevice.current.userInterfaceIdiom == .phone, let i = window?.safeAreaInsets, i.bottom > 0 else { return 0 }
        return max(i.top, i.left, i.right)
    }()

    static var window: UIWindow? {
        UIApplication.shared.connectedScenes.compactMap { ($0 as? UIWindowScene)?.keyWindow }.first
    }

    /// iPadOS lets no app hold an iPad one way up: its second screen turns with it instead.
    static let turnsWithDevice = UIDevice.current.userInterfaceIdiom == .pad

    /// How it is held now.
    static var isPortrait: Bool { window.map { $0.bounds.height > $0.bounds.width } ?? false }

    static func margins(portrait: Bool) -> EdgeInsets {
        guard camera > 0 else { return EdgeInsets() }
        return portrait
            ? EdgeInsets(top: camera, leading: 0, bottom: homeBar, trailing: 0)
            : EdgeInsets(top: 0, leading: camera, bottom: 0, trailing: camera)
    }

    /// Physical pixels, held that way, and the scale in percent.
    static func size(portrait: Bool) -> (width: Int, height: Int, scale: Int) {
        let px = UIScreen.main.nativeBounds.size
        let k = UIScreen.main.nativeScale
        let m = margins(portrait: portrait)
        let long = Int(max(px.width, px.height) - (m.top + m.bottom + m.leading + m.trailing) * k)
        let short = Int(min(px.width, px.height))
        let scale = Int(k * 100)
        return portrait ? (short, long, scale) : (long, short, scale)
    }
}
