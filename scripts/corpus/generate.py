#!/usr/bin/env python3
"""Makes the test recordings with a speech synthesizer. README.md in this folder explains how.

    generate.py OUT_DIR VOICES_DIR [HUMAN_DIR]

The takes of the synthesizer are kept in OUT_DIR/raw. Piper has no seed: without a file there you get
a new take, with another length, and every timeline after it moves. The rest is deterministic.
"""
import json, math, os, re, sys
import numpy as np, soundfile as sf
from num2words import num2words
from scipy.signal import butter, lfilter, resample_poly, sosfilt, sosfiltfilt

if len(sys.argv) not in (3, 4): sys.exit(__doc__)
OUT, VOICES = os.path.abspath(sys.argv[1]), sys.argv[2]
HUMAN = sys.argv[3] if len(sys.argv) == 4 else None
B, K, C = "en_US-bryce-medium", "en_US-kristin-medium", "en_GB-cori-high"
M, L, D = "es_MX-claude-high", "es_MX-ald-medium", "es_AR-daniela-high"

# (id, lang, voice, length_scale, reference text, optional tts override)
U = [
 ("en01_go", "en", K, 1.1, "Go."),
 ("en02_copy", "en", B, 1.05, "Copy."),
 ("en03_standby_cue42", "en", K, 1.0, "Standby lights cue 42."),
 ("en04_lx_go", "en", C, 1.0, "LX cue 17, go.", "L X, cue 17, go."),
 ("en05_foh_vocal", "en", B, 1.0, "FOH, can you bring up the lead vocal a little bit?", "F O H, can you bring up the lead vocal a little bit?"),
 ("en06_audio_rf", "en", C, 1.0, "Audio, we have an RF dropout on wireless 2.", "Audio, we have an R F dropout on wireless two."),
 ("en07_monitors_inears", "en", C, 1.0, "Monitors, the drummer wants more click in his in-ears."),
 ("en08_a2_backstage", "en", K, 1.0, "A2, please check the handheld backstage before the next song.", "A two, please check the handheld backstage before the next song."),
 ("en09_house_lights", "en", K, 1.0, "House lights to half. Standby curtain."),
 ("en10_intermission", "en", C, 1.0, "Five minutes to the end of intermission. Everybody back to places, please."),
 ("en11_feedback", "en", B, 1.0, "I am hearing feedback in the stage left wedge, somewhere around 2 kilohertz."),
 ("en12_playback", "en", K, 1.0, "Playback is ready. Track 7 is loaded, waiting for your go."),
 ("en13_long_sm", "en", K, 1.0,
  "Good evening everyone, this is your half hour call. Tonight we have a small change in the second act. "
  "After the ballad, Maria stays on stage and we go straight into the band introduction. "
  "Audio, keep her microphone open. "
  "The guest singer enters from stage right with handheld number 4. "
  "Thank you, and have a great show."),
 ("es01_copiado", "es", D, 1.0, "Copiado."),
 ("es02_dale", "es", D, 1.0, "Dale."),
 ("es03_telon", "es", M, 1.0, "Prevenidos con el telón."),
 ("es04_sube_monitor", "es", M, 1.0, "Sube el monitor del cantante, por favor."),
 ("es05_audio_inalambrico", "es", M, 1.0, "Audio, tenemos un problema con el inalámbrico dos."),
 ("es06_mic_tres", "es", L, 1.0, "El micrófono tres no está llegando, revisa el cable."),
 ("es07_sonido_musica", "es", M, 1.0, "Sonido, baja un poco la música, que no se entiende al presentador."),
 ("es08_monitores", "es", D, 1.0, "Monitores, el guitarrista dice que no se escucha en el lado izquierdo."),
 ("es09_cinco_minutos", "es", D, 1.0, "Cinco minutos para empezar. Todo el mundo a sus puestos."),
 ("es10_luces", "es", L, 1.0, "Baja las luces de la sala y espera mi señal."),
 ("es11_carlos", "es", M, 1.0, "Carlos, cámbiale las baterías al micrófono de Ana antes de la próxima canción."),
 ("es12_sonido_listo", "es", L, 1.0, "¿Sonido, estamos listos para la prueba?"),
 ("es13_long_director", "es", M, 1.0,
  "Buenas noches a todos, les habla el director. Hoy vamos a hacer un cambio en la segunda parte del concierto. "
  "Cuando termine la balada, la cantante se queda en el escenario y saluda al público. "
  "Sonido, no cierren el micrófono de ella. "
  "Después entra el invitado por la derecha con el micrófono número cuatro. "
  "Muchas gracias y buen show."),
 ("mx01_standby_cue42", "mixed", M, 1.0, "Standby para el cue 42."),
 ("mx02_lx_go", "mixed", M, 1.0, "LX cue 15, go. Luces, dale."),
 ("mx03_foh_feedback", "mixed", M, 1.0, "FOH, tenemos feedback en el micrófono del cantante."),
 ("mx04_inears", "mixed", M, 1.0, "Audio, el bajista no tiene señal en los in-ears."),
 ("mx05_playback", "mixed", M, 1.0, "Cuando termine el playback, me das el go."),
 ("mx06_house_lights", "mixed", M, 1.0, "House lights a la mitad y standby con el telón."),
 ("mx07_a2_rf", "mixed", L, 1.0, "A2, revisa el RF del inalámbrico cinco, por favor."),
 ("mx08_intermission", "mixed", M, 1.0, "Quedan diez minutos de intermission, avísale a stage left."),
 ("mx09_copy_foh", "mixed", L, 1.2, "Copy, sube el monitor y avísale a FOH."),
 ("mx10_blackout", "mixed", L, 1.0, "Blackout en tres, dos, uno, go. Sonido, abre el micrófono uno."),
]
# English words as a Caribbean / Latin American speaker says them, for Spanish voices.
RESPELL = [("house lights", "jáus láits"), ("stage left", "estéich left"), ("in-ears", "iníers"),
 ("intermission", "intermíshon"), ("standby", "stambái"), ("feedback", "fídbac"), ("playback", "pléibac"),
 ("blackout", "blacáut"), ("copy", "cópi"), ("cue", "kiú"), ("go", "góu"), ("lx", "él ex"),
 ("foh", "éf ou éich"), ("rf", "erre efe"), ("a2", "ei tú"), ("show", "shou")]
KEYWORDS = ["audio", "sonido", "foh"]

def tts_text(u):
    if len(u) > 5: return u[5]
    t = u[4]
    if u[2].startswith("es"):
        for a, b in RESPELL: t = re.sub(rf"\b{re.escape(a)}\b", b, t, flags=re.I)
    return t

def norm(text, lang):
    t = re.sub(r"(?<![A-Za-z])\d+", lambda m: num2words(int(m[0]), lang="en" if lang == "en" else "es"), text)
    t = re.sub(r"[^\w\s]", " ", t.lower().replace("-", " "))
    return " ".join(t.split())

# ---------- dsp ----------
db = lambda x: 20 * math.log10(max(float(x), 1e-12))
lin = lambda d: 10 ** (d / 20)
rms = lambda x: float(np.sqrt(np.mean(np.square(x)))) if len(x) else 0.0

def frames(x, sr, ms=20):
    n = int(sr * ms / 1000); m = len(x) // n
    return np.sqrt(np.mean(x[:m * n].reshape(m, n) ** 2, axis=1) + 1e-20)

def active_rms(x, sr):
    """RMS over 20 ms frames within 30 dB of the loudest frame (pauses excluded)."""
    f = frames(x, sr); a = f[f > f.max() * lin(-30)]
    return float(np.sqrt(np.mean(a ** 2)))

def trim(x, sr, thr=-40):
    f = frames(x, sr, 10); i = np.where(f > f.max() * lin(thr))[0]; n = sr // 100
    x = x[max(0, (i[0] - 1) * n):min(len(x), (i[-1] + 4) * n)].copy()
    k = sr // 200; w = np.linspace(0, 1, k); x[:k] *= w; x[-k:] *= w[::-1]
    return x

def pauses(x, sr, min_s=0.15):
    f = frames(x, sr, 10); q = f < f.max() * lin(-35); out = []; s = None
    for i, v in enumerate(np.append(q, False)):
        if v and s is None: s = i
        if not v and s is not None:
            if (i - s) * .01 >= min_s: out.append([round(s * .01, 2), round(i * .01, 2)])
            s = None
    return out

def level(x, sr, target=-20.0, peak=-1.0):
    x = x * (lin(target) / active_rms(x, sr)); p = np.abs(x).max()
    return x * min(1.0, lin(peak) / p)

def intercom(x, sr):
    y = sosfilt(butter(4, [300, 3400], "bandpass", fs=sr, output="sos"), x)
    a = math.exp(-1 / (sr * 0.02))
    env = np.sqrt(np.maximum(lfilter([1 - a], [1, -a], y ** 2), 1e-12))
    t = lin(-28); y = y * np.where(env > t, (env / t) ** (1 / 3 - 1), 1.0)   # 3:1 above -28 dBFS
    y *= 0.5 / np.percentile(np.abs(y), 99.5)                                 # top 0.5 % of samples clip
    return np.clip(y, -0.5, 0.5)

def pink(n, rng):
    X = np.fft.rfft(rng.standard_normal(n)); f = np.arange(len(X)); f[0] = 1
    y = np.fft.irfft(X / np.sqrt(f), n); return y / rms(y)

def music(n, sr, seed):
    """PA bleed: 4-chord saw pad, 120 bpm kick, off-beat hats, pink noise. Returns RMS 1.0."""
    rng = np.random.default_rng(seed); t = np.arange(n) / sr
    chords = [(57, 60, 64, 69), (53, 57, 60, 65), (48, 55, 64, 67), (55, 59, 62, 67)]
    seg = (t // 2).astype(int) % 4; pad = np.zeros(n)
    for ci, ch in enumerate(chords):
        s = np.zeros(n)
        for m in ch:
            f = 440 * 2 ** ((m - 69) / 12)
            for h in range(1, 9):
                if f * h < sr * 0.45: s += np.sin(2 * np.pi * f * h * t + rng.uniform(0, 6.28)) / h
        pad += s * lfilter([0.005], [1, -0.995], (seg == ci).astype(float))
    pad = sosfilt(butter(2, 2500, "low", fs=sr, output="sos"), pad)
    tb = t % 0.5; kick = np.sin(2 * np.pi * (50 * tb + 4 * (1 - np.exp(-tb * 30)))) * np.exp(-tb * 12)
    hat = sosfilt(butter(2, min(6000, sr * .4), "high", fs=sr, output="sos"), rng.standard_normal(n)) * np.exp(-((t + .25) % .5) * 40)
    y = pad / rms(pad) + 0.9 * kick / rms(kick) + 0.35 * hat / rms(hat) + 0.5 * pink(n, rng)
    return y / rms(y)

def band(x, sr): return sosfiltfilt(butter(4, [300, 3400], "bandpass", fs=sr, output="sos"), x)
def write(path, x, sr, subtype="PCM_16"):
    os.makedirs(os.path.dirname(path), exist_ok=True); assert np.abs(x).max() <= 1.0, path
    sf.write(path, x, sr, subtype=subtype); return path

# ---------- 1. tts ----------
_loaded = {}
def synth(u):
    p = f"{OUT}/raw/{u[0]}.wav"
    if not os.path.exists(p):
        from piper_tts import PiperVoice, SynthesisConfig
        v = _loaded.setdefault(u[2], None) or PiperVoice.load(f"{VOICES}/{u[2]}.onnx"); _loaded[u[2]] = v
        parts, sr = [], None
        for c in v.synthesize(tts_text(u), SynthesisConfig(length_scale=u[3])):
            sr = c.sample_rate
            if parts: parts.append(np.zeros(int(sr * 0.25)))
            parts.append(trim(c.audio_float_array.astype(float), sr))
        write(p, np.concatenate(parts) * 0.9, sr)
    return sf.read(p)

# ---------- 2. utterances and variants ----------
def variants(id, x, sr, seed):
    d = OUT + "/utterances"; g = math.gcd(sr, 48000); g16 = math.gcd(sr, 16000)
    c48 = level(resample_poly(x, 48000 // g, sr // g), 48000); c16 = level(resample_poly(x, 16000 // g16, sr // g16), 16000)
    files = {"clean16k": write(f"{d}/clean16k/{id}.wav", c16, 16000), "clean48k": write(f"{d}/clean48k/{id}.wav", c48, 48000),
             "intercom": write(f"{d}/intercom/{id}.wav", intercom(c16, 16000), 16000)}
    nz = music(len(c16) + 16000, 16000, seed)[8000:8000 + len(c16)]; nz /= rms(nz); sp = active_rms(c16, 16000); snr = {}
    for s in (10, 3):
        n = nz * sp * lin(-s); g = min(1.0, lin(-1) / np.abs(c16 + n).max())
        files[f"noisy{s}"] = write(f"{d}/noisy{s}/{id}.wav", (c16 + n) * g, 16000)
        snr[f"noisy{s}"] = {"broadband_db": s, "band_300_3400_db": round(db(active_rms(band(c16, 16000), 16000) / rms(band(n, 16000))), 1)}
    return c48, {"duration_s": round(len(c16) / 16000, 4), "active_rms_dbfs": round(db(sp), 2), "internal_pauses_s": pauses(c16, 16000), "snr": snr, "files": files}

utts, bank, meta = [], {}, {}
for i, u in enumerate(U):
    x, sr = synth(u); x = trim(x, sr, -34); c48, v = variants(u[0], x, sr, 100 + i)
    n = norm(u[4], u[1]); bank[u[0]] = c48
    e = {"id": u[0], "lang": u[1], "text": u[4], "text_norm": n, "keywords": [k for k in KEYWORDS if k in n.split()], "voice": u[2], "source": "piper", "tts_input": tts_text(u), **v}
    utts.append(e); meta[u[0]] = e

human = json.load(open(f"{HUMAN}/human.json")) if HUMAN else []
for i, h in enumerate(human):
    x, sr = sf.read(f"{HUMAN}/{h['file']}"); x = trim(x, sr, -34); _, v = variants(h["id"], x, sr, 500 + i)
    utts.append({"id": h["id"], "lang": h["lang"], "text": h["text"], "text_norm": norm(h["text"], h["lang"]), "keywords": [], "voice": h["voice"], "source": h["source"], "tts_input": None, **v})

# ---------- 3. sessions ----------
def noise(n, d, seed): return np.random.default_rng(seed).standard_normal(n) * lin(d)

def session(name, sr, dur, beds, tracks, subtype, fmt, extra=(), effects={}, gains={}):
    """tracks: {channel: [("at"|"gap", seconds, utterance_id)]}; gap is measured from the previous event end."""
    N = int(sr * dur); X = np.stack(beds, 1); assert X.shape == (N, len(beds)); ev = []
    for ch, items in tracks.items():
        pos = 0
        for kind, s, id in items:
            x = bank[id]
            if ch in effects: x = effects[ch](x, 48000)
            if sr != 48000: g = math.gcd(sr, 48000); x = resample_poly(x, sr // g, 48000 // g)
            x = x * lin(gains.get(ch, 0)); a = int(round(s * sr)) + (pos if kind == "gap" else 0); b = a + len(x)
            assert a >= pos and b <= N, (name, ch, id, a / sr, b / sr, pos / sr)
            X[a:b, ch - 1] += x
            ev.append({"channel": ch, "start_s": round(a / sr, 6), "end_s": round(b / sr, 6), "start_frame": a, "end_frame": b,
                       "gap_before_s": round((a - pos) / sr, 4), "utterance_id": id, "text": meta[id]["text"], "text_norm": meta[id]["text_norm"], "lang": meta[id]["lang"], "gain_db": gains.get(ch, 0)})
            pos = b
    ns = []
    for ch, start, kind, y in extra:
        a = int(start * sr); X[a:a + len(y), ch - 1] += y
        ns.append({"channel": ch, "start_s": start, "end_s": round(start + len(y) / sr, 6), "type": kind})
    ev.sort(key=lambda e: (e["start_s"], e["channel"]))
    return {"file": write(f"{OUT}/{name}", X, sr, subtype), "sample_rate": sr, "channels": X.shape[1], "sample_format": fmt, "duration_s": dur, "events": ev, "non_speech_events": ns}

def thump(sr):
    t = np.arange(int(.35 * sr)) / sr; y = np.sin(2 * np.pi * 70 * t) * np.exp(-t * 14); k = int(.004 * sr)
    y[:k] += np.random.default_rng(9).standard_normal(k) * .5; return y / np.abs(y).max() * lin(-2)
def burst(sr, s, d):
    y = music(int(s * sr), sr, 77) * lin(d); k = int(.05 * sr); w = np.linspace(0, 1, k); y[:k] *= w; y[-k:] *= w[::-1]; return y

N4 = 48000 * 120; t = np.arange(N4) / 48000
bed3 = pink(N4, np.random.default_rng(3)) * lin(-48) + lin(-52) * np.sin(2 * np.pi * 60 * t)
G = "gap"
sessions = [session("session_4ch_48k.wav", 48000, 120.0, [noise(N4, -70, 1), noise(N4, -70, 2), bed3, noise(N4, -65, 4)], {
    1: [("at", 2, "en03_standby_cue42"), (G, .15, "en04_lx_go"), (G, .4, "en02_copy"), (G, 2, "en05_foh_vocal"), ("at", 24, "en13_long_sm"),
        ("at", 66, "en09_house_lights"), (G, .15, "en01_go"), ("at", 92, "en01_go"), (G, 2, "en06_audio_rf"), (G, .4, "en12_playback"), (G, 2, "en10_intermission")],
    2: [("at", 3, "es03_telon"), (G, .4, "es04_sube_monitor"), (G, 2, "es01_copiado"), (G, .15, "es05_audio_inalambrico"), ("at", 30, "es07_sonido_musica"),
        (G, 2, "es02_dale"), ("at", 52, "es09_cinco_minutos"), (G, .4, "es10_luces"), ("at", 92.5, "es12_sonido_listo"), (G, .15, "es06_mic_tres"), (G, 2, "es11_carlos")],
    3: [("at", 8, "mx01_standby_cue42"), (G, .15, "mx02_lx_go"), (G, 2, "mx03_foh_feedback"), ("at", 34, "mx04_inears"), (G, .4, "mx05_playback"),
        ("at", 58, "mx06_house_lights"), (G, .15, "mx07_a2_rf"), ("at", 96, "mx10_blackout"), (G, .4, "mx09_copy_foh"), (G, 2, "mx08_intermission")]},
    "PCM_24", "s24le (24-bit PCM)", effects={3: intercom},
    extra=[(4, 40.0, "thump", thump(48000)), (4, 80.0, "music", burst(48000, 6, -18))])]
N16 = 48000 * 60
sessions.append(session("session_16ch_48k.wav", 48000, 60.0, [noise(N16, -75, 20 + c) if c in (1, 2, 3, 9, 12) else np.zeros(N16) for c in range(1, 17)], {
    9: [("at", 1.5, "en07_monitors_inears"), (G, 2, "en08_a2_backstage"), ("at", 20, "en11_feedback"), (G, .4, "en02_copy"), ("at", 45, "en04_lx_go")],
    12: [("at", 3, "es08_monitores"), (G, 2, "es01_copiado"), ("at", 26, "mx03_foh_feedback"), (G, .4, "es05_audio_inalambrico"), ("at", 46, "mx01_standby_cue42"), (G, 2, "mx10_blackout")]},
    "FLOAT", "f32le (32-bit float)", gains={12: -10}))
N2 = 44100 * 40
sessions.append(session("session_2ch_44k1.wav", 44100, 40.0, [noise(N2, -70, 41), np.zeros(N2)], {
    1: [("at", 1, "en09_house_lights"), (G, 2, "es04_sube_monitor"), (G, .4, "mx09_copy_foh"), ("at", 26, "en06_audio_rf"), (G, 2, "es07_sonido_musica")]},
    "PCM_16", "s16le (16-bit PCM)"))
extras = [{"file": write(f"{OUT}/nonspeech/pa_bleed_60s_16k.wav", np.clip(music(960000, 16000, 900) * lin(-20), -1, 1), 16000), "description": "60 s PA bleed, no speech, -20 dBFS RMS. A VAD/STT run should yield zero messages."}]
json.dump({"version": 1, "keywords_checked": KEYWORDS, "utterances": utts, "sessions": sessions, "nonspeech": extras}, open(f"{OUT}/manifest.json", "w"), ensure_ascii=False, indent=1)
print(len(utts), "utterances", {s["file"].split("/")[-1]: len(s["events"]) for s in sessions})
