//! A real cpal stream with a known signal, without a sound card: ALSA plays a raw file as an input.
//!
//! The only test of its process, because it sets an environment variable.
#![cfg(target_os = "linux")]

use opencomm_audio::{AudioCapture, CaptureParts, CpalDevices, InputSource};
use opencomm_core::{
    api::DeviceList,
    frames::{AudioBlock, FrameMessage, frame_channel},
    levels::Meters,
    model::ChannelIndex,
    status::{CaptureState, CaptureStatus, DeviceFailure},
    traits::{AudioDevices, CaptureControl, CaptureRequest},
};
use std::{
    collections::BTreeMap,
    path::Path,
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

const NAME: &str = "opencomm_test";
const TWIN: &str = "opencomm_twin";
const WANTED: usize = 20;

#[test]
fn every_channel_of_a_device_arrives_under_its_number() {
    let dir = tempfile::tempdir().unwrap();
    let (raw, conf) = (dir.path().join("in.raw"), dir.path().join("asound.conf"));
    // Channel n is a constant level of n / 10.
    let frame: Vec<u8> = (1..=4u8)
        .flat_map(|n| (f32::from(n) / 10.0).to_le_bytes())
        .collect();
    std::fs::write(&raw, frame.repeat(48_000 * 10)).unwrap();
    // `multi` has a fixed number of channels, like hardware. The null device has no clock, so the
    // file arrives much faster than real time.
    let bindings: String = (0..4)
        .map(|n| format!("bindings.{n} {{ slave a channel {n} }}\n"))
        .collect();
    // Two interfaces of the same model.
    let twins: String = (1..=2)
        .map(|n| {
            format!("pcm.{TWIN}{n} {{ type null hint {{ show on description \"Twin box\" }} }}\n")
        })
        .collect();
    let text = format!(
        r#"<confdir:alsa.conf>
{twins}
pcm.{NAME} {{
  type file
  file /dev/null
  infile {}
  format raw
  slave.pcm {{
    type multi
    slaves.a {{ pcm {{ type null }} channels 4 }}
    {bindings}
  }}
  hint {{ show on description "Stage box" }}
}}
"#,
        raw.display()
    );
    std::fs::write(&conf, text).unwrap();
    // SAFETY: this is the only test of the process and no other thread reads the environment.
    unsafe { std::env::set_var("ALSA_CONFIG_PATH", &conf) };

    let list = match CpalDevices.list() {
        Ok(list) => list,
        Err(error) => {
            println!("skipped: {error}");
            return;
        }
    };
    let Some(device) = list.inputs.iter().find(|d| d.id.contains(NAME)) else {
        println!("skipped: ALSA does not offer the test device: {list:#?}");
        return;
    };
    println!("{device:?}");
    assert_eq!((device.channels, device.sample_rate_hz), (4, 48_000));

    for selector in [&device.id, &device.name] {
        let (sink, frames) = frame_channel(1_000_000);
        let capture = AudioCapture::new(
            InputSource::Device,
            CaptureParts {
                sink: Arc::new(sink),
                meters: Arc::new(Meters::new()),
                events: Arc::new(|event| println!("{event:?}")),
                thread_init: Arc::new(|| {}),
            },
        );
        capture.start(CaptureRequest {
            device: selector.clone(),
            device_name: None,
            device_name_shared: false,
            channels: (1..=4).filter_map(ChannelIndex::new).collect(),
        });
        let mut blocks: BTreeMap<u16, Vec<AudioBlock>> = BTreeMap::new();
        while blocks.len() < 4 || blocks.values().any(|b| b.len() < WANTED) {
            if let FrameMessage::Block(block) = frames
                .recv_timeout(Duration::from_secs(20))
                .expect("audio from the device")
            {
                blocks
                    .entry(block.channel.number())
                    .or_default()
                    .push(block);
            }
        }
        capture.stop();
        for (number, blocks) in blocks {
            let expected = f32::from(number) / 10.0;
            let mut checked = 0;
            for block in blocks.iter().take(WANTED) {
                // The filter starts from zero after the start and after each gap.
                if block.lost_before == 0 && block.position > 0 {
                    checked += 1;
                    for sample in block.samples.iter().skip(80) {
                        assert!(
                            (sample - expected).abs() < 1e-3,
                            "channel {number}: {sample} instead of {expected}"
                        );
                    }
                }
            }
            assert!(checked > 0, "channel {number} had only gaps");
        }
    }
    two_inputs_with_the_name_are_ambiguous(&list);
    another_input_with_the_name_is_never_opened(&conf);
}

/// Rows of what is connected one after the other, and what runs then.
fn another_input_with_the_name_is_never_opened(conf: &Path) {
    let connect = |boxes: &[u8]| {
        let boxes: String = boxes
            .iter()
            .map(|n| {
                format!(
                    r#"pcm.box{n} {{
  type file
  file /dev/null
  infile /dev/zero
  format raw
  slave.pcm {{ type multi slaves.a {{ pcm {{ type null }} channels 1 }} bindings.0 {{ slave a channel 0 }} }}
  hint {{ show on description "Stage box" }}
}}
"#
                )
            })
            .collect();
        std::fs::write(conf, format!("<confdir:alsa.conf>\n{boxes}")).unwrap();
    };
    let capture = AudioCapture::new(
        InputSource::Device,
        CaptureParts {
            sink: Arc::new(frame_channel(10).0),
            meters: Arc::new(Meters::new()),
            events: Arc::new(|event| println!("{event:?}")),
            thread_init: Arc::new(|| {}),
        },
    );
    let start = |device: &str, shared: bool| {
        capture.start(CaptureRequest {
            device: device.into(),
            device_name: Some("Stage box".into()),
            device_name_shared: shared,
            channels: vec![],
        });
    };
    let runs = |device: &str, shared: bool| {
        let status = until(&capture, |s| s.state == CaptureState::Running);
        assert_eq!(status.device.as_deref(), Some(device));
        assert_eq!(status.device_name_shared, shared);
    };
    let fails = |failure: DeviceFailure| {
        let status = until(&capture, |s| s.failure == Some(failure));
        assert!(status.device_name_shared, "{status:?}");
    };

    // One interface on another port.
    connect(&[2]);
    start("alsa:gone", false);
    runs("alsa:box2", false);
    capture.stop();
    // Two of them, and then one is pulled out.
    connect(&[2, 3]);
    start("alsa:gone", false);
    fails(DeviceFailure::Ambiguous);
    connect(&[3]);
    fails(DeviceFailure::NotConnected);
    // Longer than the longest time between two attempts.
    thread::sleep(Duration::from_secs(6));
    fails(DeviceFailure::NotConnected);
    // Chosen, among two.
    connect(&[2, 3]);
    start("alsa:box3", false);
    runs("alsa:box3", true);
    capture.stop();
    // After a restart of the app, the other one is there alone.
    connect(&[2]);
    start("alsa:box3", true);
    fails(DeviceFailure::NotConnected);
    connect(&[2, 3]);
    runs("alsa:box3", true);
    capture.stop();
    connect(&[2]);
    start("alsa:box2", false);
    runs("alsa:box2", false);
}

fn until(capture: &AudioCapture, wanted: impl Fn(&CaptureStatus) -> bool) -> CaptureStatus {
    let end = Instant::now() + Duration::from_secs(10);
    while !wanted(&capture.status()) && Instant::now() < end {
        thread::sleep(Duration::from_millis(10));
    }
    let status = capture.status();
    assert!(wanted(&status), "{status:?}");
    status
}

/// The saved id is gone, and closing other programs would not help: the user has to choose.
fn two_inputs_with_the_name_are_ambiguous(list: &DeviceList) {
    let twins = list.inputs.iter().filter(|d| d.name == "Twin box");
    assert_eq!(twins.count(), 2, "{list:#?}");
    let capture = AudioCapture::new(
        InputSource::Device,
        CaptureParts {
            sink: Arc::new(frame_channel(10).0),
            meters: Arc::new(Meters::new()),
            events: Arc::new(|event| println!("{event:?}")),
            thread_init: Arc::new(|| {}),
        },
    );
    capture.start(CaptureRequest {
        device: "alsa:gone".into(),
        device_name: Some("Twin box".into()),
        device_name_shared: false,
        channels: vec![],
    });
    let end = Instant::now() + Duration::from_secs(5);
    while capture.status().failure.is_none() && Instant::now() < end {
        thread::sleep(Duration::from_millis(10));
    }
    let status = capture.status();
    assert_eq!(status.state, CaptureState::Reconnecting);
    assert_eq!(status.failure, Some(DeviceFailure::Ambiguous));
    assert!(status.reason.is_some_and(|r| r.contains("\"Twin box\"")));
}
