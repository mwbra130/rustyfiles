//! Validation-only test module, injected into each detached checkout after its release executable is built.
//! Uses the same production engine and measurement functions as Settings > Speed test.
use super::*;
use std::{fs, path::PathBuf};
use rf_win::bench::{App, AppKind, measure_in_process, measure_open};

fn env_path(name: &str) -> PathBuf {
    PathBuf::from(std::env::var_os(name).unwrap_or_else(|| panic!("{name} is required")))
}

fn write_json(path: &std::path::Path, value: &serde_json::Value) {
    fs::write(path, serde_json::to_vec_pretty(value).unwrap()).unwrap();
}

fn integrity_checks(root: &std::path::Path) {
    let source = root.join("integrity-source");
    let copy_dir = root.join("integrity-copy");
    let move_dir = root.join("integrity-move");
    let expanded = root.join("integrity-expanded");
    for p in [&source, &copy_dir, &move_dir, &expanded] {
        fs::create_dir(p).unwrap();
    }
    fs::create_dir(source.join("nested")).unwrap();
    let files: Vec<_> = (0..32).map(|i| {
        let name = format!("nested/file-{i:03}.dat");
        let data: Vec<u8> = (0..(4096 + i * 17)).map(|b| ((b + i * 31) % 251) as u8).collect();
        fs::write(source.join(&name), &data).unwrap();
        (name, data)
    }).collect();
    let verify = |folder: &std::path::Path| {
        for (name, data) in &files {
            assert_eq!(&fs::read(folder.join(name)).unwrap(), data, "bytes changed: {name}");
        }
    };
    our_copy(std::slice::from_ref(&source), &copy_dir).unwrap();
    let copied = copy_dir.join("integrity-source");
    verify(&copied);
    verify(&source);
    our_move(std::slice::from_ref(&copied), &move_dir).unwrap();
    let moved = move_dir.join("integrity-source");
    assert!(!copied.exists(), "move left its source");
    verify(&moved);
    let archive = root.join("integrity.zip");
    rf_archive::compress(std::slice::from_ref(&source), &archive, rf_archive::Format::Zip, 5, &mut |_| {}, &|| false).unwrap();
    rf_archive::extract(&archive, &expanded, &mut |_| {}, &|| false).unwrap();
    verify(&expanded.join("integrity-source"));
    our_delete(std::slice::from_ref(&moved)).unwrap();
    assert!(!moved.exists(), "delete left its target");
    verify(&source);
}

#[test]
#[ignore = "requires a dedicated scratch directory and native Windows file operations"]
fn engine_matrix() {
    let expected = env_path("RF_PERF_SCRATCH");
    let root = bench_dir();
    assert_eq!(root, expected.join("rustyfiles").join("bench"));
    assert!(!root.exists(), "refusing to reuse an existing benchmark folder");
    fs::create_dir_all(&root).unwrap();
    integrity_checks(&root);
    for t in [OpenTest::Files10k, OpenTest::Files100k] {
        make_open_folder(&root.join(t.folder()), t, &|_| {}).unwrap();
    }
    let dir = root.join(OpenTest::Files100k.folder());
    let mut listed = 0usize;
    let (res, listing) = measure_in_process(|| rf_win::listing::list_dir(&dir, 2048, &|| false, &mut |batch| {
        // The built-in fixture also includes a hidden completion marker.
        listed += batch.iter().filter(|e| e.name.starts_with("file ")).count();
    }));
    res.unwrap();
    assert_eq!(listed, 100_000);
    let cancel = AtomicBool::new(false);
    let (index, index_build) = measure_in_process(|| rf_win::nameindex::Index::build(&dir, &cancel));
    let (hits, index_query) = measure_in_process(|| index.search("file 0999", None, false, 50_000));
    let hits = hits.expect("index query failed");
    assert_eq!(hits.len(), 100);
    assert!(hits.iter().all(|p| p.file_name().unwrap().to_string_lossy().starts_with("file 0999")));
    drop(index);
    // Run Rustyfiles' actual benchmark engines, without launching or touching any other app's windows.
    // This runs on the generated fixtures and writes only under the verified scratch root.
    let plan = Plan { apps: Vec::new(), open: Vec::new(), copy: true, engines: true };
    let result = run(&plan, &|p| eprintln!("{p:?}"), &cancel).unwrap();
    let metric = |m: rf_win::bench::InProcess| serde_json::json!({"ms": m.ms, "cpu_ms": m.cpu_ms, "extra_mb": m.extra_mb});
    let out = serde_json::json!({
        "integrity": "passed",
        "listed": listed,
        "index_hits": hits.len(),
        "listing": metric(listing),
        "index_build": metric(index_build),
        "index_query": metric(index_query),
        "stock": result,
    });
    write_json(&env_path("RF_PERF_RESULT"), &out);
}

#[test]
#[ignore = "requires an interactive Windows desktop and two isolated release executables"]
fn gui_matrix() {
    let root = env_path("RF_PERF_SCRATCH");
    assert!(!root.exists(), "refusing to reuse an existing GUI scratch folder");
    fs::create_dir(&root).unwrap();
    let baseline = env_path("RF_PERF_BASE_EXE");
    let optimized = env_path("RF_PERF_NEW_EXE");
    assert!(baseline.is_file() && optimized.is_file() && baseline != optimized);
    let rounds: usize = std::env::var("RF_PERF_GUI_RUNS").unwrap().parse().unwrap();
    assert!((3..=15).contains(&rounds));
    let cancel = AtomicBool::new(false);
    let mut rows = Vec::new();
    let mut failed = false;
    // Alternate version order each round. Run zero is warm-up and its measurements are recorded
    // but excluded from the reported medians.
    'tests: for t in OpenTest::ALL {
        let dir = root.join(t.folder());
        make_open_folder(&dir, t, &|_| {}).unwrap();
        for round in 0..=rounds {
            for j in 0..2 {
                let which = (round + j) % 2;
                let (label, exe) = if which == 0 { ("baseline", &baseline) } else { ("optimized", &optimized) };
                let config = root.join(format!("config-{t:?}-{round}-{label}"));
                fs::create_dir(&config).unwrap();
                fs::write(config.join("settings.toml"), "restore_session = false\nrun_in_background = false\nauto_update = false\nstar_asked = true\nstarts = 1\nsearch_index = false\nname_index = false\ndirectlook_enabled = false\ntips_off = true\n").unwrap();
                let local = config.join("local");
                fs::create_dir(&local).unwrap();
                let app = App {
                    kind: AppKind::Rustyfiles, exe: exe.clone(),
                    env: vec![
                        ("RUSTYFILES_CONFIG_DIR".into(), config.to_string_lossy().into_owned()),
                        ("RUSTYFILES_MULTI_INSTANCE".into(), "1".into()),
                        ("RUSTYFILES_MUTE".into(), "1".into()),
                        ("LOCALAPPDATA".into(), local.to_string_lossy().into_owned()),
                    ],
                };
                match measure_open(&app, &dir, Duration::from_secs(45), &cancel) {
                    Ok(r) => {
                        failed = r.timed_out || r.shared;
                        rows.push(serde_json::json!({"test": format!("{t:?}"), "round": round, "variant": label, "result": r}));
                    }
                    Err(e) => {
                        rows.push(serde_json::json!({"test": format!("{t:?}"), "round": round, "variant": label, "error": format!("{e:#}")}));
                        failed = true;
                    }
                }
                if failed {
                    break 'tests;
                }
                std::thread::sleep(Duration::from_millis(400));
            }
        }
    }
    write_json(&env_path("RF_PERF_RESULT"), &serde_json::json!({"complete": !failed, "rounds": rounds, "rows": rows}));
}
