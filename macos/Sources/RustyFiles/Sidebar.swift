import AppKit

/// The sidebar (workspace.rs `sidebar`): Home, "Pinned" and its folders, the drives, Trash;
/// Settings below a divider at the bottom. Items are 32 high, rounded 6; the selected one
/// stands on a glass lens that slides from item to item (HyperGlass's sidebar lens). No
/// background of its own: the window's glass shows.
@MainActor
final class SidebarView: FlippedView {
    enum Kind { case home, place, pinned, cloud, drive, connect, tag, tree, downloads, trash, settings, header }

    struct Item {
        let kind: Kind
        let title: String
        let icon: String
        let url: URL?
        /// A tag's colour (drawn as a dot in place of the icon).
        var color: NSColor? = nil
        /// The folder tree: how deep, and whether it has folders inside (a chevron).
        var depth = 0
        var expandable = false
        /// Only headings have a section. Pinned also takes drops while folded (issue 1050).
        var section: AppSettings.SidebarSection? = nil
        var pinHeader: Bool { section == .pinned }
        var expanded = false
        /// A drive: how full it is (0…1) and "used / total", for its bar.
        var used: Double? = nil
        var space: String? = nil
        /// A drive that can be ejected: an eject button at the end of its row (Windows issue 406).
        var ejectable = false
    }

    /// A USB stick, a disc, a disk image, a server: what macOS can eject.
    static func isEjectable(_ url: URL) -> Bool {
        let v = try? url.resourceValues(forKeys: [.volumeIsEjectableKey, .volumeIsRemovableKey, .volumeIsLocalKey, .volumeIsInternalKey])
        return v?.volumeIsEjectable == true || v?.volumeIsRemovable == true || v?.volumeIsLocal == false || v?.volumeIsInternal == false
    }

    /// The folder tree's open folders (paths), kept across starts.
    private var expanded: Set<String> = Set(UserDefaults.standard.stringArray(forKey: "treeExpanded") ?? []) {
        didSet { UserDefaults.standard.set(Array(expanded), forKey: "treeExpanded") }
    }

    func toggle(_ item: Item) {
        guard let p = item.url?.standardizedFileURL.path else { return }
        if expanded.contains(p) { expanded.remove(p) } else { expanded.insert(p) }
        reload()
    }

    /// The folders inside `dir` (not hidden, not packages), by name.
    private static func subfolders(_ dir: URL) -> [URL] {
        let keys: [URLResourceKey] = [.isDirectoryKey, .isPackageKey, .isHiddenKey]
        guard let walk = FileManager.default.enumerator(at: dir, includingPropertiesForKeys: keys,
                                                         options: [.skipsHiddenFiles, .skipsSubdirectoryDescendants]) else { return [] }
        // the first 400 by name, kept while enumerating: a folder with 100,000 subfolders
        // is not sorted whole to show 400 of them
        func byName(_ a: URL, _ b: URL) -> Bool {
            a.lastPathComponent.localizedStandardCompare(b.lastPathComponent) == .orderedAscending
        }
        var kept: [URL] = []
        for case let url as URL in walk {
            let v = try? url.resourceValues(forKeys: Set(keys))
            guard v?.isDirectory == true && v?.isPackage != true else { continue }
            kept.append(url)
            if kept.count >= 800 {
                kept.sort(by: byName)
                kept.removeLast(kept.count - 400)
            }
        }
        kept.sort(by: byName)
        return Array(kept.prefix(400))
    }

    private func treeItems(_ dir: URL, depth: Int, title: String? = nil, icon: String = "folder") -> [Item] {
        let path = dir.standardizedFileURL.path
        let open = expanded.contains(path)
        let kids = open ? Self.subfolders(dir) : []
        let hasKids = open ? !kids.isEmpty : true
        var out = [Item(kind: .tree, title: title ?? FileManager.default.displayName(atPath: path), icon: icon, url: dir,
                        depth: depth, expandable: hasKids, expanded: open)]
        for k in kids { out += treeItems(k, depth: depth + 1) }
        return out
    }

    /// Appearance › Follow the open folder: the tree opens down to it.
    func follow(_ url: URL) {
        guard AppSettings.showsSection(.tree), AppSettings.treeFollows, url.isFileURL else { return }
        let target = url.standardizedFileURL.path
        let roots = [FileManager.default.homeDirectoryForCurrentUser.standardizedFileURL.path, "/"]
        guard let root = roots.first(where: { target == $0 || target.hasPrefix($0 == "/" ? "/" : $0 + "/") }) else { return }
        var add: [String] = []
        // by path, so it ends at "/" whatever a URL above the root comes back as (issue 429:
        // "/.." and then "/../.." made the same walk endless, here on the main thread)
        var d = (target as NSString).deletingLastPathComponent
        while d.count >= root.count, d.hasPrefix(root) {
            add.append(d)
            if d == root || d == "/" { break }
            let up = (d as NSString).deletingLastPathComponent
            if up.isEmpty || up == d { break }
            d = up
        }
        let new = Set(add).subtracting(expanded)
        guard !new.isEmpty else { return }
        expanded.formUnion(new)
        reload()
    }

    var onSelect: ((Item) -> Void)?
    var onEject: ((URL) -> Void)?

    private static let ejectStateChanged = Notification.Name("rfSidebarEjectStateChanged")
    private static var ejecting: Set<String> = []

    static func isEjecting(_ volume: URL) -> Bool { ejecting.contains(volume.standardizedFileURL.path) }

    static func beginEject(_ volume: URL) -> Bool {
        guard ejecting.insert(volume.standardizedFileURL.path).inserted else { return false }
        NotificationCenter.default.post(name: ejectStateChanged, object: nil)
        return true
    }

    static func endEject(_ volume: URL) {
        ejecting.remove(volume.standardizedFileURL.path)
        NotificationCenter.default.post(name: ejectStateChanged, object: nil)
    }

    @objc private func refreshEjectIndicators() { list.refreshEjectIndicators() }
    var onOpenInNewTab: ((URL) -> Void)?
    var onOpenInNewWindow: ((URL) -> Void)?
    var onDiskUsage: ((URL) -> Void)?
    var onTrash: (([URL]) -> Void)?

    /// The menu of a folder in the sidebar, which the address bar's segments show too (issue
    /// 331): open here / in a new tab / in a new window, pin, copy the path, Terminal,
    /// Properties and Disk usage. Callers add their own items to the end.
    func folderMenu(_ url: URL, pinnable: Bool = true, open: @escaping () -> Void) -> MenuBuilder {
        let b = MenuBuilder()
        b.add(String(localized: "Open"), "square-arrow-out-up-right", open)
        b.add(String(localized: "Open in new tab"), "square-plus") { [weak self] in self?.onOpenInNewTab?(url) }
        b.add(String(localized: "Open in new window"), "app-window") { [weak self] in self?.onOpenInNewWindow?(url) }
        b.separator()
        if pinnable {
            let pinned = MenuActions.isPinned(url)
            b.add(pinned ? String(localized: "Unpin from sidebar") : String(localized: "Pin to sidebar"), pinned ? "pin-off" : "pin") {
                MenuActions.setPinned(url, !pinned)
            }
        }
        b.add(String(localized: "Copy path"), "clipboard-copy") { MenuActions.copyPaths([url]) }
        MenuActions.googleDriveLink(url, b)
        b.add(String(localized: "Open in Terminal"), "square-terminal") { MenuActions.openInTerminal(url) }
        b.add(String(localized: "Properties"), "wrench", key: "i") { PropertiesWindow.show([url]) }
        b.add(String(localized: "Disk usage"), "chart-pie") { [weak self] in self?.onDiskUsage?(url) }
        return b
    }
    var selectedURL: URL? {
        didSet {
            if let u = selectedURL, u != oldValue {
                follow(u)
                if u.isFileURL, list.pinnedTreeIndex != nil {
                    needsLayout = true
                    DispatchQueue.main.async { [weak self] in
                        guard let self, self.selectedURL == u else { return }
                        self.layoutSubtreeIfNeeded()
                        if let rect = self.list.selectedRect { self.list.scrollToVisible(rect.insetBy(dx: 0, dy: -4)) }
                    }
                }
            }
            list.needsDisplay = true
            bottom.needsDisplay = true
            placeLens(animated: true)
        }
    }

    private let scroll = NSScrollView()
    /// The scrolled content: the lens, and over it the items.
    private let document = FlippedView()
    /// A row's lens: 32 high, so rounded 14 (glass.rs `LENS_MAX_RADIUS`).
    private let lens = LensView(cornerRadius: 14)
    private let list = SidebarListView()
    private let divider = Divider()
    private let bottom = SidebarListView()
    private var cloudWatcher: DirectoryWatcher?

    override init(frame: NSRect) {
        super.init(frame: frame)
        scroll.drawsBackground = false
        scroll.hasVerticalScroller = true
        scroll.autohidesScrollers = true
        scroll.scrollerStyle = .overlay
        document.addSubview(lens)
        document.addSubview(list)
        lens.isHidden = true
        scroll.documentView = document
        list.owner = self
        bottom.owner = self
        [scroll, divider, bottom].forEach(addSubview)
        bottom.items = [Item(kind: .settings, title: String(localized: "Settings"), icon: "settings", url: BrowserTab.settingsURL)]
        bottom.hasLens = false
        reload()
        let center = NSWorkspace.shared.notificationCenter
        for name in [NSWorkspace.didMountNotification, NSWorkspace.didUnmountNotification, NSWorkspace.didRenameVolumeNotification] {
            center.addObserver(self, selector: #selector(volumesChanged), name: name, object: nil)
        }
        NotificationCenter.default.addObserver(self, selector: #selector(refreshEjectIndicators), name: Self.ejectStateChanged, object: nil)
        NotificationCenter.default.addObserver(self, selector: #selector(volumesChanged), name: .rfPinsChanged, object: nil)
        NotificationCenter.default.addObserver(self, selector: #selector(settingsChanged(_:)), name: .rfSettingsChanged, object: nil)
        NotificationCenter.default.addObserver(self, selector: #selector(appDidBecomeActive), name: NSApplication.didBecomeActiveNotification, object: nil)
        watchCloudStorage()
    }

    /// Watches ~/Library/CloudStorage so adding or removing a cloud provider updates the sidebar without restarting.
    private func watchCloudStorage() {
        let dir = FileManager.default.homeDirectoryForCurrentUser.appendingPathComponent("Library/CloudStorage")
        cloudWatcher = DirectoryWatcher(url: dir) { [weak self] in self?.reload() }
    }

    @objc private func appDidBecomeActive() {
        if cloudWatcher == nil { watchCloudStorage() }
        reload()
    }

    @objc private func settingsChanged(_ note: Notification) {
        if ["addons", "sidebarSectionOrder", "sidebarHidden", "sidebarFolded", "sidebarTree", "tagList", "hiddenPlaces", "sidebarDriveSpace", "compactSidebar", "sidebarTextPercent"].contains(AppSettings.changedKey(note)) { reload() }
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) { fatalError() }

    @objc private func volumesChanged() { reload() }

    /// A pinned folder's icon: the known folders have their own (on macOS icons), as in Finder.
    private static let knownPlaces: [String: String] = {
        let fm = FileManager.default
        let known: [(FileManager.SearchPathDirectory, String)] = [
            (.desktopDirectory, "place-desktop"), (.downloadsDirectory, "place-downloads"), (.documentDirectory, "place-documents"),
            (.picturesDirectory, "place-pictures"), (.musicDirectory, "place-music"), (.moviesDirectory, "place-movies"),
            (.developerDirectory, "place-developer"),
        ]
        var out: [String: String] = [fm.homeDirectoryForCurrentUser.standardizedFileURL.path: "place-home"]
        for (dir, icon) in known {
            if let path = fm.urls(for: dir, in: .userDomainMask).first?.standardizedFileURL.path { out[path] = icon }
        }
        return out
    }()

    static func placeIcon(_ url: URL) -> String {
        knownPlaces[url.standardizedFileURL.path] ?? "folder"
    }

    func reload() {
        let fm = FileManager.default
        let hidden = Set(AppSettings.hiddenPlaces)
        func hides(_ url: URL) -> Bool { hidden.contains(url.standardizedFileURL.path) }
        var items: [Item] = [
            Item(kind: .home, title: String(localized: "Home"), icon: "house", url: BrowserTab.homeURL),
            Item(kind: .place, title: String(localized: "Recents"), icon: "clock", url: BrowserTab.recentsURL),
        ]

        func addSection(_ section: AppSettings.SidebarSection, _ title: String, rows: () -> [Item]) {
            let expanded = !AppSettings.isSidebarSectionFolded(section)
            items.append(Item(kind: .header, title: title, icon: "", url: nil, section: section, expanded: expanded))
            if expanded { items += rows() }
        }

        for section in AppSettings.sidebarSectionOrder where AppSettings.showsSection(section) {
            switch section {
            case .libraries:
                if !hides(URL(fileURLWithPath: "/Applications")) {
                    items.append(Item(kind: .place, title: fm.displayName(atPath: "/Applications"), icon: "app-window-mac", url: URL(fileURLWithPath: "/Applications")))
                }
                if let lib = fm.urls(for: .libraryDirectory, in: .userDomainMask).first, !hides(lib) {
                    items.append(Item(kind: .place, title: String(localized: "Library"), icon: "library", url: lib))
                }
            case .pinned:
                addSection(.pinned, String(localized: "Pinned")) {
                    Pins.load().map { Item(kind: .pinned, title: fm.displayName(atPath: $0.path), icon: Self.placeIcon($0), url: $0) }
                }
            case .cloud:
                let clouds = Self.cloudPlaces()
                if !clouds.isEmpty {
                    addSection(.cloud, String(localized: "Cloud")) {
                        clouds.map { Item(kind: .cloud, title: $0.title, icon: "cloud", url: $0.url) }
                    }
                }
            case .drives:
                let keys: [URLResourceKey] = [.volumeLocalizedNameKey, .volumeIsLocalKey, .volumeTotalCapacityKey, .volumeAvailableCapacityKey,
                                              .volumeIsBrowsableKey, .volumeIsEjectableKey, .volumeIsRemovableKey, .volumeIsInternalKey]
                // no .skipHiddenVolumes: macOS hides browsable volumes from that list, e.g. virtiofs
                // shared folders (issue 1023) - filter on volumeIsBrowsable ourselves instead
                let volumes = (fm.mountedVolumeURLs(includingResourceValuesForKeys: keys, options: []) ?? [])
                    .filter { (try? $0.resourceValues(forKeys: [.volumeIsBrowsableKey]))?.volumeIsBrowsable ?? false }
                if !volumes.isEmpty {
                    addSection(.drives, String(localized: "Drives")) {
                        // without it a Mac that is not on a share has no way to reach one from here
                        volumes.filter { !hides($0) }.map { v in
                            let values = try? v.resourceValues(forKeys: Set(keys))
                            let icon = values?.volumeIsLocal == false ? "server" : "hard-drive"
                            var item = Item(kind: .drive, title: values?.volumeLocalizedName ?? v.lastPathComponent, icon: icon, url: v)
                            // a usage bar under the name (red above 90 %); a server that does not answer gets none
                            if values?.volumeIsLocal != false, let total = values?.volumeTotalCapacity, total > 0, let free = values?.volumeAvailableCapacity {
                                let used = max(total - free, 0)
                                item.used = Double(used) / Double(total)
                                item.space = "\(formatSize(bytes: UInt64(used))) / \(formatSize(bytes: UInt64(total)))"
                            }
                            item.ejectable = values?.volumeIsEjectable == true || values?.volumeIsRemovable == true
                                || values?.volumeIsLocal == false || values?.volumeIsInternal == false
                            return item
                        } + [Item(kind: .connect, title: String(localized: "Connect to Server…"), icon: "server", url: nil)]
                    }
                }
            case .tree:
                addSection(.tree, String(localized: "Folders")) {
                    treeItems(fm.homeDirectoryForCurrentUser, depth: 0, icon: "house")
                        + treeItems(URL(fileURLWithPath: "/"), depth: 0, title: (try? URL(fileURLWithPath: "/").resourceValues(forKeys: [.volumeLocalizedNameKey]).volumeLocalizedName) ?? "/", icon: "hard-drive")
                }
            case .tags:
                let tags = TagStore.all
                if !tags.isEmpty {
                    addSection(.tags, String(localized: "Tags")) {
                        tags.map { Item(kind: .tag, title: $0.name, icon: "tag", url: TagStore.url($0.name), color: TagStore.color($0.color)) }
                    }
                }
            }
        }
        defer { needsLayout = true }
        // HyperDownload's page, once the add-on is installed (above Trash, as on Windows)
        if HyperDownload.isInstalled {
            items.append(Item(kind: .downloads, title: "HyperDownload", icon: "download", url: BrowserTab.downloadsURL))
        }
        items.append(Item(kind: .trash, title: String(localized: "Trash"), icon: "trash", url: fm.homeDirectoryForCurrentUser.appendingPathComponent(".Trash")))
        list.items = items
        needsLayout = true
    }

    /// The cloud folders this Mac syncs: iCloud Drive, then each File Provider root under
    /// ~/Library/CloudStorage by its provider's name (the account added when one has several).
    static func cloudPlaces(in library: URL? = nil) -> [(title: String, url: URL)] {
        let fm = FileManager.default
        let lib = library ?? fm.homeDirectoryForCurrentUser.appendingPathComponent("Library")
        var out: [(String, URL)] = []
        let icloud = lib.appendingPathComponent("Mobile Documents/com~apple~CloudDocs")
        if fm.fileExists(atPath: icloud.path) { out.append(("iCloud Drive", icloud)) }
        let keys: [URLResourceKey] = [.isDirectoryKey, .isPackageKey]
        // Only real folders are File Provider roots; stray files or packages in CloudStorage are not.
        let roots = ((try? fm.contentsOfDirectory(at: lib.appendingPathComponent("CloudStorage"), includingPropertiesForKeys: keys, options: [.skipsHiddenFiles])) ?? [])
            .filter {
                let v = try? $0.resourceValues(forKeys: Set(keys))
                return v?.isDirectory == true && v?.isPackage != true
            }
            .sorted { $0.lastPathComponent.localizedStandardCompare($1.lastPathComponent) == .orderedAscending }
        let names: [String: String] = ["GoogleDrive": "Google Drive", "OneDrive": "OneDrive", "Dropbox": "Dropbox", "Box": "Box", "pCloudDrive": "pCloud Drive"]
        let providers = roots.map { $0.lastPathComponent.split(separator: "-", maxSplits: 1).map(String.init) }
        var counts: [String: Int] = [:]
        for parts in providers { counts[parts[0], default: 0] += 1 }
        for (url, parts) in zip(roots, providers) {
            let provider = names[parts[0]] ?? parts[0]
            let several = (counts[parts[0]] ?? 0) > 1
            let title = several && parts.count > 1 ? "\(provider) (\(parts[1]))" : provider
            out.append((title, url))
        }
        let hidden = Set(AppSettings.hiddenPlaces)
        return out.filter { !hidden.contains($0.1.standardizedFileURL.path) }
    }

    override func layout() {
        super.layout()
        // bottom block: divider (mx_2) then Settings in a px_2 py_1 wrapper
        let bottomH: CGFloat = 4 + 32 + 4
        bottom.frame = NSRect(x: 0, y: bounds.height - bottomH, width: bounds.width, height: bottomH)
        divider.frame = NSRect(x: 8, y: bottom.frame.minY - 1, width: bounds.width - 16, height: 1)
        scroll.frame = NSRect(x: 0, y: 0, width: bounds.width, height: divider.frame.minY)
        document.frame = NSRect(x: 0, y: 0, width: scroll.contentSize.width, height: max(list.contentHeight, scroll.contentSize.height))
        list.frame = document.bounds
        placeLens(animated: false)
    }

    private func placeLens(animated: Bool) {
        lens.move(to: list.selectedRect ?? .zero, animated: animated && !inLiveResize)
    }

    func clicked(_ item: Item) { onSelect?(item) }

    /// File URLs compared in their standard form; other places (Settings) as they are.
    /// Standardizing stats the path on disk, so each call on a network share is a
    /// network round trip — and layout/draw ask every pass (issue 3390: the window
    /// sat in layout waiting on stat()). A path's standard form does not change
    /// while the app runs, so remember it.
    private static var normCache: [String: URL] = [:]
    static func norm(_ u: URL) -> URL {
        guard u.isFileURL else { return u }
        if let cached = normCache[u.path] { return cached }
        if normCache.count >= 10_000 { normCache.removeAll() }
        let standardized = u.standardizedFileURL
        normCache[u.path] = standardized
        return standardized
    }
}

/// One column of sidebar items (`px_2`, `py_1`, `gap_0p5`).
@MainActor
final class SidebarListView: HoverView {
    weak var owner: SidebarView?
    /// The item a drag is over (drawn as a drop target).
    private var dropIndex: Int? { didSet { if dropIndex != oldValue { needsDisplay = true } } }
    /// Dragged folders are between two pinned ones: they are pinned before this one (the count: after the last).
    private var pinGap: Int? { didSet { if pinGap != oldValue { needsDisplay = true } } }
    /// Whether the drag has a folder in it, looked up once a drag (it is asked at every move of the pointer).
    private var dragFolders: (drag: Int, any: Bool)?
    var items: [SidebarView.Item] = [] { didSet { refreshEjectIndicators() } }
    private final class EjectIndicator: NSProgressIndicator {
        override func hitTest(_ point: NSPoint) -> NSView? { nil }
    }

    private var ejectIndicators: [String: EjectIndicator] = [:]

    func refreshEjectIndicators() {
        needsDisplay = true
        needsLayout = true
    }

    override func layout() {
        super.layout()
        let rows = rects()
        var active: Set<String> = []
        for (i, item) in items.enumerated() {
            guard item.ejectable, let url = item.url, SidebarView.isEjecting(url) else { continue }
            let path = url.standardizedFileURL.path
            active.insert(path)
            let spinner = ejectIndicators[path] ?? EjectIndicator(frame: .zero)
            spinner.frame = ejectRect(i, row: rows[i])
            if ejectIndicators[path] == nil {
                spinner.style = .spinning
                spinner.controlSize = .small
                spinner.isIndeterminate = true
                spinner.setAccessibilityLabel(String(localized: "Ejecting…"))
                addSubview(spinner)
                spinner.startAnimation(nil)
                ejectIndicators[path] = spinner
            }
        }
        for path in Set(ejectIndicators.keys).subtracting(active) {
            ejectIndicators.removeValue(forKey: path)?.removeFromSuperview()
        }
    }
    /// The list in the scroll view has a lens under its selected item; the bottom one draws
    /// the Fluent selection (fill and pill) itself.
    var hasLens = true

    /// The places' names, at Settings › Appearance › Sidebar text size.
    static var itemFont: NSFont {
        let pct = AppSettings.sidebarTextPercent
        return pct == 100 ? Metrics.textSm : NSFontManager.shared.convert(Metrics.textSm, toSize: (Metrics.textSm.pointSize * CGFloat(pct) / 100).rounded())
    }

    private func rects() -> [NSRect] {
        var y: CGFloat = 4
        let compact = AppSettings.compactSidebar
        let driveSpace = AppSettings.sidebarDriveSpace
        return items.map { item in
            var h: CGFloat = item.kind == .header ? (compact ? 6 : 12) + 16 + 4 : (compact ? 24 : 32)
            // a drive's bar, and its numbers under it (Settings › Show drive space in numbers)
            if item.used != nil { h = driveSpace ? 54 : 38 }
            let r = NSRect(x: 8, y: y, width: bounds.width - 16, height: h)
            y += h + 2
            return r
        }
    }

    var contentHeight: CGFloat { (rects().last?.maxY ?? 0) + 4 }

    override func viewDidMoveToSuperview() {
        super.viewDidMoveToSuperview()
        registerForDraggedTypes([.fileURL] + ArchiveDrag.draggedTypes)
    }

    /// Where files dropped on item `i` go (a folder, a drive), or nil (Home, Settings).
    private func dropURL(_ i: Int) -> URL? {
        let item = items[i]
        if item.kind == .tag { return item.url }
        guard let url = item.url, url.isFileURL, item.kind != .header else { return nil }
        return url
    }

    private func dragOperation(_ info: NSDraggingInfo) -> NSDragOperation {
        let pt = convert(info.draggingLocation, from: nil)
        // near the top or the bottom edge, the list scrolls under the drag (Windows issue 301)
        if let clip = enclosingScrollView?.contentView {
            let v = visibleRect, edge: CGFloat = 28
            let dy: CGFloat = pt.y < v.minY + edge ? -12 : (pt.y > v.maxY - edge ? 12 : 0)
            if dy != 0 {
                let y = min(max(clip.bounds.origin.y + dy, 0), max(bounds.height - clip.bounds.height, 0))
                clip.scroll(to: NSPoint(x: clip.bounds.origin.x, y: y))
                enclosingScrollView?.reflectScrolledClipView(clip)
            }
        }
        let urls = FileListController.droppedURLs(info)
        fileDrag = !urls.isEmpty
        pinGap = nil
        // on the "Pinned" header, folders get pinned (files are ignored, as in Explorer)
        if let h = rowIndex(at: pt), items[h].pinHeader {
            dropIndex = Self.folders(urls).isEmpty ? nil : h
            return dropIndex == nil ? [] : .link
        }
        // between two pinned folders, folders are pinned there; on one, everything goes into it
        if !urls.isEmpty, !ArchiveDrag.carries(info), let gap = pinGap(at: pt) {
            let drag = info.draggingSequenceNumber
            if dragFolders?.drag != drag { dragFolders = (drag, !Self.folders(urls).isEmpty) }
            if dragFolders?.any == true {
                (pinGap, dropIndex) = (gap, nil)
                return info.draggingSourceOperationMask.contains(.link) ? .link : info.draggingSourceOperationMask.contains(.copy) ? .copy : .generic
            }
        }
        dropIndex = index(at: pt).flatMap { dropURL($0) != nil ? $0 : nil }
        // out of an archive: into folders and drives only
        if ArchiveDrag.carries(info) {
            if let i = dropIndex, items[i].kind == .trash || items[i].kind == .tag { dropIndex = nil }
            return dropIndex == nil ? [] : .copy
        }
        guard let i = dropIndex, let dest = dropURL(i), !urls.isEmpty else { return [] }
        if items[i].kind == .trash { return .delete }
        if items[i].kind == .tag { return .link }
        return FileListController.dropKind(info, urls, into: dest) == .copy ? .copy : .move
    }

    /// The place among the pinned folders whose edge `p` is at (0: before the first), or nil: on a row's middle.
    /// The edge is a quarter of the row, as on Windows (763).
    func pinGap(at p: NSPoint) -> Int? {
        let rows = zip(items, rects()).filter { $0.0.kind == .pinned }.map(\.1)
        for (i, r) in rows.enumerated() where p.x >= r.minX && p.x <= r.maxX {
            let edge = r.height / 4
            if p.y >= r.minY - 2, p.y < r.minY + edge { return i }
            if p.y > r.maxY - edge, p.y <= r.maxY + 2 { return i + 1 }
        }
        return nil
    }

    // (asked again while the pointer rests, so the edge keeps scrolling)
    override func wantsPeriodicDraggingUpdates() -> Bool { true }
    override func draggingEntered(_ sender: NSDraggingInfo) -> NSDragOperation { dragOperation(sender) }
    override func draggingUpdated(_ sender: NSDraggingInfo) -> NSDragOperation { dragOperation(sender) }
    override func draggingExited(_ sender: NSDraggingInfo?) {
        (dropIndex, pinGap) = (nil, nil)
        fileDrag = false
    }

    override func draggingEnded(_ sender: NSDraggingInfo) {
        (dropIndex, pinGap) = (nil, nil)
        fileDrag = false
    }

    /// While files are dragged over the sidebar, the "Pinned" header says it takes them.
    private var fileDrag = false { didSet { if fileDrag != oldValue { needsDisplay = true } } }

    private static func folders(_ urls: [URL]) -> [URL] {
        urls.filter { (try? $0.resourceValues(forKeys: [.isDirectoryKey, .isPackageKey])).map { $0.isDirectory == true && $0.isPackage != true } ?? false }
    }

    override func performDragOperation(_ sender: NSDraggingInfo) -> Bool {
        defer {
            (dropIndex, pinGap) = (nil, nil)
            fileDrag = false
        }
        if ArchiveDrag.carries(sender) {
            guard let i = dropIndex, let dest = dropURL(i) else { return false }
            ArchiveDrag.drop(into: dest, window: window)
            return true
        }
        let urls = FileListController.droppedURLs(sender)
        if let gap = pinGap {
            Pins.insert(Self.folders(urls), at: gap)
            return true
        }
        if let i = dropIndex, items[i].pinHeader {
            for d in Self.folders(urls) where !MenuActions.isPinned(d) { MenuActions.setPinned(d, true) }
            return true
        }
        guard let i = dropIndex, let dest = dropURL(i) else { return false }
        if items[i].kind == .tag {
            // dropped on a tag: the files get it
            let name = items[i].title
            for u in urls {
                var tags = (try? u.resourceValues(forKeys: [.tagNamesKey]).tagNames) ?? []
                if !tags.contains(name) { tags.append(name) }
                try? (u as NSURL).setResourceValue(tags, forKey: .tagNamesKey)
            }
            FileOps.notifyChanged(urls.map { $0.deletingLastPathComponent() })
            return true
        }
        if items[i].kind == .trash {
            owner?.onTrash?(urls)
            return true
        }
        Transfer(FileListController.dropKind(sender, urls, into: dest), urls, into: dest).start(window: window) { _ in }
        return true
    }

    static func pinnedTreeIndex(_ items: [SidebarView.Item], target: URL, followTree: Bool) -> Int? {
        guard followTree else { return nil }
        let key = SidebarView.norm(target)
        guard items.contains(where: { $0.kind == .pinned && $0.url.map(SidebarView.norm) == key }) else { return nil }
        return items.firstIndex { $0.kind == .tree && $0.url.map(SidebarView.norm) == key }
    }

    var pinnedTreeIndex: Int? {
        guard AppSettings.treeFollowsPins, let target = owner?.selectedURL else { return nil }
        return Self.pinnedTreeIndex(items, target: target, followTree: AppSettings.showsSection(.tree) && AppSettings.treeFollows)
    }

    /// The selected item's box, where the lens goes.
    var selectedRect: NSRect? {
        guard hasLens else { return nil }
        if let index = pinnedTreeIndex { return rects()[index] }
        let selected = owner?.selectedURL.map(SidebarView.norm)
        return zip(items, rects()).first { $0.0.url.map(SidebarView.norm) == selected && $0.0.kind != .header }?.1
    }

    private func rowIndex(at p: NSPoint) -> Int? {
        rects().firstIndex { $0.contains(p) }
    }

    private func index(at p: NSPoint) -> Int? {
        rowIndex(at: p).flatMap { items[$0].kind == .header ? nil : $0 }
    }

    override func isAccessibilityElement() -> Bool { false }
    override func accessibilityRole() -> NSAccessibility.Role? { .list }
    override func accessibilityLabel() -> String? { String(localized: "Sidebar") }
    override func accessibilityChildren() -> [Any]? {
        let rows = rects()
        return zip(items.indices, rows).map { i, r in
            let item = items[i]
            let el = NSAccessibilityElement()
            el.setAccessibilityParent(self)
            el.setAccessibilityRole(item.kind == .header ? .group : .button)
            el.setAccessibilityLabel(item.title)
            if let win = window {
                el.setAccessibilityFrame(win.convertToScreen(convert(r, to: nil)))
            }
            return el
        }
    }

    override func draw(_ dirtyRect: NSRect) {
        let p = Palette.of(self)
        let rows = rects()
        let font = Self.itemFont
        let compact = AppSettings.compactSidebar
        let hot = hoverPoint.flatMap { pt in rows.firstIndex { $0.contains(pt) } }
        let selected = owner?.selectedURL.map(SidebarView.norm)
        let preferred = pinnedTreeIndex
        if let gap = pinGap {
            // a line where the dragged folder will be pinned
            let rows = zip(items, rows).filter { $0.0.kind == .pinned }.map(\.1)
            if let r = rows.indices.contains(gap) ? rows[gap] : rows.last {
                p.accent.setFill()
                NSBezierPath(roundedRect: NSRect(x: r.minX + 4, y: rows.indices.contains(gap) ? r.minY - 2 : r.maxY, width: r.width - 8, height: 2),
                             xRadius: 1, yRadius: 1).fill()
            }
        }
        for (i, (item, r)) in zip(items, rows).enumerated() where r.intersects(dirtyRect) {
            if item.kind == .header {
                if item.pinHeader, fileDrag {
                    if dropIndex == i { Draw.roundedRect(r, radius: Metrics.radiusSmall, fill: p.selection) }
                    Draw.icon("pin", in: NSRect(x: r.minX + 8, y: r.minY + 12, width: 12, height: 16), size: 12, color: p.accent)
                    Draw.text(String(localized: "Drop here to pin"), in: NSRect(x: r.minX + 24, y: r.minY + 12, width: r.width - 32, height: 16),
                              font: Metrics.textXsSemibold, color: p.accent)
                    continue
                }
                let y = r.minY + (compact ? 6 : 12)
                let color = hot == i ? p.textSecondary : p.textTertiary
                Draw.text(item.title, in: NSRect(x: r.minX + 8, y: y, width: r.width - 32, height: 16), font: Metrics.textXsSemibold, color: color)
                Draw.icon(item.expanded ? "chevron-down" : "chevron-right",
                          in: NSRect(x: r.maxX - 20, y: y, width: 12, height: 16), size: 12, color: color)
                continue
            }
            // a pin being moved: a line where it will go (after the target moving down, before it moving up)
            if let to = pinTarget, to == i, let from = pinPress?.index, from != to {
                let y = from < to ? r.maxY - 1 : r.minY - 1
                p.accent.setFill()
                NSBezierPath(roundedRect: NSRect(x: r.minX + 4, y: y, width: r.width - 8, height: 2), xRadius: 1, yRadius: 1).fill()
            }
            // the selected item stands on the lens: no fill, no pill
            let isSelected = preferred.map { i == $0 } ?? (item.url.map { SidebarView.norm($0) == selected } ?? false)
            if dropIndex == i {
                // a drop target: the selection fill with an accent outline
                Draw.roundedRect(r, radius: Metrics.radiusSmall, fill: p.selection)
                p.accent.setStroke()
                let ring = NSBezierPath(roundedRect: r.insetBy(dx: 0.5, dy: 0.5), xRadius: Metrics.radiusSmall, yRadius: Metrics.radiusSmall)
                ring.lineWidth = 1
                ring.stroke()
            } else if isSelected && (!hasLens || !AppSettings.isGlass) {
                Draw.roundedRect(r, radius: Metrics.radiusSmall, fill: p.selection)
                Draw.selectionPill(in: r, accent: p.accent)
            } else if isSelected && !p.dark {
                Draw.roundedRect(r, radius: 14, fill: p.tabActive.withAlphaComponent(0.60))
            } else if !isSelected && hot == i {
                // The hover has the corners of the selection it would become: the glass lens's 14, else 6.
                Draw.roundedRect(r, radius: hasLens && AppSettings.isGlass ? 14 : Metrics.radiusSmall, fill: p.hover)
            }
            // px_2, icon 16, gap_2, text_sm
            let iconColor: NSColor = (item.kind == .home || item.kind == .place || item.kind == .pinned || item.kind == .cloud) ? p.accent : p.textSecondary
            if item.kind == .tag {
                let dot = NSRect(x: r.minX + 8 + 2, y: r.midY - 6, width: 12, height: 12)
                if let c = item.color {
                    c.setFill()
                    NSBezierPath(ovalIn: dot).fill()
                } else {
                    p.textSecondary.setStroke()
                    NSBezierPath(ovalIn: dot.insetBy(dx: 0.5, dy: 0.5)).stroke()
                }
            } else if item.kind == .tree {
                // indented by depth; a chevron before the folders that have folders inside
                let x = r.minX + 4 + CGFloat(item.depth) * 14
                if item.expandable {
                    Draw.icon(item.expanded ? "chevron-down" : "chevron-right", in: NSRect(x: x, y: r.minY, width: 12, height: r.height), size: 12, color: p.textTertiary)
                }
                Draw.icon(item.icon, in: NSRect(x: x + 14, y: r.minY, width: 16, height: r.height), size: 16, color: p.accent)
                Draw.text(item.title, in: NSRect(x: x + 14 + 16 + 8, y: r.minY, width: max(r.maxX - (x + 38) - 4, 0), height: r.height), font: font, color: p.text)
                continue
            } else {
                Draw.icon(item.icon, in: NSRect(x: r.minX + 8, y: r.minY, width: 16, height: r.height), size: 16, color: iconColor)
            }
            // (an ejectable drive's name and bar make room for its eject button)
            let ejectW: CGFloat = item.ejectable ? 22 : 0
            if item.ejectable, let url = item.url, !SidebarView.isEjecting(url) {
                let hotEject = hoverPoint.map { ejectRect(i, row: r).contains($0) } ?? false
                Draw.icon("eject", in: ejectRect(i, row: r), size: 14, color: hotEject ? p.text : p.textTertiary)
            }
            if let used = item.used {
                // the name, a 2 px bar 5 under it, the numbers 2 under that (workspace.rs sidebar drives)
                let x = r.minX + 8 + 16 + 8, w = r.width - 40 - ejectW
                Draw.text(item.title, in: NSRect(x: x, y: r.minY + 6, width: w, height: 20), font: font, color: p.text)
                let bar = NSRect(x: x, y: r.minY + 6 + 20 + 3, width: w, height: 2)
                Draw.roundedRect(bar, radius: 1, fill: p.pressed)
                Draw.roundedRect(NSRect(x: bar.minX, y: bar.minY, width: bar.width * CGFloat(min(max(used, 0), 1)), height: 2), radius: 1, fill: used > 0.9 ? p.danger : p.accent)
                if AppSettings.sidebarDriveSpace, let space = item.space {
                    Draw.text(space, in: NSRect(x: x, y: bar.maxY + 2, width: w, height: 16), font: Metrics.textXs, color: p.textTertiary)
                }
                continue
            }
            Draw.text(item.title, in: NSRect(x: r.minX + 8 + 16 + 8, y: r.minY, width: r.width - 40 - ejectW, height: r.height), font: font, color: p.text)
        }
    }

    /// Where an ejectable drive's eject button is: at the end of its row, centred on the name.
    private func ejectRect(_ i: Int, row: NSRect? = nil) -> NSRect {
        let r = row ?? rects()[i]
        let midY = items[i].used != nil ? r.minY + 6 + 10 : r.midY
        return NSRect(x: r.maxX - 8 - 16, y: midY - 8, width: 16, height: 16)
    }

    /// A middle click on a place opens it in a new tab (issue 325).
    override func otherMouseUp(with event: NSEvent) {
        guard event.buttonNumber == 2, let i = index(at: convert(event.locationInWindow, from: nil)), let url = items[i].url else { return }
        owner?.onOpenInNewTab?(url)
    }

    // MARK: pinned folders reordered by dragging one onto another (workspace.rs `move_pin`)

    /// Where the pointer went down on a pinned folder, and the pin it is over once it moved.
    private var pinPress: (index: Int, at: NSPoint)?
    private var pressedSection: AppSettings.SidebarSection?
    override var mouseDownCanMoveWindow: Bool { false }
    private var pinTarget: Int? { didSet { if pinTarget != oldValue { needsDisplay = true } } }

    override func mouseDown(with event: NSEvent) {
        let p = convert(event.locationInWindow, from: nil)
        let i = rowIndex(at: p)
        pressedSection = i.flatMap { items[$0].section }
        pinPress = i.flatMap { items[$0].kind == .pinned ? ($0, p) : nil }
        pinTarget = nil
    }

    override func mouseDragged(with event: NSEvent) {
        guard let press = pinPress else { return }
        let p = convert(event.locationInWindow, from: nil)
        guard pinTarget != nil || hypot(p.x - press.at.x, p.y - press.at.y) > 4 else { return }
        autoscroll(with: event)
        // the nearest pin up or down the list, so the ends are easy to reach
        let pins = items.indices.filter { items[$0].kind == .pinned }
        let r = rects()
        pinTarget = pins.min { abs(r[$0].midY - p.y) < abs(r[$1].midY - p.y) } ?? press.index
    }

    override func mouseUp(with event: NSEvent) {
        defer {
            pinPress = nil
            pinTarget = nil
            pressedSection = nil
        }
        if let press = pinPress, let to = pinTarget {
            if to != press.index, let from = items[press.index].url, let onto = items[to].url { Pins.move(from, onto: onto) }
            return
        }
        let p = convert(event.locationInWindow, from: nil)
        guard let i = rowIndex(at: p) else { return }
        if let section = items[i].section {
            if pressedSection == section { AppSettings.toggleSidebarSection(section) }
            return
        }
        if items[i].ejectable, let url = items[i].url, ejectRect(i).insetBy(dx: -4, dy: -4).contains(p) {
            owner?.onEject?(url)
            return
        }
        // the tree's chevron opens and closes; the rest of the row goes there
        if items[i].kind == .tree, items[i].expandable, chevronRect(i).insetBy(dx: -4, dy: -6).contains(p) {
            owner?.toggle(items[i])
            return
        }
        owner?.clicked(items[i])
    }

    private func chevronRect(_ i: Int) -> NSRect {
        let r = rects()[i]
        return NSRect(x: r.minX + 4 + CGFloat(items[i].depth) * 14, y: r.midY - 6, width: 12, height: 12)
    }

    /// A place that is a folder (pinned, a drive, Applications, Library) gets the Windows app's
    /// sidebar menu (workspace.rs): open here / in a new tab / in a new window, pin or unpin,
    /// copy the path, Terminal; a drive that can be ejected also offers Eject. The Trash can be
    /// opened and emptied, as in the Dock. Home and Settings have none, as on Windows.
    override func menu(for event: NSEvent) -> NSMenu? {
        guard let i = index(at: convert(event.locationInWindow, from: nil)), let url = items[i].url, url.isFileURL, let owner
        else { return nil }
        let item = items[i]
        if item.kind == .trash {
            let b = MenuBuilder()
            b.add(String(localized: "Open"), "square-arrow-out-up-right") { owner.clicked(item) }
            b.add(String(localized: "Open in new tab"), "square-plus") { owner.onOpenInNewTab?(url) }
            b.separator()
            b.add(String(localized: "Empty Trash…"), "trash") { [weak self] in TrashBin.empty(window: self?.window) }
            return b.done()
        }
        let b = owner.folderMenu(url, pinnable: item.kind != .drive) { owner.clicked(item) }
        // a cloud folder, a drive, Applications or Library can be hidden on its own (issue 141)
        if [.cloud, .drive, .place].contains(item.kind) {
            b.separator()
            b.add(String(localized: "Hide this place"), "eye-off") { AppSettings.hiddenPlaces.append(url.standardizedFileURL.path) }
        }
        if item.kind == .drive {
            if item.ejectable {
                b.separator()
                let busy = SidebarView.isEjecting(url)
                b.add(busy ? String(localized: "Ejecting…") : String(localized: "Eject"), "eject", enabled: !busy) { owner.onEject?(url) }
            }
        }
        return b.done()
    }
}

/// The pinned folders, kept in the user defaults. The first run pins the usual places.
@MainActor
enum Pins {
    private static let key = "pinned"

    static func load() -> [URL] {
        if let paths = UserDefaults.standard.stringArray(forKey: key) {
            return paths.map { URL(fileURLWithPath: $0) }
        }
        let fm = FileManager.default
        let dirs: [FileManager.SearchPathDirectory] = [.desktopDirectory, .downloadsDirectory, .documentDirectory, .picturesDirectory, .musicDirectory, .moviesDirectory]
        return dirs.compactMap { fm.urls(for: $0, in: .userDomainMask).first }.filter { fm.fileExists(atPath: $0.path) }
    }

    static func save(_ urls: [URL]) {
        UserDefaults.standard.set(urls.map(\.path), forKey: key)
    }

    /// Pins `urls` before the pin at `i` (the count: after the last); one pinned already moves there.
    static func insert(_ urls: [URL], at i: Int) {
        func same(_ a: URL, _ b: URL) -> Bool { a.standardizedFileURL.path == b.standardizedFileURL.path }
        let list = load(), i = min(max(i, 0), list.count)
        func rest(_ part: ArraySlice<URL>) -> [URL] { part.filter { p in !urls.contains { same($0, p) } } }
        save(rest(list[..<i]) + urls + rest(list[i...]))
        NotificationCenter.default.post(name: .rfPinsChanged, object: nil)
    }

    /// `from` takes the place of `onto` (by path: the drawn list may be from before).
    static func move(_ from: URL, onto: URL) {
        var list = load()
        guard let a = list.firstIndex(where: { $0.standardizedFileURL == from.standardizedFileURL }),
            let b = list.firstIndex(where: { $0.standardizedFileURL == onto.standardizedFileURL }), a != b
        else { return }
        list.insert(list.remove(at: a), at: b)
        save(list)
        NotificationCenter.default.post(name: .rfPinsChanged, object: nil)
    }
}

/// The 6 px handle on the sidebar's right edge.
@MainActor
/// The gap between the two panes of a dual pane: dragged, it moves the split (workspace.rs,
/// Windows issue 284); a double click puts it back in the middle.
final class PaneDivider: FlippedView {
    /// The pointer's x (y when `stacked`) in the superview's coordinates while dragging; nil: back to the middle.
    var onDrag: ((CGFloat?) -> Void)?
    /// The panes are one above the other: the divider runs across and moves up and down.
    var stacked = false {
        didSet { if stacked != oldValue { window?.invalidateCursorRects(for: self) } }
    }

    override var mouseDownCanMoveWindow: Bool { false }
    override func resetCursorRects() { addCursorRect(bounds, cursor: stacked ? .resizeUpDown : .resizeLeftRight) }

    override func mouseDown(with event: NSEvent) {
        if event.clickCount == 2 { onDrag?(nil) }
    }

    override func mouseDragged(with event: NSEvent) {
        guard let sv = superview else { return }
        let p = sv.convert(event.locationInWindow, from: nil)
        onDrag?(stacked ? p.y : p.x)
    }
}

final class SidebarResizeHandle: FlippedView {
    var onDrag: ((CGFloat) -> Void)?
    private var start: (x: CGFloat, width: CGFloat)?
    var currentWidth: () -> CGFloat = { Metrics.sidebarWidth }

    override var mouseDownCanMoveWindow: Bool { false }

    override func resetCursorRects() { addCursorRect(bounds, cursor: .resizeLeftRight) }

    override func mouseDown(with event: NSEvent) { start = (event.locationInWindow.x, currentWidth()) }

    override func mouseDragged(with event: NSEvent) {
        guard let start else { return }
        onDrag?(min(max(start.width + event.locationInWindow.x - start.x, Metrics.sidebarMin), Metrics.sidebarMax))
    }

    override func mouseUp(with event: NSEvent) { start = nil }
}

/// Dual pane: the pane's own folder above it (Windows' dual_pane_paths, discussion 732). The
/// address bar shows only the active pane's; this says where the other one is. A click on it
/// makes that pane the active one.
@MainActor
final class PanePathStrip: FlippedView {
    var text = "" { didSet { if text != oldValue { needsDisplay = true; toolTip = text } } }
    var active = false { didSet { if active != oldValue { needsDisplay = true } } }
    var onClick: (() -> Void)?

    override var mouseDownCanMoveWindow: Bool { false }
    override func mouseDown(with event: NSEvent) { onClick?() }

    override func draw(_ dirtyRect: NSRect) {
        let p = Palette.of(self)
        let style = NSMutableParagraphStyle()
        style.lineBreakMode = .byTruncatingHead
        let attrs: [NSAttributedString.Key: Any] = [
            .font: Metrics.textXs, .foregroundColor: active ? p.text : p.textSecondary, .paragraphStyle: style,
        ]
        let h = (text as NSString).size(withAttributes: attrs).height
        (text as NSString).draw(in: NSRect(x: 12, y: (bounds.height - h) / 2, width: bounds.width - 24, height: h), withAttributes: attrs)
    }
}
