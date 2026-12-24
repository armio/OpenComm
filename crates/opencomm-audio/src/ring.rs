//! Single producer, single consumer ring of interleaved f32 between the device callback and the
//! worker. `RtSink::push` is wait-free: no allocation, lock, system call or logging.

use rtrb::{Consumer, Producer, RingBuffer};
use std::sync::{
    Arc,
    atomic::{
        AtomicU8, AtomicU64,
        Ordering::{Acquire, Relaxed, Release},
        fence,
    },
};

/// Overruns that can wait for the worker at the same time.
const GAP_MARKERS: usize = 64;

/// Why a stream ended by itself. A number, because the error callback may only use atomics.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Fault {
    Disconnected = 1,
    /// The sample rate changed, or the stream is invalid for another reason.
    Invalidated = 2,
    Failed = 3,
    /// A file was played to its end.
    Ended = 4,
}

/// Written by the source, read by the supervisor.
#[derive(Debug, Default)]
pub struct StreamStats {
    /// Data callbacks. A stream whose count stands still is dead.
    pub callbacks: AtomicU64,
    /// Frames dropped because the ring was full.
    pub frames_dropped: AtomicU64,
    /// Overloads reported by the audio system.
    pub xruns: AtomicU64,
    fault: AtomicU8,
}

impl StreamStats {
    /// Only the first fault counts: one unplug can produce several.
    pub fn set_fault(&self, fault: Fault) {
        let _ = self
            .fault
            .compare_exchange(0, fault as u8, Release, Relaxed);
    }

    pub fn fault(&self) -> Option<Fault> {
        match self.fault.load(Acquire) {
            1 => Some(Fault::Disconnected),
            2 => Some(Fault::Invalidated),
            3 => Some(Fault::Failed),
            4 => Some(Fault::Ended),
            _ => None,
        }
    }
}

/// `lost` frames are missing just before ring frame number `at`.
#[derive(Clone, Copy, Debug)]
struct Gap {
    at: u64,
    lost: u64,
}

pub struct RtSink {
    data: Producer<f32>,
    gaps: Producer<Gap>,
    stats: Arc<StreamStats>,
    channels: usize,
    written: u64,
    pending_lost: u64,
}

pub struct RingReader {
    data: Consumer<f32>,
    gaps: Consumer<Gap>,
    channels: usize,
    read: u64,
}

/// Allocates the ring and writes to all of it, so that the callback causes no page faults.
pub fn rt_ring(channels: u16, capacity_frames: usize) -> (RtSink, RingReader, Arc<StreamStats>) {
    let channels = usize::from(channels.max(1));
    let samples = channels * capacity_frames.max(1);
    let (mut data, mut data_reader) = RingBuffer::<f32>::new(samples);
    if let Ok(chunk) = data.write_chunk(samples) {
        chunk.commit_all(); // zeros
    }
    if let Ok(chunk) = data_reader.read_chunk(samples) {
        chunk.commit_all();
    }
    let (gaps, gap_reader) = RingBuffer::new(GAP_MARKERS);
    let stats = Arc::new(StreamStats::default());
    let sink = RtSink {
        data,
        gaps,
        stats: stats.clone(),
        channels,
        written: 0,
        pending_lost: 0,
    };
    let reader = RingReader {
        data: data_reader,
        gaps: gap_reader,
        channels,
        read: 0,
    };
    (sink, reader, stats)
}

impl RtSink {
    /// Free space. Only the file source may use it to wait.
    pub fn free_frames(&self) -> usize {
        self.data.slots() / self.channels
    }

    /// Takes a whole callback buffer or drops all of it, so channels can never shift. A loss is
    /// counted, and marked for the reader before the next audio that fits.
    pub fn push<T: Copy>(&mut self, interleaved: &[T], to_f32: impl Fn(T) -> f32) {
        let frames = interleaved.len() / self.channels;
        let samples = frames * self.channels;
        self.stats.callbacks.fetch_add(1, Relaxed);
        if !self.has_room(samples) {
            self.pending_lost += frames as u64;
            self.stats.frames_dropped.fetch_add(frames as u64, Relaxed);
            return;
        }
        if let Ok(chunk) = self.data.write_chunk_uninit(samples) {
            chunk.fill_from_iter(interleaved[..samples].iter().map(|&s| to_f32(s)));
            self.written += frames as u64;
        }
    }

    /// Audio may only follow a loss when the marker for the loss fits too.
    fn has_room(&mut self, samples: usize) -> bool {
        if self.data.slots() < samples {
            return false;
        }
        if self.pending_lost > 0 {
            let gap = Gap {
                at: self.written,
                lost: self.pending_lost,
            };
            if self.gaps.push(gap).is_err() {
                return false;
            }
            self.pending_lost = 0;
        }
        true
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Read {
    /// This many frames were written to the start of the buffer.
    Frames(usize),
    /// This many frames were lost here.
    Gap(u64),
    Empty,
    /// The writer is gone and everything was read.
    Closed,
}

impl RingReader {
    pub fn read(&mut self, out: &mut [f32]) -> Read {
        // The order matters: look for the end before the data, and for data before the gaps. The
        // fence makes the last writes visible, `is_abandoned` alone is a relaxed load.
        let closed = self.data.is_abandoned();
        fence(Acquire);
        let available = self.data.slots() / self.channels;
        let mut frames = available.min(out.len() / self.channels);
        if let Ok(&gap) = self.gaps.peek() {
            if gap.at <= self.read {
                let _ = self.gaps.pop();
                return Read::Gap(gap.lost);
            }
            frames = frames.min((gap.at - self.read) as usize);
        }
        if frames == 0 {
            return if closed { Read::Closed } else { Read::Empty };
        }
        match self
            .data
            .pop_entire_slice(&mut out[..frames * self.channels])
        {
            Ok(()) => {
                self.read += frames as u64;
                Read::Frames(frames)
            }
            Err(_) => Read::Empty,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{devices::on_stream_error, test_util::count_allocations};

    #[test]
    fn an_overrun_drops_whole_buffers_and_marks_the_gap() {
        let (mut sink, mut reader, stats) = rt_ring(2, 10);
        let block = |first: usize| {
            (first * 2..(first + 4) * 2)
                .map(|v| v as f32)
                .collect::<Vec<_>>()
        };
        for i in 0..5 {
            sink.push(&block(i * 4), |s| s); // 4 frames each: 2 fit, 3 are lost
        }
        let mut buf = [0f32; 6];
        let mut got = vec![];
        while let Read::Frames(n) = reader.read(&mut buf) {
            got.extend_from_slice(&buf[..n * 2]);
        }
        assert_eq!(got, (0..16).map(|v| v as f32).collect::<Vec<_>>());

        sink.push(&block(20), |s| s);
        assert_eq!(reader.read(&mut buf), Read::Gap(12));
        assert_eq!(reader.read(&mut buf), Read::Frames(3));
        assert_eq!(buf[0], 40.0);
        assert_eq!(stats.frames_dropped.load(Relaxed), 12);
        drop(sink);
        assert_eq!(reader.read(&mut buf), Read::Frames(1));
        assert_eq!(reader.read(&mut buf), Read::Closed);
    }

    #[test]
    fn audio_never_passes_a_loss_that_could_not_be_marked() {
        // One free frame is enough for the audio, but all markers are in use.
        let (mut sink, mut reader, _) = rt_ring(1, 100);
        for i in 0..GAP_MARKERS + 5 {
            sink.push(&[0.0; 101], |s| s); // too long: lost
            sink.push(&[i as f32], |s| s);
        }
        let (mut frames, mut lost, mut buf) = (0, 0, [0f32; 1]);
        loop {
            match reader.read(&mut buf) {
                Read::Frames(n) => {
                    assert_eq!(buf[0] as usize, frames);
                    frames += n;
                }
                Read::Gap(n) => lost += n,
                _ => break,
            }
        }
        assert_eq!((frames, lost), (GAP_MARKERS, 101 * GAP_MARKERS as u64));
        sink.push(&[7.0], |s| s);
        assert_eq!(reader.read(&mut buf), Read::Gap(5 * 102));
    }

    #[test]
    fn the_ring_is_correct_across_threads() {
        const WRAP: u32 = 1_000_000;
        let (mut sink, mut reader, _) = rt_ring(3, 1000);
        let writer = std::thread::spawn(move || {
            let mut n = 0u32;
            for i in 0..20_000 {
                let block: Vec<f32> = (0..64 * 3).map(|i| ((n + i) % WRAP) as f32).collect();
                sink.push(&block, |s| s);
                n += 64 * 3;
                if i % 7 == 0 {
                    std::thread::yield_now();
                }
            }
            u64::from(n) / 3
        });
        let (mut buf, mut frame) = (vec![0f32; 300], 0u64);
        loop {
            match reader.read(&mut buf) {
                Read::Frames(n) => {
                    for f in buf[..n * 3].chunks(3) {
                        assert_eq!(f[0], ((frame * 3) % u64::from(WRAP)) as f32);
                        frame += 1;
                    }
                }
                Read::Gap(lost) => frame += lost,
                Read::Empty => std::hint::spin_loop(),
                Read::Closed => break,
            }
        }
        // A loss at the very end has no later audio that could mark it.
        assert!(frame <= writer.join().unwrap());
    }

    #[test]
    fn the_callbacks_never_allocate() {
        let (mut sink, _reader, stats) = rt_ring(64, 4_800);
        let floats = vec![0.1f32; 64 * 512];
        let ints = vec![100i16; 64 * 512];
        let (xrun, gone) = (
            cpal::Error::new(cpal::ErrorKind::Xrun),
            cpal::Error::new(cpal::ErrorKind::DeviceNotAvailable),
        );
        let allocations = count_allocations(|| {
            for _ in 0..100 {
                sink.push(&floats, |s| s);
                sink.push(&ints, |s| f32::from(s) / 32768.0);
            }
            on_stream_error(&stats, &xrun);
            on_stream_error(&stats, &gone);
        });
        assert_eq!(allocations, 0);
        assert!(stats.frames_dropped.load(Relaxed) > 0);
        assert_eq!(stats.xruns.load(Relaxed), 1);
        assert_eq!(stats.fault(), Some(Fault::Disconnected));
        stats.set_fault(Fault::Ended);
        assert_eq!(stats.fault(), Some(Fault::Disconnected));
    }
}
