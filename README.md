# OpenComm

Live show talkback transcriber for macOS. OpenComm listens to production comms from an audio
interface or a Dante network (through Dante Virtual Soundcard), transcribes it on your machine in
Spanish and English, and shows it as a chat log you can glance at while mixing.

- Works with any CoreAudio input device, up to 64 channels. Pick the channels that carry comms and
  name them; each channel becomes a sender in the log.
- Local transcription, no cloud. Spanish, English, and sentences that mix both.
- Alerts for every new message, and stronger ones for the keywords you choose.
- Large touch targets for touchscreens at front of house, and a compact overlay window.
- AI agents can configure and operate it: a plain config file, a command line, and a built-in MCP
  server. See the [guide for agents](docs/agent-guide.md).

## Status

Early development. The whole path from the audio input to the log works and is tested on Linux with
recorded comms and the real speech models. The macOS app is built and tested by continuous
integration, but nobody has used it with a real audio interface, Dante or a touchscreen yet. Do not
depend on it in a show.

Audio safety: OpenComm opens only the input that you choose, never changes the sample rate of a
device, and never plays an alert on the system default output, which may feed the PA.

## Build

You need Rust 1.100 or newer, CMake and a C++ compiler. The app needs macOS 14.2 or newer. It also
builds and runs on Linux, which is used for development and tests; the packages that it needs there
are in [ci.yml](.github/workflows/ci.yml).

On a Mac, this builds `dist/OpenComm.app`:

```sh
xcode-select --install
brew install cmake
scripts/bundle-macos.sh
```

Move the app to `/Applications`. It is not notarized: the first time, macOS asks you to allow it in
System Settings, Privacy & Security. Use the bundle and not the bare program, because macOS gives the
microphone permission to an app.

## Run

```sh
cargo run --release -p opencomm -- --demo                  # the interface with invented messages
cargo run --release -p opencomm                            # the app
cargo run --release -p opencomm -- --input-file comms.wav  # a recording in place of an input
cargo run --release -p opencomm -- run --headless          # without a window
cargo run --release -p opencomm -- --probe                 # print the paths and the audio inputs
cargo run --release -p opencomm -- --help                  # all commands
```

`OPENCOMM_HOME=/some/folder` keeps the configuration, models and logs of a test apart from yours. Use
a short path, because the control socket is inside.

The first time, choose an input, choose and name the channels, and download a speech model in the
settings. The configuration is in `~/Library/Application Support/OpenComm/config.toml`. You can edit
it while the app runs.

## Speech models

The app downloads a model from [Hugging Face](https://huggingface.co/handy-computer) when you ask for
it, and checks its size and SHA-256. No audio and no text leaves your computer. Nothing is downloaded
by itself, and models are not part of this repository.

| Model | Download | License | |
|---|---|---|---|
| Cohere Transcribe 2.0 | 1.4 GB | Apache-2.0 | Default. The most accurate in noise |
| Parakeet Ultra | 740 MB | CC-BY-4.0 | The fastest. The only one that uses your list of names and words |
| Cohere Transcribe 2.0 Nano | 528 MB | Apache-2.0 | For computers with less than 12 GB of memory |

Measured with the whole app on Linux (4 processor cores, 2 threads, no GPU), on recordings made from
synthetic voices and a few human ones: 48 utterances in Spanish, English and both, up to three
people at the same time, on 2, 4 and 16 channels.

| Model | Wrong words | Median delay after the speech | Memory |
|---|---|---|---|
| Cohere Transcribe 2.0 | 3.4 % | 2.6 s | 1.4 GB |
| Parakeet Ultra | 4.4 % | 1.6 s | 1.2 GB |
| Cohere Transcribe 2.0 Nano | 4.9 % | 1.5 s | 0.6 GB |

The delay includes the 0.7 s of silence that ends a message. These recordings are clean: expect
several times more errors next to loud music. There are no measurements on a Mac yet.

## Development

```sh
cargo test --workspace                 # needs no sound card, display or model
scripts/check-mac.sh                   # type-checks the macOS code on Linux
scripts/e2e.py --corpus DIR --models DIR
```

`scripts/e2e.py` runs the real app on recorded sessions and measures the result. The recordings are
not in the repository. [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) explains how the code is
organized.

## License

GPL-3.0-or-later. See [LICENSE](LICENSE).

`.claude/skills/ui-ux-pro-max/` is a vendored third-party design skill for AI coding agents (MIT,
see the license in that folder). It is not part of the application.
