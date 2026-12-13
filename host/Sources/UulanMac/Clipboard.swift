import AppKit
import Foundation
import UulanAppleCore

/// Two-way clipboard sync: plain text and file announcements both ways. Polls NSPasteboard
/// (macOS has no change notification) and strictly guards against loopback via `changeCount`
/// and `ownFiles`.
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
    /// Whether the most recent local copy we announced was a file list.
    private var announcedLocalFiles = false
    /// The picture synced last.
    private var lastPicture = LastPicture()
    /// The change count of the last files that were 微信输入法's doing: looked at once.
    private var weTypeChange = -1
    private let stopLock = NSLock()
    private var stopped = false
    static let maxBytes = 1 << 20 - 64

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
        guard let sendFiles,
              lastChange != ownFiles,
              lastChange != skipChangeCount,
              let urls = pb.readObjects(forClasses: [NSURL.self], options: [.urlReadingFileURLsOnly: true]) as? [URL],
              !urls.isEmpty, lastChange != weTypeChange, !takeWeTypePicture(urls)
        else { return }
        lastPicture.otherCopied()
        announcedLocalFiles = true
        sendFiles(urls.map(\.path))
    }

    /// The copied file is a picture 微信输入法 put there (see `WeType`): the last one is put back as a
    /// picture and not announced, another one is synced as a picture.
    private func takeWeTypePicture(_ urls: [URL]) -> Bool {
        guard let sendImage, let file = WeType.picture(urls) else { return false }
        switch lastPicture.seen(file) {
        case let .again(png):
            weTypeChange = lastChange
            guard let png else { return true }
            writePicture(png, tiff: NSBitmapImageRep(data: png)?.tiffRepresentation)
            log("clipboard: 微信输入法 made the picture a file: put back (\(png.count) bytes)")
        case .new:
            guard let png = WeType.png(file) else { return false }
            weTypeChange = lastChange
            lastPicture.copied(png)
            announcedLocalFiles = true
            sendImage(png)
        }
        return true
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
            self.announcedLocalFiles = false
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
        if let urls = pb.readObjects(forClasses: [NSURL.self], options: [.urlReadingFileURLsOnly: true]) as? [URL],
           !urls.isEmpty {
            if takeWeTypePicture(urls) { return }
            lastPicture.otherCopied()
            if let sendFiles {
                announcedLocalFiles = true
                sendFiles(urls.map(\.path))
            } else if announcedLocalFiles {
                announcedLocalFiles = false
                onWithdrawLocalFiles?()
            }
            return
        }
        if let sendImage, Self.imageFirst(pb), let png = Self.pngData(pb) {
            lastPicture.copied(png)
            // Announced like files: the peer withdraws what it offered before.
            announcedLocalFiles = true
            sendImage(png)
            return
        }
        lastPicture.otherCopied()
        if let s = pb.string(forType: .string), !s.isEmpty, s.utf8.count <= ClipboardSync.maxBytes {
            announcedLocalFiles = false
            send(s)
            return
        }
        if announcedLocalFiles {
            announcedLocalFiles = false
            onWithdrawLocalFiles?()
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
        guard let png = FileManager.default.contents(atPath: pngPath), !png.isEmpty else { return false }
        let tiff = NSBitmapImageRep(data: png)?.tiffRepresentation
        onMain { [weak self] in
            guard let self, !self.isStopped else { return }
            self.writePicture(png, tiff: tiff)
            self.lastPicture.copied(png)
            self.announcedLocalFiles = false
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
            self.lastPicture.otherCopied()
            self.lastChange = self.pb.changeCount
            self.ownFiles = -1
            self.announcedLocalFiles = false
        }
    }

    /// Main thread, right after we wrote the pasteboard ourselves: not a copy to sync. `stagedFiles`:
    /// files offered from the other side, taken off the pasteboard again when the session ends.
    func markOwn(stagedFiles: Bool = false) {
        lastChange = pb.changeCount
        lastPicture.otherCopied()
        if stagedFiles {
            ownFiles = lastChange
            announcedLocalFiles = false
        }
    }
}

/// 微信输入法 syncs the clipboards of a person's devices too, and puts a picture there as a file in
/// its cache folder: a picture synced by uulan came back through it as a copied file, on the
/// computer it was copied on. The same as crates/core/src/wetype.rs, which says more.
enum WeType {
    private static let types: Set<String> = ["png", "jpg", "jpeg", "bmp", "gif", "tif", "tiff"]
    private static let maxBytes = 64 << 20

    /// The contents of the picture file, if that is what the copied files are.
    static func picture(_ urls: [URL]) -> Data? {
        guard urls.count == 1, let u = urls.first, types.contains(u.pathExtension.lowercased()) else { return nil }
        let dir = u.deletingLastPathComponent()
        guard ["dsclp", "ClipboardTmp"].contains(dir.lastPathComponent),
              dir.deletingLastPathComponent().lastPathComponent == "WeType",
              let size = try? u.resourceValues(forKeys: [.fileSizeKey]).fileSize, size > 0, size <= maxBytes
        else { return nil }
        return try? Data(contentsOf: u)
    }

    static func png(_ d: Data) -> Data? {
        if d.starts(with: [0x89, 0x50, 0x4E, 0x47]) { return d }
        return NSBitmapImageRep(data: d)?.representation(using: .png, properties: [:])
    }

    /// Whether two encodings are of the same picture, coarsely: the size, and the colours of a
    /// 16 × 16 version. It may have lost its transparency or colour profile on the way.
    static func same(_ a: Data, _ b: Data) -> Bool {
        if a == b { return true }
        guard let x = look(a), let y = look(b), x.width == y.width, x.height == y.height else { return false }
        let off = zip(x.cells, y.cells).map { abs(Int($0) - Int($1)) }
        return off.reduce(0, +) <= 8 * off.count && off.allSatisfy { $0 <= 48 }
    }

    private static func look(_ d: Data) -> (width: Int, height: Int, cells: [UInt8])? {
        let n = 16
        guard let src = CGImageSourceCreateWithData(d as CFData, nil),
              let img = CGImageSourceCreateImageAtIndex(src, 0, nil),
              let ctx = CGContext(data: nil, width: n, height: n, bitsPerComponent: 8, bytesPerRow: n * 4,
                                  space: CGColorSpace(name: CGColorSpace.sRGB)!,
                                  bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue)
        else { return nil }
        ctx.interpolationQuality = .high
        ctx.draw(img, in: CGRect(x: 0, y: 0, width: n, height: n))
        guard let p = ctx.data?.assumingMemoryBound(to: UInt8.self) else { return nil }
        return (img.width, img.height, (0..<n * n * 4).filter { $0 % 4 != 3 }.map { p[$0] })
    }
}

/// The last picture that was copied here or came from the other side.
struct LastPicture {
    enum Seen {
        /// The picture we have already: nothing to announce; with a PNG, to be put back.
        case again(Data?)
        case new
    }

    private var png: Data?
    private var at = Date.distantPast
    /// Nothing else was copied since.
    private var current = false
    private var putBack = 0

    mutating func copied(_ d: Data) {
        (png, at, current, putBack) = (d, Date(), true, 0)
    }

    /// Text or files were copied, here or on the other side.
    mutating func otherCopied() { current = false }

    /// 微信输入法 put `file` on the pasteboard. Should it answer every time, it has its way after 3.
    mutating func seen(_ file: Data) -> Seen {
        guard let png, current || Date().timeIntervalSince(at) <= 30, WeType.same(png, file) else { return .new }
        guard current, putBack < 3 else { return .again(nil) }
        putBack += 1
        return .again(png)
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
        }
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
