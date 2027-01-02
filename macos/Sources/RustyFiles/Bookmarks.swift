import AppKit
import UniformTypeIdentifiers

extension Notification.Name {
    static let rfBookmarksChanged = Notification.Name("rustyfiles.bookmarksChanged")
}

/// A bookmarks bar as browsers have one, under the address bar (Windows' bookmarks.rs, issue
/// 694): a bookmark is a folder or file of this Mac, or a web address; bookmarks can be grouped
/// in folders, which open as menus. Kept in Application Support/rustyfiles/bookmarks.json (the
/// Windows app's format), imported from and exported to the bookmark file browsers write.
enum Bookmark: Codable, Equatable {
    case link(name: String, target: String, icon: String? = nil)
    case folder(name: String, children: [Bookmark], icon: String? = nil)

    /// Curated icon choices shown in the bookmark's "Change icon" menu (issue 4065).
    static let iconChoices: [(name: String, title: String)] = [
        ("folder", String(localized: "Folder")),
        ("folder-open", String(localized: "Open folder")),
        ("star", String(localized: "Star")),
        ("bookmark", String(localized: "Bookmark")),
        ("house", String(localized: "Home")),
        ("download", String(localized: "Downloads")),
        ("file-text", String(localized: "Document")),
        ("image", String(localized: "Image")),
        ("music", String(localized: "Music")),
        ("video", String(localized: "Video")),
        ("code", String(localized: "Code")),
        ("square-terminal", String(localized: "Terminal")),
        ("globe", String(localized: "Web")),
        ("cloud", String(localized: "Cloud")),
        ("hard-drive", String(localized: "Drive")),
        ("archive", String(localized: "Archive")),
        ("tag", String(localized: "Tag")),
        ("zap", String(localized: "Lightning")),
        ("coffee", String(localized: "Coffee")),
        ("sparkles", String(localized: "Sparkles")),
    ]

    var name: String {
        switch self {
        case .link(let n, _, _), .folder(let n, _, _): n
        }
    }

    var customIcon: String? {
        switch self {
        case .link(_, _, let i), .folder(_, _, let i):
            guard let i, !i.isEmpty else { return nil }
            return i
        }
    }

    func renamed(_ name: String) -> Bookmark {
        switch self {
        case .link(_, let t, let i): .link(name: name, target: t, icon: i)
        case .folder(_, let c, let i): .folder(name: name, children: c, icon: i)
        }
    }

    func withIcon(_ icon: String?) -> Bookmark {
        let normalized = icon.flatMap { $0.isEmpty ? nil : $0 }
        switch self {
        case .link(let n, let t, _): return .link(name: n, target: t, icon: normalized)
        case .folder(let n, let c, _): return .folder(name: n, children: c, icon: normalized)
        }
    }

    static func forPath(_ url: URL) -> Bookmark {
        .link(name: url.lastPathComponent.isEmpty ? url.path : url.lastPathComponent, target: url.path)
    }

    /// Where a link leads: a path of this Mac, or nil for a web address.
    static func localPath(_ target: String) -> URL? {
        let t = target.trimmingCharacters(in: .whitespaces)
        return t.hasPrefix("/") || t.hasPrefix("~") ? URL(fileURLWithPath: (t as NSString).expandingTildeInPath) : nil
    }

    // the Windows app's JSON: {"kind":"link","name":…,"target":…} / {"kind":"folder","name":…,"children":[…]}
    private enum Keys: String, CodingKey { case kind, name, target, children, icon }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: Keys.self)
        let name = try c.decode(String.self, forKey: .name)
        // omit empty values so existing bookmarks.json files without "icon" decode cleanly (issue 4065)
        let icon = try c.decodeIfPresent(String.self, forKey: .icon).flatMap { $0.isEmpty ? nil : $0 }
        if try c.decode(String.self, forKey: .kind) == "folder" {
            self = .folder(name: name, children: try c.decodeIfPresent([Bookmark].self, forKey: .children) ?? [], icon: icon)
        } else {
            self = .link(name: name, target: try c.decode(String.self, forKey: .target), icon: icon)
        }
    }

    func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: Keys.self)
        switch self {
        case .link(let n, let t, let icon):
            try c.encode("link", forKey: .kind)
            try c.encode(n, forKey: .name)
            try c.encode(t, forKey: .target)
            if let icon, !icon.isEmpty { try c.encode(icon, forKey: .icon) }
        case .folder(let n, let ch, let icon):
            try c.encode("folder", forKey: .kind)
            try c.encode(n, forKey: .name)
            try c.encode(ch, forKey: .children)
            if let icon, !icon.isEmpty { try c.encode(icon, forKey: .icon) }
        }
    }
}

@MainActor
enum Bookmarks {
    private static var file: URL {
        let dir = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0].appendingPathComponent("rustyfiles", isDirectory: true)
        try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        return dir.appendingPathComponent("bookmarks.json")
    }

    private static var loaded: [Bookmark]?

    static var items: [Bookmark] {
        if let loaded { return loaded }
        var read: [Bookmark] = []
        if let data = try? Data(contentsOf: file) {
            if let list = try? JSONDecoder().decode([Bookmark].self, from: data) {
                read = list
            } else {
                // a damaged or newer file is kept aside, not overwritten by the next change
                let aside = file.appendingPathExtension("bak")
                if !FileManager.default.fileExists(atPath: aside.path) {
                    try? FileManager.default.moveItem(at: file, to: aside)
                }
            }
        }
        loaded = read
        return read
    }

    static func update(_ change: (inout [Bookmark]) -> Void) {
        var list = items
        change(&list)
        loaded = list
        let enc = JSONEncoder()
        enc.outputFormatting = .prettyPrinted
        do {
            try enc.encode(list).write(to: file, options: .atomic)
        } catch { NSAlert(error: error).runModal() }
        NotificationCenter.default.post(name: .rfBookmarksChanged, object: nil)
    }

    static func add(_ urls: [URL]) {
        update { list in
            var have: Set<String> = Set(list.compactMap { b -> String? in if case .link(_, let t, _) = b { return t }; return nil })
            for u in urls where have.insert(u.path).inserted {
                list.append(.forPath(u))
            }
        }
    }

    static func contains(_ url: URL) -> Bool {
        items.contains { if case .link(_, let t, _) = $0 { return t == url.path } else { return false } }
    }

    // MARK: the Netscape bookmark file ("bookmarks.html")

    private static func unescape(_ s: String) -> String {
        let t = s.trimmingCharacters(in: .whitespacesAndNewlines)
        guard t.contains("&") else { return t }
        var out = ""
        var rest = Substring(t)
        while let amp = rest.firstIndex(of: "&") {
            out += rest[..<amp]
            let tail = rest[amp...]
            if tail.hasPrefix("&lt;") { out += "<"; rest = tail.dropFirst(4) }
            else if tail.hasPrefix("&gt;") { out += ">"; rest = tail.dropFirst(4) }
            else if tail.hasPrefix("&quot;") { out += "\""; rest = tail.dropFirst(6) }
            else if tail.hasPrefix("&#39;") { out += "'"; rest = tail.dropFirst(5) }
            else if tail.hasPrefix("&amp;") { out += "&"; rest = tail.dropFirst(5) }
            else { out += "&"; rest = tail.dropFirst() }
        }
        out += rest
        return out
    }

    private static func escape(_ s: String) -> String {
        var out = ""
        out.reserveCapacity(s.count)
        for c in s {
            switch c {
            case "&": out += "&amp;"
            case "<": out += "&lt;"
            case ">": out += "&gt;"
            case "\"": out += "&quot;"
            default: out.append(c)
            }
        }
        return out
    }

    private static func attr(_ tag: String, _ name: String) -> String? {
        guard let r = tag.range(of: name + "=\"", options: .caseInsensitive) else { return nil }
        let rest = tag[r.upperBound...]
        guard let end = rest.firstIndex(of: "\"") else { return nil }
        return String(rest[..<end])
    }

    /// A file's address as a link's target: `file:///Users/a/My%20Folder` is that path; a
    /// Windows path (`file:///D:/…`) stays an address, since it means nothing here.
    private static func target(of href: String) -> String {
        if let u = URL(string: href), u.isFileURL, !u.path.isEmpty, !(u.path.dropFirst().first?.isLetter == true && u.path.dropFirst(2).first == ":") {
            return u.path
        }
        return href
    }

    private static func href(of target: String) -> String {
        Bookmark.localPath(target).map { $0.absoluteString } ?? target
    }

    /// The bookmarks of a bookmark file: the folder it marks as the toolbar's first, as browsers
    /// read it, then whatever else it has, its folders as folders.
    static func parse(_ text: String) -> [Bookmark] {
        let s = Array(text.unicodeScalars)
        // (tags and attributes are ASCII: only those letters are lowered, so both have one length)
        let lower = s.map { $0.value >= 65 && $0.value <= 90 ? Unicode.Scalar($0.value + 32)! : $0 }
        func find(_ needle: String, from: Int) -> Int? {
            let n = Array(needle.unicodeScalars)
            guard !n.isEmpty, from <= lower.count - n.count else { return nil }
            var i = from
            while i <= lower.count - n.count {
                if lower[i] == n[0] && lower[i..<(i + n.count)].elementsEqual(n) { return i }
                i += 1
            }
            return nil
        }
        func str(_ a: [Unicode.Scalar], _ r: Range<Int>) -> String { String(String.UnicodeScalarView(a[r])) }
        var stack: [(name: String, children: [Bookmark], toolbar: Bool)] = [("", [], false)]
        var header: (String, Bool)?
        var toolbar: [Bookmark]?
        var i = 0
        func close() {
            let top = stack.removeLast()
            if top.toolbar && toolbar == nil {
                toolbar = top.children
            } else if top.name.isEmpty {
                stack[stack.count - 1].children += top.children
            } else {
                stack[stack.count - 1].children.append(.folder(name: top.name, children: top.children))
            }
        }
        while let start = find("<", from: i) {
            guard let end = find(">", from: start) else { break }
            let tag = str(lower, (start + 1)..<end)
            let raw = str(s, (start + 1)..<end)
            i = end + 1
            if tag.hasPrefix("h3") {
                let c = find("</h3>", from: i) ?? i
                header = (unescape(str(s, i..<c)), tag.contains("personal_toolbar_folder=\"true\""))
                i = c
            } else if tag == "a" || tag.hasPrefix("a ") {
                let c = find("</a>", from: i) ?? i
                let name = unescape(str(s, i..<c))
                if let h = attr(raw, "href") {
                    let t = target(of: unescape(h))
                    stack[stack.count - 1].children.append(.link(name: name.isEmpty ? t : name, target: t))
                }
                i = c
            } else if tag.hasPrefix("dl") {
                let (name, isToolbar) = header ?? ("", false)
                header = nil
                stack.append((name, [], isToolbar))
            } else if tag.hasPrefix("/dl"), stack.count > 1 {
                close()
            }
        }
        while stack.count > 1 { close() }
        return (toolbar ?? []) + stack[0].children
    }

    /// The bar as a bookmark file, its bookmarks in the toolbar's folder (browsers read it back as their bar).
    static func toHTML(_ items: [Bookmark]) -> String {
        func write(_ out: inout String, _ items: [Bookmark], _ depth: Int) {
            let pad = String(repeating: "    ", count: depth)
            for b in items {
                switch b {
                case .link(let n, let t, _):
                    out += "\(pad)<DT><A HREF=\"\(escape(href(of: t)))\">\(escape(n))</A>\n"
                case .folder(let n, let c, _):
                    out += "\(pad)<DT><H3>\(escape(n))</H3>\n\(pad)<DL><p>\n"
                    write(&out, c, depth + 1)
                    out += "\(pad)</DL><p>\n"
                }
            }
        }
        let now = Int(Date().timeIntervalSince1970)
        var out = "<!DOCTYPE NETSCAPE-Bookmark-file-1>\n<!-- This is an automatically generated file.\n     It will be read and overwritten.\n     DO NOT EDIT! -->\n<META HTTP-EQUIV=\"Content-Type\" CONTENT=\"text/html; charset=UTF-8\">\n<TITLE>Bookmarks</TITLE>\n<H1>Bookmarks</H1>\n<DL><p>\n"
        out += "    <DT><H3 ADD_DATE=\"\(now)\" LAST_MODIFIED=\"\(now)\" PERSONAL_TOOLBAR_FOLDER=\"true\">Bookmarks</H3>\n    <DL><p>\n"
        write(&out, items, 2)
        out += "    </DL><p>\n</DL><p>\n"
        return out
    }

    static func importFile(from window: NSWindow?) {
        let panel = NSOpenPanel()
        panel.allowedContentTypes = [.html]
        panel.message = String(localized: "Choose a bookmark file exported from a browser.")
        guard panel.runModal() == .OK, let u = panel.url else { return }
        let text: String
        do { text = try String(contentsOf: u, encoding: .utf8) } catch { NSAlert(error: error).runModal(); return }
        let read = parse(text)
        guard !read.isEmpty else {
            NSSound.beep()
            return
        }
        update { $0 += read }
    }

    static func exportFile(from window: NSWindow?) {
        let panel = NSSavePanel()
        panel.allowedContentTypes = [.html]
        panel.nameFieldStringValue = "bookmarks.html"
        guard panel.runModal() == .OK, let u = panel.url else { return }
        do { try toHTML(items).write(to: u, atomically: true, encoding: .utf8) } catch { NSAlert(error: error).runModal() }
    }
}
