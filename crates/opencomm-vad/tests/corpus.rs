//! The compiled-in detector on synthetic noises and on the recorded sessions.
mod support;

use opencomm_core::model::ChannelIndex;
use opencomm_vad::*;

/// Processor time of this thread. Unlike the wall clock it does not count other programs.
fn cpu_seconds() -> Option<f64> {
    let stat = std::fs::read_to_string("/proc/thread-self/schedstat").ok()?;
    Some(stat.split(' ').next()?.parse::<f64>().ok()? / 1e9)
}

/// Clicks of talk keys, a 60 Hz thump, hum, white noise and a sustained chord never reach the
/// transcriber. The chord may start an utterance, which is then discarded as steady.
#[test]
fn non_speech_is_ignored_by_the_real_detector() {
    let n = 16_000 * 6;
    let t = |i: usize| i as f32 / 16_000.0;
    let tau = std::f32::consts::TAU;
    let sine = |hz: f32, i: usize| (tau * hz * t(i)).sin();
    let mut r = 1u32;
    let mut noise = || {
        r ^= r << 13;
        r ^= r >> 17;
        r ^= r << 5;
        r as f32 / u32::MAX as f32 * 2.0 - 1.0
    };
    let signals: Vec<(&str, Vec<f32>)> = vec![
        (
            "clicks",
            (0..n)
                .map(|i| if i % 8000 < 24 { 0.9 } else { 0.0 })
                .collect(),
        ),
        (
            "thump",
            (0..n)
                .map(|i| sine(60.0, i) * (-t(i % 32_000) * 12.0).exp() * 0.9)
                .collect(),
        ),
        (
            "hum",
            (0..n)
                .map(|i| 0.1 * sine(60.0, i) + 0.05 * sine(180.0, i))
                .collect(),
        ),
        ("noise", (0..n).map(|_| 0.1 * noise()).collect()),
        (
            "chord",
            (0..n)
                .map(|i| {
                    [220.0, 277.2, 329.6, 440.0]
                        .iter()
                        .map(|f| 0.08 * sine(*f, i))
                        .sum()
                })
                .collect(),
        ),
    ];
    let detectors = Detectors::embedded();
    for (name, x) in signals {
        let channel = ChannelIndex::new(1).unwrap();
        let mut s = Segmenter::new(channel, detectors.create(), &SegmenterConfig::default());
        let mut ev = vec![];
        s.push(&vec![0.0; 16_000], &mut ev);
        s.push(&x, &mut ev);
        s.flush(&mut ev);
        let segments = ev
            .iter()
            .filter(|e| matches!(e, VadEvent::SegmentReady(_)))
            .count();
        assert_eq!(segments, 0, "{name}");
        assert!(
            name == "chord" || ev.is_empty(),
            "{name}: {} events",
            ev.len()
        );
    }
}

#[test]
fn every_utterance_of_the_sessions_is_found_and_nothing_else() {
    let Some(sessions) = support::sessions() else {
        return;
    };
    let detectors = Detectors::embedded();
    let mut utterances = 0;
    for session in &sessions {
        for (index, x) in session.channels.iter().enumerate() {
            let channel = ChannelIndex::from_buffer_index(index).unwrap();
            let id = format!("{} channel {channel}", session.name);
            let truth: Vec<_> = session
                .events
                .iter()
                .filter(|e| e.channel == channel.number())
                .collect();

            let mut s = Segmenter::new(channel, detectors.create(), &SegmenterConfig::default());
            let mut ev = vec![];
            let before = cpu_seconds();
            x.chunks(160).for_each(|c| s.push(c, &mut ev));
            if let (Some(a), Some(b)) = (before, cpu_seconds()) {
                let load = (b - a) / (x.len() as f64 / 16e3) * 100.0;
                println!("{id}: {load:.3} % of one core, {} events", ev.len());
            }
            s.flush(&mut ev);

            let segs: Vec<(f64, f64)> = ev
                .iter()
                .filter_map(|e| match e {
                    VadEvent::SegmentReady(g) => {
                        Some((g.start_secs(), g.start_secs() + g.duration_secs()))
                    }
                    _ => None,
                })
                .collect();
            if truth.is_empty() {
                assert!(ev.is_empty(), "{id}: {} events without speech", ev.len());
            }
            for e in &truth {
                utterances += 1;
                let (a, b) = (e.start_s, e.end_s);
                let hit: Vec<_> = segs.iter().filter(|s| s.0 < b && s.1 > a).collect();
                assert!(!hit.is_empty(), "{id}: missed utterance at {a}");
                // first and last phoneme are inside the audio handed to the transcriber
                assert!(
                    hit[0].0 <= a + 0.01 && hit[hit.len() - 1].1 >= b - 0.03,
                    "{id}: clipped at {a}"
                );
                if e.gap_before_s >= 2.0 {
                    let previous = truth
                        .iter()
                        .map(|t| t.end_s)
                        .filter(|t| *t < a)
                        .fold(-1.0, f64::max);
                    assert!(hit[0].0 >= previous, "{id}: merged across the gap at {a}");
                }
            }
            let real = |s: &(f64, f64)| truth.iter().any(|e| s.0 < e.end_s && s.1 > e.start_s);
            assert!(segs.iter().all(real), "{id}: false segment");
        }
    }
    assert_eq!(utterances, 48);
}
