//! Utterance segmentation on top of any [`FrameVad`].
//!
//! ```text
//!          p >= open            min_speech reached
//!   Idle ------------> Onset -------------------------> Open  -- SpeechStarted
//!    ^                   |                               |
//!    |  onset_gap        |                               | silence >= close_silence
//!    +<------------------+                               |   -> SegmentReady | SpeechDiscarded
//!    +<--------------------------------------------------+
//!                                                        | length >= max_segment
//!                                                        +-> SegmentReady{continues}, SpeechStarted, stays Open
//! ```
//! Every `SpeechStarted` is followed by exactly one `SegmentReady` or `SpeechDiscarded`
//! on the same channel (call [`Segmenter::flush`] at end of stream).
use crate::{FrameVad, SAMPLE_RATE};
use opencomm_core::{
    config::{VadConfig, VadPreset},
    model::ChannelIndex,
};
use std::collections::VecDeque;

/// All durations are milliseconds and are rounded up to whole detector frames.
#[derive(Debug, Clone, PartialEq)]
pub struct SegmenterConfig {
    /// Probability needed to begin an utterance.
    pub open_threshold: f32,
    /// Probability needed to keep it going (hysteresis, below `open_threshold`).
    pub close_threshold: f32,
    /// Accumulated speech needed before an utterance is announced.
    pub min_speech_ms: u32,
    /// A pause this long before `min_speech_ms` is reached cancels the onset (clicks, thumps).
    pub onset_gap_ms: u32,
    /// Audio kept before the first speech frame.
    pub pre_roll_ms: u32,
    /// Audio kept after the last speech frame.
    pub post_roll_ms: u32,
    /// Silence that ends an utterance.
    pub close_silence_ms: u32,
    /// Extra wait that joins utterances separated by short gaps. Adds the same latency.
    pub merge_gap_ms: u32,
    /// Utterances with less accumulated speech than this are discarded at close.
    pub min_utterance_ms: u32,
    /// Past this length a pause of `soft_silence_ms` is enough to end the segment.
    pub soft_max_ms: u32,
    pub soft_silence_ms: u32,
    /// Hard limit. The segment is cut inside the last `split_search_ms`: in a pause, or at the
    /// quietest point when there is none.
    pub max_segment_ms: u32,
    pub split_search_ms: u32,
    /// Frames below this level are silence and do not run the detector. RMS above 150 Hz, dBFS.
    pub gate_dbfs: f32,
    /// To begin an utterance a frame must also exceed the adaptive noise floor by this much.
    pub min_snr_db: f32,
    /// Segments of 1 s or more whose level varies less than this are discarded (tones, pads, hum).
    pub min_level_spread_db: f32,
}

impl Default for SegmenterConfig {
    fn default() -> Self {
        Self::from_sensitivity(50)
    }
}

impl SegmenterConfig {
    /// The single user-facing control. 0 = only clear, close speech. 100 = catch everything.
    pub fn from_sensitivity(sensitivity: u8) -> Self {
        let s = f32::from(sensitivity.min(100)) / 100.0;
        // piecewise linear through (0, a), (50, b), (100, c)
        let lerp = |a: f32, b: f32, c: f32| {
            if s < 0.5 {
                a + (b - a) * s * 2.0
            } else {
                b + (c - b) * (s - 0.5) * 2.0
            }
        };
        // 128 ms is exactly 4 Silero frames. Values tuned for `FusedVad`.
        Self {
            open_threshold: lerp(0.88, 0.72, 0.50),
            close_threshold: lerp(0.55, 0.42, 0.35),
            min_speech_ms: lerp(200.0, 128.0, 96.0) as u32,
            onset_gap_ms: 160,
            pre_roll_ms: 300,
            post_roll_ms: 200,
            close_silence_ms: 700,
            merge_gap_ms: 0,
            min_utterance_ms: 0,
            soft_max_ms: 10_000,
            soft_silence_ms: 250,
            max_segment_ms: 15_000,
            split_search_ms: 2_000,
            gate_dbfs: lerp(-50.0, -65.0, -75.0),
            min_snr_db: lerp(3.0, 0.0, 0.0),
            min_level_spread_db: 3.0,
        }
    }

    /// Applies in this order: `sensitivity`, `preset`, `advanced`, then the gate of the channel.
    /// Clamps everything, so it cannot fail.
    pub fn resolve(vad: &VadConfig, channel_gate_dbfs: Option<f64>) -> Self {
        fn set<T>(field: &mut T, value: Option<T>) {
            if let Some(value) = value {
                *field = value;
            }
        }
        let mut config = Self::from_sensitivity(vad.sensitivity);
        if vad.preset == VadPreset::PartyLine {
            config.close_silence_ms = 400;
        }
        let a = &vad.advanced;
        set(
            &mut config.open_threshold,
            a.open_threshold.map(|v| v as f32),
        );
        set(
            &mut config.close_threshold,
            a.close_threshold.map(|v| v as f32),
        );
        set(&mut config.min_speech_ms, a.min_speech_ms);
        set(&mut config.pre_roll_ms, a.pre_roll_ms);
        set(&mut config.post_roll_ms, a.post_roll_ms);
        set(&mut config.close_silence_ms, a.close_silence_ms);
        set(&mut config.max_segment_ms, a.max_segment_ms);
        set(&mut config.min_snr_db, a.min_snr_db.map(|v| v as f32));
        set(&mut config.gate_dbfs, channel_gate_dbfs.map(|v| v as f32));
        config.sanitized()
    }

    /// Clamps every field to a usable range. Never fails, so a bad config file cannot stop capture.
    pub fn sanitized(&self) -> Self {
        let f =
            |v: f32, lo: f32, hi: f32, def: f32| if v.is_finite() { v.clamp(lo, hi) } else { def };
        let open = f(self.open_threshold, 0.05, 0.99, 0.72);
        let max = self.max_segment_ms.clamp(2_000, 29_000); // the speech models take 30 s
        Self {
            open_threshold: open,
            close_threshold: f(self.close_threshold, 0.01, open, open * 0.6),
            min_speech_ms: self.min_speech_ms.clamp(1, 1_000),
            onset_gap_ms: self.onset_gap_ms.clamp(1, 1_000),
            pre_roll_ms: self.pre_roll_ms.min(1_000),
            post_roll_ms: self.post_roll_ms.min(1_000),
            close_silence_ms: self.close_silence_ms.clamp(100, 5_000),
            merge_gap_ms: self.merge_gap_ms.min(5_000),
            min_utterance_ms: self.min_utterance_ms.min(2_000),
            soft_max_ms: self.soft_max_ms.clamp(1_000, max),
            soft_silence_ms: self.soft_silence_ms.clamp(32, 5_000),
            max_segment_ms: max,
            split_search_ms: self.split_search_ms.clamp(100, max / 2),
            gate_dbfs: f(self.gate_dbfs, -100.0, -10.0, -65.0),
            min_snr_db: f(self.min_snr_db, 0.0, 30.0, 0.0),
            min_level_spread_db: f(self.min_level_spread_db, 0.0, 12.0, 3.0),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Segment {
    pub channel: ChannelIndex,
    /// Position of `samples[0]`, in 16 kHz samples since stream start.
    pub start: u64,
    /// 16 kHz mono, including pre-roll and post-roll.
    pub samples: Vec<f32>,
    /// First and one past the last sample judged to be speech, same clock as `start`.
    pub speech_start: u64,
    pub speech_end: u64,
    /// Stream position at which the segment was emitted. `emitted_at - speech_end` is the latency.
    pub emitted_at: u64,
    /// Mean speech probability over speech frames.
    pub confidence: f32,
    /// Loudest frame and adaptive noise floor, RMS above 150 Hz in dBFS.
    pub peak_dbfs: f32,
    pub noise_floor_dbfs: f32,
    /// This segment was cut out of the middle of continuous speech and another one follows.
    pub continues: bool,
    /// This segment is the continuation of the previous one.
    pub continued: bool,
}

impl Segment {
    pub fn start_secs(&self) -> f64 {
        self.start as f64 / f64::from(SAMPLE_RATE)
    }
    pub fn duration_secs(&self) -> f64 {
        self.samples.len() as f64 / f64::from(SAMPLE_RATE)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiscardReason {
    /// Less speech than `min_utterance_ms`, or none after a forced split.
    TooShort,
    /// Constant level: tone, hum or a sustained musical pad.
    Steady,
}

#[derive(Debug, Clone, PartialEq)]
pub enum VadEvent {
    /// Speech is confirmed. `time` is where the first speech frame began.
    SpeechStarted {
        channel: ChannelIndex,
        time: u64,
    },
    SegmentReady(Segment),
    SpeechDiscarded {
        channel: ChannelIndex,
        time: u64,
        /// One past the last sample judged to be speech.
        end: u64,
        reason: DiscardReason,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Idle,
    Onset,
    Open,
}

#[derive(Debug, Clone, Copy)]
struct FrameInfo {
    db: f32,
    prob: f32,
    speech: bool,
}

/// The per-channel state machine. Memory is bounded by `max_segment_ms` plus the pre-roll.
pub struct Segmenter<V: FrameVad> {
    channel: ChannelIndex,
    cfg: SegmenterConfig,
    vad: V,
    len: usize,
    state: State,
    /// Samples that do not yet fill a frame.
    partial: Vec<f32>,
    audio: VecDeque<f32>,
    info: VecDeque<FrameInfo>,
    /// Stream position of `audio[0]`. `audio` holds exactly `info.len()` frames.
    base: u64,
    /// Index into `info` of the first frame of the current onset or segment (after pre-roll).
    first: usize,
    /// Speech frames since `first`, and one past the last of them.
    speech_frames: usize,
    speech_end: usize,
    continued: bool,
    floor_db: f32,
    floor_known: bool,
    quiet_frames: usize,
    asleep: bool,
    hp: HighPass,
}

impl<V: FrameVad> Segmenter<V> {
    pub fn new(channel: ChannelIndex, vad: V, cfg: &SegmenterConfig) -> Self {
        let len = vad.frame_len().max(1);
        Self {
            channel,
            cfg: cfg.sanitized(),
            vad,
            len,
            state: State::Idle,
            partial: Vec::with_capacity(len),
            audio: VecDeque::new(),
            info: VecDeque::new(),
            base: 0,
            first: 0,
            speech_frames: 0,
            speech_end: 0,
            continued: false,
            floor_db: -90.0,
            floor_known: false,
            quiet_frames: 0,
            asleep: true,
            hp: HighPass::default(),
        }
    }

    /// Hot reload. Takes effect on the next frame; an open utterance is kept.
    pub fn set_config(&mut self, cfg: &SegmenterConfig) {
        self.cfg = cfg.sanitized();
    }
    pub fn config(&self) -> &SegmenterConfig {
        &self.cfg
    }
    /// True between `SpeechStarted` and the event that ends it.
    pub fn is_speaking(&self) -> bool {
        self.state == State::Open
    }
    pub fn noise_floor_dbfs(&self) -> f32 {
        self.floor_db
    }
    /// Samples received (plus gaps) since stream start.
    pub fn position(&self) -> u64 {
        self.base + (self.audio.len() + self.partial.len()) as u64
    }
    /// Samples currently held.
    pub fn buffered(&self) -> usize {
        self.audio.len() + self.partial.len()
    }

    /// Feeds any number of 16 kHz mono samples. Events are appended to `out`.
    /// Non-finite samples become 0 and absurd ones are clamped, so a broken driver cannot poison the state.
    pub fn push(&mut self, samples: &[f32], out: &mut Vec<VadEvent>) {
        let mut rest = samples;
        while !rest.is_empty() {
            let n = (self.len - self.partial.len()).min(rest.len());
            self.partial.extend(rest[..n].iter().map(|x| {
                if x.is_finite() {
                    x.clamp(-8.0, 8.0)
                } else {
                    0.0
                }
            }));
            rest = &rest[n..];
            if self.partial.len() == self.len {
                let mut frame = std::mem::take(&mut self.partial);
                self.frame(&frame, out);
                frame.clear();
                self.partial = frame;
            }
        }
    }

    /// Reports `lost` samples that never arrived (device unplugged, overrun). Ends any open
    /// utterance and advances the clock, so later time stamps stay correct.
    pub fn gap(&mut self, lost: u64, out: &mut Vec<VadEvent>) {
        self.seek(self.position().saturating_add(lost), out);
    }

    /// Ends any open utterance, forgets the past and goes on at `position`, forward or backward: a
    /// new stream starts at 0 again.
    pub fn seek(&mut self, position: u64, out: &mut Vec<VadEvent>) {
        self.flush(out);
        self.base = position;
        self.audio.clear();
        self.info.clear();
        self.partial.clear();
        self.vad.reset();
        self.hp = HighPass::default();
        self.asleep = true;
        self.quiet_frames = 0;
    }

    /// Ends any open utterance now (end of stream, channel disabled).
    pub fn flush(&mut self, out: &mut Vec<VadEvent>) {
        if self.state == State::Open {
            self.close(out);
        }
        self.go_idle(self.info.len());
    }

    fn frames(&self, ms: u32) -> usize {
        (ms as usize * SAMPLE_RATE as usize / 1000).div_ceil(self.len)
    }
    fn at(&self, frame: usize) -> u64 {
        self.base + (frame * self.len) as u64
    }

    fn frame(&mut self, frame: &[f32], out: &mut Vec<VadEvent>) {
        let db = self.hp.level_db(frame);
        let audible = db >= self.cfg.gate_dbfs;
        self.quiet_frames = if audible { 0 } else { self.quiet_frames + 1 };
        let prob = self.classify(frame, audible);
        let threshold = if self.state == State::Idle {
            self.cfg.open_threshold
        } else {
            self.cfg.close_threshold
        };
        let loud = self.state == State::Open
            || !self.floor_known
            || db >= self.floor_db + self.cfg.min_snr_db;
        let speech = audible && loud && prob >= threshold;
        self.track_floor(db, prob);
        self.audio.extend(frame);
        self.info.push_back(FrameInfo { db, prob, speech });

        let now = self.info.len();
        if speech {
            if self.state == State::Idle {
                self.state = State::Onset;
                self.first = now - 1;
                self.speech_frames = 0;
            }
            self.speech_frames += 1;
            self.speech_end = now;
        }
        match self.state {
            State::Idle => self.trim_idle(),
            State::Onset => {
                if self.speech_frames >= self.frames(self.cfg.min_speech_ms) {
                    self.state = State::Open;
                    out.push(VadEvent::SpeechStarted {
                        channel: self.channel,
                        time: self.at(self.first),
                    });
                } else if now - self.speech_end >= self.frames(self.cfg.onset_gap_ms) {
                    self.go_idle(0);
                }
            }
            State::Open => {
                let start = self.segment_start();
                let length = now - start;
                let wait = if length >= self.frames(self.cfg.soft_max_ms) {
                    self.cfg.soft_silence_ms.min(self.cfg.close_silence_ms)
                } else {
                    self.cfg.close_silence_ms + self.cfg.merge_gap_ms
                };
                if now - self.speech_end >= self.frames(wait) {
                    self.close(out);
                } else if length >= self.frames(self.cfg.max_segment_ms) {
                    self.split(out);
                }
            }
        }
    }

    /// Runs the detector unless the channel has been below the gate for a while.
    fn classify(&mut self, frame: &[f32], audible: bool) -> f32 {
        const SLEEP_MS: u32 = 500;
        const WARM_UP_FRAMES: usize = 6;
        if self.asleep {
            if !audible {
                return 0.0;
            }
            // give the network the context it missed, so the first phoneme is judged fairly
            self.asleep = false;
            let from = self.info.len().saturating_sub(WARM_UP_FRAMES);
            for i in from..self.info.len() {
                let past: Vec<f32> = self
                    .audio
                    .range(i * self.len..(i + 1) * self.len)
                    .copied()
                    .collect();
                self.vad.predict(&past);
            }
        } else if self.quiet_frames > self.frames(SLEEP_MS) && self.state == State::Idle {
            self.asleep = true;
            self.vad.reset();
            return 0.0;
        }
        let p = self.vad.predict(frame);
        if p.is_finite() { p } else { 0.0 }
    }

    /// Follows the level of non-speech frames: falls quickly, rises with a time constant of about 1 s.
    fn track_floor(&mut self, db: f32, prob: f32) {
        let db = db.max(-90.0);
        if !self.floor_known {
            if prob < self.cfg.close_threshold {
                self.floor_db = db;
                self.floor_known = true;
            }
        } else if db < self.floor_db {
            self.floor_db += 0.2 * (db - self.floor_db);
        } else if prob < self.cfg.close_threshold && self.state != State::Open {
            let dt = self.len as f32 / SAMPLE_RATE as f32;
            self.floor_db += dt * (db - self.floor_db);
        }
    }

    fn segment_start(&self) -> usize {
        if self.continued {
            self.first
        } else {
            self.first.saturating_sub(self.frames(self.cfg.pre_roll_ms))
        }
    }

    fn trim_idle(&mut self) {
        let keep = self.frames(self.cfg.pre_roll_ms).max(1);
        self.drop_front(self.info.len().saturating_sub(keep));
    }

    fn drop_front(&mut self, frames: usize) {
        self.info.drain(..frames);
        self.audio.drain(..frames * self.len);
        self.base += (frames * self.len) as u64;
    }

    /// Back to idle, forgetting `consumed` frames that already belong to an emitted segment.
    fn go_idle(&mut self, consumed: usize) {
        self.drop_front(consumed);
        self.state = State::Idle;
        self.continued = false;
        self.first = 0;
        self.speech_frames = 0;
        self.speech_end = 0;
        self.trim_idle();
    }

    fn close(&mut self, out: &mut Vec<VadEvent>) {
        let end = (self.speech_end + self.frames(self.cfg.post_roll_ms)).min(self.info.len());
        // the tail of a forced split may be one word: only drop it when it holds no speech at all
        let min = if self.continued {
            1
        } else {
            self.frames(self.cfg.min_utterance_ms)
        };
        let reason = if self.speech_frames < min {
            Some(DiscardReason::TooShort)
        } else if !self.continued && self.is_steady() {
            Some(DiscardReason::Steady)
        } else {
            None
        };
        match reason {
            Some(reason) => {
                let time = self.at(self.first);
                let end = self.at(self.speech_end).max(time);
                out.push(VadEvent::SpeechDiscarded {
                    channel: self.channel,
                    time,
                    end,
                    reason,
                });
            }
            None => {
                let s = self.segment(end, false);
                out.push(VadEvent::SegmentReady(s));
            }
        }
        self.go_idle(end);
    }

    /// Forced cut in a pause of the recent past, or at its quietest point. No audio is lost or
    /// repeated.
    fn split(&mut self, out: &mut Vec<VadEvent>) {
        if !self.continued && self.is_steady() {
            let time = self.at(self.first);
            let end = self.at(self.speech_end);
            out.push(VadEvent::SpeechDiscarded {
                channel: self.channel,
                time,
                end,
                reason: DiscardReason::Steady,
            });
            self.go_idle(self.info.len());
            return;
        }
        let now = self.info.len();
        let window = self
            .frames(self.cfg.split_search_ms)
            .max(3)
            // Never inside the pre-roll: the part before the cut must contain speech.
            .min(now.saturating_sub(self.first + 1));
        // Average about 100 ms so a single closure inside a word does not win. The judgement of the
        // detector comes first: the automatic gain of an intercom lifts the noise in a pause, and
        // then the pause is not the quietest point. The level decides between equals.
        let half = (self.frames(100) / 2).max(1);
        let score = |i: usize| {
            let (a, b) = (i.saturating_sub(half), (i + half).min(now));
            let (mut speech, mut level) = (0.0, 0.0);
            for f in self.info.range(a..b) {
                speech += f32::from(u8::from(f.speech));
                level += f.db.max(-90.0) + 6.0 * f.prob;
            }
            let count = (b - a) as f32;
            (speech / count, level / count)
        };
        let cut = (now - window..now)
            .map(|i| (i, score(i)))
            .min_by(|(_, a), (_, b)| a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1)))
            .map_or(now, |(i, _)| i);
        let s = self.segment(cut, true);
        out.push(VadEvent::SegmentReady(s));
        self.drop_front(cut);
        self.first = 0;
        self.continued = true;
        self.speech_frames = self.info.iter().filter(|f| f.speech).count();
        self.speech_end = self
            .info
            .iter()
            .rposition(|f| f.speech)
            .map_or(0, |i| i + 1);
        out.push(VadEvent::SpeechStarted {
            channel: self.channel,
            time: self.base,
        });
    }

    fn segment(&self, end: usize, continues: bool) -> Segment {
        let start = self.segment_start();
        let speech = || self.info.range(self.first..end).filter(|f| f.speech);
        let n = speech().count().max(1) as f32;
        Segment {
            channel: self.channel,
            start: self.at(start),
            samples: self
                .audio
                .range(start * self.len..end * self.len)
                .copied()
                .collect(),
            speech_start: self.at(self.first),
            speech_end: self.at(self.speech_end.min(end)),
            emitted_at: self.at(self.info.len()),
            confidence: speech().map(|f| f.prob).sum::<f32>() / n,
            peak_dbfs: self
                .info
                .range(start..end)
                .map(|f| f.db)
                .fold(-120.0, f32::max),
            noise_floor_dbfs: self.floor_db,
            continues,
            continued: self.continued,
        }
    }

    fn is_steady(&self) -> bool {
        let mut db: Vec<f32> = self
            .info
            .range(self.first..self.speech_end)
            .map(|f| f.db)
            .collect();
        if db.len() < self.frames(1000) {
            return false;
        }
        db.sort_by(f32::total_cmp);
        db[db.len() * 9 / 10] - db[db.len() / 10] < self.cfg.min_level_spread_db
    }
}

/// Second order Butterworth high-pass at 150 Hz: hum, stage rumble and PTT thumps do not open the gate.
#[derive(Default)]
struct HighPass {
    z1: f32,
    z2: f32,
}

impl HighPass {
    fn level_db(&mut self, x: &[f32]) -> f32 {
        const B0: f32 = 0.959_203_1;
        const A1: f32 = -1.916_741_2;
        const A2: f32 = 0.920_071_4;
        let mut sum = 0.0;
        for x in x {
            let y = B0 * x + self.z1;
            self.z1 = -2.0 * B0 * x - A1 * y + self.z2;
            self.z2 = B0 * x - A2 * y;
            sum += y * y;
        }
        if !(self.z1.is_finite() && self.z2.is_finite()) {
            *self = Self::default();
            return -120.0;
        }
        // flush denormals once the input is silent
        if self.z1.abs() < 1e-15 {
            self.z1 = 0.0;
        }
        if self.z2.abs() < 1e-15 {
            self.z2 = 0.0;
        }
        10.0 * (sum / x.len().max(1) as f32 + 1e-12).log10()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_applies_sensitivity_preset_advanced_and_gate_in_order() {
        let mut vad = VadConfig::default();
        let c = SegmenterConfig::resolve(&vad, None);
        assert_eq!(c, SegmenterConfig::default());
        assert_eq!(
            (c.open_threshold, c.close_threshold, c.gate_dbfs),
            (0.72, 0.42, -65.0)
        );
        assert_eq!(
            (c.min_speech_ms, c.pre_roll_ms, c.post_roll_ms),
            (128, 300, 200)
        );
        assert_eq!(
            (c.close_silence_ms, c.soft_max_ms, c.max_segment_ms),
            (700, 10_000, 15_000)
        );

        vad.preset = VadPreset::PartyLine;
        assert_eq!(SegmenterConfig::resolve(&vad, None).close_silence_ms, 400);

        vad.sensitivity = 100;
        vad.advanced.close_silence_ms = Some(900);
        vad.advanced.open_threshold = Some(0.6);
        vad.advanced.min_snr_db = Some(6.0);
        let c = SegmenterConfig::resolve(&vad, Some(-40.0));
        assert_eq!((c.close_silence_ms, c.open_threshold), (900, 0.6));
        assert_eq!(
            (c.min_snr_db, c.gate_dbfs, c.min_speech_ms),
            (6.0, -40.0, 96)
        );

        vad.advanced.open_threshold = Some(f64::NAN);
        vad.advanced.max_segment_ms = Some(u32::MAX);
        let c = SegmenterConfig::resolve(&vad, Some(f64::INFINITY));
        assert_eq!(
            (c.open_threshold, c.max_segment_ms, c.gate_dbfs),
            (0.72, 29_000, -65.0)
        );
    }
}
