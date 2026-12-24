//! Pure Rust streaming inference for Silero VAD (16 kHz), reading the ggml files from
//! <https://huggingface.co/ggml-org/whisper-vad> (v5.1.2 and v6.2.0, 885 KB, MIT).
//! No ONNX Runtime and no whisper.cpp needed. Unlike whisper.cpp's own wrapper, LSTM
//! state and the 64 sample left context persist between frames, as in upstream Silero.
use crate::FrameVad;
use std::{collections::HashMap, sync::Arc};

const WINDOW: usize = 512;
const CONTEXT: usize = 64;
const PAD: usize = 64;
const FFT: usize = 256;
const HOP: usize = 128;
const STEPS: usize = 4;
const BINS: usize = 129;
const HID: usize = 128;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("silero model: {0}")]
pub struct SileroError(pub &'static str);

struct Conv {
    // [out][in * 3]: for each input channel, 3 consecutive taps
    w: Vec<f32>,
    b: Vec<f32>,
    cin: usize,
    cout: usize,
    stride: usize,
}

/// Immutable weights, shared by all channels through `Arc`.
pub struct SileroModel {
    basis: Vec<f32>, // [258][256]
    enc: [Conv; 4],
    ih_w: Vec<f32>, // [512][128]
    ih_b: Vec<f32>,
    hh_w: Vec<f32>,
    hh_b: Vec<f32>,
    out_w: Vec<f32>,
    out_b: f32,
}

struct Reader<'a>(&'a [u8]);
impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], SileroError> {
        if n > self.0.len() {
            return Err(SileroError("truncated file"));
        }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Ok(a)
    }
    fn i32(&mut self) -> Result<i32, SileroError> {
        let b = self.take(4)?;
        Ok(i32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }
    fn len(&mut self, max: usize) -> Result<usize, SileroError> {
        usize::try_from(self.i32()?)
            .ok()
            .filter(|v| *v <= max)
            .ok_or(SileroError("bad length"))
    }
}

fn f16_to_f32(h: u16) -> f32 {
    let sign = if h & 0x8000 != 0 { -1.0 } else { 1.0 };
    let exp = i32::from((h >> 10) & 0x1f);
    let man = f32::from(h & 0x3ff);
    match exp {
        0 => sign * man * 2f32.powi(-24),
        31 => f32::NAN,
        e => sign * (1.0 + man / 1024.0) * 2f32.powi(e - 15),
    }
}

impl SileroModel {
    /// Parses a ggml Silero file. Never panics on bad input.
    pub fn from_bytes(bytes: &[u8]) -> Result<Arc<Self>, SileroError> {
        let mut r = Reader(bytes);
        if r.i32()? != 0x6767_6d6c {
            return Err(SileroError("bad magic"));
        }
        let n = r.len(64)?;
        r.take(n)?; // model type
        for _ in 0..3 {
            r.i32()?; // version
        }
        if r.len(4096)? != WINDOW {
            return Err(SileroError("unsupported window size"));
        }
        r.i32()?; // context
        let layers = r.len(16)?;
        for _ in 0..layers * 3 + 4 {
            r.i32()?;
        }
        let mut t: HashMap<String, Vec<f32>> = HashMap::new();
        while !r.0.is_empty() {
            let dims = r.len(4)?;
            let name_len = r.len(256)?;
            let ty = r.i32()?;
            let mut n = 1usize;
            for _ in 0..dims {
                n = n.saturating_mul(r.len(1 << 20)?);
            }
            if n > 1 << 22 {
                return Err(SileroError("tensor too large"));
            }
            let name = String::from_utf8_lossy(r.take(name_len)?).into_owned();
            let data: Vec<f32> = match ty {
                0 => r
                    .take(n * 4)?
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
                    .collect(),
                1 => r
                    .take(n * 2)?
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|b| f16_to_f32(u16::from_le_bytes([b[0], b[1]])))
                    .collect(),
                _ => return Err(SileroError("unsupported tensor type")),
            };
            if data.iter().any(|v| !v.is_finite()) {
                return Err(SileroError("non-finite weight"));
            }
            t.insert(name, data);
        }
        let mut get = |name: &str, len: usize| match t.remove(name) {
            Some(v) if v.len() == len => Ok(v),
            Some(_) => Err(SileroError("tensor has the wrong size")),
            None => Err(SileroError("missing tensor")),
        };
        let basis = get("_model.stft.forward_basis_buffer", 2 * BINS * FFT)?;
        let mut conv =
            |i: usize, cin: usize, cout: usize, stride: usize| -> Result<Conv, SileroError> {
                Ok(Conv {
                    w: get(
                        &format!("_model.encoder.{i}.reparam_conv.weight"),
                        3 * cin * cout,
                    )?,
                    b: get(&format!("_model.encoder.{i}.reparam_conv.bias"), cout)?,
                    cin,
                    cout,
                    stride,
                })
            };
        let enc = [
            conv(0, BINS, 128, 1)?,
            conv(1, 128, 64, 2)?,
            conv(2, 64, 64, 2)?,
            conv(3, 64, HID, 1)?,
        ];
        Ok(Arc::new(Self {
            basis,
            enc,
            ih_w: get("_model.decoder.rnn.weight_ih", 4 * HID * HID)?,
            ih_b: get("_model.decoder.rnn.bias_ih", 4 * HID)?,
            hh_w: get("_model.decoder.rnn.weight_hh", 4 * HID * HID)?,
            hh_b: get("_model.decoder.rnn.bias_hh", 4 * HID)?,
            out_w: get("_model.decoder.decoder.2.weight", HID)?,
            out_b: get("_model.decoder.decoder.2.bias", 1)?[0],
        }))
    }
}

/// Dot product written so LLVM vectorizes it (NEON and SSE baseline).
fn dot(a: &[f32], b: &[f32]) -> f32 {
    let mut acc = [0f32; 16];
    let ((ca, ra), (cb, rb)) = (a.as_chunks::<16>(), b.as_chunks::<16>());
    let tail: f32 = ra.iter().zip(rb).map(|(x, y)| x * y).sum();
    for (x, y) in ca.iter().zip(cb) {
        for i in 0..16 {
            acc[i] += x[i] * y[i];
        }
    }
    acc.iter().sum::<f32>() + tail
}

/// `x` and result are [step][channel]; kernel 3, padding 1, then ReLU.
fn conv_relu(c: &Conv, x: &[f32], steps: usize, out: &mut Vec<f32>, patch: &mut Vec<f32>) -> usize {
    out.clear();
    let n = (steps - 1) / c.stride + 1;
    for s in 0..n {
        let centre = s * c.stride;
        patch.clear();
        patch.resize(c.cin * 3, 0.0);
        for k in 0..3 {
            let Some(src) = (centre + k).checked_sub(1).filter(|p| *p < steps) else {
                continue;
            };
            for (i, v) in x[src * c.cin..(src + 1) * c.cin].iter().enumerate() {
                patch[i * 3 + k] = *v;
            }
        }
        for o in 0..c.cout {
            let w = &c.w[o * c.cin * 3..(o + 1) * c.cin * 3];
            out.push((dot(w, patch) + c.b[o]).max(0.0));
        }
    }
    n
}

fn sigmoid(x: f32) -> f32 {
    1.0 / (1.0 + (-x).exp())
}

/// Per-channel streaming state.
pub struct SileroVad {
    model: Arc<SileroModel>,
    h: Vec<f32>,
    c: Vec<f32>,
    input: Vec<f32>, // context + window + right reflection
    a: Vec<f32>,
    b: Vec<f32>,
    patch: Vec<f32>,
}

impl SileroVad {
    pub fn new(model: Arc<SileroModel>) -> Self {
        Self {
            model,
            h: vec![0.0; HID],
            c: vec![0.0; HID],
            input: vec![0.0; CONTEXT + WINDOW + PAD],
            a: Vec::new(),
            b: Vec::new(),
            patch: Vec::new(),
        }
    }
}

impl FrameVad for SileroVad {
    fn frame_len(&self) -> usize {
        WINDOW
    }

    fn predict(&mut self, frame: &[f32]) -> f32 {
        if frame.len() != WINDOW {
            return 0.0;
        }
        let m = self.model.clone();
        // the last 64 samples of the previous window become the left context
        self.input.copy_within(WINDOW..WINDOW + CONTEXT, 0);
        self.input[CONTEXT..CONTEXT + WINDOW].copy_from_slice(frame);
        let end = CONTEXT + WINDOW;
        for i in 0..PAD {
            self.input[end + i] = self.input[end - 2 - i];
        }
        self.a.clear();
        for s in 0..STEPS {
            let x = &self.input[s * HOP..s * HOP + FFT];
            for k in 0..BINS {
                let re = dot(&m.basis[k * FFT..(k + 1) * FFT], x);
                let im = dot(&m.basis[(BINS + k) * FFT..(BINS + k + 1) * FFT], x);
                self.a.push((re * re + im * im).sqrt());
            }
        }
        let mut steps = STEPS;
        for c in &m.enc {
            steps = conv_relu(c, &self.a, steps, &mut self.b, &mut self.patch);
            std::mem::swap(&mut self.a, &mut self.b);
        }
        let x = &self.a[..HID];
        self.b.clear();
        for g in 0..4 * HID {
            let row = g * HID..(g + 1) * HID;
            self.b.push(
                dot(&m.ih_w[row.clone()], x) + m.ih_b[g] + dot(&m.hh_w[row], &self.h) + m.hh_b[g],
            );
        }
        let mut y = m.out_b;
        for i in 0..HID {
            let (ig, fg) = (sigmoid(self.b[i]), sigmoid(self.b[HID + i]));
            let (cell, og) = (self.b[2 * HID + i].tanh(), sigmoid(self.b[3 * HID + i]));
            self.c[i] = fg * self.c[i] + ig * cell;
            self.h[i] = og * self.c[i].tanh();
            y += self.h[i].max(0.0) * m.out_w[i];
        }
        let p = sigmoid(y);
        if p.is_finite() {
            p
        } else {
            self.reset();
            0.0
        }
    }

    fn reset(&mut self) {
        self.h.fill(0.0);
        self.c.fill(0.0);
        self.input.fill(0.0);
    }
}
