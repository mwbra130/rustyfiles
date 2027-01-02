//! Our MP3 encoder: MPEG-1 Audio Layer III (ISO/IEC 11172-3), written from the standard. The MP3 patents ran out in 2017; there
//! was no pure Rust encoder to take.
//!
//! A granule (576 samples of a channel) goes:
//! * through the polyphase analysis filterbank (32 subbands), then the MDCT of each subband: a long block (18 lines a subband),
//!   or three short ones (6 lines each) where a sharp attack comes, so the noise of the attack does not run ahead of it
//!   (pre-echo); start and stop blocks lead into them and out;
//! * through a psychoacoustic model: the energy of each scalefactor band, spread to its neighbours along the Bark scale, lowered
//!   more for a tone than for a noise, never under the threshold of hearing. That is the noise each band hides;
//! * into the quantizer: each band's scalefactor sets its step so its noise stays under what it hides; the global gain then
//!   takes all bands coarser together (noise rising over what is hidden by the same amount everywhere) only if the bits run
//!   short, and finer when bits are left over;
//! * into a frame: a bit reservoir lends a hard granule what easy ones left (up to 511 bytes, as the standard allows); a frame
//!   is written as mid and side instead of left and right where that takes fewer bits; each region's Huffman table is the one
//!   that takes the fewest.
//!
//! Constant bit rate; 32, 44.1 and 48 kHz (the MPEG-1 rates), mono or stereo. The first frame is an "Info" header: the number of
//! frames, so players show the exact length and seek in one step, and a LAME extension with the encoder's delay and padding, so
//! they cut the silence every MP3 decodes with ahead of the sound (1057 samples, 24 ms at 44.1 kHz: one granule of the MDCT and
//! the two filterbanks) and the tail of the last frame, and give back exactly the samples that were encoded.

use std::collections::VecDeque;
use std::f64::consts::{FRAC_1_SQRT_2, PI};
use std::sync::OnceLock;

use anyhow::{bail, ensure};

use crate::mp3_tables::{LINBITS, QUAD_A_CODES, QUAD_A_LENS, SYNTHESIS_D, pair_table};

/// The sample rates MP3 has (MPEG-1), by their header index.
pub const RATES: [u32; 3] = [44_100, 48_000, 32_000];
/// Layer III bit rates in kbit/s, by their header index (0 is "free format", not used).
const BITRATES: [u32; 15] = [0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320];
/// The scalefactor bands of long blocks (Table B.8), by rate index, in lines of the granule (576).
const SFB_LONG: [[usize; 23]; 3] = [
    [0, 4, 8, 12, 16, 20, 24, 30, 36, 44, 52, 62, 74, 90, 110, 134, 162, 196, 238, 288, 342, 418, 576],
    [0, 4, 8, 12, 16, 20, 24, 30, 36, 42, 50, 60, 72, 88, 106, 128, 156, 190, 230, 276, 330, 384, 576],
    [0, 4, 8, 12, 16, 20, 24, 30, 36, 44, 54, 66, 82, 102, 126, 156, 194, 240, 296, 364, 448, 550, 576],
];
/// The scalefactor bands of short blocks (Table B.8), by rate index, in lines of one short window (192).
const SFB_SHORT: [[usize; 14]; 3] = [
    [0, 4, 8, 12, 16, 22, 30, 40, 52, 66, 84, 106, 136, 192],
    [0, 4, 8, 12, 16, 22, 28, 38, 50, 64, 80, 100, 126, 192],
    [0, 4, 8, 12, 16, 22, 30, 42, 58, 78, 104, 138, 180, 192],
];
/// Samples a channel in a granule, and a frame holds two granules.
const GRANULE: usize = 576;
const FRAME: usize = 2 * GRANULE;
/// The largest value Huffman tables can write (15, plus 13 extra bits).
const MAX_VALUE: usize = 15 + (1 << 13) - 1;
/// The alias reduction coefficients c[i] (Table B.9).
const ALIAS_C: [f64; 8] = [-0.6, -0.535, -0.33, -0.185, -0.095, -0.041, -0.0142, -0.0037];
/// The bit widths of the scalefactors by `scalefac_compress`: (the first bands', the last bands').
const SLEN: [(u32, u32); 16] = [(0, 0), (0, 1), (0, 2), (0, 3), (3, 0), (1, 1), (1, 2), (1, 3), (2, 1), (2, 2), (2, 3), (3, 1), (3, 2), (3, 3), (4, 2), (4, 3)];
/// Block types, as the side information writes them.
const LONG: u8 = 0;
const START: u8 = 1;
const SHORT: u8 = 2;
const STOP: u8 = 3;
/// An attack: a third of a granule (above the lowest subband) with ten times the energy of any of the three thirds before it,
/// and above near silence.
const ATTACK_RATIO: f64 = 10.0;
const ATTACK_FLOOR: f64 = 2e-5;
/// The loudness a full-scale sine is taken to play at, for the threshold of hearing (dB SPL), and that sine's energy in the lines
/// of a granule (long blocks) or of one short window.
const FULL_SCALE_DB: f64 = 96.0;
const FULL_SCALE_ENERGY: f64 = 1.0;
/// The bits one granule of one channel can take (part2_3_length has 12 bits).
const MAX_UNIT_BITS: usize = 4095;
/// The encoder string of the LAME extension in the Info frame. Decoders read the extension's delay and padding only when this
/// string starts with "LAME", "Lavf" or "Lavc": measured with symphonia 0.5.5 (which our player uses through FilmCraft) and with
/// ffmpeg. Under any other name both ignore the tag and keep the 1,057 samples of silence. Besides the delay and padding, the
/// extension holds only the music length and the music CRC, as ffmpeg's own MP3 writer does, and the tag CRC: every other field
/// is zero, which decoders take as unknown (no bit rate mode or bit rate, no lowpass, no ReplayGain, no preset).
const TAG_ENCODER: &[u8; 9] = b"LAMErusty";
/// Our delay as the LAME extension counts it: the decoder adds the 529 samples of its own synthesis filterbank to it.
const ENCODER_DELAY: u64 = 528;
/// The Info frame after the side information: "Info", its flags, the number of frames and of bytes, a seek table of 100 entries
/// and a quality; then the 36 bytes of the LAME extension.
const INFO_LEN: usize = 4 + 4 + 4 + 4 + 100 + 4;
const LAME_LEN: usize = 36;

/// The bit rate the encoder uses for `kbps`: the nearest offered, the lower of two as near.
pub(crate) fn bitrate_index(kbps: u32) -> usize {
    (1..BITRATES.len()).min_by_key(|&i| BITRATES[i].abs_diff(kbps)).unwrap_or(1)
}

/// The psychoacoustic model of one kind of block: how much noise each scalefactor band hides.
struct Model {
    edges: Vec<usize>,
    /// `spread[b * n + j]`: the share of band j's energy that masks band b (Schroeder's spreading function along the Bark scale:
    /// about 25 dB a Bark down in frequency, 10 dB a Bark up).
    spread: Vec<f64>,
    /// The noise energy at the threshold of hearing in each band (at its most sensitive line).
    ath: Vec<f64>,
    /// The centre of each band on the Bark scale.
    bark: Vec<f64>,
}

impl Model {
    fn new(edges: &[usize], rate: u32) -> Self {
        let lines = edges[edges.len() - 1] as f64;
        let hz = |line: f64| line * f64::from(rate) / 2.0 / lines;
        let bark = |f: f64| 13.0 * (0.00076 * f).atan() + 3.5 * (f / 7500.0).powi(2).atan();
        let n = edges.len() - 1;
        let centre: Vec<f64> = (0..n).map(|b| bark(hz((edges[b] + edges[b + 1]) as f64 / 2.0))).collect();
        let mut spread = vec![0.0; n * n];
        for b in 0..n {
            for j in 0..n {
                let dz = centre[b] - centre[j] + 0.474;
                let db = 15.81 + 7.5 * dz - 17.5 * (1.0 + dz * dz).sqrt();
                spread[b * n + j] = if db < -60.0 { 0.0 } else { 10f64.powf(db / 10.0) };
            }
        }
        let ath = (0..n).map(|b| (edges[b]..edges[b + 1]).map(|i| hearing(hz(i as f64 + 0.5))).fold(f64::MAX, f64::min)).collect();
        Self { edges: edges.to_vec(), spread, ath, bark: centre }
    }

    /// The noise each band of `spectrum` hides by masking alone: `out[b]`.
    fn masking(&self, spectrum: &[f64], out: &mut [f64]) {
        let n = self.edges.len() - 1;
        let mut weighted = [0.0f64; 22];
        for (b, w) in weighted.iter_mut().enumerate().take(n) {
            let lines = &spectrum[self.edges[b]..self.edges[b + 1]];
            let energy: f64 = lines.iter().map(|x| x * x).sum();
            if energy <= 0.0 {
                continue;
            }
            // how tonal the band is, from its spectral flatness (a noise's lines are about as strong as one another, a tone's are
            // not): a noise hides noise 8 dB under it, a tone only 18 dB under it
            let mean = energy / lines.len() as f64;
            let log_mean = lines.iter().map(|x| (x * x + mean * 1e-6).ln()).sum::<f64>() / lines.len() as f64;
            let flatness_db = 10.0 * (log_mean.exp() / mean).log10();
            let tonality = ((-flatness_db - 6.0) / 15.0).clamp(0.0, 1.0);
            // and at the low end, where the ear is sharpest and a band is a few lines wide (too few for the flatness to tell a
            // tone), at least 30 dB under it, 2.4 dB less a Bark up from 4 Bark (400 Hz) to none at 16 (3.4 kHz)
            let low = 30.0 - 2.4 * (self.bark[b] - 4.0).max(0.0);
            *w = energy * 10f64.powf(-(8.0 + 10.0 * tonality).max(low) / 10.0);
        }
        for (b, o) in out.iter_mut().enumerate().take(n) {
            *o = self.spread[b * n..(b + 1) * n].iter().zip(&weighted).map(|(s, w)| s * w).sum();
        }
    }
}

/// The threshold of hearing at `hz` (Terhardt's curve), as the energy of our lines.
fn hearing(hz: f64) -> f64 {
    let k = hz.max(20.0) / 1000.0;
    let db = 3.64 * k.powf(-0.8) - 6.5 * (-0.6 * (k - 3.3).powi(2)).exp() + 1e-3 * k.powi(4);
    10f64.powf((db - FULL_SCALE_DB) / 10.0) * FULL_SCALE_ENERGY
}

/// A scalefactor band of a granule, in the order its lines are written (a short block has one a band and window).
#[derive(Clone, Copy)]
struct Segment {
    start: usize,
    end: usize,
    /// Its scalefactor (by index in [`Steps::sf`]); the top band has none.
    sf: Option<usize>,
    /// Its short window (whose subblock gain it takes); 0 in a long block.
    window: usize,
    /// Whether its scalefactor is of the second width (`slen2`).
    slen2: bool,
}

/// The fixed numbers of the filterbank, the MDCT and the model.
struct Tables {
    /// The analysis window C[i] = D[i] / 32.
    window: [f64; 512],
    /// M[k][i] = cos((2k + 1)(i - 16) pi / 64).
    matrix: [[f64; 64]; 32],
    /// The MDCTs without their windows, scaled so that the decoder's inverse gives the samples back at their level:
    /// `long_cos[k][n]`, `short_cos[k][n]`.
    long_cos: [[f64; 36]; 18],
    short_cos: [[f64; 12]; 6],
    /// The windows of long blocks by type (the short type's is not used), and of a short block.
    windows: [[f64; 36]; 4],
    short_window: [f64; 12],
    alias_cs: [f64; 8],
    alias_ca: [f64; 8],
    /// i^(4/3), the decoder's requantization, for every value the tables can write.
    pow43: Vec<f64>,
    long: Model,
    short: Model,
    /// The bands of a long and of a short granule.
    long_segments: Vec<Segment>,
    short_segments: Vec<Segment>,
    /// Where each line of a short granule, in the order it is written (band by band, window by window), is in the MDCT's order.
    short_order: Vec<usize>,
    sfb: &'static [usize; 23],
}

impl Tables {
    fn new(rate_index: usize) -> Box<Self> {
        let rate = RATES[rate_index];
        let long_sine = |n: usize| (PI / 36.0 * (n as f64 + 0.5)).sin();
        let short_sine = |n: usize| (PI / 12.0 * (n as f64 + 0.5)).sin();
        let mut window = [0.0; 512];
        for (w, d) in window.iter_mut().zip(SYNTHESIS_D) {
            *w = d / 32.0;
        }
        let mut matrix = [[0.0; 64]; 32];
        for (k, row) in matrix.iter_mut().enumerate() {
            for (i, m) in row.iter_mut().enumerate() {
                *m = ((2 * k + 1) as f64 * (i as f64 - 16.0) * PI / 64.0).cos();
            }
        }
        let mut long_cos = [[0.0; 36]; 18];
        for (k, row) in long_cos.iter_mut().enumerate() {
            for (n, c) in row.iter_mut().enumerate() {
                *c = (PI / 72.0 * (2 * n + 19) as f64 * (2 * k + 1) as f64).cos() / 9.0;
            }
        }
        let mut short_cos = [[0.0; 12]; 6];
        for (k, row) in short_cos.iter_mut().enumerate() {
            for (n, c) in row.iter_mut().enumerate() {
                *c = (PI / 24.0 * (2 * n + 7) as f64 * (2 * k + 1) as f64).cos() / 3.0;
            }
        }
        let mut windows = [[0.0; 36]; 4];
        for n in 0..36 {
            windows[LONG as usize][n] = long_sine(n);
            windows[START as usize][n] = match n {
                0..18 => long_sine(n),
                18..24 => 1.0,
                24..30 => short_sine(n - 18),
                _ => 0.0,
            };
            windows[STOP as usize][n] = match n {
                0..6 => 0.0,
                6..12 => short_sine(n - 6),
                12..18 => 1.0,
                _ => long_sine(n),
            };
        }
        let short_window = std::array::from_fn(short_sine);
        let (mut alias_cs, mut alias_ca) = ([0.0; 8], [0.0; 8]);
        for (i, c) in ALIAS_C.iter().enumerate() {
            let d = (1.0 + c * c).sqrt();
            alias_cs[i] = 1.0 / d;
            alias_ca[i] = c / d;
        }
        let sfb = &SFB_LONG[rate_index];
        let sfs = &SFB_SHORT[rate_index];
        let long_segments = (0..22).map(|b| Segment { start: sfb[b], end: sfb[b + 1], sf: (b < 21).then_some(b), window: 0, slen2: b >= 11 }).collect();
        let (mut short_segments, mut short_order) = (Vec::new(), Vec::new());
        for b in 0..13 {
            let width = sfs[b + 1] - sfs[b];
            for w in 0..3 {
                let start = 3 * sfs[b] + w * width;
                short_segments.push(Segment { start, end: start + width, sf: (b < 12).then_some(b * 3 + w), window: w, slen2: b >= 6 });
                // (line j of window w is at 3j + w in the MDCT's order: six lines a subband, the windows interleaved)
                short_order.extend((sfs[b]..sfs[b + 1]).map(|j| 3 * j + w));
            }
        }
        Box::new(Tables {
            window,
            matrix,
            long_cos,
            short_cos,
            windows,
            short_window,
            alias_cs,
            alias_ca,
            pow43: (0..=MAX_VALUE).map(|i| (i as f64).powf(4.0 / 3.0)).collect(),
            long: Model::new(sfb, rate),
            short: Model::new(sfs, rate),
            long_segments,
            short_segments,
            short_order,
            sfb,
        })
    }
}

impl Tables {
    /// The tables for a rate, built once and shared by every encoder of the run. They are only ever read.
    /// Three rates at most are held, each well under a megabyte.
    fn shared(rate_index: usize) -> &'static Tables {
        static TABLES: [OnceLock<Box<Tables>>; 3] = [OnceLock::new(), OnceLock::new(), OnceLock::new()];
        TABLES[rate_index].get_or_init(|| Tables::new(rate_index))
    }
}

/// One channel's running state.
struct Channel {
    /// The filterbank's last 512 samples; X[0] is the newest.
    fifo: [f64; 512],
    /// The subbands of the granule before the next one to write (the MDCT spans two granules): `previous[subband][t]`.
    previous: [[f64; 18]; 32],
    /// The energy of the last three thirds of a granule, above the lowest subband (to find attacks).
    thirds: [f64; 3],
    /// What the last long granule's bands hid (the next may hide at most twice as much: see [`Mp3Encoder::unit`]).
    last_masking: [f64; 22],
}

impl Channel {
    /// Whether the granule of `subbands` holds an attack, after the granules before it.
    fn attack(&mut self, subbands: &[[f64; 18]; 32]) -> bool {
        let mut e = [0.0; 6];
        e[..3].copy_from_slice(&self.thirds);
        for (j, third) in e[3..].iter_mut().enumerate() {
            *third = subbands[1..].iter().map(|s| s[6 * j..6 * j + 6].iter().map(|v| v * v).sum::<f64>()).sum();
        }
        self.thirds.copy_from_slice(&e[3..]);
        (3..6).any(|j| e[j] > ATTACK_FLOOR && e[j] > ATTACK_RATIO * e[j - 3..j].iter().copied().fold(0.0, f64::max))
    }
}

/// A granule through the filterbank, waiting to be written: its subbands, one set a channel, and whether it holds an attack.
struct Block {
    subbands: Vec<[[f64; 18]; 32]>,
    attack: bool,
}

/// One granule of one channel, ready to quantize.
struct Unit {
    block: u8,
    /// The lines, in the order they are written (a short block's band by band, then window by window).
    x: [f64; GRANULE],
    /// The noise each segment hides.
    xmin: [f64; 39],
}

/// How a granule's bands are stepped: scalefactors, subblock gains, and the bits the scalefactors take.
#[derive(Clone, Copy)]
struct Steps {
    sf: [u8; 39],
    sbg: [u8; 3],
    /// Scalefactors in steps of 2 (3 dB of amplitude) rather than of 1.4.
    scale: bool,
    compress: u32,
    part2: u32,
    /// The bands written as zeros: all of their sound is under the threshold of hearing (the highest frequencies, most of the
    /// time), so that bits left over go to the bands that are heard.
    silent: [bool; 39],
}

const NO_STEPS: Steps = Steps { sf: [0; 39], sbg: [0; 3], scale: false, compress: 0, part2: 0, silent: [false; 39] };

/// What one granule of one channel is written as.
struct Coded {
    block: u8,
    gain: u32,
    steps: Steps,
    ix: [u32; GRANULE],
    plan: Plan,
}

/// An MP3 encoder: samples in with [`Mp3Encoder::encode`], the stream out as it becomes final, then [`Mp3Encoder::finish`], and
/// [`Mp3Encoder::info`] to write over the stream's start. The stream itself is never held whole.
pub struct Mp3Encoder {
    channels: usize,
    rate_index: usize,
    bitrate_index: usize,
    t: &'static Tables,
    state: Vec<Channel>,
    /// Samples not yet through the filterbank, one list a channel, and how many were given in all.
    pending: Vec<Vec<f32>>,
    taken: u64,
    /// The samples given before [`Self::finish`] added its silence (the padding of the LAME extension counts from there).
    samples: u64,
    /// The length of the Info frame.
    info_len: usize,
    /// The checksum of the stream given out so far, the Info frame aside (the music CRC of the LAME extension).
    music_crc: u16,
    /// Granules through the filterbank and not yet written: a granule's block type depends on an attack in the next one.
    ahead: VecDeque<Block>,
    /// The block type of the last granule written.
    last_type: u8,
    /// The share of a byte the frames so far are short of their exact average length (decides the padding byte).
    padding_rest: u64,
    /// The bytes of the reservoir (data of the next frame that earlier frames carry), and how many it may hold.
    resv: usize,
    resv_max: usize,
    out: Output,
    /// Frames written, the Info frame aside.
    frames: u32,
}

impl Mp3Encoder {
    /// An encoder for `channels` (1 or 2) at `rate` (one of [`RATES`]); `kbps` is the bit rate of the whole stream (the nearest
    /// offered is used).
    pub fn new(rate: u32, channels: usize, kbps: u32) -> anyhow::Result<Self> {
        let Some(rate_index) = RATES.iter().position(|&r| r == rate) else {
            bail!("MP3 takes 32, 44.1 or 48 kHz, not {rate} Hz");
        };
        ensure!(matches!(channels, 1 | 2), "MP3 takes mono or stereo sound, not {channels} channels: FLAC or WAV keeps them");
        let bitrate_index = bitrate_index(kbps);
        let frame_bits = 144_000 * BITRATES[bitrate_index] as usize / rate as usize * 8;
        // the decoder's buffer the standard sets: 7680 bits, a frame included (320 kbit/s frames are given more, as decoders do)
        let buffer: usize = if BITRATES[bitrate_index] == 320 { 8 * 1440 } else { 7680 };
        let mut e = Self {
            channels,
            rate_index,
            bitrate_index,
            t: Tables::shared(rate_index),
            state: (0..channels).map(|_| Channel { fifo: [0.0; 512], previous: [[0.0; 18]; 32], thirds: [0.0; 3], last_masking: [f64::MAX; 22] }).collect(),
            pending: vec![Vec::new(); channels],
            taken: 0,
            samples: 0,
            info_len: 0,
            music_crc: 0,
            ahead: VecDeque::new(),
            last_type: LONG,
            padding_rest: 0,
            resv: 0,
            resv_max: buffer.saturating_sub(frame_bits).min(4088) / 8,
            out: Output { bytes: Vec::new(), base: 0, parts: VecDeque::new() },
            frames: 0,
        };
        e.out.bytes = e.info_frame();
        e.info_len = e.out.bytes.len();
        Ok(e)
    }

    /// The bit rate actually written, in kbit/s.
    #[cfg(test)]
    pub(crate) fn kbps(&self) -> u32 {
        BITRATES[self.bitrate_index]
    }

    /// The next samples (one slice a channel, all of the same length, -1 to 1); gives the bytes of the stream that are final.
    pub fn encode(&mut self, planar: &[&[f32]]) -> Vec<u8> {
        for (pending, samples) in self.pending.iter_mut().zip(planar) {
            pending.extend_from_slice(samples);
        }
        self.taken += planar.first().map_or(0, |s| s.len()) as u64;
        let mut at = 0;
        while self.pending[0].len() - at >= GRANULE {
            self.analyse(at);
            at += GRANULE;
        }
        for pending in &mut self.pending {
            pending.drain(..at);
        }
        while self.ahead.len() >= 3 {
            self.frame();
        }
        self.give(self.resv)
    }

    /// The bytes of the stream that are final when its last `keep` bytes of data are not, added to the music CRC.
    fn give(&mut self, keep: usize) -> Vec<u8> {
        let from = self.out.base;
        let bytes = self.out.release(keep);
        let info = self.info_len.saturating_sub(from).min(bytes.len());
        self.music_crc = crc16(self.music_crc, &bytes[info..]);
        bytes
    }

    /// The rest of the stream: what is left, then silence through the filterbanks' and the MDCT's delay so the end is heard whole.
    pub fn finish(&mut self) -> Vec<u8> {
        self.samples = self.taken;
        // to the end of a frame, one frame more for the delay, and a granule more to look ahead into
        let total = self.taken.div_ceil(FRAME as u64) * FRAME as u64 + (FRAME + GRANULE) as u64;
        let silence = vec![0.0f32; (total - self.taken) as usize];
        let refs: Vec<&[f32]> = (0..self.channels).map(|_| silence.as_slice()).collect();
        let mut out = self.encode(&refs);
        out.extend(self.give(0));
        out
    }

    /// The Info frame as it is known once [`Self::finish`] is done, to be written over the one the stream starts with (of the same
    /// length): with the number of frames and of bytes, and in the LAME extension the padding, the music length and the two
    /// checksums.
    pub fn info(&self) -> Vec<u8> {
        let mut file = self.info_frame();
        let at = 4 + self.side_len();
        // (everything has been given out: where the next byte would go is the length)
        let len = u32::try_from(self.out.base).unwrap_or(u32::MAX);
        file[at + 8..at + 12].copy_from_slice(&self.frames.to_be_bytes());
        file[at + 12..at + 16].copy_from_slice(&len.to_be_bytes());
        let lame = at + INFO_LEN;
        // the delay, then what the frames hold beyond the samples given: 12 bits each
        let padding = (u64::from(self.frames) * FRAME as u64).saturating_sub(ENCODER_DELAY + self.samples).min(4095);
        let trim = ((ENCODER_DELAY as u32) << 12) | padding as u32;
        file[lame + 21..lame + 24].copy_from_slice(&trim.to_be_bytes()[1..]);
        file[lame + 28..lame + 32].copy_from_slice(&len.to_be_bytes());
        file[lame + 32..lame + 34].copy_from_slice(&self.music_crc.to_be_bytes());
        let tag = crc16(0, &file[..lame + 34]);
        file[lame + 34..lame + 36].copy_from_slice(&tag.to_be_bytes());
        file
    }

    fn side_len(&self) -> usize {
        if self.channels == 1 { 17 } else { 32 }
    }

    /// The first frame: an Info header in place of sound (its side information all zeros), filled in by [`Self::info`]. At the
    /// stream's bit rate, or the lowest above it with room for the header (below 64 kbit/s, which only the command line asks for).
    fn info_frame(&self) -> Vec<u8> {
        let at = 4 + self.side_len();
        let len_at = |b: usize| 144_000 * BITRATES[b] as usize / RATES[self.rate_index] as usize;
        let bitrate = (self.bitrate_index..BITRATES.len()).find(|&b| len_at(b) >= at + INFO_LEN + LAME_LEN).unwrap_or(BITRATES.len() - 1);
        let mut w = BitWriter::default();
        self.header(&mut w, bitrate, false, false);
        let mut frame = w.into_bytes();
        frame.resize(at, 0);
        frame.extend_from_slice(b"Info");
        // the number of frames and of bytes (filled in at the end), the seek table, the quality
        frame.extend_from_slice(&0x0Fu32.to_be_bytes());
        frame.resize(at + 16, 0);
        // (constant bit rate: i % of the time is i % of the bytes)
        frame.extend((0..100).map(|i| (i * 256 / 100) as u8));
        frame.resize(at + INFO_LEN, 0);
        // the LAME extension: our encoder string, then zeros (see TAG_ENCODER); what is filled in at the end is left at zero
        frame.extend_from_slice(TAG_ENCODER);
        frame.resize(len_at(bitrate), 0);
        frame
    }

    fn header(&self, w: &mut BitWriter, bitrate: usize, padding: bool, mid_side: bool) {
        // sync, MPEG-1, Layer III, no CRC; the rates, padding, no private bit
        w.put(0xFFFB, 16);
        w.put(bitrate as u32, 4);
        w.put(self.rate_index as u32, 2);
        w.put(u32::from(padding), 1);
        w.put(0, 1);
        // mono, or joint stereo: mid and side or left and right, frame by frame (no intensity stereo)
        w.put(if self.channels == 1 { 3 } else { 1 }, 2);
        w.put(if mid_side { 2 } else { 0 }, 2);
        // not copyrighted, original, no emphasis
        w.put(0, 1);
        w.put(1, 1);
        w.put(0, 2);
    }

    /// The length of the next frame and whether it is the padded one.
    fn next_size(&mut self) -> (usize, bool) {
        let rate = u64::from(RATES[self.rate_index]);
        let per_frame = 144_000 * u64::from(BITRATES[self.bitrate_index]);
        let mut bytes = (per_frame / rate) as usize;
        self.padding_rest += per_frame % rate;
        let padding = self.padding_rest >= rate;
        if padding {
            self.padding_rest -= rate;
            bytes += 1;
        }
        (bytes, padding)
    }

    /// The granule at `at` of the pending samples through the filterbank.
    fn analyse(&mut self, at: usize) {
        let mut subbands = Vec::with_capacity(self.channels);
        let mut attack = false;
        for ch in 0..self.channels {
            let mut samples = [0.0f32; GRANULE];
            samples.copy_from_slice(&self.pending[ch][at..at + GRANULE]);
            let s = self.filterbank(ch, &samples);
            attack |= self.state[ch].attack(&s);
            subbands.push(s);
        }
        self.ahead.push_back(Block { subbands, attack });
    }

    /// 18 times 32 samples of `ch` through the polyphase filterbank: `subbands[subband][t]`.
    fn filterbank(&mut self, ch: usize, samples: &[f32; GRANULE]) -> [[f64; 18]; 32] {
        let t = self.t;
        let state = &mut self.state[ch];
        let mut subbands = [[0.0f64; 18]; 32];
        for (time, block) in samples.as_chunks::<32>().0.iter().enumerate() {
            state.fifo.copy_within(0..480, 32);
            for (i, s) in block.iter().enumerate() {
                state.fifo[31 - i] = f64::from(*s);
            }
            let mut y = [0.0f64; 64];
            for (i, yi) in y.iter_mut().enumerate() {
                *yi = (0..8).map(|j| t.window[i + 64 * j] * state.fifo[i + 64 * j]).sum();
            }
            for (k, row) in t.matrix.iter().enumerate() {
                let s: f64 = row.iter().zip(&y).map(|(m, v)| m * v).sum();
                // (the odd subbands are mirrored at odd times: undone here, before the MDCT)
                subbands[k][time] = if k % 2 == 1 && time % 2 == 1 { -s } else { s };
            }
        }
        subbands
    }

    /// The 576 lines of a granule of `ch` in the MDCT's order (subband by subband; a short block's three windows interleaved).
    fn spectrum(&mut self, ch: usize, subbands: &[[f64; 18]; 32], block: u8) -> [f64; GRANULE] {
        let t = self.t;
        let state = &mut self.state[ch];
        let mut xr = [0.0f64; GRANULE];
        for (sb, out) in xr.as_chunks_mut::<18>().0.iter_mut().enumerate() {
            let mut z = [0.0f64; 36];
            z[..18].copy_from_slice(&state.previous[sb]);
            z[18..].copy_from_slice(&subbands[sb]);
            if block == SHORT {
                // three 12-point MDCTs, at 6, 12 and 18 of the 36 samples the long block would take
                for w in 0..3 {
                    let mut v = [0.0f64; 12];
                    for (n, vn) in v.iter_mut().enumerate() {
                        *vn = t.short_window[n] * z[6 + 6 * w + n];
                    }
                    for (k, row) in t.short_cos.iter().enumerate() {
                        out[3 * k + w] = row.iter().zip(&v).map(|(c, v)| c * v).sum();
                    }
                }
            } else {
                let win = &t.windows[block as usize];
                for (n, zn) in z.iter_mut().enumerate() {
                    *zn *= win[n];
                }
                for (k, row) in t.long_cos.iter().enumerate() {
                    out[k] = row.iter().zip(&z).map(|(c, v)| c * v).sum();
                }
            }
        }
        state.previous = *subbands;
        if block != SHORT {
            // the encoder's alias reduction between neighbouring subbands (the decoder undoes it; short blocks have none)
            for sb in 0..31 {
                for i in 0..8 {
                    let (up, down) = (sb * 18 + 17 - i, (sb + 1) * 18 + i);
                    let (bu, bd) = (xr[up], xr[down]);
                    xr[up] = bu * t.alias_cs[i] + bd * t.alias_ca[i];
                    xr[down] = bd * t.alias_cs[i] - bu * t.alias_ca[i];
                }
            }
        }
        xr
    }

    /// A granule of `ch` as the quantizer takes it: its lines in the order they are written, and the noise each band hides.
    fn unit(&mut self, ch: usize, lines: &[f64; GRANULE], block: u8) -> Unit {
        let t = self.t;
        let state = &mut self.state[ch];
        let mut u = Unit { block, x: [0.0; GRANULE], xmin: [0.0; 39] };
        let mut masking = [0.0f64; 22];
        if block == SHORT {
            for (x, &n) in u.x.iter_mut().zip(&t.short_order) {
                *x = lines[n];
            }
            let mut window = [0.0f64; 192];
            for w in 0..3 {
                for (j, v) in window.iter_mut().enumerate() {
                    *v = lines[3 * j + w];
                }
                t.short.masking(&window, &mut masking);
                for b in 0..13 {
                    u.xmin[b * 3 + w] = masking[b].max(t.short.ath[b]);
                }
            }
            // (the short blocks took the attack: the long granule after them is not held to what came before)
            state.last_masking = [f64::MAX; 22];
        } else {
            u.x = *lines;
            t.long.masking(lines, &mut masking);
            for b in 0..22 {
                // pre-echo control: a long block spreads its noise over its whole length, ahead of a sound that begins inside it,
                // where the silence before hides nothing; so a band hides at most twice what it hid in the granule before
                u.xmin[b] = masking[b].min(2.0 * state.last_masking[b]).max(t.long.ath[b]);
                state.last_masking[b] = masking[b];
            }
        }
        u
    }

    /// Writes the next two granules as a frame.
    fn frame(&mut self) {
        let first = self.ahead.pop_front().expect("three granules ahead");
        let second = self.ahead.pop_front().expect("three granules ahead");
        let next = self.ahead.front().is_some_and(|b| b.attack);
        let kind0 = block_type(self.last_type, first.attack, second.attack);
        let kinds = [kind0, block_type(kind0, second.attack, next)];
        self.last_type = kinds[1];
        let mut units = Vec::with_capacity(2 * self.channels);
        for (block, kind) in [(&first, kinds[0]), (&second, kinds[1])] {
            for (ch, subbands) in block.subbands.iter().enumerate() {
                let lines = self.spectrum(ch, subbands, kind);
                units.push(self.unit(ch, &lines, kind));
            }
        }
        let mid_side = self.channels == 2 && mid_side(self.t, &mut units);
        let (bytes, padding) = self.next_size();
        let part = bytes - 4 - self.side_len();
        let t = self.t;
        let fits: Vec<Fit> = units.iter().map(|u| Fit::new(t, u)).collect();
        let prepared: Vec<(i32, Steps, usize)> = fits.iter().zip(&units).map(|(f, u)| f.prepare(&u.xmin)).collect();

        // the bits of this frame: its own, and what the reservoir lends
        let (mean, resv, resv_max) = (part * 8, self.resv * 8, self.resv_max * 8);
        let avail = resv + mean;
        // what the reservoir cannot keep is spent now, or it would be lost as padding
        let spend = avail.saturating_sub(resv_max);
        // a frame may take up to 60% of a full reservoir on top of its own bits, so the next hard frames find some left
        let most = (mean + resv.min(resv_max * 6 / 10)).max(spend).min(avail);
        let total: usize = prepared.iter().map(|p| p.2.min(MAX_UNIT_BITS)).sum();
        // (bits to spare that a granule could not use, its gain moving in steps, go to the next one rather than to padding)
        let mut unused = 0;
        let coded: Vec<Coded> = fits
            .iter()
            .zip(&prepared)
            .zip(&units)
            .map(|((fit, &(gain, steps, demand)), u)| {
                let d = demand.min(MAX_UNIT_BITS);
                let allot = if total > most {
                    // short of bits: each granule gives up the same share of what it asked for
                    d * most / total
                } else if total < spend {
                    (d + (spend - total) / prepared.len() + unused).min(MAX_UNIT_BITS)
                } else {
                    d
                };
                let c = fit.settle(u.block, gain, steps, demand, allot);
                unused = allot.saturating_sub((c.plan.bits + c.steps.part2) as usize);
                c
            })
            .collect();

        let mut head = BitWriter::default();
        self.header(&mut head, self.bitrate_index, padding, mid_side);
        // side information: where the data begins in the reservoir, no private bits, no scalefactors shared between granules
        head.put(self.resv as u32, 9);
        head.put(0, if self.channels == 1 { 5 } else { 3 });
        head.put(0, 4 * self.channels as u32);
        let mut main = BitWriter::default();
        for (c, u) in coded.iter().zip(&units) {
            side_info(&mut head, c);
            scalefactors(&mut main, c);
            write(&c.ix, &u.x, &c.plan, &mut main);
        }
        debug_assert_eq!(main.len, coded.iter().map(|c| u64::from(c.plan.bits + c.steps.part2)).sum::<u64>());
        let used = main.len.div_ceil(8) as usize;
        debug_assert!(used <= self.resv + part, "a frame's data overran it");
        self.out.place(&head.into_bytes(), part, self.resv, &main.into_bytes());
        // (what the frame did not use waits for the next frames, up to what the reservoir holds; the rest is zeros)
        self.resv = (self.resv + part - used).min(self.resv_max);
        self.frames += 1;
    }
}

/// A granule's block type, from the one before and whether this granule and the next hold an attack. A short block is led into
/// by a start block and out by a stop block; a granule between two short ones is short too, being neither.
fn block_type(before: u8, now: bool, next: bool) -> u8 {
    if now || (before == SHORT && next) {
        SHORT
    } else if next {
        START
    } else if before == SHORT {
        STOP
    } else {
        LONG
    }
}

/// Whether a frame takes fewer bits as mid and side than as left and right, by perceptual entropy (the bits its lines need to keep
/// their noise under what they hide); if so, `units` become mid and side. Both keep the lower of the two channels' thresholds,
/// so that neither left nor right gets more noise than it hides.
fn mid_side(t: &Tables, units: &mut [Unit]) -> bool {
    let (mut lr, mut ms) = (0.0, 0.0);
    let mut converted = Vec::with_capacity(units.len());
    for pair in units.chunks(2) {
        let (l, r) = (&pair[0], &pair[1]);
        let segments = if l.block == SHORT { &t.short_segments } else { &t.long_segments };
        let mut m = Unit { block: l.block, x: [0.0; GRANULE], xmin: [0.0; 39] };
        let mut s = Unit { block: l.block, x: [0.0; GRANULE], xmin: [0.0; 39] };
        for i in 0..GRANULE {
            m.x[i] = (l.x[i] + r.x[i]) * FRAC_1_SQRT_2;
            s.x[i] = (l.x[i] - r.x[i]) * FRAC_1_SQRT_2;
        }
        for i in 0..segments.len() {
            m.xmin[i] = l.xmin[i].min(r.xmin[i]);
            s.xmin[i] = m.xmin[i];
        }
        lr += entropy(l, segments) + entropy(r, segments);
        ms += entropy(&m, segments) + entropy(&s, segments);
        converted.push(m);
        converted.push(s);
    }
    if ms < lr {
        for (u, c) in units.iter_mut().zip(converted) {
            *u = c;
        }
    }
    ms < lr
}

fn entropy(u: &Unit, segments: &[Segment]) -> f64 {
    segments
        .iter()
        .zip(&u.xmin)
        .map(|(seg, &xmin)| {
            let energy: f64 = u.x[seg.start..seg.end].iter().map(|x| x * x).sum();
            if energy > xmin { (seg.end - seg.start) as f64 * (energy / xmin).log2() } else { 0.0 }
        })
        .sum()
}

/// One granule's lines as the quantizer needs them.
struct Fit<'a> {
    t: &'a Tables,
    segments: &'a [Segment],
    regions: Regions,
    short: bool,
    /// |x| and |x|^(3/4).
    xa: [f64; GRANULE],
    x34: [f64; GRANULE],
}

impl<'a> Fit<'a> {
    fn new(t: &'a Tables, u: &Unit) -> Self {
        let mut xa = [0.0; GRANULE];
        let mut x34 = [0.0; GRANULE];
        for ((a, a34), x) in xa.iter_mut().zip(x34.iter_mut()).zip(&u.x) {
            *a = x.abs();
            *a34 = (*a * a.sqrt()).sqrt();
        }
        let short = u.block == SHORT;
        Fit {
            t,
            segments: if short { &t.short_segments } else { &t.long_segments },
            regions: if u.block == LONG { Regions::Bands(t.sfb) } else { Regions::Switched },
            short,
            xa,
            x34,
        }
    }

    /// The gain a segment is quantized at: the global gain, less its window's subblock gain and its scalefactor.
    fn eff(&self, seg: &Segment, gain: i32, s: &Steps) -> i32 {
        let mut g = gain - 8 * i32::from(s.sbg[seg.window]);
        if let Some(k) = seg.sf {
            g -= i32::from(s.sf[k]) * if s.scale { 4 } else { 2 };
        }
        g
    }

    /// The noise of a segment quantized at gain `eff` (ISO/IEC 11172-3 C.1.5.4.4: x^(3/4) with the standard's rounding, then back
    /// as the decoder takes it); infinite where a value is beyond the tables.
    fn noise(&self, seg: &Segment, eff: i32) -> f64 {
        let q = (-0.1875 * f64::from(eff - 210)).exp2();
        let r = (0.25 * f64::from(eff - 210)).exp2();
        let mut noise = 0.0;
        for i in seg.start..seg.end {
            let v = self.x34[i] * q + 0.4054;
            if v >= (MAX_VALUE + 1) as f64 {
                return f64::INFINITY;
            }
            let d = self.xa[i] - self.t.pow43[v as usize] * r;
            noise += d * d;
        }
        noise
    }

    /// The coarsest gain whose noise in `seg` stays under `xmin`, or none if the band may be dropped whole.
    fn target(&self, seg: &Segment, xmin: f64) -> Option<i32> {
        let lines = seg.start..seg.end;
        let energy: f64 = self.xa[lines.clone()].iter().map(|x| x * x).sum();
        if energy <= xmin {
            return None;
        }
        // the finest gain whose values still fit the tables
        let top = self.x34[lines].iter().copied().fold(0.0, f64::max);
        let mut lo = ((210.0 - (MAX_VALUE as f64 / top).log2() / 0.1875).floor() as i32 + 1).clamp(-1000, 255);
        let mut hi = 255;
        while lo < hi {
            let mid = (lo + hi + 1).div_euclid(2);
            if self.noise(seg, mid) <= xmin {
                lo = mid;
            } else {
                hi = mid - 1;
            }
        }
        Some(lo)
    }

    /// The global gain and the steps that give each band the gain it asks for (`targets`): the coarsest band's gain, the others
    /// made finer by their window's subblock gain and their scalefactor. Where a scalefactor cannot go that far, the global gain
    /// comes down instead.
    fn steps(&self, mut gain: i32, targets: &[Option<i32>]) -> (i32, Steps) {
        let mut s = NO_STEPS;
        for _ in 0..4 {
            s = NO_STEPS;
            if self.short {
                for (w, sbg) in s.sbg.iter_mut().enumerate() {
                    let shared = self
                        .segments
                        .iter()
                        .zip(targets)
                        .filter(|(seg, _)| seg.sf.is_some() && seg.window == w)
                        .filter_map(|(_, t)| t.map(|t| gain - t))
                        .min();
                    *sbg = shared.map_or(0, |m| (m / 8).clamp(0, 7)) as u8;
                }
            }
            let mut deficit = 0;
            for scale in [false, true] {
                let mult = if scale { 4 } else { 2 };
                s.scale = scale;
                deficit = 0;
                for (seg, t) in self.segments.iter().zip(targets) {
                    let (Some(k), Some(t)) = (seg.sf, *t) else { continue };
                    let need = (gain - 8 * i32::from(s.sbg[seg.window]) - t).max(0);
                    let limit = if seg.slen2 { 7 } else { 15 };
                    s.sf[k] = ((need + mult - 1) / mult).min(limit) as u8;
                    deficit = deficit.max(need - limit * mult);
                }
                if deficit <= 0 {
                    break;
                }
            }
            if deficit <= 0 || gain == 0 {
                break;
            }
            gain = (gain - deficit).max(0);
        }
        // the narrowest scalefactor widths that hold them
        let width = |v: u8| 8 - v.leading_zeros();
        let (mut w1, mut w2) = (0, 0);
        for seg in self.segments {
            if let Some(k) = seg.sf {
                if seg.slen2 {
                    w2 = w2.max(width(s.sf[k]));
                } else {
                    w1 = w1.max(width(s.sf[k]));
                }
            }
        }
        let (n1, n2) = if self.short { (18, 18) } else { (11, 10) };
        let (compress, part2) = SLEN
            .iter()
            .enumerate()
            .filter(|&(_, &(a, b))| a >= w1 && b >= w2)
            .map(|(k, &(a, b))| (k as u32, n1 * a + n2 * b))
            .min_by_key(|&(_, bits)| bits)
            .unwrap_or((15, n1 * 4 + n2 * 3));
        s.compress = compress;
        s.part2 = part2;
        (gain, s)
    }

    /// The values of every line at `gain` and `s`; false if one is beyond the tables.
    fn values(&self, gain: i32, s: &Steps, ix: &mut [u32; GRANULE]) -> bool {
        for (n, seg) in self.segments.iter().enumerate() {
            if s.silent[n] {
                ix[seg.start..seg.end].fill(0);
                continue;
            }
            let q = (-0.1875 * f64::from(self.eff(seg, gain, s) - 210)).exp2();
            for i in seg.start..seg.end {
                let v = self.x34[i] * q + 0.4054;
                if v >= (MAX_VALUE + 1) as f64 {
                    return false;
                }
                ix[i] = v as u32;
            }
        }
        true
    }

    /// The bits of the granule at `gain` and `s`, scalefactors included, and how its Huffman data is laid out.
    fn cost(&self, gain: i32, s: &Steps, ix: &mut [u32; GRANULE]) -> Option<(usize, Plan)> {
        self.values(gain, s, ix).then(|| {
            let p = plan(ix, self.regions);
            ((p.bits + s.part2) as usize, p)
        })
    }

    /// Where the noise of each band is what it hides: the global gain, the steps, and the bits that takes.
    fn prepare(&self, xmin: &[f64; 39]) -> (i32, Steps, usize) {
        let mut targets = [None; 39];
        for ((t, seg), &x) in targets.iter_mut().zip(self.segments).zip(xmin) {
            *t = self.target(seg, x);
        }
        let targets = &targets[..self.segments.len()];
        let coarsest = self.segments.iter().zip(targets).filter(|(seg, _)| seg.sf.is_some()).filter_map(|(_, t)| *t).max();
        let gain = coarsest.or_else(|| targets.iter().flatten().copied().max()).unwrap_or(255).clamp(0, 255);
        let (gain, mut steps) = self.steps(gain, targets);
        for (n, (silent, seg)) in steps.silent.iter_mut().zip(self.segments).enumerate() {
            let ath = if self.short { self.t.short.ath[n / 3] } else { self.t.long.ath[n] };
            *silent = self.xa[seg.start..seg.end].iter().map(|x| x * x).sum::<f64>() <= ath;
        }
        let demand = self.cost(gain, &steps, &mut [0; GRANULE]).map_or(usize::MAX, |(bits, _)| bits);
        (gain, steps, demand)
    }

    /// The granule in `allot` bits: from `gain` (where it takes `demand`) finer while bits are given beyond what it asked for,
    /// coarser while they are short.
    fn settle(&self, block: u8, gain: i32, steps: Steps, demand: usize, allot: usize) -> Coded {
        let mut ix = [0u32; GRANULE];
        let fits = |g: i32, ix: &mut [u32; GRANULE]| self.cost(g, &steps, ix).is_some_and(|(bits, _)| bits <= allot);
        let (mut lo, mut hi) = match demand.cmp(&allot) {
            std::cmp::Ordering::Less => (0, gain),
            std::cmp::Ordering::Equal => (gain, gain),
            std::cmp::Ordering::Greater => (gain + 1, 255),
        };
        if demand > allot && !fits(255, &mut ix) {
            // (not even the coarsest gain fits with these scalefactors, which only a very small allotment gives: none, then)
            if self.cost(255, &NO_STEPS, &mut ix).is_some_and(|(bits, _)| bits <= allot) {
                let p = plan(&ix, self.regions);
                return Coded { block, gain: 255, steps: NO_STEPS, ix, plan: p };
            }
            let zeros = [0u32; GRANULE];
            return Coded { block, gain: 0, steps: NO_STEPS, ix: zeros, plan: plan(&zeros, self.regions) };
        }
        // the smallest (finest) gain that fits: bits fall as the gain rises
        while lo < hi {
            let mid = (lo + hi).div_euclid(2);
            if fits(mid, &mut ix) {
                hi = mid;
            } else {
                lo = mid + 1;
            }
        }
        let (_, p) = self.cost(lo, &steps, &mut ix).expect("the gain found fits");
        Coded { block, gain: lo as u32, steps, ix, plan: p }
    }
}

/// The CRC-16 of the LAME extension (polynomial 0x8005, reflected, from zero) of `data` that follows what gave `crc`.
fn crc16(crc: u16, data: &[u8]) -> u16 {
    const TABLE: [u16; 256] = {
        let mut t = [0u16; 256];
        let mut i = 0;
        while i < 256 {
            let mut c = i as u16;
            let mut k = 0;
            while k < 8 {
                c = if c & 1 != 0 { (c >> 1) ^ 0xA001 } else { c >> 1 };
                k += 1;
            }
            t[i] = c;
            i += 1;
        }
        t
    };
    data.iter().fold(crc, |crc, &b| (crc >> 8) ^ TABLE[usize::from((crc ^ u16::from(b)) as u8)])
}

/// The side information of one granule of one channel.
fn side_info(w: &mut BitWriter, c: &Coded) {
    w.put(c.plan.bits + c.steps.part2, 12);
    w.put(c.plan.big_values, 9);
    w.put(c.gain, 8);
    w.put(c.steps.compress, 4);
    if c.block == LONG {
        w.put(0, 1);
        for t in c.plan.tables {
            w.put(t, 5);
        }
        w.put(c.plan.region0_count, 4);
        w.put(c.plan.region1_count, 3);
    } else {
        // window switching: the block type, not mixed, two regions, the subblock gains
        w.put(1, 1);
        w.put(u32::from(c.block), 2);
        w.put(0, 1);
        for t in &c.plan.tables[..2] {
            w.put(*t, 5);
        }
        for g in c.steps.sbg {
            w.put(u32::from(g), 3);
        }
    }
    // no preflag
    w.put(0, 1);
    w.put(u32::from(c.steps.scale), 1);
    w.put(c.plan.count1_table, 1);
}

/// The scalefactors of a granule: a long block's 21 bands, a short block's 12 bands of three windows (band by band).
fn scalefactors(w: &mut BitWriter, c: &Coded) {
    let (slen1, slen2) = SLEN[c.steps.compress as usize];
    let (first, all) = if c.block == SHORT { (18, 36) } else { (11, 21) };
    for (k, &sf) in c.steps.sf[..all].iter().enumerate() {
        w.put(u32::from(sf), if k < first { slen1 } else { slen2 });
    }
}

#[derive(Default)]
struct BitWriter {
    bytes: Vec<u8>,
    /// Bits not yet in `bytes`: the low `held` bits of `acc`.
    acc: u64,
    held: u32,
    len: u64,
}

impl BitWriter {
    fn put(&mut self, value: u32, bits: u32) {
        if bits == 0 {
            return;
        }
        self.acc = (self.acc << bits) | u64::from(value & (u32::MAX >> (32 - bits)));
        self.held += bits;
        self.len += u64::from(bits);
        while self.held >= 8 {
            self.held -= 8;
            self.bytes.push((self.acc >> self.held) as u8);
        }
    }

    fn into_bytes(mut self) -> Vec<u8> {
        if self.held > 0 {
            self.bytes.push((self.acc << (8 - self.held)) as u8);
        }
        self.bytes
    }
}

/// The stream as it is written. A frame's main data may begin in the frames before it (the reservoir), so the last frames are
/// held until no later frame can reach back into them.
struct Output {
    bytes: Vec<u8>,
    /// Where `bytes[0]` is in the stream.
    base: usize,
    /// The frames held: where each begins, and where its main data part begins and ends.
    parts: VecDeque<(usize, usize, usize)>,
}

impl Output {
    /// A frame of `head` (header and side information) and a part of `part` bytes; its `data` begins `back` bytes before that part,
    /// in the parts of the frames before.
    fn place(&mut self, head: &[u8], part: usize, back: usize, data: &[u8]) {
        let frame = self.base + self.bytes.len();
        self.bytes.extend_from_slice(head);
        let start = self.base + self.bytes.len();
        self.bytes.resize(self.bytes.len() + part, 0);
        let mut spans = Vec::new();
        let mut need = back;
        for &(_, s, e) in self.parts.iter().rev() {
            if need == 0 {
                break;
            }
            let take = need.min(e - s);
            spans.push((e - take, e));
            need -= take;
        }
        debug_assert_eq!(need, 0, "the reservoir lends only what the frames before left");
        spans.reverse();
        spans.push((start, start + part));
        let mut data = data.iter();
        'fill: for (s, e) in spans {
            for p in s..e {
                let Some(&b) = data.next() else { break 'fill };
                self.bytes[p - self.base] = b;
            }
        }
        debug_assert!(data.next().is_none(), "a frame's data overran it");
        self.parts.push_back((frame, start, start + part));
    }

    /// The bytes no later frame can reach: all but the frames whose parts hold the last `keep` bytes.
    fn release(&mut self, keep: usize) -> Vec<u8> {
        let mut cut = self.base + self.bytes.len();
        let (mut kept, mut need) = (0, keep);
        for &(frame, s, e) in self.parts.iter().rev() {
            if need == 0 {
                break;
            }
            cut = frame;
            kept += 1;
            need = need.saturating_sub(e - s);
        }
        let gone = self.parts.len() - kept;
        self.parts.drain(..gone);
        let out = self.bytes.drain(..cut - self.base).collect();
        self.base = cut;
        out
    }
}

/// Where the Huffman regions of a granule may end: on scalefactor band edges (a long block), or the first at line 36 and two
/// regions only (the blocks with window switching, as decoders take them).
#[derive(Clone, Copy)]
enum Regions {
    Bands(&'static [usize; 23]),
    Switched,
}

/// How a granule's values are cut into regions and which table writes each, and how many bits that takes.
struct Plan {
    big_values: u32,
    /// Where the big values end (2 x `big_values`) and the quadruples of 0 and 1 end.
    big_end: usize,
    count1_end: usize,
    region0_count: u32,
    region1_count: u32,
    /// Where regions 1 and 2 begin.
    region1: usize,
    region2: usize,
    tables: [u32; 3],
    count1_table: u32,
    bits: u32,
}

fn plan(ix: &[u32; GRANULE], regions: Regions) -> Plan {
    // from the top: pairs of zeros, then quadruples of 0 and 1, the rest is big values
    let mut i = GRANULE;
    while i >= 2 && ix[i - 1] == 0 && ix[i - 2] == 0 {
        i -= 2;
    }
    let count1_end = i;
    while i >= 4 && ix[i - 4..i].iter().all(|&v| v <= 1) {
        i -= 4;
    }
    let big_end = i;
    let (region0_count, region1_count, region1, region2) = match regions {
        Regions::Bands(sfb) => {
            // about a third of the big values each, on scalefactor band edges
            let band_at_or_below = |pos: usize| sfb.iter().rposition(|&b| b <= pos).unwrap_or(0);
            let region0_count = band_at_or_below(big_end / 3).saturating_sub(1).min(15);
            let region1_count = band_at_or_below(big_end * 2 / 3).saturating_sub(region0_count + 2).min(7);
            let region1 = sfb[(region0_count + 1).min(22)].min(big_end);
            let region2 = sfb[(region0_count + region1_count + 2).min(22)].min(big_end);
            (region0_count as u32, region1_count as u32, region1, region2)
        }
        Regions::Switched => (0, 0, 36.min(big_end), big_end),
    };
    let mut tables = [0u32; 3];
    let mut bits = 0u32;
    for (r, (a, b)) in [(0, region1), (region1, region2), (region2, big_end)].into_iter().enumerate() {
        let (table, n) = best_table(&ix[a..b]);
        tables[r] = table;
        bits += n;
    }
    // the quadruples: table A (Huffman) or B (the four bits), whichever is shorter
    let (mut a_bits, mut b_bits) = (0u32, 0u32);
    for q in ix[big_end..count1_end].as_chunks::<4>().0 {
        let signs = q.iter().filter(|&&v| v != 0).count() as u32;
        a_bits += u32::from(QUAD_A_LENS[quad_index(q)]) + signs;
        b_bits += 4 + signs;
    }
    let count1_table = u32::from(b_bits < a_bits);
    bits += a_bits.min(b_bits);
    Plan { big_values: (big_end / 2) as u32, big_end, count1_end, region0_count, region1_count, region1, region2, tables, count1_table, bits }
}

fn quad_index(q: &[u32]) -> usize {
    (q[0] * 8 + q[1] * 4 + q[2] * 2 + q[3]) as usize
}

/// The pair table that writes `values` in the fewest bits, and that number of bits (table 0 for a region of zeros or none). Of the
/// tables that hold the largest value, only the smallest kind is tried: a larger one wastes bits on values that never come.
fn best_table(values: &[u32]) -> (u32, u32) {
    let max = values.iter().copied().max().unwrap_or(0);
    let wide: [u32; 2];
    let candidates: &[u32] = match max {
        0 => return (0, 0),
        1 => &[1],
        2 => &[2, 3],
        3 => &[5, 6],
        4..=5 => &[7, 8, 9],
        6..=7 => &[10, 11, 12],
        8..=15 => &[13, 15],
        _ => {
            // of each family (16 to 23, 24 to 31), the one with the fewest extra bits that still holds the largest value
            let pick = |mut family: std::ops::Range<u32>| family.find(|&t| max - 15 < (1 << LINBITS[t as usize])).unwrap_or(family.end - 1);
            wide = [pick(16..24), pick(24..32)];
            &wide
        }
    };
    candidates.iter().map(|&t| (t, pair_bits(values, t))).min_by_key(|&(_, n)| n).unwrap_or((0, 0))
}

fn pair_bits(values: &[u32], table: u32) -> u32 {
    let Some(p) = pair_table(table as usize) else { return u32::MAX };
    let linbits = LINBITS[table as usize];
    let mut bits = 0u32;
    for pair in values.chunks(2) {
        let (x, y) = (pair[0], pair.get(1).copied().unwrap_or(0));
        bits += u32::from(p.lens[x.min(15) as usize * p.xlen + y.min(15) as usize]);
        for v in [x, y] {
            if linbits > 0 && v >= 15 {
                bits += linbits;
            }
            if v != 0 {
                bits += 1;
            }
        }
    }
    bits
}

/// The Huffman data of a granule, as `plan` says, with the signs of `xr`.
fn write(ix: &[u32; GRANULE], xr: &[f64; GRANULE], plan: &Plan, w: &mut BitWriter) {
    let sign = |i: usize| u32::from(xr[i] < 0.0);
    let regions = [(0, plan.region1), (plan.region1, plan.region2), (plan.region2, plan.big_end)];
    for (r, (a, b)) in regions.into_iter().enumerate() {
        let table = plan.tables[r];
        let Some(p) = pair_table(table as usize) else { continue };
        let linbits = LINBITS[table as usize];
        for i in (a..b).step_by(2) {
            let (x, y) = (ix[i], ix[i + 1]);
            let at = x.min(15) as usize * p.xlen + y.min(15) as usize;
            w.put(p.codes[at], u32::from(p.lens[at]));
            for (v, pos) in [(x, i), (y, i + 1)] {
                if linbits > 0 && v >= 15 {
                    w.put(v - 15, linbits);
                }
                if v != 0 {
                    w.put(sign(pos), 1);
                }
            }
        }
    }
    for (n, q) in ix[plan.big_end..plan.count1_end].as_chunks::<4>().0.iter().enumerate() {
        let at = quad_index(q);
        if plan.count1_table == 1 {
            w.put(15 - at as u32, 4);
        } else {
            w.put(QUAD_A_CODES[at], u32::from(QUAD_A_LENS[at]));
        }
        for (k, &v) in q.iter().enumerate() {
            if v != 0 {
                w.put(sign(plan.big_end + 4 * n + k), 1);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(rate: u32, secs: f32, hz: f32) -> Vec<f32> {
        (0..(rate as f32 * secs) as usize).map(|i| (i as f32 * hz * std::f32::consts::TAU / rate as f32).sin() * 0.5).collect()
    }

    fn noise(n: usize, level: f32, mut seed: u32) -> Vec<f32> {
        (0..n)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                ((seed as f32 / u32::MAX as f32) * 2.0 - 1.0) * level
            })
            .collect()
    }

    fn encode(rate: u32, kbps: u32, channels: &[&[f32]]) -> (Mp3Encoder, Vec<u8>) {
        let mut e = Mp3Encoder::new(rate, channels.len(), kbps).unwrap();
        let mut bytes = e.encode(channels);
        bytes.extend(e.finish());
        let info = e.info();
        bytes[..info.len()].copy_from_slice(&info);
        (e, bytes)
    }

    /// One frame as its header and side information say.
    struct Frame {
        bitrate: usize,
        padding: bool,
        len: usize,
        mid_side: bool,
        main_data_begin: usize,
        blocks: Vec<u8>,
    }

    /// The frames of an MP3 stream, read by their headers and side information.
    fn frames(bytes: &[u8]) -> Vec<Frame> {
        let mut out = Vec::new();
        let mut at = 0;
        while at + 4 <= bytes.len() {
            assert_eq!((bytes[at], bytes[at + 1]), (0xFF, 0xFB), "a frame header at byte {at}");
            let (br, sr, pad) = ((bytes[at + 2] >> 4) as usize, ((bytes[at + 2] >> 2) & 3) as usize, bytes[at + 2] & 2 != 0);
            let (mode, ext) = (bytes[at + 3] >> 6, (bytes[at + 3] >> 4) & 3);
            let channels = if mode == 3 { 1 } else { 2 };
            let len = 144_000 * BITRATES[br] as usize / RATES[sr] as usize + usize::from(pad);
            let side = &bytes[at + 4..];
            let mut pos = 0;
            let mut read = |n: usize| {
                let mut v = 0;
                for _ in 0..n {
                    v = v << 1 | u32::from(side[pos / 8] >> (7 - pos % 8) & 1);
                    pos += 1;
                }
                v
            };
            let main_data_begin = read(9) as usize;
            read(if channels == 1 { 5 } else { 3 } + 4 * channels);
            let mut blocks = Vec::new();
            for _ in 0..2 * channels {
                read(33);
                if read(1) == 1 {
                    blocks.push(read(2) as u8);
                    read(20);
                } else {
                    blocks.push(LONG);
                    read(22);
                }
                read(3);
            }
            out.push(Frame { bitrate: br, padding: pad, len, mid_side: mode == 1 && ext & 2 != 0, main_data_begin, blocks });
            at += len;
        }
        assert_eq!(at, bytes.len(), "the stream ends on a frame's end");
        out
    }

    #[test]
    fn frames_follow_one_another_at_the_bit_rate_after_an_info_frame() {
        for (rate, channels, kbps) in [(44_100, 2, 256), (48_000, 1, 256), (32_000, 2, 128)] {
            let t = tone(rate, 1.0, 1000.0);
            let refs: Vec<&[f32]> = (0..channels).map(|_| t.as_slice()).collect();
            let (e, bytes) = encode(rate, kbps, &refs);
            let f = frames(&bytes);
            // the Info frame, one second, and the frames that carry the end through the delay
            let expect = (rate as usize).div_ceil(FRAME) + 2;
            assert!((expect..=expect + 1).contains(&f.len()), "{rate} Hz: {} frames", f.len());
            let at = 4 + if channels == 1 { 17 } else { 32 };
            assert_eq!(&bytes[at..at + 4], b"Info");
            let word = |i: usize| u32::from_be_bytes(bytes[i..i + 4].try_into().unwrap());
            assert_eq!(word(at + 8) as usize, f.len() - 1, "the Info frame counts the frames of sound");
            assert_eq!(word(at + 12) as usize, bytes.len(), "and the bytes");
            assert!(f.iter().all(|x| x.bitrate == e.bitrate_index));
            let total: usize = f.iter().map(|x| x.len).sum();
            let secs = (f.len() * FRAME) as f64 / f64::from(rate);
            let measured = total as f64 * 8.0 / secs / 1000.0;
            assert!((measured - f64::from(e.kbps())).abs() < 1.0, "{rate} Hz: {measured} kbit/s for {}", e.kbps());
            if rate == 44_100 {
                assert!(f.iter().any(|x| x.padding) && f.iter().any(|x| !x.padding), "44.1 kHz frames are padded now and then");
            }
        }
    }

    #[test]
    fn the_bit_rate_offered_is_the_nearest_to_the_one_asked_for() {
        assert_eq!(BITRATES[bitrate_index(256)], 256);
        assert_eq!(BITRATES[bitrate_index(250)], 256);
        assert_eq!(BITRATES[bitrate_index(240)], 224, "the lower of two as near");
        assert_eq!(BITRATES[bitrate_index(1000)], 320);
        assert_eq!(BITRATES[bitrate_index(8)], 32);
        // one channel gets the rate asked for too
        let t = tone(44_100, 0.2, 440.0);
        assert_eq!(encode(44_100, 192, &[&t]).0.kbps(), 192);
    }

    #[test]
    fn one_channel_at_more_bits_than_it_can_use_keeps_its_frames() {
        // 320 kbit/s at 32 kHz is 5,760 bits a granule, and one channel's data takes 4,095 at most: the rest is left empty
        let loud = noise(32_000, 1.0, 0x1234_5678);
        let f = frames(&encode(32_000, 320, &[&loud]).1);
        assert!(f.iter().all(|x| BITRATES[x.bitrate] == 320));
    }

    #[test]
    fn a_stream_taken_in_pieces_is_the_same_stream() {
        let s = noise(30_000, 0.5, 5);
        let whole = encode(44_100, 128, &[&s, &s]).1;
        let mut e = Mp3Encoder::new(44_100, 2, 128).unwrap();
        let mut bytes = Vec::new();
        for piece in s.chunks(1000) {
            bytes.extend(e.encode(&[piece, piece]));
        }
        bytes.extend(e.finish());
        let info = e.info();
        bytes[..info.len()].copy_from_slice(&info);
        assert!(bytes == whole, "the checksum of the pieces included");
    }

    #[test]
    fn what_mp3_cannot_hold_is_refused() {
        assert!(Mp3Encoder::new(96_000, 2, 256).is_err());
        assert!(Mp3Encoder::new(44_100, 6, 256).is_err());
        assert!(Mp3Encoder::new(44_100, 1, 256).is_ok());
    }

    #[test]
    fn silence_and_a_loud_noise_both_fit_their_frames() {
        let quiet = vec![0.0f32; 48_000];
        frames(&encode(48_000, 128, &[&quiet, &quiet]).1);
        // white noise at full scale: the hardest case, every frame still exactly its length
        let loud = noise(48_000, 1.0, 0x1234_5678);
        frames(&encode(48_000, 128, &[&loud, &loud]).1);
        let other = noise(48_000, 1.0, 0x0BAD_F00D);
        frames(&encode(48_000, 32, &[&loud, &other]).1);
    }

    #[test]
    fn an_attack_gets_short_blocks_and_a_steady_tone_does_not() {
        let rate = 44_100;
        let steady = tone(rate, 1.0, 440.0);
        let (_, bytes) = encode(rate, 256, &[&steady]);
        // (away from both ends: the tone begins out of silence and stops dead, two attacks of their own)
        let f = frames(&bytes);
        assert!(f[3..f.len() - 3].iter().all(|f| f.blocks.iter().all(|&b| b == LONG)), "a steady tone stays in long blocks");
        let mut burst = vec![0.0f32; 22_050];
        burst.extend(noise(4410, 0.8, 7));
        burst.extend(vec![0.0f32; 22_050]);
        let (_, bytes) = encode(rate, 256, &[&burst]);
        let blocks: Vec<u8> = frames(&bytes).iter().flat_map(|f| f.blocks.clone()).collect();
        assert!(blocks.contains(&SHORT), "{blocks:?}");
        // the windows follow one another as the standard asks: a start block before short ones, a stop block after
        for pair in blocks.windows(2) {
            let ok = match pair[0] {
                LONG | STOP => matches!(pair[1], LONG | START),
                START => pair[1] == SHORT,
                _ => matches!(pair[1], SHORT | STOP),
            };
            assert!(ok, "{pair:?} in {blocks:?}");
        }
    }

    #[test]
    fn the_same_sound_in_both_channels_is_written_as_mid_and_side() {
        let a = noise(44_100, 0.3, 11);
        let b = noise(44_100, 0.3, 12);
        let centred = encode(44_100, 128, &[&a, &a]).1;
        assert!(frames(&centred)[1..].iter().all(|f| f.mid_side), "the side is silence");
        let apart = encode(44_100, 128, &[&a, &b]).1;
        assert!(frames(&apart)[1..].iter().all(|f| !f.mid_side), "two unrelated sounds stay left and right");
    }

    #[test]
    fn easy_frames_leave_bits_to_the_reservoir() {
        let mut s = tone(44_100, 0.5, 440.0);
        s.extend(noise(22_050, 0.5, 3));
        let (e, bytes) = encode(44_100, 128, &[&s, &s]);
        let f = frames(&bytes);
        assert!(f.iter().any(|x| x.main_data_begin > 0), "the reservoir is used");
        assert!(f.iter().all(|x| x.main_data_begin <= e.resv_max));
        assert_eq!(f[1].main_data_begin, 0, "the first frame has nothing to borrow");
    }

    #[test]
    fn the_info_frame_tells_decoders_what_to_cut() {
        for (rate, channels, kbps, n) in [(44_100, 2, 256, 44_100), (48_000, 1, 128, 1000), (32_000, 2, 320, 0)] {
            let t = tone(rate, n as f32 / rate as f32, 440.0);
            let refs: Vec<&[f32]> = (0..channels).map(|_| t.as_slice()).collect();
            let (e, bytes) = encode(rate, kbps, &refs);
            let f = frames(&bytes);
            let lame = 4 + if channels == 1 { 17 } else { 32 } + INFO_LEN;
            assert_eq!(&bytes[lame..lame + 9], TAG_ENCODER);
            assert!(TAG_ENCODER.starts_with(b"LAME"), "decoders read the delay only after these four letters");
            let trim = u32::from_be_bytes([0, bytes[lame + 21], bytes[lame + 22], bytes[lame + 23]]);
            let (delay, padding) = (u64::from(trim >> 12), u64::from(trim & 0xFFF));
            assert_eq!(delay, ENCODER_DELAY);
            // what is decoded, less the delay and the padding, is exactly what was given
            assert_eq!((f.len() as u64 - 1) * FRAME as u64 - delay - padding, n as u64, "{rate} Hz");
            // every other field is zero (unknown): from the bit rate mode to the bit rate before the delay, then the misc byte,
            // the gain and the preset after it
            assert!(bytes[lame + 9..lame + 21].iter().chain(&bytes[lame + 24..lame + 28]).all(|&b| b == 0), "{rate} Hz");
            assert_eq!(u32::from_be_bytes(bytes[lame + 28..lame + 32].try_into().unwrap()) as usize, bytes.len());
            assert_eq!(crc16(0, &bytes[e.info_len..]).to_be_bytes(), bytes[lame + 32..lame + 34], "the sound's checksum");
            assert_eq!(crc16(0, &bytes[..lame + 34]).to_be_bytes(), bytes[lame + 34..lame + 36], "the tag's checksum");
        }
        // the checksum LAME's tag takes (CRC-16/ARC): its check value
        assert_eq!(crc16(0, b"123456789"), 0xBB3D);
    }

    #[test]
    fn a_low_bit_rate_gets_an_info_frame_large_enough() {
        // 32 kbit/s frames at 48 kHz are 96 bytes, too short for the Info frame: it alone is at a higher rate
        let t = tone(48_000, 0.2, 440.0);
        let (e, bytes) = encode(48_000, 32, &[&t]);
        let f = frames(&bytes);
        assert!(f[0].bitrate > e.bitrate_index && f[0].len >= 4 + 17 + INFO_LEN + LAME_LEN);
        assert!(f[1..].iter().all(|x| x.bitrate == e.bitrate_index && x.len == 96));
    }
}
