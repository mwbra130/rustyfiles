//! Tags as a GPUI global, persisted to %APPDATA%\rustyfiles\tags.json.

use std::path::PathBuf;

use gpui::*;
use rf_core::tags::TagStore;

pub struct Tags(pub TagStore);
impl Global for Tags {}

fn path() -> Option<PathBuf> {
    crate::settings::app_dir().map(|d| d.join("tags.json"))
}

pub fn load() -> Tags {
    Tags(path().map(|p| TagStore::load(&p)).unwrap_or_default())
}

/// The tagged paths at or under `roots`: what a move of them has to carry along (asked before the move starts).
pub fn under(cx: &App, roots: &[PathBuf]) -> Vec<PathBuf> {
    cx.try_global::<Tags>().map(|t| t.0.under(roots)).unwrap_or_default()
}

/// Tags go where a finished move took their items (`moves` from `rf_core::tags::moved_to`).
/// The deepest first: a folder's move carries what is tagged inside it, so an item with a
/// place of its own in the list (a "keep both" name) must land before its folder is read.
pub fn follow(cx: &mut App, moves: &[(PathBuf, PathBuf)]) {
    if !moves.is_empty() {
        let mut moves: Vec<&(PathBuf, PathBuf)> = moves.iter().collect();
        moves.sort_by_key(|(from, _)| std::cmp::Reverse(from.components().count()));
        update(cx, |t| moves.iter().for_each(|(from, to)| t.moved(from, to)));
    }
}

pub fn update(cx: &mut App, f: impl FnOnce(&mut TagStore)) {
    static GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    cx.update_global::<Tags, _>(|t, _| f(&mut t.0));
    let snapshot = cx.global::<Tags>().0.clone();
    let seq = GEN.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
    std::thread::spawn(move || {
        if GEN.load(std::sync::atomic::Ordering::SeqCst) != seq {
            return;
        }
        if let Some(p) = path() {
            if let Err(e) = snapshot.save(&p) {
                log::warn!("tags save: {e}");
            }
        }
    });
    cx.refresh_windows();
}

/// After a deletion of ours: the deleted items that carried a tag (or held tagged items) are looked at on the disk, off this thread,
/// and the ones that are really gone leave the tags. Home counted them still, and the tag's list showed them (issue 1722).
pub fn forget_deleted(cx: &mut App, paths: Vec<PathBuf>) {
    let store = &cx.global::<Tags>().0;
    let tagged: Vec<PathBuf> = paths.into_iter().filter(|p| store.holds(p)).collect();
    if tagged.is_empty() {
        return;
    }
    cx.spawn(async move |cx| {
        let gone: Vec<PathBuf> =
            cx.background_spawn(async move { tagged.into_iter().filter(|p| std::fs::symlink_metadata(p).is_err()).collect() }).await;
        if !gone.is_empty() {
            let _ = cx.update(|cx| update(cx, |t| t.forget(&gone)));
        }
    })
    .detach();
}

/// Tagged items that are gone from the disk leave the tags, once, a while after the file manager starts, off the interface thread.
/// Issue 1722: items deleted outside rustyfiles, or before 1.2.0, stayed in the tags and Home kept counting them. Network paths are
/// not looked at (a share that is away can hold a call for seconds), nor an item whose drive is not there at the moment (a drive that
/// is only unplugged keeps its tags).
pub fn prune_gone(cx: &mut App) {
    let paths = cx.global::<Tags>().0.all_paths();
    if paths.is_empty() {
        return;
    }
    cx.spawn(async move |cx| {
        cx.background_executor().timer(std::time::Duration::from_secs(20)).await;
        let gone: Vec<PathBuf> = cx.background_spawn(async move { paths.into_iter().filter(|p| is_gone(p)).collect() }).await;
        if !gone.is_empty() {
            log::info!("tags: {} tagged item(s) no longer on the disk were forgotten", gone.len());
            let _ = cx.update(|cx| update(cx, |t| t.forget(&gone)));
        }
    })
    .detach();
}

/// Gone for good: not there, on a local drive whose root is there.
fn is_gone(p: &std::path::Path) -> bool {
    let s = p.to_string_lossy();
    if s.starts_with("\\\\") || s.starts_with("//") || rf_win::drives::is_network_path(p) {
        return false;
    }
    let root: PathBuf = p.components().take(2).collect();
    root.exists() && std::fs::symlink_metadata(p).is_err()
}

pub fn color(c: u32) -> Hsla {
    rgb(c).into()
}

/// Color of the first defined tag assigned to `path`, if any.
pub fn first_color(path: &std::path::Path, cx: &App) -> Option<Hsla> {
    cx.global::<Tags>().0.first_color(path).map(color)
}

/// Colored badge dot placed at the top-right corner of a `relative()` folder icon container.
pub fn corner_dot(tag_color: Hsla, ring: Hsla) -> Div {
    div()
        .absolute()
        .top(px(-2.))
        .right(px(-2.))
        .size(px(7.))
        .rounded_full()
        .bg(tag_color)
        .border_1()
        .border_color(ring)
}

/// Submenu items listing all defined tags with their colors to attribute/toggle on `paths`.
pub fn menu_items(paths: &[PathBuf], cx: &App) -> Vec<crate::fluent_menu::Item> {
    use crate::fluent_menu::{Item, MenuIcon};
    let store = &cx.global::<Tags>().0;
    store
        .defs
        .iter()
        .map(|d| {
            let all = !paths.is_empty() && paths.iter().all(|p| store.has(p, d.id));
            let (paths, id) = (paths.to_vec(), d.id);
            Item::action(crate::i18n::td(&d.name), MenuIcon::Dot(color(d.color)), move |_, cx| {
                update(cx, |t| t.toggle(&paths, id));
            })
            .checked(all)
        })
        .collect()
}

/// How a tag joins the result of a tag query.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Join {
    /// Items that have this tag too.
    And,
    /// Also the items that have this tag.
    Or,
    /// Without the items that have this tag.
    Not,
}

/// The tags of a query like `kırmızı AND iş`, `kırmızı OR mavi NOT bitti` (after `tag:`), in
/// order. Operators are AND / OR / NOT, VE / VEYA / DEĞİL (any case) or `&`, `|`, `!`; a tag
/// name may have spaces. The first tag joins with OR unless the query starts with NOT.
/// `text` is case-folded already.
pub fn parse_query(text: &str) -> Vec<(Join, String)> {
    let mut out: Vec<(Join, String)> = Vec::new();
    let mut join = Join::Or;
    let mut name = String::new();
    let flush = |join: Join, name: &mut String, out: &mut Vec<(Join, String)>| {
        if !name.is_empty() {
            out.push((join, std::mem::take(name)));
        }
    };
    for word in text.split_whitespace() {
        let op = match word {
            "and" | "ve" | "&" | "&&" => Some(Join::And),
            "or" | "veya" | "|" | "||" => Some(Join::Or),
            "not" | "değil" | "degil" | "!" => Some(Join::Not),
            _ => None,
        };
        match op {
            Some(op) => {
                flush(join, &mut name, &mut out);
                join = op;
            }
            None => {
                if !name.is_empty() {
                    name.push(' ');
                }
                name.push_str(word);
            }
        }
    }
    flush(join, &mut name, &mut out);
    out
}

/// The paths a tag query gives: the terms are applied left to right (no brackets). `with`
/// gives the paths of a tag by its (case-folded) name, empty for a name no tag has; `all` is
/// every tagged path (what a query starting with NOT takes from).
pub fn eval_query(terms: &[(Join, String)], with: &dyn Fn(&str) -> Vec<PathBuf>, all: &dyn Fn() -> Vec<PathBuf>) -> Vec<PathBuf> {
    use std::collections::BTreeSet;
    let mut set: BTreeSet<PathBuf> = BTreeSet::new();
    for (i, (join, name)) in terms.iter().enumerate() {
        let tagged: BTreeSet<PathBuf> = with(name).into_iter().collect();
        match join {
            Join::Or => set.extend(tagged),
            Join::And => set.retain(|p| tagged.contains(p)),
            Join::Not => {
                if i == 0 {
                    set = all().into_iter().collect();
                }
                set.retain(|p| !tagged.contains(p));
            }
        }
    }
    set.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::{Join, eval_query, parse_query};
    use std::path::PathBuf;

    #[test]
    fn tag_queries_with_and_or_not() {
        assert_eq!(parse_query("kırmızı"), vec![(Join::Or, "kırmızı".into())]);
        assert_eq!(parse_query("kırmızı and iş dosyası"), vec![(Join::Or, "kırmızı".into()), (Join::And, "iş dosyası".into())]);
        assert_eq!(parse_query("kırmızı veya mavi değil bitti"), vec![(Join::Or, "kırmızı".into()), (Join::Or, "mavi".into()), (Join::Not, "bitti".into())]);
        assert_eq!(parse_query("not bitti"), vec![(Join::Not, "bitti".into())]);
        assert_eq!(parse_query("  "), vec![]);

        let p = |s: &str| PathBuf::from(s);
        let with = |name: &str| -> Vec<PathBuf> {
            match name {
                "kırmızı" => vec![p("a"), p("b")],
                "mavi" => vec![p("b"), p("c")],
                "bitti" => vec![p("c")],
                _ => Vec::new(),
            }
        };
        let all = || vec![p("a"), p("b"), p("c")];
        let run = |q: &str| eval_query(&parse_query(q), &with, &all);
        assert_eq!(run("kırmızı"), vec![p("a"), p("b")]);
        assert_eq!(run("kırmızı and mavi"), vec![p("b")]);
        assert_eq!(run("kırmızı or mavi"), vec![p("a"), p("b"), p("c")]);
        assert_eq!(run("kırmızı or mavi not bitti"), vec![p("a"), p("b")]);
        assert_eq!(run("not kırmızı"), vec![p("c")]);
        // a name no tag has: nothing with AND, no change with OR / NOT
        assert!(run("kırmızı and yok").is_empty());
        assert_eq!(run("kırmızı or yok"), vec![p("a"), p("b")]);
    }
}

#[cfg(test)]
mod prune_tests {
    use super::is_gone;

    /// Issue 1722: a tagged item deleted from a drive that is there is gone; one that exists, one on a share, and one on a drive that
    /// is not there now are kept.
    #[test]
    fn only_an_item_missing_from_a_present_drive_is_gone() {
        let dir = std::env::temp_dir().join(format!("rf-tags-prune-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("etiketli.txt");
        std::fs::write(&file, b"x").unwrap();
        assert!(!is_gone(&file));
        std::fs::remove_file(&file).unwrap();
        assert!(is_gone(&file));
        assert!(!is_gone(std::path::Path::new(r"\\server\share\yok.txt")));
        let absent = ('D'..='Z').map(|l| format!("{l}:\\")).find(|r| !std::path::Path::new(r).exists());
        if let Some(root) = absent {
            assert!(!is_gone(&std::path::Path::new(&root).join("yok.txt")), "an unplugged drive keeps its tags");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
