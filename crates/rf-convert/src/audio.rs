//! Audio files into other audio formats: the part of the converter that is the same on every system.
//!
//! What it does: [`AudioReader`] decodes MP3, AAC/M4A (AAC and ALAC), FLAC, WAV, AIFF, Ogg Vorbis and Ogg Opus (symphonia, and the
//! pure Rust Opus decoder of the filmcraft crates) into 32-bit float PCM; [`transcode`] brings it to the wanted channels and sample
//! rate and hands it to a [`PcmSink`]; [`WavSink`], [`FlacSink`] and [`Mp3Sink`] are the sinks that are pure Rust. AAC is written by
//! Windows' own encoder (Media Foundation, `rf_win::convert_audio`), which is a sink of its own. [`copy_tags`] carries the title,
//! artist, album and the cover over to the result.
//!
//! Why no OGG Vorbis or Opus target: there is no encoder for them in pure Rust (the usable ones are C libraries) and Windows has no
//! encoder for them, so they are left out rather than done badly.
//!
//! A decoder of a third party reads untrusted files, and the released build aborts on a panic: `rf_app::convert_audio` runs all of
//! this in a helper process, so a bad file ends that process only.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::{Arc, OnceLock};
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, bail, ensure};
use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::{CODEC_TYPE_NULL, CODEC_TYPE_OPUS, CodecParameters, Decoder, DecoderOptions};
use symphonia::core::errors::Error as SymError;
use symphonia::core::formats::{FormatOptions, FormatReader};
use symphonia::core::io::{MediaSource, MediaSourceStream};
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;

/// An audio format the converter writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AudioFormat {
    Mp3,
    /// AAC in an MPEG-4 file (`.m4a`).
    M4a,
    Flac,
    Wav,
}

impl AudioFormat {
    /// Every target, in the order the interface shows them.
    pub const ALL: [AudioFormat; 4] = [Self::Mp3, Self::Flac, Self::M4a, Self::Wav];

    /// The extension a file of this format gets, without the dot.
    pub fn ext(self) -> &'static str {
        match self {
            Self::Mp3 => "mp3",
            Self::M4a => "m4a",
            Self::Flac => "flac",
            Self::Wav => "wav",
        }
    }

    /// The name in the interface.
    pub fn label(self) -> &'static str {
        match self {
            Self::Mp3 => "MP3",
            Self::M4a => "AAC (M4A)",
            Self::Flac => "FLAC",
            Self::Wav => "WAV",
        }
    }

    /// The format a file with this extension (lower case, no dot) IS, when it is one of the targets.
    pub fn of_ext(ext: &str) -> Option<Self> {
        Some(match ext {
            "mp3" => Self::Mp3,
            "m4a" | "aac" => Self::M4a,
            "flac" => Self::Flac,
            "wav" | "wave" => Self::Wav,
            _ => return None,
        })
    }

    /// Whether the format throws detail away to be small (the bitrate matters for these only).
    pub fn lossy(self) -> bool {
        matches!(self, Self::Mp3 | Self::M4a)
    }

    /// Whether the format has a bit depth to choose (16 or 24).
    pub fn has_bit_depth(self) -> bool {
        matches!(self, Self::Flac | Self::Wav)
    }

    fn tag_type(self) -> lofty::tag::TagType {
        use lofty::tag::TagType;
        match self {
            Self::Mp3 => TagType::Id3v2,
            Self::M4a => TagType::Mp4Ilst,
            Self::Flac => TagType::VorbisComments,
            Self::Wav => TagType::RiffInfo,
        }
    }
}

/// The extensions (lower case, no dot) of audio files the converter reads, beside the targets' own.
const OTHER_AUDIO: &[&str] = &["aif", "aiff", "aifc", "ogg", "oga", "opus"];

/// Whether a file with this extension (lower case, no dot) is audio the converter takes.
pub fn is_audio(ext: &str) -> bool {
    AudioFormat::of_ext(ext).is_some() || OTHER_AUDIO.contains(&ext)
}

/// The targets to offer for a selection of files with these extensions (lower case, no dot). Nothing when the selection is empty
/// or one of the files is no audio file; a format that every file already is, is left out.
pub fn audio_targets<'a>(exts: impl IntoIterator<Item = &'a str>) -> Vec<AudioFormat> {
    let mut all_are: Option<Option<AudioFormat>> = None;
    for ext in exts {
        if !is_audio(ext) {
            return Vec::new();
        }
        let this = AudioFormat::of_ext(ext);
        all_are = Some(match all_are {
            None => this,
            Some(so_far) if so_far == this => so_far,
            Some(_) => None,
        });
    }
    let Some(all_are) = all_are else { return Vec::new() };
    AudioFormat::ALL.into_iter().filter(|f| Some(*f) != all_are).collect()
}

/// The format every one of these files already is, the one [`audio_targets`] leaves out: offered apart, to write the files again at
/// another bitrate or sample rate (issue 2847). `None` for a mixed selection, and for a format that is no target (Vorbis).
pub fn audio_own_format<'a>(exts: impl IntoIterator<Item = &'a str>) -> Option<AudioFormat> {
    let mut formats = exts.into_iter().map(AudioFormat::of_ext);
    let first = formats.next()??;
    formats.all(|f| f == Some(first)).then_some(first)
}

/// How audio is written.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AudioOptions {
    /// Kilobits a second, for the formats that are [`AudioFormat::lossy`]. The nearest the encoder has is used.
    pub bitrate_kbps: u32,
    /// The sample rate of the result; `None`: the source's (the nearest one the encoder has, for MP3 and AAC).
    pub sample_rate: Option<u32>,
    /// 1 or 2; `None`: the source's, a surround mix brought down to two.
    pub channels: Option<u16>,
    /// 16 or 24, for FLAC and WAV; `None`: 24 for a source that has more than 16, else 16.
    pub bits: Option<u8>,
    /// Whether title, artist, album and cover are carried over.
    pub keep_tags: bool,
}

impl Default for AudioOptions {
    fn default() -> Self {
        Self { bitrate_kbps: 192, sample_rate: None, channels: None, bits: None, keep_tags: true }
    }
}

/// How far a file has been read, for the progress of a file whose length in samples is not known up front.
struct Counting<R> {
    file: R,
    len: u64,
    pos: Arc<AtomicU64>,
    /// Why the file could not be read on. The decoder's library says the end of a file and a disk that is gone in the same way, and a
    /// sound cut off in the middle was called done.
    failed: Arc<OnceLock<String>>,
}

impl<R> Counting<R> {
    fn told<T>(&self, done: std::io::Result<T>) -> std::io::Result<T> {
        if let Err(e) = &done
            && e.kind() != std::io::ErrorKind::Interrupted
        {
            let _ = self.failed.set(e.to_string());
        }
        done
    }
}

impl<R: Read> Read for Counting<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.file.read(buf);
        let n = self.told(n)?;
        self.pos.fetch_add(n as u64, Ordering::Relaxed);
        Ok(n)
    }
}

impl<R: Seek> Seek for Counting<R> {
    // (a seek that fails is often one to a wrong place the file names, which the library handles: only a read counts)
    fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
        let p = self.file.seek(to)?;
        self.pos.store(p, Ordering::Relaxed);
        Ok(p)
    }
}

impl<R: Read + Seek + Send + Sync> MediaSource for Counting<R> {
    fn is_seekable(&self) -> bool {
        true
    }
    fn byte_len(&self) -> Option<u64> {
        Some(self.len)
    }
}

enum Engine {
    Symphonia { decoder: Box<dyn Decoder>, buf: Option<SampleBuffer<f32>> },
    Opus { decoder: filmcraft_opus::Decoder },
}

impl Engine {
    fn new(params: &CodecParameters) -> anyhow::Result<Self> {
        if params.codec == CODEC_TYPE_OPUS {
            let head = params.extra_data.as_deref().context("the Opus file has no header")?;
            let mut decoder = filmcraft_opus::Decoder::new(head).map_err(|e| anyhow::anyhow!("Opus: {e}"))?;
            decoder.set_trim_pre_skip(true);
            return Ok(Engine::Opus { decoder });
        }
        let decoder = symphonia::default::get_codecs().make(params, &DecoderOptions::default()).map_err(|_| anyhow::anyhow!("the sound's coding is not one the converter reads"))?;
        Ok(Engine::Symphonia { decoder, buf: None })
    }
}

/// An audio file being decoded to interleaved 32-bit float samples.
pub struct AudioReader {
    format: Box<dyn FormatReader>,
    engine: Engine,
    track_id: u32,
    pos: Arc<AtomicU64>,
    failed: Arc<OnceLock<String>>,
    len: u64,
    /// The decoded samples [`Self::next_block`] returns.
    block: Vec<f32>,
    /// The first block, decoded while opening (the channels and the rate of some codecs are known only from it).
    first: Option<Vec<f32>>,
    /// The channels and the rate of the recording being read, 0 before its first sound. An Ogg can hold several, one after the other,
    /// each with its own; the file as a whole has those of the first ([`Self::channels`], [`Self::sample_rate`]).
    now: (u16, u32),
    /// Brings a later recording of another rate to the first one's.
    resampler: Option<Resampler>,
    /// What the resampler still held when its recording ended.
    tail: Vec<f32>,
    pub sample_rate: u32,
    pub channels: u16,
    /// The bits a sample has in the file, when the codec says (PCM, FLAC, ALAC): a 24-bit source is not made 16-bit by default.
    pub bits_per_sample: Option<u32>,
}

impl AudioReader {
    /// Opens `path` and decodes up to its first sound. An error says what is wrong with the file.
    pub fn open(path: &Path) -> anyhow::Result<Self> {
        let file = File::open(path).with_context(|| format!("{} cannot be opened", path.display()))?;
        let len = file.metadata().map(|m| m.len()).unwrap_or(0);
        Self::read_from(file, len, path)
    }

    /// [`Self::open`] of an opened file of `len` bytes.
    fn read_from(file: impl Read + Seek + Send + Sync + 'static, len: u64, path: &Path) -> anyhow::Result<Self> {
        let (pos, failed) = (Arc::new(AtomicU64::new(0)), Arc::new(OnceLock::new()));
        let mss = MediaSourceStream::new(Box::new(Counting { file, len, pos: pos.clone(), failed: failed.clone() }), Default::default());
        let mut hint = Hint::new();
        if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
            hint.with_extension(ext);
        }
        let probed = symphonia::default::get_probe()
            .format(&hint, mss, &FormatOptions { enable_gapless: true, ..Default::default() }, &MetadataOptions::default())
            .map_err(|_| anyhow::anyhow!("this is not an audio file the converter reads"))?;
        let format = probed.format;
        let track = format.tracks().iter().find(|t| t.codec_params.codec != CODEC_TYPE_NULL).context("the file has no sound")?;
        let track_id = track.id;
        let params = track.codec_params.clone();
        let bits_per_sample = params.bits_per_sample.or(params.bits_per_coded_sample);
        let engine = Engine::new(&params)?;
        let mut reader = Self { format, engine, track_id, pos, failed, len, block: Vec::new(), first: None, now: (0, 0), resampler: None, tail: Vec::new(), sample_rate: 0, channels: 0, bits_per_sample };
        // the first sound: its size says the channels and the rate
        let first = reader.decode_next()?.context("the file has no sound")?;
        ensure!(reader.channels > 0 && reader.sample_rate > 0, "the file's sound has no channels or no sample rate");
        // (the rate decides how much memory changing it takes: one of thousands of millions, which a header can say, took all there is)
        ensure!(reader.sample_rate <= RATE_MAX, "the file's sample rate of {} Hz is not one of sound", reader.sample_rate);
        reader.first = Some(first);
        Ok(reader)
    }

    /// How much of the file has been read, 0 to 1.
    pub fn fraction(&self) -> f32 {
        if self.len == 0 { 0.0 } else { (self.pos.load(Ordering::Relaxed) as f64 / self.len as f64).min(1.0) as f32 }
    }

    /// The next run of decoded samples, interleaved; `None` at the end of the file. A damaged part is skipped, not an error.
    pub fn next_block(&mut self) -> anyhow::Result<Option<&[f32]>> {
        if let Some(first) = self.first.take() {
            self.block = first;
            return Ok(Some(&self.block));
        }
        match self.decode_next()? {
            Some(b) => {
                self.block = b;
                Ok(Some(&self.block))
            }
            None => Ok(None),
        }
    }

    /// The next decoded samples, with the channels and at the rate of the file's first recording.
    fn decode_next(&mut self) -> anyhow::Result<Option<Vec<f32>>> {
        let Some(block) = self.decode_own()? else {
            self.end_resampler();
            return Ok((!self.tail.is_empty()).then(|| std::mem::take(&mut self.tail)));
        };
        let (channels, rate) = self.now;
        if self.channels == 0 {
            (self.channels, self.sample_rate) = (channels, rate);
        }
        if (channels, rate) == (self.channels, self.sample_rate) && self.tail.is_empty() {
            return Ok(Some(block));
        }
        ensure!(channels == self.channels || self.channels <= 2, "the sound changes its channels in the middle");
        ensure!((1..=RATE_MAX).contains(&rate), "the file's sample rate of {rate} Hz is not one of sound");
        let mut mixed = Vec::new();
        mix_channels(&block, channels as usize, self.channels as usize, &mut mixed);
        let mut out = std::mem::take(&mut self.tail);
        if rate == self.sample_rate {
            out.extend_from_slice(&mixed);
        } else {
            let (to, channels) = (self.sample_rate, self.channels as usize);
            self.resampler.get_or_insert_with(|| Resampler::new(rate, to, channels)).push(&mixed, &mut out);
        }
        Ok(Some(out))
    }

    fn end_resampler(&mut self) {
        if let Some(mut r) = self.resampler.take() {
            r.finish(&mut self.tail);
        }
    }

    /// No more sound: the end of the file, or an error when the file could not be read up to there.
    fn ended(&self) -> anyhow::Result<Option<Vec<f32>>> {
        match self.failed.get() {
            Some(why) => bail!("the file could not be read: {why}"),
            None => Ok(None),
        }
    }

    /// The next decoded samples as the recording being read has them ([`Self::now`]).
    fn decode_own(&mut self) -> anyhow::Result<Option<Vec<f32>>> {
        let mut bad = 0u32;
        loop {
            let packet = match self.format.next_packet() {
                Ok(p) => p,
                Err(SymError::IoError(_)) => return self.ended(),
                // one recording ends and the next begins in the same file, as in the Ogg a web radio sends, one a song: it has a
                // header of its own, and so a decoder of its own
                Err(SymError::ResetRequired) => {
                    let Some(track) = self.format.tracks().iter().find(|t| t.codec_params.codec != CODEC_TYPE_NULL) else { return Ok(None) };
                    self.track_id = track.id;
                    self.engine = Engine::new(&track.codec_params)?;
                    self.end_resampler();
                    self.now = (0, 0);
                    continue;
                }
                Err(e) => bail!("the file could not be read: {e}"),
            };
            if packet.track_id() != self.track_id {
                continue;
            }
            match &mut self.engine {
                Engine::Symphonia { decoder, buf } => match decoder.decode(&packet) {
                    Ok(decoded) => {
                        let spec = *decoded.spec();
                        if decoded.frames() == 0 {
                            continue;
                        }
                        if self.now.0 == 0 {
                            self.now = (spec.channels.count() as u16, spec.rate);
                        }
                        // (a change of channels or rate in the middle of a file would make a mess of the result: say so)
                        ensure!((spec.channels.count() as u16, spec.rate) == self.now, "the sound changes its channels or sample rate in the middle");
                        if buf.as_ref().is_none_or(|b| b.capacity() < decoded.capacity() * spec.channels.count()) {
                            *buf = Some(SampleBuffer::<f32>::new(decoded.capacity() as u64, spec));
                        }
                        let b = buf.as_mut().expect("just made");
                        b.copy_interleaved_ref(decoded);
                        return Ok(Some(b.samples().to_vec()));
                    }
                    // a packet that does not decode is skipped; a file that is nothing but those is no audio
                    Err(SymError::DecodeError(_)) => {
                        bad += 1;
                        ensure!(bad < 500 || self.channels != 0, "the sound is damaged");
                    }
                    Err(SymError::IoError(_)) | Err(SymError::ResetRequired) => return self.ended(),
                    Err(e) => bail!("the sound could not be decoded: {e}"),
                },
                Engine::Opus { decoder } => match decoder.decode(Some(packet.buf())) {
                    Ok(planar) => {
                        let frames = planar.first().map_or(0, Vec::len);
                        if frames == 0 {
                            continue;
                        }
                        if self.now.0 == 0 {
                            self.now = (planar.len() as u16, decoder.sample_rate());
                        }
                        ensure!(planar.len() == self.now.0 as usize && planar.iter().all(|ch| ch.len() >= frames), "the sound changes its channels in the middle");
                        let order = opus_order(decoder.head().mapping_family, planar.len());
                        let planes: Vec<&Vec<f32>> = order.map_or_else(|| planar.iter().collect(), |o| o.iter().map(|&c| &planar[c]).collect());
                        let mut out = Vec::with_capacity(frames * planar.len());
                        for i in 0..frames {
                            for ch in &planes {
                                out.push(ch[i]);
                            }
                        }
                        return Ok(Some(out));
                    }
                    Err(_) => {
                        bad += 1;
                        ensure!(bad < 500 || self.channels != 0, "the sound is damaged");
                    }
                },
            }
        }
    }
}

/// Which channel of an Opus file stands at each place in the order the rest here has (WAV's: L R C LFE and the back ones): surround
/// Opus is in Vorbis' order, the centre second and the bass last. `None`: they are in place already.
fn opus_order(family: u8, channels: usize) -> Option<&'static [usize]> {
    Some(match (family, channels) {
        (1, 3) => &[0, 2, 1],
        (1, 5) => &[0, 2, 1, 3, 4],
        (1, 6) => &[0, 2, 1, 5, 3, 4],
        (1, 7) => &[0, 2, 1, 6, 5, 3, 4],
        (1, 8) => &[0, 2, 1, 7, 5, 6, 3, 4],
        _ => return None,
    })
}

/// Takes interleaved samples to `dst` channels: two from more by a downmix (centre and surrounds into the front pair, the bass
/// channel dropped), one from two by the mean, two from one by a copy. Other changes are not made (`ensure`d by the caller).
pub fn mix_channels(input: &[f32], src: usize, dst: usize, out: &mut Vec<f32>) {
    out.clear();
    if src == dst {
        out.extend_from_slice(input);
        return;
    }
    const K: f32 = std::f32::consts::FRAC_1_SQRT_2;
    for frame in input.chunks_exact(src) {
        // the front pair (WAV / Vorbis order: L R C LFE Ls Rs, and Lb Rb after for 7.1)
        let (l, r) = match src {
            1 => (frame[0], frame[0]),
            2 => (frame[0], frame[1]),
            3 => ((frame[0] + K * frame[2]) / (1.0 + K), (frame[1] + K * frame[2]) / (1.0 + K)),
            4 => ((frame[0] + K * frame[2]) / (1.0 + K), (frame[1] + K * frame[3]) / (1.0 + K)),
            5 => ((frame[0] + K * frame[2] + K * frame[3]) / (1.0 + 2.0 * K), (frame[1] + K * frame[2] + K * frame[4]) / (1.0 + 2.0 * K)),
            // (6.1 has one channel behind, before the two at the sides: L R C LFE Cb Ls Rs)
            7 => {
                let back = K * frame[4];
                let norm = 1.0 + 2.0 * K + K * K;
                ((frame[0] + K * (frame[2] + frame[5] + back)) / norm, (frame[1] + K * (frame[2] + frame[6] + back)) / norm)
            }
            _ => {
                let (ls, rs) = (frame.get(4).copied().unwrap_or(0.0), frame.get(5).copied().unwrap_or(0.0));
                let (lb, rb) = (frame.get(6).copied().unwrap_or(0.0), frame.get(7).copied().unwrap_or(0.0));
                let norm = 1.0 + 2.0 * K + if src > 6 { K } else { 0.0 };
                ((frame[0] + K * frame[2] + K * ls + K * lb) / norm, (frame[1] + K * frame[2] + K * rs + K * rb) / norm)
            }
        };
        if dst == 1 {
            out.push((l + r) * 0.5);
        } else {
            out.push(l);
            out.push(r);
        }
    }
}

/// Changes the sample rate of interleaved audio as it streams by: a windowed sinc (Blackman-Harris) of 12 zero crossings a side,
/// its cutoff below the lower rate's Nyquist when the rate goes down, in 512 positions between two input samples.
pub struct Resampler {
    channels: usize,
    /// Input samples a step of one output sample covers.
    step: f64,
    half: usize,
    phases: Vec<Vec<f32>>,
    /// The input kept: `half` silent frames, then what arrived and has not been used up (interleaved).
    buf: Vec<f32>,
    /// Where the next output sample is, in frames of `buf`.
    pos: f64,
    /// Frames of input given in all, and of output made.
    input_frames: u64,
}

const PHASES: usize = 512;
/// The highest sample rate taken (twice the highest any sound card records in).
const RATE_MAX: u32 = 1_536_000;
const ZERO_CROSSINGS: f64 = 12.0;

impl Resampler {
    pub fn new(src_rate: u32, dst_rate: u32, channels: usize) -> Self {
        let step = src_rate as f64 / dst_rate as f64;
        let cutoff = (1.0 / step).min(1.0);
        // the kernel is as wide as its zero crossings, which are further apart (in input samples) when the cutoff is lower
        let half = (ZERO_CROSSINGS / cutoff).ceil() as usize;
        let phases = (0..=PHASES)
            .map(|p| {
                let frac = p as f64 / PHASES as f64;
                let mut taps: Vec<f64> = (0..2 * half)
                    .map(|k| {
                        // the tap's input sample is `k - half + 1` frames from the integer part of the position
                        let x = (k as f64 - half as f64 + 1.0) - frac;
                        let sinc = if x.abs() < 1e-12 { 1.0 } else { (std::f64::consts::PI * x * cutoff).sin() / (std::f64::consts::PI * x * cutoff) };
                        let w = (x / half as f64 + 1.0) * 0.5; // 0 to 1 across the kernel
                        let window = if (0.0..=1.0).contains(&w) {
                            let t = 2.0 * std::f64::consts::PI * w;
                            0.35875 - 0.48829 * t.cos() + 0.14128 * (2.0 * t).cos() - 0.01168 * (3.0 * t).cos()
                        } else {
                            0.0
                        };
                        sinc * window
                    })
                    .collect();
                // (every phase passes a steady level unchanged)
                let sum: f64 = taps.iter().sum();
                if sum.abs() > 1e-9 {
                    taps.iter_mut().for_each(|t| *t /= sum);
                }
                taps.into_iter().map(|t| t as f32).collect()
            })
            .collect();
        // (the kernel reaches `half` frames before the first sample: silence there)
        Self { channels, step, half, phases, buf: vec![0.0; half * channels], pos: half as f64, input_frames: 0 }
    }

    /// Feeds `input` (interleaved) and appends the output samples that are ready to `out`.
    pub fn push(&mut self, input: &[f32], out: &mut Vec<f32>) {
        self.buf.extend_from_slice(input);
        self.input_frames += (input.len() / self.channels) as u64;
        self.run(out, false);
    }

    /// The end of the input: the rest of the output, up to the last input sample's time.
    pub fn finish(&mut self, out: &mut Vec<f32>) {
        let pad = vec![0.0; self.half * self.channels];
        self.buf.extend_from_slice(&pad);
        self.run(out, true);
    }

    fn run(&mut self, out: &mut Vec<f32>, last: bool) {
        let frames = self.buf.len() / self.channels;
        let ch = self.channels;
        loop {
            let idx = self.pos.floor() as usize;
            // the kernel needs frames idx-half+1 ..= idx+half
            if idx + self.half >= frames {
                break;
            }
            // the end: output stops where the input did (its frames start at `half` in `buf` and the first output at `half` too)
            if last && self.pos - self.half as f64 >= self.input_frames as f64 {
                break;
            }
            let phase = (((self.pos - idx as f64) * PHASES as f64).round() as usize).min(PHASES);
            let taps = &self.phases[phase];
            let base = (idx + 1 - self.half) * ch;
            for c in 0..ch {
                let mut acc = 0.0f32;
                for (k, w) in taps.iter().enumerate() {
                    acc += w * self.buf[base + k * ch + c];
                }
                out.push(acc);
            }
            self.pos += self.step;
        }
        // forget the frames no later output reaches
        let keep_from = (self.pos.floor() as usize + 1).saturating_sub(self.half);
        if keep_from > 0 && !last {
            self.buf.drain(..keep_from * ch);
            self.pos -= keep_from as f64;
        }
    }
}

/// Where converted audio goes: a file writer, or Windows' encoder. The samples are interleaved 32-bit floats at the rate and with
/// the channels the sink was made for.
pub trait PcmSink {
    fn write(&mut self, interleaved: &[f32]) -> anyhow::Result<()>;
    /// The end of the audio: the sink finishes its file.
    fn finish(self: Box<Self>) -> anyhow::Result<()>;
}

/// Reads `reader` to its end through the channel change and the rate change into `sink`. `progress(0..=1)` is called as it goes;
/// `cancel()` is asked between blocks. Gives false when it was cancelled (the sink is dropped without finishing).
pub fn transcode(
    mut reader: AudioReader,
    dst_rate: u32,
    dst_channels: u16,
    mut sink: Box<dyn PcmSink>,
    progress: &mut dyn FnMut(f32),
    cancel: &dyn Fn() -> bool,
) -> anyhow::Result<bool> {
    let (src_ch, dst_ch) = (reader.channels as usize, dst_channels as usize);
    ensure!(src_ch == dst_ch || (dst_ch == 1 || dst_ch == 2), "{src_ch} channels cannot be made {dst_ch}");
    let mut resampler = (reader.sample_rate != dst_rate).then(|| Resampler::new(reader.sample_rate, dst_rate, dst_ch));
    let (mut mixed, mut resampled) = (Vec::new(), Vec::new());
    while let Some(block) = reader.next_block()? {
        if cancel() {
            return Ok(false);
        }
        mix_channels(block, src_ch, dst_ch, &mut mixed);
        match &mut resampler {
            Some(r) => {
                resampled.clear();
                r.push(&mixed, &mut resampled);
                sink.write(&resampled)?;
            }
            None => sink.write(&mixed)?,
        }
        progress(reader.fraction());
    }
    if let Some(r) = &mut resampler {
        resampled.clear();
        r.finish(&mut resampled);
        sink.write(&resampled)?;
    }
    if cancel() {
        return Ok(false);
    }
    sink.finish()?;
    progress(1.0);
    Ok(true)
}

/// The rate and the channels the result gets when the encoder has no say (WAV, FLAC), and what is asked of one that has (MP3, AAC).
pub fn plain_output(src_rate: u32, src_channels: u16, format: AudioFormat, options: &AudioOptions) -> (u32, u16) {
    let channels = options.channels.unwrap_or(match format {
        // FLAC keeps up to eight channels; the rest of the formats here are stereo at most
        AudioFormat::Flac => src_channels.min(8),
        _ => src_channels.min(2),
    });
    (options.sample_rate.unwrap_or(src_rate), channels)
}

/// The bit depth of a FLAC or WAV result: what was asked, else 24 for a source that has more than 16, else 16.
pub fn output_bits(options: &AudioOptions, source_bits: Option<u32>) -> u8 {
    options.bits.filter(|b| matches!(b, 16 | 24)).unwrap_or(if source_bits.is_some_and(|b| b > 16) { 24 } else { 16 })
}

/// One sample as an integer of `bits` bits.
fn quantize(x: f32, bits: u8) -> i32 {
    let max = ((1i64 << (bits - 1)) - 1) as f32;
    let scale = (1i64 << (bits - 1)) as f32;
    (x * scale).round().clamp(-scale, max) as i32
}

/// A WAV file: 16 or 24 bits, the header written first and its sizes filled in at the end.
pub struct WavSink<W: Write + Seek> {
    w: W,
    bits: u8,
    data_bytes: u64,
}

impl<W: Write + Seek> WavSink<W> {
    pub fn new(mut w: W, rate: u32, channels: u16, bits: u8) -> anyhow::Result<Self> {
        ensure!(matches!(bits, 16 | 24) && (1..=2).contains(&channels), "a WAV of {channels} channels and {bits} bits is not made");
        let block_align = channels * (bits as u16 / 8);
        let mut h = Vec::with_capacity(44);
        h.extend_from_slice(b"RIFF\0\0\0\0WAVEfmt ");
        h.extend_from_slice(&16u32.to_le_bytes());
        h.extend_from_slice(&1u16.to_le_bytes());
        h.extend_from_slice(&channels.to_le_bytes());
        h.extend_from_slice(&rate.to_le_bytes());
        h.extend_from_slice(&(rate * block_align as u32).to_le_bytes());
        h.extend_from_slice(&block_align.to_le_bytes());
        h.extend_from_slice(&(bits as u16).to_le_bytes());
        h.extend_from_slice(b"data\0\0\0\0");
        w.write_all(&h)?;
        Ok(Self { w, bits, data_bytes: 0 })
    }
}

impl<W: Write + Seek> PcmSink for WavSink<W> {
    fn write(&mut self, interleaved: &[f32]) -> anyhow::Result<()> {
        let mut bytes = Vec::with_capacity(interleaved.len() * (self.bits as usize / 8));
        for &x in interleaved {
            let v = quantize(x, self.bits);
            bytes.extend_from_slice(&v.to_le_bytes()[..self.bits as usize / 8]);
        }
        self.data_bytes += bytes.len() as u64;
        // (the sizes are 32 bits: a WAV of more than 4 GB is not one)
        ensure!(self.data_bytes < u32::MAX as u64 - 64, "the result is too long for a WAV file (4 GB)");
        self.w.write_all(&bytes)?;
        Ok(())
    }

    fn finish(mut self: Box<Self>) -> anyhow::Result<()> {
        // an odd data size gets a pad byte in RIFF
        let pad = self.data_bytes % 2;
        if pad == 1 {
            self.w.write_all(&[0])?;
        }
        let data = self.data_bytes as u32;
        self.w.seek(SeekFrom::Start(4))?;
        self.w.write_all(&(36 + data + pad as u32).to_le_bytes())?;
        self.w.seek(SeekFrom::Start(40))?;
        self.w.write_all(&data.to_le_bytes())?;
        self.w.flush()?;
        Ok(())
    }
}

/// How many sample frames a FLAC frame has.
const FLAC_BLOCK: usize = 4096;

/// A FLAC file: frames written as they are made (the file is never held whole), the stream info at the front filled in at the end.
pub struct FlacSink<W: Write + Seek> {
    w: W,
    config: flacenc::config::Encoder,
    info: flacenc::component::StreamInfo,
    ctx: flacenc::source::Context,
    channels: usize,
    bits: u8,
    pending: Vec<i32>,
    frame_no: usize,
    total: u64,
    block: u16,
    rate: u32,
}

impl<W: Write + Seek> FlacSink<W> {
    pub fn new(mut w: W, rate: u32, channels: u16, bits: u8) -> anyhow::Result<Self> {
        use flacenc::error::Verify;
        ensure!(
            matches!(bits, 16 | 24) && (1..=8).contains(&channels) && (1..=655_350).contains(&rate),
            "a FLAC of {rate} Hz, {channels} channels and {bits} bits is not made"
        );
        let info =
            flacenc::component::StreamInfo::new(rate as usize, channels as usize, bits as usize)
                .map_err(|e| anyhow::anyhow!("FLAC: {e:?}"))?;
        info.verify().map_err(|e| anyhow::anyhow!("FLAC: {e:?}"))?;
        // "fLaC", then one metadata block (the last): the stream info, with its numbers still to come
        w.write_all(b"fLaC")?;
        w.write_all(&[0x80, 0, 0, 34])?;
        w.write_all(&[0u8; 34])?;
        Ok(Self {
            w,
            config: flacenc::config::Encoder::default(),
            info,
            ctx: flacenc::source::Context::new(bits as usize, channels as usize),
            channels: channels as usize,
            bits,
            pending: Vec::new(),
            frame_no: 0,
            total: 0,
            block: FLAC_BLOCK as u16,
            rate,
        })
    }

    fn encode(&mut self, frames: usize) -> anyhow::Result<()> {
        use flacenc::component::BitRepr;
        use flacenc::error::Verify;
        use flacenc::source::{Fill, FrameBuf};
        let samples: Vec<i32> = self.pending.drain(..frames * self.channels).collect();
        // `FrameBuf::with_size` checks capacity against `MIN_BLOCK_SIZE` (16), while `fill_interleaved`
        // records `filled_size = frames` so a `< 16`-frame tail block encodes exact samples without padding.
        let cap = frames.max(flacenc::constant::MIN_BLOCK_SIZE);
        let mut fb =
            FrameBuf::with_size(self.channels, cap).map_err(|e| anyhow::anyhow!("FLAC: {e:?}"))?;
        fb.fill_interleaved(&samples).map_err(|e| anyhow::anyhow!("FLAC: {e:?}"))?;
        self.ctx.fill_interleaved(&samples).map_err(|e| anyhow::anyhow!("FLAC: {e:?}"))?;
        let config = self.config.clone().into_verified().map_err(|e| anyhow::anyhow!("FLAC: {e:?}"))?;
        let frame = flacenc::encode_fixed_size_frame(&config, &fb, self.frame_no, &self.info).map_err(|e| anyhow::anyhow!("FLAC: {e:?}"))?;
        let mut sink = flacenc::bitsink::ByteSink::new();
        frame.write(&mut sink).map_err(|e| anyhow::anyhow!("FLAC: {e:?}"))?;
        self.w.write_all(sink.as_slice())?;
        self.frame_no += 1;
        self.total += frames as u64;
        Ok(())
    }
}

impl<W: Write + Seek> PcmSink for FlacSink<W> {
    fn write(&mut self, interleaved: &[f32]) -> anyhow::Result<()> {
        self.pending.extend(interleaved.iter().map(|&x| quantize(x, self.bits)));
        while self.pending.len() >= FLAC_BLOCK * self.channels {
            self.encode(FLAC_BLOCK)?;
        }
        Ok(())
    }

    fn finish(mut self: Box<Self>) -> anyhow::Result<()> {
        let rest = self.pending.len() / self.channels;
        if rest > 0 {
            self.encode(rest)?;
        }
        // the stream info: block sizes, frame sizes unknown (0), rate, channels, bits, length, and the sum of the samples
        let mut si = Vec::with_capacity(34);
        si.extend_from_slice(&self.block.to_be_bytes());
        si.extend_from_slice(&self.block.to_be_bytes());
        si.extend_from_slice(&[0u8; 6]);
        let packed: u64 = ((self.rate as u64) << 44) | (((self.channels - 1) as u64) << 41) | (((self.bits - 1) as u64) << 36) | (self.total & 0xF_FFFF_FFFF);
        si.extend_from_slice(&packed.to_be_bytes());
        si.extend_from_slice(&self.ctx.md5_digest());
        self.w.seek(SeekFrom::Start(8))?;
        self.w.write_all(&si)?;
        self.w.flush()?;
        Ok(())
    }
}

/// An MP3 file by our own encoder ([`crate::mp3`]): frames written as they are made (the file is never held whole), the Info frame
/// at the front written again at the end, when the length is known.
pub struct Mp3Sink<W: Write + Seek> {
    w: W,
    encoder: crate::mp3::Mp3Encoder,
    /// The samples of one write, a list a channel.
    planar: Vec<Vec<f32>>,
}

impl<W: Write + Seek> Mp3Sink<W> {
    /// `rate` is one of [`crate::mp3::RATES`], `channels` 1 or 2.
    pub fn new(w: W, rate: u32, channels: u16, kbps: u32) -> anyhow::Result<Self> {
        let encoder = crate::mp3::Mp3Encoder::new(rate, channels as usize, kbps)?;
        Ok(Self { w, encoder, planar: vec![Vec::new(); channels as usize] })
    }
}

impl<W: Write + Seek> PcmSink for Mp3Sink<W> {
    fn write(&mut self, interleaved: &[f32]) -> anyhow::Result<()> {
        let channels = self.planar.len();
        for (c, samples) in self.planar.iter_mut().enumerate() {
            samples.clear();
            // (a WAV of floats can hold more than full scale, and what is no number: cut as the integer formats cut them)
            samples.extend(interleaved.iter().skip(c).step_by(channels).map(|x| if x.is_nan() { 0.0 } else { x.clamp(-1.0, 1.0) }));
        }
        let refs: Vec<&[f32]> = self.planar.iter().map(Vec::as_slice).collect();
        self.w.write_all(&self.encoder.encode(&refs))?;
        Ok(())
    }

    fn finish(mut self: Box<Self>) -> anyhow::Result<()> {
        let rest = self.encoder.finish();
        self.w.write_all(&rest)?;
        self.w.seek(SeekFrom::Start(0))?;
        self.w.write_all(&self.encoder.info())?;
        self.w.flush()?;
        Ok(())
    }
}

/// Makes a NEW empty file in `dir` named `name`, or `name (2)`, `name (3)`... when that is taken (as `write_new` does, for a result
/// that is written as it is made: audio can be an hour long). Never replaces a file. The caller removes it when the work fails.
pub fn create_new_in(dir: &Path, name: &str) -> std::io::Result<(File, std::path::PathBuf)> {
    for n in 1u32.. {
        let path = dir.join(crate::candidate_name(name, n));
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(file) => return Ok((file, path)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    unreachable!("the loop over names only ends by returning")
}

/// An encoder can run for minutes. Give the caller the temporary file for cancellation and
/// take the result's name only when the sound and tags are ready. Keep the extension for AAC.
pub fn encode_new<I: PartialEq>(
    source: &Path,
    format: AudioFormat,
    on_dest: &dyn Fn(&Path),
    file_id: fn(&Path) -> Option<I>,
    rename_no_replace: fn(&Path, &Path) -> std::io::Result<()>,
    encode: impl FnOnce(File, &Path) -> anyhow::Result<bool>,
    write_tags: impl FnOnce(&Path),
) -> anyhow::Result<Option<std::path::PathBuf>> {
    let dir = source.parent().with_context(|| format!("{} has no folder", source.display()))?;
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
    let (file, temp) = create_new_in(dir, &format!(".rf-audio-{}-{stamp}.{}", std::process::id(), format.ext()))?;
    let id = file_id(&temp);
    on_dest(&temp);
    let check = || {
        if id.is_some() && file_id(&temp) != id {
            return Err(std::io::Error::from(std::io::ErrorKind::NotFound));
        }
        Ok(())
    };
    let result = (|| -> anyhow::Result<_> {
        check()?;
        let done = encode(file, &temp)?;
        if !done {
            return Ok(None);
        }
        check()?;
        write_tags(&temp);
        check()?;
        let name = crate::target_name(source, format.ext());
        for n in 1u32.. {
            let path = dir.join(crate::candidate_name(&name, n));
            match rename_no_replace(&temp, &path) {
                Ok(()) => return Ok(Some(path)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists || path.is_dir() => continue,
                Err(e) => return Err(e.into()),
            }
        }
        unreachable!("the loop over names only ends by returning")
    })();
    if !matches!(result, Ok(Some(_))) && file_id(&temp) == id {
        let _ = std::fs::remove_file(&temp);
    }
    result
}

/// Copies the tags of `source` (title, artist, album, year, track and the cover where the formats have them) into `dest`, in the
/// kind of tag `format` has. Nothing happens for a source with no tags.
pub fn copy_tags(source: &Path, dest: &Path, format: AudioFormat) -> anyhow::Result<()> {
    use lofty::file::TaggedFileExt;
    use lofty::tag::TagExt;
    let tagged = lofty::read_from_path(source).map_err(|e| anyhow::anyhow!("tags: {e}"))?;
    let Some(tag) = tagged.primary_tag().or_else(|| tagged.first_tag()) else { return Ok(()) };
    let mut tag = tag.clone();
    tag.re_map(format.tag_type());
    if tag.is_empty() {
        return Ok(());
    }
    tag.save_to_path(dest, lofty::config::WriteOptions::default()).map_err(|e| anyhow::anyhow!("tags: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn ext_list<'a>(v: &'a [&'a str]) -> Vec<AudioFormat> {
        audio_targets(v.iter().copied())
    }

    #[test]
    fn surround_opus_comes_in_the_order_of_a_wav() {
        let named = |names: &[&'static str]| opus_order(1, names.len()).map(|o| o.iter().map(|&c| names[c]).collect::<Vec<_>>().join(" "));
        assert_eq!(named(&["L", "C", "R", "Ls", "Rs", "LFE"]).unwrap(), "L R C LFE Ls Rs");
        assert_eq!(named(&["L", "C", "R", "Ls", "Rs", "Lb", "Rb", "LFE"]).unwrap(), "L R C LFE Lb Rb Ls Rs");
        assert_eq!(named(&["L", "R"]), None);
        assert_eq!(opus_order(255, 6), None, "a file that says no order keeps its own");
    }

    /// Reported privately, 2026-12-26: AAC data that starts about halfway into a tiny file made the decoder step through it by 0
    /// (`vendor/symphonia-codec-aac`), a panic, and a panic ends the program. It is a file that cannot be read, no more.
    #[test]
    fn aac_data_halfway_into_a_tiny_file_is_an_error_not_a_panic() {
        let bytes = [
            0xff, 0xd8, 0x53, 0x53, 0x53, 0x53, 0x53, 0x53, 0x53, 0x53, 0x53, 0x53, 0x53, 0x53, 0x53, 0x53, 0xff, 0xf1, 0xf1, 0xf1, 0xf1, 0xf1, 0x00,
            0x33, 0x33, 0x33, 0x25, 0xff, 0xd8, 0x00, 0x00, 0x00, 0x5b,
        ];
        let path = std::env::temp_dir().join(format!("rf-convert-aac-halfway-{}.mp3", std::process::id()));
        std::fs::write(&path, bytes).unwrap();
        let opened = AudioReader::open(&path);
        let _ = std::fs::remove_file(&path);
        assert!(opened.is_err());
    }

    #[test]
    fn targets_leave_out_what_every_file_already_is() {
        assert_eq!(ext_list(&["wav"]), [AudioFormat::Mp3, AudioFormat::Flac, AudioFormat::M4a]);
        assert_eq!(ext_list(&["flac", "flac"]), [AudioFormat::Mp3, AudioFormat::M4a, AudioFormat::Wav]);
        assert_eq!(ext_list(&["ogg"]), AudioFormat::ALL, "Vorbis is read but not written");
        assert_eq!(ext_list(&["opus", "mp3"]), AudioFormat::ALL, "a mixed selection offers every target");
        assert_eq!(ext_list(&["aac"]), [AudioFormat::Mp3, AudioFormat::Flac, AudioFormat::Wav], "AAC is the M4A target's coding");
        assert!(ext_list(&["wav", "png"]).is_empty(), "not all audio");
        assert!(ext_list(&[]).is_empty());
        assert!(is_audio("opus") && is_audio("aiff") && !is_audio("mp4") && !is_audio("txt"));
    }

    /// Issue 2847: what the targets leave out is offered as the files' own format, and only then.
    #[test]
    fn the_own_format_is_the_one_every_file_is() {
        assert_eq!(audio_own_format(["mp3", "mp3"]), Some(AudioFormat::Mp3));
        assert_eq!(audio_own_format(["m4a", "aac"]), Some(AudioFormat::M4a));
        assert_eq!(audio_own_format(["mp3", "wav"]), None);
        assert_eq!(audio_own_format(["ogg"]), None, "read but not written");
        assert_eq!(audio_own_format([]), None);
    }

    fn sine(rate: u32, secs: f32, freq: f32, channels: usize) -> Vec<f32> {
        let n = (rate as f32 * secs) as usize;
        let mut v = Vec::with_capacity(n * channels);
        for i in 0..n {
            let x = (2.0 * std::f32::consts::PI * freq * i as f32 / rate as f32).sin() * 0.5;
            for c in 0..channels {
                v.push(if c == 0 { x } else { -x });
            }
        }
        v
    }

    fn rms(v: &[f32]) -> f32 {
        (v.iter().map(|x| x * x).sum::<f32>() / v.len().max(1) as f32).sqrt()
    }

    #[test]
    fn the_resampler_keeps_a_tone_and_the_length() {
        for &(from, to) in &[(44_100u32, 48_000u32), (48_000, 44_100), (96_000, 44_100), (22_050, 44_100)] {
            let input = sine(from, 1.0, 1000.0, 2);
            let mut r = Resampler::new(from, to, 2);
            let mut out = Vec::new();
            for chunk in input.chunks(2 * 1000) {
                r.push(chunk, &mut out);
            }
            r.finish(&mut out);
            let frames = out.len() / 2;
            assert!((frames as i64 - to as i64).abs() <= 2, "{from} to {to}: {frames} frames for a second");
            // the middle of the result is the same tone: same level
            let mid = &out[(to as usize / 4) * 2..(to as usize * 3 / 4) * 2];
            assert!((rms(mid) - 0.5 / 2f32.sqrt()).abs() < 0.01, "{from} to {to}: level {}", rms(mid));
            // and the right frequency: count the rising zero crossings of the left channel in the middle
            let crossings = mid.chunks_exact(2).map(|f| f[0]).collect::<Vec<_>>().windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0).count();
            let secs = (mid.len() / 2) as f32 / to as f32;
            assert!((crossings as f32 / secs - 1000.0).abs() < 10.0, "{from} to {to}: {} Hz", crossings as f32 / secs);
        }
    }

    #[test]
    fn channels_are_mixed_down_and_up() {
        let mut out = Vec::new();
        mix_channels(&[0.2, 0.6], 2, 1, &mut out);
        assert_eq!(out, [0.4]);
        mix_channels(&[0.3], 1, 2, &mut out);
        assert_eq!(out, [0.3, 0.3]);
        // 5.1: L R C LFE Ls Rs. A steady signal on every channel but the bass stays within range, the bass is dropped
        mix_channels(&[0.1, 0.1, 0.0, 0.9, 0.0, 0.0], 6, 2, &mut out);
        assert!(out[0] > 0.0 && out[0] < 0.1 && (out[0] - out[1]).abs() < 1e-6, "{out:?}");
        mix_channels(&[0.5; 12], 6, 6, &mut out);
        assert_eq!(out.len(), 12);
    }

    /// 6.1 is L R C LFE Cb Ls Rs: the side channels stay on their side, and the one behind is on both.
    #[test]
    fn the_sides_of_a_6_1_mix_stay_where_they_are() {
        let stereo = |channel: usize| {
            let mut frame = [0.0f32; 7];
            frame[channel] = 1.0;
            let mut out = Vec::new();
            mix_channels(&frame, 7, 2, &mut out);
            (out[0], out[1])
        };
        let (left, right) = stereo(5);
        assert!(left > 0.1 && right == 0.0, "left side: {left} {right}");
        let (left, right) = stereo(6);
        assert!(left == 0.0 && right > 0.1, "right side: {left} {right}");
        let (left, right) = stereo(4);
        assert!(left > 0.1 && left == right, "behind: {left} {right}");
        // all of them at full scale do not clip
        let mut out = Vec::new();
        mix_channels(&[1.0; 7], 7, 2, &mut out);
        assert!(out.iter().all(|v| *v <= 1.0), "{out:?}");
    }

    /// A file on a disk that goes away after `left` bytes.
    struct Going {
        file: File,
        left: usize,
    }

    impl Read for Going {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.left == 0 {
                return Err(std::io::Error::other("the disk is gone"));
            }
            let n = buf.len().min(self.left);
            let n = self.file.read(&mut buf[..n])?;
            self.left -= n;
            Ok(n)
        }
    }

    impl Seek for Going {
        fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
            self.file.seek(to)
        }
    }

    #[test]
    fn a_disk_that_goes_away_is_an_error_and_not_the_end_of_the_sound() {
        let dir = tmp("going");
        let path = dir.join("long.wav");
        write_wav(&path, 48_000, 2, 16, &vec![0.25; 2_000_000]);
        let len = std::fs::metadata(&path).unwrap().len();
        let read = |left: usize| {
            let mut r = AudioReader::read_from(Going { file: File::open(&path).unwrap(), left }, len, &path).unwrap();
            let mut samples = 0;
            loop {
                match r.next_block() {
                    Ok(Some(b)) => samples += b.len(),
                    Ok(None) => return Ok(samples),
                    Err(e) => return Err(e.to_string()),
                }
            }
        };
        assert_eq!(read(usize::MAX), Ok(2_000_000));
        assert!(read(1_000_000).unwrap_err().contains("the disk is gone"));
        // (a file that was cut off is read as far as it goes, as before)
        File::options().write(true).open(&path).unwrap().set_len(1_000_000).unwrap();
        assert!(AudioReader::open(&path).unwrap().next_block().unwrap().is_some());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_wav_has_a_header_that_says_what_follows() {
        let mut cur = Cursor::new(Vec::new());
        {
            let mut s = WavSink::new(&mut cur, 48_000, 1, 24).unwrap();
            s.write(&[0.5, -0.5, 1.0]).unwrap();
            Box::new(s).finish().unwrap();
        }
        let b = cur.into_inner();
        assert_eq!(&b[0..4], b"RIFF");
        // (nine data bytes: a pad byte follows, and the RIFF size counts it)
        assert_eq!(b.len(), 44 + 9 + 1);
        assert_eq!(u32::from_le_bytes(b[4..8].try_into().unwrap()) as usize, b.len() - 8);
        assert_eq!(u32::from_le_bytes(b[24..28].try_into().unwrap()), 48_000);
        assert_eq!(u16::from_le_bytes(b[34..36].try_into().unwrap()), 24);
        let data = u32::from_le_bytes(b[40..44].try_into().unwrap()) as usize;
        assert_eq!(data, 9);
        // 0.5 is 0x400000, -0.5 is 0xC00000, full scale clips to 0x7FFFFF
        assert_eq!(&b[44..47], &[0x00, 0x00, 0x40]);
        assert_eq!(&b[47..50], &[0x00, 0x00, 0xC0]);
        assert_eq!(&b[50..53], &[0xFF, 0xFF, 0x7F]);
    }

    fn tmp(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("rf-convert-audio-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn decode_all(path: &Path) -> (Vec<f32>, u32, u16) {
        let mut r = AudioReader::open(path).unwrap();
        let mut all = Vec::new();
        while let Some(b) = r.next_block().unwrap() {
            all.extend_from_slice(b);
        }
        (all, r.sample_rate, r.channels)
    }

    fn write_wav(path: &Path, rate: u32, ch: u16, bits: u8, samples: &[f32]) {
        let mut s = WavSink::new(std::fs::File::create(path).unwrap(), rate, ch, bits).unwrap();
        s.write(samples).unwrap();
        Box::new(s).finish().unwrap();
    }

    /// WAV to FLAC to WAV gives back every sample: the FLAC we write is lossless and a standard decoder (symphonia's) reads it.
    #[test]
    fn flac_is_lossless_and_readable() {
        let dir = tmp("flac");
        let input = sine(44_100, 1.5, 440.0, 2);
        let wav = dir.join("a.wav");
        write_wav(&wav, 44_100, 2, 16, &input);
        let flac = dir.join("a.flac");
        let reader = AudioReader::open(&wav).unwrap();
        assert_eq!((reader.sample_rate, reader.channels), (44_100, 2));
        let sink = Box::new(FlacSink::new(std::fs::File::create(&flac).unwrap(), 44_100, 2, 16).unwrap());
        let mut last = 0.0;
        assert!(transcode(reader, 44_100, 2, sink, &mut |p| last = p, &|| false).unwrap());
        assert_eq!(last, 1.0);
        let (a, ra, ca) = decode_all(&wav);
        let (b, rb, cb) = decode_all(&flac);
        assert_eq!((ra, ca), (rb, cb));
        assert_eq!(a.len(), b.len(), "the same number of samples");
        assert!(a == b, "a 16-bit file through FLAC is bit for bit what it was");
        assert!(std::fs::metadata(&flac).unwrap().len() < std::fs::metadata(&wav).unwrap().len(), "FLAC is smaller");
        // 24 bits, mono, a length that is no multiple of the block
        let mono = sine(48_000, 0.37, 1000.0, 1);
        let wav24 = dir.join("m.wav");
        write_wav(&wav24, 48_000, 1, 24, &mono);
        let flac24 = dir.join("m.flac");
        let sink = Box::new(FlacSink::new(std::fs::File::create(&flac24).unwrap(), 48_000, 1, 24).unwrap());
        assert!(transcode(AudioReader::open(&wav24).unwrap(), 48_000, 1, sink, &mut |_| {}, &|| false).unwrap());
        assert!(decode_all(&wav24).0 == decode_all(&flac24).0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A WAV through our MP3 encoder comes back with as many samples as it had, in their place, and its tags do not disturb that.
    #[test]
    fn mp3_keeps_the_length_the_place_and_the_tags() {
        use lofty::file::TaggedFileExt;
        use lofty::tag::{Accessor, Tag, TagExt, TagType};
        let dir = tmp("mp3");
        for (rate, channels) in [(44_100u32, 2u16), (48_000, 1)] {
            let input = sine(rate, 1.3, 440.0, channels as usize);
            let wav = dir.join(format!("{rate}.wav"));
            write_wav(&wav, rate, channels, 16, &input);
            let mut t = Tag::new(TagType::RiffInfo);
            t.set_title("Song".into());
            t.save_to_path(&wav, lofty::config::WriteOptions::default()).unwrap();
            let mp3 = dir.join(format!("{rate}.mp3"));
            let sink = Box::new(Mp3Sink::new(std::fs::File::create(&mp3).unwrap(), rate, channels, 192).unwrap());
            assert!(transcode(AudioReader::open(&wav).unwrap(), rate, channels, sink, &mut |_| {}, &|| false).unwrap());
            copy_tags(&wav, &mp3, AudioFormat::Mp3).unwrap();
            let (back, r, c) = decode_all(&mp3);
            assert_eq!((r, c), (rate, channels));
            assert_eq!(back.len(), input.len(), "{rate} Hz: the same number of samples");
            let middle = input.len() / 4..input.len() * 3 / 4;
            let wrong: Vec<f32> = middle.clone().map(|i| back[i] - input[i]).collect();
            assert!(rms(&wrong) < rms(&input[middle]) / 100.0, "{rate} Hz: {} off", rms(&wrong));
            let read = lofty::read_from_path(&mp3).unwrap();
            assert_eq!(read.primary_tag().expect("a tag").title().as_deref(), Some("Song"));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn mp3_takes_samples_past_full_scale_and_what_is_no_number() {
        let mut file = Cursor::new(Vec::new());
        let mut s = Mp3Sink::new(&mut file, 44_100, 1, 128).unwrap();
        s.write(&[3.0, -3.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY].repeat(2000)).unwrap();
        Box::new(s).finish().unwrap();
        assert!(file.into_inner().len() > 1000);
        assert!(Mp3Sink::new(Cursor::new(Vec::new()), 22_050, 2, 128).is_err(), "a rate MP3 lacks is the caller's to change");
    }

    #[test]
    fn a_changed_rate_and_channel_count_reach_the_result() {
        let dir = tmp("rate");
        let wav = dir.join("a.wav");
        write_wav(&wav, 48_000, 2, 16, &sine(48_000, 1.0, 500.0, 2));
        let out = dir.join("b.wav");
        let sink = Box::new(WavSink::new(std::fs::File::create(&out).unwrap(), 22_050, 1, 16).unwrap());
        assert!(transcode(AudioReader::open(&wav).unwrap(), 22_050, 1, sink, &mut |_| {}, &|| false).unwrap());
        let (b, rate, ch) = decode_all(&out);
        assert_eq!((rate, ch), (22_050, 1));
        assert!((b.len() as i64 - 22_050).abs() <= 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Two recordings put one after the other are one Ogg file, which is how a web radio's is made.
    #[test]
    fn a_joined_ogg_is_read_to_its_end() {
        // (a tenth of a second of a tone each, made with ffmpeg: Opus in mono and in stereo, and Vorbis at 24000 Hz)
        let mono = include_bytes!("../tests/data/tone.opus").as_slice();
        let stereo = include_bytes!("../tests/data/tone-stereo.opus").as_slice();
        let slow = include_bytes!("../tests/data/tone-24k.ogg").as_slice();
        let dir = tmp("joined");
        let read = |parts: &[&[u8]]| {
            let p = dir.join("joined.ogg");
            std::fs::write(&p, parts.concat()).unwrap();
            let (samples, rate, channels) = decode_all(&p);
            (samples.len() / channels as usize, rate, channels, rms(&samples[samples.len() * 3 / 4..]))
        };
        let (one, ..) = read(&[mono]);
        assert!(one >= 4800, "{one}");
        let (three, rate, channels, _) = read(&[mono, mono, mono]);
        assert_eq!((three, rate, channels), (3 * one, 48000, 1));
        // a later recording with other channels takes the first one's
        let (two, ..) = read(&[stereo]);
        for (parts, wanted) in [([mono, stereo], 1), ([stereo, mono], 2)] {
            let (frames, rate, channels, loud) = read(&parts);
            assert_eq!((frames, rate, channels), (one + two, 48000, wanted));
            assert!(loud > 0.02, "the second recording is heard: {loud}");
        }
        // and one at another rate is as long as before, not half or twice that
        let (own, own_rate, ..) = read(&[slow]);
        assert_eq!(own_rate, 24000);
        let (frames, rate, ..) = read(&[mono, slow, mono]);
        assert_eq!(rate, 48000);
        assert!(frames.abs_diff(2 * one + 2 * own) <= 2, "{frames} for {one} + 2 * {own} + {one}");
        let (frames, rate, ..) = read(&[slow, mono]);
        assert_eq!(rate, 24000);
        assert!(frames.abs_diff(own + one / 2) <= 2, "{frames} for {own} + {one} / 2");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_joined_vorbis_is_read_to_its_end() {
        // (a tenth of a second of a tone each, made with ffmpeg: 24000 Hz in mono and 16000 Hz in stereo)
        let one = include_bytes!("../tests/data/tone-24k.ogg").as_slice();
        let other = include_bytes!("../tests/data/tone-16k-stereo.ogg").as_slice();
        let dir = tmp("joined-vorbis");
        let read = |parts: &[&[u8]]| {
            let p = dir.join("joined.ogg");
            std::fs::write(&p, parts.concat()).unwrap();
            let (samples, rate, channels) = decode_all(&p);
            (samples.len() / channels as usize, rate, channels)
        };
        let (single, ..) = read(&[one]);
        assert!(single >= 2000, "{single}");
        assert_eq!(read(&[one, one, one]), (3 * single, 24000, 1));
        // a part with other channels and another rate, both at once, takes the first one's
        let (own, ..) = read(&[other]);
        let (frames, rate, channels) = read(&[one, other, one]);
        assert_eq!((rate, channels), (24000, 1));
        assert!(frames.abs_diff(2 * single + own * 3 / 2) <= 2, "{frames} for 2 * {single} + {own} * 3 / 2");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_cancel_stops_the_work() {
        let dir = tmp("cancel");
        let wav = dir.join("a.wav");
        write_wav(&wav, 44_100, 2, 16, &sine(44_100, 1.0, 500.0, 2));
        let sink = Box::new(WavSink::new(Cursor::new(Vec::new()), 44_100, 2, 16).unwrap());
        assert!(!transcode(AudioReader::open(&wav).unwrap(), 44_100, 2, sink, &mut |_| {}, &|| true).unwrap());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn what_is_no_audio_is_said_and_never_a_panic() {
        let dir = tmp("junk");
        for (name, bytes) in [("a.mp3", b"this is not music at all".to_vec()), ("b.flac", vec![0u8; 500]), ("c.wav", b"RIFF".to_vec()), ("d.ogg", vec![7u8; 10_000]), ("e.m4a", Vec::new())] {
            let p = dir.join(name);
            std::fs::write(&p, bytes).unwrap();
            assert!(AudioReader::open(&p).is_err(), "{name}");
        }
        assert!(AudioReader::open(&dir.join("missing.wav")).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tags_go_across_formats() {
        use lofty::file::TaggedFileExt;
        use lofty::tag::{Accessor, Tag, TagExt, TagType};
        let dir = tmp("tags");
        let wav = dir.join("a.wav");
        write_wav(&wav, 44_100, 2, 16, &sine(44_100, 0.5, 440.0, 2));
        let mut t = Tag::new(TagType::RiffInfo);
        t.set_title("Song".into());
        t.set_artist("Artist".into());
        t.save_to_path(&wav, lofty::config::WriteOptions::default()).unwrap();
        let flac = dir.join("a.flac");
        let sink = Box::new(FlacSink::new(std::fs::File::create(&flac).unwrap(), 44_100, 2, 16).unwrap());
        transcode(AudioReader::open(&wav).unwrap(), 44_100, 2, sink, &mut |_| {}, &|| false).unwrap();
        copy_tags(&wav, &flac, AudioFormat::Flac).unwrap();
        let read = lofty::read_from_path(&flac).unwrap();
        let tag = read.primary_tag().expect("a tag");
        assert_eq!((tag.title().as_deref(), tag.artist().as_deref()), (Some("Song"), Some("Artist")));
        // the sound is still all there after the tag was written
        assert!(decode_all(&flac).0.len() > 40_000);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn flac_encodes_short_tail_blocks_and_rejects_bad_rates() {
        for (rate, ch, bits) in [
            (0, 2, 16),
            (700_000, 2, 16),
            (44_100, 0, 16),
            (44_100, 9, 16),
            (44_100, 2, 8),
        ] {
            assert!(
                FlacSink::new(Cursor::new(Vec::new()), rate, ch, bits).is_err(),
                "({rate}, {ch}, {bits})"
            );
        }

        let dir = tmp("flac-tail");
        for frames in [1usize, 15, FLAC_BLOCK + 1, FLAC_BLOCK * 2 + 15] {
            let input: Vec<f32> = (0..frames * 2)
                .map(|i| ((i as f32 * 0.137).sin() * 0.75).clamp(-1.0, 1.0))
                .collect();
            let wav = dir.join(format!("in_{frames}.wav"));
            let flac = dir.join(format!("out_{frames}.flac"));
            write_wav(&wav, 48_000, 2, 16, &input);
            let sink = Box::new(
                FlacSink::new(std::fs::File::create(&flac).unwrap(), 48_000, 2, 16).unwrap(),
            );
            assert!(
                transcode(
                    AudioReader::open(&wav).unwrap(),
                    48_000,
                    2,
                    sink,
                    &mut |_| {},
                    &|| false,
                )
                .unwrap()
            );
            let (expected, er, ec) = decode_all(&wav);
            let (actual, ar, ac) = decode_all(&flac);
            assert_eq!((ar, ac), (er, ec));
            assert_eq!(actual.len(), frames * 2, "frame count for {frames}");
            assert!(
                actual == expected,
                "bit-exact round-trip for {frames} frames"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
