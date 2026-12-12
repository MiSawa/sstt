use std::{
    io::Cursor,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, mpsc},
    thread::JoinHandle,
    time::Instant,
};

use anyhow::{Context, Result, anyhow, bail};
use cpal::{
    FromSample, Sample, SampleFormat, Stream,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};
use rubato::{Fft, FixedSync, Resampler, audioadapter_buffers::direct::InterleavedSlice};

pub const TARGET_RATE: u32 = 16_000;

type Samples = Arc<Mutex<Vec<f32>>>;

const GATE_WINDOW_MS: u32 = 20;
const GATE_RMS_THRESHOLD: f32 = 0.01;
const GATE_MIN_LOUD_WINDOWS: usize = 5;

pub fn downmix(interleaved: &[f32], channels: usize) -> Vec<f32> {
    interleaved
        .chunks_exact(channels)
        .map(|frame| frame.iter().sum::<f32>() / channels as f32)
        .collect()
}

pub fn resample_to_target(mono: &[f32], rate: u32) -> Result<Vec<f32>> {
    if rate == TARGET_RATE || mono.is_empty() {
        return Ok(mono.to_vec());
    }
    let mut resampler = Fft::<f32>::new(
        rate as usize,
        TARGET_RATE as usize,
        1024,
        1,
        FixedSync::Both,
    )?;
    let input = InterleavedSlice::new(mono, 1, mono.len())?;
    Ok(resampler.process_all(&input, mono.len(), None)?.take_data())
}

fn has_loud_windows(samples: &[f32], rate: u32) -> bool {
    let window = (rate * GATE_WINDOW_MS / 1000) as usize;
    samples
        .chunks_exact(window)
        .filter(|w| {
            (w.iter().map(|s| s * s).sum::<f32>() / w.len() as f32).sqrt() > GATE_RMS_THRESHOLD
        })
        .count()
        >= GATE_MIN_LOUD_WINDOWS
}

/// True when at least `GATE_MIN_LOUD_WINDOWS` windows of 20 ms have an RMS above the threshold.
pub fn has_speech(samples_16k: &[f32]) -> bool {
    has_loud_windows(samples_16k, TARGET_RATE)
}

/// True when the last `seconds` of `mono` hold no speech. A recording shorter than that is not silent yet.
pub fn tail_is_silent(mono: &[f32], rate: u32, seconds: f64) -> bool {
    let needed = (rate as f64 * seconds) as usize;
    mono.len() >= needed && !has_loud_windows(&mono[mono.len() - needed..], rate)
}

pub fn encode_wav(samples_16k: &[f32]) -> Result<Vec<u8>> {
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: TARGET_RATE,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut cursor = Cursor::new(Vec::new());
    let mut writer = hound::WavWriter::new(&mut cursor, spec)?;
    for s in samples_16k {
        writer.write_sample((s.clamp(-1.0, 1.0) * i16::MAX as f32) as i16)?;
    }
    writer.finalize()?;
    Ok(cursor.into_inner())
}

/// How many samples at 16 kHz a WAV file holds, when its header says.
fn wav_len_16k(path: &Path) -> Option<usize> {
    let reader = hound::WavReader::open(path).ok()?;
    let spec = reader.spec();
    Some(
        (u64::from(reader.duration()) * u64::from(TARGET_RATE) / u64::from(spec.sample_rate))
            as usize,
    )
}

/// Reads a WAV file as mono samples at 16 kHz.
pub fn read_wav_16k(path: &Path) -> Result<Vec<f32>> {
    let mut reader =
        hound::WavReader::open(path).with_context(|| format!("open {}", path.display()))?;
    let spec = reader.spec();
    let interleaved: Vec<f32> = match (spec.sample_format, spec.bits_per_sample) {
        (hound::SampleFormat::Float, 32) => reader.samples::<f32>().collect::<Result<_, _>>()?,
        (hound::SampleFormat::Int, bits @ 1..=32) => {
            let scale = (1u64 << (bits - 1)) as f32;
            reader
                .samples::<i32>()
                .map(|s| s.map(|v| v as f32 / scale))
                .collect::<Result<_, _>>()?
        }
        (format, bits) => bail!("unsupported WAV sample format {format:?} with {bits} bits"),
    };
    resample_to_target(
        &downmix(&interleaved, spec.channels as usize),
        spec.sample_rate,
    )
}

pub enum Source {
    Mic,
    Wav(PathBuf),
}

/// A cheap handle on the audio a recorder has so far, which a reading takes a copy of away from the event loop.
#[derive(Clone)]
pub enum Tap {
    Mic {
        buffer: Samples,
        rate: u32,
    },
    /// A file is played at the speed of the clock: `snapshot` holds what has played since `since`.
    Wav {
        path: PathBuf,
        since: Instant,
        total: Option<usize>,
    },
}

impl Tap {
    /// How many samples at 16 kHz `snapshot` would hold now, without copying them.
    pub fn len_16k(&self) -> usize {
        match self {
            Self::Mic { buffer, rate } => {
                (buffer.lock().unwrap().len() as u64 * u64::from(TARGET_RATE) / u64::from(*rate))
                    as usize
            }
            Self::Wav { since, total, .. } => {
                let played = (since.elapsed().as_secs_f64() * f64::from(TARGET_RATE)) as usize;
                total.map_or(played, |total| played.min(total))
            }
        }
    }

    /// The audio so far as mono samples at 16 kHz. It copies and resamples, so it blocks.
    pub fn snapshot(&self) -> Result<Vec<f32>> {
        match self {
            Self::Mic { buffer, rate } => {
                let mono = buffer.lock().unwrap().clone();
                resample_to_target(&mono, *rate)
            }
            Self::Wav { path, .. } => {
                let mut samples = read_wav_16k(path)?;
                samples.truncate(self.len_16k());
                Ok(samples)
            }
        }
    }
}

pub enum Recorder {
    Mic {
        stop: mpsc::Sender<()>,
        thread: JoinHandle<Result<(Vec<f32>, u32)>>,
        buffer: Samples,
        rate: u32,
    },
    Wav {
        path: PathBuf,
        since: Instant,
        total: Option<usize>,
    },
}

impl Recorder {
    pub fn open(source: &Source) -> Result<Self> {
        match source {
            Source::Wav(path) => Ok(Self::Wav {
                path: path.clone(),
                since: Instant::now(),
                total: wav_len_16k(path),
            }),
            Source::Mic => {
                let (stop, stop_rx) = mpsc::channel();
                let (ready_tx, ready_rx) = mpsc::sync_channel(1);
                let thread = std::thread::spawn(move || capture(stop_rx, ready_tx));
                let (buffer, rate) = ready_rx
                    .recv()
                    .map_err(|_| anyhow!("capture thread died"))??;
                Ok(Self::Mic {
                    stop,
                    thread,
                    buffer,
                    rate,
                })
            }
        }
    }

    /// A WAV source has no live audio and is never silent.
    pub fn silent_for(&self, seconds: f64) -> bool {
        match self {
            Self::Wav { .. } => false,
            Self::Mic { buffer, rate, .. } => {
                tail_is_silent(&buffer.lock().unwrap(), *rate, seconds)
            }
        }
    }

    pub fn tap(&self) -> Tap {
        match self {
            Self::Wav { path, since, total } => Tap::Wav {
                path: path.clone(),
                since: *since,
                total: *total,
            },
            Self::Mic { buffer, rate, .. } => Tap::Mic {
                buffer: buffer.clone(),
                rate: *rate,
            },
        }
    }

    /// Closes the device and returns what was captured as mono samples at 16 kHz.
    /// A WAV source returns the whole file, however long it has played.
    pub fn finish(self) -> Result<Vec<f32>> {
        match self {
            Self::Wav { path, .. } => read_wav_16k(&path),
            Self::Mic { stop, thread, .. } => {
                let _ = stop.send(());
                let (mono, rate) = thread
                    .join()
                    .map_err(|_| anyhow!("capture thread panicked"))??;
                resample_to_target(&mono, rate)
            }
        }
    }
}

fn capture(
    stop: mpsc::Receiver<()>,
    ready: mpsc::SyncSender<Result<(Samples, u32)>>,
) -> Result<(Vec<f32>, u32)> {
    let buffer = Arc::new(Mutex::new(Vec::new()));
    let (stream, rate) = match open_stream(buffer.clone()) {
        Ok((stream, rate)) => {
            let _ = ready.send(Ok((buffer.clone(), rate)));
            (stream, rate)
        }
        Err(e) => {
            let message = format!("{e:#}");
            let _ = ready.send(Err(e));
            bail!(message);
        }
    };
    let _ = stop.recv();
    drop(stream);
    let samples = std::mem::take(&mut *buffer.lock().unwrap());
    Ok((samples, rate))
}

fn open_stream(buffer: Samples) -> Result<(Stream, u32)> {
    let device = cpal::default_host()
        .default_input_device()
        .ok_or_else(|| anyhow!("no default input device"))?;
    let config = device.default_input_config().map_err(|e| anyhow!("{e}"))?;
    let channels = config.channels() as usize;
    let rate = config.sample_rate();
    let on_error = |e| log::error!("capture stream error: {e}");
    let stream = match config.sample_format() {
        SampleFormat::F32 => build::<f32>(&device, config, buffer, channels, on_error),
        SampleFormat::I16 => build::<i16>(&device, config, buffer, channels, on_error),
        SampleFormat::I32 => build::<i32>(&device, config, buffer, channels, on_error),
        other => bail!("unsupported input sample format {other}"),
    }?;
    stream.play().map_err(|e| anyhow!("{e}"))?;
    Ok((stream, rate as u32))
}

fn build<T>(
    device: &cpal::Device,
    config: cpal::SupportedStreamConfig,
    buffer: Samples,
    channels: usize,
    on_error: impl FnMut(cpal::Error) + Send + 'static,
) -> Result<Stream>
where
    T: Sample + cpal::SizedSample,
    f32: FromSample<T>,
{
    device
        .build_input_stream(
            config.into(),
            move |data: &[T], _: &_| {
                let floats: Vec<f32> = data.iter().map(|s| f32::from_sample(*s)).collect();
                buffer.lock().unwrap().extend(downmix(&floats, channels));
            },
            on_error,
            None,
        )
        .map_err(|e| anyhow!("{e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(rate: u32, seconds: f32, amplitude: f32) -> Vec<f32> {
        (0..(rate as f32 * seconds) as usize)
            .map(|i| {
                amplitude * (2.0 * std::f32::consts::PI * 440.0 * i as f32 / rate as f32).sin()
            })
            .collect()
    }

    #[test]
    fn stereo_is_averaged_to_mono() {
        assert_eq!(downmix(&[1.0, 0.0, 0.5, 0.5], 2), vec![0.5, 0.5]);
    }

    #[test]
    fn resampling_48k_to_16k_keeps_duration_and_tone() {
        let out = resample_to_target(&tone(48_000, 1.0, 0.5), 48_000).unwrap();
        assert!((out.len() as i64 - 16_000).abs() < 64, "len {}", out.len());
        let rms = (out.iter().map(|s| s * s).sum::<f32>() / out.len() as f32).sqrt();
        assert!((rms - 0.5 / 2f32.sqrt()).abs() < 0.03, "rms {rms}");
    }

    #[test]
    fn silence_and_faint_noise_are_gated_out() {
        assert!(!has_speech(&vec![0.0; 16_000]));
        assert!(!has_speech(&tone(16_000, 1.0, 0.005)));
    }

    #[test]
    fn the_tail_is_silent_only_when_it_is_long_enough_and_quiet() {
        let mut samples = tone(16_000, 1.0, 0.3);
        assert!(!tail_is_silent(&samples, 16_000, 0.5));
        samples.extend(vec![0.0; 8_000]);
        assert!(tail_is_silent(&samples, 16_000, 0.5));
        assert!(!tail_is_silent(&samples, 16_000, 1.0));
        assert!(!tail_is_silent(&samples[..4_000], 16_000, 0.5));
    }

    #[test]
    fn a_short_click_is_gated_out_but_a_spoken_length_burst_passes() {
        let mut samples = vec![0.0; 16_000];
        samples[8_000..8_100].fill(0.9);
        assert!(!has_speech(&samples));
        samples[4_000..8_000].copy_from_slice(&tone(16_000, 0.25, 0.3));
        assert!(has_speech(&samples));
    }

    #[test]
    fn wav_round_trips_through_the_encoder() {
        let samples = tone(16_000, 0.5, 0.4);
        let bytes = encode_wav(&samples).unwrap();
        let dir = std::env::temp_dir().join(format!("sstt-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.wav");
        std::fs::write(&path, bytes).unwrap();
        let back = read_wav_16k(&path).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(back.len(), samples.len());
        assert!(back.iter().zip(&samples).all(|(a, b)| (a - b).abs() < 1e-3));
    }

    fn wav_file(name: &str, samples: &[f32]) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("sstt-test-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.wav");
        std::fs::write(&path, encode_wav(samples).unwrap()).unwrap();
        path
    }

    #[test]
    fn a_wav_source_plays_at_the_speed_of_the_clock_but_finishes_whole() {
        let path = wav_file("paced", &tone(16_000, 3.0, 0.4));
        let recorder = Recorder::Wav {
            path: path.clone(),
            since: Instant::now() - std::time::Duration::from_millis(1500),
            total: wav_len_16k(&path),
        };
        assert_eq!(wav_len_16k(&path), Some(48_000));
        let tap = recorder.tap();
        let len = tap.snapshot().unwrap().len();
        assert!((24_000..24_000 + 1_600).contains(&len), "len {len}");
        assert!(tap.len_16k() >= 24_000);
        assert_eq!(recorder.finish().unwrap().len(), 48_000);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn a_wav_snapshot_stops_at_the_end_of_the_file() {
        let path = wav_file("end", &tone(16_000, 1.0, 0.4));
        let tap = Tap::Wav {
            path: path.clone(),
            since: Instant::now() - std::time::Duration::from_secs(30),
            total: wav_len_16k(&path),
        };
        assert_eq!(tap.len_16k(), 16_000);
        assert_eq!(tap.snapshot().unwrap().len(), 16_000);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn a_mic_snapshot_is_resampled_and_leaves_the_buffer_alone() {
        let buffer: Samples = Arc::new(Mutex::new(tone(48_000, 1.0, 0.5)));
        let tap = Tap::Mic {
            buffer: buffer.clone(),
            rate: 48_000,
        };
        assert_eq!(tap.len_16k(), 16_000);
        let len = tap.snapshot().unwrap().len();
        assert!((len as i64 - 16_000).abs() < 64, "len {len}");
        assert_eq!(buffer.lock().unwrap().len(), 48_000);
    }
}
