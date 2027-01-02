import AppKit
import ServiceManagement
import UniformTypeIdentifiers
import UserNotifications

// MARK: - Developer tools (settings_view.rs `dev`)

extension AppSettings {
    private static var d: UserDefaults { .standard }

    private static func store(_ value: Any?, _ key: String) {
        if let value { d.set(value, forKey: key) } else { d.removeObject(forKey: key) }
        NotificationCenter.default.post(name: .rfSettingsChanged, object: nil, userInfo: ["key": key])
    }

    static let defaultPackageExtensions = ["app", "appex", "bundle", "framework", "plugin", "prefpane", "kext", "xcodeproj", "xcworkspace", "playground", "photoslibrary", "rtfd"]

    static var packageExtensions: [String] {
        d.stringArray(forKey: "packageExtensions") ?? defaultPackageExtensions
    }

    private(set) static var packageExtensionSet = Set(packageExtensions)

    private static func savePackageExtensions(_ entries: [String]?) {
        // Refresh before posting the settings notification so redraws see the new list.
        packageExtensionSet = Set(entries ?? defaultPackageExtensions)
        store(entries, "packageExtensions")
    }

    static func normalizedPackageExtension(_ input: String) -> String? {
        var value = input.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        if value.hasPrefix(".") { value.removeFirst() }
        return value.range(of: #"\A[a-z0-9][a-z0-9_+-]*\z"#, options: .regularExpression) == nil ? nil : value
    }

    static func editPackageExtension(_ old: String? = nil) {
        let alert = NSAlert()
        alert.messageText = old == nil ? String(localized: "Add Package Extension") : String(localized: "Edit Package Extension")
        let hint = String(localized: "Enter one extension, such as .app or .xcodeproj.")
        alert.informativeText = hint
        let field = NSTextField(frame: NSRect(x: 0, y: 0, width: 300, height: 24))
        field.stringValue = old.map { "." + $0 } ?? ""
        field.placeholderString = ".xcodeproj"
        field.setAccessibilityLabel(String(localized: "Package Folder Extensions"))
        alert.accessoryView = field
        alert.addButton(withTitle: old == nil ? String(localized: "Add") : String(localized: "Save"))
        alert.addButton(withTitle: String(localized: "Cancel"))
        while true {
            alert.window.initialFirstResponder = field
            guard alert.runModal() == .alertFirstButtonReturn else { return }
            guard let value = normalizedPackageExtension(field.stringValue) else {
                alert.informativeText = hint
                continue
            }
            var entries = packageExtensions
            if value == old { return }
            guard !entries.contains(value) else {
                alert.informativeText = String(localized: "This extension is already in the list. Enter a different one.")
                continue
            }
            if let old, let index = entries.firstIndex(of: old) { entries[index] = value }
            else { entries.append(value) }
            savePackageExtensions(entries)
            return
        }
    }

    static func removePackageExtension(_ value: String) {
        savePackageExtensions(packageExtensions.filter { $0 != value })
    }

    static func resetPackageExtensions() { savePackageExtensions(nil) }

    /// The code editor "Open in editor" uses: "" finds one (VS Code, Cursor, Zed, Sublime Text,
    /// Nova, BBEdit, Xcode), else an app's path.
    static var editorApp: String {
        get { d.string(forKey: "editorApp") ?? "" }
        set { store(newValue.isEmpty ? nil : newValue, "editorApp") }
    }

    /// The terminal "Open in Terminal" uses (#224 on Windows): a bundle id or an app's path;
    /// "" is macOS's Terminal.
    static var terminalApp: String {
        get { d.string(forKey: "terminalApp") ?? "" }
        set { store(newValue.isEmpty ? nil : newValue, "terminalApp") }
    }

    /// When the menus offer "Open in editor": "git" (inside a Git repository), "always", "never".
    static var editorMenu: String {
        get { d.string(forKey: "editorMenu") ?? "git" }
        set { store(newValue, "editorMenu") }
    }

    // MARK: Advanced

    static var notifyLongOperations: Bool {
        get { d.object(forKey: "notifyLong") == nil ? true : d.bool(forKey: "notifyLong") }
        set { store(newValue, "notifyLong") }
    }

    /// Where a copy's progress shows besides the Status Center: "status" (the status bar),
    /// "card" (a small floating card), "center" (only the Status Center).
    static var progressPlace: String {
        get { d.string(forKey: "progressPlace") ?? "status" }
        set { store(newValue, "progressPlace") }
    }

    /// Finished operations leave the Status Center this many hours after they ended; 0: never
    /// (Windows' status_clear_hours, discussion 700).
    static var statusClearHours: Int {
        get { d.object(forKey: "statusClearHours") as? Int ?? 0 }
        set { store(newValue, "statusClearHours") }
    }

    /// What a drop without ⌥ or ⌘ does: "auto" (move on the same disk, copy to another, as
    /// Finder), "move", "copy", or "ask" (a menu, as a right-button drop gives). Windows' plain_drag.
    static var plainDrag: String {
        get { d.string(forKey: "plainDrag") ?? "auto" }
        set { store(newValue, "plainDrag") }
    }

    /// Dragging with the right button (or a two-finger press) and letting go shows Move here /
    /// Copy here / Make alias here, as on Windows.
    static var rightDrag: Bool {
        get { d.object(forKey: "rightDrag") as? Bool ?? true }
        set { store(newValue, "rightDrag") }
    }

    /// The git program the Git bar runs (Windows' git_path): /usr/bin/git unless another is chosen.
    nonisolated static var gitProgram: String {
        get {
            let v = UserDefaults.standard.string(forKey: "gitProgram") ?? ""
            return !v.isEmpty && FileManager.default.isExecutableFile(atPath: v) ? v : "/usr/bin/git"
        }
    }

    static func setGitProgram(_ path: String) { store(path, "gitProgram") }

    /// Check copies: "off", "fast" (size and date), "full" (content).
    static var verifyCopies: String {
        get { d.string(forKey: "verifyCopies") ?? "off" }
        set { store(newValue, "verifyCopies") }
    }

    /// Copy speed limit in MB/s; 0 is none.
    static var copyLimit: Int {
        get { d.integer(forKey: "copyLimit") }
        set { store(max(newValue, 0), "copyLimit") }
    }

    static var performanceInfo: Bool {
        get { d.bool(forKey: "performanceInfo") }
        set { store(newValue, "performanceInfo") }
    }

    static var keepRunning: Bool {
        get { d.object(forKey: "keepRunning") == nil ? true : d.bool(forKey: "keepRunning") }
        set { store(newValue, "keepRunning") }
    }

    static var flattenOption: Bool {
        get { d.bool(forKey: "flattenOption") }
        set { store(newValue, "flattenOption") }
    }
}

@MainActor
enum Editors {
    private static let known = ["com.microsoft.VSCode", "com.todesktop.230313mzl4w4u92", "dev.zed.Zed", "com.sublimetext.4", "com.panic.Nova",
                                "com.barebones.bbedit", "com.apple.dt.Xcode"]

    static var app: URL? {
        if !AppSettings.editorApp.isEmpty, FileManager.default.fileExists(atPath: AppSettings.editorApp) {
            return URL(fileURLWithPath: AppSettings.editorApp)
        }
        return known.lazy.compactMap { NSWorkspace.shared.urlForApplication(withBundleIdentifier: $0) }.first
    }

    static var name: String { app.map { FileManager.default.displayName(atPath: $0.path) } ?? String(localized: "editor") }

    /// Whether the menus offer it for `dir`.
    static func offered(for dir: URL) -> Bool {
        guard app != nil, dir.isFileURL else { return false }
        switch AppSettings.editorMenu {
        case "always": return true
        case "never": return false
        default:
            return GitRepo.repoRoot(dir) != nil
        }
    }

    static func open(_ urls: [URL]) {
        guard let app else { return }
        NSWorkspace.shared.open(urls, withApplicationAt: app, configuration: NSWorkspace.OpenConfiguration())
    }
}

// MARK: - settings files

@MainActor
enum SettingsFile {
    /// Everything rustyfiles keeps in its preferences (not window frames, not the saved session).
    private static var mine: [String: Any] {
        let all = UserDefaults.standard.persistentDomain(forName: Bundle.main.bundleIdentifier ?? "") ?? [:]
        return all.filter { !$0.key.hasPrefix("NS") && $0.key != "lastSession" && !$0.key.hasPrefix("rustyfiles.window") }
    }

    static func export() {
        let panel = NSSavePanel()
        panel.nameFieldStringValue = "rustyfiles-settings.plist"
        panel.allowedContentTypes = [.propertyList]
        guard panel.runModal() == .OK, let url = panel.url else { return }
        do {
            let data = try PropertyListSerialization.data(fromPropertyList: mine, format: .xml, options: 0)
            try data.write(to: url)
        } catch { NSAlert(error: error).runModal() }
    }

    static func importFile() {
        let panel = NSOpenPanel()
        panel.allowedContentTypes = [.propertyList]
        guard panel.runModal() == .OK, let url = panel.url else { return }
        do {
            let data = try Data(contentsOf: url)
            guard let dict = try PropertyListSerialization.propertyList(from: data, format: nil) as? [String: Any] else {
                let alert = NSAlert()
                alert.messageText = String(localized: "That file is not a rustyfiles settings file.")
                alert.runModal()
                return
            }
            for (k, v) in dict where !k.hasPrefix("NS") { UserDefaults.standard.set(v, forKey: k) }
            AppSettings.apply()
            Metrics.fontsChanged()
            NSApp.mainMenu = MainMenu.make()
            NotificationCenter.default.post(name: .rfSettingsChanged, object: nil, userInfo: ["key": "import"])
        } catch { NSAlert(error: error).runModal() }
    }
}

// MARK: - log

/// The log file (~/Library/Logs/rustyfiles/rustyfiles.log): what went wrong, with the time.
enum Log {
    static let url: URL = {
        let dir = FileManager.default.homeDirectoryForCurrentUser.appendingPathComponent("Library/Logs/rustyfiles")
        try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        return dir.appendingPathComponent("rustyfiles.log")
    }()

    private static let queue = DispatchQueue(label: "rustyfiles.log")

    static func write(_ text: String) {
        let line = ISO8601DateFormatter().string(from: Date()) + "  " + text + "\n"
        queue.async {
            if let h = try? FileHandle(forWritingTo: url) {
                h.seekToEndOfFile()
                h.write(Data(line.utf8))
                try? h.close()
            } else {
                try? Data(line.utf8).write(to: url)
            }
        }
    }
}

// MARK: - notifications for long work

@MainActor
enum LongWork {
    /// A copy, move or archive that took more than 10 seconds while rustyfiles was not in front.
    static func finished(_ title: String, seconds: TimeInterval, failed: String? = nil) {
        guard AppSettings.notifyLongOperations, seconds >= 10, !NSApp.isActive else { return }
        let c = UNMutableNotificationContent()
        c.title = failed == nil ? String(localized: "Done") : String(localized: "Stopped")
        c.body = failed.map { title + ": " + $0 } ?? title
        UNUserNotificationCenter.current().add(UNNotificationRequest(identifier: UUID().uuidString, content: c, trigger: nil))
    }
}

// MARK: - Flatten folder (Advanced › Show the flatten option)

extension FileOps {
    /// Moves every file inside `dir`'s subfolders up into `dir` (a taken name gets " (2)"),
    /// then removes the subfolders left empty. Returns what undoes it.
    nonisolated static func flatten(_ dir: URL) throws -> FileOp {
        let fm = FileManager.default
        var moves: [(from: URL, to: URL)] = []
        let walker = fm.enumerator(at: dir, includingPropertiesForKeys: [.isDirectoryKey], options: [])
        var files: [URL] = []
        var folders: [URL] = []
        while let u = walker?.nextObject() as? URL {
            if (try? u.resourceValues(forKeys: [.isDirectoryKey]).isDirectory) == true { folders.append(u) } else if u.deletingLastPathComponent().standardizedFileURL != dir.standardizedFileURL { files.append(u) }
        }
        for f in files {
            var target = dir.appendingPathComponent(f.lastPathComponent)
            if fm.fileExists(atPath: target.path) {
                target = unique(f.deletingPathExtension().lastPathComponent, ext: f.pathExtension, in: dir)
            }
            try fm.moveItem(at: f, to: target)
            moves.append((from: target, to: f))
        }
        var removed: [URL] = []
        for folder in folders.sorted(by: { $0.path.count > $1.path.count }) {
            if (try? fm.contentsOfDirectory(atPath: folder.path))?.isEmpty == true {
                try? fm.removeItem(at: folder)
                removed.append(folder)
            }
        }
        // undone: the folders come back as the files return to them
        return .moves(moves)
    }
}

extension SettingsContent {
    static func devRows() -> [SettingsRow] {
        let extensions = AppSettings.packageExtensions
        return [
            .card(
                title: String(localized: "Code editor"),
                detail: AppSettings.editorApp.isEmpty
                    ? String(localized: "Automatic: \(Editors.name)") : FileManager.default.displayName(atPath: AppSettings.editorApp),
                icon: "code",
                control: .buttons([
                    (String(localized: "Choose…"), {
                        let panel = NSOpenPanel()
                        panel.directoryURL = URL(fileURLWithPath: "/Applications")
                        panel.allowedContentTypes = [.application]
                        if panel.runModal() == .OK, let u = panel.url { AppSettings.editorApp = u.path }
                    }),
                    (String(localized: "Automatic"), { AppSettings.editorApp = "" }),
                ])),
            .card(
                title: String(localized: "Terminal"), detail: String(localized: "What “Open in Terminal” opens the folder in."), icon: "square-terminal",
                control: .choice(
                    options: Terminals.options(), get: { AppSettings.terminalApp }, set: { AppSettings.terminalApp = $0 })),
            .card(
                title: String(localized: "Another terminal"), detail: nil, icon: nil,
                control: .buttons([
                    (String(localized: "Choose…"), {
                        let panel = NSOpenPanel()
                        panel.directoryURL = URL(fileURLWithPath: "/Applications")
                        panel.allowedContentTypes = [.application]
                        if panel.runModal() == .OK, let u = panel.url { AppSettings.terminalApp = u.path }
                    }),
                ])),
            .card(
                title: String(localized: "Git program"), detail: AppSettings.gitProgram, icon: "git-branch",
                control: .buttons([
                    (String(localized: "Choose…"), {
                        let panel = NSOpenPanel()
                        panel.directoryURL = URL(fileURLWithPath: "/opt/homebrew/bin")
                        panel.message = String(localized: "Choose the git program to use (for example one from Homebrew).")
                        if panel.runModal() == .OK, let u = panel.url { AppSettings.setGitProgram(u.path) }
                    }),
                    (String(localized: "Default"), { AppSettings.setGitProgram("") }),
                ])),
            .card(
                title: String(localized: "“Open in editor” in the menus"), detail: nil, icon: "square-code",
                control: .choice(
                    options: [("git", String(localized: "In Git repositories")), ("always", String(localized: "Always")), ("never", String(localized: "Never"))],
                    get: { AppSettings.editorMenu }, set: { AppSettings.editorMenu = $0 })),
            .table(
                title: String(localized: "Package Folder Extensions"),
                detail: String(localized: "Add extensions to the package types macOS already recognizes. To browse inside a package, choose Show Package Contents."),
                icon: "folder-open",
                entries: extensions.map { ("." + $0, nil, nil) },
                empty: String(localized: "No extra extensions. macOS package types are still recognized."),
                rowActions: [(String(localized: "Edit…"), { AppSettings.editPackageExtension(extensions[$0]) }),
                             (String(localized: "Remove"), { AppSettings.removePackageExtension(extensions[$0]) })],
                buttons: [(String(localized: "Add…"), { AppSettings.editPackageExtension() }),
                          (String(localized: "Restore defaults"), { AppSettings.resetPackageExtensions() })]),
        ]
    }

    static func advancedRows() -> [SettingsRow] {
        let login = SMAppService.mainApp.status == .enabled
        // (made here and not in the list below: the list is long, and each card in it makes the compiler's work on it longer)
        let barLook = SettingsRow.card(
            title: String(localized: "Bar look"),
            detail: String(localized: "HyperSearch becomes a narrow bar with round corners that opens in the upper part of the screen."), icon: "sparkles",
            control: .toggle(get: { AppSettings.hyperSearchBar }, set: { AppSettings.hyperSearchBar = $0 }))
        let barPosition = SettingsRow.card(
            title: String(localized: "Bar position"),
            detail: String(localized: "Drag the bar by its icon. A double click on the icon puts it back in its own place."), icon: "layout-panel-top",
            control: .buttons([(String(localized: "Reset"), { AppSettings.hyperSearchBarMoved = .zero })]))
        return [
            .section(String(localized: "Starting and closing")),
            .card(
                title: String(localized: "Open rustyfiles when you log in"), detail: nil, icon: "power",
                control: .toggle(get: { login }, set: { on in
                    do {
                        if on { try SMAppService.mainApp.register() } else { try SMAppService.mainApp.unregister() }
                    } catch { NSAlert(error: error).runModal() }
                    NotificationCenter.default.post(name: .rfSettingsChanged, object: nil, userInfo: ["key": "login"])
                })),
            .card(
                title: String(localized: "Keep running when the last window closes"),
                detail: String(localized: "A new window then opens at once, and Ferry keeps receiving."), icon: "app-window",
                control: .toggle(get: { AppSettings.keepRunning }, set: { AppSettings.keepRunning = $0 })),
            .card(
                title: String(localized: "Default file manager"),
                detail: !DefaultFileManager.isDefault
                    ? String(localized: "Make other apps’ “Show in Finder” and the folders they open come to rustyfiles. The Dock, the desktop and Open / Save panels stay Finder’s.")
                    : DefaultFileManager.opensFolders
                    ? String(localized: "rustyfiles opens the folders other apps show (“Show in Finder”) and open. The Dock, the desktop and Open / Save panels stay Finder’s.")
                    : String(localized: "rustyfiles opens what other apps show (“Show in Finder”). The folders they open stay with Finder: macOS would not hand them over. The Dock, the desktop and Open / Save panels stay Finder’s."),
                icon: "folder-open",
                control: .buttons(DefaultFileManager.isDefault
                    ? [(String(localized: "Give it back to Finder"), { DefaultFileManager.giveBack() })]
                    : [(String(localized: "Make rustyfiles the default"), { DefaultFileManager.claim() })])),
            .card(
                title: String(localized: "Shortcut that opens rustyfiles from any app"),
                detail: String(localized: "Like Win+E on Windows: a new window at Home, whatever app is in front."), icon: "keyboard",
                control: .choice(
                    // the key HyperSearch holds is not offered here, nor this one there
                    options: [("", String(localized: "None"))]
                        + GlobalHotKey.choices.filter { !AppSettings.hyperSearch || $0.id != AppSettings.hyperSearchHotKey }.map { ($0.id, $0.title) },
                    get: { AppSettings.globalHotKey }, set: { AppSettings.globalHotKey = $0 })),
            .card(
                title: String(localized: "Terminal command"),
                detail: TerminalCommand.statusDetail, icon: "square-terminal",
                control: .buttons(TerminalCommand.isInstalled
                    ? [(String(localized: "Uninstall"), { TerminalCommand.uninstallInteractive() })]
                    : [(String(localized: "Install"), { TerminalCommand.installInteractive() })])),
             .card(
                 title: "HyperSearch",
                detail: String(localized: "A search field over whatever app is in front: it finds apps, files and folders by name. Return opens the item or starts the app, ⌘Return shows it in its folder."),
                icon: "search",
                control: .toggle(get: { AppSettings.hyperSearch }, set: { AppSettings.hyperSearch = $0 })),
            .card(
                title: String(localized: "Shortcut that opens HyperSearch"),
                detail: String(localized: "It works from any app while rustyfiles is running."), icon: "keyboard",
                control: .choice(
                    options: GlobalHotKey.searchChoices.filter { $0.id != AppSettings.globalHotKey }.map { ($0.id, $0.title) },
                    get: { AppSettings.hyperSearchHotKey }, set: { AppSettings.hyperSearchHotKey = $0 })),
             barLook,
             barPosition,
            .card(
                title: String(localized: "Open disks when they're connected"),
                detail: String(localized: "A USB stick, a card or a disk image opens in a tab, as Finder does."), icon: "hard-drive",
                control: .toggle(get: { AppSettings.openMountedDisks }, set: { AppSettings.openMountedDisks = $0 })),
            .card(
                title: String(localized: "Open archives with rustyfiles"),
                detail: String(localized: "ZIP, 7z and RAR files opened from Finder or other apps open here, like folders."), icon: "archive",
                control: .buttons([(String(localized: "Make rustyfiles the default"), { ArchiveDefaults.claim() })])),
            .section(String(localized: "Copying")),
            .card(
                title: String(localized: "Show progress"), detail: nil, icon: "gauge",
                control: .choice(
                    options: [("status", String(localized: "In the status bar")), ("card", String(localized: "On a floating card")), ("center", String(localized: "Only in the Status Center"))],
                    get: { AppSettings.progressPlace }, set: { AppSettings.progressPlace = $0 })),
            .card(
                title: String(localized: "Dragging and dropping"),
                detail: String(localized: "What a drop does without ⌥ (copy) or ⌘ (move)."), icon: "move",
                control: .choice(
                    options: [("auto", String(localized: "Move on the same disk, copy to another")), ("move", String(localized: "Always move")), ("copy", String(localized: "Always copy")), ("ask", String(localized: "Ask with a menu"))],
                    get: { AppSettings.plainDrag }, set: { AppSettings.plainDrag = $0 })),
            .card(
                title: String(localized: "Drag with the right button"),
                detail: String(localized: "Letting go asks: move here, copy here or make an alias here."), icon: "mouse-pointer-click",
                control: .toggle(get: { AppSettings.rightDrag }, set: { AppSettings.rightDrag = $0 })),
            .card(
                title: String(localized: "Clear finished operations"),
                detail: String(localized: "Finished operations leave the Status Center by themselves after this long."), icon: "eraser",
                control: .choice(
                    options: [("0", String(localized: "Never")), ("1", String(localized: "After 1 hour")), ("24", String(localized: "After 1 day")), ("168", String(localized: "After 1 week"))],
                    get: { String(AppSettings.statusClearHours) }, set: { AppSettings.statusClearHours = Int($0) ?? 0 })),
            .card(
                title: String(localized: "Notify when long operations finish"),
                detail: String(localized: "Copies, moves and archives that took more than 10 seconds while rustyfiles was in the background."), icon: "bell",
                control: .toggle(get: { AppSettings.notifyLongOperations }, set: { AppSettings.notifyLongOperations = $0 })),
            .card(
                title: String(localized: "Check copies"), detail: String(localized: "Fast: size and date. Full: the content, read back."), icon: "shield-check",
                control: .choice(
                    options: [("off", String(localized: "Off")), ("fast", String(localized: "Fast")), ("full", String(localized: "Full"))],
                    get: { AppSettings.verifyCopies }, set: { AppSettings.verifyCopies = $0 })),
            .card(
                title: String(localized: "Copy speed limit"), detail: String(localized: "So copies to a network share or a USB stick leave room for everything else."), icon: "gauge",
                control: .choice(
                    options: [("0", String(localized: "No limit"))] + [5, 10, 20, 50, 100, 200].map { ("\($0)", "\($0) MB/s") },
                    get: { "\(AppSettings.copyLimit)" }, set: { AppSettings.copyLimit = Int($0) ?? 0 })),
            .section(String(localized: "Tools")),
            .card(
                title: String(localized: "Show “Flatten folder” in the menu"),
                detail: String(localized: "Moves every file in a folder’s subfolders up into it. ⌘Z puts them back."), icon: "layers",
                control: .toggle(get: { AppSettings.flattenOption }, set: { AppSettings.flattenOption = $0 })),
            .card(
                title: String(localized: "Performance in the status bar"), detail: String(localized: "How long the folder took to list."), icon: "activity",
                control: .toggle(get: { AppSettings.performanceInfo }, set: { AppSettings.performanceInfo = $0 })),
            .card(
                title: String(localized: "Let scripts read the open folders"),
                detail: String(localized: "\"RustyFiles --state\" prints the open windows, their tabs' folders and the selection as JSON. Only programs of this Mac user can read it, and nothing can be changed through it."),
                icon: "square-terminal",
                control: .toggle(get: { AppSettings.scriptState }, set: { AppSettings.scriptState = $0 })),
            .section(String(localized: "Settings and files")),
            .card(
                title: String(localized: "Settings file"), detail: String(localized: "Export all settings to a file, or import them from one."), icon: "file-cog",
                control: .buttons([
                    (String(localized: "Export…"), { SettingsFile.export() }),
                    (String(localized: "Import…"), { SettingsFile.importFile() }),
                ])),
            .card(
                title: String(localized: "Log file"), detail: Log.url.path, icon: "scroll-text",
                control: .buttons([(String(localized: "Show in folder"), { NSWorkspace.shared.activateFileViewerSelecting([Log.url]) })])),
            .card(
                title: String(localized: "Cache"), detail: String(localized: "Thumbnails, and files taken out of archives to be opened."), icon: "database",
                control: .buttons([(String(localized: "Clear"), {
                    ThumbnailCache.shared.clear()
                    try? FileManager.default.removeItem(at: ArchiveStore.scratchFolder())
                })])),
            // Developer tools live here now, as on Windows (cc774b1)
            .section(String(localized: "Developer tools")),
        ] + devRows()
    }
}

/// Advanced › Open archives with rustyfiles: macOS's default app for ZIP, 7z and RAR.
@MainActor
enum ArchiveDefaults {
    static func claim() {
        let types = ["public.zip-archive", "org.7-zip.7-zip-archive", "com.rarlab.rar-archive"].compactMap { UTType($0) }
        let app = Bundle.main.bundleURL
        for t in types {
            NSWorkspace.shared.setDefaultApplication(at: app, toOpen: t) { error in
                if let error { Log.write("default app for \(t.identifier): \(error.localizedDescription)") }
            }
        }
    }
}

/// Advanced › Default file manager: other apps' "Show in Finder" and the folders they open come
/// to rustyfiles (the global NSFileViewer setting and the folder handler, as ForkLift and Path
/// Finder do it). Finder itself stays: the Dock, the desktop and the Open / Save panels are its.
@MainActor
enum DefaultFileManager {
    private static var id: String { Bundle.main.bundleIdentifier ?? "com.rustyfiles.mac" }

    /// (Read from the global domain itself: `UserDefaults(suiteName: UserDefaults.globalDomain)`
    /// is nil, so this was always false, the button never turned into "Give it back to Finder"
    /// and a click seemed to do nothing.)
    static var isDefault: Bool {
        UserDefaults.standard.persistentDomain(forName: UserDefaults.globalDomain)?["NSFileViewer"] as? String == id
    }

    /// Whether the folders other apps open come here too. macOS can refuse to hand folders over
    /// (macOS 27.3 refuses any new default app for folders, Finder included): then only
    /// "Show in Finder" comes here, and the card must not say more.
    static var opensFolders: Bool {
        NSWorkspace.shared.urlForApplication(toOpen: .folder).flatMap { Bundle(url: $0)?.bundleIdentifier } == id
    }

    private static func defaults(_ args: [String]) {
        let p = Process()
        p.executableURL = URL(fileURLWithPath: "/usr/bin/defaults")
        p.arguments = args
        p.standardOutput = FileHandle.nullDevice
        p.standardError = FileHandle.nullDevice
        try? p.run()
        p.waitUntilExit()
    }

    static func claim() {
        defaults(["write", "-g", "NSFileViewer", "-string", id])
        // the file manager is always there: it starts at login and stays when its windows close
        AppSettings.keepRunning = true
        if SMAppService.mainApp.status != .enabled { try? SMAppService.mainApp.register() }
        if UserDefaults.standard.object(forKey: "openMountedDisks") == nil { AppSettings.openMountedDisks = true }
        NSWorkspace.shared.setDefaultApplication(at: Bundle.main.bundleURL, toOpen: .folder) { error in
            if let error { Log.write("default folder app: \(error.localizedDescription)") }
            DispatchQueue.main.async { MainActor.assumeIsolated { changed() } }
        }
    }

    static func giveBack() {
        defaults(["delete", "-g", "NSFileViewer"])
        if let finder = NSWorkspace.shared.urlForApplication(withBundleIdentifier: "com.apple.finder") {
            NSWorkspace.shared.setDefaultApplication(at: finder, toOpen: .folder) { error in
                if let error { Log.write("default folder app back to Finder: \(error.localizedDescription)") }
                DispatchQueue.main.async { MainActor.assumeIsolated { changed() } }
            }
        } else {
            changed()
        }
    }

    private static func changed() {
        NotificationCenter.default.post(name: .rfSettingsChanged, object: nil, userInfo: ["key": "defaultFileManager"])
    }

    /// "Reveal" from other apps (the Apple event Finder gets for "Show in Finder"): the items'
    /// folder opens with them selected.
    static func listenForReveal() {
        NSAppleEventManager.shared().setEventHandler(
            RevealHandler.shared, andSelector: #selector(RevealHandler.reveal(_:reply:)),
            forEventClass: AEEventClass(kAEMiscStandards), andEventID: AEEventID(kAEMakeObjectsVisible))
    }
}

@MainActor
final class RevealHandler: NSObject {
    static let shared = RevealHandler()

    @objc func reveal(_ event: NSAppleEventDescriptor, reply: NSAppleEventDescriptor) {
        guard let list = event.paramDescriptor(forKeyword: keyDirectObject) else { return }
        var urls: [URL] = []
        let count = list.numberOfItems
        if count == 0 {
            if let u = list.fileURLValue { urls.append(u) }
        } else {
            for i in 1...count { if let u = list.atIndex(i)?.fileURLValue { urls.append(u) } }
        }
        guard !urls.isEmpty else { return }
        NSApp.activate()
        AppDelegate.shared.application(NSApp, open: urls)
    }
}
