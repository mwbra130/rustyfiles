import AppKit
import Quartz
import UniformTypeIdentifiers

/// Details (the table), or the grid in one of its styles (folder_view.rs `GridStyle`): Tiles,
/// Cards (wide, with type, size and date beside the picture) and List (a small icon and the
/// name, many to a row).
enum ViewMode: String, CaseIterable {
    case details, tiles, cards, list, columns, gallery

    var isGrid: Bool { self == .tiles || self == .cards || self == .list || self == .gallery }

    var title: String {
        switch self {
        case .details: String(localized: "Details")
        case .tiles: String(localized: "Tiles")
        case .cards: String(localized: "Cards")
        case .list: String(localized: "List")
        case .columns: String(localized: "Columns")
        case .gallery: String(localized: "Gallery")
        }
    }

    var icon: String {
        switch self {
        case .details: "list"
        case .tiles: "layout-grid"
        case .cards: "layout-list"
        case .list: "rows-3"
        case .columns: "columns-3"
        case .gallery: "image"
        }
    }

    /// A grid cell's size (Windows: Tiles 124 × 150, Cards 300 × 84, List 240 × 32, rows
    /// including the 4 between them).
    var cellSize: NSSize {
        switch self {
        case .cards: NSSize(width: 300, height: 84 - TileMetrics.gap)
        case .list: NSSize(width: 240, height: 32 - TileMetrics.gap)
        default: NSSize(width: TileMetrics.width, height: TileMetrics.rowHeight - TileMetrics.gap)
        }
    }
}

/// The content card and everything in it for one window. The rows live in Rust ([`Folder`]);
/// the table and the grid ask for the ones they draw, so a huge folder costs no more than what
/// is on screen.
@MainActor
final class FileListController: NSObject, NSTableViewDataSource, NSTableViewDelegate, NSTextFieldDelegate,
    NSCollectionViewDataSource, NSCollectionViewDelegate, NSCollectionViewDelegateFlowLayout,
    @preconcurrency QLPreviewPanelDataSource, @preconcurrency QLPreviewPanelDelegate
{
    let card = CardView()
    let commandBar = CommandBarView()
    let header = ListHeaderView()
    let table = FileTableView()
    let status = StatusBarView()
    private let scroll = SwipeScrollView()
    let tiles = TileCollectionView()
    private let tileLayout = NSCollectionViewFlowLayout()
    private let tileScroll = SwipeScrollView()
    private(set) var viewMode: ViewMode = AppSettings.defaultView {
        // the tag dots are read for the Details view only
        didSet { if viewMode == .details, oldValue != .details, let url { loadColumnData(url, same: true) } }
    }
    /// The Settings page, shown in the card in place of the folder.
    private(set) var settingsView: SettingsView?
    /// The Home page, the same way.
    private var homeView: HomeView?
    private var diskView: DiskUsageView?
    /// HyperDownload's page.
    private var downloadsView: DownloadsPageView?
    /// A page of the app's own (Settings, Home, Disk usage, HyperDownload) fills the card.
    private var pageShown: Bool { [settingsView as NSView?, homeView, diskView, downloadsView].contains { $0.map { !$0.isHidden } ?? false } }
    private let message = NSTextField(wrappingLabelWithString: "")
    /// A search with nothing found yet: a turning wheel under "Searching…" in the empty list.
    private let searchSpinner: NSProgressIndicator = {
        let p = NSProgressIndicator()
        p.style = .spinning
        p.controlSize = .regular
        p.isIndeterminate = true
        p.isHidden = true
        return p
    }()
    private let display = ItemDisplay()
    private(set) var geometry = ListGeometry()
    /// The glass lens under the selected row when exactly one row is selected; it slides from
    /// row to row. A 30 px row gets a capsule (glass.rs `LensShape::Row`).
    private let listLens = LensView(cornerRadius: Metrics.rowHeight / 2, tinted: true)

    private(set) var displayedFolder: Folder?
    var folder: Folder? { card.blocksFileInteraction ? nil : displayedFolder }
    private(set) var url: URL?
     private let galleryStage = GalleryStageView()
     private var springTarget: URL?
     private var springTimer: Timer?
    /// The archive and the folder in it, while one is shown.
    private(set) var archive: ArchiveView?
    var sortKey: ListColumn = AppSettings.sortKey
    var ascending = !AppSettings.descending
    var foldersFirst = AppSettings.foldersFirst
    /// Settings › Layout › Group by (or the folder's own, when each folder keeps its layout).
    var groupBy = AppSettings.groupBy
    /// The groups folded (by title), how many items each group has, and the rows that stand
    /// for a folded group (its header alone).
    var collapsedGroups: Set<String> = []
    var groupCounts: [String: Int] = [:]
    var foldedRows: Set<Int> = []
    private var isFolded = false
    private var pinch: CGFloat = 0
    private var hoverAnchor: Int?
    /// Each row's group header, for the first row of every group (details only).
    private var groupTitles: [Int: String] = [:]
    /// Group titles worked out by `foldGroups`, carried to `computeGroups` for the rows
    /// that stay, so each item's title is worked out once per arrange.
    private var carriedTitles: [String]?
    /// Bumped by every column load. A load that a newer one replaced stops.
    private var columnLoadGeneration = 0
    /// Tags and Git states of the folder shown, by name (Git when its column is on, tags for the dots too).
    private var tagsByName: [String: [String]] = [:]
    private var gitByName: [String: String] = [:]
    /// The Spotlight properties of the items, for the property columns that are on.
    private var propsByName: [String: [ListColumn: String]] = [:]
    var showHidden = AppSettings.showHidden { didSet { if showHidden != oldValue { rearrange() } } }
    var filter = "" { didSet { if filter != oldValue { rearrange() } } }

    var onOpenFolder: ((URL) -> Void)?
    var onOpenDiskImage: ((URL) -> Void)?
    var onBack: (() -> Void)?
    /// A trackpad swipe: back (true) or forward (false), and whether there is somewhere to go.
    var onSwipe: ((Bool) -> Void)? {
        didSet { [scroll, tileScroll, homeView?.scroll].forEach { $0?.onSwipe = onSwipe } }
    }
    var canSwipe: ((Bool) -> Bool)? {
        didSet { [scroll, tileScroll, homeView?.scroll].forEach { $0?.canSwipe = canSwipe } }
    }
    var onChange: (() -> Void)?
    var onError: ((String) -> Void)?

    /// Sizes worked out with "Calculate size", remembered across starts as on Windows
    /// (Application Support/rustyfiles/folder_sizes.json). A folder changed since (its own
    /// modification date) is measured again when asked.
    private static var folderSizes: [String: UInt64] = loadFolderSizes()
    private static var folderStamps: [String: Double] = [:]
    private static var savePending = false

    private static var folderSizesFile: URL {
        let dir = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0].appendingPathComponent("rustyfiles", isDirectory: true)
        try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        return dir.appendingPathComponent("folder_sizes.json")
    }

    private static func stamp(_ path: String) -> Double {
        ((try? FileManager.default.attributesOfItem(atPath: path)[.modificationDate]) as? Date)?.timeIntervalSince1970 ?? 0
    }

    private static func loadFolderSizes() -> [String: UInt64] {
        guard let data = try? Data(contentsOf: folderSizesFile),
            let saved = try? JSONDecoder().decode([String: [Double]].self, from: data)
        else { return [:] }
        var sizes: [String: UInt64] = [:]
        for (k, v) in saved where v.count == 2 {
            sizes[k] = UInt64(v[0])
            folderStamps[k] = v[1]
        }
        return sizes
    }

    /// A remembered size, if the folder has not changed since it was measured.
    private static func rememberedSize(_ key: String, path: String) -> UInt64? {
        guard let size = folderSizes[key] else { return nil }
        if let s = folderStamps[key], s != stamp(path) {
            folderSizes[key] = nil
            folderStamps[key] = nil
            return nil
        }
        return size
    }

    private static func remember(_ key: String, path: String, size: UInt64) {
        folderSizes[key] = size
        folderStamps[key] = stamp(path)
        guard !savePending else { return }
        savePending = true
        DispatchQueue.main.asyncAfter(deadline: .now() + 2) {
            MainActor.assumeIsolated {
                savePending = false
                // the newest 5000 are plenty
                let all = folderSizes.compactMap { k, v in folderStamps[k].map { (k, [Double(v), $0]) } }
                let kept = Dictionary(uniqueKeysWithValues: all.suffix(5000))
                if let data = try? JSONEncoder().encode(kept) { try? data.write(to: folderSizesFile, options: .atomic) }
            }
        }
    }
    private static var sizing: Set<String> = []

    override init() {
        super.init()
        rebuildColumns()
        table.headerView = nil
        table.rowHeight = Metrics.rowHeight
        table.intercellSpacing = .zero
        table.style = .plain
        table.backgroundColor = .clear
        table.gridStyleMask = []
        table.focusRingType = .none
        table.allowsMultipleSelection = true
        table.allowsColumnReordering = false
        // widths are set here (automatic columns, the name takes the rest), never by the table
        table.columnAutoresizingStyle = .noColumnAutoresizing
        table.dataSource = self
        table.delegate = self
        table.list = self
        table.target = self
        table.doubleAction = #selector(doubleClicked(_:))
        table.action = #selector(singleClicked(_:))
        table.setDraggingSourceOperationMask([.copy, .move], forLocal: false)
        table.setDraggingSourceOperationMask([.copy, .move], forLocal: true)
        table.registerForDraggedTypes([.fileURL] + ArchiveDrag.draggedTypes + ForeignDrop.types)

        scroll.documentView = table
        // under the rows (their own drawing is clear where the lens is)
        table.addSubview(listLens, positioned: .below, relativeTo: nil)
        listLens.isHidden = true
        scroll.drawsBackground = false
        scroll.hasVerticalScroller = true
        scroll.autohidesScrollers = true
        scroll.scrollerStyle = .overlay
        scroll.automaticallyAdjustsContentInsets = false
        scroll.contentInsets = NSEdgeInsets(top: 4, left: 0, bottom: 4 + Self.tailRoom, right: 0)
        scroll.emptyMenu = { [weak self] in
            guard let self else { return nil }
            self.table.deselectAll(nil)
            return self.contextMenu()
        }
        scroll.drawBelowDocument = { [weak self] dirty in
            // Paint trailing alternating stripes inside the bottom content inset owned by the scroll view (issue 3600).
            guard let self, AppSettings.alternatingRows && AppSettings.extendAlternatingRows else { return }
            let docBottom = self.scroll.convert(NSPoint(x: 0, y: self.table.bounds.maxY), from: self.table).y
            let clipY = max(docBottom, 0)
            guard dirty.maxY > clipY else { return }
            let tableMaxY = self.table.convert(NSPoint(x: 0, y: self.scroll.bounds.maxY), from: self.scroll).y
            let rects = self.table.trailingStripeRects(maxY: tableMaxY)
            guard !rects.isEmpty else { return }
            let p = Palette.of(self.scroll)
            NSGraphicsContext.saveGraphicsState()
            NSRect(x: 0, y: clipY, width: self.scroll.bounds.width, height: max(self.scroll.bounds.maxY - clipY, 0)).clip()
            for r in rects {
                let sr = self.scroll.convert(r, from: self.table)
                if sr.intersects(dirty) {
                    Draw.roundedRect(sr, radius: Metrics.radiusSmall, fill: p.stripe)
                }
            }
            NSGraphicsContext.restoreGraphicsState()
        }

        tileLayout.itemSize = NSSize(width: TileMetrics.width, height: TileMetrics.rowHeight - TileMetrics.gap)
        tileLayout.minimumInteritemSpacing = TileMetrics.gap
        tileLayout.minimumLineSpacing = TileMetrics.gap
        tileLayout.sectionInset = NSEdgeInsets(top: TileMetrics.padY, left: TileMetrics.padX, bottom: TileMetrics.padY + Self.tailRoom, right: TileMetrics.padX)
        tiles.collectionViewLayout = tileLayout
        tiles.register(TileItem.self, forItemWithIdentifier: TileItem.id)
        tiles.register(GridGroupHeader.self, forSupplementaryViewOfKind: NSCollectionView.elementKindSectionHeader, withIdentifier: GridGroupHeader.id)
        // the mark AppKit puts where a drag is between two tiles (issue 3800)
        tiles.register(NSView.self, forSupplementaryViewOfKind: NSCollectionView.elementKindInterItemGapIndicator, withIdentifier: Self.gapID)
        tiles.isSelectable = true
        tiles.allowsMultipleSelection = true
        tiles.allowsEmptySelection = true
        tiles.backgroundColors = [.clear]
        tiles.dataSource = self
        tiles.delegate = self
        tiles.list = self
        tiles.setDraggingSourceOperationMask([.copy, .move], forLocal: false)
        tiles.setDraggingSourceOperationMask([.copy, .move], forLocal: true)
        tiles.registerForDraggedTypes([.fileURL] + ArchiveDrag.draggedTypes + ForeignDrop.types)
        tileScroll.documentView = tiles
        tileScroll.drawsBackground = false
        tileScroll.hasVerticalScroller = true
        tileScroll.hasHorizontalScroller = true
        tileScroll.autohidesScrollers = true
        tileScroll.scrollerStyle = .overlay

        header.table = table
        header.onSort = { [weak self] col in if col.sortable { self?.sort(by: col) } }
        header.onResize = { [weak self] updates in
            for (col, w) in updates { ColumnWidths.set(col, w) }
            self?.applyColumnWidths()
        }
        header.onResetWidth = { [weak self] col in
            ColumnWidths.set(col, nil)
            self?.applyColumnWidths()
        }

        message.alignment = .center
        message.font = Metrics.textSm
        message.textColor = .secondaryLabelColor
        message.isHidden = true

        [commandBar, header, scroll, tileScroll, status, message, searchSpinner, previewPane, previewHandle, shelfPane].forEach(card.addSubview)
        for col in millerLeft + [millerNext] {
            col.isHidden = true
            col.icon = { [weak self] item, path in self?.display.icon(item, path: path) ?? NSImage() }
            col.onOpenFolder = { [weak self] u in (self?.onColumnFolder ?? self?.onOpenFolder)?(u) }
            col.onPick = { [weak self] u in (self?.onColumnFile ?? self?.onReveal)?(u) }
            col.onMenu = { [weak self] u, isDir, isPackage in self?.sideColumnMenu(u, isDir: isDir, isPackage: isPackage) }
            col.onOpenInNewTab = { [weak self] u in self?.onOpenInNewTab?(u) }
            card.addSubview(col)
        }
        millerDivider.isHidden = true
        card.addSubview(millerDivider)
        shelfPane.isHidden = true
        shelfPane.onClose = { [weak self] in self?.shelfShown = false }
        status.onGit = { [weak self] info, view, rect in
            guard let self else { return }
            self.gitMenu(info).popUp(positioning: nil, at: NSPoint(x: rect.minX, y: rect.minY - 4), in: view)
        }
        previewHandle.currentWidth = { [weak self] in self?.previewWidth ?? PreviewPane.defaultWidth }
        previewHandle.onDrag = { [weak self] w in
            self?.previewWidth = w
            UserDefaults.standard.set(Double(w), forKey: "previewWidth")
            self?.card.needsLayout = true
        }
        applyViewMode()
        card.onLayout = { [weak self] in self?.layoutCard() }
        NotificationCenter.default.addObserver(self, selector: #selector(statusCenterChanged), name: .rfStatusCenterChanged, object: nil)
        NotificationCenter.default.addObserver(self, selector: #selector(cutChanged), name: .rfCutChanged, object: nil)
        NotificationCenter.default.addObserver(self, selector: #selector(folderSized), name: .rfFolderSized, object: nil)
        NotificationCenter.default.addObserver(self, selector: #selector(updateChanged), name: .rfUpdateChanged, object: nil)
        status.onUpdate = { Updater.restart() }
        applyScrollBars()
        card.applyBackground()
        NotificationCenter.default.addObserver(self, selector: #selector(columnsChanged), name: NSTableView.columnDidResizeNotification, object: table)
        wireCommandBar()
        // the Undo and Redo buttons follow what there is to undo; File extensions its setting
        let um = FileUndo.shared.manager
        for name in [Notification.Name.NSUndoManagerDidCloseUndoGroup, .NSUndoManagerDidUndoChange, .NSUndoManagerDidRedoChange] {
            NotificationCenter.default.addObserver(self, selector: #selector(commandsMayChange), name: name, object: um)
        }
        NotificationCenter.default.addObserver(self, selector: #selector(commandsMayChange), name: .rfSettingsChanged, object: nil)
    }

    @objc private func commandsMayChange() { updateCommands() }

    // MARK: layout

    // MARK: preview pane

    let previewPane = PreviewPane()
    /// Columns: the two parents at the left (farthest first) and the selected folder's column.
    let millerLeft = [MillerColumn(), MillerColumn()]
    let millerNext = MillerColumn()
    private let millerDivider = MillerDivider()

    /// The open folder's parents and the selected folder, in the side columns.
    func updateMillerColumns() {
        guard viewMode == .columns, let url, url.isFileURL, archive == nil else {
            (millerLeft + [millerNext]).forEach { $0.show(nil, showHidden: showHidden) }
            return
        }
        var chain: [(URL, String)] = []
        // Rebuilt from the path: a root URL that came from mountedVolumeURLs is `file:///` in a form
        // whose deletingLastPathComponent() gives "/..", "/../.." and never equals itself, so the
        // loop below never stopped at "/" and the Columns view listed "/" in two side columns.
        if !AppSettings.columnViewStartAtFolder {
            var child = URL(fileURLWithPath: url.path, isDirectory: true)
            for _ in 0..<2 {
                let parent = child.deletingLastPathComponent()
                guard parent.path != child.path else { break }
                chain.insert((parent, child.lastPathComponent), at: 0)
                child = parent
            }
        }
        for (i, col) in millerLeft.enumerated() {
            let k = i - (millerLeft.count - chain.count)
            if k >= 0 {
                col.show(chain[k].0, showHidden: showHidden)
                col.marked = chain[k].1
            } else {
                col.show(nil, showHidden: showHidden)
            }
        }
        updateMillerNext()
        card.needsLayout = true
    }

    private func updateMillerNext() {
        guard viewMode == .columns else { return }
        var next: URL?
        if selectedRows.count == 1, let row = selectedRows.first, let item = folder?.item(row: UInt32(row)), item.isDir, !display.isPackage(item),
            let p = folder?.childPath(row: UInt32(row))
        {
            next = URL(fileURLWithPath: p)
        }
        if next != millerNext.dir {
            millerNext.show(next, showHidden: showHidden)
            card.needsLayout = true
        }
    }

    /// A file picked in a side column: its folder, with it selected.
    var onReveal: ((URL) -> Void)?
    /// a click in a side column (Columns view): the window opens the folder / shows the file and focuses the list
    var onColumnFolder: ((URL) -> Void)?
    var onColumnFile: ((URL) -> Void)?

    /// The shelf pane (shelf_view.rs), at the right of the list, left of the preview pane.
    let shelfPane = ShelfPane()
    var shelfShown = false {
        didSet {
            guard shelfShown != oldValue else { return }
            if shelfShown { ShelfStore.prune() }
            card.needsLayout = true
            updateCommands()
        }
    }
    private let previewHandle = PreviewResizeHandle()
    private var previewWidth: CGFloat = {
        let w = UserDefaults.standard.double(forKey: "previewWidth")
        return w > 0 ? min(max(w, PreviewPane.minWidth), PreviewPane.maxWidth) : PreviewPane.defaultWidth
    }()
    /// Shown in every window once turned on (⇧⌘P, the command bar's last button), as on Windows.
    var previewShown = UserDefaults.standard.bool(forKey: "previewShown") {
        didSet {
            UserDefaults.standard.set(previewShown, forKey: "previewShown")
            card.needsLayout = true
            updatePreview()
            updateCommands()
        }
    }

    @objc func togglePreviewPane(_ sender: Any?) { previewShown.toggle() }

    func makeAliasSelected() {
        guard archive == nil else { return }
        let urls = selectedURLs
        guard !urls.isEmpty else { return }
        run { try urls.map { try FileOps.makeAlias($0) } } done: { made in
            self.reloadSelecting(made.map(\.lastPathComponent))
        }
    }

    func showProperties() {
        guard archive == nil else { return }
        let urls = selectedURLs
        if !urls.isEmpty { PropertiesWindow.show(urls) } else if let url { PropertiesWindow.show([url]) }
    }

    /// The pane shows the focused item: the last one clicked, else the first selected.
    func updatePreview() {
        guard previewShown, archive == nil, folder != nil else { return previewPane.show(nil) }
        let row = viewMode == .details && selectedRows.contains(table.selectedRow) ? table.selectedRow : selectedRows.first
        guard let row, let p = folder?.childPath(row: UInt32(row)) else { return previewPane.show(nil) }
        previewPane.show(URL(fileURLWithPath: p))
    }

    private func layoutCard() {
        var b = card.bounds
        // the pane takes the right of the card, under the command bar, beside the list and its
        // status bar; it never leaves the list less than 320 wide
        // Appearance › Show the command bar / status bar
        let barH = AppSettings.showCommandBar ? Metrics.commandBarHeight : 0
        let statusH = AppSettings.showStatusBar ? Metrics.statusBarHeight : 0
        commandBar.isHidden = barH == 0 || pageShown
        status.isHidden = statusH == 0 || pageShown
        // the pane: at the right of the list (never leaving it under 320 wide), or under it
        let bottom = AppSettings.previewAtBottom
        let ph = min(max(b.height * 0.38, 160), b.height - barH - 160)
        let pw = previewShown ? (bottom ? b.width : min(previewWidth, max(card.bounds.width - 320, 0))) : 0
        let paneShown = previewShown && (bottom ? ph >= 120 : pw >= PreviewPane.minWidth) && !pageShown
        previewPane.isHidden = !paneShown
        previewHandle.isHidden = !paneShown || bottom
        previewPane.atBottom = bottom
        if paneShown && !bottom {
            previewPane.frame = NSRect(x: b.width - pw, y: barH, width: pw, height: b.height - barH)
            previewHandle.frame = NSRect(x: b.width - pw - 3, y: barH, width: 6, height: b.height - barH)
        }
        commandBar.frame = NSRect(x: 0, y: 0, width: b.width, height: Metrics.commandBarHeight)
        if paneShown && !bottom { b.size.width -= pw }
        if paneShown && bottom {
            previewPane.frame = NSRect(x: 0, y: b.height - ph, width: b.width, height: ph)
            b.size.height -= ph
        }
        // the shelf: 260 wide between the list and the preview pane (workspace.rs)
        let shelfW: CGFloat = shelfShown && !pageShown && b.width > 260 + 320 ? 260 : 0
        shelfPane.isHidden = shelfW == 0
        if shelfW > 0 {
            shelfPane.frame = NSRect(x: b.width - shelfW, y: barH, width: shelfW, height: b.height - barH)
            b.size.width -= shelfW
        }
        header.frame = NSRect(x: 0, y: barH, width: b.width, height: Metrics.headerHeight)
        let top = barH + Metrics.headerHeight
        status.frame = NSRect(x: 0, y: b.height - statusH, width: b.width, height: Metrics.statusBarHeight)
        scroll.frame = NSRect(x: 0, y: top, width: b.width, height: b.height - statusH - top)
        millerDivider.isHidden = true
        if viewMode == .columns && !pageShown {
            // the parents that fit at the left, the open folder's column, then the next one
            let w = ColumnMetrics.width, h = b.height - statusH - barH
            let next = millerNext.dir != nil
            let fit = max(min(millerLeft.filter { $0.dir != nil }.count, Int((b.width - w * (next ? 2 : 1)) / w)), 0)
            var x: CGFloat = 0
            for (i, col) in millerLeft.enumerated() {
                let shown = col.dir != nil && i >= millerLeft.count - fit
                col.isHidden = !shown
                if shown {
                    col.frame = NSRect(x: x, y: barH, width: w, height: h)
                    x += w
                }
            }
            scroll.frame = NSRect(x: x, y: barH, width: w, height: h)
            x += w
            millerDivider.frame = NSRect(x: x - 1, y: barH, width: 1, height: h)
            millerDivider.isHidden = false
            millerNext.isHidden = !next
            millerNext.frame = NSRect(x: x, y: barH, width: max(w, b.width - x), height: h)
        }
        let isGallery = viewMode == .gallery && !pageShown
        if galleryStage.superview == nil { card.addSubview(galleryStage) }
        galleryStage.isHidden = !isGallery
        if isGallery {
            let availH = max(0, b.height - statusH - barH)
            let stripH = min(132, max(96, availH * 0.28))
            let stageH = max(0, availH - stripH)
            galleryStage.frame = NSRect(x: 0, y: barH, width: b.width, height: stageH)
            tileScroll.frame = NSRect(x: 0, y: barH + stageH, width: b.width, height: stripH)
        } else {
            tileScroll.frame = NSRect(x: 0, y: barH, width: b.width, height: b.height - statusH - barH)
        }
        if listByColumns || isGallery {
            // List: filled column by column, each column as wide as its longest name
            if tileLayout.scrollDirection != .horizontal || tileLayout.sectionInset.right != TileMetrics.padX + Self.tailRoom {
                tileLayout.scrollDirection = .horizontal
                tileLayout.sectionInset.right = TileMetrics.padX + Self.tailRoom
                tileLayout.sectionInset.bottom = TileMetrics.padY
                listWidths = nil
                tileLayout.invalidateLayout()
            }
            if listRowsPerColumn != listWidths?.rows {
                listWidths = nil
                tileLayout.invalidateLayout()
            }
        } else {
            if tileLayout.scrollDirection != .vertical {
                tileLayout.scrollDirection = .vertical
                tileLayout.sectionInset.bottom = TileMetrics.padY + Self.tailRoom
                tileLayout.invalidateLayout()
            }
            // as many columns as fit, left-aligned with 4 between them (not spread out)
            let cellW = viewMode.cellSize.width
            let cols = max(Int((b.width - 2 * TileMetrics.padX + TileMetrics.gap) / (cellW + TileMetrics.gap)), 1)
            let used = CGFloat(cols) * (cellW + TileMetrics.gap) - TileMetrics.gap
            let right = max(b.width - TileMetrics.padX - used, TileMetrics.padX)
            if tileLayout.sectionInset.right != right {
                tileLayout.sectionInset.right = right
                tileLayout.invalidateLayout()
            }
        }
        message.frame = NSRect(x: 40, y: top + 40, width: b.width - 80, height: 80)
        searchSpinner.frame = NSRect(x: message.frame.midX - 16, y: top + 72, width: 32, height: 32)
        layoutPrivacyButton()
        settingsView?.frame = card.bounds
        homeView?.frame = card.bounds
        diskView?.frame = card.bounds
        downloadsView?.frame = card.bounds

        defer { placeListLens(animated: false) }
        let gutter = Metrics.gutter(listWidth: b.width)
        if gutter != geometry.gutter {
            geometry.gutter = gutter
            header.geometry = geometry
            table.enumerateAvailableRowViews { row, _ in
                (row as? FileRowView)?.geometry = self.geometry
                row.needsDisplay = true
            }
            table.reloadData(forRowIndexes: IndexSet(integersIn: 0..<table.numberOfRows), columnIndexes: [table.tableColumns.count - 1])
        }
        applyColumnWidths()
    }

    // MARK: column widths (folder_view/auto_cols.rs)

    /// What the automatic widths were measured for; measured again when it changes.
    private var measuredFor: (folder: ObjectIdentifier?, date: AppSettings.DateStyle, decimal: Bool)?
    private var measured: [ListColumn: CGFloat] = [:]

    /// `fit`: a column is as wide as its widest text plus some air, never less than its heading
    /// with the sort arrow needs, between 56 and 300, padding included.
    private static func fit(_ content: CGFloat, heading: CGFloat, air: CGFloat) -> CGFloat {
        min(max(ceil(max(content + air, heading + 16) + 16), 56), 300)
    }

    /// Measures the automatic columns for this listing: dates and sizes from the widest forms
    /// their formatters give, types from the kinds of items here (as on Windows).
    private func measure() {
        let key = (folder: folder.map(ObjectIdentifier.init), date: AppSettings.dateStyle, decimal: AppSettings.decimalSizes)
        if let m = measuredFor, m.folder == key.folder, m.date == key.date, m.decimal == key.decimal { return }
        measuredFor = key
        func w(_ s: String, _ f: NSFont? = nil) -> CGFloat { Draw.textWidth(s, font: f ?? Metrics.textSm) }
        func head(_ c: ListColumn) -> CGFloat { w(c.title, Metrics.textXs) }
        let now = Int64(Date().timeIntervalSince1970 * 1000)
        let day: Int64 = 86_400_000
        let dates = [400 * day, 59 * 60_000, 23 * 3_600_000, 6 * day].map { ItemDisplay.date(now - $0, style: AppSettings.dateStyle) }
        let dateW = dates.map { w($0) }.max() ?? 0
        let sizes: [UInt64] = [1023, 1023 << 10, 104_752_742, 10_726_932_152, 1023 << 30]
        var sizeW = sizes.map { w(formatSize(bytes: $0)) }.max() ?? 0
        var types = Set<String>()
        var seenKinds = Set<String>()
        var hasDir = false
        if let folder {
            for r in 0..<min(folder.count(), 20_000) {
                guard let item = folder.item(row: r) else { continue }
                // A kind depends only on the extension and on whether the item is a
                // package, so 20,000 text files are one kind, worked out once.
                let package = item.isDir && display.isPackage(item)
                let key = item.isDir ? "dir:\(package):\((item.name as NSString).pathExtension.lowercased())" : "file:\(item.ext)"
                guard seenKinds.insert(key).inserted else { continue }
                if item.isDir && !package { hasDir = true } else { types.insert(display.kind(item)) }
                if types.count > 48 { break }
            }
        }
        if hasDir {
            types.insert(String(localized: "File folder"))
            if archive == nil { sizeW = max(sizeW, w(String(localized: "Calculate size"), Metrics.textXs)) }
        }
        let typeW = types.map { w($0) }.max() ?? 0
        measured = [
            .modified: Self.fit(dateW, heading: head(.modified), air: 14),
            .type: Self.fit(typeW, heading: head(.type), air: 14),
            .size: Self.fit(sizeW, heading: head(.size), air: 0),
        ]
    }

    /// Every column at its width (dragged, else measured) and the name with all that is left.
    func applyColumnWidths() {
        measure()
        let avail = max(scroll.contentSize.width, 200)
        var others: CGFloat = 0
        for c in table.tableColumns {
            guard let col = ListColumn(rawValue: c.identifier.rawValue), col != .name, !c.isHidden else { continue }
            var width = ColumnWidths.get(col) ?? measured[col] ?? col.defaultWidth
            if c == table.tableColumns.last { width += geometry.trail }
            if abs(c.width - width) > 0.5 { c.width = width }
            others += width
        }
        if let name = table.tableColumns.first {
            let width = max(avail - others, 120 + ListGeometry.lead)
            if abs(name.width - width) > 0.5 { name.width = width }
        }
        if abs(table.frame.width - avail) > 0.5 { table.setFrameSize(NSSize(width: max(avail, table.tableColumns.reduce(0) { $0 + $1.width }), height: table.frame.height)) }
        header.needsDisplay = true
    }

    @objc private func columnsChanged() {
        header.needsDisplay = true
        header.window?.invalidateCursorRects(for: header)
    }

    // MARK: view mode

    func setViewMode(_ mode: ViewMode, byHand: Bool = true) {
        // A view picked by hand holds this folder while Adaptive is on (#3689).
        // Picking the view already shown counts too.
        if byHand, AppSettings.adaptiveLayout, archive == nil, let url, url.isFileURL {
            AdaptiveManualViews.set(url, mode)
        }
        guard mode != viewMode else { return }
        let keep = selectedRows
        let wasFocused = isFocused
        viewMode = mode
        // one layout everywhere: it becomes the default; else this folder remembers it
        if AppSettings.syncLayout { UserDefaults.standard.set(mode.rawValue, forKey: "viewMode") }
        rememberLayout()
        applyViewMode()
        reloadItems()
        selectRows(keep, scrollToFirst: true)
        if wasFocused { focus() }
        selectionChanged()
    }

    func applyViewModeQuietly() { applyViewMode() }

    private func applyViewMode() {
        let isTiles = viewMode.isGrid
        let columns = viewMode == .columns
        // A full-card page stays on top: its view mode is applied when it closes
        guard !pageShown else { return }
        header.isHidden = isTiles || columns
        scroll.isHidden = isTiles
        tileScroll.isHidden = !isTiles
        // Columns: the list is the open folder's column, its name only, beside the others
        for c in table.tableColumns where c.identifier.rawValue != ListColumn.name.rawValue { c.isHidden = columns }
        (millerLeft + [millerNext]).forEach { $0.isHidden = !columns }
        if columns { updateMillerColumns() }
        if viewMode == .gallery { updateGalleryStage() }
        card.needsLayout = true
        // the grid's cells take the style's size
        let size = viewMode.cellSize
        if tileLayout.itemSize != size {
            tileLayout.itemSize = size
            tileLayout.invalidateLayout()
            card.needsLayout = true
        }
    }

    /// The selected rows of whichever view is showing.
    var selectedRows: IndexSet {
        guard !card.blocksFileInteraction else { return [] }
        switch viewMode {
        case .details, .columns: return table.selectedRowIndexes
        case .tiles, .cards, .list, .gallery: return IndexSet(tiles.selectionIndexPaths.map(gridRow))
        }
    }

    private func selectRows(_ rows: IndexSet, scrollToFirst: Bool) {
        switch viewMode {
        case .details, .columns:
            let rows = rows.subtracting(IndexSet(foldedRows))
            table.selectRowIndexes(rows, byExtendingSelection: false)
            if scrollToFirst, let first = rows.first { table.scrollRowToVisible(first) }
        case .tiles, .cards, .list, .gallery:
            let rows = rows.subtracting(IndexSet(foldedRows))
            let paths = Set(rows.map(gridPath))
            tiles.selectionIndexPaths = paths
            if scrollToFirst, let first = rows.first {
                tiles.scrollToItems(at: [gridPath(first)], scrollPosition: .nearestHorizontalEdge)
            }
        }
    }

    // MARK: the command bar's selection buttons (Windows issue 403)

    func selectAllItems() {
        selectRows(IndexSet(integersIn: 0..<Int(folder?.count() ?? 0)), scrollToFirst: false)
        selectionChanged()
    }

    func selectNoItems() {
        selectRows([], scrollToFirst: false)
        selectionChanged()
    }

    func invertSelection() {
        let all = IndexSet(integersIn: 0..<Int(folder?.count() ?? 0))
        selectRows(all.subtracting(selectedRows), scrollToFirst: false)
        selectionChanged()
    }

    private func reloadItems() {
        Self.volumeUsedCache.removeAll()
        computeGroups()
        listWidths = nil
        switch viewMode {
        case .details, .columns: table.reloadData()
        case .tiles, .cards, .list, .gallery: tiles.reloadData()
        }
    }

    /// A newly opened folder starts at its first item.
    private func scrollToTop() {
        switch viewMode {
        case .details, .columns:
            scroll.contentView.scroll(to: NSPoint(x: 0, y: -scroll.contentInsets.top))
            scroll.reflectScrolledClipView(scroll.contentView)
        case .tiles, .cards, .list, .gallery:
            tiles.layoutSubtreeIfNeeded()
            tileScroll.contentView.scroll(to: .zero)
            tileScroll.reflectScrolledClipView(tileScroll.contentView)
        }
    }

    var isFocused: Bool {
        let r = table.window?.firstResponder
        return r === table || r === tiles
    }

    // MARK: Settings

    /// The Settings page fills the card; the command bar, the list and the status line go.
    /// A page (Settings, Home, Disk usage) fills the card: the preview pane, its handle and the
    /// shelf go at once, not at the next layout (issue 439: the preview pane's text and edge
    /// showed through Settings).
    private func hideSidePanes() {
        [previewPane, previewHandle, shelfPane].forEach { $0.isHidden = true }
        card.needsLayout = true
    }

    /// Everything the file browser shows, hidden while a full-card page (Settings, Home, Disk usage) is up.
    private func hideBrowserViews() {
        ([commandBar, header, scroll, tileScroll, status, message, searchSpinner, privacyButton] as [NSView]
            + millerLeft + [millerNext, millerDivider]).forEach { $0.isHidden = true }
    }

    func showSettings(page: SettingsPage? = nil) {
        setLoadingHold(false)
        selectFirstIn = nil
        renaming = nil
        displayedFolder = nil
        url = nil
        homeView?.isHidden = true
        diskView?.isHidden = true
        downloadsView?.isHidden = true
        let v = settingsView ?? SettingsView()
        if settingsView == nil {
            settingsView = v
            card.addSubview(v)
        }
        v.frame = card.bounds
        v.isHidden = false
        if let page { v.show(page) }
        hideBrowserViews()
        hideSidePanes()
        selectionChanged()
    }

    /// The Home page fills the card, as Settings does.
    func showHome() {
        setLoadingHold(false)
        selectFirstIn = nil
        displayedFolder = nil
        url = nil
        archive = nil
        settingsView?.isHidden = true
        diskView?.isHidden = true
        downloadsView?.isHidden = true
        let v = homeView ?? HomeView()
        if homeView == nil {
            homeView = v
            v.onOpenFolder = { [weak self] url in self?.onOpenFolder?(url) }
            v.onOpenInNewTab = { [weak self] url in self?.onOpenInNewTab?(url) }
            v.onDiskUsage = { [weak self] url in self?.onDiskUsage?(url) }
            v.scroll.onSwipe = onSwipe
            v.scroll.canSwipe = canSwipe
            card.addSubview(v)
        }
        v.frame = card.bounds
        v.isHidden = false
        hideBrowserViews()
        hideSidePanes()
        selectionChanged()
    }

    func reloadHome() { homeView?.reload() }

    /// HyperDownload's page fills the card, as Settings does.
    func showDownloads() {
        setLoadingHold(false)
        selectFirstIn = nil
        displayedFolder = nil
        url = nil
        archive = nil
        settingsView?.isHidden = true
        homeView?.isHidden = true
        diskView?.isHidden = true
        let v = downloadsView ?? DownloadsPageView()
        if downloadsView == nil {
            downloadsView = v
            card.addSubview(v)
        }
        v.frame = card.bounds
        v.isHidden = false
        v.start()
        hideBrowserViews()
        hideSidePanes()
        selectionChanged()
    }

    /// The disk usage page for `root` fills the card; returns the walk (the tab keeps it).
    func showDiskUsage(_ root: URL, scan: DiskScan?, onRescan: @escaping (DiskScan) -> Void) -> DiskScan {
        setLoadingHold(false)
        selectFirstIn = nil
        displayedFolder = nil
        url = nil
        archive = nil
        settingsView?.isHidden = true
        homeView?.isHidden = true
        downloadsView?.isHidden = true
        let v = diskView ?? DiskUsageView()
        if diskView == nil {
            diskView = v
            v.onShowInFolder = { [weak self] u in self?.onShowInFolder?(u) }
            v.onOpenInNewTab = { [weak self] u in self?.onOpenInNewTab?(u) }
            v.onTrash = { [weak self, weak v] u in self?.trash([u]) { _ in v?.restart() } }
            card.addSubview(v)
        }
        v.onRescan = onRescan
        v.frame = card.bounds
        v.isHidden = false
        hideBrowserViews()
        hideSidePanes()
        selectionChanged()
        return v.show(root, scan: scan)
    }

    /// Opens an item's folder with it selected.
    var onShowInFolder: ((URL) -> Void)?
    /// The disk usage page for a folder.
    var onDiskUsage: ((URL) -> Void)?

    private func hideSettings() {
        let pages = [settingsView as NSView?, homeView as NSView?, diskView as NSView?, downloadsView as NSView?].compactMap { $0 }.filter { !$0.isHidden }
        guard !pages.isEmpty else { return }
        pages.forEach { $0.isHidden = true }
        commandBar.isHidden = false
        status.isHidden = false
        applyViewMode()
        card.needsLayout = true
    }

    /// A setting changed (`key` as in AppSettings).
    func apply(settingKey key: String) {
        switch key {
        case "sortKey", "descending":
            sort(by: AppSettings.sortKey, ascending: !AppSettings.descending)
        case "rememberedSort":
            // a sort chosen in another pane or window: this list follows when its folder opens with it too
            guard let url, url.isFileURL, archive == nil else { return }
            let was = (sortKey, ascending)
            prepareLayout(for: url)
            guard was != (sortKey, ascending) else { return }
            header.sortKey = sortKey
            header.ascending = ascending
            rearrange()
        case "foldersFirst":
            foldersFirst = AppSettings.foldersFirst
            rearrange()
        case "showHidden":
            showHidden = AppSettings.showHidden
        case "packageExtensions":
            if folder != nil { reloadItems() }
            for column in millerLeft + [millerNext] { column.documentView?.needsDisplay = true }
        case "hoverDetails", "detailsThumbnails", "autoFolderSizes", "folderSizesAtDriveTop", "folderSizesOnNetwork":
            if folder != nil { reloadItems() }
            placeListLens(animated: false)
        case "alternatingRows":
            if folder != nil { reloadItems() }
            placeListLens(animated: false)
            table.needsDisplay = true
            scroll.needsDisplay = true
            for column in millerLeft + [millerNext] { column.documentView?.needsDisplay = true }
            tiles.needsDisplay = true
        case "extendAlternatingRows":
            table.needsDisplay = true
            scroll.needsDisplay = true
            for column in millerLeft + [millerNext] { column.documentView?.needsDisplay = true }
            tiles.needsDisplay = true
        case "tileNameLines", "videoBadge":
            tileSizeChanged()
        case "toolbarCommands":
            commandBar.reloadCustom()
        case "showSystemFiles":
            setShowSystemFiles(show: AppSettings.showSystemFiles)
            rearrange()
        case "viewMode":
            if settingsView?.isHidden ?? true {
                setViewMode(AppSettings.defaultView, byHand: false)
            } else {
                viewMode = AppSettings.defaultView
            }
        case "columns":
            rebuildColumns()
            if let url { loadColumnData(url) }
            applyColumnWidths()
            reloadItems()
        case "columnViewStartAtFolder":
            updateMillerColumns()
        case "groupBy":
            groupBy = AppSettings.groupBy
            rearrange()
            rememberLayout()
        case "showScrollBars":
            applyScrollBars()
        case "previewDetails":
            previewPane.needsLayout = true
        case "statusBarSpace": updateSpace()
        case "showCommandBar", "showStatusBar", "previewPosition", "toolbarHidden", "toolbarAdded":
            commandBar.needsLayout = true
            card.needsLayout = true
        case "listBackground", "listImage", "listImageVisibility":
            card.applyBackground()
        case "compactItems":
            table.rowHeight = Metrics.rowHeight
            listLens.cornerRadius = Metrics.rowHeight / 2
            tileSizeChanged()
            reloadItems()
            placeListLens(animated: false)
        case "accent", "theme", "material", "surfaceWash":
            listLens.applyAppearance()
            if folder != nil { reloadItems() }
            placeListLens(animated: false)
            scroll.needsDisplay = true
        case "fontFamily", "textPercent":
            table.rowHeight = Metrics.rowHeight
            reloadItems()
            scroll.needsDisplay = true
            card.needsLayout = true
        case "dateStyle", "decimalSizes":
            applyColumnWidths()
            if folder != nil { reloadItems() }
        default:
            // formats, thumbnails and colours: what is on screen is drawn again
            if folder != nil { reloadItems() }
        }
    }

    // MARK: showing a folder

    func show(_ folder: Folder, at url: URL, selecting names: [String], scrollTo y: CGFloat? = nil, archive: ArchiveView? = nil) {
        setLoadingHold(false)
        let same = self.url == url
        // another folder: a rename left open here is over (its cell is reset when reused)
        if !same { renaming = nil }
        // the same folder with other rows (a copy into it ended, say): the name typed so far goes to its own file,
        // before another one takes that row. (In an archive a rename goes by the member's name, not the row.)
        if self.archive == nil { endRename(commit: true) }
        displayedFolder = folder
        self.url = url
        self.archive = archive
        if isGathered != columnsGathered || isCloudFolder != columnsCloud { rebuildColumns() }
        arrange(folder)
        hideSettings()
        loadColumnData(url, same: same)
        message.isHidden = true
        searchSpinner.stopAnimation(nil)
        searchSpinner.isHidden = true
        if card.subviews.contains(privacyButton) { privacyButton.isHidden = true }
        header.sortKey = sortKey
        header.ascending = ascending
        if !same { ThumbnailCache.shared.forget(under: url.path) }
        applyColumnWidths()
        reloadItems()
        // the table takes its new height now, not at the next layout: a list that got shorter
        // later would keep the old distance from its bottom, rows far below an empty view
        // (an archive opened from far down a long folder showed nothing)
        if viewMode == .details || viewMode == .columns { table.tile() }
        adaptLayout(for: url)
        updateMillerColumns()
        if !same {
            refreshGit()
            // (another volume's number must not stand here until this one answers)
            status.space = ""
        }
        updateSpace()
        var rows = IndexSet(names.compactMap { folder.rowOf(name: $0).map(Int.init) })
        if let target = selectFirstIn, target.standardizedFileURL.path == url.standardizedFileURL.path || !same {
            selectFirstIn = nil
            if rows.isEmpty, target.standardizedFileURL.path == url.standardizedFileURL.path, viewMode == .columns, let first = (0..<Int(folder.count())).first(where: { !foldedRows.contains($0) }) {
                rows = [first]
            }
        }
        selectRows(rows, scrollToFirst: y == nil)
        if let y {
            // the place it was at, kept within the list as it is now: a list that got shorter, or a
            // place taken mid-bounce, must not leave empty space above the first row
            let clip = (viewMode == .details ? scroll : tileScroll).contentView
            clip.superview?.layoutSubtreeIfNeeded()
            let place = clip.constrainBoundsRect(NSRect(origin: NSPoint(x: 0, y: y), size: clip.bounds.size)).origin
            clip.scroll(to: place)
            (viewMode == .details ? scroll : tileScroll).reflectScrolledClipView(clip)
        } else if rows.isEmpty && !same {
            scrollToTop()
        }
        selectionChanged()
    }

    /// Under the message when the folder couldn't be read for want of permission.
    private lazy var privacyButton: NSButton = {
        let b = ClosureButton(title: String(localized: "Open Privacy Settings")) { TrashBin.openPrivacySettings() }
        b.bezelStyle = .push
        b.isHidden = true
        // The transparent file scroll views still hit-test, so the button must sit above them.
        card.addSubview(b, positioned: .above, relativeTo: nil)
        return b
    }()

    private func layoutPrivacyButton() {
        guard !privacyButton.isHidden else { return }
        privacyButton.sizeToFit()
        privacyButton.frame.origin = NSPoint(x: message.frame.midX - privacyButton.frame.width / 2, y: message.frame.maxY + 8)
    }

    /// Keep drawing the old rows, but stop exposing their model to commands immediately.
    func holdWhileLoading() {
        guard !card.blocksFileInteraction else { return }
        setLoadingHold(true)
        url = nil
        archive = nil
        endRename(commit: false)
        cancelClickRename()
        updateCommands()
        refreshQuickLook()
        updatePreview()
    }

    private func setLoadingHold(_ held: Bool) {
        card.blocksFileInteraction = held
        card.alphaValue = held ? 0.7 : 1
    }

    func showLoading() {
        setLoadingHold(false)
        // Preserve selectFirstIn for the requested folder once its contents arrive.
        renaming = nil
        displayedFolder = nil
        archive = nil
        self.url = nil
        hideSettings()
        reloadItems()
        (millerLeft + [millerNext]).forEach { $0.show(nil, showHidden: showHidden) }
        if card.subviews.contains(privacyButton) { privacyButton.isHidden = true }
        status.performance = ""
        message.stringValue = String(localized: "Loading…")
        message.isHidden = false
        searchSpinner.stopAnimation(nil)
        searchSpinner.isHidden = true
        card.needsLayout = true
        selectionChanged()
    }

    /// A search is walking the folders (`on`) or has finished: the status bar's arc turns, and while
    /// nothing is found yet the empty list says "Searching…" with a wheel (or "Nothing found").
    func showSearching(_ on: Bool) {
        status.searching = on
        let empty = (displayedFolder?.count() ?? 0) == 0
        if on && empty {
            message.stringValue = String(localized: "Searching…")
            message.isHidden = false
            searchSpinner.isHidden = false
            searchSpinner.startAnimation(nil)
        } else {
            searchSpinner.stopAnimation(nil)
            searchSpinner.isHidden = true
            if !on, empty, url?.scheme == "rustyfiles", url?.path == "search" {
                message.stringValue = String(localized: "Nothing found")
                message.isHidden = false
            }
        }
    }

    func show(error text: String, at url: URL, needsAccess: Bool) {
        setLoadingHold(false)
        selectFirstIn = nil
        defer {
            privacyButton.isHidden = !needsAccess
            layoutPrivacyButton()
        }
        displayedFolder = nil
        archive = nil
        self.url = url
        hideSettings()
        reloadItems()
        (millerLeft + [millerNext]).forEach { $0.show(nil, showHidden: showHidden) }
        message.stringValue = text
        message.isHidden = false
        searchSpinner.stopAnimation(nil)
        searchSpinner.isHidden = true
        selectionChanged()
    }

    var scrollY: CGFloat { (viewMode == .details ? scroll : tileScroll).contentView.bounds.origin.y }

    func focus() { table.window?.makeFirstResponder(viewMode.isGrid ? tiles : table) }

    private func rearrange() {
        guard let folder else { return }
        // the rows change places: the name typed so far goes to its own file first
        endRename(commit: true)
        // by item, not name: two search results can share a name (#1975)
        let keep = folder.itemsAt(rows: selectedRows.map { UInt32($0) })
        arrange(folder)
        reloadItems()
        let rows = IndexSet(folder.rowsOfItems(items: keep).map(Int.init))
        selectRows(rows, scrollToFirst: true)
        selectionChanged()
    }

    func sort(by col: ListColumn, ascending asc: Bool? = nil) {
        if let asc {
            sortKey = col
            ascending = asc
        } else if col == sortKey {
            ascending.toggle()
        } else {
            sortKey = col
            ascending = col.startsAscending
        }
        header.sortKey = sortKey
        header.ascending = ascending
        rearrange()
        rememberLayout()
        rememberSortOrder()
    }

    /// Layout > Remember the sort order: written for the folder, or for every folder. (Written to the
    /// preferences directly: the settings' own setters would sort again.)
    private func rememberSortOrder() {
        guard AppSettings.syncLayout, AppSettings.rememberSort, archive == nil, !(url.map { $0.scheme == "rustyfiles" } ?? true) else { return }
        if AppSettings.sortScope == "folder" {
            if let url { FolderSorts.set(url, sort: sortKey, ascending: ascending) }
        } else {
            UserDefaults.standard.set(sortKey.rawValue, forKey: "sortKey")
            UserDefaults.standard.set(!ascending, forKey: "descending")
        }
        // the lists already open took the sort when they opened: the other pane and the other windows follow now
        NotificationCenter.default.post(name: .rfSettingsChanged, object: nil, userInfo: ["key": "rememberedSort"])
    }

    /// Group by, from the Sort button or the folder's menu (ctx_menu.rs `group_items`): this
    /// folder's own when each folder keeps its layout, every folder's otherwise.
    func group(by g: AppSettings.GroupBy) {
        if AppSettings.syncLayout {
            AppSettings.groupBy = g
        } else {
            groupBy = g
        }
        rearrange()
        rememberLayout()
    }

    var selectedNames: [String] {
        guard let folder else { return [] }
        return selectedRows.compactMap { folder.item(row: UInt32($0))?.name }
    }

    var selectedURLs: [URL] {
        guard let folder else { return [] }
        return selectedRows.compactMap { folder.childPath(row: UInt32($0)).map(URL.init(fileURLWithPath:)) }
    }

    /// Puts the lens under the one selected row, or hides it.
    private func placeListLens(animated: Bool) {
        let rows = viewMode == .details ? table.selectedRowIndexes : []
        // with alternating row colours the clear lens is lost among the stripes: the row draws its
        // own selection (fill and pill) instead, as it does off glass (issue 1526)
        let lensRow = rows.count == 1 && AppSettings.isGlass && !AppSettings.alternatingRows ? rows.first! : -1
        table.enumerateAvailableRowViews { view, row in (view as? FileRowView)?.onLens = row == lensRow }
        guard lensRow >= 0, lensRow < table.numberOfRows else {
            listLens.isHidden = true
            return
        }
        var r = table.rect(ofRow: lensRow)
        if groupTitles[lensRow] != nil {
            r.origin.y += GroupMetrics.header
            r.size.height -= GroupMetrics.header
        }
        let box = NSRect(x: 6, y: r.minY, width: table.bounds.width - 6 - (6 + geometry.gutter), height: r.height)
        listLens.applyAppearance()
        listLens.move(to: box, animated: animated && !table.inLiveResize)
    }

    private func updateGalleryStage() {
        guard viewMode == .gallery else { return }
        guard let folder else { galleryStage.show(nil); return }
        guard let u: URL = selectedURLs.first else { galleryStage.show(nil); return }
        let vals = try? u.resourceValues(forKeys: [.isDirectoryKey, .fileSizeKey])
        let sz = vals?.isDirectory == true ? String(localized: "Folder") : ByteCountFormatter.string(fromByteCount: Int64(vals?.fileSize ?? 0), countStyle: .file)
        galleryStage.show(u, sizeText: sz)
    }

    private func selectionChanged() {
        if viewMode == .gallery { updateGalleryStage() }
        cancelClickRename()
        // Details and the active column share the same table and name cells.
        if AppSettings.selectionBoxes, !viewMode.isGrid {
            let sel = table.selectedRowIndexes
            table.enumerateAvailableRowViews { _, row in
                (self.table.view(atColumn: 0, row: row, makeIfNecessary: false) as? NameCellView)?.checked = sel.contains(row)
            }
        }
        placeListLens(animated: true)
        updateMillerNext()
        updateStatus()
        updateCommands()
        refreshQuickLook()
        updatePreview()
        onChange?()
    }

    /// The folders whose volume is being asked for its free space: a share that doesn't answer
    /// keeps one thread waiting, not one more for every change of the folder.
    private var askingSpace: Set<String> = []

    /// The free space of the volume the folder is on, in the status bar (issue 6074). Asked again
    /// with every listing, so it follows what is copied and deleted here.
    private func updateSpace() {
        guard AppSettings.statusBarSpace, AppSettings.showStatusBar, let url, url.isFileURL, archive == nil else {
            status.space = ""
            return
        }
        guard askingSpace.insert(url.path).inserted else { return }
        DispatchQueue.global(qos: .utility).async { [weak self] in
            let text = HomeView.spaceText(of: url)
            DispatchQueue.main.async {
                MainActor.assumeIsolated {
                    guard let self else { return }
                    self.askingSpace.remove(url.path)
                    // the pane went elsewhere meanwhile: that folder asks for itself
                    if self.url == url, AppSettings.statusBarSpace { self.status.space = text }
                }
            }
        }
    }

    private func updateStatus() {
        guard let folder else {
            status.count = ""
            status.selection = ""
            status.space = ""
            return
        }
        let n = isFolded ? groupCounts.values.reduce(0, +) : Int(folder.count())
        status.count = n == 1 ? String(localized: "1 item") : String(localized: "\(n) items")
        let rows = selectedRows
        guard !rows.isEmpty else {
            status.selection = ""
            return
        }
        var text = rows.count == 1 ? String(localized: "1 item selected") : String(localized: "\(rows.count) items selected")
        let files = rows.compactMap { folder.item(row: UInt32($0)) }.filter { !$0.isDir }
        if !files.isEmpty, !files.contains(where: \.unread) { text += "  " + formatSize(bytes: files.reduce(0) { $0 + $1.size }) }
        status.selection = text
    }

    func updateCommands() {
        let any = !selectedRows.isEmpty && folder != nil
        // an archive is read only here: what is in it can be opened, copied and extracted
        let writable = folder != nil && (archive == nil || archiveEditable)
        let here = writable && !isGathered
        commandBar.cut.isEnabled = any && writable
        commandBar.copy.isEnabled = any
        commandBar.rename.isEnabled = selectedRows.count == 1 && writable
        commandBar.share.isEnabled = any && writable
        commandBar.delete.isEnabled = any && writable
        commandBar.paste.isEnabled = archive != nil ? archiveEditable && Clipboard.hasFiles : here && Self.canPaste
        let inTrash = TrashBin.contains(url) && archive == nil
        commandBar.trashMode = inTrash
        commandBar.new.isEnabled = inTrash ? (folder?.count() ?? 0) > 0 : here
        commandBar.share.isEnabled = any && writable && !inTrash
        // what is inside an archive is no file on disk yet, and the Trash's items are on their way out
        let sendable = any && archive == nil && !inTrash
        commandBar.ferry.isEnabled = sendable
        commandBar.airdrop.isEnabled = sendable
        commandBar.properties.isEnabled = writable
        commandBar.preview.isEnabled = !pageShown
        commandBar.preview.isOn = previewShown
        let um = FileUndo.shared.manager
        commandBar.undo.isEnabled = um.canUndo
        commandBar.undo.toolTip = um.canUndo ? um.undoMenuItemTitle : String(localized: "Undo")
        commandBar.redo.isEnabled = um.canRedo
        commandBar.redo.toolTip = um.canRedo ? um.redoMenuItemTitle : String(localized: "Redo")
        let rows = Int(folder?.count() ?? 0)
        commandBar.selectAll.isEnabled = !pageShown && rows > 0 && selectedRows.count < rows
        commandBar.selectNone.isEnabled = !pageShown && !selectedRows.isEmpty
        commandBar.invertSelection.isEnabled = !pageShown && rows > 0
        commandBar.extensions.isOn = AppSettings.showExtensions
        commandBar.dualPane.isOn = isDualPane?() ?? false
        commandBar.shelf.isOn = shelfShown
        commandBar.view.icon = viewMode == .details ? "list" : "layout-grid"
        commandBar.showsGroups = groupsApply && !pageShown && !groupCounts.isEmpty
        let folded = allGroupsFolded
        commandBar.groups.icon = folded ? "chevrons-up-down" : "chevrons-down-up"
        commandBar.groups.toolTip = folded ? String(localized: "Expand all groups") : String(localized: "Collapse all groups")
    }

    // MARK: command bar

    private func wireCommandBar() {
        let b = commandBar
        b.reloadCustom()
        b.onCustom = { [weak self] i in self?.runQuickCommand(i) }
        b.newFolder.action = { [weak self] _ in self?.newFolder() }
        b.terminal.action = { [weak self] _ in if let u = self?.url { MenuActions.openInTerminal(u) } }
        b.hiddenItems.action = { _ in AppSettings.showHidden.toggle() }
        b.refresh.action = { [weak self] _ in self?.onRefresh?() }
        b.undo.action = { _ in FileUndo.shared.manager.undo() }
        b.redo.action = { _ in FileUndo.shared.manager.redo() }
        b.selectAll.action = { [weak self] _ in self?.selectAllItems() }
        b.selectNone.action = { [weak self] _ in self?.selectNoItems() }
        b.invertSelection.action = { [weak self] _ in self?.invertSelection() }
        b.extensions.action = { _ in AppSettings.showExtensions.toggle() }
        b.dualPane.action = { [weak self] _ in self?.onToggleDualPane?() }
        b.shelf.action = { [weak self] _ in self?.shelfShown.toggle() }
        // the context menu's "Send with Ferry" submenu, under the button, without AirDrop: that
        // is the button beside it (else this would be the Share button again)
        b.ferry.action = { [weak self] btn in
            guard let self, !self.selectedURLs.isEmpty else { return }
            let item = FerryMenu.make(for: self.selectedURLs, airdrop: false)
            guard let menu = item.submenu else { return }
            // a menu pops up on its own only once it is no item's submenu
            item.submenu = nil
            btn.pop(menu)
        }
        // the system's AirDrop window, which picks the device, as Finder's AirDrop button
        b.airdrop.action = { [weak self] _ in
            guard let self else { return }
            let urls = self.selectedURLs
            guard !urls.isEmpty, let airdrop = NSSharingService(named: .sendViaAirDrop), airdrop.canPerform(withItems: urls) else {
                NSSound.beep()
                return
            }
            airdrop.perform(withItems: urls)
        }
        b.groups.action = { [weak self] _ in self?.toggleAllGroups() }
        b.new.action = { [weak self] btn in
            if self?.commandBar.trashMode == true { return self?.emptyTrash() ?? () }
            let m = NSMenu()
            m.addItem(withTitle: String(localized: "Folder"), action: #selector(BrowserWindowController.newFolder(_:)), keyEquivalent: "")
            m.items.first?.image = Icons.menu("folder")
            btn.pop(m)
            _ = self
        }
        b.cut.action = { [weak self] _ in self?.cutItems() }
        b.copy.action = { [weak self] _ in self?.copyItems() }
        b.paste.action = { [weak self] _ in self?.pasteItems() }
        b.rename.action = { [weak self] _ in self?.beginRename() }
        b.preview.action = { [weak self] _ in self?.togglePreviewPane(nil) }
        b.properties.action = { [weak self] _ in self?.showProperties() }
        b.delete.action = { [weak self] _ in self?.trashSelected() }
        b.share.action = { [weak self] btn in
            guard let self else { return }
            NSSharingServicePicker(items: self.selectedURLs).show(relativeTo: btn.bounds, of: btn, preferredEdge: .minY)
        }
        b.sort.action = { [weak self] btn in
            guard let self else { return }
            let m = NSMenu()
            for col in ListColumn.allCases.filter(\.sortable) {
                let i = NSMenuItem(title: col.title, action: #selector(self.sortMenu(_:)), keyEquivalent: "")
                i.target = self
                i.representedObject = col.rawValue
                i.state = col == self.sortKey ? .on : .off
                m.addItem(i)
            }
            m.addItem(.separator())
            for (title, asc) in [(String(localized: "Ascending"), true), (String(localized: "Descending"), false)] {
                let i = NSMenuItem(title: title, action: #selector(self.sortDirection(_:)), keyEquivalent: "")
                i.target = self
                i.tag = asc ? 1 : 0
                i.state = self.ascending == asc ? .on : .off
                m.addItem(i)
            }
            m.addItem(.separator())
            let g = NSMenuItem(title: String(localized: "Group by"), action: nil, keyEquivalent: "")
            g.image = Icons.menu("list-tree")
            g.submenu = self.groupMenu().menu
            m.addItem(g)
            btn.pop(m)
        }
        b.view.action = { [weak self] btn in
            guard let self else { return }
            LayoutFlyout.show(from: btn, list: self)
        }
    }

    /// None, Type, Date modified, Size, Name; the current one is checked.
    func groupMenu() -> MenuBuilder {
        let m = MenuBuilder()
        for g in AppSettings.GroupBy.allCases {
            m.add(g == .none ? String(localized: "No grouping") : g.title, checked: g == groupBy) { [weak self] in self?.group(by: g) }
            if g == .none { m.separator() }
        }
        return m
    }

    @objc private func sortMenu(_ sender: NSMenuItem) {
        if let raw = sender.representedObject as? String, let col = ListColumn(rawValue: raw) { sort(by: col, ascending: col == sortKey ? ascending : col.startsAscending) }
    }

    @objc private func sortDirection(_ sender: NSMenuItem) { sort(by: sortKey, ascending: sender.tag == 1) }

    // MARK: file operations

    func cutItems() {
        Clipboard.put(selectedURLs, cut: true)
        updateCommands()
    }

    func copyItems() {
        if let archive {
            return extractSelected(from: archive) { urls in Clipboard.put(urls, cut: false) }
        }
        Clipboard.put(selectedURLs, cut: false)
        updateCommands()
    }

    /// The paths inside the archive of the selected rows.
    private func selectedInner(_ archive: ArchiveView) -> [String] {
        guard let folder else { return [] }
        return selectedRows.compactMap { folder.item(row: UInt32($0)).map { archive.place.child($0.name) } }
    }

    /// Writes the selected members of the archive into a scratch folder, then hands their
    /// new files to `done` (to open, preview or copy them).
    /// `preview`: a copy the user did not ask for (Quick Look), which stops at a size limit.
    private func extractSelected(from archive: ArchiveView, preview: Bool = false, done: @escaping ([URL]) -> Void) {
        let inner = selectedInner(archive)
        guard !inner.isEmpty else { return }
        let a = archive.archive
        run {
            let dest = ArchiveStore.scratchFolder()
            _ = try preview ? a.extractForPreview(innerPaths: inner, dest: dest.path) : a.extract(innerPaths: inner, dest: dest.path)
            return inner.map { dest.appendingPathComponent($0) }
        } done: { done($0) }
    }

    /// Extracts the selected members (or, with none selected, the whole archive) into `dest`
    /// and opens that folder.
    func extractArchive(_ archive: ArchiveView, to dest: URL, onlySelected: Bool) {
        let inner = onlySelected ? selectedInner(archive) : []
        let a = archive.archive
        ArchiveWork.run(String(localized: "Extracting \(archive.place.archive.lastPathComponent) to \(dest.lastPathComponent)"), folder: dest,
                        { _ = try a.extractWatched(innerPaths: inner, dest: dest.path, watch: $0) },
                        done: { [weak self] in self?.onOpenFolder?(dest) }, failed: { [weak self] in self?.onError?($0) })
    }

    /// Asks where to extract, then extracts there.
    func chooseAndExtract(_ work: @escaping (URL) -> Void) {
        let panel = NSOpenPanel()
        panel.canChooseFiles = false
        panel.canChooseDirectories = true
        panel.canCreateDirectories = true
        panel.prompt = String(localized: "Extract")
        guard let window = card.window else { return }
        panel.beginSheetModal(for: window) { response in
            if response == .OK, let url = panel.url { work(url) }
        }
    }

    /// Pastes here, or into `target` (a folder that was right-clicked).
    func pasteItems(into target: URL? = nil, forceMove: Bool = false) {
        guard let dest = target ?? url else { return }
        if archive != nil {
            guard !forceMove else { return }
            // into the archive: a copy of the files on the clipboard (a cut stays where it is)
            let pb = NSPasteboard.general
            if let urls = pb.readObjects(forClasses: [NSURL.self], options: [.urlReadingFileURLsOnly: true]) as? [URL] { addToArchive(urls) }
            return
        }
        guard let (urls, move) = Clipboard.take() else {
            if !forceMove { pasteAsFile(into: dest) }
            return
        }
        transfer(urls, into: dest, kind: (move || forceMove) ? .move : .copy, selectHere: target == nil)
    }

    /// Text or a picture on the clipboard (no files): a new file with it, "Pasted text.txt"
    /// or "Pasted picture.png", as on Windows; it is selected for renaming.
    func pasteAsFile(into dest: URL) {
        let pb = NSPasteboard.general
        var data: Data?
        var name = "", ext = ""
        if let image = NSImage(pasteboard: pb), pb.availableType(from: [.png, .tiff]) != nil,
            let tiff = image.tiffRepresentation, let png = NSBitmapImageRep(data: tiff)?.representation(using: .png, properties: [:])
        {
            data = png
            name = String(localized: "Pasted picture")
            ext = "png"
        } else if let text = pb.string(forType: .string), HyperDownload.isLink(text), HyperDownload.isInstalled {
            // a link and no files: HyperDownload offers to download it here
            return HyperDownload.offerPastedLink(text.trimmingCharacters(in: .whitespacesAndNewlines), into: dest)
        } else if let text = pb.string(forType: .string), !text.isEmpty {
            data = Data(text.utf8)
            name = String(localized: "Pasted text")
            ext = "txt"
        }
        guard let data else { return }
        run { [name, ext] in
            let target = FileOps.unique(name, ext: ext, in: dest)
            try data.write(to: target, options: .withoutOverwriting)
            return target
        } done: { [weak self] made in
            FileUndo.shared.record(.trash([made]), title: String(localized: "Paste"))
            self?.reloadSelecting([made.lastPathComponent], rename: true)
        }
    }

    /// Something to paste: files, or text or a picture to make a file of.
    static var canPaste: Bool {
        let pb = NSPasteboard.general
        return Clipboard.hasFiles || pb.availableType(from: [.string, .png, .tiff]) != nil
    }

    /// File › Duplicate (⌘D): a copy of each selected item beside it, "name - Copy".
    func duplicateSelected() {
        guard let url, archive == nil, !selectedURLs.isEmpty else { return }
        transfer(selectedURLs, into: url, kind: .copy, selectHere: true)
    }

    /// Copies or moves `urls` into `dest` with progress, conflicts asked, undo recorded.
    func transfer(_ urls: [URL], into dest: URL, kind: Transfer.Kind, selectHere: Bool) {
        Transfer(kind, urls, into: dest).start(window: card.window) { [weak self] made in
            if selectHere { self?.reloadSelecting(made.map(\.lastPathComponent)) }
        }
    }

    func newFolder() {
        guard let url else { return }
        run { try FileOps.newFolder(in: url) } done: { [weak self] made in
            FileUndo.shared.record(.trash([made]), title: String(localized: "New Folder"))
            self?.reloadSelecting([made.lastPathComponent], rename: true)
        }
    }

    func trashSelected() {
        if archive != nil { return deleteFromArchive() }
        let urls = selectedURLs
        guard !urls.isEmpty else { return }
        // in the Trash, "delete" is for good, asked first
        if TrashBin.contains(url) { return deleteImmediately(urls) }
        if AppSettings.confirmDelete == .always, !Self.confirmTrash(urls) { return }
        // the row after the last one goes away keeps the cursor near where it was
        let next = (selectedRows.last ?? 0) + 1
        let after = folder.flatMap { f in next < Int(f.count()) ? f.item(row: UInt32(next))?.name : nil }
        trash(urls) { [weak self] _ in self?.reloadSelecting(after.map { [$0] } ?? []) }
    }

    /// Moves `urls` to the Trash and shows an error. `then` runs with what was moved, and with nothing after deleting for good.
    func trash(_ urls: [URL], then: @escaping ([(from: URL, to: URL)]) -> Void = { _ in }) {
        run { FileOps.trashKeepingNoTrash(urls) } done: { [weak self] r in
            if !r.moved.isEmpty {
                FileUndo.shared.record(.moves(r.moved), title: String(localized: "Move to Trash"))
                then(r.moved)
            }
            if let e = r.error { self?.onError?(e.localizedDescription) }
            // on a volume without a Trash (an SMB share): offered for deleting for good, as Finder does
            if !r.noTrash.isEmpty { self?.offerDeleteForGood(r.noTrash) { then([]) } }
        }
    }

    /// Runs `work` off the main thread; errors are shown (after `failed`), the result goes to `done`.
    func run<T: Sendable>(_ work: @escaping @Sendable () throws -> T, failed: @escaping () -> Void = {}, done: @escaping (T) -> Void) {
        Task.detached(priority: .userInitiated) {
            let result = Result { try work() }
            await MainActor.run { [weak self] in
                switch result {
                case .success(let v): done(v)
                case .failure(let e):
                    failed()
                    self?.onError?(e.localizedDescription)
                }
            }
        }
    }

    /// Asks the window to list the folder again, then selects `names` (and renames the first).
    var onReload: (([String], Bool) -> Void)?

    private func reloadSelecting(_ names: [String], rename: Bool = false) { onReload?(names, rename) }

    /// The Layout flyout's tile size changed: the grid's cells follow.
    /// Bigger or smaller icons (⌘+ / ⌘−, a pinch, ⌘ with the wheel; folder_view.rs `zoom`):
    /// another layout grows into Tiles at their smallest, Tiles step through their sizes,
    /// and the smallest Tiles shrink back into Details.
    func zoom(_ delta: Int) {
        guard !pageShown else { return }
        let size = TileMetrics.size
        if viewMode != .tiles {
            guard delta > 0 else { return }
            UserDefaults.standard.set(0, forKey: "tileSize")
            setViewMode(.tiles)
            return
        }
        if delta < 0 && size == 0 { return setViewMode(.details) }
        let n = min(max(size + delta, 0), TileMetrics.sizes.count - 1)
        guard n != size else { return }
        UserDefaults.standard.set(n, forKey: "tileSize")
        tileSizeChanged()
    }

    /// Settings › Select on hover: the row the pointer rested on is selected; with ⌘ held it
    /// joins the selection, with ⇧ the selection runs from the last one to it (Explorer's
    /// "point to select", Windows issue 101).
    func hoverSelect(_ row: Int) {
        guard !card.blocksFileInteraction, !foldedRows.contains(row), !selectedRows.contains(row) else { return }
        let mods = NSEvent.modifierFlags
        var rows = IndexSet(integer: row)
        if mods.contains(.shift), let anchor = hoverAnchor ?? selectedRows.first {
            rows = IndexSet(integersIn: min(anchor, row)...max(anchor, row))
        } else if mods.contains(.command) {
            rows = IndexSet(selectedRows).union(rows)
        }
        if !mods.contains(.shift) { hoverAnchor = row }
        selectRows(rows, scrollToFirst: false)
        selectionChanged()
    }

    /// A pinch on the trackpad zooms one step each time it has opened or closed far enough.
    func pinched(_ event: NSEvent) {
        if event.phase == .began { pinch = 0 }
        pinch += event.magnification
        if abs(pinch) >= 0.3 {
            zoom(pinch > 0 ? 1 : -1)
            pinch = 0
        }
    }

    /// ⌘ with the wheel zooms instead of scrolling; false: an ordinary scroll.
    func commandScrolled(_ event: NSEvent) -> Bool {
        guard event.modifierFlags.contains(.command) else { return false }
        // (with ⇧ held a mouse wheel turns into a sideways scroll)
        let dy = event.scrollingDeltaY != 0 ? event.scrollingDeltaY : event.scrollingDeltaX
        pinch += dy * (event.hasPreciseScrollingDeltas ? 0.01 : 0.1)
        if abs(pinch) >= 0.3 {
            let step = pinch > 0 ? 1 : -1
            pinch = 0
            if AppSettings.wheelLayouts && !event.modifierFlags.contains(.shift) {
                stepLayout(-step)
            } else if AppSettings.wheelLayouts {
                if viewMode == .tiles { zoom(step) }
            } else {
                zoom(step)
            }
        }
        return true
    }

    /// The next (or previous) layout, in the order Windows steps through them.
    func stepLayout(_ delta: Int) {
        guard !pageShown else { return }
        let order: [ViewMode] = [.details, .list, .cards, .tiles, .columns, .gallery]
        let i = order.firstIndex(of: viewMode) ?? 0
        let n = min(max(i + delta, 0), order.count - 1)
        if n != i { setViewMode(order[n]) }
    }

    func tileSizeChanged() {
        // the pictures are asked for again at the new size
        ThumbnailCache.shared.clear()
        applyViewMode()
        if viewMode == .tiles { tiles.reloadData() }
    }

    /// Adds the selected items to the shelf, and shows it.
    func addToShelf() {
        guard archive == nil, ShelfStore.add(selectedURLs) > 0 || !selectedURLs.isEmpty else { return }
        shelfShown = true
    }

    /// Bulk rename for the selected items (those in the folder of the first one).
    func bulkRename() {
        let urls = selectedURLs
        guard urls.count > 1 else { return }
        BulkRenameSheet.show(urls, over: table.window) { [weak self] names in
            if !names.isEmpty { self?.reloadSelecting(names) }
        }
    }

    /// "Create archive…": the dialog, then the archive in the background.
    func createArchive(_ urls: [URL]) {
        guard let c = CreateArchiveDialog.ask(for: urls) else { return }
        ArchiveWork.compress(urls, to: c.dest, format: c.format, level: c.level, password: c.password, volumeSize: c.volumeSize, dictSize: c.dictSize,
                             done: { [weak self] in self?.reloadSelecting([$0.lastPathComponent]) }, failed: { [weak self] in self?.onError?($0) })
    }

    // MARK: rename

    // AppKit reports UTF-16 ranges. Count user-perceived characters between filenames.
    struct RenamePosition {
        let distance: Int
        let fromEnd: Bool
        let inExtension: Bool

        static func stem(_ value: String, directory: Bool) -> String {
            let part = (value as NSString).deletingPathExtension
            return directory || part.isEmpty ? value : part
        }

        init(_ text: String, utf16: Int, directory: Bool, fromEnd: Bool) {
            let stem = Self.stem(text, directory: directory)
            let beyond = utf16 > stem.utf16.count
            let part = beyond ? text : stem
            let limit = min(max(0, utf16), part.utf16.count)
            var column = 0, units = 0
            for character in part {
                units += String(character).utf16.count
                if units > limit { break }
                column += 1
            }
            self.fromEnd = fromEnd
            self.inExtension = beyond
            self.distance = fromEnd ? part.count - column : column
        }

        func offset(in text: String, directory: Bool) -> Int {
            let part = inExtension ? text : Self.stem(text, directory: directory)
            let n = min(part.count, distance)
            return part.prefix(fromEnd ? part.count - n : n).utf16.count
        }
    }

    private struct RenameStep {
        let directory: URL
        let name: String
        let position: RenamePosition
    }
    private var pendingStep: RenameStep?
    private var renaming: (row: Int, original: String)?
    /// A name is being edited in the list.
    var isRenaming: Bool { renaming != nil }

    /// The name field of row `row` in the view that is showing.
    func nameField(_ row: Int, make: Bool) -> NSTextField? {
        switch viewMode {
        case .details, .columns:
            return (table.view(atColumn: 0, row: row, makeIfNecessary: make) as? NameCellView)?.textField
        case .tiles, .cards, .list, .gallery:
            let path = gridPath(row)
            if make { tiles.scrollToItems(at: [path], scrollPosition: .nearestHorizontalEdge) }
            return (tiles.item(at: path) as? TileItem)?.tile.label
        }
    }

    /// The rename a click on the selected item's name starts once the double-click time is over
    /// (a second click opens the item instead); anything else done meanwhile cancels it.
    private var clickRename: DispatchWorkItem?
    func scheduleClickRename(row: Int) {
        cancelClickRename()
        let work = DispatchWorkItem { [weak self] in
            MainActor.assumeIsolated {
                guard let self, self.renaming == nil, self.selectedRows == [row], self.table.window?.isKeyWindow == true else { return }
                self.beginRename()
            }
        }
        clickRename = work
        DispatchQueue.main.asyncAfter(deadline: .now() + NSEvent.doubleClickInterval + 0.05, execute: work)
    }
    /// Whether a plain click on `row` opens it (Files › Open items with a single click).
    func opensOnSingleClick(row: Int) -> Bool {
        guard AppSettings.singleClick != .never, let item = folder?.item(row: UInt32(row)) else { return false }
        return AppSettings.singleClick == .always || (item.isDir && !display.isPackage(item))
    }

    func cancelClickRename() {
        clickRename?.cancel()
        clickRename = nil
    }

    func beginRename() {
        let step = pendingStep
        pendingStep = nil
        // several items: the bulk rename (bulk_rename.rs), as F2 does on Windows
        if selectedRows.count > 1, archive == nil { return bulkRename() }
        if archive != nil, !archiveEditable { return }
        guard let folder, selectedRows.count == 1, let row = selectedRows.first,
            let item = folder.item(row: UInt32(row))
        else { return }
        if viewMode == .details { table.scrollRowToVisible(row) }
        guard let field = nameField(row, make: true) else { return }
        renaming = (row, item.name)
        field.stringValue = item.name
        field.isEditable = true
        field.isSelectable = true
        field.isBordered = true
        field.drawsBackground = true
        field.backgroundColor = Palette.of(table).cardBg
        field.delegate = self
        // the name cell gives an editable field its height before the editor takes it
        field.superview?.needsLayout = true
        field.superview?.layoutSubtreeIfNeeded()
        table.window?.makeFirstResponder(field)
        // the name without its extension is selected, as on Windows
        if let step, step.directory == url, step.name == item.name, viewMode == .details {
            let at = step.position.offset(in: item.name, directory: item.isDir)
            field.currentEditor()?.selectedRange = NSRange(location: at, length: 0)
        } else {
            let stem = RenamePosition.stem(item.name, directory: item.isDir)
            field.currentEditor()?.selectedRange = NSRange(location: 0, length: stem.utf16.count)
        }
    }

    /// A name back to a label: not editable, no frame. A rename that ended without endRename
    /// (the list reloaded or another folder opened meanwhile) left its field editable, and
    /// table and grid reuse their cells, so another item later showed a text cursor and took
    /// a double-click as the start of an edit instead of opening (issue 439).
    private static func plainLabel(_ field: NSTextField) {
        guard field.isEditable || field.isSelectable || field.isBordered || field.drawsBackground || field.delegate != nil else { return }
        field.abortEditing()
        field.isEditable = false
        field.isSelectable = false
        field.isBordered = false
        field.drawsBackground = false
        field.delegate = nil
        field.superview?.needsLayout = true
    }

    /// The name an item still has, after a rename that failed: the list kept showing the refused
    /// one. (Not if the folder was listed again meanwhile, or the name is being edited again.)
    private func showName(_ original: String, row: Int) {
        guard renaming?.row != row, folder?.item(row: UInt32(row))?.name == original else { return }
        nameField(row, make: false)?.stringValue = display.name(original: original)
    }

    private func stepRename(_ editor: NSTextView, down: Bool, fromEnd: Bool) -> Bool {
        guard let edit = renaming, viewMode == .details, archive == nil, !isGathered,
              let folder, let url, let original = folder.item(row: UInt32(edit.row)),
              original.name == edit.original, !editor.hasMarkedText() else { return false }
        let range = editor.selectedRange()
        if range.length != 0 {
            editor.setSelectedRange(NSRange(location: down ? NSMaxRange(range) : range.location, length: 0))
            return true
        }
        let stride = down ? 1 : -1
        var row = edit.row + stride
        while foldedRows.contains(row) { row += stride }
        guard row >= 0, row < Int(folder.count()), let target = folder.item(row: UInt32(row)) else { return true }
        let value = editor.string
        let next = RenameStep(directory: url, name: target.name,
                              position: RenamePosition(value, utf16: range.location, directory: original.isDir, fromEnd: fromEnd))
        let clean = value.trimmingCharacters(in: .whitespaces)
        guard !clean.isEmpty else { NSSound.beep(); return true }
        if clean == edit.original {
            endRename(commit: false)
            selectRows(IndexSet(integer: row), scrollToFirst: true)
            pendingStep = next
            beginRename()
        } else {
            // Do not advance on a failed rename. Identify the neighbour by name after the sort changes.
            endRename(commit: true, movingTo: next, editorValue: value)
        }
        return true
    }

    private func endRename(commit: Bool, movingTo step: RenameStep? = nil, editorValue: String? = nil) {
        guard let (row, original) = renaming else { return }
        renaming = nil
        guard let field = nameField(row, make: false) else { return }
        let newName = (editorValue ?? field.stringValue).trimmingCharacters(in: .whitespaces)
        Self.plainLabel(field)
        focus()
        guard commit, !newName.isEmpty, newName != original, let url else {
            field.stringValue = display.name(original: original)
            return
        }
        // still being copied here: the copy would go on under the old name
        if archive == nil, Transfer.stillArriving(url.appendingPathComponent(original)) {
            field.stringValue = display.name(original: original)
            let a = NSAlert()
            a.messageText = original
            a.informativeText = String(localized: "This item is still being copied. Rename it when the copy is done.")
            a.runModal()
            return
        }
        if archive != nil {
            let from = memberPath(original)
            editArchive { try $0.rename(from: from, toName: newName) } failed: { [weak self] in self?.showName(original, row: row) }
            return
        }
        let from = folder?.childPath(row: UInt32(row)).map(URL.init(fileURLWithPath:)) ?? url.appendingPathComponent(original)
        let oldExt = (original as NSString).pathExtension, newExt = (newName as NSString).pathExtension
        let isFile = !((try? from.resourceValues(forKeys: [.isDirectoryKey]).isDirectory) ?? false)
        if isFile, AppSettings.warnExtensionChange, oldExt.lowercased() != newExt.lowercased() {
            let alert = NSAlert()
            alert.messageText = newExt.isEmpty
                ? String(localized: "Remove the extension “.\(oldExt)”?")
                : String(localized: "Change the extension to “.\(newExt)”?")
            alert.informativeText = String(localized: "If you change it, the file may open in another app, or not at all.")
            alert.addButton(withTitle: newExt.isEmpty ? String(localized: "Remove") : String(localized: "Use .\(newExt)"))
            alert.addButton(withTitle: oldExt.isEmpty ? String(localized: "Cancel") : String(localized: "Keep .\(oldExt)"))
            if alert.runModal() != .alertFirstButtonReturn {
                if !oldExt.isEmpty, oldExt.lowercased() != newExt.lowercased() {
                    // keep the old extension: the new name with it
                    let stem = newExt.isEmpty ? newName : (newName as NSString).deletingPathExtension
                    let kept = stem + "." + oldExt
                    if kept != original {
                        run { try FileOps.rename(from, to: kept) } done: { [weak self] made in
                            FileUndo.shared.record(.moves([(from: made, to: from)]), title: String(localized: "Rename"))
                            self?.reloadSelecting([made.lastPathComponent])
                        }
                    }
                }
                field.stringValue = display.name(original: original)
                return
            }
        }
        run { try FileOps.rename(from, to: newName) } failed: { [weak self] in self?.showName(original, row: row) } done: { [weak self] made in
            FileUndo.shared.record(.moves([(from: made, to: from)]), title: String(localized: "Rename"))
            guard let self else { return }
            if step != nil && (self.url != url || self.renaming != nil) { return }
            if let step, self.selectedNames == [original], self.viewMode == .details {
                self.pendingStep = step
                self.reloadSelecting([step.name], rename: true)
            } else {
                self.reloadSelecting([made.lastPathComponent])
            }
        }
    }

    func control(_ control: NSControl, textView: NSTextView, doCommandBy selector: Selector) -> Bool {
        let event = NSApp.currentEvent
        let flags = event?.modifierFlags ?? []
        let vertical = event?.type == .keyDown && (event?.keyCode == 125 || event?.keyCode == 126)
        if AppSettings.renameKeepCaret, flags.intersection([.shift, .command]).isEmpty {
            // macOS may reserve Control+Up/Down for Mission Control. Option is an alternative.
            if vertical && !flags.intersection([.control, .option]).isEmpty {
                return stepRename(textView, down: event?.keyCode == 125, fromEnd: true)
            }
            if selector == #selector(NSResponder.moveUp(_:)) || selector == #selector(NSResponder.moveDown(_:)) {
                return stepRename(textView, down: selector == #selector(NSResponder.moveDown(_:)), fromEnd: flags.contains(.control))
            }
        }
        switch selector {
        case #selector(NSResponder.insertNewline(_:)):
            endRename(commit: true)
            return true
        case #selector(NSResponder.cancelOperation(_:)):
            endRename(commit: false)
            return true
        default:
            return false
        }
    }

    func controlTextDidEndEditing(_ note: Notification) { endRename(commit: true) }

    // MARK: opening

    @objc private func doubleClicked(_ sender: Any?) {
        guard table.clickedRow >= 0 else { return emptySpaceDoubleClicked() }
        openSelected()
    }

    /// Files › Double-click empty space to go up, on by default as on Windows (issue 439).
    func emptySpaceDoubleClicked() {
        if AppSettings.doubleClickEmptyGoesUp, archive != nil || url != nil { onGoUp?() }
    }

    /// Files › Open items with a single click: a plain click (no ⌘ or ⇧) opens.
    @objc private func singleClicked(_ sender: Any?) {
        singleClickRow(table.clickedRow)
    }

    /// Opens `row` when Files › Open items with a single click applies (issue 1511).
    func singleClickRow(_ row: Int, modifiers: NSEvent.ModifierFlags = NSEvent.modifierFlags) {
        guard row >= 0, AppSettings.singleClick != .never, modifiers.intersection([.command, .shift]).isEmpty,
            let item = folder?.item(row: UInt32(row))
        else { return }
        if AppSettings.singleClick == .always || (item.isDir && !display.isPackage(item)) { openSelected() }
    }

    var onGoUp: (() -> Void)?
    /// Settings › Typing in a folder: letters typed in the list go to the filter box.
    var onTypeToFilter: ((String) -> Void)?
    /// → into a folder: that folder, once shown, has its first row selected, as in the Finder.
    var selectFirstIn: URL?
    /// ← in the Columns view: up one level, selecting the folder left.
    var onColumnsBack: (() -> Void)?
    /// The list (or its grid) took the keyboard: in a dual pane, its pane becomes the active one.
    var onFocus: (() -> Void)?
    /// Whether the columns were made for a gathered listing (with the Folder column).
    var columnsGathered = false
    var columnsCloud = false

    /// A folder of iCloud Drive or of a File Provider (Google Drive, Dropbox, OneDrive…): its
    /// items can be online-only, so the list shows the Status column (issue 1719).
    var isCloudFolder: Bool {
        guard let url, url.isFileURL, archive == nil else { return false }
        let lib = FileManager.default.homeDirectoryForCurrentUser.appendingPathComponent("Library").path
        let p = url.path
        return p.hasPrefix(lib + "/CloudStorage/") || p.hasPrefix(lib + "/Mobile Documents/")
    }

    /// Whether an item's contents are still in the cloud (macOS marks it "dataless").
    nonisolated static func isOnlineOnly(_ path: String) -> Bool {
        var st = stat()
        return lstat(path, &st) == 0 && isDatalessFlags(st.st_flags)
    }

    nonisolated static func isDatalessFlags(_ flags: UInt32) -> Bool {
        flags & 0x4000_0000 != 0
    }
    /// The grid's groups: the first row of each, and its title.
    var gridStarts: [Int] = [0]
    var gridTitles: [String] = []

    var selectedPackageURL: URL? {
        guard archive == nil, selectedRows.count == 1, let row = selectedRows.first,
              let folder, let item = folder.item(row: UInt32(row)), display.isPackage(item),
              let path = folder.childPath(row: UInt32(row)) else { return nil }
        return URL(fileURLWithPath: path, isDirectory: true)
    }

    func openSelected() {
        guard let folder else { return }
        let rows = selectedRows
        var files: [URL] = []
        for row in rows {
            guard let item = folder.item(row: UInt32(row)), let path = folder.childPath(row: UInt32(row)) else { continue }
            let u = URL(fileURLWithPath: path)
            // a Finder smart folder opens as its results, like a folder
            if archive == nil, rows.count == 1, SmartFolder.isSmartFolder(u) {
                onOpenFolder?(SmartFolder.url(u))
                continue
            }
            if item.isDir && !display.isPackage(item) {
                if rows.count == 1 { (AppSettings.foldersInNewTab && archive == nil ? onOpenInNewTab : onOpenFolder)?(u) }
            } else if archive == nil && rows.count == 1 && AppSettings.archivesAsFolders && isArchive(path: path) {
                // archives open like folders, as on Windows: here, or in a tab or window of their own
                switch AppSettings.archivesOpenIn {
                case "tab": onOpenInNewTab?(u)
                case "window": onOpenInNewWindow?(u)
                default: onOpenFolder?(u)
                }
            } else if archive == nil && rows.count == 1 && DiskImages.isDiskImage(u) {
                onOpenDiskImage?(u)
            } else if archive == nil, rows.count == 1, let target = FinderAlias.folder(u) {
                // a Finder alias of a folder opens that folder here, not in Finder (issue 2344)
                (AppSettings.foldersInNewTab ? onOpenInNewTab : onOpenFolder)?(target)
            } else {
                files.append(u)
            }
        }
        guard !files.isEmpty else { return }
        if let archive {
            // what is in an archive is written out first, then opened
            let fileNames = Set(files.map(\.lastPathComponent))
            let inner = rows.compactMap { folder.item(row: UInt32($0)) }.filter { fileNames.contains($0.name) && !$0.isDir }.map { archive.place.child($0.name) }
            let a = archive.archive
            run {
                let dest = ArchiveStore.scratchFolder()
                _ = try a.extract(innerPaths: inner, dest: dest.path)
                return inner.map { dest.appendingPathComponent($0) }
            } done: { urls in urls.forEach { NSWorkspace.shared.open($0) } }
            return
        }
        for u in files {
            // Settings › File types: the user's own app for this kind of file
            if let app = OpenRules.opener(for: u) {
                NSWorkspace.shared.open([u], withApplicationAt: app, configuration: NSWorkspace.OpenConfiguration())
            } else {
                NSWorkspace.shared.open(u)
            }
        }
    }

    // MARK: context menus (ctx_menu.rs)

    var archiveIsNil: Bool { archive == nil }

    // MARK: editing inside an archive (rf_archive::edit: ZIP, 7z, the tar family)

    /// Files can be added, deleted and renamed in the archive shown.
    var archiveEditable: Bool { archive?.archive.isEditable() ?? false }

    /// A member's path inside the archive, for a name in the folder shown.
    private func memberPath(_ name: String) -> String {
        guard let inner = archive?.place.inner, !inner.isEmpty else { return name }
        return inner + "/" + name
    }

    /// Rewrites the archive off the main thread, then lists it again.
    private func editArchive(_ work: @escaping @Sendable (Archive) throws -> Void, failed: @escaping () -> Void = {}) {
        guard let a = archive?.archive else { return }
        run { try work(a) } failed: { failed() } done: { [weak self] _ in self?.onRefresh?() }
    }

    /// Files from the disk into the folder shown in the archive (paste, a drop, "Add files…").
    func addToArchive(_ urls: [URL]) {
        guard archiveEditable, !urls.isEmpty, let inner = archive?.place.inner else { return }
        let paths = urls.map(\.path)
        editArchive { _ = try $0.add(sources: paths, innerDir: inner) }
    }

    /// The selected members taken out of the archive, asked first (it cannot be undone).
    func deleteFromArchive() {
        guard archiveEditable, let folder else { return }
        let names = selectedRows.compactMap { folder.item(row: UInt32($0))?.name }
        guard !names.isEmpty else { return }
        let alert = NSAlert()
        alert.messageText = names.count == 1
            ? String(localized: "Delete “\(names[0])” from the archive?")
            : String(localized: "Delete \(names.count) items from the archive?")
        alert.informativeText = String(localized: "This can't be undone.")
        alert.alertStyle = .warning
        alert.addButton(withTitle: String(localized: "Delete"))
        alert.addButton(withTitle: String(localized: "Cancel"))
        guard alert.runModal() == .alertFirstButtonReturn else { return }
        let members = names.map(memberPath)
        editArchive { _ = try $0.delete(innerPaths: members) }
    }
    /// A gathered listing (a tag's files): its items are real, but there is no folder to put
    /// new things in.
    var isGathered: Bool { url.map { !$0.isFileURL } ?? false }
    var onOpenInNewTab: ((URL) -> Void)?
    /// Opens a tab without switching to it ("Open in new tab in background").
    var onOpenInBackgroundTab: ((URL) -> Void)?

    /// A middle click on an item: a folder (or an archive or smart folder shown as one) opens in
    /// a new tab, as Cmd-click's "Open in new tab" does (issue 325). Ctrl+double-click on a folder
    /// takes the same path (issue 3256), so this reports whether a tab was opened: a caller that
    /// only acts on folders lets a file fall through to its normal double-click open.
    @discardableResult
    func middleClicked(row: Int) -> Bool {
        guard let folder, row >= 0, let item = folder.item(row: UInt32(row)), let p = folder.childPath(row: UInt32(row)) else { return false }
        let u = URL(fileURLWithPath: p)
        if SmartFolder.isSmartFolder(u) { onOpenInNewTab?(SmartFolder.url(u)); return true }
        if (item.isDir && !display.isPackage(item)) || (archive == nil && AppSettings.archivesAsFolders && isArchive(path: p)) {
            onOpenInNewTab?(u)
            return true
        }
        return false
    }
    var onOpenInNewWindow: ((URL) -> Void)?
    var onRefresh: (() -> Void)?
    /// The command bar's dual pane button: the window splits or joins, and says whether it is split.
    var onToggleDualPane: (() -> Void)?
    var isDualPane: (() -> Bool)?

    /// The menu of an item in a side column of the Columns view: open it, here or in a new tab,
    /// show it in its folder, copy it or its path, put it in the Trash, its properties.
    func sideColumnMenu(_ u: URL, isDir: Bool, isPackage: Bool) -> NSMenu {
        let b = MenuBuilder()
        b.add(String(localized: "Open"), "folder-open") { [weak self] in
            if isDir && !isPackage { self?.onOpenFolder?(u) } else if let target = FinderAlias.folder(u) { self?.onOpenFolder?(target) } else { NSWorkspace.shared.open(u) }
        }
        if isPackage {
            b.add(String(localized: "Show Package Contents"), "folder-open") { [weak self] in self?.onOpenFolder?(u) }
        } else if isDir {
            b.add(String(localized: "Open in new tab"), "plus") { [weak self] in self?.onOpenInNewTab?(u) }
        }
        b.add(String(localized: "Show in folder"), "folder-search") { [weak self] in self?.onReveal?(u) }
        b.separator()
        b.add(String(localized: "Copy"), "copy") { Clipboard.put([u], cut: false) }
        b.add(String(localized: "Copy path"), "clipboard-copy") { MenuActions.copyPaths([u]) }
        b.separator()
        b.add(String(localized: "Move to Trash"), "trash") { [weak self] in
            if AppSettings.confirmDelete == .always, !Self.confirmTrash([u]) { return }
            self?.trash([u])
        }
        b.add(String(localized: "Properties"), "wrench") { PropertiesWindow.show([u]) }
        return b.done()
    }

    func contextMenu() -> NSMenu {
        if card.blocksFileInteraction { return NSMenu() }
        if let archive { return archiveMenu(archive) }
        return selectedRows.isEmpty ? backgroundMenu() : itemsMenu()
    }

    /// Right-click on items (`items_menu`): the quick row, then open, the items' own commands,
    /// compress / extract / tags / Ferry, Terminal; macOS adds its Services at the end.
    // MARK: the Trash

    /// Files › Ask before deleting › Always: asked before the Trash too.
    static func confirmTrash(_ urls: [URL]) -> Bool {
        let alert = NSAlert()
        alert.messageText = urls.count == 1
            ? String(localized: "Move “\(urls[0].lastPathComponent)” to the Trash?")
            : String(localized: "Move these \(urls.count) items to the Trash?")
        alert.informativeText = String(localized: "You can put them back with ⌘Z.")
        alert.addButton(withTitle: String(localized: "Move to Trash"))
        alert.addButton(withTitle: String(localized: "Cancel"))
        return alert.runModal() == .alertFirstButtonReturn
    }

    /// Items that could not go to the Trash because their volume has none (issue 1312).
    private func offerDeleteForGood(_ urls: [URL], then: @escaping () -> Void) {
        let a = NSAlert()
        a.alertStyle = .warning
        a.messageText = urls.count == 1
            ? String(localized: "“\(urls[0].lastPathComponent)” can’t be moved to the Trash because its volume doesn’t have one.")
            : String(localized: "\(urls.count) items can’t be moved to the Trash because their volume doesn’t have one.")
        a.informativeText = String(localized: "Do you want to delete them immediately? This can’t be undone.")
        a.addButton(withTitle: String(localized: "Delete Immediately"))
        a.addButton(withTitle: String(localized: "Cancel"))
        let go = { [weak self] in
            self?.run { try TrashBin.delete(urls) } done: { [weak self] in
                self?.reloadSelecting([])
                then()
            }
        }
        if let w = card.window {
            a.beginSheetModal(for: w) { if $0 == .alertFirstButtonReturn { go() } }
        } else if a.runModal() == .alertFirstButtonReturn {
            go()
        }
    }

    func deleteImmediately(_ urls: [URL]) {
        guard AppSettings.confirmDelete == .never || TrashBin.confirmDelete(urls, everything: false, in: card.window) else { return }
        run { try TrashBin.delete(urls) } done: { [weak self] in self?.reloadSelecting([]) }
    }

    func emptyTrash() {
        TrashBin.empty(window: card.window, failed: { [weak self] in self?.onError?($0) }) { [weak self] in self?.reloadSelecting([]) }
    }

    func putBack(_ urls: [URL]) {
        let pairs = urls.compactMap { u in TrashBin.origin(of: u).map { (trashed: u, origin: $0) } }
        guard !pairs.isEmpty else { return }
        run { try TrashBin.putBack(pairs) } done: { done in
            FileUndo.shared.record(.moves(done), title: String(localized: "Put Back"))
        }
    }

    /// Right-click in the Trash: put back, delete for good, Quick Look, properties.
    private func trashItemsMenu(_ urls: [URL]) -> NSMenu {
        let b = MenuBuilder()
        let known = urls.filter { TrashBin.origin(of: $0) != nil }
        b.quick([
            ("copy", String(localized: "Copy (⌘C)"), true, { [weak self] in self?.copyItems() }),
            ("eraser", String(localized: "Delete immediately (⌘⌫)"), true, { [weak self] in self?.deleteImmediately(urls) }),
            ("wrench", String(localized: "Properties (⌘I)"), true, { PropertiesWindow.show(urls) }),
        ])
        let back = b.add(String(localized: "Put Back"), "undo-2", enabled: !known.isEmpty) { [weak self] in self?.putBack(known) }
        if known.count == 1, let o = TrashBin.origin(of: known[0]) {
            back.title = String(localized: "Put Back to “\(o.deletingLastPathComponent().lastPathComponent)”")
        }
        if known.isEmpty { back.toolTip = String(localized: "Moved to the Trash outside rustyfiles: Finder can put it back.") }
        b.add(String(localized: "Delete Immediately…"), "eraser") { [weak self] in self?.deleteImmediately(urls) }
        b.separator()
        b.add(String(localized: "Quick Look"), "eye", key: " ", mods: []) { [weak self] in self?.toggleQuickLook() }
        b.add(String(localized: "Open"), "square-arrow-out-up-right") { [weak self] in self?.openSelected() }
        b.separator()
        b.add(String(localized: "Empty Trash…"), "trash") { [weak self] in self?.emptyTrash() }
        return b.done()
    }

    /// General › Right-click menu: the commands turned off leave the item menu.
    private static func pruned(_ menu: NSMenu) -> NSMenu {
        typealias C = AppSettings.MenuCommand
        let titles: [C: [String]] = [
            .open: [String(localized: "Open")], .refresh: [String(localized: "Refresh")], .select: [String(localized: "Select")],
            .properties: [String(localized: "Properties")],
            .backgroundTab: [String(localized: "Open in new tab in background")],
            .newTab: [String(localized: "Open in new tab")], .newWindow: [String(localized: "Open in new window")],
            .copyPath: [String(localized: "Copy item path")], .alias: [String(localized: "Make alias")],
            .pin: [String(localized: "Pin to sidebar"), String(localized: "Unpin from sidebar")],
            .archive: [String(localized: "Compress"), String(localized: "Extract")], .tags: [String(localized: "Tags")],
            .ferry: [String(localized: "Send with Ferry")], .terminal: [String(localized: "Open in Terminal")],
        ]
        let hidden = Set(C.allCases.filter { !AppSettings.shows($0) }.flatMap { titles[$0] ?? [] })
        for item in menu.items.reversed() where hidden.contains(item.title) { menu.removeItem(item) }
        // no separator twice in a row, or last
        var last: NSMenuItem?
        for item in menu.items {
            if item.isSeparatorItem, last?.isSeparatorItem ?? true { menu.removeItem(item) } else { last = item }
        }
        while menu.items.last?.isSeparatorItem == true { menu.removeItem(at: menu.items.count - 1) }
        return menu
    }

    private func itemsMenu() -> NSMenu {
        if TrashBin.contains(url) { return trashItemsMenu(selectedURLs) }
        let b = MenuBuilder()
        guard let folder else { return b.done() }
        let urls = selectedURLs
        let items = selectedRows.compactMap { folder.item(row: UInt32($0)) }
        let singleDir = items.count == 1 && items[0].isDir && !display.isPackage(items[0])
        let hasFiles = !singleDir
        let exts = urls.map { $0.pathExtension.lowercased() }
        let allArchives = !urls.isEmpty && urls.allSatisfy { isArchive(path: $0.path) }

        // a file found by a search: first of all, the way to the folder it is in
        if let u = urls.first, urls.count == 1, url?.scheme == "rustyfiles", url?.path == "search" {
            b.add(String(localized: "Show in folder"), "folder-search") { [weak self] in self?.onReveal?(u) }
            b.separator()
        }

        b.quick([
            ("scissors", String(localized: "Cut (⌘X)"), true, { [weak self] in self?.cutItems() }),
            ("copy", String(localized: "Copy (⌘C)"), true, { [weak self] in self?.copyItems() }),
            ("clipboard-paste", String(localized: "Paste (⌘V)"), Clipboard.hasFiles, { [weak self] in self?.pasteItems(into: singleDir ? urls.first : nil) }),
            ("text-cursor-input", String(localized: "Rename (F2)"), items.count >= 1 && archive == nil, { [weak self] in self?.beginRename() }),
            ("share-2", String(localized: "Share"), true, { [weak self] in self?.shareSelected() }),
            ("trash", String(localized: "Move to Trash (⌘⌫)"), true, { [weak self] in self?.trashSelected() }),
            ("wrench", String(localized: "Properties (⌘I)"), true, { PropertiesWindow.show(urls) }),
        ])

        b.add(String(localized: "Open"), "square-arrow-out-up-right", key: "\r", mods: []) { [weak self] in self?.openSelected() }
        if let u = selectedPackageURL {
            b.add(String(localized: "Show Package Contents"), "folder-open") { [weak self] in self?.onOpenFolder?(u) }
        }
        // an alias or a link: its original, selected in its own folder, as Finder's Show Original (issue 3774)
        if archive == nil, urls.count == 1, let original = FinderAlias.original(urls[0]) {
            b.add(String(localized: "Show Original"), "folder-search") { [weak self] in self?.onReveal?(original) }
        }
        let singleArchive = archive == nil && items.count == 1 && !items[0].isDir && AppSettings.archivesAsFolders && urls.first.map { isArchive(path: $0.path) } == true
        if singleDir || singleArchive, let u = urls.first {
            b.add(String(localized: "Open in new tab"), "square-plus") { [weak self] in self?.onOpenInNewTab?(u) }
            b.add(String(localized: "Open in new tab in background"), "square-plus") { [weak self] in self?.onOpenInBackgroundTab?(u) }
            b.add(String(localized: "Open in new window"), "app-window") { [weak self] in self?.onOpenInNewWindow?(u) }
        }
        if hasFiles { b.sub(String(localized: "Open with"), "layout-grid") { MenuActions.openWithMenu(urls, $0) } }
        b.add(String(localized: "Quick Look"), "eye", key: " ", mods: []) { [weak self] in self?.toggleQuickLook() }
        b.separator()

        if items.count > 1 && archive == nil {
            b.add(String(localized: "Bulk rename…"), "pencil-line", key: String(Character(UnicodeScalar(NSF2FunctionKey)!)), mods: []) { [weak self] in self?.bulkRename() }
        }
        b.add(String(localized: "Copy item path"), "clipboard-copy", key: "c", mods: [.command, .option]) { MenuActions.copyPaths(urls) }
        if archive == nil, items.count == 1, urls.count == 1, let item = urls.first { MenuActions.googleDriveLink(item, b) }
        // the commands seldom needed come with ⌥ or ⇧ held, as Windows' extended ones with Shift
        if archive == nil, !NSEvent.modifierFlags.intersection([.option, .shift]).isEmpty {
            b.add(String(localized: "Programs using it"), "lock") { [weak self] in Lockers.show(urls, window: self?.card.window) }
            b.add(String(localized: "Delete Immediately…"), "eraser") { [weak self] in self?.deleteImmediately(urls) }
        }
        if archive == nil { b.add(String(localized: "Add to shelf"), "archive-restore", key: "s", mods: [.command, .shift]) { [weak self] in self?.addToShelf() } }
        b.add(String(localized: "Make alias"), "link") { [weak self] in
            self?.run { try urls.map { try FileOps.makeAlias($0) } } done: { made in
                FileUndo.shared.record(.trash(made), title: String(localized: "Make Alias"))
                self?.reloadSelecting(made.map(\.lastPathComponent))
            }
        }
        if let dir = url, dir.isFileURL {
            b.add(String(localized: "New folder with selection"), "folder-input") { [weak self] in
                self?.run { try FileOps.newFolder(with: urls, in: dir) } done: { made in
                    let back = urls.map { (from: made.appendingPathComponent($0.lastPathComponent), to: $0) }
                    FileUndo.shared.record(.group([.moves(back), .trash([made])]), title: String(localized: "New Folder with Selection"))
                    self?.reloadSelecting([made.lastPathComponent], rename: true)
                }
            }
        }
        if singleDir, let u = urls.first {
            let pinned = MenuActions.isPinned(u)
            b.add(pinned ? String(localized: "Unpin from sidebar") : String(localized: "Pin to sidebar"), pinned ? "pin-off" : "pin") {
                MenuActions.setPinned(u, !pinned)
            }
        }
        if exts.allSatisfy(MenuActions.rotatable.contains) {
            b.add(String(localized: "Rotate right"), "rotate-cw") { [weak self] in
                self?.run { try FileOps.rotate(urls, clockwise: true) } done: { ThumbnailCache.shared.forget(under: urls[0].deletingLastPathComponent().path) }
            }
            b.add(String(localized: "Rotate left"), "rotate-ccw") { [weak self] in
                self?.run { try FileOps.rotate(urls, clockwise: false) } done: { ThumbnailCache.shared.forget(under: urls[0].deletingLastPathComponent().path) }
            }
        }
        if urls.count == 1, MenuActions.pictures.contains(exts[0]) {
            b.add(String(localized: "Set as desktop picture"), "monitor") { [weak self] in
                do { try MenuActions.setDesktopPicture(urls[0]) } catch { self?.onError?(error.localizedDescription) }
            }
        }
        if exts.allSatisfy(MenuActions.fonts.contains) {
            b.add(String(localized: "Install font"), "type") { MenuActions.installFonts(urls) }
        }
        b.separator()

        // a click on Compress makes the chosen format at once (Settings › Files); the submenu has the rest
        let compressOne: (ArchiveFormat, String) -> Void = { [weak self] format, ext in
            let dest = FileOps.archiveName(for: urls, ext: ext)
            ArchiveWork.compress(urls, to: dest, format: format, done: { self?.reloadSelecting([$0.lastPathComponent]) }, failed: { self?.onError?($0) })
        }
        if let quick = ArchiveKinds.format(AppSettings.quickCompress) {
            b.add(String(localized: "Compress to \(quick.title)"), "archive") { compressOne(quick.format, archiveExtension(format: quick.format)) }
        }
        b.sub(AppSettings.quickCompress == "menu" ? String(localized: "Compress") : String(localized: "Other formats"), "file-archive") { m in
            m.add(String(localized: "Create archive…"), "archive") { [weak self] in self?.createArchive(urls) }
            m.separator()
            for kind in ArchiveKinds.offered {
                m.add(String(localized: "Compress to \(kind.title)"), "file-archive") { compressOne(kind.format, archiveExtension(format: kind.format)) }
            }
        }
        if allArchives { b.sub(String(localized: "Extract"), "folder-output") { self.extractMenu(urls, $0) } }
        if urls.count == 1, urls[0].pathExtension.lowercased() == "torrent", HyperDownload.isInstalled, let here = url {
            b.add(String(localized: "Download with HyperDownload"), "download") { HyperDownload.download(.torrentFile(urls[0]), into: here) }
        }
        b.sub(String(localized: "Tags"), "tag") { MenuActions.tagsMenu(urls, $0) }
        selectMenu(b)
        for (i, c) in QuickCommands.all.enumerated() where c.inMenu && archive == nil {
            b.add(c.name, "zap") { [weak self] in self?.runQuickCommand(i) }
        }
        b.menu.addItem(FerryMenu.make(for: urls))
        if singleDir, let u = urls.first {
            b.separator()
            MenuActions.addTerminalRows(b, u)
            b.add(String(localized: "Disk usage"), "chart-pie") { [weak self] in self?.onDiskUsage?(u) }
            if Editors.offered(for: u) { b.add(String(localized: "Open in \(Editors.name)"), "code") { Editors.open([u]) } }
            // Advanced › Show “Flatten folder”
            if AppSettings.flattenOption {
                b.add(String(localized: "Flatten folder"), "layers") { [weak self] in
                    self?.run { try FileOps.flatten(u) } done: { undo in
                        FileUndo.shared.record(undo, title: String(localized: "Flatten Folder"))
                        self?.onRefresh?()
                    }
                }
            }
        }
        return Self.pruned(b.done())
    }

    /// Extract ▸ for archive files: here, smartly, to a folder of its own, to a place chosen.
    private func extractMenu(_ urls: [URL], _ m: MenuBuilder) {
        guard let here = urls.first?.deletingLastPathComponent() else { return }
        let extract = { [weak self] (one: @escaping @Sendable (URL) throws -> (dest: String, shown: String)) in
            ArchiveWork.extract(urls, into: here, one, done: { names in
                self?.reloadSelecting(names)
                // Files › Open the folder after extracting
                guard AppSettings.openAfterExtract, let dir = urls.first?.deletingLastPathComponent() else { return }
                for n in names {
                    let u = dir.appendingPathComponent(n)
                    var isDir: ObjCBool = false
                    if FileManager.default.fileExists(atPath: u.path, isDirectory: &isDir), isDir.boolValue { self?.onOpenInNewTab?(u) }
                }
            }, failed: { self?.onError?($0) })
        }
        m.add(String(localized: "Extract here"), "folder-down") {
            extract { u in (u.deletingLastPathComponent().path, u.lastPathComponent) }
        }
        m.add(String(localized: "Extract smartly"), "zap") {
            extract { u in
                let target = smartExtractTarget(archive: u.path, into: u.deletingLastPathComponent().path)
                return (target[0], URL(fileURLWithPath: target[1]).lastPathComponent)
            }
        }
        let own = urls.count == 1
            ? String(localized: "Extract to folder: \(urls[0].deletingPathExtension().lastPathComponent)/")
            : String(localized: "Extract each to its own folder")
        m.add(own, "folder-input") {
            extract { u in
                let dest = FileOps.unique(u.deletingPathExtension().lastPathComponent, ext: "", in: u.deletingLastPathComponent())
                return (dest.path, dest.lastPathComponent)
            }
        }
        m.add(String(localized: "Extract to…"), "folder-search") { [weak self] in
            self?.chooseAndExtract { dest in
                ArchiveWork.extract(urls, into: dest, { _ in (dest.path, "") }, done: { _ in self?.onOpenFolder?(dest) }, failed: { self?.onError?($0) })
            }
        }
    }

    /// Runs your command `i` on the folder shown and the selection.
    func runQuickCommand(_ i: Int) {
        let all = QuickCommands.all
        guard all.indices.contains(i) else { return }
        QuickCommands.run(all[i], folder: url?.isFileURL == true ? url : nil, selection: archive == nil ? selectedURLs : []) { [weak self] e in self?.onError?(e) }
    }

    /// "Select": all, none, invert, as the command bar's buttons do (Windows' `select` menu part).
    private func selectMenu(_ b: MenuBuilder) {
        b.sub(String(localized: "Select"), "list-checks") { m in
            m.add(String(localized: "Select all"), "check-check") { [weak self] in self?.selectAllItems() }
            m.add(String(localized: "Select none"), "x") { [weak self] in self?.selectNoItems() }
            m.add(String(localized: "Invert selection"), "arrow-left-right") { [weak self] in self?.invertSelection() }
        }
    }

    /// Right-click on empty space (`background_menu`): paste, layout, sort, refresh, new, the
    /// folder's own commands, Terminal.
    private func backgroundMenu() -> NSMenu {
        let b = MenuBuilder()
        if TrashBin.contains(url) {
            b.add(String(localized: "Empty Trash…"), "trash", enabled: folder.map { $0.count() > 0 } ?? false) { [weak self] in self?.emptyTrash() }
            b.add(String(localized: "Refresh"), "rotate-cw", key: "r") { [weak self] in self?.onRefresh?() }
            return b.done()
        }
        b.quick([
            ("clipboard-paste", String(localized: "Paste (⌘V)"), Clipboard.hasFiles && folder != nil && !isGathered, { [weak self] in self?.pasteItems() }),
            ("wrench", String(localized: "Properties (⌘I)"), url != nil, { [weak self] in if let u = self?.url { PropertiesWindow.show([u]) } }),
        ])
        b.sub(String(localized: "Layout"), "layout-grid") { m in
            m.add(String(localized: "Details"), "list", key: "1", checked: viewMode == .details) { [weak self] in self?.setViewMode(.details) }
            for (i, mode) in ViewMode.allCases.enumerated() where mode != .details {
                m.add(mode.title, mode.icon, key: "\(i + 1)", checked: viewMode == mode) { [weak self] in self?.setViewMode(mode) }
            }
        }
        b.sub(String(localized: "Sort"), "arrow-up-down") { m in
            for col in ListColumn.allCases.filter(\.sortable) {
                m.add(col.title, checked: col == sortKey) { [weak self] in
                    self?.sort(by: col, ascending: col == self?.sortKey ? self?.ascending : col.startsAscending)
                }
            }
            m.separator()
            m.add(String(localized: "Ascending"), checked: ascending) { [weak self] in
                guard let self else { return }
                self.sort(by: self.sortKey, ascending: true)
            }
            m.add(String(localized: "Descending"), checked: !ascending) { [weak self] in
                guard let self else { return }
                self.sort(by: self.sortKey, ascending: false)
            }
            m.separator()
            m.add(String(localized: "Sort folders first"), checked: foldersFirst) { AppSettings.foldersFirst.toggle() }
        }
        let groups = groupMenu()
        let g = b.sub(String(localized: "Group by"), "list-tree") { _ in }
        g.submenu = groups.menu
        b.add(String(localized: "Refresh"), "rotate-cw", key: "r") { [weak self] in self?.onRefresh?() }
        if folder.map({ $0.count() > 0 }) ?? false { selectMenu(b) }
        b.separator()
        let um = FileUndo.shared.manager
        if um.canUndo { b.add(um.undoMenuItemTitle, "undo-2", key: "z") { um.undo() } }
        if um.canRedo { b.add(um.redoMenuItemTitle, "redo-2", key: "z", mods: [.command, .shift]) { um.redo() } }
        if !isGathered {
            b.sub(String(localized: "New"), "circle-plus") { m in
                m.add(String(localized: "Folder"), "folder", key: "n", mods: [.command, .shift]) { [weak self] in self?.newFolder() }
                m.add(String(localized: "Text document"), "file-text") { [weak self] in
                    guard let dir = self?.url else { return }
                    self?.run { try FileOps.newTextDocument(in: dir) } done: { made in
                        FileUndo.shared.record(.trash([made]), title: String(localized: "New Text Document"))
                        self?.reloadSelecting([made.lastPathComponent], rename: true)
                    }
                }
            }
        }
        if let dir = url, dir.isFileURL {
            let pinned = MenuActions.isPinned(dir)
            b.add(pinned ? String(localized: "Unpin from sidebar") : String(localized: "Pin to sidebar"), pinned ? "pin-off" : "pin") {
                MenuActions.setPinned(dir, !pinned)
            }
            b.add(String(localized: "Copy path"), "clipboard-copy") { MenuActions.copyPaths([dir]) }
            if archive == nil { MenuActions.googleDriveLink(dir, b) }
            b.add(String(localized: "Disk usage"), "chart-pie") { [weak self] in self?.onDiskUsage?(dir) }
            // HyperDownload, once installed (Settings › Add-ons)
            if archive == nil, HyperDownload.isInstalled {
                b.add(String(localized: "Download from a link…"), "download") { [weak self] in HyperDownload.askLink(into: dir, window: self?.card.window) }
            }
        }
        if let dir = url, dir.isFileURL {
            b.separator()
            MenuActions.addTerminalRows(b, dir)
            // Developer tools › “Open in editor”
            if Editors.offered(for: dir) { b.add(String(localized: "Open in \(Editors.name)"), "code") { Editors.open([dir]) } }
            if archive == nil, !isGathered { gitBackgroundMenu(b, dir: dir) }
        }
        return Self.pruned(b.done())
    }

    /// Inside an archive: open, copy and extract (it is read only here).
    private func archiveMenu(_ archive: ArchiveView) -> NSMenu {
        let b = MenuBuilder()
        let any = !selectedRows.isEmpty
        if any {
            b.quick([("copy", String(localized: "Copy (⌘C)"), true, { [weak self] in self?.copyItems() })])
            b.add(String(localized: "Open"), "square-arrow-out-up-right", key: "\r", mods: []) { [weak self] in self?.openSelected() }
            b.add(String(localized: "Quick Look"), "eye", key: " ", mods: []) { [weak self] in self?.toggleQuickLook() }
            b.separator()
            b.add(String(localized: "Extract to…"), "folder-search") { [weak self] in
                self?.chooseAndExtract { self?.extractArchive(archive, to: $0, onlySelected: true) }
            }
            if archiveEditable {
                b.separator()
                b.add(String(localized: "Rename"), "text-cursor-input", key: "\u{F705}", mods: []) { [weak self] in self?.beginRename() }
                b.add(String(localized: "Delete from archive"), "trash") { [weak self] in self?.deleteFromArchive() }
            }
        } else {
            b.add(String(localized: "Extract all to…"), "folder-search") { [weak self] in
                self?.chooseAndExtract { self?.extractArchive(archive, to: $0, onlySelected: false) }
            }
            if archiveEditable {
                b.add(String(localized: "Add files…"), "file-plus") { [weak self] in
                    let panel = NSOpenPanel()
                    panel.canChooseDirectories = true
                    panel.allowsMultipleSelection = true
                    if panel.runModal() == .OK { self?.addToArchive(panel.urls) }
                }
                b.add(String(localized: "Paste (⌘V)"), "clipboard-paste", enabled: Clipboard.hasFiles) { [weak self] in self?.pasteItems() }
            }
            b.add(String(localized: "Refresh"), "rotate-cw", key: "r") { [weak self] in self?.onRefresh?() }
        }
        return b.done()
    }

    func shareSelected() {
        let picker = NSSharingServicePicker(items: selectedURLs)
        let view = viewMode == .details ? table as NSView : tiles
        let row = selectedRows.first ?? 0
        let rect = viewMode == .details ? table.rect(ofRow: row) : (tiles.item(at: gridPath(row))?.view.frame ?? .zero)
        picker.show(relativeTo: rect, of: view, preferredEdge: .minY)
    }

    // MARK: table data

    func numberOfRows(in tableView: NSTableView) -> Int { Int(displayedFolder?.count() ?? 0) }

    func tableView(_ tableView: NSTableView, rowViewForRow row: Int) -> NSTableRowView? {
        let v = FileRowView()
        v.geometry = geometry
        v.groupTitle = groupTitles[row]
        v.groupCount = groupTitles[row].flatMap { groupCounts[$0] }
        v.groupFolded = foldedRows.contains(row)
        v.inColumn = viewMode == .columns
        v.chevron = v.inColumn && displayedFolder?.item(row: UInt32(row)).map { $0.isDir && !display.isPackage($0) } == true
        v.striped = AppSettings.alternatingRows && row % 2 == 1
        v.detailTip = AppSettings.hoverDetails && !foldedRows.contains(row) ? { [weak self] in self?.hoverDetails(row: row) } : nil
        // the glass lens is a Details-view look; in Columns it hid the selected row of a column just opened
        v.onLens = viewMode == .details && AppSettings.isGlass && !AppSettings.alternatingRows && tableView.selectedRowIndexes.count == 1 && tableView.selectedRowIndexes.first == row
        return v
    }

    func tableView(_ tableView: NSTableView, viewFor tableColumn: NSTableColumn?, row: Int) -> NSView? {
        guard let folder = displayedFolder, let tableColumn, let col = ListColumn(rawValue: tableColumn.identifier.rawValue),
            let item = folder.item(row: UInt32(row))
        else { return nil }
        if foldedRows.contains(row) { return nil }
        let isLast = tableColumn == tableView.tableColumns.last
        if col == .name {
            let cell = (tableView.makeView(withIdentifier: .init("name"), owner: nil) as? NameCellView) ?? {
                let c = NameCellView()
                c.identifier = .init("name")
                return c
            }()
            // Columns: icon and name where MillerRows draws them, the name ending before its arrow
            let inColumn = viewMode == .columns
            cell.lead = inColumn ? 12 : ListGeometry.lead + 8
            // (the row box ends 5 short of the column; the field starts and pads its text by 2)
            cell.trailPad = !inColumn ? 8 : item.isDir && !display.isPackage(item) ? 5 + 24 - 4 : 5 + 8 - 4
            cell.textHeight = inColumn ? ceil(Metrics.textSm.ascender - Metrics.textSm.descender) : nil
            cell.topInset = groupTitles[row] == nil ? 0 : GroupMetrics.header
            // as on Windows: the tags' colours beside the name while their column is off (issue 7148)
            let tags = viewMode == .details && !AppSettings.showsColumn(.tags) ? tagsByName[item.name] ?? [] : []
            cell.tagDots = tags.compactMap { TagStore.color(of: $0) }
            cell.textField?.setAccessibilityHelp(tags.isEmpty ? nil : tags.joined(separator: ", "))
            cell.showsBox = AppSettings.selectionBoxes
            cell.checked = tableView.selectedRowIndexes.contains(row)
            cell.textField?.stringValue = display.name(item)
            cell.textField?.textColor = Palette.of(tableView).text
            if renaming?.row != row, let f = cell.textField { Self.plainLabel(f) }
            let path = folder.childPath(row: UInt32(row)) ?? ""
            let thumbKey = ThumbnailCache.key(path, size: item.size, modifiedMs: item.modifiedMs)
            cell.thumbPath = thumbKey
            cell.imageView?.image = display.icon(item, path: path)
            // Settings › Show thumbnails: a picture or video shows itself in the row, as in the tiles
            if AppSettings.showThumbnails, AppSettings.detailsThumbnails, !item.isDir, archive == nil, !path.isEmpty {
                let isLink = item.link
                if let thumb = ThumbnailCache.shared.cached(thumbKey) {
                    cell.imageView?.image = isLink ? display.withLinkBadge(thumb) : thumb
                } else {
                    let scale = tableView.window?.backingScaleFactor ?? 2
                    ThumbnailCache.shared.request(path, key: thumbKey, scale: scale) { [weak cell, weak self] image in
                        guard let self, let cell, cell.thumbPath == thumbKey else { return }
                        cell.imageView?.image = isLink ? self.display.withLinkBadge(image) : image
                    }
                }
            }
            cell.alphaValue = faded(item, row: row) ? 0.5 : 1
            return cell
        }
        let id = NSUserInterfaceItemIdentifier(col.rawValue)
        let cell = (tableView.makeView(withIdentifier: id, owner: nil) as? TextCellView) ?? {
            let c = TextCellView()
            c.identifier = id
            return c
        }()
        cell.trailPad = 8 + (isLast ? geometry.trail : 0)
        cell.topInset = groupTitles[row] == nil ? 0 : GroupMetrics.header
        cell.alignRight = col == .size
        cell.isLink = false
        cell.onClick = nil
        cell.icon = nil
        cell.alphaValue = faded(item, row: row) ? 0.5 : 1
        switch col {
        case .status:
            // as on Windows: a cloud for online-only, a quiet check for what is on this Mac
            if let path = folder.childPath(row: UInt32(row)), Self.isOnlineOnly(path) {
                cell.icon = ("cloud", true)
                cell.text = String(localized: "Online-only")
            } else {
                cell.icon = ("circle-check", false)
                cell.text = String(localized: "Available on this device")
            }
        case .modified: cell.text = display.date(item.modifiedMs)
        case .created: cell.text = item.createdMs > 0 ? display.date(item.createdMs) : ""
        case .tags: cell.text = (tagsByName[item.name] ?? []).joined(separator: ", ")
        case .git: cell.text = gitByName[item.name] ?? ""
        case .dimensions, .duration, .artist, .album, .title, .camera: cell.text = propsByName[item.name]?[col] ?? ""
        case .folder:
            let dir = folder.childPath(row: UInt32(row)).map { ($0 as NSString).deletingLastPathComponent } ?? ""
            cell.text = (dir as NSString).abbreviatingWithTildeInPath
        case .type: cell.text = display.kind(item)
        case .size:
            if item.isDir && (archive != nil || item.unread) {
                cell.text = ""
            } else if item.isDir, let path = folder.childPath(row: UInt32(row)) {
                // App bundles are directories too: they must get a folder size rather than
                // an empty cell just because isPackage() treats them as files elsewhere.
                if let used = Self.volumeUsed(path) {
                    // a drive itself (in /Volumes, say): its used space at once, not a walk of the whole disk (issue 963)
                    cell.text = used == 0 ? "" : formatSize(bytes: used)
                } else if let size = Self.rememberedSize(Self.sizeKey(path), path: path) {
                    cell.text = formatSize(bytes: size)
                } else if Self.sizing.contains(Self.sizeKey(path)) {
                    cell.text = String(localized: "Calculating…")
                } else if AppSettings.autoFolderSizes, AppSettings.folderSizesAtDriveTop || !showsVolumeRoot, AppSettings.folderSizesOnNetwork || !onNetwork {
                    // Files › Calculate folder sizes: asked for as soon as the row shows
                    cell.text = String(localized: "Calculating…")
                    DispatchQueue.main.async { [weak self] in self?.calculateSize(path) }
                } else {
                    cell.text = String(localized: "Calculate size")
                    cell.isLink = true
                    cell.onClick = { [weak self] in self?.calculateSize(path) }
                }
            } else {
                cell.text = item.isDir ? "" : display.size(item)
            }
        case .name: break
        }
        return cell
    }

    /// Sizes on disk and in bytes are kept apart.
    /// A drive's used space when `path` is the top of a drive (a mount point, or a link to one
    /// such as /Volumes/Macintosh HD), else nil; asked once per path.
    private static var volumeUsedCache: [String: UInt64?] = [:]
    static func volumeUsed(_ path: String) -> UInt64? {
        if let c = volumeUsedCache[path] { return c }
        let u = URL(fileURLWithPath: path).resolvingSymlinksInPath()
        var used: UInt64?
        if let v = try? u.resourceValues(forKeys: [.isVolumeKey, .volumeIsBrowsableKey, .volumeTotalCapacityKey, .volumeAvailableCapacityKey]),
            v.isVolume == true {
            // a drive macOS hides (Recovery) gets no number: its figures are the whole APFS container's
            if v.volumeIsBrowsable == false {
                used = 0
            } else if let total = v.volumeTotalCapacity, let free = v.volumeAvailableCapacity, total >= free {
                used = UInt64(total - free)
            }
        }
        volumeUsedCache[path] = used
        return used
    }

    private static func sizeKey(_ path: String) -> String { (AppSettings.folderSizeOnDisk ? "disk:" : "") + path }

    /// The walks run here; the core lets two at a time touch each drive, so a long list doesn't
    /// swamp a disk, and a walk stuck on one drive (a share that stopped answering) no longer
    /// keeps the others at "Calculating…" (issue 963): this queue only has to leave room for them.
    private static let sizeQueue: OperationQueue = {
        let q = OperationQueue()
        q.maxConcurrentOperationCount = 8
        q.qualityOfService = .utility
        return q
    }()

    private func calculateSize(_ path: String) {
        let key = Self.sizeKey(path)
        guard !Self.sizing.contains(key), Self.rememberedSize(key, path: path) == nil else { return }
        Self.sizing.insert(key)
        reloadSize(of: path)
        let onDisk = AppSettings.folderSizeOnDisk
        Self.sizeQueue.addOperation {
            let size = onDisk ? Self.sizeOnDisk(path) : folderSize(path: path)
            DispatchQueue.main.async {
                MainActor.assumeIsolated {
                    Self.sizing.remove(key)
                    Self.remember(key, path: path, size: size)
                    // every list showing the folder (another tab, the other pane, a search)
                    NotificationCenter.default.post(name: .rfFolderSized, object: path)
                }
            }
        }
    }

    /// What a folder takes on the disk (allocated blocks, clones and sparse files as they are).
    /// What a folder takes on the disk (allocated blocks), on its own disk only (rf-mac).
    nonisolated private static func sizeOnDisk(_ path: String) -> UInt64 {
        folderSizeWith(path: path, onDisk: true)
    }

    /// The folder shown is on a network share (its sizes are counted only when asked, unless
    /// Settings › Files › On network drives too); worked out once per folder.
    private var networkCache: (URL, Bool)?
    var onNetwork: Bool {
        guard let url, url.isFileURL else { return false }
        if let c = networkCache, c.0 == url { return c.1 }
        let net = (try? url.resourceValues(forKeys: [.volumeIsLocalKey]).volumeIsLocal) == false
        networkCache = (url, net)
        return net
    }

    /// The folder shown is a disk's top (/, a USB stick's root): there the folders' sizes add
    /// up to the whole disk, so they are not worked out by themselves, only on "Calculate size"
    /// (issue 324: the root of Macintosh HD kept every core busy).
    var showsVolumeRoot: Bool {
        guard let url, url.isFileURL else { return false }
        if url.path == "/" { return true }
        return (try? url.resourceValues(forKeys: [.isVolumeKey]).isVolume) ?? false
    }

    /// Redraws the size cell of `path` wherever it is shown here. Search results and
    /// subfolder views list items of other folders, so the row is found by its path, not
    /// by its name in this folder (issue 963: such a row stayed at "Calculating…").
    private func reloadSize(of path: String) {
        guard let folder, viewMode == .details else { return }
        let col = table.column(withIdentifier: .init(ListColumn.size.rawValue))
        guard col >= 0 else { return }
        let visible = table.rows(in: table.visibleRect)
        guard visible.length > 0 else { return }
        var rows = IndexSet()
        for row in visible.location..<(visible.location + visible.length) where folder.childPath(row: UInt32(row)) == path {
            rows.insert(row)
        }
        if !rows.isEmpty { table.reloadData(forRowIndexes: rows, columnIndexes: [col]) }
    }

    @objc private func folderSized(_ note: Notification) {
        guard let path = note.object as? String else { return }
        // sorted by size: the folder takes its place once counted (a burst of them, once)
        if sortKey == .size || groupBy.column == .size, folder != nil, archive == nil {
            resortSoon?.cancel()
            let work = DispatchWorkItem { [weak self] in MainActor.assumeIsolated { self?.rearrange() } }
            resortSoon = work
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.4, execute: work)
        } else {
            reloadSize(of: path)
        }
    }
    private var resortSoon: DispatchWorkItem?

    func tableViewSelectionDidChange(_ notification: Notification) { selectionChanged() }

    func tableView(_ tableView: NSTableView, typeSelectStringFor tableColumn: NSTableColumn?, row: Int) -> String? {
        guard tableColumn?.identifier.rawValue == ListColumn.name.rawValue else { return nil }
        return folder?.item(row: UInt32(row))?.name
    }

    func tableView(_ tableView: NSTableView, pasteboardWriterForRow row: Int) -> NSPasteboardWriting? {
        dragWriter(row: row)
    }

    func tableView(_ tableView: NSTableView, draggingSession session: NSDraggingSession, willBeginAt screenPoint: NSPoint, forRowIndexes rowIndexes: IndexSet) {
        dragBegan(rows: Array(rowIndexes))
    }

    func tableView(_ tableView: NSTableView, draggingSession session: NSDraggingSession, endedAt screenPoint: NSPoint, operation: NSDragOperation) {
        ArchiveDrag.current = nil
    }

    /// A row as it is dragged: its file, or, inside an archive, a promise of the member.
    fileprivate func dragWriter(row: Int) -> NSPasteboardWriting? {
        if let archive {
            guard let item = folder?.item(row: UInt32(row)) else { return nil }
            return ArchiveDrag.provider(archive.archive, inner: archive.place.child(item.name), isDir: item.isDir)
        }
        return folder?.childPath(row: UInt32(row)).map { URL(fileURLWithPath: $0) as NSURL }
    }

    /// Inside an archive, the members dragged, for a drop elsewhere in the app.
    fileprivate func dragBegan(rows: [Int]) {
        guard let archive, let folder else { return ArchiveDrag.current = nil }
        let inner = rows.compactMap { folder.item(row: UInt32($0)).map { archive.place.child($0.name) } }
        ArchiveDrag.current = inner.isEmpty ? nil : ArchiveDrag.Members(archive: archive.archive, inner: inner)
    }

    // MARK: Quick Look

    private var previewURLs: [URL] = []

    func toggleQuickLook() {
        guard let panel = QLPreviewPanel.shared() else { return }
        if QLPreviewPanel.sharedPreviewPanelExists() && panel.isVisible {
            panel.orderOut(nil)
        } else {
            panel.makeKeyAndOrderFront(nil)
        }
    }

    private func refreshQuickLook() {
        if let archive {
            previewURLs = []
            guard QLPreviewPanel.sharedPreviewPanelExists(), let panel = QLPreviewPanel.shared(), panel.isVisible, panel.dataSource === self
            else { return }
            let wanted = selectedInner(archive)
            extractSelected(from: archive, preview: true) { [weak self] urls in
                guard let self, self.archive.map({ self.selectedInner($0) }) == wanted else { return }
                self.previewURLs = urls
                panel.reloadData()
            }
            return
        }
        // An open Quick Look panel follows selection and loads each item it is given; a dataless
        // item handed to it is downloaded whole (issue 7622). Explicit Space-bar previews (beginQuickLook) are unchanged.
        previewURLs = selectedURLs.filter { !Self.isOnlineOnly($0.path) }
        guard QLPreviewPanel.sharedPreviewPanelExists(), let panel = QLPreviewPanel.shared(), panel.isVisible,
            panel.dataSource === self
        else { return }
        panel.reloadData()
    }

    func beginQuickLook(_ panel: QLPreviewPanel) {
        previewURLs = archive == nil ? selectedURLs : []
        panel.dataSource = self
        panel.delegate = self
        if archive != nil { DispatchQueue.main.async { self.refreshQuickLook() } }
    }

    func endQuickLook(_ panel: QLPreviewPanel) {
        panel.dataSource = nil
        panel.delegate = nil
    }

    func numberOfPreviewItems(in panel: QLPreviewPanel!) -> Int { previewURLs.count }

    func previewPanel(_ panel: QLPreviewPanel!, previewItemAt index: Int) -> (any QLPreviewItem)! {
        previewURLs[index] as NSURL
    }

    /// Arrow keys pressed while the panel is in front still move through the list.
    func previewPanel(_ panel: QLPreviewPanel!, handle event: NSEvent!) -> Bool {
        guard event.type == .keyDown else { return false }
        (viewMode == .details ? table as NSView : tiles).keyDown(with: event)
        return true
    }

    // MARK: keys (shared by the table and the grid)

    /// Space toggles Quick Look, Enter opens, F2 renames, Backspace goes back and ⌘⌫ / Delete
    /// moves to the Trash, as in the Windows app (on a Mac keyboard). False: not ours.
    func handleKey(_ event: NSEvent) -> Bool {
        if card.blocksFileInteraction {
            if event.charactersIgnoringModifiers == "\u{7f}", event.modifierFlags.intersection(.deviceIndependentFlagsMask).isEmpty { onBack?() }
            return true
        }
        cancelClickRename()
        let mods = event.modifierFlags.intersection(.deviceIndependentFlagsMask)
        let chars = event.charactersIgnoringModifiers ?? ""
        switch (chars, mods) {
        case (" ", []): toggleQuickLook()
        case ("\r", []), ("\u{3}", []): openSelected()
        case (String(Character(UnicodeScalar(NSF2FunctionKey)!)), _): beginRename()
        case ("\u{7f}", []): onBack?()
        // Columns: → goes into the selected folder, ← back out to the parent
        case (String(Character(UnicodeScalar(NSRightArrowFunctionKey)!)), _) where viewMode == .columns && millerNext.dir != nil:
            selectFirstIn = millerNext.dir
            onOpenFolder?(millerNext.dir!)
        case (String(Character(UnicodeScalar(NSLeftArrowFunctionKey)!)), _) where viewMode == .columns:
            // out of a folder, its column opens again at the right: the folder is marked whatever the setting
            (onColumnsBack ?? onGoUp)?()
        case ("\u{7f}", [.command]), (String(Character(UnicodeScalar(NSDeleteFunctionKey)!)), _): trashSelected()
        case _ where AppSettings.typeToFilter && mods.subtracting([.shift, .capsLock]).isEmpty && !pageShown:
            // Settings › Typing in a folder › Filters this folder: a letter starts the filter box
            guard let text = event.characters, let c = text.unicodeScalars.first, text.unicodeScalars.count == 1,
                c.value >= 0x21, !(0xF700...0xF8FF).contains(c.value) else { return false }
            onTypeToFilter?(text)
        // Type-ahead ("find as you type", issue 2347): in Tiles, Cards and List a letter selects
        // the next item whose name starts with what was typed, as the Windows list does
        // (folder_view.rs on_typeahead). The table (Details, Columns) type-selects by itself, so
        // this is the grid's share only; "Filters this folder" above keeps the letter first.
        case _ where viewMode.isGrid && mods.subtracting([.shift, .capsLock]).isEmpty && !pageShown:
            guard let text = event.characters, let c = text.unicodeScalars.first, text.unicodeScalars.count == 1,
                c.value >= 0x21, !(0xF700...0xF8FF).contains(c.value) else { return false }
            guard let folder = displayedFolder, let row = folder.typeaheadRow(typed: text, cursor: selectedRows.first.map(UInt32.init)) else { return true }
            selectRows([Int(row)], scrollToFirst: true)
            selectionChanged()
        default: return false
        }
        return true
    }

    // MARK: grid data

    func numberOfSections(in collectionView: NSCollectionView) -> Int { max(gridStarts.count, 1) }

    func collectionView(_ collectionView: NSCollectionView, numberOfItemsInSection section: Int) -> Int {
        let n = Int(displayedFolder?.count() ?? 0)
        guard gridStarts.indices.contains(section) else { return section == 0 ? n : 0 }
        // a folded group shows its header alone
        if gridTitles.indices.contains(section), collapsedGroups.contains(gridTitles[section]) { return 0 }
        let end = section + 1 < gridStarts.count ? gridStarts[section + 1] : n
        return max(end - gridStarts[section], 0)
    }

    private static let gapID = NSUserInterfaceItemIdentifier("gap")

    /// A group's header in the grid (736ae68): its title in the accent, a line after it.
    func collectionView(_ collectionView: NSCollectionView, viewForSupplementaryElementOfKind kind: NSCollectionView.SupplementaryElementKind, at indexPath: IndexPath) -> NSView {
        // a drag between two tiles asks here too: an empty view for AppKit's gap mark, a group's
        // header given for it raised an exception in AppKit (issue 3800)
        if kind == NSCollectionView.elementKindInterItemGapIndicator {
            return collectionView.makeSupplementaryView(ofKind: kind, withIdentifier: Self.gapID, for: indexPath)
        }
        let v = collectionView.makeSupplementaryView(ofKind: kind, withIdentifier: GridGroupHeader.id, for: indexPath) as! GridGroupHeader
        let title = gridTitles.indices.contains(indexPath.section) ? gridTitles[indexPath.section] : ""
        v.title = title
        v.count = groupCounts[title]
        v.folded = collapsedGroups.contains(title)
        v.onClick = { [weak self] in self?.toggleGroup(title) }
        return v
    }

    /// The grid's row (the folder's) for an index path, and back: with groups, each group is a
    /// section starting at its first row.
    func gridRow(_ p: IndexPath) -> Int { (gridStarts.indices.contains(p.section) ? gridStarts[p.section] : 0) + p.item }

    func gridPath(_ row: Int) -> IndexPath {
        var lo = 0, hi = gridStarts.count - 1
        while lo < hi {
            let mid = (lo + hi + 1) / 2
            if gridStarts[mid] <= row { lo = mid } else { hi = mid - 1 }
        }
        let start = gridStarts.indices.contains(lo) ? gridStarts[lo] : 0
        return IndexPath(item: row - start, section: max(lo, 0))
    }

    // MARK: List, column by column (folder_view.rs `list_column_widths`)

    /// Empty room kept after the last item (below it, or right of List's last column), so a
    /// full folder still has somewhere to right-click for its own menu (Open in Terminal, New,
    /// Paste…).
    static let tailRoom: CGFloat = 56

    /// List without groups fills column by column and scrolls sideways, as on Windows.
    var listByColumns: Bool { viewMode == .list && gridTitles.isEmpty }

    /// How many rows a List column holds in the height there is.
    var listRowsPerColumn: Int {
        let h = tileScroll.contentSize.height - 2 * TileMetrics.padY
        let rowH = ViewMode.list.cellSize.height
        return max(Int((h + TileMetrics.gap) / (rowH + TileMetrics.gap)), 1)
    }

    /// Each column's width, kept until the folder, the names or the height change.
    var listWidths: (rows: Int, count: Int, widths: [CGFloat])?

    private func listColumnWidth(_ column: Int) -> CGFloat {
        let n = Int(folder?.count() ?? 0), rows = listRowsPerColumn
        if listWidths == nil || listWidths?.rows != rows || listWidths?.count != n {
            var widths: [CGFloat] = []
            let font = Metrics.textSm
            if let folder = displayedFolder, n <= 4000 {
                var start = 0
                while start < n {
                    var most: CGFloat = 0
                    for r in start..<min(start + rows, n) {
                        if let item = folder.item(row: UInt32(r)) { most = max(most, Draw.textWidth(display.name(item), font: font)) }
                    }
                    // the icon, the gaps and the padding (LIST_CELL_CHROME), within 140…460
                    widths.append(min(max(ceil(most) + 8 + 20 + 8 + 8 + 12, 140), 460))
                    start += rows
                }
            }
            listWidths = (rows, n, widths)
        }
        let w = listWidths?.widths ?? []
        return w.indices.contains(column) ? w[column] : ViewMode.list.cellSize.width
    }

    func collectionView(_ collectionView: NSCollectionView, layout collectionViewLayout: NSCollectionViewLayout, sizeForItemAt indexPath: IndexPath) -> NSSize {
        let size = viewMode.cellSize
        guard listByColumns else { return size }
        return NSSize(width: listColumnWidth(indexPath.item / listRowsPerColumn), height: size.height)
    }

    /// Appearance › Alternating row colors, in List: whether a tile stands on a shaded line, every
    /// other line of its group counted from the group's first (by the tile's place, so it holds
    /// both when the List fills column by column and row by row).
    func onStripedLine(_ item: NSCollectionViewItem) -> Bool {
        guard viewMode == .list, AppSettings.alternatingRows, let at = tiles.indexPath(for: item),
            let first = tiles.layoutAttributesForItem(at: IndexPath(item: 0, section: at.section))?.frame
        else { return false }
        let pitch = ViewMode.list.cellSize.height + TileMetrics.gap
        return Int((abs(item.view.frame.minY - first.minY) / pitch).rounded()) % 2 == 1
    }

    /// The details box for a row (Settings › Files › Show details on hover).
    func hoverDetails(row: Int) -> String? {
        guard let folder, archive == nil, let item = folder.item(row: UInt32(row)), let p = folder.childPath(row: UInt32(row)) else { return nil }
        return PreviewPane.hoverDetails(URL(fileURLWithPath: p), folder: item.isDir)
    }

    @objc func updateChanged() { status.update = Updater.ready }

    /// Hidden items and items cut but not yet pasted are drawn faded.
    func faded(_ item: FileItem, row: Int) -> Bool {
        item.hidden || (!Clipboard.cutPaths.isEmpty && folder?.childPath(row: UInt32(row)).map(Clipboard.isCut) == true)
    }

    /// A cut was made, pasted or replaced: the rows shown fade or come back.
    @objc func cutChanged() {
        if viewMode.isGrid {
            tiles.reloadItems(at: tiles.indexPathsForVisibleItems())
        } else if table.numberOfRows > 0 {
            let rows = table.rows(in: table.visibleRect)
            table.reloadData(forRowIndexes: IndexSet(integersIn: rows.location..<rows.location + rows.length), columnIndexes: IndexSet(integersIn: 0..<table.numberOfColumns))
        }
        millerLeft.forEach { $0.needsDisplay = true; $0.documentView?.needsDisplay = true }
        millerNext.documentView?.needsDisplay = true
    }

    func collectionView(_ collectionView: NSCollectionView, itemForRepresentedObjectAt indexPath: IndexPath) -> NSCollectionViewItem {
        let item = collectionView.makeItem(withIdentifier: TileItem.id, for: indexPath) as! TileItem
        let row = gridRow(indexPath)
        guard let folder = displayedFolder, let entry = folder.item(row: UInt32(row)), let path = folder.childPath(row: UInt32(row)) else {
            return item
        }
        item.path = path
        let tile = item.tile
        tile.style = viewMode
        if renaming?.row != row { Self.plainLabel(tile.label) }
        tile.label.stringValue = display.name(entry)
        if viewMode == .cards {
            var facts = [display.kind(entry)]
            if !entry.isDir { facts.append(display.size(entry)) }
            facts.append(display.date(entry.modifiedMs))
            tile.facts.stringValue = facts.joined(separator: "\n")
            tile.facts.textColor = Palette.of(collectionView).textSecondary
        }
        tile.label.textColor = Palette.of(collectionView).text
        tile.isVideo = !entry.isDir && (UTType(filenameExtension: (entry.name as NSString).pathExtension)?.conforms(to: .movie) ?? false)
        tile.alphaValue = entry.hidden || Clipboard.isCut(path) ? 0.6 : 1
        tile.isSelected = item.isSelected
        tile.detailTip = AppSettings.hoverDetails ? { [weak self] in self?.hoverDetails(row: row) } : nil
        tile.onStripedLine = { [weak self, weak item] in item.map { self?.onStripedLine($0) ?? false } ?? false }
        let thumbKey = ThumbnailCache.key(path, size: entry.size, modifiedMs: entry.modifiedMs)
        item.thumbKey = thumbKey
        let isLink = entry.link
        if AppSettings.showThumbnails, let thumb = ThumbnailCache.shared.cached(thumbKey) {
            tile.picture.image = isLink ? display.withLinkBadge(thumb) : thumb
            tile.isThumbnail = true
        } else {
            tile.picture.image = display.icon(entry, path: path)
            tile.isThumbnail = false
            if !entry.isDir && AppSettings.showThumbnails && archive == nil {
                let scale = collectionView.window?.backingScaleFactor ?? 2
                ThumbnailCache.shared.request(path, key: thumbKey, scale: scale) { [weak item, weak self] image in
                    guard let self, let item, item.thumbKey == thumbKey else { return }
                    item.tile.picture.image = isLink ? self.display.withLinkBadge(image) : image
                    item.tile.isThumbnail = true
                }
            } else if entry.isDir && AppSettings.showThumbnails && archive == nil && !display.isPackage(entry)
                && !ItemDisplay.hasOwnIcon(path) {
                // a plain folder previews its contents (issue 3249); a package or a folder with an
                // icon of its own keeps that icon, already set above
                let scale = collectionView.window?.backingScaleFactor ?? 2
                ThumbnailCache.shared.requestFolderPreview(path, key: thumbKey, scale: scale) { [weak item, weak self] image in
                    guard let self, let item, item.thumbKey == thumbKey else { return }
                    item.tile.picture.image = isLink ? self.display.withLinkBadge(image) : image
                    item.tile.isThumbnail = true
                }
            }
        }
        return item
    }

    func collectionView(_ collectionView: NSCollectionView, didSelectItemsAt indexPaths: Set<IndexPath>) { selectionChanged() }
    func collectionView(_ collectionView: NSCollectionView, didDeselectItemsAt indexPaths: Set<IndexPath>) { selectionChanged() }

    func collectionView(_ collectionView: NSCollectionView, canDragItemsAt indexPaths: Set<IndexPath>, with event: NSEvent) -> Bool { true }

    func collectionView(_ collectionView: NSCollectionView, pasteboardWriterForItemAt indexPath: IndexPath) -> NSPasteboardWriting? {
        dragWriter(row: gridRow(indexPath))
    }

    func collectionView(_ collectionView: NSCollectionView, draggingSession session: NSDraggingSession, willBeginAt screenPoint: NSPoint, forItemsAt indexPaths: Set<IndexPath>) {
        dragBegan(rows: indexPaths.map { gridRow($0) }.sorted())
    }

    func collectionView(_ collectionView: NSCollectionView, draggingSession session: NSDraggingSession, endedAt screenPoint: NSPoint, dragOperation operation: NSDragOperation) {
        ArchiveDrag.current = nil
    }
}

/// A menu item that runs a closure.
final class ClosureMenuItem: NSMenuItem {
    private let handler: () -> Void

    init(title: String, handler: @escaping () -> Void) {
        self.handler = handler
        super.init(title: title, action: #selector(fire), keyEquivalent: "")
        target = self
    }

    @available(*, unavailable)
    required init(coder: NSCoder) { fatalError() }

    @objc private func fire() { handler() }
}

/// Widths the user dragged columns to (the others are automatic). A double click on a
/// column's edge forgets its width.
@MainActor
enum ColumnWidths {
    private static let key = "columnWidths"

    static func get(_ col: ListColumn) -> CGFloat? {
        (UserDefaults.standard.dictionary(forKey: key)?[col.rawValue] as? Double).map { CGFloat($0) }
    }

    static func set(_ col: ListColumn, _ width: CGFloat?) {
        var d = UserDefaults.standard.dictionary(forKey: key) ?? [:]
        d[col.rawValue] = width.map { Double($0) }
        UserDefaults.standard.set(d, forKey: key)
    }
}

// MARK: - drops

extension FileListController {
    /// The files on a drag's pasteboard.
    static func droppedURLs(_ info: NSDraggingInfo) -> [URL] {
        (info.draggingPasteboard.readObjects(forClasses: [NSURL.self], options: [.urlReadingFileURLsOnly: true]) as? [URL]) ?? []
    }

    /// Copy or move, as Finder decides it: ⌥ copies, ⌘ moves, else a move within a volume and a
    /// copy across volumes.
    static func dropKind(_ info: NSDraggingInfo, _ urls: [URL], into dest: URL) -> Transfer.Kind {
        let mods = NSEvent.modifierFlags
        if mods.contains(.option) { return .copy }
        if mods.contains(.command) { return .move }
        switch AppSettings.plainDrag {
        case "move": return .move
        case "copy": return .copy
        default: return Transfer.defaultKind(urls, into: dest)
        }
    }

    /// A drop that asks what to do: one made with the right button, or any plain one when
    /// Settings › Dragging and dropping says "Ask with a menu".
    static func dropAsks() -> Bool {
        if RightDrag.active { return true }
        return AppSettings.plainDrag == "ask" && NSEvent.modifierFlags.intersection([.option, .command]).isEmpty
    }

    /// The right-button drop's menu at the pointer: Move here, Copy here, Make alias here.
    func askDrop(_ urls: [URL], into dest: URL, in view: NSView) {
        let b = MenuBuilder()
        let auto = Transfer.defaultKind(urls, into: dest)
        b.add(String(localized: "Move here"), "move") { [weak self] in
            self?.transfer(urls, into: dest, kind: .move, selectHere: dest == self?.url)
        }
        b.add(String(localized: "Copy here"), "copy") { [weak self] in
            self?.transfer(urls, into: dest, kind: .copy, selectHere: dest == self?.url)
        }
        b.add(String(localized: "Make alias here"), "link") { [weak self] in
            self?.run { try urls.map { try FileOps.makeAlias($0, in: dest) } } done: { made in
                FileUndo.shared.record(.trash(made), title: String(localized: "Make Alias"))
                if dest == self?.url { self?.reloadSelecting(made.map(\.lastPathComponent)) }
            }
        }
        b.separator()
        b.add(String(localized: "Cancel")) {}
        let menu = b.done()
        // the item the drop would do by itself comes first in bold, as Windows shows it
        if let first = menu.items.first(where: { $0.title == (auto == .copy ? String(localized: "Copy here") : String(localized: "Move here")) }) {
            first.attributedTitle = NSAttributedString(string: first.title, attributes: [.font: NSFont.boldSystemFont(ofSize: NSFont.systemFontSize)])
        }
        let at = view.convert(view.window?.mouseLocationOutsideOfEventStream ?? .zero, from: nil)
        DispatchQueue.main.async { menu.popUp(positioning: nil, at: at, in: view) }
    }

    /// The folder a drop lands in: the folder row under the pointer, else the folder shown.
    fileprivate func dropTarget(row: Int?) -> URL? {
        guard archive == nil, let folder, let url else { return nil }
        if isGathered && row == nil { return nil }
        if let row, row >= 0, let item = folder.item(row: UInt32(row)), item.isDir, !display.isPackage(item),
            let p = folder.childPath(row: UInt32(row))
        {
            return URL(fileURLWithPath: p)
        }
        return url
    }

    fileprivate func validate(_ info: NSDraggingInfo, into dest: URL?) -> NSDragOperation {
        // files dropped on an archive that can be edited go into the folder shown in it
        if archive != nil {
            let fromHere = info.draggingSource as AnyObject? === table || info.draggingSource as AnyObject? === tiles
            return archiveEditable && !fromHere && !Self.droppedURLs(info).isEmpty ? .copy : []
        }
        guard let dest else { return [] }
        // out of an archive: written out, then copied here
        if ArchiveDrag.carries(info) { return .copy }
        let urls = Self.droppedURLs(info)
        // from another app with no file of its own (a browser's picture, a mail's attachment)
        if urls.isEmpty, ForeignDrop.carries(info) { return .copy }
        // nothing into itself, nothing back where it already is
        let d = dest.standardizedFileURL.path
        guard !urls.isEmpty, !urls.contains(where: { let s = $0.standardizedFileURL.path; return d == s || d.hasPrefix(s + "/") }) else { return [] }
        if urls.allSatisfy({ $0.deletingLastPathComponent().standardizedFileURL == dest.standardizedFileURL }) && Self.dropKind(info, urls, into: dest) == .move {
            return []
        }
        return Self.dropKind(info, urls, into: dest) == .copy ? .copy : .move
    }

    fileprivate func accept(_ info: NSDraggingInfo, into dest: URL?) -> Bool {
        if archive != nil {
            let urls = Self.droppedURLs(info).filter { !$0.path.hasPrefix(archive?.place.archive.path ?? "\u{0}") }
            guard archiveEditable, !urls.isEmpty, info.draggingSource as AnyObject? !== table, info.draggingSource as AnyObject? !== tiles else { return false }
            addToArchive(urls)
            return true
        }
        guard let dest, validate(info, into: dest) != [] else { return false }
        if ArchiveDrag.carries(info) {
            ArchiveDrag.drop(into: dest, window: card.window)
            return true
        }
        let urls = Self.droppedURLs(info)
        if urls.isEmpty, ForeignDrop.carries(info) {
            ForeignDrop.receive(info, into: dest) { [weak self] made, error in
                if let error { self?.onError?(error.localizedDescription) }
                guard !made.isEmpty else { return }
                FileUndo.shared.record(.trash(made), title: String(localized: "Drop"))
                if dest == self?.url { self?.reloadSelecting(made.map(\.lastPathComponent)) }
            }
            return true
        }
        if Self.dropAsks() {
            askDrop(urls, into: dest, in: viewMode == .details ? table : tiles)
            return true
        }
        transfer(urls, into: dest, kind: Self.dropKind(info, urls, into: dest), selectHere: dest == url)
        return true
    }

    /// Spring-loaded folders: hovering a dragged item over a folder opens it after Finder's springing delay.
    private func updateSpringLoad(for dest: URL?, valid: Bool) {
        guard valid, let dest, dest != url else {
            cancelSpringLoad()
            return
        }
        if springTarget == dest { return }
        cancelSpringLoad()
        let defaults = UserDefaults.standard
        if defaults.object(forKey: "com.apple.springing.enabled") != nil && !defaults.bool(forKey: "com.apple.springing.enabled") {
            return
        }
        let configured = defaults.double(forKey: "com.apple.springing.delay")
        let delay = configured > 0 ? min(max(configured, 0.2), 2.0) : 0.65
        springTarget = dest
        springTimer = Timer.scheduledTimer(withTimeInterval: delay, repeats: false) { [weak self] _ in
            Task { @MainActor [weak self] in
                guard let self, self.springTarget == dest else { return }
                self.cancelSpringLoad()
                self.onOpenFolder?(dest)
            }
        }
    }

    func cancelSpringLoad() {
        springTimer?.invalidate()
        springTimer = nil
        springTarget = nil
    }

    func tableView(_ tableView: NSTableView, validateDrop info: NSDraggingInfo, proposedRow row: Int, proposedDropOperation op: NSTableView.DropOperation) -> NSDragOperation {
        let onFolder = op == .on && dropTarget(row: row) != url
        if !onFolder { tableView.setDropRow(-1, dropOperation: .on) }
        let dest = dropTarget(row: onFolder ? row : nil)
        let res = validate(info, into: dest)
        updateSpringLoad(for: onFolder ? dest : nil, valid: !res.isEmpty)
        return res
    }

    func tableView(_ tableView: NSTableView, acceptDrop info: NSDraggingInfo, row: Int, dropOperation op: NSTableView.DropOperation) -> Bool {
        cancelSpringLoad()
        return accept(info, into: dropTarget(row: row >= 0 && op == .on ? row : nil))
    }

    func collectionView(_ collectionView: NSCollectionView, validateDrop info: NSDraggingInfo, proposedIndexPath path: AutoreleasingUnsafeMutablePointer<NSIndexPath>, dropOperation op: UnsafeMutablePointer<NSCollectionView.DropOperation>) -> NSDragOperation {
        let row = gridRow(path.pointee as IndexPath)
        let onFolder = op.pointee == .on && dropTarget(row: row) != url
        if !onFolder { op.pointee = .before }
        let dest = dropTarget(row: onFolder ? row : nil)
        let res = validate(info, into: dest)
        updateSpringLoad(for: onFolder ? dest : nil, valid: !res.isEmpty)
        return res
    }

    func collectionView(_ collectionView: NSCollectionView, acceptDrop info: NSDraggingInfo, indexPath: IndexPath, dropOperation op: NSCollectionView.DropOperation) -> Bool {
        cancelSpringLoad()
        return accept(info, into: dropTarget(row: op == .on ? gridRow(indexPath) : nil))
    }
}

// MARK: - scroll bars

extension FileListController {
    /// Appearance › Show scroll bars.
    func applyScrollBars() {
        for s in [scroll, tileScroll] {
            s.hasVerticalScroller = AppSettings.showScrollBars
        }
    }
}

// MARK: - layout per folder, grouping, extra columns

extension FileListController {
    /// The table's columns: Name, then those turned on (Settings › Layout › Details columns).
    func rebuildColumns() {
        for c in table.tableColumns { table.removeTableColumn(c) }
        columnsGathered = isGathered
        columnsCloud = isCloudFolder
        let cols = [ListColumn.name] + (isGathered ? [.folder] : []) + AppSettings.columns + (columnsCloud ? [.status] : [])
        for (i, col) in cols.enumerated() {
            let c = NSTableColumn(identifier: .init(col.rawValue))
            c.width = col.defaultWidth + (col == .name ? ListGeometry.lead : 0) + (i == cols.count - 1 ? geometry.trail : 0)
            c.minWidth = col == .name ? 120 + ListGeometry.lead : 56
            c.resizingMask = col == .name ? .autoresizingMask : .userResizingMask
            c.isHidden = col != .name && viewMode == .columns
            table.addTableColumn(c)
        }
        header.needsDisplay = true
    }

    /// Sorts the folder; a grouping sorts by what it groups by (folders stay first only where
    /// that keeps the groups whole), and inside each group by the column the user picked.
    func arrange(_ folder: Folder) {
        let column = groupBy.column?.sort ?? sortKey.sort
        let first = [.date, .name].contains(groupBy) ? false : foldersFirst
        let asc = groupBy == .date ? false : (groupBy == .none ? ascending : (groupBy.column == sortKey ? ascending : groupBy.column?.startsAscending ?? true))
        // a grouped list sorts each group's items by the column picked, when it is another one
        let within = groupBy.column.flatMap { $0 == sortKey ? nil : sortKey.sort }
        // by size, the folders go by the sizes worked out for them, those not counted yet last (issue 1348)
        if column == .size, archive == nil {
            var sizes: [String: UInt64] = [:]
            for row in 0..<folder.count() {
                guard let item = folder.item(row: row), item.isDir, let path = folder.childPath(row: row) else { continue }
                if let size = Self.volumeUsed(path) ?? Self.rememberedSize(Self.sizeKey(path), path: path) { sizes[item.name] = size }
            }
            folder.setDirSizes(sizes: sizes)
        }
        folder.arrange(column: column, ascending: asc, foldersFirst: first, showHidden: showHidden, filter: filter,
            thenColumn: within, thenAscending: ascending)
        foldGroups(folder)
        // the header marks the column picked (the one sorting inside the groups, when grouped)
        header.sortKey = within == nil ? (groupBy.column ?? sortKey) : sortKey
        header.ascending = within == nil ? asc : ascending
    }

    func computeGroups() {
        // a view without groups shows every row again
        if isFolded, !groupsApply, let folder { arrange(folder) }
        groupTitles = [:]
        foldedRows = []
        gridStarts = [0]
        gridTitles = []
        let grid = viewMode.isGrid
        defer {
            // the grid's sections carry headers only when there are groups
            let size = NSSize(width: 0, height: gridTitles.isEmpty ? 0 : GroupMetrics.header)
            if tileLayout.headerReferenceSize != size { tileLayout.headerReferenceSize = size }
        }
        // Carried titles are good for the one pass right after the arrange that made
        // them. A later pass works its titles out again, so changed rows stay right.
        let carriedAll = carriedTitles
        carriedTitles = nil
        guard groupBy != .none, viewMode == .details || grid, let folder else { return }
        var last: String?
        let carried = carriedAll?.count == Int(folder.count()) ? carriedAll : nil
        for r in 0..<folder.count() {
            let t: String
            if let carried {
                t = carried[Int(r)]
            } else {
                guard let item = folder.item(row: r) else { continue }
                t = Grouping.title(item, by: groupBy, display: display)
            }
            if t != last {
                groupTitles[Int(r)] = t
                if collapsedGroups.contains(t) { foldedRows.insert(Int(r)) }
            }
            last = t
        }
        if grid {
            let starts = groupTitles.keys.sorted()
            if !starts.isEmpty {
                gridStarts = starts
                gridTitles = starts.map { groupTitles[$0] ?? "" }
            }
            groupTitles = [:]
        }
    }

    func tableView(_ tableView: NSTableView, heightOfRow row: Int) -> CGFloat {
        if foldedRows.contains(row) { return GroupMetrics.header }
        // Columns: the side columns' row height (they have no compact one), so all rows line up
        if viewMode == .columns { return ColumnMetrics.rowH }
        return Metrics.rowHeight + (groupTitles[row] == nil ? 0 : GroupMetrics.header)
    }

    /// A folded group's row is its header: it cannot be selected.
    func tableView(_ tableView: NSTableView, selectionIndexesForProposedSelection proposed: IndexSet) -> IndexSet {
        foldedRows.isEmpty ? proposed : proposed.subtracting(IndexSet(foldedRows))
    }

    // MARK: folding groups

    /// Whether the folder is shown in groups (the "all groups" button and key apply).
    var groupsApply: Bool { groupBy != .none && (viewMode == .details || viewMode.isGrid) }

    var allGroupsFolded: Bool { !groupCounts.isEmpty && groupCounts.keys.allSatisfy(collapsedGroups.contains) }

    /// Folds a group, or opens it again.
    func toggleGroup(_ title: String) {
        if collapsedGroups.contains(title) { collapsedGroups.remove(title) } else { collapsedGroups.insert(title) }
        rearrange()
        updateCommands()
    }

    /// Folds every group, or opens them all when all are folded (⌃⇧G, as Ctrl+Shift+G on Windows).
    func toggleAllGroups() {
        guard groupsApply, !groupCounts.isEmpty else { return }
        if allGroupsFolded { collapsedGroups.subtract(groupCounts.keys) } else { collapsedGroups.formUnion(groupCounts.keys) }
        rearrange()
        updateCommands()
    }

    /// Counts the groups and takes the items of folded ones out of the rows shown, all but each
    /// group's first (which carries the header). Runs right after `Folder.arrange`.
    private func foldGroups(_ folder: Folder) {
        groupCounts = [:]
        isFolded = false
        carriedTitles = nil
        guard groupsApply else { return }
        var drop: [UInt32] = []
        var titles: [String] = []
        var complete = true
        var last: String?
        for r in 0..<folder.count() {
            guard let item = folder.item(row: r) else { complete = false; titles.append(last ?? ""); continue }
            let t = Grouping.title(item, by: groupBy, display: display)
            titles.append(t)
            groupCounts[t, default: 0] += 1
            if t == last, collapsedGroups.contains(t) { drop.append(r) }
            last = t
        }
        if !drop.isEmpty {
            let dropped = Set(drop)
            if complete {
                carriedTitles = titles.enumerated().filter { !dropped.contains(UInt32($0.offset)) }.map(\.element)
            }
            folder.fold(rows: drop)
            isFolded = true
        } else if complete {
            carriedTitles = titles
        }
    }

    /// Tags and Git states for the folder, read off the main thread when their columns are on;
    /// tags for the dots beside the names too, but not over the network (a question per file).
    /// `same`: the folder already shown keeps what it has until the new values are here, or the
    /// dots would blink at each change in it.
    func loadColumnData(_ dir: URL, same: Bool = false) {
        columnLoadGeneration += 1
        let generation = columnLoadGeneration
        if !same || archive != nil {
            tagsByName = [:]
            gitByName = [:]
            propsByName = [:]
        }
        guard archive == nil else { return }
        let wantTags = AppSettings.showsColumn(.tags) || viewMode == .details && !onNetwork, wantGit = AppSettings.showsColumn(.git)
        let props = ListColumn.optional.filter { $0.isProperty && AppSettings.showsColumn($0) }
        guard wantTags || wantGit || !props.isEmpty else { return }
        DispatchQueue.global(qos: .utility).async { [weak self] in
            func current() -> Bool {
                var ok = false
                DispatchQueue.main.sync { MainActor.assumeIsolated { ok = self?.columnLoadGeneration == generation } }
                return ok
            }
            var tags: [String: [String]] = [:]
            let names = (wantTags || !props.isEmpty) ? ((try? FileManager.default.contentsOfDirectory(atPath: dir.path)) ?? []) : []
            if wantTags {
                for (i, n) in names.enumerated() {
                    if i % 256 == 255 && !current() { return }
                    if let t = try? dir.appendingPathComponent(n).resourceValues(forKeys: [.tagNamesKey]).tagNames, !t.isEmpty {
                        tags[n] = t
                    }
                }
            }
            guard current() else { return }
            let git = wantGit ? (GitStatus.read(dir) ?? [:]) : [:]
            let found = props.isEmpty ? [:] : SpotlightProps.read(dir, props, names: names)
            DispatchQueue.main.async {
                MainActor.assumeIsolated { [weak self] in
                    guard let self, self.columnLoadGeneration == generation,
                          self.url?.standardizedFileURL == dir.standardizedFileURL else { return }
                    // nothing new to draw: a name being edited keeps its field
                    guard tags != self.tagsByName || git != self.gitByName || found != self.propsByName else { return }
                    self.tagsByName = tags
                    self.gitByName = git
                    self.propsByName = found
                    if self.viewMode == .details { self.table.reloadData() }
                }
            }
        }
    }

    /// Before a folder opens: its own layout (each folder keeps its own), else the defaults.
    func prepareLayout(for url: URL) {
        guard !AppSettings.syncLayout else {
            // Layout > Remember the sort order: the sort of this folder (or the last one chosen anywhere)
            if AppSettings.rememberSort {
                let own = AppSettings.sortScope == "folder" ? FolderSorts.get(url) : nil
                sortKey = own?.sort ?? AppSettings.sortKey
                ascending = own?.ascending ?? !AppSettings.descending
            }
            return
        }
        let l = FolderLayouts.get(url)
        let mode = l?.view ?? AppSettings.defaultView
        if mode != viewMode {
            viewMode = mode
            applyViewModeQuietly()
        }
        sortKey = l?.sort ?? AppSettings.sortKey
        ascending = l?.ascending ?? !AppSettings.descending
        groupBy = l?.group ?? AppSettings.groupBy
    }

    /// Layout › Adaptive: a folder of mostly pictures and videos shows as tiles (unless it
    /// remembers a layout of its own).
    func adaptLayout(for url: URL) {
        guard AppSettings.adaptiveLayout, archive == nil, let folder else { return }
        // A view picked by hand in this folder holds until Adaptive is turned on
        // again (#3689), so Back and Forward and the reload after a delete keep it.
        if url.isFileURL, let manual = AdaptiveManualViews.get(url) {
            if manual != viewMode {
                viewMode = manual
                applyViewModeQuietly()
                reloadItems()
            }
            return
        }
        guard AppSettings.syncLayout || FolderLayouts.get(url) == nil else { return }
        let n = min(folder.count(), 300)
        guard n >= 4 else { return }
        let media: Set<String> = ["jpg", "jpeg", "png", "heic", "heif", "gif", "webp", "tif", "tiff", "bmp", "raw", "cr2", "nef", "arw", "dng",
                                  "mp4", "mov", "m4v", "avi", "mkv", "webm"]
        var count = 0
        for r in 0..<n where media.contains(folder.item(row: r)?.ext ?? "") { count += 1 }
        let want: ViewMode = Double(count) / Double(n) >= 0.6 ? .tiles : .details
        // a folder the user put in another grid style keeps it
        if want == .tiles && viewMode.isGrid { return }
        if want != viewMode {
            viewMode = want
            applyViewModeQuietly()
            reloadItems()
        }
    }

    /// Each folder keeps its own: the current layout is written for it.
    func rememberLayout() {
        guard !AppSettings.syncLayout, let url, archive == nil else { return }
        FolderLayouts.set(url, .init(view: viewMode, sort: sortKey, ascending: ascending, group: groupBy))
    }
}

// MARK: - progress in the status bar

extension FileListController {
    @objc func statusCenterChanged() {
        let running = StatusCenter.shared.cards.filter { $0.state == .running }
        ProgressCard.shared.update(running)
        guard AppSettings.progressPlace == "status", let card = running.first else {
            status.progress = ""
            status.progressFraction = nil
            return
        }
        var text = card.title
        if card.total > 0 { text += String(format: " — %d%%", Int(Double(card.done) / Double(card.total) * 100)) }
        if card.speed > 0 { text += " · " + formatSize(bytes: UInt64(card.speed)) + "/s" }
        if running.count > 1 { text += " (+\(running.count - 1))" }
        status.progress = text
        status.progressFraction = card.total > 0 ? Double(card.done) / Double(card.total) : nil
    }


}

/// Advanced › Show progress › On a floating card: a small card at the bottom right of the
/// front window while something is being copied.
@MainActor
final class ProgressCard {
    static let shared = ProgressCard()
    private var panel: NSPanel?
    private let label = NSTextField(labelWithString: "")
    private let bar = NSProgressIndicator()

    func update(_ running: [StatusCenter.Card]) {
        guard AppSettings.progressPlace == "card", let card = running.first, let window = NSApp.keyWindow ?? NSApp.mainWindow else {
            panel?.orderOut(nil)
            return
        }
        let p = panel ?? make()
        var text = card.title
        if card.speed > 0 { text += "\n" + formatSize(bytes: UInt64(card.speed)) + "/s" }
        if running.count > 1 { text += "  (+\(running.count - 1))" }
        label.stringValue = text
        bar.isIndeterminate = card.total == 0
        bar.doubleValue = card.total > 0 ? Double(card.done) / Double(card.total) * 100 : 0
        let f = window.frame
        p.setFrameOrigin(NSPoint(x: f.maxX - p.frame.width - 20, y: f.minY + 20))
        if !p.isVisible { p.orderFront(nil) }
        if p.parent == nil { window.addChildWindow(p, ordered: .above) }
    }

    private func make() -> NSPanel {
        let p = NSPanel(contentRect: NSRect(x: 0, y: 0, width: 300, height: 74), styleMask: [.nonactivatingPanel, .borderless], backing: .buffered, defer: false)
        p.isFloatingPanel = true
        p.backgroundColor = .clear
        p.hasShadow = true
        let glass = NSGlassEffectView(frame: p.contentView!.bounds)
        glass.cornerRadius = 14
        glass.autoresizingMask = [.width, .height]
        let content = NSView(frame: glass.bounds)
        label.frame = NSRect(x: 14, y: 26, width: 272, height: 38)
        label.font = Metrics.textXs
        label.maximumNumberOfLines = 2
        label.lineBreakMode = .byTruncatingMiddle
        bar.frame = NSRect(x: 14, y: 12, width: 272, height: 8)
        bar.style = .bar
        bar.minValue = 0
        bar.maxValue = 100
        content.addSubview(label)
        content.addSubview(bar)
        glass.contentView = content
        p.contentView = glass
        panel = p
        return p
    }
}

/// The property columns' values (Windows' "More columns…"), read from Spotlight's metadata.
enum SpotlightProps {
    /// For each item in `dir` that has any of `columns`: its texts. Blocks: off the main thread.
    nonisolated static func read(_ dir: URL, _ columns: [ListColumn], names given: [String]? = nil) -> [String: [ListColumn: String]] {
        let names = given ?? ((try? FileManager.default.contentsOfDirectory(atPath: dir.path)) ?? [])
        var out: [String: [ListColumn: String]] = [:]
        // a folder of many thousands: only the first 5000 are read, so it never holds up
        for n in names.prefix(5000) {
            let path = dir.appendingPathComponent(n).path
            guard let md = MDItemCreate(nil, path as CFString) else { continue }
            func value(_ key: CFString) -> Any? { MDItemCopyAttribute(md, key) }
            var row: [ListColumn: String] = [:]
            for c in columns {
                switch c {
                case .dimensions:
                    if let w = value(kMDItemPixelWidth) as? Int, let h = value(kMDItemPixelHeight) as? Int { row[c] = "\(w) × \(h)" }
                case .duration:
                    if let s = value(kMDItemDurationSeconds) as? Double, s > 0 {
                        let t = Int(s.rounded())
                        row[c] = t >= 3600 ? String(format: "%d:%02d:%02d", t / 3600, t / 60 % 60, t % 60) : String(format: "%d:%02d", t / 60, t % 60)
                    }
                case .artist:
                    if let a = value(kMDItemAuthors) as? [String], !a.isEmpty { row[c] = a.joined(separator: ", ") }
                case .album:
                    if let a = value(kMDItemAlbum) as? String { row[c] = a }
                case .title:
                    if let t = value(kMDItemTitle) as? String { row[c] = t }
                case .camera:
                    if let m = value(kMDItemAcquisitionModel) as? String { row[c] = m }
                default: break
                }
            }
            if !row.isEmpty { out[n] = row }
        }
        return out
    }
}
