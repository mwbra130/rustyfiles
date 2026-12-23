//! The paths are also GPUI's keys for cached SVGs. Keep them static across frames.

use gpui::{
    App, Bounds, Element, ElementId, GlobalElementId, Hsla, InspectorElementId, LayoutId,
    Pixels, Radians, SharedString, Style, Styled, Svg, TextStyle, TimedTransformation, Transformation,
    TransformationMatrix, Window, radians, size, svg,
};

use crate::tokens::{icon, motion};

macro_rules! icons {
    ($($name:ident => $stem:literal,)+) => {
        #[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
        pub enum IconName { $($name,)+ }

        pub(super) static ICONS: &[(&str, &[u8])] = &[
            $((concat!("icons/", $stem, ".svg"), include_bytes!(concat!("../assets/icons/", $stem, ".svg"))),)+
        ];

        #[cfg(test)]
        const NAMES: &[IconName] = &[$(IconName::$name,)+];
    };
}

// In path order for binary search. A named icon goes straight to its entry.
icons! {
    ALargeSmall => "a-large-small",
    Activity => "activity",
    AppWindow => "app-window",
    Archive => "archive",
    ArrowDownToLine => "arrow-down-to-line",
    ArrowDownUp => "arrow-down-up",
    ArrowDownWideNarrow => "arrow-down-wide-narrow",
    ArrowDown => "arrow-down",
    ArrowLeftRight => "arrow-left-right",
    ArrowLeft => "arrow-left",
    ArrowRight => "arrow-right",
    ArrowUpDown => "arrow-up-down",
    ArrowUpRight => "arrow-up-right",
    ArrowUpToLine => "arrow-up-to-line",
    ArrowUp => "arrow-up",
    AtSign => "at-sign",
    BadgeCheck => "badge-check",
    BatteryCharging => "battery-charging",
    BatteryFull => "battery-full",
    BatteryLow => "battery-low",
    BatteryMedium => "battery-medium",
    BatteryWarning => "battery-warning",
    Battery => "battery",
    BellOff => "bell-off",
    Bell => "bell",
    BluetoothConnected => "bluetooth-connected",
    BluetoothOff => "bluetooth-off",
    Bluetooth => "bluetooth",
    Bookmark => "bookmark",
    CalendarClock => "calendar-clock",
    CalendarDays => "calendar-days",
    CalendarPlus => "calendar-plus",
    Calendar => "calendar",
    Camera => "camera",
    CaseSensitive => "case-sensitive",
    Cast => "cast",
    ChartPie => "chart-pie",
    Check => "check",
    ChevronDown => "chevron-down",
    ChevronLeft => "chevron-left",
    ChevronRight => "chevron-right",
    ChevronUp => "chevron-up",
    ChevronsDownUp => "chevrons-down-up",
    ChevronsUpDown => "chevrons-up-down",
    ChevronsUp => "chevrons-up",
    CircleAlert => "circle-alert",
    CircleCheck => "circle-check",
    CirclePlus => "circle-plus",
    CircleSlash => "circle-slash",
    CircleX => "circle-x",
    ClipboardCopy => "clipboard-copy",
    ClipboardPaste => "clipboard-paste",
    Clock => "clock",
    CloudDownload => "cloud-download",
    CloudDrizzle => "cloud-drizzle",
    CloudFog => "cloud-fog",
    CloudHail => "cloud-hail",
    CloudLightning => "cloud-lightning",
    CloudMoon => "cloud-moon",
    CloudRain => "cloud-rain",
    CloudSnow => "cloud-snow",
    CloudSun => "cloud-sun",
    Cloud => "cloud",
    Code => "code",
    Coffee => "coffee",
    Cog => "cog",
    Columns2 => "columns-2",
    Columns3 => "columns-3",
    Command => "command",
    CopyCheck => "copy-check",
    CopyPlus => "copy-plus",
    Copy => "copy",
    Cpu => "cpu",
    Crop => "crop",
    Crosshair => "crosshair",
    Diff => "diff",
    Disc3 => "disc-3",
    Download => "download",
    Eject => "eject",
    Ellipsis => "ellipsis",
    Eraser => "eraser",
    EthernetPort => "ethernet-port",
    ExternalLink => "external-link",
    EyeOff => "eye-off",
    Eye => "eye",
    FaceGrinning => "face-grinning",
    FileArchive => "file-archive",
    FileCheck => "file-check",
    FileCode => "file-code",
    FileDiff => "file-diff",
    FileDown => "file-down",
    FileImage => "file-image",
    FileMusic => "file-music",
    FilePen => "file-pen",
    FilePlus => "file-plus",
    FileSearch => "file-search",
    FileSpreadsheet => "file-spreadsheet",
    FileText => "file-text",
    FileType => "file-type",
    FileVideoCamera => "file-video-camera",
    File => "file",
    Files => "files",
    Flag => "flag",
    FolderCog => "folder-cog",
    FolderDown => "folder-down",
    FolderInput => "folder-input",
    FolderOpen => "folder-open",
    FolderOutput => "folder-output",
    FolderPlus => "folder-plus",
    FolderSearch => "folder-search",
    FolderSync => "folder-sync",
    FolderTree => "folder-tree",
    FolderUp => "folder-up",
    FolderX => "folder-x",
    Folder => "folder",
    Gauge => "gauge",
    GitBranchPlus => "git-branch-plus",
    GitBranch => "git-branch",
    GitCommitHorizontal => "git-commit-horizontal",
    GitCompareArrows => "git-compare-arrows",
    GitCompare => "git-compare",
    GitFork => "git-fork",
    GlobeOff => "globe-off",
    Globe => "globe",
    Grid2x2 => "grid-2x2",
    HardDrive => "hard-drive",
    Hash => "hash",
    Headphones => "headphones",
    Heart => "heart",
    House => "house",
    Image => "image",
    Images => "images",
    Inbox => "inbox",
    Info => "info",
    Keyboard => "keyboard",
    Languages => "languages",
    Layers => "layers",
    LayoutGrid => "layout-grid",
    LayoutList => "layout-list",
    LayoutPanelLeft => "layout-panel-left",
    Leaf => "leaf",
    Library => "library",
    Lightbulb => "lightbulb",
    Link => "link",
    ListChecks => "list-checks",
    ListFilter => "list-filter",
    ListPlus => "list-plus",
    ListTree => "list-tree",
    ListX => "list-x",
    List => "list",
    LoaderCircle => "loader-circle",
    LockOpen => "lock-open",
    Lock => "lock",
    LogOut => "log-out",
    Magnet => "magnet",
    MapPin => "map-pin",
    Maximize2 => "maximize-2",
    Maximize => "maximize",
    Menu => "menu",
    MessageCircle => "message-circle",
    MessageSquare => "message-square",
    MicOff => "mic-off",
    Mic => "mic",
    Minimize2 => "minimize-2",
    Minus => "minus",
    Monitor => "monitor",
    Moon => "moon",
    MousePointerClick => "mouse-pointer-click",
    MousePointer => "mouse-pointer",
    Mouse => "mouse",
    MoveHorizontal => "move-horizontal",
    MoveRight => "move-right",
    MoveVertical => "move-vertical",
    Move => "move",
    Music => "music",
    Network => "network",
    Package => "package",
    Paintbrush => "paintbrush",
    Palette => "palette",
    PanelBottom => "panel-bottom",
    PanelLeftClose => "panel-left-close",
    PanelLeftOpen => "panel-left-open",
    PanelLeft => "panel-left",
    PanelRightClose => "panel-right-close",
    PanelRight => "panel-right",
    PanelTop => "panel-top",
    Pause => "pause",
    PawPrint => "paw-print",
    PenTool => "pen-tool",
    PencilLine => "pencil-line",
    Pencil => "pencil",
    PictureInPicture2 => "picture-in-picture-2",
    PictureInPicture => "picture-in-picture",
    PinOff => "pin-off",
    Pin => "pin",
    Plane => "plane",
    Play => "play",
    Plus => "plus",
    Power => "power",
    Printer => "printer",
    Projector => "projector",
    Puzzle => "puzzle",
    Quote => "quote",
    Redo2 => "redo-2",
    RefreshCw => "refresh-cw",
    Repeat => "repeat",
    Replace => "replace",
    RotateCcwSquare => "rotate-ccw-square",
    RotateCcw => "rotate-ccw",
    RotateCwSquare => "rotate-cw-square",
    RotateCw => "rotate-cw",
    Rows2 => "rows-2",
    Rows3 => "rows-3",
    Ruler => "ruler",
    Save => "save",
    ScanEye => "scan-eye",
    Scissors => "scissors",
    ScrollText => "scroll-text",
    SearchSlash => "search-slash",
    SearchX => "search-x",
    Search => "search",
    Send => "send",
    Server => "server",
    Settings2 => "settings-2",
    Settings => "settings",
    Share2 => "share-2",
    Share => "share",
    ShieldAlert => "shield-alert",
    ShieldCheck => "shield-check",
    SkipBack => "skip-back",
    SkipForward => "skip-forward",
    SlidersHorizontal => "sliders-horizontal",
    Snowflake => "snowflake",
    Sparkles => "sparkles",
    SquareArrowOutUpRight => "square-arrow-out-up-right",
    SquareCheck => "square-check",
    SquareChevronRight => "square-chevron-right",
    SquareMenu => "square-menu",
    SquarePlus => "square-plus",
    SquareSplitHorizontal => "square-split-horizontal",
    SquareTerminal => "square-terminal",
    Square => "square",
    Star => "star",
    SunMoon => "sun-moon",
    Sun => "sun",
    Sunset => "sunset",
    Tag => "tag",
    Terminal => "terminal",
    TextAlignJustify => "text-align-justify",
    TextCursorInput => "text-cursor-input",
    Timer => "timer",
    TrashOff => "trash-off",
    Trash => "trash",
    TriangleAlert => "triangle-alert",
    Trophy => "trophy",
    Type => "type",
    Undo2 => "undo-2",
    Upload => "upload",
    Usb => "usb",
    User => "user",
    Users => "users",
    Video => "video",
    Volume1 => "volume-1",
    Volume2 => "volume-2",
    VolumeOff => "volume-off",
    VolumeX => "volume-x",
    Volume => "volume",
    WandSparkles => "wand-sparkles",
    Wand => "wand",
    WifiHigh => "wifi-high",
    WifiLow => "wifi-low",
    WifiOff => "wifi-off",
    WifiZero => "wifi-zero",
    Wifi => "wifi",
    WindowClose => "window-close",
    WindowMaximize => "window-maximize",
    WindowMinimize => "window-minimize",
    WindowRestore => "window-restore",
    Wrench => "wrench",
    X => "x",
    Zap => "zap",
    ZoomIn => "zoom-in",
    ZoomOut => "zoom-out",
}

impl IconName {
    #[inline]
    pub fn path(self) -> &'static str {
        ICONS[self as usize].0
    }

    // Converting a &str with Into copies the path and allocates for longer names on every paint.
    #[inline]
    fn shared_path(self) -> SharedString {
        SharedString::new_static(self.path())
    }
}

/// A file's space while its picture loads. Waiting for a system icon leaves the
/// same square empty, without a container, hit target or inherited text style.
pub struct LoadingIcon {
    side: Pixels,
    fallback: Option<(IconName, Hsla)>,
}

impl LoadingIcon {
    #[inline]
    pub fn new(side: Pixels, fallback: Option<(IconName, Hsla)>) -> Self {
        Self { side, fallback }
    }

    fn layout(&self) -> Style {
        Style { size: size(self.side.into(), self.side.into()), flex_shrink: 0., ..Default::default() }
    }
}

impl Element for LoadingIcon {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, window: &mut Window, cx: &mut App) -> (LayoutId, ()) {
        (window.request_layout(self.layout(), None, cx), ())
    }

    fn prepaint(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, _: Bounds<Pixels>, _: &mut (), _: &mut Window, _: &mut App) {}

    fn paint(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, bounds: Bounds<Pixels>, _: &mut (), _: &mut (), window: &mut Window, cx: &mut App) {
        if let Some((name, tint)) = self.fallback {
            paint_icon(name, bounds, TransformationMatrix::unit(), tint, window, cx);
        }
    }
}

fn paint_icon(name: IconName, bounds: Bounds<Pixels>, transform: TransformationMatrix, tint: Hsla, window: &mut Window, cx: &mut App) {
    if tint.a == 0. || bounds.size.width <= Pixels::ZERO || bounds.size.height <= Pixels::ZERO {
        return;
    }
    // A failed atlas upload can leave the slot empty for this frame. Keep painting the row.
    let _ = window.paint_svg(bounds, name.shared_path(), None, transform, tint, cx);
}

/// Buttons and rows own the hit target and accessible label. The icon only needs
/// a square in the layout and a tinted mask in GPUI's sprite atlas.
pub struct Icon {
    name: IconName,
    side: Option<Pixels>,
    tint: Option<Hsla>,
    angle: Radians,
    first_line: bool,
}

impl Icon {
    #[inline]
    pub fn new(name: IconName) -> Self {
        Self { name, side: None, tint: None, angle: radians(0.), first_line: false }
    }

    #[inline]
    pub fn size(mut self, side: Pixels) -> Self {
        self.side = Some(side);
        self
    }

    #[inline]
    pub fn text_color(mut self, color: impl Into<Hsla>) -> Self {
        self.tint = Some(color.into());
        self
    }

    pub fn align_first_line(mut self) -> Self {
        self.first_line = true;
        self
    }

    pub fn rotate(mut self, angle: Radians) -> Self {
        self.angle = angle;
        self
    }

    /// Animate the sprite on the shared clock without rebuilding the file list.
    /// GPUI holds the initial, fully visible pose when motion is disabled.
    pub fn pulsing(name: IconName, side: Pixels, tint: Hsla) -> Svg {
        let pulse = TimedTransformation::new(motion::TRANSFER_PULSE)
            .to(Transformation::alpha(motion::TRANSFER_DIM))
            .alternate();
        svg().path(name.shared_path()).size(side).flex_shrink_0().text_color(tint).with_timed_transformation(pulse)
    }

    fn layout(&self, inherited: impl FnOnce() -> TextStyle) -> (Style, Hsla) {
        let (side, tint) = if let (Some(side), Some(tint)) = (self.side, self.tint) {
            (side.into(), tint)
        } else {
            let text = inherited();
            (self.side.map(Into::into).unwrap_or(text.font_size), self.tint.unwrap_or(text.color))
        };
        let mut style = Style { size: size(side.into(), side.into()), flex_shrink: 0., ..Default::default() };
        if self.first_line {
            style.margin.top = icon::FIRST_LINE_INSET.into();
        }
        (style, tint)
    }

    fn transform(&self, bounds: Bounds<Pixels>, scale: f32) -> TransformationMatrix {
        let matrix = TransformationMatrix::unit();
        if self.angle == radians(0.) {
            return matrix;
        }
        // The atlas draws in device pixels. Keep the pin centered at fractional DPI too.
        let center = bounds.center();
        matrix.translate(center.scale(scale)).rotate(self.angle).translate(center.scale(-scale))
    }
}

impl Element for Icon {
    type RequestLayoutState = Hsla;
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, window: &mut Window, cx: &mut App) -> (LayoutId, Hsla) {
        let (style, tint) = self.layout(|| window.text_style());
        (window.request_layout(style, None, cx), tint)
    }

    fn prepaint(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, _: Bounds<Pixels>, _: &mut Hsla, _: &mut Window, _: &mut App) {}

    fn paint(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, bounds: Bounds<Pixels>, tint: &mut Hsla, _: &mut (), window: &mut Window, cx: &mut App) {
        let transform = self.transform(bounds, window.scale_factor());
        paint_icon(self.name, bounds, transform, *tint, window, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::IconAssets;
    use gpui::{AssetSource, blue, point, px, red, rems};
    use std::borrow::Cow;

    #[test]
    fn each_name_loads_its_own_embedded_svg() {
        assert!(ICONS.windows(2).all(|pair| pair[0].0 < pair[1].0));
        assert_eq!(IconAssets.list("icons/").unwrap().len(), NAMES.len());
        for &name in NAMES {
            let path = name.path();
            assert_eq!(name.shared_path().as_ptr(), path.as_ptr(), "{path}");
            let Some(Cow::Borrowed(bytes)) = IconAssets.load(path).unwrap() else {
                panic!("missing embedded icon {path}");
            };
            assert!(std::str::from_utf8(bytes).unwrap().contains("<svg"), "{path}");
        }
        assert_eq!(IconName::FileVideoCamera.path(), "icons/file-video-camera.svg");
        assert_eq!(IconName::Grid2x2.path(), "icons/grid-2x2.svg");
        assert!(IconAssets.load("icons/missing.svg").unwrap().is_none());
        assert!(IconAssets.list("fonts/").unwrap().is_empty());
    }

    #[test]
    fn loading_icons_reserve_the_same_square_with_or_without_a_symbol() {
        for side in [icon::MD, px(52.) * icon::TILE_FALLBACK, px(83.) * icon::PHOTO_FALLBACK] {
            for fallback in [None, Some((IconName::FileImage, blue()))] {
                let loading = LoadingIcon::new(side, fallback);
                let style = loading.layout();
                assert_eq!(style.size, size(side.into(), side.into()));
                assert_eq!(style.flex_shrink, 0.);
                assert_eq!(loading.fallback, fallback);
            }
        }
    }

    #[test]
    fn explicit_size_and_tint_skip_text_style_lookup() {
        let pin = Icon::new(IconName::Pin).size(px(13.)).text_color(red()).rotate(radians(-0.35));
        let (style, tint) = pin.layout(|| panic!("unexpected lookup"));
        assert_eq!(style.size, size(px(13.).into(), px(13.).into()));
        assert_eq!(tint, red());
        assert_eq!(style.flex_shrink, 0.);
        assert_eq!(style.margin.top, px(0.).into());
    }

    #[test]
    fn missing_size_and_tint_follow_the_surrounding_text() {
        let text = || TextStyle { font_size: rems(0.875).into(), color: red(), ..Default::default() };
        let (style, tint) = Icon::new(IconName::Check).layout(text);
        assert_eq!(style.size, size(rems(0.875).into(), rems(0.875).into()));
        assert_eq!(tint, red());

        let (fixed, tint) = Icon::new(IconName::X).size(icon::XS).align_first_line().layout(text);
        assert_eq!(fixed.size.width, icon::XS.into());
        assert_eq!(fixed.margin.top, icon::FIRST_LINE_INSET.into());
        assert_eq!(tint, red());

        let (inherited, tint) = Icon::new(IconName::Check).text_color(blue()).layout(text);
        assert_eq!(inherited.size, style.size);
        assert_eq!(tint, blue());
    }

    #[test]
    fn pulsing_keeps_the_static_icons_slot_and_tint() {
        let mut arrow = Icon::pulsing(IconName::ArrowDownToLine, icon::SM, blue());
        let style = arrow.style();
        assert_eq!(style.size.width, Some(icon::SM.into()));
        assert_eq!(style.size.height, Some(icon::SM.into()));
        assert_eq!(style.flex_shrink, Some(0.));
        assert_eq!(style.text.color, Some(blue()));
    }

    #[test]
    fn rotation_keeps_the_center_fixed_in_device_pixels() {
        let bounds = Bounds::new(point(px(20.), px(12.)), size(px(16.), px(16.)));
        let pin = Icon::new(IconName::Pin);
        assert_eq!(pin.transform(bounds, 1.25), TransformationMatrix::unit());
        let matrix = pin.rotate(radians(-0.35)).transform(bounds, 1.25);
        let center = bounds.center() * 1.25;
        let result = matrix.apply(center);
        assert!((result.x - center.x).abs() < px(0.001));
        assert!((result.y - center.y).abs() < px(0.001));
        assert!(matrix.apply(center + point(px(1.), px(0.))).y < center.y);
    }
}
