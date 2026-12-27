import CoreGraphics
import Foundation
import UulanAppleCore

/// Why this Mac can't stream, in words for the person at the viewer: sent after a refused
/// HelloAck's status and in P.hostError. They sit at the other computer, so this one is "对方 Mac".
enum ViewerReason {
    static let noScreenRecording = "对方 Mac 没有给 uulan「屏幕录制」权限：在那台 Mac 的 系统设置 › 隐私与安全性 › 屏幕与系统录音 里打开 uulan，然后重新打开 uulan"
    static let noDisplay = "对方 Mac 没有能抓的显示器：屏幕睡眠了没能唤醒，或合上了盖子又没接外接显示器"
    static let noVirtualDisplay = "对方 Mac 没能给副屏建出虚拟显示器：在那台 Mac 上重新打开 uulan 再试，不行就重启电脑"
    static let badHello = "对方 Mac 没看懂这边发的连接请求：两边的 uulan 版本可能不一致，请都更新到最新版"
    static let replaced = "另一台设备同时连接了对方 Mac，这次连接被顶替了"
    static let stoppedFromMenu = "对方在 Mac 菜单栏的屏幕共享菜单里停止了共享"
    static let captureStuck = "对方 Mac 的屏幕录制服务没有响应：在那台 Mac 上重新打开 uulan，不行就重启电脑"

    static func versionMismatch(viewer: UInt16) -> String {
        "两边的 uulan 版本不一致，连不上（对方 Mac 是协议 v\(P.version)，这边是 v\(viewer)）：请把两台设备上的 uulan 都更新到最新版"
    }

    static func clientSilent(seconds: UInt64) -> String {
        "对方 Mac \(seconds) 秒没收到这边的数据，断开了连接：网络断了，或 UDP 被防火墙挡住了"
    }

    /// Starting the stream (`when` "开始推流时") or restarting the encoder ("推流中途") failed.
    static func forError(_ error: Error, when: String) -> String {
        let text = "\(error)"
        if !CGPreflightScreenCaptureAccess() || text.lowercased().contains("declined") {
            return noScreenRecording
        }
        if text.hasPrefix("no displays") { return noDisplay }
        if text == "session stopped during startup" { return replaced }
        if text.hasSuffix("timed out") { return captureStuck }
        switch error as? HostError {
        case .encoder(let s)?:
            return "对方 Mac 的硬件视频编码器打不开（\(s)）：在连接设置里把编码换成 H.264 试试；还不行就在那台 Mac 上重新打开 uulan"
        case .capture(let s)?:
            return "对方 Mac 抓屏失败（\(s)）：在那台 Mac 上重新打开 uulan 再试"
        default:
            return "对方 Mac \(when)出错了（\(text)）。再连一次试试；一直这样的话，在对方 Mac 上「关于 › 导出日志」，把日志发给开发者"
        }
    }
}
