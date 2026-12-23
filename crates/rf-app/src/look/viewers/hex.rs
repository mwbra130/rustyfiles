//! Binary files no other viewer understands: the file's name and size, then a hex dump of its
//! first 256 KB (offset, 16 bytes, their ASCII), in a virtual list. Programs and certificates
//! keep their info cards; text goes to the text viewer.

use std::path::Path;
use std::sync::Arc;

use gpui::*;
use rf_ui::{h_flex, v_flex};

use crate::look::viewer::{Prepared, Probe, Viewer, looks_like_text};
use crate::t;

const SHOW_MAX: usize = 256 << 10;
const ROW: usize = 16;
/// Files the info card describes better (version resource, certificate fields).
const INFO_CARD: &[&str] = &["exe", "dll", "sys", "ocx", "cpl", "scr", "drv", "efi", "mui", "ax", "cer", "crt", "der", "pem"];

#[derive(Default)]
pub struct HexViewer {
    view: Option<Entity<HexView>>,
}

impl Viewer for HexViewer {
    fn name(&self) -> &'static str {
        "hex"
    }
    fn priority(&self) -> i32 {
        // after every viewer that understands the format, before the plain info card
        -50
    }
    fn can_handle(&self, f: &Probe) -> bool {
        // programs, certificates, app packages and ELF files get the info card (what they are)
        f.is_file()
            && !f.head.is_empty()
            && !looks_like_text(&f.head)
            && !INFO_CARD.contains(&f.ext.as_str())
            && rf_win::apppkg::kind_of(&f.path).is_none()
            && !f.head.starts_with(b"ELF")
    }
    fn prepare(&mut self, f: &Probe, cx: &mut App) -> Prepared {
        let path = f.path.clone();
        self.view = Some(cx.new(|_| HexView::new(&path)));
        Prepared::new((980.0, 680.0), super::file_name(&f.path))
    }
    fn render(&mut self, _window: &mut Window, _cx: &mut App) -> AnyElement {
        self.view.as_ref().map_or_else(|| div().into_any_element(), |v| v.clone().into_any_element())
    }
    fn cleanup(&mut self) {
        self.view = None;
    }
}

pub struct HexView {
    bytes: Arc<Vec<u8>>,
    /// What [`raw_video_stream`] says of the bytes: read once, not on every frame (it walks all 256 KB).
    stream: Option<&'static str>,
    total: u64,
    error: Option<String>,
    scroll: UniformListScrollHandle,
}

fn read_head(path: &Path) -> std::io::Result<(Vec<u8>, u64)> {
    use std::io::Read;
    let f = std::fs::File::open(path)?;
    let total = f.metadata()?.len();
    let mut buf = Vec::with_capacity(SHOW_MAX.min(total as usize));
    f.take(SHOW_MAX as u64).read_to_end(&mut buf)?;
    Ok((buf, total))
}

/// One row: "00000010" offset, the bytes in two groups of eight, their printable ASCII.
pub(crate) fn row_text(bytes: &[u8], row: usize) -> (String, String, String) {
    let start = row * ROW;
    let chunk = &bytes[start.min(bytes.len())..(start + ROW).min(bytes.len())];
    let mut hex = String::with_capacity(ROW * 3 + 1);
    for i in 0..ROW {
        if i == 8 {
            hex.push(' ');
        }
        match chunk.get(i) {
            Some(b) => hex.push_str(&format!("{b:02X} ")),
            None => hex.push_str("   "),
        }
    }
    let ascii: String = chunk.iter().map(|&b| if (0x20..0x7f).contains(&b) { b as char } else { '·' }).collect();
    (format!("{start:08X}"), hex.trim_end().to_string(), ascii)
}

impl HexView {
    fn new(path: &Path) -> Self {
        let (bytes, total, error) = match read_head(path) {
            Ok((b, t)) => (b, t, None),
            Err(e) => (Vec::new(), 0, Some(e.to_string())),
        };
        let stream = raw_video_stream(&bytes);
        Self { bytes: Arc::new(bytes), stream, total, error, scroll: UniformListScrollHandle::new() }
    }
}

/// Whether `bytes` are a raw H.264 or H.265 stream (Annex B: start codes, each followed by a NAL unit), as a camera or an encoder
/// writes one with no container around it. Such a file has no box that says it is a video, so it is shown here as bytes. It must
/// begin with a start code; which of the two it is comes from a parameter set or an access unit delimiter anywhere in `bytes` (issue
/// 1044: a recording that starts in the middle of a group of pictures begins with a slice, its parameter sets came 95 KB later). Pure.
fn raw_video_stream(bytes: &[u8]) -> Option<&'static str> {
    match bytes {
        [0, 0, 0, 1, n, ..] | [0, 0, 1, n, ..] if n & 0x80 == 0 => {}
        _ => return None,
    }
    // each NAL unit's two header bytes (the second may be missing at the end)
    let nals = || {
        bytes.windows(3).enumerate().filter(|(_, w)| *w == [0, 0, 1]).map(|(i, _)| (bytes.get(i + 3).copied(), bytes.get(i + 4).copied()))
    };
    // H.265 first: a video, sequence or picture parameter set (types 32, 33, 34) or an access unit delimiter (35), layer 0 and a
    // temporal id of at least 1 in the second byte (an H.265 picture's header can look like an H.264 picture set, never the reverse
    // with these bits)
    if nals().any(|(n, n2)| matches!((n, n2), (Some(n), Some(n2)) if n & 0x81 == 0 && matches!((n >> 1) & 0x3F, 32..=35) && n2 & 7 != 0)) {
        return Some("H.265");
    }
    // H.264: a sequence or picture parameter set (7, 8) or an access unit delimiter (9)
    if nals().any(|(n, _)| n.is_some_and(|n| n & 0x80 == 0 && matches!(n & 0x1F, 7..=9))) {
        return Some("H.264");
    }
    None
}

impl Render for HexView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = crate::theme::Palette::for_window(window);
        if let Some(e) = &self.error {
            return div().size_full().p_4().text_color(p.danger).child(e.clone()).into_any_element();
        }
        let rows = self.bytes.len().div_ceil(ROW);
        let partial = (self.bytes.len() as u64) < self.total;
        let note = if partial {
            format!("{} · {}", rf_core::format::size(self.total), t!("İlk 256 KB gösteriliyor"))
        } else {
            rf_core::format::size(self.total)
        };
        // (a raw video stream says what it is: issue 1044, a camera's .h265 opened as bytes with no word why)
        let note = match self.stream {
            Some(codec) => format!("{note} · {}", t!("ham {codec} video akışı: kabı yok, bu yüzden oynatılamıyor").replace("{codec}", codec)),
            None => note,
        };
        let mono = || div().font_family("Cascadia Mono").text_size(px(13.));
        let (text_c, dim_c, faint_c) = (p.text, p.text_secondary, p.text_tertiary);
        let head = h_flex()
            .px_4()
            .h(px(30.))
            .flex_shrink_0()
            .gap_6()
            .items_center()
            .border_b_1()
            .border_color(p.divider)
            .child(mono().w(px(76.)).text_color(faint_c).child(t!("Ofset")))
            .child(mono().w(px(420.)).text_color(faint_c).child("00 01 02 03 04 05 06 07  08 09 0A 0B 0C 0D 0E 0F"))
            .child(mono().text_color(faint_c).child("ASCII"));
        let bytes = self.bytes.clone();
        v_flex()
            .size_full()
            .bg(p.content_bg)
            .child(h_flex().px_4().py_2().gap_3().items_center().text_sm().text_color(dim_c).child(note))
            .child(head)
            .child(
                uniform_list("hex-rows", rows, cx.processor(move |_this, range: std::ops::Range<usize>, _window, _cx| {
                    range
                        .map(|r| {
                            let (off, hex, ascii) = row_text(&bytes, r);
                            h_flex()
                                .px_4()
                                .h(px(22.))
                                .gap_6()
                                .items_center()
                                .child(mono().w(px(76.)).text_color(faint_c).child(off))
                                .child(mono().w(px(420.)).text_color(text_c).child(hex))
                                .child(mono().text_color(dim_c).child(ascii))
                                .into_any_element()
                        })
                        .collect()
                }))
                .track_scroll(&self.scroll)
                .flex_1(),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn rows_have_offset_hex_and_ascii() {
        let data: Vec<u8> = (0u8..20).chain(b"Hi!".iter().copied()).collect();
        let (off, hex, ascii) = super::row_text(&data, 0);
        assert_eq!(off, "00000000");
        assert_eq!(hex, "00 01 02 03 04 05 06 07  08 09 0A 0B 0C 0D 0E 0F");
        assert_eq!(ascii.chars().count(), 16);
        let (off, hex, ascii) = super::row_text(&data, 1);
        assert_eq!(off, "00000010");
        assert_eq!(hex, "10 11 12 13 48 69 21");
        assert_eq!(ascii, "····Hi!");
    }
}

#[cfg(test)]
mod raw_stream_tests {
    use super::raw_video_stream;

    /// Issue 1044: the reporter's file began 00 00 00 01 40 01 (an H.265 VPS).
    #[test]
    fn a_raw_video_stream_is_told_by_its_first_bytes() {
        assert_eq!(raw_video_stream(&[0, 0, 0, 1, 0x40, 0x01, 0x0C]), Some("H.265"));
        assert_eq!(raw_video_stream(&[0, 0, 0, 1, 0x67, 0x64, 0x00]), Some("H.264"));
        assert_eq!(raw_video_stream(&[0, 0, 1, 0x09, 0xF0]), Some("H.264"));
        assert_eq!(raw_video_stream(b"PK a zip"), None);
        assert_eq!(raw_video_stream(&[0, 0, 0, 1, 0x80]), None, "a forbidden bit set is no stream");
        assert_eq!(raw_video_stream(&[]), None);
    }

    /// Issue 1044 again: a recording that starts in the middle of a group of pictures begins with a slice; its parameter sets come
    /// later (the reporter's H.264 file at 95 KB). The NAL units after the first are looked at too.
    #[test]
    fn a_stream_that_starts_with_a_slice_is_told_by_its_later_parameter_sets() {
        let mut h264 = vec![0, 0, 0, 1, 0x61, 0xe0, 0x40, 0x00, 0x58];
        h264.extend(std::iter::repeat_n(0x55, 1000));
        h264.extend([0, 0, 0, 1, 0x67, 0x64, 0x00, 0x1f, 0, 0, 1, 0x68, 0xee]);
        assert_eq!(raw_video_stream(&h264), Some("H.264"));
        // H.265 starting with a slice (TRAIL_R, 0x02 0x01), its VPS later; its IDR_N_LP (0x28 0x01) is no H.264 picture set
        let mut h265 = vec![0, 0, 0, 1, 0x02, 0x01, 0xd0];
        h265.extend(std::iter::repeat_n(0x55, 500));
        h265.extend([0, 0, 1, 0x28, 0x01, 0xaf, 0, 0, 0, 1, 0x40, 0x01, 0x0c]);
        assert_eq!(raw_video_stream(&h265), Some("H.265"));
        // slices only, no parameter set in what was read: not said
        let mut slices = vec![0, 0, 0, 1, 0x61, 0xe0];
        slices.extend(std::iter::repeat_n(0x55, 100));
        slices.extend([0, 0, 1, 0x41, 0x9a]);
        assert_eq!(raw_video_stream(&slices), None);
    }
}
