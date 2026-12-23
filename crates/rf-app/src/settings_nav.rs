//! Where a setting lives in Settings: twelve categories in the list on the left, each with its sub-pages (Windows 11's Settings: a
//! category is a list of cards, a card opens a sub-page, a path on top). Pure data and the rules on it; `settings_view` draws it.
//!
//! WHY (2026-12-07): seventeen flat pages of about 290 settings, five of them very long. People looked for a setting where it was
//! not: Create shortcut under the context menu while its switch "every command" was under General (Discord, Dugl: "There're so many
//! settings I sometimes get lost"), "Side islands as tall as the Dock" switched on to make the dock bigger on 4K, where "Dock size"
//! was meant (Discord, tokume_). Design: notes/design/2026-12-07-ayarlar-alt-sayfalar.md.
//!
//! The names are the Turkish source texts, translated where they are drawn (`crate::i18n::t`), as the old page list was.

use rf_ui::IconName as L;

use crate::settings_view::Page;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Cat {
    General,
    Appearance,
    Tabs,
    Files,
    ContextMenu,
    Input,
    Search,
    Shell,
    Look,
    Addons,
    Advanced,
    About,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Sub {
    GeneralLanguage,
    GeneralStartup,
    GeneralOps,
    GeneralBackup,
    GeneralSeasonal,
    AppearanceTheme,
    AppearanceWindow,
    AppearanceBars,
    AppearanceSidebar,
    AppearanceHome,
    Tabs,
    TwinPane,
    FilesView,
    FilesLayout,
    FilesBehaviour,
    FilesDelete,
    FilesCopy,
    FilesArchives,
    FilesSizes,
    FilesPreview,
    Tags,
    Aliases,
    FileTypes,
    ContextMenu,
    Shortcuts,
    Scrolling,
    HyperMouse,
    HyperSearch,
    FileSearch,
    DockGeneral,
    DockLeft,
    DockMiddle,
    DockRight,
    Desktop,
    Integration,
    LookWindow,
    LookContent,
    LookTypes,
    Addons,
    Ferry,
    Organizer,
    Performance,
    Admin,
    Developer,
    Diagnostics,
    Speed,
    About,
}

/// The categories, in the order of the list: icon and name.
pub const CATS: [(Cat, L, &str); 12] = [
    (Cat::General, L::Settings, "Genel"),
    (Cat::Appearance, L::Palette, "Görünüm"),
    (Cat::Tabs, L::PanelTop, "Sekmeler"),
    (Cat::Files, L::Folder, "Dosyalar"),
    (Cat::ContextMenu, L::Menu, "Sağ tık menüsü"),
    (Cat::Input, L::Keyboard, "Klavye ve fare"),
    (Cat::Search, L::Search, "Arama"),
    (Cat::Shell, L::PanelBottom, "Dock ve kabuk"),
    (Cat::Look, L::Eye, "DirectLook"),
    (Cat::Addons, L::Package, "Eklentiler"),
    (Cat::Advanced, L::Wrench, "Gelişmiş"),
    (Cat::About, L::Info, "Hakkında"),
];

/// A sub-page: its card in the category (icon, name, one line on what is in it). `ready`: it has its settings already (the pages
/// are split one by one; a sub-page that is not ready yet is not listed).
#[derive(Debug)]
pub struct SubInfo {
    pub sub: Sub,
    pub cat: Cat,
    pub icon: L,
    pub name: &'static str,
    pub blurb: &'static str,
    pub ready: bool,
}

impl SubInfo {
    /// The page's name as shown: the Dock's island pages are "top" and "bottom" with the Dock on the right edge of the screen
    /// (discussion 1594: "Dock: left island" named the island at the top). Turkish source text, translated where it is drawn.
    pub fn shown_name(&self) -> &'static str {
        match (self.sub, crate::settings::dock_on_right()) {
            (Sub::DockLeft, true) => "Dock: üst ada",
            (Sub::DockRight, true) => "Dock: alt ada",
            _ => self.name,
        }
    }
}

const fn s(sub: Sub, cat: Cat, icon: L, name: &'static str, blurb: &'static str, ready: bool) -> SubInfo {
    SubInfo { sub, cat, icon, name, blurb, ready }
}

/// Every sub-page, in the order of its category's cards.
pub static SUBS: [SubInfo; 47] = [
    s(Sub::GeneralLanguage, Cat::General, L::Languages, "Dil ve bölge", "Arayüzün dili, tarih ve boyut biçimi", true),
    s(Sub::GeneralStartup, Cat::General, L::Power, "Başlangıç", "Açılışta ne açılır, Windows ile başlatma, arka planda çalışma", true),
    s(Sub::GeneralOps, Cat::General, L::ListChecks, "İşlemler ve bildirimler", "Kopyalama ilerlemesi, bitince bildirim ve ses", true),
    s(Sub::GeneralBackup, Cat::General, L::Archive, "Ayarları yedekle", "Ayarları dışa ve içe aktarma, ayar dosyası", true),
    s(Sub::GeneralSeasonal, Cat::General, L::Snowflake, "Sezonsal", "Yılbaşı gibi dönemlerin süsleri", true),
    s(Sub::AppearanceTheme, Cat::Appearance, L::Palette, "Tema ve renkler", "Açık ve koyu tema, arka plan, simge teması, yazı tipi", true),
    s(Sub::AppearanceWindow, Cat::Appearance, L::AppWindow, "Pencere", "Animasyonlar, menüler, Dosya Gezgini görünümü, durum çubuğu", true),
    s(Sub::AppearanceBars, Cat::Appearance, L::PanelTop, "Araç ve adres çubuğu", "Araç çubuğunun düğmeleri ve sırası, adres çubuğu", true),
    s(Sub::AppearanceSidebar, Cat::Appearance, L::PanelLeft, "Kenar çubuğu", "Bölümler, sürücüler, klasör ağacı, satır yoğunluğu", true),
    s(Sub::AppearanceHome, Cat::Appearance, L::House, "Ana Sayfa", "Ana Sayfa'nın bölümleri", true),
    s(Sub::Tabs, Cat::Tabs, L::PanelTop, "Sekmeler", "Yeni sekme, son sekme kapanınca, sekme görünümü", true),
    s(Sub::TwinPane, Cat::Tabs, L::Columns2, "Çift bölme", "İki bölme, yönü ve kapanınca ne olacağı", true),
    s(Sub::FilesView, Cat::Files, L::Folder, "Görüntüleme", "Gizli öğeler, uzantılar, küçük resimler", true),
    s(Sub::FilesLayout, Cat::Files, L::LayoutGrid, "Düzen ve sıralama", "Varsayılan düzen, sıralama, gruplama, sütunlar", true),
    s(Sub::FilesBehaviour, Cat::Files, L::MousePointerClick, "Davranış", "Tek tıklama, klasörde yazmak, seçim", true),
    s(Sub::FilesDelete, Cat::Files, L::Trash, "Silme ve adlandırma", "Silme onayı, Geri Dönüşüm Kutusu, yeniden adlandırma", true),
    s(Sub::FilesCopy, Cat::Files, L::Copy, "Kopyalama ve taşıma", "Sürükle-bırak, kopyalama hızı ve doğrulama", true),
    s(Sub::FilesArchives, Cat::Files, L::FileArchive, "Arşivler", "Arşivleri açma, sıkıştırma ve çıkarma", true),
    s(Sub::FilesSizes, Cat::Files, L::HardDrive, "Klasör boyutları", "Klasörlerin toplam boyutu, ağ sürücüleri, Everything", true),
    s(Sub::FilesPreview, Cat::Files, L::PanelRight, "Önizleme paneli", "Yeri ve gösterdiği bilgiler", true),
    s(Sub::Tags, Cat::Files, L::Tag, "Etiketler", "Etiketlerin adları ve renkleri", true),
    s(Sub::Aliases, Cat::Files, L::Bookmark, "Takma adlar", "Klasörlere kısa adlar", true),
    s(Sub::FileTypes, Cat::Files, L::FileType, "Dosya türleri", "Hangi dosyanın hangi programla açılacağı", true),
    s(Sub::ContextMenu, Cat::ContextMenu, L::Menu, "Sağ tık menüsü", "Menüdeki komutlar ve menünün davranışı", true),
    s(Sub::Shortcuts, Cat::Input, L::Keyboard, "Kısayollar", "Klavye kısayolları, komut paleti", true),
    s(Sub::Scrolling, Cat::Input, L::Mouse, "Kaydırma ve fare", "Akıcı kaydırma", true),
    // the pointer's motion blur and shake to find (cursor_blur): named in the family of HyperGlass, HyperTask, HyperSearch, on its
    // own page, as the user and the main session agreed on 2026-12-13
    s(Sub::HyperMouse, Cat::Input, L::MousePointer, "HyperMouse", "İmleç hareket bulanıklığı, sallayınca büyüyen imleç", true),
    s(Sub::HyperSearch, Cat::Search, L::Search, "HyperSearch", "Her yerden arama: kısayolu, web araması, yer imleri", true),
    s(Sub::FileSearch, Cat::Search, L::FileSearch, "Dosya arama ve dizin", "Klasörlerde arama, hızlı arama dizini", true),
    s(Sub::DockGeneral, Cat::Shell, L::PanelBottom, "Dock", "Dock'u açma, boyutu, konumu, gizlenmesi, görünüşü", true),
    s(Sub::DockLeft, Cat::Shell, L::PanelLeft, "Dock: sol ada", "Başlat, arama, hava durumu", true),
    s(Sub::DockMiddle, Cat::Shell, L::LayoutGrid, "Dock: orta ada", "Uygulamalar, önizlemeler, simgeler", true),
    s(Sub::DockRight, Cat::Shell, L::PanelRight, "Dock: sağ ada", "Tepsi, saat, takvim, bildirimler", true),
    s(Sub::Desktop, Cat::Shell, L::Monitor, "Masaüstü", "rustyfiles masaüstü ve simgeleri", true),
    s(Sub::Integration, Cat::Shell, L::AppWindow, "Windows ile bütünleşme", "Varsayılan dosya yöneticisi, Windows kabuğu, Aç / Kaydet", true),
    s(Sub::LookWindow, Cat::Look, L::Eye, "Pencere", "DirectLook'u açma, penceresi ve davranışı", true),
    s(Sub::LookContent, Cat::Look, L::FileText, "İçerik", "Resim zemini, videolar, metin", true),
    s(Sub::LookTypes, Cat::Look, L::FileType, "Önizlenecek dosyalar", "Hangi dosyaların önizleneceği", true),
    s(Sub::Addons, Cat::Addons, L::Package, "Eklenti mağazası", "Eklentileri ve temaları kurma, kaldırma", true),
    s(Sub::Ferry, Cat::Addons, L::Send, "Ferry", "Yakındaki cihazlara dosya gönderme", true),
    s(Sub::Organizer, Cat::Addons, L::WandSparkles, "Dosya düzenleyici", "Klasörleri kurallarla düzenleme", true),
    s(Sub::Performance, Cat::Advanced, L::Gauge, "Performans", "Performans bilgisi", true),
    s(Sub::Admin, Cat::Advanced, L::ShieldCheck, "Yönetici izinleri", "Yönetici izni gereken özellikler", true),
    s(Sub::Developer, Cat::Advanced, L::Code, "Geliştirici", "Düzenleyici, Git durumu", true),
    s(Sub::Diagnostics, Cat::Advanced, L::FileText, "Tanılama", "Günlük dosyası, önbellek, betikler", true),
    s(Sub::Speed, Cat::Advanced, L::Gauge, "Hız testi", "rustyfiles'ın hızını bu bilgisayarda ölçme", true),
    s(Sub::About, Cat::About, L::Info, "Hakkında", "Sürüm, güncellemeler, lisanslar", true),
];

pub fn info(sub: Sub) -> &'static SubInfo {
    SUBS.iter().find(|i| i.sub == sub).expect("every Sub is in SUBS")
}

/// The category a sub-page is in.
pub fn cat_of(sub: Sub) -> Cat {
    info(sub).cat
}

/// Whether a sub-page has something on this system. On Linux the Dock and the rustyfiles desktop do not exist yet (they are
/// Windows' shell), and their pages were empty: they are left out of the list, the search and the links to them.
pub fn on_this_system(sub: Sub) -> bool {
    !(cfg!(target_os = "linux") && matches!(sub, Sub::DockGeneral | Sub::DockLeft | Sub::DockMiddle | Sub::DockRight | Sub::Desktop))
}

/// A category's sub-pages that are ready, in order.
pub fn subs(cat: Cat) -> Vec<&'static SubInfo> {
    SUBS.iter().filter(|i| i.cat == cat && i.ready && on_this_system(i.sub)).collect()
}

/// Where Settings stands: a category, and in it a sub-page or (`None`) the category's list of cards.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Place {
    pub cat: Cat,
    pub sub: Option<Sub>,
}

impl Place {
    pub fn sub(sub: Sub) -> Place {
        Place { cat: cat_of(sub), sub: Some(sub) }
    }
    pub fn cat(cat: Cat) -> Place {
        Place { cat, sub: None }
    }
}

/// One level up (Back in Settings): a sub-page to its category's list of cards; `None` at the top (a category's list, or the
/// one sub-page of a category that has no list).
pub fn up(place: Place) -> Option<Place> {
    place.sub.filter(|_| subs(place.cat).len() > 1).map(|_| Place::cat(place.cat))
}

/// The place the old flat page is drawn on while the pages are split (and what a caller that still names a `Page` opens).
pub fn from_old(page: Page) -> Place {
    Place::sub(match page {
        Page::General => Sub::GeneralLanguage,
        Page::Appearance => Sub::AppearanceTheme,
        Page::Dock => Sub::DockGeneral,
        Page::Desktop => Sub::Desktop,
        Page::Layout => Sub::FilesLayout,
        Page::Files => Sub::FilesView,
        Page::FileTypes => Sub::FileTypes,
        Page::Actions => Sub::Shortcuts,
        Page::Tags => Sub::Tags,
        Page::Look => Sub::LookWindow,
        Page::Ferry => Sub::Ferry,
        Page::Search => Sub::HyperSearch,
        Page::Addons => Sub::Addons,
        Page::Advanced => Sub::Performance,
        Page::Speed => Sub::Speed,
        Page::Organizer => Sub::Organizer,
        Page::About => Sub::About,
    })
}

/// The place `--settings=<name>` opens. The old page names keep opening what they opened (the dock's Settings button, DirectLook's,
/// the tray menu and links people keep); `category/sub` names reach any sub-page (`files/archives`).
pub fn place_from_arg(name: &str) -> Place {
    let name = name.trim().to_ascii_lowercase();
    if let Some((cat, sub)) = name.split_once('/') {
        if let Some(i) = SUBS.iter().find(|i| arg_of(i.sub) == sub && arg_of_cat(i.cat) == cat) {
            return Place::sub(i.sub);
        }
    }
    match name.as_str() {
        "speed" => Place::sub(Sub::Speed),
        "general" => Place::cat(Cat::General),
        "appearance" => Place::cat(Cat::Appearance),
        "dock" => Place::sub(Sub::DockGeneral),
        "filetypes" => Place::sub(Sub::FileTypes),
        "hypersearch" => Place::sub(Sub::HyperSearch),
        "advanced" => Place::cat(Cat::Advanced),
        "addons" => Place::sub(Sub::Addons),
        "about" => Place::sub(Sub::About),
        // (DirectLook's own "Settings": its page, as before the categories)
        "directlook" => Place::sub(Sub::LookWindow),
        // a category's own name: its list of cards; anything else is DirectLook's, what the argument was first made for
        other => CATS.iter().find(|c| arg_of_cat(c.0) == other).map_or(Place::sub(Sub::LookWindow), |c| Place::cat(c.0)),
    }
}

/// A category's name in `--settings=` arguments.
pub fn arg_of_cat(cat: Cat) -> &'static str {
    match cat {
        Cat::General => "general",
        Cat::Appearance => "appearance",
        Cat::Tabs => "tabs",
        Cat::Files => "files",
        Cat::ContextMenu => "contextmenu",
        Cat::Input => "input",
        Cat::Search => "search",
        Cat::Shell => "shell",
        Cat::Look => "directlook",
        Cat::Addons => "addons",
        Cat::Advanced => "advanced",
        Cat::About => "about",
    }
}

/// A sub-page's name in `--settings=` arguments (after its category's and a `/`).
pub fn arg_of(sub: Sub) -> &'static str {
    match sub {
        Sub::GeneralLanguage => "language",
        Sub::GeneralStartup => "startup",
        Sub::GeneralOps => "operations",
        Sub::GeneralBackup => "backup",
        Sub::GeneralSeasonal => "seasonal",
        Sub::AppearanceTheme => "theme",
        Sub::AppearanceWindow => "window",
        Sub::AppearanceBars => "bars",
        Sub::AppearanceSidebar => "sidebar",
        Sub::AppearanceHome => "home",
        Sub::Tabs => "tabs",
        Sub::TwinPane => "twinpane",
        Sub::FilesView => "view",
        Sub::FilesLayout => "layout",
        Sub::FilesBehaviour => "behaviour",
        Sub::FilesDelete => "delete",
        Sub::FilesCopy => "copy",
        Sub::FilesArchives => "archives",
        Sub::FilesSizes => "sizes",
        Sub::FilesPreview => "preview",
        Sub::Tags => "tags",
        Sub::Aliases => "aliases",
        Sub::FileTypes => "filetypes",
        Sub::ContextMenu => "contextmenu",
        Sub::Shortcuts => "shortcuts",
        Sub::Scrolling => "scrolling",
        Sub::HyperMouse => "hypermouse",
        Sub::HyperSearch => "hypersearch",
        Sub::FileSearch => "files",
        Sub::DockGeneral => "dock",
        Sub::DockLeft => "dockleft",
        Sub::DockMiddle => "dockmiddle",
        Sub::DockRight => "dockright",
        Sub::Desktop => "desktop",
        Sub::Integration => "integration",
        Sub::LookWindow => "window",
        Sub::LookContent => "content",
        Sub::LookTypes => "files",
        Sub::Addons => "addons",
        Sub::Ferry => "ferry",
        Sub::Organizer => "organizer",
        Sub::Performance => "performance",
        Sub::Admin => "admin",
        Sub::Developer => "developer",
        Sub::Diagnostics => "diagnostics",
        Sub::Speed => "speed",
        Sub::About => "about",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_sub_page_is_in_exactly_one_category() {
        let mut seen = std::collections::HashSet::new();
        for i in &SUBS {
            assert!(seen.insert(i.sub), "{:?} is listed twice", i.sub);
            assert!(CATS.iter().any(|c| c.0 == i.cat), "{:?}'s category is not in the list", i.sub);
            assert_eq!(cat_of(i.sub), i.cat);
            assert_eq!(place_from_arg(&format!("{}/{}", arg_of_cat(i.cat), arg_of(i.sub))), Place::sub(i.sub), "{:?}", i.sub);
        }
        // every category has at least one sub-page that is ready (else it would be an empty entry in the list)
        for (cat, _, _) in CATS {
            assert!(!subs(cat).is_empty() || matches!(cat, Cat::Tabs | Cat::ContextMenu), "{cat:?} has nothing ready");
        }
    }

    #[test]
    fn the_dock_and_desktop_pages_are_left_out_on_linux_only() {
        let shell: Vec<Sub> = subs(Cat::Shell).iter().map(|i| i.sub).collect();
        for sub in [Sub::DockGeneral, Sub::DockLeft, Sub::DockMiddle, Sub::DockRight, Sub::Desktop] {
            assert_eq!(shell.contains(&sub), !cfg!(target_os = "linux"), "{sub:?}");
        }
        // (the category keeps its integration page: setting the default file manager works on Linux too)
        assert!(shell.contains(&Sub::Integration));
    }

    #[test]
    fn going_up_from_a_sub_page_lands_on_its_category() {
        // a category of several sub-pages: from one of them up to the list of cards, and no further
        assert_eq!(up(Place::sub(Sub::FilesLayout)), Some(Place::cat(Cat::Files)));
        assert_eq!(up(Place::cat(Cat::Files)), None);
        // a category of one sub-page has no list of cards: its sub-page is the top
        assert_eq!(up(Place::sub(Sub::About)), None);
    }

    #[test]
    fn old_settings_arguments_still_open_the_same_place() {
        // the names `--settings=` took before the categories, and the page each opened then
        for (arg, page) in [
            ("speed", Page::Speed),
            ("dock", Page::Dock),
            ("filetypes", Page::FileTypes),
            ("hypersearch", Page::Search),
            ("addons", Page::Addons),
            ("about", Page::About),
            ("look", Page::Look),
            ("", Page::Look),
        ] {
            assert_eq!(place_from_arg(arg), from_old(page), "--settings={arg}");
        }
        // the three that named a whole page of many parts open the category now
        assert_eq!(place_from_arg("general"), Place::cat(Cat::General));
        assert_eq!(place_from_arg("appearance"), Place::cat(Cat::Appearance));
        assert_eq!(place_from_arg("advanced"), Place::cat(Cat::Advanced));
        // a category's own name opens it (its list of cards)
        assert_eq!(place_from_arg("files"), Place::cat(Cat::Files));
        assert_eq!(place_from_arg("shell"), Place::cat(Cat::Shell));
        // DirectLook's own "Settings" (its tray menu) opens its page, as it always did (review)
        assert_eq!(place_from_arg("directlook"), Place::sub(Sub::LookWindow));
        // Edit panel in the control centre opens the page that holds its card (issue 3067)
        assert_eq!(place_from_arg("shell/dockright"), Place::sub(Sub::DockRight));
        // a sub-page of the old page's category holds what the old page had
        for page in [Page::General, Page::Appearance, Page::Advanced] {
            let old = from_old(page);
            assert!(subs(old.cat).iter().any(|i| Some(i.sub) == old.sub));
        }
    }
}
