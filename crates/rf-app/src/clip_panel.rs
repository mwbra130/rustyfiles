//! Clipboard operations for the shared input panel. Each listener gets a fresh store
//! so a delayed read from an old window cannot repopulate a cleared history.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use gpui::{App, Global};
use parking_lot::Mutex;
use rf_core::cliphist::{Kept, Limits, Store};
use rf_win::cliphist::listener::{self, Listener};
use rf_win::cliphist::paste::{self, PasteResult};
use rf_win::winkey::ClipKey;
use crate::settings::Settings;

pub const ROW_H: f32 = 44.;

pub fn page_size(height: f32) -> usize {
    ((height / ROW_H) as usize).max(1)
}

pub fn move_selection(selected: usize, len: usize, key: ClipKey, page: usize) -> usize {
    let last = len.saturating_sub(1);
    match key {
        ClipKey::Up => selected.saturating_sub(1),
        ClipKey::Down => (selected + 1).min(last),
        ClipKey::Home => 0,
        ClipKey::End => last,
        ClipKey::PageUp => selected.saturating_sub(page),
        ClipKey::PageDown => (selected + page).min(last),
        _ => selected.min(last),
    }
}

pub fn visible_rows(selected: usize, len: usize, page: usize, top: usize) -> std::ops::Range<usize> {
    let start = top.min(selected).min(len.saturating_sub(page)).max((selected + 1).saturating_sub(page));
    start..(start + page).min(len)
}

/// What a row says about an entry, before it is turned into words.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Preview {
    Text(String),
    File(String),
    Files(usize),
    Image(Option<(u32, u32)>),
}

/// The row's content for an entry: the first non-empty line of a text with its blanks folded (at most 120 characters), a file's name
/// or how many files, a picture's size.
pub fn preview(kept: &Kept) -> Preview {
    match kept {
        Kept::Text(s) => {
            let line = s.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
            // A long line needs just its prefix even when there are thousands of words.
            let folded = line.split_whitespace().flat_map(|word| std::iter::once(' ').chain(word.chars()));
            Preview::Text(folded.skip(1).take(120).collect())
        }
        Kept::Files { paths, .. } if paths.len() == 1 => {
            Preview::File(paths[0].file_name().map_or_else(|| paths[0].display().to_string(), |n| n.to_string_lossy().into_owned()))
        }
        Kept::Files { paths, .. } => Preview::Files(paths.len()),
        Kept::Image { png_or_dib, is_png } => Preview::Image(image_size(png_or_dib, *is_png)),
    }
}

/// A picture's width and height from the head of its bytes: the PNG's IHDR, or the bitmap's info header.
pub fn image_size(bytes: &[u8], is_png: bool) -> Option<(u32, u32)> {
    if is_png {
        if bytes.len() < 24 || bytes[..8] != [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A] {
            return None;
        }
        let w = u32::from_be_bytes(bytes[16..20].try_into().ok()?);
        let h = u32::from_be_bytes(bytes[20..24].try_into().ok()?);
        return Some((w, h));
    }
    if bytes.len() < 12 {
        return None;
    }
    let w = i32::from_le_bytes(bytes[4..8].try_into().ok()?);
    let h = i32::from_le_bytes(bytes[8..12].try_into().ok()?);
    // (a positive height is bottom-up, a negative one top-down: the picture is as tall either way)
    Some((w.unsigned_abs(), h.unsigned_abs()))
}

/// What a refused paste tells the user, or `None` when nothing needs saying (it was sent, or it failed without a cause to name).
pub fn note_for(result: PasteResult) -> Option<&'static str> {
    match result {
        PasteResult::TargetElevated => Some("elevated"),
        PasteResult::NotForeground | PasteResult::KeysHeld => Some("copied"),
        PasteResult::Sent | PasteResult::Failed => None,
    }
}

/// Where the selected entry stands in `ids`: by its id, so that a copy made while the panel is open (it lands on top and moves every
/// row down) does not move the selection to another entry. An entry that is gone leaves the selection at its old place, held to the
/// list. Pure.
pub fn selected_index(ids: &[u64], selected_id: Option<u64>, fallback: usize) -> usize {
    selected_id.and_then(|id| ids.iter().position(|&i| i == id)).unwrap_or(fallback).min(ids.len().saturating_sub(1))
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

#[derive(Clone)]
pub struct Row {
    pub id: u64,
    pub pinned: bool,
    pub shown: Preview,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Status { Off, Unavailable, Starting, Failed, Ready }

#[derive(Clone, Copy)]
pub enum Edit { Pin(u64), Delete(u64), Clear }

struct Recording {
    listener: Arc<Listener>,
    store: Arc<Mutex<Store>>,
    changes: Arc<AtomicU64>,
    active: Arc<AtomicBool>,
}

impl Global for Recording {}

struct Starting;
impl Global for Starting {}

pub fn listener(cx: &App) -> Option<Arc<Listener>> {
    cx.try_global::<Recording>().map(|r| r.listener.clone())
}

fn wanted(cx: &App) -> bool {
    crate::shell::keylayer::history_enabled(cx)
}

pub fn status(cx: &App) -> Status {
    if !cx.try_global::<Settings>().is_some_and(|s| s.shell_clip_panel) { Status::Off }
    else if !wanted(cx) { Status::Unavailable }
    else if cx.has_global::<Recording>() { Status::Ready }
    else if cx.has_global::<Starting>() { Status::Starting }
    else { Status::Failed }
}

pub fn sync(cx: &mut App) {
    if !wanted(cx) {
        if cx.has_global::<Recording>() {
            crate::emoji_panel::cancel(cx);
            let recording = cx.remove_global::<Recording>();
            recording.active.store(false, Ordering::Release);
            recording.listener.stop();
            cx.background_executor().spawn(async move { recording.store.lock().clear(false); }).detach();
        }
        return;
    }
    if cx.has_global::<Recording>() || cx.has_global::<Starting>() {
        return;
    }
    cx.set_global(Starting);
    cx.spawn(async move |cx| {
        let started = cx.background_executor().spawn(async {
            let store = Arc::new(Mutex::new(Store::new(Limits::default())));
            let changes = Arc::new(AtomicU64::new(1));
            // Startup can time out and a stopped listener can finish a late read.
            // Only a listener accepted by the host may keep a copy.
            let active = Arc::new(AtomicBool::new(false));
            let (items, rev, live) = (Arc::downgrade(&store), changes.clone(), active.clone());
            listener::start(move |kept| {
                let Some(items) = items.upgrade() else { return };
                let mut store = items.lock();
                if live.load(Ordering::Acquire) && store.add(kept, now_ms()).is_some() {
                    rev.fetch_add(1, Ordering::Release);
                }
            }).map(|listener| Recording { listener: Arc::new(listener), store, changes, active })
        }).await;
        cx.update(|cx| {
            cx.remove_global::<Starting>();
            match started {
                Ok(recording) if wanted(cx) => {
                    recording.active.store(true, Ordering::Release);
                    cx.set_global(recording);
                }
                Ok(recording) => recording.listener.stop(),
                Err(e) => log::warn!("clipboard history: the listener could not start: {e:#}"),
            }
            crate::shell::keylayer::history_changed(cx);
        });
    }).detach();
}

pub fn revision(cx: &App) -> u64 {
    cx.try_global::<Recording>().map_or(0, |r| r.changes.load(Ordering::Acquire))
}

/// Only previews cross to the view. Even a single text entry can be a megabyte.
pub fn snapshot(cx: &App) -> Option<gpui::Task<Vec<Row>>> {
    let store = cx.try_global::<Recording>()?.store.clone();
    Some(cx.background_executor().spawn(async move {
        store.lock().entries().map(|e| Row { id: e.id, pinned: e.pinned, shown: preview(&e.kept) }).collect()
    }))
}

pub fn edit(edit: Edit, cx: &App) {
    let Some(r) = cx.try_global::<Recording>() else { return };
    let (store, changes) = (r.store.clone(), r.changes.clone());
    cx.background_executor().spawn(async move {
        let mut store = store.lock();
        match edit {
            Edit::Pin(id) => { store.toggle_pin(id); }
            Edit::Delete(id) => { store.remove(id); }
            Edit::Clear => store.clear(true),
        }
        changes.fetch_add(1, Ordering::Release);
    }).detach();
}

pub fn paste_entry(id: u64, target: isize, cx: &App) -> Option<gpui::Task<PasteResult>> {
    let r = cx.try_global::<Recording>()?;
    let (store, listener) = (r.store.clone(), r.listener.clone());
    Some(cx.background_executor().spawn(async move {
        let Some(entry) = store.lock().get(id).cloned() else { return PasteResult::Failed };
        paste::paste(&entry.kept, target, &listener)
    }))
}

#[cfg(test)]
mod tests {
    // (explicit names: `super::*` would bring the toolkit's own `test` attribute along and shadow the standard one)
    use super::{ClipKey, Kept, Preview, page_size, image_size, move_selection, note_for, preview, selected_index, visible_rows};
    use rf_win::cliphist::paste::PasteResult;
    use std::path::PathBuf;

    #[test]
    fn the_selection_stays_on_its_entry_when_the_list_moves() {
        // entry 7 is selected at place 1; something is copied and lands on top: the selection is still entry 7, now at place 2
        assert_eq!(selected_index(&[9, 7, 5], Some(7), 1), 1);
        assert_eq!(selected_index(&[11, 9, 7, 5], Some(7), 1), 2);
        // the selected entry is gone (deleted, or pushed out): the place it had, held to the list
        assert_eq!(selected_index(&[9, 5], Some(7), 1), 1);
        assert_eq!(selected_index(&[9], Some(7), 3), 0);
        assert_eq!(selected_index(&[], Some(7), 3), 0);
        assert_eq!(selected_index(&[9, 5], None, 0), 0);
    }

    #[test]
    fn the_page_fits_below_the_tabs_at_both_sizes() {
        assert_eq!(page_size(432. - 16. - 40. - 24.), 8);
        assert_eq!(page_size(232. - 16. - 40. - 24.), 3);
        assert_eq!(visible_rows(3, 12, 3, 1), 1..4);
        assert_eq!(visible_rows(1, 12, 3, 3), 1..4);
        for page in 1..=8 {
            for len in 1..=50 {
                for sel in 0..len {
                    let rows = visible_rows(sel, len, page, 5);
                    assert_eq!(rows.len(), page.min(len));
                    assert!(rows.contains(&sel) && rows.end <= len);
                }
            }
        }
    }

    #[test]
    fn up_and_down_stop_at_the_ends_and_home_end_and_pages_jump() {
        assert_eq!(move_selection(0, 5, ClipKey::Up, 8), 0);
        assert_eq!(move_selection(4, 5, ClipKey::Down, 8), 4);
        assert_eq!(move_selection(2, 5, ClipKey::Down, 8), 3);
        assert_eq!(move_selection(2, 5, ClipKey::Home, 8), 0);
        assert_eq!(move_selection(2, 5, ClipKey::End, 8), 4);
        assert_eq!(move_selection(3, 30, ClipKey::PageDown, 3), 6);
        assert_eq!(move_selection(28, 30, ClipKey::PageDown, 8), 29);
        assert_eq!(move_selection(3, 30, ClipKey::PageUp, 8), 0);
        assert_eq!(move_selection(0, 0, ClipKey::Down, 8), 0);
    }

    #[test]
    fn a_text_row_is_its_first_line_folded_and_cut() {
        assert_eq!(preview(&Kept::Text("\n  hello   big\tworld \nsecond".into())), Preview::Text("hello big world".into()));
        let long = "x".repeat(500);
        assert_eq!(preview(&Kept::Text(long)), Preview::Text("x".repeat(120)));
    }

    #[test]
    fn a_file_row_is_the_name_or_the_count() {
        let one = Kept::Files { paths: vec![PathBuf::from(r"C:\a\report.pdf")], move_: false };
        assert_eq!(preview(&one), Preview::File("report.pdf".into()));
        let many = Kept::Files { paths: vec![PathBuf::from("a"), PathBuf::from("b"), PathBuf::from("c")], move_: true };
        assert_eq!(preview(&many), Preview::Files(3));
    }

    #[test]
    fn a_picture_row_reads_its_size_from_the_head_of_the_bytes() {
        let mut png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 13, b'I', b'H', b'D', b'R'];
        png.extend_from_slice(&640u32.to_be_bytes());
        png.extend_from_slice(&480u32.to_be_bytes());
        assert_eq!(image_size(&png, true), Some((640, 480)));
        assert_eq!(image_size(&png[..10], true), None);
        let mut dib = vec![0u8; 40];
        dib[0] = 40;
        dib[4..8].copy_from_slice(&320i32.to_le_bytes());
        dib[8..12].copy_from_slice(&(-200i32).to_le_bytes());
        assert_eq!(image_size(&dib, false), Some((320, 200)), "a top-down bitmap has a negative height");
        assert_eq!(preview(&Kept::Image { png_or_dib: png, is_png: true }), Preview::Image(Some((640, 480))));
    }

    #[test]
    fn only_a_refused_paste_says_something() {
        assert_eq!(note_for(PasteResult::Sent), None);
        assert_eq!(note_for(PasteResult::Failed), None);
        assert_eq!(note_for(PasteResult::TargetElevated), Some("elevated"));
        assert_eq!(note_for(PasteResult::KeysHeld), Some("copied"));
        assert_eq!(note_for(PasteResult::NotForeground), Some("copied"));
    }
}
