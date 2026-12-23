//! Spring-loaded folders (as Finder and Arke have them): files dragged over a folder and held still there open that folder, so the
//! drop can go deeper. Off by default (`Settings::spring_folders`).
//!
//! [`SpringMachine`] is the timing and nothing else (which target is rested on, since when, where the pointer was), with the clock
//! passed in so it is tested without waiting. [`hover`] is what a drop target calls from its drag-move listener: it feeds the machine,
//! starts the one timer task of a rest, and lets the target's own `open` run when the delay is over.

use gpui::{App, DragMoveEvent, EntityId, ExternalPaths, Global, Hsla, Window};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Identifies the specific drop-target surface/row that owns a spring-load rest.
///
/// WHY (issue 4576): a folder can appear in more than one drop target at once (for example
/// `Downloads` in both the sidebar and the file list, a pinned drive also shown under Drives, a
/// folder visible in both the sidebar tree and the file list, or two split panes showing the same
/// folder). Every `on_drag_move` listener hears every move, so keying a rest by path alone let an
/// off-hover copy of the same path call `leave` and cancel the hovered copy's rest on every event,
/// making the highlight flicker and preventing the folder from opening.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Slot {
    /// A folder row inside a specific `FolderView` pane.
    List(EntityId),
    /// A specific node row inside a `SidebarTree`.
    Tree(EntityId, usize),
    /// A breadcrumb segment inside a `Workspace` address bar.
    Crumb(EntityId, usize),
    /// A sidebar entry (pinned folder, drive, cloud root) inside a `Workspace`.
    Sidebar(EntityId, usize),
}

/// How long files rest on a folder before it opens. Finder's default is about this (a bit under a second): shorter opens folders
/// that were only crossed on the way to another, longer feels like nothing happens.
pub const SPRING_DELAY: Duration = Duration::from_millis(700);

/// How far (px) the pointer may wander and still count as resting: a hand is never perfectly still.
const SPRING_SLOP: f32 = 6.0;

/// How often the cue is redrawn while the delay runs.
const CUE_FRAME: Duration = Duration::from_millis(50);

#[derive(Default)]
pub struct SpringMachine {
    rest: Option<Rest>,
    /// Counts the rests: a timer task belongs to one number and stops when the machine is on another.
    epoch: u64,
}

struct Rest {
    slot: Slot,
    target: PathBuf,
    since: Instant,
    anchor: (f32, f32),
    fired: bool,
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Over {
    /// The rest goes on: no new timer.
    Same,
    /// A new rest began: a timer of this number is to be started.
    Armed(u64),
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Tick {
    Fire,
    /// Not yet: look again after this long.
    Wait(Duration),
    /// This timer is over (another target, the pointer left, or it fired already).
    Stop,
}

/// True when `a` and `b` name the same path (case-insensitively and regardless of a trailing separator).
pub(crate) fn same_path(a: &Path, b: &Path) -> bool {
    let mut ca = a.components();
    let mut cb = b.components();
    loop {
        match (ca.next(), cb.next()) {
            (Some(x), Some(y)) if x.as_os_str().eq_ignore_ascii_case(y.as_os_str()) => {}
            (None, None) => return true,
            _ => return false,
        }
    }
}

/// True when `dir` is `ancestor` itself or lies inside it (component-wise, case-insensitively).
fn is_same_or_descendant(dir: &Path, ancestor: &Path) -> bool {
    let mut anc = ancestor.components().peekable();
    if anc.peek().is_none() {
        return false;
    }
    let mut d = dir.components();
    for a in anc {
        match d.next() {
            Some(c) if c.as_os_str().eq_ignore_ascii_case(a.as_os_str()) => {}
            _ => return false,
        }
    }
    true
}

/// Whether a drag of `sources` may spring-open `target`.
///
/// Opening a dragged folder itself or a folder inside it is refused (nothing dragged could be dropped under it).
/// Opening the folder the dragged items came from IS allowed: once the drag has moved away (into another sidebar
/// folder, a subfolder, or an ancestor in the address bar), resting on the origin folder lets the user return to it.
pub(crate) fn can_open(sources: &[PathBuf], target: &Path) -> bool {
    !sources.is_empty() && !sources.iter().any(|s| is_same_or_descendant(target, s))
}

impl SpringMachine {
    /// The pointer is at `pos` over `target` in `slot` while files are dragged.
    pub(crate) fn over(&mut self, slot: Slot, target: &Path, pos: (f32, f32), now: Instant) -> Over {
        if let Some(r) = self.rest.as_mut()
            && r.slot == slot
            && same_path(&r.target, target)
        {
            let (dx, dy) = (pos.0 - r.anchor.0, pos.1 - r.anchor.1);
            if dx * dx + dy * dy <= SPRING_SLOP * SPRING_SLOP {
                return Over::Same;
            }
            // moved: the wait begins again from here
            r.since = now;
            r.anchor = pos;
            if std::mem::take(&mut r.fired) {
                // it had opened already, and a new rest on the same folder is a new wish
                self.epoch += 1;
                return Over::Armed(self.epoch);
            }
            return Over::Same;
        }
        self.epoch += 1;
        self.rest = Some(Rest { slot, target: target.to_path_buf(), since: now, anchor: pos, fired: false });
        Over::Armed(self.epoch)
    }

    /// The pointer is not over `target` in `slot` (any more).
    pub(crate) fn leave(&mut self, slot: Slot, target: &Path) {
        if self.rest.as_ref().is_some_and(|r| r.slot == slot && same_path(&r.target, target)) {
            self.end();
        }
    }

    /// The drag is over (dropped, cancelled or gone).
    pub fn end(&mut self) {
        self.rest = None;
        self.epoch += 1;
    }

    /// What the timer task of rest number `epoch` does now.
    pub fn tick(&mut self, epoch: u64, now: Instant) -> Tick {
        if epoch != self.epoch {
            return Tick::Stop;
        }
        let Some(r) = self.rest.as_mut().filter(|r| !r.fired) else { return Tick::Stop };
        let elapsed = now.saturating_duration_since(r.since);
        if elapsed >= SPRING_DELAY {
            r.fired = true;
            Tick::Fire
        } else {
            Tick::Wait(SPRING_DELAY - elapsed)
        }
    }

    /// How far (0 to 1) the wait on `target` in `slot` has come, for the cue; `None` when it is not waited on.
    pub(crate) fn progress(&self, slot: Slot, target: &Path, now: Instant) -> Option<f32> {
        let r = self.rest.as_ref().filter(|r| !r.fired && r.slot == slot && same_path(&r.target, target))?;
        Some((now.saturating_duration_since(r.since).as_secs_f32() / SPRING_DELAY.as_secs_f32()).min(1.))
    }
}

#[derive(Default)]
struct SpringGlobal(SpringMachine);

impl Global for SpringGlobal {}

/// The growing accent fill while `target` in `slot` is actively being waited on to spring-open; `None` otherwise.
pub(crate) fn active_cue(slot: Slot, target: &Path, accent: Hsla, cx: &App) -> Option<Hsla> {
    cx.try_global::<SpringGlobal>()
        .and_then(|g| g.0.progress(slot, target, Instant::now()))
        .map(|t| accent.opacity(0.12 + 0.38 * t))
}

/// The fill of a folder waited on, growing toward the accent while the delay runs; `base` (the ordinary drop fill) when it is not.
/// Read by a target's drag-over style.
pub(crate) fn cue(slot: Slot, target: &Path, base: Hsla, accent: Hsla, cx: &App) -> Hsla {
    active_cue(slot, target, accent, cx).unwrap_or(base)
}

/// Called by a drop target of files from its drag-move listener (`inside`: the pointer is over it). When the rest on `target`
/// lasts [`SPRING_DELAY`], `open` runs (it opens the folder in the surface the target belongs to). Does nothing while the setting
/// is off, or when `target` is one of the dragged folders or inside one.
pub(crate) fn hover<F>(slot: Slot, target: &Path, ev: &DragMoveEvent<ExternalPaths>, inside: bool, window: &mut Window, cx: &mut App, open: &F)
where
    F: Fn(&mut Window, &mut App) + Clone + 'static,
{
    if !cx.global::<crate::settings::Settings>().spring_folders {
        return;
    }
    if !inside {
        if cx.has_global::<SpringGlobal>() {
            cx.global_mut::<SpringGlobal>().0.leave(slot, target);
        }
        return;
    }
    let sources = ev.drag(cx).paths();
    if !can_open(sources, target) {
        return;
    }
    let pos = ev.event.position;
    let armed = cx.default_global::<SpringGlobal>().0.over(slot, target, (f32::from(pos.x), f32::from(pos.y)), Instant::now());
    let Over::Armed(epoch) = armed else { return };
    let open = open.clone();
    window
        .spawn(cx, async move |cx| {
            let mut wait = CUE_FRAME;
            loop {
                cx.background_executor().timer(wait).await;
                let step = cx.update(|window, cx| {
                    // (no drag any more: a drop, Esc, or the pointer left the window)
                    let dragging = cx.has_active_drag();
                    let machine = &mut cx.default_global::<SpringGlobal>().0;
                    let t = if dragging {
                        machine.tick(epoch, Instant::now())
                    } else {
                        machine.end();
                        Tick::Stop
                    };
                    if t == Tick::Fire {
                        open(window, cx);
                    }
                    window.refresh();
                    t
                });
                match step {
                    Ok(Tick::Wait(d)) => wait = d.min(CUE_FRAME),
                    _ => break,
                }
            }
        })
        .detach();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(ms: u64, base: Instant) -> Instant {
        base + Duration::from_millis(ms)
    }

    fn armed(o: Over) -> u64 {
        match o {
            Over::Armed(e) => e,
            Over::Same => panic!("expected a new rest"),
        }
    }

    fn list_slot(id: u64) -> Slot {
        Slot::List(EntityId::from(id))
    }

    #[test]
    fn fires_after_the_delay_on_the_same_target() {
        let (mut m, t0, s) = (SpringMachine::default(), Instant::now(), list_slot(1));
        let e = armed(m.over(s, Path::new(r"C:\a"), (10., 10.), t0));
        assert!(matches!(m.tick(e, at(100, t0)), Tick::Wait(_)));
        assert_eq!(m.over(s, Path::new(r"C:\a"), (12., 11.), at(300, t0)), Over::Same);
        assert_eq!(m.tick(e, at(700, t0)), Tick::Fire);
    }

    #[test]
    fn a_new_target_starts_the_wait_again_and_ends_the_old_timer() {
        let (mut m, t0, s) = (SpringMachine::default(), Instant::now(), list_slot(1));
        let e1 = armed(m.over(s, Path::new(r"C:\a"), (10., 10.), t0));
        let e2 = armed(m.over(s, Path::new(r"C:\b"), (10., 10.), at(500, t0)));
        assert_eq!(m.tick(e1, at(700, t0)), Tick::Stop, "the first folder's timer is dead");
        assert!(matches!(m.tick(e2, at(900, t0)), Tick::Wait(_)), "the second has waited only 400 ms");
        assert_eq!(m.tick(e2, at(1200, t0)), Tick::Fire);
    }

    #[test]
    fn a_big_move_on_the_same_target_waits_again_but_a_small_one_does_not() {
        let (mut m, t0, s) = (SpringMachine::default(), Instant::now(), list_slot(1));
        let e = armed(m.over(s, Path::new(r"C:\a"), (0., 0.), t0));
        assert_eq!(m.over(s, Path::new(r"C:\a"), (3., 3.), at(400, t0)), Over::Same);
        assert_eq!(m.over(s, Path::new(r"C:\a"), (30., 0.), at(500, t0)), Over::Same);
        // the same timer goes on, measuring from the move at 500 ms
        assert!(matches!(m.tick(e, at(700, t0)), Tick::Wait(_)));
        assert_eq!(m.tick(e, at(1200, t0)), Tick::Fire);
    }

    #[test]
    fn it_does_not_fire_twice_for_the_same_rest() {
        let (mut m, t0, s) = (SpringMachine::default(), Instant::now(), list_slot(1));
        let e = armed(m.over(s, Path::new(r"C:\a"), (0., 0.), t0));
        assert_eq!(m.tick(e, at(700, t0)), Tick::Fire);
        assert_eq!(m.tick(e, at(1400, t0)), Tick::Stop);
        assert_eq!(m.over(s, Path::new(r"C:\a"), (1., 1.), at(1500, t0)), Over::Same);
        // a real move and a new rest on it is a new wish
        let e2 = armed(m.over(s, Path::new(r"C:\a"), (40., 40.), at(1600, t0)));
        assert_ne!(e, e2);
        assert_eq!(m.tick(e2, at(2300, t0)), Tick::Fire);
    }

    #[test]
    fn leaving_or_ending_the_drag_cancels() {
        let (mut m, t0, s) = (SpringMachine::default(), Instant::now(), list_slot(1));
        let e = armed(m.over(s, Path::new(r"C:\a"), (0., 0.), t0));
        m.leave(s, Path::new(r"C:\other"));
        assert!(matches!(m.tick(e, at(100, t0)), Tick::Wait(_)), "another target's leave is not ours");
        m.leave(s, Path::new(r"c:\A"));
        assert_eq!(m.tick(e, at(700, t0)), Tick::Stop);
        let e = armed(m.over(s, Path::new(r"C:\a"), (0., 0.), at(800, t0)));
        m.end();
        assert_eq!(m.tick(e, at(1600, t0)), Tick::Stop);
        assert_eq!(m.progress(s, Path::new(r"C:\a"), at(1600, t0)), None);
    }

    #[test]
    fn progress_grows_to_one_for_the_waited_folder_only() {
        let (mut m, t0, s) = (SpringMachine::default(), Instant::now(), list_slot(1));
        m.over(s, Path::new(r"C:\a"), (0., 0.), t0);
        let half = m.progress(s, Path::new(r"C:\a"), at(350, t0)).unwrap();
        assert!((half - 0.5).abs() < 0.01);
        assert_eq!(m.progress(s, Path::new(r"C:\a"), at(5000, t0)), Some(1.));
        assert_eq!(m.progress(s, Path::new(r"C:\b"), at(350, t0)), None);
    }

    /// Issue 4576: a folder shown in more than one place at once (file list + sidebar pin +
    /// sidebar tree + breadcrumb + split pane) must not have its off-hover copies cancel or
    /// flicker the hovered copy's rest on every drag-move event.
    #[test]
    fn off_hover_copies_of_the_same_folder_do_not_cancel_the_active_rest() {
        let (mut m, t0) = (SpringMachine::default(), Instant::now());
        let downloads = Path::new(r"C:\Users\me\Downloads");
        let list = Slot::List(EntityId::from(1u64));
        let other_pane = Slot::List(EntityId::from(2u64));
        let sidebar_pin = Slot::Sidebar(EntityId::from(3u64), 1);
        let sidebar_drive = Slot::Sidebar(EntityId::from(3u64), 7);
        let tree_row = Slot::Tree(EntityId::from(4u64), 12);
        let crumb = Slot::Crumb(EntityId::from(3u64), 2);

        let e = armed(m.over(list, downloads, (120., 80.), t0));

        // Repeated DragOver dispatches invoke `leave` on every non-hovered copy of the same path
        for other in [other_pane, sidebar_pin, sidebar_drive, tree_row, crumb] {
            m.leave(other, downloads);
        }

        // The hovered copy keeps its progress smoothly; the other copies show no spring cue
        let half = m.progress(list, downloads, at(350, t0)).unwrap();
        assert!((half - 0.5).abs() < 0.01);
        assert_eq!(m.progress(sidebar_pin, downloads, at(350, t0)), None);
        assert_eq!(m.progress(tree_row, downloads, at(350, t0)), None);
        assert_eq!(m.tick(e, at(700, t0)), Tick::Fire);
    }

    #[test]
    fn moving_directly_between_two_copies_of_the_same_folder_works_in_either_dispatch_order() {
        let (mut m, t0) = (SpringMachine::default(), Instant::now());
        let downloads = Path::new(r"C:\Users\me\Downloads");
        let list = Slot::List(EntityId::from(1u64));
        let sidebar = Slot::Sidebar(EntityId::from(2u64), 0);

        // Dispatch order 1: new slot's `over` runs before old slot's `leave`
        let e1 = armed(m.over(list, downloads, (300., 80.), t0));
        let e2 = armed(m.over(sidebar, downloads, (40., 80.), at(200, t0)));
        m.leave(list, downloads);
        assert_eq!(m.tick(e1, at(700, t0)), Tick::Stop);
        assert_eq!(m.tick(e2, at(900, t0)), Tick::Fire);

        // Dispatch order 2: two sidebar rows for the same drive (pinned C:\ and Drives C:\)
        let drive_pin = Slot::Sidebar(EntityId::from(2u64), 2);
        let drive_row = Slot::Sidebar(EntityId::from(2u64), 9);
        let e3 = armed(m.over(drive_pin, Path::new(r"C:\"), (40., 120.), at(1000, t0)));
        m.leave(drive_row, Path::new(r"C:\"));
        assert_eq!(m.tick(e3, at(1700, t0)), Tick::Fire);
    }

    #[test]
    fn can_return_to_origin_folder_but_never_into_a_dragged_folder_or_its_child() {
        let root = PathBuf::from("root");
        let downloads = root.join("Downloads");
        let file = downloads.join("archive.zip");
        let sub = downloads.join("Sub");
        let inner = sub.join("Inner");
        let sibling = root.join("Downloads2");

        // Returning to the origin folder or its drive/parent is allowed (e.g. sidebar, tree, breadcrumb, or list)
        assert!(can_open(std::slice::from_ref(&file), &downloads), "a file's origin folder can be spring-opened again");
        assert!(can_open(std::slice::from_ref(&file), &root), "an ancestor of the origin folder can be spring-opened");
        assert!(can_open(std::slice::from_ref(&sub), &downloads), "a dragged folder's parent can be spring-opened again");
        assert!(can_open(std::slice::from_ref(&downloads), &sibling), "a sibling sharing a name prefix is not a descendant");

        // Dragging a folder onto itself or inside its own subtree is still refused
        assert!(!can_open(std::slice::from_ref(&downloads), &downloads));
        assert!(!can_open(std::slice::from_ref(&downloads), &sub));
        assert!(!can_open(std::slice::from_ref(&downloads), &inner));
        assert!(!can_open(&[file, sub.clone()], &inner), "if any dragged item is an ancestor, refuse");
        assert!(!can_open(&[], &downloads), "empty drag never opens");
    }

    #[cfg(windows)]
    #[test]
    fn windows_paths_match_case_insensitively_and_ignore_trailing_slash() {
        let file = vec![PathBuf::from(r"F:\Downloads\clip.mp4")];
        let folder = vec![PathBuf::from(r"F:\Downloads\Photos")];
        assert!(can_open(&file, Path::new(r"f:\downloads")));
        assert!(can_open(&file, Path::new(r"F:\Downloads\")));
        assert!(can_open(&file, Path::new(r"F:\")));
        assert!(!can_open(&folder, Path::new(r"f:\downloads\photos")));
        assert!(!can_open(&folder, Path::new(r"f:\downloads\photos\2026")));
        assert!(same_path(Path::new(r"F:\Downloads"), Path::new(r"f:\downloads\")));
    }
}
