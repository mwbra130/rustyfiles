//! Metin dosyası yükleme: kodlama tanıma (BOM, UTF-16, UTF-8, chardetng ile eski kod sayfaları)
//! ve büyük dosyalar için satır dizini (dosya parça parça okunur, yalnız istenen satırlar çözülür).

use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use encoding_rs::{Encoding, UTF_8, UTF_16BE, UTF_16LE};
use parking_lot::{Mutex, RwLock};

/// Tanıma için okunan bayt sayısı.
const SNIFF: usize = 64 * 1024;
/// Dizinleme parçası.
const CHUNK: usize = 4 << 20;

/// Eski kod sayfası tahmininde kullanılan ülke ipucu (ör. "tr"); uygulama açılışta ayarlar.
static LOCALE_TLD: RwLock<Option<&'static [u8]>> = RwLock::new(Some(b"tr"));

pub fn set_locale_hint(tld: Option<&'static [u8]>) {
    *LOCALE_TLD.write() = tld;
}

fn utf8_valid_prefix(b: &[u8]) -> bool {
    match std::str::from_utf8(b) {
        Ok(_) => true,
        // sonda yarım kalmış bir karakter: parça sınırı, geçerli say
        Err(e) => e.error_len().is_none() && b.len() - e.valid_up_to() < 4,
    }
}

/// Kodlama ve BOM uzunluğu.
pub fn detect(head: &[u8]) -> (&'static Encoding, usize) {
    detect_with_hint(head, *LOCALE_TLD.read())
}

fn detect_with_hint(head: &[u8], hint: Option<&[u8]>) -> (&'static Encoding, usize) {
    if let Some((enc, bom)) = Encoding::for_bom(head) {
        return (enc, bom);
    }
    // BOM'suz UTF-16: ASCII ağırlıklı metinde her iki bayttan biri 0
    if head.len() >= 4 {
        let pairs = head.len() / 2;
        // both zero columns counted in the one pass over the head
        let (mut odd0, mut even0) = (0usize, 0usize);
        for p in head.chunks_exact(2) {
            odd0 += usize::from(p[1] == 0 && p[0] != 0);
            even0 += usize::from(p[0] == 0 && p[1] != 0);
        }
        if odd0 * 10 > pairs * 4 && even0 * 10 < pairs {
            return (UTF_16LE, 0);
        }
        if even0 * 10 > pairs * 4 && odd0 * 10 < pairs {
            return (UTF_16BE, 0);
        }
    }
    if utf8_valid_prefix(head) {
        return (UTF_8, 0);
    }
    (guess(head, hint), 0)
}

/// Whether a whole file is in an old code page although only its last letters are no UTF-8 ("araç", whose "ç" looks like a letter
/// that was cut). One with UTF-8 letters before them is UTF-8, and really cut.
fn old_end(bytes: &[u8]) -> bool {
    std::str::from_utf8(bytes).is_err_and(|e| e.error_len().is_none() && bytes[..e.valid_up_to()].is_ascii())
}

/// The old code page `bytes` are most likely in.
fn guess(bytes: &[u8], hint: Option<&[u8]>) -> &'static Encoding {
    let mut d = chardetng::EncodingDetector::new();
    d.feed(bytes, true);
    d.guess(hint, true)
}

/// Whether the lines of a text end with a CR alone, as on an old Mac and in Excel for Mac's "CSV (Macintosh)": its beginning has CRs
/// and no LF. (One at the very end of the beginning can be half of a CRLF.) Such a text was shown as one long line (#8587).
fn ends_lines_with_cr(enc: &'static Encoding, head: &[u8]) -> bool {
    let before_end = &head[..head.len().saturating_sub(1)];
    enc != UTF_16LE && enc != UTF_16BE && memchr::memchr(b'\r', before_end).is_some() && memchr::memchr(b'\n', head).is_none()
}

/// Baytları tanınan kodlamayla çözer.
pub fn detect_and_decode(bytes: &[u8]) -> (String, &'static str) {
    let head = &bytes[..bytes.len().min(SNIFF)];
    let hint = *LOCALE_TLD.read();
    let (mut enc, bom) = detect_with_hint(head, hint);
    // A beginning in plain English letters is right in every code page, so it says nothing about the letters further on: an old log
    // or subtitle whose first "ş" came late showed a � for each of them.
    if head.len() < bytes.len() && head.is_ascii() && enc == UTF_8 && std::str::from_utf8(bytes).is_err() || head.len() == bytes.len() && old_end(bytes) {
        enc = guess(bytes, hint);
    }
    let (s, _) = enc.decode_without_bom_handling(&bytes[bom..]);
    (if ends_lines_with_cr(enc, head) { s.replace('\r', "\n") } else { s.into_owned() }, enc.name())
}

/// Satır satır okunan metin dosyası. Satır başları arka planda dizinlenir; dizinlenmiş her
/// satır hemen okunabilir.
pub struct TextFile {
    path: PathBuf,
    /// Read at positions (no shared cursor): the indexer's big reads never hold up a line.
    file: File,
    /// Lines read lately (a list asks for the same rows every frame while it scrolls).
    cache: Mutex<std::collections::HashMap<usize, String>>,
    enc: &'static Encoding,
    hint: Option<&'static [u8]>,
    /// The old code page, where the letters that tell it came only after the beginning [`detect`] looks at.
    late: OnceLock<&'static Encoding>,
    /// Everything indexed so far is plain English letters, which are the same in every code page.
    plain: AtomicBool,
    /// [`ends_lines_with_cr`]
    cr: bool,
    start: u64,
    len: u64,
    /// Satır başlarının bayt konumları (ilk öğe veri başlangıcı).
    starts: RwLock<Vec<u64>>,
    scanned: AtomicU64,
    done: AtomicBool,
}

impl TextFile {
    pub fn open(path: &Path) -> std::io::Result<TextFile> {
        Self::open_with_hint(path, *LOCALE_TLD.read())
    }

    fn open_with_hint(path: &Path, hint: Option<&'static [u8]>) -> std::io::Result<TextFile> {
        let mut file = File::open(path)?;
        let len = file.metadata()?.len();
        let mut head = vec![0u8; SNIFF.min(len as usize)];
        file.read_exact(&mut head)?;
        let (mut enc, bom) = detect_with_hint(&head, hint);
        if head.len() as u64 == len && enc == UTF_8 && old_end(&head) {
            enc = guess(&head, hint);
        }
        Ok(TextFile {
            path: path.to_path_buf(),
            file,
            cache: Mutex::new(std::collections::HashMap::new()),
            enc,
            hint,
            late: OnceLock::new(),
            plain: AtomicBool::new(enc == UTF_8 && bom == 0 && head.is_ascii()),
            cr: ends_lines_with_cr(enc, &head),
            start: bom as u64,
            len,
            starts: RwLock::new(vec![bom as u64]),
            scanned: AtomicU64::new(bom as u64),
            done: AtomicBool::new(len <= bom as u64),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn encoding_name(&self) -> &'static str {
        self.encoding().name()
    }

    fn encoding(&self) -> &'static Encoding {
        self.late.get().copied().unwrap_or(self.enc)
    }

    /// Looks at the first letters that are not plain English ones, wherever in the file they come: when they are no UTF-8 the file
    /// is in an old code page (a log in Turkish whose first "ş" stood after many pages showed a � for each of them). The lines
    /// before them read the same in both, so none that was given out already changes.
    fn look_for_old_letters(&self, chunk: &[u8], at_end: bool) {
        if !self.plain.load(Ordering::Acquire) || chunk.is_ascii() {
            return;
        }
        self.plain.store(false, Ordering::Release);
        // A letter cut at a chunk boundary says nothing; at the actual end, earlier bytes were ASCII, as in `old_end`.
        if std::str::from_utf8(chunk).is_err_and(|e| (e.error_len().is_some() || at_end) && chunk[..e.valid_up_to()].is_ascii()) {
            let _ = self.late.set(guess(chunk, self.hint));
        }
    }

    pub fn len(&self) -> u64 {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len <= self.start
    }

    pub fn is_indexed(&self) -> bool {
        self.done.load(Ordering::Acquire)
    }

    fn wide(&self) -> Option<bool> {
        if self.enc == UTF_16LE {
            Some(true)
        } else if self.enc == UTF_16BE {
            Some(false)
        } else {
            None
        }
    }

    /// Bir parça daha dizinler; dosya bittiyse false.
    pub fn index_chunk(&self) -> bool {
        if self.is_indexed() {
            return false;
        }
        let from = self.scanned.load(Ordering::Acquire);
        let mut buf = vec![0u8; CHUNK.min((self.len - from) as usize)];
        if read_at(&self.file, &mut buf, from).is_err() {
            self.done.store(true, Ordering::Release);
            return false;
        }
        // UTF-16'da parça sınırı çift baytta kalsın
        let next = from + buf.len() as u64;
        self.look_for_old_letters(&buf, next >= self.len);
        let mut found = Vec::new();
        match self.wide() {
            None if self.cr => found.extend(memchr::memchr2_iter(b'\r', b'\n', &buf).map(|i| from + i as u64 + 1)),
            None => found.extend(memchr::memchr_iter(b'\n', &buf).map(|i| from + i as u64 + 1)),
            Some(le) => {
                for i in memchr::memchr_iter(b'\n', &buf) {
                    let pos = from + i as u64;
                    let (lo, other) = if le {
                        (pos, i + 1)
                    } else if let Some(prev) = i.checked_sub(1) {
                        (pos - 1, prev)
                    } else {
                        continue;
                    };
                    if (lo - self.start) % 2 == 0 && buf.get(other) == Some(&0) {
                        found.push(lo + 2);
                    }
                }
            }
        }
        self.starts.write().extend(found);
        self.scanned.store(next, Ordering::Release);
        if next >= self.len {
            self.done.store(true, Ordering::Release);
            return false;
        }
        true
    }

    pub fn index_all(&self) {
        while self.index_chunk() {}
    }

    /// Dizinlenmiş satır sayısı (dosyanın sonundaki satır sonundan sonra boş satır sayılmaz).
    pub fn line_count(&self) -> usize {
        let s = self.starts.read();
        let n = s.len();
        if self.is_indexed() && n > 1 && *s.last().unwrap() >= self.len { n - 1 } else { n }
    }

    fn line_bounds(&self, i: usize) -> Option<(u64, u64)> {
        let s = self.starts.read();
        let a = *s.get(i)?;
        let b = match s.get(i + 1) {
            Some(b) => *b,
            None if self.is_indexed() => self.len,
            None => return None,
        };
        Some((a, b))
    }

    /// A whole line for copying. The display's cached prefix can end in the middle of a character.
    /// Decode in chunks so a file with no line breaks cannot make a copy allocate the size of the file.
    pub fn line_for_copy(&self, i: usize, limit: usize) -> std::io::Result<Option<String>> {
        let Some((mut from, to)) = self.line_bounds(i) else { return Ok(None) };
        let mut buf = vec![0u8; (to - from).min(64 << 10) as usize];
        let mut decoder = self.encoding().new_decoder_without_bom_handling();
        let mut line = String::new();
        while from < to {
            let n = (to - from).min(buf.len() as u64) as usize;
            read_at(&self.file, &mut buf[..n], from)?;
            from += n as u64;
            line.reserve(decoder.max_utf8_buffer_length(n).unwrap());
            let (_, read, _) = decoder.decode_to_string(&buf[..n], &mut line, from == to);
            debug_assert_eq!(read, n);
            // A final CRLF is removed here and accounted for by the selection when it joins the lines.
            if line.len() > limit.saturating_add(2) {
                return Err(std::io::ErrorKind::FileTooLarge.into());
            }
        }
        line.truncate(line.trim_end_matches(['\n', '\r']).len());
        if line.len() > limit {
            return Err(std::io::ErrorKind::FileTooLarge.into());
        }
        Ok(Some(line))
    }

    /// `i`. satır (satır sonu olmadan); dizinlenmemişse None.
    pub fn line(&self, i: usize) -> Option<String> {
        if let Some(s) = self.cache.lock().get(&i) {
            return Some(s.clone());
        }
        let (a, b) = self.line_bounds(i)?;
        let mut buf = vec![0u8; (b - a).min(1 << 20) as usize];
        read_at(&self.file, &mut buf, a).ok()?;
        let (s, _) = self.encoding().decode_without_bom_handling(&buf);
        let line = s.trim_end_matches(['\n', '\r']).to_string();
        let mut c = self.cache.lock();
        if c.len() >= 1024 {
            c.clear();
        }
        c.insert(i, line.clone());
        Some(line)
    }
}

/// Fills `buf` from `file` at `pos`, without moving a shared cursor.
fn read_at(file: &File, mut buf: &mut [u8], mut pos: u64) -> std::io::Result<()> {
    while !buf.is_empty() {
        #[cfg(windows)]
        let n = std::os::windows::fs::FileExt::seek_read(file, buf, pos)?;
        #[cfg(unix)]
        let n = std::os::unix::fs::FileExt::read_at(file, buf, pos)?;
        if n == 0 {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        buf = &mut buf[n..];
        pos += n as u64;
    }
    Ok(())
}

/// `text` with no line longer than `max` characters: a longer one is broken into pieces. For views that
/// draw a line as one piece of text: laying it out costs about the square of its length, on the
/// interface thread (issue 5507: one line of 16,000 Chinese characters stopped the window for 6 s).
pub fn break_long_lines(text: String, max: usize) -> String {
    // (a line of at most `max` bytes has at most `max` characters)
    if text.lines().all(|line| line.len() <= max) {
        return text;
    }
    let mut out = String::with_capacity(text.len() + text.len() / max);
    for (i, line) in text.lines().enumerate() {
        if i > 0 {
            out.push('\n');
        }
        // Most lines need no wrapping even when another line in the text does. ASCII
        // lines can also be split by byte offsets without decoding each character.
        if line.len() <= max {
            out.push_str(line);
        } else if line.is_ascii() {
            for start in (0..line.len()).step_by(max) {
                if start > 0 {
                    out.push('\n');
                }
                out.push_str(&line[start..start.saturating_add(max).min(line.len())]);
            }
        } else {
            for (n, c) in line.chars().enumerate() {
                if n > 0 && n % max == 0 {
                    out.push('\n');
                }
                out.push(c);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utf16le_bom(s: &str) -> Vec<u8> {
        let mut v = vec![0xFF, 0xFE];
        for u in s.encode_utf16() {
            v.extend_from_slice(&u.to_le_bytes());
        }
        v
    }

    #[test]
    fn utf8_bom_and_utf16() {
        assert_eq!(detect_and_decode(b"\xEF\xBB\xBFmerhaba").0, "merhaba");
        assert_eq!(detect_and_decode(&utf16le_bom("şöğ")).0, "şöğ");
    }

    #[test]
    fn windows_1254_turkish() {
        let (s, enc) = detect_and_decode(&[0xFE, 0xFD, 0xF0, 0x20, 0x61]);
        assert_eq!(s, "şığ a");
        assert_eq!(enc, "windows-1254");
    }

    #[test]
    fn old_letters_far_into_a_text_are_read_too() {
        let mut bytes = "2026-12-27 12:00 started\r\n".repeat(4000).into_bytes();
        bytes.extend_from_slice(b"\xfe\xfd\xf0 a\r\n");
        let (s, enc) = detect_and_decode(&bytes);
        assert!(s.ends_with("şığ a\r\n"), "{:?}", &s[s.len() - 12..]);
        assert_eq!(enc, "windows-1254");
        // UTF-8 that begins the same way stays UTF-8, also with one letter cut in half at the end
        let mut utf8 = "plain\n".repeat(20_000) + "çay ve şeker";
        utf8.push('ş');
        assert_eq!(detect_and_decode(utf8.as_bytes()), (utf8.clone(), "UTF-8"));
    }

    #[test]
    fn lines_that_end_with_a_cr_alone_are_lines() {
        let path = std::env::temp_dir().join(format!("rf-textload-cr-{}.txt", std::process::id()));
        let lines = |bytes: &[u8]| {
            std::fs::write(&path, bytes).unwrap();
            let f = TextFile::open(&path).unwrap();
            f.index_all();
            (0..f.line_count()).map(|i| f.line(i).unwrap()).collect::<Vec<_>>()
        };
        // Excel for Mac's "CSV (Macintosh)" (#8587), in an old code page too
        assert_eq!(lines(b"Name;City\rAna;Porto\rIvo;Split\r"), ["Name;City", "Ana;Porto", "Ivo;Split"]);
        assert_eq!(lines(b"\xfe\xfd\xf0 a\rb"), ["şığ a", "b"]);
        assert_eq!(lines(&b"0123456789\r".repeat(10_000)).len(), 10_000);
        // the whole text has the same lines
        assert_eq!(detect_and_decode(b"Name;City\rAna;Porto\r").0, "Name;City\nAna;Porto\n");
        // a text with other line breaks keeps its CRs, also one whose first line break stands where the beginning ends
        assert_eq!(lines(b"10%\r20%\r100%\r\ndone\n"), ["10%\r20%\r100%", "done"]);
        assert_eq!(detect_and_decode(b"a\r\nb\r\n").0, "a\r\nb\r\n");
        let long = [vec![b'x'; SNIFF - 1], b"\r\nb\r\n".to_vec()].concat();
        assert_eq!(lines(&long).len(), 2);
        assert!(detect_and_decode(&long).0.ends_with("x\r\nb\r\n"));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_file_read_line_by_line_shows_old_letters_that_come_late() {
        let path = std::env::temp_dir().join(format!("rf-textload-late-{}.txt", std::process::id()));
        let read = |bytes: &[u8]| {
            std::fs::write(&path, bytes).unwrap();
            let f = TextFile::open(&path).unwrap();
            f.index_all();
            let last = f.line_count() - 1;
            let copied = f.line_for_copy(last, 1000).unwrap().unwrap();
            let line = f.line(last).unwrap();
            assert_eq!(line, copied);
            (f.line(0).unwrap(), line, f.encoding_name())
        };
        let mut log = "2026-12-27 12:00 started\r\n".repeat(4000).into_bytes();
        let mut utf8 = log.clone();
        log.extend_from_slice(b"\xfe\xfd\xf0 a\r\n");
        assert_eq!(read(&log), ("2026-12-27 12:00 started".into(), "şığ a".into(), "windows-1254"));
        utf8.extend_from_slice("şığ a\r\n".as_bytes());
        assert_eq!(read(&utf8), ("2026-12-27 12:00 started".into(), "şığ a".into(), "UTF-8"));
        // one broken byte after good UTF-8 letters is damage, not a code page
        utf8.extend_from_slice(b"\xfe b\r\n");
        assert_eq!(read(&utf8).2, "UTF-8");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn an_old_letter_at_the_very_end_is_read_too() {
        // "ç" and "é" there look like the first byte of a UTF-8 letter that was cut
        let path = std::env::temp_dir().join(format!("rf-textload-end-{}.txt", std::process::id()));
        for (bytes, text) in [(&b"kitap ve ara\xe7"[..], "kitap ve araç"), (b"un caf\xe9", "un café")] {
            assert_eq!(detect_and_decode(bytes).0, text);
            std::fs::write(&path, bytes).unwrap();
            let f = TextFile::open(&path).unwrap();
            f.index_all();
            assert_eq!(f.line(0).as_deref(), Some(text));
        }
        let _ = std::fs::remove_file(&path);
        // a UTF-8 text that was cut inside its last letter stays UTF-8
        assert_eq!(detect_and_decode(&"çay ve ş".as_bytes()[..9]).1, "UTF-8");
    }

    #[test]
    fn a_first_old_letter_at_the_end_of_a_long_file_is_read() {
        let path = std::env::temp_dir().join(format!("rf-textload-late-end-{}.txt", std::process::id()));
        let read = |bytes: &[u8]| {
            std::fs::write(&path, bytes).unwrap();
            let f = TextFile::open_with_hint(&path, Some(b"tr")).unwrap();
            f.index_all();
            let last = f.line_count() - 1;
            let line = f.line(last).unwrap();
            assert_eq!(line, f.line_for_copy(last, 1000).unwrap().unwrap());
            (line, f.encoding_name())
        };
        for count in [4000, 200_000] {
            let prefix = b"2026-12-27 12:00 started\r\n".repeat(count);
            for (end, expected) in [(&b"kitap ve ara\xe7"[..], "kitap ve araç"), (b"un caf\xe9", "un café")] {
                let mut bytes = prefix.clone();
                bytes.extend_from_slice(end);
                let (line, encoding) = read(&bytes);
                let (whole, whole_encoding) = detect_and_decode(&bytes);
                assert_eq!(line, expected);
                assert_eq!(whole.lines().last(), Some(expected));
                assert_eq!(encoding, whole_encoding);
                assert_ne!(encoding, "UTF-8");
            }
            let mut utf8 = prefix.clone();
            utf8.extend_from_slice("kitap ve araç".as_bytes());
            assert_eq!(read(&utf8), ("kitap ve araç".into(), "UTF-8"));
            utf8.push(0xe7);
            assert_eq!(read(&utf8), ("kitap ve araç�".into(), "UTF-8"));
        }
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_utf8_letter_split_at_an_indexing_chunk_stays_utf8() {
        let path = std::env::temp_dir().join(format!("rf-textload-chunk-end-{}.txt", std::process::id()));
        let row = b"2026-12-27 12:00 started\r\n";
        let mut bytes = row.repeat((CHUNK - 1) / row.len());
        let remaining = CHUNK - 1 - bytes.len();
        bytes.extend(std::iter::repeat_n(b'x', remaining));
        bytes.extend_from_slice("ç\n".as_bytes());
        std::fs::write(&path, bytes).unwrap();
        let f = TextFile::open(&path).unwrap();
        f.index_all();
        assert_eq!(f.encoding_name(), "UTF-8");
        assert_eq!(f.line(f.line_count() - 1).unwrap(), "x".repeat(remaining) + "ç");
        drop(f);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn plain_utf8() {
        assert_eq!(detect_and_decode("çay ve şeker".as_bytes()), ("çay ve şeker".to_string(), "UTF-8"));
    }

    #[test]
    fn line_index_reads_lines_by_number() {
        let path = std::env::temp_dir().join(format!("rf-textload-{}.txt", std::process::id()));
        let mut body = String::new();
        for i in 0..10_000 {
            body.push_str(&format!("satır {i}\r\n"));
        }
        std::fs::write(&path, body.as_bytes()).unwrap();
        let f = TextFile::open(&path).unwrap();
        f.index_all();
        assert_eq!(f.line_count(), 10_000);
        assert_eq!(f.line(0).unwrap(), "satır 0");
        assert_eq!(f.line(9_999).unwrap(), "satır 9999");
        assert_eq!(f.encoding_name(), "UTF-8");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn line_index_reads_gbk_with_chinese_hint() {
        let path = std::env::temp_dir().join(format!("rf-textload-gbk-{}.txt", std::process::id()));
        let raw = b"\xA1\xA1\xA1\xA1\xD6\xD0\xCE\xC4\r\n\xB2\xE2\xCA\xD4";
        std::fs::write(&path, raw).unwrap();
        let file = TextFile::open_with_hint(&path, Some(b"cn")).unwrap();
        file.index_all();
        assert_eq!(file.encoding_name(), "GBK");
        assert_eq!(file.line_count(), 2);
        assert_eq!(file.line(0).as_deref(), Some("\u{3000}\u{3000}\u{4e2d}\u{6587}"));
        assert_eq!(file.line(1).as_deref(), Some("\u{6d4b}\u{8bd5}"));
        drop(file);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn line_index_utf16() {
        let path = std::env::temp_dir().join(format!("rf-textload16-{}.txt", std::process::id()));
        std::fs::write(&path, utf16le_bom("bir\niki\nüç")).unwrap();
        let f = TextFile::open(&path).unwrap();
        f.index_all();
        assert_eq!(f.line_count(), 3);
        assert_eq!(f.line(2).unwrap(), "üç");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn line_index_utf16be_starting_with_lf_byte_does_not_panic() {
        let path = std::env::temp_dir().join(format!("rf-textload16be-{}.txt", std::process::id()));
        let mut bytes = vec![b'\n', 0x00];
        for b in b"abcdefghijkl" {
            bytes.extend_from_slice(&[0x00, *b]);
        }
        std::fs::write(&path, &bytes).unwrap();
        let f = TextFile::open(&path).unwrap();
        assert_eq!(f.encoding_name(), "UTF-16BE");
        f.index_all();
        assert_eq!(f.line_count(), 1);
        drop(f);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn wrapping_ascii_and_short_lines_preserves_the_character_reference() {
        for text in ["short\n0123456789\r\n終わり\n", "\nabcdef\n\n", "a\r\nbbbbbbbbbbb\r\n", "é🙂é🙂\nshort\nabcdefghijklmnop", ""] {
            for max in 1..=12 {
                let expected = if text.lines().all(|line| line.len() <= max) {
                    text.to_string()
                } else {
                    let mut out = String::new();
                    for (i, line) in text.lines().enumerate() {
                        if i > 0 { out.push('\n'); }
                        for (n, c) in line.chars().enumerate() {
                            if n > 0 && n % max == 0 { out.push('\n'); }
                            out.push(c);
                        }
                    }
                    out
                };
                assert_eq!(break_long_lines(text.to_string(), max), expected, "{text:?} max {max}");
            }
        }
    }

    #[test]
    fn long_lines_are_broken_between_characters() {
        assert_eq!(break_long_lines("abcdefg\nhi".into(), 3), "abc\ndef\ng\nhi");
        assert_eq!(break_long_lines("abc\n\nde".into(), 3), "abc\n\nde");
        assert_eq!(break_long_lines("这是一个很长".into(), 3), "这是一\n个很长");
    }
}
