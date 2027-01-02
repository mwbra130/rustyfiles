import AppKit
import Quartz
import QuickLookThumbnailing
import ImageIO
import UniformTypeIdentifiers

/// The grid view's Tiles style, sized as on Windows at its default size (folder_view.rs
/// `GRID_SIZES[2]`): tiles 124 wide in rows 150 high with 4 between them, the picture asked
/// for at 128 and drawn at 96, the label `text_xs`, centred, at most two lines.
enum TileMetrics {
    /// folder_view.rs `GRID_SIZES`: (tile width, row height, picture asked for), smallest first.
    static let sizes: [(CGFloat, CGFloat, CGFloat)] = [(76, 94, 64), (92, 112, 80), (124, 150, 128), (172, 204, 192), (236, 276, 272)]
    /// The size chosen in the Layout flyout (0…4, 2 by default).
    static var size: Int {
        let v = UserDefaults.standard.object(forKey: "tileSize") as? Int ?? 2
        return min(max(v, 0), sizes.count - 1)
    }
    /// Settings › Appearance › Compact items: tiles closer together, names closer to their pictures.
    static var compact: Bool { UserDefaults.standard.bool(forKey: "compactItems") }
    static var width: CGFloat { sizes[size].0 - (compact ? 8 : 0) }
    /// Lines of a name under a tile (2 to 4; Windows' tile_name_lines, issue 452): the row grows
    /// by a line for each one past two.
    static var nameLines: Int { min(max(UserDefaults.standard.object(forKey: "tileNameLines") as? Int ?? 2, 2), 4) }
    static var rowHeight: CGFloat { sizes[size].1 + CGFloat(nameLines - 2) * lineHeight - (compact ? 4 : 0) }
    /// One line of `text_xs` (12 pt).
    static let lineHeight: CGFloat = 15
    static let gap: CGFloat = 4
    /// The picture drawn: three quarters of the one asked for.
    static var visual: CGFloat { sizes[size].2 * 0.75 }
    /// The grid's own padding (`py_2`, `px 6`).
    static let padX: CGFloat = 6
    static let padY: CGFloat = 8
}

/// Thumbnails from Quick Look, made off the main thread. They are kept up to 256 MB, the
/// least recently made going first (issue 324: kept for the whole session, a long one of
/// picture folders ran into tens of GB). A file Quick Look can't picture keeps its icon.
@MainActor
final class ThumbnailCache {
    static let shared = ThumbnailCache()
    private let images: NSCache<NSString, NSImage> = {
        let c = NSCache<NSString, NSImage>()
        c.totalCostLimit = 256 << 20
        return c
    }()
    private var failed: Set<String> = []
    /// Past this many remembered keys the whole cache is dropped: the image cache evicts
    /// on its own, but these sets would otherwise grow for the whole session.
    private static let keyCap = 20_000
    private func note(_ key: String, failed isFailed: Bool) {
        if keys.count + failed.count >= Self.keyCap { clear() }
        if isFailed { failed.insert(key) } else { keys.insert(key) }
    }
    /// The paths pictures were kept for (NSCache can't be walked): `forget(under:)` finds a
    /// folder's among them without listing the folder again (issue 1693).
    private var keys: Set<String> = []
    private var pending: [String: [(NSImage) -> Void]] = [:]

    /// What a picture is kept under: the path with the size and modification time the listing
    /// has, so a file replaced in place (Finder's Replace) is pictured again and not shown with
    /// its old picture until the folder is left (issue 1976). Starts with the path, which
    /// `forget(under:)` relies on. A replacement with the same size and time keeps the old one.
    nonisolated static func key(_ path: String, size: UInt64, modifiedMs: Int64) -> String {
        "\(path)\u{0}\(size)\u{0}\(modifiedMs)"
    }

    func cached(_ key: String) -> NSImage? { images.object(forKey: key as NSString) }

    /// Calls `done` with the thumbnail of the file at `path` when there is one (not at all when
    /// there is none). `key` comes from `key(_:size:modifiedMs:)`.
    func request(_ path: String, key: String, scale: CGFloat, done: @escaping (NSImage) -> Void) {
        if let image = cached(key) { return done(image) }
        guard !failed.contains(key) else { return }
        if pending[key] != nil {
            pending[key]?.append(done)
            return
        }
        pending[key] = [done]
        let side = TileMetrics.visual
        let request = QLThumbnailGenerator.Request(
            fileAt: URL(fileURLWithPath: path), size: CGSize(width: side, height: side), scale: scale, representationTypes: .thumbnail)
        QLThumbnailGenerator.shared.generateBestRepresentation(for: request) { rep, _ in
            let cg = rep?.cgImage
            Task { @MainActor in
                let waiting = ThumbnailCache.shared.pending.removeValue(forKey: key) ?? []
                guard let cg else {
                    ThumbnailCache.shared.note(key, failed: true)
                    return
                }
                let image = NSImage(cgImage: cg, size: NSSize(width: CGFloat(cg.width) / scale, height: CGFloat(cg.height) / scale))
                ThumbnailCache.shared.note(key, failed: false)
                ThumbnailCache.shared.images.setObject(image, forKey: key as NSString, cost: cg.bytesPerRow * cg.height)

                waiting.forEach { $0(image) }
            }
        }
    }

    /// A folder's preview (issue 3249): a collage of its picturable children's thumbnails,
    /// kept under the folder's own `key` like a file's thumbnail, so `cached(_:)` and the
    /// tile's late-arrival guard work for it unchanged. Quick Look returns nothing for a
    /// folder path, so the collage is composed here, off the main thread. A folder with no
    /// picturable direct children lands in `failed` (no retry loop), as a file Quick Look
    /// can't picture does; a child added or removed bumps the folder's `modifiedMs`, hence
    /// its key, so it is asked again then. A child picture replaced in place does not bump
    /// the folder's time: the old collage stays until something forgets it (issue 1976's
    /// file case has no such gap, because the file's own time changes).
    func requestFolderPreview(_ path: String, key: String, scale: CGFloat, done: @escaping (NSImage) -> Void) {
        if let image = cached(key) { return done(image) }
        guard !failed.contains(key) else { return }
        if pending[key] != nil {
            pending[key]?.append(done)
            return
        }
        pending[key] = [done]
        let side = TileMetrics.visual
        Task.detached(priority: .utility) {
            let cg = ThumbnailCache.folderCollage(path, side: side, scale: scale)
            Task { @MainActor in
                let waiting = ThumbnailCache.shared.pending.removeValue(forKey: key) ?? []
                guard let cg else {
                    ThumbnailCache.shared.note(key, failed: true)
                    return
                }
                let image = NSImage(cgImage: cg, size: NSSize(width: side, height: side))
                ThumbnailCache.shared.note(key, failed: false)
                ThumbnailCache.shared.images.setObject(image, forKey: key as NSString, cost: cg.bytesPerRow * cg.height)

                waiting.forEach { $0(image) }
            }
        }
    }

    /// Up to four direct children, by name, their thumbnails in one square: the listing is
    /// cut short after this many entries so a huge folder cannot stall it (issue 3249).
    nonisolated static func folderCollage(_ path: String, side: CGFloat, scale: CGFloat, onlineOnly: (String) -> Bool = FileListController.isOnlineOnly) -> CGImage? {
        // (scan cap, pictures taken) — bounds the work a folder tile can cause
        let scanCap = 64, take = 4
        // the smallest `scanCap` names, kept while enumerating: sorting every child of a
        // huge folder to look at 64 of them defeats the cap
        guard let walk = FileManager.default.enumerator(at: URL(fileURLWithPath: path), includingPropertiesForKeys: nil,
                                                         options: [.skipsSubdirectoryDescendants]) else { return nil }
        var first: [String] = []
        for case let url as URL in walk {
            let name = url.lastPathComponent
            if first.count < scanCap {
                first.append(name)
                if first.count == scanCap { first.sort() }
            } else if name < first[scanCap - 1] {
                first[scanCap - 1] = name
                first.sort()
            }
        }
        if first.count < scanCap { first.sort() }
        var images: [CGImage] = []
        for name in first {
            guard images.count < take else { break }
            let child = (path as NSString).appendingPathComponent(name)
            // only plain files: a subfolder (or a package, which is a directory) is not pictured.
            // lstat instead of attributesOfItem, which also lists xattrs (issue 7622); not stat: a link to an online-only
            // file would pass both checks, and opening it downloads the file.
            var st = stat()
            guard lstat(child, &st) == 0, st.st_mode & S_IFMT == S_IFREG else { continue }
            // A dataless file is never opened for a collage: ImageIO or a thumbnail decode would
            // make a provider that materializes on read download the whole file (issue 7622).
            guard !onlineOnly(child) else { continue }
            guard let type = UTType(filenameExtension: (name as NSString).pathExtension),
                  type.conforms(to: .image) || type.conforms(to: .movie) else { continue }
            if let cg = childThumbnail(child, side: side, scale: scale) { images.append(cg) }
        }
        guard !images.isEmpty else { return nil }
        let px = Int((side * scale).rounded())
        guard px > 0,
              let ctx = CGContext(data: nil, width: px, height: px, bitsPerComponent: 8, bytesPerRow: 0,
                                  space: CGColorSpaceCreateDeviceRGB(), bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)
        else { return nil }
        ctx.setFillColor(CGColor(gray: 0.92, alpha: 1))
        ctx.fill(CGRect(x: 0, y: 0, width: px, height: px))
        let cols = images.count == 1 ? 1 : 2
        let rows = (images.count + cols - 1) / cols
        let cellW = px / cols, cellH = px / rows
        for (i, cg) in images.enumerated() {
            // first child top-left: CG draws from the bottom, so row 0 is the top band
            let cell = CGRect(x: (i % cols) * cellW, y: px - (i / cols + 1) * cellH, width: cellW, height: cellH)
            let cover = max(CGFloat(cellW) / CGFloat(cg.width), CGFloat(cellH) / CGFloat(cg.height))
            let drawn = CGRect(x: cell.midX - CGFloat(cg.width) * cover / 2, y: cell.midY - CGFloat(cg.height) * cover / 2,
                               width: CGFloat(cg.width) * cover, height: CGFloat(cg.height) * cover)
            ctx.saveGState()
            ctx.clip(to: cell)
            ctx.draw(cg, in: drawn)
            ctx.restoreGState()
        }
        return ctx.makeImage()
    }

    /// One child's thumbnail: ImageIO for a still picture (no generator startup), Quick Look
    /// for what ImageIO cannot read (a video) — waited for here, on a background thread (issue 3249).
    nonisolated static func childThumbnail(_ path: String, side: CGFloat, scale: CGFloat, onlineOnly: (String) -> Bool = FileListController.isOnlineOnly) -> CGImage? {
        guard !onlineOnly(path) else { return nil } // issue 7622: opening a dataless child downloads it
        let maxPx = Int((side * scale).rounded())
        if let source = CGImageSourceCreateWithURL(URL(fileURLWithPath: path) as CFURL, nil) {
            let options = [kCGImageSourceCreateThumbnailFromImageAlways: true,
                           kCGImageSourceCreateThumbnailWithTransform: true,
                           kCGImageSourceThumbnailMaxPixelSize: maxPx] as CFDictionary
            if let cg = CGImageSourceCreateThumbnailAtIndex(source, 0, options) { return cg }
        }
        let done = DispatchSemaphore(value: 0)
        var result: CGImage?
        let request = QLThumbnailGenerator.Request(fileAt: URL(fileURLWithPath: path),
                                                   size: CGSize(width: side, height: side), scale: scale, representationTypes: .thumbnail)
        QLThumbnailGenerator.shared.generateBestRepresentation(for: request) { rep, _ in
            result = rep?.cgImage
            done.signal()
        }
        _ = done.wait(timeout: .now() + 10)
        return result
    }

    /// Forgets every thumbnail (Advanced › Cache › Clear).
    func clear() {
        images.removeAllObjects()
        failed = []
        keys = []
    }

    /// Forgets a folder's thumbnails (its files changed). Only the paths kept are looked at: the
    /// folder is not listed again, which on a slow share held up the window (issue 1693).
    func forget(under dir: String) {
        let prefix = dir.hasSuffix("/") ? dir : dir + "/"
        // a folder's own preview is kept under its path itself, not under `dir + "/"` (issue 3249)
        let own = dir + "\u{0}"
        let gone = keys.filter { $0.hasPrefix(prefix) || $0.hasPrefix(own) }
        for path in gone { images.removeObject(forKey: path as NSString) }
        keys.subtract(gone)
        failed = failed.filter { !$0.hasPrefix(prefix) && !$0.hasPrefix(own) }
    }
}

/// One tile (folder_view.rs, grid): radius 8, `p_1`, the picture in a box 4 larger than it,
/// the name under it. Selected: selection fill and a 1 px `selection_border`; hover: hover fill.
final class TileView: HoverView, NSViewToolTipOwner {
    /// Settings › Files › Show details on hover: the text, asked for only when the tip shows.
    var detailTip: (() -> String?)? { didSet { needsLayout = true } }

    nonisolated func view(_ view: NSView, stringForToolTip tag: NSView.ToolTipTag, point: NSPoint, userData data: UnsafeMutableRawPointer?) -> String {
        MainActor.assumeIsolated { detailTip?() ?? "" }
    }

    let picture = NSImageView()
    let label = NSTextField(wrappingLabelWithString: "")
    /// Cards: the type, size and date beside the picture.
    let facts = NSTextField(wrappingLabelWithString: "")
    /// Tiles, Cards or List (folder_view.rs `GridStyle`).
    var style: ViewMode = .tiles {
        didSet {
            guard style != oldValue else { return }
            applyStyle()
            needsLayout = true
        }
    }
    var isSelected = false { didSet { needsDisplay = true } }
    /// Tiles: a selected tile shows its full name, wrapped over the tiles below like Finder,
    /// instead of the two-line "…" clamp (issue 2586). The tile frames do not move.
    var showsFullName = false { didSet { needsLayout = true } }
    /// Appearance › Alternating row colors, in List: whether the tile stands on a shaded line.
    /// Asked when the tile draws, since the line a tile is on changes with the layout.
    var onStripedLine: (() -> Bool)?
    /// (a tile moved by the layout may now be on the other kind of line)
    override var frame: NSRect { didSet { if style == .list && frame.origin != oldValue.origin { needsDisplay = true } } }
    var isThumbnail = false { didSet { picture.layer?.cornerRadius = isThumbnail ? 4 : 0 } }
    /// A small play mark on a video's picture, so it is told from a photo (Windows' video_badge).
    let badge = NSImageView()
    var isVideo = false { didSet { if isVideo != oldValue { applyStyle(); needsLayout = true } } }

    override init(frame: NSRect) {
        super.init(frame: frame)
        picture.imageScaling = .scaleProportionallyUpOrDown
        picture.wantsLayer = true
        picture.layer?.masksToBounds = true
        // an image view takes dragged pictures and files itself, so a drop on it never reached
        // the folder under it (issue 3800); once taken off, a new picture does not put them back
        picture.unregisterDraggedTypes()
        label.font = Metrics.textXs
        label.alignment = .center
        // two lines at most (Settings › Name lines in the grid), the last ending in "…"
        label.maximumNumberOfLines = TileMetrics.nameLines
        label.lineBreakMode = .byWordWrapping
        label.cell?.truncatesLastVisibleLine = true
        label.cell?.lineBreakMode = .byWordWrapping
        facts.font = Metrics.textXs
        facts.maximumNumberOfLines = 3
        facts.isHidden = true
        addSubview(picture)
        addSubview(label)
        addSubview(facts)
        badge.image = NSImage(systemSymbolName: "play.circle.fill", accessibilityDescription: nil)?
            .withSymbolConfiguration(.init(paletteColors: [.white, NSColor.black.withAlphaComponent(0.55)]))
        badge.imageScaling = .scaleProportionallyUpOrDown
        badge.isHidden = true
        badge.unregisterDraggedTypes()
        addSubview(badge)
    }

    private func applyStyle() {
        switch style {
        case .cards:
            label.font = Metrics.textSmMedium
            label.alignment = .left
            label.maximumNumberOfLines = 1
            label.cell?.lineBreakMode = .byTruncatingTail
            facts.isHidden = false
        case .list:
            label.font = Metrics.textSm
            label.alignment = .left
            label.maximumNumberOfLines = 1
            label.cell?.lineBreakMode = .byTruncatingTail
            facts.isHidden = true
        default:
            label.font = Metrics.textXs
            label.alignment = .center
            label.maximumNumberOfLines = TileMetrics.nameLines
            label.cell?.lineBreakMode = .byWordWrapping
            facts.isHidden = true
        }
        badge.isHidden = !(isVideo && style == .tiles && AppSettings.videoBadge)
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) { fatalError() }

    override func layout() {
        super.layout()
        removeAllToolTips()
        if detailTip != nil { addToolTip(bounds, owner: self, userData: nil) }
        switch style {
        case .cards:
            // px_2 gap_3: the picture 60 (in a box of 64), the name and the facts beside it
            let side: CGFloat = 60
            picture.frame = NSRect(x: 8 + 2, y: (bounds.height - side) / 2, width: side, height: side)
            let x = 8 + side + 4 + 12, w = bounds.width - x - 8
            let lh = ceil(Metrics.textSmMedium.ascender - Metrics.textSmMedium.descender) + 2
            let fh = min(facts.sizeThatFits(NSSize(width: w, height: 100)).height, 3 * 16)
            let top = (bounds.height - lh - 2 - fh) / 2
            label.frame = NSRect(x: x, y: top, width: w, height: lh)
            facts.frame = NSRect(x: x, y: top + lh + 2, width: w, height: fh)
            return
        case .list:
            // px_2 gap_2: a 20 icon and the name
            picture.frame = NSRect(x: 8, y: (bounds.height - 20) / 2, width: 20, height: 20)
            let lh = ceil(Metrics.textSm.ascender - Metrics.textSm.descender) + 2
            label.frame = NSRect(x: 8 + 20 + 8, y: (bounds.height - lh) / 2, width: bounds.width - 44, height: lh)
            return
        default: break
        }
        let box = TileMetrics.visual + 4
        let boxX = (bounds.width - box) / 2
        picture.frame = NSRect(x: boxX + 2, y: 4 + 2, width: TileMetrics.visual, height: TileMetrics.visual)
        let b = max(16, min(28, TileMetrics.visual / 4))
        // keep bottom-left free for the symlink arrow badge (issue 5449)
        badge.frame = NSRect(x: picture.frame.maxX - b - 4, y: picture.frame.maxY - b - 4, width: b, height: b)
        let under: CGFloat = TileMetrics.compact ? 1 : 4
        let lw = bounds.width - 8
        if showsFullName && style == .tiles {
            // selected: no clamp, the label grows to its full height over the tiles below (issue 2586)
            label.maximumNumberOfLines = 0
            let fit = label.sizeThatFits(NSSize(width: lw, height: .greatestFiniteMagnitude)).height
            label.frame = NSRect(x: 4, y: 4 + box + under, width: lw, height: fit)
        } else {
            label.maximumNumberOfLines = TileMetrics.nameLines
            label.frame = NSRect(x: 4, y: 4 + box + under, width: lw, height: bounds.height - (4 + box + under) - 4)
        }
    }

    /// Whether `p` (in the label) is on the name's text, not on the empty part beside or under it.
    func nameTextContains(_ p: NSPoint) -> Bool {
        let text = label.cell?.cellSize(forBounds: label.bounds) ?? .zero
        let x = label.alignment == .center ? (label.bounds.width - text.width) / 2 : 0
        return NSRect(x: x, y: 0, width: text.width, height: text.height).contains(p)
    }

    override func isAccessibilityElement() -> Bool { true }
    override func accessibilityRole() -> NSAccessibility.Role? { .cell }
    override func accessibilityLabel() -> String? {
        facts.isHidden || facts.stringValue.isEmpty ? label.stringValue : "\(label.stringValue), \(facts.stringValue)"
    }

    override func draw(_ dirtyRect: NSRect) {
        let p = Palette.of(self)
        let r = bounds.insetBy(dx: 0.5, dy: 0.5)
        let path = NSBezierPath(roundedRect: r, xRadius: Metrics.radius, yRadius: Metrics.radius)
        if isSelected {
            p.selection.setFill()
            path.fill()
            p.selectionBorder.setStroke()
            path.lineWidth = 1
            path.stroke()
        } else if hovered {
            (style == .list && AppSettings.alternatingRows ? p.stripeHover : p.hover).setFill()
            path.fill()
        } else if onStripedLine?() == true {
            p.stripe.setFill()
            path.fill()
        }
    }
}

final class TileItem: NSCollectionViewItem {
    static let id = NSUserInterfaceItemIdentifier("tile")
    var path = ""
    /// The thumbnail asked for (`ThumbnailCache.key`): an answer for an older version of the
    /// file, arriving late, is not put over the newer one (issue 1976).
    var thumbKey = ""

    var tile: TileView { view as! TileView }

    override func loadView() {
        view = TileView(frame: NSRect(origin: .zero, size: ViewMode.tiles.cellSize))
        textField = tile.label
        imageView = tile.picture
    }

    override func prepareForReuse() {
        super.prepareForReuse()
        tile.hoverPoint = nil
        tile.hovered = false
        tile.showsFullName = false
    }

    override var isSelected: Bool {
        didSet {
            tile.isSelected = isSelected
            tile.showsFullName = isSelected
            // the grown label paints over the tiles below, so the cell draws above them
            if isSelected { view.superview?.addSubview(view, positioned: .above, relativeTo: nil) }
        }
    }
}

/// The grid itself, with the same keys as the list.
@MainActor
final class TileCollectionView: NSCollectionView, NSServicesMenuRequestor {
    weak var list: FileListController?

    override func draw(_ dirtyRect: NSRect) {
        super.draw(dirtyRect)
        // Extend alternating row stripes below the last item line in List view (issue 3600).
        guard AppSettings.alternatingRows && AppSettings.extendAlternatingRows,
              let list, list.viewMode == .list, list.displayedFolder != nil,
              let layout = collectionViewLayout else { return }
        let rowH = ViewMode.list.cellSize.height
        let pitch = rowH + TileMetrics.gap
        let sections = numberOfSections
        var existingCount = 0
        var startY = TileMetrics.padY
        if list.listByColumns {
            let count = sections > 0 ? numberOfItems(inSection: 0) : 0
            if count > 0, let first = layout.layoutAttributesForItem(at: IndexPath(item: 0, section: 0))?.frame {
                // Only inspect items still positioned in column 0 during live resize (issue 3600).
                var maxMinY = first.minY
                for i in 1..<min(count, max(list.listRowsPerColumn, 1)) {
                    if let f = layout.layoutAttributesForItem(at: IndexPath(item: i, section: 0))?.frame,
                       abs(f.minX - first.minX) < 1 {
                        maxMinY = max(maxMinY, f.minY)
                    }
                }
                existingCount = Int(((maxMinY - first.minY) / pitch).rounded()) + 1
                startY = first.minY + CGFloat(existingCount) * pitch
            }
        } else if let lastSection = (0..<sections).reversed().first(where: { numberOfItems(inSection: $0) > 0 }) {
            let count = numberOfItems(inSection: lastSection)
            if let first = layout.layoutAttributesForItem(at: IndexPath(item: 0, section: lastSection))?.frame,
               let last = layout.layoutAttributesForItem(at: IndexPath(item: count - 1, section: lastSection))?.frame {
                existingCount = Int((abs(last.minY - first.minY) / pitch).rounded()) + 1
                startY = first.minY + CGFloat(existingCount) * pitch
            }
        }
        let visible = enclosingScrollView?.contentView.bounds ?? bounds
        let x = TileMetrics.padX
        let width = max(max(bounds.maxX, visible.maxX) - 2 * TileMetrics.padX, 0)
        let maxY = max(dirtyRect.maxY, visible.maxY)
        let p = Palette.of(self)
        for r in FileTableView.extraStripeRects(existingCount: existingCount, startY: startY, rowHeight: rowH, step: pitch, maxY: maxY, x: x, width: width)
            where r.intersects(dirtyRect) {
            Draw.roundedRect(r.insetBy(dx: 0.5, dy: 0.5), radius: Metrics.radius, fill: p.stripe)
        }
    }

    // a drag that went elsewhere, or was given up, no longer opens the folder it last rested on
    override func draggingExited(_ sender: NSDraggingInfo?) {
        super.draggingExited(sender)
        list?.cancelSpringLoad()
    }
    override func draggingEnded(_ sender: NSDraggingInfo) {
        // (seen on macOS 27; where NSCollectionView does not have it, calling it would end the app)
        if NSCollectionView.instancesRespond(to: #selector(NSDraggingDestination.draggingEnded(_:))) { super.draggingEnded(sender) }
        list?.cancelSpringLoad()
    }

    override func magnify(with event: NSEvent) { list?.pinched(event) }
    override func otherMouseUp(with event: NSEvent) {
        guard event.buttonNumber == 2, let list, let at = indexPathForItem(at: convert(event.locationInWindow, from: nil)) else { return super.otherMouseUp(with: event) }
        list.middleClicked(row: list.gridRow(at))
    }

    // Settings › Select on hover, in the grid too: resting on a tile for half a second selects it
    private var hoverTimer: Timer?
    private var hoverPath: IndexPath?

    override func updateTrackingAreas() {
        super.updateTrackingAreas()
        trackingAreas.filter { $0.owner === self }.forEach(removeTrackingArea)
        addTrackingArea(NSTrackingArea(rect: .zero, options: [.mouseMoved, .activeInKeyWindow, .inVisibleRect], owner: self))
    }

    override func mouseMoved(with event: NSEvent) {
        super.mouseMoved(with: event)
        guard AppSettings.selectOnHover else { return }
        let at = indexPathForItem(at: convert(event.locationInWindow, from: nil))
        guard at != hoverPath else { return }
        hoverPath = at
        hoverTimer?.invalidate()
        guard let at else { return }
        hoverTimer = Timer.scheduledTimer(withTimeInterval: 0.5, repeats: false) { [weak self] _ in
            MainActor.assumeIsolated {
                guard let self, self.hoverPath == at, NSEvent.pressedMouseButtons == 0, let list = self.list else { return }
                list.hoverSelect(list.gridRow(at))
            }
        }
    }
    override func scrollWheel(with event: NSEvent) {
        if list?.commandScrolled(event) == true { return }
        super.scrollWheel(with: list?.listByColumns == true ? Self.sideways(event) : event)
    }

    /// The List fills column by column and only moves sideways, so a mouse wheel turned up or
    /// down moves it left or right, as Explorer's List does (issue 3287). A trackpad already
    /// scrolls sideways by itself and is left alone.
    static func sideways(_ event: NSEvent) -> NSEvent {
        guard !event.hasPreciseScrollingDeltas, event.scrollingDeltaX == 0, event.scrollingDeltaY != 0,
              let cg = event.cgEvent?.copy() else { return event }
        let pairs: [(CGEventField, CGEventField)] = [
            (.scrollWheelEventDeltaAxis1, .scrollWheelEventDeltaAxis2),
            (.scrollWheelEventPointDeltaAxis1, .scrollWheelEventPointDeltaAxis2),
        ]
        for (v, h) in pairs {
            cg.setIntegerValueField(h, value: cg.getIntegerValueField(v))
            cg.setIntegerValueField(v, value: 0)
        }
        cg.setDoubleValueField(.scrollWheelEventFixedPtDeltaAxis2, value: cg.getDoubleValueField(.scrollWheelEventFixedPtDeltaAxis1))
        cg.setDoubleValueField(.scrollWheelEventFixedPtDeltaAxis1, value: 0)
        return NSEvent(cgEvent: cg) ?? event
    }

    override func becomeFirstResponder() -> Bool {
        let ok = super.becomeFirstResponder()
        if ok { list?.onFocus?() }
        return ok
    }

    override func keyDown(with event: NSEvent) {
        if list?.handleKey(event) == true { return }
        super.keyDown(with: event)
    }

    /// Whether a click on the item at `at` is one on the name of the only item selected: a moment later it
    /// starts the rename, as in Details (FileTableView.mouseDown), unless that click opens the item.
    private func startsRename(_ event: NSEvent, at: IndexPath) -> Bool {
        guard AppSettings.slowClickRename, event.clickCount == 1, let list, !list.opensOnSingleClick(row: list.gridRow(at)), selectionIndexPaths == [at],
              event.modifierFlags.intersection([.command, .shift, .control, .option]).isEmpty,
              window?.isKeyWindow == true, window?.firstResponder === self, let tile = (item(at: at) as? TileItem)?.tile
        else { return false }
        return tile.nameTextContains(tile.label.convert(event.locationInWindow, from: nil))
    }

    private var renameClick: (item: IndexPath, from: NSPoint)?

    /// (the grid is done with a click when the button is let go, not in mouseDown as the table is)
    override func mouseUp(with event: NSEvent) {
        super.mouseUp(with: event)
        guard let click = renameClick, let list, selectionIndexPaths == [click.item],
              hypot(event.locationInWindow.x - click.from.x, event.locationInWindow.y - click.from.y) < 4 else { return }
        list.scheduleClickRename(row: list.gridRow(click.item))
    }

    override func mouseDown(with event: NSEvent) {
        let point = convert(event.locationInWindow, from: nil)
        let downItem = indexPathForItem(at: point)
        list?.cancelClickRename()
        renameClick = downItem.flatMap { startsRename(event, at: $0) ? ($0, event.locationInWindow) : nil }
        if event.clickCount == 1, isSelectable, allowsMultipleSelection,
           downItem == nil,
           !event.modifierFlags.contains(.control) {
            let initial = selectionIndexPaths
            let toggle = event.modifierFlags.contains(.command)
            let extend = event.modifierFlags.contains(.shift)
            let dragged = SelectionMarquee.track(from: event, in: self) { rect in
                let hits = Set((collectionViewLayout?.layoutAttributesForElements(in: rect) ?? [])
                    .filter { $0.representedElementCategory == .item && $0.frame.intersects(rect) }
                    .compactMap(\.indexPath))
                let selection = toggle ? initial.symmetricDifference(hits) : extend ? initial.union(hits) : hits
                updateMarqueeSelection(selection)
            }
            if !dragged {
                window?.makeFirstResponder(self)
                if !toggle && !extend { updateMarqueeSelection([]) }
            }
            if initial != selectionIndexPaths {
                delegate?.collectionView?(self, didSelectItemsAt: selectionIndexPaths)
            }
            return
        }
        // Ctrl+double-click on a folder: a new tab, as a middle click does (issue 3256);
        // a file falls through to the normal double-click open below.
        if event.clickCount >= 2, event.modifierFlags.contains(.control), let at = downItem, let list,
           list.middleClicked(row: list.gridRow(at)) { return }
        super.mouseDown(with: event)
        if event.clickCount == 2 {
            if indexPathForItem(at: convert(event.locationInWindow, from: nil)) != nil {
                list?.openSelected()
            } else if !event.modifierFlags.contains(.control) {
                // Files › Double-click empty space to go up (issue 439)
                list?.emptySpaceDoubleClicked()
            }
        } else if event.clickCount == 1, let at = downItem,
                  !event.modifierFlags.contains(.control),
                  let up = NSApp.currentEvent, up.type == .leftMouseUp,
                  hypot(up.locationInWindow.x - event.locationInWindow.x, up.locationInWindow.y - event.locationInWindow.y) < 4,
                  indexPathForItem(at: convert(up.locationInWindow, from: nil)) == at,
                  selectionIndexPaths == [at],
                  let list {
            // Files › Open items with a single click, in grid layouts too (issue 1511)
            list.singleClickRow(list.gridRow(at), modifiers: event.modifierFlags)
        }
    }

    private func updateMarqueeSelection(_ selection: Set<IndexPath>) {
        guard selectionIndexPaths != selection else { return }
        selectionIndexPaths = selection
    }

    /// Right button on a tile: a drag with it asks Move / Copy / Alias on the drop (RightDrag).
    override func rightMouseDown(with event: NSEvent) {
        // A Ctrl+double-click may arrive as a right click instead of a left one: on a folder
        // it is the new-tab gesture, not the menu (issue 3256).
        if event.clickCount >= 2, event.modifierFlags.contains(.control),
           let at = indexPathForItem(at: convert(event.locationInWindow, from: nil)), let list,
           list.middleClicked(row: list.gridRow(at)) { return }
        guard let at = indexPathForItem(at: convert(event.locationInWindow, from: nil)), let list, list.archiveIsNil else {
            return super.rightMouseDown(with: event)
        }
        if !selectionIndexPaths.contains(at) {
            selectionIndexPaths = [at]
            delegate?.collectionView?(self, didSelectItemsAt: [at])
        }
        if RightDrag.track(event, in: self, urls: { list.selectedURLs }) { return }
        super.rightMouseDown(with: event)
    }

    override func menu(for event: NSEvent) -> NSMenu? {
        let at = indexPathForItem(at: convert(event.locationInWindow, from: nil))
        if let at, !selectionIndexPaths.contains(at) {
            selectionIndexPaths = [at]
            delegate?.collectionView?(self, didSelectItemsAt: [at])
        }
        if at == nil {
            let old = selectionIndexPaths
            selectionIndexPaths = []
            delegate?.collectionView?(self, didDeselectItemsAt: old)
        }
        return list?.contextMenu()
    }

    // macOS's Services and Quick Actions (the Windows app's "Show more options") work on the
    // selected files: the menu shows the ones that take file URLs.
    override func validRequestor(forSendType sendType: NSPasteboard.PasteboardType?, returnType: NSPasteboard.PasteboardType?) -> Any? {
        if sendType == .fileURL, returnType == nil, let list, !list.selectedURLs.isEmpty, list.archiveIsNil { return self }
        return super.validRequestor(forSendType: sendType, returnType: returnType)
    }

    func writeSelection(to pboard: NSPasteboard, types: [NSPasteboard.PasteboardType]) -> Bool {
        guard let urls = list?.selectedURLs, !urls.isEmpty else { return false }
        pboard.clearContents()
        return pboard.writeObjects(urls as [NSURL])
    }

    override func acceptsPreviewPanelControl(_ panel: QLPreviewPanel!) -> Bool { true }
    override func beginPreviewPanelControl(_ panel: QLPreviewPanel!) { list?.beginQuickLook(panel) }
    override func endPreviewPanelControl(_ panel: QLPreviewPanel!) { list?.endQuickLook(panel) }

    override func viewDidChangeEffectiveAppearance() {
        super.viewDidChangeEffectiveAppearance()
        let p = Palette.of(self)
        for item in visibleItems() {
            guard let t = item as? TileItem else { continue }
            t.tile.label.textColor = p.text
            t.tile.facts.textColor = p.textSecondary
            t.tile.needsDisplay = true
        }
    }
}

/// A group's header in the grid: the title in the accent, medium, then a line (the list's
/// group header, folder_view.rs).
@MainActor
final class GridGroupHeader: NSView, NSCollectionViewElement {
    static let id = NSUserInterfaceItemIdentifier("gridGroup")
    var title = "" { didSet { needsDisplay = true } }
    var count: Int? { didSet { needsDisplay = true } }
    var folded = false { didSet { needsDisplay = true } }
    var onClick: (() -> Void)?

    override var isFlipped: Bool { true }

    override func draw(_ dirtyRect: NSRect) {
        GroupMetrics.draw(title, count: count, folded: folded, hot: false, in: NSRect(x: 6, y: 10, width: bounds.width - 12, height: 18), palette: Palette.of(self))
    }

    override func mouseDown(with event: NSEvent) {}
    override func mouseUp(with event: NSEvent) {
        if bounds.contains(convert(event.locationInWindow, from: nil)) { onClick?() }
    }
}
