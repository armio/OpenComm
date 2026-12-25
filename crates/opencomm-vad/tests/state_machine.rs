//! Every transition and boundary of the segmenter, with a detector that is a pure function of
//! the input, so results are exact.
use opencomm_core::model::ChannelIndex;
use opencomm_vad::*;

const F: usize = 256; // 16 ms
const SR: f32 = 16_000.0;

/// Speech whenever the frame RMS is above -40 dBFS. Counts how often it runs.
struct LevelVad(std::sync::Arc<std::sync::atomic::AtomicUsize>);
impl FrameVad for LevelVad {
    fn frame_len(&self) -> usize {
        F
    }
    fn predict(&mut self, f: &[f32]) -> f32 {
        self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let rms = (f.iter().map(|x| x * x).sum::<f32>() / f.len() as f32).sqrt();
        if rms > 0.01 { 0.95 } else { 0.02 }
    }
    fn reset(&mut self) {}
}

const CH3: ChannelIndex = ch(3);
const fn ch(number: u16) -> ChannelIndex {
    ChannelIndex::new(number).unwrap()
}

fn cfg() -> SegmenterConfig {
    // multiples of 16 ms so expected positions are exact
    SegmenterConfig {
        min_speech_ms: 160,
        onset_gap_ms: 80,
        pre_roll_ms: 320,
        post_roll_ms: 160,
        close_silence_ms: 640,
        min_level_spread_db: 0.0,
        ..SegmenterConfig::default()
    }
}
fn seg(c: &SegmenterConfig) -> Segmenter<LevelVad> {
    Segmenter::new(ch(3), LevelVad(Default::default()), c)
}
/// `n` frames of silence, tone at `amp`, or a tone whose level swings like syllables.
fn quiet(n: usize) -> Vec<f32> {
    vec![0.0; n * F]
}
fn tone(n: usize, amp: f32) -> Vec<f32> {
    (0..n * F)
        .map(|i| amp * (std::f32::consts::TAU * 1000.0 * i as f32 / SR).sin())
        .collect()
}
fn talk(n: usize) -> Vec<f32> {
    tone(n, 0.3)
        .iter()
        .enumerate()
        .map(|(i, x)| {
            x * if (i / F / 6).is_multiple_of(2) {
                1.0
            } else {
                0.2
            }
        })
        .collect()
}
fn run(c: &SegmenterConfig, x: &[f32]) -> Vec<VadEvent> {
    let (mut s, mut out) = (seg(c), vec![]);
    s.push(x, &mut out);
    s.flush(&mut out);
    out
}
fn segments(ev: &[VadEvent]) -> Vec<&Segment> {
    ev.iter()
        .filter_map(|e| {
            if let VadEvent::SegmentReady(s) = e {
                Some(s)
            } else {
                None
            }
        })
        .collect()
}
fn cat(parts: &[Vec<f32>]) -> Vec<f32> {
    parts.concat()
}
fn fr(n: usize) -> u64 {
    (n * F) as u64
}

#[test]
fn silence_costs_nothing() {
    let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mut s = Segmenter::new(ch(1), LevelVad(calls.clone()), &cfg());
    let mut out = vec![];
    s.push(&quiet(10_000), &mut out);
    assert!(out.is_empty());
    assert_eq!(calls.load(std::sync::atomic::Ordering::Relaxed), 0);
    assert_eq!(s.buffered(), 20 * F); // only the pre-roll
    assert_eq!(s.position(), fr(10_000));
}

#[test]
fn detector_sleeps_after_half_a_second_and_wakes_with_context() {
    let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let n = || calls.load(std::sync::atomic::Ordering::Relaxed);
    let mut s = Segmenter::new(ch(1), LevelVad(calls.clone()), &cfg());
    let mut out = vec![];
    s.push(&tone(2, 0.3), &mut out);
    s.push(&quiet(1000), &mut out);
    let asleep = n();
    assert!(asleep <= 2 + 33, "{asleep}");
    s.push(&quiet(100), &mut out);
    assert_eq!(n(), asleep);
    s.push(&tone(1, 0.3), &mut out);
    assert_eq!(n(), asleep + 6 + 1);
}

#[test]
fn one_utterance_has_exact_times_and_samples() {
    let x = cat(&[quiet(50), talk(40), quiet(100)]);
    let mut s = seg(&cfg());
    let mut out = vec![];
    s.push(&x, &mut out);
    assert_eq!(out.len(), 2);
    assert_eq!(
        out[0],
        VadEvent::SpeechStarted {
            channel: CH3,
            time: fr(50)
        }
    );
    let g = segments(&out)[0];
    assert_eq!((g.speech_start, g.speech_end), (fr(50), fr(90)));
    assert_eq!(g.start, fr(30)); // 320 ms pre-roll
    assert_eq!(g.samples, x[30 * F..100 * F]); // 160 ms post-roll
    assert_eq!(g.emitted_at, fr(90 + 40)); // 640 ms after the last speech
    assert!(!g.continues && !g.continued && g.channel == CH3 && g.confidence > 0.9);
    assert!((g.start_secs() - 0.48).abs() < 1e-9 && (g.duration_secs() - 1.12).abs() < 1e-9);
}

#[test]
fn speech_started_fires_exactly_at_min_speech() {
    let mut s = seg(&cfg());
    let mut out = vec![];
    s.push(&cat(&[quiet(50), tone(9, 0.3)]), &mut out);
    assert!(out.is_empty() && !s.is_speaking());
    s.push(&tone(1, 0.3), &mut out);
    assert!(matches!(out[..], [VadEvent::SpeechStarted { .. }]) && s.is_speaking());
}

#[test]
fn clicks_and_thumps_never_open() {
    // 9 frames of speech-like level is one short of the minimum
    assert!(run(&cfg(), &cat(&[quiet(50), tone(9, 0.5), quiet(50)])).is_empty());
    // clicks 100 ms apart do not add up, because each gap reaches onset_gap
    let clicks: Vec<f32> = (0..50)
        .flat_map(|_| cat(&[tone(1, 0.9), quiet(6)]))
        .collect();
    assert!(run(&cfg(), &clicks).is_empty());
}

#[test]
fn onset_survives_a_gap_shorter_than_the_limit() {
    let gap = |n| {
        run(
            &cfg(),
            &cat(&[quiet(50), tone(6, 0.3), quiet(n), tone(6, 0.3), quiet(60)]),
        )
    };
    assert_eq!(segments(&gap(4)).len(), 1);
    assert_eq!(segments(&gap(4))[0].speech_start, fr(50));
    assert_eq!(segments(&gap(5)).len(), 0);
}

#[test]
fn pause_closes_only_at_close_silence() {
    let n = |gap| {
        segments(&run(
            &cfg(),
            &cat(&[quiet(30), talk(30), quiet(gap), talk(30), quiet(60)]),
        ))
        .len()
    };
    assert_eq!((n(39), n(40)), (1, 2));
}

#[test]
fn merge_gap_joins_utterances() {
    let x = cat(&[quiet(30), talk(30), quiet(60), talk(30), quiet(100)]);
    assert_eq!(segments(&run(&cfg(), &x)).len(), 2);
    let c = SegmenterConfig {
        merge_gap_ms: 400,
        ..cfg()
    };
    assert_eq!(segments(&run(&c, &x)).len(), 1);
}

#[test]
fn pre_roll_never_overlaps_the_previous_segment() {
    let x = cat(&[quiet(30), talk(30), quiet(40), talk(30), quiet(60)]);
    let c = SegmenterConfig {
        pre_roll_ms: 1000,
        post_roll_ms: 480,
        ..cfg()
    };
    let ev = run(&c, &x);
    let s = segments(&ev);
    assert_eq!(s.len(), 2);
    assert_eq!(s[0].start + s[0].samples.len() as u64, s[1].start);
}

#[test]
fn speech_at_the_very_first_sample() {
    let ev = run(&cfg(), &cat(&[talk(30), quiet(60)]));
    assert_eq!(
        (segments(&ev)[0].start, segments(&ev)[0].speech_start),
        (0, 0)
    );
}

#[test]
fn min_utterance_discards_after_start() {
    let c = SegmenterConfig {
        min_utterance_ms: 320,
        ..cfg()
    };
    let ev = run(&c, &cat(&[quiet(30), tone(19, 0.3), quiet(60)]));
    assert!(matches!(
        ev[..],
        [
            VadEvent::SpeechStarted { .. },
            VadEvent::SpeechDiscarded {
                reason: DiscardReason::TooShort,
                channel: CH3,
                ..
            }
        ]
    ));
    assert_eq!(
        segments(&run(&c, &cat(&[quiet(30), tone(20, 0.3), quiet(60)]))).len(),
        1
    );
}

#[test]
fn steady_tone_is_discarded_but_modulated_speech_is_kept() {
    let c = SegmenterConfig {
        min_level_spread_db: 3.0,
        ..cfg()
    };
    let ev = run(&c, &cat(&[quiet(30), tone(100, 0.3), quiet(60)]));
    assert!(matches!(
        ev[1],
        VadEvent::SpeechDiscarded {
            reason: DiscardReason::Steady,
            ..
        }
    ));
    assert_eq!(
        segments(&run(&c, &cat(&[quiet(30), talk(100), quiet(60)]))).len(),
        1
    );
    // under one second the statistic is unreliable, so a short flat word is kept
    assert_eq!(
        segments(&run(&c, &cat(&[quiet(30), tone(40, 0.3), quiet(60)]))).len(),
        1
    );
    // an endless tone never reaches the transcriber
    let ev = run(&c, &tone(6000, 0.3));
    assert!(segments(&ev).is_empty() && ev.len() > 2);
}

#[test]
fn endless_speech_is_cut_at_the_quietest_point_without_losing_a_sample() {
    let c = SegmenterConfig {
        max_segment_ms: 8000,
        soft_max_ms: 8000,
        ..cfg()
    };
    // continuous sound with one dip (still speech) at frames 450..458, inside the last 2 s of 500
    let mut x = tone(1200, 0.3);
    for v in &mut x[450 * F..458 * F] {
        *v *= 0.1;
    }
    let ev = run(&c, &x);
    let s = segments(&ev);
    let cut = s[0].samples.len() / F;
    assert!((450..=458).contains(&cut), "{cut}");
    assert!(s[0].continues && !s[0].continued && s[1].continued);
    let joined: Vec<f32> = s.iter().flat_map(|s| s.samples.iter().copied()).collect();
    assert_eq!(joined, x);
    assert!(s.iter().all(|s| s.samples.len() <= 8 * 16_000));
    assert!(!s.last().unwrap().continues);
}

/// The automatic gain of an intercom makes the noise in a pause as loud as the speech, so the
/// quietest point is inside a word.
#[test]
fn a_forced_cut_prefers_a_pause_to_a_quieter_word() {
    struct SignVad;
    impl FrameVad for SignVad {
        fn frame_len(&self) -> usize {
            F
        }
        // Negative samples are noise.
        fn predict(&mut self, f: &[f32]) -> f32 {
            if f[0] < 0.0 { 0.05 } else { 0.9 }
        }
        fn reset(&mut self) {}
    }
    let wave = |frames: usize, amp: f32, offset: f32| -> Vec<f32> {
        let tone = tone(frames, amp);
        tone.iter()
            .map(|x| offset.signum() * (x.abs() + 1e-6))
            .collect()
    };
    let mut c = cfg();
    c.max_segment_ms = 4_000; // 250 frames
    c.split_search_ms = 2_000;
    let pause = 180..192;
    let audio = cat(&[
        wave(pause.start, 0.3, 1.0),
        wave(pause.len(), 0.3, -1.0),
        wave(28, 0.3, 1.0),
        wave(8, 0.03, 1.0), // a soft consonant, 20 dB below the pause
        wave(60, 0.3, 1.0),
    ]);
    let mut s = Segmenter::new(CH3, SignVad, &c);
    let mut out = vec![];
    s.push(&audio, &mut out);
    s.flush(&mut out);
    let cut = segments(&out)[0].samples.len() / F;
    assert!(pause.contains(&cut), "{cut}");
}

#[test]
fn soft_limit_uses_a_short_pause() {
    let c = SegmenterConfig {
        soft_max_ms: 3000,
        soft_silence_ms: 160,
        ..cfg()
    };
    let n = |talk1| {
        segments(&run(
            &c,
            &cat(&[quiet(30), talk(talk1), quiet(12), talk(30), quiet(60)]),
        ))
        .len()
    };
    assert_eq!(n(100), 1); // 1.6 s: a 190 ms pause is ignored
    assert_eq!(n(250), 2); // 4 s: the same pause ends the segment
}

#[test]
fn split_tail_without_speech_is_discarded_and_still_paired() {
    let c = SegmenterConfig {
        max_segment_ms: 2000,
        soft_max_ms: 2000,
        pre_roll_ms: 0,
        split_search_ms: 200,
        ..cfg()
    };
    let ev = run(&c, &cat(&[quiet(10), talk(118), quiet(60)]));
    assert!(
        matches!(
            ev.last(),
            Some(VadEvent::SpeechDiscarded {
                reason: DiscardReason::TooShort,
                ..
            })
        ),
        "{}",
        ev.len()
    );
}

#[test]
fn chunk_size_does_not_matter() {
    let x = cat(&[quiet(30), talk(70), quiet(50), talk(1100), quiet(77)]);
    let whole = run(&cfg(), &x);
    for n in [1, 7, 160, 255, 257, 4096] {
        let (mut s, mut out) = (seg(&cfg()), vec![]);
        x.chunks(n).for_each(|c| s.push(c, &mut out));
        s.flush(&mut out);
        assert!(out == whole, "chunk {n}");
    }
}

#[test]
fn gap_closes_the_utterance_and_keeps_the_clock() {
    let (mut s, mut out) = (seg(&cfg()), vec![]);
    s.push(&cat(&[quiet(30), talk(30)]), &mut out);
    s.push(&[0.3; 100], &mut out); // partial frame, lost with the device
    s.gap(16_000, &mut out);
    assert_eq!(segments(&out).len(), 1);
    assert_eq!(s.position(), fr(60) + 100 + 16_000);
    s.push(&cat(&[talk(30), quiet(60)]), &mut out);
    let g = segments(&out)[1];
    assert_eq!(g.start, fr(60) + 100 + 16_000); // pre-roll never reaches across the gap
}

#[test]
fn seek_can_go_back_to_the_start_of_a_new_stream() {
    let (mut s, mut out) = (seg(&cfg()), vec![]);
    s.push(&cat(&[quiet(30), talk(30)]), &mut out);
    s.seek(0, &mut out);
    assert_eq!(
        (segments(&out).len(), s.position(), s.is_speaking()),
        (1, 0, false)
    );
    s.push(&cat(&[quiet(30), talk(30), quiet(60)]), &mut out);
    assert_eq!(segments(&out)[1].speech_start, fr(30));
}

#[test]
fn flush_emits_the_open_utterance() {
    let ev = run(&cfg(), &cat(&[quiet(30), talk(30)]));
    assert_eq!(segments(&ev)[0].samples.len(), 50 * F);
}

#[test]
fn bad_samples_are_harmless() {
    let mut x = cat(&[quiet(30), talk(30), quiet(60)]);
    for i in (0..x.len()).step_by(97) {
        x[i] = [f32::NAN, f32::INFINITY, f32::NEG_INFINITY][i % 3];
    }
    let ev = run(&cfg(), &x);
    assert!(
        segments(&ev)
            .iter()
            .all(|s| s.samples.iter().all(|v| v.is_finite()))
    );
    // the filter state recovers: a clean utterance afterwards is found
    let (mut s, mut out) = (seg(&cfg()), vec![]);
    s.push(&[1e38; F], &mut out);
    s.push(&cat(&[quiet(100), talk(30), quiet(60)]), &mut out);
    assert_eq!(segments(&out).last().unwrap().speech_start, fr(101));
}

#[test]
fn gate_and_noise_floor_hold_back_quiet_speech() {
    let gated = SegmenterConfig {
        gate_dbfs: -20.0,
        ..cfg()
    };
    assert!(run(&gated, &cat(&[quiet(30), tone(50, 0.03), quiet(60)])).is_empty());
    // background just under the detector's limit teaches the floor (-46 dBFS), talk is 9 dB above
    let x = cat(&[tone(400, 0.007), tone(50, 0.02), tone(60, 0.007)]);
    assert_eq!(segments(&run(&cfg(), &x)).len(), 1);
    assert!(
        run(
            &SegmenterConfig {
                min_snr_db: 12.0,
                ..cfg()
            },
            &x
        )
        .is_empty()
    );
}

#[test]
fn hot_reload_keeps_the_open_utterance() {
    let (mut s, mut out) = (seg(&cfg()), vec![]);
    s.push(&cat(&[quiet(30), talk(30)]), &mut out);
    s.set_config(&SegmenterConfig {
        close_silence_ms: 320,
        ..cfg()
    });
    s.push(&quiet(20), &mut out);
    assert_eq!(segments(&out)[0].speech_start, fr(30));
}

#[test]
fn garbage_config_is_clamped() {
    let c = SegmenterConfig {
        open_threshold: f32::NAN,
        close_threshold: 9.0,
        min_speech_ms: 0,
        onset_gap_ms: 0,
        pre_roll_ms: u32::MAX,
        post_roll_ms: u32::MAX,
        close_silence_ms: 0,
        merge_gap_ms: u32::MAX,
        min_utterance_ms: u32::MAX,
        soft_max_ms: 0,
        soft_silence_ms: 0,
        max_segment_ms: 0,
        split_search_ms: u32::MAX,
        gate_dbfs: f32::INFINITY,
        min_snr_db: -5.0,
        min_level_spread_db: f32::NAN,
    };
    let s = c.sanitized();
    assert_eq!(s, s.sanitized());
    assert!(s.close_threshold <= s.open_threshold);
    run(&c, &cat(&[quiet(30), talk(3000), quiet(60)]));
    for v in 0..=u8::MAX {
        let c = SegmenterConfig::from_sensitivity(v);
        assert_eq!(c, c.sanitized());
    }
}

#[test]
fn random_streams_keep_every_invariant() {
    let mut r = 0x2545_f491u32;
    let mut rnd = |n: usize| {
        r ^= r << 13;
        r ^= r >> 17;
        r ^= r << 5;
        r as usize % n
    };
    for _ in 0..60 {
        let c = SegmenterConfig {
            min_speech_ms: rnd(400) as u32,
            onset_gap_ms: rnd(300) as u32,
            pre_roll_ms: rnd(900) as u32,
            post_roll_ms: rnd(900) as u32,
            close_silence_ms: rnd(1500) as u32,
            merge_gap_ms: rnd(500) as u32,
            min_utterance_ms: rnd(500) as u32,
            soft_max_ms: rnd(9000) as u32,
            soft_silence_ms: rnd(600) as u32,
            max_segment_ms: 2000 + rnd(8000) as u32,
            split_search_ms: rnd(4000) as u32,
            min_level_spread_db: rnd(4) as f32,
            ..SegmenterConfig::default()
        };
        let mut x = vec![];
        for _ in 0..60 {
            x.extend(match rnd(4) {
                0 => quiet(rnd(100)),
                1 => talk(rnd(300)),
                2 => tone(rnd(100), 0.005),
                _ => tone(rnd(20), 0.8),
            });
            x.extend(std::iter::repeat_n(0.0, rnd(F)));
        }
        let (mut s, mut out, mut i, mut max_buf) = (seg(&c), vec![], 0, 0);
        while i < x.len() {
            let n = (1 + rnd(2000)).min(x.len() - i);
            s.push(&x[i..i + n], &mut out);
            i += n;
            assert_eq!(s.position(), i as u64);
            max_buf = max_buf.max(s.buffered());
        }
        s.flush(&mut out);
        let limit = s.config().max_segment_ms as usize * 16 + 2 * F;
        assert!(max_buf <= limit + 16_000, "{max_buf}");
        let (mut open, mut end) = (false, 0);
        for e in &out {
            match e {
                VadEvent::SpeechStarted { .. } => assert!(!std::mem::replace(&mut open, true)),
                VadEvent::SpeechDiscarded { .. } => assert!(std::mem::replace(&mut open, false)),
                VadEvent::SegmentReady(g) => {
                    assert!(std::mem::replace(&mut open, false));
                    assert!(g.start >= end, "overlap");
                    assert!(!g.samples.is_empty() && g.samples.len() <= limit);
                    assert_eq!(g.samples[..], x[g.start as usize..][..g.samples.len()]);
                    assert!(
                        g.start <= g.speech_start
                            && g.speech_start <= g.speech_end
                            && g.speech_end <= g.emitted_at
                    );
                    end = g.start + g.samples.len() as u64;
                }
            }
        }
        assert!(!open, "unpaired SpeechStarted");
    }
}

/// The longest pre-roll with the shortest limit: the quietest point is the silence before the
/// speech, and a cut there would leave a segment without speech.
#[test]
fn a_forced_cut_is_never_inside_the_pre_roll() {
    let c = SegmenterConfig {
        pre_roll_ms: 1_000,
        max_segment_ms: 2_000,
        split_search_ms: 1_000,
        ..cfg()
    };
    let out = run(&c, &cat(&[quiet(80), tone(200, 0.3), quiet(100)]));
    let segs = segments(&out);
    assert!(segs.len() >= 2 && segs[0].continues);
    assert!(segs.iter().all(|s| s.speech_start < s.speech_end));
    assert_eq!(segs[0].start + segs[0].samples.len() as u64, segs[1].start);
}
