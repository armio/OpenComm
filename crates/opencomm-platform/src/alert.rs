//! Alert tones on exactly the output that the user chose. Never the system default output, which
//! may feed the PA.

// On macOS cpal writes the physical format of an output while it opens it, so the crate does not even
// depend on cpal there.
#[cfg(target_os = "macos")]
#[path = "alert/coreaudio.rs"]
mod device;
#[cfg(not(target_os = "macos"))]
#[path = "alert/cpal.rs"]
mod device;

use device::DeviceOutput;
use opencomm_core::{
    api::{ApiError, DeviceList, ErrorCode},
    config::AUTO_OUTPUT,
    events::AlertLevel,
    traits::{AlertTone, AudioDevices, AudioError, PlatformError, ToneCallback},
};
use std::{
    f32::consts::TAU,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::Relaxed},
        mpsc::{Receiver, RecvTimeoutError, SyncSender, TryRecvError, TrySendError, sync_channel},
    },
    time::{Duration, Instant},
};

// ---------- synthesis ----------

struct Note {
    hz: f32,
    ms: u32,
    gap_ms: u32,
}

const fn note(hz: f32, ms: u32, gap_ms: u32) -> Note {
    Note { hz, ms, gap_ms }
}

/// One soft note.
const NORMAL: &[Note] = &[note(880.0, 140, 0)];
/// A rising pair, twice.
const KEYWORD: &[Note] = &[
    note(1046.5, 90, 20),
    note(1568.0, 130, 80),
    note(1046.5, 90, 20),
    note(1568.0, 130, 0),
];

/// Mono samples. `volume` is 0.0 to 1.0 with a square law, because loudness is not linear. The peak
/// never exceeds `volume * volume`. An invalid volume gives silence.
pub fn synthesize(level: AlertLevel, sample_rate: u32, volume: f32) -> Vec<f32> {
    let volume = if volume.is_nan() {
        0.0
    } else {
        volume.clamp(0.0, 1.0)
    };
    let gain = volume * volume;
    let frames = |ms: u32| (u64::from(sample_rate) * u64::from(ms) / 1000) as usize;
    let attack = frames(5).max(1) as f32;
    let release = frames(40).max(1) as f32;
    let notes = match level {
        AlertLevel::Normal => NORMAL,
        AlertLevel::Keyword => KEYWORD,
    };
    let mut out = Vec::new();
    for note in notes {
        let len = frames(note.ms);
        out.extend((0..len).map(|i| {
            let phase = TAU * (note.hz * i as f32 / sample_rate as f32).fract();
            // A quiet second harmonic helps small speakers in a loud room.
            let wave = (phase.sin() + 0.25 * (2.0 * phase).sin()) / 1.25;
            let fade_in = (i as f32 / attack).min(1.0);
            let fade_out = ((len - 1 - i) as f32 / release).min(1.0);
            let envelope = (fade_in.min(fade_out) * TAU / 4.0).sin().powi(2);
            wave * envelope * gain
        }));
        out.resize(out.len() + frames(note.gap_ms), 0.0);
    }
    out
}

// ---------- player ----------

/// Poll interval while a tone plays. Polling keeps the audio callback free of system calls.
const POLL: Duration = Duration::from_millis(10);
/// Time for the last buffer to reach the speaker before the device is closed.
const DRAIN: Duration = Duration::from_millis(80);
/// How much longer than the tone the playback may take before the device counts as dead.
const PATIENCE: Duration = Duration::from_millis(1500);
const FADE_OUT_MS: u32 = 5;
/// For the device list. Normally it needs some hundred milliseconds.
const LIST_LIMIT: Duration = Duration::from_secs(2);

struct Job {
    tone: AlertTone,
    done: Option<ToneCallback>,
}

impl Job {
    fn finish(self, result: Result<(), PlatformError>) {
        if let Some(done) = self.done {
            done(result);
        }
    }
}

/// Owns a thread that opens the device for each tone and closes it right after, so that an idle app
/// holds no output device. The thread ends when the last clone is dropped.
#[derive(Clone)]
pub struct AlertPlayer {
    jobs: SyncSender<Job>,
}

impl AlertPlayer {
    /// When the thread cannot start, every tone reports an error.
    pub fn spawn(devices: Arc<dyn AudioDevices>) -> Self {
        // On macOS the first alert may be the one about an audio driver that hangs, and then only an
        // older list can tell where to play. ALSA opens the devices to list them, which could get in
        // the way of the capture that starts now.
        Self::with_output(devices, DeviceOutput, cfg!(target_os = "macos"))
    }

    fn with_output(devices: Arc<dyn AudioDevices>, output: impl Output, list_first: bool) -> Self {
        let (jobs, receiver) = sync_channel(16);
        let thread = std::thread::Builder::new()
            .name("alert-tone".into())
            .spawn(move || {
                let mut lister = Lister::new(devices);
                if list_first {
                    lister.ask();
                }
                run(&receiver, &mut lister, &output);
            });
        if let Err(error) = thread {
            tracing::error!("no alert tones, the thread did not start: {error}");
        }
        Self { jobs }
    }

    /// Returns at once. `done` always runs, on any thread. See `Platform::play_alert_tone`.
    pub fn play(&self, tone: AlertTone, done: Option<ToneCallback>) {
        match self.jobs.try_send(Job { tone, done }) {
            Ok(()) => {}
            Err(TrySendError::Full(job)) => job.finish(Err(playback("too many alerts at once"))),
            Err(TrySendError::Disconnected(job)) => {
                job.finish(Err(playback("the alert thread is not running")));
            }
        }
    }
}

fn playback(message: impl Into<String>) -> PlatformError {
    PlatformError::Playback(message.into())
}

/// Opens a device and starts a tone. A trait so that the rules can be tested without sound.
trait Output: Send + 'static {
    fn open(&self, device_id: &str, tone: &AlertTone) -> Result<Box<dyn Playing>, String>;
    /// What the device is right now, without the device list. False when in doubt.
    fn is_internal_speaker(&self, device_id: &str) -> bool;
}

trait Playing {
    fn duration(&self) -> Duration;
    /// All samples were handed to the device.
    fn is_finished(&self) -> bool;
    fn has_failed(&self) -> bool;
    /// Fades out, then finishes.
    fn stop(&self);
}

/// Lists the devices on another thread. The list asks every driver, and one that hangs must not
/// silence the alerts on a device that works.
struct Lister {
    devices: Arc<dyn AudioDevices>,
    /// The list that runs now, and since when. While one hangs, no other is started.
    running: Option<(Instant, Receiver<Result<DeviceList, AudioError>>)>,
    last: Option<DeviceList>,
}

impl Lister {
    fn new(devices: Arc<dyn AudioDevices>) -> Self {
        Self {
            devices,
            running: None,
            last: None,
        }
    }

    /// Starts a list if none is running.
    fn ask(&mut self) {
        if self.running.is_some() {
            return;
        }
        let (sender, answer) = sync_channel(1);
        let devices = self.devices.clone();
        let thread = std::thread::Builder::new()
            .name("list-devices".into())
            .spawn(move || {
                let _ = sender.send(devices.list());
            });
        if let Err(error) = thread {
            // The answer is then an error at once.
            tracing::error!("cannot list the audio devices, the thread did not start: {error}");
        }
        self.running = Some((Instant::now(), answer));
    }

    /// The devices of now, or the last known ones when a driver does not answer. The second value is
    /// true when the list is new.
    fn list(&mut self) -> Result<(DeviceList, bool), PlatformError> {
        // A list from before this tone is old, but better than none.
        if let Some((_, answer)) = &self.running {
            match answer.try_recv() {
                Ok(result) => {
                    self.running = None;
                    self.last = result.ok().or(self.last.take());
                }
                Err(TryRecvError::Disconnected) => self.running = None,
                Err(TryRecvError::Empty) => {}
            }
        }
        self.ask();
        let Some((since, answer)) = &self.running else {
            return Err(playback("internal error"));
        };
        let result = answer.recv_timeout(LIST_LIMIT.saturating_sub(since.elapsed()));
        match result {
            Ok(result) => {
                self.running = None;
                let list = result.map_err(|error| PlatformError::Device(ApiError::from(error)))?;
                self.last = Some(list.clone());
                Ok((list, true))
            }
            Err(RecvTimeoutError::Timeout) => match &self.last {
                Some(list) => Ok((list.clone(), false)),
                None => Err(PlatformError::Device(ApiError::new(
                    ErrorCode::Timeout,
                    "the audio system does not answer",
                ))),
            },
            // The list panicked.
            Err(RecvTimeoutError::Disconnected) => {
                self.running = None;
                Err(playback("internal error"))
            }
        }
    }
}

fn run(jobs: &Receiver<Job>, devices: &mut Lister, output: &dyn Output) {
    let mut next: Option<Job> = None;
    // One line per kind of problem, not one per message of a show.
    let mut last_problem = None;
    while let Some(job) = next.take().or_else(|| jobs.recv().ok()) {
        let result = catch_unwind(AssertUnwindSafe(|| {
            play_one(&job.tone, jobs, devices, output, &mut next)
        }))
        .unwrap_or_else(|_| Err(playback("internal error")));
        let problem = result.as_ref().err().map(ToString::to_string);
        if let Some(problem) = &problem
            && last_problem.as_ref() != Some(problem)
        {
            tracing::warn!("{problem}");
        }
        last_problem = problem;
        if catch_unwind(AssertUnwindSafe(|| job.finish(result))).is_err() {
            tracing::error!("the receiver of an alert result panicked; alerts continue");
        }
    }
}

/// Blocks until the tone ended. A tone with a higher level that arrives meanwhile goes to `next`.
fn play_one(
    tone: &AlertTone,
    jobs: &Receiver<Job>,
    devices: &mut Lister,
    output: &dyn Output,
    next: &mut Option<Job>,
) -> Result<(), PlatformError> {
    // Listed for each tone: devices come and go, and the internal speakers of some Macs turn into
    // the headphone jack when something is plugged in.
    let (list, is_new) = devices.list()?;
    let device = list
        .find_output(&tone.device)
        .map_err(PlatformError::Device)?;
    let failed = |reason: &str| playback(format!("{}: {reason}", device.name));
    if !is_new && tone.device == AUTO_OUTPUT && !output.is_internal_speaker(&device.id) {
        return Err(failed("it may not be the internal speaker any more"));
    }
    let playing = output
        .open(&device.id, tone)
        .map_err(|error| failed(&error))?;

    let deadline = Instant::now() + playing.duration() + PATIENCE;
    while !playing.is_finished() {
        match jobs.recv_timeout(POLL) {
            Ok(job) if job.tone.level > tone.level && next.is_none() => {
                playing.stop();
                *next = Some(job);
            }
            Ok(job) => job.finish(Err(playback("another alert tone was playing"))),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => std::thread::sleep(POLL),
        }
        if playing.has_failed() {
            return Err(failed("the device stopped"));
        }
        if Instant::now() > deadline {
            return Err(failed("the device does not play"));
        }
    }
    std::thread::sleep(DRAIN);
    if next.is_some() {
        return Err(playback("replaced by a keyword alert"));
    }
    Ok(())
}

// ---------- rendering ----------

#[derive(Default)]
struct Shared {
    finished: AtomicBool,
    failed: AtomicBool,
    stop: AtomicBool,
}

/// Runs in the audio callback: no allocation, no lock.
struct Renderer {
    tone: Vec<f32>,
    position: usize,
    gain: f32,
    fade_step: f32,
    channels: usize,
    shared: Arc<Shared>,
}

impl Renderer {
    fn new(tone: Vec<f32>, sample_rate: u32, channels: u16, shared: Arc<Shared>) -> Self {
        Self {
            tone,
            position: 0,
            gain: 1.0,
            fade_step: 1.0 / (sample_rate * FADE_OUT_MS / 1000).max(1) as f32,
            channels: usize::from(channels.max(1)),
            shared,
        }
    }

    /// `convert` makes a sample of the device from one between -1.0 and 1.0.
    fn fill<T>(&mut self, data: &mut [T], convert: impl Fn(f32) -> T) {
        let stop = self.shared.stop.load(Relaxed);
        for frame in data.chunks_mut(self.channels) {
            let sample = self.tone.get(self.position).copied().unwrap_or(0.0) * self.gain;
            self.position = self.position.saturating_add(1);
            if stop {
                self.gain = (self.gain - self.fade_step).max(0.0);
            }
            // The first two channels only: the others of an interface may go anywhere.
            for (index, out) in frame.iter_mut().enumerate() {
                *out = convert(if index < 2 { sample } else { 0.0 });
            }
        }
        if self.position >= self.tone.len() || self.gain == 0.0 {
            self.shared.finished.store(true, Relaxed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use opencomm_core::api::OutputDevice;
    use std::sync::{Mutex, atomic::AtomicUsize, mpsc};

    const LEVELS: [AlertLevel; 2] = [AlertLevel::Normal, AlertLevel::Keyword];
    const RATES: [u32; 5] = [8_000, 44_100, 48_000, 96_000, 192_000];

    // ---------- synthesis ----------

    /// Goertzel power of one frequency.
    fn power(samples: &[f32], hz: f32) -> f32 {
        let coefficient = 2.0 * (TAU * hz / 48_000.0).cos();
        let (mut a, mut b) = (0.0, 0.0);
        for sample in samples {
            (a, b) = (sample + coefficient * a - b, a);
        }
        a * a + b * b - coefficient * a * b
    }

    #[test]
    fn tones_have_the_planned_length() {
        for rate in RATES {
            let ms = |level| synthesize(level, rate, 0.5).len() as f64 * 1000.0 / f64::from(rate);
            assert!((ms(AlertLevel::Normal) - 140.0).abs() < 1.0);
            assert!((ms(AlertLevel::Keyword) - 560.0).abs() < 1.0);
        }
    }

    #[test]
    fn tones_are_bounded_centred_and_free_of_clicks() {
        for level in LEVELS {
            for rate in RATES {
                let tone = synthesize(level, rate, 0.5);
                let peak = tone.iter().fold(0.0f32, |p, s| p.max(s.abs()));
                assert!((0.15..=0.25).contains(&peak), "{level:?} {rate}: {peak}");
                assert_eq!((tone[0], tone[tone.len() - 1]), (0.0, 0.0));
                let mean = tone.iter().sum::<f32>() / tone.len() as f32;
                assert!(mean.abs() < 1e-4, "{level:?} {rate}: DC {mean}");
                // The steepest possible slope of the wave itself is about 1.2 * TAU * hz * peak.
                let limit = 1.3 * TAU * 1568.0 * 0.25 / rate as f32;
                let step = tone
                    .windows(2)
                    .fold(0.0f32, |m, w| m.max((w[1] - w[0]).abs()));
                assert!(step < limit, "{level:?} {rate}: step {step}, limit {limit}");
            }
        }
    }

    #[test]
    fn the_two_levels_sound_different() {
        let normal = synthesize(AlertLevel::Normal, 48_000, 1.0);
        let keyword = synthesize(AlertLevel::Keyword, 48_000, 1.0);
        assert!(power(&normal, 880.0) > 50.0 * power(&normal, 1568.0));
        assert!(power(&keyword, 1568.0) > 50.0 * power(&keyword, 880.0));
    }

    #[test]
    fn a_bad_volume_is_silent_or_clamped() {
        for volume in [f32::NAN, -1.0, f32::NEG_INFINITY] {
            let tone = synthesize(AlertLevel::Normal, 48_000, volume);
            assert!(tone.iter().all(|s| *s == 0.0));
        }
        let loud = synthesize(AlertLevel::Normal, 48_000, 9.0);
        assert!(loud.iter().all(|s| s.abs() <= 1.0));
    }

    // ---------- rendering ----------

    #[test]
    fn only_the_first_two_channels_play() {
        let shared = Arc::new(Shared::default());
        let mut renderer = Renderer::new(vec![0.5; 10], 48_000, 4, shared.clone());
        let mut data = [9.0f32; 32];
        renderer.fill(&mut data, |s| s);
        assert!(data.chunks(4).all(|frame| frame == [0.5, 0.5, 0.0, 0.0]));
        assert!(!shared.finished.load(Relaxed));
        renderer.fill(&mut data, |s| s);
        assert!(shared.finished.load(Relaxed));
        assert_eq!(data[8..], [0.0; 24]);
    }

    #[test]
    fn stopping_fades_out() {
        let shared = Arc::new(Shared::default());
        let mut renderer = Renderer::new(vec![0.5; 48_000], 48_000, 1, shared.clone());
        shared.stop.store(true, Relaxed);
        let mut data = [0.0f32; 480];
        renderer.fill(&mut data, |s| s);
        assert!(shared.finished.load(Relaxed));
        assert_eq!((data[0], data[479]), (0.5, 0.0));
        assert!(data.windows(2).all(|w| w[0] - w[1] < 0.01 && w[0] >= w[1]));
    }

    // ---------- rules ----------

    struct FakeDevices(Result<Vec<OutputDevice>, AudioError>);

    impl AudioDevices for FakeDevices {
        fn list(&self) -> Result<DeviceList, AudioError> {
            let outputs = self.0.clone()?;
            Ok(DeviceList {
                inputs: Vec::new(),
                outputs,
            })
        }
    }

    fn device(id: &str, name: &str, is_default: bool, is_internal_speaker: bool) -> OutputDevice {
        OutputDevice {
            id: id.into(),
            name: name.into(),
            is_default,
            is_internal_speaker,
        }
    }

    fn pa() -> OutputDevice {
        device("coreaudio:pa", "PA", true, false)
    }

    fn speakers() -> OutputDevice {
        device("coreaudio:BuiltInSpeakerDevice", "Speakers", false, true)
    }

    /// Remembers what was opened. Each tone lasts `length`.
    #[derive(Clone)]
    struct FakeOutput {
        opened: Arc<Mutex<Vec<(String, AlertLevel)>>>,
        length: Duration,
        fails: bool,
        /// Something is plugged into the headphone jack.
        headphones: Arc<AtomicBool>,
    }

    struct FakePlaying {
        end: Instant,
        stopped: AtomicBool,
        fails: bool,
    }

    impl Output for FakeOutput {
        fn open(&self, id: &str, tone: &AlertTone) -> Result<Box<dyn Playing>, String> {
            self.opened.lock().unwrap().push((id.into(), tone.level));
            Ok(Box::new(FakePlaying {
                end: Instant::now() + self.length,
                stopped: AtomicBool::new(false),
                fails: self.fails,
            }))
        }
        fn is_internal_speaker(&self, id: &str) -> bool {
            id == speakers().id && !self.headphones.load(Relaxed)
        }
    }

    impl Playing for FakePlaying {
        fn duration(&self) -> Duration {
            Duration::ZERO
        }
        fn is_finished(&self) -> bool {
            self.stopped.load(Relaxed) || Instant::now() >= self.end
        }
        fn has_failed(&self) -> bool {
            self.fails
        }
        fn stop(&self) {
            self.stopped.store(true, Relaxed);
        }
    }

    struct Rig {
        player: AlertPlayer,
        output: FakeOutput,
        results: mpsc::Receiver<(AlertLevel, Result<(), PlatformError>)>,
        sender: mpsc::Sender<(AlertLevel, Result<(), PlatformError>)>,
    }

    impl Rig {
        fn new(devices: Result<Vec<OutputDevice>, AudioError>, length_ms: u64) -> Self {
            Self::build(devices, length_ms, false)
        }

        fn build(
            devices: Result<Vec<OutputDevice>, AudioError>,
            length_ms: u64,
            fails: bool,
        ) -> Self {
            Self::with(Arc::new(FakeDevices(devices)), length_ms, fails, false)
        }

        fn with(
            devices: Arc<dyn AudioDevices>,
            length_ms: u64,
            fails: bool,
            list_first: bool,
        ) -> Self {
            let output = FakeOutput {
                opened: Arc::default(),
                length: Duration::from_millis(length_ms),
                fails,
                headphones: Arc::default(),
            };
            let (sender, results) = mpsc::channel();
            Self {
                player: AlertPlayer::with_output(devices, output.clone(), list_first),
                output,
                results,
                sender,
            }
        }

        fn play(&self, level: AlertLevel, device: &str) {
            let sender = self.sender.clone();
            let tone = AlertTone {
                level,
                device: device.into(),
                volume: 0.5,
            };
            self.player.play(
                tone,
                Some(Box::new(move |r| sender.send((level, r)).unwrap())),
            );
        }

        fn result(&self) -> (AlertLevel, Result<(), PlatformError>) {
            self.results.recv_timeout(Duration::from_secs(10)).unwrap()
        }

        fn opened(&self) -> Vec<(String, AlertLevel)> {
            self.output.opened.lock().unwrap().clone()
        }

        fn wait_until_playing(&self) {
            let end = Instant::now() + Duration::from_secs(10);
            while self.opened().is_empty() {
                assert!(Instant::now() < end, "nothing was opened");
                std::thread::sleep(Duration::from_millis(1));
            }
        }

        /// The error code of a tone that must not open anything.
        fn refused(&self, device: &str) -> ErrorCode {
            self.play(AlertLevel::Normal, device);
            let (_, Err(PlatformError::Device(error))) = self.result() else {
                panic!("the tone was not refused")
            };
            assert_eq!(self.opened(), []);
            error.code
        }
    }

    #[test]
    fn auto_plays_on_the_internal_speakers_and_not_on_the_default_output() {
        let rig = Rig::new(Ok(vec![pa(), speakers()]), 1);
        rig.play(AlertLevel::Normal, "auto");
        assert_eq!(rig.result().1, Ok(()));
        let expected = (speakers().id, AlertLevel::Normal);
        assert_eq!(rig.opened(), [expected]);
    }

    #[test]
    fn auto_is_silent_without_internal_speakers() {
        let rig = Rig::new(Ok(vec![pa()]), 1);
        assert_eq!(rig.refused("auto"), ErrorCode::DeviceNotFound);
    }

    #[test]
    fn a_missing_device_is_silent_and_never_replaced() {
        let rig = Rig::new(Ok(vec![pa(), speakers()]), 1);
        assert_eq!(rig.refused("USB Headset"), ErrorCode::DeviceNotFound);
    }

    #[test]
    fn a_name_that_two_devices_have_is_refused_and_the_id_works() {
        let twins = vec![
            device("coreaudio:a", "Headset", false, false),
            device("coreaudio:b", "Headset", false, false),
        ];
        let rig = Rig::new(Ok(twins), 1);
        assert_eq!(rig.refused("Headset"), ErrorCode::DeviceAmbiguous);
        rig.play(AlertLevel::Normal, "coreaudio:b");
        assert_eq!(rig.result().1, Ok(()));
        assert_eq!(rig.opened()[0].0, "coreaudio:b");
    }

    #[test]
    fn a_failing_device_list_is_reported() {
        let rig = Rig::new(Err(AudioError::Unavailable("no server".into())), 1);
        assert_eq!(rig.refused("auto"), ErrorCode::Audio);
    }

    #[test]
    fn a_keyword_replaces_a_normal_tone() {
        let rig = Rig::new(Ok(vec![speakers()]), 5_000);
        rig.play(AlertLevel::Normal, "auto");
        rig.wait_until_playing();
        let start = Instant::now();
        rig.play(AlertLevel::Keyword, "auto");
        let (level, result) = rig.result();
        assert_eq!(level, AlertLevel::Normal);
        assert!(matches!(result, Err(PlatformError::Playback(_))));
        assert!(start.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn equal_and_lower_levels_do_not_interrupt() {
        let rig = Rig::new(Ok(vec![speakers()]), 300);
        rig.play(AlertLevel::Keyword, "auto");
        rig.wait_until_playing();
        rig.play(AlertLevel::Normal, "auto");
        rig.play(AlertLevel::Keyword, "auto");
        assert!(rig.result().1.is_err());
        assert!(rig.result().1.is_err());
        assert_eq!(rig.result(), (AlertLevel::Keyword, Ok(())));
        assert_eq!(rig.opened().len(), 1);
    }

    #[test]
    fn a_device_that_fails_or_hangs_does_not_block_the_next_tone() {
        let failing = Rig::build(Ok(vec![speakers()]), 60_000, true);
        failing.play(AlertLevel::Normal, "auto");
        assert!(failing.result().1.is_err());

        let hanging = Rig::new(Ok(vec![speakers()]), 60_000);
        for _ in 0..2 {
            hanging.play(AlertLevel::Normal, "auto");
            assert!(hanging.result().1.is_err());
        }
        assert_eq!(hanging.opened().len(), 2);
    }

    /// Hangs while the test holds the lock, as a list does that asks a dead driver.
    struct HangingDevices {
        driver: Mutex<()>,
        calls: AtomicUsize,
    }

    impl AudioDevices for HangingDevices {
        fn list(&self) -> Result<DeviceList, AudioError> {
            self.calls.fetch_add(1, Relaxed);
            drop(self.driver.lock().unwrap());
            FakeDevices(Ok(vec![pa(), speakers()])).list()
        }
    }

    fn hanging() -> Arc<HangingDevices> {
        Arc::new(HangingDevices {
            driver: Mutex::new(()),
            calls: AtomicUsize::new(0),
        })
    }

    #[test]
    fn a_driver_that_hangs_does_not_silence_the_alerts() {
        let devices = hanging();
        let rig = Rig::with(devices.clone(), 1, false, false);
        rig.play(AlertLevel::Normal, "auto");
        assert_eq!(rig.result().1, Ok(()));

        let hang = devices.driver.lock().unwrap();
        let start = Instant::now();
        rig.play(AlertLevel::Keyword, "auto");
        assert_eq!(rig.result().1, Ok(()));
        assert!(start.elapsed() < LIST_LIMIT + Duration::from_secs(1));
        // The next ones do not wait, and there is only one thread that hangs.
        let start = Instant::now();
        for _ in 0..3 {
            rig.play(AlertLevel::Keyword, "auto");
            assert_eq!(rig.result().1, Ok(()));
        }
        assert!(start.elapsed() < Duration::from_secs(1));
        assert_eq!(devices.calls.load(Relaxed), 2);
        assert!(rig.opened().iter().all(|(id, _)| *id == speakers().id));

        // An old list does not know about headphones, and that jack may feed the PA.
        rig.output.headphones.store(true, Relaxed);
        let opened = rig.opened().len();
        rig.play(AlertLevel::Keyword, "auto");
        assert!(rig.result().1.is_err());
        assert_eq!(rig.opened().len(), opened);
        rig.output.headphones.store(false, Relaxed);

        // When the driver answers again, the list is new for the next tone.
        drop(hang);
        std::thread::sleep(Duration::from_millis(100));
        rig.play(AlertLevel::Keyword, "auto");
        assert_eq!(rig.result().1, Ok(()));
        assert_eq!(devices.calls.load(Relaxed), 3);
    }

    #[test]
    fn without_any_list_a_tone_ends_with_an_error() {
        let devices = hanging();
        let _hang = devices.driver.lock().unwrap();
        let rig = Rig::with(devices.clone(), 1, false, false);
        assert_eq!(rig.refused("auto"), ErrorCode::Timeout);
    }

    #[test]
    fn the_list_from_the_start_serves_the_first_alert() {
        let devices = hanging();
        let rig = Rig::with(devices.clone(), 1, false, true);
        std::thread::sleep(Duration::from_millis(200));
        let _hang = devices.driver.lock().unwrap();
        rig.play(AlertLevel::Normal, "auto");
        assert_eq!(rig.result().1, Ok(()));
        assert_eq!(devices.calls.load(Relaxed), 2);
    }

    #[test]
    fn a_panic_in_a_callback_does_not_end_the_alerts() {
        let rig = Rig::new(Ok(vec![speakers()]), 1);
        let tone = AlertTone {
            level: AlertLevel::Normal,
            device: "auto".into(),
            volume: 0.5,
        };
        rig.player
            .play(tone, Some(Box::new(|_| panic!("expected by this test"))));
        std::thread::sleep(Duration::from_millis(50));
        rig.play(AlertLevel::Keyword, "auto");
        assert_eq!(rig.result(), (AlertLevel::Keyword, Ok(())));
    }

    #[test]
    fn a_panic_while_playing_is_reported() {
        struct Broken;
        impl AudioDevices for Broken {
            fn list(&self) -> Result<DeviceList, AudioError> {
                panic!("expected by this test")
            }
        }
        let player = AlertPlayer::spawn(Arc::new(Broken));
        for level in LEVELS {
            let (sender, results) = mpsc::channel();
            let tone = AlertTone {
                level,
                device: "auto".into(),
                volume: 0.5,
            };
            player.play(tone, Some(Box::new(move |r| sender.send(r).unwrap())));
            let result = results.recv_timeout(Duration::from_secs(10)).unwrap();
            assert!(matches!(result, Err(PlatformError::Playback(_))));
        }
    }

    /// `OPENCOMM_TEST_ALERT_DEVICE` is a device id, for example `alsa:default`.
    #[test]
    fn plays_on_a_real_device() {
        let Ok(id) = std::env::var("OPENCOMM_TEST_ALERT_DEVICE") else {
            println!("skipped: OPENCOMM_TEST_ALERT_DEVICE is not set");
            return;
        };
        let devices = Arc::new(FakeDevices(Ok(vec![device(&id, "Test", false, false)])));
        let player = AlertPlayer::spawn(devices);
        for level in LEVELS {
            let (sender, results) = mpsc::channel();
            let tone = AlertTone {
                level,
                device: id.clone(),
                volume: 0.3,
            };
            player.play(tone, Some(Box::new(move |r| sender.send(r).unwrap())));
            let result = results.recv_timeout(Duration::from_secs(10)).unwrap();
            assert_eq!(result, Ok(()));
        }
    }
}
