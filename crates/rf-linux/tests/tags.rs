//! rf-core's tags with Linux paths. Here because CI runs this crate's tests on Linux, and not those of rf-core.
#![cfg(target_os = "linux")]

use std::path::PathBuf;

use rf_core::tags::{TagStore, moved_to};

/// Issue 9432: a backslash is part of a name on Linux, and a folder still takes what is tagged in it along.
#[test]
fn a_backslash_in_a_linux_name_is_not_a_separator() {
    let p = |s: &str| PathBuf::from(s);
    let mut s = TagStore::default();
    let id = s.defs[0].id;
    s.toggle(&[p("/data/one/two"), p(r"/data/one\two"), p(r"/data/one/a\b")], id);
    assert_eq!(s.items.len(), 3);
    s.moved(&p("/data/one"), &p("/data/new"));
    let mut now: Vec<PathBuf> = s.items.values().map(|t| t.path.clone()).collect();
    now.sort();
    assert_eq!(now, [p(r"/data/new/a\b"), p("/data/new/two"), p(r"/data/one\two")]);
    assert_eq!(s.under(&[p("/data/new")]).len(), 2);
    let moved = moved_to(&[p(r"/data/new/a\b")], &[(p("/data/new"), p("/else/new"))]);
    assert_eq!(moved, [(p(r"/data/new/a\b"), p(r"/else/new/a\b"))]);
    s.forget(&[p("/data/new")]);
    assert_eq!(s.items.len(), 1, "the file beside the folder keeps its tag");
}
