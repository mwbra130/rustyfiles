import AppKit
import UniformTypeIdentifiers

// MARK: - settings

extension AppSettings {
    /// General › Startup › HyperSearch: the search panel and its shortcut, off until it is switched on.
    static var hyperSearch: Bool {
        get { UserDefaults.standard.bool(forKey: "hyperSearch") }
        set {
            UserDefaults.standard.set(newValue, forKey: "hyperSearch")
            GlobalHotKey.apply()
            if newValue { HyperSearchAccess.ask() }
            NotificationCenter.default.post(name: .rfSettingsChanged, object: nil, userInfo: ["key": "hyperSearch"])
        }
    }

    /// HyperSearch's shortcut (GlobalHotKey.searchChoices). ⌥Space to start with, the Mac's
    /// form of Alt+Space on Windows.
    static var hyperSearchHotKey: String {
        get {
            let saved = UserDefaults.standard.string(forKey: "hyperSearchHotKey") ?? "opt-space"
            // the shortcut that opens a window took that key since: the first free one
            return saved != globalHotKey ? saved : GlobalHotKey.searchChoices.first { $0.id != globalHotKey }?.id ?? saved
        }
        set {
            UserDefaults.standard.set(newValue, forKey: "hyperSearchHotKey")
            GlobalHotKey.apply()
            NotificationCenter.default.post(name: .rfSettingsChanged, object: nil, userInfo: ["key": "hyperSearchHotKey"])
        }
    }
}

// MARK: - a question to Spotlight's index

/// One question to the index macOS keeps (Spotlight, through NSMetadataQuery): a condition and
/// where to look. The paths found are handed over in batches as they arrive, on the query's own
/// queue, so nothing waits on the main thread; `stop()` ends it early. It knows nothing about
/// names or about HyperSearch, so a search in file contents can use it the same way.
final class SpotlightQuery: NSObject, @unchecked Sendable {
    private let query = NSMetadataQuery()
    private let queue: OperationQueue
    private let limit: Int
    private let found: ([String], Bool) -> Void
    // both on the queue only
    private var taken = 0
    private var ended = false

    /// `found` gets the paths that are new and whether that was all, on the query's queue. The
    /// search ends by itself after `limit` paths. The scope to start with is the local disks;
    /// the "indexed" one (NSMetadataQueryIndexedLocalComputerScope) finds nothing on macOS 27.2.
    /// Two questions can share one `queue` (it must run one operation at a time), so the one who
    /// asked gets both answers on the same queue.
    init(_ predicate: NSPredicate, scopes: [Any] = [NSMetadataQueryLocalComputerScope], limit: Int, queue: OperationQueue? = nil,
         found: @escaping ([String], Bool) -> Void) {
        self.limit = limit
        self.found = found
        self.queue = queue ?? OperationQueue()
        super.init()
        self.queue.maxConcurrentOperationCount = 1
        query.predicate = predicate
        query.searchScopes = scopes
        query.operationQueue = queue
        // a tenth of a second between batches: the first names show while the rest is gathered
        query.notificationBatchingInterval = 0.1
        for name in [Notification.Name.NSMetadataQueryGatheringProgress, .NSMetadataQueryDidFinishGathering] {
            NotificationCenter.default.addObserver(self, selector: #selector(arrived(_:)), name: name, object: query)
        }
    }

    func start() {
        queue.addOperation { [self] in
            guard !ended, !query.start() else { return }
            ended = true
            found([], true)
        }
    }

    func stop() {
        queue.addOperation { [self] in
            guard !ended else { return }
            ended = true
            query.stop()
        }
    }

    @objc private func arrived(_ note: Notification) {
        guard !ended else { return }
        query.disableUpdates()
        let count = min(query.resultCount, limit)
        var paths: [String] = []
        if count > taken {
            paths.reserveCapacity(count - taken)
            for i in taken..<count {
                if let path = (query.result(at: i) as? NSMetadataItem)?.value(forAttribute: NSMetadataItemPathKey) as? String { paths.append(path) }
            }
            taken = count
        }
        query.enableUpdates()
        let done = note.name == .NSMetadataQueryDidFinishGathering || taken >= limit
        if done {
            ended = true
            query.stop()
        }
        if done || !paths.isEmpty { found(paths, done) }
    }
}

// MARK: - what is asked and what is kept

/// HyperSearch's rules, with no state of their own (the query's queue uses them): the condition
/// Spotlight gets for what was typed, which of its answers are kept, and their order.
enum HyperSearchMatch {
    /// The most answers a search takes from Spotlight ("do" is in 16,000 names on a developer's
    /// Mac), and how many of the best stay in the list.
    static let limit = 5_000
    static let kept = 50

    static func words(_ typed: String) -> [String] {
        typed.split(whereSeparator: \.isWhitespace).map(String.init)
    }

    /// The condition: every typed word somewhere in the name, whatever its case and accents.
    /// nil when nothing is typed.
    static func predicate(_ typed: String) -> NSPredicate? {
        let each = words(typed).map { NSPredicate(format: "kMDItemFSName LIKE[cd] %@", pattern($0)) }
        // NSMetadataQuery throws on an AND of one condition
        return each.isEmpty ? nil : each.count == 1 ? each[0] : NSCompoundPredicate(andPredicateWithSubpredicates: each)
    }

    /// The word anywhere in a name: a typed * or ? is that character, not a wildcard.
    private static func pattern(_ word: String) -> String {
        var plain = ""
        for c in word {
            if c == "\\" || c == "*" || c == "?" { plain.append("\\") }
            plain.append(c)
        }
        return "*" + plain + "*"
    }

    private static func fold(_ s: String) -> String { s.folding(options: [.caseInsensitive, .diacriticInsensitive], locale: nil) }

    /// How a name has a word, whatever its case and accents: 3 the name starts with it, 2 a
    /// word of the name starts with it, 1 it is inside, 0 it is not there.
    static func match(_ name: String, _ word: String) -> Int {
        matchFolded(fold(name), fold(word))
    }

    private static func matchFolded(_ n: String, _ w: String) -> Int {
        var best = 0
        var from = n.startIndex
        while let r = n.range(of: w, range: from..<n.endIndex) {
            if r.lowerBound == n.startIndex { return 3 }
            let before = n[n.index(before: r.lowerBound)]
            best = max(best, before.isLetter || before.isNumber ? 1 : 2)
            from = n.index(after: r.lowerBound)
        }
        return best
    }

    /// Whether the word is the whole name, with or without the extension.
    static func isName(_ name: String, _ word: String) -> Bool {
        let w = fold(word)
        return fold(name) == w || fold((name as NSString).deletingPathExtension) == w
    }

    private static func isNameFolded(_ foldedName: String, _ foldedStem: String, _ w: String) -> Bool {
        foldedName == w || foldedStem == w
    }

    /// Whether the name has every word. Spotlight splits a word at an apostrophe (and other
    /// signs) and then answers with names that only have the pieces: "it's" found 520 names
    /// with "it" and "s" in them.
    static func named(_ name: String, _ words: [String]) -> Bool {
        words.allSatisfy { match(name, $0) > 0 }
    }

    /// The folders at the top of the disk that are the system's own (Finder hides most of them).
    private static let systemFolders: Set<Substring> = ["System", "Library", "private", "usr", "bin", "sbin", "opt", "cores", "dev", "etc", "tmp", "var"]

    /// Folders of downloaded and generated code, which hold thousands of names and are rarely
    /// searched: the ones the Windows app's index skips (nameindex.rs, SKIP_NAMES) that are not
    /// hidden here anyway.
    private static let codeFolders: Set<Substring> = ["node_modules", "__pycache__"]

    /// Whether a found path is something a person looks for. Left out: the system's folders and
    /// the Library folders (615 of the 994 names with "report" on one Mac), hidden items, what
    /// is inside a package, folders of downloaded code, and apps, which get results of their
    /// own. `isPackage` says whether a folder with that name is a package.
    static func keeps(_ path: String, home: String, isPackage: (String) -> Bool) -> Bool {
        let library = home + "/Library/"
        if path + "/" == library { return false }
        if path.hasPrefix(library) {
            // iCloud Drive and the cloud disks (Dropbox, OneDrive…) are in the Library, and they
            // are the user's own files. An app's folder in iCloud shows what is in its
            // "Documents"; that folder itself is in every one of them and is not a result.
            let inside = path.dropFirst(library.count).split(separator: "/")
            switch inside.first {
            case "CloudStorage": break
            case "Mobile Documents":
                guard inside.count > 1, inside[1] == "com~apple~CloudDocs" || (inside.count > 3 && inside[2] == "Documents") else { return false }
            default: return false
            }
        }
        let parts = path.split(separator: "/")
        guard let first = parts.first, let last = parts.last, !systemFolders.contains(first) else { return false }
        if last.lowercased().hasSuffix(".app") { return false }
        for (i, part) in parts.enumerated() {
            if part.hasPrefix(".") || codeFolders.contains(part) { return false }
            if i < parts.count - 1, isPackage(String(part)) { return false }
        }
        return true
    }

    /// One kept answer with what its place in the list depends on.
    struct Ranked {
        let path: String
        /// The name that is shown: an app's is the one macOS shows.
        let name: String
        let isApp: Bool
        /// `match` for each word, added up.
        let match: Int
        let depth: Int
        /// How many of the words are the whole name.
        let whole: Int
        /// The command palette's measure for each word, added up.
        let score: Int
    }

    /// Best first: the apps, then how the name has the words, then the item nearer the top of
    /// the disk, then a word that is the whole name, then the palette's measure, then by path so
    /// that the order holds still from one batch to the next. The apps are a section of their
    /// own above the files, as on Windows (quick_search.rs `Section`): with "settings" typed,
    /// System Settings was behind every settings.gradle.kts, because the file's name starts
    /// with the word and the app's second word does. Nearness comes before the finer measures:
    /// with "do" typed, Documents and Downloads in the home folder were behind every "DO.js"
    /// and "docs" deep inside the projects, and out of the list.
    static func before(_ a: Ranked, _ b: Ranked) -> Bool {
        if a.isApp != b.isApp { return a.isApp }
        if a.match != b.match { return a.match > b.match }
        if a.depth != b.depth { return a.depth < b.depth }
        if a.whole != b.whole { return a.whole > b.whole }
        if a.score != b.score { return a.score > b.score }
        return a.path.localizedStandardCompare(b.path) == .orderedAscending
    }

    /// The list after a batch: the batch's paths and apps that are kept join the best so far,
    /// in order, and the list is cut to `kept`. `appName` is the name macOS shows for an app.
    static func merge(_ best: [Ranked], with paths: [String], apps: [String] = [], words: [String], home: String,
                      appName: (String) -> String = { ($0 as NSString).lastPathComponent }, isPackage: (String) -> Bool) -> [Ranked] {
        var all = best
        // each word folded and lowered once for the whole batch, each name once in `add`
        let foldedWords = words.map(fold)
        let loweredWords = words.map { $0.lowercased() }
        // `name` is measured against the words, `shown` is listed
        func add(_ path: String, _ name: String, isApp: Bool, shown: String? = nil) {
            let foldedName = fold(name)
            let foldedStem = fold((name as NSString).deletingPathExtension)
            let loweredName = name.lowercased()
            all.append(Ranked(
                path: path, name: shown ?? name, isApp: isApp, match: foldedWords.reduce(0) { $0 + matchFolded(foldedName, $1) }, depth: path.split(separator: "/").count,
                whole: foldedWords.filter { isNameFolded(foldedName, foldedStem, $0) }.count,
                score: loweredWords.reduce(0) { $0 + (CommandPalette.scoreLowered($1, loweredName) ?? 0) }))
        }
        for path in paths where keeps(path, home: home, isPackage: isPackage) {
            let name = (path as NSString).lastPathComponent
            let foldedName = fold(name)
            if foldedWords.allSatisfy({ matchFolded(foldedName, $0) > 0 }) { add(path, name, isApp: false) }
        }
        for path in apps {
            // measured by the name macOS shows, or by the file's name when only that one has the
            // words ("calc" finds Calculator.app when macOS shows it as "Kalkulator"); listed by
            // the name macOS shows either way. Each word starts a word of the name, as in
            // Spotlight: the apps go above every file, and "do" inside "Shadowdo" is no reason
            // to put it above Documents.
            let shown = appName(path), file = ((path as NSString).lastPathComponent as NSString).deletingPathExtension
            func starts(_ name: String) -> Bool { let f = fold(name); return foldedWords.allSatisfy { matchFolded(f, $0) >= 2 } }
            if starts(shown) { add(path, shown, isApp: true) } else if starts(file) { add(path, file, isApp: true, shown: shown) }
        }
        all.sort(by: before)
        return Array(all.prefix(kept))
    }
}

/// The apps HyperSearch lists, kept in memory as the Windows app keeps the Start menu's
/// (quick_search.rs): every typed letter is matched against them at once, and they are in the
/// first list drawn. Asking Spotlight for them on each letter took up to 0.1 s more than the
/// first files did, so the app came in above files that were already on the screen. The
/// folders are read again each time the panel opens, so an app installed since is there.
enum HyperSearchApps {
    private static let lock = NSLock()
    /// Path to the name macOS shows; nil until the folders were read once.
    nonisolated(unsafe) private static var known: [String: String]?

    /// The folders a person starts apps from (what Launchpad lists). Spotlight knows many more
    /// apps (367 on one Mac): helpers inside apps and copies that apps keep in the Library
    /// (Discord, updaters, test builds), 236 of them in /System/Library alone.
    static func roots(home: String) -> [String] {
        ["/Applications", "/System/Applications", "/System/Library/CoreServices/Applications", home + "/Applications"]
    }

    /// The apps in `roots` and in the plain folders inside them (Utilities, "Chrome Apps"), not
    /// inside an app or another package, not in hidden folders. 104 apps in 0.06 s on one Mac.
    static func scan(_ roots: [String], depth: Int = 2) -> [String: String] {
        var found: [String: String] = [:]
        let fm = FileManager.default
        func walk(_ folder: String, _ depth: Int) {
            for name in (try? fm.contentsOfDirectory(atPath: folder)) ?? [] where !name.hasPrefix(".") {
                let path = folder + "/" + name
                if name.lowercased().hasSuffix(".app") {
                    found[path] = fm.displayName(atPath: path)
                } else if depth > 0, let v = try? URL(fileURLWithPath: path).resourceValues(forKeys: [.isDirectoryKey, .isPackageKey]),
                    v.isDirectory == true, v.isPackage != true {
                    walk(path, depth - 1)
                }
            }
        }
        for root in roots { walk(root, depth) }
        return found
    }

    /// The apps of this Mac: the folders' and Finder.
    static func all(home: String) -> [String: String] {
        var apps = scan(roots(home: home))
        let finder = "/System/Library/CoreServices/Finder.app"
        if FileManager.default.fileExists(atPath: finder) { apps[finder] = FileManager.default.displayName(atPath: finder) }
        return apps
    }

    /// The apps as last read; read now (off the main thread) the first time.
    static func current() -> [String: String] {
        lock.lock()
        defer { lock.unlock() }
        if let known { return known }
        let apps = all(home: NSHomeDirectory())
        known = apps
        return apps
    }

    /// Reads the folders again in the background (the panel opened).
    static func refresh() {
        DispatchQueue.global(qos: .utility).async {
            let apps = all(home: NSHomeDirectory())
            lock.lock()
            known = apps
            lock.unlock()
        }
    }
}

/// One row of HyperSearch's list.
struct HyperSearchRow {
    let url: URL
    /// What the row shows: the file's name, or for an app the name macOS shows.
    let name: String
    /// An app, listed under Apps with "App" under its name.
    let isApp: Bool
    /// A folder that opens as one (a package is one item, so an app starts with Return).
    let isFolder: Bool
    let icon: NSImage

    /// nil when the item is gone.
    init?(_ path: String, name: String? = nil, isApp: Bool = false) {
        let url = URL(fileURLWithPath: path)
        guard let v = try? url.resourceValues(forKeys: [.isDirectoryKey, .isPackageKey]) else { return nil }
        self.url = url
        self.name = name ?? url.lastPathComponent
        self.isApp = isApp
        isFolder = v.isDirectory == true && v.isPackage != true
        icon = NSWorkspace.shared.icon(forFile: path)
    }
}

/// The search for one typed text: the apps kept in memory first, then Spotlight's batches of
/// files and folders, on one queue. They are filtered, put in order and made into rows (is it a
/// folder, its icon) there, and `show` gets each finished list there, with whether it is the
/// last one.
private final class HyperSearchRun: @unchecked Sendable {
    private var query: SpotlightQuery?
    private let queue = OperationQueue()
    private let extra: Set<String>
    private let words: [String]
    private let home = NSHomeDirectory()
    private let show: ([HyperSearchRow], Bool) -> Void
    // the rest on the queue only
    private var best: [HyperSearchMatch.Ranked] = []
    private var rows: [String: HyperSearchRow?] = [:]
    private var packages: [String: Bool] = [:]
    private var shown: [String]?
    private var seen: Set<String> = []
    private var appNames: [String: String] = [:]
    private var listedHome = false

    /// nil when nothing is typed. `packageExtensions` is Settings' list of package extensions.
    init?(_ typed: String, packageExtensions: Set<String>, show: @escaping ([HyperSearchRow], Bool) -> Void) {
        guard let predicate = HyperSearchMatch.predicate(typed) else { return nil }
        extra = packageExtensions
        words = HyperSearchMatch.words(typed)
        self.show = show
        query = SpotlightQuery(predicate, limit: HyperSearchMatch.limit, queue: queue) { [weak self] paths, done in
            self?.take(paths, apps: false, done: done)
        }
    }

    /// The apps go first on the queue, so the first list drawn has them.
    func start() {
        queue.addOperation { [weak self] in
            guard let self else { return }
            appNames = HyperSearchApps.current()
            take(Array(appNames.keys), apps: true, done: false)
        }
        query?.start()
    }

    func stop() { query?.stop() }

    /// The apps, or a batch from Spotlight; the list is done when Spotlight is.
    private func take(_ found: [String], apps: Bool, done: Bool) {
        var paths = found
        // The home folder's own items come from the disk as well, with the first batch.
        // Spotlight leaves Desktop, Documents and Downloads out for an app that macOS
        // has not let into them, and after the user allows it, an app that is already
        // running still does not get those three folders themselves until it starts again
        // (measured on macOS 27.2.1: what is inside them arrives a few seconds later).
        if !apps, !listedHome {
            listedHome = true
            paths += ((try? FileManager.default.contentsOfDirectory(atPath: home)) ?? []).map { home + "/" + $0 }
        }
        if !apps { paths = paths.filter { seen.insert($0).inserted } }
        best = HyperSearchMatch.merge(best, with: apps ? [] : paths, apps: apps ? paths : [], words: words, home: home,
                                      appName: { self.appNames[$0] ?? ($0 as NSString).lastPathComponent }) { self.isPackage($0) }
        // a batch that changed nothing in the list is not drawn again
        let now = best.map(\.path)
        guard done || now != shown else { return }
        shown = now
        show(best.compactMap { row($0) }, done)
    }

    private func row(_ ranked: HyperSearchMatch.Ranked) -> HyperSearchRow? {
        if let known = rows[ranked.path] { return known }
        let row = HyperSearchRow(ranked.path, name: ranked.isApp ? ranked.name : nil, isApp: ranked.isApp)
        rows[ranked.path] = row
        return row
    }

    /// ItemDisplay.isPackageDirectory's rule, with a memory of this queue's own (that one's is
    /// the main thread's).
    private func isPackage(_ name: String) -> Bool {
        let ext = (name as NSString).pathExtension.lowercased()
        guard !ext.isEmpty else { return false }
        if extra.contains(ext) { return true }
        if let known = packages[ext] { return known }
        let type = UTType(filenameExtension: ext)
        let package = type.map { $0.conforms(to: .package) || $0.conforms(to: .application) || $0.conforms(to: .bundle) } ?? false
        packages[ext] = package
        return package
    }
}

// MARK: - the folders macOS guards

/// macOS leaves Desktop, Documents, Downloads and iCloud Drive out of Spotlight's answers for an
/// app it has not let into them: a search then has nothing from inside them, and nothing says
/// so. An app is let in when it opens the folder and the user allows it. So each of them is
/// opened and closed when HyperSearch is switched on: where the user has not decided yet,
/// macOS asks them at that moment. It is not done when the panel opens, because macOS'
/// question takes the keyboard, and the panel closes when it loses the keyboard. An open can
/// wait for the answer, so it is done off the main thread.
enum HyperSearchAccess {
    /// Nothing is opened in the self-test, which must not put macOS' questions on the screen.
    static func ask() {
        guard ProcessInfo.processInfo.environment["RF_SELFTEST"] == nil else { return }
        let home = NSHomeDirectory()
        DispatchQueue.global(qos: .userInitiated).async {
            for folder in ["Desktop", "Documents", "Downloads", "Library/Mobile Documents/com~apple~CloudDocs"] {
                let fd = open(home + "/" + folder, O_RDONLY | O_DIRECTORY)
                let problem = errno
                if fd >= 0 {
                    close(fd)
                } else if problem != ENOENT {
                    // ENOENT: the folder is not on this Mac (no iCloud Drive)
                    Log.write("HyperSearch: macOS does not let rustyfiles into ~/\(folder) (\(problem)), so Spotlight leaves what is inside it out of the results")
                }
            }
        }
    }
}

// MARK: - the panel

/// HyperSearch (the Windows app's quick search, Alt+Space there): a field and a list over
/// whatever app is in front, opened by a shortcut of its own (Settings › General › Startup). It finds
/// apps, files and folders by name in the index macOS keeps. Return opens: a folder in rustyfiles,
/// an app by starting it, anything else with its app; ⌘Return shows the item in its folder, in
/// rustyfiles. Esc, the
/// shortcut again or a click elsewhere closes it. The panel takes the keyboard without bringing
/// rustyfiles forward, so the app in front stays in front and has the keyboard back after Esc
/// (discussion 3314).
@MainActor
final class HyperSearch: NSObject, NSTextFieldDelegate, NSTableViewDataSource, NSTableViewDelegate {
    private static var current: HyperSearch?

    static var isOpen: Bool { current != nil }

    /// The panel when it is open (RF_SNAPSHOT draws it).
    static var window: NSWindow? { current?.panel }

    /// What the shortcut does: opens the panel, or closes the open one.
    static func toggle() {
        if let current { current.close() } else { show() }
    }

    static func show() {
        current?.close()
        HyperSearchApps.refresh()
        let s = HyperSearch()
        current = s
        s.present()
    }

    /// Development (RF_DEMO_HYPERSEARCH): types `text` into the open panel.
    static func demoType(_ text: String) {
        guard let s = current else { return }
        s.field.stringValue = text
        s.field.currentEditor()?.selectedRange = NSRange(location: (text as NSString).length, length: 0)
        s.search()
    }

    /// The self-test: rows without a search (Spotlight does not index its scratch folder), and
    /// a key the way the field hands it on; `reveal` is ⌘Return.
    static func demoRows(_ urls: [URL]) {
        demoRows(urls.compactMap { HyperSearchRow($0.path) })
    }

    static func demoRows(_ rows: [HyperSearchRow]) {
        current?.show(rows, done: true)
    }

    /// The self-test: the section titles over the list, in order.
    static var demoTitles: [String] {
        current?.lines.compactMap { if case .title(let t) = $0 { t } else { nil } } ?? []
    }

    @discardableResult
    static func demoKey(_ command: Selector, reveal: Bool = false) -> Bool {
        guard let s = current else { return false }
        if reveal {
            s.runSelected(reveal: true)
            return true
        }
        return s.key(command)
    }

    private let panel: HyperSearchPanel
    private let field = NSTextField()
    private let table: NSTableView
    /// rustyfiles' icon before the field; in the bar look its handle too (HyperSearchHandle)
    private let logo: NSImageView
    private let clear = NSButton()
    private let scroll = NSScrollView()
    private let hints = HyperSearchHints()
    private let nothing = NSTextField(labelWithString: String(localized: "Nothing found"))
    private let width: CGFloat
    private let rowHeight: CGFloat
    private let titleHeight: CGFloat = 26
    private let hintsHeight: CGFloat = 30
    private let maxRows = 10

    /// The "bar" look (HyperSearchBar), as the setting was when the panel opened, and what only it has.
    private let bar: Bool
    private let card = HyperSearchCard()
    private let shortcut = NSTextField(labelWithString: "")
    private let keys = NSTextField(labelWithString: "↑↓   ↩   ⌘↩   Esc")
    /// The bar's top edge and middle, and the lowest place its list may reach.
    private var top: CGFloat = 0
    private var middle: CGFloat = 0
    private var floor: CGFloat = 0
    /// When the bar began to open; nil at rest.
    private var opening: Date?
    private var ticks: Timer?

    private var rows: [HyperSearchRow] = []
    /// What the table shows: the section titles and the rows (`rows`' indices) under them.
    fileprivate private(set) var lines: [HyperSearchLine] = []
    private var run: HyperSearchRun?
    /// Counts the searches: a list that arrives for an older text is dropped.
    private var asked = 0
    /// The last search ended and found nothing.
    private var empty = false
    /// The selection was moved by hand since the text changed: it stays on its item.
    private var moved = false

    private override init() {
        bar = AppSettings.hyperSearchBar
        width = bar ? HyperSearchBar.width : 680
        rowHeight = bar ? HyperSearchBar.rowHeight : 44
        table = bar ? HyperSearchBarTable() : NSTableView()
        logo = bar ? HyperSearchHandle() : NSImageView()
        panel = HyperSearchPanel(
            contentRect: NSRect(x: 0, y: 0, width: width, height: 56), styleMask: [.borderless, .nonactivatingPanel, .fullSizeContentView],
            backing: .buffered, defer: false)
        super.init()
        build()
    }

    // MARK: view

    /// The look of the Windows app's HyperSearch (quick_search.rs): the app's icon by the
    /// field, the results under "Apps" and "Files and folders", the selected row marked as in
    /// the file list with what Return does at its right, and the keys in a bar at the bottom.
    private func build() {
        let root: NSView = bar ? card : PaletteBackground()
        panel.contentView = root
        panel.isOpaque = false
        panel.backgroundColor = .clear
        panel.hasShadow = true
        panel.level = .floating
        // over a full-screen app too, on whatever desktop is in front
        panel.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary]
        // rustyfiles is not the app in front while the panel is open
        panel.hidesOnDeactivate = false
        panel.onResign = { [weak self] in self?.close() }
        panel.onReveal = { [weak self] in self?.runSelected(reveal: true) }

        logo.image = NSApp.applicationIconImage
        logo.imageScaling = .scaleProportionallyUpOrDown
        root.addSubview(logo)

        field.isBordered = false
        field.drawsBackground = false
        field.focusRingType = .none
        field.font = .systemFont(ofSize: 17)
        field.placeholderString = String(localized: "Search apps, files and folders")
        field.delegate = self
        field.cell?.isScrollable = true
        field.cell?.wraps = false
        root.addSubview(field)

        // empties the field; shown while there is text
        clear.image = NSImage(systemSymbolName: "xmark.circle.fill", accessibilityDescription: String(localized: "Clear"))
        clear.isBordered = false
        clear.contentTintColor = .tertiaryLabelColor
        clear.refusesFirstResponder = true
        clear.target = self
        clear.action = #selector(clearText)
        clear.isHidden = true
        root.addSubview(clear)

        let col = NSTableColumn(identifier: .init("c"))
        table.addTableColumn(col)
        table.headerView = nil
        table.rowHeight = rowHeight
        table.intercellSpacing = .zero
        table.backgroundColor = .clear
        table.style = .plain
        // the row draws its own selection, the file list's; the bar's row view draws the bar's
        table.selectionHighlightStyle = bar ? .regular : .none
        // the field keeps the keyboard when a row is clicked
        table.refusesFirstResponder = true
        // a row is always selected while there are rows: ↓ then moves from the first one
        table.allowsEmptySelection = false
        table.dataSource = self
        table.delegate = self
        table.target = self
        table.action = #selector(clicked)
        scroll.documentView = table
        scroll.drawsBackground = false
        scroll.hasVerticalScroller = true
        scroll.autohidesScrollers = true
        root.addSubview(scroll)

        hints.isHidden = true
        root.addSubview(hints)

        nothing.font = .systemFont(ofSize: 13)
        nothing.textColor = .secondaryLabelColor
        nothing.alignment = .center
        nothing.isHidden = true
        root.addSubview(nothing)
        if bar { buildBar(root) }
    }

    /// What only the bar has: rustyfiles' icon as its handle, and the footer.
    private func buildBar(_ root: NSView) {
        field.font = .systemFont(ofSize: 16)
        // a scroll bar that takes room (System Settings: always shown) would cut off the end of the selected row
        scroll.scrollerStyle = .overlay
        (logo as? HyperSearchHandle)?.onMoved = { [weak self] in self?.barMoved() }
        (logo as? HyperSearchHandle)?.onHome = { [weak self] in self?.barHome() }
        shortcut.stringValue = GlobalHotKey.searchChoices.first { $0.id == AppSettings.hyperSearchHotKey }?.title ?? ""
        shortcut.font = .systemFont(ofSize: 10, weight: .semibold)
        keys.font = .systemFont(ofSize: 10, weight: .semibold)
        keys.alignment = .right
        for label in [shortcut, keys] { label.textColor = .tertiaryLabelColor }
        for view in [shortcut, keys] { root.addSubview(view) }
    }

    /// The bar was let go somewhere else: it opens there from now on, on whatever screen it opens.
    private func barMoved() {
        guard let area = (panel.screen ?? NSScreen.main)?.visibleFrame else { return }
        let own = HyperSearchBar.place(area, moved: .zero)
        AppSettings.hyperSearchBarMoved = CGSize(width: panel.frame.midX - own.x, height: own.y - panel.frame.maxY)
        putBar(on: area)
        layoutBar()
    }

    private func barHome() {
        AppSettings.hyperSearchBarMoved = .zero
        guard let area = (panel.screen ?? NSScreen.main)?.visibleFrame else { return }
        putBar(on: area)
        layoutBar()
    }

    private func putBar(on area: NSRect) {
        let at = HyperSearchBar.place(area, moved: AppSettings.hyperSearchBarMoved)
        top = at.y
        middle = at.x
        floor = area.minY + HyperSearchBar.gap
    }


    /// On the screen the pointer is on, a fifth of the way down, where the eye already is.
    private func present() {
        let screen = NSScreen.screens.first { $0.frame.contains(NSEvent.mouseLocation) } ?? NSScreen.main
        let area = screen?.visibleFrame ?? NSRect(x: 0, y: 0, width: 1280, height: 800)
        let h = panel.frame.height
        if bar {
            putBar(on: area)
            // the panel moves by itself: macOS' own fade would lie over it
            panel.animationBehavior = .none
            if !NSWorkspace.shared.accessibilityDisplayShouldReduceMotion { open() }
        }
        panel.setFrame(NSRect(x: area.midX - width / 2, y: area.maxY - area.height * 0.2 - h, width: width, height: h), display: true)
        resize()
        // in front of the other app's windows, and key, without rustyfiles becoming the app in front
        panel.orderFrontRegardless()
        panel.makeKey()
        panel.makeFirstResponder(field)
    }

    private func height(_ line: HyperSearchLine) -> CGFloat {
        if case .title = line { titleHeight } else { rowHeight }
    }

    /// The panel grows downwards from its top edge: the field alone, or with the list (at most
    /// `maxRows` rows tall, then it scrolls) and the keys under it, or the line that says
    /// nothing was found.
    private func resize() {
        if bar { return layoutBar() }
        // the lines up to the `maxRows`th row, titles included, so the last one shows whole
        var linesH: CGFloat = 0, counted = 0
        for line in lines where counted < maxRows {
            linesH += height(line)
            if case .row = line { counted += 1 }
        }
        let listH = !rows.isEmpty ? linesH + 8 : empty ? rowHeight + 8 : 0
        let barH = rows.isEmpty ? 0 : hintsHeight
        let h = 56 + listH + barH
        var f = panel.frame
        let top = f.maxY
        f.size.height = h
        f.origin.y = top - h
        panel.setFrame(f, display: true)
        logo.frame = NSRect(x: 16, y: h - 41, width: 26, height: 26)
        field.frame = NSRect(x: 52, y: h - 44, width: width - 52 - 46, height: 26)
        clear.frame = NSRect(x: width - 40, y: h - 41, width: 24, height: 24)
        clear.isHidden = field.stringValue.isEmpty
        scroll.frame = NSRect(x: 6, y: barH + 4, width: width - 12, height: max(listH - 4, 0))
        scroll.isHidden = rows.isEmpty
        hints.frame = NSRect(x: 0, y: 0, width: width, height: barH)
        hints.isHidden = rows.isEmpty
        nothing.frame = NSRect(x: 18, y: 6 + (rowHeight - 18) / 2, width: width - 36, height: 18)
        nothing.isHidden = !(rows.isEmpty && empty)
        table.tableColumns.first?.width = scroll.frame.width
    }

    /// Starts the motion the bar opens with (HyperSearchBar.opening). The field has the keyboard all the while.
    private func open() {
        opening = Date()
        let timer = Timer(timeInterval: 1 / 120, repeats: true) { [weak self] timer in
            MainActor.assumeIsolated {
                guard let self, self.opening != nil else { return timer.invalidate() }
                self.layoutBar()
            }
        }
        RunLoop.main.add(timer, forMode: .common)
        ticks = timer
    }

    /// The bar's `resize`: its top edge and its middle stay where they are. While it opens the
    /// panel is the shape of the moment, and what is in it keeps its place under that shape.
    private func layoutBar() {
        let room = top - floor - HyperSearchBar.fieldHeight - HyperSearchBar.footerHeight - 2 * HyperSearchBar.listInset
        // the section titles take room as well
        let shown = max(min(lines.reduce(0) { $0 + height($1) }, room, HyperSearchBar.listMax), 0)
        let open = !rows.isEmpty || empty
        let listH = !rows.isEmpty ? shown : empty ? rowHeight : 0
        let under = open ? listH + 2 * HyperSearchBar.listInset + HyperSearchBar.footerHeight : 0
        let h = HyperSearchBar.fieldHeight + under
        let moving = opening.flatMap { HyperSearchBar.opening(CGFloat(Date().timeIntervalSince($0) * 1000), h) }
        if moving == nil { opening = nil }
        let s = moving ?? HyperSearchBar.Shape(w: width, h: h, dy: 0, content: 1)
        panel.setFrame(NSRect(x: middle - s.w / 2, y: top - s.dy - s.h, width: s.w, height: s.h), display: true)
        card.open = open
        // from the resting card's left and top edge to the panel's own
        func place(_ view: NSView, _ x: CGFloat, _ fromTop: CGFloat, _ w: CGFloat, _ height: CGFloat) {
            view.frame = NSRect(x: x + (s.w - width) / 2, y: s.h - fromTop - height, width: w, height: height)
            view.alphaValue = s.content
        }
        place(logo, 16, 14, 22, 22)
        place(field, 48, 14, width - 48 - 44, 22)
        place(clear, width - 34, 16, 18, 18)
        clear.isHidden = field.stringValue.isEmpty
        let list = HyperSearchBar.fieldHeight + HyperSearchBar.listInset
        place(scroll, 8, list, width - 16, listH)
        scroll.isHidden = rows.isEmpty
        place(nothing, 18, list + (rowHeight - 18) / 2, width - 36, 18)
        nothing.isHidden = !(rows.isEmpty && empty)
        place(shortcut, 16, h - 21, 160, 14)
        place(keys, width - 216, h - 21, 200, 14)
        shortcut.isHidden = !open
        keys.isHidden = !open
        table.tableColumns.first?.width = scroll.frame.width
        panel.invalidateShadow()
    }

    func close() {
        guard Self.current === self else { return }
        ticks?.invalidate()
        ticks = nil
        Self.current = nil
        run?.stop()
        run = nil
        panel.onResign = nil
        panel.orderOut(nil)
    }

    // MARK: searching

    /// The text changed: a new question to Spotlight. The list of the text before stays until
    /// the first batch of this one arrives (a few hundredths of a second), so it does not blink.
    private func search() {
        run?.stop()
        run = nil
        asked += 1
        moved = false
        clear.isHidden = field.stringValue.isEmpty
        // typed into while it still opens: the bar is there at once, so that the letters are seen
        opening = nil
        if bar { layoutBar() }
        let id = asked
        run = HyperSearchRun(field.stringValue, packageExtensions: AppSettings.packageExtensionSet) { [weak self] rows, done in
            DispatchQueue.main.async {
                MainActor.assumeIsolated {
                    guard let self, self.asked == id else { return }
                    self.show(rows, done: done)
                }
            }
        }
        // nothing typed: nothing listed
        guard let run else { return show([], done: false) }
        run.start()
    }

    @objc private func clearText() {
        field.stringValue = ""
        panel.makeFirstResponder(field)
        search()
    }

    private func show(_ list: [HyperSearchRow], done: Bool) {
        let selected = moved ? selectedItem.map { rows[$0].url } : nil
        rows = list
        empty = done && list.isEmpty
        lines = HyperSearchLine.lines(list)
        table.reloadData()
        // the list has its new height before the selection is scrolled to, or the first title
        // stays above the top after the list was empty
        resize()
        if !rows.isEmpty {
            // the best match, or the item the selection was moved to while it is still listed
            select(selected.flatMap { url in rows.firstIndex { $0.url == url } } ?? 0)
        }
    }

    /// The selected row's index in `rows`.
    private var selectedItem: Int? {
        guard lines.indices.contains(table.selectedRow), case .row(let i) = lines[table.selectedRow] else { return nil }
        return i
    }

    private func select(_ item: Int) {
        guard let line = lines.firstIndex(where: { if case .row(item) = $0 { true } else { false } }) else { return }
        table.selectRowIndexes([line], byExtendingSelection: false)
        // the section's title comes into view with its first row
        table.scrollRowToVisible(line > 0 && line - 1 < lines.count && height(lines[line - 1]) == titleHeight ? line - 1 : line)
        table.scrollRowToVisible(line)
    }

    // MARK: keys

    /// Return opens the selected item: a folder in rustyfiles (the way `open -a rustyfiles
    /// <folder>` does, so "in a new window or a tab" holds), anything else with its app.
    /// `reveal` (⌘Return): its folder in rustyfiles, with the item selected.
    private func runSelected(reveal: Bool) {
        guard let i = selectedItem else { return }
        let item = rows[i]
        close()
        if reveal {
            NSApp.activate()
            AppDelegate.shared.openWindow(at: item.url.deletingLastPathComponent(), selecting: item.url.lastPathComponent)
        } else if item.isFolder {
            NSApp.activate()
            AppDelegate.shared.application(NSApp, open: [item.url])
        } else {
            NSWorkspace.shared.open(item.url)
        }
    }

    @objc private func clicked() {
        guard lines.indices.contains(table.clickedRow), case .row = lines[table.clickedRow] else { return }
        runSelected(reveal: NSApp.currentEvent?.modifierFlags.contains(.command) == true)
    }

    func controlTextDidChange(_ obj: Notification) { search() }

    func control(_ control: NSControl, textView: NSTextView, doCommandBy sel: Selector) -> Bool { key(sel) }

    /// A key the field does not keep for itself; false: the field's own.
    private func key(_ sel: Selector) -> Bool {
        switch sel {
        case #selector(NSResponder.moveDown(_:)): move(1)
        case #selector(NSResponder.moveUp(_:)): move(-1)
        case #selector(NSResponder.pageDown(_:)), #selector(NSResponder.scrollPageDown(_:)): move(maxRows)
        case #selector(NSResponder.pageUp(_:)), #selector(NSResponder.scrollPageUp(_:)): move(-maxRows)
        case #selector(NSResponder.insertNewline(_:)): runSelected(reveal: false)
        case #selector(NSResponder.cancelOperation(_:)): close()
        default: return false
        }
        return true
    }

    /// Over the rows: the section titles are passed by.
    private func move(_ by: Int) {
        guard !rows.isEmpty else { return }
        select(min(max((selectedItem ?? 0) + by, 0), rows.count - 1))
        moved = true
    }

    func numberOfRows(in tableView: NSTableView) -> Int { lines.count }

    func tableView(_ tableView: NSTableView, heightOfRow row: Int) -> CGFloat { height(lines[row]) }

    func tableView(_ tableView: NSTableView, shouldSelectRow row: Int) -> Bool {
        if case .row = lines[row] { true } else { false }
    }

    /// The rows draw the selection themselves: the one that had it and the one that has it are
    /// drawn again.
    func tableViewSelectionDidChange(_ notification: Notification) {
        table.enumerateAvailableRowViews { view, _ in view.subviews.forEach { $0.needsDisplay = true } }
    }

    func tableView(_ tableView: NSTableView, viewFor tableColumn: NSTableColumn?, row: Int) -> NSView? {
        switch lines[row] {
        case .title(let title):
            let cell = (tableView.makeView(withIdentifier: HyperSearchTitleView.id, owner: nil) as? HyperSearchTitleView) ?? HyperSearchTitleView()
            cell.title = title
            return cell
        case .row(let i):
            let cell = (tableView.makeView(withIdentifier: HyperSearchRowView.id, owner: nil) as? HyperSearchRowView) ?? HyperSearchRowView()
            cell.words = bar ? HyperSearchMatch.words(field.stringValue) : nil
            cell.row = rows[i]
            return cell
        }
    }

    func tableView(_ tableView: NSTableView, rowViewForRow row: Int) -> NSTableRowView? { bar ? HyperSearchBarRow() : nil }
}

/// A line of HyperSearch's list: a section's title, or a row (its index in the rows).
enum HyperSearchLine {
    case title(String)
    case row(Int)

    /// The rows under their sections: Apps, then Files and folders (the rows come in that order).
    static func lines(_ rows: [HyperSearchRow]) -> [HyperSearchLine] {
        var lines: [HyperSearchLine] = []
        var last: Bool?
        for (i, row) in rows.enumerated() {
            if row.isApp != last {
                lines.append(.title(row.isApp ? String(localized: "Apps") : String(localized: "Files and folders")))
                last = row.isApp
            }
            lines.append(.row(i))
        }
        return lines
    }
}

/// A panel that takes the keyboard while another app stays in front.
private final class HyperSearchPanel: NSPanel {
    var onResign: (() -> Void)?
    var onReveal: (() -> Void)?

    override var canBecomeKey: Bool { true }

    override func resignKey() {
        super.resignKey()
        onResign?()
    }

    /// ⌘Return (and ⌘Enter): the field does not hand a key with ⌘ on as a command.
    override func performKeyEquivalent(with event: NSEvent) -> Bool {
        if event.type == .keyDown, event.keyCode == 36 || event.keyCode == 76,
            event.modifierFlags.intersection([.command, .option, .control, .shift]) == .command {
            onReveal?()
            return true
        }
        return super.performKeyEquivalent(with: event)
    }
}

/// A section's title over its rows, small and quiet (quick_search.rs `section_title`).
private final class HyperSearchTitleView: NSTableCellView {
    static let id = NSUserInterfaceItemIdentifier("hyperSearchTitle")

    var title = "" { didSet { needsDisplay = true } }

    init() {
        super.init(frame: .zero)
        identifier = Self.id
    }

    required init?(coder: NSCoder) { fatalError() }

    override func draw(_ dirtyRect: NSRect) {
        let p = Palette.of(self)
        Draw.text(title, in: NSRect(x: 12, y: 2, width: bounds.width - 24, height: bounds.height - 4),
                  font: .systemFont(ofSize: 11.5, weight: .medium), color: p.textTertiary)
    }
}

/// A found item: its icon, its name (an app's as macOS shows it), and under the name the
/// folder it is in, or "App". The selected one is marked as in the file list, with what Return
/// does at its right.
private final class HyperSearchRowView: NSTableCellView {
    static let id = NSUserInterfaceItemIdentifier("hyperSearchRow")

    var row: HyperSearchRow? { didSet { needsDisplay = true } }
    /// The typed words, marked in the name in the bar look; nil in the ordinary one.
    var words: [String]?

    init() {
        super.init(frame: .zero)
        identifier = Self.id
    }

    required init?(coder: NSCoder) { fatalError() }

    override func draw(_ dirtyRect: NSRect) {
        guard let row else { return }
        let p = Palette.of(self)
        let h = bounds.height
        let bar = words != nil
        let selected = (superview as? NSTableRowView)?.isSelected == true
        // the bar's row view draws its own selection with the Return sign (HyperSearchBarRow)
        if selected, !bar {
            let box = bounds.insetBy(dx: 2, dy: 2)
            Draw.roundedRect(box, radius: Metrics.radiusSmall, fill: p.selection)
            p.selectionBorder.setStroke()
            NSBezierPath(roundedRect: box.insetBy(dx: 0.5, dy: 0.5), xRadius: Metrics.radiusSmall, yRadius: Metrics.radiusSmall).stroke()
            Draw.selectionPill(in: box, accent: p.accent)
        }
        let iconSize: CGFloat = bar ? 26 : 28, textX: CGFloat = bar ? 48 : 52
        row.icon.draw(in: NSRect(x: bar ? 10 : 12, y: (h - iconSize) / 2, width: iconSize, height: iconSize))
        // what Return does, on the selected row (quick_search.rs: "Enter", and for a file or a
        // folder the key that shows it in its folder)
        let hint = !selected || bar ? "" : row.isApp ? "↩" : "⌘↩ " + String(localized: "Show in folder")
        let hintFont = NSFont.systemFont(ofSize: 11.5)
        let hintW = hint.isEmpty ? 0 : Draw.textWidth(hint, font: hintFont) + 16
        if !hint.isEmpty {
            Draw.text(hint, in: NSRect(x: bounds.width - hintW, y: 0, width: hintW - 12, height: h), font: hintFont, color: p.textTertiary, align: .right)
        }
        let para = NSMutableParagraphStyle()
        para.lineBreakMode = .byTruncatingMiddle
        // (the bar's selected row has the Return sign at its end)
        let textW = bounds.width - textX - (bar ? 32 : 12 + hintW)
        let nameRect = NSRect(x: textX, y: h / 2 - 1, width: textW, height: 18)
        if let words {
            HyperSearchBar.title(row.name, words: words, p, para).draw(in: nameRect)
        } else {
            (row.name as NSString).draw(in: nameRect, withAttributes: [.font: NSFont.systemFont(ofSize: 13.5), .foregroundColor: p.text, .paragraphStyle: para])
        }
        // "App", or the folder with ~ for the home folder
        let folder = row.url.deletingLastPathComponent().path
        let home = NSHomeDirectory()
        let place = row.isApp ? String(localized: "App") : folder == home ? "~" : folder.hasPrefix(home + "/") ? "~" + folder.dropFirst(home.count) : folder
        (place as NSString).draw(
            in: NSRect(x: textX, y: h / 2 - 16, width: textW, height: 15),
            withAttributes: [.font: NSFont.systemFont(ofSize: 11.5), .foregroundColor: p.textSecondary, .paragraphStyle: para])
    }
}

/// The keys under the list, in a bar with a line over it (quick_search.rs: "Enter: open",
/// "Ctrl+Enter: show in folder", "Esc: close").
private final class HyperSearchHints: NSView {
    private let keys = [
        "↩ " + String(localized: "Open"), "⌘↩ " + String(localized: "Show in folder"),
        "↑↓ " + String(localized: "Select"), "esc " + String(localized: "Close"),
    ]

    override func draw(_ dirtyRect: NSRect) {
        let p = Palette.of(self)
        p.divider.setFill()
        NSRect(x: 12, y: bounds.height - 1, width: bounds.width - 24, height: 1).fill()
        let font = NSFont.systemFont(ofSize: 11.5)
        var x: CGFloat = 18
        for key in keys {
            let w = Draw.textWidth(key, font: font)
            Draw.text(key, in: NSRect(x: x, y: 0, width: w, height: bounds.height - 1), font: font, color: p.textTertiary)
            x += w + 18
        }
    }

    override func viewDidChangeEffectiveAppearance() { needsDisplay = true }
}
