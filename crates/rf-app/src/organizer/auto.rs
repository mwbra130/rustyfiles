//! Rules that run by themselves: a folder watcher per watched folder, a plan for the files that
//! changed (not the whole folder), a run without a dialog.
//!
//! Costs nothing while it is not wanted: with the master switch off or no automatic rule there
//! is no global, no watcher, no thread and no timer here. With it on there is one watcher per
//! folder (a recursive one when a rule of that folder includes subfolders) and, while files
//! wait to be looked at again, one timer.

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures::StreamExt;
use futures::channel::mpsc::{UnboundedSender, unbounded};
use gpui::*;
use rf_core::organize::safety::norm;
use rf_core::organize::store::RulesFile;
use rf_core::organize::{Dest, Plan, ProtectedPaths};
use rf_win::tree_watch::TreeWatch;
use rf_win::watch::DirWatch;

use super::{RunSpec, Source};
use crate::t;

/// Changes must pause this long before the rules look at the files.
const SETTLE: Duration = Duration::from_secs(3);
/// A file that was in use or too new is looked at again after this, up to [`ATTEMPTS`] times.
const RETRY_AFTER: Duration = Duration::from_secs(12);
const ATTEMPTS: u8 = 20;
/// How long a folder that could not be watched waits for the next try.
const WATCH_AGAIN: Duration = Duration::from_secs(60);
/// What a capped run left is looked at again after this.
const CONTINUE_AFTER: Duration = Duration::from_secs(2);
/// Files a run made are left alone by the watcher for this long (a chain of rules cannot go
/// round in circles).
const PRODUCED_FOR: Duration = Duration::from_secs(600);

/// One folder to watch: its normalized path (the key), the path, and whether the tree below is
/// watched too.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Want {
    pub key: String,
    pub folder: PathBuf,
    pub tree: bool,
}

/// [`wanted_and_missing`] without the missing ones (the tests use it).
#[cfg(test)]
pub fn wanted(file: &RulesFile, protected: &ProtectedPaths, folder_exists: &dyn Fn(&std::path::Path) -> bool) -> Vec<Want> {
    wanted_and_missing(file, protected, folder_exists).0
}

/// The folders to watch, and the automatic rules (id, name) whose folder is not there (renamed, a drive that is
/// not plugged in): they cannot be watched and the person should hear that.
pub fn wanted_and_missing(file: &RulesFile, protected: &ProtectedPaths, folder_exists: &dyn Fn(&std::path::Path) -> bool) -> (Vec<Want>, Vec<(u32, String)>) {
    if !file.auto_enabled {
        return (Vec::new(), Vec::new());
    }
    let mut out: Vec<Want> = Vec::new();
    let mut missing: Vec<(u32, String)> = Vec::new();
    // (a rule that looks back in time cannot run by itself: see `Rule::needs_manual_run`)
    let real_protected = super::real_places(protected);
    for r in file.rules.iter().filter(|r| r.enabled && r.auto && !r.needs_manual_run()) {
        if r.validate().is_err() || super::refusal_with_real(protected, &real_protected, &r.folder, r.subfolders).is_some() {
            continue;
        }
        if !folder_exists(&r.folder) {
            missing.push((r.id, r.name.clone()));
            continue;
        }
        let key = norm(&r.folder);
        match out.iter_mut().find(|w| w.key == key) {
            Some(w) => w.tree |= r.subfolders,
            None => out.push(Want { key, folder: r.folder.clone(), tree: r.subfolders }),
        }
    }
    out.sort_by(|a, b| a.key.cmp(&b.key));
    (out, missing)
}

struct Msg {
    key: String,
    paths: Vec<PathBuf>,
    rescan: bool,
    attempt: u8,
}

/// What waits to be looked at in one folder.
#[derive(Default, Debug)]
struct Pending {
    paths: BTreeSet<PathBuf>,
    rescan: bool,
    attempt: u8,
}

impl Pending {
    fn merge(&mut self, m: Msg) {
        self.rescan |= m.rescan;
        self.paths.extend(m.paths);
        self.attempt = self.attempt.max(m.attempt);
    }
    fn is_empty(&self) -> bool {
        !self.rescan && self.paths.is_empty()
    }
}

struct Watch {
    key: String,
    _dir: Option<DirWatch>,
    _tree: Option<TreeWatch>,
}

#[derive(Default)]
struct Auto {
    rules_revision: Arc<AtomicU64>,
    wants: Vec<Want>,
    watches: Vec<Watch>,
    /// A look at the folders that could not be watched is on its way.
    retrying: bool,
    pending: HashMap<String, Pending>,
    running: HashSet<String>,
    produced: VecDeque<(Instant, String)>,
    /// Rules already complained about this session (a loop, a broken rule).
    warned: HashSet<u32>,
    tx: Option<UnboundedSender<Msg>>,
}
impl Global for Auto {}

#[derive(Debug, PartialEq, Eq)]
struct Delayed {
    key: String,
    paths: Vec<PathBuf>,
    rescan: bool,
    after: Duration,
    attempt: u8,
}

#[derive(Debug, Default, PartialEq, Eq)]
struct AfterRun {
    delayed: Vec<Delayed>,
    kick_now: bool,
}

impl Auto {
    fn missing(&self) -> Vec<Want> {
        unwatched(&self.wants, &self.watches.iter().map(|w| w.key.as_str()).collect::<Vec<_>>())
    }

    fn rules_changed(&self) {
        self.rules_revision.fetch_add(1, Ordering::Relaxed);
    }

    fn finish_run(&mut self, key: &str, rep: &rf_win::organize::Report, outcome: rf_win::organize::RunOutcome, attempt: u8) -> AfterRun {
        self.running.remove(key);
        if outcome.cancelled {
            // A cancelled batch stops here: drop transient queued work for this folder and
            // schedule no retries or cap continuations, while leaving the folder free for new events.
            self.pending.remove(key);
            return AfterRun::default();
        }
        let mut out = AfterRun::default();
        let later = rep.retry_later();
        if !later.is_empty() && attempt < ATTEMPTS {
            out.delayed.push(Delayed {
                key: key.to_string(),
                paths: later,
                rescan: false,
                after: RETRY_AFTER,
                attempt: attempt + 1,
            });
        }
        // more steps than one run does: the folder is looked at again for the rest (only while
        // runs get somewhere, so files that cannot move do not make it go round for ever)
        if outcome.deferred_by_cap > 0 && outcome.completed_count > 0 {
            out.delayed.push(Delayed {
                key: key.to_string(),
                paths: Vec::new(),
                rescan: true,
                after: CONTINUE_AFTER,
                attempt: 0,
            });
        }
        out.kick_now = self.pending.get(key).is_some_and(|p| !p.is_empty());
        out
    }

    fn accept_plan(&mut self, file: &RulesFile, want: &Want, revision: u64, mut plan: Plan) -> Option<Plan> {
        // The rules can change after the worker's last check, before the app gets its plan.
        if revision != self.rules_revision.load(Ordering::Relaxed) || !file.auto_enabled || !self.wants.contains(want) {
            self.running.remove(&want.key);
            return None;
        }
        // Manual rules help decide which rule wins, but only automatic rules may run here.
        let automatic: HashMap<_, _> = file.rules.iter()
            .filter(|r| r.enabled && r.auto && !r.needs_manual_run() && norm(&r.folder) == want.key)
            .map(|r| (r.id, r.validate().is_ok())).collect();
        plan.steps.retain(|s| automatic.get(&s.rule_id) == Some(&true));
        plan.loops.retain(|(id, _)| automatic.contains_key(id));
        plan.unusable.retain(|(id, _, _)| automatic.contains_key(id));
        Some(plan)
    }
}

/// Brings the watchers in line with the rules. Cheap to call after every change of the rules:
/// nothing is restarted unless the set of watched folders changed.
pub fn sync(cx: &mut App) {
    // Changing a destination can leave every watcher exactly as it was.
    if let Some(a) = cx.try_global::<Auto>() {
        a.rules_changed();
    }
    // helpers (dock, file dialogs) never watch; neither does a second copy running beside the real one
    // on the real rules (a test copy has a settings folder of its own: its rules are its own)
    if crate::background::side_process() || (std::env::var_os("RUSTYFILES_MULTI_INSTANCE").is_some() && std::env::var_os("RUSTYFILES_CONFIG_DIR").is_none()) {
        return;
    }
    let (wants, missing) = wanted_and_missing(&super::state(cx).file, &super::protected(), &|p| p.is_dir());
    // once per rule and session: the folder is gone, so nothing is watched and nothing would say so
    static TOLD: Mutex<Vec<u32>> = Mutex::new(Vec::new());
    for (id, name) in missing {
        if !TOLD.lock().unwrap().contains(&id) {
            TOLD.lock().unwrap().push(id);
            let msg = format!("«{name}»: {}", t!("Klasör bulunamadı ya da açılamadı; kural kendiliğinden çalışmıyor. Klasör yerine gelince kuralı kaydedin ya da rustyfiles'ı yeniden başlatın."));
            log::warn!("organizer: {msg}");
            crate::status_center::start(cx, t!("Dosya düzenleyici").to_string(), move |_| anyhow::bail!("{msg}"));
        }
    }
    if !cx.has_global::<Auto>() {
        if wants.is_empty() {
            return;
        }
        cx.set_global(Auto::default());
    }
    if cx.global::<Auto>().wants == wants {
        return;
    }
    // the receiving task starts with the first watcher and stays (an idle await costs nothing)
    if cx.global::<Auto>().tx.is_none() && !wants.is_empty() {
        let (tx, mut rx) = unbounded::<Msg>();
        cx.global_mut::<Auto>().tx = Some(tx);
        cx.spawn(async move |cx| {
            while let Some(msg) = rx.next().await {
                cx.update(|cx| on_msg(msg, cx));
            }
        })
        .detach();
    }
    let tx = cx.global::<Auto>().tx.clone();
    let watches = tx.map(|tx| wants.iter().filter_map(|w| watch(w, tx.clone())).collect()).unwrap_or_default();
    cx.update_global::<Auto, _>(|a, _| {
        a.wants = wants;
        a.watches = watches;
        a.pending.retain(|k, _| a.wants.iter().any(|w| &w.key == k));
    });
    watch_the_rest(cx);
}

fn watch(w: &Want, tx: UnboundedSender<Msg>) -> Option<Watch> {
    let tx = Mutex::new(tx);
    let (key, folder) = (w.key.clone(), w.folder.clone());
    let send = move |paths: Vec<PathBuf>, rescan: bool| {
        let _ = tx.lock().unwrap().unbounded_send(Msg { key: key.clone(), paths, rescan, attempt: 0 });
    };
    let made = if w.tree {
        rf_win::tree_watch::watch_tree(&w.folder, SETTLE, move |c| send(c.paths, c.rescan)).map(|t| (None, Some(t)))
    } else {
        rf_win::watch::watch_dir_changes(&w.folder, SETTLE, move |c| send(c.names.iter().map(|n| folder.join(n)).collect(), c.rescan)).map(|d| (Some(d), None))
    };
    match made {
        Ok((dir, tree)) => Some(Watch { key: w.key.clone(), _dir: dir, _tree: tree }),
        Err(e) => {
            log::warn!("organizer: cannot watch {}: {e:#}", w.folder.display());
            None
        }
    }
}

/// The wanted folders nothing watches.
fn unwatched(wants: &[Want], watched: &[&str]) -> Vec<Want> {
    wants.iter().filter(|w| !watched.contains(&w.key.as_str())).cloned().collect()
}

/// Tries the folders that could not be watched again, once a minute, until each is watched or no longer wanted: the rules stay the
/// same, so nothing else would, and such a rule did nothing for the rest of the session (issue 9431). Off the UI thread: the folder
/// may be on a drive that answers slowly.
fn watch_the_rest(cx: &mut App) {
    let a = cx.global_mut::<Auto>();
    if a.retrying || a.missing().is_empty() {
        return;
    }
    a.retrying = true;
    cx.spawn(async move |cx| {
        loop {
            cx.background_executor().timer(WATCH_AGAIN).await;
            let (missing, tx) = cx.update(|cx| {
                let a = cx.global_mut::<Auto>();
                let missing = a.missing();
                a.retrying = !missing.is_empty();
                (missing, a.tx.clone())
            });
            let Some(tx) = tx.filter(|_| !missing.is_empty()) else { return };
            let made = cx.background_executor().spawn(async move { missing.into_iter().filter_map(|w| Some((watch(&w, tx.clone())?, w))).collect::<Vec<_>>() }).await;
            cx.update(|cx| {
                let a = cx.global_mut::<Auto>();
                for (watch, want) in made {
                    // (the rules may have changed meanwhile)
                    if a.missing().contains(&want) {
                        a.watches.push(watch);
                    }
                }
            });
        }
    })
    .detach();
}

fn on_msg(msg: Msg, cx: &mut App) {
    if !cx.has_global::<Auto>() {
        return;
    }
    let key = msg.key.clone();
    let a = cx.global_mut::<Auto>();
    if !a.wants.iter().any(|w| w.key == key) {
        return;
    }
    a.pending.entry(key.clone()).or_default().merge(msg);
    if !a.running.contains(&key) {
        kick(&key, cx);
    }
}

/// Plans what is waiting in this folder (off the UI thread), then runs it.
fn kick(key: &str, cx: &mut App) {
    let a = cx.global_mut::<Auto>();
    let Some(want) = a.wants.iter().find(|w| w.key == key).cloned() else { return };
    let Some(p) = a.pending.remove(key).filter(|p| !p.is_empty()) else { return };
    a.running.insert(key.to_string());
    a.produced.retain(|(at, _)| at.elapsed() < PRODUCED_FOR);
    let skip: HashSet<String> = a.produced.iter().map(|(_, n)| n.clone()).collect();
    let rules_revision = a.rules_revision.clone();
    let revision = rules_revision.load(Ordering::Relaxed);
    let rules = super::rules_of_folder(&super::state(cx).file, &want.folder);
    let source = if p.rescan { Source::Scan { root: want.folder.clone(), subfolders: want.tree } } else { Source::Paths(p.paths.iter().cloned().collect()) };
    let attempt = p.attempt;
    let looked_at = Msg { key: key.to_string(), paths: p.paths.into_iter().collect(), rescan: p.rescan, attempt };
    let protected = super::protected();
    let task = cx.background_spawn(async move {
        super::make_plan(&rules, &source, &skip, &protected, &|| rules_revision.load(Ordering::Relaxed) != revision)
    });
    cx.spawn(async move |cx| {
        let plan = task.await;
        cx.update(|cx| after_plan(want, looked_at, revision, plan, attempt, cx));
    })
    .detach();
}

fn after_plan(want: Want, looked_at: Msg, revision: u64, plan: Plan, attempt: u8, cx: &mut App) {
    let plan = cx.update_global::<Auto, _>(|a, cx| a.accept_plan(&cx.global::<super::Organizer>().file, &want, revision, plan));
    let Some(plan) = plan else {
        // The files it was made for are looked at again under the rules as they are now, with any that arrived meanwhile; nothing
        // else would look at them before the folder's next change. (A folder no longer watched is left out there.)
        on_msg(looked_at, cx);
        return;
    };
    let steps = plan.steps;
    // a rule that cannot work is said once per session, in the Status Center
    let mut complaints: Vec<(u32, String)> = Vec::new();
    for (id, name) in &plan.loops {
        complaints.push((*id, format!("«{name}»: {}", t!("kural kendi sonucunu yeniden yakalıyor; çalıştırılmadı. Koşulu daraltın ya da dosyaları başka bir klasöre gönderin."))));
    }
    for (id, name, why) in &plan.unusable {
        let why = match why {
            rf_core::organize::Unusable::Problem(p) => crate::i18n::td(p.text()),
            rf_core::organize::Unusable::Refused(r) => crate::i18n::td(r.text()),
        };
        complaints.push((*id, format!("«{name}»: {why}")));
    }
    {
        let a = cx.global_mut::<Auto>();
        complaints.retain(|(id, _)| a.warned.insert(*id));
        let now = Instant::now();
        for s in &steps {
            if let Dest::Move(d) = &s.dest {
                a.produced.push_back((now, norm(d)));
            }
        }
    }
    for (_, msg) in complaints {
        log::warn!("organizer: {msg}");
        crate::status_center::start(cx, t!("Dosya düzenleyici").to_string(), move |_| anyhow::bail!("{msg}"));
    }
    if steps.is_empty() {
        done(&want.key, cx);
        return;
    }
    let label = rf_core::history::display_name(&want.folder);
    let key2 = want.key;
    super::start_run(
        RunSpec {
            steps,
            automatic: true,
            label,
            on_finished: Some(Box::new(move |rep, outcome, cx| {
                finish_auto_run(&key2, rep, outcome, attempt, cx);
            })),
        },
        cx,
    );
}

fn finish_auto_run(key: &str, rep: &rf_win::organize::Report, outcome: rf_win::organize::RunOutcome, attempt: u8, cx: &mut App) {
    if !cx.has_global::<Auto>() {
        return;
    }
    let after = cx.global_mut::<Auto>().finish_run(key, rep, outcome, attempt);
    for d in after.delayed {
        retry_later(d.key, d.paths, d.rescan, d.after, d.attempt, cx);
    }
    if after.kick_now {
        kick(key, cx);
    }
}

/// The run is over: whatever arrived meanwhile is looked at next.
fn done(key: &str, cx: &mut App) {
    if !cx.has_global::<Auto>() {
        return;
    }
    let a = cx.global_mut::<Auto>();
    a.running.remove(key);
    if a.pending.get(key).is_some_and(|p| !p.is_empty()) {
        kick(key, cx);
    }
}

/// A look at these files (or, with `rescan`, the whole folder) again after a while: files that were in
/// use or changed a moment ago, or what a capped run left.
fn retry_later(key: String, paths: Vec<PathBuf>, rescan: bool, after: Duration, attempt: u8, cx: &mut App) {
    cx.spawn(async move |cx| {
        cx.background_executor().timer(after).await;
        cx.update(|cx| on_msg(Msg { key, paths, rescan, attempt }, cx));
    })
    .detach();
}

#[cfg(test)]
mod tests {
    // (not `use super::*`: gpui's own `test` attribute would come with it)
    use super::{Auto, Msg, Ordering, Pending, Want, unwatched, wanted, wanted_and_missing};
    use rf_core::organize::store::RulesFile;
    use rf_core::organize::{Action, Condition, FileFact, FileKind, Plan, PlanContext, ProtectedPaths, Rule};
    use std::path::PathBuf;

    fn rule(id: u32, folder: &str, auto: bool, sub: bool) -> Rule {
        Rule {
            id,
            name: format!("r{id}"),
            folder: PathBuf::from(folder),
            subfolders: sub,
            auto,
            conditions: vec![Condition::Extension { list: vec!["jpg".into()] }],
            action: Action::MoveTo { folder: PathBuf::from(r"D:\Resimler") },
            ..Rule::default()
        }
    }

    fn file(auto_enabled: bool, rules: Vec<Rule>) -> RulesFile {
        let mut f = RulesFile { auto_enabled, ..RulesFile::default() };
        for r in rules {
            f.add(r);
        }
        f
    }

    fn prot() -> ProtectedPaths {
        ProtectedPaths { user_profile: Some(PathBuf::from(r"C:\Users\Ali")), windows: Some(PathBuf::from(r"C:\Windows")), ..ProtectedPaths::default() }
    }

    fn pending_move() -> (Auto, RulesFile, Want, u64, Plan) {
        let file = file(true, vec![rule(1, r"C:\Users\Ali\Downloads", true, false)]);
        let protected = prot();
        let want = wanted(&file, &protected, &|_| true).remove(0);
        let mut a = Auto::default();
        a.wants.push(want.clone());
        a.running.insert(want.key.clone());
        let revision = a.rules_revision.load(Ordering::Relaxed);
        let fact = FileFact::new(want.folder.join("a.jpg"), 1, 0, 0, FileKind::Image);
        let ctx = PlanContext::new(0, super::super::classify, &|_| false, &protected);
        let plan = rf_core::organize::plan(&file.rules, &[fact], &ctx);
        assert_eq!(plan.steps.len(), 1);
        (a, file, want, revision, plan)
    }

    #[test]
    fn turning_off_automatic_rules_discards_a_move_planned_before_the_switch() {
        let (mut a, mut file, want, revision, plan) = pending_move();
        file.auto_enabled = false;
        a.rules_changed();
        a.wants.clear();
        assert!(a.accept_plan(&file, &want, revision, plan).is_none());
        assert!(!a.running.contains(&want.key));
    }

    #[test]
    fn changing_the_destination_discards_the_old_move_even_with_the_same_watcher() {
        let (mut a, mut file, want, revision, plan) = pending_move();
        file.rules[0].action = Action::MoveTo { folder: PathBuf::from(r"D:\Other") };
        a.rules_changed();
        assert_eq!(a.wants, wanted(&file, &prot(), &|_| true));
        assert!(a.accept_plan(&file, &want, revision, plan).is_none());
        assert!(!a.running.contains(&want.key));
    }

    #[test]
    fn a_folder_can_run_again_after_its_old_plan_is_discarded() {
        let (mut a, file, want, revision, plan) = pending_move();
        a.wants.clear();
        assert!(a.accept_plan(&file, &want, revision, plan.clone()).is_none());
        a.wants.push(want.clone());
        assert!(a.running.insert(want.key.clone()));
        assert_eq!(a.accept_plan(&file, &want, revision, plan.clone()), Some(plan));
        assert!(a.running.contains(&want.key));
    }

    #[test]
    fn a_wanted_folder_without_a_watcher_is_tried_again() {
        let want = |key: &str| Want { key: key.into(), folder: PathBuf::from(key), tree: false };
        let wants = [want("a"), want("b")];
        assert_eq!(unwatched(&wants, &["a"]), [want("b")]);
        assert!(unwatched(&wants, &["b", "a"]).is_empty());
    }

    #[test]
    fn nothing_is_wanted_unless_the_master_switch_and_an_automatic_rule_say_so() {
        let yes = |_: &std::path::Path| true;
        let rules = vec![rule(1, r"C:\Users\Ali\Downloads", true, false)];
        assert!(wanted(&file(false, rules.clone()), &prot(), &yes).is_empty(), "master switch off");
        assert_eq!(wanted(&file(true, rules), &prot(), &yes).len(), 1);
        assert!(wanted(&file(true, vec![rule(1, r"C:\Users\Ali\Downloads", false, false)]), &prot(), &yes).is_empty(), "no rule runs by itself");
        assert!(wanted(&file(true, vec![]), &prot(), &yes).is_empty());
        let mut off = rule(1, r"C:\Users\Ali\Downloads", true, false);
        off.enabled = false;
        assert!(wanted(&file(true, vec![off]), &prot(), &yes).is_empty(), "a switched-off rule does not watch");
    }

    #[test]
    fn rules_that_cannot_work_do_not_watch() {
        let yes = |_: &std::path::Path| true;
        let f = file(
            true,
            vec![rule(1, r"C:\", true, false), rule(2, r"C:\Windows\Temp", true, false), rule(3, r"C:\Users\Ali", true, false), rule(4, "Downloads", true, false), rule(5, r"C:\Users\Ali\Desktop", true, false)],
        );
        let w = wanted(&f, &prot(), &yes);
        assert_eq!(w.iter().map(|w| w.folder.to_string_lossy().into_owned()).collect::<Vec<_>>(), [r"C:\Users\Ali\Desktop"]);
        // a folder that is not there cannot be watched
        let no = |_: &std::path::Path| false;
        assert!(wanted(&f, &prot(), &no).is_empty());
        // an invalid rule (no destination)
        let mut bad = rule(1, r"C:\Users\Ali\Downloads", true, false);
        bad.action = Action::MoveTo { folder: PathBuf::new() };
        assert!(wanted(&file(true, vec![bad]), &prot(), &yes).is_empty());
    }

    #[test]
    fn one_watcher_per_folder_and_a_tree_when_any_rule_wants_subfolders() {
        let yes = |_: &std::path::Path| true;
        let f = file(
            true,
            vec![
                rule(1, r"C:\Users\Ali\Downloads", true, false),
                rule(2, r"c:\users\ali\downloads\", true, true),
                rule(3, r"D:\Gelen", true, false),
                rule(4, r"D:\Gelen", false, true),
            ],
        );
        let w = wanted(&f, &prot(), &yes);
        assert_eq!(w.len(), 2);
        assert_eq!(w.iter().map(|w| (w.key.as_str(), w.tree)).collect::<Vec<_>>(), [(r"c:\users\ali\downloads", true), (r"d:\gelen", false)]);
    }

    #[test]
    fn a_rule_that_looks_back_in_time_never_watches() {
        use rf_core::organize::{Cmp, TimeField};
        let yes = |_: &std::path::Path| true;
        let age = |cmp| Condition::Age { field: TimeField::Modified, cmp, days: 30 };
        let mut old = rule(1, r"C:\Users\Ali\Downloads", true, false);
        old.conditions = vec![age(Cmp::Greater)];
        // files unpacked or copied in keep their old dates: the watcher must not take them for old files
        assert!(wanted(&file(true, vec![old.clone()]), &prot(), &yes).is_empty());
        let mut fresh = old;
        fresh.conditions = vec![age(Cmp::Less)];
        assert_eq!(wanted(&file(true, vec![fresh]), &prot(), &yes).len(), 1);
    }

    #[test]
    fn a_folder_that_is_gone_is_reported_not_silently_dropped() {
        let no = |_: &std::path::Path| false;
        let f = file(true, vec![rule(7, r"E:\Gelen", true, false), rule(8, r"C:\Windows\Temp", true, false)]);
        let (wants, missing) = wanted_and_missing(&f, &prot(), &no);
        assert!(wants.is_empty());
        // (the protected folder is refused for its own reason, not reported as missing)
        assert_eq!(missing, [(f.rules[0].id, "r7".to_string())]);
        // the master switch off: nothing is said either
        let off = file(false, vec![rule(7, r"E:\Gelen", true, false)]);
        assert_eq!(wanted_and_missing(&off, &prot(), &no), (vec![], vec![]));
    }

    #[test]
    fn pending_files_are_merged() {
        let mut p = Pending::default();
        assert!(p.is_empty());
        p.merge(Msg { key: "k".into(), paths: vec![PathBuf::from("a"), PathBuf::from("b")], rescan: false, attempt: 2 });
        p.merge(Msg { key: "k".into(), paths: vec![PathBuf::from("b"), PathBuf::from("c")], rescan: false, attempt: 0 });
        assert_eq!(p.paths.len(), 3);
        assert_eq!(p.attempt, 2);
        assert!(!p.rescan);
        p.merge(Msg { key: "k".into(), paths: vec![], rescan: true, attempt: 0 });
        assert!(p.rescan && !p.is_empty());
    }

    #[test]
    fn cancelled_capped_automatic_run_schedules_no_follow_up_and_releases_folder() {
        use rf_core::organize::{Dest, Step};
        use rf_win::organize::{AUTO_CAP, Recycler, RunOptions, RunOutcome, run};
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::{Duration, SystemTime, UNIX_EPOCH};

        struct NoBin;
        impl Recycler for NoBin {
            fn can_recycle(&self, _: &std::path::Path) -> bool { false }
            fn recycle(&self, _: &[PathBuf]) -> anyhow::Result<Vec<(PathBuf, PathBuf)>> { Ok(Vec::new()) }
        }

        let base = std::env::temp_dir().join(format!("rf-auto-cancel-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let dest = base.join("hedef");
        std::fs::create_dir_all(&base).unwrap();

        let moved = base.join("f000.jpg");
        std::fs::write(&moved, "x").unwrap();
        let old_ms = std::fs::metadata(&moved).unwrap().modified().unwrap().duration_since(UNIX_EPOCH).unwrap().as_millis() as i64;

        let fresh = base.join("f001.jpg");
        std::fs::write(&fresh, "x").unwrap();
        let future_time = SystemTime::now() + Duration::from_secs(65);
        std::fs::OpenOptions::new().write(true).open(&fresh).unwrap().set_modified(future_time).unwrap();
        let fresh_ms = std::fs::metadata(&fresh).unwrap().modified().unwrap().duration_since(UNIX_EPOCH).unwrap().as_millis() as i64;

        let mut steps = Vec::with_capacity(AUTO_CAP + 1);
        steps.push(Step {
            source: moved.clone(),
            dest: Dest::Move(dest.join("f000.jpg")),
            rule_id: 1,
            rule_name: "r1".into(),
            root: base.clone(),
            subfolders: false,
            size: 1,
            modified_ms: old_ms,
        });
        steps.push(Step {
            source: fresh.clone(),
            dest: Dest::Move(dest.join("f001.jpg")),
            rule_id: 1,
            rule_name: "r1".into(),
            root: base.clone(),
            subfolders: false,
            size: 1,
            modified_ms: fresh_ms,
        });
        for i in 2..=AUTO_CAP {
            let name = format!("f{i:03}.jpg");
            steps.push(Step {
                source: base.join(&name),
                dest: Dest::Move(dest.join(&name)),
                rule_id: 1,
                rule_name: "r1".into(),
                root: base.clone(),
                subfolders: false,
                size: 1,
                modified_ms: old_ms,
            });
        }
        assert_eq!(steps.len(), AUTO_CAP + 1);

        let now_ms = fresh_ms;
        let cancel = AtomicBool::new(false);
        let rep = run(&steps, &RunOptions::automatic(now_ms), &NoBin, &|done, _, _| {
            if done == 1 {
                cancel.store(true, Ordering::Relaxed);
            }
        }, &cancel);

        assert!(rep.cancelled, "run should stop as cancelled after the cancel flag is set");
        assert_eq!(rep.record.count(), 1, "first step should have succeeded before cancellation");
        assert_eq!(rep.deferred_by_cap, 1, "one step should remain deferred beyond AUTO_CAP");
        assert_eq!(rep.retry_later(), [fresh.clone()], "fresh file should be recorded as retryable");

        let outcome = super::super::run_outcome(&rep, !rep.cancelled);
        assert_eq!(outcome, RunOutcome { cancelled: true, completed_count: 1, deferred_by_cap: 1 });

        let key = rf_core::organize::safety::norm(&base);
        let mut a = Auto::default();
        a.running.insert(key.clone());
        a.pending.entry(key.clone()).or_default().merge(Msg {
            key: key.clone(),
            paths: vec![base.join("in_flight.jpg")],
            rescan: false,
            attempt: 0,
        });

        let after = a.finish_run(&key, &rep, outcome, 0);
        assert!(after.delayed.is_empty(), "cancelled run must queue zero deferred rescans and zero delayed retries");
        assert!(!after.kick_now, "cancelled run must not immediately kick another batch");
        assert!(!a.running.contains(&key), "running marker must be released so future events can run");
        assert!(!a.pending.contains_key(&key), "transient pending batch state must be cleared");

        // A genuinely new event later can queue and run normally.
        a.pending.entry(key.clone()).or_default().merge(Msg {
            key: key.clone(),
            paths: vec![base.join("later.jpg")],
            rescan: false,
            attempt: 0,
        });
        assert!(a.pending.get(&key).is_some_and(|p| !p.is_empty()));

        // Contrast: an uncancelled capped run still schedules both retry and continuation rescan.
        let mut uncancelled = rep.clone();
        uncancelled.cancelled = false;
        let ok_outcome = super::super::run_outcome(&uncancelled, true);
        a.running.insert(key.clone());
        let after_ok = a.finish_run(&key, &uncancelled, ok_outcome, 0);
        assert_eq!(after_ok.delayed.len(), 2, "uncancelled run should schedule delayed retry and cap continuation");
        assert!(after_ok.delayed.iter().any(|d| d.rescan && d.after == super::CONTINUE_AFTER));
        assert!(after_ok.delayed.iter().any(|d| !d.rescan && d.after == super::RETRY_AFTER && d.paths == [fresh.clone()]));
        assert!(after_ok.kick_now, "uncancelled run should kick pending work");
        assert!(!a.running.contains(&key));

        let _ = std::fs::remove_dir_all(&base);
    }
}
