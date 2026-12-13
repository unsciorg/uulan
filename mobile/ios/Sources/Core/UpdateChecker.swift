import Foundation
import UIKit

/// 这台设备上装的版本。
enum AppVersion {
    static var marketing: String {
        Bundle.main.infoDictionary?["CFBundleShortVersionString"] as? String ?? "0.0.0"
    }

    static var build: String {
        Bundle.main.infoDictionary?["CFBundleVersion"] as? String ?? "1"
    }

    /// nightly 包打包时写进 Info.plist 的提交号（tools/package-ios-ipa.sh）。
    static var nightlySHA: String? {
        (Bundle.main.infoDictionary?["UulanNightlySHA"] as? String).flatMap { $0.isEmpty ? nil : $0 }
    }

    /// 「关于」里显示的："0.1.0 (1)" 或 "0.1.0-nightly (abc1234)"。
    static var display: String {
        if let sha = nightlySHA { return "\(marketing)-nightly (\(sha))" }
        return "\(marketing) (\(build))"
    }

    /// 交给检查更新的："0.1.0" 或 "0.1.0-nightly (abc1234)"。
    static var forUpdateCheck: String {
        if let sha = nightlySHA { return "\(marketing)-nightly (\(sha))" }
        return marketing
    }
}

/// 比装着的新的 iOS 版（见 crates/core/src/update.rs）。
struct AppUpdate: Codable, Equatable {
    /// "0.2.0"；nightly 是提交号 "abc1234"。
    var version: String
    var nightly: Bool
    /// 发布页，「前往下载」打开它。
    var url: String
    var date: String
    var notes: [String]

    var label: String { nightly ? "测试版 \(version)" : version }

    /// 发布页上要下的文件。
    var asset: String { nightly ? "uulan-ios-nightly-unsigned.ipa" : "uulan-ios-\(version)-unsigned.ipa" }
}

/// 后台检查更新：打开 app 和回到前台时，离上次查成功超过 12 小时就去 GitHub 取一次发布列表，
/// 交给 Rust（uulan_core::update）判断。只读公开的发布信息，不带本机的任何信息。
@MainActor
final class UpdateChecker: ObservableObject {
    @Published private(set) var checking = false
    @Published private(set) var found: AppUpdate?
    @Published private(set) var error: String?
    /// 上次查成功的时间。
    @Published private(set) var checkedAt: Date?
    /// 「跳过这个版本」跳过的版本。
    @Published private(set) var skipped: String
    /// 「稍后」关掉的提示，到下次启动 app 前不再出现。
    @Published private(set) var dismissed: String?

    /// 有新版本、而且没被跳过：「关于」里一直显示。
    var offer: AppUpdate? { found.flatMap { $0.version == skipped ? nil : $0 } }

    /// 设备页顶上的提示。
    var banner: AppUpdate? { offer.flatMap { $0.version == dismissed ? nil : $0 } }

    /// 和 uulan_core::update::RELEASES_URL 一致。
    private static let releasesURL = URL(string: "https://api.github.com/repos/unsciorg/uulan/releases?per_page=40")!
    /// 查成功后多久再查。
    private static let interval: TimeInterval = 12 * 60 * 60
    /// 查失败（没网、GitHub 限流）后，至少隔这么久再自动重试。
    private static let retry: TimeInterval = 30 * 60

    private enum Key {
        static let checkedVersion = "uulan.update.checkedVersion"
        static let checkedAt = "uulan.update.checkedAt"
        static let found = "uulan.update.found"
        static let skipped = "uulan.update.skipped"
    }

    private var lastAttempt: Date?
    private var activeObserver: NSObjectProtocol?

    init() {
        let d = UserDefaults.standard
        skipped = d.string(forKey: Key.skipped) ?? ""
        // 上次的结果；换了版本（装了新版）就作废，重新查。
        if d.string(forKey: Key.checkedVersion) == AppVersion.forUpdateCheck {
            let at = d.double(forKey: Key.checkedAt)
            checkedAt = at > 0 ? Date(timeIntervalSince1970: at) : nil
            found = d.data(forKey: Key.found).flatMap { try? JSONDecoder().decode(AppUpdate.self, from: $0) }
        }
        // 启动后和每次回到前台。
        activeObserver = NotificationCenter.default.addObserver(
            forName: UIApplication.didBecomeActiveNotification, object: nil, queue: .main
        ) { [weak self] _ in
            Task { @MainActor in self?.check() }
        }
    }

    /// [force] 是「关于」里手动点的，不看间隔。
    func check(force: Bool = false) {
        guard !checking else { return }
        let now = Date()
        if !force {
            if let at = checkedAt, now.timeIntervalSince(at) >= 0, now.timeIntervalSince(at) < Self.interval { return }
            if let last = lastAttempt, now.timeIntervalSince(last) < Self.retry { return }
        }
        lastAttempt = now
        checking = true
        let current = AppVersion.forUpdateCheck
        Task {
            let result = await Self.fetchAndCheck(current: current)
            self.checking = false
            switch result {
            case .success(let update):
                let at = Date()
                self.found = update
                self.error = nil
                self.checkedAt = at
                let d = UserDefaults.standard
                d.set(current, forKey: Key.checkedVersion)
                d.set(at.timeIntervalSince1970, forKey: Key.checkedAt)
                if let update, let data = try? JSONEncoder().encode(update) {
                    d.set(data, forKey: Key.found)
                } else {
                    d.removeObject(forKey: Key.found)
                }
            case .failure(let e):
                self.error = e.message
            }
        }
    }

    /// 「跳过这个版本」：这个版本不再提示，更新的版本出来时照常提示。
    func skip() {
        guard let version = offer?.version else { return }
        skipped = version
        UserDefaults.standard.set(version, forKey: Key.skipped)
    }

    /// 「稍后」：关掉设备页的提示，下次启动 app 再说；「关于」里还看得到。
    func dismiss() {
        dismissed = banner?.version
    }

    private struct CheckError: Error {
        let message: String
    }

    private static func fetchAndCheck(current: String) async -> Result<AppUpdate?, CheckError> {
        var request = URLRequest(url: releasesURL, timeoutInterval: 20)
        request.setValue("application/vnd.github+json", forHTTPHeaderField: "Accept")
        request.setValue("uulan-update-check", forHTTPHeaderField: "User-Agent")
        let body: String
        do {
            // 限流之类的错误页也照样交给 Rust：它看出不是发布列表，会把开头带进错误消息里。
            let (data, response) = try await URLSession.shared.data(for: request)
            let code = (response as? HTTPURLResponse)?.statusCode ?? 0
            body = String(data: data, encoding: .utf8).flatMap { $0.isEmpty ? nil : $0 } ?? "HTTP \(code)"
        } catch {
            return .failure(CheckError(message: "连不上 GitHub（\(error.localizedDescription)）"))
        }
        let out = await Task.detached { MobileBridge.updateCheck(releasesJSON: body, current: current) }.value
        guard let data = out.data(using: .utf8),
              let obj = try? JSONSerialization.jsonObject(with: data) as? [String: Any]
        else { return .failure(CheckError(message: "检查更新的结果看不懂")) }
        if let e = obj["error"] as? String { return .failure(CheckError(message: e)) }
        guard let u = obj["update"] as? [String: Any], let version = u["version"] as? String,
              let url = u["url"] as? String
        else { return .success(nil) }
        return .success(AppUpdate(
            version: version,
            nightly: u["nightly"] as? Bool ?? false,
            url: url,
            date: u["date"] as? String ?? "",
            notes: (u["notes"] as? [String] ?? []).filter { !$0.isEmpty }
        ))
    }
}
