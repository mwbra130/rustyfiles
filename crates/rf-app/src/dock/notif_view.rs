//! The bell's panel: what opens above the right island when its bell is clicked (`panel.rs` opens, places and closes it; this is what
//! is inside). About 380 logical px wide, on HyperGlass, in the look of the control centre's.
//!
//! WHAT IT SHOWS. The notifications other programs have posted, as Windows lists them (`rf_win::toasts`, read through the WinRT
//! `UserNotificationListener`, which works for a program with no package identity): grouped by program, the program with the newest
//! notification first, newest first inside a program. A program's heading has its icon (the dock's icon code, on the shell thread)
//! and its name; each notification its title, up to three lines of text and its age ("şimdi", "5 dk", "2 sa", "dün", or the date). A
//! click on a notification starts its program (by its AppUserModelID, as the Start panel does). A small x removes that one from
//! Windows' list and "Tümünü temizle" clears it, while `rf_win::toasts::RemoveWatch` has not caught Windows ignoring them (see there).
//! With no notification: "Bildirim yok". Without the user's permission for notification access: one line and a button to Windows'
//! privacy page; the panel never asks for the permission itself.
//!
//! WHAT RUNS, AND WHEN. Opening the panel starts one reader thread (`rf_win::toasts::listener::watch`) that reads the list at once and
//! every 2 s (Windows' push event needs package identity: it is not available), and closing it ends the thread. The panel keeps the
//! notifications' TEXTS only while it is open: hiding the window drops them, the pictures of the lists, and the keyboard cursor; what
//! stays is the COUNT (`notif_state.rs`, for the bell's dot). Nothing here is logged or written to a file.
//!
//! NO FLICKER. A poll that finds the same list (`rf_win::toasts::diff` is empty) redraws nothing; one that finds a different list
//! keeps the keyboard cursor on its notification (`rf_win::toasts::keep_cursor`) and the scroll where it was.
//!
//! WHAT MOVES. A notification that is removed slides to the side and fades before Windows is asked to remove it; with "Tümünü
//! temizle" they go one after the other (`notif_model::leave_delay`). The panel then has less to show and its glass goes to the new
//! size on a spring (`rf_win::dock::grow::Resize`, in `grow_host.rs`), as it does when a notification arrives. With animations off
//! (the app's setting, or Windows') both happen at once, as before.
//!
//! THE KEYBOARD. Up and Down walk the notifications, Enter starts the program of the one under the cursor, Delete removes it (when
//! removing is offered), Escape closes, Tab visits the buttons.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::{Duration, Instant};

use futures::StreamExt;
use rf_ui::{Icon, IconName as L, tokens::icon};
use gpui::*;
use rf_ui::{FluentBuilder as _, h_flex, v_flex};
use rf_win::apps::App as AppEntry;
use rf_win::dock::IconSource;
use rf_win::dock::clock;
use rf_win::dock::panel::{self as geo, CloseCause};
use rf_win::dock::startapps;
use rf_win::toasts::listener::{self, Watch};
use rf_win::toasts::{self, Access, Group, Snapshot, Toast};

use super::cc_model::Words;
use super::icons::{self, IconCache};
use super::look::Env;
use super::notif_model::{self, Content, GROUP_H};
use super::notif_state;
use super::panel_parts::{self, Look};
use crate::glass_watch::{self, PopupGlass};
use crate::t;

/// The panel's width, logical px.
pub const WIDTH: f32 = notif_model::WIDTH;
/// A group's heading shows its program's icon at this size, logical px.
const ICON: f32 = 22.0;
/// Maximum number of notification app icons kept across hides so the GPU sprite atlas stays bounded.
const MAX_ICONS: usize = 64;
/// The x on a notification and the x on a program's heading, logical px: one size, so the two read as the same button, and its glyph
/// (half of it) is the 14 px of the panels' small icons. At 24 and 22 the glyph was 12 and 11 px, small to see and to hit.
const X_SIZE: f32 = 28.0;
/// How often the ages ("5 dk") are written again while the panel is open (they change at most once a minute).
const AGE_EVERY: Duration = Duration::from_secs(20);

/// Cache key for a notification app icon at a given physical pixel size, in the dark theme or the light one.
fn icon_key(app_id: &str, px_size: u32, dark: bool) -> String {
    format!("n:{app_id}@{px_size}@{dark}")
}

pub struct NotifView {
    hwnd: isize,
    popup: Option<PopupGlass>,
    _watch: Option<Task<()>>,
    /// On the screen or easing out (false while hidden: nothing is built, nothing is kept).
    shown: bool,
    closing: bool,
    anim: Option<(Instant, bool)>,
    focus: FocusHandle,
    stops: RefCell<HashMap<(&'static str, usize), FocusHandle>>,

    /// The reader; it exists only while the panel is open.
    live: Option<Watch>,
    _tasks: Vec<Task<()>>,
    /// What the last reading found (the user's texts: dropped when the panel is hidden).
    snapshot: Option<Snapshot>,
    /// Shared, so a frame of the list borrows the groups by reference instead of cloning them all.
    groups: std::rc::Rc<Vec<Group>>,
    /// The ids in the order they are drawn.
    order: Vec<u32>,
    /// The notification the keyboard is on.
    cursor: Option<u32>,
    scroll: ScrollHandle,
    icons: IconCache,
    /// The user's date pattern and AM / PM words, for the date of an old notification.
    date_pattern: String,
    am: String,
    pm: String,
    /// The height last given to the window (logical px).
    reported: f32,
    /// The notifications on their way out, each with the moment its own leaving starts and a generation token
    /// so an older fallback timer cannot clear a re-dismissed id (issue 5158).
    leaving: Vec<(u32, Instant, u64)>,
    leave_gen: u64,
    /// Windows' banners are off ("Do not disturb"), read when the panel opens and after each press of the mute button.
    muted: bool,
    /// Bumped on every open, hide and toggle so a stale background COM read cannot overwrite a newer state.
    mute_gen: u64,
    /// True while a `toggle_mute` COM call is in flight on the background executor.
    mute_busy: bool,
}

/// What is removed when a leaving has been shown.
#[derive(Clone)]
enum Gone {
    One(u32),
    Group(Vec<u32>),
    All,
}

impl NotifView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        NotifView {
            hwnd: crate::look::window::hwnd_of(window),
            popup: None,
            _watch: None,
            shown: false,
            closing: false,
            anim: None,
            focus: cx.focus_handle(),
            stops: RefCell::new(HashMap::new()),
            live: None,
            _tasks: Vec::new(),
            snapshot: None,
            groups: std::rc::Rc::new(Vec::new()),
            order: Vec::new(),
            cursor: None,
            scroll: ScrollHandle::new(),
            icons: IconCache::default(),
            date_pattern: "dd.MM.yyyy".into(),
            am: "AM".into(),
            pm: "PM".into(),
            reported: 0.0,
            leaving: Vec::new(),
            leave_gen: 0,
            muted: false,
            mute_gen: 0,
            mute_busy: false,
        }
    }

    fn stop(&self, key: &'static str, i: usize, cx: &mut Context<Self>) -> FocusHandle {
        self.stops.borrow_mut().entry((key, i)).or_insert_with(|| cx.focus_handle().tab_stop(true)).clone()
    }

    // ------------------------------------------------------------------ what is shown

    fn content(&self, cx: &App) -> Content {
        match &self.snapshot {
            None => Content::Loading { items: notif_state::last_count(cx) },
            Some(s) if !s.access.may_read() => Content::NoAccess,
            Some(s) if s.toasts.is_empty() => Content::Empty,
            Some(s) => Content::List { groups: self.groups.len(), items: s.toasts.len() },
        }
    }

    /// The window's height now, logical px.
    pub fn height(&self, cx: &App) -> f32 {
        notif_model::height(self.content(cx))
    }

    fn refit(&mut self, cx: &mut Context<Self>) {
        if !self.shown {
            return;
        }
        let h = self.height(cx);
        if (h - self.reported).abs() > 0.5 {
            self.reported = h;
            super::panel::relayout_sized(super::panel::NOTIFICATIONS, (WIDTH, h), cx);
        }
    }

    /// Whether the x and "clear all" are offered (for the keyboard and clicks, outside drawing: `render` has its own answer from the
    /// snapshot it draws).
    fn can_remove(&self) -> bool {
        self.snapshot.as_ref().is_some_and(Snapshot::removal_offered)
    }

    // ------------------------------------------------------------------ opening and closing (called by panel.rs)

    /// About to be shown: start the reader and begin easing in.
    pub fn on_open(&mut self, _dark: bool, _window: &mut Window, cx: &mut Context<Self>) {
        self.shown = true;
        self.closing = false;
        self.anim = Some((Instant::now(), true));
        self.snapshot = None;
        self.groups = std::rc::Rc::new(Vec::new());
        self.order.clear();
        self.cursor = None;
        self.mute_busy = false;
        self.mute_gen = self.mute_gen.wrapping_add(1);
        let mute_gen = self.mute_gen;
        cx.spawn(async move |this, cx| {
            let muted = cx.background_executor().spawn(async { !rf_win::toasts::mute::banners_enabled() }).await;
            let _ = this.update(cx, |me, cx| {
                if me.shown && me.mute_gen == mute_gen && !me.mute_busy {
                    me.muted = muted;
                    cx.notify();
                }
            });
        })
        .detach();
        let f = clock::system_formats();
        (self.date_pattern, self.am, self.pm) = (f.date, f.am, f.pm);
        self.reported = self.height(cx);
        self.start_live(cx);
        notif_state::panel_open(true, cx);
        cx.notify();
    }

    /// The button was pressed again while the panel was shrinking back into its island (`grow_host.rs`): the motion turns round and the
    /// panel is open again as it was (its reader never stopped).
    pub fn on_reopen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.shown = true;
        self.closing = false;
        self.anim = None;
        window.focus(&self.focus, cx);
        cx.notify();
    }

    pub fn on_shown(&mut self, dark: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.popup.is_none() && self.shown {
            // an island growing into this panel: its glass is a shape in the window that the growth moves (grow_host.rs)
            self.popup = Some(match super::grow_host::shape_for_attach(super::panel::NOTIFICATIONS, cx) {
                Some((shape, radius)) => PopupGlass::start_dock_panel_shaped(self.hwnd, dark, shape, radius),
                None => PopupGlass::start_island_panel(self.hwnd, dark),
            });
            self._watch = Some(glass_watch::watch(cx, |this: &mut Self| this.popup.as_mut()));
        }
        window.focus(&self.focus, cx);
        cx.notify();
    }

    pub fn on_close(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.closing = true;
        self.anim = Some((Instant::now(), false));
        cx.notify();
    }

    /// Hidden: the glass comes off, the reader ends and the user's texts are dropped. The count was told to the dot at each reading.
    pub fn on_hidden(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let (scale, dark) = cx.try_global::<Env>().map_or((1.0, true), |e| (e.scale, e.dark));
        let px_size = (ICON * scale.max(1.0)).ceil() as u32;
        let keep: HashSet<String> = self
            .groups
            .iter()
            .filter(|g| !g.app_id.is_empty())
            .map(|g| icon_key(&g.app_id, px_size, dark))
            .collect();
        self.shown = false;
        self.anim = None;
        self.popup = None;
        self._watch = None;
        self.live = None;
        self._tasks.clear();
        self.snapshot = None;
        self.groups = std::rc::Rc::new(Vec::new());
        self.order = Vec::new();
        self.cursor = None;
        self.leaving.clear();
        self.mute_busy = false;
        self.mute_gen = self.mute_gen.wrapping_add(1);
        // keep only active groups' icons at the current scale (capped) and retire evicted pictures from GPUI's atlas
        let evicted = self.icons.prune_returning(MAX_ICONS, |k| keep.contains(k));
        super::tray_strip::retire(evicted, cx);
        notif_state::panel_open(false, cx);
        cx.notify();
    }

    fn start_live(&mut self, cx: &mut Context<Self>) {
        let (tx, mut rx) = futures::channel::mpsc::unbounded::<Snapshot>();
        self.live = Some(listener::watch(toasts::POLL_EVERY, move |s| {
            let _ = tx.unbounded_send(s.clone());
        }));
        let events = cx.spawn(async move |this, cx| {
            while let Some(s) = rx.next().await {
                if this.update(cx, |me, cx| me.apply(s, cx)).is_err() {
                    break;
                }
            }
        });
        // the ages are written again now and then (a reading that finds the same list tells nobody)
        let ages = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(AGE_EVERY).await;
                if this.update(cx, |me, cx| if me.shown { cx.notify() }).is_err() {
                    break;
                }
            }
        });
        self._tasks = vec![events, ages];
    }

    /// A reading arrived. A list that differs in nothing from the one shown redraws nothing.
    fn apply(&mut self, snap: Snapshot, cx: &mut Context<Self>) {
        if !self.shown {
            return;
        }
        let same = self.snapshot.as_ref().is_some_and(|old| old.access == snap.access && old.remove_refused == snap.remove_refused && toasts::diff(&old.toasts, &snap.toasts).is_empty());
        if same {
            return;
        }
        let prev_keys: Vec<String> = self
            .snapshot
            .as_ref()
            .map(|old| self.groups.iter().filter_map(|g| g.items.first().map(|&i| toasts::group_key(&old.toasts[i]))).collect())
            .unwrap_or_default();
        let prev_ids: HashSet<u32> = self.snapshot.as_ref().map(|old| old.toasts.iter().map(|t| t.id).collect()).unwrap_or_default();
        let raw_groups = toasts::group(&snap.toasts);
        let groups = notif_model::keep_group_order(&prev_keys, &prev_ids, &snap.toasts, raw_groups);
        let order = toasts::draw_order(&snap.toasts, &groups);
        self.cursor = toasts::keep_cursor(&self.order, self.cursor, &order);
        notif_state::told_by_panel(snap.access, snap.toasts.len(), cx);
        // (a notification that left and is no longer listed is done with)
        self.leaving.retain(|(id, _, _)| snap.toasts.iter().any(|t| t.id == *id));
        self.groups = std::rc::Rc::new(groups);
        self.order = order;
        self.snapshot = Some(snap);
        self.refit(cx);
        cx.notify();
    }

    // ------------------------------------------------------------------ doing things (each is the user's own click or key)

    fn live_now(&self) -> bool {
        self.shown && !self.closing
    }

    /// Starts the program of a notification and puts the panel away.
    fn open_app(&mut self, id: u32, cx: &mut Context<Self>) {
        if !self.live_now() {
            return;
        }
        // (one that is on its way out is not there to be clicked)
        if self.is_leaving(id) {
            return;
        }
        let Some(t) = self.snapshot.as_ref().and_then(|s| s.toasts.iter().find(|t| t.id == id)) else { return };
        if t.app_id.trim().is_empty() {
            return;
        }
        let app = AppEntry { name: t.app.clone(), id: t.app_id.clone() };
        let remove_after = self.can_remove();
        self.closing = true;
        cx.background_executor()
            .spawn(async move {
                // Run the notification's own activation (protocol URI, CustomActivator, or packaged launch args) before removing
                // it from Windows' database so its XML payload is still readable (issues 6479, 6481). When it has no launch
                // action of its own, fall back to focusing a running window or starting the app (so Chrome does not open an
                // extra blank tab for notifications without an activator).
                if !rf_win::toasts::activate::activate_toast(id, &app.id) {
                    let groups = rf_win::dock::identity::running_groups();
                    if let Some(hwnd) = window_of(&groups, &app.id) {
                        rf_win::dock::launch::activate(hwnd);
                    } else if let Err(e) = startapps::launch(&app) {
                        log::debug!("notifications: a program could not be started: {e:#}");
                    }
                }
                if remove_after {
                    rf_win::toasts::listener::remove_one(id);
                }
            })
            .detach();
        cx.defer(|cx| super::panel::close(CloseCause::Chosen, cx));
    }

    fn remove(&mut self, id: u32, cx: &mut Context<Self>) {
        if self.live_now() && self.can_remove() && !self.is_leaving(id) {
            self.leave(vec![id], Gone::One(id), cx);
        }
    }

    /// The mute button: Windows' own "Do not disturb" (banners and sounds off; the notifications still collect in the list).
    fn toggle_mute(&mut self, cx: &mut Context<Self>) {
        if !self.live_now() || self.mute_busy {
            return;
        }
        self.mute_busy = true;
        self.mute_gen = self.mute_gen.wrapping_add(1);
        let mute_gen = self.mute_gen;
        let banners_on = self.muted;
        cx.spawn(async move |this, cx| {
            let muted = cx
                .background_executor()
                .spawn(async move {
                    if !rf_win::toasts::mute::set_banners_enabled(banners_on) {
                        log::warn!("notifications: the \"do not disturb\" value could not be changed");
                    }
                    !rf_win::toasts::mute::banners_enabled()
                })
                .await;
            let _ = this.update(cx, |me, cx| {
                if me.mute_gen == mute_gen {
                    me.mute_busy = false;
                    me.muted = muted;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn clear_all(&mut self, cx: &mut Context<Self>) {
        if self.live_now() && self.can_remove() {
            // (in the order they are drawn: from the top down)
            let ids: Vec<u32> = self.order.iter().copied().filter(|id| !self.is_leaving(*id)).collect();
            self.leave(ids, Gone::All, cx);
        }
    }

    fn remove_group(&mut self, ids: Vec<u32>, cx: &mut Context<Self>) {
        if !self.live_now() || !self.can_remove() {
            return;
        }
        let ids: Vec<u32> = ids.into_iter().filter(|id| !self.is_leaving(*id)).collect();
        if !ids.is_empty() {
            self.leave(ids.clone(), Gone::Group(ids), cx);
        }
    }

    fn is_leaving(&self, id: u32) -> bool {
        self.leaving.iter().any(|(l, _, _)| *l == id)
    }

    /// Ask Windows to remove `ids` immediately while they animate out, keeping them hidden until confirmed or `LEAVE_HOLD_MS`
    /// elapses (issue 5158). A generation token ensures an older timer cannot clear a later dismissal of the same id.
    fn leave(&mut self, ids: Vec<u32>, what: Gone, cx: &mut Context<Self>) {
        let ask = move |me: &Self| {
            if let Some(l) = &me.live {
                match what {
                    Gone::One(id) => l.remove(id),
                    Gone::Group(ref ids) => l.remove_many(ids.clone()),
                    Gone::All => l.clear(),
                }
            }
        };
        if !crate::settings::animations() || ids.is_empty() {
            ask(self);
            return;
        }
        self.leave_gen = self.leave_gen.wrapping_add(1);
        let leave_gen = self.leave_gen;
        let (now, n) = (Instant::now(), ids.len());
        for (i, id) in ids.iter().enumerate() {
            self.leaving.push((*id, now + Duration::from_millis(u64::from(notif_model::leave_delay(i, n))), leave_gen));
        }
        // Start Windows removal immediately alongside the animation instead of waiting behind it.
        ask(self);
        let hold = Duration::from_millis(u64::from(notif_model::leave_total(n) + notif_model::LEAVE_HOLD_MS));
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(hold).await;
            // (still listed: it was not removed, so it is shown again)
            let _ = this.update(cx, |me, cx| {
                let before = me.leaving.len();
                me.leaving.retain(|(id, _, g)| !(*g == leave_gen && ids.contains(id)));
                if me.leaving.len() != before {
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    /// How a notification is drawn at this moment: its opacity, horizontal slide, whether its leaving is still moving,
    /// and whether it has finished leaving and should collapse out of layout.
    fn leave_state(&self, id: u32, now: Instant) -> (f32, f32, bool, bool) {
        let Some((_, start, _)) = self.leaving.iter().find(|(l, _, _)| *l == id) else { return (1.0, 0.0, false, false) };
        let since = if now >= *start { now.duration_since(*start).as_millis() as i64 } else { -(start.duration_since(now).as_millis() as i64) };
        let (alpha, slide) = notif_model::leave_frame(since);
        (alpha, slide, since < i64::from(notif_model::LEAVE_MS), notif_model::is_hidden_leaving(since))
    }

    fn open_privacy(&mut self, cx: &mut Context<Self>) {
        if !self.live_now() {
            return;
        }
        self.closing = true;
        panel_parts::open_uri(toasts::PRIVACY_PAGE);
        cx.defer(|cx| super::panel::close(CloseCause::Chosen, cx));
    }

    fn move_cursor(&mut self, down: bool, cx: &mut Context<Self>) {
        let Some(next) = notif_model::step_cursor(&self.order, self.cursor, down) else { return };
        self.cursor = Some(next);
        if let Some(s) = &self.snapshot
            && let Some(child) = notif_model::child_index(&self.groups, &s.toasts, next)
        {
            self.scroll.scroll_to_item(child);
        }
        cx.notify();
    }

    // ------------------------------------------------------------------ drawing the parts

    /// A program's picture at `logical` px, a first-letter box until it has arrived.
    fn picture(&mut self, app_id: &str, name: &str, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let (scale, dark) = cx.try_global::<Env>().map_or((1.0, true), |e| (e.scale, e.dark));
        let px_size = (ICON * scale.max(1.0)).ceil() as u32;
        let key = icon_key(app_id, px_size, dark);
        if !app_id.is_empty() {
            if let Some(img) = self.icons.get(&key) {
                return gpui::img(img).size(px(ICON)).into_any_element();
            }
            if self.icons.start_loading(&key, Instant::now()) {
                let (k, src) = (key.clone(), IconSource::Packaged(app_id.to_string()));
                cx.spawn(async move |this, cx| {
                    let srcs = vec![src];
                    let bgra = cx.background_executor().spawn(async move { icons::load_bgra(&srcs, px_size) }).await;
                    let retry = this.update(cx, |me, cx| {
                        let retry = me.icons.finish(&k, bgra.and_then(icons::to_image), Instant::now());
                        cx.notify();
                        retry
                    });
                    if matches!(retry, Ok(true)) {
                        cx.background_executor().timer(icons::RETRY_AFTER).await;
                        let _ = this.update(cx, |_, cx| cx.notify());
                    }
                })
                .detach();
            }
        }
        div()
            .size(px(ICON))
            .flex_shrink_0()
            .rounded(px(ICON * 0.24))
            .bg(look.pal.placeholder_fill().hsla())
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(ICON * 0.5))
            .child(super::plan::initial(name))
            .into_any_element()
    }

    /// The date of an old notification in the user's own format.
    fn date_text(&self, created: i64) -> String {
        toasts::local_clock(created).map(|t| clock::format_pattern(&self.date_pattern, &t, &self.am, &self.pm)).unwrap_or_default()
    }

    /// `removable` comes from the snapshot being drawn (which `render` has taken out of `self` for the drawing: asking `self` here would
    /// always say no and the x would never be drawn).
    fn render_item(&self, t: &Toast, removable: bool, (now, today): (i64, i64), look: &Look, words: Words, cx: &mut Context<Self>) -> AnyElement {
        let id = t.id;
        let selected = self.cursor == Some(id);
        let (hover, pressed, ring) = (look.pal.hover_fill().hsla(), look.pal.pressed_fill().hsla(), look.accent);
        let secondary = look.pal.text_secondary().hsla();
        // (a notification Windows gave no time has no age; it is not "1 January 1970")
        let when = toasts::age_of(t.created, now, today, || toasts::local_day(t.created)).map(|age| notif_model::time_text(age, &self.date_text(t.created), words)).unwrap_or_default();
        let x = panel_parts::round_button(("notif-x", id as usize), L::X, X_SIZE, look, None, Some(t!("Bu bildirimi kaldır")), true)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |this, _, _, cx| {
                // (the click is the x's: the row under it must not start the program)
                cx.stop_propagation();
                this.remove(id, cx);
            }));
        let body = toasts::body_lines(&t.body);
        let item_label = if t.title.trim().is_empty() { body.clone() } else { t.title.clone() };
        let (alpha, slide, _, _) = self.leave_state(id, Instant::now());
        rf_ui::a11y::list_item(h_flex().id(("notif", id as usize)), item_label, selected)
            .group("notif-row")
            .w_full()
            .flex_shrink_0()
            // (on its way out: it slides to the side and fades)
            .when(alpha < 1.0 || slide > 0.0, |d| d.relative().left(px(slide)).opacity(alpha))
            .px(px(10.))
            .py(px(8.))
            .gap(px(8.))
            .items_start()
            .rounded(px(10.))
            .border_2()
            .border_color(if selected { ring } else { transparent_black() })
            .bg(look.pal.field_fill().hsla())
            .cursor_pointer()
            .hover(move |s| s.bg(hover))
            .active(move |s| s.bg(pressed))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(2.))
                    .child(
                        h_flex()
                            .gap(px(8.))
                            .items_baseline()
                            .child(div().flex_1().min_w_0().truncate().text_sm().font_weight(FontWeight::SEMIBOLD).child(t.title.clone()))
                            .child(div().flex_shrink_0().text_xs().text_color(secondary).child(when)),
                    )
                    .when(!body.is_empty(), |d| d.child(div().w_full().line_clamp(3).text_ellipsis().text_xs().text_color(secondary).child(body))),
            )
            .when(removable, |d| d.child(div().flex_shrink_0().opacity(if selected { 1.0 } else { 0.0 }).group_hover("notif-row", |s| s.opacity(1.0)).child(x)))
            .on_click(cx.listener(move |this, _, _, cx| this.open_app(id, cx)))
            .into_any_element()
    }

    fn render_list(&mut self, snap: &Snapshot, removable: bool, look: &Look, words: Words, cx: &mut Context<Self>) -> AnyElement {
        let (now, secondary) = (toasts::now_unix(), look.pal.text_secondary().hsla());
        let today = toasts::local_day(now);
        let groups = self.groups.clone();
        let mut column = v_flex().id("notif-list").w_full().flex_1().min_h_0().gap(px(notif_model::GAP)).overflow_y_scroll().track_scroll(&self.scroll);
        let at = Instant::now();
        for (gi, g) in groups.iter().enumerate() {
            let visible_items: Vec<usize> = g.items.iter().copied().filter(|&i| !self.leave_state(snap.toasts[i].id, at).3).collect();
            if visible_items.is_empty() {
                continue;
            }
            let name = if g.app.trim().is_empty() { notif_model::unknown_app(words).to_string() } else { g.app.clone() };
            let picture = self.picture(&g.app_id, &name, look, cx);
            let group_ids: Vec<u32> = g.items.iter().map(|&i| snap.toasts[i].id).collect();
            // (a program's heading goes with the last of its notifications)
            let heading = visible_items.iter().map(|&i| self.leave_state(snap.toasts[i].id, at).0).fold(0.0f32, f32::max);
            let group_x = panel_parts::round_button(("notif-group-x", gi), L::X, X_SIZE, look, None, Some(t!("Bu uygulamanın bildirimlerini temizle")), true)
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.remove_group(group_ids.clone(), cx);
                }));
            column = column.child(
                h_flex()
                    .id(("notif-group", gi))
                    .group("notif-group-head")
                    .h(px(GROUP_H))
                    .flex_shrink_0()
                    .when(heading < 1.0, |d| d.opacity(heading))
                    .px(px(6.))
                    .gap(px(8.))
                    .items_center()
                    .child(picture)
                    .child(div().flex_1().min_w_0().truncate().text_sm().font_weight(FontWeight::SEMIBOLD).text_color(secondary).child(name))
                    .when(removable, |d| d.child(div().flex_shrink_0().opacity(0.0).group_hover("notif-group-head", |s| s.opacity(1.0)).child(group_x))),
            );
            for i in visible_items {
                column = column.child(self.render_item(&snap.toasts[i], removable, (now, today), look, words, cx));
            }
        }
        column.into_any_element()
    }

    fn render_header(&self, look: &Look, show_clear: bool, cx: &mut Context<Self>) -> AnyElement {
        let focus = self.stop("notif-clear", 0, cx);
        let mute_focus = self.stop("notif-mute", 0, cx);
        let muted = self.muted;
        let (hover, pressed, ring) = (look.pal.hover_fill().hsla(), look.pal.pressed_fill().hsla(), look.accent);
        h_flex()
            .h(px(notif_model::HEADER_H))
            .flex_shrink_0()
            .items_center()
            .px(px(4.))
            .child(div().flex_1().min_w_0().truncate().text_size(px(16.)).font_weight(FontWeight::SEMIBOLD).child(t!("Bildirimler")))
            .child(
                rf_ui::a11y::toggle_button(div().id("notif-mute"), t!("Rahatsız etmeyin"), muted)
                    .h(px(30.))
                    .px(px(10.))
                    .mr(px(4.))
                    .flex()
                    .items_center()
                    .rounded(px(8.))
                    .border_2()
                    .border_color(transparent_black())
                    .cursor_pointer()
                    .text_sm()
                    .track_focus(&mute_focus)
                    .focus_visible(move |s| s.border_color(ring))
                    .hover(move |s| s.bg(hover))
                    .active(move |s| s.bg(pressed))
                    .tooltip(|_, cx| rf_ui::tooltip::label(t!("Rahatsız etmeyin"), cx))
                    // only the bell: crossed out while the notifications are muted
                    .child(Icon::new(if muted { L::BellOff } else { L::Bell }).size(icon::MD))
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_mute(cx))),
            )
            .when(show_clear, |d| {
                d.child(
                    rf_ui::a11y::button(div().id("notif-clear"), t!("Tümünü temizle"))
                        .h(px(30.))
                        .px(px(10.))
                        .flex()
                        .items_center()
                        .rounded(px(8.))
                        .border_2()
                        .border_color(transparent_black())
                        .cursor_pointer()
                        .text_sm()
                        .track_focus(&focus)
                        .focus_visible(move |s| s.border_color(ring))
                        .hover(move |s| s.bg(hover))
                        .active(move |s| s.bg(pressed))
                        .child(t!("Tümünü temizle"))
                        .on_click(cx.listener(|this, _, _, cx| this.clear_all(cx))),
                )
            })
            .into_any_element()
    }

    fn render_message(&self, look: &Look, words: Words, access: Option<Access>, cx: &mut Context<Self>) -> AnyElement {
        let secondary = look.pal.text_secondary().hsla();
        let Some(a) = access else {
            // no notification
            return v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .gap(px(8.))
                .child(Icon::new(L::Bell).size(px(28.)).text_color(secondary))
                .child(div().text_sm().text_color(secondary).child(t!("Bildirim yok")))
                .into_any_element();
        };
        let focus = self.stop("notif-privacy", 0, cx);
        let (hover, pressed, ring) = (look.pal.hover_fill().hsla(), look.pal.pressed_fill().hsla(), look.accent);
        v_flex()
            .flex_1()
            .items_center()
            .justify_center()
            .gap(px(12.))
            .px(px(12.))
            .child(div().text_sm().text_center().text_color(secondary).child(notif_model::access_line(a, words)))
            .child(
                rf_ui::a11y::button(div().id("notif-privacy"), t!("Bildirim ayarlarını aç"))
                    .h(px(34.))
                    .px(px(14.))
                    .flex()
                    .items_center()
                    .rounded(px(10.))
                    .border_2()
                    .border_color(transparent_black())
                    .bg(look.pal.field_fill().hsla())
                    .cursor_pointer()
                    .text_sm()
                    .track_focus(&focus)
                    .focus_visible(move |s| s.border_color(ring))
                    .hover(move |s| s.bg(hover))
                    .active(move |s| s.bg(pressed))
                    .child(t!("Bildirim ayarlarını aç"))
                    .on_click(cx.listener(|this, _, _, cx| this.open_privacy(cx))),
            )
            .into_any_element()
    }
}

impl Render for NotifView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // hidden: nothing to build, nothing of the user's is held
        if !self.shown {
            return div().size_full().into_any_element();
        }
        let pal = super::panel::palette(cx);
        let look = Look::of(pal);
        let words = Words::current();
        // The island's glass is growing into this panel (`grow_host.rs`): the motion decides what is seen, the 120 ms easing stays out of it.
        let grown = super::grow_host::view_frame(super::panel::NOTIFICATIONS, window, cx);
        let fill = glass_watch::dock_panel_fill(look.dark, grown.map_or_else(|| self.popup.as_ref().is_none_or(|g| g.fallback()), |g| g.plain));
        let frame = match (self.anim, grown) {
            (_, Some(_)) | (None, None) => geo::Frame { opacity: 1.0, drop_px: 0.0, done: true },
            (Some((t, opening)), None) => geo::frame(t.elapsed().as_millis() as u32, opening, crate::settings::animations()),
        };
        let now = Instant::now();
        let leaving = self.leaving.iter().any(|(id, _, _)| self.leave_state(*id, now).2);
        if !frame.done || grown.is_some_and(|g| g.moving) || leaving {
            window.request_animation_frame();
        }

        // (the snapshot is taken out for the drawing, which needs `self` for the pictures, and put back)
        let snap = self.snapshot.take();
        // (one answer for the header's "clear all" and every row's x, from the snapshot in hand)
        let removable = snap.as_ref().is_some_and(Snapshot::removal_offered);
        let header = self.render_header(&look, removable, cx);
        let content = match &snap {
            None => {
                let secondary = look.pal.text_secondary().hsla();
                v_flex()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .gap(px(8.))
                    .child(Icon::new(L::Bell).size(px(28.)).text_color(secondary))
                    .child(div().text_sm().text_color(secondary).child(t!("Yükleniyor…")))
                    .into_any_element()
            }
            Some(s) if !s.access.may_read() => self.render_message(&look, words, Some(s.access), cx),
            Some(s) if s.toasts.is_empty() => self.render_message(&look, words, None, cx),
            Some(s) => self.render_list(s, removable, &look, words, cx),
        };
        self.snapshot = snap;

        let body = v_flex().size_full().p(px(notif_model::PAD)).gap(px(notif_model::GAP)).opacity(frame.opacity).mt(px(frame.drop_px)).child(header).child(content);
        let font = super::host::dock_font(cx);
        div()
            .id("notifications-panel")
            .relative()
            .size_full()
            .when_some(font, |d, f| d.font_family(f))
            .when(grown.is_none(), |d| d.bg(fill))
            .children(grown.map(|g| super::grow_view::wash(&g, fill)))
            .children(grown.and_then(|g| super::grow_view::hairline(&g, look.pal)))
            .text_color(look.pal.text().hsla())
            .text_size(px(13.))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| match ev.keystroke.key.as_str() {
                "escape" => {
                    cx.stop_propagation();
                    cx.defer(|cx| super::panel::close(CloseCause::Escape, cx));
                }
                "tab" => {
                    cx.stop_propagation();
                    if ev.keystroke.modifiers.shift {
                        window.focus_prev(cx);
                    } else {
                        window.focus_next(cx);
                    }
                }
                "down" | "up" => {
                    cx.stop_propagation();
                    this.move_cursor(ev.keystroke.key == "down", cx);
                }
                "enter" => {
                    if let Some(id) = this.cursor {
                        cx.stop_propagation();
                        this.open_app(id, cx);
                    }
                }
                "delete" | "backspace" => {
                    if let Some(id) = this.cursor {
                        cx.stop_propagation();
                        this.remove(id, cx);
                    }
                }
                _ => {}
            }))
            .child(match grown {
                Some(g) => super::grow_view::body(&g, body).into_any_element(),
                None => body.into_any_element(),
            })
            .into_any_element()
    }
}

/// The window to bring forward for a notification of `app_id`: the first (frontmost) window of the running app with that id.
fn window_of(groups: &[(String, Vec<rf_win::tasklist::Task>)], app_id: &str) -> Option<isize> {
    let id = app_id.trim();
    groups.iter().find(|(g, _)| g.eq_ignore_ascii_case(id)).and_then(|(_, tasks)| tasks.first()).map(|t| t.hwnd)
}

#[cfg(test)]
mod open_tests {
    use super::window_of;
    use rf_win::tasklist::Task;

    fn task(hwnd: isize) -> Task {
        Task { hwnd, title: String::new(), pid: 1, exe: None, app_id: None, minimized: false, relaunch: None }
    }

    #[test]
    fn a_notification_brings_its_running_app_forward_and_starts_it_only_when_none_runs() {
        let groups = vec![("Chrome".to_string(), vec![task(7), task(8)]), ("Discord".to_string(), vec![task(9)])];
        assert_eq!(window_of(&groups, "chrome"), Some(7), "the frontmost window of the app, id in any case");
        assert_eq!(window_of(&groups, "Spotify"), None, "not running: started");
        assert_eq!(window_of(&[("Chrome".to_string(), Vec::new())], "Chrome"), None);
    }
}
