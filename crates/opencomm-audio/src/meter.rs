//! Ballistics of the level meters.

use opencomm_core::{
    MAX_CHANNELS,
    levels::{FLOOR_DBFS, Level, Meters},
    model::ChannelIndex,
};
use std::sync::Arc;

const RMS_TAU_S: f32 = 0.300;
const PEAK_FALL_DB_PER_S: f32 = 20.0;
const HOLD_S: f32 = 1.5;

fn to_dbfs(linear: f32) -> f32 {
    if linear > 1e-6 {
        20.0 * linear.log10()
    } else {
        FLOOR_DBFS
    }
}

#[derive(Clone, Copy, Default)]
struct ChannelState {
    peak: f32,
    mean_square: f32,
    hold: f32,
    hold_left_s: f32,
}

/// Measures the channels of one stream and publishes them in the shared [`Meters`].
pub struct MeterBank {
    /// One for each metered channel.
    state: Vec<ChannelState>,
    /// Channels of the device, which may have more than can be metered.
    stride: usize,
    rate: f32,
    out: Arc<Meters>,
}

impl MeterBank {
    pub fn new(channels: u16, rate: u32, out: Arc<Meters>) -> Self {
        Self {
            state: vec![ChannelState::default(); usize::from(channels.min(MAX_CHANNELS))],
            stride: usize::from(channels.max(1)),
            rate: rate as f32,
            out,
        }
    }

    /// Takes interleaved audio of any length; 5 to 20 ms are ideal.
    pub fn process(&mut self, interleaved: &[f32]) {
        let frames = interleaved.len() / self.stride;
        if frames == 0 {
            return;
        }
        let dt = frames as f32 / self.rate;
        let keep = (-dt / RMS_TAU_S).exp();
        let fall = 10f32.powf(-PEAK_FALL_DB_PER_S * dt / 20.0);
        for (index, st) in self.state.iter_mut().enumerate() {
            let (mut peak, mut sum) = (0f32, 0f32);
            for &s in interleaved[index..].iter().step_by(self.stride) {
                if s.is_finite() {
                    peak = peak.max(s.abs());
                    sum += s * s;
                }
            }
            let mean_square = sum / frames as f32;
            if mean_square.is_finite() {
                st.mean_square = st.mean_square * keep + mean_square * (1.0 - keep);
            }
            st.peak = peak.max(st.peak * fall);
            if peak >= st.hold || st.hold_left_s <= 0.0 {
                st.hold = st.peak;
                st.hold_left_s = HOLD_S;
            } else {
                st.hold_left_s -= dt;
            }
            if let Some(channel) = ChannelIndex::from_buffer_index(index) {
                let level = Level {
                    peak_dbfs: to_dbfs(st.peak),
                    rms_dbfs: to_dbfs(st.mean_square.sqrt()),
                    hold_dbfs: to_dbfs(st.hold),
                };
                self.out.set_level(channel, level);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_util::{channel, sine};

    #[test]
    fn a_known_sine_gives_the_right_values() {
        let meters = Arc::new(Meters::new());
        meters.begin(2);
        let mut bank = MeterBank::new(2, 48_000, meters.clone());
        let left = sine(48_000, 1000.0, 0.5, 3.0);
        let interleaved: Vec<f32> = left.iter().flat_map(|&v| [v, 0.0]).collect();
        for block in interleaved.chunks(960) {
            bank.process(block);
        }
        let level = meters.level(channel(1)).unwrap();
        assert!((level.peak_dbfs + 6.02).abs() < 0.05, "{level:?}");
        assert!((level.rms_dbfs + 9.03).abs() < 0.05, "{level:?}");
        assert_eq!(meters.level(channel(2)), Some(Level::SILENCE));

        // One second of silence: the peak falls by 20 dB, the hold stays for 1.5 s.
        for _ in 0..100 {
            bank.process(&[0.0; 960]);
        }
        let level = meters.level(channel(1)).unwrap();
        assert!((level.peak_dbfs + 26.02).abs() < 0.1, "{level:?}");
        assert!((level.hold_dbfs + 6.02).abs() < 0.05, "{level:?}");
        for _ in 0..100 {
            bank.process(&[0.0; 960]);
        }
        assert!(meters.level(channel(1)).unwrap().hold_dbfs < -30.0);
    }

    #[test]
    fn bad_samples_and_very_wide_devices_are_harmless() {
        let meters = Arc::new(Meters::new());
        meters.begin(200);
        let mut bank = MeterBank::new(200, 48_000, meters.clone());
        let mut block = vec![0.0; 200 * 480];
        for frame in block.chunks_mut(200) {
            frame[0] = f32::NAN;
            frame[1] = f32::INFINITY;
            frame[127] = 1.0;
            frame[128] = 0.5;
        }
        bank.process(&block);
        assert_eq!(meters.level(channel(1)), Some(Level::SILENCE));
        assert_eq!(meters.level(channel(2)), Some(Level::SILENCE));
        assert_eq!(meters.level(channel(128)).unwrap().peak_dbfs, 0.0);
    }
}
