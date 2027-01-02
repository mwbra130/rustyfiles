//! Audio conversion on Linux, done by the `ffmpeg` program (the Windows build uses Media Foundation and its own encoders, see
//! `rf_win::convert_audio`).
//!
//! The file manager's side is the same on both systems: it starts a helper process (`--audio-helper`, `rf-app/src/convert_audio.rs`)
//! that calls [`convert_file`] and tells the file manager what happens. This is the Linux `convert_file`. No library is linked and no
//! dependency is added: `ffmpeg` and `ffprobe` are started as programs, and a PC without them gets a plain "install ffmpeg" error.
//!
//! ffmpeg writes into a temporary file beside the source. The finished file takes the first free name.
//! The tags (title, artist, album, cover) are carried over by the same code the Windows build uses
//! (`rf_convert::audio::copy_tags`), so both systems treat them alike. The ffmpeg process is killed by the kernel when its parent
//! ends (`PR_SET_PDEATHSIG`): the file manager ends the helper to cancel, and the encoder must not go on writing after that.

use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail, ensure};
use rf_convert::{AudioFormat, AudioOptions};

/// What a PC without ffmpeg is told.
const NO_FFMPEG: &str = "ffmpeg is not installed. Install it (for example `sudo pacman -S ffmpeg` or `sudo apt install ffmpeg`) and try again";

/// What ffprobe says of the first sound of a file.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Probe {
    /// Length in seconds, when known.
    duration: Option<f64>,
    channels: Option<u32>,
    /// Bits of a sample of the source (0 for a source that has none, such as MP3).
    bits: u32,
}

/// The command line of ffmpeg (without the program's name) for one file.
fn args(source: &Path, dest: &Path, format: AudioFormat, o: &AudioOptions, probe: Probe) -> Vec<OsString> {
    let mut a: Vec<OsString> = ["-nostdin", "-hide_banner", "-loglevel", "error", "-nostats", "-progress", "pipe:1", "-y", "-i"].iter().map(OsString::from).collect();
    a.push(source.as_os_str().to_owned());
    let mut put = |items: &[&str]| a.extend(items.iter().map(OsString::from));
    // the sound only; the tags are carried over afterwards by copy_tags (as on Windows)
    put(&["-map", "0:a:0", "-vn", "-sn", "-dn", "-map_metadata", "-1"]);
    if let Some(rate) = o.sample_rate {
        put(&["-ar", &rate.to_string()]);
    }
    match o.channels {
        Some(n) => put(&["-ac", &n.to_string()]),
        // a surround mix is brought down to two (MP3 has no more, and a stereo player wants no more)
        None if probe.channels.is_some_and(|c| c > 2) => put(&["-ac", "2"]),
        None => {}
    }
    // 24 bits for a source that has more than 16, else 16 (the Windows rule)
    let bits = o.bits.map(u32::from).unwrap_or(if probe.bits > 16 { 24 } else { 16 });
    let kbps = format!("{}k", o.bitrate_kbps);
    match format {
        AudioFormat::Mp3 => put(&["-c:a", "libmp3lame", "-b:a", &kbps, "-f", "mp3"]),
        AudioFormat::M4a => put(&["-c:a", "aac", "-b:a", &kbps, "-f", "ipod"]),
        AudioFormat::Flac if bits > 16 => put(&["-c:a", "flac", "-sample_fmt", "s32", "-bits_per_raw_sample", "24", "-f", "flac"]),
        AudioFormat::Flac => put(&["-c:a", "flac", "-sample_fmt", "s16", "-f", "flac"]),
        AudioFormat::Wav if bits > 16 => put(&["-c:a", "pcm_s24le", "-f", "wav"]),
        AudioFormat::Wav => put(&["-c:a", "pcm_s16le", "-f", "wav"]),
    }
    a.push(dest.as_os_str().to_owned());
    a
}

/// The seconds of a `-progress` line (`out_time_us=1500000`), if it is one. `N/A` (nothing written yet) is none.
fn parse_progress(line: &str) -> Option<f64> {
    let us: i64 = line.strip_prefix("out_time_us=")?.trim().parse().ok()?;
    (us >= 0).then_some(us as f64 / 1e6)
}

/// Length, channels and bit depth of the first sound of `source`, by `ffprobe`; whatever it cannot tell is left unknown.
fn probe(source: &Path) -> Probe {
    let ask = |entries: &str, select: Option<&str>| -> String {
        let mut cmd = Command::new("ffprobe");
        cmd.args(["-v", "error"]);
        if let Some(s) = select {
            cmd.args(["-select_streams", s]);
        }
        let out = cmd.args(["-show_entries", entries, "-of", "default=noprint_wrappers=1:nokey=0"]).arg(source).stdin(Stdio::null()).stderr(Stdio::null()).output();
        out.map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default()
    };
    let value = |text: &str, key: &str| -> Option<String> {
        text.lines().find_map(|l| l.strip_prefix(key).and_then(|r| r.strip_prefix('=')).map(|v| v.trim().to_string()))
    };
    // one ffprobe for both: selecting the audio stream does not suppress the format duration
    let text = ask("format=duration:stream=channels,bits_per_raw_sample,bits_per_sample", Some("a:0"));
    let number = |key: &str| value(&text, key).and_then(|v| v.parse::<u32>().ok());
    Probe {
        duration: value(&text, "duration").and_then(|v| v.parse::<f64>().ok()).filter(|d| d.is_finite() && *d > 0.0),
        channels: number("channels"),
        bits: number("bits_per_raw_sample").filter(|b| *b > 0).or_else(|| number("bits_per_sample")).unwrap_or(0),
    }
}

/// Converts `source` to `format` next to it. `on_dest` is told the temporary file as soon as it exists. `progress(0..=1)`; `cancel()` is
/// asked while it works. Gives the new file, or `None` when it was cancelled (nothing is left). A file that fails is removed too: no
/// half-written file stays.
pub fn convert_file(
    source: &Path,
    format: AudioFormat,
    options: &AudioOptions,
    on_dest: &dyn Fn(&Path),
    progress: &mut dyn FnMut(f32),
    cancel: &dyn Fn() -> bool,
) -> Result<Option<PathBuf>> {
    ensure!(crate::on_path("ffmpeg"), "{NO_FFMPEG}");
    let info = probe(source);
    let file_id = |path: &Path| {
        use std::os::unix::fs::MetadataExt;
        std::fs::symlink_metadata(path).ok().map(|m| (m.dev(), m.ino()))
    };
    rf_convert::audio::encode_new(source, format, on_dest, file_id, crate::fileops::rename_no_replace, |file, dest| {
        drop(file);
        run(source, dest, format, options, info, progress, cancel)
    }, |dest| {
        if options.keep_tags {
            // (a source with odd tags is still converted: the sound is what was asked for)
            if let Err(e) = rf_convert::audio::copy_tags(source, dest, format) {
                log::warn!("convert audio: {}: {e:#}", source.display());
            }
        }
    })
}

/// Runs ffmpeg. `Ok(false)`: it was cancelled.
fn run(source: &Path, dest: &Path, format: AudioFormat, options: &AudioOptions, info: Probe, progress: &mut dyn FnMut(f32), cancel: &dyn Fn() -> bool) -> Result<bool> {
    let mut cmd = Command::new("ffmpeg");
    cmd.args(args(source, dest, format, options, info)).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    // SAFETY: only async-signal-safe calls (prctl, nice) run between fork and exec.
    unsafe {
        cmd.pre_exec(|| {
            // ends with the process that started it (a cancel ends the helper with a kill), and gives way to the rest
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
            libc::nice(5);
            Ok(())
        });
    }
    let mut child = cmd.spawn().context("ffmpeg could not be started")?;
    let stdout = child.stdout.take().context("no pipe to ffmpeg")?;
    let mut stderr = child.stderr.take().context("no pipe to ffmpeg")?;
    // (read all the time: a full pipe would stop ffmpeg)
    let errors = std::thread::spawn(move || {
        let mut text = String::new();
        let _ = (&mut stderr).take(64 * 1024).read_to_string(&mut text);
        text
    });
    let mut stopped = cancel();
    // How far the work is, as far as ffmpeg has said (never back). ffmpeg ends a block of `-progress` lines about twice a second for
    // as long as it works, also when the file has no known length. Each block is passed on as a sign of life: the file manager ends
    // a helper that says nothing for two minutes, and a long conversion must not be taken for a hung one.
    let mut done = 0.0f64;
    if !stopped {
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            if let (Some(secs), Some(total)) = (parse_progress(&line), info.duration) {
                done = done.max((secs / total).clamp(0.0, 1.0));
            }
            if line.starts_with("progress=") {
                progress(done as f32);
            }
            if cancel() {
                stopped = true;
                break;
            }
        }
    }
    if stopped {
        let _ = child.kill();
        let _ = child.wait();
        let _ = errors.join();
        return Ok(false);
    }
    let status = child.wait()?;
    let text = errors.join().unwrap_or_default();
    if !status.success() {
        let why = text.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("ffmpeg stopped without saying why");
        bail!("{why}");
    }
    ensure!(std::fs::metadata(dest).is_ok_and(|m| m.len() > 0), "ffmpeg made an empty file");
    progress(1.0);
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(a: &[OsString]) -> Vec<String> {
        a.iter().map(|x| x.to_string_lossy().into_owned()).collect()
    }

    fn has(a: &[String], pair: [&str; 2]) -> bool {
        a.windows(2).any(|w| w[0] == pair[0] && w[1] == pair[1])
    }

    fn build(format: AudioFormat, o: AudioOptions, probe: Probe) -> Vec<String> {
        text(&args(Path::new("/tmp/in.ogg"), Path::new("/tmp/out.x"), format, &o, probe))
    }

    #[test]
    fn the_command_line_of_each_format() {
        let o = AudioOptions { bitrate_kbps: 256, ..AudioOptions::default() };
        let mp3 = build(AudioFormat::Mp3, o, Probe::default());
        assert!(has(&mp3, ["-c:a", "libmp3lame"]) && has(&mp3, ["-b:a", "256k"]) && mp3.contains(&"-vn".to_string()));
        assert_eq!(mp3.last().unwrap(), "/tmp/out.x", "the new file comes last");
        assert!(has(&mp3, ["-i", "/tmp/in.ogg"]) && mp3.contains(&"-y".to_string()));
        let m4a = build(AudioFormat::M4a, o, Probe::default());
        assert!(has(&m4a, ["-c:a", "aac"]) && has(&m4a, ["-f", "ipod"]));
        let wav = build(AudioFormat::Wav, o, Probe::default());
        assert!(has(&wav, ["-c:a", "pcm_s16le"]) && !wav.contains(&"-b:a".to_string()), "a lossless format has no bit rate");
    }

    #[test]
    fn the_bit_depth_follows_the_options_then_the_source() {
        let o = AudioOptions::default();
        let deep = Probe { bits: 24, ..Probe::default() };
        assert!(has(&build(AudioFormat::Wav, o, deep), ["-c:a", "pcm_s24le"]));
        assert!(has(&build(AudioFormat::Flac, o, deep), ["-sample_fmt", "s32"]));
        assert!(has(&build(AudioFormat::Wav, o, Probe::default()), ["-c:a", "pcm_s16le"]), "a source with no depth gets 16");
        let sixteen = AudioOptions { bits: Some(16), ..o };
        assert!(has(&build(AudioFormat::Wav, sixteen, deep), ["-c:a", "pcm_s16le"]), "what was asked wins");
        let twenty_four = AudioOptions { bits: Some(24), ..o };
        assert!(has(&build(AudioFormat::Flac, twenty_four, Probe::default()), ["-bits_per_raw_sample", "24"]));
    }

    #[test]
    fn rate_and_channels() {
        let o = AudioOptions { sample_rate: Some(44_100), channels: Some(1), ..AudioOptions::default() };
        let a = build(AudioFormat::Mp3, o, Probe::default());
        assert!(has(&a, ["-ar", "44100"]) && has(&a, ["-ac", "1"]));
        let surround = Probe { channels: Some(6), ..Probe::default() };
        assert!(has(&build(AudioFormat::Mp3, AudioOptions::default(), surround), ["-ac", "2"]), "a surround mix comes down to two");
        let stereo = Probe { channels: Some(2), ..Probe::default() };
        assert!(!build(AudioFormat::Mp3, AudioOptions::default(), stereo).contains(&"-ac".to_string()));
    }

    #[test]
    fn the_progress_lines_of_ffmpeg() {
        assert_eq!(parse_progress("out_time_us=1500000"), Some(1.5));
        assert_eq!(parse_progress("out_time_us=N/A"), None);
        assert_eq!(parse_progress("progress=end"), None);
    }

    // ---- with the real ffmpeg (skipped on a PC that has none) ----

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("rf-ffmpeg-audio-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn tools() -> bool {
        crate::on_path("ffmpeg") && crate::on_path("ffprobe")
    }

    fn has_encoder(name: &str) -> bool {
        Command::new("ffmpeg").args(["-hide_banner", "-encoders"]).output().is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains(name))
    }

    /// A 2 second sound with a title and an artist: `file` takes its format from its extension.
    fn sample(dir: &Path, file: &str, extra: &[&str]) -> PathBuf {
        let path = dir.join(file);
        let ok = Command::new("ffmpeg")
            .args(["-v", "error", "-f", "lavfi", "-i", "sine=frequency=440:duration=2"])
            .args(extra)
            .args(["-metadata", "title=Test Song", "-metadata", "artist=Test Artist", "-y"])
            .arg(&path)
            .status()
            .is_ok_and(|s| s.success());
        assert!(ok, "the sample {file} could not be made");
        path
    }

    fn ff(file: &Path, entries: &str) -> String {
        let out = Command::new("ffprobe").args(["-v", "error", "-show_entries", entries, "-of", "default=noprint_wrappers=1:nokey=1"]).arg(file).output().unwrap();
        String::from_utf8_lossy(&out.stdout).trim().replace('\n', " ")
    }

    fn convert(source: &Path, format: AudioFormat, o: &AudioOptions) -> (Result<Option<PathBuf>>, Vec<f32>, Vec<PathBuf>) {
        let seen = std::cell::RefCell::new(Vec::new());
        let dests = std::cell::RefCell::new(Vec::new());
        let r = convert_file(source, format, o, &|p| dests.borrow_mut().push(p.to_path_buf()), &mut |p| seen.borrow_mut().push(p), &|| false);
        (r, seen.into_inner(), dests.into_inner())
    }

    #[test]
    fn a_wav_and_an_mp3_become_each_other_and_the_others() {
        if !tools() || !has_encoder("libmp3lame") {
            return;
        }
        let s = Scratch::new("formats");
        let o = AudioOptions::default();
        let mp3 = sample(&s.0, "song.mp3", &[]);
        let (r, seen, dests) = convert(&mp3, AudioFormat::Wav, &o);
        let wav = r.unwrap().unwrap();
        assert_eq!(wav, s.0.join("song.wav"));
        assert_eq!(dests.len(), 1);
        assert_eq!(dests[0].parent(), wav.parent());
        assert_eq!(dests[0].extension(), wav.extension());
        assert!(!dests[0].exists(), "the name sent for cancellation is gone");
        assert_eq!(ff(&wav, "stream=codec_name"), "pcm_s16le");
        assert_eq!(seen.last(), Some(&1.0));
        assert!(seen.windows(2).all(|w| w[0] <= w[1]), "the progress only grows: {seen:?}");
        // a second conversion takes a free name, and the first file is left alone
        let (r, _, _) = convert(&mp3, AudioFormat::Wav, &o);
        assert_eq!(r.unwrap().unwrap(), s.0.join("song (2).wav"));
        let (r, _, _) = convert(&wav, AudioFormat::Mp3, &AudioOptions { bitrate_kbps: 128, ..o });
        let back = r.unwrap().unwrap();
        assert_eq!(ff(&back, "stream=codec_name"), "mp3");
        let (r, _, _) = convert(&wav, AudioFormat::Flac, &o);
        assert_eq!(ff(&r.unwrap().unwrap(), "stream=codec_name"), "flac");
        let (r, _, _) = convert(&wav, AudioFormat::M4a, &o);
        assert_eq!(ff(&r.unwrap().unwrap(), "stream=codec_name"), "aac");
    }

    #[test]
    fn the_options_are_kept() {
        if !tools() {
            return;
        }
        let s = Scratch::new("options");
        let wav = sample(&s.0, "tone.wav", &[]);
        let o = AudioOptions { sample_rate: Some(22_050), channels: Some(2), bits: Some(24), ..AudioOptions::default() };
        let (r, _, _) = convert(&wav, AudioFormat::Flac, &o);
        let flac = r.unwrap().unwrap();
        assert_eq!(ff(&flac, "stream=sample_rate,channels"), "22050 2");
        assert_eq!(ff(&flac, "stream=bits_per_raw_sample"), "24");
    }

    #[test]
    fn the_tags_are_carried_over_and_can_be_left() {
        if !tools() {
            return;
        }
        let s = Scratch::new("tags");
        let flac = sample(&s.0, "tagged.flac", &[]);
        let (r, _, _) = convert(&flac, AudioFormat::M4a, &AudioOptions::default());
        let m4a = r.unwrap().unwrap();
        let tags = ff(&m4a, "format_tags=title,artist");
        assert!(tags.contains("Test Song") && tags.contains("Test Artist"), "{tags}");
        let (r, _, _) = convert(&flac, AudioFormat::Wav, &AudioOptions { keep_tags: false, ..AudioOptions::default() });
        let bare = r.unwrap().unwrap();
        assert!(!ff(&bare, "format_tags=title").contains("Test Song"));
    }

    #[test]
    fn a_surround_sound_comes_down_to_two() {
        if !tools() || !has_encoder("libmp3lame") {
            return;
        }
        let s = Scratch::new("surround");
        let src = s.0.join("six.flac");
        let ok = Command::new("ffmpeg")
            .args(["-v", "error", "-f", "lavfi", "-i", "sine=duration=1", "-ac", "6", "-y"])
            .arg(&src)
            .status()
            .is_ok_and(|s| s.success());
        assert!(ok);
        let (r, _, _) = convert(&src, AudioFormat::Mp3, &AudioOptions::default());
        assert_eq!(ff(&r.unwrap().unwrap(), "stream=channels"), "2");
    }

    /// A file whose length is not known still tells that it lives (ffmpeg's blocks come all the same).
    #[test]
    fn the_work_tells_that_it_lives_also_when_it_cannot_tell_how_far_it_is() {
        if !tools() {
            return;
        }
        let s = Scratch::new("alive");
        let wav = sample(&s.0, "a.wav", &[]);
        let dest = s.0.join("a.flac");
        std::fs::write(&dest, b"").unwrap();
        let mut seen = Vec::new();
        // (the length is said to be unknown)
        let made = run(&wav, &dest, AudioFormat::Flac, &AudioOptions::default(), Probe::default(), &mut |p| seen.push(p), &|| false).unwrap();
        assert!(made);
        assert!(seen.len() >= 2, "a sign of life besides the end: {seen:?}");
        assert!(seen.windows(2).all(|w| w[0] <= w[1]));
    }

    #[test]
    fn a_cancel_leaves_nothing_and_a_broken_file_says_so() {
        if !tools() {
            return;
        }
        let s = Scratch::new("cancel");
        let wav = sample(&s.0, "a.wav", &[]);
        let r = convert_file(&wav, AudioFormat::Flac, &AudioOptions::default(), &|_| {}, &mut |_| {}, &|| true).unwrap();
        assert!(r.is_none());
        assert!(!s.0.join("a.flac").exists(), "the half file is removed");

        let bad = s.0.join("bad.mp3");
        std::fs::write(&bad, b"this is not a sound").unwrap();
        let err = convert_file(&bad, AudioFormat::Wav, &AudioOptions::default(), &|_| {}, &mut |_| {}, &|| false).unwrap_err();
        assert!(!format!("{err:#}").is_empty());
        assert!(!s.0.join("bad.wav").exists(), "a failed file leaves nothing");
    }
}
