//! Video conversions on the file manager's side: the right-click "Dönüştür" entries for videos, the Shift+click options, and the
//! start of a helper process per file (`convert_video_helper`, which does the work with Windows' Media Foundation). One file after
//! another (an encoder fills the PC by itself), progress by time inside the file, a stop kills the helper and removes the half file.
//!
//! The helper writes a temporary file beside the video. Only a finished conversion gets the requested name or a free number.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::RecvTimeoutError;
use std::time::{Duration, Instant};

use gpui::{App, SharedString, Window};
use rf_ui::IconName as L;
use rf_convert::video::{self, VideoJob, VideoOptions, VideoQuality, VideoTarget};

use crate::fluent_menu::{Item, MenuIcon};
use crate::t;

/// A helper that says nothing for this long is stuck (a driver that hangs) and is ended. Progress comes with every few pictures, so a
/// healthy encoder never stays quiet near this long.
const SILENCE: Duration = Duration::from_secs(180);

/// A conversion that was stopped by the user (not a failure).
#[derive(Debug)]
pub struct Cancelled;

impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("cancelled")
    }
}

impl std::error::Error for Cancelled {}

/// What the helper's output says.
#[derive(Debug, PartialEq)]
enum Line {
    Progress(u32),
    Note(String),
    Done,
    Failed(String),
}

fn parse_line(line: &str) -> Option<Line> {
    let line = line.trim_end();
    if line == "OK" {
        return Some(Line::Done);
    }
    let (kind, rest) = line.split_once(' ')?;
    match kind {
        "P" => Some(Line::Progress(rest.trim().parse::<u32>().ok()?.min(1000))),
        "N" => Some(Line::Note(rest.to_string())),
        "E" => Some(Line::Failed(rest.to_string())),
        _ => None,
    }
}

/// Converts one video: `source` into `target`, next to it. `progress(permille)` is told how far the file is. Gives the new file.
/// `cancel` set stops it at once (the helper is ended and the half file removed; the error is [`Cancelled`]).
pub fn convert_one(source: &Path, target: VideoTarget, options: &VideoOptions, cancel: &AtomicBool, progress: &dyn Fn(u32)) -> anyhow::Result<PathBuf> {
    convert_with(source, target, options, |job| run_helper(job, cancel, progress))
}

fn convert_with(source: &Path, target: VideoTarget, options: &VideoOptions, run: impl FnOnce(&VideoJob) -> anyhow::Result<()>) -> anyhow::Result<PathBuf> {
    let dir = source.parent().ok_or_else(|| anyhow::anyhow!("{} has no folder", source.display()))?;
    // Another file can take the result's name before the helper opens it, or before Cancel removes the unfinished file.
    // Keep the extension for the encoder and stay in the same folder so the finished file takes its name in one rename.
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
    let dest = video::reserve_new(dir, &format!(".rf-video-{}-{stamp}.{}", std::process::id(), target.ext()))?;
    let job = VideoJob { source: source.to_path_buf(), dest, target, options: *options };
    let id = file_id(&job.dest);
    let result = run(&job).and_then(|()| {
        // If someone replaced even the temporary file, leave the replacement where it is.
        if id.is_some() && file_id(&job.dest) != id {
            return Err(std::io::Error::from(std::io::ErrorKind::NotFound).into());
        }
        let name = rf_convert::target_name(source, target.ext());
        for n in 1u32.. {
            let path = dir.join(rf_convert::candidate_name(&name, n));
            match rf_win::fileops::rename_no_replace(&job.dest, &path) {
                Ok(()) => return Ok(path),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists || path.is_dir() => continue,
                Err(e) => return Err(e.into()),
            }
        }
        unreachable!("the loop over names only ends by returning")
    });
    if result.is_err() && id.is_some() && file_id(&job.dest) == id {
        let _ = std::fs::remove_file(&job.dest);
    }
    result
}

#[cfg(windows)]
pub(crate) use rf_win::usn::file_id;

#[cfg(unix)]
pub(crate) fn file_id(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    std::fs::symlink_metadata(path).ok().map(|m| (m.dev(), m.ino()))
}

fn run_helper(job: &VideoJob, cancel: &AtomicBool, progress: &dyn Fn(u32)) -> anyhow::Result<()> {
    #[cfg(windows)]
    use std::os::windows::process::CommandExt;
    #[cfg(windows)]
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let exe = std::env::current_exe()?;
    let mut cmd = Command::new(exe);
    cmd.arg(crate::convert_video_helper::ARG)
        .args(job.to_args())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    let mut child = cmd.spawn()?;
    let stdout = child.stdout.take().ok_or_else(|| anyhow::anyhow!("no pipe to the converter"))?;
    let (tx, rx) = std::sync::mpsc::channel::<Line>();
    std::thread::Builder::new().name("rf-convert-video-reader".into()).spawn(move || {
        // ends with the helper: its output closes
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            if let Some(l) = parse_line(&line) {
                if tx.send(l).is_err() {
                    break;
                }
            }
        }
    })?;
    let mut last_heard = Instant::now();
    let outcome: anyhow::Result<()> = loop {
        if cancel.load(Ordering::Relaxed) {
            break Err(Cancelled.into());
        }
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(Line::Progress(p)) => {
                last_heard = Instant::now();
                progress(p);
            }
            Ok(Line::Note(n)) => {
                last_heard = Instant::now();
                log::warn!("convert {}: {n}", job.source.display());
            }
            Ok(Line::Done) => break Ok(()),
            Ok(Line::Failed(why)) => break Err(anyhow::anyhow!("{why}")),
            Err(RecvTimeoutError::Timeout) => {
                if last_heard.elapsed() > SILENCE {
                    break Err(anyhow::anyhow!("{}", t!("Dönüştürücü yanıt vermedi ve sonlandırıldı")));
                }
            }
            // the output closed with no word of the end: the helper crashed (a driver, a decoder)
            Err(RecvTimeoutError::Disconnected) => break Err(anyhow::anyhow!("{}", t!("Dönüştürücü beklenmedik biçimde kapandı"))),
        }
    };
    if outcome.is_err() {
        let _ = child.kill();
    }
    let _ = child.wait();
    outcome
}

/// Converts `sources` one after another. `progress(permille of the whole, name of the file)`. A cancel ends the loop at once: the
/// files not begun are not among the outcomes.
pub fn convert_all(
    sources: &[PathBuf],
    target: VideoTarget,
    options: &VideoOptions,
    cancel: &AtomicBool,
    progress: &dyn Fn(u32, &str),
) -> Vec<(PathBuf, anyhow::Result<PathBuf>)> {
    let n = sources.len().max(1) as u32;
    let mut out = Vec::new();
    for (i, source) in sources.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let name = rf_core::history::display_name(source);
        let i = i as u32;
        progress(i * 1000 / n, &name);
        let r = if rf_convert::is_video(&rf_convert::ext_of(source)) {
            convert_one(source, target, options, cancel, &|p| progress((i * 1000 + p) / n, &name))
        } else {
            Err(anyhow::anyhow!("not a video the converter takes"))
        };
        let stopped = r.as_ref().err().is_some_and(|e| e.downcast_ref::<Cancelled>().is_some());
        if stopped {
            break;
        }
        out.push((source.clone(), r));
    }
    out
}


/// The targets of the "Dönüştür" menu for a selection; empty unless every item is a video (told by the names alone).
pub fn targets(items: &[PathBuf]) -> Vec<VideoTarget> {
    let exts: Vec<String> = items.iter().map(|p| rf_convert::ext_of(p)).collect();
    // (asked only when a video is there: the question starts a thread the first time)
    if !exts.is_empty() && exts.iter().all(|e| rf_convert::is_video(e)) {
        video::video_targets(exts.iter().map(String::as_str), rf_win::convert_video::encoders_cached())
    } else {
        Vec::new()
    }
}

/// The name of a target in the menu: the formats' own names, and the pictures and the sound said in the interface's language.
fn label(target: VideoTarget) -> String {
    match target {
        VideoTarget::FramePng => t!("PNG (bir kare)").to_string(),
        VideoTarget::FrameJpeg => t!("JPEG (bir kare)").to_string(),
        VideoTarget::Gif => t!("GIF (animasyon)").to_string(),
        other => other.label().to_string(),
    }
}

fn target_icon(target: VideoTarget) -> MenuIcon {
    MenuIcon::Lucide(match target {
        VideoTarget::Mp4H264 | VideoTarget::Mp4Hevc | VideoTarget::Mp4Av1 => L::FileVideoCamera,
        VideoTarget::M4a | VideoTarget::Mp3 | VideoTarget::Wav => L::FileMusic,
        VideoTarget::Gif | VideoTarget::FramePng | VideoTarget::FrameJpeg => L::FileImage,
    })
}

/// The "Dönüştür" submenu of videos: one row a target. A click converts at the options a plain click uses; with Shift held the
/// options are asked first.
pub fn menu(items: &crate::ctx_menu::SharedPaths, targets: &[VideoTarget]) -> Vec<Item> {
    let mut rows: Vec<Item> = targets
        .iter()
        .map(|&target| {
            let items = items.clone();
            Item::action(label(target), target_icon(target), move |window, cx| {
                if crate::ctx_menu::shift_down() {
                    options_dialog(items.clone(), target, window, cx);
                } else {
                    let options = crate::convert_defaults::rows(cx, &format!("video:{}", label(target)), 5)
                        .map(|v| options_from_rows(v[0], v[1], v[2], v[3], v[4]))
                        .unwrap_or_default();
                    crate::status_center::convert_videos(cx, items.to_vec(), target, options);
                }
            })
        })
        .collect();
    rows.push(Item::Separator);
    rows.push(Item::action(t!("Shift+tık: seçenekler"), MenuIcon::None, |_, _| {}).enabled(false));
    rows
}

/// The resolutions the options dialog offers (the shortest side; 0 is the video's own).
const RESOLUTIONS: [u32; 4] = [0, 1080, 720, 480];
const GIF_FPS: [u32; 4] = [5, 10, 15, 20];
const GIF_SIDES: [u32; 4] = [320, 480, 640, 800];
/// Where in the video a picture is taken: the first picture, then these seconds.
const FRAME_TIMES: [f64; 5] = [0.0, 1.0, 5.0, 10.0, 30.0];

/// What the dialog's rows stand for. `res`: 0 own size, then 1080, 720, 480 (a row out of range: the video's own);
/// `quality` 0 low, 1 medium, 2 high; `fps`, `side` and `time` index the lists above (out of range: the usual).
pub fn options_from_rows(res: usize, quality: usize, fps: usize, side: usize, time: usize) -> VideoOptions {
    let d = VideoOptions::default();
    VideoOptions {
        short_side: RESOLUTIONS.get(res).copied().filter(|r| *r > 0),
        quality: VideoQuality::from_row(quality),
        fps: GIF_FPS.get(fps).copied().unwrap_or(d.fps),
        gif_side: GIF_SIDES.get(side).copied().unwrap_or(d.gif_side),
        at_secs: FRAME_TIMES.get(time).copied().unwrap_or(d.at_secs),
    }
}

/// Shift+click on a target: the options that matter for it, then the conversion.
fn options_dialog(items: crate::ctx_menu::SharedPaths, target: VideoTarget, window: &mut Window, cx: &mut App) {
    use crate::prompt::{Button, Choice, Kind};
    use std::cell::Cell;
    use std::rc::Rc;
    let res = Rc::new(Cell::new(0usize));
    let quality = Rc::new(Cell::new(1usize));
    let fps = Rc::new(Cell::new(1usize));
    let side = Rc::new(Cell::new(1usize));
    let time = Rc::new(Cell::new(0usize));
    let key = format!("video:{}", label(target));
    let (check, keep, reset) = crate::convert_defaults::prepare(cx, &key, &[&res, &quality, &fps, &side, &time]);
    let row = |label: &str, options: Vec<SharedString>, selected: &Rc<Cell<usize>>| Choice { label: label.to_string().into(), options, selected: selected.clone() };
    let mut choices = Vec::new();
    if matches!(target, VideoTarget::Mp4H264 | VideoTarget::Mp4Hevc | VideoTarget::Mp4Av1 | VideoTarget::FramePng | VideoTarget::FrameJpeg) {
        let options = std::iter::once(SharedString::from(t!("Asıl boyut"))).chain(RESOLUTIONS[1..].iter().map(|r| SharedString::from(format!("{r}p")))).collect();
        choices.push(row(&t!("Çözünürlük"), options, &res));
    }
    if matches!(target, VideoTarget::Mp4H264 | VideoTarget::Mp4Hevc | VideoTarget::Mp4Av1 | VideoTarget::M4a | VideoTarget::Mp3 | VideoTarget::FrameJpeg) {
        choices.push(row(&t!("Kalite"), vec![t!("Düşük").into(), t!("Normal").into(), t!("Yüksek").into()], &quality));
    }
    if target == VideoTarget::Gif {
        choices.push(row(&t!("Saniyedeki kare"), GIF_FPS.iter().map(|f| SharedString::from(f.to_string())).collect(), &fps));
        choices.push(row(&t!("En uzun kenar"), GIF_SIDES.iter().map(|s| SharedString::from(format!("{s} px"))).collect(), &side));
    }
    if target.is_frame() {
        let options = FRAME_TIMES.iter().map(|s| SharedString::from(if *s == 0.0 { t!("İlk kare").to_string() } else { format!("{s} s") })).collect();
        choices.push(row(&t!("Zaman"), options, &time));
    }
    let title = t!("{format} biçimine dönüştür").replace("{format}", &label(target));
    let message = format!("{}: {}", t!("Seçili"), crate::i18n::items(items.len()));
    let go = Button::new(t!("Dönüştür"), Kind::Primary, move |_, _, cx| {
        if keep.get() {
            crate::convert_defaults::save(cx, &key, &[&res, &quality, &fps, &side, &time]);
        }
        crate::status_center::convert_videos(cx, items.to_vec(), target, options_from_rows(res.get(), quality.get(), fps.get(), side.get(), time.get()));
        Ok(())
    });
    let cancel = Button::new(t!("İptal"), Kind::Normal, |_, _, _| Ok(()));
    crate::prompt::show_with_checks(title, Some(message), choices, vec![check], vec![go, cancel], reset, window, cx);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_video_conversion_keeps_a_file_saved_under_the_same_name_while_it_runs() {
        use std::fs;
        let dir = std::env::temp_dir().join(format!("rf-video-result-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let source = dir.join("clip.mov");
        let dest = dir.join("clip.mp4");
        fs::write(&source, b"source").unwrap();
        fs::write(dir.join("clip (2).mp4"), b"earlier").unwrap();
        for cancel in [true, false] {
            let result = convert_with(&source, VideoTarget::Mp4H264, &VideoOptions::default(), |job| {
                fs::write(dir.join("incoming"), b"another file")?;
                fs::rename(dir.join("incoming"), &dest)?;
                if cancel {
                    return Err(Cancelled.into());
                }
                fs::write(&job.dest, b"converted")?;
                Ok(())
            });
            assert_eq!(fs::read(&dest).unwrap(), b"another file");
            assert_eq!(fs::read(dir.join("clip (2).mp4")).unwrap(), b"earlier");
            if cancel {
                assert!(result.unwrap_err().is::<Cancelled>());
                fs::remove_file(&dest).unwrap();
            } else {
                let path = result.unwrap();
                assert_eq!(path, dir.join("clip (3).mp4"));
                assert_eq!(fs::read(path).unwrap(), b"converted");
            }
            assert_eq!(fs::read_dir(&dir).unwrap().count(), if cancel { 2 } else { 4 });
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_video_conversion_leaves_a_replacement_for_its_temporary_file_alone() {
        use std::fs;
        let dir = std::env::temp_dir().join(format!("rf-video-replaced-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        for cancel in [true, false] {
            let mut temp = PathBuf::new();
            let result = convert_with(&dir.join("clip.mov"), VideoTarget::Mp4H264, &VideoOptions::default(), |job| {
                temp = job.dest.clone();
                fs::write(dir.join("incoming"), b"another file")?;
                fs::rename(dir.join("incoming"), &temp)?;
                if cancel { Err(Cancelled.into()) } else { Ok(()) }
            });
            assert!(result.is_err());
            assert_eq!(fs::read(&temp).unwrap(), b"another file");
            fs::remove_file(temp).unwrap();
        }
        fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn the_helpers_lines_are_read() {
        assert_eq!(parse_line("P 250\r\n"), Some(Line::Progress(250)));
        assert_eq!(parse_line("P 99999"), Some(Line::Progress(1000)), "never past the end");
        assert_eq!(parse_line("OK\n"), Some(Line::Done));
        assert_eq!(parse_line("E the file is broken"), Some(Line::Failed("the file is broken".into())));
        assert_eq!(parse_line("N no sound"), Some(Line::Note("no sound".into())));
        assert_eq!(parse_line("hello"), None);
        assert_eq!(parse_line("P x"), None);
    }

    #[test]
    fn the_options_rows_stand_for_the_video_options() {
        let plain = options_from_rows(0, 1, 1, 1, 0);
        assert_eq!(plain, VideoOptions::default(), "the rows as the dialog opens: what a plain click does");
        let small = options_from_rows(3, 0, 3, 0, 2);
        assert_eq!((small.short_side, small.quality, small.fps, small.gif_side, small.at_secs), (Some(480), VideoQuality::Low, 20, 320, 5.0));
        assert_eq!(options_from_rows(1, 2, 0, 3, 4).short_side, Some(1080));
        assert_eq!(options_from_rows(99, 99, 99, 99, 99), VideoOptions::default(), "rows out of range: the usual");
    }

    #[test]
    fn only_a_selection_of_videos_gets_the_menu() {
        let p = |s: &str| PathBuf::from(s);
        assert!(!targets(&[p("a.mp4"), p("b.MKV")]).is_empty());
        assert!(targets(&[p("a.mp4"), p("notes.txt")]).is_empty());
        assert!(targets(&[]).is_empty());
        assert!(targets(&[p("a.png")]).is_empty());
    }
}
