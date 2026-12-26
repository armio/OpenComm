# Test recordings

`generate.py` makes the recordings that `OPENCOMM_TEST_CORPUS` and `scripts/e2e.py` expect: 36 short
comms calls in Spanish, English and both, spoken by a speech synthesizer, each one clean, with an
intercom sound and with two levels of music, and three sessions with several channels.

```sh
python3 -m venv venv && venv/bin/pip install -r scripts/corpus/requirements.txt
venv/bin/python scripts/corpus/generate.py OUT_DIR VOICES_DIR
export OPENCOMM_TEST_CORPUS=OUT_DIR
```

`VOICES_DIR` holds `NAME.onnx` and `NAME.onnx.json` for these voices from
[rhasspy/piper-voices](https://huggingface.co/rhasspy/piper-voices): `en_US-bryce-medium`,
`en_US-kristin-medium`, `en_GB-cori-high`, `es_MX-claude-high`, `es_MX-ald-medium`,
`es_AR-daniela-high`. Check the licence on the card of each voice before you give recordings to others.

The synthesizer gives another take each time, so your numbers differ a little from those in the README.
For those, nine takes that a recognizer could not understand were replaced, which makes the result
somewhat optimistic. Keep `OUT_DIR/raw`: with the same takes everything else comes out the same. To
compare a change of the code, run both versions on the same recordings.

A third argument adds human recordings: a folder with WAV files and `human.json`, a list of
`{"id", "file", "lang", "voice", "source", "text"}`. The README numbers include three such recordings,
one by John F. Kennedy (public domain, from the samples of whisper.cpp) and two from google/fleurs
(es_419, CC BY 4.0). Never add recordings to the repository.

## Your own recordings

The tests read `manifest.json` in the folder:

- `sessions`: a list. `file` is a WAV file beside the manifest (only its name counts), `channels` and
  `duration_s` describe it, and `events` lists every utterance: `channel` (from 1), `start_s`, `end_s`,
  `gap_before_s` (silence since the utterance before it on this channel), `utterance_id`, `text`, and
  `lang` (`es`, `en` or `mixed`).
- `utterances`: `id`, `lang` and `text_norm` (small letters, no punctuation, numbers as words). The
  files are `utterances/VARIANT/ID.wav`, with the variants `clean16k`, `clean48k`, `intercom`,
  `noisy10` and `noisy3`.
- `nonspeech/pa_bleed_60s_16k.wav`: music without speech.

`scripts/e2e.py` needs only `sessions`. Some Rust tests name single utterances and work only with the
generated recordings.
