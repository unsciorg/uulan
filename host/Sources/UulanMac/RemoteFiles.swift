import AppKit
import CUulan
import UniformTypeIdentifiers
import UulanAppleCore

typealias RemoteEntry = RemoteFileEntry

/// The list in the sheet: Delete / ⌘↑ go up, ⌘↓ opens, ⌘R lists again, ⌘A picks everything.
final class RemoteFilesTable: NSTableView {
    var onUp: (() -> Void)?
    var onOpen: (() -> Void)?
    var onRefresh: (() -> Void)?

    override func keyDown(with e: NSEvent) {
        let cmd = e.modifierFlags.contains(.command)
        switch (e.keyCode, cmd) {
        case (0x33, false), (0x7E, true): onUp?()
        case (0x7D, true): onOpen?()
        case (0x0F, true): onRefresh?()
        case (0x00, true): selectAll(nil)
        default: super.keyDown(with: e)
        }
    }
}

/// 工具 › 从对方下载…: the host's files in a sheet on the viewer window. Folders open with a double
/// click; what is picked goes to this Mac's Downloads over the file connection (Rust: FILE_DIR /
/// FILE_FETCH), and shows in the transfer bar like any other batch.
final class RemoteFilesSheet: NSObject, NSTableViewDataSource, NSTableViewDelegate, NSTextFieldDelegate {
    /// A download was asked for (its label, e.g. 「照片」等 3 项).
    var onDownload: ((String) -> Void)?

    private static let top = "对方电脑"
    private static let dates: DateFormatter = {
        let f = DateFormatter()
        f.dateFormat = "yyyy/MM/dd HH:mm"
        return f
    }()

    private let viewerId: UInt64
    private let start: String
    private let sheet: NSWindow
    private let table = RemoteFilesTable()
    private let pathField = NSTextField()
    private let upButton = NSButton()
    private let refreshButton = NSButton()
    private let downloadButton = NSButton(title: "下载到本机", target: nil, action: nil)
    private let closeButton = NSButton(title: "关闭", target: nil, action: nil)
    private let status = NSTextField(labelWithString: "")
    private let spinner = NSProgressIndicator()

    private var dir = ""
    private var parent: String?
    private var entries: [RemoteEntry] = []
    private var shown = ""
    private var seq = 0
    private var loading = false
    private var failed = false
    private var selectAfter: String?
    private var listedOnce = false
    /// When the last Return was handled (the path box and the default button may both see it).
    private var returnAt: TimeInterval = -1
    private var icons: [String: NSImage] = [:]
    private var done: ((String) -> Void)?
    /// Kept while the sheet is up (the viewer holds no reference).
    private var keepAlive: RemoteFilesSheet?

    init(viewerId: UInt64, hostName: String, start: String) {
        self.viewerId = viewerId
        self.start = start
        sheet = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 780, height: 500),
                         styleMask: [.titled, .resizable], backing: .buffered, defer: true)
        super.init()
        sheet.title = "从「\(hostName)」下载"
        sheet.contentMinSize = NSSize(width: 540, height: 320)
        build()
    }

    /// Shows the sheet on `parent`; `done(last folder shown)` once it is gone.
    func present(on parent: NSWindow, done: @escaping (String) -> Void) {
        self.done = done
        keepAlive = self
        parent.beginSheet(sheet) { [weak self] _ in self?.finish() }
        sheet.makeFirstResponder(table)
        go(start)
    }

    private func finish() {
        let d = done
        done = nil
        d?(shown)
        keepAlive = nil
    }

    @objc private func close() {
        sheet.sheetParent?.endSheet(sheet)
    }

    // MARK: layout

    private func build() {
        upButton.image = NSImage(systemSymbolName: "chevron.up", accessibilityDescription: "上一级")
        upButton.imagePosition = .imageLeading
        upButton.title = "上一级"
        upButton.bezelStyle = .rounded
        upButton.target = self
        upButton.action = #selector(goUp)
        upButton.toolTip = "上一级（⌫ 或 ⌘↑）"
        refreshButton.image = NSImage(systemSymbolName: "arrow.clockwise", accessibilityDescription: "刷新")
        refreshButton.bezelStyle = .rounded
        refreshButton.target = self
        refreshButton.action = #selector(refresh)
        refreshButton.toolTip = "刷新（⌘R）"
        pathField.delegate = self
        pathField.lineBreakMode = .byTruncatingHead
        pathField.placeholderString = Self.top
        pathField.cell?.isScrollable = true
        pathField.setContentHuggingPriority(.defaultLow, for: .horizontal)

        for (id, title, width, right) in [("name", "名称", 380.0, false), ("modified", "修改日期", 150.0, false), ("size", "大小", 100.0, true)] {
            let c = NSTableColumn(identifier: NSUserInterfaceItemIdentifier(id))
            c.title = title
            c.width = width
            c.minWidth = 60
            c.sortDescriptorPrototype = NSSortDescriptor(key: id, ascending: id == "name")
            if right { c.headerCell.alignment = .right }
            table.addTableColumn(c)
        }
        table.sortDescriptors = [NSSortDescriptor(key: "name", ascending: true)]
        table.allowsMultipleSelection = true
        table.usesAlternatingRowBackgroundColors = true
        table.style = .fullWidth
        table.columnAutoresizingStyle = .firstColumnOnlyAutoresizingStyle
        table.dataSource = self
        table.delegate = self
        table.target = self
        table.doubleAction = #selector(doubleClicked)
        table.onUp = { [weak self] in self?.goUp() }
        table.onOpen = { [weak self] in self?.openSelected() }
        table.onRefresh = { [weak self] in self?.refresh() }
        let scroll = NSScrollView()
        scroll.documentView = table
        scroll.hasVerticalScroller = true
        scroll.autohidesScrollers = true
        scroll.borderType = .bezelBorder

        spinner.style = .spinning
        spinner.controlSize = .small
        spinner.isDisplayedWhenStopped = false
        status.lineBreakMode = .byTruncatingTail
        status.textColor = .secondaryLabelColor
        status.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        downloadButton.target = self
        downloadButton.action = #selector(downloadPressed)
        downloadButton.keyEquivalent = "\r"
        closeButton.target = self
        closeButton.action = #selector(close)
        closeButton.keyEquivalent = "\u{1b}"

        let top = NSStackView(views: [upButton, refreshButton, pathField])
        top.spacing = 8
        let bottom = NSStackView(views: [spinner, status, NSView(), closeButton, downloadButton])
        bottom.spacing = 8
        let root = NSStackView(views: [top, scroll, bottom])
        root.orientation = .vertical
        root.alignment = .leading
        root.spacing = 10
        root.edgeInsets = NSEdgeInsets(top: 14, left: 16, bottom: 14, right: 16)
        root.translatesAutoresizingMaskIntoConstraints = false
        let content = NSView()
        content.addSubview(root)
        sheet.contentView = content
        NSLayoutConstraint.activate([
            root.leadingAnchor.constraint(equalTo: content.leadingAnchor),
            root.trailingAnchor.constraint(equalTo: content.trailingAnchor),
            root.topAnchor.constraint(equalTo: content.topAnchor),
            root.bottomAnchor.constraint(equalTo: content.bottomAnchor),
            top.widthAnchor.constraint(equalTo: root.widthAnchor, constant: -32),
            scroll.widthAnchor.constraint(equalTo: root.widthAnchor, constant: -32),
            bottom.widthAnchor.constraint(equalTo: root.widthAnchor, constant: -32),
            downloadButton.widthAnchor.constraint(greaterThanOrEqualToConstant: 110),
            closeButton.widthAnchor.constraint(greaterThanOrEqualToConstant: 80),
        ])
        scroll.setContentHuggingPriority(.defaultLow, for: .vertical)
        updateControls()
    }

    // MARK: listing

    /// Lists `path` ("" the top level) off the main thread; `select`: the entry to select then.
    private func go(_ path: String, select: String? = nil) {
        seq += 1
        let my = seq
        loading = true
        selectAfter = select
        setStatus("正在读取…", error: false)
        spinner.startAnimation(nil)
        updateControls()
        let vid = viewerId
        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            let text = path.withCString { p in
                uulan_files_list_dir(vid, p, false).map { s in
                    defer { uulan_free_string(s) }
                    return String(cString: s)
                }
            } ?? ""
            let listing = RemoteDirectoryListing.parse(json: text)
            DispatchQueue.main.async { self?.listed(my, path, listing) }
        }
    }

    private func listed(_ my: Int, _ path: String, _ listing: RemoteDirectoryListing?) {
        guard my == seq else { return }
        loading = false
        spinner.stopAnimation(nil)
        if let listing, listing.error == nil {
            dir = listing.dir
            parent = listing.parent
            shown = dir
            entries = listing.entries
            resort()
            let at = selectAfter.flatMap { p in entries.firstIndex { $0.path == p } } ?? 0
            if at < entries.count {
                table.selectRowIndexes(IndexSet(integer: at), byExtendingSelection: false)
                table.scrollRowToVisible(at)
            }
            failed = false
            listedOnce = true
        } else if !listedOnce && !path.isEmpty {
            // The folder of last time is gone (or unreadable now): start from the top.
            return go("")
        } else {
            // The folder shown stays (go elsewhere or try again).
            setStatus(listing?.error ?? "对方电脑没有回应", error: true)
        }
        selectAfter = nil
        pathField.stringValue = dir.isEmpty ? Self.top : dir
        updateControls()
    }

    /// Folders first, then by the table's sort; the top level keeps the host's order.
    private func resort() {
        if !dir.isEmpty, let d = table.sortDescriptors.first, let key = d.key {
            entries.sort { a, b in
                if a.isFolder != b.isFolder { return a.isFolder }
                let o: ComparisonResult
                switch key {
                case "modified": o = (a.modified ?? .distantPast).compare(b.modified ?? .distantPast)
                case "size": o = a.size == b.size ? .orderedSame : (a.size < b.size ? .orderedAscending : .orderedDescending)
                default: o = .orderedSame
                }
                let r = o != .orderedSame ? o : a.name.localizedStandardCompare(b.name)
                return d.ascending ? r == .orderedAscending : r == .orderedDescending
            }
        }
        table.reloadData()
    }

    @objc private func goUp() {
        guard !loading, let p = parent else { return }
        go(p, select: dir)
    }

    @objc private func refresh() {
        let sel = table.selectedRowIndexes.first.flatMap { $0 < entries.count ? entries[$0].path : nil }
        go(dir, select: sel)
    }

    @objc private func doubleClicked() {
        let r = table.clickedRow
        guard r >= 0, r < entries.count else { return }
        open(entries[r])
    }

    private func openSelected() {
        let rows = table.selectedRowIndexes
        guard rows.count == 1, let r = rows.first, r < entries.count, entries[r].isFolder else { return }
        open(entries[r])
    }

    /// A folder opens; a file is downloaded.
    private func open(_ e: RemoteEntry) {
        if e.isFolder { go(e.path) } else { download() }
    }

    // MARK: download

    /// Return (the default button's key): in the path box, go there; with one folder picked, open
    /// it; else download. A click on the button always downloads.
    @objc private func downloadPressed() {
        guard NSApp.currentEvent?.type == .keyDown else { return download() }
        guard firstReturn() else { return }
        if let editor = sheet.firstResponder as? NSText, editor.delegate === pathField {
            return goTyped()
        }
        let rows = table.selectedRowIndexes
        if rows.count == 1, let r = rows.first, r < entries.count, entries[r].isFolder {
            return open(entries[r])
        }
        download()
    }

    private func goTyped() {
        let typed = pathField.stringValue.trimmingCharacters(in: .whitespaces).trimmingCharacters(in: CharacterSet(charactersIn: "\""))
        go(typed == Self.top ? "" : typed)
        sheet.makeFirstResponder(table)
    }

    private func download() {
        guard !loading else { return }
        let picked = table.selectedRowIndexes.compactMap { $0 < entries.count ? entries[$0] : nil }.filter { $0.kind != "drive" }
        guard let first = picked.first,
              let data = try? JSONSerialization.data(withJSONObject: picked.map(\.path))
        else { return }
        let ok = String(decoding: data, as: UTF8.self).withCString { uulan_files_download(viewerId, $0) }
        guard ok else { return setStatus("文件传输连接已断开，请关掉再打开一次", error: true) }
        onDownload?(picked.count == 1 ? "「\(first.name)」" : "「\(first.name)」等 \(picked.count) 项")
        close()
    }

    // MARK: status

    private func setStatus(_ text: String, error: Bool) {
        failed = error
        status.stringValue = text
        status.textColor = error ? .systemRed : .secondaryLabelColor
    }

    private func updateControls() {
        let picked = table.selectedRowIndexes.compactMap { $0 < entries.count ? entries[$0] : nil }
        downloadButton.isEnabled = !loading && !picked.isEmpty && !picked.contains { $0.kind == "drive" }
        upButton.isEnabled = !loading && parent != nil
        guard !loading, !failed else { return }
        if picked.isEmpty {
            setStatus("\(entries.count) 项", error: false)
        } else if picked.allSatisfy({ !$0.isFolder }) {
            let bytes = picked.reduce(UInt64(0)) { $0 + $1.size }
            setStatus("\(entries.count) 项，已选 \(picked.count) 项（\(ByteCountFormatter.string(fromByteCount: Int64(bytes), countStyle: .file))）", error: false)
        } else {
            setStatus("\(entries.count) 项，已选 \(picked.count) 项", error: false)
        }
    }

    // MARK: NSTextFieldDelegate

    func control(_ control: NSControl, textView: NSTextView, doCommandBy sel: Selector) -> Bool {
        guard control === pathField, sel == #selector(NSResponder.insertNewline(_:)) else { return false }
        if firstReturn() { goTyped() }
        return true
    }

    /// False if this Return was already handled.
    private func firstReturn() -> Bool {
        guard let e = NSApp.currentEvent, e.type == .keyDown else { return true }
        if e.timestamp == returnAt { return false }
        returnAt = e.timestamp
        return true
    }

    // MARK: NSTableViewDataSource / Delegate

    func numberOfRows(in tableView: NSTableView) -> Int { entries.count }

    func tableView(_ tableView: NSTableView, sortDescriptorsDidChange oldDescriptors: [NSSortDescriptor]) {
        let keep = Set(table.selectedRowIndexes.compactMap { $0 < entries.count ? entries[$0].path : nil })
        resort()
        table.selectRowIndexes(IndexSet(entries.indices.filter { keep.contains(entries[$0].path) }), byExtendingSelection: false)
    }

    func tableViewSelectionDidChange(_ notification: Notification) {
        if !failed { updateControls() } else {
            failed = false
            updateControls()
        }
    }

    func tableView(_ tableView: NSTableView, viewFor tableColumn: NSTableColumn?, row: Int) -> NSView? {
        guard let col = tableColumn, row < entries.count else { return nil }
        let e = entries[row]
        let id = col.identifier
        let cell = tableView.makeView(withIdentifier: id, owner: self) as? NSTableCellView ?? makeCell(id)
        switch id.rawValue {
        case "name":
            cell.textField?.stringValue = e.name
            cell.imageView?.image = icon(e)
        case "modified":
            cell.textField?.stringValue = e.modified.map { Self.dates.string(from: $0) } ?? ""
        default:
            cell.textField?.stringValue = e.kind == "file" ? ByteCountFormatter.string(fromByteCount: Int64(e.size), countStyle: .file) : ""
        }
        return cell
    }

    private func makeCell(_ id: NSUserInterfaceItemIdentifier) -> NSTableCellView {
        let cell = NSTableCellView()
        cell.identifier = id
        let text = NSTextField(labelWithString: "")
        text.lineBreakMode = .byTruncatingMiddle
        text.translatesAutoresizingMaskIntoConstraints = false
        cell.addSubview(text)
        cell.textField = text
        var c = [text.centerYAnchor.constraint(equalTo: cell.centerYAnchor),
                 text.trailingAnchor.constraint(equalTo: cell.trailingAnchor, constant: -2)]
        if id.rawValue == "name" {
            let image = NSImageView()
            image.translatesAutoresizingMaskIntoConstraints = false
            cell.addSubview(image)
            cell.imageView = image
            c += [image.leadingAnchor.constraint(equalTo: cell.leadingAnchor, constant: 2),
                  image.centerYAnchor.constraint(equalTo: cell.centerYAnchor),
                  image.widthAnchor.constraint(equalToConstant: 16),
                  image.heightAnchor.constraint(equalToConstant: 16),
                  text.leadingAnchor.constraint(equalTo: image.trailingAnchor, constant: 6)]
        } else {
            c.append(text.leadingAnchor.constraint(equalTo: cell.leadingAnchor, constant: 2))
            if id.rawValue == "size" { text.alignment = .right }
            text.textColor = .secondaryLabelColor
        }
        NSLayoutConstraint.activate(c)
        return cell
    }

    /// By kind and extension (nothing is read from the host).
    private func icon(_ e: RemoteEntry) -> NSImage {
        let key = e.kind == "file" ? "." + (e.name as NSString).pathExtension.lowercased() : e.kind
        if let i = icons[key] { return i }
        let i: NSImage
        switch e.kind {
        case "drive": i = NSWorkspace.shared.icon(for: .volume)
        case "file":
            let ext = (e.name as NSString).pathExtension
            i = NSWorkspace.shared.icon(for: ext.isEmpty ? .data : (UTType(filenameExtension: ext) ?? .data))
        default: i = NSWorkspace.shared.icon(for: .folder)
        }
        icons[key] = i
        return i
    }
}
