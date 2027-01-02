import AppKit

/// The disk usage page (disk_usage.rs, Location::DiskUsage): where the space under a folder
/// goes. The folder's items as a list, biggest first, with a bar each, and beside it a
/// squarified treemap (folders show their own items inside them, one level deep). A click on
/// a folder goes into it; Up and the path strip go back out. The walk is rf-mac's DiskScan.
@MainActor
final class DiskUsageView: FlippedView {
    var onShowInFolder: ((URL) -> Void)?
    var onOpenInNewTab: ((URL) -> Void)?
    var onTrash: ((URL) -> Void)?

    private var scan: DiskScan?
    private var cur: [UInt32] = []
    private var items: [DiskItem] = []
    private var current: DiskItem?
    private var cells: [(rect: NSRect, item: DiskItem, head: Bool)] = []
    private var hot: [UInt32]?
    private var timer: Timer?
    private var stopped = false

    private let up = IconButton(icon: "arrow-up", size: NSSize(width: 28, height: 28), iconSize: 15, tooltip: String(localized: "Up"))
    private let rescan = PlainButton(String(localized: "Scan again"), action: nil)
    private let listScroll = NSScrollView()
    private let list = DiskList()
    private let map = DiskMap()
    private let bar = NSProgressIndicator()
    /// Files and folders the walk has to meet, when that is known.
    private var expected: UInt64?

    override init(frame: NSRect) {
        super.init(frame: frame)
        up.action = { [weak self] _ in self?.goUp() }
        rescan.action = { [weak self] in
            guard let self else { return }
            if let scan = self.scan, !self.stopped, !scan.isDone() {
                scan.cancel()
                self.stopped = true
                self.refresh()
            } else {
                self.restart()
            }
        }
        list.owner = self
        map.owner = self
        listScroll.documentView = list
        listScroll.drawsBackground = false
        listScroll.hasVerticalScroller = true
        listScroll.scrollerStyle = .overlay
        bar.style = .bar
        bar.minValue = 0
        bar.maxValue = 1
        bar.isHidden = true
        [up, rescan, listScroll, map, bar].forEach(addSubview)
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) { fatalError() }

    private(set) var root: URL?

    /// Shows the disk usage of `root`, with the walk the tab keeps (made when it has none).
    func show(_ root: URL, scan existing: DiskScan?) -> DiskScan {
        if scan == nil || self.root != root || scan !== existing {
            self.root = root
            stopped = existing?.isCancelled() == true
            cur = []
            scan = existing ?? DiskScan.start(root: root.path)
            countItems(of: root)
        }
        refresh()
        return scan!
    }

    func restart() {
        guard let root else { return }
        scan?.cancel()
        scan = DiskScan.start(root: root.path)
        countItems(of: root)
        stopped = false
        cur = []
        onRescan?(scan!)
        refresh()
    }

    var onRescan: ((DiskScan) -> Void)?

    /// Bumped whenever what is shown changes (the treemap lays itself out again).
    private(set) var version = 0

    private func refresh() {
        version += 1
        timer?.invalidate()
        guard let scan else { return }
        let scanning = !stopped && !scan.isDone()
        rescan.title = scanning ? String(localized: "Stop scan") : String(localized: "Scan again")
        // shown while the walk runs too (and what it had counted when it was stopped)
        current = scan.item(id: cur)
        items = scan.children(id: cur)
        if scanning {
            timer = Timer.scheduledTimer(withTimeInterval: 0.5, repeats: false) { [weak self] _ in MainActor.assumeIsolated { self?.refresh() } }
        }
        up.isEnabled = !cur.isEmpty
        showProgress(scan, scanning: scanning)
        list.needsDisplay = true
        needsLayout = true
        needsDisplay = true
        map.needsDisplay = true
    }

    private static let percentW: CGFloat = 44

    private nonisolated static let countsKey = "diskUsageCounts"

    /// Which `countItems` call is the newest: an answer to an earlier one is about another walk.
    private var countRequest = 0

    /// Sets `expected` once the count is known. It asks the volume, and a hung network volume
    /// can take very long to answer, so not on the main thread.
    private func countItems(of root: URL) {
        expected = nil
        countRequest += 1
        let request = countRequest
        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            let count = Self.itemCount(of: root)
            DispatchQueue.main.async {
                MainActor.assumeIsolated {
                    guard let self, self.countRequest == request else { return }
                    self.expected = count
                }
            }
        }
    }

    /// How many files and folders a walk of `root` will meet: a whole disk says it itself,
    /// for a folder it is what the last finished scan of it met. A folder scanned for the
    /// first time has no such number, and the bar only shows that the walk is running.
    private nonisolated static func itemCount(of root: URL) -> UInt64? {
        let values = try? root.resourceValues(forKeys: [.isVolumeKey, .volumeTypeNameKey])
        if values?.isVolume == true, ["apfs", "hfs"].contains(values?.volumeTypeName ?? "") {
            // the startup disk is two volumes, the system's and the one with the rest
            let paths = root.path == "/" ? ["/", "/System/Volumes/Data"] : [root.path]
            let used = paths.reduce(UInt64(0)) { sum, path in
                guard let a = try? FileManager.default.attributesOfFileSystem(forPath: path),
                    let all = (a[.systemNodes] as? NSNumber)?.uint64Value,
                    let free = (a[.systemFreeNodes] as? NSNumber)?.uint64Value, all > free
                else { return sum }
                return sum + (all - free)
            }
            if used > 0 { return used }
        }
        return (UserDefaults.standard.dictionary(forKey: countsKey)?[root.path] as? NSNumber)?.uint64Value
    }

    private func showProgress(_ scan: DiskScan, scanning: Bool) {
        bar.isHidden = !scanning
        if !scanning {
            bar.stopAnimation(nil)
            if !stopped, let root {
                var counts = UserDefaults.standard.dictionary(forKey: Self.countsKey) ?? [:]
                counts[root.path] = NSNumber(value: scan.counted())
                UserDefaults.standard.set(counts, forKey: Self.countsKey)
            }
        } else if let expected, expected > 0 {
            bar.stopAnimation(nil) // it was moving while the count was on its way
            bar.isIndeterminate = false
            // the number is from before the walk, so 100 % is only said by its end
            bar.doubleValue = min(Double(scan.counted()) / Double(expected), 0.99)
        } else {
            bar.isIndeterminate = true
            bar.startAnimation(nil)
        }
    }

    override func viewDidHide() {
        super.viewDidHide()
        timer?.invalidate()
        timer = nil
        scan = nil
        items = []
        current = nil
        cells = []
        hot = nil
    }

    override func viewDidUnhide() {
        super.viewDidUnhide()
        refresh()
    }

    func open(_ item: DiskItem) {
        if item.isDir && item.hasChildren {
            cur = item.id
            refresh()
        } else if !item.isRest {
            onShowInFolder?(URL(fileURLWithPath: item.path))
        }
    }

    private func goUp() {
        guard !cur.isEmpty else { return }
        cur.removeLast()
        refresh()
    }

    func menu(for item: DiskItem) -> NSMenu? {
        guard !item.isRest else { return nil }
        let url = URL(fileURLWithPath: item.path)
        let b = MenuBuilder()
        if item.isDir && item.hasChildren { b.add(String(localized: "Look inside"), "folder-open") { [weak self] in self?.open(item) } }
        b.add(String(localized: "Show in folder"), "folder-search") { [weak self] in self?.onShowInFolder?(url) }
        if item.isDir { b.add(String(localized: "Open in new tab"), "square-plus") { [weak self] in self?.onOpenInNewTab?(url) } }
        b.separator()
        b.add(String(localized: "Copy item path"), "clipboard-copy") { MenuActions.copyPaths([url]) }
        b.add(String(localized: "Move to Trash"), "trash") { [weak self] in
            guard FileListController.confirmTrash([url]) else { return }
            self?.onTrash?(url)
        }
        return b.done()
    }

    // MARK: drawing

    static func name(_ item: DiskItem) -> String { item.isRest ? String(localized: "\(item.files.formatted()) smaller files") : item.name }

    var rows: [DiskItem] { items }
    var total: UInt64 { current?.size ?? 0 }

    override func layout() {
        super.layout()
        let top: CGFloat = 64
        up.frame = NSRect(x: 16, y: 18, width: 28, height: 28)
        let rs = rescan.intrinsicContentSize
        rescan.frame = NSRect(x: bounds.width - 16 - rs.width, y: (top - rs.height) / 2, width: rs.width, height: rs.height)
        // beside the button, so that the lines of text do not move when it comes and goes;
        // the percent is written between the two
        let barEnd = rescan.frame.minX - Self.percentW - 8
        let barW = min(max(barEnd - 360, 80), 240)
        bar.frame = NSRect(x: barEnd - barW, y: (top - 12) / 2, width: barW, height: 12)
        let listW = min(max(bounds.width * 0.42, 300), 460)
        listScroll.frame = NSRect(x: 8, y: top, width: listW, height: bounds.height - top - 8)
        list.frame = NSRect(x: 0, y: 0, width: listScroll.contentSize.width, height: max(CGFloat(items.count) * DiskList.rowH + 8, listScroll.contentSize.height))
        map.frame = NSRect(x: listW + 16, y: top, width: max(bounds.width - listW - 32, 0), height: bounds.height - top - 12)
    }

    override func draw(_ dirtyRect: NSRect) {
        let p = Palette.of(self)
        let x: CGFloat = 52
        var title = String(localized: "Disk usage")
        var detail = ""
        if let current {
            let path = cur.isEmpty ? (root?.path ?? "") : current.path
            title = String(localized: "Disk usage — \(URL(fileURLWithPath: path).lastPathComponent)")
            let counted = String(localized: "\(formatSize(bytes: current.size)) in \(Int(current.files).formatted()) files · \((path as NSString).abbreviatingWithTildeInPath)")
            if stopped {
                detail = String(localized: "Scan stopped") + "  ·  " + counted
            } else if let scan, !scan.isDone() {
                detail = String(localized: "Looking through… \(Int(scan.entries()).formatted()) items, \(formatSize(bytes: scan.bytes()))")
            } else {
                detail = counted
            }
            // what the walk could not see, as on Windows: without Full Disk Access some folders stay shut
            if let scan, !stopped, scan.isDone(), scan.unreadable() > 0 {
                let n = Int(scan.unreadable())
                detail += "  ·  " + String(localized: "\(n) folders could not be read")
            }
        }
        let w = bar.isHidden ? bounds.width - x - 160 : bar.frame.minX - x - 16
        Draw.text(title, in: NSRect(x: x, y: 12, width: w, height: 22), font: Metrics.textSmMedium, color: p.text)
        Draw.text(detail, in: NSRect(x: x, y: 34, width: w, height: 18), font: Metrics.textXs, color: p.textSecondary, truncation: .byTruncatingMiddle)
        if !bar.isHidden && !bar.isIndeterminate {
            Draw.text("\(Int(bar.doubleValue * 100)) %", in: NSRect(x: bar.frame.maxX + 8, y: (64 - 16) / 2, width: Self.percentW - 8, height: 16), font: Metrics.textXs, color: p.textSecondary, align: .right)
        }
        p.divider.setFill()
        NSRect(x: 0, y: 63, width: bounds.width, height: 1).fill()
    }

    /// The treemap's rectangles for the shown folder: each item, and inside a folder that is
    /// big enough its own items under a name strip.
    func layoutCells(in box: NSRect) -> [(rect: NSRect, item: DiskItem, head: Bool)] {
        guard let scan, !items.isEmpty else { return [] }
        var out: [(NSRect, DiskItem, Bool)] = []
        let shown = items.filter { $0.size > 0 }
        let rects = treemapLayout(weights: shown.map(\.size), w: box.width, h: box.height)
        for (item, r) in zip(shown, rects) {
            let rect = NSRect(x: box.minX + r.x, y: box.minY + r.y, width: r.w, height: r.h)
            guard rect.width >= 3, rect.height >= 3 else { continue }
            if item.isDir && item.hasChildren && rect.width >= 70 && rect.height >= 46 {
                out.append((rect, item, true))
                let inner = NSRect(x: rect.minX + 2, y: rect.minY + 18, width: rect.width - 4, height: rect.height - 20)
                let kids = scan.children(id: item.id).filter { $0.size > 0 }
                let krs = treemapLayout(weights: kids.map(\.size), w: inner.width, h: inner.height)
                for (k, kr) in zip(kids, krs) {
                    let kr2 = NSRect(x: inner.minX + kr.x, y: inner.minY + kr.y, width: kr.w, height: kr.h)
                    if kr2.width >= 3 && kr2.height >= 3 { out.append((kr2, k, false)) }
                }
            } else {
                out.append((rect, item, false))
            }
        }
        return out
    }
}

extension HoverView {
    /// Name and size beside the pointer: most cells of the map are too small to
    /// say them, and a long name is cut in the list.
    func drawTip(_ item: DiskItem, at pt: NSPoint, _ p: Palette) {
        let name = DiskUsageView.name(item)
        let size = formatSize(bytes: item.size)
        let widest = max((name as NSString).size(withAttributes: [.font: Metrics.textSm]).width,
                         (size as NSString).size(withAttributes: [.font: Metrics.textXs]).width)
        // the list is a scroll view's document view: bounds is the whole list, only this is on screen
        let shown = visibleRect.intersection(bounds)
        guard shown.contains(pt) else { return } // the pointer's row was scrolled away
        let w = min(ceil(widest) + 20, shown.width)
        let h: CGFloat = 44
        // right and below the pointer, the other side where that would leave the view
        let x = pt.x + 14 + w <= shown.maxX ? pt.x + 14 : max(pt.x - 8 - w, shown.minX)
        let y = pt.y + 18 + h <= shown.maxY ? pt.y + 18 : max(pt.y - 8 - h, shown.minY)
        let r = NSRect(x: x, y: y, width: w, height: h)
        Draw.roundedRect(r.insetBy(dx: -1, dy: -1), radius: 7, fill: p.divider)
        Draw.roundedRect(r, radius: 6, fill: p.dark ? NSColor(white: 0.16, alpha: 1) : NSColor(white: 0.98, alpha: 1))
        Draw.text(name, in: NSRect(x: r.minX + 10, y: r.minY + 5, width: w - 20, height: 18), font: Metrics.textSm, color: p.text, truncation: .byTruncatingMiddle)
        Draw.text(size, in: NSRect(x: r.minX + 10, y: r.minY + 23, width: w - 20, height: 16), font: Metrics.textXs, color: p.textSecondary)
    }
}

/// The list: icon, name, a bar for the share, the size.
@MainActor
final class DiskList: HoverView {
    static let rowH: CGFloat = 34
    weak var owner: DiskUsageView?

    private func index(at p: NSPoint) -> Int? {
        let i = Int((p.y - 4) / Self.rowH)
        return (owner?.rows.indices.contains(i) ?? false) ? i : nil
    }

    override func draw(_ dirtyRect: NSRect) {
        guard let owner else { return }
        let p = Palette.of(self)
        let total = max(owner.total, 1)
        let hot = hoverPoint.flatMap(index(at:))
        for (i, item) in owner.rows.enumerated() {
            let r = NSRect(x: 4, y: 4 + CGFloat(i) * Self.rowH, width: bounds.width - 8, height: Self.rowH - 2)
            guard r.intersects(dirtyRect) else { continue }
            if hot == i { Draw.roundedRect(r, radius: Metrics.radiusSmall, fill: p.hover) }
            let icon = item.isRest ? "files" : item.isDir ? "folder" : "file"
            Draw.icon(icon, in: NSRect(x: r.minX + 8, y: r.minY, width: 16, height: r.height), size: 16, color: item.isDir ? p.accent : p.textSecondary)
            let sizeText = formatSize(bytes: item.size)
            let sw: CGFloat = 76
            Draw.text(DiskUsageView.name(item), in: NSRect(x: r.minX + 32, y: r.minY + 2, width: r.width - 32 - sw - 8, height: 18), font: Metrics.textSm, color: p.text)
            Draw.text(sizeText, in: NSRect(x: r.maxX - sw - 8, y: r.minY + 2, width: sw, height: 18), font: Metrics.textXs, color: p.textSecondary, align: .right)
            // the share of the folder
            let share = CGFloat(Double(item.size) / Double(total))
            let bar = NSRect(x: r.minX + 32, y: r.minY + 24, width: r.width - 32 - 8, height: 3)
            Draw.roundedRect(bar, radius: 1.5, fill: p.divider)
            Draw.roundedRect(NSRect(x: bar.minX, y: bar.minY, width: max(bar.width * share, 2), height: 3), radius: 1.5, fill: p.accent)
        }
        // only for a name the row had to cut
        if let i = hot, let pt = hoverPoint,
           (DiskUsageView.name(owner.rows[i]) as NSString).size(withAttributes: [.font: Metrics.textSm]).width > bounds.width - 8 - 32 - 76 - 8 {
            drawTip(owner.rows[i], at: pt, p)
        }
    }

    /// The row pressed: rows move while the walk runs.
    private var pressed: DiskItem?

    override func mouseDown(with event: NSEvent) {
        pressed = index(at: convert(event.locationInWindow, from: nil)).flatMap { owner?.rows[$0] }
        super.mouseDown(with: event)
    }

    override func mouseUp(with event: NSEvent) {
        guard let item = pressed, bounds.contains(convert(event.locationInWindow, from: nil)) else { return }
        pressed = nil
        owner?.open(item)
    }

    override func menu(for event: NSEvent) -> NSMenu? {
        guard let i = index(at: convert(event.locationInWindow, from: nil)), let owner else { return nil }
        return owner.menu(for: owner.rows[i])
    }
}

/// The treemap.
@MainActor
final class DiskMap: HoverView {
    private static let colours: [NSColor] = [.systemBlue, .systemTeal, .systemIndigo, .systemPurple, .systemGreen, .systemOrange, .systemPink, .systemYellow]
    weak var owner: DiskUsageView?
    private var cells: [(rect: NSRect, item: DiskItem, head: Bool)] = []
    private var laidFor: NSSize = .zero
    private var laidVersion = -1

    override func draw(_ dirtyRect: NSRect) {
        guard let owner else { return }
        let p = Palette.of(self)
        if laidFor != bounds.size || laidVersion != owner.version {
            cells = owner.layoutCells(in: bounds)
            laidFor = bounds.size
            laidVersion = owner.version
        }
        let hotItem = hoverPoint.flatMap { pt in cells.last { $0.rect.contains(pt) } }?.item.id
        let colours = Self.colours
        let depth = cells.first?.item.id.count ?? 0
        for c in cells {
            // by the item's place in its folder, not its rank: ranks change during the walk
            let base = colours[Int(c.item.id[depth - 1]) % colours.count]
            let r = c.rect.insetBy(dx: 1, dy: 1)
            let fill: NSColor
            if c.head {
                fill = base.withAlphaComponent(p.dark ? 0.22 : 0.16)
            } else {
                fill = base.withAlphaComponent(c.item.isDir ? (p.dark ? 0.55 : 0.45) : (p.dark ? 0.38 : 0.3))
            }
            Draw.roundedRect(r, radius: 3, fill: hotItem == c.item.id ? fill.blended(withFraction: 0.25, of: .white) ?? fill : fill)
            // A name is only made when the cell is big enough to show it.
            if c.head {
                Draw.text("\(DiskUsageView.name(c.item))  \(formatSize(bytes: c.item.size))", in: NSRect(x: r.minX + 6, y: r.minY + 1, width: r.width - 12, height: 16), font: Metrics.textXsSemibold, color: p.text)
            } else if r.width > 50 && r.height > 22 {
                Draw.text(DiskUsageView.name(c.item), in: NSRect(x: r.minX + 5, y: r.minY + 3, width: r.width - 10, height: 15), font: Metrics.textXs, color: p.text)
                if r.height > 38 {
                    Draw.text(formatSize(bytes: c.item.size), in: NSRect(x: r.minX + 5, y: r.minY + 18, width: r.width - 10, height: 15), font: Metrics.textXs, color: p.textSecondary)
                }
            }
        }
        if let pt = hoverPoint, let hit = cells.last(where: { $0.rect.contains(pt) }) {
            drawTip(hit.item, at: pt, p)
        }
    }

    private func cell(at event: NSEvent) -> DiskItem? {
        let pt = convert(event.locationInWindow, from: nil)
        return cells.last { $0.rect.contains(pt) }?.item
    }

    /// The cell pressed: cells move while the walk runs.
    private var pressed: DiskItem?

    override func mouseDown(with event: NSEvent) {
        pressed = cell(at: event)
        super.mouseDown(with: event)
    }

    override func mouseUp(with event: NSEvent) {
        guard let item = pressed, bounds.contains(convert(event.locationInWindow, from: nil)) else { return }
        pressed = nil
        owner?.open(item)
    }

    override func menu(for event: NSEvent) -> NSMenu? {
        guard let item = cell(at: event) else { return nil }
        return owner?.menu(for: item)
    }

    override func setFrameSize(_ newSize: NSSize) {
        super.setFrameSize(newSize)
        needsDisplay = true
    }
}
