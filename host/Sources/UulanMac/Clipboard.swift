import AppKit
import CUulan
import Foundation
import UulanAppleCore

/// Two-way clipboard sync: plain text and file announcements both ways. Polls NSPasteboard
/// (macOS has no change notification) and strictly guards against loopback via `changeCount`
/// and `ownFiles`. What a copy here announces, and 微信输入法's pictures put back, is decided in
/// Rust (crates/core/src/clip_watch.rs, the same as on Windows): this reads and writes.
final class ClipboardSync {
    private let pb: NSPasteboard
    private let send: (String) -> Void
    private let sendFiles: (([String]) -> Void)?
    /// A picture was copied here (its PNG): announced like files (needs the file connection).
    private let sendImage: ((Data) -> Void)?
    private let onWithdrawLocalFiles: (() -> Void)?
    private let onLocalOverwrite: (() -> Void)?
    private var timer: Timer?
    private var lastChange = 0
    /// The change count of files offered from the other side (staged for the session), or -1.
    private var ownFiles = -1
    /// The policy's handle (uulan_clip_*).
    private let watch: UInt64
    /// The change count of the last files that were 微信输入法's doing: looked at once.
    private var weTypeChange = -1
    private let stopLock = NSLock()
    private var stopped = false

    private var isStopped: Bool {
        stopLock.lock()
        defer { stopLock.unlock() }
        return stopped
    }

    init(
        pasteboard: NSPasteboard = .general,
        send: @escaping (String) -> Void,
        sendFiles: (([String]) -> Void)? = nil,
        sendImage: ((Data) -> Void)? = nil,
        onWithdrawLocalFiles: (() -> Void)? = nil,
        onLocalOverwrite: (() -> Void)? = nil
    ) {
        self.pb = pasteboard
        self.send = send
        self.sendFiles = sendFiles
        self.sendImage = sendImage
        self.onWithdrawLocalFiles = onWithdrawLocalFiles
        self.onLocalOverwrite = onLocalOverwrite
        self.watch = uulan_clip_new(sendFiles != nil)
    }

    deinit {
        uulan_clip_free(watch)
    }

    private func onMain(_ f: @escaping () -> Void) {
        if Thread.isMainThread { f() } else { DispatchQueue.main.async(execute: f) }
    }

    func start(checkExistingFiles: Bool = false, skipChangeCount: Int = -1) {
        onMain { [weak self] in
            guard let self, !self.isStopped else { return }
            self.lastChange = self.pb.changeCount
            if checkExistingFiles {
                self.announceExistingFilesIfAny(skipChangeCount: skipChangeCount)
            }
            self.timer?.invalidate()
            let t = Timer(timeInterval: 0.4, repeats: true) { [weak self] _ in self?.poll() }
            RunLoop.main.add(t, forMode: .common)
            self.timer = t
        }
    }

    func checkExistingFilesNow(skipChangeCount: Int = -1) {
        onMain { [weak self] in
            guard let self else { return }
            self.lastChange = self.pb.changeCount
            self.announceExistingFilesIfAny(skipChangeCount: skipChangeCount)
        }
    }

    private func announceExistingFilesIfAny(skipChangeCount: Int) {
        guard sendFiles != nil,
              lastChange != ownFiles,
              lastChange != skipChangeCount,
              lastChange != weTypeChange,
              let urls = copiedFiles()
        else { return }
        filesCopied(urls)
    }

    /// Files copied on this Mac. Those another computer offers (to another session of ours) are not:
    /// reading their URLs would fetch them.
    private func copiedFiles() -> [URL]? {
        if RemoteClipFilesOffer.isOn(pb) { return nil }
        let urls = pb.readObjects(forClasses: [NSURL.self], options: [.urlReadingFileURLsOnly: true]) as? [URL]
        return urls?.isEmpty == false ? urls : nil
    }

    private func filesCopied(_ urls: [URL]) {
        guard let json = try? JSONSerialization.data(withJSONObject: urls.map(\.path)) else { return }
        let change = lastChange
        let code = changed(1, json)
        // Not files after all, but 微信输入法's picture: not looked at again.
        if code != 2 && code != 5 { weTypeChange = change }
    }

    /// Asks the policy about a copy here, and does what it says.
    @discardableResult
    private func changed(_ kind: UInt8, _ data: Data) -> UInt8 {
        var out: UnsafeMutablePointer<UInt8>?
        var outLen = 0
        let code = data.withUnsafeBytes { b in
            uulan_clip_changed(watch, kind, b.bindMemory(to: UInt8.self).baseAddress, b.count, &out, &outLen)
        }
        var body: Data?
        if let out {
            body = Data(bytes: out, count: outLen)
            uulan_free_bytes(out, outLen)
        }
        switch code {
        case 1:
            if let body { send(String(decoding: body, as: UTF8.self)) }
        case 2:
            if let body, let paths = (try? JSONSerialization.jsonObject(with: body)) as? [String] { sendFiles?(paths) }
        case 3:
            if let body { sendImage?(body) }
        case 4:
            if let png = body {
                writePicture(png, tiff: NSBitmapImageRep(data: png)?.tiffRepresentation)
                log("clipboard: 微信输入法 made the picture a file: put back (\(png.count) bytes)")
            }
        case 5:
            onWithdrawLocalFiles?()
        default:
            break
        }
        return code
    }

    func stop() {
        stopLock.lock()
        stopped = true
        stopLock.unlock()
        onMain { [weak self] in
            guard let self else { return }
            self.timer?.invalidate()
            self.timer = nil
            // Pasted / offered files were staged for the session, which is over: they are gone.
            if self.ownFiles >= 0 && self.pb.changeCount == self.ownFiles {
                self.pb.clearContents()
            }
            self.ownFiles = -1
            uulan_clip_reset(self.watch)
        }
    }

    /// Synchronously checks the pasteboard on the main thread (e.g. on window activation or before paste).
    func checkNow() {
        onMain { [weak self] in
            self?.poll()
        }
    }

    var isOwnFilesActive: Bool {
        ownFiles >= 0 && pb.changeCount == ownFiles
    }

    private func poll() {
        guard !isStopped else { return }
        let cc = pb.changeCount
        guard cc != lastChange else { return }
        lastChange = cc
        // Never inspect pasteboard objects if this change was our own RemoteClipFilesOffer,
        // otherwise readObjects would trigger NSPasteboardItemDataProvider prematurely.
        if cc == ownFiles { return }
        ownFiles = -1
        onLocalOverwrite?()
        if let urls = copiedFiles() {
            filesCopied(urls)
        } else if sendImage != nil, Self.imageFirst(pb), let png = Self.pngData(pb) {
            changed(2, png)
        } else if let s = pb.string(forType: .string) {
            changed(3, Data(s.utf8))
        } else {
            changed(0, Data())
        }
    }

    private static let imageTypes: [NSPasteboard.PasteboardType] = [.png, .tiff]

    /// A picture, not text with a picture beside it (a table copied from Numbers or Excel comes
    /// with an image of itself): the copying app put an image type before any text.
    static func imageFirst(_ pb: NSPasteboard) -> Bool {
        guard let types = pb.types else { return false }
        guard let img = types.firstIndex(where: { imageTypes.contains($0) }) else { return false }
        let text = types.firstIndex(where: { $0 == .string || $0 == .rtf || $0 == .html })
        return text.map { img < $0 } ?? true
    }

    /// The copied picture as PNG.
    static func pngData(_ pb: NSPasteboard) -> Data? {
        if let d = pb.data(forType: .png), !d.isEmpty { return d }
        guard let tiff = pb.data(forType: .tiff), let rep = NSBitmapImageRep(data: tiff) else { return nil }
        return rep.representation(using: .png, properties: [:])
    }

    /// A picture copied on the other side (its PNG file, fetched): onto the pasteboard as PNG and
    /// TIFF (what older apps read). False when it can't be read.
    @discardableResult
    func applyImage(pngPath: String) -> Bool {
        guard let png = FileManager.default.contents(atPath: pngPath) else { return false }
        return applyImage(png: png)
    }

    /// `applyImage(pngPath:)` with the PNG's bytes.
    @discardableResult
    func applyImage(png: Data) -> Bool {
        guard !png.isEmpty else { return false }
        let tiff = NSBitmapImageRep(data: png)?.tiffRepresentation
        onMain { [weak self] in
            guard let self, !self.isStopped else { return }
            self.writePicture(png, tiff: tiff)
            png.withUnsafeBytes { b in
                uulan_clip_remote(self.watch, 2, b.bindMemory(to: UInt8.self).baseAddress, b.count)
            }
        }
        return true
    }

    private func writePicture(_ png: Data, tiff: Data?) {
        pb.clearContents()
        pb.declareTypes(tiff == nil ? [.png] : [.png, .tiff], owner: nil)
        pb.setData(png, forType: .png)
        if let tiff { pb.setData(tiff, forType: .tiff) }
        lastChange = pb.changeCount
        ownFiles = -1
    }

    /// Text that arrived from the other side.
    func apply(_ text: String) {
        onMain { [weak self] in
            guard let self else { return }
            self.pb.clearContents()
            self.pb.setString(text, forType: .string)
            uulan_clip_remote(self.watch, 3, nil, 0)
            self.lastChange = self.pb.changeCount
            self.ownFiles = -1
        }
    }

    /// Main thread, right after we wrote the pasteboard ourselves: not a copy to sync. `stagedFiles`:
    /// files offered from the other side, taken off the pasteboard again when the session ends.
    func markOwn(stagedFiles: Bool = false) {
        lastChange = pb.changeCount
        uulan_clip_remote(watch, 1, nil, 0)
        if stagedFiles {
            ownFiles = lastChange
        }
    }
}

/// Files copied on the remote computer, offered lazily on a Mac pasteboard: one item per
/// copied file or folder, whose file URL is fetched on demand into a staged folder when pasted.
/// Shared by both the Mac viewer (H->C) and the Mac host (C->H).
final class RemoteClipFilesOffer: NSObject, NSPasteboardItemDataProvider {
    let clipId: UInt32
    let items: [NSPasteboardItem]
    private let fetcher: (UInt32) -> Result<[String], ViewerError>
    private let onFetched: ((UInt32, [String]) -> Void)?
    private let onError: (String) -> Void
    private let lock = NSLock()
    private var fetching = false
    private var withdrawn = false
    private var attempt = 0
    private var cachedPaths: [String]?
    private var lastErrorAt: TimeInterval = 0

    /// Asks clipboard managers not to read (and so fetch) what was only copied (nspasteboard.org).
    static let transientType = NSPasteboard.PasteboardType("org.nspasteboard.TransientType")
    /// Tells our own clipboard watchers that these are another computer's files.
    private static let remoteFilesType = NSPasteboard.PasteboardType("io.github.jizizr.uulan.remote-files")

    init(
        clipId: UInt32,
        count: Int,
        preCachedPaths: [String]? = nil,
        fetcher: @escaping (UInt32) -> Result<[String], ViewerError>,
        onFetched: ((UInt32, [String]) -> Void)? = nil,
        onError: @escaping (String) -> Void
    ) {
        self.clipId = clipId
        self.cachedPaths = preCachedPaths
        self.fetcher = fetcher
        self.onFetched = onFetched
        self.onError = onError
        self.items = (0..<count).map { _ in NSPasteboardItem() }
        super.init()
        for it in items {
            it.setDataProvider(self, forTypes: [.fileURL])
            it.setData(Data(), forType: Self.transientType)
            it.setData(Data(), forType: Self.remoteFilesType)
        }
    }

    /// Whether `pb` holds files another computer offers. Reads no file URL, so fetches nothing.
    static func isOn(_ pb: NSPasteboard) -> Bool {
        pb.types?.contains(remoteFilesType) ?? false
    }

    /// Puts the items on `pb`, for this Mac only: Universal Clipboard reads the file URLs at once to
    /// have them ready for other Apple devices, which would fetch everything on a mere copy (#33).
    func put(on pb: NSPasteboard) {
        pb.prepareForNewContents(with: .currentHostOnly)
        pb.writeObjects(items)
    }

    func withdraw() {
        lock.lock()
        withdrawn = true
        lock.unlock()
    }

    func pasteboard(_ pasteboard: NSPasteboard?, item: NSPasteboardItem, provideDataForType type: NSPasteboard.PasteboardType) {
        guard type == .fileURL,
              let i = items.firstIndex(where: { $0 === item }),
              let paths = fetch(),
              i < paths.count
        else { return }
        item.setString(URL(fileURLWithPath: paths[i]).absoluteString, forType: .fileURL)
    }

    func pasteboardFinishedWithDataProvider(_ pasteboard: NSPasteboard) {}

    /// Fetches the copied items on demand (or returns cached staged paths immediately on repeat paste).
    func fetch() -> [String]? {
        var shouldStart = false
        var waitGen = 0
        lock.lock()
        if withdrawn {
            lock.unlock()
            return nil
        }
        if let paths = cachedPaths, !paths.isEmpty,
           paths.allSatisfy({ FileManager.default.fileExists(atPath: $0) }) {
            lock.unlock()
            return paths
        }
        cachedPaths = nil
        let now = Date().timeIntervalSince1970
        // Multiple NSPasteboardItems are queried sequentially within a single paste action:
        // do not re-trigger fetch or duplicate errors for items 1..N after item 0 just failed.
        if !fetching && lastErrorAt > 0 && (now - lastErrorAt) < 1.5 {
            lock.unlock()
            return nil
        }
        if !fetching {
            fetching = true
            attempt += 1
            shouldStart = true
        }
        waitGen = attempt
        lock.unlock()

        if shouldStart {
            let cid = clipId
            DispatchQueue.global(qos: .userInitiated).async { [self] in
                let r = fetcher(cid)
                lock.lock()
                let stillMine = (attempt == waitGen) && !withdrawn
                if stillMine {
                    switch r {
                    case let .success(paths) where !paths.isEmpty:
                        cachedPaths = paths
                        lastErrorAt = 0
                    case .success:
                        lastErrorAt = Date().timeIntervalSince1970
                    case .failure:
                        lastErrorAt = Date().timeIntervalSince1970
                    }
                }
                fetching = false
                lock.unlock()
                switch r {
                case let .success(paths) where !paths.isEmpty:
                    if stillMine { onFetched?(cid, paths) }
                case .success:
                    if stillMine {
                        DispatchQueue.main.async { self.onError("没有可粘贴的文件") }
                    }
                case let .failure(err):
                    if stillMine {
                        log("clip \(cid): fetch failed: \(err)")
                        DispatchQueue.main.async { self.onError(err.description) }
                    }
                }
            }
        }

        while true {
            lock.lock()
            let done = !fetching
            let isWithdrawn = withdrawn
            let paths = cachedPaths
            lock.unlock()
            if isWithdrawn { return nil }
            if done { return paths }
            if Thread.isMainThread {
                if let app = NSApp, app.isRunning {
                    while let ev = app.nextEvent(matching: [.leftMouseDown, .leftMouseUp, .leftMouseDragged],
                                                  until: nil, inMode: .default, dequeue: true) {
                        app.sendEvent(ev)
                    }
                }
                if !RunLoop.current.run(mode: .default, before: Date(timeIntervalSinceNow: 0.03)) {
                    Thread.sleep(forTimeInterval: 0.02)
                }
            } else {
                Thread.sleep(forTimeInterval: 0.02)
            }
        }
    }
}
