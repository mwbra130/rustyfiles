//! How loud a sound is along its length, for drawing its waveform.

use std::path::Path;

use crate::source::{Media, open};

/// A sound up to this long is read whole; a longer one is looked at in short stretches spread over it.
/// WHY: a sound effect is often a few clicks, and reading only parts of it can miss every one of them. In a song nothing is missed
/// that would show at a tile's size, and reading all of it takes far longer.
const WHOLE_SECONDS: f64 = 20.0;
/// Frames read at once from a sound that is read whole.
const CHUNK: usize = 8192;
/// The longest stretch read for one value of a long sound.
const STRETCH: usize = 2048;

/// A sound's waveform and how long it is.
#[derive(Clone, Debug, PartialEq)]
pub struct Wave {
    pub peaks: Vec<f32>,
    pub seconds: f64,
}

/// The sound's length and its peaks: `count` values from 0 to 1 (the loudest is 1; a silent file is all 0). `None` for a file that cannot be read
/// or has no sound. Blocking.
pub fn wave(path: &Path, count: usize) -> Option<Wave> {
    let media = open(path).ok()?;
    let rate = media.info().audio()?.sample_rate;
    let total = (media.duration() * f64::from(rate)) as usize;
    if total == 0 || count == 0 {
        return None;
    }
    let mut out = vec![0.0f32; count];
    if media.duration() <= WHOLE_SECONDS {
        read_whole(&media, rate, total, &mut out)?;
    } else {
        read_stretches(&media, rate, total, &mut out)?;
    }
    scale_to_loudest(&mut out);
    Some(Wave { peaks: out, seconds: media.duration() })
}

fn read_whole(media: &Media, rate: u32, total: usize, out: &mut [f32]) -> Option<()> {
    let count = out.len();
    let mut at = 0;
    let mut bin = 0;
    let mut next = total.div_ceil(count);
    while at < total {
        let want = CHUNK.min(total - at);
        let samples = media.audio(at as i64, want, rate).ok()?;
        let channels = (samples.len() / want).max(1);
        let frames = samples.len().div_ceil(channels);
        let mut done = 0;
        while done < frames {
            while at + done >= next && bin + 1 < count {
                bin += 1;
                next = ((bin + 1) * total).div_ceil(count);
            }
            let take = next.saturating_sub(at + done).min(frames - done).max(1);
            let end = ((done + take) * channels).min(samples.len());
            for frame in samples[done * channels..end].chunks(channels) {
                out[bin] = out[bin].max(loudest(frame));
            }
            done += take;
        }
        at += want;
    }
    Some(())
}

fn read_stretches(media: &Media, rate: u32, total: usize, out: &mut [f32]) -> Option<()> {
    let step = (total / out.len()).max(1);
    for (i, value) in out.iter_mut().enumerate() {
        let samples = media.audio((i * step) as i64, step.min(STRETCH), rate).ok()?;
        *value = loudest(&samples);
    }
    Some(())
}

/// (a damaged file can decode to values that are no numbers: they count as silence)
fn loudest(samples: &[f32]) -> f32 {
    samples.iter().map(|s| s.abs()).filter(|s| s.is_finite()).fold(0.0, f32::max)
}

fn scale_to_loudest(values: &mut [f32]) {
    let top = loudest(values);
    if top > 0.0 {
        values.iter_mut().for_each(|v| *v /= top);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A mono 16-bit WAV file of these samples.
    fn wav(name: &str, rate: u32, samples: &[i16]) -> std::path::PathBuf {
        let data = (samples.len() * 2) as u32;
        let mut b = Vec::new();
        b.extend(b"RIFF");
        b.extend((36 + data).to_le_bytes());
        b.extend(b"WAVEfmt ");
        b.extend(16u32.to_le_bytes());
        b.extend(1u16.to_le_bytes());
        b.extend(1u16.to_le_bytes());
        b.extend(rate.to_le_bytes());
        b.extend((rate * 2).to_le_bytes());
        b.extend(2u16.to_le_bytes());
        b.extend(16u16.to_le_bytes());
        b.extend(b"data");
        b.extend(data.to_le_bytes());
        samples.iter().for_each(|s| b.extend(s.to_le_bytes()));
        let path = std::env::temp_dir().join(format!("rf-peaks-{}-{name}.wav", std::process::id()));
        std::fs::write(&path, b).unwrap();
        path
    }

    #[test]
    fn a_short_click_is_found_where_it_is() {
        // 0.2 s, silent but for one sample three quarters in
        let mut samples = vec![0i16; 9600];
        samples[7200] = 16000;
        let path = wav("click", 48000, &samples);
        let got = wave(&path, 100).unwrap().peaks;
        let _ = std::fs::remove_file(&path);
        assert_eq!(got.len(), 100);
        assert_eq!(got[75], 1.0, "scaled to the loudest");
        assert!(got[..70].iter().chain(&got[80..]).all(|v| *v == 0.0), "{got:?}");
    }

    #[test]
    fn a_long_sound_keeps_its_quiet_half() {
        // 24 s: past what is read whole
        let samples: Vec<i16> = (0..8000 * 24).map(|i| if i < 8000 * 12 { 2000 } else { 20000 }).collect();
        let path = wav("long", 8000, &samples);
        let got = wave(&path, 50).unwrap().peaks;
        let _ = std::fs::remove_file(&path);
        assert!(got[10] < 0.2 && got[40] > 0.9, "{got:?}");
    }

    #[test]
    fn silence_is_flat_and_a_text_file_has_no_wave() {
        let path = wav("silence", 8000, &[0; 800]);
        assert_eq!(wave(&path, 10).unwrap().peaks, vec![0.0; 10]);
        std::fs::write(&path, b"no sound here").unwrap();
        assert!(wave(&path, 10).is_none());
        let _ = std::fs::remove_file(&path);
    }

    /// Manual: the sounds under `RF_SOUNDS` are read by four threads, spread evenly over the folder, for 50 seconds at most.
    /// `cargo test -p rf-player --lib peaks -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn a_folder_of_sounds() {
        use std::sync::Mutex;
        use std::sync::atomic::{AtomicUsize, Ordering};
        let mut dirs = vec![std::path::PathBuf::from(std::env::var("RF_SOUNDS").expect("RF_SOUNDS names a folder"))];
        let mut files = Vec::new();
        while let Some(dir) = dirs.pop() {
            for path in std::fs::read_dir(&dir).into_iter().flatten().flatten().map(|e| e.path()) {
                let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
                if path.is_dir() {
                    dirs.push(path);
                } else if ["mp3", "wav", "ogg", "flac", "m4a", "aif", "aiff", "opus"].contains(&ext.as_str()) {
                    files.push(path);
                }
            }
        }
        // (a step that shares no factor with the count goes through every file once, far apart)
        let step = (files.len() / 7 + 1..).find(|s| (2..=*s).all(|d| s % d != 0 || files.len() % d != 0)).unwrap();
        let (next, done) = (AtomicUsize::new(0), Mutex::new(Vec::new()));
        let start = std::time::Instant::now();
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    while start.elapsed().as_secs() < 50 {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        if i >= files.len() {
                            return;
                        }
                        let path = &files[i * step % files.len()];
                        let began = std::time::Instant::now();
                        let found = wave(path, 150).is_some();
                        done.lock().unwrap().push((began.elapsed().as_millis(), found, path));
                    }
                });
            }
        });
        let mut done = done.into_inner().unwrap();
        done.sort();
        let failed: Vec<_> = done.iter().filter(|d| !d.1).collect();
        println!("{} of {} files, {} without a wave", done.len(), files.len(), failed.len());
        failed.iter().take(12).for_each(|d| println!("no wave: {} ({:?})", d.2.display(), open(d.2).err()));
        for ext in ["mp3", "wav"] {
            let times: Vec<u128> = done.iter().filter(|d| d.2.extension().is_some_and(|e| e.eq_ignore_ascii_case(ext))).map(|d| d.0).collect();
            println!("{ext}: {} files, median {:?} ms, 95% {:?} ms, slowest {:?} ms", times.len(), times.get(times.len() / 2), times.get(times.len() * 95 / 100), times.last());
        }
        done.iter().rev().take(5).for_each(|d| println!("{} ms {}", d.0, d.2.display()));
    }
}
