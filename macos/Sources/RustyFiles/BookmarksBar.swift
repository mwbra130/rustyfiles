import AppKit

/// The bookmarks bar under the address bar (Windows' bookmarks_bar.rs): a button per bookmark,
/// a folder of bookmarks opens as a menu, folders dropped on it become bookmarks, and its
/// right-click menu opens, renames, moves and removes them, adds the current folder, and
/// imports or exports the bar as a browser's bookmark file. Settings › Appearance turns it on.
@MainActor
final class BookmarksBar: FlippedView {
    static let height: CGFloat = 30

    /// Opens a path: in this tab, or (`newTab`) in a new one.
    var onOpen: ((URL, _ newTab: Bool) -> Void)?
    /// The folder shown, for "Add this folder".
    var current: (() -> URL?)?

    private var rects: [NSRect] = []
    private var icons: [String] = []
    private var hovered: Int?
    private var dropHighlight = false

    override init(frame: NSRect) {
        super.init(frame: frame)
        registerForDraggedTypes([.fileURL])
        NotificationCenter.default.addObserver(self, selector: #selector(changed), name: .rfBookmarksChanged, object: nil)
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) { fatalError() }

    @objc private func changed() {
        needsLayout = true
        needsDisplay = true
    }

    override var mouseDownCanMoveWindow: Bool { false }

    override func updateTrackingAreas() {
        super.updateTrackingAreas()
        // only our own: a toolTip is a tracking area of the view too (owned by AppKit's
        // NSToolTipManager), and removing it left the empty bar without its "Drop folders
        // here" tooltip
        trackingAreas.filter { $0.owner === self }.forEach(removeTrackingArea)
        addTrackingArea(NSTrackingArea(rect: .zero, options: [.mouseMoved, .mouseEnteredAndExited, .activeInKeyWindow, .inVisibleRect], owner: self))
    }

    private static let font = Metrics.textXs

    /// Returns the bookmark's chosen icon when set, otherwise the default for its kind (issue 4065).
    static func resolvedIcon(for b: Bookmark) -> String {
        if let custom = b.customIcon, !custom.isEmpty { return custom }
        switch b {
        case .folder: return "folder-open"
        case .link(_, let t, _):
            if let u = Bookmark.localPath(t) {
                return (try? u.resourceValues(forKeys: [.isDirectoryKey]).isDirectory) == true ? "folder" : "file"
            }
            return "globe"
        }
    }

    private func icon(_ b: Bookmark) -> String { Self.resolvedIcon(for: b) }

    override func layout() {
        super.layout()
        var x: CGFloat = 8
        // What each bookmark is gets asked once here. Drawing then reads the answer
        // instead of asking the disk on every hover frame.
        icons = Bookmarks.items.map { Self.resolvedIcon(for: $0) }
        rects = Bookmarks.items.map { b in
            let w = min(ceil((b.name as NSString).size(withAttributes: [.font: Self.font]).width), 180) + 16 + 6 + 16
            defer { x += w + 2 }
            return NSRect(x: x, y: 3, width: w, height: bounds.height - 6)
        }
        toolTip = Bookmarks.items.isEmpty ? String(localized: "Drop folders here to bookmark them") : nil
    }

    override func draw(_ dirtyRect: NSRect) {
        let p = Palette.of(self)
        if dropHighlight {
            p.hover.setFill()
            NSBezierPath(roundedRect: bounds.insetBy(dx: 4, dy: 2), xRadius: Metrics.radius, yRadius: Metrics.radius).fill()
        }
        let items = Bookmarks.items
        if items.isEmpty {
            let attrs: [NSAttributedString.Key: Any] = [.font: Self.font, .foregroundColor: p.textSecondary]
            let t = String(localized: "Drop folders here to bookmark them") as NSString
            t.draw(at: NSPoint(x: 12, y: (bounds.height - t.size(withAttributes: attrs).height) / 2), withAttributes: attrs)
            return
        }
        let style = NSMutableParagraphStyle()
        style.lineBreakMode = .byTruncatingTail
        for (i, b) in items.enumerated() where rects.indices.contains(i) {
            let r = rects[i]
            if r.minX >= bounds.width { break }
            if hovered == i {
                p.hover.setFill()
                NSBezierPath(roundedRect: r, xRadius: Metrics.radius, yRadius: Metrics.radius).fill()
            }
            Draw.icon(icons.indices.contains(i) ? icons[i] : icon(b), in: NSRect(x: r.minX + 8, y: r.minY, width: 16, height: r.height), size: 14, color: p.textSecondary)
            let attrs: [NSAttributedString.Key: Any] = [.font: Self.font, .foregroundColor: p.text, .paragraphStyle: style]
            let h = (b.name as NSString).size(withAttributes: attrs).height
            (b.name as NSString).draw(in: NSRect(x: r.minX + 8 + 16 + 6, y: r.midY - h / 2, width: r.width - 8 - 16 - 6 - 8, height: h), withAttributes: attrs)
        }
    }

    private func index(at event: NSEvent) -> Int? {
        let pt = convert(event.locationInWindow, from: nil)
        return rects.firstIndex { $0.contains(pt) }
    }

    override func mouseMoved(with event: NSEvent) {
        let i = index(at: event)
        if i != hovered { hovered = i; needsDisplay = true }
    }

    override func mouseExited(with event: NSEvent) {
        hovered = nil
        needsDisplay = true
    }

    override func mouseDown(with event: NSEvent) {
        guard let i = index(at: event) else { return }
        open(i, newTab: event.modifierFlags.contains(.command))
    }

    override func otherMouseUp(with event: NSEvent) {
        guard event.buttonNumber == 2, let i = index(at: event) else { return }
        open(i, newTab: true)
    }

    private func open(_ i: Int, newTab: Bool) {
        let items = Bookmarks.items
        guard items.indices.contains(i) else { return }
        switch items[i] {
        case .link(_, let t, _):
            follow(t, newTab: newTab)
        case .folder(_, let children, _):
            let menu = NSMenu()
            fill(menu, children)
            menu.popUp(positioning: nil, at: NSPoint(x: rects[i].minX, y: rects[i].maxY + 2), in: self)
        }
    }

    private func follow(_ target: String, newTab: Bool) {
        if let u = Bookmark.localPath(target) {
            var dir: ObjCBool = false
            if FileManager.default.fileExists(atPath: u.path, isDirectory: &dir), !dir.boolValue {
                NSWorkspace.shared.open(u)
            } else {
                onOpen?(u, newTab)
            }
        } else if let u = URL(string: target) {
            NSWorkspace.shared.open(u)
        }
    }

    private func fill(_ menu: NSMenu, _ items: [Bookmark]) {
        for b in items {
            switch b {
            case .link(let n, let t, _):
                let item = ClosureMenuItem(title: n) { [weak self] in self?.follow(t, newTab: false) }
                item.image = Icons.menu(icon(b))
                menu.addItem(item)
            case .folder(let n, let c, _):
                let item = NSMenuItem(title: n, action: nil, keyEquivalent: "")
                item.image = Icons.menu(icon(b))
                let sub = NSMenu()
                fill(sub, c)
                item.submenu = sub
                menu.addItem(item)
            }
        }
    }

    override func menu(for event: NSEvent) -> NSMenu? {
        let b = MenuBuilder()
        let i = index(at: event)
        let items = Bookmarks.items
        if let i, items.indices.contains(i) {
            let bm = items[i]
            if case .link(_, let t, _) = bm {
                b.add(String(localized: "Open"), "square-arrow-out-up-right") { [weak self] in self?.follow(t, newTab: false) }
                if Bookmark.localPath(t) != nil {
                    b.add(String(localized: "Open in new tab"), "square-plus") { [weak self] in self?.follow(t, newTab: true) }
                }
            }
            b.add(String(localized: "Rename…"), "text-cursor-input") { [weak self] in self?.rename(i) }
            // custom icon picker for the bookmark button and submenu row (issue 4065)
            b.sub(String(localized: "Change icon"), "palette") { sub in
                sub.add(String(localized: "Default"), checked: bm.customIcon == nil) {
                    Bookmarks.update { if $0.indices.contains(i) { $0[i] = $0[i].withIcon(nil) } }
                }
                sub.separator()
                for choice in Bookmark.iconChoices {
                    sub.add(choice.title, choice.name, checked: bm.customIcon == choice.name) {
                        Bookmarks.update { if $0.indices.contains(i) { $0[i] = $0[i].withIcon(choice.name) } }
                    }
                }
            }
            if i > 0 { b.add(String(localized: "Move left"), "arrow-left") { Bookmarks.update { $0.swapAt(i, i - 1) } } }
            if i < items.count - 1 { b.add(String(localized: "Move right"), "arrow-right") { Bookmarks.update { $0.swapAt(i, i + 1) } } }
            b.add(String(localized: "Remove"), "trash") { Bookmarks.update { $0.remove(at: i) } }
            b.separator()
        }
        if let here = current?(), here.isFileURL, !Bookmarks.contains(here) {
            b.add(String(localized: "Add this folder"), "bookmark-plus") { Bookmarks.add([here]) }
        }
        b.add(String(localized: "New bookmark folder…"), "folder-plus") { [weak self] in self?.newFolder() }
        b.separator()
        b.add(String(localized: "Import bookmarks…"), "import") { [weak self] in Bookmarks.importFile(from: self?.window) }
        b.add(String(localized: "Export bookmarks…"), "share") { [weak self] in Bookmarks.exportFile(from: self?.window) }
        b.add(String(localized: "Hide bookmarks bar"), "eye-off") { AppSettings.bookmarksBar = false }
        return b.done()
    }

    private func ask(_ title: String, _ value: String) -> String? {
        let a = NSAlert()
        a.messageText = title
        let f = NSTextField(frame: NSRect(x: 0, y: 0, width: 260, height: 24))
        f.stringValue = value
        a.accessoryView = f
        a.addButton(withTitle: String(localized: "OK"))
        a.addButton(withTitle: String(localized: "Cancel"))
        a.window.initialFirstResponder = f
        guard a.runModal() == .alertFirstButtonReturn else { return nil }
        let t = f.stringValue.trimmingCharacters(in: .whitespaces)
        return t.isEmpty ? nil : t
    }

    private func rename(_ i: Int) {
        let items = Bookmarks.items
        guard items.indices.contains(i), let name = ask(String(localized: "Rename bookmark"), items[i].name) else { return }
        Bookmarks.update { if $0.indices.contains(i) { $0[i] = $0[i].renamed(name) } }
    }

    /// A folder of bookmarks: a menu on the bar; folders dropped on it go into it.
    private func newFolder() {
        guard let name = ask(String(localized: "New bookmark folder"), String(localized: "Folder")) else { return }
        Bookmarks.update { $0.append(.folder(name: name, children: [])) }
    }

    // MARK: drops: folders and files become bookmarks; on a bookmark folder, they go into it

    private func dropped(_ info: NSDraggingInfo) -> [URL] {
        (info.draggingPasteboard.readObjects(forClasses: [NSURL.self], options: [.urlReadingFileURLsOnly: true]) as? [URL]) ?? []
    }

    override func draggingEntered(_ sender: NSDraggingInfo) -> NSDragOperation {
        guard !dropped(sender).isEmpty else { return [] }
        dropHighlight = true
        needsDisplay = true
        return .link
    }

    override func draggingUpdated(_ sender: NSDraggingInfo) -> NSDragOperation { dropped(sender).isEmpty ? [] : .link }

    override func draggingExited(_ sender: NSDraggingInfo?) {
        dropHighlight = false
        needsDisplay = true
    }

    override func performDragOperation(_ sender: NSDraggingInfo) -> Bool {
        dropHighlight = false
        needsDisplay = true
        let urls = dropped(sender)
        guard !urls.isEmpty else { return false }
        let pt = convert(sender.draggingLocation, from: nil)
        if let i = rects.firstIndex(where: { $0.contains(pt) }), case .folder(let n, let c, let icon) = Bookmarks.items[i] {
            Bookmarks.update { $0[i] = .folder(name: n, children: c + urls.map(Bookmark.forPath), icon: icon) }
        } else {
            Bookmarks.add(urls)
        }
        return true
    }
}
