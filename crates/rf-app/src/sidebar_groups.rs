//! Groups of folders in the sidebar under names of the user's own, as OneCommander has them (Settings › Appearance › Sidebar sections ›
//! Folder groups, off by default). A group is made with the New group button under the groups, or from a folder's menu (Add to group ›
//! New group…); it is filled from its heading's + (the folder open in the tab), by dropping folders on its heading, or from a folder's
//! menu. The pinned folders stay as they are: the groups are a list of their own (`Settings::sidebar_groups`), drawn under the pins by
//! `workspace/sidebar_groups_view.rs`.
//!
//! Groups are told apart by their names, kept unique here: a menu or a dialog that was opened before another window changed the groups
//! finds its group again by name (an index could point at another group by then).

use std::path::{Path, PathBuf};

use rf_ui::IconName as L;
use gpui::{App, AppContext as _, Window};

use crate::fluent_menu::{Item, MenuIcon};
use crate::settings::SidebarGroup;
use crate::t;

/// `name` trimmed, or what to tell the user when it cannot be a group's name: it is empty, or another group than `except` has it
/// already (letter case aside, as two headings "Work" and "work" would be told apart by nobody).
pub fn checked_name(groups: &[SidebarGroup], name: &str, except: Option<&str>) -> Result<String, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err(t!("Bir ad yazın.").to_string());
    }
    let taken = groups.iter().any(|g| except != Some(g.name.as_str()) && g.name.to_lowercase() == name.to_lowercase());
    if taken {
        return Err(t!("Bu adla bir grup var.").to_string());
    }
    Ok(name.to_string())
}

/// Index of the group called `name`.
pub fn find(groups: &[SidebarGroup], name: &str) -> Option<usize> {
    groups.iter().position(|g| g.name == name)
}

/// Adds `folders` at the end of the group `name`, those it holds already left where they are. Whether anything was added.
pub fn add_folders(groups: &mut [SidebarGroup], name: &str, folders: &[PathBuf]) -> bool {
    let Some(g) = find(groups, name).map(|i| &mut groups[i]) else { return false };
    let before = g.folders.len();
    for f in folders {
        if !g.folders.contains(f) {
            g.folders.push(f.clone());
        }
    }
    g.folders.len() != before
}

/// Takes `folder` out of the group `name` (the folder itself is not touched).
pub fn remove_folder(groups: &mut [SidebarGroup], name: &str, folder: &Path) -> bool {
    let Some(g) = find(groups, name).map(|i| &mut groups[i]) else { return false };
    let before = g.folders.len();
    g.folders.retain(|f| f != folder);
    g.folders.len() != before
}

/// Moves `folder` of the group `from` into the group `to`: in front of `target` when that is one of `to`'s folders (after it when the
/// folder is dragged down within its own group, as the pins do), else at `to`'s end. When `to` holds the folder already (another
/// group's copy dragged over), that one stays and the dragged one goes. Whether anything changed.
pub fn move_folder(groups: &mut [SidebarGroup], from: &str, folder: &Path, to: &str, target: Option<&Path>) -> bool {
    let (Some(fi), Some(ti)) = (find(groups, from), find(groups, to)) else { return false };
    let Some(at) = groups[fi].folders.iter().position(|f| f == folder) else { return false };
    if target == Some(folder) {
        return false;
    }
    let moving = groups[fi].folders.remove(at);
    if fi != ti && groups[ti].folders.contains(&moving) {
        return true;
    }
    let dest = &mut groups[ti].folders;
    let ix = match target.and_then(|t| dest.iter().position(|f| f == t)) {
        // (within its own group, dragged down: the folder lands after the one it was let go on, as the pins' line shows it)
        Some(t) if fi == ti && t >= at => t + 1,
        Some(t) => t,
        None => dest.len(),
    };
    dest.insert(ix.min(dest.len()), moving);
    true
}

/// Moves the group `name` one place up or down. Whether it moved.
pub fn move_group(groups: &mut [SidebarGroup], name: &str, up: bool) -> bool {
    let Some(i) = find(groups, name) else { return false };
    let j = if up { i.checked_sub(1) } else { Some(i + 1).filter(|j| *j < groups.len()) };
    let Some(j) = j else { return false };
    groups.swap(i, j);
    true
}

/// The groups after the folder `from` was renamed or moved to `to`, or deleted (`None`): its rows, and those of folders inside it,
/// follow it, as the pins do (`places::pins_after`). `None` when no group holds it.
pub fn after_move(groups: &[SidebarGroup], from: &Path, to: Option<&Path>) -> Option<Vec<SidebarGroup>> {
    let mut changed = false;
    let next = groups
        .iter()
        .map(|g| match crate::places::pins_after(&g.folders, from, to) {
            Some(folders) => {
                changed = true;
                SidebarGroup { folders, ..g.clone() }
            }
            None => g.clone(),
        })
        .collect();
    changed.then_some(next)
}

/// Changes the groups in the settings (written to the settings file as any other change).
pub fn update(cx: &mut App, f: impl FnOnce(&mut Vec<SidebarGroup>)) {
    crate::settings::update(cx, |s| f(&mut s.sidebar_groups));
}

/// The groups follow a folder renamed or deleted in rustyfiles (`places::pins_follow` calls it).
pub fn follow(cx: &mut App, from: &Path, to: Option<&Path>) {
    if let Some(next) = after_move(&cx.global::<crate::settings::Settings>().sidebar_groups, from, to) {
        crate::settings::update(cx, move |s| s.sidebar_groups = next);
    }
}

/// Asks for a new group's name and makes it, with `folders` in it (none from the New group button; the folder whose menu was opened).
pub fn new_group_dialog(folders: Vec<PathBuf>, window: &mut Window, cx: &mut App) {
    crate::prompt::show(
        t!("Yeni grup"),
        None,
        Some((String::new(), t!("Grup adı").to_string())),
        vec![
            crate::prompt::Button::new(t!("Oluştur"), crate::prompt::Kind::Primary, move |text, _, cx| {
                let groups = cx.global::<crate::settings::Settings>().sidebar_groups.clone();
                let name = checked_name(&groups, &text.unwrap_or_default(), None)?;
                let folders = folders.clone();
                update(cx, move |g| g.push(SidebarGroup { name, folders, folded: false }));
                Ok(())
            }),
            crate::prompt::Button::cancel(),
        ],
        window,
        cx,
    );
}

/// Asks for another name for the group `name`.
pub fn rename_dialog(name: String, window: &mut Window, cx: &mut App) {
    crate::prompt::show(
        t!("Yeniden adlandır"),
        None,
        Some((name.clone(), t!("Grup adı").to_string())),
        vec![
            crate::prompt::Button::new(t!("Kaydet"), crate::prompt::Kind::Primary, move |text, _, cx| {
                let groups = cx.global::<crate::settings::Settings>().sidebar_groups.clone();
                let new = checked_name(&groups, &text.unwrap_or_default(), Some(&name))?;
                let old = name.clone();
                update(cx, move |g| {
                    if let Some(i) = find(g, &old) {
                        g[i].name = new;
                    }
                });
                Ok(())
            }),
            crate::prompt::Button::cancel(),
        ],
        window,
        cx,
    );
}

/// Removes the group `name`, after asking when it holds folders (the folders themselves stay where they are).
pub fn delete_dialog(name: String, window: &mut Window, cx: &mut App) {
    let remove = {
        let name = name.clone();
        move |cx: &mut App| update(cx, |g| g.retain(|x| x.name != name))
    };
    let empty = cx.global::<crate::settings::Settings>().sidebar_groups.iter().find(|g| g.name == name).is_none_or(|g| g.folders.is_empty());
    if empty {
        remove(cx);
        return;
    }
    crate::prompt::show(
        t!("Emin misiniz?"),
        Some(format!("{name}\n\n{}", t!("Bu grup kenar çubuğundan kaldırılacak. İçindeki klasörler silinmez."))),
        None,
        vec![
            crate::prompt::Button::new(t!("Grubu sil"), crate::prompt::Kind::Danger, move |_, _, cx| {
                remove(cx);
                Ok(())
            }),
            crate::prompt::Button::cancel(),
        ],
        window,
        cx,
    );
}

/// Adds the folders among `paths` (dropped on a group's heading) to the group `name`. Whether each is a folder is asked off the
/// interface's thread: a share that has to wake up, or a disk that spins up, must not hold the window (issue 2027).
pub fn add_dropped(name: String, paths: Vec<PathBuf>, cx: &mut App) {
    cx.spawn(async move |cx| {
        let dirs: Vec<PathBuf> =
            cx.background_spawn(async move { paths.into_iter().filter(|p| !rf_win::ftp::is_remote(p) && p.is_dir()).collect() }).await;
        if !dirs.is_empty() {
            let _ = cx.update(|cx| update(cx, |g| {
                add_folders(g, &name, &dirs);
            }));
        }
    })
    .detach();
}

/// The rows a folder's menu gets for the groups, while they are on: Add to group › (each group that does not hold it yet, then New
/// group…), and Remove from group for each group that holds it.
pub fn menu_items(folder: &Path, cx: &App) -> Vec<Item> {
    let s = cx.global::<crate::settings::Settings>();
    if !s.sidebar_groups_on {
        return Vec::new();
    }
    let mut add: Vec<Item> = s
        .sidebar_groups
        .iter()
        .filter(|g| !g.folders.iter().any(|f| f == folder))
        .map(|g| {
            let (name, f) = (g.name.clone(), folder.to_path_buf());
            Item::action(g.name.clone(), MenuIcon::Lucide(L::Layers), move |_, cx| update(cx, |g| {
                add_folders(g, &name, std::slice::from_ref(&f));
            }))
        })
        .collect();
    if !add.is_empty() {
        add.push(Item::Separator);
    }
    let f = folder.to_path_buf();
    add.push(Item::action(t!("Yeni grup…"), MenuIcon::Lucide(L::Plus), move |w, cx| new_group_dialog(vec![f.clone()], w, cx)));
    let mut items = vec![Item::sub(t!("Gruba ekle"), MenuIcon::Lucide(L::Layers), add)];
    let holding: Vec<&SidebarGroup> = s.sidebar_groups.iter().filter(|g| g.folders.iter().any(|f| f == folder)).collect();
    for g in &holding {
        let (name, f) = (g.name.clone(), folder.to_path_buf());
        // (the group's name only when two hold the folder: "Remove from group" says enough for one)
        let label = if holding.len() > 1 { format!("{} ({})", t!("Gruptan kaldır"), g.name) } else { t!("Gruptan kaldır").to_string() };
        items.push(Item::action(label, MenuIcon::Lucide(L::X), move |_, cx| update(cx, |g| {
            remove_folder(g, &name, &f);
        })));
    }
    items
}

#[cfg(test)]
mod tests {
    use super::*;

    fn group(name: &str, folders: &[&str]) -> SidebarGroup {
        SidebarGroup { name: name.into(), folders: folders.iter().map(PathBuf::from).collect(), folded: false }
    }

    fn names(g: &SidebarGroup) -> Vec<String> {
        g.folders.iter().map(|f| f.to_string_lossy().into_owned()).collect()
    }

    #[test]
    fn a_name_is_trimmed_and_kept_unique_whatever_its_letter_case() {
        let groups = [group("Projects", &[]), group("Work", &[])];
        assert_eq!(checked_name(&groups, "  Photos ", None), Ok("Photos".to_string()));
        assert!(checked_name(&groups, "   ", None).is_err());
        assert!(checked_name(&groups, "work", None).is_err());
        // renaming a group to its own name (or its own name in other letters) is no clash
        assert_eq!(checked_name(&groups, "WORK", Some("Work")), Ok("WORK".to_string()));
        assert!(checked_name(&groups, "Projects", Some("Work")).is_err());
    }

    #[test]
    fn folders_are_added_once_and_removed_by_path() {
        let mut groups = vec![group("P", &[r"D:\a"])];
        assert!(add_folders(&mut groups, "P", &[r"D:\b".into(), r"D:\a".into()]));
        assert_eq!(names(&groups[0]), [r"D:\a", r"D:\b"]);
        assert!(!add_folders(&mut groups, "P", &[r"D:\b".into()]), "a folder the group holds is not added twice");
        assert!(!add_folders(&mut groups, "nope", &[r"D:\c".into()]));
        assert!(remove_folder(&mut groups, "P", Path::new(r"D:\a")));
        assert_eq!(names(&groups[0]), [r"D:\b"]);
        assert!(!remove_folder(&mut groups, "P", Path::new(r"D:\a")));
    }

    #[test]
    fn a_folder_moves_within_its_group_as_the_pins_do() {
        let mut groups = vec![group("P", &["a", "b", "c", "d"])];
        // dragged down onto c: after it
        assert!(move_folder(&mut groups, "P", Path::new("a"), "P", Some(Path::new("c"))));
        assert_eq!(names(&groups[0]), ["b", "c", "a", "d"]);
        // dragged up onto b: before it
        assert!(move_folder(&mut groups, "P", Path::new("d"), "P", Some(Path::new("b"))));
        assert_eq!(names(&groups[0]), ["d", "b", "c", "a"]);
        // onto the heading: to the end
        assert!(move_folder(&mut groups, "P", Path::new("d"), "P", None));
        assert_eq!(names(&groups[0]), ["b", "c", "a", "d"]);
        assert!(!move_folder(&mut groups, "P", Path::new("b"), "P", Some(Path::new("b"))), "let go on itself: nothing moves");
    }

    #[test]
    fn a_folder_moves_into_another_group() {
        let mut groups = vec![group("P", &["a", "b"]), group("T", &["x", "y"])];
        assert!(move_folder(&mut groups, "P", Path::new("a"), "T", Some(Path::new("y"))));
        assert_eq!(names(&groups[0]), ["b"]);
        assert_eq!(names(&groups[1]), ["x", "a", "y"]);
        assert!(move_folder(&mut groups, "P", Path::new("b"), "T", None));
        assert_eq!(names(&groups[1]), ["x", "a", "y", "b"]);
        // a folder the other group holds already: the dragged copy goes, the other stays where it is
        let mut groups = vec![group("P", &["a"]), group("T", &["a", "x"])];
        assert!(move_folder(&mut groups, "P", Path::new("a"), "T", Some(Path::new("x"))));
        assert!(groups[0].folders.is_empty());
        assert_eq!(names(&groups[1]), ["a", "x"]);
    }

    #[test]
    fn groups_move_up_and_down_within_bounds() {
        let mut groups = vec![group("A", &[]), group("B", &[]), group("C", &[])];
        assert!(!move_group(&mut groups, "A", true));
        assert!(!move_group(&mut groups, "C", false));
        // A B C: C up gives A C B, then A down gives C A B
        assert!(move_group(&mut groups, "C", true));
        assert!(move_group(&mut groups, "A", false));
        assert_eq!(groups.iter().map(|g| g.name.as_str()).collect::<Vec<_>>(), ["C", "A", "B"]);
    }

    #[test]
    fn rows_follow_a_folder_renamed_or_deleted() {
        let groups = vec![group("P", &[r"D:\Projects\website", r"D:\Projects\app\web"]), group("T", &[r"C:\Work"])];
        let moved = after_move(&groups, Path::new(r"D:\Projects\app"), Some(Path::new(r"D:\Projects\app2"))).unwrap();
        assert_eq!(names(&moved[0]), [r"D:\Projects\website", r"D:\Projects\app2\web"]);
        assert_eq!(moved[1], groups[1]);
        let gone = after_move(&groups, Path::new(r"D:\Projects\website"), None).unwrap();
        assert_eq!(names(&gone[0]), [r"D:\Projects\app\web"]);
        assert!(after_move(&groups, Path::new(r"E:\other"), None).is_none(), "nothing in a group: nothing to write");
    }
}
