//! A section heading takes less room than a row. The viewport and the keyboard share these offsets.

use rf_win::cliphist::caret;
use rf_win::dock::layout::Rect;
use rf_win::winkey::ClipKey;

pub const CELL: f32 = 40.;
pub const PAD: f32 = 8.;
pub const HEAD: f32 = 40.;
pub const SEARCH: f32 = 40.;
pub const STRIP: f32 = 36.;
pub const TITLE: f32 = 24.;
pub const FOOT: f32 = 36.;
pub const GROUPS: usize = 9;
const CHROME: f32 = 2. * PAD + HEAD + SEARCH + STRIP + FOOT;

#[derive(Clone, Copy, PartialEq)]
pub struct Layout {
    pub anchor: caret::Anchor,
    pub rect: Rect,
    pub scale: f32,
    pub width: f32,
    pub height: f32,
    pub cols: usize,
}

impl Layout {
    pub fn at(anchor: &caret::Anchor, scale: f32, work: (i32, i32, i32, i32)) -> Option<Self> {
        let width = 360_f32.min(((work.2 - work.0) as f32 / scale).floor());
        let height = (CHROME + TITLE + 6. * CELL).min(((work.3 - work.1) as f32 / scale).floor());
        if width < 2. * PAD + 4. * CELL || height < CHROME + TITLE + CELL {
            return None;
        }
        let cols = ((width - 2. * PAD) / CELL) as usize;
        let (w, h) = ((width * scale).round() as i32, (height * scale).round() as i32);
        let (x, y) = caret::place(anchor, (w, h), work);
        Some(Self { anchor: *anchor, rect: Rect::from_xywh(x, y, w, h), scale, width, height, cols })
    }

    pub fn monitor(anchor: caret::Anchor) -> Option<Self> {
        let (scale, work) = caret::monitor_at(anchor.rect.0, anchor.rect.3)?;
        Self::at(&anchor, scale, work)
    }

    pub fn viewport(self) -> f32 {
        self.height - CHROME
    }

    pub fn inset(self) -> f32 {
        (self.width - self.cols as f32 * CELL) / 2. - PAD
    }
}

pub struct Row {
    pub group: usize,
    pub first: usize,
    pub len: usize,
    pub y: f32,
    pub heading: bool,
}

impl Row {
    pub fn start(&self) -> f32 {
        if self.heading { self.y - TITLE } else { self.y }
    }
}

pub struct Grid {
    pub layout: Layout,
    pub ids: Vec<usize>,
    pub rows: Vec<Row>,
    pub selected: usize,
    pub strip: bool,
    pub scroll: f32,
    starts: Vec<usize>,
}

impl Grid {
    pub fn new(layout: Layout, recent: Vec<usize>, items: impl Iterator<Item = (usize, usize)>) -> Option<Self> {
        let offset = usize::from(!recent.is_empty());
        let items = recent.into_iter().map(|id| (id, 0)).chain(items.map(|(id, group)| (id, group + offset)));
        Self::sections(layout, items, GROUPS + offset)
    }

    pub(super) fn sections(layout: Layout, items: impl Iterator<Item = (usize, usize)>, groups: usize) -> Option<Self> {
        let mut ids = Vec::new();
        let mut rows = Vec::new();
        let mut starts = vec![0; groups];
        let mut items = items.peekable();
        let mut y = 0.;
        for (group, start) in starts.iter_mut().enumerate() {
            *start = rows.len();
            let begin = ids.len();
            while let Some(&(id, g)) = items.peek() && g == group {
                ids.push(id);
                items.next();
            }
            if ids.len() == begin {
                return None;
            }
            y += TITLE;
            for first in (begin..ids.len()).step_by(layout.cols) {
                rows.push(Row { group, first, len: (ids.len() - first).min(layout.cols), y, heading: first == begin });
                y += CELL;
            }
        }
        Some(Self { layout, ids, rows, starts, selected: 0, strip: false, scroll: 0. })
    }

    pub fn results(layout: Layout, ids: Vec<usize>) -> Self {
        let rows = (0..ids.len()).step_by(layout.cols).enumerate().map(|(i, first)| Row {
            group: 0, first, len: (ids.len() - first).min(layout.cols), y: i as f32 * CELL, heading: false,
        }).collect();
        Self { layout, ids, rows, starts: Vec::new(), selected: 0, strip: false, scroll: 0. }
    }

    pub fn has_recent(&self) -> bool {
        self.starts.len() > GROUPS
    }

    pub fn recent(&self, pos: usize) -> bool {
        self.has_recent() && pos < self.rows[self.starts[1]].first
    }

    pub fn choice(&self, index: &super::data::Index, pos: usize, tone: u8) -> usize {
        let id = self.ids[pos];
        if self.recent(pos) { id } else { index.toned(id, tone) }
    }

    pub fn clear_recent(&mut self) {
        if !self.has_recent() { return; }
        let end = self.starts[1];
        let first = self.rows[end].first;
        let height = self.rows[end].start();
        self.ids.drain(..first);
        self.rows.drain(..end);
        self.starts.remove(0);
        for start in &mut self.starts { *start -= end; }
        for row in &mut self.rows {
            row.first -= first;
            row.group -= 1;
            row.y -= height;
        }
        self.jump(0);
    }

    fn row(&self) -> usize {
        self.rows.partition_point(|r| r.first <= self.selected) - 1
    }

    pub fn active(&self) -> usize {
        if self.rows.first().is_none_or(|r| !r.heading) { return 0; }
        self.starts.partition_point(|&i| self.rows[i].start() <= self.scroll).saturating_sub(1)
    }

    pub fn visible(&self) -> std::ops::Range<usize> {
        let first = self.rows.partition_point(|r| r.y + CELL <= self.scroll);
        let end = self.rows.partition_point(|r| r.start() < self.scroll + self.layout.viewport());
        first.saturating_sub(1)..(end + 1).min(self.rows.len())
    }

    pub fn scroll_to(&mut self, top: f32) {
        let Some(last) = self.rows.last().map(|r| r.y + CELL) else { return };
        // Short symbol sections still need to reach their own heading from the strip.
        let heading = self.starts.last().map_or(0., |&i| self.rows[i].start());
        self.scroll = top.clamp(0., (last - self.layout.viewport()).max(heading));
        // Keep Enter on a visible cell even after a wheel or touchpad gesture.
        let row = &self.rows[self.row()];
        if row.y < self.scroll || row.y + CELL > self.scroll + self.layout.viewport() {
            let i = self.rows.partition_point(|r| r.y < self.scroll).min(self.rows.len() - 1);
            self.selected = self.rows[i].first;
        }
    }

    pub fn jump(&mut self, group: usize) {
        let row = &self.rows[self.starts[group]];
        self.selected = row.first;
        self.scroll_to(row.start());
    }

    pub fn resize(&mut self, layout: Layout) {
        if self.rows.is_empty() {
            self.layout = layout;
            return;
        }
        if self.layout.cols != layout.cols && !self.rows[0].heading {
            let selected = self.selected;
            *self = Self::results(layout, std::mem::take(&mut self.ids));
            self.selected = selected;
        } else if self.layout.cols != layout.cols {
            let items = self.rows.iter().flat_map(|r| self.ids[r.first..r.first + r.len].iter().map(move |&id| (id, r.group)));
            let Some(rebuilt) = Grid::sections(layout, items, self.starts.len()) else { return };
            self.rows = rebuilt.rows;
            self.starts = rebuilt.starts;
        }
        self.layout = layout;
        self.reveal();
        self.scroll_to(self.scroll);
    }

    pub fn navigate(&mut self, key: ClipKey) {
        use ClipKey::*;
        if self.ids.is_empty() { return; }
        if key == Tab {
            self.strip = !self.starts.is_empty() && !self.strip;
            return;
        }
        if self.strip {
            let group = self.active();
            match key {
                Left | Up | PageUp => self.jump(group.saturating_sub(1)),
                Right | Down | PageDown => self.jump((group + 1).min(self.starts.len() - 1)),
                Home => self.jump(0),
                End => self.jump(self.starts.len() - 1),
                Enter => {
                    self.jump(group);
                    self.strip = false;
                }
                _ => {}
            }
            return;
        }
        let i = self.row();
        let r = &self.rows[i];
        let page = (self.layout.viewport() / CELL).floor() as usize;
        self.selected = match key {
            Home => 0,
            End => self.ids.len() - 1,
            Left => self.selected.saturating_sub(1),
            Right => (self.selected + 1).min(self.ids.len() - 1),
            Up | Down | PageUp | PageDown => {
                let step = if matches!(key, PageUp | PageDown) { page } else { 1 };
                let next = if matches!(key, Up | PageUp) { i.saturating_sub(step) } else { (i + step).min(self.rows.len() - 1) };
                let row = &self.rows[next];
                row.first + (self.selected - r.first).min(row.len - 1)
            }
            _ => return,
        };
        self.reveal();
    }

    fn reveal(&mut self) {
        let row = &self.rows[self.row()];
        let top = if row.heading { row.start() } else { row.y };
        self.scroll = self.scroll.min(top).max(row.y + CELL - self.layout.viewport());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fit(scale: f32) -> Layout {
        let a = caret::Anchor { rect: (-20, 900, -20, 920), kind: caret::AnchorKind::Caret };
        Layout::at(&a, scale, (-1500, 0, 0, 1000)).unwrap()
    }

    #[test]
    fn scaled_panel_flips_and_clamps_on_the_caret_monitor() {
        for scale in [1., 1.5, 2.] {
            let l = fit(scale);
            assert_eq!((l.cols, l.inset(), l.viewport()), (8, 12., 264.));
            assert_eq!((l.rect.right, l.rect.bottom), (0, 896));
            assert_eq!(l.rect.width(), (360. * scale) as i32);
            assert!(l.rect.contains(l.rect.left, l.rect.top));
            assert!(!l.rect.contains(l.rect.right, l.rect.bottom - 1));
            assert!(!l.rect.contains(l.rect.left, l.rect.bottom));
        }
    }

    #[test]
    fn a_smaller_work_area_keeps_the_same_choice_visible() {
        let l = fit(1.5);
        let mut g = Grid::new(l, vec![], (0..900).map(|i| (i, i / 100))).unwrap();
        g.selected = 407;
        g.resize(Layout::at(&l.anchor, 2., (-520, 0, 0, 560)).unwrap());
        assert_eq!(g.layout.cols, 6);
        assert_eq!(g.ids[g.selected], 407);
        let r = &g.rows[g.row()];
        assert!(r.y >= g.scroll && r.y + CELL <= g.scroll + g.layout.viewport());
        assert!(Layout::at(&l.anchor, 2., (0, 0, 160, 160)).is_none());
    }

    #[test]
    fn empty_and_short_results_have_no_category_offsets() {
        let l = fit(1.);
        assert_eq!(l.height, 432.);
        let mut g = Grid::results(l, Vec::new());
        g.navigate(ClipKey::End);
        g.scroll_to(12.);
        g.resize(l);
        assert!(g.visible().is_empty());
        let mut g = Grid::results(l, (0..10).collect());
        assert_eq!(g.rows[0].y, 0.);
        g.selected = 5;
        g.navigate(ClipKey::Down);
        assert_eq!(g.selected, 9);
        g.resize(Layout::at(&l.anchor, 2., (-520, 0, 0, 560)).unwrap());
        assert_eq!((g.selected, g.rows[1].first), (9, 6));
    }

    #[test]
    fn only_browse_and_unmodified_search_hits_follow_the_tone() {
        let index = crate::emoji_panel::data::cached("tr").unwrap();
        let id = |s: &str| index.entries().iter().position(|e| e.sequence.as_ref() == s).unwrap();
        let wave = id("👋");
        let g = Grid::new(fit(1.), vec![wave], (0..GROUPS).map(|group| (wave, group))).unwrap();
        assert_eq!(g.choice(&index, 0, 3), wave);
        assert_eq!(g.choice(&index, 1, 3), id("👋🏽"));
        let g = Grid::results(fit(1.), vec![wave, id("👋🏻")]);
        assert_eq!(g.choice(&index, 0, 3), id("👋🏽"));
        assert_eq!(g.choice(&index, 1, 3), id("👋🏻"));
        assert_eq!(index.words(g.choice(&index, 0, 3)).unwrap().0.name, "el sallama: orta cilt tonu");
    }

    #[test]
    fn recent_is_a_separate_section_even_when_a_choice_also_appears_below() {
        let l = fit(1.);
        let mut g = Grid::new(l, (0..9).collect(), (0..900).map(|i| (i, i / 100))).unwrap();
        assert!(g.recent(8) && !g.recent(9));
        assert_eq!(g.rows[2].start(), TITLE + 2. * CELL);
        g.navigate(ClipKey::Tab);
        g.navigate(ClipKey::Right);
        assert_eq!((g.active(), g.selected, g.ids[g.selected]), (1, 9, 0));
        g.resize(Layout::at(&l.anchor, 2., (-400, 0, 0, 560)).unwrap());
        assert!(g.recent(8) && !g.recent(9));
        g.navigate(ClipKey::End);
        assert_eq!((g.active(), g.selected), (9, 809));
        g.clear_recent();
        assert!(!g.has_recent());
        assert_eq!((g.active(), g.selected, g.scroll, g.rows[0].y), (0, 0, 0., TITLE));
        g.navigate(ClipKey::End);
        assert_eq!((g.active(), g.selected), (8, 800));
    }

    #[test]
    fn a_short_row_clamps_the_column_and_headings_are_skipped() {
        let mut g = Grid::new(fit(1.), vec![], (0..900).map(|i| (i, i / 100))).unwrap();
        g.selected = 95;
        g.navigate(ClipKey::Down);
        assert_eq!(g.selected, 99);
        g.navigate(ClipKey::Down);
        assert_eq!(g.selected, 103);
        assert!(g.visible().contains(&g.row()));
        g.navigate(ClipKey::Home);
        assert_eq!(g.scroll, 0.);
        g.navigate(ClipKey::Tab);
        g.navigate(ClipKey::End);
        assert_eq!((g.active(), g.selected), (8, 800));
        g.navigate(ClipKey::Enter);
        g.navigate(ClipKey::End);
        assert_eq!(g.selected, 899);
        g.scroll_to(-50.);
        assert_eq!(g.selected, 0);
    }
}
