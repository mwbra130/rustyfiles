//! Two devices on this machine (two identities, two endpoints on 127.0.0.1), talking the real protocol over real QUIC: offers asked
//! and answered, files arriving whole, pairing with the same code on both sides, a trusted device's files taken without asking, and an
//! untrusted device turned away by "trusted devices only". Discovery (multicast) is off: the devices are reached by address.

use std::path::Path;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rf_nearby::{Config, Nearby, NearbyListener, NetStatus, Offer, Peer, SpeedResult, TransferResult, Visibility};

#[derive(Debug)]
enum Ev {
    Offer(Offer),
    Receiving(Offer),
    Speed(String, SpeedResult),
    Finished(u64, TransferResult),
    Code(String, String),
    Paired(#[allow(dead_code)] String, bool),
}

struct Listener(Mutex<Sender<Ev>>);

impl NearbyListener for Listener {
    fn peers_changed(&self, _: Vec<Peer>) {}
    fn offer(&self, offer: Offer) {
        let _ = self.0.lock().unwrap().send(Ev::Offer(offer));
    }
    fn receiving(&self, offer: Offer) {
        let _ = self.0.lock().unwrap().send(Ev::Receiving(offer));
    }
    fn progress(&self, _: u64, done: u64, total: u64) {
        assert!(done <= total, "progress past the total: {done} / {total}");
    }
    fn finished(&self, t: u64, r: TransferResult) {
        let _ = self.0.lock().unwrap().send(Ev::Finished(t, r));
    }
    fn pairing_code(&self, peer: String, code: String) {
        let _ = self.0.lock().unwrap().send(Ev::Code(peer, code));
    }
    fn paired(&self, peer: String, ok: bool) {
        let _ = self.0.lock().unwrap().send(Ev::Paired(peer, ok));
    }
    fn visibility_changed(&self, _: Visibility) {}
    fn speed_measured(&self, peer: String, result: SpeedResult) {
        let _ = self.0.lock().unwrap().send(Ev::Speed(peer, result));
    }
    fn status(&self, _: NetStatus) {}
}

struct Device {
    nearby: Arc<Nearby>,
    events: Receiver<Ev>,
    inbox: tempfile::TempDir,
    _state: tempfile::TempDir,
}

fn device(name: &str, auto_accept_trusted: bool) -> Device {
    let state = tempfile::tempdir().unwrap();
    let inbox = tempfile::tempdir().unwrap();
    let (tx, rx) = channel();
    let config = Config {
        name: name.into(),
        os: "test".into(),
        state_dir: state.path().to_string_lossy().into(),
        inbox: inbox.path().to_string_lossy().into(),
        auto_accept_trusted,
        port: 0,
        discovery: false,
        everyone_minutes: 0,
        local_only: true,
    };
    let nearby = Nearby::start(config, Arc::new(Listener(Mutex::new(tx)))).unwrap();
    Device { nearby, events: rx, inbox, _state: state }
}

/// The staging name of a top-level item that `from` sends.
fn unfinished(name: &str, from: &Device) -> String {
    let mark = &blake3::hash(from.nearby.fingerprint().as_bytes()).to_hex()[..8];
    format!("{name}.{mark}{}", rf_nearby::PART)
}

fn addr(d: &Device) -> String {
    format!("127.0.0.1:{}", d.nearby.port())
}

fn next(rx: &Receiver<Ev>) -> Ev {
    rx.recv_timeout(Duration::from_secs(20)).expect("no event within 20 s")
}

/// A folder with a few files of different sizes (one larger than a QUIC flow-control window), a sub folder and an empty folder.
fn sample(root: &Path) -> std::path::PathBuf {
    let top = root.join("project");
    std::fs::create_dir_all(top.join("sub")).unwrap();
    std::fs::create_dir_all(top.join("empty")).unwrap();
    std::fs::write(top.join("readme.txt"), b"hello nearby").unwrap();
    let when = std::time::UNIX_EPOCH + Duration::from_millis(1_600_000_000_123);
    std::fs::File::options().write(true).open(top.join("readme.txt")).unwrap().set_modified(when).unwrap();
    let big: Vec<u8> = (0..(20u32 << 20)).map(|i| (i.wrapping_mul(2654435761) >> 24) as u8).collect();
    std::fs::write(top.join("sub").join("big.bin"), &big).unwrap();
    std::fs::write(top.join("zero.txt"), b"").unwrap();
    top
}

fn same_tree(a: &Path, b: &Path) {
    for e in std::fs::read_dir(a).unwrap().flatten() {
        let other = b.join(e.file_name());
        if e.path().is_dir() {
            assert!(other.is_dir(), "{} is missing", other.display());
            same_tree(&e.path(), &other);
        } else {
            assert_eq!(std::fs::read(e.path()).unwrap(), std::fs::read(&other).unwrap(), "{} differs", other.display());
        }
    }
}

#[test]
fn an_offer_is_asked_and_the_files_arrive_whole() {
    let a = device("A", true);
    let b = device("B", true);
    b.nearby.set_visibility(Visibility::Everyone);
    let src = tempfile::tempdir().unwrap();
    let top = sample(src.path());
    let file = src.path().join("single.txt");
    std::fs::write(&file, b"one file").unwrap();

    let t = a.nearby.send_to_address(addr(&b), vec![top.clone(), file.clone()]).unwrap();
    let Ev::Offer(offer) = next(&b.events) else { panic!("B was not asked") };
    assert_eq!((offer.from_name.as_str(), offer.trusted, offer.file_count), ("A", false, 4));
    assert_eq!(offer.names, vec!["project".to_string(), "single.txt".to_string()]);
    let dest = tempfile::tempdir().unwrap();
    b.nearby.accept(offer.id, dest.path().to_string_lossy().into());

    let Ev::Finished(bt, br) = next(&b.events) else { panic!("B did not finish") };
    assert_eq!(bt, offer.transfer);
    assert!(br.ok, "{br:?}");
    let Ev::Finished(at, ar) = next(&a.events) else { panic!("A did not finish") };
    assert_eq!(at, t);
    assert!(ar.ok, "{ar:?}");
    same_tree(&top, &dest.path().join("project"));
    assert!(dest.path().join("project").join("empty").is_dir());
    let kept = std::fs::metadata(dest.path().join("project").join("readme.txt")).unwrap().modified().unwrap();
    assert_eq!(kept, std::time::UNIX_EPOCH + Duration::from_millis(1_600_000_000_123), "the time was not kept");
    assert_eq!(std::fs::read(dest.path().join("single.txt")).unwrap(), b"one file");
    assert_eq!(br.paths.len(), 2);
    // nothing half-received stays behind
    let leftovers: Vec<_> = walkdir(dest.path()).into_iter().filter(|p| p.to_string_lossy().ends_with(rf_nearby::PART)).collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
}

#[test]
fn a_file_that_shrank_after_the_offer_does_not_arrive_as_complete() {
    let a = device("A", true);
    let b = device("B", true);
    b.nearby.set_visibility(Visibility::Everyone);
    let src = tempfile::tempdir().unwrap();
    let file = src.path().join("report.txt");
    std::fs::write(&file, b"complete").unwrap();
    let send = || a.nearby.send_to_address(addr(&b), vec![file.clone()]).unwrap();

    send();
    let Ev::Offer(offer) = next(&b.events) else { panic!() };
    assert_eq!(offer.total_bytes, 8);
    std::fs::write(&file, b"cut").unwrap();
    b.nearby.accept(offer.id, b.inbox.path().to_string_lossy().into());
    let Ev::Finished(_, received) = next(&b.events) else { panic!() };
    let Ev::Finished(_, sent) = next(&a.events) else { panic!() };
    assert!(!received.ok && !sent.ok, "{received:?} {sent:?}");
    assert!(std::fs::read_dir(b.inbox.path()).unwrap().next().is_none());

    // The same file at its new size can be offered again.
    send();
    let Ev::Offer(offer) = next(&b.events) else { panic!() };
    assert_eq!(offer.total_bytes, 3);
    b.nearby.accept(offer.id, b.inbox.path().to_string_lossy().into());
    assert!(matches!(next(&b.events), Ev::Finished(_, r) if r.ok));
    assert!(matches!(next(&a.events), Ev::Finished(_, r) if r.ok));
    assert_eq!(std::fs::read(b.inbox.path().join("report.txt")).unwrap(), b"cut");
}

/// A log that is written to while the other device's user still looks at the offer: the part that was offered arrives, and so do the
/// files beside it.
#[test]
fn a_file_that_grew_after_the_offer_arrives_as_it_was_offered() {
    let a = device("A", true);
    let b = device("B", true);
    b.nearby.set_visibility(Visibility::Everyone);
    let src = tempfile::tempdir().unwrap();
    let top = src.path().join("work");
    std::fs::create_dir(&top).unwrap();
    std::fs::write(top.join("app.log"), b"first line\n").unwrap();
    std::fs::write(top.join("notes.txt"), b"notes").unwrap();

    a.nearby.send_to_address(addr(&b), vec![top.clone()]).unwrap();
    let Ev::Offer(offer) = next(&b.events) else { panic!() };
    assert_eq!(offer.total_bytes, 16);
    std::fs::write(top.join("app.log"), b"first line\nsecond line\n").unwrap();
    b.nearby.accept(offer.id, b.inbox.path().to_string_lossy().into());
    let Ev::Finished(_, received) = next(&b.events) else { panic!() };
    let Ev::Finished(_, sent) = next(&a.events) else { panic!() };
    assert!(received.ok && sent.ok, "{received:?} {sent:?}");
    assert_eq!(std::fs::read(b.inbox.path().join("work/app.log")).unwrap(), b"first line\n");
    assert_eq!(std::fs::read(b.inbox.path().join("work/notes.txt")).unwrap(), b"notes");
}

#[test]
fn an_answer_to_an_offer_that_is_over_says_so() {
    let a = device("A", true);
    let b = device("B", true);
    b.nearby.set_visibility(Visibility::Everyone);
    let src = tempfile::tempdir().unwrap();
    let file = src.path().join("x.txt");
    std::fs::write(&file, b"x").unwrap();
    a.nearby.send_to_address(addr(&b), vec![file]).unwrap();
    let Ev::Offer(offer) = next(&b.events) else { panic!() };
    let inbox = b.inbox.path().to_string_lossy().into_owned();
    assert!(b.nearby.accept_in_time(offer.id, inbox.clone()));
    assert!(!b.nearby.accept_in_time(offer.id, inbox), "nobody waits for a second answer");
}

#[test]
fn a_declined_offer_sends_nothing() {
    let a = device("A", true);
    let b = device("B", true);
    b.nearby.set_visibility(Visibility::Everyone);
    let src = tempfile::tempdir().unwrap();
    let file = src.path().join("x.txt");
    std::fs::write(&file, b"x").unwrap();
    a.nearby.send_to_address(addr(&b), vec![file.clone()]).unwrap();
    let Ev::Offer(offer) = next(&b.events) else { panic!() };
    b.nearby.reject(offer.id);
    let Ev::Finished(_, r) = next(&a.events) else { panic!() };
    assert!(!r.ok && !r.cancelled, "{r:?}");
    assert!(std::fs::read_dir(b.inbox.path()).unwrap().next().is_none());
}

#[test]
fn paired_devices_show_the_same_code_and_then_trust_each_other() {
    let a = device("A", true);
    let b = device("B", true);
    b.nearby.set_visibility(Visibility::Everyone);
    a.nearby.pair_with_address(addr(&b), b.nearby.id()).unwrap();
    let Ev::Code(peer_on_b, code_b) = next(&b.events) else { panic!("B shows no code") };
    let Ev::Code(peer_on_a, code_a) = next(&a.events) else { panic!("A shows no code") };
    assert_eq!(code_a, code_b);
    assert_eq!(code_a.len(), 6);
    assert_eq!((peer_on_a, peer_on_b), (b.nearby.id(), a.nearby.id()));
    a.nearby.confirm_pairing(b.nearby.id(), true);
    b.nearby.confirm_pairing(a.nearby.id(), true);
    assert!(matches!(next(&a.events), Ev::Paired(_, true)));
    assert!(matches!(next(&b.events), Ev::Paired(_, true)));
    assert_eq!(a.nearby.trusted().len(), 1);
    assert_eq!(b.nearby.trusted()[0].id, a.nearby.id());

    // a trusted device's files go straight to the inbox, even with "trusted devices only"
    b.nearby.set_visibility(Visibility::Trusted);
    let src = tempfile::tempdir().unwrap();
    let file = src.path().join("photo.jpg");
    std::fs::write(&file, b"jpeg").unwrap();
    a.nearby.send_to_address(addr(&b), vec![file.clone()]).unwrap();
    let Ev::Receiving(offer) = next(&b.events) else { panic!("B was asked") };
    assert!(offer.trusted && offer.from_name == "A" && offer.names == ["photo.jpg"]);
    let Ev::Finished(t, r) = next(&b.events) else { panic!("B did not finish") };
    assert_eq!(t, offer.transfer);
    assert!(r.ok, "{r:?}");
    assert_eq!(std::fs::read(b.inbox.path().join("photo.jpg")).unwrap(), b"jpeg");
}

#[test]
fn trusted_only_turns_strangers_away_and_a_refused_pairing_trusts_nobody() {
    let a = device("A", true);
    let b = device("B", true);
    // B shows itself to trusted devices only (the default): A is a stranger
    let src = tempfile::tempdir().unwrap();
    let file = src.path().join("x.txt");
    std::fs::write(&file, b"x").unwrap();
    a.nearby.send_to_address(addr(&b), vec![file.clone()]).unwrap();
    let Ev::Finished(_, r) = next(&a.events) else { panic!() };
    assert!(!r.ok, "{r:?}");
    assert!(b.events.recv_timeout(Duration::from_millis(500)).is_err(), "B was bothered");

    b.nearby.set_visibility(Visibility::Everyone);
    a.nearby.pair_with_address(addr(&b), b.nearby.id()).unwrap();
    let Ev::Code(..) = next(&b.events) else { panic!() };
    let Ev::Code(..) = next(&a.events) else { panic!() };
    a.nearby.confirm_pairing(b.nearby.id(), true);
    b.nearby.confirm_pairing(a.nearby.id(), false);
    assert!(matches!(next(&a.events), Ev::Paired(_, false)));
    assert!(matches!(next(&b.events), Ev::Paired(_, false)));
    assert!(a.nearby.trusted().is_empty() && b.nearby.trusted().is_empty());
}

fn walkdir(p: &Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(p).unwrap().flatten() {
        if e.path().is_dir() {
            out.extend(walkdir(&e.path()));
        }
        out.push(e.path());
    }
    out
}

#[test]
fn a_broken_transfer_goes_on_and_a_damaged_part_is_sent_again() {
    let a = device("A", true);
    let b = device("B", true);
    b.nearby.set_visibility(Visibility::Everyone);
    let src = tempfile::tempdir().unwrap();
    let top = sample(src.path());
    let dest = tempfile::tempdir().unwrap();
    // an earlier transfer broke off: it left the first 5 MB of big.bin, and a wrong beginning of readme.txt
    let stage = dest.path().join(unfinished("project", &a));
    std::fs::create_dir_all(stage.join("sub")).unwrap();
    let big = std::fs::read(top.join("sub").join("big.bin")).unwrap();
    std::fs::write(stage.join("sub").join("big.bin"), &big[..5 << 20]).unwrap();
    std::fs::write(stage.join("readme.txt"), b"HELLO").unwrap();
    let send = || a.nearby.send_to_address(addr(&b), vec![top.clone()]).unwrap();

    send();
    let Ev::Offer(offer) = next(&b.events) else { panic!() };
    b.nearby.accept(offer.id, dest.path().to_string_lossy().into());
    let Ev::Finished(_, r) = next(&b.events) else { panic!() };
    assert!(!r.ok, "a damaged file was kept: {r:?}");
    let Ev::Finished(_, r) = next(&a.events) else { panic!() };
    assert!(!r.ok);
    // the damaged part is gone, the rest waits under its staging name, nothing looks finished
    assert!(!stage.join("readme.txt").exists());
    assert_eq!(std::fs::read(stage.join("sub").join("big.bin")).unwrap(), big);
    assert!(!dest.path().join("project").exists());

    send();
    let Ev::Offer(offer) = next(&b.events) else { panic!() };
    b.nearby.accept(offer.id, dest.path().to_string_lossy().into());
    let Ev::Finished(_, r) = next(&b.events) else { panic!() };
    assert!(r.ok, "{r:?}");
    assert_eq!(r.paths, vec![dest.path().join("project").to_string_lossy().to_string()]);
    let Ev::Finished(_, r) = next(&a.events) else { panic!() };
    assert!(r.ok, "{r:?}");
    same_tree(&top, &dest.path().join("project"));
    assert!(!stage.exists());
}

#[test]
fn a_folder_arrives_without_what_a_broken_transfer_left_under_other_names() {
    let a = device("A", true);
    let b = device("B", true);
    b.nearby.set_visibility(Visibility::Everyone);
    let src = tempfile::tempdir().unwrap();
    let top = sample(src.path());
    let dest = tempfile::tempdir().unwrap();
    // an earlier transfer of a folder of this name broke off; the files it was at are not in the folder any more
    let stage = dest.path().join(unfinished("project", &a));
    std::fs::create_dir_all(stage.join("sub")).unwrap();
    std::fs::create_dir_all(stage.join("empty")).unwrap();
    std::fs::create_dir_all(stage.join("old").join("deep")).unwrap();
    for half in ["video.mp4", "sub/half.zip", "empty/half.txt", "old/deep/half.jpg"] {
        std::fs::write(stage.join(half), b"half").unwrap();
    }
    let big = std::fs::read(top.join("sub").join("big.bin")).unwrap();
    std::fs::write(stage.join("sub").join("big.bin"), &big[..5 << 20]).unwrap();

    a.nearby.send_to_address(addr(&b), vec![top.clone()]).unwrap();
    let Ev::Offer(offer) = next(&b.events) else { panic!() };
    b.nearby.accept(offer.id, dest.path().to_string_lossy().into());
    let Ev::Finished(_, r) = next(&b.events) else { panic!() };
    assert!(r.ok, "{r:?}");
    let arrived = dest.path().join("project");
    same_tree(&top, &arrived);
    let count = |p: &Path| walkdir(p).len();
    assert_eq!(count(&arrived), count(&top), "{:?}", walkdir(&arrived));
}

#[test]
fn a_device_cannot_pile_up_offers() {
    let a = device("A", true);
    let b = device("B", true);
    b.nearby.set_visibility(Visibility::Everyone);
    let src = tempfile::tempdir().unwrap();
    let file = src.path().join("x.txt");
    std::fs::write(&file, b"x").unwrap();
    a.nearby.send_to_address(addr(&b), vec![file.clone()]).unwrap();
    let Ev::Offer(first) = next(&b.events) else { panic!() };
    // a second offer while the first waits: turned away without asking
    let second = a.nearby.send_to_address(addr(&b), vec![file.clone()]).unwrap();
    let Ev::Finished(t, r) = next(&a.events) else { panic!() };
    assert_eq!(t, second);
    assert!(!r.ok, "{r:?}");
    assert!(b.events.recv_timeout(Duration::from_millis(300)).is_err(), "B was asked twice");
    // once the first is answered, the device may offer again
    b.nearby.reject(first.id);
    let Ev::Finished(..) = next(&a.events) else { panic!() };
    a.nearby.send_to_address(addr(&b), vec![file.clone()]).unwrap();
    assert!(matches!(next(&b.events), Ev::Offer(_)));
}

#[test]
fn strangers_cannot_pile_up_pairings() {
    let b = device("B", true);
    b.nearby.set_visibility(Visibility::Everyone);
    let strangers: Vec<Device> = (0..6).map(|i| device(&format!("S{i}"), true)).collect();
    for s in &strangers {
        s.nearby.pair_with_address(addr(&b), b.nearby.id()).unwrap();
    }
    let mut asked = 0;
    while let Ok(e) = b.events.recv_timeout(Duration::from_secs(3)) {
        asked += matches!(e, Ev::Code(..)) as usize;
    }
    assert_eq!(asked, 4, "the user is asked about the first four only");
}

#[test]
fn a_speed_test_measures_both_ways_and_is_not_repeated_at_once() {
    let a = device("A", true);
    let b = device("B", true);
    // B shows itself to trusted devices only: a stranger's test is turned away
    a.nearby.measure_speed_address(addr(&b), b.nearby.id()).unwrap();
    let Ev::Speed(peer, r) = next(&a.events) else { panic!() };
    assert_eq!(peer, b.nearby.id());
    assert!(!r.ok && r.error.as_deref().is_some_and(|e| e.contains("trusted")), "{r:?}");

    b.nearby.set_visibility(Visibility::Everyone);
    a.nearby.measure_speed_address(addr(&b), b.nearby.id()).unwrap();
    let Ev::Speed(_, r) = next(&a.events) else { panic!() };
    assert!(r.ok, "{r:?}");
    assert!(r.up_bps > 1_000_000 && r.down_bps > 1_000_000, "{r:?}");
    // B was asked nothing and wrote nothing
    assert!(b.events.recv_timeout(Duration::from_millis(200)).is_err());
    assert!(std::fs::read_dir(b.inbox.path()).unwrap().next().is_none());
    // the same device again at once: busy
    a.nearby.measure_speed_address(addr(&b), b.nearby.id()).unwrap();
    let Ev::Speed(_, r) = next(&a.events) else { panic!() };
    assert!(!r.ok && r.error.as_deref().is_some_and(|e| e.contains("busy")), "{r:?}");
}

/// Both users press Pair on the other device at the same moment (issue 398): there are two pairings, one each way. Each device must
/// end up asking once, with the same code as the other, nothing may end the question early, and a yes on both sides pairs them.
#[test]
fn pairing_started_on_both_devices_at_once_asks_once_and_pairs() {
    let a = device("A", true);
    let b = device("B", true);
    a.nearby.set_visibility(Visibility::Everyone);
    b.nearby.set_visibility(Visibility::Everyone);
    a.nearby.pair_with_address(addr(&b), b.nearby.id()).unwrap();
    b.nearby.pair_with_address(addr(&a), a.nearby.id()).unwrap();
    // what each device shows in the first moments: its last code is the one asked
    let settle = |rx: &Receiver<Ev>| {
        let mut code = None;
        while let Ok(ev) = rx.recv_timeout(Duration::from_millis(1500)) {
            match ev {
                Ev::Code(_, c) => code = Some(c),
                Ev::Paired(_, ok) => panic!("the pairing ended before an answer (ok = {ok})"),
                other => panic!("unexpected {other:?}"),
            }
        }
        code.expect("no code shown")
    };
    let (code_a, code_b) = (settle(&a.events), settle(&b.events));
    assert_eq!(code_a, code_b, "the two devices show different codes");
    a.nearby.confirm_pairing(b.nearby.id(), true);
    b.nearby.confirm_pairing(a.nearby.id(), true);
    assert!(matches!(next(&a.events), Ev::Paired(_, true)));
    assert!(matches!(next(&b.events), Ev::Paired(_, true)));
    assert!(a.events.recv_timeout(Duration::from_millis(800)).is_err(), "A heard more");
    assert!(b.events.recv_timeout(Duration::from_millis(800)).is_err(), "B heard more");
    assert_eq!(a.nearby.trusted().len(), 1);
    assert_eq!(b.nearby.trusted().len(), 1);
}

#[cfg(unix)]
#[test]
fn invalid_utf8_selection_never_transfers_replacement_character_sibling() {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt as _;

    let a = device("A", true);
    let b = device("B", true);
    b.nearby.set_visibility(Visibility::Everyone);
    let src = tempfile::tempdir().unwrap();

    let invalid = src.path().join(OsString::from_vec(b"secret-\xff.txt".to_vec()));
    let replacement = src.path().join("secret-\u{FFFD}.txt");
    std::fs::write(&invalid, b"invalid-utf8-bytes").unwrap();
    std::fs::write(&replacement, b"replacement-sibling").unwrap();

    a.nearby.send_to_address(addr(&b), vec![invalid]).unwrap();
    let Ev::Finished(_, ar) = next(&a.events) else { panic!("A did not finish") };
    assert!(!ar.ok, "invalid UTF-8 file should not transfer: {ar:?}");
    assert!(ar.error.as_deref().is_some_and(|e| e.contains("UTF-8")), "expected UTF-8 error, got: {ar:?}");
    assert!(b.events.recv_timeout(Duration::from_millis(300)).is_err(), "B must not receive an offer for the replacement sibling");
    assert!(std::fs::read_dir(b.inbox.path()).unwrap().next().is_none(), "receiver inbox must remain empty");

    // A valid UTF-8 file inside a non-UTF-8 parent folder still opens the exact native path.
    let raw_dir = src.path().join(OsString::from_vec(b"dir-\xff".to_vec()));
    let rep_dir = src.path().join("dir-\u{FFFD}");
    std::fs::create_dir(&raw_dir).unwrap();
    std::fs::create_dir(&rep_dir).unwrap();
    std::fs::write(raw_dir.join("note.txt"), b"from-raw-dir").unwrap();
    std::fs::write(rep_dir.join("note.txt"), b"from-replacement-dir").unwrap();

    a.nearby.send_to_address(addr(&b), vec![raw_dir.join("note.txt")]).unwrap();
    let Ev::Offer(offer) = next(&b.events) else { panic!("B was not asked") };
    b.nearby.accept(offer.id, b.inbox.path().to_string_lossy().into());
    let Ev::Finished(_, br) = next(&b.events) else { panic!("B did not finish") };
    let Ev::Finished(_, ar) = next(&a.events) else { panic!("A did not finish") };
    assert!(br.ok && ar.ok, "{br:?} {ar:?}");
    assert_eq!(std::fs::read(b.inbox.path().join("note.txt")).unwrap(), b"from-raw-dir");
}
