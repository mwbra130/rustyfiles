//! `rustyfiles convert <files...> --to <format> [--quality 1-100] [--max <px>] [--metadata remove|keep|nolocation] [--first-frame]`: the converter from a terminal or a script (step 1d of
//! the converter's plan). The same work as the right-click menu's Convert (`rf_win::convert::pictures`): the new files go next to the
//! originals and never replace a file. No window, no settings: it prints one line a file ("source -> new" or "source: why") where the
//! caller reads (`state_api::write_out`), and exits 0 when every file was converted, 1 when some were not, 2 for a command it cannot
//! read (with the usage).

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use anyhow::{Context, ensure};
use rf_convert::{AudioFormat, AudioOptions, DocFormat, Metadata, PictureFormat, PictureOptions, TableFormat, TableOptions, TextFormat, VideoOptions, VideoQuality, VideoTarget};

pub const ARG: &str = "convert";
pub const HEIF_WORKER_ARG: &str = "--heif-worker";

/// What the files are to become: a picture format, or a text one (plain text, Markdown, HTML).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Target {
    Picture(PictureFormat),
    Text(TextFormat),
    /// A table or data format (csv, tsv, xlsx, ods, json). `md` and `html` are text formats here; for a table file they mean a table.
    Table(TableFormat),
    Audio(AudioFormat),
    /// One of the video words (`mp4`, `hevc`, `av1`). For a video file `m4a`, `mp3` and `wav` (the audio words) mean its sound, and `png`,
    /// `jpg` and `gif` one frame of it (the first, or `--at`) and an animation: see [`video_target`].
    Video(VideoTarget),
    /// A document of the document family (`--to pdf` or `--to docx`).
    Document(DocFormat),
}

/// What the command line asks for.
#[derive(Debug, PartialEq)]
pub struct Job {
    pub files: Vec<PathBuf>,
    pub format: Target,
    pub quality: u8,
    pub max_side: Option<u32>,
    pub table: TableOptions,
    pub metadata: Metadata,
    pub first_frame_only: bool,
    /// The audio options (`--bitrate`, `--rate`, `--channels`, `--bits`, `--no-tags`); the defaults for any other target.
    pub audio: AudioOptions,
    /// The video family's options: `--res`, `--fps`, `--at`, and `--quality` and `--max` as they apply to a video.
    pub video: VideoOptions,
    /// Pictures into a PDF: a PDF each, not one with a page a picture.
    pub separate: bool,
    /// The resolution PDF pages are drawn at, when a PDF turns into pictures.
    pub dpi: u32,
}

const USAGE: &str = "usage: rustyfiles convert <files...> --to <png|jpg|webp|avif|jxl|bmp|tif|gif|ico|qoi|md|html|txt|csv|tsv|xlsx|ods|json|mp3|m4a|flac|wav|mp4|hevc|av1|pdf|docx> [--quality 1-100] [--max <pixels>] [--metadata remove|keep|nolocation] [--first-frame] [--semicolon] [--compact] [--separate] [--dpi <n>]
   video: --to <mp4|hevc|av1|m4a|mp3|wav|gif|png|jpg> [--res <1080|720|480>] [--fps <1-30>] [--at <seconds>]
   audio: --to <mp3|m4a|flac|wav> [--bitrate <kbps>] [--rate <Hz>] [--channels 1|2] [--bits 16|24] [--no-tags]";

/// Reads the words after `convert`. A format is named by its extension (`png`, `jpg`, `jpeg`, `tiff`, `jxl`…), in any case.
pub fn parse(args: &[String]) -> Result<Job, String> {
    let mut files = Vec::new();
    let (mut format, mut quality, mut max_side) = (None, 90u8, None);
    let mut table = TableOptions::default();
    let (mut metadata, mut first_frame_only) = (Metadata::Remove, false);
    let mut audio = AudioOptions::default();
    let mut video = VideoOptions::default();
    let (mut separate, mut dpi) = (false, 150u32);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut value = |name: &str| it.next().cloned().ok_or_else(|| format!("{name} needs a value"));
        match a.as_str() {
            "--to" => {
                let v = value("--to")?;
                let ext = v.trim_start_matches('.').to_ascii_lowercase();
                let target = PictureFormat::of_ext(&ext)
                    .map(Target::Picture)
                    .or_else(|| TextFormat::of_ext(&ext).map(Target::Text))
                    .or_else(|| TableFormat::of_ext(&ext).map(Target::Table))
                    .or_else(|| AudioFormat::of_ext(&ext).map(Target::Audio))
                    .or_else(|| VideoTarget::of_key(&ext).map(Target::Video))
                    .or_else(|| (ext == "pdf").then_some(Target::Document(DocFormat::Pdf)))
                    .or_else(|| (ext == "docx").then_some(Target::Document(DocFormat::Docx)));
                format = Some(target.ok_or_else(|| format!("unknown format: {v}"))?);
            }
            "--quality" => {
                let v = value("--quality")?;
                quality = v.parse::<u8>().ok().filter(|q| (1..=100).contains(q)).ok_or_else(|| format!("--quality takes 1 to 100, not {v}"))?;
            }
            "--max" => {
                let v = value("--max")?;
                max_side = Some(v.parse::<u32>().ok().filter(|m| *m >= 1).ok_or_else(|| format!("--max takes a number of pixels, not {v}"))?);
            }
            // (CSV with semicolons, JSON on one line)
            "--semicolon" => table.semicolon = true,
            "--compact" => table.compact_json = true,
            "--metadata" => {
                let v = value("--metadata")?;
                metadata = match v.to_ascii_lowercase().as_str() {
                    "remove" | "none" => Metadata::Remove,
                    "keep" | "all" => Metadata::Keep,
                    "nolocation" | "no-location" => Metadata::KeepWithoutLocation,
                    _ => return Err(format!("--metadata takes remove, keep or nolocation, not {v}")),
                };
            }
            "--first-frame" => first_frame_only = true,
            "--bitrate" => {
                let v = value("--bitrate")?;
                audio.bitrate_kbps = v.parse::<u32>().ok().filter(|b| (8..=640).contains(b)).ok_or_else(|| format!("--bitrate takes kilobits a second (8 to 640), not {v}"))?;
            }
            "--rate" => {
                let v = value("--rate")?;
                audio.sample_rate = Some(v.parse::<u32>().ok().filter(|r| (8_000..=384_000).contains(r)).ok_or_else(|| format!("--rate takes a sample rate in Hz, not {v}"))?);
            }
            "--channels" => {
                let v = value("--channels")?;
                audio.channels = Some(v.parse::<u16>().ok().filter(|c| (1..=2).contains(c)).ok_or_else(|| format!("--channels takes 1 or 2, not {v}"))?);
            }
            "--bits" => {
                let v = value("--bits")?;
                audio.bits = Some(v.parse::<u8>().ok().filter(|b| matches!(b, 16 | 24)).ok_or_else(|| format!("--bits takes 16 or 24, not {v}"))?);
            }
            "--no-tags" => audio.keep_tags = false,
            "--separate" => separate = true,
            "--dpi" => {
                let v = value("--dpi")?;
                dpi = v.parse::<u32>().ok().filter(|d| (36..=1200).contains(d)).ok_or_else(|| format!("--dpi takes 36 to 1200, not {v}"))?;
            }
            "--res" => {
                let v = value("--res")?;
                let px = v.trim_end_matches(['p', 'P']).parse::<u32>().ok().filter(|r| *r >= 2).ok_or_else(|| format!("--res takes a size like 720, not {v}"))?;
                video.short_side = Some(px);
            }
            "--fps" => {
                let v = value("--fps")?;
                video.fps = v.parse::<u32>().ok().filter(|f| (1..=30).contains(f)).ok_or_else(|| format!("--fps takes 1 to 30, not {v}"))?;
            }
            "--at" => {
                let v = value("--at")?;
                video.at_secs = v.parse::<f64>().ok().filter(|t| *t >= 0.0 && t.is_finite()).ok_or_else(|| format!("--at takes a time in seconds, not {v}"))?;
            }
            s if s.starts_with("--") => return Err(format!("unknown option: {s}")),
            s => files.push(PathBuf::from(s)),
        }
    }
    let format = format.ok_or("--to is missing")?;
    if files.is_empty() {
        return Err("no files given".into());
    }
    // (`--quality` and `--max` mean the same kind of thing for a video: how good, and how big a GIF may be)
    video.quality = VideoQuality::from_percent(quality);
    if let Some(m) = max_side {
        video.gif_side = m.clamp(16, 4096);
    }
    Ok(Job { files, format, quality, max_side, table, metadata, first_frame_only, audio, video, separate, dpi })
}

/// Runs `rustyfiles convert …` (the words after `convert`). The exit code.
pub fn run(args: &[String]) -> i32 {
    let job = match parse(args) {
        Ok(job) => job,
        Err(why) => {
            crate::state_api::write_out(&format!("{why}\n{USAGE}"));
            return 2;
        }
    };
    // relative names are the terminal's folder's
    let here = std::env::current_dir().unwrap_or_default();
    let files: Vec<PathBuf> = job.files.iter().map(|f| if f.is_absolute() { f.clone() } else { here.join(f) }).collect();
    let lines = convert_all(&job, &files);
    let failed = lines.iter().filter(|(ok, _)| !ok).count();
    for (_, line) in &lines {
        crate::state_api::write_out(line);
    }
    i32::from(failed > 0)
}

fn is_heif(path: &Path) -> bool {
    path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("heic") || ext.eq_ignore_ascii_case("heif"))
}

/// Windows' HEIF codec can report an apartment conflict while copying pixels in the GUI process.
/// Run these files in the windowless converter process, where Windows can set up its codec.
pub fn menu_picture(source: &Path, format: PictureFormat, options: &PictureOptions) -> anyhow::Result<PathBuf> {
    if !is_heif(source) {
        return rf_win::convert::picture(source, format, options);
    }

    #[cfg(windows)]
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    #[cfg(windows)]
    use windows::Win32::System::Threading::CREATE_NO_WINDOW;

    let mut cmd = Command::new(std::env::current_exe()?);
    cmd.arg(HEIF_WORKER_ARG)
        .arg(source)
        .arg(format.ext())
        .arg(serde_json::to_string(options)?)
        .stdin(Stdio::null());
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW.0);
    let output = cmd.output().context("starting the HEIF converter")?;
    let reply = String::from_utf8_lossy(&output.stdout);
    let reply = reply.trim_end_matches(['\r', '\n']);
    if !output.status.success() {
        ensure!(!reply.is_empty(), "the HEIF converter stopped ({})", output.status);
        anyhow::bail!("{reply}");
    }
    let name = Path::new(reply);
    ensure!(name.file_name() == Some(name.as_os_str()), "the HEIF converter returned an invalid file name");
    Ok(source.parent().context("the source has no folder")?.join(name))
}

fn heif_job(args: &[OsString]) -> anyhow::Result<(PathBuf, PictureFormat, PictureOptions)> {
    let [source, format, options] = args else { anyhow::bail!("the HEIF converter was started wrongly") };
    let source = PathBuf::from(source);
    ensure!(is_heif(&source), "the HEIF converter was not given a HEIF file");
    let format = format.to_str().and_then(PictureFormat::of_ext).context("unknown picture format")?;
    let options = serde_json::from_str(options.to_str().context("invalid picture options")?)?;
    Ok((source, format, options))
}

/// The helper returns the new file's name on success or the conversion error on failure.
pub fn run_heif_worker(args: &[OsString]) -> i32 {
    let result = heif_job(args).and_then(|(source, format, options)| {
        rf_win::convert::pictures(&[source], format, &options, &AtomicBool::new(false), &|_, _, _| {})
            .pop()
            .context("the picture conversion did not run")?
            .result
    });
    match result {
        Ok(path) => {
            crate::state_api::write_out(&path.file_name().unwrap_or_default().to_string_lossy());
            0
        }
        Err(e) => {
            crate::state_api::write_out(&format!("{e:#}"));
            1
        }
    }
}

/// One line the command prints for a file: "source -> new" (with what could not be kept in brackets), or "source: why".
fn done_line(source: &Path, new: &[PathBuf], notes: &[String]) -> (bool, String) {
    let made = new.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(", ");
    let said = if notes.is_empty() { String::new() } else { format!(" [{}]", notes.join("; ")) };
    (true, format!("{} -> {made}{said}", source.display()))
}

fn failed_line(source: &Path, why: &anyhow::Error) -> (bool, String) {
    (false, format!("{}: {why:#}", source.display()))
}

/// The line of one outcome of the picture, audio, video or table work.
fn outcome_line(o: &rf_win::convert::Outcome) -> (bool, String) {
    match &o.result {
        Ok(new) => done_line(&o.source, std::slice::from_ref(new), &[]),
        Err(e) => failed_line(&o.source, e),
    }
}

/// The lines (ok or not) of the whole job: every file is said. A video goes to the video family whatever word asked for it (`mp3`
/// gives its sound, `png` a frame); the rest to the family the word names, with the families that share a word (`md` for text and
/// tables, `png` for pictures and PDF pages, `txt` for text and documents) told apart by the file.
fn convert_all(job: &Job, files: &[PathBuf]) -> Vec<(bool, String)> {
    let never = AtomicBool::new(false);
    let ext = |f: &PathBuf| rf_convert::ext_of(f);
    let mut lines = Vec::new();
    let (videos, files): (Vec<PathBuf>, Vec<PathBuf>) = files.iter().cloned().partition(|f| rf_convert::is_video(&ext(f)));
    match video_target(job.format) {
        Some(target) => {
            for (source, result) in crate::convert_video::convert_all(&videos, target, &job.video, &never, &|_, _| {}) {
                lines.push(outcome_line(&rf_win::convert::Outcome { source, result }));
            }
        }
        None => {
            for f in &videos {
                lines.push(failed_line(f, &anyhow::anyhow!("a video turns into mp4, hevc, av1, m4a, mp3, wav, gif, png or jpg")));
            }
        }
    }
    // a document of the family, each beside itself
    let document = |f: &PathBuf, to: DocFormat, lines: &mut Vec<(bool, String)>| match rf_convert::convert_document_file(f, to) {
        Ok(done) => lines.push(done_line(f, &done.files, &done.notes)),
        Err(e) => lines.push(failed_line(f, &e)),
    };
    let options = PictureOptions {
        quality: job.quality,
        max_side: job.max_side,
        metadata: job.metadata,
        first_frame_only: job.first_frame_only,
        ..PictureOptions::default()
    };
    match job.format {
        Target::Video(_) => {
            for f in &files {
                lines.push(failed_line(f, &anyhow::anyhow!("not a video the converter takes")));
            }
        }
        Target::Picture(format) => {
            // (a PDF is drawn page by page; a file that is neither is said as such, not as a picture that could not be read)
            let pdfs: Vec<PathBuf> = files.iter().filter(|f| ext(f) == "pdf").cloned().collect();
            let pictures: Vec<PathBuf> = files.iter().filter(|f| rf_convert::is_picture(&ext(f))).cloned().collect();
            for f in files.iter().filter(|f| ext(f) != "pdf" && !rf_convert::is_picture(&ext(f))) {
                lines.push(failed_line(f, &anyhow::anyhow!("not a picture the converter takes")));
            }
            for o in rf_win::convert_documents::pdf_pages(&pdfs, format, &options, job.dpi, &never, &|_, _, _| {}) {
                match &o.result {
                    Ok(made) => lines.push(done_line(&o.source, made, &[])),
                    Err(e) => lines.push(failed_line(&o.source, e)),
                }
            }
            lines.extend(rf_win::convert::pictures(&pictures, format, &options, &never, &|_, _, _| {}).iter().map(outcome_line));
        }
        // (audio: one after another, each in a helper process of its own: a file that crashes a decoder says so and the rest go on)
        Target::Audio(format) => {
            let (audio, others): (Vec<PathBuf>, Vec<PathBuf>) = files.iter().cloned().partition(|f| rf_convert::is_audio(&ext(f)));
            for f in &others {
                lines.push(failed_line(f, &anyhow::anyhow!("not an audio file the converter takes")));
            }
            lines.extend(crate::convert_audio::convert_files(&audio, format, &job.audio, &never, &mut |_, _| {}).iter().map(outcome_line));
        }
        // (text files are quick: one after another; a table file asked for `md` or `html` is a table, a DOCX, EPUB or ODT a document)
        Target::Text(format) => {
            for f in &files {
                if let Some(table) = TableFormat::reads(&ext(f)).then(|| TableFormat::of_target_name(format.ext())).flatten() {
                    lines.extend(table_outcomes(f, table, &job.table).iter().map(outcome_line));
                } else if rf_convert::is_document_source(&ext(f)) {
                    let to = match format {
                        TextFormat::Txt => DocFormat::Txt,
                        TextFormat::Md => DocFormat::Md,
                        TextFormat::Html => DocFormat::Html,
                    };
                    document(f, to, &mut lines);
                } else {
                    lines.push(outcome_line(&rf_win::convert::Outcome { source: f.clone(), result: rf_convert::convert_text_file(f, format) }));
                }
            }
        }
        Target::Table(format) => {
            for f in &files {
                lines.extend(table_outcomes(f, format, &job.table).iter().map(outcome_line));
            }
        }
        Target::Document(to) => {
            let pictures: Vec<PathBuf> = if to == DocFormat::Pdf { files.iter().filter(|f| rf_convert::is_picture(&ext(f))).cloned().collect() } else { Vec::new() };
            let picture_set: std::collections::HashSet<&PathBuf> = pictures.iter().collect();
            for f in files.iter().filter(|f| !picture_set.contains(f)) {
                document(f, to, &mut lines);
            }
            // pictures into a PDF: one with a page a picture, or a PDF each
            if !pictures.is_empty() {
                if job.separate {
                    for o in rf_win::convert_documents::pictures_to_pdfs(&pictures, &options, &never, &|_, _, _| {}) {
                        lines.push(outcome_line(&o));
                    }
                } else {
                    match rf_win::convert_documents::pictures_to_pdf(&pictures, &options, &never, &|_, _, _| {}) {
                        Ok(Some(made)) => {
                            // Each file name is converted once for the sort, not once per comparison.
                            let mut sorted: Vec<(String, &PathBuf)> =
                                pictures.iter().map(|p| (p.file_name().unwrap_or_default().to_string_lossy().into_owned(), p)).collect();
                            sorted.sort_by(|a, b| rf_convert::natural_cmp(&a.0, &b.0));
                            for (src, why) in &made.skipped {
                                lines.push((false, format!("{}: {why}", src.display())));
                            }
                            let skipped: std::collections::HashSet<&PathBuf> = made.skipped.iter().map(|(s, _)| s).collect();
                            let used: Vec<String> = sorted.iter().filter(|(_, p)| !skipped.contains(p)).map(|(_, p)| p.display().to_string()).collect();
                            let pages = if made.pages == 1 { "1 page".to_string() } else { format!("{} pages", made.pages) };
                            lines.push((true, format!("{} -> {} ({pages})", used.join(", "), made.path.display())));
                        }
                        Ok(None) => {}
                        Err(e) => lines.push((false, format!("{}: {e:#}", pictures[0].display()))),
                    }
                }
            }
        }
    }
    lines
}

/// What a word of `--to` makes of a video file: its sound for the audio words, a frame for `png`/`jpg`, an animation for `gif`.
fn video_target(target: Target) -> Option<VideoTarget> {
    Some(match target {
        Target::Video(t) => t,
        Target::Audio(AudioFormat::Mp3) => VideoTarget::Mp3,
        Target::Audio(AudioFormat::M4a) => VideoTarget::M4a,
        Target::Audio(AudioFormat::Wav) => VideoTarget::Wav,
        Target::Picture(PictureFormat::Png) => VideoTarget::FramePng,
        Target::Picture(PictureFormat::Jpeg) => VideoTarget::FrameJpeg,
        Target::Picture(PictureFormat::Gif) => VideoTarget::Gif,
        _ => return None,
    })
}

/// One table file converted: a line for each new file (a workbook of sheets can make several), or one line with the reason.
fn table_outcomes(source: &PathBuf, format: TableFormat, options: &TableOptions) -> Vec<rf_win::convert::Outcome> {
    match rf_convert::convert_table_file(source, format, options) {
        Ok(made) => made.into_iter().map(|new| rf_win::convert::Outcome { source: source.clone(), result: Ok(new) }).collect(),
        Err(e) => vec![rf_win::convert::Outcome { source: source.clone(), result: Err(e) }],
    }
}

#[cfg(test)]
mod tests {
    use super::{Job, Target, parse, video_target};
    use rf_convert::{AudioFormat, AudioOptions, DocFormat, Metadata, PictureFormat, TableFormat, TextFormat, VideoOptions, VideoQuality, VideoTarget};
    use std::path::PathBuf;

    fn words(s: &str) -> Vec<String> {
        s.split_whitespace().map(String::from).collect()
    }

    #[test]
    fn the_heif_worker_keeps_the_source_and_picture_options() {
        let source = PathBuf::from(r"C:\pictures\photo fête.HEIF");
        let options = rf_convert::PictureOptions {
            quality: 75,
            max_side: Some(1920),
            background: [45, 28, 12],
            metadata: Metadata::KeepWithoutLocation,
            first_frame_only: true,
        };
        let mut args = [source.clone().into_os_string(), "webp".into(), serde_json::to_string(&options).unwrap().into()];
        assert_eq!(super::heif_job(&args).unwrap(), (source, PictureFormat::Webp, options));
        args[0] = "photo.png".into();
        assert!(super::heif_job(&args).is_err());
    }

    #[test]
    fn a_command_line_is_read_and_a_wrong_one_is_said() {
        assert_eq!(
            parse(&words("a.png b.heic --to JPG --quality 80 --max 1920")),
            Ok(Job { files: vec![PathBuf::from("a.png"), PathBuf::from("b.heic")], format: Target::Picture(PictureFormat::Jpeg), quality: 80, max_side: Some(1920), table: Default::default(), metadata: Metadata::Remove, first_frame_only: false, audio: AudioOptions::default(), video: VideoOptions { quality: VideoQuality::Medium, gif_side: 1920, ..VideoOptions::default() }, separate: false, dpi: 150 })
        );
        assert_eq!(parse(&words("x.png --to .webp")).map(|j| (j.format, j.quality, j.max_side)), Ok((Target::Picture(PictureFormat::Webp), 90, None)));
        assert_eq!(parse(&words("notes.md --to HTML")).map(|j| j.format), Ok(Target::Text(TextFormat::Html)));
        assert_eq!(parse(&words("a.xlsx --to csv --semicolon")).map(|j| (j.format, j.table.semicolon)), Ok((Target::Table(TableFormat::Csv), true)));
        assert_eq!(parse(&words("a.csv --to json --compact")).map(|j| (j.format, j.table.compact_json)), Ok((Target::Table(TableFormat::Json), true)));
        let song = parse(&words("a.flac --to MP3 --bitrate 128 --rate 44100 --channels 1 --no-tags")).unwrap();
        assert_eq!(song.format, Target::Audio(AudioFormat::Mp3));
        assert_eq!(song.audio, AudioOptions { bitrate_kbps: 128, sample_rate: Some(44_100), channels: Some(1), bits: None, keep_tags: false });
        assert_eq!(parse(&words("a.wav --to m4a")).map(|j| (j.format, j.audio)), Ok((Target::Audio(AudioFormat::M4a), AudioOptions::default())));
        assert_eq!(parse(&words("a.mp3 --to flac --bits 24")).map(|j| j.audio.bits), Ok(Some(24)));
        assert!(parse(&words("a.wav --to mp3 --bitrate 3")).is_err());
        assert!(parse(&words("a.wav --to wav --bits 20")).is_err());
        assert!(parse(&words("a.wav --to wav --channels 6")).is_err());
        assert!(parse(&words("x.png")).is_err(), "no format");
        assert!(parse(&words("--to png")).is_err(), "no files");
        assert!(parse(&words("x.png --to odt")).is_err());
        assert_eq!(parse(&words("a.md b.html --to PDF")).map(|j| j.format), Ok(Target::Document(DocFormat::Pdf)));
        assert_eq!(parse(&words("a.md --to docx")).map(|j| j.format), Ok(Target::Document(DocFormat::Docx)));
        assert_eq!(parse(&words("a.png b.png --to pdf --separate --dpi 200")).map(|j| (j.separate, j.dpi)), Ok((true, 200)));
        assert!(parse(&words("a.pdf --to png --dpi 5")).is_err());
        assert!(parse(&words("x.png --to png --quality 0")).is_err());
        assert!(parse(&words("x.png --to png --quality")).is_err(), "a value missing at the end");
        assert!(parse(&words("x.png --to png --fast")).is_err());
        let more = parse(&words("a.gif --to avif --metadata nolocation --first-frame")).unwrap();
        assert_eq!((more.format, more.metadata, more.first_frame_only), (Target::Picture(PictureFormat::Avif), Metadata::KeepWithoutLocation, true));
        assert!(parse(&words("a.jpg --to png --metadata maybe")).is_err());
        let v = parse(&words("clip.mkv --to hevc --res 720p --fps 15 --at 2.5 --quality 30")).unwrap();
        assert_eq!(v.format, Target::Video(VideoTarget::Mp4Hevc));
        assert_eq!(parse(&words("clip.mkv --to av1")).unwrap().format, Target::Video(VideoTarget::Mp4Av1));
        assert_eq!((v.video.short_side, v.video.fps, v.video.at_secs, v.video.quality), (Some(720), 15, 2.5, VideoQuality::Low));
        assert!(parse(&words("a.mp4 --to mp4 --fps 99")).is_err());
        assert!(parse(&words("a.mp4 --to mp4 --at -1")).is_err());
    }

    #[test]
    fn an_audio_or_picture_word_means_the_sound_or_a_frame_for_a_video() {
        let mp3 = parse(&words("clip.mp4 --to MP3")).unwrap().format;
        assert_eq!(mp3, Target::Audio(AudioFormat::Mp3), "the audio family reads the word");
        assert_eq!(video_target(mp3), Some(VideoTarget::Mp3), "and a video file gets its sound");
        assert_eq!(video_target(Target::Picture(PictureFormat::Png)), Some(VideoTarget::FramePng));
        assert_eq!(video_target(Target::Picture(PictureFormat::Gif)), Some(VideoTarget::Gif));
        assert_eq!(video_target(Target::Audio(AudioFormat::Flac)), None, "no FLAC from a video");
        assert_eq!(video_target(Target::Table(TableFormat::Csv)), None);
    }
}
