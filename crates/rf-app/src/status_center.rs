//! Status Center: in-app progress for copy/move/delete with cancel (Files' "StatusCenter").
//! Work runs on its own thread; progress is throttled before it reaches the UI.

use crate::t;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::collections::HashSet;
use std::time::{Duration, Instant};

use futures::StreamExt;
use futures::channel::mpsc;
use rf_ui::{Icon, IconName as L, scrollable, tokens::{icon, scroll, space, typography}};
use gpui::*;
use rf_ui::look::Popup;
use rf_core::transfer::{self as xfer, OpStats, Outcome, Pace, Stage};
use rf_ui::{FluentBuilder as _, h_flex, v_flex};
use rf_win::fileops::{self, ByteProgress, Tracker, Transfer};

use crate::theme::{self, Palette};
#[cfg(target_os = "linux")]
use crate::gpui_platform_windows;

/// Progress text is usually a file name. The verifying label is the one piece of words the engine sends there so only that label goes through translation (#4425).
fn progress_current(cur: String) -> String {
    if cur == rf_win::fastcopy::VERIFYING {
        t!("Doğrulanıyor…").to_string()
    } else {
        cur
    }
}

#[derive(Clone, PartialEq)]
pub enum OpPhase {
    Running,
    Done,
    Cancelled,
    Failed(String),
}

/// A button's label and what it does.
pub type ResultAction = (String, std::rc::Rc<dyn Fn(&mut App)>);

pub struct OpState {
    id: u64,
    title: String,
    total: u32,
    done: u32,
    current: Option<String>,
    phase: OpPhase,
    cancel: Arc<AtomicBool>,
    /// Our copy engine waits while set (the shell engine ignores it).
    paused: Arc<AtomicBool>,
    cloud_transfer: bool,
    /// The worker waits for an answer: a name that exists, a file in use.
    asking: Arc<AtomicBool>,
    started: Instant,
    /// A button on the finished operation (the folder organizer's "Geri al"), see [`set_result`].
    action: Option<ResultAction>,
    /// The button is there while the operation runs too ("İzle" on a video being downloaded), see [`set_live_action`].
    live: bool,
    /// When it ended (for how long its card stays).
    ended: Option<Instant>,
    /// Speed, time left and the pace chart, fed from the progress reports.
    stats: OpStats,
    /// Bytes done and in all, when the engine counts them (shared with the worker's tracker).
    bytes: Arc<ByteProgress>,
    /// What the status bar's strip says while it runs ("12 öğe kopyalanıyor: Belgeler"); the title when `None`.
    words: Option<String>,
    /// The names of the items it works on, for its card's tooltip when there are several (issue 296: "aaaa + 6 more" told
    /// which seven files only of the first).
    names: Vec<String>,
    /// How many items it works on: `names` keeps only the first [`NAMES_SHOWN`] of them, the ones its card can list.
    names_total: usize,
    /// The names the user left out ("Skip") when they were taken: the finished card says so (issue 8970).
    skipped: Vec<String>,
    /// The whole paths it copies or moves between: its title has only names (issue 5104).
    route: Route,
    /// The user sent its card / strip away (a failure stays up until then).
    dismissed: bool,
    /// Its card is folded to a one-line pill.
    collapsed: bool,
    /// Names that already exist, waiting for an answer.
    question: Option<Question>,
    /// The window that issued a paste, even if focus moved while reading the clipboard (issue 1814).
    paste_window: Option<AnyWindowHandle>,
    /// A folder the finished card offers to open.
    open_dest: Option<std::path::PathBuf>,
    /// What the undo stack's top must hold for this operation to be undone from its card: a path it made.
    undo_mark: Option<Arc<std::sync::Mutex<Option<std::path::PathBuf>>>>,
}

/// A question from the copy engine. The strip, card, or dialog can answer it.
/// Whoever answers first takes the reply.
#[derive(Clone)]
pub struct Question {
    count: usize,
    /// What the dialog lists, kept for "Seç…" on the strip or a card (the dialog is not opened until then).
    list: Vec<rf_win::fastcopy::Conflict>,
    reply: std::rc::Rc<std::cell::RefCell<Option<crate::conflict_dialog::Reply>>>,
}

impl Question {
    /// Still waiting (the dialog may have answered it already).
    fn pending(&self) -> bool {
        self.reply.borrow().is_some()
    }
}

impl OpState {
    fn new(id: u64, title: String, cancel: Arc<AtomicBool>, paused: Arc<AtomicBool>, bytes: Arc<ByteProgress>) -> Self {
        Self {
            id,
            title,
            total: 0,
            done: 0,
            current: None,
            phase: OpPhase::Running,
            cancel,
            paused,
            cloud_transfer: false,
            asking: Default::default(),
            started: Instant::now(),
            action: None,
            live: false,
            ended: None,
            stats: OpStats::default(),
            bytes,
            words: None,
            names: Vec::new(),
            names_total: 0,
            skipped: Vec::new(),
            route: Route::default(),
            dismissed: false,
            collapsed: false,
            question: None,
            paste_window: None,
            open_dest: None,
            undo_mark: None,
        }
    }

    fn secs(&self) -> f64 {
        self.started.elapsed().as_secs_f64()
    }
}

pub struct Ops {
    ops: Vec<OpState>,
    next: u64,
    pub open: bool,
    /// A failure the user has not looked at yet (the button turns red until opened).
    unseen_failure: bool,
    /// The window whose button opened the flyout (it is anchored there).
    owner: Option<AnyWindowHandle>,
    /// The Acrylic popup could not be opened: draw the flyout inside the window instead.
    in_window: bool,
    /// The bottom of the button the flyout opens under; `None`: the button of the shared address row.
    under: Option<Pixels>,
    /// When the popup closed itself (focus left it): a click on the button right after must
    /// not reopen it.
    auto_closed: Option<Instant>,
    /// Since when something has been running without a break (None = nothing runs).
    busy_since: Option<Instant>,
    /// The button's attention pulse: when it began, and which one it is (an animation restarts only under a new id).
    pulse: Option<(Instant, u64)>,
    pulse_count: u64,
    /// When the last of the running operations ended after a run long enough to be noticed (the ring closes and fades from here).
    all_done: Option<Instant>,
    /// Which pulse that was (the ring's fade is an animation under this id).
    done_epoch: u64,
    /// A once-a-second wake-up task is running (see [`keep_ticking`]).
    ticking: bool,
    /// The cards whose file-name list is open (clicked; issue 296).
    expanded: HashSet<u64>,
}

/// What [`Ops::glance`] says.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[cfg(any(windows, test))]
pub struct Glance {
    /// The newest running operation: its title and how far it is in percent (`None` before the first progress report).
    pub running: Option<(String, Option<u32>)>,
    /// The newest failed operation: its id (the same one is not news twice) and the reason.
    pub failed: Option<(u64, String)>,
}

/// How far an operation is in percent: by its bytes when its engine counts them (a big file, a download), else by its items.
/// (Discord, a HyperDownload torrent: the status bar said 0% at half way, as a download is one item until it ends; its card, which
/// goes by the bytes, said 55%.)
#[cfg(any(windows, test))]
fn percent_of(done: u32, total: u32, (bytes_done, bytes_total): (u64, u64)) -> Option<u32> {
    if bytes_total > 0 {
        return Some((u128::from(bytes_done.min(bytes_total)) * 100 / u128::from(bytes_total)) as u32);
    }
    (total > 0).then(|| (u64::from(done) * 100 / u64::from(total)).min(100) as u32)
}

/// The same as [`percent_of`], from 0 to 1: the status bar's strip, the cards' bars and the button's ring.
fn fraction_of(done: u32, total: u32, (bytes_done, bytes_total): (u64, u64)) -> Option<f32> {
    if bytes_total > 0 {
        return Some((bytes_done.min(bytes_total) as f64 / bytes_total as f64) as f32);
    }
    (total > 0).then(|| (done as f32 / total as f32).clamp(0.0, 1.0))
}

#[cfg(any(windows, test))]
fn glance_of(ops: &[OpState]) -> Glance {
    let running = ops.iter().rev().find(|o| o.phase == OpPhase::Running).map(|o| (o.title.clone(), percent_of(o.done, o.total, o.bytes.get()).map(|p| p.min(99))));
    let failed = ops.iter().rev().find_map(|o| match &o.phase {
        OpPhase::Failed(why) => Some((o.id, why.clone())),
        _ => None,
    });
    Glance { running, failed }
}

/// Finished operations kept in the list (Files keeps them until "Clear").
const HISTORY: usize = 30;

pub struct OpsGlobal(pub Entity<Ops>);
impl Global for OpsGlobal {}

enum Ev {
    Progress(u32, u32, Option<String>),
    /// The copy thread asks about names that already exist and waits for the reply.
    Ask(Vec<rf_win::fastcopy::Conflict>, crate::conflict_dialog::Reply),
    /// The work thread found items another program holds and waits for the "in use" window's answer (try again or not).
    InUse(Vec<std::path::PathBuf>, rf_win::fileops::Held, std::sync::mpsc::Sender<bool>),
    /// The copy thread found too little room in the folder (bytes needed, bytes free) and waits for the reply.
    NoRoom(std::path::PathBuf, u64, u64, std::sync::mpsc::Sender<rf_win::fileops::NoRoom>),
    /// The work is other than the card says (see `Tracker::retitle`).
    Title(String),
    /// The names answered with Skip.
    Skipped(Vec<String>),
    Done(Result<bool, String>),
}

impl Ops {
    pub fn new(_: &mut Context<Self>) -> Self {
        Self::blank()
    }

    fn blank() -> Self {
        Self { ops: Vec::new(), next: 1, open: false, unseen_failure: false, owner: None, in_window: false, under: None, auto_closed: None, busy_since: None, pulse: None, pulse_count: 0, all_done: None, done_epoch: 0, ticking: false, expanded: HashSet::new() }
    }

    /// Open or close the file-name list of operation `id` (clicked on its card, issue 296).
    pub(crate) fn toggle_expanded(&mut self, id: u64) {
        if !self.expanded.remove(&id) {
            self.expanded.insert(id);
        }
    }

    /// Whether the file-name list of operation `id` is open.
    pub(crate) fn is_expanded(&self, id: u64) -> bool {
        self.expanded.contains(&id)
    }

    pub fn toggle(&mut self, owner: AnyWindowHandle, cx: &mut Context<Self>) {
        if !self.open && self.auto_closed.is_some_and(|t| t.elapsed() < Duration::from_millis(350)) {
            // this click is what closed it (the popup lost focus to the button)
            self.auto_closed = None;
            return;
        }
        self.owner = Some(owner);
        self.open = !self.open;
        if self.open {
            self.drop_old(cx);
            self.unseen_failure = false;
            // the failures are in front of the user now: their strip / card is done
            for o in &mut self.ops {
                if matches!(o.phase, OpPhase::Failed(_)) {
                    o.dismissed = true;
                }
            }
        }
        cx.notify();
    }

    pub fn close(&mut self, cx: &mut Context<Self>) {
        if self.open {
            self.open = false;
            cx.notify();
        }
    }

    /// Takes away the finished operations that ended longer ago than Settings › Advanced › "Clear finished operations" allows
    /// (discussion 700: a rustyfiles that stays open for days kept every card).
    fn drop_old(&mut self, cx: &mut Context<Self>) {
        let hours = cx.global::<crate::settings::Settings>().status_clear_hours;
        if hours > 0 {
            let keep_for = Duration::from_secs(u64::from(hours) * 3600);
            self.ops.retain(|o| o.phase == OpPhase::Running || o.ended.is_none_or(|t| t.elapsed() < keep_for));
        }
    }

    fn clear_finished(&mut self, cx: &mut Context<Self>) {
        self.ops.retain(|o| o.phase == OpPhase::Running);
        self.unseen_failure = false;
        cx.notify();
    }

    /// What the card of job `id` says when all it was to work on was skipped, else `None` (issue 8970).
    pub fn all_skipped(&self, id: u64) -> Option<String> {
        self.ops.iter().find(|o| o.id == id).filter(|o| o.nothing_done()).map(|o| done_text(None, o.skipped.len(), true))
    }

    /// Title, outcome and duration of an operation (for the "finished" notification).
    pub fn summary(&self, id: u64) -> Option<(String, OpPhase, Duration)> {
        self.ops.iter().find(|o| o.id == id).map(|o| (o.title.clone(), o.phase.clone(), o.started.elapsed()))
    }

    /// The newest running operation for HyperIsland: its id, title and how far it is in percent (`None` before the first report).
    #[cfg(windows)]
    pub fn newest_running(&self) -> Option<(u64, String, Option<u32>)> {
        self.ops.iter().rev().find(|o| o.phase == OpPhase::Running).map(|o| (o.id, o.title.clone(), percent_of(o.done, o.total, o.bytes.get()).map(|p| p.min(99))))
    }

    pub fn running(&self) -> usize {
        self.ops.iter().filter(|o| o.phase == OpPhase::Running).count()
    }

    /// For a window that has no Status Center button of its own (the desktop): the newest running operation and the newest failure.
    #[cfg(any(windows, test))]
    pub fn glance(&self) -> Glance {
        glance_of(&self.ops)
    }

    /// What the taskbar buttons show: the running operations' progress, yellow when all are
    /// paused, red while a failure is unseen.
    fn taskbar(&self) -> rf_win::taskbar_progress::State {
        use rf_win::taskbar_progress::State;
        let run: Vec<&OpState> = self.ops.iter().filter(|o| o.phase == OpPhase::Running).collect();
        let Some(v) = self.overall() else { return State::None };
        if run.iter().all(|o| o.total == 0) {
            State::Busy
        } else if self.unseen_failure {
            State::Error(v)
        } else if run.iter().all(|o| o.paused.load(Ordering::Relaxed)) {
            State::Paused(v)
        } else {
            State::Normal(v)
        }
    }

    fn overall(&self) -> Option<f32> {
        let run: Vec<&OpState> = self.ops.iter().filter(|o| o.phase == OpPhase::Running).collect();
        if run.is_empty() {
            return None;
        }
        let f: f32 = run.iter().map(|o| fraction_of(o.done, o.total, o.bytes.get()).unwrap_or(0.0).min(0.99)).sum();
        Some(f / run.len() as f32)
    }

    /// An operation was added: the attention pulse, and a new run begins when nothing ran before.
    /// True when the caller must start the once-a-second wake-up (none runs yet).
    fn began(&mut self) -> bool {
        self.busy_since.get_or_insert_with(Instant::now);
        self.all_done = None;
        self.pulse_now();
        !std::mem::replace(&mut self.ticking, true)
    }

    /// Something runs that is not waiting: its speed and time left change by the clock, not only
    /// by progress reports (a disk that stops answering sends none).
    fn wants_tick(&self) -> bool {
        self.ops.iter().any(|o| o.phase == OpPhase::Running && !o.paused.load(Ordering::Relaxed))
    }

    /// Something runs that waits neither for Resume nor for an answer: the PC is kept awake for it.
    fn works(&self) -> bool {
        self.ops.iter().any(|o| o.phase == OpPhase::Running && !o.paused.load(Ordering::Relaxed) && !o.asking.load(Ordering::Relaxed))
    }

    /// An operation ended. When it was the last one of a run long enough to be noticed, the ring
    /// closes and fades and the button pulses once; a run that was over before anyone could see
    /// it leaves nothing behind.
    fn ended_one(&mut self) {
        if self.running() > 0 {
            return;
        }
        let long = self.busy_since.take().is_some_and(|t| t.elapsed() >= Duration::from_millis(xfer::CARD_APPEAR_MS));
        if long {
            self.all_done = Some(Instant::now());
            self.pulse_now();
            self.done_epoch = self.pulse_count;
        }
    }

    fn pulse_now(&mut self) {
        self.pulse_count += 1;
        self.pulse = Some((Instant::now(), self.pulse_count));
    }

    /// What the button's ring and pulse need: (something runs, the overall progress when any
    /// total is known, how long since the last run ended, the pulse's id and age in ms).
    fn ring_state(&self) -> RingState {
        let running = self.running() > 0;
        let known = self.ops.iter().any(|o| o.phase == OpPhase::Running && fraction_of(o.done, o.total, o.bytes.get()).is_some());
        RingState {
            running,
            fraction: if known { self.overall() } else { None },
            since_end_ms: if running { None } else { self.all_done.map(|t| t.elapsed().as_millis() as u64) },
            end_epoch: self.done_epoch,
            pulse: self.pulse.map(|(t, n)| (n, t.elapsed().as_millis() as u64)).filter(|&(_, ms)| ms < xfer::PULSE_MS),
        }
    }

    /// The operations as the strip and the cards see them, oldest first: the running ones, the
    /// ones that ended lately and the failures nobody has looked at.
    fn views(&self, visible: impl Fn(&OpState) -> bool) -> Vec<OpView> {
        self.ops
            .iter()
            .filter(|op| visible(op))
            .filter(|o| match &o.phase {
                OpPhase::Running => true,
                OpPhase::Failed(_) => !o.dismissed,
                _ => o.ended.is_some_and(|e| e.elapsed() < Duration::from_secs(10)),
            })
            .map(OpState::view)
            .collect()
    }

    pub(crate) fn views_for(&self, window: AnyWindowHandle, browsers: &[AnyWindowHandle]) -> Vec<OpView> {
        self.views(|op| shown_in(op.paste_window, window, browsers))
    }

    // The state changes below take no window or context so they can be tested; the methods after
    // them are the thin callers the buttons use.

    fn pause_toggled(&mut self, id: u64) {
        if let Some(op) = self.ops.iter_mut().find(|o| o.id == id && !o.cloud_transfer) {
            let now_paused = !op.paused.load(Ordering::Relaxed);
            op.paused.store(now_paused, Ordering::Relaxed);
            if now_paused {
                op.stats.pause();
            } else {
                let t = op.secs();
                op.stats.resume(t);
            }
        }
    }

    /// Stops operation `id`. Gives back the reply of the question it was waiting on, if any
    /// (answered "cancel" here), so the dialog showing it can be taken away.
    /// Whether the question of `id` is asked in the dialog right now.
    pub(crate) fn asked_in_dialog(&self, id: u64, cx: &App) -> bool {
        self.ops.iter().find(|o| o.id == id).and_then(|o| o.question.as_ref()).is_some_and(|q| crate::conflict_dialog::shows(&q.reply, cx))
    }

    fn cancelled(&mut self, id: u64) -> Option<std::rc::Rc<std::cell::RefCell<Option<crate::conflict_dialog::Reply>>>> {
        let op = self.ops.iter_mut().find(|o| o.id == id)?;
        op.cancel.store(true, Ordering::Relaxed);
        let q = op.question.take()?;
        let reply = q.reply.borrow_mut().take()?;
        let _ = reply.send(None);
        Some(q.reply)
    }

    fn dismissed(&mut self, id: u64) {
        if let Some(op) = self.ops.iter_mut().find(|o| o.id == id) {
            op.dismissed = true;
        }
        if !self.ops.iter().any(|o| matches!(o.phase, OpPhase::Failed(_)) && !o.dismissed) {
            self.unseen_failure = false;
        }
    }

    fn collapsed_toggled(&mut self, id: u64) {
        if let Some(op) = self.ops.iter_mut().find(|o| o.id == id) {
            op.collapsed = !op.collapsed;
        }
    }

    /// Answers operation `id`'s question for every name. Gives back the reply it took (the
    /// dialog showing it is taken away), or `None` when there was nothing to answer: no such
    /// operation, no question, or somebody answered first.
    fn answered(&mut self, id: u64, r: rf_win::fastcopy::Resolve) -> Option<std::rc::Rc<std::cell::RefCell<Option<crate::conflict_dialog::Reply>>>> {
        let q = self.ops.iter_mut().find(|o| o.id == id)?.question.take()?;
        let reply = q.reply.borrow_mut().take()?;
        let _ = reply.send(Some(vec![r; q.count]));
        Some(q.reply)
    }

    /// The item already there, when the question is about one item only: "Copy as…" on the strip gives the arriving one a name of
    /// the user's (discussion 1194).
    pub(crate) fn single_conflict(&self, id: u64) -> Option<std::path::PathBuf> {
        let q = self.ops.iter().find(|o| o.id == id)?.question.as_ref().filter(|q| q.pending())?;
        (q.count == 1).then(|| q.list.first().map(|c| c.dst.clone())).flatten()
    }

    /// The oldest question nobody has answered, and the window its paste began in.
    fn waiting_question(&self) -> Option<(Question, Option<AnyWindowHandle>)> {
        self.ops.iter().find_map(|o| o.question.clone().filter(Question::pending).map(|q| (q, o.paste_window)))
    }

    pub(crate) fn toggle_pause(&mut self, id: u64, cx: &mut Context<Self>) {
        self.pause_toggled(id);
        cx.notify();
    }

    pub(crate) fn cancel_op(&mut self, id: u64, cx: &mut Context<Self>) {
        if let Some(reply) = self.cancelled(id) {
            // (not now: the click that got us here may be in the window holding the dialog)
            cx.defer(move |cx| crate::conflict_dialog::dismiss_if(&reply, cx));
        }
        cx.notify();
    }

    /// Sends a card / strip away (a failure stays until this).
    pub(crate) fn dismiss(&mut self, id: u64, cx: &mut Context<Self>) {
        self.dismissed(id);
        cx.notify();
    }

    pub(crate) fn toggle_collapsed(&mut self, id: u64, cx: &mut Context<Self>) {
        self.collapsed_toggled(id);
        cx.notify();
    }

    /// The same answer for every name the copy asked about, from the strip or a card.
    pub(crate) fn answer(&mut self, id: u64, r: rf_win::fastcopy::Resolve, cx: &mut Context<Self>) {
        if let Some(reply) = self.answered(id, r) {
            // the dialog (if "Seç…" opened one) is answered by this: take it away
            cx.defer(move |cx| crate::conflict_dialog::dismiss_if(&reply, cx));
        }
        cx.notify();
    }

    /// "Seç…" on the strip or a card: the per-name dialog, in the window the click was in.
    pub(crate) fn choose_each(&mut self, id: u64, window: AnyWindowHandle, cx: &mut Context<Self>) {
        let Some(q) = self.ops.iter().find(|o| o.id == id).and_then(|o| o.question.clone()).filter(Question::pending) else { return };
        // (not now: the click is inside that window's update)
        cx.defer(move |cx| {
            // with every question in the dialog one is often open already, in another window: opening it here would answer that
            // one "cancel"
            if cx.global::<crate::settings::Settings>().conflict_in_dialog && crate::conflict_dialog::bring_forward(cx) {
                return;
            }
            crate::conflict_dialog::show_shared(q.list, q.reply, Some(window), cx)
        });
    }

    /// Opens the Status Center from a strip or card in `owner`.
    pub(crate) fn show_center(&mut self, owner: AnyWindowHandle, cx: &mut Context<Self>) {
        if !self.open {
            self.under = None;
            self.toggle(owner, cx);
        }
    }
}

/// What the Status Center button's ring and pulse are drawn from.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct RingState {
    pub running: bool,
    pub fraction: Option<f32>,
    pub since_end_ms: Option<u64>,
    /// The id of the run that ended (its fade is an animation under it).
    pub end_epoch: u64,
    /// The pulse's id and how many milliseconds old it is.
    pub pulse: Option<(u64, u64)>,
}

/// An operation as the views draw it: copied out of [`Ops`] so they hold nothing of it.
pub(crate) struct OpView {
    pub id: u64,
    /// The strip's sentence ("12 öğe kopyalanıyor: Belgeler"), the title when there is no better one.
    pub words: String,
    pub title: String,
    pub current: Option<String>,
    pub phase: OpPhase,
    /// `None` while the total is unknown.
    pub frac: Option<f32>,
    /// Bytes done and in all, when the engine counts them.
    pub bytes: Option<(u64, u64)>,
    pub pace: Pace,
    /// The last minute's speed, 0 ..= 1 a bar.
    pub bars: Vec<f32>,
    pub paused: bool,
    pub cloud_transfer: bool,
    pub folder_conflict: bool,
    /// Names waiting for an answer: how many.
    pub question: Option<usize>,
    pub stage: Stage,
    pub collapsed: bool,
    pub open_dest: Option<std::path::PathBuf>,
    pub can_undo: bool,
    pub action: Option<ResultAction>,
    pub brief: xfer::Brief,
    /// How long it ran, once it has ended.
    pub took_ms: Option<u64>,
    /// How many taken names the user skipped.
    pub skipped: usize,
    /// Everything was skipped.
    pub nothing_done: bool,
}

impl OpState {
    fn view(&self) -> OpView {
        let running = self.phase == OpPhase::Running;
        let paused = running && self.paused.load(Ordering::Relaxed);
        let b = self.bytes.get();
        let outcome = match &self.phase {
            OpPhase::Running => None,
            OpPhase::Done => Some(Outcome::Done),
            OpPhase::Cancelled => Some(Outcome::Cancelled),
            OpPhase::Failed(_) => Some(Outcome::Failed),
        };
        let ran_ms = self.ended.unwrap_or_else(Instant::now).duration_since(self.started).as_millis() as u64;
        let since_end_ms = self.ended.map_or(0, |e| e.elapsed().as_millis() as u64);
        let question = self.question.as_ref().filter(|q| q.pending()).map(|q| q.count);
        let stage = xfer::card_stage(&xfer::CardIn { outcome, ran_ms, since_end_ms, asking: question.is_some(), dismissed: self.dismissed });
        let pace = if running && !paused { self.stats.pace(self.secs(), (self.done, self.total), b) } else { Pace::default() };
        let can_undo = self.undo_mark.as_ref().and_then(|m| m.lock().ok().and_then(|g| g.clone())).is_some_and(|p| crate::undo::last_made(&p));
        OpView {
            id: self.id,
            words: self.words.clone().unwrap_or_else(|| self.title.clone()),
            title: self.title.clone(),
            current: self.current.clone(),
            phase: self.phase.clone(),
            frac: fraction_of(self.done, self.total, b).map(|f| if running { f.min(0.99) } else { f }),
            bytes: (b.1 > 0).then_some(b),
            pace,
            bars: if stage == Stage::Running { self.stats.bars(self.secs()) } else { Vec::new() },
            paused,
            cloud_transfer: self.cloud_transfer,
            folder_conflict: self.cloud_transfer && self.question.as_ref().is_some_and(|q| q.list.iter().any(crate::conflict_dialog::cloud_folder)),
            question,
            stage,
            collapsed: self.collapsed,
            open_dest: self.open_dest.clone(),
            can_undo,
            action: self.action.clone(),
            brief: xfer::Brief { running, noticed: ran_ms >= xfer::CARD_APPEAR_MS, asking: question.is_some(), failed: matches!(self.phase, OpPhase::Failed(_)), dismissed: self.dismissed },
            took_ms: self.ended.map(|_| ran_ms),
            skipped: self.skipped.len(),
            nothing_done: self.nothing_done(),
        }
    }

    /// Whether each item it was to work on was skipped, so that it changed nothing. A folder's files are asked about one by one: with
    /// such a question the names are not those of the items, and the answer is no.
    fn nothing_done(&self) -> bool {
        self.names_total > 0 && self.skipped.len() == self.names_total && self.names.len() == self.names_total && self.names.iter().all(|n| self.skipped.contains(n))
    }
}

/// Wakes the windows `ms` from now (a card appears or goes by the clock, not by an event).
fn notify_in(cx: &mut App, ops: &Entity<Ops>, ms: u64) {
    let ops = ops.clone();
    cx.spawn(async move |cx| {
        cx.background_executor().timer(Duration::from_millis(ms)).await;
        ops.update(cx, |_, cx| cx.notify());
    })
    .detach();
}

/// How often the windows are woken while something runs.
const TICK_MS: u64 = 1000;

/// While something runs, wakes the windows once a second. The speed and the time left are worked
/// out from the clock each time a window draws, and a window draws on progress reports: when a
/// disk or a share stops answering no report comes, and without this the last "45 MB/sn · ~12 sn"
/// would stay on screen. Stops by itself once nothing runs (nothing wakes anything when idle).
/// Keeps the PC awake too while something works: Windows does not count disk work as activity.
fn keep_ticking(cx: &mut App, ops: &Entity<Ops>) {
    let ops = ops.clone();
    cx.spawn(async move |cx| {
        let mut awake = None;
        loop {
            cx.background_executor().timer(Duration::from_millis(TICK_MS)).await;
            let (go, works) = ops.update(cx, |o, cx| {
                if o.running() == 0 {
                    o.ticking = false;
                    return (false, false);
                }
                if o.wants_tick() {
                    cx.notify();
                }
                (true, o.works())
            });
            if !works {
                awake = None;
            } else if awake.is_none() {
                let held = cx.update(|cx| cx.prevent_idle_sleep("A file operation is running")).await;
                if let Err(e) = &held {
                    log::warn!("the PC is not kept awake: {e:#}");
                }
                // (a refusal is kept as well: asked once, not every second)
                awake = Some(held);
            }
            if !go {
                break;
            }
        }
    })
    .detach();
}

/// Starts a tracked operation. `work` runs on a new thread with COM initialized.
pub fn start(
    cx: &mut App,
    title: String,
    work: impl FnOnce(Arc<Tracker>) -> anyhow::Result<bool> + Send + 'static,
) {
    start_with(cx, title, work, None)
}

/// Called on the UI thread when the operation ends; `true` = it succeeded.
pub type OnDone = Box<dyn FnOnce(bool, &mut App)>;

/// Like [`start`], with a callback when the work is over (e.g. refresh a view after `git pull`).
pub fn start_with(
    cx: &mut App,
    title: String,
    work: impl FnOnce(Arc<Tracker>) -> anyhow::Result<bool> + Send + 'static,
    on_done: Option<OnDone>,
) {
    start_with_id(cx, title, work, on_done);
}

/// Whether `window` shows an operation whose paste began in `owner` (issue 1814), `open` being the browser windows: every window
/// shows an operation that is not a paste, only its own window shows a paste, and once that window is closed the windows that are
/// left show it. A paste begun where no strip or card is drawn (not a browser window) is shown in all of them, as before.
fn shown_in<W: PartialEq>(owner: Option<W>, window: W, open: &[W]) -> bool {
    owner.is_none_or(|owner| owner == window || !open.contains(&owner))
}

/// The "in use" question, with the preview pane letting go of what it shows of these items first. `let_go` says whether it showed
/// one of them; `ask` shows the question and says whether to try again.
///
/// WHY (issue 8326): the pane let go only when the delete began. It could show the file again while the question stood, and
/// "Try again" then failed for as long as it was pressed, with the other program closed: only "Skip" and a new delete worked.
/// The first time the pane was what held it, the delete is tried again without a question.
fn ask_after_letting_go(once: &AtomicBool, let_go: impl Fn() -> bool, ask: impl FnOnce() -> bool) -> bool {
    if let_go() && !once.swap(true, Ordering::Relaxed) {
        return true;
    }
    let again = ask();
    if again {
        let_go();
    }
    again
}

/// [`start_with`] giving the operation's id (0 when there is no Status Center), for
/// [`set_result`].
pub fn start_with_id(
    cx: &mut App,
    title: String,
    work: impl FnOnce(Arc<Tracker>) -> anyhow::Result<bool> + Send + 'static,
    on_done: Option<OnDone>,
) -> u64 {
    start_tracked(cx, title, work, on_done, None)
}

fn start_tracked(
    cx: &mut App,
    title: String,
    work: impl FnOnce(Arc<Tracker>) -> anyhow::Result<bool> + Send + 'static,
    on_done: Option<OnDone>,
    paste_window: Option<AnyWindowHandle>,
) -> u64 {
    let Some(entity) = cx.try_global::<OpsGlobal>().map(|g| g.0.clone()) else { return 0 };
    let cancel = Arc::new(AtomicBool::new(false));
    let paused = Arc::new(AtomicBool::new(false));
    let asking = Arc::new(AtomicBool::new(false));
    let bytes = Arc::new(ByteProgress::default());
    // questions about the operation go to the window it was started from; a paste names its own window, the one that was active
    // when the paste was asked for, since focus can move while the clipboard is read (issue 1814)
    let origin = cx.active_window();
    let asking_window = move |cx: &App| match paste_window {
        Some(window) => paste_prompt_window(window, cx),
        None => origin,
    };
    let (tx, mut rx) = mpsc::unbounded::<Ev>();
    let (id, tick) = entity.update(cx, |ops, cx| {
        let id = ops.next;
        ops.next += 1;
        ops.drop_old(cx);
        let mut op = OpState::new(id, title, cancel.clone(), paused.clone(), bytes.clone());
        op.asking = asking.clone();
        op.paste_window = paste_window;
        ops.ops.push(op);
        let tick = ops.began();
        // ring pictures an earlier colour left behind are given back to the toolkit now and then (see `transfer_view::release_retired`)
        crate::transfer_view::release_retired(cx);
        cx.notify();
        (id, tick)
    });
    if tick {
        keep_ticking(cx, &entity);
    }
    // the card is due once the operation has run a moment, the attention pulse is over a moment after it began
    notify_in(cx, &entity, xfer::CARD_APPEAR_MS + 50);
    notify_in(cx, &entity, xfer::PULSE_MS + 50);

    let ptx = tx.clone();
    let asking_cancel = cancel.clone();
    let last = std::sync::Mutex::new(Instant::now() - Duration::from_secs(1));
    let mut tracker = Tracker::new(
        Box::new(move |t, d, cur| {
            // ~20 updates/s max; item names always go through.
            let mut l = last.lock().unwrap();
            if cur.is_some() || l.elapsed() >= Duration::from_millis(50) || d >= t {
                *l = Instant::now();
                let _ = ptx.unbounded_send(Ev::Progress(t, d, cur));
            }
        }),
        cancel,
    );
    tracker.paused = paused;
    tracker.bytes = bytes;
    let atx = tx.clone();
    let waits = asking.clone();
    tracker.ask = Some(Box::new(move |list| {
        let (rtx, rrx) = std::sync::mpsc::channel();
        atx.unbounded_send(Ev::Ask(list.to_vec(), rtx)).ok()?;
        waits.store(true, Ordering::Relaxed);
        // no reply (the dialog went away) or the operation cancelled meanwhile = cancel
        let answer = loop {
            match rrx.recv_timeout(Duration::from_millis(200)) {
                Ok(answer) => break answer,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) if !asking_cancel.load(Ordering::Relaxed) => {}
                Err(_) => break None,
            }
        };
        waits.store(false, Ordering::Relaxed);
        let left_out = names_skipped(list, answer.as_deref());
        if !left_out.is_empty() {
            let _ = atx.unbounded_send(Ev::Skipped(left_out));
        }
        answer
    }));
    let htx = tx.clone();
    let held_cancel = tracker.cancel.clone();
    let let_go_once = AtomicBool::new(false);
    tracker.in_use = Some(Box::new(move |items, held| {
        let let_go = || rf_win::preview_host::release_paths(items, Duration::from_secs(2));
        ask_after_letting_go(&let_go_once, let_go, || {
            let (rtx, rrx) = std::sync::mpsc::channel();
            if htx.unbounded_send(Ev::InUse(items.to_vec(), held, rtx)).is_err() {
                return false;
            }
            asking.store(true, Ordering::Relaxed);
            // no reply (the window went away) or the operation cancelled meanwhile = do not try again
            let again = loop {
                match rrx.recv_timeout(Duration::from_millis(200)) {
                    Ok(again) => break again,
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) if !held_cancel.load(Ordering::Relaxed) => {}
                    Err(_) => break false,
                }
            };
            asking.store(false, Ordering::Relaxed);
            if again {
                rf_win::preview_host::keep_off(items);
            }
            again
        })
    }));
    let rtx = tx.clone();
    let room_cancel = tracker.cancel.clone();
    tracker.no_room = Some(Box::new(move |folder, need, free| {
        use rf_win::fileops::NoRoom;
        let (atx, arx) = std::sync::mpsc::channel();
        if rtx.unbounded_send(Ev::NoRoom(folder.to_path_buf(), need, free, atx)).is_err() {
            return NoRoom::Cancel;
        }
        loop {
            match arx.recv_timeout(Duration::from_millis(200)) {
                Ok(answer) => return answer,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) if !room_cancel.load(Ordering::Relaxed) => {}
                Err(_) => return NoRoom::Cancel,
            }
        }
    }));
    let ttx = tx.clone();
    tracker.retitle = Some(Box::new(move |title| {
        let _ = ttx.unbounded_send(Ev::Title(title));
    }));
    let tracker = Arc::new(tracker);
    std::thread::Builder::new()
        .name("rf-op".into())
        .spawn(move || {
            rf_win::shell::ensure_com();
            // (a failure the shell's absence causes gets a sentence that says so: shellless.rs)
            let r = work(tracker).map_err(|e| crate::shellless::op_failure_text(&e));
            let _ = tx.unbounded_send(Ev::Done(r));
        })
        .ok();

    cx.spawn(async move |cx| {
        let mut ended = false;
        let mut ok = false;
        while let Some(first) = rx.next().await {
            let mut evs = vec![first];
            while let Ok(e) = rx.try_recv() {
                evs.push(e);
            }
            let mut finished = false;
            let mut asks = Vec::new();
            let mut helds = Vec::new();
            let mut full = Vec::new();
            let _ = entity.update(cx, |ops, cx| {
                if let Some(op) = ops.ops.iter_mut().find(|o| o.id == id) {
                    for e in evs {
                        match e {
                            Ev::Ask(list, reply) => {
                                op.current = Some(t!("Hedefte aynı adlı öğeler var").to_string());
                                // shared with the dialog: the strip or card can answer too, the first answer wins
                                let reply = std::rc::Rc::new(std::cell::RefCell::new(Some(reply)));
                                op.question = Some(Question { count: list.len(), list: list.clone(), reply: reply.clone() });
                                asks.push((list, reply));
                            }
                            Ev::Title(title) => op.title = title,
                            Ev::Skipped(names) => op.skipped.extend(names),
                            Ev::InUse(items, held, reply) => {
                                op.current = Some(t!("Kullanımda").to_string());
                                helds.push((items, held, reply));
                            }
                            Ev::NoRoom(folder, need, free, reply) => {
                                op.current = Some(t!("Yeterli yer yok").to_string());
                                full.push((folder, need, free, reply));
                            }
                            Ev::Progress(t, d, cur) => {
                                if t > 0 {
                                    op.total = t;
                                    op.done = d;
                                    op.stats.update(op.started.elapsed().as_secs_f64(), (d, t), op.bytes.get());
                                    op.stats.report_speed(op.bytes.reported_speed().map(|v| v as f64));
                                }
                                if cur.is_some() {
                                    op.current = cur.map(progress_current);
                                }
                            }
                            Ev::Done(r) => {
                                finished = true;
                                op.ended = Some(Instant::now());
                                op.question = None;
                                ok = matches!(r, Ok(true));
                                op.phase = match r {
                                    Ok(true) => OpPhase::Done,
                                    Ok(false) => OpPhase::Cancelled,
                                    Err(e) => OpPhase::Failed(e),
                                };
                                op.done = op.total;
                            }
                        }
                    }
                }
                if finished {
                    ops.ended_one();
                    crate::transfer_view::release_retired(cx);
                    if ops.ops.iter().any(|o| o.id == id && matches!(o.phase, OpPhase::Failed(_))) && !ops.open {
                        ops.unseen_failure = true;
                    }
                    // a failure that ends while the Status Center is open is in front of the user already: no strip or card for it
                    if ops.open
                        && let Some(op) = ops.ops.iter_mut().find(|o| o.id == id && matches!(o.phase, OpPhase::Failed(_)))
                    {
                        op.dismissed = true;
                    }
                    // keep a bounded history of finished operations (oldest finished go first)
                    while ops.ops.len() > HISTORY {
                        let Some(ix) = ops.ops.iter().position(|o| o.phase != OpPhase::Running) else { break };
                        ops.ops.remove(ix);
                    }
                }
                cx.notify();
            });
            for (items, held, reply) in helds {
                let Some(w) = cx.update(|cx| asking_window(cx).or_else(|| cx.active_window()).or_else(|| cx.windows().first().copied())) else {
                    let _ = reply.send(false);
                    continue;
                };
                let why = match held {
                    rf_win::fileops::Held::Delete => t!("Başka bir programda açık olduğu için silinemiyor."),
                    rf_win::fileops::Held::Move => t!("Başka bir programda açık olduğu için taşınamıyor."),
                };
                cx.spawn(async move |cx| {
                    let again = crate::ops::settle_in_use(items, why, true, w, cx).await;
                    let _ = reply.send(again);
                })
                .detach();
            }
            for (folder, need, free, reply) in full {
                // (no window to ask in: the dropped reply cancels)
                let Some(w) = cx.update(|cx| asking_window(cx).or_else(|| cx.active_window()).or_else(|| cx.windows().first().copied())) else { continue };
                cx.spawn(async move |cx| {
                    let _ = reply.send(crate::ops::ask_no_room(folder, need, free, w, cx).await);
                })
                .detach();
            }
            for (list, reply) in asks {
                cx.update(|cx| {
                    let s = cx.global::<crate::settings::Settings>();
                    let (mode, always_dialog) = (s.transfer_progress, s.conflict_in_dialog);
                    // Only a browser window draws the strip or the card. Work started on the
                    // desktop would wait for an answer on a surface that is not there. It
                    // asks in the dialog instead. The dialog goes to a browser window when
                    // one is open and otherwise to the window the work started from.
                    let browsers = crate::workspace::browser_windows(cx);
                    let origin = asking_window(cx);
                    let asking = origin
                        .filter(|o| browsers.iter().any(|b| b.window_id() == o.window_id()))
                        .or_else(|| origin.is_none().then(|| browsers.first().copied()).flatten());
                    if always_dialog && crate::conflict_dialog::is_open(cx) {
                        // one dialog at a time, and a second one would answer the first "cancel": this question waits on its
                        // strip or card until that one is answered (`ask_waiting`)
                    } else if crate::transfer_view::question_in_dialog(mode, always_dialog, asking.is_some()) {
                        crate::conflict_dialog::show_shared(list, reply, asking.or_else(|| browsers.first().copied()).or(origin), cx);
                    } else if let Some(w) = asking {
                        // the question is on the strip or the card of that window: it comes forward as the dialog would have brought it
                        let _ = w.update(cx, |_, window, _| window.activate_window());
                    }
                });
            }
            if finished {
                ended = true;
                // the result card goes away by itself, and the ring and the pulse after the last one: wake the windows up then
                cx.update(|cx| {
                    notify_in(cx, &entity, xfer::CARD_CANCELLED_MS + 100);
                    notify_in(cx, &entity, xfer::CARD_DONE_MS + 100);
                    notify_in(cx, &entity, xfer::RING_FADE_MS + 100);
                });
                break;
            }
        }
        if !ended {
            // worker died without reporting (panic / spawn failure): don't spin forever
            let _ = entity.update(cx, |ops, cx| {
                if let Some(op) = ops.ops.iter_mut().find(|o| o.id == id) {
                    op.phase = OpPhase::Failed(t!("İşlem beklenmedik şekilde sonlandı").into());
                    op.ended = Some(Instant::now());
                    op.question = None;
                }
                ops.ended_one();
                ops.unseen_failure |= !ops.open;
                cx.notify();
            });
        }
        let _ = cx.update(|cx| crate::background::op_finished(&entity, id, cx));
        if let Some(done) = on_done {
            let _ = cx.update(|cx| done(ok, cx));
        }
    })
    .detach();
    id
}

/// Gives a finished operation its final words and, optionally, one button (the folder
/// organizer: "12 dosya düzenlendi" and "Geri al"). `title: None` keeps the title.
pub fn set_result(cx: &mut App, id: u64, title: Option<String>, action: Option<ResultAction>) {
    let Some(entity) = cx.try_global::<OpsGlobal>().map(|g| g.0.clone()) else { return };
    entity.update(cx, |ops, cx| {
        if let Some(op) = ops.ops.iter_mut().find(|o| o.id == id) {
            if let Some(t) = title {
                op.title = t;
            }
            op.action = action;
        }
        cx.notify();
    });
}

/// A button on a running operation that stays when it ends ("İzle": play a video while it downloads).
pub fn set_live_action(cx: &mut App, id: u64, action: ResultAction) {
    let Some(entity) = cx.try_global::<OpsGlobal>().map(|g| g.0.clone()) else { return };
    entity.update(cx, |ops, cx| {
        if let Some(op) = ops.ops.iter_mut().find(|o| o.id == id) {
            op.action = Some(action);
            op.live = true;
        }
        cx.notify();
    });
}

/// Takes a finished operation off the list (an automatic run that found nothing to do should
/// not leave a row behind).
pub fn remove(cx: &mut App, id: u64) {
    let Some(entity) = cx.try_global::<OpsGlobal>().map(|g| g.0.clone()) else { return };
    entity.update(cx, |ops, cx| {
        ops.ops.retain(|o| o.id != id || o.phase == OpPhase::Running);
        cx.notify();
    });
}

fn short(p: &Path) -> String {
    rf_core::history::display_name(p)
}

/// Whether one of `paths` is a whole drive, a whole share of a server or a whole FTP server (`C:\`, `\\nas\photos`, `ftp://nas/`), not
/// something in one. None can be deleted or moved: only everything in it would go, and the drive or share itself stays, empty.
pub(crate) fn has_root(paths: &[std::path::PathBuf]) -> bool {
    paths.iter().any(|p| p.parent().is_none() || crate::network_menu::is_server_root(p))
}

/// Says why nothing was done to a drive or a share ([`has_root`]).
pub(crate) fn root_notice(cx: &mut App) {
    start(cx, t!("Sürücü veya paylaşım silinemez ya da taşınamaz").to_string(), |_| {
        Err(anyhow::anyhow!(t!("Yalnızca içindekiler silinirdi. Açıp içinden seçin.")))
    });
}

/// Copy/move with progress in the Status Center.
pub fn transfer(cx: &mut App, kind: Transfer, sources: Vec<std::path::PathBuf>, dest: std::path::PathBuf) {
    transfer_inner(cx, kind, sources, dest, None, None, None);
}

/// Like [`transfer`], then `after` on the UI thread with the items that arrived at the top of
/// `dest` (new copies, merged folders), e.g. to select them.
pub fn transfer_then(cx: &mut App, kind: Transfer, sources: Vec<std::path::PathBuf>, dest: std::path::PathBuf, after: impl FnOnce(Vec<std::path::PathBuf>, &mut App) + 'static) {
    transfer_inner(cx, kind, sources, dest, None, Some(Box::new(after)), None);
}

pub(crate) fn transfer_paste(
    cx: &mut App,
    window: AnyWindowHandle,
    kind: Transfer,
    sources: Vec<std::path::PathBuf>,
    dest: std::path::PathBuf,
    after: impl FnOnce(Vec<std::path::PathBuf>, &mut App) + 'static,
) {
    transfer_inner(cx, kind, sources, dest, None, Some(Box::new(after)), Some(window));
}

/// Opens the dialog for a question that came while another one had it (only with the setting that asks every question there).
pub(crate) fn ask_waiting(cx: &mut App) {
    if !cx.global::<crate::settings::Settings>().conflict_in_dialog || crate::conflict_dialog::is_open(cx) {
        return;
    }
    let Some(ops) = cx.try_global::<OpsGlobal>().map(|g| g.0.clone()) else { return };
    let Some((q, owner)) = ops.read(cx).waiting_question() else { return };
    let window = owner.and_then(|w| paste_prompt_window(w, cx));
    crate::conflict_dialog::show_shared(q.list, q.reply, window, cx);
}

/// The window a paste's questions go to: the one it was started from while that is open, else a browser window that is left
/// (issue 1814: the window that started a copy can be closed before the copy asks).
fn paste_prompt_window(origin: AnyWindowHandle, cx: &App) -> Option<AnyWindowHandle> {
    if cx.windows().iter().any(|w| w.window_id() == origin.window_id()) {
        return Some(origin);
    }
    crate::workspace::browser_windows(cx).first().copied().or_else(|| cx.active_window()).or_else(|| cx.windows().first().copied())
}

/// Pastes the clipboard's VIRTUAL files into `dest`: files that exist only in the program that copied them, which hands their bytes
/// over while they are written (`rf_win::vfiles`, which says what is written and what never is). A tracked operation like a copy:
/// its progress is in bytes when the source told the sizes and in files when it did not, and it can be cancelled. Then `after` on
/// the UI thread with the top-level items that arrived. Not into an archive.
///
/// Names already in the folder are asked about first, as Explorer asks (issue 673: files copied in a Remote Desktop window were
/// pasted as "test (2).txt" where Explorer offers to replace them): replace, skip, keep both, or cancel the paste.
#[cfg(windows)]
pub fn paste_virtual(cx: &mut App, dest: std::path::PathBuf, after: impl FnOnce(Vec<std::path::PathBuf>, &mut App) + 'static) {
    paste_virtual_with_owner(cx, None, dest, after);
}

pub(crate) fn paste_virtual_with_owner(
    cx: &mut App,
    paste_window: Option<AnyWindowHandle>,
    dest: std::path::PathBuf,
    after: impl FnOnce(Vec<std::path::PathBuf>, &mut App) + 'static,
) {
    if crate::archive_view::split(&dest).is_some() {
        return;
    }
    let (tx, rx) = futures::channel::oneshot::channel();
    let look_in = dest.clone();
    // (OLE wants a thread of its own, as the paste itself has)
    let _ = std::thread::Builder::new().name("rf-vfiles-clash".into()).spawn(move || {
        let _ = tx.send(rf_win::vfiles::clipboard_clashes(&look_in).unwrap_or_default());
    });
    cx.spawn(async move |cx| {
        let clashes = rx.await.unwrap_or_default();
        let choice = if clashes.is_empty() {
            Some(rf_win::vfiles::Clash::KeepBoth)
        } else {
            let asked = cx.update(|cx| {
                let window = match paste_window {
                    Some(origin) => paste_prompt_window(origin, cx),
                    None => cx.active_window(),
                }?;
                window
                    .update(cx, |_, window, cx| {
                        let message = if clashes.len() == 1 {
                            format!("{}: {}", t!("Bu ad hedefte zaten var"), clashes[0])
                        } else {
                            format!("{} {}", clashes.len(), t!("öğe hedefte zaten var"))
                        };
                        let labels = vec![
                            (t!("Değiştir").into(), crate::prompt::Kind::Primary),
                            (t!("Atla").into(), crate::prompt::Kind::Normal),
                            (t!("İkisini de tut").into(), crate::prompt::Kind::Normal),
                            (t!("İptal").into(), crate::prompt::Kind::Normal),
                        ];
                        crate::prompt::pick_rich(t!("Yapıştır"), message, None, labels, window, cx)
                    })
                    .ok()
            });
            match asked {
                Some(rx) => match rx.await {
                    Ok(0) => Some(rf_win::vfiles::Clash::Replace),
                    Ok(1) => Some(rf_win::vfiles::Clash::Skip),
                    Ok(2) => Some(rf_win::vfiles::Clash::KeepBoth),
                    _ => None,
                },
                // (no window to ask in: nothing is written over)
                None => Some(rf_win::vfiles::Clash::KeepBoth),
            }
        };
        if let Some(clash) = choice {
            cx.update(|cx| paste_virtual_as(cx, paste_window, dest, clash, after));
        }
    })
    .detach();
}

fn paste_virtual_as(
    cx: &mut App,
    paste_window: Option<AnyWindowHandle>,
    dest: std::path::PathBuf,
    clash: rf_win::vfiles::Clash,
    after: impl FnOnce(Vec<std::path::PathBuf>, &mut App) + 'static,
) {
    let title = format!("{}: {}", t!("Yapıştırılıyor"), short(&dest));
    let unread = t!("Kaynaktan okunamadı").to_string();
    let arrived = Arc::new(std::sync::Mutex::new(Vec::new()));
    let out = arrived.clone();
    start_tracked(
        cx,
        title,
        move |t| {
            let got = rf_win::vfiles::paste_clipboard_with(
                &dest,
                clash,
                &mut |p| {
                    let current = p.current.map(str::to_string);
                    if p.bytes.1 > 0 {
                        t.bytes.set(p.bytes.0, p.bytes.1);
                        (t.on_progress)(1000, (u128::from(p.bytes.0.min(p.bytes.1)) * 1000 / u128::from(p.bytes.1)) as u32, current);
                    } else {
                        (t.on_progress)(p.files.1.max(1) as u32, p.files.0 as u32, current);
                    }
                },
                &t.cancel,
            )?;
            *out.lock().unwrap() = got.arrived;
            if got.failed > 0 {
                anyhow::bail!("{unread} ({}): {}", got.failed, got.first_error.unwrap_or_default());
            }
            Ok(!got.cancelled)
        },
        Some(Box::new(move |_, cx| {
            let list = std::mem::take(&mut *arrived.lock().unwrap());
            after(list, cx)
        })),
        paste_window,
    );
}

/// `record = false` for undo/redo replays (they must not land on the undo stack again).
/// The folders copies and moves are writing into right now, with when each began (see [`still_arriving`]) and the names of the
/// items they bring (see [`arriving_names_in`]).
#[allow(clippy::type_complexity)]
static ARRIVING: std::sync::Mutex<Vec<(u64, std::path::PathBuf, std::time::SystemTime, Arc<TransferNames>)>> = std::sync::Mutex::new(Vec::new());
static ARRIVING_NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

enum TransferNames {
    Few(Vec<String>),
    Many(HashSet<String>),
}

/// Holds a destination in [`ARRIVING`] for as long as its transfer runs.
struct Arriving(u64);
impl Arriving {
    /// Holds `dest` for a transfer of `sources`: the items named as they are arrive in `dest`.
    fn bringing(dest: &std::path::Path, sources: &[std::path::PathBuf]) -> Self {
        let id = ARRIVING_NEXT.fetch_add(1, Ordering::Relaxed);
        // For a handful of files, comparing names directly is cheaper than lowercasing every visible row.
        let names = sources.iter().filter_map(|s| s.file_name());
        let names = if sources.len() <= 16 {
            TransferNames::Few(names.map(|n| n.to_string_lossy().into_owned()).collect())
        } else {
            TransferNames::Many(names.map(|n| n.to_string_lossy().to_ascii_lowercase()).collect())
        };
        ARRIVING.lock().unwrap().push((id, dest.to_path_buf(), std::time::SystemTime::now(), Arc::new(names)));
        Arriving(id)
    }
}
impl Drop for Arriving {
    fn drop(&mut self) {
        // Release a large set of names outside the lock the list needs to draw.
        let _finished = {
            let mut jobs = ARRIVING.lock().unwrap();
            jobs.iter().position(|j| j.0 == self.0).map(|i| jobs.swap_remove(i))
        };
    }
}

/// Share the names between redraws, so copying thousands of files doesn't copy the whole list again on every frame.
pub struct ArrivingNames(Vec<Arc<TransferNames>>);

impl ArrivingNames {
    pub fn contains(&self, name: &str) -> bool {
        let mut key = None;
        self.0.iter().any(|names| match names.as_ref() {
            TransferNames::Few(list) => list.iter().any(|n| n.eq_ignore_ascii_case(name)),
            TransferNames::Many(set) => set.contains(key.get_or_insert_with(|| name.to_ascii_lowercase()).as_str()),
        })
    }
}

/// The names of the items copies and moves are writing into `dir` right now (a folder copied in is listed while its files still
/// arrive): the list marks them (Discord, 2026-12-01: "mark a folder that's still being copied into").
pub fn arriving_names_in(dir: &std::path::Path) -> Option<ArrivingNames> {
    let jobs: Vec<_> = ARRIVING.lock().unwrap().iter().filter(|(_, d, _, _)| d.as_path() == dir).map(|(_, _, _, n)| n.clone()).collect();
    (!jobs.is_empty()).then_some(ArrivingNames(jobs))
}

/// Whether `item` is still being written by a copy or move that runs now: it sits directly in that transfer's destination and was
/// made after the transfer began. Renaming it then would leave the transfer writing under the old name, which it makes again
/// (issue 297: "x - Copy" came back with the files going on into it).
pub fn still_arriving(item: &std::path::Path) -> bool {
    let Some(parent) = item.parent() else { return false };
    let jobs: Vec<std::time::SystemTime> = ARRIVING.lock().unwrap().iter().filter(|(_, d, _, _)| d.as_path() == parent).map(|(_, _, t, _)| *t).collect();
    if jobs.is_empty() {
        return false;
    }
    // (a second of slack: the file system keeps the creation time coarser than the clock)
    let made = std::fs::metadata(item).and_then(|m| m.created()).ok();
    made.is_some_and(|m| jobs.iter().any(|t| m + std::time::Duration::from_secs(1) >= *t))
}

/// [`transfer`] for Undo and Redo: it makes no undo record of its own but tells `job` what it did, and the items in the job's names
/// arrive under those names.
pub(crate) fn transfer_replayed(cx: &mut App, kind: Transfer, sources: Vec<std::path::PathBuf>, dest: std::path::PathBuf, job: crate::undo::ReplayJob) {
    transfer_inner(cx, kind, sources, dest, Some(job), None, None);
}

#[allow(clippy::type_complexity)]
fn transfer_inner(
    cx: &mut App,
    kind: Transfer,
    sources: Vec<std::path::PathBuf>,
    dest: std::path::PathBuf,
    replay: Option<crate::undo::ReplayJob>,
    after: Option<Box<dyn FnOnce(Vec<std::path::PathBuf>, &mut App)>>,
    paste_window: Option<AnyWindowHandle>,
) {
    if kind == Transfer::Move && has_root(&sources) {
        return root_notice(cx);
    }
    // a move takes the folders away: nothing of ours may hold one under them first (issue 1236; see `delete_ex`)
    if kind == Transfer::Move && !sources.iter().any(|p| rf_core::hyperdrive::is_cloud(p)) {
        cx.defer(move |cx| {
            crate::workspace::release_paths(&sources, cx);
            transfer_now(cx, kind, sources, dest, replay, after, paste_window);
        });
        return;
    }
    transfer_now(cx, kind, sources, dest, replay, after, paste_window);
}

/// Entries of an archive into the folder `dest`: extracted (only those entries) with progress, then copied into place. WHY
/// (issue 3235): Shift+F5 in the twin pane returned at once when the active pane was inside an archive, though dragging the same
/// entries or Ctrl+C / Ctrl+V already extracted them.
///
/// The copy into place is the one every other copy gets: it always went to Windows' engine, which asked about names already in the
/// folder in its own dialog, one file after the other, while a copy from a folder asks in ours (issue 8088).
fn copy_out_of_archive(cx: &mut App, sources: Vec<std::path::PathBuf>, dest: std::path::PathBuf) {
    let title = format!("{} {} → {}", t!("Arşivden kopyalanıyor:"), named(&sources), short(&dest));
    let route = route_of(&sources, &dest);
    let ask = crate::archive_view::password_asker(cx);
    let open = crate::archive_view::OpenPlace::of_items(&sources);
    let (fast, verify, limit) = copy_settings(cx);
    let (reread, noted) = reread_after();
    let on_done: OnDone = Box::new(move |_, cx: &mut App| {
        reread(cx);
        cx.refresh_windows();
    });
    let id = start_with_id(
        cx,
        title,
        move |t| {
            let _open = open;
            let cancel = t.cancel.clone();
            let mut prog = archive_progress(&t);
            // Unpack onto the destination's own drive when possible so the free-space check measures it, not %TEMP% (issue 6749).
            let staging = crate::archive_view::staging_dir_on(&dest);
            let result = (|| {
                let real = match crate::archive_view::extract_items_into_asking(&sources, staging.as_deref(), &ask, &|| cancel.load(Ordering::Relaxed), &mut prog) {
                    Ok(r) => r,
                    Err(e) if e.downcast_ref::<rf_archive::Cancelled>().is_some() => return Ok(false),
                    Err(e) => return Err(e),
                };
                noted.note(Transfer::Copy, &real, &dest);
                t.set_verify(verify);
                t.limit.store(limit, Ordering::Relaxed);
                // (no `copy_hook_stand_ins` here: an empty folder in the temp folder is one of the archive's)
                if fast && !is_shell_name(&dest) {
                    rf_win::fastcopy::transfer(Transfer::Copy, &real, &dest, t.clone()).map_err(|e| not_kept(e, &dest))
                } else {
                    fileops::transfer_tracked(Transfer::Copy, &real, &dest, t.clone())
                }
            })();
            if let Some(dir) = staging {
                let _ = std::fs::remove_dir_all(dir);
            }
            result
        },
        Some(on_done),
    );
    set_route(cx, id, route);
}

/// The error of a copy whose sources do not last (what was unpacked for it is removed when it ends): a job kept because a drive was
/// pulled out could never be carried on, so it is dropped and "Try again" is not promised. The files may have been unpacked on the
/// drive of `dest`: that is the drive the copy goes to, whichever end was missed first.
fn not_kept(e: anyhow::Error, dest: &Path) -> anyhow::Error {
    match e.downcast::<rf_win::fastcopy::Disconnected>() {
        Ok(mut gone) => {
            if let Some(job) = gone.job.take() {
                rf_win::fastcopy::discard(&job.journal);
            }
            if dest.starts_with(&gone.at) {
                gone.side = rf_win::fastcopy::Side::Destination;
            }
            gone.into()
        }
        Err(e) => e,
    }
}

/// What Settings say about a copy: whether our engine makes it, the check afterwards and the speed limit in bytes. The engine is
/// told about the drop zone of WSL and the kinds of the disks on the way.
fn copy_settings(cx: &App) -> (bool, rf_win::fastcopy::Verify, u64) {
    let s = cx.global::<crate::settings::Settings>();
    rf_win::fastcopy::DROP_WSL_ZONE.store(s.wsl_drop_zone, std::sync::atomic::Ordering::Relaxed);
    rf_win::fastcopy::set_disk_overrides(s.copy_disk_kinds.iter().map(|(drive, kind)| (drive.clone(), *kind)).collect());
    (s.fast_file_ops, s.copy_verify.engine(), u64::from(s.copy_speed_limit) << 20)
}

/// A moved child can suggest a new place for its folder even when a skipped file kept the
/// folder in place. In that case its pin, its tag and the skipped file's tags stay there.
fn moved_items(
    items: &[std::path::PathBuf],
    pairs: &[(std::path::PathBuf, std::path::PathBuf)],
) -> Vec<(std::path::PathBuf, std::path::PathBuf)> {
    crate::undo::arrived(rf_core::tags::moved_to(items, pairs))
}

fn transfer_now(
    cx: &mut App,
    kind: Transfer,
    sources: Vec<std::path::PathBuf>,
    dest: std::path::PathBuf,
    replay: Option<crate::undo::ReplayJob>,
    after: Option<Box<dyn FnOnce(Vec<std::path::PathBuf>, &mut App)>>,
    paste_window: Option<AnyWindowHandle>,
) {
    // Check both sides before any archive probe, shell dispatch or local undo record.
    if rf_core::hyperdrive::is_cloud(&dest) || sources.iter().any(|p| rf_core::hyperdrive::is_cloud(p)) {
        #[cfg(windows)]
        cloud_transfer(cx, kind, sources, dest, after, paste_window);
        return;
    }
    let record = replay.is_none();
    // into a folder inside an archive: add to the archive (copy semantics; RAR/ISO refuse)
    if let Some((archive, inner)) = crate::archive_view::split(&dest) {
        crate::archive_view::add_into(cx, archive, inner, sources);
        return;
    }
    // out of an archive (Shift+F5 / F6 in the twin pane, issue 3235): the entries are extracted first, then copied the way the
    // others are. An archive is never changed by a move, as with Ctrl+X on its entries, so a move here is a copy.
    // (the names are looked at first: `needs_extract` asks the disk about every source, and this is the interface thread)
    if sources.first().is_some_and(|p| crate::archive_view::is_browsable_path_by_name(p)) && crate::archive_view::needs_extract(&sources) {
        copy_out_of_archive(cx, sources, dest);
        return;
    }
    // onto an FTP server: the server's own upload, folders with all they hold (Windows' FTP folder cannot be reached through its
    // engine, issue 223); a move deletes the local items once they are all up
    if rf_win::ftp::is_remote(&dest) {
        let url = dest.to_string_lossy().replace('\\', "/");
        let title = format!("{}: {} → {}", t!("Kopyalanıyor"), named(&sources), short(&dest));
        let route = route_of(&sources, &dest);
        let (reread, noted) = reread_after();
        let on_done: OnDone = Box::new(move |_, cx: &mut App| {
            if let Some(f) = after {
                f(Vec::new(), cx);
            }
            reread(cx);
        });
        let id = start_tracked(
            cx,
            title,
            move |t| {
                noted.note(kind, &sources, &dest);
                // (names already on the server are asked about first, as a copy on this PC asks: an upload wrote over them, #1716)
                let there = rf_win::remote::list(&url)?;
                let same = |name: &str| rf_win::remote::name_key(&url, name);
                let no_ask = |list: &[rf_win::fastcopy::Conflict]| Some(vec![rf_win::fastcopy::Resolve::KeepBoth; list.len()]);
                let ask: &dyn Fn(&[rf_win::fastcopy::Conflict]) -> Option<Vec<rf_win::fastcopy::Resolve>> = match &t.ask {
                    Some(ask) => ask,
                    None => &no_ask,
                };
                let Some(plan) = plan_upload(&sources, &dest, &there, &same, ask) else { return Ok(false) };
                let sent = upload_planned(plan, kind, &t, |s, name| rf_win::remote::upload_tree_as(s, &url, name))?;
                finish_upload(kind, sent, |paths| fileops::delete_tracked(paths, false, t))
            },
            Some(on_done),
            paste_window,
        );
        set_route(cx, id, route);
        return;
    }
    let verb = match kind {
        Transfer::Copy => t!("Kopyalanıyor"),
        Transfer::Move => t!("Taşınıyor"),
    };
    let title = format!("{verb}: {} → {}", named(&sources), short(&dest));
    let (fast, verify, limit) = copy_settings(cx);
    let queue_one = cx.global::<crate::settings::Settings>().copy_queue_one;
    let arrived = Arc::new(std::sync::Mutex::new(Vec::<std::path::PathBuf>::new()));
    let landed = arrived.clone();
    let top = dest.clone();
    let (reread, noted) = reread_after();
    // a tag follows its item to where a move takes it (it followed a rename only: Discord, 2026-12-17). What is tagged is looked up
    // here, before the move; where each went is read from the engine's pairs on the worker, and the tags are moved when it is done
    let tagged = if kind == Transfer::Move { crate::tags::under(cx, &sources) } else { Vec::new() };
    let tag_moves = Arc::new(std::sync::Mutex::new(Vec::<(std::path::PathBuf, std::path::PathBuf)>::new()));
    let tags_went = tag_moves.clone();
    // the pins go along the same way
    let pinned = if kind == Transfer::Move { crate::places::pins_to_move(cx, &sources) } else { Vec::new() };
    let pin_moves = Arc::new(std::sync::Mutex::new(Vec::<(std::path::PathBuf, std::path::PathBuf)>::new()));
    let pins_went = pin_moves.clone();
    // whether Home's recent list got something from this transfer: an open Home shows it when it is done
    let recent_noted = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let noted_recent = recent_noted.clone();
    // the job of a drive that was disconnected meanwhile, for the row's "Yeniden dene"
    let kept = Arc::new(std::sync::Mutex::new(None::<rf_win::fastcopy::Interrupted>));
    let row = std::rc::Rc::new(std::cell::Cell::new(0));
    let (left_over, own_row) = (kept.clone(), row.clone());
    let on_done: OnDone = Box::new(move |_, cx: &mut App| {
        if let Some(job) = left_over.lock().unwrap().take() {
            offer_again(cx, own_row.get(), job);
        }
        crate::tags::follow(cx, &std::mem::take(&mut *tag_moves.lock().unwrap()));
        crate::places::pins_follow_batch(cx, &std::mem::take(&mut *pin_moves.lock().unwrap()));
        if let Some(f) = after {
            f(std::mem::take(&mut *arrived.lock().unwrap()), cx);
        }
        reread(cx);
        if recent_noted.load(Ordering::Relaxed) {
            crate::workspace::read_recent_again(cx);
        }
        // (the lists drop their "still arriving" marks: see `arriving_names_in`)
        cx.refresh_windows();
    });
    // the strip's sentence, what the finished card opens, and the mark that tells its "Geri al" which undo record is its own
    let words = match kind {
        Transfer::Copy => t!("{items} kopyalanıyor: {dest}"),
        Transfer::Move => t!("{items} taşınıyor: {dest}"),
    }
    .replace("{items}", &named(&sources))
    .replace("{dest}", &short(&dest));
    let open_dest = dest.clone();
    let mark = Arc::new(std::sync::Mutex::new(None::<std::path::PathBuf>));
    let marker = mark.clone();
    let listed = sources.clone();
    let route = route_of(&sources, &dest);
    let queue_slot = transfer_queue().reserve();
    let id = start_tracked(cx, title, move |t| {
        let _queue_slot = queue_slot;
        if queue_one && !_queue_slot.wait_turn(&t.cancel, || {
            (t.on_progress)(0, 0, Some(t!("Sırada bekliyor…").to_string()));
        }) {
            if let Some(job) = replay {
                job.not_begun();
            }
            return Ok(false);
        }
        let (mut replay, mut sources) = (replay, sources);
        let others = replay.as_mut().and_then(|job| job.leave_others(&mut sources));
        if let Some(said) = others.clone().filter(|_| sources.is_empty()) {
            return Err(anyhow::anyhow!(said));
        }
        // (a drop names items past 260 characters by their short names: the pane they leave is found by the real ones, issue 4924)
        let mut touched = rf_win::wide::long_names(&sources);
        let _arriving = Arriving::bringing(&dest, &touched);
        touched.extend(sources.iter().filter(|s| s.to_string_lossy().contains('~')).cloned());
        noted.note(kind, &touched, &dest);
        t.set_verify(verify);
        t.limit.store(limit, Ordering::Relaxed);
        *t.names.lock().unwrap() = replay.as_ref().map(|job| job.names.clone()).unwrap_or_default();
        // (asked before the move: afterwards a download is no longer in Downloads)
        let recent = if kind == Transfer::Move { crate::places::arrivals_under(&touched) } else { Vec::new() };
        // (asked before the move: the mark beside the copies goes once they are away)
        let only_copy = kind == Transfer::Move && crate::archive_view::of_a_waiting_cut(&sources);
        // our engine (conflicts asked in one list); Windows' engine when it is turned off
        // (a phone's folder or an FTP server on either side: only Windows' engine reaches them; so does the drag of a remote
        // client that waits for Windows' engine to tell it where its empty stand-in folder was dropped)
        let r = if fast && !is_shell_name(&dest) && !sources.iter().any(|s| is_shell_name(s)) && !copy_hook_stand_ins(&sources, &std::env::temp_dir()) {
            rf_win::fastcopy::transfer(kind, &sources, &dest, t.clone())
        } else {
            fileops::transfer_tracked(kind, &sources, &dest, t.clone())
        };
        if let Err(e) = &r {
            *kept.lock().unwrap() = e.downcast_ref::<rf_win::fastcopy::Disconnected>().and_then(|d| d.job.clone());
        }
        let pairs = t.results.lock().unwrap().clone();
        *tags_went.lock().unwrap() = moved_items(&tagged, &pairs);
        *pins_went.lock().unwrap() = moved_items(&pinned, &pairs);
        // what now sits directly in the destination: the new item, or the folder a merge went into
        let mut tops: Vec<std::path::PathBuf> = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for (_, dst) in &pairs {
            if let Some(first) = dst.strip_prefix(&top).ok().and_then(|rel| rel.components().next()) {
                let p = top.join(first);
                if seen.insert(p.clone()) {
                    tops.push(p);
                }
            }
        }
        // what came onto this PC from elsewhere (another drive, a phone, a share) is noted for Home's recent list (issue 421)
        if comes_from_elsewhere(&sources, &top) {
            crate::places::note_arrivals(&tops);
            noted_recent.store(!tops.is_empty(), Ordering::Relaxed);
        } else if !recent.is_empty() {
            // a download put away in another folder of the same drive left the list, which looks for downloads in Downloads only
            let paths: Vec<std::path::PathBuf> = recent.iter().map(|(p, _)| p.clone()).collect();
            crate::places::follow_moves(&recent, &rf_core::tags::moved_to(&paths, &pairs));
            noted_recent.store(!pairs.is_empty(), Ordering::Relaxed);
        }
        *landed.lock().unwrap() = tops;
        let copies = std::mem::take(&mut *t.copies.lock().unwrap());
        let (copied, went) = crate::undo::only_copied(pairs, &copies);
        if let Some(job) = replay {
            job.ended(went, copied, crate::undo::End::of(&r, &t));
        } else if !only_copy {
            for op in crate::undo::of_transfer(kind, went, copied) {
                if let crate::undo::UndoOp::Transferred { pairs, .. } = &op {
                    *marker.lock().unwrap() = pairs.first().map(|(_, made)| made.clone());
                }
                crate::undo::push(op);
            }
        }
        match others {
            Some(said) if matches!(r, Ok(true)) => Err(anyhow::anyhow!(said)),
            _ => r,
        }
    }, Some(on_done), paste_window);
    row.set(id);
    set_extras(cx, id, Some(words), Some(open_dest), record.then_some(mark));
    set_names(cx, id, &listed);
    set_route(cx, id, route);
}

#[cfg(windows)]
fn cloud_transfer(
    cx: &mut App, kind: Transfer, sources: Vec<std::path::PathBuf>, dest: std::path::PathBuf,
    after: Option<Box<dyn FnOnce(Vec<std::path::PathBuf>, &mut App)>>, paste_window: Option<AnyWindowHandle>,
) {
    use crate::hyperdrive::transfer;
    use rf_core::hyperdrive::{CloudPath, is_cloud};
    let Some(generation) = transfer::generation() else { return };
    let verb = if kind == Transfer::Move { t!("Taşınıyor") } else { t!("Kopyalanıyor") };
    let title = format!("hyperdrive · {verb}: {} → {}", named(&sources), short(&dest));
    let queue_one = cx.global::<crate::settings::Settings>().copy_queue_one;
    let slot = transfer_queue().reserve();
    let listed = sources.clone();
    let route = route_of(&sources, &dest);
    let arrived = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let landed = arrived.clone();
    let (reread, noted) = reread_after();
    let mut folders = HashSet::new();
    if let Some(p) = CloudPath::parse(&dest) {
        folders.insert(p.address());
    }
    for p in &sources {
        if let Some(parent) = CloudPath::parse(p).and_then(|p| p.parent()) {
            folders.insert(parent.address());
        }
    }
    let on_done: OnDone = Box::new(move |_, cx| {
        if let Some(f) = after {
            f(std::mem::take(&mut *arrived.lock()), cx);
        }
        reread(cx);
        crate::workspace::reread_cloud(&folders, cx);
    });
    let id = start_tracked(cx, title, move |t| {
        let _slot = slot;
        if queue_one && !_slot.wait_turn(&t.cancel, || (t.on_progress)(0, 0, Some(t!("Sırada bekliyor…").into()))) {
            return Ok(false);
        }
        if !is_cloud(&dest) && dest.is_absolute() {
            noted.note_made(std::slice::from_ref(&dest));
        } else if kind == Transfer::Move && sources.iter().all(|s| s.is_absolute() && !is_cloud(s)) {
            noted.note_delete(&sources);
        }
        transfer::run(generation, kind, &sources, &dest, &t, |p| landed.lock().push(p))
    }, Some(on_done), paste_window);
    mark_cloud(cx, id);
    set_names(cx, id, &listed);
    set_route(cx, id, route);
}

#[cfg(windows)]
pub(crate) fn cloud_cancel(cx: &App, id: u64) -> Option<Arc<AtomicBool>> {
    let ops = cx.try_global::<OpsGlobal>()?.0.read(cx);
    Some(ops.ops.iter().find(|op| op.id == id)?.cancel.clone())
}

#[cfg(windows)]
pub(crate) fn mark_cloud(cx: &mut App, id: u64) {
    // RC has stop, but no way to pause an individual job.
    if let Some(entity) = cx.try_global::<OpsGlobal>().map(|g| g.0.clone()) {
        entity.update(cx, |ops, _| {
            if let Some(op) = ops.ops.iter_mut().find(|o| o.id == id) {
                op.cloud_transfer = true;
            }
        });
    }
}

/// What an operation's worker found the operation may change, for the panes to be read again when it is over (see [`reread_after`]).
struct Noted(Arc<std::sync::Mutex<rf_core::touched::Touched>>);
impl Noted {
    /// Called on the worker, before it begins (it asks the system what kind of drives these are, which the UI thread must not wait for).
    fn note(&self, kind: Transfer, sources: &[std::path::PathBuf], dest: &Path) {
        *self.0.lock().unwrap() = rf_core::touched::Touched::by_transfer(kind == Transfer::Move, sources, dest, mapped_drives(), rf_win::localized::is_network);
    }

    /// [`Self::note`] for work that makes new items in `dirs` (an archive, what an archive held, converted pictures).
    fn note_made(&self, dirs: &[std::path::PathBuf]) {
        *self.0.lock().unwrap() = within(dirs);
    }

    /// [`Self::note`] for a deletion.
    fn note_delete(&self, paths: &[std::path::PathBuf]) {
        *self.0.lock().unwrap() = rf_core::touched::Touched::by_delete(paths, mapped_drives(), rf_win::localized::is_network);
    }
}

/// What work in `dirs` may have changed, for [`crate::workspace::reread_touched`] (see [`rf_core::touched::Touched::within`]). It asks
/// the system what kind of drives these are: not on the UI thread.
pub(crate) fn within(dirs: &[std::path::PathBuf]) -> rf_core::touched::Touched {
    rf_core::touched::Touched::within(dirs, mapped_drives(), rf_win::localized::is_network)
}

fn mapped_drives() -> rf_core::touched::Mapped {
    rf_core::touched::Mapped::new(rf_win::drives::mapped_drives())
}

/// A WSL distribution's folder and many network drives send no change notices: after Cut and Paste the moved files stayed in the pane
/// they were cut from (and in any other tab or window showing that folder), and so did deleted ones (Discord, 2026-11-23: "After
/// deleting files from a WSL drive, they remain visible"). Gives what reads those panes again once the operation is over, however it ended (a cancelled move has moved some of its files), and what the worker tells the folders to.
fn reread_after() -> (impl FnOnce(&mut App) + 'static, Noted) {
    let touched = Arc::new(std::sync::Mutex::new(rf_core::touched::Touched::default()));
    let noted = Noted(touched.clone());
    let reread = move |cx: &mut App| {
        let touched = std::mem::take(&mut *touched.lock().unwrap());
        crate::workspace::reread_touched(&touched, cx);
    };
    (reread, noted)
}

/// Whether a copy or a move brings things from another drive, a phone or a share onto `dest` (not just from one folder of the same
/// drive to another). Pure.
fn comes_from_elsewhere(sources: &[std::path::PathBuf], dest: &std::path::Path) -> bool {
    let root = |p: &std::path::Path| p.components().next().map(|c| c.as_os_str().to_string_lossy().to_lowercase());
    sources.iter().any(|s| is_shell_name(s) || root(s) != root(dest))
}

/// Words for the strip, a folder for the finished card to open, and the mark that tells the
/// card's "Geri al" which undo record is this operation's own (see `undo::last_made`).
pub fn set_extras(cx: &mut App, id: u64, words: Option<String>, open_dest: Option<std::path::PathBuf>, undo_mark: Option<Arc<std::sync::Mutex<Option<std::path::PathBuf>>>>) {
    let Some(entity) = cx.try_global::<OpsGlobal>().map(|g| g.0.clone()) else { return };
    entity.update(cx, |ops, cx| {
        if let Some(op) = ops.ops.iter_mut().find(|o| o.id == id) {
            op.words = words;
            op.open_dest = open_dest;
            op.undo_mark = undo_mark;
        }
        cx.notify();
    });
}

/// Gives operation `id` the names of the items it works on (its card's drop-down lists them when there are several).
pub fn set_names(cx: &mut App, id: u64, paths: &[std::path::PathBuf]) {
    if paths.len() < 2 {
        return;
    }
    // (only the names the card can show are kept: a 100,000-file copy held all its names, about 6 MB, for as long as its card
    // stayed in the list, and up to 30 finished ones stay)
    let names: Vec<String> = paths.iter().take(NAMES_SHOWN).map(|p| rf_core::history::display_name(p)).collect();
    let total = paths.len();
    let Some(entity) = cx.try_global::<OpsGlobal>().map(|g| g.0.clone()) else { return };
    entity.update(cx, |ops, _| {
        if let Some(op) = ops.ops.iter_mut().find(|o| o.id == id) {
            op.names = names;
            op.names_total = total;
        }
    });
}

/// Where a copy or a move takes its items from and where it puts them, as the user reads it. A side is `None` when there is no path
/// to show: a phone's folder has only Windows' own name for it.
#[derive(Clone, Debug, Default, PartialEq)]
struct Route {
    from: Option<String>,
    to: Option<String>,
}

/// A path in full, without the password an FTP address may carry.
fn whole_path(p: &Path) -> Option<String> {
    // (an @ in a cloud account's name is not the end of a password)
    if let Some(folder) = rf_core::hyperdrive::CloudPath::parse(p) {
        return Some(folder.address().to_string_lossy().into_owned());
    }
    let text = p.to_string_lossy();
    if rf_win::ftp::is_remote(p) {
        return Some(rf_core::history::redact_credentials(&text.replace('\\', "/")));
    }
    (!text.starts_with("::")).then(|| text.into_owned())
}

/// The paths the Status Center shows for a transfer (issue 5104): the one item itself, the folder several items are in, or that they
/// come from several folders; and the folder they go to.
fn route_of(sources: &[std::path::PathBuf], dest: &Path) -> Route {
    let from = match sources {
        [] => None,
        [one] => whole_path(one),
        // (a paste can bring 100,000 items: their folders are compared as text, without reading the path's parts again)
        [first, rest @ ..] => match first.parent() {
            Some(dir) if rest.iter().all(|p| p.parent().is_some_and(|d| d.as_os_str() == dir.as_os_str())) => whole_path(dir),
            _ => Some(t!("Birden çok klasör").to_string()),
        },
    };
    Route { from, to: whole_path(dest) }
}

fn set_route(cx: &mut App, id: u64, route: Route) {
    let Some(entity) = cx.try_global::<OpsGlobal>().map(|g| g.0.clone()) else { return };
    entity.update(cx, |ops, cx| {
        if let Some(op) = ops.ops.iter_mut().find(|o| o.id == id) {
            op.route = route;
        }
        cx.notify();
    });
}

/// A path as a card shows it: it wraps after a folder's name (a zero-width space there, as in the preview pane's "Location"), and a
/// very long one loses its middle, never the drive or the last folder, which tell the most.
fn path_lines(path: &str) -> String {
    xfer::middle_truncate(path, 100).replace('\\', "\\\u{200B}").replace('/', "/\u{200B}")
}

/// "Source: C:\Users\x\file.zip" and "Destination: D:\Backup" under an operation's title. The whole path is shown under the
/// pointer.
fn render_route(op: &OpState, p: &Palette) -> Vec<AnyElement> {
    [("op-from", t!("Kaynak:"), &op.route.from), ("op-to", t!("Hedef:"), &op.route.to)]
        .into_iter()
        .filter_map(|(key, label, path)| {
            let path = path.clone()?;
            let shown = crate::rtl::display_text(&path_lines(&path));
            Some(
                h_flex()
                    .id((key, op.id as usize))
                    .w_full()
                    .min_w_0()
                    .gap_1()
                    .items_start()
                    .text_xs()
                    .text_color(p.text_secondary)
                    .tooltip(move |_, cx| rf_ui::tooltip::text(&path, cx))
                    .child(div().flex_shrink_0().text_color(p.text_tertiary).child(label))
                    .child(div().flex_1().min_w_0().child(shown))
                    .into_any_element(),
            )
        })
        .collect()
}

/// How many of an operation's names its card lists.
const NAMES_SHOWN: usize = 200;

/// The file names of an operation, listed under its card when the card is clicked (issue 296).
/// Shows the first [`NAMES_SHOWN`] names and "and N more" for the rest (`total` items in all).
fn render_names(op: &OpState, p: &Palette) -> AnyElement {
    let names = &op.names;
    let total = op.names_total.max(names.len());
    let mut list = v_flex().gap(space::XXS).pt(space::XS).text_size(typography::CAPTION.size).text_color(p.text_secondary);

    for n in names.iter().take(NAMES_SHOWN) {
        list = list.child(
            h_flex()
                .w_full()
                .min_w_0()
                .gap(space::BADGE_X)
                .items_center()
                .child(div().flex_shrink_0().child("•"))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .whitespace_nowrap()
                        .overflow_hidden()
                        .map(|d| crate::rtl::cut_name(d, crate::rtl::display_text(n))), // adds "..." for long names
                ),
        );
    }
    let shown = names.len().min(NAMES_SHOWN);
    if total > shown {
        let more = total - shown;
        list = list.child(
            div()
                .pt(space::XS)
                .text_color(p.text_tertiary)
                .child(t!("ve {n} öğe daha").replace("{n}", &more.to_string())),
        );
    }

    // many names: scroll inside the card instead of growing past the screen
    if names.len() > 8 {
        scrollable::Vertical {
            id: ("op-names", op.id).into(),
            max_height: scroll::STATUS_NAMES_MAX,
            content: list,
            mode: crate::folder_view::scrollbar_mode(),
        }.into_any_element()
    } else {
        list.into_any_element()
    }
}

/// A copy or move cut off by a crash or a shutdown: asked about once the main window is up
/// (Resume / Discard / Later), one job at a time.
pub fn offer_resume(cx: &mut App) {
    offer_resume_but(Vec::new(), cx);
}

/// [`offer_resume`] without the jobs already carried on since the program started: one whose source is away keeps its journal, and
/// "Devam et" would bring the same question back at once, for as long as the source is away. It is asked about at the next start.
fn offer_resume_but(tried: Vec<std::path::PathBuf>, cx: &mut App) {
    let found = cx.background_spawn(async {
        // let the window settle first; the scan itself is a directory listing
        std::thread::sleep(std::time::Duration::from_millis(700));
        rf_win::fastcopy::interrupted()
    });
    cx.spawn(async move |cx| {
        let list = found.await;
        let Some(job) = list.into_iter().find(|j| !tried.contains(&j.journal)) else { return };
        cx.update(|cx| {
            let Some(w) = cx.active_window().or_else(|| cx.windows().first().copied()) else { return };
            let _ = w.update(cx, |_, window, cx| ask_resume(job, tried, window, cx));
        });
    })
    .detach();
}

fn ask_resume(job: rf_win::fastcopy::Interrupted, tried: Vec<std::path::PathBuf>, window: &mut gpui::Window, cx: &mut App) {
    use crate::prompt::{Button, Kind};
    let title = match job.kind {
        Transfer::Copy => t!("Yarıda kalan bir kopyalama var"),
        Transfer::Move => t!("Yarıda kalan bir taşıma var"),
    };
    let what = format!("{} → {}", named(&job.sources), short(&job.dest));
    let msg = format!(
        "{what}\n{} / {} {}\n\n{}",
        job.done.min(job.files),
        job.files,
        t!("dosya tamamlandı"),
        t!("Kaldığı yerden devam edilsin mi? Tamamlanan dosyalar kaynaklarıyla yeniden karşılaştırılır, yarım kalanlar baştan kopyalanır.")
    );
    let (j1, j2) = (job.clone(), job.clone());
    let (mut t1, t2) = (tried.clone(), tried);
    t1.push(job.journal.clone());
    crate::prompt::show(
        title,
        Some(msg),
        None,
        vec![
            Button::new(t!("Devam et"), Kind::Primary, move |_, _, cx| {
                resume_job(cx, j1.clone());
                offer_resume_but(t1.clone(), cx);
                Ok(())
            }),
            Button::new(t!("Vazgeç"), Kind::Normal, move |_, _, cx| {
                // what was copied stays where it is
                rf_win::fastcopy::discard(&j2.journal);
                offer_resume_but(t2.clone(), cx);
                Ok(())
            }),
            Button::new(t!("Sonra"), Kind::Normal, |_, _, _| Ok(())),
        ],
        window,
        cx,
    );
}

/// Carries a cut-off job on in the Status Center, with its original plan. When its source is away the job is kept, and its row gets
/// "Yeniden dene" for when the drive is connected again.
pub fn resume_job(cx: &mut App, job: rf_win::fastcopy::Interrupted) {
    let verb = match job.kind {
        Transfer::Copy => t!("Kopyalanıyor"),
        Transfer::Move => t!("Taşınıyor"),
    };
    let title = format!("{verb}: {} → {}", named(&job.sources), short(&job.dest));
    let limit = u64::from(cx.global::<crate::settings::Settings>().copy_speed_limit) << 20;
    let (reread, noted) = reread_after();
    let away = Arc::new(AtomicBool::new(false));
    let row = std::rc::Rc::new(std::cell::Cell::new(0));
    let (again, was_away, id) = (job.clone(), away.clone(), row.clone());
    let on_done: OnDone = Box::new(move |_, cx: &mut App| {
        reread(cx);
        if was_away.load(Ordering::Relaxed) {
            offer_again(cx, id.get(), again);
        }
    });
    row.set(start_with_id(cx, title, move |t| {
        noted.note(job.kind, &job.sources, &job.dest);
        t.limit.store(limit, Ordering::Relaxed);
        let r = rf_win::fastcopy::resume(&job.journal, t).inspect_err(|e| {
            use rf_win::fastcopy::{Disconnected, OtherDrive, SourceAway};
            away.store(e.is::<SourceAway>() || e.is::<Disconnected>() || e.is::<OtherDrive>(), Ordering::Relaxed)
        });
        if job.kind == Transfer::Move {
            crate::undo::carried_on(&job.dest);
        }
        r
    }, Some(on_done)));
}

/// "Yeniden dene" on the row of a job that waits for its drive.
fn offer_again(cx: &mut App, row: u64, job: rf_win::fastcopy::Interrupted) {
    let run: std::rc::Rc<dyn Fn(&mut App)> = std::rc::Rc::new(move |cx: &mut App| {
        remove(cx, row);
        resume_job(cx, job.clone());
    });
    set_result(cx, row, None, Some((t!("Yeniden dene").to_string(), run)));
}

pub fn archive_progress_pub(t: &Tracker) -> impl FnMut(rf_archive::Progress) + '_ {
    archive_progress(t)
}

/// Holds work while the card is paused. Cancel ends the hold at once so the
/// archive engine sees it on its next check. WHY (issue 1951): archive work never read
/// the paused flag. The card said paused while extraction ran on. Cancel pressed in
/// that state had no visible effect until the work chose to stop by itself.
pub(crate) fn wait_while_paused(paused: &AtomicBool, cancel: &AtomicBool) {
    while paused.load(Ordering::Relaxed) && !cancel.load(Ordering::Relaxed) {
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Archive progress (bytes) → tracker units (permille, fits u32).
fn archive_progress(t: &Tracker) -> impl FnMut(rf_archive::Progress) + '_ {
    move |p: rf_archive::Progress| {
        wait_while_paused(&t.paused, &t.cancel);
        let total = p.total_bytes.max(1);
        let done = (p.done_bytes.min(total) * 1000 / total) as u32;
        // the bytes too, for a speed in MB/s
        t.bytes.set(p.done_bytes, p.total_bytes);
        (t.on_progress)(1000, done, Some(p.current))
    }
}

/// Where an archive from the file list is extracted.
#[derive(Debug, Clone, PartialEq)]
pub enum ExtractTo {
    /// Its own folder, as is.
    Here,
    /// A new folder named after it, next to it.
    Named,
    /// Its own folder when everything in it is under one folder (or it is a single file),
    /// otherwise a new folder named after it.
    Smart,
    /// This folder, as is.
    Into(std::path::PathBuf),
    /// A new folder named after the archive, inside this folder (right-drag drop target).
    NamedInto(std::path::PathBuf),
    /// "Smart", inside this folder (several archives extracted to a chosen folder).
    SmartInto(std::path::PathBuf),
}

/// The archives to extract for a selection: the parts of one split set (`x.part1.rar`, `x.part2.rar`, ...; `x.7z.001`, `x.7z.002`,
/// ...) count once, as the set's first part, which reads the others itself. `set_of` gives every part of the set a path belongs to,
/// first part first (one path for a file that is no part of a set). The order of the selection is kept.
///
/// WHY (Discord, 2026-12-17, 1.3.0-beta.2). With every part selected, each part was extracted as an archive of its own: the same
/// files several times over, with the question about replacing them for each part after the first.
fn one_per_set(archives: Vec<std::path::PathBuf>, set_of: &dyn Fn(&std::path::Path) -> Vec<std::path::PathBuf>) -> Vec<std::path::PathBuf> {
    // (whatever the case, but on Linux "A.zip" and "a.zip" are two archives: the second was left out)
    let key = crate::quick_jump::path_key;
    let mut taken = std::collections::HashSet::new();
    let mut out = Vec::new();
    for a in archives {
        if taken.contains(&key(&a)) {
            continue;
        }
        let set = set_of(&a);
        let first = set.first().cloned().unwrap_or_else(|| a.clone());
        let fresh = taken.insert(key(&first));
        taken.extend(set.iter().map(|p| key(p)));
        taken.insert(key(&a));
        if fresh {
            out.push(if set.len() > 1 { first } else { a });
        }
    }
    out
}

/// Extracts each archive as its own job. Protected ones ask for their password one after the
/// other (probed off the UI thread); the others start at once.
pub fn extract_to(cx: &mut App, archives: Vec<std::path::PathBuf>, to: ExtractTo) {
    // (until each has its operation: a password that is known now is not asked for)
    let open: Vec<_> = archives.iter().cloned().map(crate::archive_view::OpenPlace::new).collect();
    let probe = cx.background_spawn(async move {
        // (the parts of one split set are one archive: `one_per_set`; the disk is asked for the set's parts here, off the interface)
        let list = one_per_set(archives, &|p| rf_archive::volume_set(p));
        let need = list.iter().map(|a| crate::archive_view::needs_password_now(a)).collect::<Vec<bool>>();
        (list, need)
    });
    cx.spawn(async move |cx| {
        let _open = open;
        let (archives, need) = probe.await;
        cx.update(|cx| {
            let mut ask = Vec::new();
            for (a, need) in archives.into_iter().zip(need) {
                if need { ask.push(a) } else { extract_now(cx, a, to.clone()) }
            }
            ask.reverse();
            ask_then_extract(cx, ask, to);
        });
    })
    .detach();
}

/// Asks for a folder (Windows' folder dialog) and extracts the archives there: one archive as
/// is, several each the "smart" way (its own folder, unless it already is one folder).
pub fn extract_pick(cx: &mut App, archives: Vec<std::path::PathBuf>) {
    if archives.is_empty() {
        return;
    }
    let (tx, rx) = futures::channel::oneshot::channel::<Option<std::path::PathBuf>>();
    let title = t!("Çıkarılacak klasör").to_string();
    rf_win::sta::run(move |owner| {
        let _ = tx.send(rf_win::dialogs::pick(owner, &title, rf_win::dialogs::Pick::Folder));
    });
    cx.spawn(async move |cx| {
        let Ok(Some(dir)) = rx.await else { return };
        cx.update(|cx| {
            let to = if archives.len() == 1 { ExtractTo::Into(dir) } else { ExtractTo::SmartInto(dir) };
            extract_to(cx, archives, to);
        });
    })
    .detach();
}

/// Asks for a folder (Windows' folder dialog) and copies the items there: F5 of Total Commander's keys in a tab with one pane.
pub fn copy_pick(cx: &mut App, sources: Vec<std::path::PathBuf>) {
    copy_pick_titled(cx, sources, t!("Klasöre kopyala").to_string());
}

/// [`copy_pick`] with the folder dialog's title given: "Şuraya çıkar…" on items inside an archive asks with its own.
pub(crate) fn copy_pick_titled(cx: &mut App, sources: Vec<std::path::PathBuf>, title: String) {
    let (tx, rx) = futures::channel::oneshot::channel::<Option<std::path::PathBuf>>();
    rf_win::sta::run(move |owner| {
        let _ = tx.send(rf_win::dialogs::pick(owner, &title, rf_win::dialogs::Pick::Folder));
    });
    cx.spawn(async move |cx| {
        let Ok(Some(dest)) = rx.await else { return };
        cx.update(|cx| transfer(cx, Transfer::Copy, sources, dest));
    })
    .detach();
}

/// Asks for a folder (Windows' folder dialog) and moves the items there.
pub fn move_pick(cx: &mut App, sources: Vec<std::path::PathBuf>) {
    let (tx, rx) = futures::channel::oneshot::channel::<Option<std::path::PathBuf>>();
    let title = t!("Klasöre taşı").to_string();
    rf_win::sta::run(move |owner| {
        let _ = tx.send(rf_win::dialogs::pick(owner, &title, rf_win::dialogs::Pick::Folder));
    });
    cx.spawn(async move |cx| {
        let Ok(Some(dest)) = rx.await else { return };
        cx.update(|cx| transfer(cx, Transfer::Move, sources, dest));
    })
    .detach();
}

/// Asks for `archive`'s password in a main window; `then` runs once one was entered. False when there is no window to ask in.
pub(crate) fn ask_password_in_front(cx: &mut App, archive: std::path::PathBuf, wrong: bool, then: impl Fn(&mut App) + 'static) -> bool {
    let kept = archive.clone();
    ask_secret_in_front(cx, archive, wrong, move |pw, cx| crate::archive_view::go_on_with(&kept, pw, || then(cx)))
}

/// The main window a question goes to. The window in front can be the right-click menu's own, which is closing: the prompt was
/// drawn there and went with it, so no password was asked and nothing was extracted.
pub(crate) fn main_window_in_front(cx: &mut App) -> Option<AnyWindowHandle> {
    let main = crate::workspace::main_windows(cx);
    cx.active_window().filter(|a| main.iter().any(|m| m.window_id() == a.window_id())).or_else(|| main.first().copied())
}

/// [`ask_password_in_front`] that hands the password to `got` and keeps nothing.
pub(crate) fn ask_secret_in_front(cx: &mut App, archive: std::path::PathBuf, wrong: bool, got: impl Fn(zeroize::Zeroizing<String>, &mut App) + 'static) -> bool {
    let Some(w) = main_window_in_front(cx) else { return false };
    w.update(cx, |_, window, cx| crate::archive_view::ask_secret(archive, wrong, window, cx, got)).is_ok()
}

/// Asks for the password of the last archive of `rest`, starts it, and goes on with the others.
fn ask_then_extract(cx: &mut App, mut rest: Vec<std::path::PathBuf>, to: ExtractTo) {
    let Some(archive) = rest.pop() else { return };
    let (a, t, r) = (archive.clone(), to.clone(), rest.clone());
    let asked = ask_password_in_front(cx, archive.clone(), false, move |cx| {
        extract_now(cx, a.clone(), t.clone());
        // (the prompt is still closing: the next one opens after it)
        let (r, t) = (r.clone(), t.clone());
        cx.defer(move |cx| ask_then_extract(cx, r, t));
    });
    if asked {
        return;
    }
    extract_now(cx, archive, to.clone());
    ask_then_extract(cx, rest, to);
}

/// The files of `archive` (every part of a split set) with their size and time, as they are before it is extracted. What comes out can
/// have the name of a part (`report.rar` holding a `report.r00`), so the set is never looked for afterwards.
fn archive_files(archive: &std::path::Path) -> Vec<(std::path::PathBuf, Option<(u64, std::time::SystemTime)>)> {
    rf_archive::volume_set(archive).into_iter().map(|p| (p.clone(), stamp_of(&p))).collect()
}

fn stamp_of(p: &std::path::Path) -> Option<(u64, std::time::SystemTime)> {
    std::fs::symlink_metadata(p).ok().and_then(|m| Some((m.len(), m.modified().ok()?)))
}

/// The files to send to the Recycle Bin once an archive was extracted (issues 3055, 3496): `set` as [`archive_files`] found it before,
/// or nothing when the archive still holds something the disk does not (`left_out`: a file skipped because its name was taken, a
/// link), when one of them is another file by now, or when a drive's bin would not take them (`no_bin`): the setting never deletes an
/// archive for good.
fn extracted_to_recycle(set: Vec<(std::path::PathBuf, Option<(u64, std::time::SystemTime)>)>, left_out: bool, no_bin: &dyn Fn(&[std::path::PathBuf]) -> bool) -> Vec<std::path::PathBuf> {
    if left_out || set.iter().any(|(p, was)| was.is_none() || *was != stamp_of(p)) {
        return Vec::new();
    }
    let set: Vec<_> = set.into_iter().map(|(p, _)| p).collect();
    if no_bin(&set) { Vec::new() } else { set }
}

fn extract_now(cx: &mut App, archive: std::path::PathBuf, to: ExtractTo) {
    let title = match &to {
        ExtractTo::Into(d) | ExtractTo::NamedInto(d) | ExtractTo::SmartInto(d) => format!("{} {} → {}", t!("Çıkarılıyor:"), short(&archive), short(d)),
        _ => format!("{} {}", t!("Çıkarılıyor:"), short(&archive)),
    };
    // the folder holding the result, when it is a new one: opened afterwards if the user wants
    let made = Arc::new(parking_lot::Mutex::new(None::<std::path::PathBuf>));
    let made2 = made.clone();
    // links extraction had to skip, for the notice after it ends (issue 5103)
    let links = Arc::new(AtomicU64::new(0));
    let links_work = links.clone();
    let links_done = links.clone();
    // Archive-internal name collisions are asked on the UI thread while the extraction thread waits
    // (issue 5103); the question goes to a main window, since the context menu's own window closes.
    let (ask_tx, mut ask_rx) = futures::channel::mpsc::unbounded::<crate::archive_collision::Ask>();
    let mains = crate::workspace::main_windows(cx);
    let ask_window = cx.active_window().filter(|a| mains.iter().any(|m| m.window_id() == a.window_id())).or_else(|| mains.first().copied());
    cx.spawn(async move |cx| {
        while let Some(q) = ask_rx.next().await {
            let answer = if let Some(w) = ask_window {
                match w.update(cx, |_, window, cx| crate::archive_collision::prompt(&q.conflicts, window, cx)) {
                    Ok(rx) => rx.await.ok().and_then(crate::archive_collision::choice),
                    Err(_) => crate::archive_collision::choice_when_no_window(),
                }
            } else {
                // (no main window could show the question: extract as before, keeping both)
                crate::archive_collision::choice_when_no_window()
            };
            let _ = q.reply.send(answer);
        }
    })
    .detach();
    let (taken, recycle) = {
        let s = cx.global::<crate::settings::Settings>();
        (s.extract_taken, s.recycle_after_extract)
    };
    let spent = Arc::new(parking_lot::Mutex::new(Vec::<std::path::PathBuf>::new()));
    let spent2 = spent.clone();
    let (reread, noted) = reread_after();
    let ask_password = crate::archive_view::password_asker(cx);
    let open = crate::archive_view::OpenPlace::new(archive.clone());
    let work = move |t: Arc<Tracker>| {
        let _open = open;
        let mut prog = archive_progress(&t);
        // an archive inside another archive (issue 2973) is extracted from its copy and what
        // comes out lands beside the outer archive: its own place is inside that file
        use rf_archive::Place;
        let mut archive = archive;
        let mut parent = archive.parent().map(|p| p.to_path_buf()).unwrap_or_default();
        // (the copy of an inner archive is a temporary file: only an archive the user has on the disk is recycled)
        let own_file = archive.exists();
        if !own_file {
            if let Some((outer, _)) = crate::archive_view::split_inside(&archive) {
                if let Some(real) = crate::archive_view::member_file(&archive, &|| t.cancel.load(Ordering::Relaxed), &mut prog) {
                    parent = outer.parent().map(|p| p.to_path_buf()).unwrap_or_default();
                    archive = real;
                }
            }
        }
        // (stopped while the inner archive was being taken out: nothing to extract, and not a failure)
        if t.cancel.load(Ordering::Relaxed) {
            return Ok(false);
        }
        let opts = if own_file {
            crate::archive_view::options(&archive)
        } else {
            match crate::archive_view::options_asking(&archive, &ask_password, &|| t.cancel.load(Ordering::Relaxed)) {
                Some(opts) => opts,
                None => return Ok(false),
            }
        };
        let (into, place) = match &to {
            ExtractTo::Here => (parent.clone(), Place::Folder),
            ExtractTo::Named => (parent.clone(), Place::Named),
            ExtractTo::Into(d) => (d.clone(), Place::Folder),
            ExtractTo::NamedInto(d) => (d.clone(), Place::Named),
            ExtractTo::Smart => (parent.clone(), Place::Smart),
            ExtractTo::SmartInto(d) => (d.clone(), Place::Smart),
        };
        // (the folder the result goes into: the archive's own, or the one picked; a folder made there is under it)
        noted.note_made(std::slice::from_ref(&into));
        // (the archive code makes plain calls: into `Studio Inc.` they would write into `Studio Inc` beside it)
        [&archive, &into].into_iter().try_for_each(|p| fileops::refuse_look_alike(p))?;
        let cancel = t.cancel.clone();
        let stop = || cancel.load(Ordering::Relaxed);
        let skipped = AtomicBool::new(false);
        let mut ask = |found: &[rf_archive::Clash]| {
            let answers = ask_taken(&t, taken, &archive, found);
            skipped.fetch_or(answers.iter().flatten().any(|a| *a == rf_archive::Taken::Skip), Ordering::Relaxed);
            answers
        };
        let col_cancel = t.cancel.clone();
        let mut resolve = |found: &[rf_archive::CaseConflict]| -> Option<rf_archive::CollisionChoice> {
            let (tx, rx) = std::sync::mpsc::channel();
            if ask_tx.unbounded_send(crate::archive_collision::Ask { conflicts: found.to_vec(), reply: tx }).is_err() {
                return None;
            }
            loop {
                match rx.recv_timeout(Duration::from_millis(200)) {
                    Ok(answer) => {
                        skipped.fetch_or(crate::archive_collision::choice_leaves_entries_out(answer), Ordering::Relaxed);
                        break answer;
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) if !col_cancel.load(Ordering::Relaxed) => {}
                    Err(_) => break None,
                }
            }
        };
        let set = if recycle && own_file { archive_files(&archive) } else { Vec::new() };
        match rf_archive::extract_asking_planned(&archive, &into, place, &opts, &mut ask, &mut resolve, &mut prog, &stop) {
            Ok((stats, result)) => {
                links_work.store(stats.skipped, Ordering::Relaxed);
                *made2.lock() = (result != parent).then_some(result);
                if recycle && own_file {
                    *spent2.lock() = extracted_to_recycle(set, skipped.load(Ordering::Relaxed) || stats.skipped > 0, &rf_win::fastrecycle::bin_refuses_any);
                }
                Ok(true)
            }
            Err(e) if e.downcast_ref::<rf_archive::Cancelled>().is_some() => Ok(false),
            Err(e) => {
                if crate::archive_view::password_problem(&e) == Some(true) {
                    // forget it: the next attempt asks again
                    crate::archive_view::set_password(&archive, None);
                }
                Err(e)
            }
        }
    };
    let done: OnDone = Box::new(move |ok, cx| {
        reread(cx);
        let dir = made.lock().take();
        if let (true, Some(dir), true) = (ok, dir, cx.global::<crate::settings::Settings>().open_after_extract) {
            if dir.is_dir() {
                crate::workspace::route_ipc(dir.to_string_lossy().into_owned(), cx);
            }
        }
        // the delete of the right-click menu: its own card, with Undo
        let spent = std::mem::take(&mut *spent.lock());
        if ok && !spent.is_empty() {
            delete(cx, spent, false);
        }
        if ok {
            crate::archive_collision::notify_skipped_links(links_done.load(Ordering::Relaxed), cx);
        }
    });
    start_with(cx, title, work, Some(done));
}

/// What an upload of `sources` into the server folder `dest` sends, and under which name: a name the folder already has (`there`,
/// compared by `key`) is asked about (`ask`) as a copy on this PC asks. Replace sends it as it is (a folder is written into),
/// Skip leaves it out, Keep both and "another name" send it under a free name. A file against a folder cannot replace: it is
/// kept beside. `None`: the question was cancelled, nothing is sent.
fn plan_upload(
    sources: &[std::path::PathBuf],
    dest: &std::path::Path,
    there: &[rf_core::Entry],
    key: &dyn Fn(&str) -> String,
    ask: &dyn Fn(&[rf_win::fastcopy::Conflict]) -> Option<Vec<rf_win::fastcopy::Resolve>>,
) -> Option<Vec<(std::path::PathBuf, String)>> {
    use rf_win::fastcopy::{Conflict, Resolve};
    let mut plan: Vec<(std::path::PathBuf, String)> = Vec::new();
    let mut clashes: Vec<(Conflict, String)> = Vec::new();
    let mut existing = std::collections::HashMap::new();
    for e in there {
        existing.entry(key(&e.name)).or_insert(e);
    }
    let occupied = |name: &str, used: &HashSet<String>| {
        let k = key(name);
        existing.contains_key(&k) || used.contains(&k)
    };
    let mut used = HashSet::new();
    let mut duplicates = Vec::new();
    for s in sources {
        let name = s.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let k = key(&name);
        let Some(e) = existing.get(&k) else {
            if !used.insert(k) {
                duplicates.push(plan.len());
            }
            plan.push((s.clone(), name));
            continue;
        };
        let meta = std::fs::metadata(rf_win::wide::exact(s)).ok();
        let src_dir = meta.as_ref().is_some_and(|m| m.is_dir());
        clashes.push((
            Conflict {
                src: s.clone(),
                dst: dest.join(&*e.name),
                src_dir,
                dst_dir: e.is_dir(),
                src_size: if src_dir { 0 } else { meta.as_ref().map_or(0, |m| m.len()) },
                dst_size: e.size,
                src_time: meta.and_then(|m| m.modified().ok()),
                dst_time: u64::try_from(e.modified_ms).ok().filter(|ms| *ms > 0).map(|ms| std::time::UNIX_EPOCH + Duration::from_millis(ms)),
            },
            name,
        ));
    }
    // Two folders can supply the same name. A move would delete both originals after the second upload
    // overwrote the first (#2190). Reserve the original names before picking numbers for the others.
    for i in duplicates {
        let (s, name) = &mut plan[i];
        *name = rf_win::remote::kept_name(name, rf_win::wide::exact(s).is_dir(), &|n| occupied(n, &used));
        used.insert(key(name));
    }
    if clashes.is_empty() {
        return Some(plan);
    }
    let answers = ask(&clashes.iter().map(|(c, _)| c.clone()).collect::<Vec<_>>())?;
    for ((c, name), r) in clashes.into_iter().zip(answers) {
        let r = c.settled(r);
        let r = if r == Resolve::Replace && c.mismatched() { Resolve::KeepBoth } else { r };
        let wanted = match &r {
            Resolve::Skip => continue,
            Resolve::Replace if used.insert(key(&name)) => {
                plan.push((c.src, name));
                continue;
            }
            Resolve::As(n) if !n.trim().is_empty() && n.trim() == n && n != "." && n != ".." && !n.contains(['/', '\\']) => n.clone(),
            _ => name,
        };
        // (a name neither on the server nor given to another item of this upload)
        let taken = |n: &str| occupied(n, &used);
        let name = if taken(&wanted) { rf_win::remote::kept_name(&wanted, c.src_dir, &taken) } else { wanted };
        used.insert(key(&name));
        plan.push((c.src, name));
    }
    Some(plan)
}

/// A move recycles whole folders. A file inside one can change without changing the folder's own
/// time. Keep the names and file details for the check after the last upload, without following links.
type UploadStamp = std::collections::HashMap<std::path::PathBuf, Option<(std::fs::FileType, u64, std::time::SystemTime)>>;

fn upload_stamp(path: &Path) -> std::io::Result<UploadStamp> {
    let mut entries = std::collections::HashMap::new();
    let mut todo = vec![path.to_path_buf()];
    while let Some(p) = todo.pop() {
        let exact = rf_win::wide::exact(&p);
        let meta = std::fs::symlink_metadata(&exact)?;
        if meta.is_dir() && !meta.is_symlink() {
            // A folder's time can catch up late on Windows. Compare its entries, including empty folders.
            for child in std::fs::read_dir(&exact)? {
                todo.push(child?.path());
            }
            entries.insert(p, None);
        } else {
            entries.insert(p, Some((meta.file_type(), meta.len(), meta.modified()?)));
        }
    }
    Ok(entries)
}

/// Sends the items of a [`plan_upload`] one after another and gives the ones that are up. `None`: cancelled, also while the last one
/// went up; a move then takes nothing away here.
fn upload_planned(
    plan: Vec<(std::path::PathBuf, String)>,
    kind: Transfer,
    t: &Tracker,
    mut upload: impl FnMut(&std::path::Path, &str) -> std::io::Result<()>,
) -> std::io::Result<Option<Vec<std::path::PathBuf>>> {
    // We upload one file or folder at a time. Count only what is left after Skip (#3412).
    let total = plan.len() as u32;
    let mut sent = Vec::new();
    let mut originals = Vec::new();
    for (s, name) in plan {
        wait_while_paused(&t.paused, &t.cancel);
        if t.cancel.load(Ordering::Relaxed) {
            return Ok(None);
        }
        (t.on_progress)(total, sent.len() as u32, Some(name.clone()));
        if kind == Transfer::Move {
            originals.push(upload_stamp(&s)?);
            wait_while_paused(&t.paused, &t.cancel);
            if t.cancel.load(Ordering::Relaxed) {
                return Ok(None);
            }
        }
        upload(&s, &name)?;
        sent.push(s);
    }
    // An upload already under way runs to its end. A pause during the last one must still hold the local delete.
    loop {
        wait_while_paused(&t.paused, &t.cancel);
        if t.cancel.load(Ordering::Relaxed) {
            return Ok(None);
        }
        // An edit during a later upload or a pause (#6832) has never gone to the server.
        for (path, before) in sent.iter().zip(&originals) {
            if upload_stamp(path)? != *before {
                let msg = t!("Yükleme sırasında {path} değişti. Bu bilgisayardaki dosyalar silinmedi.");
                return Err(std::io::Error::other(msg.replace("{path}", &path.to_string_lossy())));
            }
        }
        if !t.paused.load(Ordering::Relaxed) {
            return Ok((!t.cancel.load(Ordering::Relaxed)).then_some(sent));
        }
    }
}

/// Only a move removes originals, and only those sent. Declining the delete (e.g. a file too big for the bin, #3806)
/// cancels the move even though the server has its copy.
fn finish_upload(
    kind: Transfer,
    sent: Option<Vec<std::path::PathBuf>>,
    recycle: impl FnOnce(&[std::path::PathBuf]) -> anyhow::Result<bool>,
) -> anyhow::Result<bool> {
    match sent {
        None => Ok(false),
        Some(paths) if kind == Transfer::Move && !paths.is_empty() => recycle(&paths),
        Some(_) => Ok(true),
    }
}

/// What happens to the files whose names are taken where an archive is extracted: the question a copy asks, or what Settings says
/// for all of them (discussion 1580).
fn ask_taken(
    t: &Tracker,
    how: crate::settings::ExtractTaken,
    archive: &std::path::Path,
    found: &[rf_archive::Clash],
) -> Option<Vec<rf_archive::Taken>> {
    use crate::settings::ExtractTaken as H;
    use rf_archive::Taken;
    use rf_win::fastcopy::{Conflict, Resolve};
    let all = |a: Taken| Some(vec![a; found.len()]);
    let ask = match (how, &t.ask) {
        (H::Ask, Some(ask)) => ask,
        (H::Replace, _) => return all(Taken::Replace),
        (H::Skip, _) => return all(Taken::Skip),
        (H::KeepBoth | H::Ask, _) => return all(Taken::KeepBoth),
    };
    let list: Vec<Conflict> = found
        .iter()
        .map(|c| {
            let there = std::fs::metadata(&c.there).ok();
            Conflict {
                src: archive.join(&c.name),
                dst: c.there.clone(),
                src_dir: false,
                dst_dir: false,
                src_size: c.size,
                dst_size: there.as_ref().map_or(0, |m| m.len()),
                src_time: u64::try_from(c.modified_ms).ok().filter(|ms| *ms > 0).map(|ms| std::time::UNIX_EPOCH + Duration::from_millis(ms)),
                dst_time: there.and_then(|m| m.modified().ok()),
            }
        })
        .collect();
    let answers = ask(&list)?.into_iter().zip(&list).map(|(a, c)| match c.settled(a) {
        Resolve::Replace => Taken::Replace,
        Resolve::Skip | Resolve::Newer => Taken::Skip,
        Resolve::KeepBoth => Taken::KeepBoth,
        Resolve::As(name) => Taken::As(name),
    });
    Some(answers.collect())
}

/// Creates an archive with options: a password, a 7z dictionary size, parts of a given size.
pub fn compress_opts(cx: &mut App, sources: Vec<std::path::PathBuf>, dest: std::path::PathBuf, format: rf_archive::Format, level: u32, opts: rf_archive::CompressOptions) {
    let title = format!("{} {} → {}", t!("Sıkıştırılıyor:"), named(&sources), short(&dest));
    let (reread, noted) = reread_after();
    start_with(cx, title, move |t| {
        noted.note_made(&dest.parent().map(|p| vec![p.to_path_buf()]).unwrap_or_default());
        let cancel = t.cancel.clone();
        let mut prog = archive_progress(&t);
        match rf_archive::compress_with(&sources, &dest, format, level, &opts, &mut prog, &|| cancel.load(Ordering::Relaxed)) {
            Ok(_) => Ok(true),
            Err(e) if e.downcast_ref::<rf_archive::Cancelled>().is_some() => Ok(false),
            Err(e) => Err(e),
        }
    }, Some(Box::new(move |_, cx: &mut App| reread(cx))));
}

/// RAR through WinRAR's Rar.exe (`level` 0…9).
pub fn compress_rar(cx: &mut App, sources: Vec<std::path::PathBuf>, dest: std::path::PathBuf, level: u32, password: Option<String>) {
    let title = format!("{} {} → {}", t!("Sıkıştırılıyor:"), named(&sources), short(&dest));
    let (reread, noted) = reread_after();
    start_with(cx, title, move |t| {
        noted.note_made(&dest.parent().map(|p| vec![p.to_path_buf()]).unwrap_or_default());
        sources.iter().chain([&dest]).try_for_each(|p| fileops::refuse_look_alike(p))?;
        let cancel = t.cancel.clone();
        let mut prog = archive_progress(&t);
        match rf_archive::compress_rar(&sources, &dest, level, password.as_deref(), &mut prog, &|| cancel.load(Ordering::Relaxed)) {
            Ok(_) => Ok(true),
            Err(e) if e.downcast_ref::<rf_archive::Cancelled>().is_some() => Ok(false),
            Err(e) => Err(e),
        }
    }, Some(Box::new(move |_, cx: &mut App| reread(cx))));
}

pub fn compress(cx: &mut App, sources: Vec<std::path::PathBuf>, dest: std::path::PathBuf, format: rf_archive::Format) {
    compress_level(cx, sources, dest, format, 5)
}

/// `level`: 0 store … 9 smallest.
pub fn compress_level(cx: &mut App, sources: Vec<std::path::PathBuf>, dest: std::path::PathBuf, format: rf_archive::Format, level: u32) {
    let title = format!("{} {} → {}", t!("Sıkıştırılıyor:"), named(&sources), short(&dest));
    let (reread, noted) = reread_after();
    start_with(cx, title, move |t| {
        noted.note_made(&dest.parent().map(|p| vec![p.to_path_buf()]).unwrap_or_default());
        let cancel = t.cancel.clone();
        let mut prog = archive_progress(&t);
        match rf_archive::compress(&sources, &dest, format, level, &mut prog, &|| cancel.load(Ordering::Relaxed)) {
            Ok(_) => Ok(true),
            Err(e) if e.downcast_ref::<rf_archive::Cancelled>().is_some() => Ok(false),
            Err(e) => Err(e),
        }
    }, Some(Box::new(move |_, cx: &mut App| reread(cx))));
}

/// The pictures right in `folders` that are to be converted to `format` (issue 1151), by name. Not those in folders below, not hidden
/// ones, and not those already in that format: they would only be the same pictures again.
fn pictures_in(folders: &[std::path::PathBuf], format: rf_convert::PictureFormat) -> std::io::Result<Vec<std::path::PathBuf>> {
    let mut found = Vec::new();
    for folder in folders {
        let from = found.len();
        for entry in std::fs::read_dir(folder)? {
            let entry = entry?;
            let path = entry.path();
            let ext = rf_convert::ext_of(&path);
            if rf_convert::is_picture(&ext) && rf_convert::PictureFormat::of_ext(&ext) != Some(format) && !is_hidden(&entry) && path.is_file() {
                found.push(path);
            }
        }
        found[from..].sort();
    }
    Ok(found)
}

/// Whether the system hides this entry: a name with a dot in front on Linux and the Mac (where Windows' "._" companions of
/// pictures are such names too), the attribute on Windows.
fn is_hidden(entry: &std::fs::DirEntry) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        entry.metadata().is_ok_and(|m| m.file_attributes() & rf_core::attrs::HIDDEN != 0)
    }
    #[cfg(not(windows))]
    entry.file_name().to_string_lossy().starts_with('.')
}

/// Pictures written in another format next to their originals (the converter); of folders, the pictures in them. Nothing is replaced:
/// a name that is taken gets a number. The files run a few at a time; one that cannot be read is named when the work ends, and the
/// others are still made.
pub fn convert_pictures(cx: &mut App, sources: Vec<std::path::PathBuf>, format: rf_convert::PictureFormat, options: rf_convert::PictureOptions) {
    let title = format!("{} {} → {}", t!("Dönüştürülüyor:"), named(&sources), format.label());
    let (reread, noted) = reread_after();
    start_with(cx, title, move |t| {
        let mut sources = sources;
        if sources.iter().all(|p| p.is_dir()) {
            sources = pictures_in(&sources, format)?;
            anyhow::ensure!(!sources.is_empty(), "{}", t!("Burada {format} biçimine dönüştürülecek resim yok").replace("{format}", format.label()));
        }
        noted.note_made(&sources.iter().filter_map(|p| p.parent().map(|d| d.to_path_buf())).collect::<Vec<_>>());
        let progress = |done: u32, total: u32, name: &str| (t.on_progress)(total, done, Some(name.to_string()));
        let convert = |source: &std::path::Path| crate::convert_cli::menu_picture(source, format, &options);
        let outcomes = rf_win::convert::pictures_with(&sources, &t.cancel, &progress, &convert);
        let failed: Vec<(String, String)> = outcomes
            .iter()
            .filter_map(|o| o.result.as_ref().err().map(|e| (rf_core::history::display_name(&o.source), format!("{e:#}"))))
            .collect();
        for (name, why) in &failed {
            log::warn!("convert to {}: {name}: {why}", format.label());
        }
        match failed.first() {
            Some((name, why)) => anyhow::bail!(
                "{}",
                t!("{n} dosya dönüştürülemedi. İlki: {name}: {why}").replace("{n}", &failed.len().to_string()).replace("{name}", name).replace("{why}", why)
            ),
            // (stopped before every file was begun: cancelled, not done)
            None => Ok(outcomes.len() == sources.len()),
        }
    }, Some(Box::new(move |_, cx: &mut App| reread(cx))));
}

/// Archives into another archive format, each beside itself (`rf_archive::convert`; the converter's step 1e). One after another in one
/// Status Center entry; the files that could not be converted are said at the end, as for pictures.
pub fn convert_archives(cx: &mut App, sources: Vec<std::path::PathBuf>, format: rf_archive::Format) {
    let title = format!("{} {} → {}", t!("Dönüştürülüyor:"), named(&sources), format.extension());
    start(cx, title.clone(), move |t| {
        let cancel = t.cancel.clone();
        let mut failed: Vec<(String, String)> = Vec::new();
        let mut links = 0;
        let n = sources.len() as u64;
        for (i, source) in sources.iter().enumerate() {
            if cancel.load(Ordering::Relaxed) {
                return Ok(false);
            }
            let i = i as u64;
            // (each archive is its share of the bar)
            let mut prog = |p: rf_archive::Progress| {
                let total = p.total_bytes.max(1);
                let done = ((i * 1000 + p.done_bytes.min(total) * 1000 / total) / n.max(1)) as u32;
                (t.on_progress)(1000, done, Some(p.current));
            };
            match rf_archive::convert(source, format, 5, &mut prog, &|| cancel.load(Ordering::Relaxed)) {
                Ok(made) => links += made.links_left_out,
                Err(e) if e.downcast_ref::<rf_archive::Cancelled>().is_some() => return Ok(false),
                Err(e) => {
                    log::warn!("convert to {}: {}: {e:#}", format.extension(), source.display());
                    failed.push((rf_core::history::display_name(source), format!("{e:#}")));
                }
            }
        }
        // (the old archive is still needed then: said on the card, as what a document loses)
        if links > 0 && let Some(retitle) = &t.retitle {
            retitle(format!("{title} ({})", t!("yeni arşive alınamayan bağlantı: {n}").replace("{n}", &links.to_string())));
        }
        match failed.first() {
            Some((name, why)) => anyhow::bail!(
                "{}",
                t!("{n} dosya dönüştürülemedi. İlki: {name}: {why}").replace("{n}", &failed.len().to_string()).replace("{name}", name).replace("{why}", why)
            ),
            None => Ok(true),
        }
    });
}

/// Text files (plain text, Markdown, HTML) into another of those formats, each beside itself (`rf_convert::convert_text_file`). One
/// after another in one Status Center entry; the files that could not be converted are said at the end, as for pictures.
pub fn convert_texts(cx: &mut App, sources: Vec<std::path::PathBuf>, format: rf_convert::TextFormat) {
    let title = format!("{} {} → {}", t!("Dönüştürülüyor:"), named(&sources), format.label());
    start(cx, title, move |t| {
        let mut failed: Vec<(String, String)> = Vec::new();
        let n = sources.len() as u32;
        for (i, source) in sources.iter().enumerate() {
            if t.cancel.load(Ordering::Relaxed) {
                return Ok(false);
            }
            (t.on_progress)(n, i as u32, Some(rf_core::history::display_name(source)));
            if let Err(e) = rf_convert::convert_text_file(source, format) {
                log::warn!("convert to {}: {}: {e:#}", format.label(), source.display());
                failed.push((rf_core::history::display_name(source), format!("{e:#}")));
            }
        }
        match failed.first() {
            Some((name, why)) => anyhow::bail!(
                "{}",
                t!("{n} dosya dönüştürülemedi. İlki: {name}: {why}").replace("{n}", &failed.len().to_string()).replace("{name}", name).replace("{why}", why)
            ),
            None => Ok(true),
        }
    });
}

/// Audio files written in another audio format next to the originals (the converter): one after another, each in a helper process
/// of its own (`convert_audio`), the bar moving with the time of the file in work. A file that cannot be converted is named when
/// the work ends, and the others are still made. A cancel ends the helper and removes the half-written file.
pub fn convert_audio(cx: &mut App, sources: Vec<std::path::PathBuf>, format: rf_convert::AudioFormat, options: rf_convert::AudioOptions) {
    let title = format!("{} {} → {}", t!("Dönüştürülüyor:"), named(&sources), format.label());
    let (reread, noted) = reread_after();
    start_with(cx, title, move |t| {
        noted.note_made(&sources.iter().filter_map(|p| p.parent().map(|d| d.to_path_buf())).collect::<Vec<_>>());
        let mut progress = |overall: f32, name: &str| (t.on_progress)(1000, (overall.clamp(0.0, 1.0) * 1000.0) as u32, Some(name.to_string()));
        let outcomes = crate::convert_audio::convert_files(&sources, format, &options, &t.cancel, &mut progress);
        let failed: Vec<(String, String)> = outcomes
            .iter()
            .filter_map(|o| o.result.as_ref().err().map(|e| (rf_core::history::display_name(&o.source), format!("{e:#}"))))
            .collect();
        for (name, why) in &failed {
            log::warn!("convert to {}: {name}: {why}", format.label());
        }
        match failed.first() {
            Some((name, why)) => anyhow::bail!(
                "{}",
                t!("{n} dosya dönüştürülemedi. İlki: {name}: {why}").replace("{n}", &failed.len().to_string()).replace("{name}", name).replace("{why}", why)
            ),
            // (stopped before every file was done: cancelled, not finished)
            None => Ok(outcomes.len() == sources.len()),
        }
    }, Some(Box::new(move |_, cx: &mut App| reread(cx))));
}

/// Videos into MP4, their sound, a GIF or one picture, each beside itself (`convert_video`: one helper process a file, Windows' Media
/// Foundation inside). One after another in one Status Center entry with the bar moving by time inside the file; a stop ends the
/// helper and removes the half file. The files that could not be converted are said at the end, as for pictures.
pub fn convert_videos(cx: &mut App, sources: Vec<std::path::PathBuf>, target: rf_convert::VideoTarget, options: rf_convert::VideoOptions) {
    let title = format!("{} {} → {}", t!("Dönüştürülüyor:"), named(&sources), target.label());
    let (reread, noted) = reread_after();
    start_with(cx, title, move |t| {
        noted.note_made(&sources.iter().filter_map(|p| p.parent().map(|d| d.to_path_buf())).collect::<Vec<_>>());
        let progress = |permille: u32, name: &str| (t.on_progress)(1000, permille, Some(name.to_string()));
        let outcomes = crate::convert_video::convert_all(&sources, target, &options, &t.cancel, &progress);
        let failed: Vec<(String, String)> = outcomes
            .iter()
            .filter_map(|(source, r)| r.as_ref().err().map(|e| (rf_core::history::display_name(source), format!("{e:#}"))))
            .collect();
        for (name, why) in &failed {
            log::warn!("convert to {}: {name}: {why}", target.label());
        }
        match failed.first() {
            Some((name, why)) => anyhow::bail!(
                "{}",
                t!("{n} dosya dönüştürülemedi. İlki: {name}: {why}").replace("{n}", &failed.len().to_string()).replace("{name}", name).replace("{why}", why)
            ),
            // (stopped before every file was done: cancelled, not finished)
            None => Ok(outcomes.len() == sources.len()),
        }
    }, Some(Box::new(move |_, cx: &mut App| reread(cx))));
}

/// Tables and data (CSV, TSV, XLSX, XLS, ODS, JSON) into another table format or an HTML or Markdown table, each beside itself
/// (`rf_convert::convert_table_file`, run in a helper process per file: see `convert_table`). A file is its share of the bar; the
/// ones that could not be converted are said at the end, as for pictures.
pub fn convert_tables(cx: &mut App, sources: Vec<std::path::PathBuf>, format: rf_convert::TableFormat, options: rf_convert::TableOptions) {
    let title = format!("{} {} → {}", t!("Dönüştürülüyor:"), named(&sources), format.label());
    let (reread, noted) = reread_after();
    start_with(cx, title, move |t| {
        noted.note_made(&sources.iter().filter_map(|p| p.parent().map(|d| d.to_path_buf())).collect::<Vec<_>>());
        let mut failed: Vec<(String, String)> = Vec::new();
        let n = sources.len() as u32;
        for (i, source) in sources.iter().enumerate() {
            if t.cancel.load(Ordering::Relaxed) {
                return Ok(false);
            }
            (t.on_progress)(n, i as u32, Some(rf_core::history::display_name(source)));
            match crate::convert_table::convert_file(source, format, &options, &t.cancel) {
                Ok(Some(_)) => {}
                Ok(None) => return Ok(false),
                Err(e) => {
                    log::warn!("convert to {}: {}: {e:#}", format.label(), source.display());
                    failed.push((rf_core::history::display_name(source), format!("{e:#}")));
                }
            }
        }
        match failed.first() {
            Some((name, why)) => anyhow::bail!(
                "{}",
                t!("{n} dosya dönüştürülemedi. İlki: {name}: {why}").replace("{n}", &failed.len().to_string()).replace("{name}", name).replace("{why}", why)
            ),
            None => Ok(true),
        }
    }, Some(Box::new(move |_, cx: &mut App| reread(cx))));
}

/// A place only Windows' own engine reaches: an item of a shell folder (a phone's, `::{...}`) or of an FTP server.
pub(crate) fn is_shell_name(p: &std::path::Path) -> bool {
    p.to_string_lossy().starts_with("::") || rf_win::ftp::is_remote(p)
}

/// Whether every source is an empty folder inside the temp folder `temp`: what FileZilla and WinSCP drag out of a server. They
/// learn where it was dropped from their shell copy hook, which only Windows' copy engine calls, and then download there; our engine
/// copied the empty folder and nothing came (issues 5064 and 4376). Such a copy goes to Windows' engine.
pub(crate) fn copy_hook_stand_ins(sources: &[std::path::PathBuf], temp: &std::path::Path) -> bool {
    let temp = temp.to_string_lossy().trim_end_matches('\\').to_lowercase();
    !temp.is_empty()
        && !sources.is_empty()
        && sources.iter().all(|s| {
            let p = s.to_string_lossy().to_lowercase();
            p.strip_prefix(&temp).is_some_and(|rest| rest.starts_with('\\') && rest.len() > 1)
                && std::fs::read_dir(s).is_ok_and(|mut entries| entries.next().is_none())
        })
}

/// Items of a shell folder (a phone's) deleted for good by Windows' engine (the device has no recycle bin), then `after`. `what`: how
/// the card names them (their paths end in the phone's own IDs, issue 6399).
pub fn delete_in_shell(cx: &mut App, what: String, paths: Vec<std::path::PathBuf>, after: impl FnOnce(bool, &mut App) + 'static) {
    cx.defer(move |cx| {
        crate::workspace::release_paths(&paths, cx);
        delete_in_shell_now(cx, &what, paths, after);
    });
}

/// `after` is told whether the delete went well (`true`): the phone's folder then takes the items out of its list as it stands
/// instead of reading the phone again.
fn delete_in_shell_now(cx: &mut App, what: &str, paths: Vec<std::path::PathBuf>, after: impl FnOnce(bool, &mut App) + 'static) {
    let title = format!("{} {}", t!("Kalıcı olarak siliniyor:"), short_name(what, 44));
    start_with_id(cx, title, move |t| fileops::delete_on_device(&paths, t), Some(Box::new(move |ok, cx| after(ok, cx))));
}

pub fn delete(cx: &mut App, paths: Vec<std::path::PathBuf>, permanent: bool) {
    delete_ex(cx, paths, permanent, DeleteHistory::Record)
}

/// Like [`delete`], then runs `after` when the job ends (shell views backed by disk paths use it to drop deleted rows or refresh,
/// issue #8911).
pub(crate) fn delete_then(cx: &mut App, paths: Vec<std::path::PathBuf>, permanent: bool, after: Option<OnDone>) {
    delete_ex_then(cx, paths, permanent, DeleteHistory::Record, after)
}

/// What an operation works on, by name: the one item's name, or the first item's name and how many more ("photo1.jpg + 4 more").
/// The cards said "1 item" or "5 items", which did not tell one running operation from another, nor what had just been deleted
/// (issue 296). A long name is cut in its middle, so that its beginning and its extension stay.
pub(crate) fn named(paths: &[std::path::PathBuf]) -> String {
    let Some(first) = paths.first() else { return crate::i18n::items(0) };
    let name = short_name(&rf_core::history::display_name(first), 44);
    match paths.len() - 1 {
        0 => name,
        more => t!("{name} ve {n} öğe daha").replace("{name}", &name).replace("{n}", &more.to_string()),
    }
}

/// `name` in at most `most` characters: its beginning, an ellipsis, its end.
fn short_name(name: &str, most: usize) -> String {
    let chars: Vec<char> = name.chars().collect();
    if chars.len() <= most {
        return name.to_string();
    }
    let tail = most / 3;
    let head = most - tail - 1;
    chars[..head].iter().chain(std::iter::once(&'…')).chain(chars[chars.len() - tail..].iter()).collect()
}

pub(crate) enum DeleteHistory {
    Record,
    Ignore,
    Redo(crate::undo::RecycleReplay),
    /// Undo of a copy: the copies go.
    Undo(crate::undo::ReplayJob),
}

pub(crate) fn delete_ex(cx: &mut App, paths: Vec<std::path::PathBuf>, permanent: bool, history: DeleteHistory) {
    delete_ex_then(cx, paths, permanent, history, None)
}

fn delete_ex_then(cx: &mut App, paths: Vec<std::path::PathBuf>, permanent: bool, history: DeleteHistory, after: Option<OnDone>) {
    if has_root(&paths) {
        return root_notice(cx);
    }
    // first nothing of ours may hold a folder under these (issue 1236): after the update that asked for the delete, as it updates
    // every window
    cx.defer(move |cx| {
        crate::workspace::release_paths(&paths, cx);
        delete_now(cx, paths, permanent, history, after);
    });
}

fn delete_now(cx: &mut App, paths: Vec<std::path::PathBuf>, permanent: bool, history: DeleteHistory, after: Option<OnDone>) {
    let record = matches!(history, DeleteHistory::Record);
    // a pinned folder that is deleted leaves the sidebar (its question was answered before this)
    crate::places::pins_drop(cx, &paths);
    let title = if permanent {
        format!("{} {}", t!("Kalıcı olarak siliniyor:"), named(&paths))
    } else {
        format!("{} {}", t!("Geri dönüşüm kutusuna taşınıyor:"), named(&paths))
    };
    // what the card says when Windows will not take something in the bin and asks to delete it permanently (issue 1442)
    let refused = format!("{} {}", t!("Geri dönüşüm kutusu bunu almıyor:"), named(&paths));
    let fast = cx.global::<crate::settings::Settings>().fast_file_ops;
    let fast_bin = cx.global::<crate::settings::Settings>().fast_recycle;
    let mark = Arc::new(std::sync::Mutex::new(None::<std::path::PathBuf>));
    let marker = mark.clone();
    let listed = paths.clone();
    let deleted = paths.clone();
    let (reread, noted) = reread_after();
    let on_done: OnDone = Box::new(move |ok, cx: &mut App| {
        reread(cx);
        crate::disk_usage::forget_deleted(cx, deleted.clone());
        // what was deleted leaves the tags and Home's recent list (only what is really gone: a part that failed stays)
        crate::workspace::forget_deleted_recent(cx, deleted.clone());
        crate::tags::forget_deleted(cx, deleted);
        if !permanent {
            crate::workspace::reload_bins(cx);
        }
        if let Some(after) = after {
            after(ok, cx);
        }
    });
    let id = start_with_id(cx, title, move |t| {
        let (mut history, mut paths) = (history, paths);
        let others = if let DeleteHistory::Undo(job) = &mut history { job.leave_others(&mut paths) } else { None };
        if let Some(said) = others.clone().filter(|_| paths.is_empty()) {
            return Err(anyhow::anyhow!(said));
        }
        noted.note_delete(&paths);
        // the preview pane lets go of a file it shows from these first (issue 1134, see `release_paths`)
        rf_win::preview_host::release_paths(&paths, std::time::Duration::from_secs(2));
        // permanent: our parallel delete (the shell takes what it can't); recycle bin: the shell
        let r = if permanent && fast {
            rf_win::fastdelete::delete_permanent(&paths, t.clone(), rf_win::fastdelete::threads_for(&paths))
        } else if !permanent && fast_bin {
            // the Recycle Bin by renaming where that is sure (rf_win::fastrecycle: 20,000 files in a moment instead of ~47 s); the
            // rest, and every case it is not sure of, through Windows' engine as before
            let rest = rf_win::fastrecycle::recycle(&paths, &t);
            if rest.is_empty() {
                Ok(true)
            } else {
                retitle_if_refused(&rest, &t, refused);
                let started = std::time::Instant::now();
                let r = fileops::delete_tracked(&rest, false, t.clone());
                // (with a question of Windows' on the screen this is the user's time too)
                if started.elapsed() >= std::time::Duration::from_secs(2) {
                    log::warn!("recycle: Windows' engine took {} ms for {} item(s)", started.elapsed().as_millis(), rest.len());
                }
                r
            }
        } else {
            if !permanent {
                retitle_if_refused(&paths, &t, refused);
            }
            fileops::delete_tracked(&paths, permanent, t.clone())
        };
        let pairs = t.results.lock().unwrap().clone();
        if let DeleteHistory::Redo(mut replay) = history {
            // Each delete allocates new bin names, even for the same paths.
            replay.moved(pairs);
        } else if let DeleteHistory::Undo(job) = history {
            job.deleted(crate::undo::End::of(&r, &t));
        } else if record && !permanent && !pairs.is_empty() {
            *marker.lock().unwrap() = pairs.first().map(|(_, bin)| bin.clone());
            crate::undo::push(crate::undo::UndoOp::Recycled { pairs });
        }
        match others {
            Some(said) if matches!(r, Ok(true)) => Err(anyhow::anyhow!(said)),
            _ => r,
        }
    }, Some(on_done));
    if record && !permanent {
        set_extras(cx, id, None, None, Some(mark));
    }
    set_names(cx, id, &listed);
}

/// Retitles a recycle's card when Windows will not put some of `paths` in the bin and asks to delete them permanently: the card
/// said "moving to the Recycle Bin" under Windows' question (issue 1442). Measured on its own thread (a folder's size takes a
/// moment), beside Windows' work, so the delete does not wait for it.
fn retitle_if_refused(paths: &[std::path::PathBuf], t: &Arc<Tracker>, title: String) {
    let (paths, t) = (paths.to_vec(), t.clone());
    let _ = std::thread::Builder::new().name("rf-bin-check".into()).spawn(move || {
        if rf_win::fastrecycle::bin_refuses_any(&paths) {
            if let Some(retitle) = &t.retitle {
                retitle(title);
            }
        }
    });
}

/// Title-bar button (top right, like Files): idle icon, a progress bar under it while work
/// runs, red when a failure has not been looked at. Click toggles the flyout.
/// Puts the operations' progress on every main window's taskbar button (when it changed by a
/// tenth of a percent or more).
pub fn sync_taskbar(ops: &Entity<Ops>, cx: &mut App) {
    use rf_win::taskbar_progress::State;
    thread_local! {
        static LAST: std::cell::Cell<(State, usize)> = const { std::cell::Cell::new((State::None, 0)) };
    }
    let state = match ops.read(cx).taskbar() {
        State::Normal(v) => State::Normal((v * 1000.0).round() / 1000.0),
        State::Paused(v) => State::Paused((v * 1000.0).round() / 1000.0),
        State::Error(v) => State::Error((v * 1000.0).round() / 1000.0),
        s => s,
    };
    let windows = crate::workspace::main_windows(cx);
    // (a window opened meanwhile gets the state too)
    if LAST.with(|l| l.get()) == (state, windows.len()) {
        return;
    }
    LAST.with(|l| l.set((state, windows.len())));
    #[cfg(target_os = "linux")]
    rf_win::taskbar_progress::set(0, state);
    #[cfg(not(target_os = "linux"))]
    for w in windows {
        let _ = w.update(cx, |_, window, _| {
            use raw_window_handle::{HasWindowHandle, RawWindowHandle};
            if let Ok(RawWindowHandle::Win32(h)) = HasWindowHandle::window_handle(window).map(|h| h.as_raw()) {
                rf_win::taskbar_progress::set(h.hwnd.get(), state);
            }
        });
    }
}

/// `anchored`: the flyout opens under the button wherever it stands, not under the shared address row (Settings → `dual_pane_own_address`).
pub fn render_button(ops: &Entity<Ops>, anchored: bool, p: &Palette, cx: &App) -> AnyElement {
    let bottom: std::rc::Rc<std::cell::Cell<Option<Pixels>>> = Default::default();
    let seen = bottom.clone();
    let o = ops.read(cx);
    let running = o.running();
    let ring = o.ring_state();
    let (open, unseen) = (o.open, o.unseen_failure);
    let ops = ops.clone();
    let color = if unseen { p.danger } else if running > 0 { p.accent } else { p.text };
    // the ring around the icon: the overall progress, a turning arc before the first report, the failed look in red
    let animate = crate::settings::animations();
    let ring_color = if unseen { p.danger } else { p.accent };
    rf_ui::a11y::toggle_button(div().id("status-center"), t!("Durum Merkezi"), open)
        // no tooltip while the flyout is open: it would sit on top of the flyout
        .when(!open, |d| d.tooltip(|_, cx| rf_ui::tooltip::label(t!("Durum Merkezi"), cx)))
        .relative()
        .size(px(32.))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded(theme::RADIUS_SM)
        .text_color(color)
        .when(open, |d| d.bg(p.pressed))
        .when(!open, |d| d.hover(|s| s.bg(p.hover)))
        .active(|s| s.bg(p.pressed))
        .children(crate::transfer_view::ring_layer(&ring, ring_color, p.text, animate))
        .children(crate::transfer_view::pulse_layer(&ring, p.accent, animate))
        .child(Icon::new(if unseen { L::CircleAlert } else { L::ListChecks }).size(icon::MD))
        .when(running == 0 && matches!(crate::installer::state(), crate::installer::State::Ready(_)), |d| {
            let dot = div().absolute().top(px(5.)).right(px(5.)).size(px(7.)).rounded_full().bg(p.accent);
            // a few seconds of pulse when it becomes ready (an endless one would keep drawing frames)
            let fresh = crate::installer::ready_since().is_some_and(|t| t.elapsed() < std::time::Duration::from_secs(8));
            if fresh {
                let ring = p.accent;
                d.child(dot).child(
                    div()
                        .absolute()
                        .inset_0()
                        .rounded(theme::RADIUS_SM)
                        .border_2()
                        .border_color(ring)
                        .with_animation(
                            "sc-pulse",
                            Animation::new(std::time::Duration::from_millis(1300)).repeat().with_easing(pulsating_between(0.0, 0.9)),
                            |el, t| el.opacity(t),
                        ),
                )
            } else {
                d.child(dot)
            }
        })
        .when(running > 1, |d| {
            d.child(
                div()
                    .absolute()
                    .top(px(2.))
                    .right(px(2.))
                    .min_w(px(14.))
                    .h(px(14.))
                    .px(px(3.))
                    .rounded_full()
                    .bg(p.accent)
                    .text_color(p.accent_text)
                    .text_size(px(9.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(running.to_string()),
            )
        })
        .when(anchored, |d| d.child(canvas(move |b, _, _| seen.set(Some(b.bottom())), |_, _, _, _| ()).absolute().size_full()))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |_, window, cx| {
            let owner = window.window_handle();
            ops.update(cx, |o, cx| {
                o.under = bottom.get();
                o.toggle(owner, cx)
            })
        })
        .into_any_element()
}

/// The Status Center flyout under the title-bar button, with a click-away layer behind it.
pub fn render_flyout(ops: &Entity<Ops>, p: &Palette, top: Pixels, cx: &App) -> Option<AnyElement> {
    let o = ops.read(cx);
    if !o.open || !o.in_window {
        return None;
    }
    let top = o.under.map_or(top, |bottom| bottom + px(4.));
    let any_finished = o.ops.iter().any(|x| x.phase != OpPhase::Running);
    let mut list = v_flex().gap_1();
    // newest first
    for op in o.ops.iter().rev() {
        list = list.child(render_op(ops, op, p, cx));
    }
    let (close_e, clear_e) = (ops.clone(), ops.clone());
    let update = update_row(p);
    let body: AnyElement = if o.ops.is_empty() && update.is_some() {
        div().into_any_element()
    } else if o.ops.is_empty() {
        div()
            .py_6()
            .flex()
            .justify_center()
            .text_sm()
            .text_color(p.text_secondary)
            .child(t!("Devam eden dosya işlemleri yok"))
            .into_any_element()
    } else {
        div().id("sc-list").max_h(px(460.)).overflow_y_scroll().child(list).into_any_element()
    };
    Some(
        div()
            .absolute()
            .inset_0()
            // click-away layer
            .child(
                div()
                    .id("sc-away")
                    .absolute()
                    .inset_0()
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| close_e.update(cx, |o, cx| o.close(cx)))
                    .on_mouse_down(MouseButton::Right, {
                        let e = ops.clone();
                        move |_, _, cx| e.update(cx, |o, cx| o.close(cx))
                    }),
            )
            .child(
                v_flex()
                    .id("sc-flyout")
                    .absolute()
                    .top(top)
                    // (under its button, which stands at the left end of the bar when the layout is right to left, issue 7499)
                    .map(|d| if gpui::layout_rtl() { d.left(px(8.)) } else { d.right(px(8.)) })
                    .w(px(400.))
                    .p_1()
                    .rounded(theme::RADIUS)
                    .bg(p.card_bg)
                    .border_1()
                    .border_color(p.border)
                    .shadow_lg()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        h_flex()
                            .px_3()
                            .pt_2()
                            .pb_2()
                            .items_center()
                            .child(div().flex_1().text_sm().font_weight(FontWeight::SEMIBOLD).child(t!("Durum Merkezi")))
                            .child(
                                rf_ui::a11y::button(div().id("sc-clear"), t!("Tamamlananları temizle")).aria_disabled(!any_finished)
                                    .px_2()
                                    .py_1()
                                    .rounded(theme::RADIUS_SM)
                                    .text_xs()
                                    .border_1()
                                    .border_color(p.border)
                                    .when(!any_finished, |d| d.text_color(p.text_tertiary))
                                    .when(any_finished, |d| {
                                        d.hover(|s| s.bg(p.hover))
                                            .active(|s| s.bg(p.pressed))
                                            .on_click(move |_, _, cx| clear_e.update(cx, |o, cx| o.clear_finished(cx)))
                                    })
                                    .child(t!("Tamamlananları temizle")),
                            ),
                    )
                    .children(update)
                    .child(body),
            )
            .into_any_element(),
    )
}

fn render_op(ops: &Entity<Ops>, op: &OpState, p: &Palette, cx: &App) -> AnyElement {
    let running = op.phase == OpPhase::Running;
    let frac = fraction_of(op.done, op.total, op.bytes.get()).map(|f| if running { f.min(0.99) } else { f });
    let is_paused = op.paused.load(Ordering::Relaxed);
    let (ops_e, op_id) = (ops.clone(), op.id);
    let (status, color, icon) = match &op.phase {
        OpPhase::Running if is_paused => (t!("Duraklatıldı").to_string(), p.text_secondary, L::Pause),
        OpPhase::Running => {
            let elapsed = op.started.elapsed().as_secs_f32();
            // speed and time left from the moving average of the last few seconds
            let pace = op.stats.pace(op.secs(), (op.done, op.total), op.bytes.get());
            let text = match frac {
                None => format!("{} {}", elapsed as u64, t!("sn")),
                Some(frac) => {
                    let mut text = crate::i18n::pct(frac * 100.0);
                    if let Some(v) = pace.speed.filter(|v| *v >= 1.0) {
                        text = format!("{text} · {}", crate::transfer_view::speed_text(v));
                    }
                    match pace.eta_secs {
                        Some(r) => format!("{text} · {}", time_left(r as f32)),
                        None => format!("{text} · {} {}", elapsed as u64, t!("sn")),
                    }
                }
            };
            (text, p.text_secondary, L::LoaderCircle)
        }
        OpPhase::Done => {
            let took = op.ended.map(|end| end.duration_since(op.started).as_millis() as u64);
            let text = done_text(took, op.skipped.len(), op.nothing_done());
            if op.nothing_done() { (text, p.text_secondary, L::SkipForward) } else { (text, p.accent, L::CircleCheck) }
        }
        OpPhase::Cancelled => (t!("İptal edildi").to_string(), p.text_secondary, L::CircleSlash),
        OpPhase::Failed(e) => (format!("{} {}", t!("Hata:"), crate::i18n::td(e)), p.danger, L::CircleAlert),
    };
    let bar = running.then(|| crate::downloads_view::card_bar(op.id, p)).flatten();
    let no_bar = running && bar.is_none();
    let icon_color = match &op.phase {
        OpPhase::Running => p.accent,
        OpPhase::Done if !op.nothing_done() => gpui::rgb(0x30D158).into(),
        _ => color,
    };
    h_flex()
        .id(("op", op.id as usize))
        .group("op")
        .gap_3()
        .px_3()
        .py_2()
        .items_start()
        .rounded(theme::RADIUS_SM)
        .hover(|s| s.bg(p.hover))
        .child(div().pt(px(2.)).child(Icon::new(icon).size(icon::MD).text_color(icon_color)))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap_1()
                // two lines and the whole text under the pointer: one line cut "Moving: a.txt + 1 more → Ne…" before the folder it
                // goes to, and nothing showed the rest (issue 296)
                .child({
                    let has_names = op.names.len() >= 2;
                    let op_id = op.id;
                    let ops = ops.clone();
                    let expanded = ops.read(cx).is_expanded(op_id);
                    div()
                        .id(("op-title", op.id as usize))
                        .when(has_names, {
                            let title = op.title.clone();
                            move |d| rf_ui::a11y::toggle_button(d, title, expanded)
                        })
                        .text_sm()
                        .when(!expanded, |d| d.line_clamp(2).text_ellipsis())
                        .when(has_names, |d| d.cursor_pointer())
                        .on_click(move |_, _, cx| {
                            if has_names {
                                ops.update(cx, |ops, cx| {
                                    ops.toggle_expanded(op_id);
                                    cx.notify();
                                });
                            }
                        })
                        .child(op.title.clone())
                })
                .when(ops.read(cx).is_expanded(op.id), |d| {
                    d.child(render_names(op, p))
                })
                .children(render_route(op, p))
                .when_some(bar, |d, bar| d.child(bar))
                .when(no_bar, |d| {
                    d.child(
                        div()
                            .h(px(3.))
                            .w_full()
                            .rounded_full()
                            .bg(p.pressed)
                            // unknown total (git, network): a short accent segment
                            .child(div().h_full().rounded_full().bg(p.accent).w(relative(frac.map_or(0.15, |f| f.max(0.02))))),
                    )
                })
                .child(
                    h_flex()
                        .gap_2()
                        .text_xs()
                        .text_color(p.text_secondary)
                        // a failure's reason wraps instead of running out of the card: an SFTP cut's "Not copied"
                        // names every item it left on the server, and cut short it hid which ones (#1716)
                        .child(if matches!(op.phase, OpPhase::Failed(_)) {
                            div().flex_1().min_w_0().text_color(color).child(status)
                        } else {
                            div().flex_shrink_0().text_color(color).child(status)
                        })
                        .children(op.current.clone().filter(|_| running).map(|c| {
                            div().flex_1().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().child(c)
                        }))
                        .children(op.action.as_ref().filter(|_| !running || op.live).map(|(label, run)| {
                            let run = run.clone();
                            rf_ui::a11y::button(div().id(("op-act", op.id as usize)), label.clone())
                                .flex_shrink_0()
                                .h(px(24.))
                                .flex()
                                .items_center()
                                .px_2()
                                .rounded(theme::RADIUS_SM)
                                .text_color(p.accent)
                                .cursor_pointer()
                                .hover(|s| s.bg(p.pressed))
                                .tab_index(0)
                                .child(label.clone())
                                .on_click(move |_, _, cx| run(cx))
                        })),
                ),
        )
        .when(running && !op.cloud_transfer, |d| {
            d.child(
                rf_ui::a11y::button(div().id(("op-pause", op.id as usize)), if is_paused { t!("Devam et") } else { t!("Duraklat") })
                    .size(px(24.))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(theme::RADIUS_SM)
                    .text_color(p.text_secondary)
                    .tooltip(move |_, cx| rf_ui::tooltip::label(if is_paused { t!("Devam et") } else { t!("Duraklat") }, cx))
                    .hover(|s| s.bg(p.pressed))
                    .child(Icon::new(if is_paused { L::Play } else { L::Pause }).size(icon::XS))
                    .on_click({
                        let ops_e = ops.clone();
                        move |_, _, cx| ops_e.update(cx, |o, cx| o.toggle_pause(op_id, cx))
                    }),
            )
        })
        .child(
            rf_ui::a11y::button(div().id(("op-x", op.id as usize)), if running { t!("İptal") } else { t!("Kapat") })
                .size(px(24.))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .rounded(theme::RADIUS_SM)
                .text_color(p.text_secondary)
                .tooltip(move |_, cx| {
                    rf_ui::tooltip::label(if running { t!("İptal") } else { t!("Kapat") }, cx)
                })
                .hover(|s| s.bg(p.pressed))
                .child(Icon::new(L::X).size(icon::XS))
                .on_click(move |_, _, cx| {
                    if running {
                        ops_e.update(cx, |o, cx| o.cancel_op(op_id, cx));
                    } else {
                        ops_e.update(cx, |o, cx| {
                            o.ops.retain(|x| x.id != op_id);
                            cx.notify();
                        })
                    }
                }),
        )
        .into_any_element()
}

/// "~45 sn", "~3 dk", "~1 sa 5 dk" (rounded; it is an estimate).
pub(crate) fn fmt_duration(secs: f32) -> String {
    fmt_duration_with(secs, (crate::t!("sn"), crate::t!("dk"), crate::t!("sa")))
}

/// The names a question left out: those answered with Skip.
fn names_skipped(asked: &[rf_win::fastcopy::Conflict], answers: Option<&[rf_win::fastcopy::Resolve]>) -> Vec<String> {
    let skip = |(c, r): (&rf_win::fastcopy::Conflict, &rf_win::fastcopy::Resolve)| (*r == rf_win::fastcopy::Resolve::Skip).then(|| c.src.file_name().unwrap_or_default().to_string_lossy().into_owned());
    asked.iter().zip(answers.unwrap_or_default()).filter_map(skip).collect()
}

/// What a finished job's card says: how long it took, and what was skipped. Skipping everything is not "completed" (issue 8970: the
/// card said so with a green check, as if the file there had been replaced).
pub(crate) fn done_text(took_ms: Option<u64>, skipped: usize, nothing_done: bool) -> String {
    let left = (skipped > 0).then(|| crate::organizer::plural(skipped, t!("1 dosya atlandı"), t!("{n} dosya atlandı")));
    let done = took_ms.map_or_else(|| t!("Tamamlandı").to_string(), completed_in);
    match left {
        Some(left) if nothing_done => left,
        Some(left) => format!("{done} · {left}"),
        None => done,
    }
}

/// "200 ms içinde tamamlandı": a finished job says how long it took (the owner, 2026-12-23), as one text with the time inside it for
/// the same reason as `time_left`.
pub(crate) fn completed_in(ms: u64) -> String {
    crate::t!("{t} içinde tamamlandı").replace("{t}", &took_text_with(ms, (crate::t!("sn"), crate::t!("dk"), crate::t!("sa")), rf_core::format::decimal_mark()))
}

/// The exact time a finished job ran: milliseconds under a second, one decimal under ten seconds, then whole seconds, minutes
/// and hours. Unlike `fmt_duration` it is a measurement, not an estimate, so no "~". Pure: unit labels and the decimal separator
/// are parameters.
fn took_text_with(ms: u64, (sec, min, hour): (&str, &str, &str), dec: char) -> String {
    if ms < 1000 {
        return format!("{ms} ms");
    }
    if ms < 10_000 {
        let tenths = (ms + 50) / 100;
        return format!("{}{dec}{} {sec}", tenths / 10, tenths % 10);
    }
    let s = (ms + 500) / 1000;
    match s {
        0..=59 => format!("{s} {sec}"),
        60..=3599 if s % 60 == 0 => format!("{} {min}", s / 60),
        60..=3599 => format!("{} {min} {} {sec}", s / 60, s % 60),
        _ => {
            let m = (s + 30) / 60;
            if m % 60 == 0 { format!("{} {hour}", m / 60) } else { format!("{} {hour} {} {min}", m / 60, m % 60) }
        }
    }
}

/// "~3 dk kaldı": the time a job still needs. One text with the time inside it, so each language puts its word where it belongs
/// ("Noch ~3 Min"). WHY (issue 314): the word alone, "left" in English, came back from the translations as the left SIDE
/// ("3 min Gauche"), in some thirty languages.
pub(crate) fn time_left(secs: f32) -> String {
    crate::t!("{t} kaldı").replace("{t}", &fmt_duration(secs))
}

/// Unit labels are parameters so the formatting is testable without the global language.
fn fmt_duration_with(secs: f32, (sec, min, hour): (&str, &str, &str)) -> String {
    let s = secs.max(1.0).round() as u64;
    if s < 60 {
        return format!("~{s} {sec}");
    }
    // round to whole minutes first, then roll over (3590 s is "~1 sa", never "~60 dk")
    let total_min = (s + 30) / 60;
    if total_min < 60 {
        format!("~{total_min} {min}")
    } else {
        format!("~{} {hour} {} {min}", total_min / 60, total_min % 60)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_copy_out_of_an_archive_keeps_no_job_for_a_pulled_out_drive() {
        use super::{Path, Transfer, not_kept};
        use rf_win::fastcopy::{Disconnected, Interrupted, Side, Verify};
        let journal = std::env::temp_dir().join(format!("rf-not-kept-{}.jrn", std::process::id()));
        std::fs::write(&journal, "x").unwrap();
        let job = Interrupted { journal: journal.clone(), kind: Transfer::Copy, verify: Verify::Off, sources: Vec::new(), dest: "E:\\".into(), files: 3, done: 1 };
        let gone = Disconnected { side: Side::Source, at: "E:\\".into(), done: 1, left: 2, job: Some(job) };
        let e = not_kept(gone.into(), Path::new("E:\\Backup"));
        let gone = e.downcast_ref::<Disconnected>().expect("still says which drive went away");
        assert!(gone.job.is_none() && gone.left == 2);
        assert_eq!(gone.side, Side::Destination, "what was unpacked on the drive it goes to");
        assert!(!journal.exists(), "the next start must not offer to carry it on");
        assert_eq!(not_kept(anyhow::anyhow!("full"), Path::new("E:\\")).to_string(), "full");
    }

    /// Issue 7499: in Arabic the button is at the left end of the bar.
    #[test]
    fn the_popup_opens_on_the_side_of_its_button() {
        use gpui::px;
        assert_eq!(super::popup_left(px(1000.), false), px(592.));
        assert_eq!(super::popup_left(px(1000.), true), px(8.));
    }

    #[test]
    fn the_preview_lets_go_before_each_try_of_an_item_in_use() {
        use std::cell::Cell;
        let once = std::sync::atomic::AtomicBool::new(false);
        let (lets, asks) = (Cell::new(0), Cell::new(0));
        let shown = Cell::new(true);
        let run = |answer: bool| {
            super::ask_after_letting_go(
                &once,
                || {
                    lets.set(lets.get() + 1);
                    shown.replace(false)
                },
                || {
                    asks.set(asks.get() + 1);
                    answer
                },
            )
        };
        // the pane held it: tried again with no question
        assert!(run(false) && asks.get() == 0);
        // shown again: asked (only one silent try a job), and let go again before the try
        shown.set(true);
        assert!(run(true) && asks.get() == 1 && lets.get() == 3);
        // skipped: nothing more
        assert!(!run(false) && asks.get() == 2 && lets.get() == 4);
    }

    #[test]
    fn a_partial_move_keeps_the_tags_of_the_folder_and_the_skipped_file() {
        let dir = std::env::temp_dir().join(format!("rf-move-tags-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let (src, dst) = (dir.join("src"), dir.join("dst"));
        for folder in [&src, &dst] {
            std::fs::create_dir(folder).unwrap();
            std::fs::write(folder.join("taken"), b"x").unwrap();
        }
        std::fs::write(dst.join("moved"), b"y").unwrap();
        let tagged = [src.clone(), src.join("taken"), src.join("moved")];
        let pairs = [(src.join("moved"), dst.join("moved"))];
        // Moving the folder's tag also moves every tag inside it, including "taken".
        assert_eq!(super::moved_items(&tagged, &pairs), pairs);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Issue 1151: of a folder, the pictures right in it are converted, less those already in the format.
    #[test]
    fn the_pictures_right_in_a_folder_are_found() {
        use rf_convert::PictureFormat as F;
        let root = std::env::temp_dir().join(format!("rf-pictures-in-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (a, b, empty) = (root.join("a"), root.join("b"), root.join("empty"));
        for d in [&a.join("below"), &a.join("folder.png"), &b, &empty] {
            std::fs::create_dir_all(d).unwrap();
        }
        for f in ["2.PNG", "1.jpg", "3.jpeg", "notes.txt", "below/4.png"] {
            std::fs::write(a.join(f), b"x").unwrap();
        }
        std::fs::write(b.join("0.heic"), b"x").unwrap();
        std::fs::write(b.join(".hidden.png"), b"x").unwrap();
        #[cfg(windows)]
        assert!(std::process::Command::new("attrib").arg("+h").arg(b.join(".hidden.png")).status().unwrap().success());
        let found = |dirs: &[&std::path::PathBuf], f| super::pictures_in(&dirs.iter().map(|d| d.to_path_buf()).collect::<Vec<_>>(), f).unwrap();
        assert_eq!(found(&[&a, &b], F::Webp), [a.join("1.jpg"), a.join("2.PNG"), a.join("3.jpeg"), b.join("0.heic")]);
        assert_eq!(found(&[&a], F::Jpeg), [a.join("2.PNG")], "a JPEG is not made a JPEG again");
        assert!(found(&[&empty], F::Png).is_empty());
        assert!(super::pictures_in(&[root.join("gone")], F::Png).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(windows)]
    #[test]
    fn a_drive_and_a_share_are_told_from_what_is_in_them() {
        let root = |p: &str| super::has_root(&[r"C:\a\b.txt".into(), p.into()]);
        assert!(root(r"\\nas\photos") && root(r"\\nas\photos\") && root(r"\\?\UNC\nas\photos") && root(r"D:\"));
        // (the way the list of a server's shares names them)
        assert!(super::has_root(&[std::path::Path::new(r"\\nas").join("photos")]));
        assert!(!root(r"\\nas\photos\2026") && !root(r"D:\photos") && !root("ftp://nas/photos"));
        assert!(root("ftp://192.0.2.1:2221/"));
    }

    /// Issues 5064 and 4376: an empty folder of the temp folder (FileZilla's and WinSCP's drag) goes to Windows' engine; a folder
    /// with something in it, or one outside the temp folder, does not.
    #[test]
    fn empty_temp_folders_of_a_remote_drag_go_to_windows_engine() {
        let temp = std::env::temp_dir().join(format!("rf-stand-in-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&temp);
        let (empty, full) = (temp.join("fz3temp-2"), temp.join("photos"));
        std::fs::create_dir_all(&empty).unwrap();
        std::fs::create_dir_all(&full).unwrap();
        std::fs::write(full.join("a.jpg"), b"x").unwrap();
        assert!(super::copy_hook_stand_ins(&[empty.clone()], &temp));
        assert!(super::copy_hook_stand_ins(&[empty.clone()], std::path::Path::new(&format!("{}\\", temp.display().to_string().to_uppercase()))), "any case, a closing backslash");
        assert!(!super::copy_hook_stand_ins(&[full.clone()], &temp));
        assert!(!super::copy_hook_stand_ins(&[empty.clone(), full.join("a.jpg")], &temp));
        assert!(!super::copy_hook_stand_ins(&[temp.clone()], &temp), "the temp folder itself");
        assert!(!super::copy_hook_stand_ins(&[empty.clone()], &empty.join("deeper")));
        assert!(!super::copy_hook_stand_ins(&[], &temp));
        let _ = std::fs::remove_dir_all(&temp);
    }

    use super::plan_upload;
    use super::{Glance, OpPhase, OpState, Ops, Ordering, Question, fmt_duration_with, glance_of, shown_in};
    use rf_core::transfer::{self as xfer, Stage};
    use rf_win::fastcopy::Resolve;
    use std::time::{Duration, Instant};

    #[test]
    fn a_finished_job_says_how_long_it_took() {
        let t = |ms| super::took_text_with(ms, ("s", "min", "h"), '.');
        assert_eq!(t(0), "0 ms");
        assert_eq!(t(200), "200 ms");
        assert_eq!(t(999), "999 ms");
        assert_eq!(t(1000), "1.0 s");
        assert_eq!(t(4249), "4.2 s");
        assert_eq!(t(9_960), "10.0 s");
        assert_eq!(t(10_000), "10 s");
        assert_eq!(t(42_400), "42 s");
        assert_eq!(t(60_000), "1 min");
        assert_eq!(t(185_000), "3 min 5 s");
        assert_eq!(t(3_600_000), "1 h");
        assert_eq!(t(3_720_000), "1 h 2 min");
        assert_eq!(super::took_text_with(4249, ("sn", "dk", "sa"), ','), "4,2 sn");
    }

    #[test]
    fn a_transfer_says_the_whole_paths_it_works_between() {
        use std::path::Path;
        let dir = Path::new("disk").join("Downloads");
        let to = Path::new("backup").join("2026");
        let text = |p: &Path| Some(p.to_string_lossy().into_owned());
        let one = super::route_of(&[dir.join("file.zip")], &to);
        assert_eq!((one.from, one.to), (text(&dir.join("file.zip")), text(&to)), "one item is named itself");
        let two = super::route_of(&[dir.join("a.txt"), dir.join("b.txt")], &to);
        assert_eq!(two.from, text(&dir), "several items: the folder they are in");
        let apart = super::route_of(&[dir.join("a.txt"), to.join("b.txt")], &dir);
        assert_eq!(apart.from.as_deref(), Some(crate::t!("Birden çok klasör")), "a search's results can come from anywhere");
        assert_eq!(super::route_of(&[], &to).from, None);
        // an FTP address may carry a password, and a phone's folder has no path to read
        let ftp = super::route_of(&[dir.join("a.txt")], Path::new("ftp://me:secret@host/pub"));
        assert_eq!(ftp.to.as_deref(), Some("ftp://me@host/pub"));
        let phone = Path::new("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}").join("a.jpg");
        assert_eq!(super::route_of(&[phone], &to), super::Route { from: None, to: text(&to) });
    }

    #[test]
    fn a_long_path_keeps_its_drive_and_its_last_folder() {
        assert_eq!(super::path_lines("D:\\Backup"), "D:\\\u{200B}Backup", "it may wrap after a folder only");
        let deep = format!("C:\\{}Backup", "a long folder name\\".repeat(12));
        let shown = super::path_lines(&deep).replace('\u{200B}', "");
        assert!(shown.chars().count() <= 100 && shown.starts_with("C:\\") && shown.ends_with("\\Backup"), "{shown}");
    }

    #[test]
    fn the_verifying_label_is_translated_and_a_file_name_is_left_alone() {
        assert_eq!(super::progress_current(rf_win::fastcopy::VERIFYING.to_string()), crate::t!("Doğrulanıyor…"));
        assert_eq!(super::progress_current("photo.jpg".to_string()), "photo.jpg");
    }

    #[test]
    fn an_operation_is_named_by_its_item_and_a_long_name_keeps_both_ends() {
        use std::path::PathBuf;
        assert_eq!(super::named(&[PathBuf::from("C:/x/archive.zip")]), "archive.zip");
        let five: Vec<PathBuf> = (1..=5).map(|i| PathBuf::from(format!("C:/x/photo{i}.jpg"))).collect();
        let said = super::named(&five);
        assert!(said.starts_with("photo1.jpg") && said.contains('4'), "{said}");
        let long = super::short_name("a-very-long-name-that-goes-on-and-on-and-on-for-ever-and-a-day.tar.gz", 44);
        assert_eq!(long.chars().count(), 44);
        assert!(long.starts_with("a-very-long-name") && long.ends_with(".tar.gz") && long.contains('…'), "{long}");
        assert_eq!(super::short_name("kısa.txt", 44), "kısa.txt");
    }

    #[test]
    fn transfer_marks_follow_each_copy_in_the_same_folder() {
        use super::{Arriving, arriving_names_in};
        let dir = std::path::Path::new(r"Z:\sample\incoming");
        let other = dir.join("other");
        let first = Arriving::bringing(dir, &[dir.join("First.txt"), dir.join("Shared.txt")]);
        let mut batch: Vec<_> = (0..32).map(|i| dir.join(format!("file-{i}"))).collect();
        batch.extend([dir.join("SHARED.TXT"), dir.join("second.txt"), dir.join("Été.txt")]);
        let second = Arriving::bringing(dir, &batch);
        let _elsewhere = Arriving::bringing(&other, &[other.join("elsewhere.txt")]);
        let both = arriving_names_in(dir).unwrap();
        assert!(both.contains("FIRST.TXT") && both.contains("shared.txt") && both.contains("Second.txt"));
        assert!(both.contains("ÉTé.TXT") && !both.contains("été.txt"), "only ASCII case is ignored");
        assert!(!both.contains("elsewhere.txt"));
        drop(first);
        let left = arriving_names_in(dir).unwrap();
        assert!(!left.contains("first.txt") && left.contains("shared.txt"));
        drop(second);
        assert!(arriving_names_in(dir).is_none());
        assert!(arriving_names_in(&other).unwrap().contains("elsewhere.txt"));
    }

    #[test]
    fn a_large_copy_shares_its_names_between_redraws_and_releases_them_afterwards() {
        use super::{Arriving, arriving_names_in};
        let dir = std::path::Path::new(r"Z:\sample\large");
        let files: Vec<_> = (0..4096).map(|i| dir.join(format!("part-{i}"))).collect();
        let job = Arriving::bringing(dir, &files);
        let before = arriving_names_in(dir).unwrap();
        let after = arriving_names_in(dir).unwrap();
        assert!(std::sync::Arc::ptr_eq(&before.0[0], &after.0[0]));
        let names = std::sync::Arc::downgrade(&before.0[0]);
        drop(job);
        assert!(arriving_names_in(dir).is_none());
        assert!(after.contains("PART-4095"));
        drop((before, after));
        assert!(names.upgrade().is_none());
    }

    #[test]
    fn an_item_a_running_copy_makes_is_still_arriving_and_older_ones_are_not() {
        let dir = std::env::temp_dir().join(format!("rf-arriving-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let old = dir.join("old.txt");
        std::fs::write(&old, b"x").unwrap();
        std::thread::sleep(Duration::from_millis(1500));
        let job = super::Arriving::bringing(&dir, &[]);
        let new = dir.join("x - Copy");
        std::fs::create_dir(&new).unwrap();
        assert!(super::still_arriving(&new), "made by the running copy");
        assert!(!super::still_arriving(&old), "there before the copy began");
        assert!(!super::still_arriving(&std::env::temp_dir().join("elsewhere")), "not in the destination");
        drop(job);
        assert!(!super::still_arriving(&new), "the copy is over");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn op(id: u64, title: &str, phase: OpPhase, done: u32, total: u32) -> OpState {
        OpState { total, done, phase, ..OpState::new(id, title.into(), Default::default(), Default::default(), Default::default()) }
    }

    /// Issue 8970: "Skip" was shown as a copy that succeeded.
    #[test]
    fn a_skipped_file_is_said_to_be_skipped_and_not_completed() {
        use rf_win::fastcopy::{Conflict, Resolve};
        let c = |n: &str| Conflict { src: std::path::Path::new("from").join(n), dst: std::path::Path::new("to").join(n), src_dir: false, dst_dir: false, src_size: 1, dst_size: 1, src_time: None, dst_time: None };
        let asked = [c("a.txt"), c("b.txt")];
        assert_eq!(super::names_skipped(&asked, Some(&[Resolve::Skip, Resolve::Replace])), ["a.txt"]);
        assert!(super::names_skipped(&asked, None).is_empty(), "cancelled");
        let job = |names: &[&str], skipped: &[&str]| OpState {
            names: names.iter().map(|n| n.to_string()).collect(),
            names_total: names.len(),
            skipped: skipped.iter().map(|n| n.to_string()).collect(),
            ..op(1, "copy", OpPhase::Done, 1, 1)
        };
        assert!(job(&["a.txt"], &["a.txt"]).nothing_done());
        assert!(!job(&["a.txt", "b.txt"], &["a.txt"]).nothing_done(), "the other one was copied");
        assert!(!job(&["Folder"], &["a.txt"]).nothing_done(), "a file inside the folder");
        assert!(!job(&["a.txt"], &[]).nothing_done());
        let (none, all, some) = (super::done_text(Some(200), 0, false), super::done_text(Some(200), 1, true), super::done_text(Some(200), 1, false));
        assert_eq!(none, super::completed_in(200));
        assert!(!all.contains(&none) && some.starts_with(&none) && some.ends_with(&all), "{all} / {some}");
    }

    #[test]
    fn a_window_without_a_status_button_sees_the_running_operation_and_the_failure() {
        assert_eq!(glance_of(&[]), Glance::default());
        let ops = [
            op(1, "old", OpPhase::Failed("access denied".into()), 3, 3),
            op(2, "copy", OpPhase::Done, 5, 5),
            op(3, "move", OpPhase::Running, 1, 4),
            op(4, "later", OpPhase::Running, 0, 0),
        ];
        let g = glance_of(&ops);
        assert_eq!(g.running, Some(("later".into(), None)), "the newest running one; no percentage before the first report");
        assert_eq!(g.failed, Some((1, "access denied".into())));
        let g = glance_of(&ops[..3]);
        assert_eq!(g.running, Some(("move".into(), Some(25))));
        // a running operation still flushing data must not claim 100% (issue 1408)
        let flushing = [op(10, "copy", OpPhase::Running, 4, 4)];
        assert_eq!(glance_of(&flushing).running, Some(("copy".into(), Some(99))));
        // a download is one item until it ends: its bytes say how far it is
        assert_eq!(super::percent_of(0, 1, (170, 309)), Some(55));
        assert_eq!(super::percent_of(1, 4, (0, 0)), Some(25), "no bytes counted: by the items");
        assert_eq!(super::percent_of(0, 0, (0, 0)), None);
        assert_eq!(super::fraction_of(0, 1, (170, 340)), Some(0.5));
        assert_eq!(super::fraction_of(1, 4, (0, 0)), Some(0.25));
        // the newest failure wins, and a finished operation is not "running"
        let ops = [op(1, "a", OpPhase::Failed("x".into()), 0, 1), op(2, "b", OpPhase::Failed("y".into()), 0, 1), op(3, "c", OpPhase::Cancelled, 0, 1)];
        assert_eq!(glance_of(&ops), Glance { running: None, failed: Some((2, "y".into())) });
        // done past total stays at 99 while still running (issue 1408)
        assert_eq!(glance_of(&[op(1, "z", OpPhase::Running, 9, 4)]).running, Some(("z".into(), Some(99))));
    }

    #[test]
    fn durations() {
        let u = ("sn", "dk", "sa");
        assert_eq!(fmt_duration_with(0.2, u), "~1 sn");
        assert_eq!(fmt_duration_with(45.0, u), "~45 sn");
        assert_eq!(fmt_duration_with(150.0, u), "~3 dk");
        assert_eq!(fmt_duration_with(3580.0, u), "~1 sa 0 dk");
        assert_eq!(fmt_duration_with(3900.0, u), "~1 sa 5 dk");
    }

    fn ago(ms: u64) -> Instant {
        Instant::now().checked_sub(Duration::from_millis(ms)).expect("the clock is far enough from its start")
    }

    #[test]
    fn a_run_that_was_over_before_anyone_could_see_it_leaves_no_ring_and_no_pulse_at_the_end() {
        let mut o = Ops::blank();
        o.began();
        assert!(o.ring_state().pulse.is_some(), "a start pulses at once");
        o.ops.push(op(1, "a", OpPhase::Done, 1, 1));
        o.ended_one();
        assert_eq!(o.all_done, None);
        assert_eq!(o.ring_state().since_end_ms, None);
        assert_eq!(o.busy_since, None, "the run is over");
    }

    #[test]
    fn a_long_run_closes_its_ring_and_pulses_once_more_when_the_last_operation_ends() {
        let mut o = Ops::blank();
        o.began();
        let first = o.pulse_count;
        o.busy_since = Some(ago(3000));
        o.ops.push(op(1, "a", OpPhase::Running, 1, 2));
        o.began();
        assert_eq!(o.busy_since.map(|t| t.elapsed() >= Duration::from_millis(2900)), Some(true), "a second operation does not restart the run");
        assert!(o.pulse_count > first, "each start pulses");
        // one of the two ends: the other still runs
        o.ops.push(op(2, "b", OpPhase::Running, 0, 0));
        o.ops[0].phase = OpPhase::Done;
        o.ended_one();
        assert_eq!(o.all_done, None);
        assert!(o.ring_state().running);
        // the last one ends
        o.ops[1].phase = OpPhase::Done;
        let before = o.pulse_count;
        o.ended_one();
        assert!(o.all_done.is_some() && o.pulse_count == before + 1 && o.done_epoch == o.pulse_count);
        let r = o.ring_state();
        assert!(!r.running && r.since_end_ms.is_some() && r.end_epoch == o.done_epoch);
        // a new run takes the fade away
        o.began();
        assert_eq!(o.all_done, None);
    }

    #[test]
    fn the_ring_has_no_amount_until_a_total_is_known() {
        let mut o = Ops::blank();
        assert_eq!(o.ring_state().fraction, None);
        o.ops.push(op(1, "git", OpPhase::Running, 0, 0));
        let r = o.ring_state();
        assert!(r.running && r.fraction.is_none(), "an unknown total turns the short arc");
        o.ops.push(op(2, "copy", OpPhase::Running, 1, 4));
        // the overall progress is the mean of the running ones (the unknown counts as nothing done)
        assert_eq!(o.ring_state().fraction, Some(0.125));
    }

    #[test]
    fn the_strip_and_cards_see_what_runs_what_just_ended_and_failures_nobody_looked_at() {
        let mut o = Ops::blank();
        let mut old = op(1, "old", OpPhase::Done, 1, 1);
        old.ended = Some(ago(11_000));
        let mut recent = op(2, "recent", OpPhase::Done, 1, 1);
        recent.ended = Some(ago(500));
        let failed = op(3, "failed", OpPhase::Failed("x".into()), 0, 1);
        let mut seen = op(4, "seen", OpPhase::Failed("y".into()), 0, 1);
        seen.dismissed = true;
        let running = op(5, "running", OpPhase::Running, 1, 3);
        o.ops = vec![old, recent, failed, seen, running];
        let ids: Vec<u64> = o.views(|_| true).iter().map(|v| v.id).collect();
        assert_eq!(ids, [2, 3, 5]);
        // the real thing the button calls
        o.dismissed(3);
        assert_eq!(o.views(|_| true).iter().map(|v| v.id).collect::<Vec<_>>(), [2, 5]);
    }

    #[test]
    fn a_paste_shows_in_its_own_window_until_that_closes() {
        // issue 1814: windows 1 and 2 are open, a paste began in 1
        let open = [1, 2];
        assert!(shown_in(Some(1), 1, &open));
        assert!(!shown_in(Some(1), 2, &open));
        // not a paste (a delete, an extraction): every window shows it
        assert!(shown_in(None, 1, &open));
        assert!(shown_in(None, 2, &open));
        // window 1 closed mid-copy: the window that is left shows the paste
        assert!(shown_in(Some(1), 2, &[2]));
    }

    type Replies = std::sync::mpsc::Receiver<Option<Vec<Resolve>>>;

    /// An operation waiting on a question about `count` names, and where its answer will arrive.
    fn asking(id: u64, count: usize) -> (OpState, Replies) {
        let (tx, rx) = std::sync::mpsc::channel();
        let mut o = op(id, "asking", OpPhase::Running, 0, 1);
        o.question = Some(Question { count, list: Vec::new(), reply: std::rc::Rc::new(std::cell::RefCell::new(Some(tx))) });
        (o, rx)
    }

    #[test]
    fn an_answer_goes_to_the_operation_that_asked_and_the_first_answer_wins() {
        let mut o = Ops::blank();
        let ((a, rx_a), (b, rx_b)) = (asking(1, 2), asking(2, 3));
        o.ops = vec![a, b];
        // the second operation is answered: only its channel hears, with one answer per name
        assert!(o.answered(2, Resolve::Replace).is_some());
        assert_eq!(rx_b.try_recv().unwrap(), Some(vec![Resolve::Replace; 3]));
        assert!(rx_a.try_recv().is_err(), "the first operation's question is still open");
        assert!(o.ops[0].question.is_some() && o.ops[1].question.is_none());
        // a second answer for it finds nothing to answer
        assert!(o.answered(2, Resolve::Skip).is_none());
        assert!(rx_b.try_recv().is_err());
        // the dialog answered the first one before the strip: the strip's answer is not sent
        let taken = o.ops[0].question.as_ref().unwrap().reply.borrow_mut().take();
        taken.unwrap().send(Some(vec![Resolve::KeepBoth; 2])).unwrap();
        assert!(o.answered(1, Resolve::Skip).is_none());
        assert_eq!(rx_a.try_recv().unwrap(), Some(vec![Resolve::KeepBoth; 2]));
        assert!(rx_a.try_recv().is_err());
        // an operation that is not there
        assert!(o.answered(99, Resolve::Skip).is_none());
    }

    #[test]
    fn the_oldest_question_nobody_answered_is_the_next_one_in_the_dialog() {
        let mut o = Ops::blank();
        assert!(o.waiting_question().is_none());
        let ((a, _rx_a), (b, _rx_b), (c, _rx_c)) = (asking(1, 1), asking(2, 2), asking(3, 3));
        o.ops = vec![op(9, "plain", OpPhase::Running, 1, 4), a, b, c];
        assert_eq!(o.waiting_question().unwrap().0.count, 1);
        // answered in the dialog (it takes the reply), then one on its strip
        o.ops[1].question.as_ref().unwrap().reply.borrow_mut().take();
        assert_eq!(o.waiting_question().unwrap().0.count, 2);
        assert!(o.answered(2, Resolve::Skip).is_some());
        assert_eq!(o.waiting_question().unwrap().0.count, 3);
        assert!(o.cancelled(3).is_some());
        assert!(o.waiting_question().is_none());
    }

    #[test]
    fn cancelling_stops_that_operation_and_answers_its_question_cancel() {
        let mut o = Ops::blank();
        let ((a, rx_a), (b, rx_b)) = (asking(1, 2), asking(2, 2));
        o.ops = vec![a, b, op(3, "plain", OpPhase::Running, 1, 4)];
        assert!(o.cancelled(1).is_some());
        assert!(o.ops[0].cancel.load(Ordering::Relaxed));
        assert_eq!(rx_a.try_recv().unwrap(), None, "a cancelled copy is told to stop");
        // the others were not touched
        assert!(!o.ops[1].cancel.load(Ordering::Relaxed) && o.ops[1].question.is_some());
        assert!(rx_b.try_recv().is_err());
        // one without a question is only flagged
        assert!(o.cancelled(3).is_none());
        assert!(o.ops[2].cancel.load(Ordering::Relaxed));
        assert!(o.cancelled(99).is_none());
    }

    #[test]
    fn cancel_breaks_the_archive_pause_hold() {
        use super::wait_while_paused;
        use std::sync::Arc;
        use std::sync::atomic::AtomicBool;
        let paused = Arc::new(AtomicBool::new(true));
        let cancel = Arc::new(AtomicBool::new(false));
        let (p, c) = (paused.clone(), cancel.clone());
        let held = std::thread::spawn(move || wait_while_paused(&p, &c));
        std::thread::sleep(Duration::from_millis(120));
        assert!(!held.is_finished());
        cancel.store(true, Ordering::Relaxed);
        held.join().unwrap();
    }

    #[test]
    fn pausing_flips_the_operation_and_hides_its_pace() {
        let mut o = Ops::blank();
        let mut running = op(1, "copy", OpPhase::Running, 0, 1000);
        let mut t = 0.0;
        while t < 4.0 {
            t += 0.1;
            running.stats.update(t, (0, 1000), ((t * 1_000_000.0) as u64, 8_000_000));
        }
        o.ops = vec![running, op(2, "other", OpPhase::Running, 0, 10)];
        assert!(!o.ops[0].paused.load(Ordering::Relaxed));
        o.pause_toggled(1);
        assert!(o.ops[0].paused.load(Ordering::Relaxed));
        assert!(!o.ops[1].paused.load(Ordering::Relaxed), "only the one asked about");
        let pace = o.ops[0].stats.pace(t, (0, 1000), ((t * 1_000_000.0) as u64, 8_000_000));
        assert_eq!(pace.speed, None, "no speed while it waits");
        o.pause_toggled(1);
        assert!(!o.ops[0].paused.load(Ordering::Relaxed));
        o.pause_toggled(99);
    }

    #[test]
    fn a_failure_stays_unseen_until_the_last_one_is_sent_away() {
        let mut o = Ops::blank();
        o.ops = vec![op(1, "a", OpPhase::Failed("x".into()), 0, 1), op(2, "b", OpPhase::Failed("y".into()), 0, 1)];
        o.unseen_failure = true;
        o.dismissed(1);
        assert!(o.ops[0].dismissed && !o.ops[1].dismissed);
        assert!(o.unseen_failure, "another failure is still waiting");
        o.dismissed(2);
        assert!(!o.unseen_failure);
        o.collapsed_toggled(1);
        assert!(o.ops[0].collapsed && !o.ops[1].collapsed);
        o.collapsed_toggled(1);
        assert!(!o.ops[0].collapsed);
    }

    #[test]
    fn the_wake_up_runs_once_per_run_and_only_for_work_that_is_not_waiting() {
        let mut o = Ops::blank();
        assert!(!o.wants_tick(), "nothing runs");
        assert!(o.began(), "the first operation starts the wake-up");
        assert!(!o.began(), "a second one does not start another");
        o.ops = vec![op(1, "a", OpPhase::Running, 0, 1)];
        assert!(o.wants_tick());
        o.ops[0].paused.store(true, Ordering::Relaxed);
        assert!(!o.wants_tick(), "a paused operation changes nothing by the clock");
        o.ops[0].paused.store(false, Ordering::Relaxed);
        o.ops[0].phase = OpPhase::Done;
        assert!(!o.wants_tick());
    }

    #[test]
    fn the_pc_is_kept_awake_only_for_work_that_waits_for_nobody() {
        let mut o = Ops::blank();
        assert!(!o.works(), "nothing runs");
        o.ops = vec![op(1, "a", OpPhase::Running, 0, 1), op(2, "b", OpPhase::Done, 1, 1)];
        assert!(o.works());
        o.ops[0].paused.store(true, Ordering::Relaxed);
        assert!(!o.works(), "paused");
        o.ops[0].paused.store(false, Ordering::Relaxed);
        o.ops[0].asking.store(true, Ordering::Relaxed);
        assert!(!o.works(), "a question is open");
        o.ops[1].phase = OpPhase::Running;
        assert!(o.works(), "the other one goes on");
        o.ops[0].asking.store(false, Ordering::Relaxed);
        o.ops[0].phase = OpPhase::Failed("x".into());
        o.ops[1].phase = OpPhase::Cancelled;
        assert!(!o.works());
    }

    #[test]
    fn a_card_waits_for_the_operation_to_have_run_a_moment_and_a_question_does_not() {
        let mut slow = op(1, "slow", OpPhase::Running, 1, 4);
        slow.started = ago(2000);
        assert_eq!(slow.view().stage, Stage::Running);
        let fresh = op(2, "fresh", OpPhase::Running, 1, 4);
        assert_eq!(fresh.view().stage, Stage::Hidden);
        // a question
        let (tx, _rx) = std::sync::mpsc::channel();
        let mut asking = op(3, "asking", OpPhase::Running, 0, 1);
        asking.question = Some(Question { count: 3, list: Vec::new(), reply: std::rc::Rc::new(std::cell::RefCell::new(Some(tx))) });
        let v = asking.view();
        assert_eq!((v.stage, v.question), (Stage::Asking, Some(3)));
        assert!(v.brief.asking);
        // answered elsewhere (the dialog took the reply): the question is gone
        if let Some(q) = &asking.question {
            q.reply.borrow_mut().take();
        }
        let v = asking.view();
        assert_eq!(v.question, None);
        assert!(!v.brief.asking);
    }

    #[test]
    fn a_finished_operations_card_lives_by_how_long_ago_it_ended() {
        let mut done = op(1, "done", OpPhase::Done, 1, 1);
        done.started = ago(10_000);
        done.ended = Some(ago(1000));
        assert_eq!(done.view().stage, Stage::Result(xfer::Outcome::Done));
        done.ended = Some(ago(5000));
        assert_eq!(done.view().stage, Stage::Hidden);
        // a failure stays however long ago it was, until it is sent away
        let mut bad = op(2, "bad", OpPhase::Failed("disk full".into()), 0, 1);
        bad.started = ago(3_600_000);
        bad.ended = Some(ago(3_000_000));
        assert_eq!(bad.view().stage, Stage::Result(xfer::Outcome::Failed));
        bad.dismissed = true;
        assert_eq!(bad.view().stage, Stage::Hidden);
    }

    #[test]
    fn an_upload_reports_the_current_name_and_only_finished_items() {
        use super::{AtomicBool, Tracker, upload_planned};
        let (tx, rx) = std::sync::mpsc::channel();
        let tracker = Tracker::new(Box::new(move |total, done, name| {
            tx.send((total, done, name.unwrap())).unwrap();
        }), AtomicBool::new(false).into());
        let plan = vec![("a".into(), "a (2)".into()), ("b".into(), "b".into()), ("c".into(), "c".into())];
        let result = upload_planned(plan, super::Transfer::Copy, &tracker, |_, name| {
            let (total, done, current) = rx.try_recv().unwrap();
            assert_eq!(current, name);
            assert_eq!((total, done), (3, if name == "a (2)" { 0 } else { 1 }));
            if name == "b" {
                return Err(std::io::ErrorKind::PermissionDenied.into());
            }
            Ok(())
        });
        assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::PermissionDenied);
        assert!(rx.try_recv().is_err(), "no progress past the failed file");
    }

    #[test]
    fn a_cancelled_upload_stops_and_leaves_a_move_nothing_to_delete() {
        use super::{AtomicBool, Tracker, upload_planned};
        let tracker = || Tracker::new(Box::new(|_, _, _| {}), AtomicBool::new(false).into());
        let plan = || vec![("a".into(), "a".into()), ("b".into(), "b".into())];
        for cancel_at in ["a", "b"] {
            let (t, mut up) = (tracker(), Vec::new());
            let sent = upload_planned(plan(), super::Transfer::Copy, &t, |_, name| {
                up.push(name.to_string());
                t.cancel.store(name == cancel_at, Ordering::Relaxed);
                Ok(())
            });
            assert_eq!(sent.unwrap(), None);
            assert_eq!(up.last().map(String::as_str), Some(cancel_at), "nothing after it is sent");
        }
        assert_eq!(upload_planned(plan(), super::Transfer::Copy, &tracker(), |_, _| Ok(())).unwrap().unwrap().len(), 2);
    }

    #[test]
    fn pausing_an_upload_holds_the_next_item_and_the_move_after_the_last() {
        use super::{AtomicBool, Tracker, upload_planned};
        use std::sync::{Arc, mpsc};
        let t = Arc::new(Tracker::new(Box::new(|_, _, _| {}), AtomicBool::new(false).into()));
        let worker = t.clone();
        let (tx, rx) = mpsc::channel();
        let work = std::thread::spawn(move || {
            let plan = vec![("a".into(), "a".into()), ("b".into(), "b".into())];
            let sent = upload_planned(plan, super::Transfer::Copy, &worker, |_, name| {
                worker.paused.store(true, Ordering::Relaxed);
                tx.send(name.to_owned()).unwrap();
                Ok(())
            }).unwrap();
            tx.send("finished".to_owned()).unwrap();
            sent
        });
        let wait = Duration::from_secs(5);
        for name in ["a", "b"] {
            assert_eq!(rx.recv_timeout(wait).unwrap(), name);
            assert_eq!(rx.recv_timeout(Duration::from_millis(120)), Err(mpsc::RecvTimeoutError::Timeout));
            if name == "a" {
                t.paused.store(false, Ordering::Relaxed);
            } else {
                t.cancel.store(true, Ordering::Relaxed);
            }
        }
        assert_eq!(rx.recv_timeout(wait).unwrap(), "finished");
        assert_eq!(work.join().unwrap(), None, "cancel while paused leaves both originals here");
    }

    #[test]
    fn a_move_to_a_server_keeps_the_originals_if_an_earlier_upload_changed() {
        use super::{AtomicBool, Tracker, Transfer, upload_planned};
        let dir = std::env::temp_dir().join(format!("rf-upload-change-{}", std::process::id()));
        let folder = dir.join("folder");
        let first = folder.join("first");
        let last = dir.join("last");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(&first, "original").unwrap();
        std::fs::write(&last, "last").unwrap();
        let t = Tracker::new(Box::new(|_, _, _| {}), AtomicBool::new(false).into());
        let plan = || vec![(folder.clone(), "folder".into()), (last.clone(), "last".into())];
        let sent = upload_planned(plan(), Transfer::Move, &t, |_, name| {
            if name == "last" {
                std::fs::write(&first, "edited locally")?;
            }
            Ok(())
        });
        assert!(sent.unwrap_err().to_string().contains("folder"));
        let sent = upload_planned(plan(), Transfer::Move, &t, |_, _| Ok(())).unwrap();
        assert_eq!(sent, Some(vec![folder.clone(), last.clone()]));
        let sent = upload_planned(plan(), Transfer::Move, &t, |_, name| {
            t.cancel.store(name == "last", Ordering::Relaxed);
            Ok(())
        }).unwrap();
        assert_eq!(sent, None);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_move_to_a_server_is_not_done_if_removing_the_originals_was_declined() {
        use super::{Transfer, finish_upload};
        let sent = vec![std::path::PathBuf::from("a")];
        for recycled in [false, true] {
            let done = finish_upload(Transfer::Move, Some(sent.clone()), |paths| {
                assert_eq!(paths, sent);
                Ok(recycled)
            }).unwrap();
            assert_eq!(done, recycled);
        }
        assert!(finish_upload(Transfer::Move, Some(Vec::new()), |_| panic!("everything was skipped")).unwrap());
        assert!(finish_upload(Transfer::Copy, Some(sent), |_| panic!("a copy keeps the originals")).unwrap());
        assert!(!finish_upload(Transfer::Move, None, |_| panic!("the upload was cancelled")).unwrap());
    }

    #[test]
    fn an_upload_keeps_same_named_files_from_different_folders() {
        use rf_core::{Entry, EntryKind};
        let sources = ["one/report.txt", "two/report.txt", "three/report (2).txt", "four/REPORT.TXT"].map(std::path::PathBuf::from);
        let names = |url: &str, there: &[Entry]| {
            let key = |n: &str| rf_win::remote::name_key(url, n);
            let plan = plan_upload(&sources, std::path::Path::new(url), there, &key, &|list| {
                Some(vec![Resolve::Replace; list.len()])
            }).unwrap();
            sources.each_ref().map(|s| plan.iter().find(|(p, _)| p == s).unwrap().1.clone())
        };
        assert_eq!(names("sftp://h/", &[]), ["report.txt", "report (3).txt", "report (2).txt", "REPORT.TXT"]);
        assert_eq!(names("ftp://h/", &[]), ["report.txt", "report (3).txt", "report (2).txt", "REPORT (4).TXT"]);
        let there = ["report.txt", "report (3).txt"].map(|n| Entry::new(n, EntryKind::File, 1, 0, 0, 0));
        assert_eq!(names("ftp://h/", &there), ["report.txt", "report (4).txt", "report (2).txt", "REPORT (5).TXT"]);
    }

    /// Issue 5076's names: `d.` was asked about with the size of the `d` beside it, and a folder `v.` as the file `v`.
    #[cfg(windows)]
    #[test]
    fn an_upload_asks_about_the_item_with_a_dot_at_its_end_and_not_the_one_beside_it() {
        use rf_core::{Entry, EntryKind};
        let dir = std::env::temp_dir().join(format!("rf-plan-upload-dot-{}", std::process::id()));
        let whole = std::path::PathBuf::from(format!(r"\\?\{}", dir.display()));
        let _ = std::fs::remove_dir_all(&whole);
        std::fs::create_dir_all(whole.join("v.")).unwrap();
        for (name, text) in [("v", "beside"), ("d", "beside"), ("d.", "picked one")] {
            std::fs::write(whole.join(name), text).unwrap();
        }
        let there = ["d.", "v."].map(|n| Entry::new(n, EntryKind::File, 9, 0, 0, 0));
        let asked = std::cell::RefCell::new(Vec::new());
        let ask = |list: &[rf_win::fastcopy::Conflict]| {
            asked.borrow_mut().extend(list.iter().map(|c| (c.src_size, c.src_dir)));
            None
        };
        let same = |n: &str| n.to_string();
        assert!(plan_upload(&[dir.join("d."), dir.join("v.")], std::path::Path::new("sftp://me@h/srv"), &there, &same, &ask).is_none());
        let _ = std::fs::remove_dir_all(&whole);
        assert_eq!(*asked.borrow(), [(10, false), (0, true)]);
    }

    /// An upload onto a server asks about the names already there, as a copy on this PC does (#1716: it wrote over them).
    #[test]
    fn an_upload_asks_about_names_already_on_the_server() {
        use rf_core::{Entry, EntryKind};
        let dir = std::env::temp_dir().join(format!("rf-plan-upload-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("docs")).unwrap();
        for f in ["a.txt", "new.txt", "b.txt", "c.txt", "d.txt"] {
            std::fs::write(dir.join(f), b"here").unwrap();
        }
        let src = |n: &str| dir.join(n);
        let dest = std::path::Path::new("sftp://me@h/srv");
        let there = vec![
            Entry::new("a.txt", EntryKind::File, 9, 1_600_000_000_000, 0, 0),
            Entry::new("a (2).txt", EntryKind::File, 1, 0, 0, 0),
            Entry::new("b.txt", EntryKind::File, 9, 0, 0, 0),
            Entry::new("c.txt", EntryKind::Dir, 0, 0, 0, 0),
            Entry::new("d.txt", EntryKind::File, 9, 0, 0, 0),
            Entry::new("docs", EntryKind::Dir, 0, 0, 0, 0),
            Entry::new("NEW.TXT", EntryKind::File, 9, 0, 0, 0),
        ];
        let exact = |n: &str| n.to_string();
        let sources: Vec<_> = ["a.txt", "new.txt", "b.txt", "c.txt", "d.txt", "docs"].iter().map(|n| src(n)).collect();
        let asked = std::cell::RefCell::new(Vec::new());
        let ask = |list: &[rf_win::fastcopy::Conflict]| {
            asked.borrow_mut().extend(list.iter().map(|c| (c.dst.file_name().unwrap().to_string_lossy().into_owned(), c.src_dir, c.dst_dir, c.dst_size)));
            // a.txt kept beside, b.txt skipped, c.txt (a folder there) "replaced", d.txt under a taken name of the user's (numbered from it, as
            // on this PC), docs written into
            Some(vec![Resolve::KeepBoth, Resolve::Skip, Resolve::Replace, Resolve::As("a (2).txt".into()), Resolve::Replace])
        };
        let plan = plan_upload(&sources, dest, &there, &exact, &ask).expect("not cancelled");
        assert_eq!(
            *asked.borrow(),
            [
                ("a.txt".to_string(), false, false, 9),
                ("b.txt".to_string(), false, false, 9),
                ("c.txt".to_string(), false, true, 0),
                ("d.txt".to_string(), false, false, 9),
                ("docs".to_string(), true, true, 0),
            ],
            "only the names already there are asked about; NEW.TXT is another name on SFTP"
        );
        let got: Vec<(String, String)> =
            plan.iter().map(|(s, n)| (s.file_name().unwrap().to_string_lossy().into_owned(), n.clone())).collect();
        let want = [("new.txt", "new.txt"), ("a.txt", "a (3).txt"), ("c.txt", "c (2).txt"), ("d.txt", "a (2) (2).txt"), ("docs", "docs")];
        assert_eq!(got, want.map(|(a, b)| (a.to_string(), b.to_string())), "skipped b.txt is not sent; a file cannot replace a folder");
        // a cancelled question sends nothing
        assert!(plan_upload(&sources, dest, &there, &exact, &|_| None).is_none());
        // on FTP the case does not tell names apart: new.txt is asked about too
        let any_case = |n: &str| n.to_lowercase();
        let n = std::cell::Cell::new(0);
        let count = |list: &[rf_win::fastcopy::Conflict]| {
            n.set(list.len());
            Some(vec![Resolve::Skip; list.len()])
        };
        assert!(plan_upload(&sources, dest, &there, &any_case, &count).unwrap().is_empty());
        assert_eq!(n.get(), 6);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

// ---------- Acrylic popup (Windows 11 flyout material) ----------

const FLYOUT_W: f32 = 400.;

struct ScPopup(Option<AnyWindowHandle>);
impl Global for ScPopup {}

/// Keeps the popup window in step with `Ops::open` (call from an observer of the ops entity).
pub fn sync_popup(ops: &Entity<Ops>, cx: &mut App) {
    let (open, owner, in_window) = {
        let o = ops.read(cx);
        (o.open, o.owner, o.in_window)
    };
    let cur = cx.try_global::<ScPopup>().and_then(|g| g.0);
    match (open, cur) {
        (true, None) if !in_window => {
            let Some(owner) = owner else { return };
            // the app window keeps its active look (Mica, caption) while the flyout has focus
            gpui_platform_windows::KEEP_ACTIVE_LOOK.store(true, std::sync::atomic::Ordering::Relaxed);
            let opened = if crate::fluent_menu::in_window_menus() { None } else { open_popup(ops, owner, cx) };
            match opened {
                Some(h) => cx.set_global(ScPopup(Some(h))),
                None => ops.update(cx, |o, cx| {
                    gpui_platform_windows::KEEP_ACTIVE_LOOK.store(false, std::sync::atomic::Ordering::Relaxed);
                    o.in_window = true;
                    cx.notify();
                }),
            }
        }
        (false, Some(h)) => {
            match owner {
                Some(owner) => crate::fluent_menu::end_active_look(owner, cx),
                None => gpui_platform_windows::KEEP_ACTIVE_LOOK.store(false, std::sync::atomic::Ordering::Relaxed),
            }
            cx.set_global(ScPopup(None));
            let _ = h.update(cx, |_, w, _| w.remove_window());
        }
        (false, None) if in_window => ops.update(cx, |o, _| o.in_window = false),
        _ => {}
    }
}

/// Where the popup starts in a window of `width`, so that it is under its button: 8 px in from the window's right edge, or from its left
/// one when the layout is right to left. (Issue 7499: only [`render_flyout`] had this, and the popup opened at the far side.)
fn popup_left(width: Pixels, rtl: bool) -> Pixels {
    if rtl { px(8.) } else { width - px(8. + FLYOUT_W) }
}

fn open_popup(ops: &Entity<Ops>, owner: AnyWindowHandle, cx: &mut App) -> Option<AnyWindowHandle> {
    let explorer_style = cx.global::<crate::settings::Settings>().windows_file_explorer_theme;
    let (origin, width, dark, display, surface) = owner
        .update(cx, |_, w, cx| {
            let p = Palette::for_window(w);
            (w.bounds().origin, w.viewport_size().width, p.dark, theme::popup_display(w, cx), theme::popup(cx, p.liquid, explorer_style))
        })
        .ok()?;
    let top = ops.read(cx).under.map_or(theme::titlebar_h() + px(theme::address_row_h(false) - 4.), |bottom| bottom + px(4.));
    let x = origin.x + popup_left(width, gpui::layout_rtl());
    let bounds = Bounds::new(point(x, origin.y + top), size(px(FLYOUT_W), px(120.)));
    let opts = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        display_id: display,
        titlebar: None,
        focus: true,
        show: true,
        kind: WindowKind::PopUp,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        window_background: surface.background(true),
        ..Default::default()
    };
    let ops = ops.clone();
    let r = cx.open_window_sync(opts, move |w, cx| {
        let hwnd = theme::style_popup(w, cx, dark, false);
        crate::glass::keep_out_of_capture(hwnd);
        cx.new(|cx| ScView::new(ops, surface, dark, w, cx))
    });
    match r {
        Ok(h) => Some(h.into()),
        Err(e) => {
            log::warn!("status center popup: {e:#}");
            None
        }
    }
}

/// The Status Center in its own Acrylic window; sizes itself to its content.
struct ScView {
    ops: Entity<Ops>,
    surface: Popup,
    focus: FocusHandle,
    /// The glass behind it on HyperGlass (`None`: Acrylic, or the plain card).
    glass: Option<crate::glass_watch::PopupGlass>,
    _glass_watch: Option<Task<()>>,
    _subs: Vec<Subscription>,
}

impl ScView {
    fn new(ops: Entity<Ops>, surface: Popup, dark: bool, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let subs = vec![
            cx.observe(&ops, |_, _, cx| cx.notify()),
            // clicking anywhere else closes it, like a Windows 11 flyout (not while a screenshot is being taken: see
            // `fluent_menu::observe_lost`)
            crate::fluent_menu::observe_lost(window, cx, |this: &mut Self, _, cx| {
                let ops = this.ops.clone();
                cx.defer(move |cx| {
                    ops.update(cx, |o, cx| {
                        if o.open {
                            o.open = false;
                            o.auto_closed = Some(Instant::now());
                            cx.notify();
                        }
                    })
                });
            }),
        ];
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let glass = surface.glass().then(|| crate::glass_watch::PopupGlass::start_panel(crate::look::window::hwnd_of(window), dark));
        let glass_watch = glass.is_some().then(|| crate::glass_watch::watch(cx, |this: &mut Self| this.glass.as_mut()));
        Self { ops, surface, focus, glass, _glass_watch: glass_watch, _subs: subs }
    }
}

impl Render for ScView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::for_window(window);
        let ops = self.ops.clone();
        let panel = panel(&ops, &p, cx);
        let vh = window.viewport_size().height;
        self.surface.panel(v_flex(), p.border)
            .size_full()
            .children(rf_ui::wheel_pan::in_window(window, cx))
            .bg(p.popup_fill(self.surface, self.glass.as_ref()))
            .track_focus(&self.focus)
            // (a window of its own, opened without the main window's root: the font chosen in Settings is set here, issue 913)
            .font_family(cx.global::<rf_ui::Theme>().font_family.clone())
            .text_color(p.text)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| {
                if ev.keystroke.key == "escape" {
                    this.ops.update(cx, |o, cx| o.close(cx));
                }
            }))
            .child(
                div()
                    .relative()
                    .w_full()
                    .child(panel)
                    // measure the content; the window follows its height
                    .child(
                        canvas(
                            move |b, window, _| {
                                let h = b.size.height.ceil();
                                if (f32::from(h) - f32::from(vh)).abs() > 1. {
                                    window.on_next_frame(move |w, _| w.resize(size(px(FLYOUT_W), h)));
                                }
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .inset_0(),
                    ),
            )
    }
}

/// Header + list for the popup.
fn panel(ops: &Entity<Ops>, p: &Palette, cx: &App) -> Div {
    let o = ops.read(cx);
    let any_finished = o.ops.iter().any(|x| x.phase != OpPhase::Running);
    let mut list = v_flex().gap_1();
    for op in o.ops.iter().rev() {
        list = list.child(render_op(ops, op, p, cx));
    }
    let clear_e = ops.clone();
    let update = update_row(p);
    let body: AnyElement = if o.ops.is_empty() && update.is_some() {
        div().into_any_element()
    } else if o.ops.is_empty() {
        div().py_6().flex().justify_center().text_sm().text_color(p.text_secondary).child(t!("Devam eden dosya işlemleri yok")).into_any_element()
    } else {
        div().id("sc-list").max_h(px(460.)).overflow_y_scroll().child(list).into_any_element()
    };
    v_flex()
        .w_full()
        .p_1()
        .child(
            h_flex()
                .px_3()
                .pt_2()
                .pb_2()
                .items_center()
                .child(div().flex_1().text_sm().font_weight(FontWeight::SEMIBOLD).child(t!("Durum Merkezi")))
                .child(
                    rf_ui::a11y::button(div().id("sc-clear"), t!("Tamamlananları temizle")).aria_disabled(!any_finished)
                        .px_2()
                        .py_1()
                        .rounded(theme::RADIUS_SM)
                        .text_xs()
                        .border_1()
                        .border_color(p.border)
                        .when(!any_finished, |d| d.text_color(p.text_tertiary))
                        .when(any_finished, |d| {
                            d.hover(|s| s.bg(p.hover)).active(|s| s.bg(p.pressed)).on_click(move |_, _, cx| clear_e.update(cx, |o, cx| o.clear_finished(cx)))
                        })
                        .child(t!("Tamamlananları temizle")),
                ),
        )
        .children(update)
        .child(body)
}

/// The app's own update, pinned at the top of the Status Center while it downloads and once it
/// is ready (`None` otherwise).
fn update_row(p: &Palette) -> Option<AnyElement> {
    use crate::installer::State;
    let store = matches!(crate::installer::state(), State::StoreUpdate);
    let (title, detail, pct, ready) = match crate::installer::state() {
        State::Downloading(v, pct) => (t!("rustyfiles {v} indiriliyor").replace("{v}", &v), crate::i18n::pct(pct as f32), Some(pct), false),
        State::Preparing(v) => (t!("rustyfiles {v} hazırlanıyor").replace("{v}", &v), t!("Hazırlanıyor…").to_string(), None, false),
        State::Ready(v) => (t!("rustyfiles {v} hazır").replace("{v}", &v), t!("Yeniden başlatınca kurulur").to_string(), None, true),
        // (the Store edition: told here too; its button opens the Store page instead of restarting)
        State::StoreUpdate => (t!("Microsoft Store'da yeni sürüm var.").to_string(), String::new(), None, true),
        _ => return None,
    };
    Some(
        v_flex()
            .mx_1()
            .mb_1()
            .px_3()
            .py_2p5()
            .gap_2()
            .rounded(theme::RADIUS_SM)
            .bg(p.selection)
            .border_1()
            .border_color(p.accent)
            .child(
                h_flex()
                    .gap_3()
                    .items_center()
                    .child(Icon::new(if ready { L::RefreshCw } else { L::Download }).size(icon::MD).text_color(p.accent))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child(title))
                            .child(div().text_xs().text_color(p.text_secondary).child(detail)),
                    )
                    .when(ready, |d| {
                        d.child(
                            rf_ui::a11y::button(div().id("sc-update-restart"), if store { t!("Microsoft Store'da aç") } else { t!("Yeniden başlat") })
                                .px_3()
                                .py_1()
                                .rounded(theme::RADIUS_SM)
                                .bg(p.accent)
                                .text_color(p.accent_text)
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .cursor_pointer()
                                .hover(|s| s.opacity(0.9))
                                .child(if store { t!("Microsoft Store'da aç") } else { t!("Yeniden başlat") })
                                .on_click(move |_, _, cx| {
                                    if store {
                                        cx.open_url(crate::settings_view::STORE_PAGE);
                                    } else {
                                        crate::installer::restart_to_update_saving(cx);
                                    }
                                }),
                        )
                    }),
            )
            .children(pct.map(|pct| {
                div().h(px(3.)).w_full().rounded_full().bg(p.pressed).child(div().h_full().rounded_full().bg(p.accent).w(relative((pct as f32 / 100.).clamp(0.02, 1.0))))
            }))
            .into_any_element(),
    )
}

/// The version whose "update ready" toast was closed (it doesn't come back for that version).
static TOAST_CLOSED: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// A small card at the bottom of the window once an update is downloaded: the version, Restart
/// and Later. Slides in once; "Later" (or restarting) hides it for that version.
pub fn update_toast(p: &Palette, picker: bool, dismissed: Option<&str>) -> Option<AnyElement> {
    let crate::installer::State::Ready(v) = crate::installer::state() else { return None };
    // file dialogs of other apps don't get it; a version put off with Later stays put off across starts (issue 2076)
    if picker || dismissed == Some(v.as_str()) || TOAST_CLOSED.lock().unwrap().as_deref() == Some(v.as_str()) {
        return None;
    }
    let ver = v.clone();
    // an important fix (see `installer::IMPORTANT_MARK`): said so, in the danger colour, with a warning sign
    let important = crate::installer::is_important(&v);
    let (edge, sign) = if important { (p.danger, L::TriangleAlert) } else { (p.accent, L::RefreshCw) };
    let (title, line) = if important {
        (t!("Önemli güncelleme: rustyfiles {v}").replace("{v}", &v), t!("Önemli düzeltmeler içeriyor. Şimdi yeniden başlatın.").to_string())
    } else {
        (t!("rustyfiles {v} hazır").replace("{v}", &v), t!("Yeniden başlatınca kurulur").to_string())
    };
    Some(
        div()
            .absolute()
            .bottom(px(44.))
            .left_0()
            .right_0()
            .flex()
            .justify_center()
            .child(
                h_flex()
                    .id("update-toast")
                    .gap_3()
                    .pl_4()
                    .pr_2()
                    .py_2()
                    .items_center()
                    .rounded(theme::RADIUS)
                    .bg(p.card_bg)
                    .border_1()
                    .border_color(edge)
                    .when(important, |d| d.border_2())
                    .shadow_lg()
                    // the pointer on the card is not on the row under it: no hover, no hover details from the list behind (user, 2026-12-04)
                    .occlude()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(Icon::new(sign).size(icon::MD).text_color(edge))
                    .child(
                        v_flex()
                            .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child(title))
                            .child(div().text_xs().text_color(p.text_secondary).child(line)),
                    )
                    .child(
                        rf_ui::a11y::button(div().id("update-toast-restart"), t!("Yeniden başlat"))
                            .ml_2()
                            .px_3()
                            .py_1p5()
                            .rounded(theme::RADIUS_SM)
                            .bg(p.accent)
                            .text_color(p.accent_text)
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .cursor_pointer()
                            .hover(|s| s.opacity(0.9))
                            .child(t!("Yeniden başlat"))
                            .on_click(|_, _, cx| {
                                crate::installer::restart_to_update_saving(cx);
                            }),
                    )
                    .child(
                        rf_ui::a11y::button(div().id("update-toast-later"), t!("Sonra"))
                            .px_3()
                            .py_1p5()
                            .rounded(theme::RADIUS_SM)
                            .text_sm()
                            .text_color(p.text_secondary)
                            .cursor_pointer()
                            .hover(|s| s.bg(p.hover))
                            .child(t!("Sonra"))
                            .on_click(move |_, window, cx| {
                                *TOAST_CLOSED.lock().unwrap() = Some(ver.clone());
                                // remembered, so the next start does not apply this version by itself (issue 2076)
                                crate::settings::update(cx, |s| s.dismissed_update = Some(ver.clone()));
                                window.refresh();
                            }),
                    )
                    .with_animation(("update-toast-in", v.len()), Animation::new(std::time::Duration::from_millis(260)).with_easing(ease_out_quint()), |el, t| {
                        el.opacity(t).mb(px(-12. * (1. - t)))
                    }),
            )
            .into_any_element(),
    )
}

/// FIFO gate used when Settings › Copy › "Queue copy and move jobs one at a time" is enabled (issue 4717).
struct TransferQueue {
    state: std::sync::Mutex<std::collections::VecDeque<u64>>,
    cv: std::sync::Condvar,
    next: std::sync::atomic::AtomicU64,
}

struct TransferSlot<'a> {
    queue: &'a TransferQueue,
    id: u64,
}

impl Drop for TransferSlot<'_> {
    fn drop(&mut self) {
        let mut q = self.queue.state.lock().unwrap_or_else(|p| p.into_inner());
        q.retain(|&x| x != self.id);
        self.queue.cv.notify_all();
    }
}

impl TransferSlot<'_> {
    /// Wait until this reserved ticket is at the front of the queue.
    /// Returns `false` if `cancel` is set while waiting (and frees the slot immediately).
    fn wait_turn(&self, cancel: &AtomicBool, on_wait: impl FnOnce()) -> bool {
        let q = self.queue.state.lock().unwrap_or_else(|p| p.into_inner());
        if q.front() == Some(&self.id) {
            return true;
        }
        drop(q);
        on_wait();
        let mut q = self.queue.state.lock().unwrap_or_else(|p| p.into_inner());
        loop {
            if cancel.load(Ordering::Relaxed) {
                q.retain(|&x| x != self.id);
                self.queue.cv.notify_all();
                return false;
            }
            if q.front() == Some(&self.id) {
                return true;
            }
            let (next_q, _) = self.queue.cv.wait_timeout(q, std::time::Duration::from_millis(100)).unwrap_or_else(|p| p.into_inner());
            q = next_q;
        }
    }
}

impl TransferQueue {
    fn new() -> Self {
        Self {
            state: std::sync::Mutex::new(std::collections::VecDeque::new()),
            cv: std::sync::Condvar::new(),
            next: std::sync::atomic::AtomicU64::new(1),
        }
    }

    /// Reserve a FIFO slot immediately on the calling thread before spawning the worker.
    /// Every transfer holds a slot until dropped so a later queued job waits for already-running transfers too.
    fn reserve(&self) -> TransferSlot<'_> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let mut q = self.state.lock().unwrap_or_else(|p| p.into_inner());
        q.push_back(id);
        TransferSlot { queue: self, id }
    }
}

fn transfer_queue() -> &'static TransferQueue {
    static Q: std::sync::OnceLock<TransferQueue> = std::sync::OnceLock::new();
    Q.get_or_init(TransferQueue::new)
}

#[cfg(test)]
mod transfer_queue_tests {
    use super::TransferQueue;
    use std::sync::{Mutex, atomic::{AtomicBool, Ordering}, mpsc};
    use std::time::Duration;

    #[test]
    fn transfer_queue_serializes_in_fifo_order() {
        let q = TransferQueue::new();
        let cancel = AtomicBool::new(false);
        let events = Mutex::new(Vec::<&'static str>::new());
        let cancel_ref = &cancel;
        let events_ref = &events;

        std::thread::scope(|s| {
            let slot1 = q.reserve();
            assert!(slot1.wait_turn(cancel_ref, || panic!("first job must not wait")));
            events_ref.lock().unwrap().push("1-start");

            let slot2 = q.reserve();
            let (waits, waiting) = mpsc::channel();
            let h2 = s.spawn(move || {
                assert!(slot2.wait_turn(cancel_ref, || waits.send(()).unwrap()));
                events_ref.lock().unwrap().push("2-start");
            });

            waiting.recv().expect("second job must wait behind first");
            std::thread::sleep(Duration::from_millis(60));
            assert_eq!(*events_ref.lock().unwrap(), vec!["1-start"]);
            events_ref.lock().unwrap().push("1-end");
            drop(slot1);
            h2.join().unwrap();
        });
        assert_eq!(*events.lock().unwrap(), vec!["1-start", "1-end", "2-start"]);
    }

    #[test]
    fn transfer_queue_cancel_unblocks_waiting_job() {
        let q = TransferQueue::new();
        let never = AtomicBool::new(false);
        let cancel2 = AtomicBool::new(false);
        let cancel2_ref = &cancel2;

        std::thread::scope(|s| {
            let slot1 = q.reserve();
            assert!(slot1.wait_turn(&never, || {}));

            let slot2 = q.reserve();
            let h2 = s.spawn(move || slot2.wait_turn(cancel2_ref, || {}));

            std::thread::sleep(Duration::from_millis(40));
            cancel2.store(true, Ordering::Relaxed);
            assert!(!h2.join().unwrap(), "cancelled waiter must return false");

            drop(slot1);
            let slot3 = q.reserve();
            assert!(slot3.wait_turn(&never, || panic!("subsequent job must proceed")));
        });
    }

    #[test]
    fn queued_job_waits_for_already_running_unqueued_job() {
        let q = TransferQueue::new();
        let cancel = AtomicBool::new(false);
        let events = Mutex::new(Vec::<&'static str>::new());
        let cancel_ref = &cancel;
        let events_ref = &events;

        std::thread::scope(|s| {
            // Two unqueued transfers reserve slots but do not call wait_turn, so they run concurrently.
            let unqueued1 = q.reserve();
            let unqueued2 = q.reserve();
            events_ref.lock().unwrap().push("u1-start");
            events_ref.lock().unwrap().push("u2-start");

            // A third transfer started after toggling queue_one ON must wait for both running transfers.
            let queued = q.reserve();
            let (waits, waiting) = mpsc::channel();
            let h3 = s.spawn(move || {
                assert!(queued.wait_turn(cancel_ref, || waits.send(()).unwrap()));
                events_ref.lock().unwrap().push("q-start");
            });

            waiting.recv().expect("queued job must wait for running unqueued jobs");
            std::thread::sleep(Duration::from_millis(50));
            assert_eq!(*events_ref.lock().unwrap(), vec!["u1-start", "u2-start"]);
            events_ref.lock().unwrap().push("u1-end");
            drop(unqueued1);

            std::thread::sleep(Duration::from_millis(50));
            assert_eq!(*events_ref.lock().unwrap(), vec!["u1-start", "u2-start", "u1-end"]);
            events_ref.lock().unwrap().push("u2-end");
            drop(unqueued2);
            h3.join().unwrap();
        });
        assert_eq!(*events.lock().unwrap(), vec!["u1-start", "u2-start", "u1-end", "u2-end", "q-start"]);
    }

    #[test]
    fn fifo_order_follows_reserve_order_not_thread_start_order() {
        let q = TransferQueue::new();
        let cancel = AtomicBool::new(false);
        let events = Mutex::new(Vec::<&'static str>::new());
        let cancel_ref = &cancel;
        let events_ref = &events;

        std::thread::scope(|s| {
            let slot1 = q.reserve();
            let slot2 = q.reserve();

            // Thread 2 reaches wait_turn before thread 1, but ticket 1 was reserved first.
            let (waits, waiting) = mpsc::channel();
            let h2 = s.spawn(move || {
                assert!(slot2.wait_turn(cancel_ref, || waits.send(()).unwrap()));
                events_ref.lock().unwrap().push("2-start");
            });

            waiting.recv().expect("ticket 2 must wait for ticket 1 even if thread 2 starts first");
            std::thread::sleep(Duration::from_millis(50));
            assert!(events_ref.lock().unwrap().is_empty());

            let h1 = s.spawn(move || {
                assert!(slot1.wait_turn(cancel_ref, || panic!("ticket 1 must not wait")));
                events_ref.lock().unwrap().push("1-start");
                std::thread::sleep(Duration::from_millis(30));
                events_ref.lock().unwrap().push("1-end");
                drop(slot1);
            });

            h1.join().unwrap();
            h2.join().unwrap();
        });
        assert_eq!(*events.lock().unwrap(), vec!["1-start", "1-end", "2-start"]);
    }
}

#[cfg(test)]
mod one_per_set_tests {
    /// A selection with every part of a split archive in it is one archive to extract, not one per part.
    #[test]
    fn the_parts_of_one_split_set_are_extracted_once() {
        use std::path::{Path, PathBuf};
        let p = |s: &str| PathBuf::from(s);
        // the set a path belongs to, as `rf_archive::volume_set` answers from the disk
        let set_of = |path: &Path| -> Vec<PathBuf> {
            let name = path.to_string_lossy().to_lowercase();
            if name.contains("film.part") {
                vec![p(r"C:\d\Film.part1.rar"), p(r"C:\d\Film.part2.rar"), p(r"C:\d\Film.part3.rar")]
            } else if name.contains("backup.7z.") {
                vec![p(r"C:\d\backup.7z.001"), p(r"C:\d\backup.7z.002")]
            } else {
                vec![path.to_path_buf()]
            }
        };
        let picked = vec![p(r"C:\d\Film.part2.rar"), p(r"C:\d\Film.part1.rar"), p(r"C:\d\other.zip"), p(r"C:\d\film.PART3.rar"), p(r"C:\d\backup.7z.002"), p(r"C:\d\other.zip")];
        let got = super::one_per_set(picked, &set_of);
        assert_eq!(got, vec![p(r"C:\d\Film.part1.rar"), p(r"C:\d\other.zip"), p(r"C:\d\backup.7z.001")]);
        // archives that are no parts of a set are all kept, in their order
        assert_eq!(super::one_per_set(vec![p("b.zip"), p("a.zip")], &set_of), vec![p("b.zip"), p("a.zip")]);
        // two archives that differ in case are two on Linux
        #[cfg(target_os = "linux")]
        assert_eq!(super::one_per_set(vec![p("/d/A.zip"), p("/d/a.zip")], &set_of), vec![p("/d/A.zip"), p("/d/a.zip")]);
    }
}

#[cfg(test)]
mod extracted_to_recycle_tests {
    use super::{archive_files, extracted_to_recycle};
    use std::path::PathBuf;

    /// Issues 3055 and 3496: the whole set goes, and nothing goes that was not fully extracted or would be deleted for good.
    #[test]
    fn an_extracted_archive_is_recycled_whole_or_not_at_all() {
        let dir = std::env::temp_dir().join(format!("rf-extracted-to-recycle-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = |n: &str| {
            let p = dir.join(n);
            std::fs::write(&p, b"x").unwrap();
            p
        };
        let zip = file("a.zip");
        let parts = vec![file("film.part1.rar"), file("film.part2.rar"), file("film.part3.rar")];
        file("film.nfo");
        let bin = |_: &[PathBuf]| false;
        assert_eq!(extracted_to_recycle(archive_files(&zip), false, &bin), vec![zip.clone()]);
        assert_eq!(extracted_to_recycle(archive_files(&parts[0]), false, &bin), parts);
        assert!(extracted_to_recycle(archive_files(&zip), true, &bin).is_empty(), "something in it was left out");
        // what came out of the archive under the name of a part stays, and so does an archive that is another file now
        let rar = file("report.rar");
        let before = archive_files(&rar);
        file("report.r00");
        assert_eq!(extracted_to_recycle(before.clone(), false, &bin), vec![rar.clone()]);
        std::fs::write(&rar, b"what came out").unwrap();
        assert!(extracted_to_recycle(before, false, &bin).is_empty());
        // (one part the bin does not take keeps the others too)
        assert!(extracted_to_recycle(archive_files(&parts[0]), false, &|p: &[PathBuf]| p.contains(&parts[2])).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
