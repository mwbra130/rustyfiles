//! Disk usage's Duplicates tab (issue 1378): files with the same content under the folder the Usage tab shows. The search is
//! [`rf_win::duplicates`] (size, then the first 64 KB, then the whole file); it starts only from the button, as it reads files,
//! and closing the tab stops it. The copies to remove are ticked, all but the newest of each group to begin with, and go to the
//! Recycle Bin, never deleted for good: each is checked once more right before (a file changed since it was read is left alone),
//! and nothing goes when a drive's bin would delete instead.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rf_ui::{Icon, IconName as L};
use gpui::*;
use rf_core::format;
use rf_ui::{FluentBuilder as _, h_flex, v_flex};
use rf_win::duplicates::{Dup, DupScan, Outcome, Phase};

use crate::disk_usage::{DiskEvent, DiskUsageView};
use crate::fluent_menu::{self, Item, Menu, MenuIcon};
use crate::t;
use crate::theme::{self, Palette};

const ROW_H: f32 = 30.;

fn unchanged_after_confirmation(
    ticked: Vec<(PathBuf, u64, u64, u64)>,
    unchanged: impl Fn(&Path, u64, u64) -> bool,
) -> (Vec<(PathBuf, u64, u64, u64)>, usize) {
    let (same, changed): (Vec<_>, Vec<_>) = ticked
        .into_iter()
        .partition(|(p, size, modified, _)| unchanged(p, *size, *modified));
    (same, changed.len())
}

enum State {
    /// Before a search (or after a cancelled one).
    Idle,
    Searching { scan: DupScan, folder: PathBuf, started: Instant },
    Done { folder: PathBuf, out: Outcome },
}

/// A line of the results: a group's heading, or one of its files.
#[derive(Clone, Copy)]
enum Row {
    Head(usize),
    File(usize, usize),
}

pub struct DupesView {
    parent: WeakEntity<DiskUsageView>,
    state: State,
    /// Per group, per file: ticked to go to the Recycle Bin.
    ticks: Vec<Vec<bool>>,
    rows: Vec<Row>,
    scroll: UniformListScrollHandle,
    /// One line on what the last action did ("2 files changed since the search and were left alone").
    note: Option<String>,
    /// The ticked files are being checked before the Recycle Bin.
    checking: bool,
    /// Copies of these results went to the Recycle Bin (an empty list then says so, not "none found").
    moved: bool,
    _poll: Option<Task<()>>,
}

impl EventEmitter<DiskEvent> for DupesView {}

impl DupesView {
    pub fn new(parent: WeakEntity<DiskUsageView>) -> Self {
        Self { parent, state: State::Idle, ticks: Vec::new(), rows: Vec::new(), scroll: UniformListScrollHandle::new(), note: None, checking: false, moved: false, _poll: None }
    }

    fn min_bytes(cx: &App) -> u64 {
        cx.global::<crate::settings::Settings>().duplicates_min_mb as u64 * 1024 * 1024
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        let Some((tree, under, folder)) = self.parent.upgrade().and_then(|p| p.read(cx).search_target()) else { return };
        self.state = State::Searching { scan: DupScan::start(tree, under, Self::min_bytes(cx)), folder, started: Instant::now() };
        self.note = None;
        self.moved = false;
        self.ticks.clear();
        self.rows.clear();
        self._poll = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(100)).await;
                let Ok(done) = this.update(cx, |v, cx| {
                    let State::Searching { scan, folder, .. } = &v.state else { return true };
                    let Some(out) = scan.take() else {
                        cx.notify();
                        return false;
                    };
                    let folder = folder.clone();
                    if out.cancelled {
                        v.state = State::Idle;
                        v.note = Some(t!("Arama durduruldu.").to_string());
                    } else {
                        v.ticks = out.groups.iter().map(|g| spare_system(&g.files, keep_newest(&g.files))).collect();
                        v.state = State::Done { folder, out };
                        v.rebuild_rows();
                    }
                    cx.notify();
                    true
                }) else {
                    return;
                };
                if done {
                    return;
                }
            }
        }));
        cx.notify();
    }

    fn cancel(&mut self, cx: &mut Context<Self>) {
        if let State::Searching { scan, .. } = &self.state {
            scan.cancel();
        }
        cx.notify();
    }

    fn rebuild_rows(&mut self) {
        self.rows.clear();
        if let State::Done { out, .. } = &self.state {
            for (gi, g) in out.groups.iter().enumerate() {
                self.rows.push(Row::Head(gi));
                self.rows.extend((0..g.files.len()).map(|fi| Row::File(gi, fi)));
            }
        }
    }

    fn outcome(&self) -> Option<&Outcome> {
        match &self.state {
            State::Done { out, .. } => Some(out),
            _ => None,
        }
    }

    fn toggle(&mut self, gi: usize, fi: usize, cx: &mut Context<Self>) {
        let Some(t) = self.ticks.get_mut(gi) else { return };
        if t[fi] {
            t[fi] = false;
        } else if may_tick(t, fi) {
            t[fi] = true;
        } else {
            self.note = Some(t!("Her dosyanın bir kopyası kalır: sonuncusu işaretlenemez.").to_string());
        }
        cx.notify();
    }

    fn keep_all(&mut self, newest: bool, cx: &mut Context<Self>) {
        if let State::Done { out, .. } = &self.state {
            self.ticks = out
                .groups
                .iter()
                .map(|g| spare_system(&g.files, if newest { keep_newest(&g.files) } else { keep_oldest(&g.files) }))
                .collect();
            self.note = None;
            cx.notify();
        }
    }

    /// Ticks, in every group with a copy in `folder`, all the copies outside it.
    fn keep_in_folder(&mut self, folder: &Path, cx: &mut Context<Self>) {
        if let State::Done { out, .. } = &self.state {
            for (g, t) in out.groups.iter().zip(self.ticks.iter_mut()) {
                if let Some(k) = keep_in(&g.files, folder) {
                    *t = spare_system(&g.files, k);
                }
            }
            self.note = None;
            cx.notify();
        }
    }

    /// The ticked files: (path, size, when it was read as modified, what putting it away frees: nothing for a copy with other
    /// names, as they keep its content).
    fn ticked(&self) -> Vec<(PathBuf, u64, u64, u64)> {
        let Some(out) = self.outcome() else { return Vec::new() };
        out.groups
            .iter()
            .zip(&self.ticks)
            .flat_map(|(g, t)| {
                g.files.iter().zip(t).filter(|(_, on)| **on).map(move |(d, _)| (d.path.clone(), g.size, d.modified, if d.links.is_empty() { g.size } else { 0 }))
            })
            .collect()
    }

    /// The ticked copies to the Recycle Bin: checked again off the interface thread, then asked, then sent the usual way (the
    /// Status Center's card, Ctrl+Z puts them back).
    fn recycle(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ticked = self.ticked();
        if ticked.is_empty() || self.checking {
            return;
        }
        self.checking = true;
        self.note = None;
        cx.notify();
        let window = window.window_handle();
        cx.spawn(async move |this, cx| {
            let checked = cx
                .background_spawn(async move {
                    let (same, changed) = unchanged_after_confirmation(ticked, rf_win::duplicates::unchanged);
                    let paths: Vec<PathBuf> = same.iter().map(|(p, ..)| p.clone()).collect();
                    let bytes: u64 = same.iter().map(|(.., frees)| frees).sum();
                    // (no Recycle Bin on a network share, or one set to delete at once, or too small for these files)
                    let no_bin = paths.iter().any(|p| rf_win::localized::is_network(p)) || rf_win::fastrecycle::bin_refuses_any(&paths);
                    (same, paths, bytes, changed, no_bin)
                })
                .await;
            let _ = this.update(cx, |v, cx| {
                v.checking = false;
                let (same, paths, bytes, changed, no_bin) = checked;
                if changed > 0 {
                    v.note = Some(match changed {
                        1 => t!("1 dosya aramadan sonra değişti, ona dokunulmadı.").to_string(),
                        n => t!("{n} dosya aramadan sonra değişti, onlara dokunulmadı.").replace("{n}", &n.to_string()),
                    });
                }
                cx.notify();
                if paths.is_empty() {
                    return;
                }
                if no_bin {
                    v.note = Some(t!("Hiçbir şey taşınmadı: bu dosyaların bir sürücüsünde Geri Dönüşüm Kutusu yok ya da kutusu onları kalıcı olarak silerdi.").to_string());
                    return;
                }
                let me = cx.entity().downgrade();
                let _ = window.update(cx, |_, window, cx| {
                    let msg = t!("{items} ({size}) Geri Dönüşüm Kutusu'na taşınacak. Her dosyanın bir kopyası yerinde kalır.")
                        .replace("{items}", &crate::i18n::items(paths.len()))
                        .replace("{size}", &format::size(bytes));
                    crate::prompt::show(
                        t!("Kopyalar Geri Dönüşüm Kutusu'na taşınsın mı?"),
                        Some(msg),
                        None,
                        vec![
                            crate::prompt::Button::new(t!("Geri Dönüşüm Kutusu'na taşı"), crate::prompt::Kind::Primary, move |_, _, cx| {
                                let candidates = same.clone();
                                let me = me.clone();
                                cx.spawn(async move |cx| {
                                    let (same, changed) = cx.background_executor().spawn(async move {
                                        unchanged_after_confirmation(candidates, rf_win::duplicates::unchanged)
                                    }).await;
                                    let paths: Vec<PathBuf> = same.iter().map(|(p, ..)| p.clone()).collect();
                                    cx.update(|cx| {
                                        if changed > 0 {
                                            let _ = me.update(cx, |v, cx| {
                                                v.note = Some(match changed {
                                                    1 => t!("1 dosya aramadan sonra değişti, ona dokunulmadı.").to_string(),
                                                    n => t!("{n} dosya aramadan sonra değişti, onlara dokunulmadı.").replace("{n}", &n.to_string()),
                                                });
                                                cx.notify();
                                            });
                                        }
                                        if !paths.is_empty() {
                                            crate::status_center::delete(cx, paths.clone(), false);
                                            let _ = me.update(cx, |v, cx| v.forget(&paths, cx));
                                        }
                                    });
                                }).detach();
                                Ok(())
                            }),
                            crate::prompt::Button::cancel(),
                        ],
                        window,
                        cx,
                    );
                });
            });
        })
        .detach();
    }

    /// Files sent to the Recycle Bin leave their groups; a group with one copy left goes away.
    fn forget(&mut self, gone: &[PathBuf], cx: &mut Context<Self>) {
        let State::Done { out, .. } = &mut self.state else { return };
        let gone: std::collections::HashSet<&Path> = gone.iter().map(PathBuf::as_path).collect();
        let mut ticks = std::mem::take(&mut self.ticks).into_iter();
        let mut kept_ticks = Vec::new();
        out.groups.retain_mut(|g| {
            let t = ticks.next().unwrap_or_default();
            let (files, t): (Vec<Dup>, Vec<bool>) = std::mem::take(&mut g.files).into_iter().zip(t).filter(|(d, _)| !gone.contains(d.path.as_path())).unzip();
            g.files = files;
            if g.files.len() > 1 {
                kept_ticks.push(t);
                true
            } else {
                false
            }
        });
        self.ticks = kept_ticks;
        self.moved = true;
        self.rebuild_rows();
        cx.notify();
    }

    fn file_menu(&mut self, gi: usize, fi: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(d) = self.outcome().and_then(|o| o.groups.get(gi)).and_then(|g| g.files.get(fi)) else { return };
        let path = d.path.clone();
        let folder = path.parent().map(Path::to_path_buf);
        let me = cx.entity().downgrade();
        let mut items = Vec::new();
        {
            let path = path.clone();
            items.push(Item::action(t!("Aç"), MenuIcon::Lucide(L::SquareArrowOutUpRight), move |_, cx| crate::folder_view::open_in_background(path.clone(), cx)));
        }
        {
            let (me, path) = (me.clone(), path.clone());
            items.push(Item::action(t!("Klasörde göster"), MenuIcon::Lucide(L::FolderSearch), move |_, cx| {
                let _ = me.update(cx, |_, cx| cx.emit(DiskEvent::ShowInFolder(path.clone())));
            }));
        }
        if let Some(folder) = folder {
            items.push(Item::action(t!("Bu klasördeki kopyaları sakla"), MenuIcon::Lucide(L::Check), move |_, cx| {
                let _ = me.update(cx, |v, cx| v.keep_in_folder(&folder, cx));
            }));
        }
        fluent_menu::show(Menu { quick: Vec::new(), items }, window.mouse_position(), window, cx);
    }
}

/// The copies one of which is kept: those with other names (hard links) when there are any, as putting one of them away would
/// free nothing (its other names keep the content); all of them otherwise.
fn keepable(files: &[Dup]) -> impl Iterator<Item = (usize, &Dup)> {
    let linked = files.iter().any(|d| !d.links.is_empty());
    files.iter().enumerate().filter(move |(_, d)| !linked || !d.links.is_empty())
}

/// Ticks for a group that keep its newest copy (the first of them on a tie) and tick the others.
pub(crate) fn keep_newest(files: &[Dup]) -> Vec<bool> {
    let keep = keepable(files).max_by(|(i, a), (j, b)| a.modified.cmp(&b.modified).then(j.cmp(i))).map_or(0, |(i, _)| i);
    (0..files.len()).map(|i| i != keep).collect()
}

/// Ticks that keep the oldest copy (the first of them on a tie).
pub(crate) fn keep_oldest(files: &[Dup]) -> Vec<bool> {
    let keep = keepable(files).min_by(|(i, a), (j, b)| a.modified.cmp(&b.modified).then(i.cmp(j))).map_or(0, |(i, _)| i);
    (0..files.len()).map(|i| i != keep).collect()
}

/// Ticks that keep every copy in `folder` (directly in it) and tick the others; `None` when the group has no copy there.
pub(crate) fn keep_in(files: &[Dup], folder: &Path) -> Option<Vec<bool>> {
    let inside: Vec<bool> = files.iter().map(|d| d.path.parent() == Some(folder)).collect();
    inside.iter().any(|&i| i).then(|| inside.iter().map(|&i| !i).collect())
}

/// The ticks with every protected copy left unticked ([`Dup::protected`]: under Windows, Program Files or ProgramData, in the bin,
/// or marked System): Windows and programs keep the same file in several places on purpose (System32 and WinSxS, driver store and
/// the vendor's update cache, each program its own runtime), and a search of C: ticked them for the Recycle Bin (Discord,
/// 2026-12-14: "i see a lot of system32 files selected"; #3251). A group whose copies are all protected has no tick at all, so it
/// is listed and nothing in it goes unless the person ticks it (the last copy still cannot be ticked). Pure.
pub(crate) fn spare_system(files: &[Dup], mut ticks: Vec<bool>) -> Vec<bool> {
    for (d, t) in files.iter().zip(ticks.iter_mut()) {
        if d.protected {
            *t = false;
        }
    }
    ticks
}

/// Whether file `i` may be ticked: never the last unticked copy of a group (one copy always stays).
pub(crate) fn may_tick(ticks: &[bool], i: usize) -> bool {
    ticks.iter().enumerate().any(|(j, &on)| j != i && !on)
}

fn btn(id: &'static str, p: &Palette, label: impl Into<SharedString>, primary: bool, enabled: bool) -> Stateful<Div> {
    div()
        .id(id)
        .h(px(30.))
        .px_3()
        .flex()
        .items_center()
        .rounded(theme::RADIUS_SM)
        .text_sm()
        .whitespace_nowrap()
        .when(primary, |d| d.bg(p.accent).text_color(p.accent_text))
        .when(!primary, |d| d.bg(p.hover).border_1().border_color(p.border).text_color(p.text))
        .when(enabled, |d| d.cursor_pointer().tab_index(0).active(|s| s.opacity(0.8)).when(!primary, |d| d.hover(|s| s.bg(p.pressed))))
        .when(!enabled, |d| d.opacity(0.5))
        .child(label.into())
}

impl Render for DupesView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::for_window(window);
        match &self.state {
            State::Idle => self.render_idle(&p, cx).into_any_element(),
            State::Searching { scan, folder, started } => {
                let pr = scan.progress();
                let (files, files_total) = (pr.files_done.load(std::sync::atomic::Ordering::Relaxed), pr.files_total.load(std::sync::atomic::Ordering::Relaxed));
                let (bytes, bytes_total) = (pr.bytes_done.load(std::sync::atomic::Ordering::Relaxed), pr.bytes_total.load(std::sync::atomic::Ordering::Relaxed));
                let what = match pr.phase() {
                    Phase::Sizes => t!("Boyutlar karşılaştırılıyor…").to_string(),
                    Phase::Starts => t!("{n} dosyanın başı okunuyor…").replace("{n}", &files_total.to_string()),
                    Phase::Whole | Phase::Done => t!("{n} dosya tamamen okunuyor…").replace("{n}", &files_total.to_string()),
                };
                let frac = if bytes_total > 0 { (bytes as f32 / bytes_total as f32).clamp(0., 1.) } else { 0. };
                let detail = format!("{files} / {files_total} · {} / {} · {} s", format::size(bytes), format::size(bytes_total), started.elapsed().as_secs());
                v_flex()
                    .size_full()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .child(Icon::new(L::Copy).size(px(36.)).text_color(p.accent))
                    .child(div().text_color(p.text).child(what))
                    .child(div().text_xs().text_color(p.text_tertiary).child(folder.to_string_lossy().into_owned()))
                    .child(div().w(px(320.)).h(px(4.)).rounded_full().bg(p.pressed).child(div().h_full().rounded_full().bg(p.accent).w(px(320. * frac))))
                    .child(div().text_sm().text_color(p.text_secondary).child(detail))
                    .child(btn("dup-cancel", &p, t!("İptal"), false, true).on_click(cx.listener(|v, _, _, cx| v.cancel(cx))))
                    .into_any_element()
            }
            State::Done { .. } => self.render_done(&p, cx).into_any_element(),
        }
    }
}

impl DupesView {
    fn render_idle(&self, p: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let folder = self.parent.upgrade().and_then(|v| v.read(cx).search_target()).map(|(_, _, f)| f);
        let min = Self::min_bytes(cx);
        let size_line = if min == 0 {
            t!("Her boyuttaki dosya karşılaştırılır (Ayarlar › Dosyalar › Klasör boyutları).").to_string()
        } else {
            t!("{size} altındaki dosyalar dışarıda bırakılır (Ayarlar › Dosyalar › Klasör boyutları).").replace("{size}", &format::size(min))
        };
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap_2()
            .px_6()
            .child(Icon::new(L::Copy).size(px(36.)).text_color(p.accent))
            .child(div().text_color(p.text).child(t!("Aynı içerikteki dosyaları bul")))
            .when_some(folder, |d, f| d.child(div().text_sm().text_color(p.text_secondary).child(f.to_string_lossy().into_owned())))
            .child(div().text_xs().text_color(p.text_tertiary).child(size_line))
            .child(div().text_xs().text_color(p.text_tertiary).child(t!("Karşılaştırmak için dosyalar okunur: büyük bir sürücüde bu biraz sürer.")))
            .when_some(self.note.clone(), |d, n| d.child(div().text_xs().text_color(p.text_secondary).child(n)))
            .child(div().pt_2().child(btn("dup-find", p, t!("Kopyaları bul"), true, true).on_click(cx.listener(|v, _, _, cx| v.start(cx)))))
    }

    fn render_done(&self, p: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let State::Done { out, folder } = &self.state else { unreachable!() };
        let wasted: u64 = out.groups.iter().map(|g| g.wasted()).sum();
        let ticked = self.ticked();
        let ticked_bytes: u64 = ticked.iter().map(|(.., frees)| frees).sum();
        let mut summary = if out.groups.is_empty() && self.moved {
            t!("Kopyalar Geri Dönüşüm Kutusu'na taşındı.").to_string()
        } else if out.groups.is_empty() {
            t!("Kopya bulunamadı.").to_string()
        } else {
            match out.groups.len() {
                1 => t!("Kopyası olan 1 dosya · {size} boşaltılabilir").to_string(),
                n => t!("Kopyası olan {groups} dosya · {size} boşaltılabilir").replace("{groups}", &n.to_string()),
            }
            .replace("{size}", &format::size(wasted))
        };
        if out.skipped > 0 {
            let skipped = match out.skipped {
                1 => t!("1 dosya okunamadı (kullanımda, erişim yok, yalnızca çevrimiçi ya da değişti)").to_string(),
                n => t!("{n} dosya okunamadı (kullanımda, erişim yok, yalnızca çevrimiçi ya da değişti)").replace("{n}", &n.to_string()),
            };
            summary.push_str(&format!("  ·  {skipped}"));
        }
        let can_recycle = !ticked.is_empty() && !self.checking;
        let recycle_label = if ticked.is_empty() {
            t!("Geri Dönüşüm Kutusu'na taşı").to_string()
        } else {
            t!("{n} öğeyi Geri Dönüşüm Kutusu'na taşı ({size})").replace("{n}", &ticked.len().to_string()).replace("{size}", &format::size(ticked_bytes))
        };
        let has = !out.groups.is_empty();
        let bar = h_flex()
            .px_3()
            .py_2()
            .gap_2()
            .items_center()
            .border_b_1()
            .border_color(p.divider)
            .child(v_flex().flex_1().min_w_0().child(div().text_sm().text_color(p.text).child(summary)).child(
                div().text_xs().text_color(p.text_tertiary).overflow_hidden().text_ellipsis().whitespace_nowrap().child(folder.to_string_lossy().into_owned()),
            ))
            .when(has, |d| {
                d.child(btn("dup-newest", p, t!("En yenisini sakla"), false, true).on_click(cx.listener(|v, _, _, cx| v.keep_all(true, cx))))
                    .child(btn("dup-oldest", p, t!("En eskisini sakla"), false, true).on_click(cx.listener(|v, _, _, cx| v.keep_all(false, cx))))
            })
            .child(btn("dup-again", p, t!("Yeniden ara"), false, true).on_click(cx.listener(|v, _, _, cx| v.start(cx))))
            .when(has, |d| {
                d.child(btn("dup-recycle", p, recycle_label, true, can_recycle).when(can_recycle, |b| b.on_click(cx.listener(|v, _, window, cx| v.recycle(window, cx)))))
            });
        let note = self.note.clone().map(|n| div().px_3().py_1().text_xs().text_color(p.text_secondary).border_b_1().border_color(p.divider).child(n));
        let body = if has {
            let pal = p;
            let pal = *pal;
            uniform_list("dup-rows", self.rows.len(), cx.processor(move |v, range: std::ops::Range<usize>, _, cx| v.render_rows(range, &pal, cx)))
                .track_scroll(&self.scroll)
                .flex_1()
                .min_h_0()
                .p_1()
                .into_any_element()
        } else {
            div().flex_1().into_any_element()
        };
        v_flex().size_full().child(bar).children(note).child(body)
    }

    fn render_rows(&mut self, range: std::ops::Range<usize>, p: &Palette, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let Some(out) = self.outcome() else { return Vec::new() };
        range
            .filter_map(|i| {
                let row = *self.rows.get(i)?;
                Some(match row {
                    Row::Head(gi) => {
                        let g = &out.groups[gi];
                        h_flex()
                            .id(("dup-head", i))
                            .w_full()
                            .h(px(ROW_H))
                            .px_2()
                            .gap_2()
                            .items_end()
                            .pb_1()
                            .text_xs()
                            .child(div().font_weight(FontWeight::SEMIBOLD).text_color(p.text).child(format!("{} × {}", format::size(g.size), g.files.len())))
                            .child(div().text_color(p.text_tertiary).child(t!("{size} boşaltılabilir").replace("{size}", &format::size(g.wasted()))))
                            .into_any_element()
                    }
                    Row::File(gi, fi) => {
                        let d = &out.groups[gi].files[fi];
                        let on = self.ticks.get(gi).and_then(|t| t.get(fi)).copied().unwrap_or(false);
                        let name = d.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                        let dir = d.path.parent().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default();
                        let when = format::datetime(format::filetime_to_unix_ms(d.modified));
                        let links = match d.links.len() {
                            0 => None,
                            1 => Some(t!("+1 sabit bağlantı").to_string()),
                            n => Some(t!("+{n} sabit bağlantı").replace("{n}", &n.to_string())),
                        };
                        h_flex()
                            .id(("dup-file", i))
                            .w_full()
                            .h(px(ROW_H))
                            .px_2()
                            .gap_2()
                            .items_center()
                            .rounded(theme::RADIUS_SM)
                            .text_sm()
                            .cursor_pointer()
                            .hover(|s| s.bg(p.hover))
                            .when(on, |d| d.bg(p.selection))
                            .child(
                                div()
                                    .size(px(16.))
                                    .flex_shrink_0()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded(px(4.))
                                    .border_1()
                                    .when(on, |d| d.bg(p.accent).border_color(p.accent).child(Icon::new(L::Check).size(px(11.)).text_color(p.accent_text)))
                                    .when(!on, |d| d.border_color(p.text_tertiary)),
                            )
                            .child(div().flex_shrink_0().max_w(px(260.)).overflow_hidden().text_ellipsis().whitespace_nowrap().text_color(p.text).child(name))
                            .child(div().flex_1().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().text_xs().text_color(p.text_tertiary).child(dir))
                            .children(links.map(|l| div().flex_shrink_0().text_xs().text_color(p.text_tertiary).child(l)))
                            .child(div().flex_shrink_0().text_xs().text_color(p.text_secondary).child(when))
                            .on_click(cx.listener(move |v, ev: &ClickEvent, _, cx| {
                                if ev.click_count() >= 2 {
                                    if let Some(d) = v.outcome().and_then(|o| o.groups.get(gi)).and_then(|g| g.files.get(fi)) {
                                        crate::folder_view::open_in_background(d.path.clone(), cx);
                                    }
                                } else {
                                    v.toggle(gi, fi, cx);
                                }
                            }))
                            .on_mouse_down(MouseButton::Right, cx.listener(move |v, _: &MouseDownEvent, window, cx| v.file_menu(gi, fi, window, cx)))
                            .into_any_element()
                    }
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    // (not `super::*`: gpui's `test` macro would take the place of `#[test]`)
    use super::{keep_in, keep_newest, keep_oldest, may_tick, spare_system, unchanged_after_confirmation};
    use rf_win::duplicates::Dup;
    use std::path::{Path, PathBuf};

    fn dup(path: &str, modified: u64) -> Dup {
        Dup { path: path.into(), modified, links: Vec::new(), protected: false }
    }

    fn guarded(path: &str, modified: u64) -> Dup {
        Dup { protected: true, ..dup(path, modified) }
    }

    #[test]
    fn changed_files_are_rechecked_after_confirmation_before_recycling() {
        let ticked = vec![
            (PathBuf::from("same"), 10, 1, 10),
            (PathBuf::from("changed"), 20, 2, 20),
            (PathBuf::from("replaced"), 30, 3, 30),
        ];
        let (same, changed) = unchanged_after_confirmation(ticked, |p, _, _| p != Path::new("changed") && p != Path::new("replaced"));
        assert_eq!(same, vec![(PathBuf::from("same"), 10, 1, 10)]);
        assert_eq!(changed, 2);
    }

    #[test]
    fn protected_copies_are_never_ticked_by_themselves() {
        let g = vec![guarded(r"C:\Windows\System32\a.dll", 1), guarded(r"C:\Windows\WinSxS\x\a.dll", 3), dup(r"C:\Users\me\a.dll", 2)];
        assert_eq!(spare_system(&g, keep_newest(&g)), vec![false, false, true]);
        // every copy protected: nothing ticked, the group is only listed (#3251)
        let all = vec![guarded(r"C:\Windows\a", 1), guarded(r"C:\ProgramData\a", 2)];
        assert_eq!(spare_system(&all, keep_newest(&all)), vec![false, false]);
        assert_eq!(spare_system(&all, keep_oldest(&all)), vec![false, false]);
        // a protected copy kept as the newest one leaves the plain copy ticked
        let mixed = vec![dup(r"C:\Users\me\a", 1), guarded(r"C:\Program Files\App\a", 2)];
        assert_eq!(spare_system(&mixed, keep_newest(&mixed)), vec![true, false]);
    }

    #[test]
    fn the_newest_or_the_oldest_copy_stays() {
        let g = [dup(r"C:\a\x", 5), dup(r"C:\b\x", 9), dup(r"C:\c\x", 1)];
        assert_eq!(keep_newest(&g), vec![true, false, true]);
        assert_eq!(keep_oldest(&g), vec![true, true, false]);
        // a tie keeps the first of them
        let tie = [dup(r"C:\a\x", 3), dup(r"C:\b\x", 3)];
        assert_eq!(keep_newest(&tie), vec![false, true]);
        assert_eq!(keep_oldest(&tie), vec![false, true]);
    }

    #[test]
    fn a_copy_with_other_names_is_the_one_kept() {
        let mut g = [dup(r"C:\a\x", 5), dup(r"C:\b\x", 9), dup(r"C:\c\x", 1)];
        g[2].links.push(r"C:\d\x".into());
        assert_eq!(keep_newest(&g), vec![true, true, false]);
        assert_eq!(keep_oldest(&g), vec![true, true, false]);
    }

    #[test]
    fn the_copies_in_a_folder_stay() {
        let g = [dup(r"C:\keep\x", 1), dup(r"C:\other\x", 2), dup(r"C:\keep\y", 3)];
        assert_eq!(keep_in(&g, Path::new(r"C:\keep")), Some(vec![false, true, false]));
        // a folder with no copy changes nothing; one only below it is not in it
        assert_eq!(keep_in(&g, Path::new(r"C:\none")), None);
        assert_eq!(keep_in(&g, Path::new(r"C:\")), None);
    }

    #[test]
    fn the_last_copy_cannot_be_ticked() {
        assert!(may_tick(&[false, false], 0));
        assert!(!may_tick(&[false, true], 0));
        assert!(!may_tick(&[true, true, false], 2));
        assert!(may_tick(&[true, false, false], 2));
    }
}
