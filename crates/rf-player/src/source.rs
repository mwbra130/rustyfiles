//! Dosyayı FilmCraft ile açma, kare ve ses okuma.

use std::path::Path;
use std::sync::{Arc, Mutex};

use anyhow::{Context, anyhow};
use filmcraft_media::reader::{FileReader, open_reader_within};
use filmcraft_media::{FrameRequest, MediaInfo, SharedSource};
use filmcraft_time::Tick;

/// Kare pikselleri (FilmCraft'ın biçimi: 8/16 bit YUV düzlemleri ya da RGBA).
pub type Planes = filmcraft_frame::PixelData;

/// Akışla okunmayan biçimler en çok bu kadar bayta kadar belleğe alınır.
pub(crate) const WHOLE_FILE_MAX: u64 = 64 << 20;

#[derive(Clone, Debug)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub planes: Planes,
    pub color: filmcraft_color::ColorInfo,
    /// Saniye.
    pub pts: f64,
}

impl Frame {
    /// Tek renkli 8 bit 4:2:0 kare (BT.709, sınırlı aralık); testler ve yer tutucular için.
    pub fn yuv420_solid(width: u32, height: u32, y: u8, u: u8, v: u8) -> Frame {
        let (cw, ch) = (width.div_ceil(2) as usize, height.div_ceil(2) as usize);
        let planes = [Arc::new(vec![y; (width * height) as usize]), Arc::new(vec![u; cw * ch]), Arc::new(vec![v; cw * ch])];
        Frame {
            width,
            height,
            planes: Planes::Yuv8 { planes, chroma: filmcraft_frame::Chroma::C420, alpha: None },
            color: filmcraft_color::ColorInfo::REC709,
            pts: 0.0,
        }
    }
}

impl Frame {
    /// Tek renkli 16 bit kaplı (`bits` anlamlı) 4:2:0 kare (BT.709, sınırlı aralık); testler için.
    pub fn yuv420_solid_16(width: u32, height: u32, bits: u32, y: u16, u: u16, v: u16) -> Frame {
        let (cw, ch) = (width.div_ceil(2) as usize, height.div_ceil(2) as usize);
        let planes = [Arc::new(vec![y; (width * height) as usize]), Arc::new(vec![u; cw * ch]), Arc::new(vec![v; cw * ch])];
        Frame {
            width,
            height,
            planes: Planes::Yuv16 { planes, chroma: filmcraft_frame::Chroma::C420, bits, alpha: None },
            color: filmcraft_color::ColorInfo::REC709,
            pts: 0.0,
        }
    }
}

/// Açılmış bir video ya da ses dosyası.
#[derive(Clone)]
pub struct Media {
    src: SharedSource,
}

/// Dosyayı açar: yalnız dizini okunur, kareler gerektikçe gelir.
pub fn open(path: &Path) -> anyhow::Result<Media> {
    open_abortable(path, Arc::new(std::sync::atomic::AtomicBool::new(false)))
}

/// [`open`], with a switch that stops every read of the file once it is set: the opening (a big Matroska file's index can mean
/// reading much of the file) and everything after it fail at their next read instead of going on.
///
/// WHY (issue 2301: a 75 GB MKV on a NAS was still read at 100 MB/s for minutes after its preview was closed, until the
/// process was ended by hand; nothing could stop the opening once it had started).
pub fn open_abortable(path: &Path, abort: Arc<std::sync::atomic::AtomicBool>) -> anyhow::Result<Media> {
    crate::png::register();
    let inner = FileReader::open(path).with_context(|| path.display().to_string())?;
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let reader = Abortable { inner, abort, near: Mutex::new(Near::default()) };
    let src = open_reader_within(&name, Arc::new(reader), &filmcraft_codecs::reader_openers(), &filmcraft_codecs::openers(), WHOLE_FILE_MAX)
        .map_err(|e| anyhow!("{name}: {e}"))?;
    Ok(Media { src })
}

/// A file's reader that fails every read once `abort` is set (see [`open_abortable`]).
struct Abortable<R = FileReader> {
    inner: R,
    abort: Arc<std::sync::atomic::AtomicBool>,
    near: Mutex<Near>,
}

/// The stretch of the file around the last small read.
#[derive(Default)]
struct Near {
    at: u64,
    bytes: Vec<u8>,
    /// Where the last small read ended.
    last: u64,
}

/// A read up to this long is answered from [`Near`]; a longer one (a picture, a block of sound) goes to the file as it is.
const SMALL_READ: usize = 4 * 1024;
/// How much a small read takes from the file when it goes on where the last one ended.
const NEAR: u64 = 32 * 1024;
/// A jump forward this short still goes on. A longer one (over a film's big pictures) reads what was asked for alone: what lies
/// between would cost a network drive more than the calls it saves.
const GAP: u64 = 16 * 1024;

impl<R: filmcraft_media::ByteReader> filmcraft_media::ByteReader for Abortable<R> {
    fn len(&self) -> u64 {
        filmcraft_media::ByteReader::len(&self.inner)
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<()> {
        if self.abort.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(std::io::Error::new(std::io::ErrorKind::Interrupted, "the file is no longer wanted"));
        }
        // WHY (issue 7608): opening a Matroska file with Opus sound reads the first byte of every sound packet, one call to
        // Windows for each: 1.2 million of them for a seven hour video, 1.9 s with the whole file in memory already, and a way
        // to the server and back each on a network drive.
        let end = offset.saturating_add(buf.len() as u64);
        let len = filmcraft_media::ByteReader::len(&self.inner);
        if buf.is_empty() || buf.len() > SMALL_READ || end > len {
            return self.inner.read_at(offset, buf);
        }
        let mut near = self.near.lock().unwrap_or_else(|e| e.into_inner());
        let goes_on = (near.last.saturating_sub(SMALL_READ as u64)..=near.last + GAP).contains(&offset);
        near.last = end;
        if offset < near.at || end > near.at + near.bytes.len() as u64 {
            if !goes_on {
                return self.inner.read_at(offset, buf);
            }
            let want = NEAR.min(len - offset) as usize;
            let mut bytes = std::mem::take(&mut near.bytes);
            bytes.resize(want, 0);
            // (left empty when the read fails: nothing wrong is kept)
            self.inner.read_at(offset, &mut bytes)?;
            *near = Near { at: offset, bytes, last: end };
        }
        let from = (offset - near.at) as usize;
        buf.copy_from_slice(&near.bytes[from..from + buf.len()]);
        Ok(())
    }
}

/// Uzantısına göre bu oynatıcının deneyeceği bir dosya mı.
pub fn can_open(path: &Path) -> bool {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    filmcraft_media::VIDEO_EXTENSIONS.iter().chain(filmcraft_media::AUDIO_EXTENSIONS.iter()).any(|x| ext.eq_ignore_ascii_case(x))
}

impl Media {
    pub(crate) fn from_source(src: SharedSource) -> Media {
        Media { src }
    }

    pub fn info(&self) -> &MediaInfo {
        self.src.info()
    }

    /// Süre (saniye).
    pub fn duration(&self) -> f64 {
        self.info().duration.seconds()
    }

    /// `t` saniyesinde gösterilen kare.
    pub fn frame_at(&self, t: f64) -> anyhow::Result<Frame> {
        let f = self.src.video_frame(FrameRequest::full(Tick::from_seconds_f64(t))).map_err(|e| anyhow!("{e}"))?;
        // FilmCraft'ın kare zamanı yalnız bilgi amaçlı (çoğu kaynakta 0): `t`'yi kapsayan karenin başı hesaplanır.
        let pts = match self.info().video.as_ref().map(|v| v.frame_rate.as_f64()).filter(|r| *r > 0.0) {
            Some(fps) => (t * fps + 1e-6).floor() / fps,
            None => f.pts.seconds(),
        };
        Ok(Frame { width: f.width, height: f.height, planes: f.data.clone(), color: f.color, pts })
    }

    /// `start_sample`'dan başlayan `frames` ses karesi, `rate` örnekleme hızında, kanallar araya karışık.
    pub fn audio(&self, start_sample: i64, frames: usize, rate: u32) -> anyhow::Result<Vec<f32>> {
        if !self.info().has_audio() {
            return Err(anyhow!("no audio stream"));
        }
        let buf = self.src.audio(start_sample, frames, rate).map_err(|e| anyhow!("{e}"))?;
        let ch = buf.channel_count();
        let n = buf.frames();
        let mut out = Vec::with_capacity(n * ch);
        for i in 0..n {
            for c in &buf.channels {
                out.push(c[i]);
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod abort_tests {
    use super::*;
    use filmcraft_media::ByteReader;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[test]
    fn a_file_let_go_is_no_longer_read() {
        // (issue 2301) any file will do: the reader is what is tested
        let path = std::env::current_exe().unwrap();
        let abort = Arc::new(AtomicBool::new(false));
        let r = Abortable { inner: FileReader::open(&path).unwrap(), abort: abort.clone(), near: Mutex::default() };
        let mut buf = [0u8; 16];
        assert!(r.read_at(0, &mut buf).is_ok(), "read while wanted");
        abort.store(true, Ordering::Relaxed);
        let e = r.read_at(16, &mut buf).unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::Interrupted);
        assert_eq!(r.len(), std::fs::metadata(&path).unwrap().len(), "its length is still known");
    }

    /// Bytes in memory that count how often they are read.
    struct Counted(Vec<u8>, std::sync::atomic::AtomicUsize);

    impl ByteReader for Counted {
        fn len(&self) -> u64 {
            self.0.len() as u64
        }
        fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<()> {
            self.1.fetch_add(1, Ordering::Relaxed);
            let from = self.0.get(offset as usize..).and_then(|b| b.get(..buf.len())).ok_or(std::io::ErrorKind::UnexpectedEof)?;
            buf.copy_from_slice(from);
            Ok(())
        }
    }

    #[test]
    fn small_reads_share_one_read_of_the_file_and_give_its_bytes() {
        // (issue 7608)
        let bytes: Vec<u8> = (0..100_000u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8).collect();
        let r = Abortable { inner: Counted(bytes.clone(), Default::default()), abort: Arc::default(), near: Mutex::default() };
        let mut buf = [0u8; 12];
        for at in (0..bytes.len() - 12).step_by(7) {
            r.read_at(at as u64, &mut buf).unwrap();
            assert_eq!(buf[..], bytes[at..at + 12], "at {at}");
        }
        assert!(r.inner.1.load(Ordering::Relaxed) <= 5, "{} reads of the file", r.inner.1.load(Ordering::Relaxed));
        // big jumps read what is asked for alone
        let before = r.inner.1.load(Ordering::Relaxed);
        for at in [60_000u64, 10_000, 90_000] {
            r.read_at(at, &mut buf).unwrap();
            assert_eq!(buf[..], bytes[at as usize..at as usize + 12]);
        }
        assert_eq!(r.inner.1.load(Ordering::Relaxed) - before, 3);
        // backwards, a long one, the last bytes, and past the end
        r.read_at(3, &mut buf).unwrap();
        assert_eq!(buf[..], bytes[3..15]);
        let mut long = vec![0u8; 50_000];
        r.read_at(40_000, &mut long).unwrap();
        assert_eq!(long[..], bytes[40_000..90_000]);
        r.read_at(99_988, &mut buf).unwrap();
        assert_eq!(buf[..], bytes[99_988..]);
        assert_eq!(r.read_at(99_989, &mut buf).unwrap_err().kind(), std::io::ErrorKind::UnexpectedEof);
        r.read_at(99_980, &mut buf).unwrap();
        assert_eq!(buf[..], bytes[99_980..99_992], "a failed read leaves nothing wrong behind");
    }
}
