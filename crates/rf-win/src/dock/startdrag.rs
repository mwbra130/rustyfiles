//! Drag and drop in the Start panel: the rules. Pure, except the few functions that say they read the disk or ask the shell (and
//! they are for a worker thread). The view that puts them on the screen is `rf-app/src/dock/start_drag.rs`.
//!
//! WHAT CAN BE PICKED UP ([`Item`]):
//! * a PINNED APP (a tile of "Sabitlenenler"): dragged inside the grid it is reordered; let go over the dock's middle island it is
//!   added to the dock's own pins; taken out of the panel anywhere else it becomes a real file drag of the app's Start-menu shortcut
//!   (only an app that has one: a packaged app has no such file and cannot be dropped anywhere but on the dock).
//! * an APP OF "TÜMÜ" (a row of the all-apps list): the same, without the grid.
//! * a RECOMMENDED FILE (an entry of "Önerilenler"): a real file drag from the first moment the press has moved, so that it can be
//!   dropped into any program, a folder window or the desktop. The target decides what a drop means; nothing here moves a file.
//!
//! A press that does not move more than the system's drag distance stays a click ([`moved_enough`]).
//!
//! WHAT IS NOT BUILT: dropping at a CHOSEN PLACE among the dock's icons (a drop on the island appends to the end of the dock's pinned
//! part), a drag from a result of the search, and moving a pin to another PAGE of the grid (the drop slots are the cells of the page on
//! the screen).

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

use super::layout::Rect;
use super::model::{DockApp, IconSource, Launch, PinnedApp, looks_packaged};
use super::ownpins::{OwnPin, PinFile};
use super::startpins::Pin;
use crate::apps::App;

// ---------------------------------------------------------------- click or drag

/// How far the pointer must move from the press before it is a drag: Windows' own drag distance (`SM_CXDRAG`, `SM_CYDRAG`, 4 px by
/// default, in device px), at least 1.
pub fn drag_distance() -> (i32, i32) {
    use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXDRAG, SM_CYDRAG};
    let (x, y) = unsafe { (GetSystemMetrics(SM_CXDRAG), GetSystemMetrics(SM_CYDRAG)) };
    (x.max(1), y.max(1))
}

/// Whether a press that has moved by (`dx`, `dy`) is a drag and not a click. `limit` is the drag distance in the same unit as the
/// movement. MORE than the distance in either direction, as Windows' own rectangle around the press is meant.
pub fn moved_enough(dx: f32, dy: f32, limit: (f32, f32)) -> bool {
    dx.abs() > limit.0 || dy.abs() > limit.1
}

/// Whether a drag that has lost its pointer should end. A drag normally ends with the release or with a move that has no button down;
/// this is the backstop for a pointer that went elsewhere (another window took the capture) and for which neither came. It looks at the
/// left button from time to time and calls the pointer lost only when the button looks up several looks in a row AND no mouse event has
/// been heard for a while. The second condition matters for touch, pen and remote input: they send mouse messages without setting the
/// physical button state that the look reads, so while their events keep coming the events decide, not the look.
#[derive(Clone, Copy, Debug, Default)]
pub struct LostPointer {
    looks: u8,
}

impl LostPointer {
    /// Looks in a row at a button that is up before the pointer is called lost.
    pub const LOOKS: u8 = 3;
    /// How long no mouse event may have been heard (ms) before a button that looks up counts.
    pub const QUIET_MS: u64 = 400;

    /// One look. `down`: the left button is down now. `quiet_ms`: how long ago the last mouse event of the drag was heard. True: lost.
    pub fn look(&mut self, down: bool, quiet_ms: u64) -> bool {
        if down || quiet_ms < Self::QUIET_MS {
            self.looks = 0;
            return false;
        }
        self.looks = self.looks.saturating_add(1);
        self.looks >= Self::LOOKS
    }
}

/// Whether the click that follows a press may do its work. The release that ends a drag is also a click on whatever lies under it and
/// must do nothing; a new press forgets the last drag's silenced click, so that the next real click works.
#[derive(Clone, Copy, Debug, Default)]
pub struct ClickGate {
    silenced: bool,
}

impl ClickGate {
    /// A drag ended (dropped, cancelled or handed over): the release that comes is not a click.
    pub fn drag_ended(&mut self) {
        self.silenced = true;
    }

    /// A new primary press.
    pub fn pressed(&mut self) {
        self.silenced = false;
    }

    /// A click arrived: whether it may act. A silenced click is used up by this call.
    pub fn allow(&mut self) -> bool {
        !std::mem::take(&mut self.silenced)
    }
}

// ---------------------------------------------------------------- what is picked up, and where it is

/// What was picked up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Item {
    /// A tile of the pinned grid.
    Pinned,
    /// A row of the all-apps list.
    Listed,
    /// An entry of "Önerilenler" (a file).
    Recommended,
    /// A folder of the pinned grid (issue 88): it moves in the grid and goes nowhere else.
    Folder,
    /// An app inside an open folder of the pinned grid (issue 3990): it reorders inside the folder and leaves it when dropped outside
    /// the folder's card.
    FolderApp,
}

/// The pinned grid as it stands on the screen: the cells of the page that is shown. Panel pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Grid {
    /// The top left corner of the first cell.
    pub origin: (f32, f32),
    /// One cell's width and height.
    pub cell: (f32, f32),
    pub cols: usize,
    pub rows: usize,
    /// The index (among the pins that are shown) of the first tile of this page, and how many tiles the page has.
    pub first: usize,
    pub count: usize,
}

impl Grid {
    /// The drop slot under a point: the index among the shown pins of the tile whose cell it is over; a cell beyond the last tile (the
    /// empty end of the last row) is the last tile's slot, so a drop there means "last". `None` outside the grid's rectangle.
    pub fn slot_at(&self, p: (f32, f32)) -> Option<usize> {
        if self.count == 0 || self.cols == 0 || self.cell.0 <= 0.0 || self.cell.1 <= 0.0 {
            return None;
        }
        let (x, y) = (p.0 - self.origin.0, p.1 - self.origin.1);
        if x < 0.0 || y < 0.0 || x >= self.cell.0 * self.cols as f32 || y >= self.cell.1 * self.rows as f32 {
            return None;
        }
        let (col, row) = ((x / self.cell.0) as usize, (y / self.cell.1) as usize);
        Some(self.first + (row * self.cols + col).min(self.count - 1))
    }

    /// The slot of the cell whose middle the point is in (where a held app is dropped ON the tile drawn there, issue 88, and not between
    /// tiles): the middle half across and the icon's part of the height. `None` near the edges and beyond the last tile.
    pub fn middle_at(&self, p: (f32, f32)) -> Option<usize> {
        if self.count == 0 || self.cols == 0 || self.cell.0 <= 0.0 || self.cell.1 <= 0.0 {
            return None;
        }
        let (x, y) = (p.0 - self.origin.0, p.1 - self.origin.1);
        if x < 0.0 || y < 0.0 {
            return None;
        }
        let (col, row) = ((x / self.cell.0) as usize, (y / self.cell.1) as usize);
        let (fx, fy) = (x / self.cell.0 - col as f32, y / self.cell.1 - row as f32);
        let cell = row * self.cols + col;
        (col < self.cols && row < self.rows && cell < self.count && (0.22..=0.78).contains(&fx) && (0.06..=0.66).contains(&fy)).then_some(self.first + cell)
    }

    /// The cell (column, row) of the tile at page position `local`, in cells.
    pub fn cell_of(&self, local: usize) -> (f32, f32) {
        let cols = self.cols.max(1);
        ((local % cols) as f32, (local / cols) as f32)
    }
}

/// Where the pointer is during a drag.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Where {
    /// Over a cell of the pinned grid: the slot (an index among the shown pins).
    Grid(usize),
    /// In the panel, not over the grid.
    Panel,
    /// Over the dock's middle island.
    Island,
    /// Over the dock's left island (Start, search): an app let go there becomes one of that island's own launchers.
    LeftIsland,
    /// Anywhere else.
    Outside,
}

/// What [`where_is`] needs to know.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Scene {
    /// The panel window's size, panel pixels.
    pub viewport: (f32, f32),
    /// The grid, when the home page is shown.
    pub grid: Option<Grid>,
    /// The dock's middle island, screen device px.
    pub island: Option<Rect>,
    /// The dock's left island, screen device px.
    pub left: Option<Rect>,
}

/// Where the pointer is. `panel` is the pointer in panel pixels (they run on outside the window while the window holds the mouse),
/// `screen` the same pointer in screen device px. The panel wins over the island where they overlap (they do not on a real screen).
pub fn where_is(panel: (f32, f32), screen: (i32, i32), scene: &Scene) -> Where {
    let inside = panel.0 >= 0.0 && panel.1 >= 0.0 && panel.0 < scene.viewport.0 && panel.1 < scene.viewport.1;
    if inside {
        return scene.grid.and_then(|g| g.slot_at(panel)).map_or(Where::Panel, Where::Grid);
    }
    if scene.island.is_some_and(|r| r.contains(screen.0, screen.1)) {
        return Where::Island;
    }
    if scene.left.is_some_and(|r| r.contains(screen.0, screen.1)) {
        return Where::LeftIsland;
    }
    Where::Outside
}

/// Where the pointer is during a drag of an app inside an open folder (issue 3990): over a cell of the folder's grid, elsewhere inside
/// the folder's card (`card` is `(x, y, width, height)` in panel pixels), or outside the card (letting go there takes the app out).
pub fn where_in_folder(panel: (f32, f32), card: (f32, f32, f32, f32), grid: Option<Grid>) -> Where {
    if let Some(slot) = grid.and_then(|g| g.slot_at(panel)) {
        return Where::Grid(slot);
    }
    let in_card = panel.0 >= card.0 && panel.1 >= card.1 && panel.0 < card.0 + card.2 && panel.1 < card.1 + card.3;
    if in_card { Where::Panel } else { Where::Outside }
}

/// What letting go does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Drop {
    /// The pin goes to this slot of the grid.
    Reorder { to: usize },
    /// The app is taken out of its open folder (issue 3990).
    TakeOutOfFolder,
    /// The app is added to the dock's own pins (at the end of the pinned part).
    PinToDock,
    /// The app becomes a launcher of the dock's left island (at the end of that island's own list).
    PinToLeft,
    /// A real file drag starts (an app's shortcut, a recommended file): the target decides.
    HandToSystem,
    /// Everything stays as it was.
    Nothing,
    /// There is no such drop, and the pointer says so.
    NotAllowed,
}

/// What each kind of item may be dropped on. `from` is the pin's own slot (for a pinned app); `system_ok` is whether the item can
/// become a file drag (an app with a shortcut file in the Start menu's folders; a recommended file always).
pub fn drop_for(item: Item, at: Where, from: Option<usize>, system_ok: bool) -> Drop {
    match (item, at) {
        // a file is a real drag from the first moment
        (Item::Recommended, _) => Drop::HandToSystem,
        (Item::Pinned | Item::Folder, Where::Grid(slot)) => if from == Some(slot) { Drop::Nothing } else { Drop::Reorder { to: slot } },
        (Item::FolderApp, Where::Grid(slot)) => if from == Some(slot) { Drop::Nothing } else { Drop::Reorder { to: slot } },
        (Item::FolderApp, Where::Panel) => Drop::Nothing,
        (Item::FolderApp, Where::Island | Where::LeftIsland | Where::Outside) => Drop::TakeOutOfFolder,
        (Item::Folder, Where::Island | Where::LeftIsland | Where::Outside) => Drop::NotAllowed,
        (Item::Listed, Where::Grid(_)) | (_, Where::Panel) => Drop::Nothing,
        (_, Where::Island) => Drop::PinToDock,
        (_, Where::LeftIsland) => Drop::PinToLeft,
        (_, Where::Outside) => if system_ok { Drop::HandToSystem } else { Drop::NotAllowed },
    }
}

/// Whether a point (screen device px; `None` when the pointer could not be read) is over the dock's middle island. For a drag the
/// SYSTEM runs (an app's shortcut taken out of the panel): the island is lit while the pointer is over it, and a drop that ends there is
/// a drop on the dock.
pub fn dropped_on_island(at: Option<(i32, i32)>, island: Option<Rect>) -> bool {
    at.zip(island).is_some_and(|((x, y), r)| r.contains(x, y))
}

/// Whether the window under the pointer (its top-level window) is the island's own. The island's rectangle alone is not enough for a
/// drop the SYSTEM ran: where the island is thin or its window has a region, a point inside the rectangle may belong to another
/// program's window, which then received the file; the app must not be pinned as well. `None` on either side is "no".
pub fn is_island_window(window_at: Option<isize>, island: Option<isize>) -> bool {
    matches!((window_at, island), (Some(w), Some(i)) if w == i)
}

/// What the pointer and the dock show while an item is over a place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Feedback {
    /// The ordinary pointer.
    Plain,
    /// The dock's middle island takes the drop: it is highlighted.
    DockTakes,
    /// The "cannot be dropped here" pointer.
    NotAllowed,
}

pub fn feedback(item: Item, at: Where, from: Option<usize>, system_ok: bool) -> Feedback {
    match drop_for(item, at, from, system_ok) {
        Drop::PinToDock => Feedback::DockTakes,
        Drop::NotAllowed => Feedback::NotAllowed,
        _ => Feedback::Plain,
    }
}

// ---------------------------------------------------------------- the order of the pins

/// The order of `len` tiles after the tile `from` is dropped at slot `to`: `order[cell]` is the tile (by its old position) that stands
/// in that cell. The others make room: those between shift by one place. An out-of-range `from` or `to` is the last place, nothing at
/// all for an empty list.
pub fn move_to(len: usize, from: usize, to: usize) -> Vec<usize> {
    let mut order: Vec<usize> = (0..len).collect();
    if len == 0 || from >= len {
        return order;
    }
    let to = to.min(len - 1);
    let tile = order.remove(from);
    order.insert(to, tile);
    order
}

/// The cells the tiles stand in while the tile `from` is held over slot `over` (`None`: not over the grid, nothing makes room):
/// `cells[tile]` is the tile's cell. The held tile's own entry is the cell it would land in.
pub fn cells_while_held(len: usize, from: usize, over: Option<usize>) -> Vec<usize> {
    let order = match over {
        Some(to) => move_to(len, from, to),
        None => (0..len).collect(),
    };
    let mut cells = vec![0; len];
    for (cell, &tile) in order.iter().enumerate() {
        cells[tile] = cell;
    }
    cells
}

/// The tile drawn in `cell` while the tile `from` is held over slot `over` (as [`cells_while_held`]); `None` for the held tile's own
/// cell, where nothing else stands.
pub fn tile_in_cell(len: usize, from: usize, over: Option<usize>, cell: usize) -> Option<usize> {
    cells_while_held(len, from, over).iter().position(|&c| c == cell).filter(|&t| t != from)
}

/// The slot of a shown pin as a position on the page that is on the screen (`first`: the first slot of the page, `count`: its tiles).
/// `None` for a pin of another page.
pub fn local_slot(slot: usize, first: usize, count: usize) -> Option<usize> {
    slot.checked_sub(first).filter(|l| *l < count)
}

/// A drop slot as a position on the page, kept inside it (a slot of an earlier page is the first tile, of a later one the last).
pub fn clamped_local_slot(slot: usize, first: usize, count: usize) -> usize {
    slot.saturating_sub(first).min(count.saturating_sub(1))
}

/// The positions in the pin file of the pins whose app is among `apps`: the pins the panel shows, in the file's order. The same
/// choice as `PinFile::resolve` makes for the grid, so a slot of the grid is an index into this list.
pub fn shown_in(file: &super::startpins::PinFile, apps: &[App]) -> Vec<usize> {
    shown_positions(&file.pins, |p| apps.iter().any(|a| super::startpins::same_id(&a.id, &p.id)))
}

/// The positions in the pin file of the pins that are shown (those whose app is installed), in the file's order.
pub fn shown_positions(pins: &[Pin], installed: impl Fn(&Pin) -> bool) -> Vec<usize> {
    pins.iter().enumerate().filter(|(_, p)| installed(p)).map(|(i, _)| i).collect()
}

/// The new order of the pin FILE after the shown pin `from` is dropped at the shown slot `to`: `new[i]` is the old position of the pin
/// that now stands at `i`. The shown pins change places among the places they occupy; a pin of an app that is not installed (kept in
/// the file, not shown) stays exactly where it was.
pub fn apply_move(file_len: usize, shown: &[usize], from: usize, to: usize) -> Vec<usize> {
    let mut out: Vec<usize> = (0..file_len).collect();
    if from >= shown.len() {
        return out;
    }
    let order = move_to(shown.len(), from, to);
    for (cell, &tile) in order.iter().enumerate() {
        if let (Some(&place), Some(&old)) = (shown.get(cell), shown.get(tile))
            && place < file_len
            && old < file_len
        {
            out[place] = old;
        }
    }
    out
}

// ---------------------------------------------------------------- folders (issue 88)

/// The tiles of the pinned grid: each a list of positions in the pin FILE (of shown pins), one for an app, several for a folder.
/// A folder's tile stands where its first pin stands; the folder's other pins join it wherever they are in the file.
pub fn tiles(pins: &[Pin], shown: &[usize]) -> Vec<Vec<usize>> {
    let mut out: Vec<Vec<usize>> = Vec::new();
    let mut folder_tile: Vec<(String, usize)> = Vec::new();
    for &p in shown {
        match pins.get(p).and_then(|pin| pin.folder.clone()) {
            Some(name) => match folder_tile.iter().find(|(n, _)| *n == name) {
                Some(&(_, t)) => out[t].push(p),
                None => {
                    folder_tile.push((name, out.len()));
                    out.push(vec![p]);
                }
            },
            None => out.push(vec![p]),
        }
    }
    out
}

/// The new order of the pin FILE after tile `from` is dropped at tile slot `to`: the shown pins take the places shown pins had, tile
/// after tile (a folder's pins together), and a pin that is not shown stays exactly where it was. As [`apply_move`] with tiles.
pub fn apply_tile_move(file_len: usize, tiles: &[Vec<usize>], from: usize, to: usize) -> Vec<usize> {
    let mut out: Vec<usize> = (0..file_len).collect();
    if from >= tiles.len() {
        return out;
    }
    let order = move_to(tiles.len(), from, to);
    let mut places: Vec<usize> = tiles.iter().flatten().copied().collect();
    places.sort_unstable();
    let members: Vec<usize> = order.iter().flat_map(|&t| tiles[t].iter().copied()).collect();
    for (&place, &old) in places.iter().zip(&members) {
        if place < file_len && old < file_len {
            out[place] = old;
        }
    }
    out
}

/// The new order of the pin FILE after app `from` inside folder tile `folder_tile` is dropped at slot `to` of that folder (issue
/// 3990). The folder's shown pins trade places among the file positions they already occupy, so the folder stays in its grid slot and
/// uninstalled pins or other tiles stay untouched.
pub fn apply_folder_move(file_len: usize, tiles: &[Vec<usize>], folder_tile: usize, from: usize, to: usize) -> Vec<usize> {
    let Some(members) = tiles.get(folder_tile) else {
        return (0..file_len).collect();
    };
    apply_move(file_len, members, from, to)
}

/// A folder name not taken by any pin: "Klasör" ("Folder"), then "Klasör 2", "Klasör 3" ... (`base` is the word in the user's language).
pub fn fresh_folder_name(pins: &[Pin], base: &str) -> String {
    let taken = |n: &str| pins.iter().any(|p| p.folder.as_deref() == Some(n));
    if !taken(base) {
        return base.to_string();
    }
    (2..).map(|i| format!("{base} {i}")).find(|n| !taken(n)).unwrap_or_else(|| base.to_string())
}

/// Puts the pins of tile `from` into tile `onto`'s folder (a new one named `new_name` when `onto` is a single app). Nothing happens
/// for a tile dropped on itself or out of range, or for a folder dropped on something (a folder is moved, not nested).
pub fn group_onto(pins: &mut Vec<Pin>, tiles: &[Vec<usize>], from: usize, onto: usize, new_name: &str) -> bool {
    if from == onto || from >= tiles.len() || onto >= tiles.len() || tiles[from].len() != 1 {
        return false;
    }
    let target = tiles[onto][0];
    let name = match pins.get(target).and_then(|p| p.folder.clone()) {
        Some(n) => n,
        None => {
            if let Some(p) = pins.get_mut(target) {
                p.folder = Some(new_name.to_string());
            }
            new_name.to_string()
        }
    };
    let moved = tiles[from][0];
    if let Some(p) = pins.get_mut(moved) {
        p.folder = Some(name);
    }
    // the folder stands where its first pin stands: the app joins it at its end, so the folder stays where the tile it was dropped on was
    let last = tiles[onto].iter().copied().max().unwrap_or(target);
    move_pin_after(pins, moved, last);
    true
}

/// Moves the pin at `pos` to just after the pin at `after` (positions in the file before the move).
fn move_pin_after(pins: &mut Vec<Pin>, pos: usize, after: usize) {
    if pos >= pins.len() || after >= pins.len() || pos == after {
        return;
    }
    let pin = pins.remove(pos);
    let at = if pos < after { after } else { after + 1 };
    pins.insert(at.min(pins.len()), pin);
}

/// Clears the folder of every pin that is the only one left in its folder (after an unpin).
pub fn tidy_folders(pins: &mut [Pin]) {
    let names: Vec<Option<String>> = pins.iter().map(|p| p.folder.clone()).collect();
    for p in pins.iter_mut() {
        if let Some(n) = &p.folder
            && names.iter().filter(|m| m.as_deref() == Some(n.as_str())).count() < 2
        {
            p.folder = None;
        }
    }
}

/// Takes the pin at file position `pos` out of its folder: it stands right after the folder. A folder left with one pin is no folder
/// any more.
pub fn take_out_of_folder(pins: &mut Vec<Pin>, pos: usize) {
    let Some(name) = pins.get_mut(pos).and_then(|p| p.folder.take()) else { return };
    let left: Vec<usize> = pins.iter().enumerate().filter(|(_, p)| p.folder.as_deref() == Some(name.as_str())).map(|(i, _)| i).collect();
    if let Some(&last) = left.last() {
        move_pin_after(pins, pos, last);
    }
    tidy_folders(pins);
}

/// Renames a folder (a name nobody else has; an empty name keeps the old one). True when something changed.
pub fn rename_folder(pins: &mut [Pin], old: &str, new: &str) -> bool {
    let new = new.trim();
    if new.is_empty() || new == old || pins.iter().any(|p| p.folder.as_deref() == Some(new)) {
        return false;
    }
    let mut any = false;
    for p in pins.iter_mut().filter(|p| p.folder.as_deref() == Some(old)) {
        p.folder = Some(new.to_string());
        any = true;
    }
    any
}

/// The pins in a new order (`perm` from [`apply_move`]). A permutation that is not one (a wrong length, a repeat) changes nothing.
pub fn permuted(pins: &[Pin], perm: &[usize]) -> Vec<Pin> {
    let mut seen = vec![false; pins.len()];
    let ok = perm.len() == pins.len()
        && perm.iter().all(|&i| {
            let fresh = i < seen.len() && !seen[i];
            if fresh {
                seen[i] = true;
            }
            fresh
        });
    if !ok {
        return pins.to_vec();
    }
    perm.iter().map(|&i| pins[i].clone()).collect()
}

// ---------------------------------------------------------------- the slide

/// How long the other tiles take to make room.
pub const SLIDE_MS: u32 = 120;

#[derive(Clone, Copy, Debug, PartialEq)]
struct Slide {
    from: (f32, f32),
    to: (f32, f32),
    started_ms: u64,
}

/// The tiles' places while they slide: each goes from where it is drawn to its new cell as the dock's spring (`spring::curve`)
/// over [`SLIDE_MS`] (at once when the animations are off); a new target in the middle of a slide starts from where the tile is, so
/// nothing jumps. At rest nothing is asked of it: `settled` is true and no frame is wanted.
#[derive(Clone, Debug, PartialEq)]
pub struct Slides {
    tiles: Vec<Slide>,
    duration_ms: u32,
}

impl Slides {
    /// Every tile at rest in its cell. `duration_ms` is [`SLIDE_MS`], or 0 for no animation.
    pub fn at_rest(cells: &[(f32, f32)], duration_ms: u32) -> Slides {
        Slides { tiles: cells.iter().map(|&c| Slide { from: c, to: c, started_ms: 0 }).collect(), duration_ms }
    }

    fn pos_of(&self, s: &Slide, now_ms: u64) -> (f32, f32) {
        let elapsed = now_ms.saturating_sub(s.started_ms) as f32;
        if self.duration_ms == 0 || elapsed >= self.duration_ms as f32 {
            return s.to;
        }
        let t = super::spring::curve(elapsed / self.duration_ms as f32);
        (s.from.0 + (s.to.0 - s.from.0) * t, s.from.1 + (s.to.1 - s.from.1) * t)
    }

    /// Where tile `i` is drawn at `now_ms`, in cells.
    pub fn pos(&self, i: usize, now_ms: u64) -> (f32, f32) {
        self.tiles.get(i).map_or((0.0, 0.0), |s| self.pos_of(s, now_ms))
    }

    /// New cells for the tiles; only a tile whose cell changed starts a slide (from where it is drawn now).
    pub fn retarget(&mut self, cells: &[(f32, f32)], now_ms: u64) {
        if cells.len() != self.tiles.len() {
            *self = Slides::at_rest(cells, self.duration_ms);
            return;
        }
        for (i, &cell) in cells.iter().enumerate() {
            let s = self.tiles[i];
            if s.to != cell {
                let here = self.pos_of(&s, now_ms);
                self.tiles[i] = Slide { from: here, to: cell, started_ms: now_ms };
            }
        }
    }

    /// Every tile has arrived: no more frames are needed.
    pub fn settled(&self, now_ms: u64) -> bool {
        self.duration_ms == 0 || self.tiles.iter().all(|s| s.from == s.to || now_ms.saturating_sub(s.started_ms) >= self.duration_ms as u64)
    }
}

// ---------------------------------------------------------------- the app's shortcut file in the Start menu

/// The folders of the Start menu's programs: the all-users one and the user's own.
pub fn start_menu_dirs() -> Vec<PathBuf> {
    ["ProgramData", "APPDATA"].iter().filter_map(std::env::var_os).map(|d| PathBuf::from(d).join(r"Microsoft\Windows\Start Menu\Programs")).collect()
}

/// A shortcut file of the Start menu and the name Windows shows for it when that is not its file name (a folder's `desktop.ini` can give
/// its shortcuts other names, in the user's language: the file `Notepad.lnk` is shown as "Not Defteri").
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listed {
    pub path: PathBuf,
    pub shown: Option<String>,
}

fn fold(s: &str) -> String {
    s.trim().to_lowercase()
}

/// Every shortcut that stands for the app named `name` by the file name without `.lnk` or by the name Windows shows for it.
/// Case does not matter. The later folder comes first so the user folder wins over the all users folder.
fn name_matches(files: &[Listed], name: &str) -> Vec<PathBuf> {
    let want = fold(name);
    if want.is_empty() {
        return Vec::new();
    }
    files
        .iter()
        .rev()
        .filter(|f| f.path.file_stem().is_some_and(|s| fold(&s.to_string_lossy()) == want) || f.shown.as_deref().is_some_and(|n| fold(n) == want))
        .map(|f| f.path.clone())
        .collect()
}

/// The shortcut that stands for the app named `name` when the name alone is trusted. `None` when there is none.
pub fn pick_shortcut(files: &[Listed], name: &str) -> Option<PathBuf> {
    name_matches(files, name).into_iter().next()
}

/// The shortcut of the app whose program is `target` with `args` when the name alone does not settle it. Issue 2889 has two
/// vendors each shipping a `Configurator.lnk` for a different program. The name then picks whichever folder is read last. The
/// name matches are read first. The one that starts the same program with the same arguments wins. When no name match starts
/// it the whole list is read for that program. An app shown under a longer name still finds its own shortcut that way.
/// `resolve` reads a shortcut and gives its target and arguments.
pub(crate) fn pick_confirmed(files: &[Listed], name: &str, target: &Path, args: &str, resolve: impl Fn(&Path) -> Option<(PathBuf, String)>) -> Option<PathBuf> {
    let same_args = |a: &str| a.trim().eq_ignore_ascii_case(args.trim());
    let matches = name_matches(files, name);
    let read: Vec<(PathBuf, Option<(PathBuf, String)>)> = matches.iter().map(|p| (p.clone(), resolve(p))).collect();
    let starts_it = |r: &Option<(PathBuf, String)>| r.as_ref().is_some_and(|(t, _)| crate::apps_direct::same_target(t, target));
    if let Some((p, _)) = read.iter().find(|(_, r)| starts_it(r) && r.as_ref().is_some_and(|(_, a)| same_args(a))) {
        return Some(p.clone());
    }
    if let Some((p, _)) = read.iter().find(|(_, r)| starts_it(r)) {
        return Some(p.clone());
    }
    // No shortcut of that name starts this program so the rest are read by target alone.
    let mut exact: Vec<PathBuf> = Vec::new();
    let mut by_target: Vec<PathBuf> = Vec::new();
    let matched: std::collections::HashSet<&PathBuf> = matches.iter().collect();
    for f in files.iter().rev() {
        if matched.contains(&f.path) {
            continue;
        }
        let Some((t, a)) = resolve(&f.path) else { continue };
        if crate::apps_direct::same_target(&t, target) {
            if same_args(&a) {
                exact.push(f.path.clone());
            } else {
                by_target.push(f.path.clone());
            }
        }
    }
    if !exact.is_empty() {
        // The whole list can hold several shortcuts to one program. The one whose file name and folder the app name carries
        // is its own. A tie keeps the later folder so the user folder still wins.
        let shown = fold(name);
        let score = |p: &PathBuf| {
            let stem = p.file_stem().map(|s| fold(&s.to_string_lossy())).unwrap_or_default();
            let folder = p.parent().and_then(|d| d.file_name()).map(|s| fold(&s.to_string_lossy())).unwrap_or_default();
            usize::from(!stem.is_empty() && shown.contains(&stem)) + usize::from(!folder.is_empty() && shown.contains(&folder))
        };
        let mut best = exact[0].clone();
        for p in &exact[1..] {
            if score(p) > score(&best) {
                best = p.clone();
            }
        }
        return Some(best);
    }
    // One shortcut starts the program and only its arguments are in doubt. It is the app own shortcut. Several would mean
    // guessing so none is picked.
    (by_target.len() == 1).then(|| by_target[0].clone())
}

/// The `file=value` lines of the `[LocalizedFileNames]` section of a folder's `desktop.ini`: the shortcut's file name (as written) and
/// the name it is shown as, either plain text or a resource reference (`@%SystemRoot%\system32\shell32.dll,-22042`) that `resolve` turns
/// into text. Names `resolve` cannot give are left out.
pub fn localized_names(ini: &str, resolve: impl Fn(&str) -> Option<String>) -> Vec<(String, String)> {
    let mut in_section = false;
    let mut out = Vec::new();
    for line in ini.lines().map(str::trim) {
        if line.starts_with('[') {
            in_section = line.eq_ignore_ascii_case("[LocalizedFileNames]");
            continue;
        }
        if !in_section {
            continue;
        }
        let Some((file, value)) = line.split_once('=') else { continue };
        let (file, value) = (file.trim(), value.trim());
        if file.is_empty() || value.is_empty() {
            continue;
        }
        let shown = if value.starts_with('@') { resolve(value) } else { Some(value.to_string()) };
        if let Some(shown) = shown.filter(|s| !s.trim().is_empty()) {
            out.push((file.to_string(), shown));
        }
    }
    out
}

/// A `desktop.ini` as text: Windows writes them in UTF-16 with a byte order mark, older ones in an ANSI code page (read as UTF-8, which is
/// right for the section names and the plain ASCII file names the names are looked up by).
fn ini_text(bytes: &[u8]) -> String {
    if let [0xFF, 0xFE, rest @ ..] = bytes {
        let units: Vec<u16> = rest.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
        return String::from_utf16_lossy(&units);
    }
    String::from_utf8_lossy(bytes).into_owned()
}

/// A resource string reference (`@file,-id`) as text, by the shell's own loader. No COM, any thread.
fn resolve_resource(reference: &str) -> Option<String> {
    use windows::Win32::UI::Shell::SHLoadIndirectString;
    use windows::core::PCWSTR;
    let from = crate::wide::wide(reference);
    let mut buf = [0u16; 260];
    unsafe { SHLoadIndirectString(PCWSTR(from.as_ptr()), &mut buf, None).ok()? };
    Some(crate::wide::from_wide(&buf)).filter(|s| !s.is_empty())
}

fn collect_shortcuts(dir: &Path, depth: u32, out: &mut Vec<Listed>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut here: Vec<Listed> = Vec::new();
    for e in rd.flatten() {
        let p = e.path();
        match e.file_type() {
            Ok(t) if t.is_dir() && depth > 0 => collect_shortcuts(&p, depth - 1, out),
            Ok(t)
                if t.is_file()
                    && p.extension().is_some_and(|x| x.eq_ignore_ascii_case("lnk") || x.eq_ignore_ascii_case("url")) =>
            {
                here.push(Listed { path: p, shown: None })
            }
            _ => {}
        }
    }
    // the names this folder's desktop.ini gives its shortcuts (read only when the folder has shortcuts)
    if !here.is_empty()
        && let Ok(bytes) = std::fs::read(dir.join("desktop.ini"))
    {
        let names = localized_names(&ini_text(&bytes), resolve_resource);
        for l in &mut here {
            let file = l.path.file_name().map(|n| n.to_string_lossy().to_lowercase());
            l.shown = names.iter().find(|(f, _)| Some(f.to_lowercase()) == file).map(|(_, s)| s.clone());
        }
    }
    out.extend(here);
}

/// How long the list of the Start menu's shortcuts is kept: it changes only when something is installed.
const SHORTCUTS_KEPT: Duration = Duration::from_secs(60);

/// The shortcut files of the Start menu (nothing is opened or resolved), kept for a minute. Reads the disk: a worker thread.
fn shortcut_files() -> Vec<Listed> {
    static CACHE: Mutex<Option<(Instant, Vec<Listed>)>> = Mutex::new(None);
    let mut c = CACHE.lock().unwrap_or_else(|p| p.into_inner());
    if let Some((at, v)) = c.as_ref()
        && at.elapsed() < SHORTCUTS_KEPT
    {
        return v.clone();
    }
    let mut out = Vec::new();
    for d in start_menu_dirs() {
        collect_shortcuts(&d, 4, &mut out);
    }
    *c = Some((Instant::now(), out.clone()));
    out
}

/// The Start menu shortcut of an app if it has one. A packaged app has none. It is started by its AppUserModelID and there is
/// no file to hand to a folder or the desktop. A classic app is found by its name when one shortcut carries that name. A name
/// carried by none or by several is settled by the target each shortcut starts (issue 2889). Reads the disk and may ask the
/// shell: a worker thread.
pub fn shortcut_of(app: &App) -> Option<PathBuf> {
    // (a pinned shortcut is its own, not one of the Start menu with the same name: issue 4730)
    if let Some(link) = super::startpins::own_link(&app.id) {
        return Some(link);
    }
    if looks_packaged(&app.id) {
        return None;
    }
    let files = shortcut_files();
    let matches = name_matches(&files, &app.name);
    if matches.len() == 1 {
        return matches.into_iter().next();
    }
    confirmed_shortcut(app, files)
}

/// The shortcut confirmed by its target for an app whose name matches none or several Start menu shortcuts (issue 2889). The
/// shell thread reads the app target and the shortcut targets. `None` when the shell does not answer or nothing starts the
/// app program. Blocks: a worker thread.
fn confirmed_shortcut(app: &App, files: Vec<Listed>) -> Option<PathBuf> {
    let app = app.clone();
    crate::sta::call(Duration::from_secs(15), move || {
        let parsing = app.parsing();
        let target = super::startapps::target_of(&parsing)?;
        let args = crate::apps_direct::arguments_of(&parsing).unwrap_or_default();
        pick_confirmed(&files, &app.name, &target, &args, resolve_kept)
    })
    .flatten()
}

/// A shortcut's target and arguments, kept by the file's length and write time: confirming a drag whose
/// name matches none or several shortcuts reads every shortcut through COM, and the next such drag read
/// them all again. An edited shortcut misses by its fingerprint and is read in full. Pick rules unchanged.
fn resolve_kept(p: &Path) -> Option<(PathBuf, String)> {
    use std::collections::HashMap;
    type Kept = HashMap<PathBuf, (u64, Option<SystemTime>, Option<(PathBuf, String)>)>;
    static CACHE: Mutex<Option<Kept>> = Mutex::new(None);
    let meta = std::fs::metadata(p).ok();
    let fingerprint = (meta.as_ref().map_or(0, |m| m.len()), meta.and_then(|m| m.modified().ok()));
    if let Ok(cache) = CACHE.lock()
        && let Some((len, modified, found)) = cache.as_ref().and_then(|c| c.get(p))
        && *len == fingerprint.0
        && *modified == fingerprint.1
    {
        return found.clone();
    }
    let found = crate::shortcut::resolve(p).ok().map(|i| (i.target, i.args));
    if let Ok(mut cache) = CACHE.lock() {
        let cache = cache.get_or_insert_with(HashMap::new);
        if cache.len() >= 4096 {
            cache.clear();
        }
        cache.insert(p.to_path_buf(), (fingerprint.0, fingerprint.1, found.clone()));
    }
    found
}

/// A shortcut file for `app`, for a drag out of Start or "Create desktop shortcut": the Start menu's own shortcut for a classic app
/// ([`shortcut_of`]), and for a packaged app, which has no file (Claude, Calculator, reported on Discord on 2026-12-13), one made in
/// `cache` from its AppsFolder item and kept there, named after the app (made once; the file is only read after that). `None`: none
/// could be found or made. Reads and may write the disk: a worker thread.
pub fn link_for(app: &App, cache: &Path) -> Option<PathBuf> {
    if !looks_packaged(&app.id) {
        return shortcut_of(app);
    }
    let link = cache.join(format!("{}.lnk", link_file_name(&app.name, &app.id)));
    if link.is_file() {
        return Some(link);
    }
    std::fs::create_dir_all(cache).ok()?;
    match crate::shortcut::create_for_item(&link, &format!("shell:AppsFolder\\{}", app.id)) {
        Ok(()) => Some(link),
        Err(e) => {
            log::warn!("start: no shortcut could be made for the packaged app {}: {e:#}", app.id);
            None
        }
    }
}

/// The file name (without `.lnk`) of a shortcut for an app called `name`: the name with the characters Windows does not allow in a file
/// name taken out, or the app's id when nothing is left. Pure.
pub fn link_file_name(name: &str, id: &str) -> String {
    let clean = |s: &str| s.chars().filter(|c| !matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') && !c.is_control()).collect::<String>().trim().trim_end_matches('.').to_string();
    let n = clean(name);
    if n.is_empty() { clean(id) } else { n }
}

/// Copies a shortcut into a folder of its own under `root` and returns the copy, named as the original. THE DRAG CARRIES THE COPY: a
/// target that moves what it is given (a same-drive drop in a program that moves by default) would otherwise take the shortcut out of
/// the Start menu, and a move from the all-users folder asks for administrator rights. The copy is the target's to move or copy; the
/// original is never touched. Old copies are removed by [`sweep`].
pub fn drag_copy(link: &Path, root: &Path) -> std::io::Result<PathBuf> {
    let name = link.file_name().ok_or_else(|| std::io::Error::other("a shortcut with no name"))?;
    // (a folder of its own for each drag: two drags of the same app never meet, and the file keeps its real name)
    static COUNT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let stamp = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let n = COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = root.join(format!("{stamp:x}-{}-{n}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    let to = dir.join(name);
    if let Err(e) = std::fs::copy(link, &to) {
        // (no empty folder is left behind by a shortcut that was not there)
        let _ = std::fs::remove_dir(&dir);
        return Err(e);
    }
    Ok(to)
}

/// Removes the drag copies under `root` that are older than `older_than` (a target may still be copying a recent one). Returns how many
/// folders went. Only folders directly under `root` are looked at.
pub fn sweep(root: &Path, older_than: Duration) -> usize {
    let Ok(rd) = std::fs::read_dir(root) else { return 0 };
    let mut gone = 0;
    for e in rd.flatten() {
        let old = e.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|age| age >= older_than);
        if old && e.file_type().is_ok_and(|t| t.is_dir()) && std::fs::remove_dir_all(e.path()).is_ok() {
            gone += 1;
        }
    }
    gone
}

// ---------------------------------------------------------------- an app on the dock

/// What the dock keeps for an app of the Start panel that is dropped on it. A packaged app is its AppUserModelID; a classic app is its
/// Start-menu shortcut when it has one (read on the shell thread), else its program as the shell names it. `None` when nothing can start
/// it again (a pin that does nothing is no pin). Blocks (COM, the shell): a worker thread.
pub fn dock_pin_of(app: &App, shortcut: Option<&Path>) -> Option<PinnedApp> {
    if looks_packaged(&app.id) {
        return Some(PinnedApp {
            name: app.name.clone(),
            aumid: Some(app.id.to_lowercase()),
            exe: None,
            launch: Launch::Packaged(app.id.clone()),
            icon: IconSource::Packaged(app.id.clone()),
        });
    }
    if let Some(link) = shortcut {
        let (link, name) = (link.to_path_buf(), app.name.clone());
        if let Some(p) = crate::sta::call(Duration::from_secs(15), move || super::pins::pinned_from_shortcut(&link, &name)).flatten() {
            return Some(p);
        }
    }
    let target = super::startapps::location(app).filter(|t| t.extension().is_some_and(|e| e.eq_ignore_ascii_case("exe")) && t.is_file())?;
    Some(PinnedApp {
        name: app.name.clone(),
        aumid: None,
        exe: Some(target.to_string_lossy().to_lowercase()),
        launch: Launch::Exe { path: target.clone(), args: String::new() },
        icon: IconSource::File(target),
    })
}

/// The dock app the pin file's own matching rules (`PinFile::find`: the AppUserModelID, the program, the program the pin starts) are
/// asked about, so that "already on the dock" means what it means for the dock's menu.
fn as_dock_app(p: &PinnedApp) -> DockApp {
    DockApp {
        key: p.aumid.clone().or_else(|| p.exe.clone()).unwrap_or_default(),
        name: p.name.clone(),
        pinned: false,
        launch: Some(p.launch.clone()),
        icon: p.icon.clone(),
        windows: Vec::new(),
        active: false,
    }
}

/// Where a pin of the Start panel sits in the dock's pin file: `(in_left, index)`.
/// Checks the pin file's own matching rules first, and falls back to the executable path when the Start pin
/// carries an AppUserModelID that the dock pin lacks (`as_dock_app` drops `exe` when `aumid` is set).
/// Two pins with different AppUserModelIDs (for example a browser and its web app) are never confused.
fn find_on_dock(file: &PinFile, p: &PinnedApp) -> Option<(bool, usize)> {
    let app = as_dock_app(p);
    if !app.key.is_empty() {
        if let Some(i) = file.find(&app) {
            return Some((false, i));
        }
        if let Some(i) = file.find_left(&app) {
            return Some((true, i));
        }
    }
    if p.aumid.is_some()
        && let Some(exe) = p.exe.as_deref().filter(|e| !e.is_empty())
    {
        let exe = exe.to_lowercase();
        let same_exe = |pin: &OwnPin| {
            if pin.aumid.is_some() {
                return false;
            }
            let program = match &pin.exe {
                Some(e) => e.to_lowercase() == exe,
                None => matches!(&pin.launch, super::ownpins::LaunchRec::Exe { path, .. } if path.to_string_lossy().to_lowercase() == exe),
            };
            program && !super::ownpins::other_arguments(pin, &p.launch)
        };
        if let Some(i) = file.pins.iter().position(same_exe) {
            return Some((false, i));
        }
        if let Some(i) = file.left.iter().position(same_exe) {
            return Some((true, i));
        }
    }
    None
}

/// Whether the dock's own list has this app already.
pub fn already_on_dock(file: &PinFile, p: &PinnedApp) -> bool {
    // (an app with no identity at all cannot be told from another: it is not added)
    let app = as_dock_app(p);
    app.key.is_empty() || find_on_dock(file, p).is_some()
}

/// Whether this app is on the middle island's pin list or the left island's launchers.
/// Unlike [`already_on_dock`], a pin with no identity returns `false`.
pub fn on_dock_lists(pins: &[PinnedApp], left: &[PinnedApp], p: &PinnedApp) -> bool {
    let file = PinFile {
        version: 1,
        seeded: true,
        pins: pins.iter().map(OwnPin::from_pinned).collect(),
        left: left.iter().map(OwnPin::from_pinned).collect(),
    };
    find_on_dock(&file, p).is_some()
}

/// Removes the app from the dock's own list (middle island's pins or left island's launchers). False: nothing changed.
pub fn remove_from_dock(file: &mut PinFile, p: &PinnedApp) -> bool {
    match find_on_dock(file, p) {
        Some((false, i)) => {
            file.pins.remove(i);
            true
        }
        Some((true, i)) => {
            file.left.remove(i);
            true
        }
        None => false,
    }
}

/// Adds the app to the end of the dock's list unless it is on it. `keep` is given the pin (the caller copies the shortcut into the
/// dock's own folder there, so that the pin does not depend on the Start menu's file) and returns what is stored. False: nothing changed.
pub fn add_to_dock(file: &mut PinFile, p: &PinnedApp, keep: impl FnOnce(PinnedApp) -> PinnedApp) -> bool {
    if already_on_dock(file, p) {
        return false;
    }
    file.pins.push(OwnPin::from_pinned(&keep(p.clone())));
    true
}

/// Copies a shortcut into `dir` under its own name, or under a free one (`Name (2).lnk`) when that name is taken: a copy never replaces
/// a file that is there (it may be another pin's own shortcut). `None` when it cannot be copied.
pub fn copy_link_unique(from: &Path, dir: &Path) -> Option<PathBuf> {
    let stem = from.file_stem()?.to_string_lossy().into_owned();
    let ext = from.extension().map(|e| e.to_string_lossy().into_owned()).unwrap_or_else(|| "lnk".into());
    std::fs::create_dir_all(dir).ok()?;
    for n in 1..100 {
        let name = if n == 1 { format!("{stem}.{ext}") } else { format!("{stem} ({n}).{ext}") };
        let to = dir.join(name);
        if to.exists() {
            continue;
        }
        return std::fs::copy(from, &to).ok().map(|_| to);
    }
    None
}

/// The pin with its shortcut copied into `dir` (the dock's own folder), so that the dock's pin does not depend on a file the Start menu
/// owns. A pin that is not a shortcut, or whose copy fails, is returned as it was (it still works, it stays tied to the original).
pub fn localized(p: PinnedApp, dir: &Path) -> PinnedApp {
    match &p.launch {
        Launch::Link(original) => match copy_link_unique(original, dir) {
            Some(own) => PinnedApp { launch: Launch::Link(own), ..p },
            None => p,
        },
        _ => p,
    }
}

#[cfg(test)]
mod folder_tests {
    use super::*;

    fn pin(id: &str, folder: Option<&str>) -> Pin {
        Pin { id: id.into(), name: id.into(), folder: folder.map(String::from) }
    }

    #[test]
    fn a_folders_pins_are_one_tile_where_the_first_stands() {
        let pins = vec![pin("a", None), pin("b", Some("Work")), pin("gone", None), pin("c", None), pin("d", Some("Work"))];
        // "gone" is not installed: not shown
        let shown = vec![0, 1, 3, 4];
        assert_eq!(tiles(&pins, &shown), vec![vec![0], vec![1, 4], vec![3]]);
    }

    #[test]
    fn a_tile_moves_with_all_its_pins_and_a_hidden_pin_stays() {
        let pins = vec![pin("a", None), pin("b", Some("Work")), pin("gone", None), pin("c", None), pin("d", Some("Work"))];
        let t = tiles(&pins, &[0, 1, 3, 4]);
        // the folder (tile 1) to the front
        let moved = permuted(&pins, &apply_tile_move(pins.len(), &t, 1, 0));
        let ids: Vec<&str> = moved.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, ["b", "d", "gone", "a", "c"], "the folder's pins together, the hidden pin in its place");
    }

    #[test]
    fn dropping_an_app_on_another_makes_a_folder_and_on_a_folder_joins_it() {
        let mut pins = vec![pin("a", None), pin("b", None), pin("c", None)];
        let t = tiles(&pins, &[0, 1, 2]);
        let name = fresh_folder_name(&pins, "Folder");
        assert!(group_onto(&mut pins, &t, 2, 0, &name));
        // c joined a's folder and stands right after a in the file
        assert_eq!(pins.iter().map(|p| (p.id.as_str(), p.folder.as_deref())).collect::<Vec<_>>(), [("a", Some("Folder")), ("c", Some("Folder")), ("b", None)]);
        let t = tiles(&pins, &[0, 1, 2]);
        assert_eq!(t, vec![vec![0, 1], vec![2]]);
        assert!(group_onto(&mut pins, &t, 1, 0, "unused"), "b joins the folder");
        assert!(pins.iter().all(|p| p.folder.as_deref() == Some("Folder")));
        let t = tiles(&pins, &[0, 1, 2]);
        assert!(!group_onto(&mut pins, &t, 0, 0, "x"), "a tile on itself");
    }

    #[test]
    fn a_folder_left_with_one_app_is_no_folder() {
        let mut pins = vec![pin("a", Some("F")), pin("b", Some("F"))];
        take_out_of_folder(&mut pins, 1);
        assert!(pins.iter().all(|p| p.folder.is_none()));
        // taken out of a folder of three: it stands after the folder
        let mut pins = vec![pin("a", Some("F")), pin("b", Some("F")), pin("c", Some("F")), pin("d", None)];
        take_out_of_folder(&mut pins, 0);
        assert_eq!(pins.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(), ["b", "c", "a", "d"]);
        assert!(pins[2].folder.is_none() && pins[0].folder.is_some());
        // an unpin leaves one: it is tidied
        let mut pins = vec![pin("a", Some("F")), pin("x", None)];
        tidy_folders(&mut pins);
        assert!(pins[0].folder.is_none());
    }

    #[test]
    fn the_middle_of_a_cell_is_on_the_tile_and_its_edges_are_between_tiles() {
        let g = Grid { origin: (0.0, 0.0), cell: (100.0, 100.0), cols: 6, rows: 2, first: 6, count: 8 };
        assert_eq!(g.middle_at((150.0, 30.0)), Some(7));
        assert_eq!(g.middle_at((105.0, 30.0)), None, "near the left edge");
        assert_eq!(g.middle_at((150.0, 90.0)), None, "the name, low in the tile");
        assert_eq!(g.middle_at((350.0, 130.0)), None, "beyond the last tile (cell 9 of 8)");
        assert_eq!(g.middle_at((150.0, 130.0)), Some(13));
        // tile 0 held over slot 2: tiles 1 and 2 moved one cell back, the held tile's cell is empty
        assert_eq!(tile_in_cell(4, 0, Some(2), 0), Some(1));
        assert_eq!(tile_in_cell(4, 0, Some(2), 2), None);
        assert_eq!(tile_in_cell(4, 0, None, 3), Some(3));
    }

    #[test]
    fn a_folder_moves_in_the_grid_and_goes_nowhere_else() {
        assert_eq!(drop_for(Item::Folder, Where::Grid(3), Some(1), false), Drop::Reorder { to: 3 });
        assert_eq!(drop_for(Item::Folder, Where::Island, Some(1), true), Drop::NotAllowed);
        assert_eq!(drop_for(Item::Folder, Where::Outside, Some(1), true), Drop::NotAllowed);
    }

    #[test]
    fn a_new_folders_name_is_free_and_a_rename_needs_a_free_name() {
        let mut pins = vec![pin("a", Some("Folder")), pin("b", Some("Folder")), pin("c", Some("Folder 2")), pin("d", Some("Folder 2"))];
        assert_eq!(fresh_folder_name(&pins, "Folder"), "Folder 3");
        assert!(!rename_folder(&mut pins, "Folder", "Folder 2"), "taken");
        assert!(!rename_folder(&mut pins, "Folder", "  "), "empty");
        assert!(rename_folder(&mut pins, "Folder", "Games"));
        assert_eq!(pins[0].folder.as_deref(), Some("Games"));
    }

    #[test]
    fn an_app_in_an_open_folder_reorders_within_it_and_leaves_when_dropped_outside_the_card() {
        let pins = vec![
            pin("x", None),
            pin("a", Some("Tools")),
            pin("gone", Some("Tools")),
            pin("b", Some("Tools")),
            pin("y", None),
            pin("c", Some("Tools")),
        ];
        // "gone" is not installed: shown positions of "Tools" are [1, 3, 5]
        let shown = vec![0, 1, 3, 4, 5];
        let t = tiles(&pins, &shown);
        assert_eq!(t[1], vec![1, 3, 5]);
        // move "c" (slot 2) to the front (slot 0) of "Tools"
        let moved = permuted(&pins, &apply_folder_move(pins.len(), &t, 1, 2, 0));
        assert_eq!(
            moved.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(),
            ["x", "c", "gone", "a", "y", "b"],
            "only the shown apps of the folder trade places; uninstalled and other pins stay put"
        );
        // the folder keeps its place in the grid and now starts with "c"
        let t2 = tiles(&moved, &shown);
        assert_eq!(t2[1], vec![1, 3, 5]);

        let grid = Grid { origin: (100.0, 100.0), cell: (80.0, 80.0), cols: 4, rows: 1, first: 0, count: 3 };
        let card = (84.0, 40.0, 352.0, 156.0);
        assert_eq!(where_in_folder((110.0, 110.0), card, Some(grid)), Where::Grid(0));
        assert_eq!(where_in_folder((270.0, 110.0), card, Some(grid)), Where::Grid(2));
        // on the card's title bar (inside card, outside grid): nothing happens
        assert_eq!(where_in_folder((150.0, 60.0), card, Some(grid)), Where::Panel);
        assert_eq!(drop_for(Item::FolderApp, Where::Panel, Some(0), true), Drop::Nothing);
        assert_eq!(drop_for(Item::FolderApp, Where::Grid(0), Some(0), true), Drop::Nothing);
        assert_eq!(drop_for(Item::FolderApp, Where::Grid(2), Some(0), true), Drop::Reorder { to: 2 });
        // outside the card: taken out of the folder
        assert_eq!(where_in_folder((20.0, 20.0), card, Some(grid)), Where::Outside);
        assert_eq!(drop_for(Item::FolderApp, Where::Outside, Some(0), true), Drop::TakeOutOfFolder);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dock::model::IconSource;

    #[test]
    fn a_packaged_apps_shortcut_is_named_after_the_app() {
        assert_eq!(link_file_name("Claude", "Claude_pzs8sxrjxfjjc!Claude"), "Claude");
        assert_eq!(link_file_name("Paint 3D: Edit?", "x!y"), "Paint 3D Edit");
        assert_eq!(link_file_name("  ...  ", "Microsoft.App_8wekyb3d8bbwe!App"), "Microsoft.App_8wekyb3d8bbwe!App", "nothing left of the name");
    }

    fn pin(id: &str) -> Pin {
        Pin { id: id.into(), name: id.into(), folder: None }
    }

    fn ids(v: &[Pin]) -> Vec<&str> {
        v.iter().map(|p| p.id.as_str()).collect()
    }

    fn grid() -> Grid {
        // 6 columns of 100 x 90 cells at (28, 60), 3 rows, 14 tiles on this page, the page starting at the 19th shown pin
        Grid { origin: (28.0, 60.0), cell: (100.0, 90.0), cols: 6, rows: 3, first: 18, count: 14 }
    }

    #[test]
    fn a_press_is_a_click_until_it_has_moved_more_than_the_drag_distance() {
        let limit = (4.0, 4.0);
        assert!(!moved_enough(0.0, 0.0, limit));
        assert!(!moved_enough(4.0, -4.0, limit), "exactly the distance is still a click");
        assert!(moved_enough(4.5, 0.0, limit));
        assert!(moved_enough(0.0, -5.0, limit));
        assert!(moved_enough(-9.0, 9.0, limit));
        // the system's own distance is a few pixels, never 0
        let (x, y) = drag_distance();
        assert!(x >= 1 && y >= 1 && x < 100 && y < 100);
    }

    #[test]
    fn the_grid_says_which_slot_a_point_is_over_and_nothing_outside_it() {
        let g = grid();
        // the first cell and the cell next to it, then the second row
        assert_eq!(g.slot_at((30.0, 62.0)), Some(18));
        assert_eq!(g.slot_at((127.9, 62.0)), Some(18));
        assert_eq!(g.slot_at((128.1, 62.0)), Some(19));
        assert_eq!(g.slot_at((30.0, 151.0)), Some(24));
        // the last tile's own cell (14 tiles: row 2, column 1)
        assert_eq!(g.slot_at((140.0, 241.0)), Some(18 + 13));
        // the empty end of the last row means "last"
        assert_eq!(g.slot_at((600.0, 241.0)), Some(18 + 13));
        // outside the rectangle: above, left, right of the sixth column, below the third row
        assert_eq!(g.slot_at((27.9, 100.0)), None);
        assert_eq!(g.slot_at((100.0, 59.9)), None);
        assert_eq!(g.slot_at((28.0 + 600.0, 100.0)), None);
        assert_eq!(g.slot_at((100.0, 60.0 + 270.0)), None);
        // no tiles, no slots
        assert_eq!(Grid { count: 0, ..g }.slot_at((30.0, 62.0)), None);
        assert_eq!(g.cell_of(0), (0.0, 0.0));
        assert_eq!(g.cell_of(7), (1.0, 1.0));
    }

    #[test]
    fn where_the_pointer_is_comes_from_the_rectangles() {
        let scene = Scene { viewport: (642.0, 720.0), grid: Some(grid()), island: Some(Rect::new(800, 1300, 1700, 1380)), left: Some(Rect::new(20, 1300, 400, 1380)) };
        // inside the panel: over a cell, or elsewhere in the panel
        assert_eq!(where_is((40.0, 70.0), (40, 70), &scene), Where::Grid(18));
        assert_eq!(where_is((40.0, 400.0), (40, 400), &scene), Where::Panel);
        // outside the panel: over the island's rectangle (screen px), or anywhere else
        assert_eq!(where_is((900.0, 600.0), (1000, 1340), &scene), Where::Island);
        assert_eq!(where_is((900.0, 600.0), (1000, 1200), &scene), Where::Outside);
        // over the left island's rectangle: an app let go there is that island's launcher; a folder of pins cannot go there
        assert_eq!(where_is((-600.0, 600.0), (100, 1340), &scene), Where::LeftIsland);
        assert_eq!(drop_for(Item::Pinned, Where::LeftIsland, Some(2), false), Drop::PinToLeft);
        assert_eq!(drop_for(Item::Listed, Where::LeftIsland, None, true), Drop::PinToLeft);
        assert_eq!(drop_for(Item::Folder, Where::LeftIsland, Some(1), true), Drop::NotAllowed);
        assert_eq!(where_is((-600.0, 600.0), (100, 1340), &Scene { left: None, ..scene }), Where::Outside);
        assert_eq!(where_is((-5.0, 100.0), (-5, 100), &scene), Where::Outside, "left of the window");
        assert_eq!(where_is((300.0, 720.0), (300, 720), &scene), Where::Outside, "the window's bottom edge is outside it");
        // the all-apps page has no grid
        let list = Scene { grid: None, ..scene };
        assert_eq!(where_is((40.0, 70.0), (40, 70), &list), Where::Panel);
        // a screen with no island known
        let none = Scene { island: None, ..scene };
        assert_eq!(where_is((900.0, 600.0), (1000, 1340), &none), Where::Outside);
        // the panel wins where the two overlap
        let over = Scene { island: Some(Rect::new(0, 0, 2000, 2000)), ..scene };
        assert_eq!(where_is((40.0, 400.0), (40, 400), &over), Where::Panel);
    }

    #[test]
    fn each_kind_of_item_may_be_dropped_only_where_it_means_something() {
        use super::Drop::*;
        use super::Item::*;
        // a pinned app: reordered in the grid, on the dock, and as a file out in the open when it has a shortcut
        assert_eq!(drop_for(Pinned, Where::Grid(5), Some(2), true), Reorder { to: 5 });
        assert_eq!(drop_for(Pinned, Where::Grid(2), Some(2), true), Nothing, "onto itself");
        assert_eq!(drop_for(Pinned, Where::Panel, Some(2), true), Nothing);
        assert_eq!(drop_for(Pinned, Where::Island, Some(2), false), PinToDock, "a packaged app can go to the dock");
        assert_eq!(drop_for(Pinned, Where::Outside, Some(2), true), HandToSystem);
        assert_eq!(drop_for(Pinned, Where::Outside, Some(2), false), NotAllowed, "a packaged app can go nowhere else");
        // an app of the list: no grid to reorder
        assert_eq!(drop_for(Listed, Where::Grid(0), None, true), Nothing);
        assert_eq!(drop_for(Listed, Where::Island, None, false), PinToDock);
        assert_eq!(drop_for(Listed, Where::Outside, None, true), HandToSystem);
        assert_eq!(drop_for(Listed, Where::Outside, None, false), NotAllowed);
        // a recommended file is a file drag wherever it is
        for at in [Where::Grid(1), Where::Panel, Where::Island, Where::Outside] {
            assert_eq!(drop_for(Recommended, at, None, false), HandToSystem);
        }
    }

    #[test]
    fn a_drop_the_system_ran_is_on_the_dock_when_it_ended_over_the_island() {
        let island = Some(Rect::new(800, 1300, 1700, 1380));
        assert!(dropped_on_island(Some((1000, 1340)), island));
        assert!(!dropped_on_island(Some((1000, 1200)), island));
        assert!(!dropped_on_island(Some((1700, 1340)), island), "the right edge is outside");
        assert!(!dropped_on_island(None, island), "a pointer that could not be read is nowhere");
        assert!(!dropped_on_island(Some((1000, 1340)), None), "no island known");
    }

    #[test]
    fn a_drop_the_system_ran_is_on_the_dock_only_when_the_island_itself_is_the_window_there() {
        assert!(is_island_window(Some(0x1234), Some(0x1234)));
        assert!(!is_island_window(Some(0x1234), Some(0x9999)), "another program's window is under the island's rectangle");
        assert!(!is_island_window(None, Some(0x1234)));
        assert!(!is_island_window(Some(0x1234), None), "the island's window is not known");
        assert!(!is_island_window(None, None));
    }

    #[test]
    fn the_feedback_follows_the_drop() {
        assert_eq!(feedback(Item::Pinned, Where::Island, Some(0), false), Feedback::DockTakes);
        assert_eq!(feedback(Item::Pinned, Where::Outside, Some(0), false), Feedback::NotAllowed);
        assert_eq!(feedback(Item::Pinned, Where::Outside, Some(0), true), Feedback::Plain);
        assert_eq!(feedback(Item::Pinned, Where::Grid(3), Some(0), true), Feedback::Plain);
        assert_eq!(feedback(Item::Listed, Where::Panel, None, false), Feedback::Plain);
    }

    #[test]
    fn dropping_a_pin_at_the_first_the_last_a_middle_place_or_on_itself() {
        // [a b c d e], take c (2)
        assert_eq!(move_to(5, 2, 0), [2, 0, 1, 3, 4], "first");
        assert_eq!(move_to(5, 2, 4), [0, 1, 3, 4, 2], "last");
        assert_eq!(move_to(5, 2, 3), [0, 1, 3, 2, 4], "between d and e");
        assert_eq!(move_to(5, 2, 1), [0, 2, 1, 3, 4], "between a and b");
        assert_eq!(move_to(5, 2, 2), [0, 1, 2, 3, 4], "onto itself");
        // beyond the end is the last place; a tile that is not there changes nothing
        assert_eq!(move_to(5, 0, 99), [1, 2, 3, 4, 0]);
        assert_eq!(move_to(5, 9, 1), [0, 1, 2, 3, 4]);
        assert!(move_to(0, 0, 0).is_empty());
        // one tile
        assert_eq!(move_to(1, 0, 3), [0]);
    }

    #[test]
    fn while_a_pin_is_held_the_others_stand_in_the_cells_that_make_room() {
        // not over the grid: everything where it is
        assert_eq!(cells_while_held(4, 1, None), [0, 1, 2, 3]);
        // tile 1 held over slot 3: tiles 2 and 3 shift one cell back, the held tile's landing cell is 3
        assert_eq!(cells_while_held(4, 1, Some(3)), [0, 3, 1, 2]);
        // tile 3 held over slot 0: the others shift forward
        assert_eq!(cells_while_held(4, 3, Some(0)), [1, 2, 3, 0]);
        assert_eq!(cells_while_held(4, 2, Some(2)), [0, 1, 2, 3], "over itself nothing moves");
    }

    #[test]
    fn a_pin_of_an_app_that_is_not_installed_keeps_its_place_in_the_file() {
        // file: a, GONE, b, c, GONE2, d; shown: a b c d at 0 2 3 5
        let file = [pin("a"), pin("GONE"), pin("b"), pin("c"), pin("GONE2"), pin("d")];
        let shown = shown_positions(&file, |p| !p.id.starts_with("GONE"));
        assert_eq!(shown, [0, 2, 3, 5]);
        // d (3rd shown) dropped first: d takes a's place, the others move up through the shown places; the missing ones stay put
        let perm = apply_move(file.len(), &shown, 3, 0);
        let out = permuted(&file, &perm);
        assert_eq!(ids(&out), ["d", "GONE", "a", "b", "GONE2", "c"]);
        // a dropped last
        let out = permuted(&file, &apply_move(file.len(), &shown, 0, 3));
        assert_eq!(ids(&out), ["b", "GONE", "c", "d", "GONE2", "a"]);
        // onto itself and an unknown pin: no change
        assert_eq!(permuted(&file, &apply_move(file.len(), &shown, 1, 1)), file.to_vec());
        assert_eq!(permuted(&file, &apply_move(file.len(), &shown, 9, 0)), file.to_vec());
        // nothing is lost or repeated, whatever is moved where
        for from in 0..4 {
            for to in 0..6 {
                let mut got: Vec<String> = permuted(&file, &apply_move(file.len(), &shown, from, to)).into_iter().map(|p| p.id).collect();
                got.sort();
                let mut want: Vec<String> = file.iter().map(|p| p.id.clone()).collect();
                want.sort();
                assert_eq!(got, want);
            }
        }
    }

    #[test]
    fn a_slot_of_the_second_page_is_a_global_index_and_a_position_on_the_page_by_subtraction() {
        // 40 pins, all shown; the page on the screen starts at the 19th (grid(): first 18, 14 tiles)
        let g = grid();
        let file: Vec<Pin> = (0..40).map(|i| pin(&format!("p{i}"))).collect();
        let shown = shown_positions(&file, |_| true);
        // the first cell of the page is the global slot 18, and a point past the last tile is the page's last slot (31)
        let to = g.slot_at((g.origin.0 + 5.0, g.origin.1 + 5.0)).unwrap();
        assert_eq!(to, 18);
        assert_eq!(local_slot(to, g.first, g.count), Some(0));
        assert_eq!(local_slot(31, g.first, g.count), Some(13));
        assert_eq!(local_slot(32, g.first, g.count), None, "the next page's first tile is not on this one");
        assert_eq!(local_slot(3, g.first, g.count), None, "an earlier page's tile is not on this one");
        assert_eq!(clamped_local_slot(3, g.first, g.count), 0);
        assert_eq!(clamped_local_slot(99, g.first, g.count), 13);
        assert_eq!(clamped_local_slot(20, g.first, 0), 0, "a page with no tiles is not a division by nothing");
        // the 21st pin (slot 20) dropped on the page's first cell takes the 19th's place; the file's order is the one the grid shows
        let out = permuted(&file, &apply_move(file.len(), &shown, 20, to));
        assert_eq!(out[18].id, "p20");
        assert_eq!(out[19].id, "p18");
        assert_eq!(out[20].id, "p19");
        assert_eq!(out[17].id, "p17");
        assert_eq!(out[21].id, "p21");
    }

    #[test]
    fn the_shown_pins_are_the_ones_the_grid_resolves_in_the_same_order() {
        let app = |id: &str| App { name: id.into(), id: id.into() };
        let apps = [app("A"), app("b"), app("C"), app("d")];
        // (ids differ in case from the apps' ids: a packaged app's id is written either way)
        let file = super::super::startpins::PinFile {
            version: 1,
            seeded: true,
            pins: vec![pin("D"), pin("GONE"), pin("B"), pin("a"), pin("GONE2"), pin("c")],
        };
        let shown = shown_in(&file, &apps);
        let resolved: Vec<&str> = file.resolve(&apps).into_iter().map(|(_, p)| p.id.as_str()).collect();
        let by_positions: Vec<&str> = shown.iter().map(|&i| file.pins[i].id.as_str()).collect();
        assert_eq!(by_positions, resolved);
        assert_eq!(shown, [0, 2, 3, 5]);
        // so dropping the tile in grid slot 3 ("c") on slot 0 changes the file the way the grid shows it
        let out = permuted(&file.pins, &apply_move(file.pins.len(), &shown, 3, 0));
        assert_eq!(ids(&out), ["c", "GONE", "D", "B", "GONE2", "a"]);
    }

    #[test]
    fn a_lost_pointer_needs_a_button_that_looks_up_for_several_looks_and_no_events_meanwhile() {
        let quiet = LostPointer::QUIET_MS;
        let mut l = LostPointer::default();
        // the button looks up but events keep coming (touch, pen, remote input): never lost
        for _ in 0..20 {
            assert!(!l.look(false, 50));
        }
        // the button down resets the count
        assert!(!l.look(false, quiet));
        assert!(!l.look(false, quiet));
        assert!(!l.look(true, quiet));
        assert!(!l.look(false, quiet));
        assert!(!l.look(false, quiet));
        // an event in between resets it too
        assert!(!l.look(false, 10));
        assert!(!l.look(false, quiet));
        assert!(!l.look(false, quiet));
        // quiet and up for LOOKS looks in a row: lost
        let mut l = LostPointer::default();
        for _ in 1..LostPointer::LOOKS {
            assert!(!l.look(false, quiet));
        }
        assert!(l.look(false, quiet));
    }

    #[test]
    fn the_click_that_ends_a_drag_does_nothing_and_the_next_one_works() {
        let mut g = ClickGate::default();
        assert!(g.allow(), "an ordinary click");
        g.drag_ended();
        assert!(!g.allow(), "the release of a drag");
        assert!(g.allow(), "the silence is used up by one click");
        // a drag ends, then a new press comes before any click was asked: the new press's click works
        g.drag_ended();
        g.pressed();
        assert!(g.allow());
    }

    #[test]
    fn something_that_is_not_a_permutation_changes_nothing() {
        let file = [pin("a"), pin("b"), pin("c")];
        assert_eq!(permuted(&file, &[0, 0, 1]), file.to_vec());
        assert_eq!(permuted(&file, &[0, 1]), file.to_vec());
        assert_eq!(permuted(&file, &[0, 1, 7]), file.to_vec());
        assert_eq!(ids(&permuted(&file, &[2, 0, 1])), ["c", "a", "b"]);
    }

    #[test]
    fn the_tiles_slide_as_the_docks_spring_and_a_new_target_starts_from_where_the_tile_is() {
        let at = |c: usize| (c as f32, 0.0);
        let mut s = Slides::at_rest(&[at(0), at(1), at(2)], SLIDE_MS);
        assert!(s.settled(0));
        assert_eq!(s.pos(1, 5), at(1));
        // tile 0 goes to cell 2, tile 2 to cell 0
        s.retarget(&[at(2), at(1), at(0)], 1000);
        assert!(!s.settled(1000));
        assert_eq!(s.pos(0, 1000), at(0), "it starts where it was");
        let mid = s.pos(0, 1000 + u64::from(SLIDE_MS) / 2);
        // (a spring: half the time is nine tenths of the way, and it never passes its cell)
        assert!(mid.0 > 1.7 && mid.0 < 2.0, "half the time is most of the way: {mid:?}");
        assert!((0..=SLIDE_MS).all(|t| (0.0..=2.0).contains(&s.pos(0, 1000 + u64::from(t)).0)));
        assert_eq!(s.pos(0, 1000 + u64::from(SLIDE_MS)), at(2));
        assert!(s.settled(1000 + u64::from(SLIDE_MS)));
        assert_eq!(s.pos(1, 1010), at(1), "a tile whose cell did not change does not move");
        // turned round in the middle: from where it is
        let mut t = Slides::at_rest(&[at(0)], SLIDE_MS);
        t.retarget(&[at(4)], 0);
        let here = t.pos(0, u64::from(SLIDE_MS) / 2);
        t.retarget(&[at(0)], u64::from(SLIDE_MS) / 2);
        assert_eq!(t.pos(0, u64::from(SLIDE_MS) / 2), here, "no jump when the target turns");
        assert_eq!(t.pos(0, u64::from(SLIDE_MS) * 2), at(0));
        // animations off: at once
        let mut off = Slides::at_rest(&[at(0)], 0);
        off.retarget(&[at(3)], 50);
        assert_eq!(off.pos(0, 50), at(3));
        assert!(off.settled(50));
        // a different number of tiles starts afresh
        let mut u = Slides::at_rest(&[at(0)], SLIDE_MS);
        u.retarget(&[at(1), at(2)], 7);
        assert_eq!(u.pos(1, 7), at(2));
    }

    fn listed(path: &str, shown: Option<&str>) -> Listed {
        Listed { path: PathBuf::from(path), shown: shown.map(str::to_string) }
    }

    #[test]
    fn a_shortcut_is_found_by_the_apps_name_without_regard_to_case_and_the_users_own_wins() {
        let files = vec![
            listed(r"C:\ProgramData\Microsoft\Windows\Start Menu\Programs\Paint.lnk", None),
            listed(r"C:\ProgramData\Microsoft\Windows\Start Menu\Programs\Accessories\Notepad.lnk", Some("Not Defteri")),
            listed(r"C:\Users\u\AppData\Roaming\Microsoft\Windows\Start Menu\Programs\PAINT.LNK", None),
            listed(r"C:\ProgramData\Microsoft\Windows\Start Menu\Programs\Işık Ayarları.lnk", None),
        ];
        let at = |i: usize| Some(files[i].path.clone());
        assert_eq!(pick_shortcut(&files, "paint"), at(2), "the later (the user's own) folder wins");
        assert_eq!(pick_shortcut(&files, "Notepad"), at(1), "by the file name");
        assert_eq!(pick_shortcut(&files, "Not Defteri"), at(1), "by the name Windows shows for it");
        assert_eq!(pick_shortcut(&files, "  not defteri "), at(1));
        assert_eq!(pick_shortcut(&files, "Işık Ayarları"), at(3));
        assert_eq!(pick_shortcut(&files, "Calculator"), None);
        assert_eq!(pick_shortcut(&files, ""), None);
        assert_eq!(pick_shortcut(&[], "Paint"), None);
    }

    #[test]
    fn a_shared_shortcut_name_is_settled_by_the_target_it_starts() {
        // Issue 2889 has two vendors each shipping a Configurator shortcut for a different program.
        let files = vec![
            listed(r"C:\ProgramData\Microsoft\Windows\Start Menu\Programs\Equalizer APO\Configurator.lnk", None),
            listed(r"C:\ProgramData\Microsoft\Windows\Start Menu\Programs\ViPER4Windows\Configurator.lnk", None),
            listed(r"C:\ProgramData\Microsoft\Windows\Start Menu\Programs\ViPER4Windows\Control Panel.lnk", None),
        ];
        let resolve = |p: &Path| {
            let target = if p.to_string_lossy().contains("Equalizer") { r"C:\Program Files\EqualizerAPO\Configurator.exe" } else { r"C:\Program Files\ViPER4Windows\ViPER4Windows.exe" };
            Some((PathBuf::from(target), String::new()))
        };
        let viper = Path::new(r"C:\Program Files\ViPER4Windows\ViPER4Windows.exe");
        assert_eq!(pick_confirmed(&files, "Configurator", viper, "", resolve), Some(files[1].path.clone()));
        // An app shown under a longer name than its shortcut still finds that shortcut by target.
        assert_eq!(pick_confirmed(&files, "ViPER4Windows Configurator", viper, "", resolve), Some(files[1].path.clone()));
        // Nothing starts the program so no shortcut is guessed from the name alone.
        let other = Path::new(r"C:\Program Files\Other\Other.exe");
        assert_eq!(pick_confirmed(&files, "Configurator", other, "", resolve), None);
    }

    #[test]
    fn the_names_a_folder_gives_its_shortcuts_are_read_from_its_desktop_ini() {
        let ini = "[.ShellClassInfo]\r\nLocalizedResourceName=@x.dll,-1\r\n\r\n[LocalizedFileNames]\r\nNotepad.lnk=@%SystemRoot%\\system32\\shell32.dll,-22042\r\nPaint.lnk=Boyama\r\nBroken.lnk=@nothing,-1\r\n=empty\r\nNoValue.lnk=\r\n\r\n[Other]\r\nX.lnk=Not this one\r\n";
        let resolve = |r: &str| (r == "@%SystemRoot%\\system32\\shell32.dll,-22042").then(|| "Not Defteri".to_string());
        let got = localized_names(ini, resolve);
        assert_eq!(got, vec![("Notepad.lnk".to_string(), "Not Defteri".to_string()), ("Paint.lnk".to_string(), "Boyama".to_string())]);
        assert!(localized_names("no sections at all", resolve).is_empty());
        // Windows writes the file in UTF-16 with a byte order mark
        let mut bytes = vec![0xFF, 0xFE];
        for u in "[LocalizedFileNames]\r\nA.lnk=Işık\r\n".encode_utf16() {
            bytes.extend(u.to_le_bytes());
        }
        assert_eq!(localized_names(&ini_text(&bytes), resolve), vec![("A.lnk".to_string(), "Işık".to_string())]);
        assert_eq!(ini_text(b"[LocalizedFileNames]"), "[LocalizedFileNames]");
    }

    #[test]
    fn a_resource_name_is_loaded_from_windows_own_files() {
        // a reference into Windows' own resources gives some text; a reference to nothing gives none
        assert!(resolve_resource("@%SystemRoot%\\system32\\shell32.dll,-22042").is_some());
        assert!(resolve_resource("@nothing-here.dll,-1").is_none());
    }

    #[test]
    fn a_packaged_app_has_no_shortcut_to_drag_and_a_classic_one_may() {
        let store = App { name: "Calculator".into(), id: "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App".into() };
        assert_eq!(shortcut_of(&store), None, "no folder is even looked at for a package");
        let classic = App { name: "Zzz-no-such-app-1f3a9".into(), id: r"{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\zzz-no-such-app-1f3a9.exe".into() };
        assert_eq!(shortcut_of(&classic), None, "nothing in the Start menu has this name");
        let own = App { name: "Notepad".into(), id: r"C:\cfg\start-pins\Notepad.lnk".into() };
        assert_eq!(shortcut_of(&own), Some(PathBuf::from(&own.id)), "our own copy, whatever the Start menu has");
    }

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rf-startdrag-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn the_drag_carries_a_copy_and_leaves_the_original_where_it_is() {
        let dir = tmp("copy");
        let original = dir.join("Paint.lnk");
        std::fs::write(&original, b"link bytes").unwrap();
        let root = dir.join("drag");
        let a = drag_copy(&original, &root).unwrap();
        let b = drag_copy(&original, &root).unwrap();
        assert_ne!(a.parent(), b.parent(), "a folder of its own for each drag");
        assert_eq!(a.file_name().unwrap(), "Paint.lnk");
        assert_eq!(std::fs::read(&a).unwrap(), b"link bytes");
        assert_eq!(std::fs::read(&original).unwrap(), b"link bytes");
        assert!(drag_copy(&dir.join("missing.lnk"), &root).is_err());
        // nothing is old enough to go yet; with a limit of nothing every folder goes, the original stays
        assert_eq!(sweep(&root, Duration::from_secs(3600)), 0);
        assert!(a.exists() && b.exists());
        assert_eq!(sweep(&root, Duration::ZERO), 2);
        assert!(!a.exists() && !b.exists() && original.exists());
        assert_eq!(sweep(&dir.join("nowhere"), Duration::ZERO), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn pinned(name: &str, aumid: Option<&str>, exe: Option<&str>, launch: Launch) -> PinnedApp {
        PinnedApp { name: name.into(), aumid: aumid.map(str::to_lowercase), exe: exe.map(str::to_lowercase), launch, icon: IconSource::File(PathBuf::from("x.exe")) }
    }

    #[test]
    fn an_app_already_on_the_dock_is_not_added_again_and_a_new_one_goes_to_the_end() {
        let chrome_from_taskbar = pinned("Chrome", None, Some(r"C:\a\chrome.exe"), Launch::Link(PathBuf::from(r"C:\cfg\dock-pins\Chrome.lnk")));
        let store = pinned("Hesap", Some("Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"), None, Launch::Packaged("Microsoft.WindowsCalculator_8wekyb3d8bbwe!App".into()));
        let mut file = PinFile::default();
        file.seed(&[chrome_from_taskbar, store]);
        // the same program through the Start menu's shortcut: found by the program
        let chrome_start = pinned("Google Chrome", None, Some(r"C:\a\Chrome.exe"), Launch::Link(PathBuf::from(r"C:\ProgramData\Start Menu\Programs\Google Chrome.lnk")));
        assert!(already_on_dock(&file, &chrome_start));
        assert!(!add_to_dock(&mut file, &chrome_start, |p| p));
        // the same package, other letter case
        let store_again = pinned("Calculator", Some("microsoft.windowscalculator_8wekyb3d8bbwe!app"), None, Launch::Packaged("microsoft.windowscalculator_8wekyb3d8bbwe!app".into()));
        assert!(!add_to_dock(&mut file, &store_again, |p| p));
        assert_eq!(file.pins.len(), 2);
        // something new goes to the end, through `keep`
        let paint = pinned("Paint", None, Some(r"C:\w\mspaint.exe"), Launch::Link(PathBuf::from(r"C:\ProgramData\Start Menu\Programs\Paint.lnk")));
        assert!(add_to_dock(&mut file, &paint, |mut p| {
            p.launch = Launch::Link(PathBuf::from(r"C:\cfg\dock-pins\Paint.lnk"));
            p
        }));
        assert_eq!(file.pins.len(), 3);
        assert_eq!(file.pins[2].name, "Paint");
        assert_eq!(file.pins[2].exe.as_deref(), Some(r"c:\w\mspaint.exe"));
        assert_eq!(file.pins[2].to_pinned().launch, Launch::Link(PathBuf::from(r"C:\cfg\dock-pins\Paint.lnk")), "the stored pin is what `keep` made");
        // and once it is there it is there
        assert!(!add_to_dock(&mut file, &paint, |p| p));
        assert_eq!(file.pins.len(), 3);
    }

    #[test]
    fn a_pin_with_no_identity_is_not_added() {
        let nameless = pinned("???", None, None, Launch::Exe { path: PathBuf::new(), args: String::new() });
        let mut file = PinFile::default();
        assert!(!add_to_dock(&mut file, &nameless, |p| p));
        assert!(file.pins.is_empty());
        assert!(!on_dock_lists(&[], &[], &nameless));
        assert!(!remove_from_dock(&mut file, &nameless));
    }

    #[test]
    fn start_pin_matches_and_removes_dock_pins_across_aumid_exe_and_left_lists() {
        let steam_dock = pinned("Steam", None, Some(r"C:\Program Files (x86)\Steam\steam.exe"), Launch::Link(PathBuf::from(r"C:\cfg\dock-pins\Steam.lnk")));
        let pwa_dock = pinned("Example App", Some("chrome._crx_abc"), Some(r"C:\Program Files\Google\Chrome\Application\chrome.exe"), Launch::Link(PathBuf::from(r"C:\cfg\dock-pins\Example.lnk")));
        let left_tool = pinned("LeftTool", None, None, Launch::Exe { path: PathBuf::from(r"C:\Tools\left.exe"), args: String::new() });
        let mut file = PinFile::default();
        file.seed(&[steam_dock.clone(), pwa_dock.clone()]);
        file.left.push(OwnPin::from_pinned(&left_tool));

        // Start menu shortcut carries an AUMID while the dock pin only has the executable path.
        let steam_start = pinned("Steam", Some("Valve.Steam.Client"), Some(r"C:\Program Files (x86)\Steam\Steam.exe"), Launch::Link(PathBuf::from(r"C:\ProgramData\Start Menu\Programs\Steam\Steam.lnk")));
        assert!(already_on_dock(&file, &steam_start));
        assert!(on_dock_lists(&[steam_dock.clone(), pwa_dock.clone()], &[left_tool.clone()], &steam_start));

        // A different AUMID sharing the same executable is not treated as the same app.
        let chrome_start = pinned("Google Chrome", Some("Chrome"), Some(r"C:\Program Files\Google\Chrome\Application\chrome.exe"), Launch::Link(PathBuf::from(r"C:\ProgramData\Start Menu\Programs\Google Chrome.lnk")));
        assert!(!already_on_dock(&file, &chrome_start));
        assert!(!on_dock_lists(&[steam_dock.clone(), pwa_dock.clone()], &[left_tool.clone()], &chrome_start));

        // Removing Steam removes the matched pin; removing a left-island launcher removes it from `left`.
        assert!(remove_from_dock(&mut file, &steam_start));
        assert_eq!(file.pins.len(), 1);
        assert_eq!(file.pins[0].name, "Example App");
        let left_start = pinned("LeftTool", Some("Vendor.LeftTool"), Some(r"C:\Tools\left.exe"), Launch::Link(PathBuf::from(r"C:\Start\LeftTool.lnk")));
        assert!(on_dock_lists(&[], &[left_tool], &left_start));
        assert!(remove_from_dock(&mut file, &left_start));
        assert!(file.left.is_empty());
        assert!(!remove_from_dock(&mut file, &steam_start));
    }

    #[test]
    fn a_packaged_app_becomes_a_package_pin_without_asking_the_shell() {
        let app = App { name: "Hesap Makinesi".into(), id: "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App".into() };
        let p = dock_pin_of(&app, None).unwrap();
        assert_eq!(p.aumid.as_deref(), Some("microsoft.windowscalculator_8wekyb3d8bbwe!app"));
        assert_eq!(p.launch, Launch::Packaged(app.id.clone()));
        assert_eq!(p.icon, IconSource::Packaged(app.id));
        assert!(p.exe.is_none());
    }

    #[test]
    fn a_copy_for_the_dock_never_takes_the_place_of_a_file_that_is_there() {
        let dir = tmp("unique");
        let from = dir.join("Start Paint.lnk");
        std::fs::write(&from, b"new").unwrap();
        let own = dir.join("dock-pins");
        std::fs::create_dir_all(&own).unwrap();
        std::fs::write(own.join("Start Paint.lnk"), b"taskbar's own copy").unwrap();
        let got = copy_link_unique(&from, &own).unwrap();
        assert_eq!(got.file_name().unwrap(), "Start Paint (2).lnk");
        assert_eq!(std::fs::read(own.join("Start Paint.lnk")).unwrap(), b"taskbar's own copy", "the one that was there is untouched");
        assert_eq!(std::fs::read(&got).unwrap(), b"new");
        let again = copy_link_unique(&from, &own).unwrap();
        assert_eq!(again.file_name().unwrap(), "Start Paint (3).lnk");
        assert!(copy_link_unique(&dir.join("missing.lnk"), &own).is_none());
        // the pin follows its copy; a program pin, a package pin and a pin whose copy fails are left as they are
        let link_pin = pinned("Paint", None, Some("c:\\w\\mspaint.exe"), Launch::Link(from.clone()));
        let kept = localized(link_pin.clone(), &own);
        assert_eq!(kept.launch, Launch::Link(own.join("Start Paint (4).lnk")));
        assert_eq!(kept.exe, link_pin.exe);
        let exe_pin = pinned("Exe", None, Some("c:\\w\\x.exe"), Launch::Exe { path: PathBuf::from("c:\\w\\x.exe"), args: String::new() });
        assert_eq!(localized(exe_pin.clone(), &own), exe_pin);
        let gone = pinned("Gone", None, Some("c:\\w\\g.exe"), Launch::Link(dir.join("missing.lnk")));
        assert_eq!(localized(gone.clone(), &own), gone);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
