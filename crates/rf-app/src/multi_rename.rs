//! Several items renamed in place at once (issue 435, setting "F2 renames several items in place", off by default: then F2 on several
//! items opens the bulk rename window as before).
//!
//! F2 on a selection of several items opens the usual rename box on one of them (the item under the cursor, the LEADING one); the
//! other selected rows show the names they are getting, live. Every edit in the box (a character typed or deleted, a paste, a
//! selection replaced) is made in the other names too, from their start or from their end (`rf_core::rename::carry_edit` says how it
//! chooses), so Home, Delete takes the first character off all of them and typing at the end adds to all of them. With "the whole name
//! is selected" on (off by default) the box opens with the name selected instead, as File Explorer opens it: a typed name replaces the
//! whole name in every one of them, and they are numbered when they end up the same (`rf_core::rename::number_same_names`). A right
//! click in the box inserts, at the cursor, a number (each item its place in the view, from the top), today's date, or the item's own
//! date of creation or change. Enter (or a click elsewhere) applies the names with the bulk rename's swap-safe plan, each one
//! undoable; Escape leaves them as they were.
//!
//! The pure part (the edit, the tokens) is `rf_core::rename`; this file holds the state of one such rename and its wiring.

use rf_ui::input::{InputEvent, InputState};
use gpui::*;
use rf_core::rename::{self, RenameError};

use crate::folder_view::{FolderView, RenameInput};
use crate::t;

/// One item of the rename.
pub struct Item {
    pub ei: u32,
    /// Its name when the rename began (rows find their item by it).
    pub old: String,
    /// What its box holds: the name, or the name without its extension when the list hides extensions.
    pub text: String,
    /// The extension the list hides for it (with its dot), put back when the name is applied.
    pub hidden_ext: Option<String>,
    /// The extension `text` shows (with its dot; empty for a folder, or when the list hides it): an edit of the names leaves it alone
    /// (`rename::carry_edit`).
    shown_ext: String,
}

/// The rename under way.
pub struct Multi {
    /// The item whose box the user types in.
    pub lead: u32,
    /// Every item, the leading one too, in the view's order (the numbers count in it).
    pub items: Vec<Item>,
    /// The leading box's text after the last edit that was passed on.
    before: String,
    /// A token was inserted: the names are filled in item by item (`rename::fill_tokens`).
    tokens: bool,
}

impl Multi {
    /// The name a row shows for the item that had the name `old`.
    pub fn shown_named(&self, old: &str, modified_ms: i64, created_ms: i64) -> Option<String> {
        let k = self.items.iter().position(|i| i.old == old)?;
        Some(self.shown_at(k, modified_ms, created_ms))
    }

    /// Numbers follow the order when F2 was pressed, even if the folder has since been listed again.
    fn shown_at(&self, k: usize, modified_ms: i64, created_ms: i64) -> String {
        let text = &self.items[k].text;
        if self.tokens { rename::fill_tokens(text, k as i64 + 1, modified_ms, created_ms) } else { text.clone() }
    }
}

/// What the box's right-click menu can insert.
#[derive(Clone, Copy)]
enum Token {
    Number,
    Today,
    Created,
    Modified,
}

impl FolderView {
    /// F2 on several items with the setting on: the names are edited in place. False when that cannot be (items of different folders,
    /// inside an archive, a read-only place): the caller opens the bulk rename window instead.
    pub(crate) fn begin_multi_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.shell_read_only(cx) {
            return false;
        }
        let order: Vec<u32> = self.visible.iter().copied().filter(|ei| self.selected.contains(ei)).collect();
        if order.len() < 2 {
            return false;
        }
        let Some(dir) = self.parent_of(order[0]).map(|d| d.to_path_buf()) else { return false };
        if rf_win::ftp::is_remote(&dir)
            || order.iter().any(|&ei| self.parent_of(ei) != Some(dir.as_path()))
            || crate::archive_view::split_inside(&dir.join(&*self.entry(order[0]).name)).is_some()
        {
            return false;
        }
        let lead = self.cursor_entry().filter(|ei| order.contains(ei)).unwrap_or(order[0]);
        let items: Vec<Item> = order
            .iter()
            .map(|&ei| {
                let hidden_ext = self.hidden_extension(ei, cx);
                let current = self.name_on_disk(ei);
                let text = match &hidden_ext {
                    Some(ext) => current[..current.len() - ext.len()].to_string(),
                    None => current.clone(),
                };
                let e = self.entry(ei);
                let shown_ext = if e.is_dir() || hidden_ext.is_some() { String::new() } else { crate::ops::name_parts(&current, false).1.to_string() };
                Item { ei, old: e.name.to_string(), text, hidden_ext, shown_ext }
            })
            .collect();
        let lead_text = items.iter().find(|i| i.ei == lead).map(|i| i.text.clone()).unwrap_or_default();
        // the cursor at the end of the name (before a shown extension): a selection replaced would replace different parts of names of
        // different lengths
        let e = self.entry(lead);
        let current = self.name_on_disk(lead);
        let stem_len = crate::ops::name_parts(&current, e.is_dir()).0.len();
        let at = if e.is_dir() || self.hidden_extension(lead, cx).is_some() { lead_text.len() } else { stem_len.min(lead_text.len()) };
        // the leading box holds the name in the isolate the row shows it in (issue 3527)
        let (lead_shown, name_at) = crate::rtl::edit_text(&lead_text);
        let (input, sub) = if self.uses_multiline_rename() {
            let max_rows = self.grid_rename_max_rows();
            let inp = cx.new(|cx| crate::text_menu::rename_area(lead_shown.clone(), max_rows, window, cx));
            let sub = cx.subscribe_in(&inp, window, |this, state, ev: &InputEvent, window, cx| match ev {
                InputEvent::Change => {
                    crate::rtl::keep_edit_isolate(state, window, cx);
                    this.multi_sync(cx);
                }
                InputEvent::PressEnter { .. } => this.commit_multi_rename(window, cx),
                // (the box's own menu takes the focus while it is open: that is no leaving)
                InputEvent::Blur if !crate::fluent_menu::is_open(cx) => this.commit_multi_rename(window, cx),
                _ => {}
            });
            (RenameInput::Multi(inp), sub)
        } else {
            let inp = cx.new(|cx| InputState::new(window, cx).default_value(lead_shown.clone()));
            let sub = cx.subscribe_in(&inp, window, |this, state, ev: &InputEvent, window, cx| match ev {
                InputEvent::Change => {
                    crate::rtl::keep_edit_isolate(state, window, cx);
                    this.multi_sync(cx);
                }
                InputEvent::PressEnter { .. } => this.commit_multi_rename(window, cx),
                // (the box's own menu takes the focus while it is open: that is no leaving)
                InputEvent::Blur if !crate::fluent_menu::is_open(cx) => this.commit_multi_rename(window, cx),
                _ => {}
            });
            (RenameInput::Single(inp), sub)
        };
        input.set_context_menu_enabled(false, cx);
        input.focus(window, cx);
        // the whole name selected, when the setting says so: a typed name then replaces it in every one of them, and `number_same_names`
        // numbers them when they end up the same, like File Explorer. Otherwise the cursor at the end of the name (before a shown
        // extension), the box as issue 435 has it: what is typed is added to all of them
        if cx.global::<crate::settings::Settings>().rename_several_select_all {
            input.set_selected_range(name_at..name_at + at, cx);
        } else {
            input.set_selected_range(name_at + at..name_at + at, cx);
        }
        self.set_renaming(Some((lead, input)), Some(sub));
        self.multi = Some(Multi { lead, items, before: lead_text, tokens: false });
        cx.notify();
        true
    }

    /// The leading box changed: the same edit is made in the other names.
    fn multi_sync(&mut self, cx: &mut Context<Self>) {
        let own = |text: &str| crate::rtl::strip_edit_marks(&crate::folder_view::strip_rename_newlines(text));
        let Some((now, replaced)) = self.renaming.as_ref().map(|(_, i)| (own(&i.value(cx)), i.replaced(cx).map(|t| own(&t)))) else { return };
        let Some(m) = self.multi.as_mut() else { return };
        if now == m.before {
            return;
        }
        let lead_ext = m.items.iter().find(|i| i.ei == m.lead).map(|i| i.shown_ext.clone()).unwrap_or_default();
        for it in &mut m.items {
            it.text = if it.ei == m.lead { now.clone() } else { rename::carry_edit(&it.text, &it.shown_ext, &m.before, &now, &lead_ext, replaced.as_deref()) };
        }
        m.before = now;
        cx.notify();
    }

    /// A right click in the leading box: what can be inserted at the cursor.
    pub(crate) fn multi_rename_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use crate::fluent_menu::{Item as MenuItem, Menu, MenuIcon};
        use rf_ui::IconName as L;
        let me = cx.entity().downgrade();
        let row = |label: &'static str, icon: L, token: Token| {
            let me = me.clone();
            MenuItem::action(crate::i18n::t(label), MenuIcon::Lucide(icon), move |window, cx| {
                let _ = me.update(cx, |v, cx| v.multi_insert(token, window, cx));
            })
        };
        let items = vec![
            row("Sıra numarası ekle", L::Hash, Token::Number),
            row("Bugünün tarihini ekle", L::Calendar, Token::Today),
            row("Oluşturma tarihini ekle", L::CalendarPlus, Token::Created),
            row("Değiştirme tarihini ekle", L::CalendarClock, Token::Modified),
        ];
        crate::fluent_menu::show(Menu { quick: Vec::new(), items }, window.mouse_position(), window, cx);
    }

    fn multi_insert(&mut self, token: Token, window: &mut Window, cx: &mut Context<Self>) {
        let Some(count) = self.multi.as_ref().map(|m| m.items.len()) else { return };
        let Some(input) = self.renaming.as_ref().map(|(_, i)| i.clone()) else { return };
        let text = match token {
            // as wide as the last number (01..12, 001..120), at least two digits
            Token::Number => format!("{{n:0{}}}", count.to_string().len().max(2)),
            Token::Today => "{today}".to_string(),
            Token::Created => "{created}".to_string(),
            Token::Modified => "{date}".to_string(),
        };
        input.focus(window, cx);
        input.insert(text, window, cx);
        if let Some(m) = self.multi.as_mut() {
            m.tokens = true;
        }
        // (the insert is a quiet one: no Change comes for it)
        self.multi_sync(cx);
    }

    /// Enter, or a press outside the box: the names are applied.
    pub(crate) fn commit_multi_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.multi_sync(cx);
        let Some(m) = self.multi.take() else { return };
        self.set_renaming(None, None);
        window.focus(&self.focus, cx);
        let Some(dir) = self.parent_of(m.lead).map(|d| d.to_path_buf()) else { return };
        let fix = cx.global::<crate::settings::Settings>().fix_name_characters;
        let mut pairs: Vec<(String, String)> = Vec::new();
        let mut problems: Vec<String> = Vec::new();
        for (k, it) in m.items.iter().enumerate() {
            let e = self.entry(it.ei);
            let old = self.name_on_disk(it.ei);
            let shown = m.shown_at(k, e.modified_ms, e.created_ms);
            let mut text = shown.trim().to_string();
            if fix {
                text = rename::tidy_name(&text);
            }
            let new = match &it.hidden_ext {
                Some(ext) if !text.is_empty() => format!("{text}{ext}"),
                _ => text,
            };
            if let Err(err) = rename::validate(&new) {
                problems.push(format!("{old} → {new}: {}", crate::i18n::td(&err.to_string())));
            }
            pairs.push((old, new));
        }
        // the new names among themselves, and against the folder's other items
        let lower = |s: &str| s.to_lowercase();
        let olds: std::collections::HashSet<String> = pairs.iter().map(|(o, _)| lower(o)).collect();
        // one name for all of them: numbered as File Explorer numbers them, "name (1)", "name (2)"... (discussion 1214); a number that
        // another item of the folder (not one of these) already has is skipped
        let news: Vec<String> = pairs.iter().map(|(_, n)| n.clone()).collect();
        let style = cx.global::<crate::settings::Settings>().same_name_number;
        let is_dir = |i: usize| self.entry(m.items[i].ei).is_dir();
        // The names there are, from the list. On a network drive the disk is not asked beside it: that is a wait for each file, on this
        // thread (a name that came since the last listing is refused by the rename itself).
        // Renaming a few items in a huge folder does not lowercase every name in it first: the
        // names are scanned for each candidate, and the answer remembered. A big rename, whose
        // numbering asks about many names, builds the set as before.
        let names: Vec<&str> = (0..self.entries.len() as u32)
            .filter(|&i| self.parent_of(i).is_some_and(|d| d == dir))
            .map(|i| &*self.entry(i).name)
            .collect();
        let listed: Option<std::collections::HashSet<String>> =
            (pairs.len() > 64).then(|| names.iter().map(|n| lower(n)).collect());
        let scanned: std::cell::RefCell<std::collections::HashMap<String, bool>> = Default::default();
        let ask_disk = !rf_win::localized::is_network(&dir);
        // Each candidate is lowercased once and that one string is checked against both sets.
        let taken_lower = |key: &str, n: &str| {
            if olds.contains(key) {
                return false;
            }
            let in_list = match &listed {
                Some(listed) => listed.contains(key),
                None => {
                    if let Some(yes) = scanned.borrow().get(key) {
                        *yes
                    } else {
                        let yes = names.iter().any(|name| name.eq_ignore_ascii_case(n) || (!name.is_ascii() && lower(name) == key));
                        scanned.borrow_mut().insert(key.to_string(), yes);
                        yes
                    }
                }
            };
            in_list || (ask_disk && dir.join(n).exists())
        };
        let taken = |n: &str| taken_lower(&lower(n), n);
        if let Some(numbered) = rename::number_same_names(&news, is_dir, |n| style.text(n), |n| taken(n)) {
            problems.clear();
            for ((old, new), n) in pairs.iter_mut().zip(numbered) {
                *new = n;
                if let Err(err) = rename::validate(new) {
                    problems.push(format!("{old} → {new}: {}", crate::i18n::td(&err.to_string())));
                }
            }
        }
        let mut seen = std::collections::HashSet::new();
        for (old, new) in &pairs {
            if new.is_empty() {
                continue;
            }
            let lowered = lower(new);
            if seen.contains(&lowered) {
                problems.push(format!("{old} → {new}: {}", crate::i18n::td(&RenameError::Duplicate.to_string())));
            } else {
                if taken_lower(&lowered, new) {
                    problems.push(format!("{old} → {new}: {}", crate::i18n::td(&RenameError::Exists.to_string())));
                }
                seen.insert(lowered);
            }
        }
        pairs.retain(|(o, n)| o != n);
        if !problems.is_empty() {
            problems.dedup();
            let more = problems.len().saturating_sub(8);
            let mut msg = problems.into_iter().take(8).collect::<Vec<_>>().join("\n");
            if more > 0 {
                msg.push_str(&format!("\n… +{more}"));
            }
            msg.push_str("\n\n");
            msg.push_str(t!("Hiçbir öğe yeniden adlandırılmadı."));
            crate::prompt::notice(t!("Yeniden adlandır").to_string(), msg, window, cx);
            cx.notify();
            return;
        }
        if pairs.is_empty() {
            cx.notify();
            return;
        }
        let names: Vec<String> = pairs.iter().map(|(_, n)| n.clone()).collect();
        self.select_when_listed(names, cx);
        let work = cx.background_spawn(async move { crate::bulk_rename::run_plan(&dir, &pairs) });
        cx.spawn_in(window, async move |_, cx| {
            let (done, errors) = work.await;
            let _ = cx.update(|_, cx| {
                crate::tags::renamed(cx, &done);
                crate::places::pins_follow_batch(cx, &done);
            });
            if !errors.is_empty() {
                let _ = cx.update(|window, cx| {
                    crate::prompt::notice(t!("Yeniden adlandır").to_string(), errors.join("\n"), window, cx);
                });
            }
        })
        .detach();
        cx.notify();
    }

    /// The name a row shows: while several items are renamed in place, the name an item is getting; else as [`row_name`] says.
    pub(crate) fn row_label(&self, e: &rf_core::Entry, ext: crate::folder_view::ExtDisplay, renamed: Option<&(std::sync::Arc<str>, std::sync::Arc<str>)>) -> String {
        self.multi
            .as_ref()
            .and_then(|m| m.shown_named(&e.name, e.modified_ms, e.created_ms))
            .unwrap_or_else(|| crate::folder_view::row_name(e, ext, renamed))
    }

    /// Escape: the names stay as they were.
    pub(crate) fn cancel_multi_rename(&mut self) {
        self.multi = None;
    }

    /// Re-resolves `self.multi` entry indices after `swap_in`, or cancels multi-rename if any item disappeared.
    /// `places`: where each old entry went, for results of several folders, where a name can stand more than once.
    pub(crate) fn rebind_multi_after_swap(&mut self, places: Option<&[u32]>) {
        let Some(m) = self.multi.as_mut() else { return };
        let bound = match places {
            Some(remap) => move_multi_indices(m, remap),
            None => rebind_multi_indices(m, &self.entries),
        };
        if !bound {
            self.multi = None;
            self.set_renaming(None, None);
        }
    }
}

/// False, and nothing changed, when one of the items is gone.
fn move_multi_indices(m: &mut Multi, remap: &[u32]) -> bool {
    let to = |ei| crate::folder_view::moved_entry(ei, remap);
    let Some(lead) = to(m.lead) else { return false };
    let Some(eis) = m.items.iter().map(|it| to(it.ei)).collect::<Option<Vec<_>>>() else { return false };
    m.lead = lead;
    for (it, ei) in m.items.iter_mut().zip(eis) {
        it.ei = ei;
    }
    true
}

fn rebind_multi_indices(m: &mut Multi, entries: &[rf_core::Entry]) -> bool {
    let Some(lead) = m.items.iter().position(|i| i.ei == m.lead) else { return false };
    // A refresh during a large rename used to search the whole listing for each selected name.
    // Look up just those names in one pass. For a few items the direct searches cost less.
    let indices = (m.items.len() > 16).then(|| {
        let mut wanted: std::collections::HashMap<_, _> = m.items.iter().map(|it| (it.old.as_str(), None)).collect();
        let mut left = wanted.len();
        for (ei, e) in entries.iter().enumerate() {
            if let Some(slot) = wanted.get_mut(e.name.as_ref()) && slot.is_none() {
                *slot = Some(ei as u32);
                left -= 1;
                if left == 0 {
                    break;
                }
            }
        }
        wanted
    });
    let mut new_eis = Vec::with_capacity(m.items.len());
    for it in &m.items {
        let ei = match &indices {
            Some(by_name) => by_name[it.old.as_str()],
            None => entries.iter().position(|e| e.name.as_ref() == it.old.as_str()).map(|i| i as u32),
        };
        let Some(ei) = ei else { return false };
        new_eis.push(ei);
    }
    m.lead = new_eis[lead];
    for (it, ei) in m.items.iter_mut().zip(new_eis) {
        it.ei = ei;
    }
    true
}

#[cfg(test)]
mod tests {
    use rf_core::{Entry, EntryKind};

    use super::{Item, Multi, move_multi_indices, rebind_multi_indices};

    fn entry(name: &str) -> Entry {
        Entry::new(name, EntryKind::File, 0, 0, 0, 0)
    }

    #[test]
    fn results_of_the_same_name_in_two_folders_stay_apart_when_another_result_goes() {
        let item = |ei| Item { ei, old: "report.pdf".into(), text: String::new(), hidden_ext: None, shown_ext: String::new() };
        let mut m = Multi { lead: 2, items: vec![item(0), item(2)], before: String::new(), tokens: false };
        assert!(move_multi_indices(&mut m, &[0, u32::MAX, 1]));
        assert_eq!((m.lead, m.items[0].ei, m.items[1].ei), (1, 0, 1));
        assert!(!move_multi_indices(&mut m, &[0, u32::MAX]), "one of them is gone: the rename ends");
    }

    #[test]
    fn a_refresh_keeps_the_same_file_under_the_cursor_and_the_original_numbering() {
        let items = (0..20).map(|i| Item {
            ei: i, old: format!("Photo{i}.jpg"), text: "{n:02}.jpg".into(), hidden_ext: None, shown_ext: ".jpg".into(),
        }).collect();
        let mut m = Multi { lead: 5, items, before: String::new(), tokens: true };
        let mut entries: Vec<_> = m.items.iter().rev().map(|it| entry(&it.old)).collect();
        entries.insert(0, entry("photo5.jpg"));
        entries.push(entry("Photo5.jpg"));
        assert!(rebind_multi_indices(&mut m, &entries));
        assert_eq!(m.lead, 15);
        assert_eq!(m.shown_named("Photo5.jpg", 0, 0).as_deref(), Some("06.jpg"));
        for (k, item) in m.items.iter().enumerate() {
            assert_eq!(item.ei as usize, 20 - k);
            assert_eq!(m.shown_at(k, 0, 0), format!("{:02}.jpg", k + 1));
        }

        entries.remove(1);
        assert!(!rebind_multi_indices(&mut m, &entries));
        assert_eq!(m.lead, 15);
        assert_eq!(m.items[0].ei, 20);
    }

    #[test]
    fn rebind_multi_indices_updates_on_reorder_and_cancels_on_delete() {
        let mut m = Multi {
            lead: 0,
            items: vec![
                Item { ei: 0, old: "a.txt".into(), text: "x".into(), hidden_ext: None, shown_ext: ".txt".into() },
                Item { ei: 1, old: "b.txt".into(), text: "y".into(), hidden_ext: None, shown_ext: ".txt".into() },
            ],
            before: "x".into(),
            tokens: false,
        };
        let reordered = vec![entry("other.txt"), entry("b.txt"), entry("a.txt")];
        assert!(rebind_multi_indices(&mut m, &reordered));
        assert_eq!(m.lead, 2);
        assert_eq!(m.items[0].ei, 2);
        assert_eq!(m.items[1].ei, 1);

        let deleted = vec![entry("other.txt"), entry("a.txt")];
        assert!(!rebind_multi_indices(&mut m, &deleted));
    }
}
