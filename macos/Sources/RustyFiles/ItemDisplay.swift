import AppKit
import UniformTypeIdentifiers

/// What a row shows besides its name. Icons are the system's own (as the Windows app shows the
/// shell's icons); types, sizes and dates are worded as in the Windows app, sizes and dates by
/// rf-core itself. Nothing here touches the disk except a package's icon and a folder's own icon
/// (a look at its attributes), both cached per path.
@MainActor
final class ItemDisplay {
    private var iconByExt: [String: NSImage] = [:]
    /// Per path, so it is bounded: a window browsing many apps and bundles kept every icon it
    /// had ever drawn (issue 1791).
    private let packageIcons: NSCache<NSString, NSImage> = {
        let c = NSCache<NSString, NSImage>()
        c.countLimit = 500
        return c
    }()
    private lazy var folderIcon = NSWorkspace.shared.icon(for: .folder)
    /// Folders given an icon of their own in Finder, by path and change time: the icon, or NSNull
    /// for a plain folder (issue 2343).
    private let ownFolderIcons: NSCache<NSString, AnyObject> = {
        let c = NSCache<NSString, AnyObject>()
        c.countLimit = 5000
        return c
    }()
    /// Badged symlink icons, bounded so browsing folders with many symlinks stays capped (issue 5449).
    private let linkIcons: NSCache<NSString, NSImage> = {
        let c = NSCache<NSString, NSImage>()
        c.countLimit = 500
        return c
    }()
    /// Whether a folder's items lie on a local disk: on a network share every folder's attributes
    /// would be a round trip, so there folders keep the plain icon.
    private var localParents: [String: Bool] = [:]

    /// Extension from the name (the core leaves it empty for folders, but a package's matters).
    private func ext(_ item: FileItem) -> String {
        item.isDir ? (item.name as NSString).pathExtension.lowercased() : item.ext
    }

    /// A folder that macOS treats as one file (an app, a bundle, a Photos library).
    /// The name as shown: without the extension when Files › Show file extensions is off
    /// (folders keep theirs).
    func name(_ item: FileItem) -> String {
        guard !AppSettings.showExtensions, !item.isDir || isPackage(item) else { return item.name }
        return name(original: item.name)
    }

    func name(original: String) -> String {
        guard !AppSettings.showExtensions else { return original }
        let stem = (original as NSString).deletingPathExtension
        return stem.isEmpty ? original : stem
    }

    private static var systemPackageByExtension: [String: Bool] = [:]

    static func isPackageDirectory(named name: String) -> Bool {
        isPackageDirectory(named: name, extraExtensions: AppSettings.packageExtensionSet)
    }

    static func isPackageDirectory(named name: String, extraExtensions: Set<String>) -> Bool {
        let ext = (name as NSString).pathExtension.lowercased()
        guard !ext.isEmpty else { return false }
        if extraExtensions.contains(ext) { return true }
        if let cached = systemPackageByExtension[ext] { return cached }
        let type = UTType(filenameExtension: ext)
        let isPackage = type.map { $0.conforms(to: .package) || $0.conforms(to: .application) || $0.conforms(to: .bundle) } ?? false
        systemPackageByExtension[ext] = isPackage
        return isPackage
    }

    func isPackage(_ item: FileItem) -> Bool {
        item.isDir && Self.isPackageDirectory(named: item.name)
    }

    func icon(_ item: FileItem, path: String) -> NSImage {
        let base: NSImage
        let cacheKey: String
        if isPackage(item) {
            if let cached = packageIcons.object(forKey: path as NSString) {
                base = cached
            } else {
                let image = NSWorkspace.shared.icon(forFile: path)
                packageIcons.setObject(image, forKey: path as NSString)
                base = image
            }
            cacheKey = "pkg\u{0}\(path)"
        } else if item.isDir {
            if let own = ownFolderIcon(item, path: path) {
                base = own
                cacheKey = "dir\u{0}\(path)\u{0}\(item.modifiedMs)"
            } else {
                base = folderIcon
                cacheKey = "dir"
            }
        } else {
            if let cached = iconByExt[item.ext] {
                base = cached
            } else {
                let type = item.ext.isEmpty ? UTType.data : (UTType(filenameExtension: item.ext) ?? .data)
                let image = NSWorkspace.shared.icon(for: type)
                iconByExt[item.ext] = image
                base = image
            }
            cacheKey = "ext\u{0}\(item.ext)"
        }
        guard item.link else { return base }
        if let hit = linkIcons.object(forKey: cacheKey as NSString) { return hit }
        let badged = withLinkBadge(base)
        linkIcons.setObject(badged, forKey: cacheKey as NSString)
        return badged
    }

    /// Returns a copy of `base` with a Finder-style curved arrow badge in the bottom-left corner
    /// for symbolic links, never mutating the source image (issue 5449). Vector paths keep the
    /// badge sharp when scaled on Retina displays.
    func withLinkBadge(_ base: NSImage) -> NSImage {
        let size = base.size
        guard size.width > 0, size.height > 0 else { return base }
        return NSImage(size: size, flipped: false) { rect in
            base.draw(in: rect, from: .zero, operation: .sourceOver, fraction: 1, respectFlipped: true, hints: nil)
            let side = min(rect.width, rect.height)
            guard side >= 8 else { return true }
            let ratio = min(0.38, max(0.30, 0.38 - (side - 32) * 0.00125))
            let badgeSize = side * ratio
            let inset = max(0.5, badgeSize * 0.10)
            let badgeRect = NSRect(x: rect.minX + inset, y: rect.minY + inset, width: badgeSize, height: badgeSize)
            let radius = badgeSize * 0.22
            let border = min(1.0, max(0.5, badgeSize * 0.04))

            let bg = NSBezierPath(roundedRect: badgeRect, xRadius: radius, yRadius: radius)
            NSColor.white.withAlphaComponent(0.96).setFill()
            bg.fill()
            let strokeRect = badgeRect.insetBy(dx: border / 2, dy: border / 2)
            let strokePath = NSBezierPath(roundedRect: strokeRect, xRadius: max(0, radius - border / 2), yRadius: max(0, radius - border / 2))
            strokePath.lineWidth = border
            NSColor(white: 0, alpha: 0.28).setStroke()
            strokePath.stroke()

            func pt(_ nx: CGFloat, _ ny: CGFloat) -> NSPoint {
                NSPoint(x: badgeRect.minX + nx * badgeRect.width, y: badgeRect.minY + ny * badgeRect.height)
            }
            let arrow = NSBezierPath()
            arrow.move(to: pt(0.20, 0.20))
            arrow.curve(to: pt(0.54, 0.64), controlPoint1: pt(0.20, 0.50), controlPoint2: pt(0.34, 0.64))
            arrow.line(to: pt(0.54, 0.80))
            arrow.line(to: pt(0.83, 0.52))
            arrow.line(to: pt(0.54, 0.24))
            arrow.line(to: pt(0.54, 0.40))
            arrow.curve(to: pt(0.20, 0.20), controlPoint1: pt(0.38, 0.40), controlPoint2: pt(0.27, 0.34))
            arrow.close()
            NSColor(white: 0.12, alpha: 1).setFill()
            arrow.fill()
            return true
        }
    }

    /// A folder's own icon, as Finder shows it (issue 2343), or nil for a plain folder. Windows'
    /// list shows a folder's desktop.ini icon the same way.
    private func ownFolderIcon(_ item: FileItem, path: String) -> NSImage? {
        guard !path.isEmpty else { return nil }
        let key = "\(path)\u{0}\(item.modifiedMs)" as NSString
        if let hit = ownFolderIcons.object(forKey: key) { return hit as? NSImage }
        let parent = (path as NSString).deletingLastPathComponent
        let local = localParents[parent] ?? {
            let l = (try? URL(fileURLWithPath: parent).resourceValues(forKeys: [.volumeIsLocalKey]).volumeIsLocal) != false
            localParents[parent] = l
            return l
        }()
        let icon = local && Self.hasOwnIcon(path) ? NSWorkspace.shared.icon(forFile: path) : nil
        ownFolderIcons.setObject(icon ?? NSNull(), forKey: key)
        return icon
    }

    /// Standard macOS folders that carry system icons (Desktop, Downloads, Movies, etc.) without
    /// setting custom-icon extended attributes (issues 2343, 7164).
    nonisolated private static let standardFolderPaths: Set<String> = {
        let home = NSHomeDirectory()
        let homeSubs = ["Desktop", "Documents", "Downloads", "Pictures", "Music", "Movies", "Public", "Library", "Applications", "Developer", "Sites"]
        return Set([home, "/Applications", "/Applications/Utilities", "/Library", "/System", "/System/Library", "/Users"] + homeSubs.map { "\(home)/\($0)" })
    }()

    /// Finder marks a folder with an icon of its own in its attributes: the custom-icon flag of
    /// its FinderInfo (Get Info, a picture pasted on the icon), or an icon attribute of its own
    /// (Customize Folder: a colour, a symbol or an emoji). Standard macOS Home/system folders also
    /// carry their own system icons without xattrs.
    nonisolated static func hasOwnIcon(_ path: String) -> Bool {
        if standardFolderPaths.contains(path) { return true }
        var info = [UInt8](repeating: 0, count: 32)
        // finderFlags is big-endian at bytes 8-9; kHasCustomIcon is 0x0400
        if getxattr(path, "com.apple.FinderInfo", &info, 32, 0, XATTR_NOFOLLOW) == 32, info[8] & 0x04 != 0 { return true }
        let size = listxattr(path, nil, 0, XATTR_NOFOLLOW)
        guard size > 0 else { return false }
        var names = [CChar](repeating: 0, count: size)
        guard listxattr(path, &names, size, XATTR_NOFOLLOW) == size else { return false }
        return names.split(separator: 0).contains { String(decoding: $0.map { UInt8(bitPattern: $0) }, as: UTF8.self).hasPrefix("com.apple.icon.folder") }
    }

    /// The Type column, worded as on Windows (icons.rs `type_label_of`): "File folder",
    /// "PDF Document", "XLSX File". An app is "Application".
    private var kindByKey: [String: String] = [:]

    func kind(_ item: FileItem) -> String {
        let package = isPackage(item)
        let key = item.isDir ? "dir:\(package):\(ext(item))" : "file:\(item.ext)"
        if let hit = kindByKey[key] { return hit }
        let made: String
        if package {
            made = ext(item) == "app" ? String(localized: "Application") : String(localized: "\(ext(item).uppercased()) File")
        } else if item.isDir {
            made = String(localized: "File folder")
        } else {
            switch item.ext {
            case "": made = String(localized: "File")
            case "txt": made = String(localized: "Text Document")
            case "pdf": made = String(localized: "PDF Document")
            case "zip": made = String(localized: "Compressed (zipped) Folder")
            default: made = String(localized: "\(item.ext.uppercased()) File")
            }
        }
        if kindByKey.count >= 512 { kindByKey.removeAll() }
        kindByKey[key] = made
        return made
    }

    /// Files show their size; folders leave the cell empty (Windows offers "Calculate size" there).
    func size(_ item: FileItem) -> String {
        item.isDir || item.unread ? "" : formatSize(bytes: item.size)
    }

    /// Recent times as rf-core words them ("5 min ago", "3 d ago"); older ones in the system's
    /// own short date and time, as the Windows app uses Windows' regional format.
    func date(_ ms: Int64) -> String { Self.date(ms, style: AppSettings.dateStyle) }

    /// `ms` as `style` writes it.
    static func date(_ ms: Int64, style: AppSettings.DateStyle) -> String {
        guard ms > 0 else { return "" }
        let date = Date(timeIntervalSince1970: Double(ms) / 1000)
        switch style {
        case .universal: return Self.universal.string(from: date)
        case .system: return Self.shortDate.string(from: date)
        case .app:
            let age = Date().timeIntervalSince(date)
            if age >= 0 && age < 7 * 86_400 { return formatDate(ms: ms) }
            return Self.shortDate.string(from: date)
        }
    }

    /// What `style` makes of a time five minutes ago and one a month ago, for Settings.
    static func example(_ style: AppSettings.DateStyle) -> String {
        let now = Date().timeIntervalSince1970
        let recent = Int64((now - 5 * 60) * 1000), old = Int64((now - 30 * 86_400) * 1000)
        let a = date(recent, style: style), b = date(old, style: style)
        return "\(a) · \(b)"
    }

    private static let universal: DateFormatter = {
        let f = DateFormatter()
        f.locale = Locale(identifier: "en_US_POSIX")
        f.dateFormat = "yyyy-MM-dd HH:mm"
        return f
    }()

    private static let shortDate: DateFormatter = {
        let f = DateFormatter()
        f.dateStyle = .short
        f.timeStyle = .short
        return f
    }()
}
