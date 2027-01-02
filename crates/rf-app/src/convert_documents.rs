//! The converter's document family in the app: Markdown / HTML / TXT into PDF and DOCX, DOCX / EPUB / ODT into text, Markdown and
//! HTML, pictures into a PDF, the pages of a PDF into pictures. The work is `rf_convert` (pure) and `rf_win::convert_documents`
//! (decoding, Windows' PDF engine); this file is the Status Center jobs, the options dialogs and the menu's questions of which
//! selection gets which targets. Every job runs on a worker thread, shows its progress by files, can be cancelled, and says what a
//! conversion could not keep beside its title when it ends.

use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use gpui::{App, SharedString, Window};
use rf_convert::{DocFormat, PictureFormat, PictureOptions};

use crate::t;

/// The document targets a selection of files gets (`rf_convert::document_targets`): told by the names alone, like the picture ones.
pub fn doc_targets(exts: &[String]) -> Vec<DocFormat> {
    rf_convert::document_targets(exts.iter().map(String::as_str))
}

/// Whether every item of the selection is a PDF (they turn into pictures, one a page),
/// told by the selection's distinct extensions.
pub fn all_pdf(exts: &[String]) -> bool {
    exts.len() == 1 && exts[0] == "pdf"
}

/// The picture formats the pages of a PDF can be written as.
pub const PAGE_FORMATS: [PictureFormat; 2] = [PictureFormat::Png, PictureFormat::Jpeg];

/// The dots an inch the options dialog offers for PDF pages (150 is the usual).
const DPIS: [u32; 6] = [72, 96, 150, 200, 300, 600];
const QUALITIES: [u8; 6] = [60, 75, 85, 90, 95, 100];

/// The name of a job's files as the card shows it: the first and how many more.
fn named(paths: &[PathBuf]) -> String {
    let Some(first) = paths.first() else { return crate::i18n::items(0) };
    let name = rf_core::history::display_name(first);
    let name: String = if name.chars().count() > 44 { name.chars().take(43).chain(std::iter::once('…')).collect() } else { name };
    match paths.len() - 1 {
        0 => name,
        more => t!("{name} ve {n} öğe daha").replace("{name}", &name).replace("{n}", &more.to_string()),
    }
}

/// What a job's worker found and the card says at its end.
struct Report {
    /// (the file, why it failed)
    failed: Vec<(String, String)>,
    /// What the conversions could not keep, said once each.
    notes: Vec<String>,
    /// Whether every file was begun (false: cancelled).
    complete: bool,
}

impl Report {
    fn new() -> Self {
        Report { failed: Vec::new(), notes: Vec::new(), complete: true }
    }

    fn note(&mut self, file: &str, many: bool, notes: &[String]) {
        for n in notes {
            let line = if many { format!("{file}: {n}") } else { n.clone() };
            if !self.notes.contains(&line) {
                self.notes.push(line);
            }
        }
    }
}

/// Runs `work` as a Status Center job titled `title`. The new files are in `dirs`: the panes showing them read them again at the end.
/// A failed file is said as for the pictures; what could not be kept is added to the card's title.
fn job(cx: &mut App, title: String, dirs: Vec<PathBuf>, work: impl FnOnce(&Arc<rf_win::fileops::Tracker>) -> anyhow::Result<Report> + Send + 'static) {
    let touched = Arc::new(Mutex::new(rf_core::touched::Touched::default()));
    let for_worker = touched.clone();
    let for_done = touched;
    crate::status_center::start_with(
        cx,
        title.clone(),
        move |t| {
            *for_worker.lock().unwrap() = crate::status_center::within(&dirs);
            let report = work(&t)?;
            if !report.notes.is_empty() {
                if let Some(retitle) = &t.retitle {
                    retitle(format!("{title} ({})", report.notes.join("; ")));
                }
            }
            match report.failed.first() {
                Some((name, why)) => anyhow::bail!(
                    "{}",
                    t!("{n} dosya dönüştürülemedi. İlki: {name}: {why}").replace("{n}", &report.failed.len().to_string()).replace("{name}", name).replace("{why}", why)
                ),
                None => Ok(report.complete),
            }
        },
        Some(Box::new(move |_, cx: &mut App| {
            let touched = std::mem::take(&mut *for_done.lock().unwrap());
            crate::workspace::reread_touched(&touched, cx);
        })),
    );
}

fn dirs_of(sources: &[PathBuf]) -> Vec<PathBuf> {
    sources.iter().filter_map(|p| p.parent().map(|d| d.to_path_buf())).collect()
}

/// Document files into `format` (PDF, DOCX, or text from a DOCX / EPUB / ODT), each beside itself, one after another.
pub fn convert_documents(cx: &mut App, sources: Vec<PathBuf>, format: DocFormat) {
    let title = format!("{} {} → {}", t!("Dönüştürülüyor:"), named(&sources), format.label());
    let dirs = dirs_of(&sources);
    let docx_template = {
        let path = cx.global::<crate::settings::Settings>().docx_template.trim().to_string();
        (!path.is_empty()).then(|| PathBuf::from(path))
    };
    job(cx, title, dirs, move |t| {
        let mut report = Report::new();
        let n = sources.len() as u32;
        for (i, source) in sources.iter().enumerate() {
            if t.cancel.load(Ordering::Relaxed) {
                report.complete = false;
                break;
            }
            let name = rf_core::history::display_name(source);
            (t.on_progress)(n, i as u32, Some(name.clone()));
            // (the readers are our own safe Rust; a panic in one still ends only this file where panics unwind)
            let result = std::panic::catch_unwind(|| rf_convert::convert_document_file_with_template(source, format, docx_template.as_deref()))
                .unwrap_or_else(|_| Err(anyhow::anyhow!("the file could not be read")));
            match result {
                Ok(done) => report.note(&name, sources.len() > 1, &done.notes),
                Err(e) => {
                    log::warn!("convert to {}: {}: {e:#}", format.label(), source.display());
                    report.failed.push((name, format!("{e:#}")));
                }
            }
        }
        Ok(report)
    });
}

/// Pictures into a PDF: one file with a page a picture (`one_file`), or a PDF a picture.
pub fn convert_pictures_to_pdf(cx: &mut App, sources: Vec<PathBuf>, options: PictureOptions, one_file: bool) {
    let title = format!("{} {} → PDF", t!("Dönüştürülüyor:"), named(&sources));
    let dirs = dirs_of(&sources);
    job(cx, title, dirs, move |t| {
        let mut report = Report::new();
        let progress = |done: u32, total: u32, name: &str| (t.on_progress)(total, done, Some(name.to_string()));
        if one_file {
            match rf_win::convert_documents::pictures_to_pdf(&sources, &options, &t.cancel, &progress) {
                Ok(Some(made)) => {
                    for (path, why) in &made.skipped {
                        log::warn!("convert to PDF: {}: {why}", path.display());
                    }
                    if let Some((path, why)) = made.skipped.first() {
                        report.notes.push(
                            t!("{n} resim okunamadı ve PDF'e girmedi. İlki: {name}: {why}").replace("{n}", &made.skipped.len().to_string()).replace("{name}", &rf_core::history::display_name(path)).replace("{why}", why),
                        );
                    }
                }
                Ok(None) => report.complete = false,
                Err(e) => report.failed.push((named(&sources), format!("{e:#}"))),
            }
        } else {
            let outcomes = rf_win::convert_documents::pictures_to_pdfs(&sources, &options, &t.cancel, &progress);
            report.complete = outcomes.len() == sources.len();
            for o in outcomes {
                if let Err(e) = o.result {
                    log::warn!("convert to PDF: {}: {e:#}", o.source.display());
                    report.failed.push((rf_core::history::display_name(&o.source), format!("{e:#}")));
                }
            }
        }
        Ok(report)
    });
}

/// The pages of PDFs as pictures, one file a page, next to each PDF.
pub fn convert_pdf_pages(cx: &mut App, sources: Vec<PathBuf>, format: PictureFormat, options: PictureOptions, dpi: u32) {
    let title = format!("{} {} → {}", t!("Dönüştürülüyor:"), named(&sources), format.label());
    let dirs = dirs_of(&sources);
    job(cx, title, dirs, move |t| {
        let mut report = Report::new();
        let progress = |done: u32, total: u32, name: &str| (t.on_progress)(total, done, Some(name.to_string()));
        let outcomes = rf_win::convert_documents::pdf_pages(&sources, format, &options, dpi, &t.cancel, &progress);
        report.complete = outcomes.len() == sources.len() && !t.cancel.load(Ordering::Relaxed);
        for o in outcomes {
            if let Err(e) = o.result {
                log::warn!("convert PDF to {}: {}: {e:#}", format.label(), o.source.display());
                report.failed.push((rf_core::history::display_name(&o.source), format!("{e:#}")));
            }
        }
        Ok(report)
    });
}

/// Shift+click on a PDF's page format: the resolution (and the quality of JPEG pages) before it starts.
pub fn pdf_pages_options_dialog(items: Vec<PathBuf>, format: PictureFormat, window: &mut Window, cx: &mut App) {
    use crate::prompt::{Button, Choice, Kind};
    let dpi = std::rc::Rc::new(std::cell::Cell::new(2usize));
    let quality = std::rc::Rc::new(std::cell::Cell::new(3usize));
    let key = format!("pdfpages:{}", format.label());
    let (check, keep, reset) = crate::convert_defaults::prepare(cx, &key, &[&dpi, &quality]);
    let mut choices = vec![Choice { label: t!("Çözünürlük").into(), options: DPIS.iter().map(|d| SharedString::from(format!("{d} dpi"))).collect(), selected: dpi.clone() }];
    if format.lossy() {
        choices.push(Choice { label: t!("Kalite").into(), options: QUALITIES.iter().map(|q| SharedString::from(q.to_string())).collect(), selected: quality.clone() });
    }
    let title = t!("{format} biçimine dönüştür").replace("{format}", format.label());
    let message = format!("{}: {}", t!("Seçili"), crate::i18n::items(items.len()));
    let go = Button::new(t!("Dönüştür"), Kind::Primary, move |_, _, cx| {
        if keep.get() {
            crate::convert_defaults::save(cx, &key, &[&dpi, &quality]);
        }
        let (options, dpi) = pdf_pages_rows(dpi.get(), quality.get());
        convert_pdf_pages(cx, items.clone(), format, options, dpi);
        Ok(())
    });
    let cancel = Button::new(t!("İptal"), Kind::Normal, |_, _, _| Ok(()));
    crate::prompt::show_with_checks(title, Some(message), choices, vec![check], vec![go, cancel], reset, window, cx);
}

/// The PDF pages dialog's rows as options and a resolution.
fn pdf_pages_rows(dpi: usize, quality: usize) -> (PictureOptions, u32) {
    (PictureOptions { quality: QUALITIES.get(quality).copied().unwrap_or(90), ..Default::default() }, DPIS.get(dpi).copied().unwrap_or(150))
}

/// What a plain click on a PDF's page format uses: the kept rows of its dialog, else 150 dpi and the usual quality.
pub fn pdf_pages_defaults(cx: &App, format: PictureFormat) -> (PictureOptions, u32) {
    crate::convert_defaults::rows(cx, &format!("pdfpages:{}", format.label()), 2).map_or((PictureOptions::default(), 150), |v| pdf_pages_rows(v[0], v[1]))
}

/// What a plain click on the pictures' PDF row uses: the kept quality of its dialog, else the usual.
pub fn pictures_pdf_defaults(cx: &App) -> PictureOptions {
    crate::convert_defaults::rows(cx, "picturespdf", 1)
        .map_or_else(PictureOptions::default, |v| PictureOptions { quality: QUALITIES.get(v[0]).copied().unwrap_or(90), ..Default::default() })
}

/// Shift+click on a picture selection's PDF row: the quality the photographs are kept at.
pub fn pictures_pdf_options_dialog(items: Vec<PathBuf>, one_file: bool, window: &mut Window, cx: &mut App) {
    use crate::prompt::{Button, Choice, Kind};
    let quality = std::rc::Rc::new(std::cell::Cell::new(3usize));
    let (check, keep, reset) = crate::convert_defaults::prepare(cx, "picturespdf", &[&quality]);
    let choices = vec![Choice { label: t!("Kalite").into(), options: QUALITIES.iter().map(|q| SharedString::from(q.to_string())).collect(), selected: quality.clone() }];
    let title = t!("{format} biçimine dönüştür").replace("{format}", "PDF");
    let message = format!("{}: {}", t!("Seçili"), crate::i18n::items(items.len()));
    let go = Button::new(t!("Dönüştür"), Kind::Primary, move |_, _, cx| {
        if keep.get() {
            crate::convert_defaults::save(cx, "picturespdf", &[&quality]);
        }
        let options = PictureOptions { quality: QUALITIES.get(quality.get()).copied().unwrap_or(90), ..Default::default() };
        convert_pictures_to_pdf(cx, items.clone(), options, one_file);
        Ok(())
    });
    let cancel = Button::new(t!("İptal"), Kind::Normal, |_, _, _| Ok(()));
    crate::prompt::show_with_checks(title, Some(message), choices, vec![check], vec![go, cancel], reset, window, cx);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    #[test]
    fn the_menu_gets_the_targets_that_make_sense() {
        assert_eq!(doc_targets(&rf_convert::distinct_exts(&[p("a.md"), p("b.txt")])), [DocFormat::Pdf, DocFormat::Docx]);
        assert_eq!(doc_targets(&rf_convert::distinct_exts(&[p("a.DOCX")])), [DocFormat::Pdf, DocFormat::Txt, DocFormat::Md, DocFormat::Html]);
        assert_eq!(doc_targets(&rf_convert::distinct_exts(&[p("a.epub"), p("b.odt")])), [DocFormat::Pdf, DocFormat::Txt, DocFormat::Md, DocFormat::Html]);
        assert_eq!(doc_targets(&rf_convert::distinct_exts(&[p("a.md"), p("b.docx")])), [DocFormat::Pdf], "the one thing both can become");
        assert!(doc_targets(&rf_convert::distinct_exts(&[p("a.png")])).is_empty());
        assert!(doc_targets(&[]).is_empty());
        assert!(all_pdf(&rf_convert::distinct_exts(&[p("a.pdf"), p("B.PDF")])));
        assert!(!all_pdf(&rf_convert::distinct_exts(&[p("a.pdf"), p("b.txt")])));
        assert!(!all_pdf(&[]));
    }

    #[test]
    fn what_could_not_be_kept_is_said_once_with_the_file_when_there_are_many() {
        let mut r = Report::new();
        r.note("a.docx", true, &["headers are not carried".to_string()]);
        r.note("b.docx", true, &["headers are not carried".to_string()]);
        r.note("a.docx", true, &["headers are not carried".to_string()]);
        assert_eq!(r.notes, ["a.docx: headers are not carried", "b.docx: headers are not carried"]);
        let mut one = Report::new();
        one.note("a.docx", false, &["x".to_string()]);
        assert_eq!(one.notes, ["x"]);
    }
}
