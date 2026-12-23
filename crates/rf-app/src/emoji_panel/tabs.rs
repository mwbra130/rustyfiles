//! Text choices keep their exact spacing and punctuation when pasted.

use rf_win::shellhost::input_panel::View;
use rf_win::winkey::{ClipKey, PanelMode};
use super::grid::{Grid, Layout, SEARCH};
use crate::t;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Tab { Emoji, Kaomoji, Symbols, Clipboard }

impl Tab {
    pub const ALL: [Self; 4] = [Self::Emoji, Self::Kaomoji, Self::Symbols, Self::Clipboard];

    pub fn shortcut(view: View) -> Self {
        match view {
            View::Emoji => Self::Emoji,
            View::Clipboard => Self::Clipboard,
        }
    }

    pub fn mode(self) -> PanelMode {
        match self {
            Self::Emoji => PanelMode::Search,
            Self::Clipboard => PanelMode::Clipboard,
            _ => PanelMode::Browse,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Emoji => t!("Emoji"),
            Self::Kaomoji => t!("Kaomoji"),
            Self::Symbols => t!("Semboller"),
            Self::Clipboard => t!("Pano"),
        }
    }

    pub fn step(self, key: ClipKey, rtl: bool) -> Self {
        let i = self as usize;
        match key {
            ClipKey::Home => Self::Emoji,
            ClipKey::End => Self::Clipboard,
            ClipKey::Left | ClipKey::Right if (key == ClipKey::Left) != rtl => Self::ALL[(i + 3) % 4],
            ClipKey::Left | ClipKey::Right => Self::ALL[(i + 1) % 4],
            _ => self,
        }
    }
}

const FACES: [&[&str]; 6] = [
    &["(＾▽＾)", "(◕‿◕)", "(≧▽≦)", "(⌒‿⌒)", "(´｡• ᵕ •｡')", "(•‿•)", "ヽ(・∀・)ﾉ", "(⌒▽⌒)☆", "(*^ω^)", "(๑˃ᴗ˂)ﻭ", "٩(◕‿◕｡)۶", "＼(＾▽＾)／"],
    &["(♡‿♡)", "(´♡‿♡')", "(♥ω♥*)", "(っ˘з(˘⌣˘ )", "♡( ◡‿◡ )", "( ˘ ³˘)♥", "(づ｡◕‿‿◕｡)づ", "(｡♥‿♥｡)", "♡＾▽＾♡", "( ˶ᵔ ᵕ ᵔ˶ )"],
    &["(╥﹏╥)", "(T_T)", "(；ω；)", "(｡•́︿•̀｡)", "(ಥ﹏ಥ)", "(ノ_<。)", "(╯︵╰,)", "(つω'｡)", "(｡•́︵•̀｡)", "(；⌣̀_⌣́)"],
    &["(╯°□°)╯︵ ┻━┻", "┬─┬ ノ( ゜-゜ノ)", "(ಠ_ಠ)", "(¬_¬)", "(눈_눈)", "(＃￣ω￣)", "(ง •̀_•́)ง", "(＃＞＜)", "(╬ Ò﹏Ó)", "凸(￣ヘ￣)"],
    &[r"¯\_(ツ)_/¯", "(⊙_⊙)", "(・_・ヾ", "(°ロ°) !", "(・・;)", "(ー_ーゞ", "(・・ ) ?", "(⊙.☉)7", "(＠_＠)", "(￣～￣;)"],
    &["(=^･ω･^=)", "ʕ•ᴥ•ʔ", "U・ᴥ・U", "(=^‥^=)", "(•ө•)", "(ᵔᴥᵔ)", "／(•ㅅ•)＼", "(=①ω①=)", "ʕっ•ᴥ•ʔっ", "ฅ^•ﻌ•^ฅ"],
];

const SYMBOLS: [&str; 6] = [
    "…·•‣⁃—–―‘’“”«»‹›„‟‚′″¡¿§¶†‡※©®™°",
    "±×÷−≈≠≤≥∞√∑∏∫∂∆∇∈∉∅∩∪⊂⊃∧∨¬∀∃∴∵∝≡",
    "←↑→↓↔↕↖↗↘↙⇐⇑⇒⇓⇔⇕↩↪↺↻↰↱↲↳➜➝➞➟➠➤➥➦",
    "₺€£¥$¢₹₽₩₴₫₪฿₱₦₡₲₵₸₿¤ƒ₭₮₨₼₾₢",
    "αβγδεζηθικλμνξοπρστυφχψωΓΔΘΛΞΠΣΩ",
    "●○◐◑◉◎■□▪▫▲△▼▽◆◇◀▶★☆♥♡♠♣♦✓✔✗✘♪♫♬",
];

pub(super) struct TextGrid {
    pub grid: Grid,
    pub items: Vec<String>,
    pub names: [&'static str; 6],
    pub faces: bool,
}

impl TextGrid {
    fn fit(mut layout: Layout, faces: bool) -> Layout {
        // The field's row belongs to the viewport on both text tabs.
        layout.height += SEARCH;
        if faces { layout.cols = (layout.cols / 4).max(1); }
        layout
    }

    pub fn new(layout: Layout, faces: bool) -> Self {
        let names = if faces {
            [t!("Mutlu"), t!("Sevgi"), t!("Üzgün"), t!("Kızgın"), t!("Şaşkın"), t!("Hayvanlar")]
        } else {
            [t!("Noktalama"), t!("Matematik"), t!("Oklar"), t!("Para birimleri"), t!("Yunan harfleri"), t!("Şekiller")]
        };
        let mut items = Vec::new();
        let mut groups = Vec::new();
        for g in 0..names.len() {
            let first = items.len();
            if faces {
                items.extend(FACES[g].iter().map(|s| s.to_string()));
            } else {
                items.extend(SYMBOLS[g].chars().map(|c| c.to_string()));
            }
            groups.extend((first..items.len()).map(|id| (id, g)));
        }
        let grid = Grid::sections(Self::fit(layout, faces), groups.into_iter(), names.len()).expect("six nonempty text groups");
        Self { grid, items, names, faces }
    }

    pub fn resize(&mut self, layout: Layout) {
        self.grid.resize(Self::fit(layout, self.faces));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rf_win::cliphist::caret::{Anchor, AnchorKind};

    #[test]
    fn tabs_wrap_and_mirror() {
        for tab in Tab::ALL {
            assert_eq!(tab.step(ClipKey::Right, false).step(ClipKey::Right, true), tab);
        }
        assert_eq!(Tab::Emoji.step(ClipKey::Left, false), Tab::Clipboard);
        assert_eq!(Tab::Clipboard.step(ClipKey::Right, false), Tab::Emoji);
    }

    #[test]
    fn literal_text_survives_resize_and_short_groups_are_reachable() {
        let a = Anchor { rect: (0, 0, 1, 2), kind: AnchorKind::Caret };
        let fit = |w| Layout::at(&a, 1., (0, 0, w, 900)).unwrap();
        for faces in [false, true] {
            let mut t = TextGrid::new(fit(360), faces);
            assert_eq!(t.items.len(), if faces { 62 } else { 188 });
            assert_eq!(t.items.iter().collect::<std::collections::HashSet<_>>().len(), t.items.len());
            assert_eq!(t.grid.layout.viewport(), 304.);
            assert_eq!(t.grid.layout.cols, if faces { 2 } else { 8 });
            for i in 0..6 {
                t.grid.jump(i);
                assert_eq!(t.grid.active(), i);
            }
            let item = if faces { r"¯\_(ツ)_/¯" } else { "₺" };
            t.grid.selected = t.items.iter().position(|s| s == item).unwrap();
            t.resize(fit(210));
            assert_eq!(t.grid.layout.cols, if faces { 1 } else { 4 });
            assert_eq!(t.items[t.grid.selected], item);
            if faces {
                assert!(t.items.iter().any(|s| s == "(╯°□°)╯︵ ┻━┻"));
            }
        }
    }
}
