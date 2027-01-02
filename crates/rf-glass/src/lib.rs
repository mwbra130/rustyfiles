//! Glass: a window background that bends and frosts the live screen behind the window (the experimental "Glass" backdrop).
//!
//! ITS OWN CRATE (2026-12-12): it uses nothing of rf-win, and HyperTask, the task manager add-on, draws the same glass through a git
//! dependency on this crate alone instead of all of rf-win. rf-win re-exports it, so `rf_win::glass::...` still works everywhere.
//!
//! HOW IT WORKS. The screen is captured, the window itself is kept out of that capture (otherwise the glass would bend its own picture),
//! and one pixel shader (`glass.hlsl`) draws the glass over a cropped, mip-blurred copy of the screen into a swap chain that
//! DirectComposition shows BEHIND the window's own scene. GPUI is not changed: it makes its composition target with `topmost = true`,
//! the engine makes a second one on the same window with `topmost = false`, and the app sets the GPUI window transparent so the glass
//! shows through.
//!
//! TWO WAYS TO CAPTURE ([`CaptureMode`], chosen by the engine each time it starts). Where the system allows capture without the
//! screenshot border (Windows 11 24H2, and the `graphicsCaptureWithoutBorder` permission reads Allowed), a Windows.Graphics.Capture
//! session leaves the windows out through its own exclusion list: `CaptureMode::Session`, no window flag is set, and the windows stay in
//! every screenshot, recording and screen share. Otherwise DXGI Desktop Duplication is used and the windows are marked
//! `WDA_EXCLUDEFROMCAPTURE`: `CaptureMode::Affinity`, which hides them from every capture of the screen. A session that fails later makes
//! the engine switch to the second way for all its windows.
//!
//! Optical model and presets after tomacco/amazing-glass (MIT); the shader was written from numbers and formulas, no code is copied.
//!
//! THE LOOK. Four numbers the user can set (`LookParams`: frost, tint, refraction, saturation; the fifth setting, the app's own surface
//! wash, is the app's business) change the glass of every window at once and for windows attached later ([`set_look`]); the numbers
//! behind each value are in `gpu.rs` (`Look::regular`). A small piece of glass (a dock island, a tile) has the same optics, frost, tint,
//! saturation and rim light as a window; only the band of the rim is bounded by the piece's size, at most a third of its short side
//! (`Look::sized`), so that a clear centre is left.
//!
//! SHAPES AND SHADOWS. The glass need not be the whole window: [`GlassOptions::shape`] makes it a rectangle inside a larger, otherwise
//! transparent window (the dock's islands keep a margin for a soft shadow and for what grows out of the glass), and
//! [`GlassOptions::shadow`] draws that shadow in the same pass. The backdrop is read where it is on the screen whatever the shape does,
//! so changing the shape ([`set_options`]) is cheap, one constant and one draw: no new copy of the screen, no new blur pyramid, no new
//! swap chain, which is what an animation of the shape (an island widening under the pointer) needs for every frame.
//!
//! LENSES. On top of a window's glass the engine can draw up to `MAX_LENSES` lenses (the selection pill of a list, a tab): clear, sharp pieces
//! of the same glass with their own rim, light and shadow, drawn by the same pixel shader in the same pass ([`set_lens`], `lens.rs` for
//! the slots and fades, `spring.rs` for the slide). The app's own icons and text are drawn by GPUI's scene on top of them. While a lens
//! moves or fades the engine draws once per display refresh; a lens at rest costs nothing more than the glass itself.
//!
//! WHAT IT COSTS. The engine works only for glass that somebody sees: a window that is hidden, minimised, cloaked or completely
//! covered by opaque windows above it is not prepared, drawn or read back (it keeps reporting `Running` and its last picture), and the
//! capture session of a monitor that has no seen glass is closed after a few seconds. A session is asked for 60 frames a second at most
//! (30 on battery). Glass that is seen but not in front (a window behind the one the user works in, a dock island) is asked for 20 frames
//! a second at most and draws from a new backdrop at most 20 times a second, and returns to the full rate when its window is the foreground
//! window or the pointer is over it (`rest.rs`); with the setting [`set_freeze_when_behind`] the windows the app marks ([`set_freezable`])
//! are not worked for at all meanwhile. A window nobody sees gives back its backdrop pyramid after 15 s. The reasons and the numbers are
//! in `engine.rs`, `wgc.rs`, `cover.rs`, `rest.rs` and `docs/design/dock.md`.
//!
//! THREADING. One thread ("rf-glass") for the whole process, started by the first [`attach`] and idle (blocked on its channel, no
//! duplication held) when no window is attached. All D3D / DXGI / DirectComposition objects are made and used on that thread only. The
//! functions here are cheap and can be called from any thread, the UI thread included: they flip an entry in a table and send a command.
//!
//! FAILURE NEVER BREAKS THE WINDOW. On any error for a window the engine takes its glass off, lifts the capture exclusion, logs it and
//! sets [`GlassState::Failed`]; the app then falls back to another backdrop. [`detach`] clears a failed window's entry. (A PANIC on the
//! engine thread is caught and turned into the same failure only in debug builds and tests: the release profile is `panic = "abort"`, where
//! a panic ends the process like any other panic of the app. The engine code therefore has no `unwrap` or `expect` on a path that can fail.)
//!
//! THE BRIGHTNESS BEHIND THE GLASS. The loop guard reads one coarse level of each window's backdrop back at every draw that looks at the
//! backdrop; the mean brightness of the part under the glass is worked out from the same bytes (`luma.rs`), kept per window and given
//! to the app by [`backdrop_luma`] (the dock picks light or dark text with it). It costs no GPU time: no pass, no copy, no wait.
//!
//! `RUSTYFILES_GLASS_STATS=1` makes the engine log, every 5 s per window, how many frames it acquired, how many carried an image, how
//! many draws it presented and how many the loop guard skipped, and the average time of the prep and of the glass pass.

// All the D3D / DXGI / DirectComposition calls are `unsafe`; a block around every single one inside the `unsafe fn`s adds noise, not safety.
#![allow(unsafe_op_in_unsafe_fn)]

mod capture;
#[doc(hidden)]
pub mod check;
mod cover;
mod crossproc;
mod engine;
mod geom;
mod gpu;
mod lens;
mod luma;
mod rest;
mod retry;
mod reveal;
mod spring;
#[cfg(test)]
mod lens_tests;
#[cfg(test)]
mod look_tests;
#[cfg(test)]
mod shape_tests;
#[cfg(test)]
mod tests;
mod watch;
mod wgc;

/// Held by the tests that draw with the software renderer, which loads every core (it was rf-win's lock, shared with rf-win's timing
/// tests; a test binary of its own now keeps the two apart, and this keeps the drawing tests from piling up on each other).
#[cfg(test)]
pub(crate) static TEST_QUIET: std::sync::Mutex<()> = std::sync::Mutex::new(());

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{LazyLock, Mutex};

use crossbeam_channel::Sender;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowDisplayAffinity, GetWindowThreadProcessId, IsWindow, SetWindowDisplayAffinity, WDA_EXCLUDEFROMCAPTURE, WDA_NONE,
};

pub use reveal::{RevealGuard, reveal_for_capture};

/// What a window's glass is doing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GlassState {
    /// Not attached.
    Off,
    /// Attached; the engine has not drawn it yet (it may be waiting for the window to become visible).
    Starting,
    /// The glass is on the window: its first frame has been presented.
    Running,
    /// The glass could not be kept; the reason is in the text. The capture exclusion is lifted and the window is not drawn any more.
    Failed(String),
}

/// A soft drop shadow the glass pass draws OUTSIDE a glass shape, in the transparent margin of the window that holds it (a dock island;
/// an ordinary window gets the system's own shadow). Lengths are CSS px, so the shadow scales with the monitor like everything else.
/// The glass itself is not touched: the shadow is never drawn under it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shadow {
    /// How dark it is AT the outline, 0 to 1 (black).
    pub opacity: f32,
    /// How far the shadow is moved down.
    pub dy: f32,
    /// How far it reaches outside the (moved) outline before it is gone.
    pub blur: f32,
}

impl Shadow {
    /// The dock's shadow: black at 26 % at the outline, moved 4 px down, gone 22 px from the outline.
    pub const SOFT: Shadow = Shadow { opacity: 0.26, dy: 4.0, blur: 22.0 };

    /// The same with numbers that cannot hurt; `None` for one that would draw nothing (or cannot be drawn).
    pub fn sanitized(self) -> Option<Shadow> {
        let ok = self.opacity.is_finite() && self.dy.is_finite() && self.blur.is_finite();
        (ok && self.opacity > 0.0 && self.blur > 0.0).then_some(Shadow { opacity: self.opacity.min(1.0), ..self })
    }

    /// The shadow's opacity at a point `d` CSS px from the outline of the glass MOVED DOWN by `dy` (negative: inside that moved outline).
    /// This is what the shader computes (a smoothstep from `opacity` at 0 px to nothing at `blur` px), written down for the tests. At a
    /// point of the real outline `d` is `-dy` below the glass, 0 beside it and `dy` above it.
    pub fn alpha(&self, d: f32) -> f32 {
        let t = (d / self.blur.max(0.01)).clamp(0.0, 1.0);
        self.opacity * (1.0 - t * t * (3.0 - 2.0 * t))
    }

    /// How far outside the glass's outline (the moved one reaches `dy` further down) anything of the shadow can still be seen, CSS px.
    pub fn reach(&self) -> f32 {
        self.blur + self.dy.abs()
    }
}

/// What a window's glass looks like beyond the system's theme: how it is cut, and which tint.
///
/// `GlassOptions::window(dark)` is what [`attach`] always meant: a normal window, whose corners the system cuts and whose glass is
/// drawn with the radius the system reports. A free-standing shape (the dock's islands) cuts its own corners, with its own radius.
/// A shape that is only a part of a larger transparent window (the dock's islands, which keep a margin for a shadow and for what
/// grows out of them) gives its rectangle in `shape` and may have a shadow.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GlassOptions {
    /// The dark tint (`true`) or the light one.
    pub dark: bool,
    /// The corner radius of the glass in DEVICE px. `None` is what the system does (a window's 8 px corner at 100 %, none before
    /// Windows 11, none for a maximised window). Whoever gives a radius gives it again when the DPI changes ([`set_options`]).
    pub radius_px: Option<f32>,
    /// Whether the glass cuts its own corners out (transparent outside the radius). A window leaves that to the system; a window
    /// that is itself a rounded shape needs it.
    pub cut_corners: bool,
    /// The glass is this rectangle (x, y, w, h, DEVICE px from the window's client area's top left corner) and nothing else: outside it
    /// the window is transparent. `None`: the glass is the whole window, as always. The picture behind the shape stays exactly where the
    /// screen has it whatever the shape does, and changing only the shape ([`set_options`]) is cheap, made for animation: one constant
    /// and one draw, no new picture of the backdrop. A shape is cut to the window; one that is not a number has no area. A shape cuts
    /// its own corners whatever `cut_corners` says.
    pub shape: Option<[f32; 4]>,
    /// A soft shadow outside the shape, drawn in the same pass (`None`: none, and no cost). Only meaningful with a `shape`.
    pub shadow: Option<Shadow>,
    /// Two concave-shouldered "ears" hanging from the top corners of the shape, as a notch island's silhouette has: `[size, top]`,
    /// both DEVICE px. `size` is the ear's width and height; `top` is the y of the visible top edge the ears hang from, from the
    /// client area's top (the shape itself may reach higher, e.g. a notch's square-top trick extends it upward). Each ear is a
    /// `size` square outside its side of the shape's top, minus a quarter disk bite centred on the square's bottom outer corner —
    /// the same curve a window region's ear cut makes. `None` (or a size under ~1 device px): no ears. Only meaningful with a
    /// `shape` whose top is square.
    pub notch_ear: Option<[f32; 2]>,
}

impl GlassOptions {
    /// An ordinary window: exactly what `attach(hwnd, dark)` does.
    pub const fn window(dark: bool) -> GlassOptions {
        GlassOptions { dark, radius_px: None, cut_corners: false, shape: None, shadow: None, notch_ear: None }
    }

    /// The same options with a radius that cannot hurt: not a number is "what the system does", a negative one is a square corner. A
    /// shape that is not a number becomes an empty one (nothing is drawn, rather than the whole window), a negative size is none.
    pub fn sanitized(self) -> GlassOptions {
        let radius_px = match self.radius_px {
            Some(r) if !r.is_finite() => None,
            Some(r) => Some(r.max(0.0)),
            None => None,
        };
        let shape = self.shape.map(|s| if s.iter().all(|v| v.is_finite()) { [s[0], s[1], s[2].max(0.0), s[3].max(0.0)] } else { [0.0; 4] });
        let shadow = self.shadow.and_then(Shadow::sanitized);
        let notch_ear = self.notch_ear.and_then(|e| {
            if e[0].is_finite() && e[1].is_finite() && e[0] > 1.0 { Some([e[0], e[1]]) } else { None }
        });
        GlassOptions { radius_px, shape, shadow, notch_ear, ..self }
    }

    /// Whether going from `self` to `new` changes only what the engine can draw again from the backdrop it already has (the shape, the
    /// shadow): no new copy of the screen and no new blur pyramid is needed for it.
    pub(crate) fn only_the_shape_differs(&self, new: &GlassOptions) -> bool {
        self.dark == new.dark && self.radius_px == new.radius_px && self.cut_corners == new.cut_corners
    }

    /// Whether going from `self` to `new` moves the shape and may change the corner radius with it, and nothing else: a growing island
    /// (the dock's Start panel) eases its radius together with its rectangle, and the radius is only a constant of the draw, so that
    /// is as cheap as the shape alone. A change of the radius WITHOUT a new shape is not this (it is a new backdrop pass, as before:
    /// it is what a new DPI looks like, and it moves the window too).
    pub(crate) fn only_the_shape_and_radius_differ(&self, new: &GlassOptions) -> bool {
        self.dark == new.dark && self.cut_corners == new.cut_corners && self.shape != new.shape && self.radius_px.is_some() && new.radius_px.is_some()
    }
}

/// Per-frame shader modifiers for a glass window that always run on the cheap path (no screen re-capture or blur pyramid rebuild):
/// per-edge rim intensity (e.g. borderless full-width bar) and an optional progressive clip rectangle.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GlassEffects {
    /// Per-edge rim/border intensity `[left, top, right, bottom]` in `0.0..=1.0` (default `[1.0; 4]`; `[0.0; 4]` = completely borderless).
    pub rim_edges: [f32; 4],
    /// Optional window-local clip rectangle `[x0, y0, x1, y1]` in device px (`None` = unclipped; `x1 <= x0` clips everything out).
    pub clip_rect: Option<[f32; 4]>,
    /// Overall opacity multiplier in 0.0..=1.0 (default 1.0, leaving existing glass unchanged).
    pub opacity: f32,
    /// Acrylic frosted-blur intensity in `0.0..=1.0` (default `0.0`: regular HyperGlass unchanged; `1.0`: deep creamy Acrylic blur,
    /// muted saturation, smoky/frost tint, and subtle micro-grain for `Style::Blur`, issue 1065).
    pub acrylic: f32,
    /// Underlying `Style::Blur` Acrylic bar blend in `0.0..=1.0` (default `0.0`: disabled, bit-for-bit unchanged).
    /// Set on floating Dock islands above `Style::Blur` so their glass refracts and inherits the excluded Blur bar's frosted tone (issue 1065).
    pub blur_under: f32,
    /// Tone of the underlying `Style::Blur` bar in `0.0..=1.0` (`1.0` = dark Acrylic, `0.0` = light Acrylic; default `0.0`).
    /// Canonicalized to `0.0` when `blur_under == 0.0` so `Presented` equality never triggers redundant redraws.
    pub blur_under_dark: f32,
}

impl Default for GlassEffects {
    fn default() -> Self {
        Self { rim_edges: [1.0; 4], clip_rect: None, opacity: 1.0, acrylic: 0.0, blur_under: 0.0, blur_under_dark: 0.0 }
    }
}

impl GlassEffects {
    pub fn sanitized(self) -> Self {
        let rim_edges = self.rim_edges.map(|v| if v.is_finite() { v.clamp(0.0, 1.0) } else { 1.0 });
        let clip_rect = self.clip_rect.filter(|c| c.iter().all(|v| v.is_finite())).map(|c| [c[0].max(0.0), c[1].max(0.0), c[2].max(0.0), c[3].max(0.0)]);
        let opacity = if self.opacity.is_finite() { self.opacity.clamp(0.0, 1.0) } else { 1.0 };
        let acrylic = if self.acrylic.is_finite() { self.acrylic.clamp(0.0, 1.0) } else { 0.0 };
        let blur_under = if self.blur_under.is_finite() { self.blur_under.clamp(0.0, 1.0) } else { 0.0 };
        let blur_under_dark = if blur_under > 0.0 && self.blur_under_dark.is_finite() {
            self.blur_under_dark.clamp(0.0, 1.0)
        } else {
            0.0
        };
        Self { rim_edges, clip_rect, opacity, acrylic, blur_under, blur_under_dark }
    }
}

/// How the engine keeps its own windows out of the picture it bends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptureMode {
    /// The engine is not running (no window has glass): nothing is captured and nothing excluded.
    Off,
    /// A capture session with its own exclusion list: the windows are visible to screenshots, recordings and screen sharing.
    Session,
    /// Desktop Duplication with `WDA_EXCLUDEFROMCAPTURE` on the windows: they are hidden from screenshots, recordings and screen sharing.
    Affinity,
}

static MODE: AtomicU8 = AtomicU8::new(0);

/// How the windows with glass are kept out of the capture right now. `Off` while no window has glass (the engine chooses each time it
/// starts, and again after it was idle), so the answer for a window that has just been attached is only known once the engine has chosen.
pub fn capture_mode() -> CaptureMode {
    match MODE.load(Ordering::Acquire) {
        1 => CaptureMode::Session,
        2 => CaptureMode::Affinity,
        _ => CaptureMode::Off,
    }
}

/// Engine side: records the choice.
pub(crate) fn set_mode(m: CaptureMode) {
    MODE.store(
        match m {
            CaptureMode::Off => 0,
            CaptureMode::Session => 1,
            CaptureMode::Affinity => 2,
        },
        Ordering::Release,
    );
}

/// How many lenses a window can have at once (slots 0 to 7). Keep equal to `MAX_LENSES` in glass.hlsl.
pub const MAX_LENSES: usize = 8;

/// What the user can set about the look of the glass, each from 0 to 100 (values outside are cut to that, a value that is not a number
/// is the default). Each one moves a few numbers of the optical model; the default is the look the app shipped with, so a setting that
/// is not touched changes nothing.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LookParams {
    /// The blur: 0 is clear glass, 100 a deviation of 20 CSS px (the default is 10.35 px).
    pub frost: f32,
    /// How much of the theme's tone lies over the picture and, in the dark theme, how much it is dimmed: 0 none, 100 about twice the
    /// default.
    pub tint: f32,
    /// The thickness of the rim: 0 no bending at the edges, 100 one and a half times the default.
    pub refraction: f32,
    /// 0 keeps the picture's own colours, 100 makes them three times as strong.
    pub saturation: f32,
}

impl LookParams {
    /// The shipped look.
    pub const DEFAULT: LookParams = LookParams { frost: 52.0, tint: 50.0, refraction: 67.0, saturation: 62.0 };

    /// The same with every value in 0..=100 (a value that is not a number becomes the default one).
    pub fn clamped(self) -> LookParams {
        let c = |v: f32, d: f32| if v.is_nan() { d } else { v.clamp(0.0, 100.0) };
        LookParams {
            frost: c(self.frost, Self::DEFAULT.frost),
            tint: c(self.tint, Self::DEFAULT.tint),
            refraction: c(self.refraction, Self::DEFAULT.refraction),
            saturation: c(self.saturation, Self::DEFAULT.saturation),
        }
    }
}

impl Default for LookParams {
    fn default() -> LookParams {
        LookParams::DEFAULT
    }
}

/// A lens: a piece of clear glass on the window's glass (the selection pill of a list). All coordinates are DEVICE px relative to the
/// window's client area.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LensSpec {
    /// What the lens is on (the selected entry). The same key again means the place changed but not the selection; another key means the
    /// selection moved and the lens slides to the new rectangle.
    pub key: u64,
    /// x, y, w, h.
    pub rect: [f32; 4],
    /// x, y, w, h: nothing of the lens shows outside it (a list that scrolls cuts the pill at its own edge).
    pub clip: [f32; 4],
    /// Corner radius; a capsule is half the height.
    pub radius: f32,
}

pub(crate) enum Cmd {
    Attach { hwnd: isize, opts: GlassOptions },
    SetOptions { hwnd: isize, opts: GlassOptions },
    SetEffects { hwnd: isize, effects: GlassEffects },
    SetDark { hwnd: isize, dark: bool },
    Detach { hwnd: isize },
    /// The registry of extra windows changed (see [`exclude_from_capture`]).
    ExtrasChanged,
    SetLens { hwnd: isize, slot: u8, lens: Option<LensSpec>, animate: bool },
    /// The process-wide look changed (`set_look`): every window draws again.
    LookChanged,
    Shown { hwnd: isize },
    /// One window's glass comes on the screen in the same frame as another one's leaves it ([`take_over`]).
    TakeOver { from: isize, to: isize },
    /// A window with glass is about to open: the graphics device is made ready ([`warm`]).
    Warm,
    /// A window's glass may (or may not) freeze while the window is not in front, see [`set_freezable`].
    Freezable { hwnd: isize, on: bool },
    /// Something that decides what a window is owed changed (the setting [`set_freeze_when_behind`], the foreground window, the pointer
    /// coming over a window, [`pointer_over`]): every window looks again at what it is owed.
    CareChanged,
    /// A popup menu opened somewhere (the watch thread's event): the windows of other processes are looked at now and not at the
    /// scan's next turn, so that the menu is out of the capture before it has stood in the glass for long.
    ScanNow,
    /// Cross-process snip reveal started: pause drawing on the command channel and lift `WDA_EXCLUDEFROMCAPTURE` during `BitBlt`.
    RevealStart,
    /// Cross-process snip reveal ended: restore `WDA_EXCLUDEFROMCAPTURE`, flush DWM, and resume capture.
    RevealEnd,
}

impl Cmd {
    /// A short name for the engine's per-cause turn counters (`RUSTYFILES_GLASS_STATS=1`).
    pub(crate) fn name(&self) -> &'static str {
        match self {
            Cmd::Attach { .. } => "attach",
            Cmd::SetOptions { .. } => "set_options",
            Cmd::SetEffects { .. } => "set_effects",
            Cmd::SetDark { .. } => "set_dark",
            Cmd::Detach { .. } => "detach",
            Cmd::ExtrasChanged => "extras",
            Cmd::SetLens { .. } => "set_lens",
            Cmd::LookChanged => "look",
            Cmd::Shown { .. } => "shown",
            Cmd::TakeOver { .. } => "take_over",
            Cmd::Warm => "warm",
            Cmd::Freezable { .. } => "freezable",
            Cmd::CareChanged => "care",
            Cmd::ScanNow => "scan",
            Cmd::RevealStart => "reveal_start",
            Cmd::RevealEnd => "reveal_end",
        }
    }
}

/// What the callers see. The engine thread updates it through `set_state`, `fail` and `forget`.
static STATES: LazyLock<Mutex<HashMap<isize, GlassState>>> = LazyLock::new(|| Mutex::new(HashMap::new()));
/// Windows that are opening cloaked by their own app until their glass has drawn ([`set_opening`]).
static OPENING: Mutex<BTreeSet<isize>> = Mutex::new(BTreeSet::new());

/// Marks a window that its app keeps cloaked (`DWMWA_CLOAK`) while it opens, until its glass has drawn, or takes the mark off. The
/// engine draws for no cloaked window, so such a window would never get its glass; with the mark its own cloak (and only that one:
/// not another virtual desktop's or the shell's) counts as shown. WHY: a window that opened with the glass came up with its solid
/// fill first and turned to glass about 50-70 ms later, which was seen as a black flash; cloaked meanwhile, it appears with the
/// glass at once.
pub fn set_opening(hwnd: isize, on: bool) {
    let mut s = OPENING.lock().unwrap_or_else(|e| e.into_inner());
    if on {
        s.insert(hwnd);
    } else {
        s.remove(&hwnd);
    }
}

/// Says that a window with glass is about to open: the engine makes its graphics device now, on its own thread, beside the making of the
/// window, and not only when the window is attached. The device is most of what a first glass waits for (40 to 130 ms, measured
/// 2026-12-29), and it goes away with the last glass window, so every window that opens alone needs a new one. When no window comes it
/// is let go again a few seconds later. Costs nothing while some glass is on.
pub fn warm() {
    if !any_active() {
        send(Cmd::Warm);
    }
}

/// What is called, on the engine's thread, when the glass is too much for the graphics card: for ten seconds each backdrop took the card
/// long enough to hold up everything else on the screen. The glass goes on; it is for the program to put something cheaper in its place.
/// Called again after each further ten seconds. The first call of this function counts.
pub fn on_too_slow(f: impl Fn() + Send + Sync + 'static) {
    let _ = TOO_SLOW.set(Box::new(f));
}

fn tell_too_slow(load: std::time::Duration) {
    log::warn!("glass: the graphics card does not keep up, a backdrop takes {} ms", load.as_millis());
    if let Some(f) = TOO_SLOW.get() {
        f();
    }
}

/// Whether a window whose `DWMWA_CLOAKED` is `value` is off the screen for another reason than waiting for its first glass
/// ([`set_opening`]). For code that waits for a window to be seen: one that is opening with the glass uncloaks by itself, and only once
/// the interface thread is free to do it.
pub fn is_hidden_by_cloak(hwnd: isize, value: u32) -> bool {
    engine::counts_as_cloaked(value, is_opening(hwnd))
}

pub(crate) fn is_opening(hwnd: isize) -> bool {
    OPENING.lock().unwrap_or_else(|e| e.into_inner()).contains(&hwnd)
}
/// The mean brightness (0 to 1) of the backdrop under each window's glass, as of its last draw that looked at the backdrop. Written by
/// the engine thread from the bytes the loop guard reads back anyway; read by the app through [`backdrop_luma`].
static LUMAS: LazyLock<Mutex<HashMap<isize, f32>>> = LazyLock::new(|| Mutex::new(HashMap::new()));
/// Per-window count of presented swap-chain frames, incremented after each Present so callers can synchronize handoffs with a real frame.
static PRESENT_SEQS: Mutex<BTreeMap<isize, u64>> = Mutex::new(BTreeMap::new());
/// A window's own cap on the width of the glass's rim band (CSS px), for a small panel that wants a thin edge. Set by the app before
/// it attaches the window, read by the engine at every draw, forgotten when the window's glass is detached.
static RIM_CAPS: Mutex<BTreeMap<isize, f32>> = Mutex::new(BTreeMap::new());
/// The engine thread's command channel, once it has been started.
static ENGINE: Mutex<Option<Sender<Cmd>>> = Mutex::new(None);
/// See [`on_too_slow`].
static TOO_SLOW: std::sync::OnceLock<Box<dyn Fn() + Send + Sync>> = std::sync::OnceLock::new();
/// What the app last asked for in each lens slot, so the same call made again (the UI draws many times a second) sends nothing. An absent
/// entry is the same as `None`. Cleared for a window when its glass starts, ends or fails.
static LENSES_SENT: Mutex<BTreeMap<(isize, u8), LensSpec>> = Mutex::new(BTreeMap::new());
/// The look of the glass, one value for the whole process: the engine reads it at every draw, so a window attached later has it too.
static LOOK: Mutex<LookParams> = Mutex::new(LookParams::DEFAULT);
/// True while `CaptureMode::Affinity` has temporarily lifted `WDA_EXCLUDEFROMCAPTURE` for Rustyfiles's own snip capture.
static REVEALING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(crate) fn is_revealing() -> bool {
    REVEALING.load(Ordering::Acquire)
}

pub(crate) fn set_revealing(on: bool) {
    REVEALING.store(on, Ordering::Release);
}
/// Per-process tint opacity override (`0.0..=1.0`, used by the Dock process so Dock opacity works independently of global `hg_tint`).
static TINT_OPACITY_OVERRIDE: Mutex<Option<f32>> = Mutex::new(None);
/// The setting "freeze the glass while not in front" (see [`set_freeze_when_behind`]).
static FREEZE_BEHIND: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Other windows of ours (menus, flyouts, the Properties window, the preview pane's host) that asked to stay out of the screen capture.
/// The exclusion only exists while some window has glass. With `CaptureMode::Affinity` it is applied when the first one gets it and
/// lifted when the last one lets go, so a window that outlives the glass does not stay invisible to screenshots and screen sharing; with
/// `CaptureMode::Session` the engine puts these windows into the capture sessions' exclusion lists and no window is touched.
static EXTRAS: Mutex<BTreeSet<isize>> = Mutex::new(BTreeSet::new());

fn states() -> std::sync::MutexGuard<'static, HashMap<isize, GlassState>> {
    STATES.lock().unwrap_or_else(|p| p.into_inner())
}

/// Asks for a thin rim on this window's glass: the band along the edge where the backdrop is bent is at most `cap` CSS px wide (it
/// is a third of the short side up to 44 px otherwise, which on a small popup is a thick border). `None` takes the cap back. Call it
/// BEFORE [`attach`] / [`attach_with`] (a window already drawn keeps its band until its next redraw). Nothing else of the look changes.
pub fn set_rim_cap(hwnd: isize, cap: Option<f32>) {
    let mut m = RIM_CAPS.lock().unwrap_or_else(|p| p.into_inner());
    match cap {
        Some(c) if c.is_finite() && hwnd != 0 => {
            m.insert(hwnd, c);
        }
        _ => {
            m.remove(&hwnd);
        }
    }
}

/// Engine side: the cap this window asked for.
pub(crate) fn rim_cap(hwnd: isize) -> Option<f32> {
    RIM_CAPS.lock().unwrap_or_else(|p| p.into_inner()).get(&hwnd).copied()
}

fn lumas() -> std::sync::MutexGuard<'static, HashMap<isize, f32>> {
    LUMAS.lock().unwrap_or_else(|p| p.into_inner())
}

fn present_seqs() -> std::sync::MutexGuard<'static, BTreeMap<isize, u64>> {
    PRESENT_SEQS.lock().unwrap_or_else(|p| p.into_inner())
}

/// Number of frames presented on `hwnd`'s glass swap chain since attach (`0` if absent or not yet presented).
pub fn present_seq(hwnd: isize) -> u64 {
    present_seqs().get(&hwnd).copied().unwrap_or(0)
}

/// Engine side: records that a glass frame was just presented on `hwnd`.
pub(crate) fn bump_present_seq(hwnd: isize) {
    let mut seqs = present_seqs();
    let seq = seqs.entry(hwnd).or_insert(0);
    *seq = seq.wrapping_add(1);
}

fn engine() -> std::sync::MutexGuard<'static, Option<Sender<Cmd>>> {
    ENGINE.lock().unwrap_or_else(|p| p.into_inner())
}

fn lenses_sent() -> std::sync::MutexGuard<'static, BTreeMap<(isize, u8), LensSpec>> {
    LENSES_SENT.lock().unwrap_or_else(|p| p.into_inner())
}

fn forget_lenses(hwnd: isize) {
    lenses_sent().retain(|&(h, _), _| h != hwnd);
}

fn look_guard() -> std::sync::MutexGuard<'static, LookParams> {
    LOOK.lock().unwrap_or_else(|p| p.into_inner())
}

fn extras() -> std::sync::MutexGuard<'static, BTreeSet<isize>> {
    EXTRAS.lock().unwrap_or_else(|p| p.into_inner())
}

/// Forgets handles that are no longer a window of this process (closed, or the number was handed to a window of another process).
fn prune_extras(e: &mut BTreeSet<isize>) {
    let mine = unsafe { GetCurrentProcessId() };
    e.retain(|&h| unsafe {
        let w = hwnd_of(h);
        let mut pid = 0u32;
        IsWindow(Some(w)).as_bool() && GetWindowThreadProcessId(w, Some(&mut pid)) != 0 && pid == mine
    });
}

/// The registered windows that still exist.
pub(crate) fn extras_snapshot() -> BTreeSet<isize> {
    let mut e = extras();
    prune_extras(&mut e);
    e.clone()
}

/// Applies or lifts the display-affinity exclusion on every registered window.
///
/// It is lifted only from a window that has it. WHY: most registered windows are hidden popups, and with the session backend none of them
/// has the exclusion. `SetWindowDisplayAffinity` on a hidden window brings its shadow back on the screen, also when it changes nothing
/// (measured on Windows 11 build 26300: 96 of 96 hidden windows). The hover card's shadow then stood alone, over every program (issue 8213).
fn apply_extras(exclude: bool) {
    for h in extras_snapshot() {
        if exclude {
            let _ = set_affinity(h, true);
        } else {
            clear_affinity(h);
        }
    }
}

/// Lifts the display-affinity exclusion of a window if it has one (an earlier capture mode may have set it; with the session backend no
/// window carries it).
pub(crate) fn clear_affinity(hwnd: isize) {
    let mut a = 0u32;
    if unsafe { GetWindowDisplayAffinity(hwnd_of(hwnd), &mut a) }.is_ok() && a != WDA_NONE.0 {
        let _ = set_affinity(hwnd, false);
    }
}

/// Lifts a leftover capture exclusion from a window that has no glass now: a popup opened without glass (the Dock's solid look) kept the
/// flag its earlier glass gave it when the engine no longer held it, and was missing from screen sharing (issue 2125, measured by
/// svqeh: 0x11 on Start with no glass attached). A window still registered with [`exclude_from_capture`] gets it again with the next
/// glass, as before.
pub fn lift_leftover_exclusion(hwnd: isize) {
    if hwnd != 0 && !matches!(state(hwnd), GlassState::Starting | GlassState::Running) {
        clear_affinity(hwnd);
    }
}

/// Lifts the registered windows' exclusion once no window has glass any more.
fn lift_extras_if_idle() {
    if !any_active() {
        apply_extras(false);
    }
}

fn hwnd_of(h: isize) -> HWND {
    HWND(h as *mut _)
}

pub(crate) fn is_active(hwnd: isize) -> bool {
    matches!(state(hwnd), GlassState::Starting | GlassState::Running)
}

pub(crate) fn reapply_affinity(hwnd: isize) -> windows::core::Result<()> {
    let mut a = 0u32;
    if unsafe { GetWindowDisplayAffinity(hwnd_of(hwnd), &mut a) }.is_ok() && a == WDA_EXCLUDEFROMCAPTURE.0 {
        let _ = set_affinity(hwnd, false);
    }
    set_affinity(hwnd, true)
}

fn set_affinity(hwnd: isize, exclude: bool) -> windows::core::Result<()> {
    unsafe { SetWindowDisplayAffinity(hwnd_of(hwnd), if exclude { WDA_EXCLUDEFROMCAPTURE } else { WDA_NONE }) }
}

/// Sends a command to the engine thread, starting the thread if it is not running. False if it could not be started.
fn send(mut cmd: Cmd) -> bool {
    let mut g = engine();
    if let Some(tx) = g.as_ref() {
        match tx.send(cmd) {
            Ok(()) => return true,
            // the thread is gone (it ended after a panic): start a new one
            Err(e) => {
                cmd = e.into_inner();
                *g = None;
            }
        }
    }
    let (tx, rx) = crossbeam_channel::unbounded();
    let spawned = std::thread::Builder::new().name("rf-glass".into()).spawn(move || {
        // only effective in debug builds and tests (see the module docs): a release build aborts on a panic
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| engine::run(rx)));
        if r.is_err() {
            log::error!("glass: the engine thread panicked");
            *engine() = None;
            set_mode(CaptureMode::Off);
            fail_everything("the glass engine crashed");
        }
    });
    if let Err(e) = spawned {
        log::warn!("glass: cannot start the engine thread: {e}");
        return false;
    }
    let ok = tx.send(cmd).is_ok();
    *g = Some(tx);
    ok
}

/// Sends a command only if the engine thread is running (a detach must not start it). Whether it was sent.
fn send_if_running(cmd: Cmd) -> bool {
    engine().as_ref().is_some_and(|tx| tx.send(cmd).is_ok())
}

/// Engine side: the window now has glass (only if the app has not detached it in the meantime).
pub(crate) fn set_state(hwnd: isize, st: GlassState) {
    if let Some(s) = states().get_mut(&hwnd) {
        *s = st;
    }
}

/// Engine side: the window is gone; its entry goes with it.
pub(crate) fn forget(hwnd: isize) {
    states().remove(&hwnd);
    lumas().remove(&hwnd);
    present_seqs().remove(&hwnd);
    forget_lenses(hwnd);
}

/// Engine side: what the backdrop under this window's glass measured at its last look. Ignored for a window the app has detached in the
/// meantime (its value would never be taken away again).
pub(crate) fn set_luma(hwnd: isize, luma: f32) {
    if states().contains_key(&hwnd) {
        lumas().insert(hwnd, luma);
    }
}

/// How bright the backdrop under the window's glass is: the mean of what is behind the glass itself (not its padding; for a glass that is
/// only a [`GlassOptions::shape`] inside a larger window, what is behind the SHAPE, not the rest of the window), 0 (black) to 1
/// (white), by the eye's weights on the encoded colours (what a person calls light or dark). `None` while it is not known: the window
/// has no glass, the engine has not drawn it yet, or the glass failed. It is worked out from the bytes the loop guard reads back at each
/// draw anyway, so asking costs the GPU nothing, and the value is that of the last draw that looked at the backdrop (the engine keeps
/// no more than one value per window and draws only when something changed; a draw that only moves the shape reads nothing back and
/// leaves the value as it was). Cheap, from any thread; the app can poll it a few times
/// a second to pick light or dark text for what lies behind.
pub fn backdrop_luma(hwnd: isize) -> Option<f32> {
    lumas().get(&hwnd).copied()
}

/// Engine side: the glass of this window failed. The capture exclusion is lifted, the state says why.
pub(crate) fn fail(hwnd: isize, why: &str) {
    let present = {
        let mut s = states();
        match s.get_mut(&hwnd) {
            Some(st) => {
                *st = GlassState::Failed(why.to_string());
                true
            }
            None => false,
        }
    };
    forget_lenses(hwnd);
    lumas().remove(&hwnd);
    crossproc::mark(hwnd, false);
    if present {
        let _ = set_affinity(hwnd, false);
        lift_extras_if_idle();
    }
}

fn fail_everything(why: &str) {
    let live: Vec<isize> = states().iter().filter(|(_, s)| matches!(s, GlassState::Starting | GlassState::Running)).map(|(k, _)| *k).collect();
    for k in live {
        fail(k, why);
    }
}

/// Gives the window glass. `dark` picks the dark tint. Returns false if it cannot even start (the handle is not a window, the capture
/// exclusion is refused, the engine thread does not start); the reason is in [`state`] and the log. The window is kept out of the capture
/// the engine bends, or the glass would bend the window's own picture: by the engine's session exclusion list, which needs nothing here,
/// or, when the engine is already capturing with Desktop Duplication, by the display-affinity flag set here first (when the engine
/// starts, it sets the flag itself before it captures anything).
///
/// This is [`attach_with`] with [`GlassOptions::window`]: the system cuts the window's corners, the glass takes the system's radius.
pub fn attach(hwnd: isize, dark: bool) -> bool {
    attach_with(hwnd, GlassOptions::window(dark))
}

/// [`attach`] with the options of [`GlassOptions`]: a window of its own shape (the dock's islands) gives its corner radius and has
/// the glass cut its corners. Attaching a window that already has glass changes its options like [`set_options`] does.
pub fn attach_with(hwnd: isize, opts: GlassOptions) -> bool {
    let opts = opts.sanitized();
    let fail_now = |why: String| {
        log::warn!("glass: window {hwnd:#x} cannot be attached: {why}");
        states().insert(hwnd, GlassState::Failed(why));
        false
    };
    if hwnd == 0 || !unsafe { IsWindow(Some(hwnd_of(hwnd))) }.as_bool() {
        return fail_now("the handle is not a window".into());
    }
    {
        let s = states();
        if matches!(s.get(&hwnd), Some(GlassState::Starting | GlassState::Running)) {
            drop(s);
            set_options(hwnd, opts);
            return true;
        }
    }
    let affinity = capture_mode() == CaptureMode::Affinity && !is_revealing();
    // (issue 2125: which window takes glass, and so leaves screen capture, could only be guessed from the outside)
    log::debug!("glass: window {hwnd:#x} attached (hidden from capture: {affinity})");
    if affinity && let Err(e) = set_affinity(hwnd, true) {
        return fail_now(format!("the window cannot be excluded from screen capture: {e}"));
    }
    let first = !any_active();
    forget_lenses(hwnd);
    lumas().remove(&hwnd);
    present_seqs().remove(&hwnd);
    states().insert(hwnd, GlassState::Starting);
    // the other processes of ours find this window by the mark and leave it out of their pictures when it is above one of theirs
    crossproc::mark(hwnd, true);
    if !send(Cmd::Attach { hwnd, opts }) {
        crossproc::mark(hwnd, false);
        if affinity {
            let _ = set_affinity(hwnd, false);
        }
        return fail_now("the glass engine thread could not be started".into());
    }
    if first && affinity {
        apply_extras(true);
    }
    true
}

/// Changes the tint of a window that has glass (its radius and corner cutting stay as they are). Ignored for other windows.
pub fn set_dark(hwnd: isize, dark: bool) {
    if matches!(states().get(&hwnd), Some(GlassState::Starting | GlassState::Running)) {
        send_if_running(Cmd::SetDark { hwnd, dark });
    }
}

/// Changes all the options of a window that has glass: a new radius after the monitor's DPI changed, a new tint. Ignored for other
/// windows.
pub fn set_options(hwnd: isize, opts: GlassOptions) {
    if matches!(states().get(&hwnd), Some(GlassState::Starting | GlassState::Running)) {
        send_if_running(Cmd::SetOptions { hwnd, opts: opts.sanitized() });
    }
}

/// Updates per-edge rim intensity and/or clip rectangle on an attached glass window on the cheap animation path
/// (one constant buffer update and draw, no screen re-capture or blur pyramid rebuild).
pub fn set_effects(hwnd: isize, effects: GlassEffects) {
    if matches!(states().get(&hwnd), Some(GlassState::Starting | GlassState::Running)) {
        send_if_running(Cmd::SetEffects { hwnd, effects: effects.sanitized() });
    }
}

/// Takes the glass off a window and clears its entry (also a failed one). Does nothing for a window that has none, so it can be called
/// any number of times.
pub fn detach(hwnd: isize) {
    let had = states().remove(&hwnd).is_some();
    lumas().remove(&hwnd);
    present_seqs().remove(&hwnd);
    crossproc::mark(hwnd, false);
    held().remove(&hwnd);
    set_rim_cap(hwnd, None);
    forget_lenses(hwnd);
    // The engine lifts the window's capture exclusion itself, AFTER it has taken its target off the window: lifted earlier, one more
    // frame could be captured with the window in it and bent into the glass that is just being removed. Without a running engine
    // (or when the command cannot be sent) nothing draws, so it is lifted here.
    if !send_if_running(Cmd::Detach { hwnd }) && had {
        let _ = set_affinity(hwnd, false);
    }
    if had {
        lift_extras_if_idle();
    }
}

/// Puts a lens into one of the window's slots (0 to `MAX_LENSES` - 1), or takes it out with `None`. The engine keeps the lens's motion:
/// - into an empty slot the lens appears (it fades in over about 120 ms and grows from 92 % of its size; `animate = false`: it is there);
/// - with the key the slot's lens has, the place changed but not the selection (a scroll, a resize): the lens follows at once (a slide
///   that is under way keeps going towards the new place);
/// - with another key the selection moved: the lens slides to the new rectangle, stretching in the direction of travel like a drop and
///   settling in about 0.4 s (`animate = false`: it jumps);
/// - `None` fades it out (about 120 ms; `animate = false`: gone at once).
///
/// Ignored for a window that has no glass (Mica, Acrylic, a failed or detached window), for a slot that does not exist and for a lens
/// that cannot be drawn (not finite, no size). Calling it again with what the slot already has costs nothing, so the UI may call it on
/// every draw. Cheap from any thread.
pub fn set_lens(hwnd: isize, slot: u8, lens: Option<LensSpec>, animate: bool) {
    if slot as usize >= MAX_LENSES || !matches!(states().get(&hwnd), Some(GlassState::Starting | GlassState::Running)) {
        return;
    }
    {
        let mut sent = lenses_sent();
        if sent.get(&(hwnd, slot)).copied() == lens {
            return;
        }
        match lens {
            Some(l) => sent.insert((hwnd, slot), l),
            None => sent.remove(&(hwnd, slot)),
        };
    }
    send_if_running(Cmd::SetLens { hwnd, slot, lens, animate });
}

/// Sets the look of the glass for every window that has it and for windows that get it later. The values are cut to 0..=100. Every glass
/// window is drawn again once; calling it with what is set already does nothing. Cheap from any thread, so a slider may call it for
/// every step of a drag.
pub fn set_look(params: LookParams) {
    let params = params.clamped();
    {
        let mut cur = look_guard();
        if *cur == params {
            return;
        }
        *cur = params;
    }
    // without a running engine nothing is drawn; the thread that starts later reads the value itself
    send_if_running(Cmd::LookChanged);
}

/// Windows whose glass is drawn but not put on the screen yet ([`hold`]).
static HELD: Mutex<BTreeSet<isize>> = Mutex::new(BTreeSet::new());

fn held() -> std::sync::MutexGuard<'static, BTreeSet<isize>> {
    HELD.lock().unwrap_or_else(|p| p.into_inner())
}

/// The glass this window gets next is drawn (its state becomes `Running`) and stays off the screen until [`take_over`]. Call it before
/// [`attach_with`].
pub fn hold(hwnd: isize) {
    held().insert(hwnd);
}

pub(crate) fn is_held(hwnd: isize) -> bool {
    held().contains(&hwnd)
}

/// The glass of `to` ([`hold`]) comes on the screen and the glass of `from` leaves it, in one frame of the compositor: two panels over
/// each other never show both tints or none. `from` keeps its (unseen) glass until it is detached.
pub fn take_over(from: isize, to: isize) {
    held().remove(&to);
    send_if_running(Cmd::TakeOver { from, to });
}

/// Ask for a fresh frame after showing a previously hidden glass window.
pub fn shown(hwnd: isize) {
    send_if_running(Cmd::Shown { hwnd });
}

static FLAT_MAXIMIZED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Keep the user's refraction setting for restored windows (#2755).
pub fn set_flat_maximized(on: bool) {
    if FLAT_MAXIMIZED.swap(on, Ordering::AcqRel) != on {
        send_if_running(Cmd::LookChanged);
    }
}

/// The look set by [`set_look`] (the default until then).
pub fn look() -> LookParams {
    *look_guard()
}

/// Overrides the glass tint density (`0.0..=1.0`) for this process (used by the Dock process so Dock opacity works independently of global `hg_tint`).
pub fn set_tint_opacity_override(opacity: Option<f32>) {
    let next = opacity.filter(|v| v.is_finite()).map(|v| v.clamp(0.0, 1.0));
    {
        let mut cur = TINT_OPACITY_OVERRIDE.lock().unwrap_or_else(|p| p.into_inner());
        if *cur == next {
            return;
        }
        *cur = next;
    }
    send_if_running(Cmd::LookChanged);
}

pub(crate) fn tint_opacity_override() -> Option<f32> {
    *TINT_OPACITY_OVERRIDE.lock().unwrap_or_else(|p| p.into_inner())
}

/// The setting "freeze the glass while the window is not in front" (off by default, for the whole process). It only touches windows
/// the app marked with [`set_freezable`]: a dock island, a menu or a panel is never "in front" and must not freeze. A window whose
/// glass is frozen is not prepared, drawn or read back and does not keep a capture alive; its last picture stays on the screen. It
/// thaws the moment the window comes to the front or the pointer is over it. Cheap from any thread; calling it with the value it has
/// does nothing.
pub fn set_freeze_when_behind(on: bool) {
    if FREEZE_BEHIND.swap(on, Ordering::AcqRel) != on {
        send_if_running(Cmd::CareChanged);
    }
}

/// The value set by [`set_freeze_when_behind`].
pub fn freeze_when_behind() -> bool {
    FREEZE_BEHIND.load(Ordering::Acquire)
}

/// The windows whose glass is not in front right now (behind or frozen), as the engine last saw them. Written by the engine, read by
/// [`pointer_over`].
static NOT_FRONT: Mutex<BTreeSet<isize>> = Mutex::new(BTreeSet::new());

/// Engine side: the windows that are not in front. Returns whether the set changed.
pub(crate) fn set_not_front(set: BTreeSet<isize>) -> bool {
    let mut g = NOT_FRONT.lock().unwrap_or_else(|p| p.into_inner());
    if *g == set {
        return false;
    }
    *g = set;
    true
}

/// Whether a window is one of those the engine last saw as not in front.
fn is_not_front(hwnd: isize) -> bool {
    NOT_FRONT.lock().unwrap_or_else(|p| p.into_inner()).contains(&hwnd)
}

/// The app tells that the pointer came over this window (the window's own hover, one event when it enters, nothing while it moves):
/// the engine then gives the window the full rate and thaws it if it was frozen, without looking on a clock. Cheap from any thread, and
/// nothing is sent for a window that is in front already (or has no glass), so calling it on every enter costs a lookup.
pub fn pointer_over(hwnd: isize) {
    if is_not_front(hwnd) {
        send_if_running(Cmd::CareChanged);
    }
}

/// Marks a window (one of the app's own windows with glass) as one whose glass freezes when [`set_freeze_when_behind`] is on and the
/// window is seen but not in front. Ignored for a window that has no glass; forgotten when the glass goes.
pub fn set_freezable(hwnd: isize, on: bool) {
    if matches!(states().get(&hwnd), Some(GlassState::Starting | GlassState::Running)) {
        send_if_running(Cmd::Freezable { hwnd, on });
    }
}

/// What the window's glass is doing now.
pub fn state(hwnd: isize) -> GlassState {
    states().get(&hwnd).cloned().unwrap_or(GlassState::Off)
}

/// Whether some window currently has glass (or is about to). The app can use it to keep a watch on the power cost.
pub fn any_active() -> bool {
    states().values().any(|s| matches!(s, GlassState::Starting | GlassState::Running))
}

/// Keeps another window of ours (a menu, a flyout, the Properties window, the preview pane's host) out of the screen capture, so the
/// glass behind a window does not bend the window's own popups. It can be called for every such window whether or not glass is on: the
/// window is only remembered until some window has glass, the exclusion is applied then and lifted again when the last glass goes.
/// `on = false` forgets the window and lifts its exclusion.
pub fn exclude_from_capture(hwnd: isize, on: bool) {
    if hwnd == 0 {
        return;
    }
    if on {
        log::debug!("glass: window {hwnd:#x} kept out of capture while glass runs (a popup of ours)");
        {
            // menus come and go all day without glass ever being on: do not let their handles pile up
            let mut e = extras();
            if e.len() >= 64 {
                prune_extras(&mut e);
            }
            e.insert(hwnd);
        }
        if !any_active() {
            return;
        }
    } else {
        extras().remove(&hwnd);
    }
    match capture_mode() {
        // the sessions' lists change; no window is touched
        CaptureMode::Session => {
            send_if_running(Cmd::ExtrasChanged);
        }
        // not chosen yet: the engine reads the registry when it chooses
        CaptureMode::Off => {}
        CaptureMode::Affinity => {
            if (!on || !is_revealing()) && let Err(e) = set_affinity(hwnd, on) {
                log::debug!("glass: display affinity of {hwnd:#x} not changed: {e}");
            }
        }
    }
}

/// Whether a graphics card of this PC that has a screen can draw the glass (a Direct3D 11 device at feature level 11_0), asked the way
/// the engine asks. Makes a device and lets it go again, which takes a moment: not for the interface thread. With no answer from
/// Windows about the cards it says yes, and the engine finds out.
pub fn card_available() -> bool {
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};
    unsafe {
        let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory1>() else { return true };
        let (mut i, mut asked) = (0, false);
        while let Ok(adapter) = factory.EnumAdapters1(i) {
            i += 1;
            if adapter.EnumOutputs(0).is_err() {
                continue;
            }
            asked = true;
            if gpu::Gpu::on_adapter(&adapter).is_ok() {
                return true;
            }
        }
        !asked
    }
}

/// Draws the same glass the live path draws, through the same renderer code, over a picture the caller gives, into a private texture,
/// and returns its pixels as premultiplied BGRA, `rect` sized. Creates no window and no swap chain; tries a hardware device first and
/// falls back to WARP (a CI runner has no GPU). The look is the default one ([`LookParams::DEFAULT`]), not the process-wide one. A
/// rectangle whose short side is under 160 CSS px gets the bounded rim of a small piece (its band at most a third of the short side), as a
/// small piece does in a window; every larger one (every window) is drawn with the look as it is. [`render_offscreen_look`] with
/// `calm_small = false` draws a small piece with the rim of a window.
///
/// `src_bgra` is `src_w` x `src_h` tightly packed BGRA8. `rect` is `(x, y, w, h)` of the glass in picture pixels (the part of it outside the
/// picture reads the picture's edge pixels). `radius_px` is the corner radius in device pixels, `scale` the device pixels per CSS pixel
/// (the window's dpi / 96).
pub fn render_offscreen(src_bgra: &[u8], src_w: u32, src_h: u32, rect: (i32, i32, u32, u32), radius_px: f32, scale: f32, dark: bool) -> Result<Vec<u8>, String> {
    let look = shot_look(dark, &LookParams::DEFAULT, true, rect.2.min(rect.3), scale);
    gpu::render(src_bgra, src_w, src_h, rect, radius_px, scale, &gpu::Opts { look, force_warp: false })
}

/// The look of an offscreen picture: the settings' numbers, and for a small piece the bounded rim (`calm_small`; a window is above the
/// size where that starts, so for it the flag changes nothing). `short_side` is the glass's, in device px.
fn shot_look(dark: bool, params: &LookParams, calm_small: bool, short_side: u32, scale: f32) -> gpu::Look {
    let look = gpu::Look::regular(dark, params);
    if calm_small { look.sized(short_side as f32 / scale) } else { look }
}

/// One lens of an offscreen picture (see [`render_offscreen_frames`]). Device px relative to the glass.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LensShot {
    /// x, y, w, h.
    pub rect: [f32; 4],
    /// x, y, w, h; `None`: the whole glass.
    pub clip: Option<[f32; 4]>,
    pub radius: f32,
    /// 0 to 1.
    pub opacity: f32,
}

/// The same as [`render_offscreen`] with lenses, one picture per entry of `frames` (each entry the lenses of that picture, at most
/// `MAX_LENSES` of them): the backdrop is prepared once and the pictures differ in their lenses only. The default look, with the bounded rim
/// for a rectangle under 160 CSS px (see [`render_offscreen`]). For tests and the picture harness.
pub fn render_offscreen_frames(
    src: (&[u8], u32, u32),
    rect: (i32, i32, u32, u32),
    radius_px: f32,
    scale: f32,
    dark: bool,
    frames: &[Vec<LensShot>],
) -> Result<Vec<Vec<u8>>, String> {
    render_offscreen_look(src, rect, radius_px, scale, dark, &LookParams::DEFAULT, true, frames)
}

/// [`render_offscreen_frames`] with the settings' values; `calm_small = false` draws a small piece with the rim of a window (what it
/// looked like before its rim was bounded), for comparing pictures.
#[allow(clippy::too_many_arguments)]
pub fn render_offscreen_look(
    src: (&[u8], u32, u32),
    rect: (i32, i32, u32, u32),
    radius_px: f32,
    scale: f32,
    dark: bool,
    params: &LookParams,
    calm_small: bool,
    frames: &[Vec<LensShot>],
) -> Result<Vec<Vec<u8>>, String> {
    let (src_bgra, src_w, src_h) = src;
    let whole = [0.0, 0.0, rect.2 as f32, rect.3 as f32];
    let lists: Vec<gpu::LensList> = frames
        .iter()
        .map(|f| gpu::LensList::from_draws(f.iter().map(|l| gpu::LensDraw { rect: l.rect, clip: l.clip.unwrap_or(whole), radius: l.radius, opacity: l.opacity })))
        .collect();
    let look = shot_look(dark, params, calm_small, rect.2.min(rect.3), scale);
    gpu::render_frames(src_bgra, (src_w, src_h), &gpu::free_standing(rect, radius_px, scale), &gpu::Opts { look, force_warp: false }, &lists)
}

/// A glass SHAPE inside a larger window, drawn the way the live path draws it: `window` is the window's rectangle in picture pixels (the
/// target of the draw), `opts.shape` the glass inside it in device px from the window's top left corner (see [`GlassOptions::shape`]),
/// `opts.shadow` its shadow, `opts.radius_px` its corner radius. The result is the window's pixels, premultiplied BGRA, `window` sized:
/// transparent where there is no glass and no shadow. Nothing is drawn for `opts.dark`'s sake but the tint. For the tests and the
/// picture harness.
#[allow(clippy::too_many_arguments)]
pub fn render_offscreen_shape(
    src: (&[u8], u32, u32),
    window: (i32, i32, u32, u32),
    opts: GlassOptions,
    scale: f32,
    params: &LookParams,
    calm_small: bool,
) -> Result<Vec<u8>, String> {
    let (src_bgra, src_w, src_h) = src;
    let opts = opts.sanitized();
    let mut geo = gpu::free_standing(window, opts.radius_px.unwrap_or(0.0), scale);
    geo.shape = opts.shape;
    geo.shadow = opts.shadow;
    geo.cut_corners = opts.cut_corners || opts.shape.is_some();
    let glass = geo.glass_rect();
    let look = shot_look(opts.dark, params, calm_small, glass[2].min(glass[3]) as u32, scale);
    let mut v = gpu::render_frames(src_bgra, (src_w, src_h), &geo, &gpu::Opts { look, force_warp: false }, &[gpu::LensList::default()])?;
    v.pop().ok_or_else(|| "no picture".to_string())
}

/// The rectangles (x, y, w, h) of a lens that slides from `from` to `to`, one per display refresh at `hz`, with the engine's own springs:
/// the first is `from`, the last is `to`. For the picture harness, which has no window to watch.
pub fn simulate_slide(from: [f32; 4], to: [f32; 4], hz: f32) -> Vec<[f32; 4]> {
    let mut s = spring::RectSpring::at(from);
    s.slide_to(to);
    let mut out = vec![s.rect()];
    let dt = 1.0 / hz.clamp(1.0, 1000.0);
    while !s.settled() && out.len() < 4000 {
        s.step(dt);
        out.push(s.rect());
    }
    out
}

/// Whether the engine thread has been started (the tests use it to see that a failed attach starts nothing).
#[cfg(test)]
fn engine_started() -> bool {
    engine().is_some()
}
