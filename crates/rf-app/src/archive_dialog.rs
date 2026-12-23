//! "Create archive…" (the right-click menu's Compress) on one page: name, format and level, and check boxes that open the password
//! and the part size in place. What a format can't do is greyed out with the reason.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use rf_ui::input::{InputEvent, InputState};
use rf_ui::{Icon, IconName as L, tokens::icon};
use gpui::*;
use rf_ui::{FluentBuilder as _, h_flex, v_flex};
use rf_archive::Format;

use crate::prompt::{Body, Button, Kind, segmented, text_box};
use crate::select_box::{Choice, select_box_fill};
use crate::settings::{ArchiveChoices, Settings};
use crate::t;
use crate::theme::{self, Palette};

/// The part sizes offered (e-mail, CD, FAT32's largest file); [`OWN`] follows them in the list.
fn split_sizes() -> [(&'static str, u64); 5] {
    [(t!("25 MB (e-posta)"), 25 << 20), ("100 MB", 100 << 20), ("700 MB (CD)", 700 << 20), ("1 GB", 1 << 30), ("4 GB (FAT32)", (4 << 30) - (1 << 20))]
}
const OWN: usize = 5;
/// The part size the list starts on (100 MB).
const PART_FIRST: usize = 1;
const DICT_SIZES: [(&str, u64); 4] = [("1 MB", 1 << 20), ("16 MB", 16 << 20), ("64 MB", 64 << 20), ("256 MB", 256 << 20)];
/// The compression levels offered (none, fast, normal, the most) as `rf_archive` counts them; normal to begin with.
const LEVELS: [u32; 4] = [0, 1, 5, 9];
const LEVEL_FIRST: usize = 2;

/// Opens the dialog for `items`, to make the archive in `dir`, named `stem` to begin with.
pub(crate) fn show(items: Vec<PathBuf>, dir: PathBuf, stem: String, window: &mut Window, cx: &mut App) {
    let message = format!("{} — {}: {}", crate::i18n::items(items.len()), t!("Kayıt yeri"), rf_core::history::display_name(&dir));
    let form: Rc<RefCell<Option<WeakEntity<Form>>>> = Rc::default();
    let made = form.clone();
    let body: crate::prompt::MakeBody = Box::new(move |submit, window, cx| {
        let view = cx.new(|cx| Form::new(stem, submit, window, cx));
        *made.borrow_mut() = Some(view.downgrade());
        let (keys, enter) = (view.clone(), view.clone());
        Body {
            view: view.into(),
            has_keys: Rc::new(move |window: &Window, cx: &App| keys.read(cx).has_keys(window, cx)),
            enter: Rc::new(move |first: bool, window: &mut Window, cx: &mut App| enter.update(cx, |f, cx| f.enter(first, window, cx))),
        }
    });
    let create = Button::new(t!("Oluştur"), Kind::Primary, move |_, _, cx| {
        let Some(view) = form.borrow().as_ref().and_then(WeakEntity::upgrade) else { return Ok(()) };
        // errors show at their field; an empty error keeps the dialog open
        let Some((plan, keep)) = view.update(cx, |f, cx| {
            let plan = f.plan(cx)?;
            let keep = remembered(cx.global::<Settings>().archive_choices.clone(), &plan, f.part, &f.own.read(cx).value());
            Some((plan, keep))
        }) else {
            return Err(String::new());
        };
        if keep != cx.global::<Settings>().archive_choices {
            crate::settings::update(cx, move |s| s.archive_choices = keep);
        }
        plan.start(items.clone(), &dir, cx);
        Ok(())
    });
    crate::prompt::show_form(t!("Arşiv oluştur"), Some(message), body, vec![create, Button::cancel()], window, cx);
}

/// A field that is not right: the message goes under it.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Field {
    Name,
    Password,
    Repeat,
    Size,
}

/// What the dialog was given, for [`check`]. `format` is `None` for RAR, which WinRAR makes.
struct Answers<'a> {
    name: &'a str,
    format: Option<Format>,
    level: usize,
    protect: bool,
    password: &'a str,
    repeat: &'a str,
    split: bool,
    part: usize,
    own: &'a str,
    dict: usize,
}

/// What to make: the archive's name without its extension, and how.
#[derive(Debug, PartialEq)]
struct Plan {
    name: String,
    format: Option<Format>,
    level: u32,
    password: Option<String>,
    volume: Option<u64>,
    dict: Option<u64>,
}

impl Plan {
    fn start(self, items: Vec<PathBuf>, dir: &Path, cx: &mut App) {
        match self.format {
            None => crate::status_center::compress_rar(cx, items, dir.join(format!("{}.rar", self.name)), self.level, self.password),
            Some(f) => {
                let dest = dir.join(format!("{}.{}", self.name, f.extension()));
                let opts = rf_archive::CompressOptions { password: self.password, dict_size: self.dict, volume_size: self.volume };
                crate::status_center::compress_opts(cx, items, dest, f, self.level, opts)
            }
        }
    }
}

/// Whether a format can have a password: ZIP and 7z, and RAR (`None`), which WinRAR encrypts.
fn protects(f: Option<Format>) -> bool {
    f.is_none_or(Format::encrypts)
}

/// Whether a format is split here: not RAR, which WinRAR makes in one piece.
fn splits(f: Option<Format>) -> bool {
    f.is_some()
}

/// Whether the compression level means anything: plain tar packs the files as they are.
fn compresses(f: Option<Format>) -> bool {
    f != Some(Format::Tar)
}

fn extension(f: Option<Format>) -> &'static str {
    f.map_or("rar", Format::extension)
}

/// `name` without the extension `ext` typed at its end ("photos.zip" for ZIP is photos.zip, not photos.zip.zip).
fn strip_extension<'a>(name: &'a str, ext: &str) -> &'a str {
    let cut = name.len().saturating_sub(ext.len() + 1);
    match name.get(cut..) {
        Some(end) if cut > 0 && end.starts_with('.') && end[1..].eq_ignore_ascii_case(ext) => name[..cut].trim_end(),
        _ => name,
    }
}

/// The plan, or the wrong field and why. What the format can't do is left out, whatever its box says.
fn check(a: &Answers) -> Result<Plan, (Field, &'static str)> {
    let name = strip_extension(a.name.trim(), extension(a.format));
    if name.is_empty() {
        return Err((Field::Name, t!("Bir ad girin")));
    }
    if name.contains(['\\', '/', ':', '*', '?', '"', '<', '>', '|']) {
        return Err((Field::Name, t!("Ad şu karakterleri içeremez: \\ / : * ? \" < > |")));
    }
    let password = if a.protect && protects(a.format) {
        if a.password.is_empty() {
            return Err((Field::Password, t!("Parola boş olamaz")));
        }
        if a.repeat != a.password {
            return Err((Field::Repeat, if a.repeat.is_empty() { t!("Parolayı tekrar girin") } else { t!("Parolalar eşleşmiyor") }));
        }
        Some(a.password.to_string())
    } else {
        None
    };
    let volume = match split_sizes().get(a.part) {
        _ if !(a.split && splits(a.format)) => None,
        Some(&(_, size)) => Some(size),
        None => Some(part_size(a.own).ok_or((Field::Size, t!("Bir boyut girin: en az 64 KB, örneğin 250 MB ya da 1,5 GB")))?),
    };
    let level = if compresses(a.format) { LEVELS[a.level.min(LEVELS.len() - 1)] } else { 0 };
    let dict = a.dict.checked_sub(1).and_then(|i| DICT_SIZES.get(i)).map(|d| d.1).filter(|_| a.format == Some(Format::SevenZ));
    Ok(Plan { name: name.to_string(), format: a.format, level, password, volume, dict })
}

/// Where the dialog starts, from what was made last: format, level and part size (ZIP if the format is no longer offered).
fn start(last: &ArchiveChoices, formats: &[(&str, Option<Format>)]) -> (usize, usize, usize, String) {
    let format = formats.iter().position(|(_, f)| extension(*f) == last.format).unwrap_or(0);
    let level = LEVELS.iter().position(|l| Some(*l) == last.level).unwrap_or(LEVEL_FIRST);
    let (part, own) = match split_sizes().iter().position(|s| s.1 == last.part) {
        _ if !last.own.is_empty() && part_size(&last.own) == Some(last.part) => (OWN, last.own.clone()),
        Some(i) => (i, String::new()),
        None => (PART_FIRST, String::new()),
    };
    (format, level, part, own)
}

/// What the next dialog starts with: this archive's format, and its level and part size when it had them, else `last`'s.
fn remembered(mut last: ArchiveChoices, plan: &Plan, part: usize, own: &str) -> ArchiveChoices {
    last.format = extension(plan.format).to_string();
    if compresses(plan.format) {
        last.level = Some(plan.level);
    }
    if let Some(size) = plan.volume {
        last.part = size;
        last.own = if part == OWN { own.trim().to_string() } else { String::new() };
    }
    last
}

/// A typed part size in bytes: a number and KB, MB or GB (MB when none; 1 MB = 1024 KB), with at most two decimals after a comma
/// or a point ("1,000" is refused as unclear). `None` below 64 KB, which would make thousands of parts.
fn part_size(text: &str) -> Option<u64> {
    let text = text.trim();
    let end = text.find(|c: char| !(c.is_ascii_digit() || c == '.' || c == ',')).unwrap_or(text.len());
    let (number, unit) = text.split_at(end);
    if let Some((_, decimals)) = number.split_once(['.', ',']) {
        if decimals.len() > 2 || decimals.contains(['.', ',']) {
            return None;
        }
    }
    let number: f64 = number.replace(',', ".").parse().ok()?;
    let shift = match unit.trim().to_ascii_lowercase().as_str() {
        "k" | "kb" | "kib" => 10,
        "" | "m" | "mb" | "mib" => 20,
        "g" | "gb" | "gib" => 30,
        _ => return None,
    };
    let bytes = (number * (1u64 << shift) as f64).round();
    (bytes >= (64u64 << 10) as f64 && bytes < (1u64 << 50) as f64).then_some(bytes as u64)
}

/// What a format is for, under the formats.
fn format_hint(f: Option<Format>) -> &'static str {
    match f {
        Some(Format::Zip) => t!("Her bilgisayarda ek bir program olmadan açılır."),
        Some(Format::SevenZ) => t!("Çoğu zaman ZIP'ten küçüktür; açmak için 7-Zip gerekebilir."),
        Some(Format::TarZst) => t!("Hızlı ve küçük; Linux'ta yaygındır."),
        Some(Format::TarGz) => t!("Linux ve macOS'ta yaygındır."),
        Some(Format::Tar) => t!("Sıkıştırmaz: dosyaları olduğu gibi tek bir dosyada toplar."),
        None => t!("WinRAR'ın biçimi; WinRAR ile yapılır."),
    }
}

/// The two check boxes, which the keyboard reaches too.
#[derive(Clone, Copy, PartialEq)]
enum Tick {
    Protect,
    Split,
}

/// A place Tab stops at.
enum Stop {
    Text(Entity<InputState>),
    Tick(Tick),
}

struct Form {
    name: Entity<InputState>,
    password: Entity<InputState>,
    repeat: Entity<InputState>,
    own: Entity<InputState>,
    protect_key: FocusHandle,
    split_key: FocusHandle,
    /// The check box the keyboard was moved to: it is ringed while it has the keyboard (one that was clicked is not).
    keyed: Option<Tick>,
    /// The formats offered, RAR (`None`) only with WinRAR's Rar.exe installed.
    formats: Vec<(&'static str, Option<Format>)>,
    format: usize,
    level: usize,
    protect: bool,
    split: bool,
    part: usize,
    dict: usize,
    /// "Show more options" was clicked: 7z's dictionary size is shown.
    more: bool,
    error: Option<(Field, &'static str)>,
    /// Presses the dialog's Create (Enter in a field).
    submit: Rc<dyn Fn(&mut Window, &mut App)>,
    _subs: Vec<Subscription>,
}

impl Form {
    fn new(stem: String, submit: Rc<dyn Fn(&mut Window, &mut App)>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let name = cx.new(|cx| {
            let mut s = InputState::new(window, cx).placeholder(t!("Arşiv adı"));
            s.set_value(stem, window, cx);
            s.select_all(window, cx);
            s
        });
        let password = cx.new(|cx| InputState::new(window, cx).placeholder(t!("Parola")).masked(true));
        let repeat = cx.new(|cx| InputState::new(window, cx).placeholder(t!("Parolayı doğrula")).masked(true));
        let own = cx.new(|cx| InputState::new(window, cx).placeholder(t!("ör. 250 MB")));
        let subs = [&name, &password, &repeat, &own]
            .into_iter()
            .map(|i| {
                cx.subscribe_in(i, window, |this: &mut Form, _, ev: &InputEvent, window, cx| match ev {
                    InputEvent::PressEnter { .. } => (this.submit.clone())(window, cx),
                    InputEvent::Change => {
                        if this.error.take().is_some() {
                            cx.notify();
                        }
                    }
                    _ => {}
                })
            })
            .collect();
        let mut formats = vec![
            ("ZIP", Some(Format::Zip)),
            ("7z", Some(Format::SevenZ)),
            ("tar.zst", Some(Format::TarZst)),
            ("tar.gz", Some(Format::TarGz)),
            ("tar", Some(Format::Tar)),
        ];
        if crate::archive_view::winrar().is_some() {
            formats.push(("RAR", None));
        }
        let (format, level, part, own_text) = start(&cx.global::<Settings>().archive_choices, &formats);
        if !own_text.is_empty() {
            own.update(cx, |s, cx| s.set_value(own_text, window, cx));
        }
        Self {
            name,
            password,
            repeat,
            own,
            protect_key: cx.focus_handle(),
            split_key: cx.focus_handle(),
            keyed: None,
            formats,
            format,
            level,
            protect: false,
            split: false,
            part,
            dict: 0,
            more: false,
            error: None,
            submit,
            _subs: subs,
        }
    }

    fn format(&self) -> Option<Format> {
        self.formats.get(self.format).and_then(|f| f.1)
    }

    /// What to make, or `None` with the wrong field marked.
    fn plan(&mut self, cx: &mut Context<Self>) -> Option<Plan> {
        let (name, password, repeat, own) = (self.name.read(cx).value(), self.password.read(cx).value(), self.repeat.read(cx).value(), self.own.read(cx).value());
        let answers = Answers {
            name: &name,
            format: self.format(),
            level: self.level,
            protect: self.protect,
            password: &password,
            repeat: &repeat,
            split: self.split,
            part: self.part,
            own: &own,
            dict: self.dict,
        };
        match check(&answers) {
            Ok(plan) => Some(plan),
            Err(e) => {
                self.error = Some(e);
                cx.notify();
                None
            }
        }
    }

    fn tick_key(&self, tick: Tick) -> &FocusHandle {
        match tick {
            Tick::Protect => &self.protect_key,
            Tick::Split => &self.split_key,
        }
    }

    /// The places Tab stops at, as the form is now.
    fn stops(&self) -> Vec<Stop> {
        let f = self.format();
        let mut v = vec![Stop::Text(self.name.clone())];
        if protects(f) {
            v.push(Stop::Tick(Tick::Protect));
            if self.protect {
                v.extend([Stop::Text(self.password.clone()), Stop::Text(self.repeat.clone())]);
            }
        }
        if splits(f) {
            v.push(Stop::Tick(Tick::Split));
            if self.split && self.part == OWN {
                v.push(Stop::Text(self.own.clone()));
            }
        }
        v
    }

    fn holds(&self, stop: &Stop, window: &Window, cx: &App) -> bool {
        match stop {
            Stop::Text(i) => i.read(cx).focus_handle(cx).is_focused(window),
            Stop::Tick(t) => self.tick_key(*t).is_focused(window),
        }
    }

    fn go(&mut self, stop: &Stop, window: &mut Window, cx: &mut Context<Self>) {
        match stop {
            Stop::Text(i) => {
                self.keyed = None;
                i.update(cx, |s, cx| s.focus(window, cx));
            }
            Stop::Tick(t) => {
                self.keyed = Some(*t);
                window.focus(self.tick_key(*t), cx);
            }
        }
        cx.notify();
    }

    /// Whether one of the fields has the keyboard (see [`Body`]).
    fn has_keys(&self, window: &Window, cx: &App) -> bool {
        [&self.name, &self.password, &self.repeat, &self.own].iter().any(|i| i.read(cx).focus_handle(cx).is_focused(window))
            || self.protect_key.is_focused(window)
            || self.split_key.is_focused(window)
    }

    /// The keyboard onto the first place (`true`) or the last, coming round from the dialog's buttons.
    fn enter(&mut self, first: bool, window: &mut Window, cx: &mut Context<Self>) {
        let stops = self.stops();
        if let Some(s) = if first { stops.first() } else { stops.last() } {
            self.go(s, window, cx);
        }
    }

    /// Tab (`step` 1) and Shift+Tab (-1): the next place, or on to the dialog's buttons past the first or the last.
    fn tab(&mut self, step: isize, window: &mut Window, cx: &mut Context<Self>) {
        let stops = self.stops();
        let at = stops.iter().position(|s| self.holds(s, window, cx));
        match at.and_then(|i| i.checked_add_signed(step)).filter(|&n| n < stops.len()) {
            Some(n) => self.go(&stops[n], window, cx),
            None => cx.propagate(),
        }
    }

    fn toggle(&mut self, tick: Tick, window: &mut Window, cx: &mut Context<Self>) {
        self.error = None;
        let (on, field) = match tick {
            Tick::Protect => {
                self.protect = !self.protect;
                (self.protect, Some(self.password.clone()))
            }
            Tick::Split => {
                self.split = !self.split;
                (self.split, (self.part == OWN).then(|| self.own.clone()))
            }
        };
        // ticked: on to its field; unticked: the keyboard stays on the box
        match (on, field) {
            (true, Some(i)) => {
                self.keyed = None;
                i.update(cx, |s, cx| s.focus(window, cx));
            }
            _ => window.focus(self.tick_key(tick), cx),
        }
        cx.notify();
    }

    /// A check box with its label. One the format cannot use is drawn faint and does nothing.
    fn tick_row(&self, tick: Tick, label: &'static str, on: bool, usable: bool, p: &Palette, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let key = self.tick_key(tick).clone();
        let ringed = usable && self.keyed == Some(tick) && key.is_focused(window);
        let shown = on && usable;
        let mark = div()
            .size(px(16.))
            .flex_shrink_0()
            .rounded(px(4.))
            .border_1()
            .border_color(if shown { p.accent } else { p.text_tertiary })
            .when(shown, |d| d.bg(p.accent).flex().items_center().justify_center().child(Icon::new(L::Check).size(icon::XS).text_color(p.accent_text)));
        let row = h_flex()
            .id(match tick {
                Tick::Protect => "arc-protect",
                Tick::Split => "arc-split",
            })
            .flex_shrink_0()
            .h(px(28.))
            .px_1()
            .gap_2()
            .items_center()
            .rounded(theme::RADIUS_SM)
            .border_1()
            .border_color(if ringed { p.text } else { hsla(0., 0., 0., 0.) })
            .child(mark)
            .child(div().text_sm().whitespace_nowrap().child(label));
        if !usable {
            return row.opacity(0.45).into_any_element();
        }
        row.track_focus(&key)
            .cursor_pointer()
            // on a focused row Space ticks it and Enter creates, as everywhere in the dialog
            .on_click(cx.listener(move |this, ev: &ClickEvent, window, cx| match ev {
                ClickEvent::Keyboard(KeyboardClickEvent { button: KeyboardButton::Enter, .. }) => (this.submit.clone())(window, cx),
                _ => {
                    if !ev.is_keyboard() {
                        this.keyed = None;
                    }
                    this.toggle(tick, window, cx);
                }
            }))
            .into_any_element()
    }
}

impl Render for Form {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::for_window(window);
        let f = self.format();
        let ext = extension(f);
        let me = cx.entity().downgrade();
        let wrong = |field: Field| self.error.filter(|(w, _)| *w == field).map(|(_, e)| e);
        let border = |i: &Entity<InputState>, field: Field, cx: &App| {
            if wrong(field).is_some() {
                p.danger
            } else if i.read(cx).focus_handle(cx).is_focused(window) {
                p.accent
            } else {
                p.border
            }
        };
        let label = |text: &'static str| div().text_xs().text_color(p.text_secondary).child(text);
        let note = |text: SharedString| div().text_xs().text_color(p.text_secondary).child(text);
        let fault = |text: &'static str| div().text_xs().text_color(p.danger).child(text);
        let off = |text: &'static str| div().pl(px(28.)).text_xs().text_color(p.text_secondary).child(text);

        let suffix = div().flex_shrink_0().pl_1().text_sm().text_color(p.text_tertiary).child(format!(".{ext}")).into_any_element();
        let name = v_flex()
            .gap_1()
            .child(label(t!("Arşiv adı")))
            .child(text_box(&self.name, false, Some(suffix), border(&self.name, Field::Name, cx), &p))
            .children(wrong(Field::Name).map(fault));

        let names: Vec<SharedString> = self.formats.iter().map(|(n, _)| SharedString::from(*n)).collect();
        let pick = cx.listener(|this, i: &usize, window, cx| {
            this.format = *i;
            this.error = None;
            // the focused box may be off now: back to the name, or Esc and Enter would go nowhere
            if this.has_keys(window, cx) && !this.stops().iter().any(|s| this.holds(s, window, cx)) {
                this.keyed = None;
                this.name.update(cx, |s, cx| s.focus(window, cx));
            }
            cx.notify();
        });
        let format = v_flex()
            .gap_1()
            .child(label(t!("Biçim")))
            .child(segmented("arc-format", &names, self.format, &p, move |i, window, cx| pick(&i, window, cx)))
            .child(note(format_hint(f).into()));

        let levels: Vec<SharedString> = [t!("Yok"), t!("Hızlı"), t!("Normal"), t!("En yüksek")].into_iter().map(SharedString::from).collect();
        let set_level = cx.listener(|this, i: &usize, _, cx| {
            this.level = *i;
            cx.notify();
        });
        let seven = f == Some(Format::SevenZ);
        let more = (seven && !self.more).then(|| {
            div()
                .id("arc-more")
                .text_xs()
                .text_color(p.accent)
                .cursor_pointer()
                .hover(|s| s.underline())
                .child(t!("Diğer seçenekleri göster"))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.more = true;
                    cx.notify();
                }))
        });
        let level = v_flex()
            .gap_1()
            .child(h_flex().justify_between().items_center().child(label(t!("Sıkıştırma düzeyi"))).children(more))
            .child(segmented("arc-level", &levels, self.level, &p, move |i, window, cx| set_level(&i, window, cx)));

        let dict_names: Vec<&'static str> = std::iter::once(t!("Otomatik")).chain(DICT_SIZES.iter().map(|d| d.0)).collect();
        let (dict_now, dict_me) = (self.dict, me.clone());
        let dict_list = dict_names.clone();
        let dict = h_flex()
            .gap_3()
            .items_center()
            .justify_between()
            .child(div().text_sm().child(t!("Sözlük boyutu (7z)")))
            .child(div().w(px(150.)).flex_shrink_0().child(select_box_fill("arc-dict", &p, dict_names[self.dict.min(dict_names.len() - 1)], 30., move |_| {
                dict_list
                    .iter()
                    .enumerate()
                    .map(|(i, n)| {
                        let me = dict_me.clone();
                        Choice::new(*n, i == dict_now, move |_, cx| {
                            let _ = me.update(cx, |f, cx| {
                                f.dict = i;
                                cx.notify();
                            });
                        })
                    })
                    .collect()
            })));

        let can_protect = protects(f);
        let protect_on = can_protect && self.protect;
        let hidden = if f == Some(Format::Zip) { t!("ZIP dosya adlarını gizlemez; 7z gizler.") } else { t!("Dosya adları da gizlenir.") };
        let protect_note = format!("{} {hidden}", t!("Parolayı unutursanız arşiv açılamaz."));
        let no_password = if self.formats.iter().any(|(_, f)| f.is_none()) {
            t!("tar biçimleri parola desteklemez; ZIP, 7z ya da RAR seçin")
        } else {
            t!("tar biçimleri parola desteklemez; ZIP ya da 7z seçin")
        };
        let protect = v_flex()
            .gap_2()
            .child(
                v_flex()
                    .child(h_flex().child(self.tick_row(Tick::Protect, t!("Parola ile koru"), self.protect, can_protect, &p, window, cx)))
                    .when(!can_protect, |d| d.child(off(no_password))),
            )
            .when(protect_on, |d| {
                d.child(
                    h_flex()
                        .gap_2()
                        .child(div().flex_1().min_w_0().child(text_box(&self.password, true, None, border(&self.password, Field::Password, cx), &p)))
                        .child(div().flex_1().min_w_0().child(text_box(&self.repeat, true, None, border(&self.repeat, Field::Repeat, cx), &p))),
                )
                .child(match wrong(Field::Password).or(wrong(Field::Repeat)) {
                    Some(e) => fault(e),
                    None => note(protect_note.into()),
                })
            });

        let can_split = splits(f);
        let split_on = can_split && self.split;
        let sizes = split_sizes();
        let part_names: Vec<&'static str> = sizes.iter().map(|s| s.0).chain(std::iter::once(t!("Özel boyut…"))).collect();
        let (part_now, part_me) = (self.part, me);
        let part_list = part_names.clone();
        let parts = select_box_fill("arc-part", &p, part_names[self.part.min(OWN)], 34., move |_| {
            part_list
                .iter()
                .enumerate()
                .map(|(i, n)| {
                    let me = part_me.clone();
                    Choice::new(*n, i == part_now, move |window, cx| {
                        let _ = me.update(cx, |f, cx| {
                            f.part = i;
                            f.error = None;
                            if i == OWN {
                                f.own.update(cx, |s, cx| s.focus(window, cx));
                            }
                            cx.notify();
                        });
                    })
                })
                .collect()
        });
        let typed = self.name.read(cx).value();
        let stem = strip_extension(typed.trim(), ext);
        // two halves, as the password's boxes, so neither moves when the other comes or goes
        let split = v_flex()
            .gap_2()
            .child(
                v_flex()
                    .child(h_flex().child(self.tick_row(Tick::Split, t!("Parçalara böl"), self.split, can_split, &p, window, cx)))
                    .when(!can_split, |d| d.child(off(t!("RAR parçalara bölünemiyor; ZIP, 7z, tar.zst, tar.gz ya da tar seçin")))),
            )
            .when(split_on, |d| {
                d.child(
                    h_flex()
                        .gap_2()
                        .child(div().flex_1().min_w_0().child(parts))
                        .child(div().flex_1().min_w_0().when(self.part == OWN, |d| d.child(text_box(&self.own, false, None, border(&self.own, Field::Size, cx), &p)))),
                )
                .child(match wrong(Field::Size) {
                    Some(e) => fault(e),
                    None => note(format!("{}: {stem}.{ext}.001, .002, …", t!("Parçalar")).into()),
                })
            });

        v_flex()
            .id("archive-form")
            .gap_4()
            .on_action(cx.listener(|this, _: &crate::actions::DialogNext, window, cx| this.tab(1, window, cx)))
            .on_action(cx.listener(|this, _: &crate::actions::DialogPrev, window, cx| this.tab(-1, window, cx)))
            .child(name)
            .child(format)
            .when(compresses(f), |d| d.child(level))
            .when(seven && self.more, |d| d.child(dict))
            .child(v_flex().gap_2().child(protect).child(split))
    }
}

#[cfg(test)]
mod tests {
    // named one by one: `super::*` would bring in GPUI's `test` attribute
    use super::{Answers, Field, LEVEL_FIRST, LEVELS, OWN, PART_FIRST, Plan, check, part_size, remembered, split_sizes, start};
    use crate::settings::ArchiveChoices;
    use rf_archive::Format;

    fn answers() -> Answers<'static> {
        Answers { name: "Photos", format: Some(Format::Zip), level: LEVEL_FIRST, protect: false, password: "", repeat: "", split: false, part: PART_FIRST, own: "", dict: 0 }
    }

    #[test]
    fn the_list_of_sizes_ends_where_ones_own_begins() {
        assert_eq!(split_sizes().len(), OWN);
        assert!(PART_FIRST < OWN && LEVEL_FIRST < LEVELS.len());
    }

    #[test]
    fn a_plain_zip_is_named_as_typed() {
        let p = check(&answers()).unwrap();
        assert_eq!(p, Plan { name: "Photos".into(), format: Some(Format::Zip), level: 5, password: None, volume: None, dict: None });
    }

    #[test]
    fn a_name_is_needed_and_its_extension_is_not_doubled() {
        assert_eq!(check(&Answers { name: "  ", ..answers() }).unwrap_err().0, Field::Name);
        assert_eq!(check(&Answers { name: "a/b", ..answers() }).unwrap_err().0, Field::Name);
        assert_eq!(check(&Answers { name: ".zip", ..answers() }).unwrap().name, ".zip", "only an extension is a name");
        assert_eq!(check(&Answers { name: "Photos.ZIP ", ..answers() }).unwrap().name, "Photos");
        assert_eq!(check(&Answers { name: "Photos.zip", format: Some(Format::SevenZ), ..answers() }).unwrap().name, "Photos.zip");
        assert_eq!(check(&Answers { name: "Logs.tar.zst", format: Some(Format::TarZst), ..answers() }).unwrap().name, "Logs");
        assert_eq!(check(&Answers { name: "Şirket.rar", format: None, ..answers() }).unwrap().name, "Şirket");
    }

    #[test]
    fn a_password_is_typed_twice_alike() {
        let with = |password: &'static str, repeat: &'static str| check(&Answers { protect: true, password, repeat, ..answers() });
        assert_eq!(with("", "").unwrap_err().0, Field::Password);
        assert_eq!(with("gizli", "").unwrap_err().0, Field::Repeat);
        assert_eq!(with("gizli", "gizlı").unwrap_err().0, Field::Repeat);
        assert_eq!(with("gizli", "gizli").unwrap().password.as_deref(), Some("gizli"));
        assert_eq!(check(&Answers { protect: true, password: "x", repeat: "x", format: None, ..answers() }).unwrap().password.as_deref(), Some("x"), "RAR");
    }

    #[test]
    fn what_a_format_cannot_do_is_left_out() {
        let tar = Answers { format: Some(Format::Tar), protect: true, password: "", repeat: "", split: true, part: 0, dict: 2, ..answers() };
        let p = check(&tar).unwrap();
        assert_eq!((p.password, p.volume, p.level, p.dict), (None, Some(25 << 20), 0, None), "no password and no compression for tar");
        let rar = Answers { format: None, split: true, part: OWN, own: "nonsense", ..answers() };
        assert_eq!(check(&rar).unwrap().volume, None, "RAR is not split here, so its size is not looked at");
        assert_eq!(check(&Answers { format: Some(Format::Zip), dict: 2, ..answers() }).unwrap().dict, None);
        assert_eq!(check(&Answers { format: Some(Format::SevenZ), dict: 2, ..answers() }).unwrap().dict, Some(16 << 20));
    }

    #[test]
    fn parts_are_of_a_listed_size_or_of_ones_own() {
        let split = |part: usize, own: &'static str| check(&Answers { split: true, part, own, ..answers() });
        assert_eq!(split(4, "").unwrap().volume, Some((4 << 30) - (1 << 20)));
        assert_eq!(split(OWN, "250 MB").unwrap().volume, Some(250 << 20));
        assert_eq!(split(OWN, "").unwrap_err().0, Field::Size);
        assert_eq!(split(OWN, "32 KB").unwrap_err().0, Field::Size);
        assert_eq!(check(&Answers { split: false, part: OWN, own: "", ..answers() }).unwrap().volume, None);
    }

    #[test]
    fn a_part_size_is_a_number_and_a_unit() {
        assert_eq!(part_size("250 MB"), Some(250 << 20));
        assert_eq!(part_size("250mb"), Some(250 << 20));
        assert_eq!(part_size(" 650 "), Some(650 << 20), "no unit: MB");
        assert_eq!(part_size("2 GB"), Some(2 << 30));
        assert_eq!(part_size("1,5 GB"), Some(3 << 29), "a Turkish comma");
        assert_eq!(part_size("1.5G"), Some(3 << 29));
        assert_eq!(part_size("512 KB"), Some(512 << 10));
        assert_eq!(part_size("100 MiB"), Some(100 << 20));
        assert_eq!(part_size("1.44 MB"), Some((1.44 * 1048576.0_f64).round() as u64), "a floppy");
    }

    #[test]
    fn what_is_not_a_part_size_is_refused() {
        for bad in ["", "MB", "abc", "-5 MB", "5 TB", "5 MB x", "1,000 MB", "1.000.000", "1,5.5 GB", "32 KB", "0"] {
            assert_eq!(part_size(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn the_next_dialog_starts_where_the_last_archive_was_made() {
        let formats = [("ZIP", Some(Format::Zip)), ("7z", Some(Format::SevenZ)), ("tar", Some(Format::Tar))];
        assert_eq!(start(&ArchiveChoices::default(), &formats), (0, LEVEL_FIRST, PART_FIRST, String::new()), "never made one");
        let last = ArchiveChoices { format: "7z".into(), level: Some(9), part: 700 << 20, own: String::new() };
        assert_eq!(start(&last, &formats), (1, 3, 2, String::new()));
        let own = ArchiveChoices { part: 250 << 20, own: "250 MB".into(), ..last.clone() };
        assert_eq!(start(&own, &formats), (1, 3, OWN, "250 MB".into()), "a size of one's own, as it was typed");
        let rar = ArchiveChoices { format: "rar".into(), level: Some(4), part: 12345, own: "12 KB".into() };
        assert_eq!(start(&rar, &formats), (0, LEVEL_FIRST, PART_FIRST, String::new()), "RAR with WinRAR gone, and what is not offered");
    }

    #[test]
    fn what_is_kept_is_what_the_archive_had() {
        let plan = |format, level, volume| Plan { name: "a".into(), format, level, password: Some("x".into()), volume, dict: None };
        let before = ArchiveChoices { format: "zip".into(), level: Some(5), part: 25 << 20, own: String::new() };
        let tar = remembered(before.clone(), &plan(Some(Format::Tar), 0, None), PART_FIRST, "");
        assert_eq!(tar, ArchiveChoices { format: "tar".into(), ..before.clone() }, "no level and in one piece: those stay");
        let own = remembered(before.clone(), &plan(Some(Format::SevenZ), 9, Some(300 << 10)), OWN, " 300 KB ");
        assert_eq!(own, ArchiveChoices { format: "7z".into(), level: Some(9), part: 300 << 10, own: "300 KB".into() });
        let listed = remembered(own, &plan(None, 1, Some(700 << 20)), 2, "300 KB");
        assert_eq!(listed, ArchiveChoices { format: "rar".into(), level: Some(1), part: 700 << 20, own: String::new() });
    }
}
