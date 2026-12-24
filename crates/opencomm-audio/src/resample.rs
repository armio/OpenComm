//! Streaming polyphase FIR, from any input rate to 16 kHz mono.
//!
//! 48, 96 and 192 kHz reduce to plain decimation by 3, 6 and 12; 44.1 kHz is 160/441. One code
//! path, any block size, exact long-term rate, more than 75 dB alias rejection.

use opencomm_core::SAMPLE_RATE_HZ as OUT_RATE;
use std::{f64::consts::PI, ops::RangeInclusive, sync::Arc};

const RATES: RangeInclusive<u32> = 8_000..=768_000;
const STOP_HZ: f64 = 8_200.0;
const PASS_HZ: f64 = 7_000.0;
const ATTENUATION_DB: f64 = 80.0;
/// 12 dB over full scale. More can only come from a broken driver.
const LIMIT: f32 = 4.0;

/// Coefficients, shared by all channels of a stream.
pub struct Filter {
    /// The rate ratio out/in is `up / down`, reduced.
    up: usize,
    down: usize,
    /// Per phase, a multiple of 8. 0 when the input already has the right rate.
    taps: usize,
    /// `up` rows of `taps`, each reversed in time.
    coeffs: Vec<f32>,
}

fn gcd(a: u32, b: u32) -> u32 {
    if b == 0 { a } else { gcd(b, a % b) }
}

fn bessel_i0(x: f64) -> f64 {
    let (mut sum, mut term, mut k) = (1.0, 1.0, 1.0);
    while term > sum * 1e-12 {
        term *= (x / (2.0 * k)).powi(2);
        sum += term;
        k += 1.0;
    }
    sum
}

impl Filter {
    pub fn supports(rate: u32) -> bool {
        RATES.contains(&rate)
    }

    /// `None` when the rate is not supported.
    pub fn new(in_rate: u32) -> Option<Arc<Self>> {
        if !Self::supports(in_rate) {
            return None;
        }
        let divisor = gcd(in_rate, OUT_RATE);
        let (up, down) = ((OUT_RATE / divisor) as usize, (in_rate / divisor) as usize);
        if up == down {
            return Some(Arc::new(Self {
                up,
                down,
                taps: 0,
                coeffs: vec![],
            }));
        }
        let fs = f64::from(in_rate);
        // Below 16 kHz the band edges follow the Nyquist frequency of the input.
        let scale = (fs / f64::from(OUT_RATE)).min(1.0);
        let (pass, stop) = (PASS_HZ * scale, STOP_HZ * scale);
        // Kaiser window design. Lengths are in input samples.
        let width = 2.0 * PI * (stop - pass) / fs;
        let taps =
            (((ATTENUATION_DB - 7.95) / (2.285 * width)).ceil() as usize + 1).next_multiple_of(8);
        let beta = 0.1102 * (ATTENUATION_DB - 8.7);
        let cutoff = (pass + stop) / 2.0 / fs;
        let half = taps as f64 / 2.0;
        let mut coeffs = vec![0f32; up * taps];
        let mut raw = vec![0f64; taps];
        for (phase, row) in coeffs.chunks_exact_mut(taps).enumerate() {
            // The output instant lies `phase / up` input samples after the centre of the window.
            let fraction = phase as f64 / up as f64;
            for (i, r) in raw.iter_mut().enumerate() {
                let t = i as f64 - (half - 1.0) - fraction;
                let window = (1.0 - (t / half).powi(2)).max(0.0).sqrt();
                let sinc = if t.abs() < 1e-9 {
                    2.0 * cutoff
                } else {
                    (2.0 * PI * cutoff * t).sin() / (PI * t)
                };
                *r = sinc * bessel_i0(beta * window);
            }
            let dc: f64 = raw.iter().sum(); // unity gain for each phase
            for (c, r) in row.iter_mut().zip(&raw) {
                *c = (r / dc) as f32;
            }
        }
        Some(Arc::new(Self {
            up,
            down,
            taps,
            coeffs,
        }))
    }
}

/// State of one channel. Output sample `n` is the input at time `n / 16000`, without delay.
pub struct Resampler {
    filter: Arc<Filter>,
    /// Input that is still needed.
    history: Vec<f32>,
    /// Start of the filter window in `history`.
    pos: usize,
    phase: usize,
}

fn dot(a: &[f32], b: &[f32]) -> f32 {
    // Eight independent sums, so that the compiler can use vector instructions.
    let mut acc = [0f32; 8];
    for (x, y) in a.as_chunks::<8>().0.iter().zip(b.as_chunks::<8>().0) {
        // Not a range: without optimization that takes twice as long, and then a debug build cannot
        // follow 16 channels in real time.
        let mut i = 0;
        while i < 8 {
            acc[i] += x[i] * y[i];
            i += 1;
        }
    }
    acc.iter().sum()
}

impl Resampler {
    pub fn new(filter: Arc<Filter>) -> Self {
        // Zeros first, so that the first output is centred on the first input sample.
        let history = vec![0.0; (filter.taps / 2).saturating_sub(1)];
        Self {
            filter,
            history,
            pos: 0,
            phase: 0,
        }
    }

    pub fn reset(&mut self) {
        *self = Self::new(self.filter.clone());
    }

    /// Takes input of any length and appends the finished 16 kHz samples to `out`. NaN and infinite
    /// samples become silence.
    pub fn process(&mut self, input: impl Iterator<Item = f32>, out: &mut Vec<f32>) {
        let clean = input.map(|s| {
            if s.is_finite() {
                s.clamp(-LIMIT, LIMIT)
            } else {
                0.0
            }
        });
        let f = &*self.filter;
        if f.taps == 0 {
            out.extend(clean);
            return;
        }
        self.history.extend(clean);
        while self.pos + f.taps <= self.history.len() {
            let row = &f.coeffs[self.phase * f.taps..][..f.taps];
            out.push(dot(row, &self.history[self.pos..][..f.taps]));
            self.phase += f.down;
            self.pos += self.phase / f.up;
            self.phase %= f.up;
        }
        // `pos` may be past the end when one output step is longer than what is left.
        let used = self.pos.min(self.history.len());
        self.history.drain(..used);
        self.pos -= used;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_util::{rms, sine};

    const TEST_RATES: [u32; 9] = [
        8_000, 16_000, 32_000, 44_100, 47_952, 48_000, 88_200, 96_000, 192_000,
    ];

    fn resample(rate: u32, input: &[f32], block: usize) -> Vec<f32> {
        let mut resampler = Resampler::new(Filter::new(rate).unwrap());
        let mut out = vec![];
        for b in input.chunks(block) {
            resampler.process(b.iter().copied(), &mut out);
        }
        out
    }

    #[test]
    fn output_is_exact_in_length_time_and_level() {
        for rate in TEST_RATES {
            let out = resample(rate, &sine(rate, 1000.0, 0.5, 2.0), 512);
            let missing = 32_000 - out.len() as i64;
            let latency = Filter::new(rate).unwrap().taps as f64 / 2.0 / f64::from(rate);
            assert!(
                missing >= 0 && missing as f64 <= latency * 16_000.0 + 2.0,
                "{rate}: {missing} missing"
            );
            let ideal = sine(16_000, 1000.0, 0.5, 2.0);
            let error: Vec<f32> = out[1000..30_000]
                .iter()
                .zip(&ideal[1000..])
                .map(|(a, b)| a - b)
                .collect();
            let snr = 20.0 * (rms(&ideal) / rms(&error)).log10();
            assert!(snr > 60.0, "{rate}: {snr:.1} dB");
        }
    }

    #[test]
    fn the_block_size_does_not_change_the_result() {
        for rate in TEST_RATES {
            let input = sine(rate, 700.0, 0.5, 0.3);
            let whole = resample(rate, &input, input.len());
            for block in [1, 7, 128, 480, 1023] {
                assert_eq!(resample(rate, &input, block), whole, "{rate}/{block}");
            }
        }
    }

    #[test]
    fn aliases_are_rejected_and_the_speech_band_is_flat() {
        for rate in TEST_RATES.into_iter().filter(|r| *r > 18_500) {
            let level = |hz| {
                let out = resample(rate, &sine(rate, hz, 1.0, 1.0), 480);
                20.0 * (rms(&out[500..15_000]) / 0.5f64.sqrt()).log10()
            };
            for hz in [8_300.0, 9_000.0, 12_000.0, 15_500.0] {
                if hz * 2.0 < f64::from(rate) {
                    let db = level(hz);
                    assert!(db < -75.0, "{rate}: {hz} Hz leaks at {db:.1} dB");
                }
            }
            for hz in [100.0, 3_400.0, 6_900.0] {
                let db = level(hz);
                assert!(db.abs() < 0.1, "{rate}: {hz} Hz at {db:.2} dB");
            }
        }
    }

    #[test]
    fn bad_samples_and_rates_are_harmless() {
        let mut input = sine(48_000, 1000.0, 0.5, 0.5);
        input[100] = f32::NAN;
        input[101] = f32::INFINITY;
        input[102] = 1e37;
        assert!(resample(48_000, &input, 480).iter().all(|s| s.abs() < 8.0));
        assert!(Filter::new(0).is_none());
        assert!(Filter::new(u32::MAX).is_none());
    }
}
