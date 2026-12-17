use crate::{
    audio::{BLOCK_BYTES, Capture, FRAME_BYTES, RATE},
    terminal::{Screen, interrupt},
};
use anyhow::Result;
use rustfft::{Fft, FftPlanner, num_complex::Complex32};
use std::{collections::VecDeque, f32::consts::TAU, sync::Arc, time::Duration};
use tokio::time::{Instant, MissedTickBehavior, interval};

const WINDOW: usize = 4096;
const BANDS: usize = 24;
const LOW_HZ: f32 = 50.0;
const HIGH_HZ: f32 = 16_000.0;
const FLOOR_DB: f32 = -80.0;
const IDLE_AFTER: Duration = Duration::from_millis(500);

struct Spectrum {
    samples: VecDeque<[f32; 2]>,
    fft: Arc<dyn Fft<f32>>,
    scratch: Vec<Complex32>,
    bins: Vec<Complex32>,
    power: Vec<f32>,
    hann: Vec<f32>,
    edges: [usize; BANDS + 1],
    gain: f32,
}

impl Spectrum {
    fn new() -> Self {
        let fft = FftPlanner::new().plan_fft_forward(WINDOW);
        let hann: Vec<_> = (0..WINDOW)
            .map(|i| 0.5 - 0.5 * (TAU * i as f32 / WINDOW as f32).cos())
            .collect();
        let gain = 2.0 / hann.iter().sum::<f32>();
        let edges = std::array::from_fn(|i| {
            let hz = LOW_HZ * (HIGH_HZ / LOW_HZ).powf(i as f32 / BANDS as f32);
            (hz * WINDOW as f32 / RATE as f32).ceil() as usize
        });
        Self {
            samples: VecDeque::with_capacity(WINDOW),
            scratch: vec![Complex32::default(); fft.get_inplace_scratch_len()],
            fft,
            bins: vec![Complex32::default(); WINDOW],
            power: vec![0.0; WINDOW / 2],
            hann,
            edges,
            gain,
        }
    }

    fn push(&mut self, pcm: &[u8; BLOCK_BYTES]) {
        let frames = pcm.as_chunks::<FRAME_BYTES>().0;
        let overflow =
            (self.samples.len() + frames.len()).saturating_sub(WINDOW);
        self.samples.drain(..overflow);
        self.samples.extend(frames.iter().map(|&[l0, l1, r0, r1]| {
            [
                i16::from_le_bytes([l0, l1]) as f32 / 32768.0,
                i16::from_le_bytes([r0, r1]) as f32 / 32768.0,
            ]
        }));
    }

    fn levels(&mut self) -> Option<[f32; BANDS]> {
        if self.samples.len() < WINDOW {
            return None;
        }
        self.power.fill(0.0);
        for channel in 0..2 {
            for ((bin, stereo), window) in
                self.bins.iter_mut().zip(&self.samples).zip(&self.hann)
            {
                *bin = Complex32::new(stereo[channel] * window, 0.0);
            }
            self.fft
                .process_with_scratch(&mut self.bins, &mut self.scratch);
            for (power, bin) in self.power.iter_mut().zip(&self.bins) {
                *power += bin.norm_sqr() * (0.5 * self.gain * self.gain);
            }
        }
        Some(std::array::from_fn(|i| {
            let peak = self.power[self.edges[i]..self.edges[i + 1]]
                .iter()
                .copied()
                .fold(0.0, f32::max);
            (10.0 * peak.log10()).clamp(FLOOR_DB, 0.0)
        }))
    }
}

pub async fn run(source: &str) -> Result<()> {
    let screen = Screen::open()?;
    let mut capture = Capture::start(source)?;
    let source: String = source.chars().filter(|c| !c.is_control()).collect();
    let result = tokio::select! {
        result = interrupt() => result,
        result = display(&screen, &mut capture, &source) => result,
    };
    let stopped = capture.stop().await;
    result.and(stopped)
}

async fn display(
    screen: &Screen,
    capture: &mut Capture,
    source: &str,
) -> Result<()> {
    let mut spectrum = Spectrum::new();
    let mut tick = interval(Duration::from_millis(100));
    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut last_block: Option<Instant> = None;
    let mut pcm = [0; BLOCK_BYTES];
    loop {
        {
            // Keep the same read in flight across display ticks so partial PCM stays aligned.
            let read = capture.read_block(&mut pcm);
            tokio::pin!(read);
            loop {
                tokio::select! {
                    result = &mut read => { result?; break; },
                    _ = tick.tick() => {
                        let levels = if last_block.is_none_or(|at| at.elapsed() >= IDLE_AFTER) {
                            spectrum.samples.clear();
                            None
                        } else {
                            spectrum.levels()
                        };
                        screen.render(&frame(source, levels))?;
                    },
                }
            }
        }
        last_block = Some(Instant::now());
        spectrum.push(&pcm);
    }
}

fn frame(source: &str, levels: Option<[f32; BANDS]>) -> String {
    let mut text =
        format!("Local spectrum  {source}  ·  {RATE} Hz stereo  ·  dBFS\n\n");
    let activity = match levels {
        None => "Waiting for audio",
        Some(levels) if levels.iter().all(|&db| db <= FLOOR_DB) => "Silence",
        Some(_) => "Capturing audio",
    };
    let levels = levels.unwrap_or([FLOOR_DB; BANDS]);
    for row in 0..8 {
        let threshold = -(row as f32) * 10.0 - 5.0;
        text.push_str(if row == 0 {
            "  -5 "
        } else if row == 7 {
            " -75 "
        } else {
            "     "
        });
        for db in levels {
            text.push(if db >= threshold { '█' } else { ' ' });
        }
        text.push_str(" |\n");
    }
    text.push_str("     50 Hz      1 kHz  16 kHz\n");
    text.push_str(activity);
    text.push_str("  ·  Ctrl-C to close\n");
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opposing_stereo_tones_peak_in_the_expected_band_and_clear_on_silence() {
        let mut spectrum = Spectrum::new();
        let bin = 85;
        spectrum.samples.extend((0..WINDOW).map(|i| {
            let v = (TAU * bin as f32 * i as f32 / WINDOW as f32).sin();
            [v, -v]
        }));
        let levels = spectrum.levels().unwrap();
        let peak = levels
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.total_cmp(b.1))
            .unwrap()
            .0;
        assert!(
            (spectrum.edges[peak]..spectrum.edges[peak + 1]).contains(&bin)
        );
        assert!(levels[peak] > -0.1);
        for _ in 0..18 {
            spectrum.push(&[0; BLOCK_BYTES]);
        }
        assert_eq!(spectrum.levels(), Some([FLOOR_DB; BANDS]));
    }
}
