import AppKit
import QuartzCore
import UulanAppleCore

// Native AppKit in-session chrome for the Mac viewer (UI_SPEC.md):
// - ViewerUIModel: shared in UulanAppleCore (parsed JSON from crates/core/src/session_ui.rs).
// - ViewerMenuBuilder: builds the native NSMenu of 控制中心 and of each category in it.
// - ViewerToolbarController: compact titlebar NSToolbar (.unifiedCompact) for windowed mode.
// - EdgeChromeView: fullscreen floating button at an edge of the screen, opens 控制中心.
// - StatsPanelView: fullscreen statistics, translucent, bottom right, click-through.
// - ToastView: centered click-through translucent status toast.

// MARK: - AppKit Icon Helpers

extension ViewerChromeStyle {
    static func symbolImage(_ name: String, pointSize: CGFloat = 12, weight: NSFont.Weight = .medium) -> NSImage? {
        let cfg = NSImage.SymbolConfiguration(pointSize: pointSize, weight: weight)
        let img = NSImage(systemSymbolName: name, accessibilityDescription: nil)?.withSymbolConfiguration(cfg)
        img?.isTemplate = true
        return img
    }

    static func menuImage(_ icon: String?) -> NSImage? {
        guard let icon, let name = menuSymbol(icon) else { return nil }
        let img = NSImage(systemSymbolName: name, accessibilityDescription: nil)
        if icon == "disconnect" {
            return img?.withSymbolConfiguration(.init(paletteColors: [.systemRed]))
        }
        img?.isTemplate = true
        return img
    }
}

// MARK: - Native NSMenu Builder

enum ViewerMenuBuilder {
    static func build(entries: [ViewerMenuEntry], target: AnyObject, action: Selector, delegate: NSMenuDelegate?, dark: Bool = false) -> NSMenu {
        let menu = NSMenu()
        menu.autoenablesItems = false
        menu.delegate = delegate
        if dark {
            menu.appearance = NSAppearance(named: .darkAqua)
        }
        populate(menu, entries: entries, target: target, action: action)
        return menu
    }

    private static func populate(_ menu: NSMenu, entries: [ViewerMenuEntry], target: AnyObject, action: Selector) {
        for entry in entries {
            switch entry {
            case .separator:
                menu.addItem(.separator())
            case let .header(title):
                menu.addItem(.sectionHeader(title: title))
            case let .sub(label, icon, items):
                let item = NSMenuItem(title: label, action: nil, keyEquivalent: "")
                item.image = ViewerChromeStyle.menuImage(icon)
                let sub = NSMenu(title: label)
                sub.autoenablesItems = false
                populate(sub, entries: items, target: target, action: action)
                item.submenu = sub
                menu.addItem(item)
            case let .item(label, id, checked, enabled, keys, hotkey, icon):
                guard let id else {
                    // Greyed read-only info row.
                    let info = NSMenuItem(title: label, action: nil, keyEquivalent: "")
                    info.isEnabled = false
                    menu.addItem(info)
                    continue
                }
                let item = NSMenuItem(title: label, action: action, keyEquivalent: "")
                item.image = ViewerChromeStyle.menuImage(icon)
                item.target = target
                item.tag = Int(id)
                item.state = checked ? .on : .off
                item.isEnabled = enabled
                if let hk = hotkey, !hk.isEmpty {
                    // Local viewer shortcut: let AppKit draw ⌃⌥⇧X via keyEquivalent without duplicating `keys`.
                    item.keyEquivalent = hk
                    item.keyEquivalentModifierMask = [.control, .option, .shift]
                } else if let k = keys, !k.isEmpty {
                    // Remote key combo: show right-aligned hint text without binding a local keyEquivalent.
                    let para = NSMutableParagraphStyle()
                    para.tabStops = [NSTextTab(textAlignment: .right, location: 220)]
                    let attr = NSMutableAttributedString(
                        string: "\(label)\t",
                        attributes: [
                            .font: NSFont.menuFont(ofSize: 0),
                            .paragraphStyle: para,
                        ]
                    )
                    attr.append(NSAttributedString(
                        string: k,
                        attributes: [
                            .font: NSFont.menuFont(ofSize: 12),
                            .foregroundColor: NSColor.secondaryLabelColor,
                            .paragraphStyle: para,
                        ]
                    ))
                    item.attributedTitle = attr
                }
                if icon == "disconnect" {
                    item.attributedTitle = NSAttributedString(
                        string: label, attributes: [.font: NSFont.menuFont(ofSize: 0), .foregroundColor: NSColor.systemRed])
                }
                menu.addItem(item)
            }
        }
    }
}

// MARK: - Non-focus-stealing Pill Button

/// Compact button used in the titlebar NSToolbar.
final class ChromePillButton: NSButton {
    let toolName: String
    var cmdId: UInt32?
    var menuKind: String?
    var isActiveHighlight = false { didSet { updateAppearance() } }
    private let darkSurface: Bool
    private let dangerHover: Bool
    private var hovered = false { didSet { updateAppearance() } }
    private var trackingAreaRef: NSTrackingArea?

    init(toolName: String, label: String, darkSurface: Bool) {
        self.toolName = toolName
        self.darkSurface = darkSurface
        self.dangerHover = (toolName == "disconnect")
        super.init(frame: .zero)
        isBordered = false
        setButtonType(.momentaryChange)
        imagePosition = .imageLeading
        imageHugsTitle = true
        font = NSFont.systemFont(ofSize: 12, weight: .regular)
        refusesFirstResponder = true
        wantsLayer = true
        layer?.cornerRadius = 5
        title = label
        updateAppearance()
    }

    required init?(coder: NSCoder) { fatalError() }

    override var acceptsFirstResponder: Bool { false }

    override var intrinsicContentSize: NSSize {
        let base = super.intrinsicContentSize
        let padX: CGFloat = title.isEmpty ? 12 : 14
        return NSSize(width: ceil(base.width) + padX, height: darkSurface ? 28 : 24)
    }

    override func updateTrackingAreas() {
        if let t = trackingAreaRef { removeTrackingArea(t) }
        let t = NSTrackingArea(rect: .zero, options: [.mouseEnteredAndExited, .activeInKeyWindow, .inVisibleRect], owner: self, userInfo: nil)
        addTrackingArea(t)
        trackingAreaRef = t
        super.updateTrackingAreas()
    }

    override func mouseEntered(with event: NSEvent) { hovered = true }
    override func mouseExited(with event: NSEvent) { hovered = false }

    func configure(def: ViewerToolDef) {
        cmdId = def.id
        menuKind = ViewerChromeStyle.menuKind(for: def.tool)
        title = def.label
        image = ViewerChromeStyle.symbolImage(ViewerChromeStyle.symbolName(for: def.tool, active: def.active), pointSize: 12)
        isActiveHighlight = ViewerChromeStyle.isHighlightToggle(def.tool) && def.active
        toolTip = def.label
        invalidateIntrinsicContentSize()
        updateAppearance()
    }

    func updateAppearance() {
        let fg: NSColor
        let bg: NSColor
        if darkSurface {
            if dangerHover && hovered {
                fg = .white
                bg = NSColor(red: 0.77, green: 0.17, blue: 0.11, alpha: 0.95)
            } else if isActiveHighlight {
                fg = NSColor(red: 0.38, green: 0.80, blue: 1.0, alpha: 1.0)
                bg = NSColor(red: 0.15, green: 0.25, blue: 0.36, alpha: 0.95)
            } else if hovered {
                fg = NSColor(white: 0.96, alpha: 1.0)
                bg = NSColor(white: 1.0, alpha: 0.14)
            } else {
                fg = NSColor(white: 0.90, alpha: 1.0)
                bg = .clear
            }
        } else {
            if isActiveHighlight {
                fg = .controlAccentColor
                bg = NSColor.controlAccentColor.withAlphaComponent(0.16)
            } else if hovered {
                fg = .labelColor
                bg = NSColor.labelColor.withAlphaComponent(0.08)
            } else {
                fg = .labelColor
                bg = .clear
            }
        }
        contentTintColor = fg
        attributedTitle = NSAttributedString(
            string: title,
            attributes: [
                .font: font ?? NSFont.systemFont(ofSize: 12),
                .foregroundColor: fg,
            ]
        )
        layer?.backgroundColor = bg.cgColor
    }
}

// MARK: - Display Tabs (quick display switch)

/// One display tab: the current one is raised, the others are plain text until hovered.
final class DisplayTabButton: NSButton {
    let cmdId: UInt32
    var isCurrent = false { didSet { updateAppearance() } }
    private let darkSurface: Bool
    private var hovered = false { didSet { updateAppearance() } }
    private var trackingAreaRef: NSTrackingArea?

    init(tab: ViewerDisplayTab, label: String, darkSurface: Bool) {
        self.cmdId = tab.id
        self.darkSurface = darkSurface
        super.init(frame: .zero)
        isBordered = false
        setButtonType(.momentaryChange)
        refusesFirstResponder = true
        font = NSFont.systemFont(ofSize: 12, weight: .regular)
        wantsLayer = true
        layer?.cornerRadius = 6
        title = label
        toolTip = tab.tip
        isCurrent = tab.current
        updateAppearance()
    }

    required init?(coder: NSCoder) { fatalError() }

    override var acceptsFirstResponder: Bool { false }

    override var intrinsicContentSize: NSSize {
        let base = super.intrinsicContentSize
        return NSSize(width: ceil(base.width) + 18, height: darkSurface ? 26 : 22)
    }

    override func updateTrackingAreas() {
        if let t = trackingAreaRef { removeTrackingArea(t) }
        let t = NSTrackingArea(rect: .zero, options: [.mouseEnteredAndExited, .activeInKeyWindow, .inVisibleRect], owner: self, userInfo: nil)
        addTrackingArea(t)
        trackingAreaRef = t
        super.updateTrackingAreas()
    }

    override func mouseEntered(with event: NSEvent) { hovered = true }
    override func mouseExited(with event: NSEvent) { hovered = false }

    override func viewDidChangeEffectiveAppearance() {
        super.viewDidChangeEffectiveAppearance()
        updateAppearance()
    }

    func updateAppearance() {
        let dark = darkSurface || effectiveAppearance.bestMatch(from: [.aqua, .darkAqua]) == .darkAqua
        let lit = isCurrent || hovered
        let fg: NSColor = darkSurface ? NSColor(white: lit ? 0.97 : 0.72, alpha: 1) : (lit ? .labelColor : .secondaryLabelColor)
        var bg = NSColor.clear
        var border = NSColor.clear
        if isCurrent {
            bg = dark ? NSColor(white: 1, alpha: darkSurface ? 0.16 : 0.13) : .white
            border = darkSurface ? .clear : (dark ? NSColor(white: 1, alpha: 0.10) : NSColor(white: 0, alpha: 0.13))
        } else if hovered {
            bg = dark ? NSColor(white: 1, alpha: 0.08) : NSColor(white: 0, alpha: 0.06)
        }
        attributedTitle = NSAttributedString(
            string: title,
            attributes: [.font: NSFont.systemFont(ofSize: 12, weight: isCurrent ? .medium : .regular), .foregroundColor: fg])
        layer?.backgroundColor = bg.cgColor
        layer?.borderColor = border.cgColor
        layer?.borderWidth = border == .clear ? 0 : 0.5
    }
}

/// The row of display tabs; empty (and hidden) when the host has one display.
final class DisplayTabsView: NSStackView {
    var onSelect: ((UInt32) -> Void)?
    private let darkSurface: Bool
    private var shown: [ViewerDisplayTab] = []
    private var useShort = false

    init(darkSurface: Bool) {
        self.darkSurface = darkSurface
        super.init(frame: .zero)
        orientation = .horizontal
        alignment = .centerY
        spacing = 3
        setHuggingPriority(.defaultHigh, for: .horizontal)
        isHidden = true
    }

    required init?(coder: NSCoder) { fatalError() }

    func update(_ tabs: [ViewerDisplayTab], short: Bool) {
        guard tabs != shown || short != useShort else { return }
        shown = tabs
        useShort = short
        for v in arrangedSubviews {
            removeArrangedSubview(v)
            v.removeFromSuperview()
        }
        for t in tabs {
            let b = DisplayTabButton(tab: t, label: short ? t.short : t.label, darkSurface: darkSurface)
            b.target = self
            b.action = #selector(clicked(_:))
            addArrangedSubview(b)
        }
        isHidden = tabs.isEmpty
        invalidateIntrinsicContentSize()
    }

    @objc private func clicked(_ sender: DisplayTabButton) {
        if !sender.isCurrent { onSelect?(sender.cmdId) }
    }
}

// MARK: - Windowed Titlebar NSToolbar (.unifiedCompact)

final class ViewerToolbarController: NSObject, NSToolbarDelegate {
    private static let toolbarId = NSToolbar.Identifier("uulan.viewer.toolbar")
    private static let statsItemId = NSToolbarItem.Identifier("uulan.viewer.stats")
    private static let displaysItemId = NSToolbarItem.Identifier("uulan.viewer.displays")
    private static let defaultTools = ["quality", "security", "devices", "tools", "audio", "fullscreen", "center"]

    let toolbar: NSToolbar
    private let statsField: NSTextField
    private var buttons: [String: ChromePillButton] = [:]
    private var toolOrder: [String] = ViewerToolbarController.defaultTools
    /// Display tabs, after the title and before the status text.
    private let displayTabs = DisplayTabsView(darkSurface: false)
    private var hasDisplays = false

    var onCommand: ((UInt32) -> Void)?
    var onMenu: ((String, NSView) -> Void)?

    override init() {
        toolbar = NSToolbar(identifier: Self.toolbarId)
        statsField = NSTextField(labelWithString: "")
        super.init()
        statsField.font = NSFont.monospacedDigitSystemFont(ofSize: 11.5, weight: .regular)
        statsField.textColor = .secondaryLabelColor
        statsField.lineBreakMode = .byTruncatingTail
        statsField.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        statsField.setContentHuggingPriority(.defaultLow, for: .horizontal)

        displayTabs.onSelect = { [weak self] id in self?.onCommand?(id) }

        toolbar.delegate = self
        toolbar.displayMode = .iconOnly
        toolbar.allowsUserCustomization = false
        toolbar.autosavesConfiguration = false
        toolbar.showsBaselineSeparator = false

        // Pre-populate default toolbar buttons so the titlebar looks populated immediately.
        let placeholders: [(String, String)] = [
            ("quality", "画质"), ("security", "安全"), ("devices", "外设"), ("tools", "工具"),
            ("audio", "声音"), ("fullscreen", "全屏"), ("center", "控制中心"),
        ]
        for (name, label) in placeholders {
            let b = makeButton(name: name, label: label)
            b.configure(def: ViewerToolDef(tool: name, label: label, active: false, id: nil))
            buttons[name] = b
        }
    }

    private func makeButton(name: String, label: String) -> ChromePillButton {
        let b = ChromePillButton(toolName: name, label: label, darkSurface: false)
        b.target = self
        b.action = #selector(buttonClicked(_:))
        return b
    }

    @objc private func buttonClicked(_ sender: ChromePillButton) {
        if let kind = sender.menuKind {
            onMenu?(kind, sender)
        } else if let id = sender.cmdId {
            onCommand?(id)
        }
    }

    func update(model: ViewerUIModel) {
        displayTabs.update(model.displays, short: model.displays.count > 3)
        let withDisplays = !model.displays.isEmpty
        if withDisplays != hasDisplays {
            hasDisplays = withDisplays
            rebuildItems()
        }
        guard !model.toolbar.isEmpty else { return }
        let newOrder = model.toolbar.map { $0.tool }
        for def in model.toolbar {
            let btn = buttons[def.tool] ?? {
                let b = makeButton(name: def.tool, label: def.label)
                buttons[def.tool] = b
                return b
            }()
            btn.configure(def: def)
            btn.sizeToFit()
        }
        if newOrder != toolOrder {
            toolOrder = newOrder
            rebuildItems()
        }
    }

    func updateStats(_ text: String, showStats: Bool, gameMode: Bool) {
        var out = ""
        if gameMode { out += "游戏模式" }
        if showStats && !text.isEmpty {
            if !out.isEmpty { out += " · " }
            out += text
        }
        statsField.stringValue = out
        statsField.isHidden = out.isEmpty
    }

    func buttonView(for tool: String) -> NSView? {
        buttons[tool]
    }

    private func rebuildItems() {
        while !toolbar.items.isEmpty {
            toolbar.removeItem(at: 0)
        }
        for (idx, id) in toolbarDefaultItemIdentifiers(toolbar).enumerated() {
            toolbar.insertItem(withItemIdentifier: id, at: idx)
        }
    }

    private static func itemId(for tool: String) -> NSToolbarItem.Identifier {
        NSToolbarItem.Identifier("uulan.viewer.tool.\(tool)")
    }

    func toolbarAllowedItemIdentifiers(_ toolbar: NSToolbar) -> [NSToolbarItem.Identifier] {
        toolbarDefaultItemIdentifiers(toolbar)
    }

    func toolbarDefaultItemIdentifiers(_ toolbar: NSToolbar) -> [NSToolbarItem.Identifier] {
        var ids: [NSToolbarItem.Identifier] = hasDisplays ? [Self.displaysItemId] : []
        ids += [Self.statsItemId, .flexibleSpace]
        ids.append(contentsOf: toolOrder.map(Self.itemId(for:)))
        return ids
    }

    func toolbar(_ toolbar: NSToolbar, itemForItemIdentifier itemIdentifier: NSToolbarItem.Identifier, willBeInsertedIntoToolbar flag: Bool) -> NSToolbarItem? {
        if itemIdentifier == Self.displaysItemId {
            let item = NSToolbarItem(itemIdentifier: itemIdentifier)
            item.view = displayTabs
            item.isNavigational = true
            item.label = "显示屏"
            return item
        }
        if itemIdentifier == Self.statsItemId {
            let item = NSToolbarItem(itemIdentifier: itemIdentifier)
            item.view = statsField
            item.isNavigational = true
            // A narrow window: the statistics make room first, the way to everything else stays.
            item.visibilityPriority = .low
            return item
        }
        let prefix = "uulan.viewer.tool."
        guard itemIdentifier.rawValue.hasPrefix(prefix) else { return nil }
        let name = String(itemIdentifier.rawValue.dropFirst(prefix.count))
        guard let btn = buttons[name] else { return nil }
        let item = NSToolbarItem(itemIdentifier: itemIdentifier)
        item.view = btn
        item.label = btn.title
        item.toolTip = btn.title
        if name == "center" || name == "fullscreen" { item.visibilityPriority = .high }
        return item
    }
}

// MARK: - Fullscreen Floating Button

/// In-window subview hosted inside ViewerView so clicking it never steals keyboard focus.
/// Fullscreen: a small button at an edge of the screen that opens 控制中心 (UI_SPEC 全屏). Left alone
/// it slides behind the edge but for a lip with a grip; it can be dragged to any edge. White with a
/// soft shadow whatever the system's theme: found on any picture. (Windows: fab.rs.)
final class EdgeChromeView: NSView {
    /// With the room around the button, for its shadow and the gap to the edge.
    static let size = ViewerEdge.body + 2 * ViewerEdge.margin
    private static let accent = NSColor(red: 0.0, green: 0.40, blue: 0.75, alpha: 1.0)
    private static let slideTime: TimeInterval = 0.16
    /// Shown in full this long when it comes up, and after the pointer has left it.
    private static let firstShown: TimeInterval = 4
    private static let afterLeave: TimeInterval = 0.9

    private(set) var edge = ViewerEdge.top
    private var edgePos: CGFloat = 0.5
    private var out = true
    private var tuckTimer: Timer?
    private var menuOpen = false { didSet { updateLook() } }
    private var hovered = false { didSet { updateLook() } }
    private var pressed = false { didSet { updateLook() } }
    private var trackingAreaRef: NSTrackingArea?

    private let body = NSView()
    private let icon = NSImageView()
    private let grip = NSView()
    private var pressAt = NSPoint.zero
    private var pressOrigin = NSPoint.zero
    private var dragging = false

    var onMenu: ((String, NSView) -> Void)?
    /// Dropped at an edge, and where along it.
    var onMoved: ((ViewerEdge, CGFloat) -> Void)?

    override init(frame frameRect: NSRect) {
        super.init(frame: NSRect(x: 0, y: 0, width: Self.size, height: Self.size))
        wantsLayer = true
        body.frame = bounds.insetBy(dx: ViewerEdge.margin, dy: ViewerEdge.margin)
        body.wantsLayer = true
        if let l = body.layer {
            l.cornerRadius = 11
            l.cornerCurve = .continuous
            l.borderWidth = 0.5
            l.borderColor = NSColor(white: 0, alpha: 0.22).cgColor
            l.shadowColor = NSColor.black.cgColor
            l.shadowOpacity = 0.34
            l.shadowRadius = 3.5
            l.shadowOffset = CGSize(width: 0, height: -1)
            l.shadowPath = CGPath(roundedRect: body.bounds, cornerWidth: 11, cornerHeight: 11, transform: nil)
        }
        addSubview(body)
        icon.image = ViewerChromeStyle.symbolImage(ViewerChromeStyle.symbolName(for: "center", active: false), pointSize: 15, weight: .medium)
        icon.imageScaling = .scaleNone
        icon.frame = body.bounds
        body.addSubview(icon)
        grip.wantsLayer = true
        grip.layer?.cornerRadius = 1.25
        grip.layer?.backgroundColor = NSColor(red: 0.59, green: 0.60, blue: 0.63, alpha: 1).cgColor
        grip.alphaValue = 0
        body.addSubview(grip)
        toolTip = "控制中心（⌃⌥⇧O），可以拖到屏幕的任意一边"
        updateLook()
    }

    required init?(coder: NSCoder) { fatalError() }

    deinit { tuckTimer?.invalidate() }

    override var acceptsFirstResponder: Bool { false }

    override func resetCursorRects() {
        addCursorRect(bounds, cursor: .arrow)
    }

    private func updateLook() {
        let bg: CGFloat = pressed ? 0.90 : hovered && !menuOpen ? 0.957 : 1
        body.layer?.backgroundColor = NSColor(white: bg, alpha: 0.97).cgColor
        icon.contentTintColor = menuOpen ? Self.accent : NSColor(white: 0.13, alpha: 1)
    }

    /// Tucked away it is a clean lip with a grip in its middle, not half an icon.
    private func showOut(_ out: Bool, animated: Bool) {
        let b = body.bounds, off = ViewerEdge.lip / 2 - 1.25
        switch edge {
        case .top: grip.frame = NSRect(x: b.midX - 7, y: off, width: 14, height: 2.5)
        case .bottom: grip.frame = NSRect(x: b.midX - 7, y: b.maxY - off - 2.5, width: 14, height: 2.5)
        case .left: grip.frame = NSRect(x: b.maxX - off - 2.5, y: b.midY - 7, width: 2.5, height: 14)
        case .right: grip.frame = NSRect(x: off, y: b.midY - 7, width: 2.5, height: 14)
        }
        (animated ? icon.animator() : icon).alphaValue = out ? 1 : 0
        (animated ? grip.animator() : grip).alphaValue = out ? 0 : 1
    }

    /// To its place at the edge.
    private func glide() {
        guard let at = restingOrigin else { return }
        NSAnimationContext.runAnimationGroup { ctx in
            ctx.duration = Self.slideTime
            ctx.timingFunction = CAMediaTimingFunction(name: .easeInEaseOut)
            animator().setFrameOrigin(at)
            showOut(out, animated: true)
        }
    }

    /// `p` (in the superview) is on the button, or in the gap between it and its edge: a pointer
    /// pushed against the edge is on it.
    func covers(_ p: NSPoint) -> Bool {
        guard !isHidden else { return false }
        var r = frame.insetBy(dx: ViewerEdge.margin, dy: ViewerEdge.margin)
        switch edge {
        case .top: r.size.height += ViewerEdge.margin
        case .bottom: r.origin.y -= ViewerEdge.margin; r.size.height += ViewerEdge.margin
        case .left: r.origin.x -= ViewerEdge.margin; r.size.width += ViewerEdge.margin
        case .right: r.size.width += ViewerEdge.margin
        }
        return r.contains(p)
    }

    func update(edge: ViewerEdge, pos: CGFloat) {
        guard edge != self.edge || pos != edgePos else { return }
        self.edge = edge
        edgePos = pos
        layoutInSuperview()
    }

    /// Fullscreen begins or ends (or the button is switched on or off).
    func setShown(_ shown: Bool) {
        guard shown == isHidden else { return }
        isHidden = !shown
        tuckTimer?.invalidate()
        hovered = false
        if shown {
            // All of it for a moment, so that one sees where it is.
            out = true
            layoutInSuperview()
            tuckIn(after: Self.firstShown)
        }
    }

    /// The menu opened from this button is up (drawn lit) or closed.
    func setMenuOpen(_ open: Bool) {
        menuOpen = open
        if open {
            hovered = false
            out = true
            layoutInSuperview()
        } else {
            tuckIn(after: Self.afterLeave)
        }
    }

    private func tuckIn(after seconds: TimeInterval) {
        tuckTimer?.invalidate()
        tuckTimer = Timer.scheduledTimer(withTimeInterval: seconds, repeats: false) { [weak self] _ in
            guard let self, !self.isHidden else { return }
            if self.menuOpen || self.pressed || self.dragging || self.pointerInside {
                self.tuckIn(after: Self.afterLeave)
            } else {
                self.hovered = false
                self.slide(out: false)
            }
        }
    }

    private var pointerInside: Bool {
        guard let window, window.isKeyWindow else { return false }
        return bounds.contains(convert(window.mouseLocationOutsideOfEventStream, from: nil))
    }

    private func slide(out: Bool) {
        guard out != self.out else { return }
        self.out = out
        glide()
    }

    private var restingOrigin: NSPoint? {
        guard let area = superview?.bounds.size, area.width > 0, area.height > 0 else { return nil }
        return edge.origin(pos: edgePos, size: Self.size, out: out ? 1 : 0, in: area)
    }

    func layoutInSuperview() {
        guard !dragging, let at = restingOrigin else { return }
        setFrameOrigin(at)
        showOut(out, animated: false)
        window?.invalidateCursorRects(for: self)
    }

    /// One control: the icon doesn't take the click.
    override func hitTest(_ point: NSPoint) -> NSView? {
        covers(point) ? self : nil
    }

    override func updateTrackingAreas() {
        if let t = trackingAreaRef { removeTrackingArea(t) }
        let t = NSTrackingArea(rect: .zero, options: [.mouseEnteredAndExited, .activeInKeyWindow, .inVisibleRect], owner: self, userInfo: nil)
        addTrackingArea(t)
        trackingAreaRef = t
        super.updateTrackingAreas()
    }

    override func mouseEntered(with event: NSEvent) {
        hovered = true
        slide(out: true)
        tuckIn(after: Self.afterLeave)
    }

    override func mouseExited(with event: NSEvent) {
        hovered = false
        tuckIn(after: Self.afterLeave)
    }

    // Absorb all mouse/scroll events over the button so nothing bubbles up to ViewerView -> remote host.
    override func mouseMoved(with event: NSEvent) {}
    override func rightMouseDown(with event: NSEvent) {}
    override func rightMouseUp(with event: NSEvent) {}
    override func rightMouseDragged(with event: NSEvent) {}
    override func otherMouseDown(with event: NSEvent) {}
    override func otherMouseUp(with event: NSEvent) {}
    override func otherMouseDragged(with event: NSEvent) {}
    override func scrollWheel(with event: NSEvent) {}

    override func mouseDown(with event: NSEvent) {
        pressAt = event.locationInWindow
        pressOrigin = frame.origin
        dragging = false
        pressed = true
    }

    override func mouseDragged(with event: NSEvent) {
        guard let area = superview?.bounds.size else { return }
        let dx = event.locationInWindow.x - pressAt.x, dy = event.locationInWindow.y - pressAt.y
        if !dragging {
            guard max(abs(dx), abs(dy)) > 4 else { return }
            dragging = true
            pressed = false
            out = true
            showOut(true, animated: false)
        }
        setFrameOrigin(NSPoint(
            x: min(max(0, pressOrigin.x + dx), area.width - Self.size),
            y: min(max(0, pressOrigin.y + dy), area.height - Self.size)))
    }

    override func mouseUp(with event: NSEvent) {
        let wasPressed = pressed
        pressed = false
        if dragging, let area = superview?.bounds.size {
            dragging = false
            (edge, edgePos) = ViewerEdge.dock(NSPoint(x: frame.midX, y: frame.midY), in: area)
            glide()
            tuckIn(after: Self.afterLeave)
            onMoved?(edge, edgePos)
            return
        }
        if wasPressed && bounds.contains(convert(event.locationInWindow, from: nil)) {
            onMenu?("full", self)
        }
    }
}

// MARK: - Fullscreen Statistics Panel

/// Bottom right of the picture, translucent; clicks go through it to the remote computer.
final class StatsPanelView: NSView {
    private static let pad = NSSize(width: 14, height: 10)
    private static let line: CGFloat = 19
    private static let columnGap: CGFloat = 16
    /// Above the host's taskbar, or its Dock's lower half.
    private static let margin = NSSize(width: 16, height: 64)
    private static let font = NSFont.monospacedDigitSystemFont(ofSize: 12, weight: .regular)
    private static let nameLook: [NSAttributedString.Key: Any] = [.font: font, .foregroundColor: NSColor(white: 1, alpha: 0.66)]
    private static let valueLook: [NSAttributedString.Key: Any] = [.font: font, .foregroundColor: NSColor.white]

    private var rows: [(String, String)] = []
    private var width: CGFloat = 0

    override init(frame frameRect: NSRect) {
        super.init(frame: frameRect)
        wantsLayer = true
        layer?.backgroundColor = NSColor(white: 0.09, alpha: 0.72).cgColor
        layer?.cornerRadius = 12
        isHidden = true
    }

    required init?(coder: NSCoder) { fatalError() }

    override var isFlipped: Bool { true }
    override func hitTest(_ point: NSPoint) -> NSView? { nil }

    func update(_ rows: [(String, String)], shown: Bool) {
        isHidden = !shown || rows.isEmpty
        guard !isHidden else { return }
        self.rows = rows
        func widest(_ texts: [String], _ look: [NSAttributedString.Key: Any]) -> CGFloat {
            texts.map { ceil(($0 as NSString).size(withAttributes: look).width) }.max() ?? 0
        }
        // It only grows: a digit more or less doesn't make it jump about.
        width = max(width, widest(rows.map(\.0), Self.nameLook) + widest(rows.map(\.1), Self.valueLook) + Self.columnGap + 2 * Self.pad.width)
        layoutInSuperview()
        needsDisplay = true
    }

    func layoutInSuperview() {
        guard !isHidden, let area = superview?.bounds else { return }
        let h = CGFloat(rows.count) * Self.line + 2 * Self.pad.height
        frame = NSRect(x: area.width - width - Self.margin.width, y: Self.margin.height, width: width, height: h)
    }

    override func draw(_ dirtyRect: NSRect) {
        for (k, row) in rows.enumerated() {
            let value = row.1 as NSString
            let size = value.size(withAttributes: Self.valueLook)
            let y = Self.pad.height + CGFloat(k) * Self.line + ((Self.line - size.height) / 2).rounded()
            (row.0 as NSString).draw(at: NSPoint(x: Self.pad.width, y: y), withAttributes: Self.nameLook)
            value.draw(at: NSPoint(x: bounds.width - Self.pad.width - ceil(size.width), y: y), withAttributes: Self.valueLook)
        }
    }
}

// MARK: - Centered Click-Through Toast

final class ToastView: NSView {
    private let label = NSTextField(labelWithString: "")
    private var hideTimer: Timer?

    override init(frame frameRect: NSRect) {
        super.init(frame: frameRect)
        wantsLayer = true
        layer?.backgroundColor = NSColor(white: 0.08, alpha: 0.86).cgColor
        layer?.borderColor = NSColor(white: 1.0, alpha: 0.14).cgColor
        layer?.borderWidth = 0.5
        layer?.cornerRadius = 8
        isHidden = true
        alphaValue = 0

        label.font = NSFont.systemFont(ofSize: 13, weight: .medium)
        label.textColor = .white
        label.alignment = .center
        label.lineBreakMode = .byTruncatingTail
        addSubview(label)
    }

    required init?(coder: NSCoder) { fatalError() }

    override func hitTest(_ point: NSPoint) -> NSView? { nil }

    func show(_ text: String, duration: TimeInterval? = nil) {
        hideTimer?.invalidate()
        hideTimer = nil
        if text.isEmpty {
            isHidden = true
            alphaValue = 0
            return
        }
        label.stringValue = text
        layoutInSuperview()
        isHidden = false
        NSAnimationContext.runAnimationGroup { ctx in
            ctx.duration = 0.12
            animator().alphaValue = 1.0
        }
        let secs = duration ?? (text.hasSuffix("…") ? 8.0 : 2.2)
        hideTimer = Timer.scheduledTimer(withTimeInterval: secs, repeats: false) { [weak self] _ in
            guard let self else { return }
            NSAnimationContext.runAnimationGroup({ ctx in
                ctx.duration = 0.25
                self.animator().alphaValue = 0.0
            }, completionHandler: { [weak self] in
                guard let self, self.alphaValue <= 0.01 else { return }
                self.isHidden = true
            })
        }
    }

    func layoutInSuperview() {
        guard let parent = superview else { return }
        label.sizeToFit()
        let maxW = max(120, parent.bounds.width - 40)
        let w = min(maxW, ceil(label.frame.width) + 28)
        let h = ceil(label.frame.height) + 14
        let x = ((parent.bounds.width - w) / 2).rounded()
        // Below the fullscreen floating button so it never collides.
        let y = max(16, (parent.bounds.height - h - 56).rounded())
        frame = NSRect(x: x, y: y, width: w, height: h)
        label.frame = NSRect(x: 14, y: 7, width: w - 28, height: h - 14)
    }

    deinit {
        hideTimer?.invalidate()
    }
}

// MARK: - Transfer Bar

/// The file batches under way (UI_SPEC 文件互传): a dark panel at the bottom of the video, one row
/// per direction with its title and a 取消 button, a progress bar (indeterminate while the files
/// are listed) and the size / speed / time left. The rows come from Rust (files::Transfers).
/// It takes the mouse over itself only; nothing on it reaches the remote computer.
final class TransferBarView: NSView {
    typealias Row = TransferRowModel

    private static let maxWidth: CGFloat = 460
    private static let minWidth: CGFloat = 240
    private static let padX: CGFloat = 14
    private static let padY: CGFloat = 10
    fileprivate static let rowH: CGFloat = 54
    private static let rowGap: CGFloat = 8
    private static let bottomGap: CGFloat = 18

    /// The 取消 button of a row was pressed ("send" / "recv").
    var onCancel: ((String) -> Void)?
    private var rows: [TransferRowView] = []

    override init(frame frameRect: NSRect) {
        super.init(frame: frameRect)
        wantsLayer = true
        appearance = NSAppearance(named: .darkAqua)
        layer?.backgroundColor = NSColor(white: 0.08, alpha: 0.9).cgColor
        layer?.borderColor = NSColor(white: 1.0, alpha: 0.16).cgColor
        layer?.borderWidth = 0.5
        layer?.cornerRadius = 12
        isHidden = true
    }

    required init?(coder: NSCoder) { fatalError() }

    func update(_ new: [Row]) {
        while rows.count < new.count {
            let v = TransferRowView()
            v.onCancel = { [weak self] dir in self?.onCancel?(dir) }
            addSubview(v)
            rows.append(v)
        }
        while rows.count > new.count {
            rows.removeLast().removeFromSuperview()
        }
        for (v, r) in zip(rows, new) { v.set(r) }
        isHidden = new.isEmpty
        layoutInSuperview()
    }

    /// Whether `p` (in the superview's coordinates) is on the bar.
    func covers(_ p: NSPoint) -> Bool { !isHidden && frame.contains(p) }

    func layoutInSuperview() {
        guard let parent = superview, !rows.isEmpty else { return }
        let n = CGFloat(rows.count)
        let w = max(Self.minWidth, min(Self.maxWidth, parent.bounds.width - 32))
        let h = Self.padY * 2 + n * Self.rowH + (n - 1) * Self.rowGap
        frame = NSRect(x: ((parent.bounds.width - w) / 2).rounded(), y: Self.bottomGap, width: w, height: h)
        for (k, v) in rows.enumerated() {
            let top = h - Self.padY - CGFloat(k) * (Self.rowH + Self.rowGap)
            v.frame = NSRect(x: Self.padX, y: top - Self.rowH, width: w - 2 * Self.padX, height: Self.rowH)
        }
    }

    override var acceptsFirstResponder: Bool { false }
    override func resetCursorRects() { addCursorRect(bounds, cursor: .arrow) }

    // Absorb the mouse over the bar so nothing bubbles up to ViewerView -> remote computer.
    override func mouseDown(with event: NSEvent) {}
    override func mouseUp(with event: NSEvent) {}
    override func mouseDragged(with event: NSEvent) {}
    override func mouseMoved(with event: NSEvent) {}
    override func rightMouseDown(with event: NSEvent) {}
    override func rightMouseUp(with event: NSEvent) {}
    override func rightMouseDragged(with event: NSEvent) {}
    override func otherMouseDown(with event: NSEvent) {}
    override func otherMouseUp(with event: NSEvent) {}
    override func otherMouseDragged(with event: NSEvent) {}
    override func scrollWheel(with event: NSEvent) {}
}

private final class TransferRowView: NSView {
    private let title = NSTextField(labelWithString: "")
    private let detail = NSTextField(labelWithString: "")
    private let bar = NSProgressIndicator()
    private let button = NSButton(title: "取消", target: nil, action: nil)
    private var dir = "send"
    var onCancel: ((String) -> Void)?

    init() {
        super.init(frame: .zero)
        title.font = NSFont.systemFont(ofSize: 13, weight: .medium)
        title.textColor = .white
        title.lineBreakMode = .byTruncatingMiddle
        detail.font = NSFont.monospacedDigitSystemFont(ofSize: 11, weight: .regular)
        detail.textColor = NSColor(white: 1.0, alpha: 0.62)
        detail.lineBreakMode = .byTruncatingTail
        bar.style = .bar
        bar.controlSize = .small
        bar.minValue = 0
        bar.maxValue = 1
        bar.isIndeterminate = false
        button.bezelStyle = .rounded
        button.controlSize = .small
        // Keys stay with the session view.
        button.refusesFirstResponder = true
        button.target = self
        button.action = #selector(cancelPressed)
        for v in [title, detail, bar, button] as [NSView] { addSubview(v) }
    }

    required init?(coder: NSCoder) { fatalError() }

    func set(_ r: TransferBarView.Row) {
        dir = r.dir
        title.stringValue = r.title
        detail.stringValue = r.detail
        if let f = r.fraction {
            if bar.isIndeterminate {
                bar.stopAnimation(nil)
                bar.isIndeterminate = false
            }
            bar.doubleValue = max(0, min(1, f))
        } else if !bar.isIndeterminate {
            bar.isIndeterminate = true
            bar.startAnimation(nil)
        }
        button.isEnabled = !r.cancelling
        needsLayout = true
    }

    override func layout() {
        super.layout()
        let w = bounds.width, h = bounds.height
        button.sizeToFit()
        let bw = max(56, button.frame.width)
        button.frame = NSRect(x: w - bw, y: h - 24, width: bw, height: 24)
        title.frame = NSRect(x: 0, y: h - 21, width: max(0, w - bw - 10), height: 18)
        bar.frame = NSRect(x: 0, y: 17, width: w, height: 12)
        detail.frame = NSRect(x: 0, y: 0, width: w, height: 16)
    }

    @objc private func cancelPressed() {
        button.isEnabled = false
        onCancel?(dir)
    }
}
