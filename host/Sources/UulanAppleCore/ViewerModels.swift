import CoreGraphics
import Foundation

// MARK: - In-session UI Model (parsed from session_ui::ui_json)

public enum ViewerMenuEntry {
    case separator
    /// The title of a group of entries.
    case header(String)
    case sub(label: String, icon: String?, items: [ViewerMenuEntry])
    case item(label: String, id: UInt32?, checked: Bool, enabled: Bool, keys: String?, hotkey: String?, icon: String?)
}

public struct ViewerToolDef {
    public let tool: String
    public let label: String
    public let active: Bool
    public let id: UInt32?

    public init(tool: String, label: String, active: Bool, id: UInt32?) {
        self.tool = tool
        self.label = label
        self.active = active
        self.id = id
    }
}

/// One display of the host (session_ui::display_tabs): only when it has more than one.
public struct ViewerDisplayTab: Equatable {
    public let label: String
    public let short: String
    public let tip: String
    public let id: UInt32
    public let current: Bool

    public init(label: String, short: String, tip: String, id: UInt32, current: Bool) {
        self.label = label
        self.short = short
        self.tip = tip
        self.id = id
        self.current = current
    }
}

public struct ViewerUIModel {
    public var menus: [String: [ViewerMenuEntry]] = [:]
    public var toolbar: [ViewerToolDef] = []
    public var displays: [ViewerDisplayTab] = []
    public var combos: [[UInt16]] = []
    public var showStats: Bool = false
    public var showToolbar: Bool = true
    public var edge = ViewerEdge.top
    public var edgePos: CGFloat = 0.5
    public var keys = UulanKeyMap.direct

    public init() {}

    public static func parse(json: String) -> ViewerUIModel? {
        guard let obj = (try? JSONSerialization.jsonObject(with: Data(json.utf8))) as? [String: Any] else {
            return nil
        }
        var m = ViewerUIModel()
        if let menusObj = obj["menus"] as? [String: Any] {
            for (k, v) in menusObj {
                if let arr = v as? [[String: Any]] {
                    m.menus[k] = parseEntries(arr)
                }
            }
        }
        if let arr = obj["toolbar"] as? [[String: Any]] {
            m.toolbar = parseTools(arr)
        }
        if let arr = obj["displays"] as? [[String: Any]] {
            m.displays = arr.compactMap { d in
                guard let label = d["label"] as? String, let id = (d["id"] as? NSNumber)?.uint32Value else { return nil }
                return ViewerDisplayTab(
                    label: label,
                    short: (d["short"] as? String) ?? label,
                    tip: (d["tip"] as? String) ?? label,
                    id: id,
                    current: (d["current"] as? Bool) ?? false)
            }
        }
        if let arr = obj["combos"] as? [[Any]] {
            m.combos = arr.map { row in
                row.compactMap { ($0 as? NSNumber)?.uint16Value }
            }
        }
        if let b = obj["show_stats"] as? Bool { m.showStats = b }
        if let b = obj["show_toolbar"] as? Bool { m.showToolbar = b }
        if let n = obj["edge_pos"] as? NSNumber {
            m.edgePos = CGFloat(max(0.0, min(1.0, n.doubleValue)))
        }
        if let s = obj["edge_side"] as? String { m.edge = ViewerEdge(rawValue: s) ?? .top }
        if let a = obj["keys"] as? [NSNumber] { m.keys = UulanKeyMap(a.map(\.intValue)) ?? .direct }
        return m
    }

    private static func parseEntries(_ arr: [[String: Any]]) -> [ViewerMenuEntry] {
        var out: [ViewerMenuEntry] = []
        out.reserveCapacity(arr.count)
        for d in arr {
            if (d["separator"] as? Bool) == true {
                out.append(.separator)
                continue
            }
            guard let label = d["label"] as? String else { continue }
            if (d["header"] as? Bool) == true {
                out.append(.header(label))
                continue
            }
            if let sub = d["items"] as? [[String: Any]] {
                out.append(.sub(label: label, icon: d["icon"] as? String, items: parseEntries(sub)))
                continue
            }
            let id = (d["id"] as? NSNumber)?.uint32Value
            let checked = (d["checked"] as? Bool) ?? false
            let enabled = (d["enabled"] as? Bool) ?? false
            let keys = d["keys"] as? String
            let hotkey = d["hotkey"] as? String
            out.append(.item(label: label, id: id, checked: checked, enabled: enabled, keys: keys, hotkey: hotkey, icon: d["icon"] as? String))
        }
        return out
    }

    private static func parseTools(_ arr: [[String: Any]]) -> [ViewerToolDef] {
        arr.compactMap { d in
            guard let tool = d["tool"] as? String, let label = d["label"] as? String else { return nil }
            let active = (d["active"] as? Bool) ?? false
            let id = (d["id"] as? NSNumber)?.uint32Value
            return ViewerToolDef(tool: tool, label: label, active: active, id: id)
        }
    }
}

/// The edge of the screen the fullscreen floating button is at, and the geometry of it
/// (uulan_core::overlay; here y goes up).
public enum ViewerEdge: String, Sendable {
    case top, left, right, bottom

    /// The floating button (as in uulan_core::overlay): the button itself, the room around it (its
    /// shadow; the gap to the edge when it is out), and how much of it shows when it is tucked away.
    public static let body: CGFloat = 36, margin: CGFloat = 8, lip: CGFloat = 11

    /// Where a button of `size` (with the room around it) centered at `pos` (0–1, from the left or
    /// the top) lies in an area of `area`; `out`: 1 all of it shows, right at the edge, 0 its lip.
    public func origin(pos: CGFloat, size: CGFloat, out: CGFloat, in area: CGSize) -> CGPoint {
        func along(_ len: CGFloat) -> CGFloat { min(max(0, (pos * len - size / 2).rounded()), max(0, len - size)) }
        let hidden = ((size - Self.margin - Self.lip) * (1 - out)).rounded()
        switch self {
        case .top: return CGPoint(x: along(area.width), y: area.height - size + hidden)
        case .bottom: return CGPoint(x: along(area.width), y: -hidden)
        case .left: return CGPoint(x: -hidden, y: area.height - size - along(area.height))
        case .right: return CGPoint(x: area.width - size + hidden, y: area.height - size - along(area.height))
        }
    }

    /// Let go with its center at `c`: the nearest edge, and where along it.
    public static func dock(_ c: CGPoint, in area: CGSize) -> (ViewerEdge, CGFloat) {
        let (w, h) = (max(area.width, 1), max(area.height, 1))
        let edges: [(ViewerEdge, CGFloat)] = [(.top, h - c.y), (.left, c.x), (.right, w - c.x), (.bottom, c.y)]
        let edge = edges.min { $0.1 < $1.1 }!.0
        let pos = edge == .top || edge == .bottom ? c.x / w : (h - c.y) / h
        return (edge, min(max(0, pos), 1))
    }
}

public enum ViewerChromeStyle {
    public static func symbolName(for tool: String, active: Bool) -> String {
        switch tool {
        // (As in 控制中心.)
        case "quality", "security", "devices", "tools": return menuSymbol(tool) ?? "circle"
        case "audio": return active ? "speaker.wave.2" : "speaker.slash"
        case "fullscreen": return active ? "arrow.down.right.and.arrow.up.left" : "arrow.up.left.and.arrow.down.right"
        case "center": return "slider.horizontal.3"
        case "place": return menuSymbol(tool) ?? "circle"
        default: return "circle"
        }
    }

    /// session_ui::Icon names -> SF Symbols (the full menu's top level).
    public static func menuSymbol(_ icon: String) -> String? {
        switch icon {
        case "display": return "display"
        case "next_display": return "rectangle.2.swap"
        case "quality": return "photo"
        case "audio": return "speaker.wave.2"
        case "security": return "lock.shield"
        case "devices": return "keyboard"
        case "tools": return "wrench.and.screwdriver"
        case "more": return "ellipsis.circle"
        case "fullscreen": return "arrow.up.left.and.arrow.down.right"
        case "exit_fullscreen": return "arrow.down.right.and.arrow.up.left"
        case "minimize": return "minus.square"
        case "disconnect": return "power"
        case "place": return "rectangle.on.rectangle"
        case "input": return "cursorarrow.click"
        case "text_size": return "textformat.size"
        default: return nil
        }
    }

    public static func menuKind(for tool: String) -> String? {
        switch tool {
        case "quality", "security", "devices", "tools", "place": return tool
        case "center": return "full"
        default: return nil
        }
    }

    /// Lit while something of its category is on; 声音 and 全屏 say it with their icon.
    public static func isHighlightToggle(_ tool: String) -> Bool {
        menuKind(for: tool) != nil
    }
}

// MARK: - Transfer Bar & Remote Directory Models

public struct TransferRowModel: Equatable, Identifiable {
    public let dir: String
    public let title: String
    public let detail: String
    /// 0...1; nil while the files are being listed.
    public let fraction: Double?
    public let cancelling: Bool

    public var id: String { dir }

    public init(dir: String, title: String, detail: String, fraction: Double?, cancelling: Bool) {
        self.dir = dir
        self.title = title
        self.detail = detail
        self.fraction = fraction
        self.cancelling = cancelling
    }

    public static func parseArray(json: String) -> [TransferRowModel]? {
        guard let arr = (try? JSONSerialization.jsonObject(with: Data(json.utf8))) as? [[String: Any]] else {
            return nil
        }
        return arr.map { r in
            TransferRowModel(
                dir: r["dir"] as? String ?? "send",
                title: r["title"] as? String ?? "",
                detail: r["detail"] as? String ?? "",
                fraction: (r["fraction"] as? NSNumber)?.doubleValue,
                cancelling: (r["cancelling"] as? NSNumber)?.boolValue ?? false
            )
        }
    }
}

/// One entry of a host folder (uulan_files_list_dir).
public struct RemoteFileEntry: Equatable, Identifiable {
    public let name: String
    public let path: String
    /// "file", "folder", "drive" or "place".
    public let kind: String
    public let size: UInt64
    public let modified: Date?

    public var id: String { path }
    public var isFolder: Bool { kind != "file" }

    public init(name: String, path: String, kind: String, size: UInt64, modified: Date?) {
        self.name = name
        self.path = path
        self.kind = kind
        self.size = size
        self.modified = modified
    }
}

public struct RemoteDirectoryListing {
    public let dir: String
    public let parent: String?
    public let entries: [RemoteFileEntry]
    public let error: String?

    public static func parse(json: String) -> RemoteDirectoryListing? {
        guard let o = (try? JSONSerialization.jsonObject(with: Data(json.utf8))) as? [String: Any] else {
            return nil
        }
        if let list = o["entries"] as? [[String: Any]] {
            let entries = list.map { e in
                let ms = (e["modified_ms"] as? NSNumber)?.doubleValue ?? 0
                return RemoteFileEntry(
                    name: e["name"] as? String ?? "",
                    path: e["path"] as? String ?? "",
                    kind: e["kind"] as? String ?? "file",
                    size: (e["size"] as? NSNumber)?.uint64Value ?? 0,
                    modified: ms > 0 ? Date(timeIntervalSince1970: ms / 1000) : nil
                )
            }
            return RemoteDirectoryListing(
                dir: o["dir"] as? String ?? "",
                parent: o["parent"] as? String,
                entries: entries,
                error: nil
            )
        }
        return RemoteDirectoryListing(
            dir: "",
            parent: nil,
            entries: [],
            error: o["error"] as? String ?? "对方电脑没有回应"
        )
    }
}

// MARK: - Stats Formatting

public enum ViewerCodecLabel {
    /// As uulan_core::session_ui::codec_name.
    public static func label(hevc: Bool, chroma444: Bool, regions: Bool = false) -> String {
        (hevc ? "HEVC" : "H.264") + (chroma444 ? " 4:4:4" : "") + (regions ? " 局部更新" : "")
    }
}

public enum ViewerStatsFormatter {
    /// The lines of the fullscreen statistics panel, name and value (uulan_core::overlay::StatsView).
    public static func rows(
        elapsed: Int,
        width: Int,
        height: Int,
        codec: String,
        fps: Double,
        mbps: Double,
        rttUs: UInt64,
        loss: Double
    ) -> [(String, String)] {
        func short(_ v: Double) -> String { String(format: v < 10 ? "%.1f" : "%.0f", v) }
        return [
            ("时长", String(format: "%02d:%02d:%02d", elapsed / 3600, elapsed / 60 % 60, elapsed % 60)),
            ("画面", "\(width)×\(height)"),
            ("编码", codec),
            ("帧率", String(format: "%.0f fps", fps)),
            ("码率", "\(short(mbps)) Mbit/s"),
            ("网络", "\(short(Double(rttUs) / 1000)) ms"),
            ("丢包", String(format: "%.1f%%", loss)),
        ]
    }

    /// UI_SPEC.md: 宽×高 编码 · N fps · RTT N ms · N Mbit/s
    public static func format(
        width: Int,
        height: Int,
        hevc: Bool,
        chroma444: Bool,
        regions: Bool = false,
        fps: Double,
        rttUs: UInt64,
        mbps: Double,
        videoTcp: Bool = false
    ) -> String {
        let codec = ViewerCodecLabel.label(hevc: hevc, chroma444: chroma444, regions: regions)
        let transport = videoTcp ? " TCP" : ""
        let rttMs = Double(rttUs) / 1000.0
        let rttStr = rttMs < 1.0 && rttMs > 0 ? String(format: "%.1f", rttMs) : String(format: "%.0f", rttMs)
        let mbpsStr = mbps < 10.0 ? String(format: "%.1f", mbps) : String(format: "%.0f", mbps)
        return String(format: "%d×%d %@%@ · %.0f fps · RTT %@ ms · %@ Mbit/s", width, height, codec, transport, fps, rttStr, mbpsStr)
    }
}

// MARK: - Connection Presets & Settings (synced with crates/core/src/config.rs)

/// 传输分辨率上限: the host's screen as it is, unless limited (for a GPU that can't keep up).
public enum UulanResolution: String, CaseIterable, Codable, Identifiable, Sendable {
    case native = "Native"
    case r2160 = "R2160"
    case r1944 = "R1944"
    case r1800 = "R1800"
    case r1440 = "R1440"
    case r1080 = "R1080"
    case r720 = "R720"

    public var id: String { rawValue }

    public var label: String {
        switch self {
        case .native: return "不限制"
        case .r2160: return "最高 4K（3840×2160）"
        case .r1944: return "最高 1944p（3456×1944）"
        case .r1800: return "最高 1800p（3200×1800）"
        case .r1440: return "最高 2K（2560×1440）"
        case .r1080: return "最高 1080p（1920×1080）"
        case .r720: return "最高 720p（1280×720）"
        }
    }

    public var shortLabel: String {
        switch self {
        case .native: return "不限制"
        case .r2160: return "4K"
        case .r1944: return "1944p"
        case .r1800: return "1800p"
        case .r1440: return "2K"
        case .r1080: return "1080p"
        case .r720: return "720p"
        }
    }

    public var requestSize: (width: Int, height: Int) {
        switch self {
        case .native: return (0, 0)
        case .r2160: return (3840, 2160)
        case .r1944: return (3456, 1944)
        case .r1800: return (3200, 1800)
        case .r1440: return (2560, 1440)
        case .r1080: return (1920, 1080)
        case .r720: return (1280, 720)
        }
    }

    public func estimateSize(native: (width: Int, height: Int)? = nil) -> (width: Int, height: Int) {
        let nw = native?.width ?? 2560
        let nh = native?.height ?? 1440
        let req = requestSize
        if req.width == 0 { return (nw, nh) }
        let s = min(Double(req.width) / Double(max(nw, 1)), Double(req.height) / Double(max(nh, 1)), 1.0)
        return (Int((Double(nw) * s).rounded()), Int((Double(nh) * s).rounded()))
    }
}

/// 画质: how hard the picture is compressed (the bitrate), never its size.
public enum UulanQuality: String, CaseIterable, Codable, Identifiable, Sendable {
    case smooth = "Smooth"
    case high = "High"
    case ultra = "Ultra"
    case original = "Original"
    case custom = "Custom"

    public var id: String { rawValue }

    public var label: String {
        switch self {
        case .smooth: return "流畅"
        case .high: return "高清"
        case .ultra: return "超清"
        case .original: return "原画"
        case .custom: return "自定义"
        }
    }

    public var bpp: Double {
        switch self {
        case .smooth: return 0.04
        case .high: return 0.08
        case .ultra: return 0.15
        case .original, .custom: return 0.30
        }
    }
}

public enum UulanCodecPref: String, CaseIterable, Codable, Identifiable, Sendable {
    case auto = "Auto"
    case h264 = "H264"
    case hevc = "Hevc"

    public var id: String { rawValue }

    public var label: String {
        switch self {
        case .auto: return "自动"
        case .h264: return "H.264"
        case .hevc: return "HEVC (H.265)"
        }
    }
}

public enum UulanVideoTransport: String, CaseIterable, Codable, Identifiable, Sendable {
    case auto = "Auto"
    case udp = "Udp"
    case tcp = "Tcp"

    public var id: String { rawValue }

    public var label: String {
        switch self {
        case .auto: return "自动"
        case .udp: return "UDP"
        case .tcp: return "TCP"
        }
    }
}

public struct UulanConnectionSettings: Equatable, Codable, Sendable {
    public static let fpsChoices: [Int] = [30, 60, 90, 120, 144]

    public var maxResolution: UulanResolution = .native
    public var fps: Int = 120
    public var quality: UulanQuality = .ultra
    public var customMbps: Int = 80
    public var codec: UulanCodecPref = .auto
    public var chroma444: Bool = false
    public var videoTransport: UulanVideoTransport = .auto
    public var audio: Bool = true
    public var clipboard: Bool = true
    public var cursorInVideo: Bool = false
    public var swapCtrlCmd: Bool = true

    public init() {}

    /// A quality's name and what it takes on a screen of this size: "超清（约 149 Mbit/s）".
    public func qualityLabel(_ q: UulanQuality, native: (width: Int, height: Int)? = nil) -> String {
        if q == .custom { return "自定义（\(customMbps) Mbit/s）" }
        guard let native else { return q.label }
        var s = self
        s.quality = q
        let kbps = s.bitrateKbps(size: maxResolution.estimateSize(native: native))
        return "\(q.label)（约 \(Int((Double(kbps) / 1000).rounded())) Mbit/s）"
    }

    public func bitrateKbps(size: (width: Int, height: Int)) -> Int {
        if quality == .custom {
            return min(max(customMbps, 2), 400) * 1000
        }
        let px = Double(size.width) * Double(size.height) * Double(fps)
        return min(max(Int(px * quality.bpp / 1000.0), 3_000), 400_000)
    }

    /// Whether it takes HEVC whatever the host's encoder is like. Below that size "automatic" asks for
    /// it too, but leaves it to the host (`preferHevc`).
    public func useHevc(size: (width: Int, height: Int), hevcAvailable: Bool) -> Bool {
        switch codec {
        case .h264: return false
        case .hevc: return true
        case .auto: return hevcAvailable && (chroma444 || Int64(size.width) * Int64(size.height) > 2560 * 1600)
        }
    }

    public func toViewerParams(
        host: String,
        port: UInt16 = 47800,
        password: String,
        displayId: UInt32 = 0,
        nativeSize: (width: Int, height: Int)? = nil,
        hevcAvailable: Bool = hevcDecodeSupported(),
        hevc444Available: Bool = hevc444Supported(),
        viewport: (width: Int, height: Int)? = nil
    ) -> ViewerParams {
        let req = maxResolution.requestSize
        let est = maxResolution.estimateSize(native: nativeSize)
        // A screen of unknown size may be 4K: the codec that does both.
        let hevc = useHevc(size: maxResolution.estimateSize(native: nativeSize ?? (3840, 2160)), hevcAvailable: hevcAvailable)
        return ViewerParams(
            host: host,
            port: port,
            password: password,
            width: req.width,
            height: req.height,
            fps: fps,
            kbps: bitrateKbps(size: est),
            hevc: hevc,
            preferHevc: codec == .auto && hevcAvailable,
            audio: audio,
            clipboard: clipboard,
            chroma444: hevc && chroma444 && hevc444Available,
            videoTransport: videoTransport.rawValue,
            displayId: displayId,
            cursorInVideo: cursorInVideo,
            viewport: viewport
        )
    }
}

// MARK: - In-Place Reconnect Coordinator

/// Coordinates in-place reconnects with automatic rollback to the last known good `ViewerParams`.
/// (`detachCurrent` ends the session there is, `ViewerSession.leave`, and returns what that did.)
public final class ViewerReconnectCoordinator {
    private let lock = NSLock()
    private var _lastGoodParams: ViewerParams
    private var generation: UInt64 = 0
    private var isCancelled = false

    public var lastGoodParams: ViewerParams {
        lock.lock(); defer { lock.unlock() }
        return _lastGoodParams
    }

    public init(initialParams: ViewerParams) {
        self._lastGoodParams = initialParams
    }

    public func updateBaseline(_ params: ViewerParams) {
        lock.lock()
        _lastGoodParams = params
        lock.unlock()
    }

    public func cancel() {
        lock.lock()
        isCancelled = true
        generation &+= 1
        lock.unlock()
    }

    private func isCurrent(_ gen: UInt64) -> Bool {
        lock.lock(); defer { lock.unlock() }
        return !isCancelled && generation == gen
    }

    public func reconnect(
        to newParams: ViewerParams,
        viewport: (width: Int, height: Int)?,
        ffi: UulanViewerFFI = UulanViewerFFI.shared,
        detachCurrent: () -> String?,
        attachSession: @escaping (ViewerSession) -> Void,
        onReconnected: @escaping (ViewerInfo) -> Void,
        onRollbackSucceeded: @escaping (_ errorMessage: String) -> Void,
        onFatalFailure: @escaping (_ errorMessage: String) -> Void
    ) {
        lock.lock()
        guard !isCancelled else {
            lock.unlock()
            return
        }
        generation &+= 1
        let gen = generation
        var fallback = _lastGoodParams
        lock.unlock()

        var attempt = newParams
        if let vp = viewport, vp.width >= 64, vp.height >= 64 {
            attempt.viewport = vp
            fallback.viewport = vp
        }
        attempt.resume = detachCurrent()
        fallback.resume = attempt.resume

        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            do {
                let next = try ViewerSession.connect(attempt, ffi: ffi)
                DispatchQueue.main.async {
                    guard let self, self.isCurrent(gen) else {
                        next.close()
                        return
                    }
                    self.lock.lock()
                    self._lastGoodParams = newParams
                    self.lock.unlock()
                    attachSession(next)
                    onReconnected(next.info)
                }
            } catch {
                let errMsg = "\(error)"
                log("viewer: reconnect failed: \(errMsg), rolling back")
                DispatchQueue.main.async {
                    guard let self, self.isCurrent(gen) else { return }
                    DispatchQueue.global(qos: .userInitiated).async { [weak self] in
                        do {
                            let restored = try ViewerSession.connect(fallback, ffi: ffi)
                            DispatchQueue.main.async {
                                guard let self, self.isCurrent(gen) else {
                                    restored.close()
                                    return
                                }
                                attachSession(restored)
                                onRollbackSucceeded(errMsg)
                            }
                        } catch {
                            let err2 = "\(error)"
                            log("viewer: rollback reconnect also failed: \(err2)")
                            DispatchQueue.main.async {
                                guard let self, self.isCurrent(gen) else { return }
                                onFatalFailure(errMsg)
                            }
                        }
                    }
                }
            }
        }
    }

    /// Automatic reconnect after a transient disconnect (`tries` attempts, 1 s apart).
    /// Shares `generation` with manual `reconnect` so closing or switching settings cancels it cleanly.
    public func reconnectAuto(
        tries: Int = 3,
        screen: (width: Int, height: Int, scale: Int)?,
        viewport: (width: Int, height: Int)?,
        ffi: UulanViewerFFI = UulanViewerFFI.shared,
        detachCurrent: () -> String?,
        attachSession: @escaping (ViewerSession) -> Void,
        onReconnected: @escaping (ViewerInfo) -> Void,
        onFatalFailure: @escaping (_ errorMessage: String) -> Void
    ) {
        lock.lock()
        guard !isCancelled else {
            lock.unlock()
            return
        }
        generation &+= 1
        let gen = generation
        var attempt = _lastGoodParams
        lock.unlock()

        if let sc = screen, sc.width > 0, sc.height > 0 {
            attempt.screen = sc
        }
        if let vp = viewport, vp.width >= 64, vp.height >= 64 {
            attempt.viewport = vp
        }
        attempt.resume = detachCurrent()

        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            var lastErr = "连接失败"
            let maxTries = max(1, tries)
            for i in 0..<maxTries {
                if i > 0 {
                    Thread.sleep(forTimeInterval: 1.0)
                }
                guard let strongSelf = self, strongSelf.isCurrent(gen) else { return }
                do {
                    let next = try ViewerSession.connect(attempt, ffi: ffi)
                    DispatchQueue.main.async { [weak self] in
                        guard let self, self.isCurrent(gen) else {
                            next.close()
                            return
                        }
                        self.lock.lock()
                        self._lastGoodParams = attempt
                        self.lock.unlock()
                        attachSession(next)
                        onReconnected(next.info)
                    }
                    return
                } catch {
                    lastErr = "\(error)"
                    if lastErr.contains("密码") || lastErr.contains("版本") {
                        break
                    }
                }
            }
            DispatchQueue.main.async { [weak self] in
                guard let self, self.isCurrent(gen) else { return }
                onFatalFailure(lastErr)
            }
        }
    }
}
