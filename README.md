# OpenComm

Live show talkback transcriber for macOS. OpenComm listens to production comms from an audio
interface or a Dante network (through Dante Virtual Soundcard), transcribes it on your machine in
Spanish and English, and shows it as a chat log you can glance at while mixing.

- Works with any CoreAudio input device, up to 64 channels. Pick the channels that carry comms and
  name them; each channel becomes a sender in the log.
- Transcription on your computer, without a cloud service. Spanish, English, and sentences that mix
  both. If you connect an AI agent, read [Privacy](#privacy) first.
- Alerts for every new message, and stronger ones for the keywords you choose.
- Large touch targets for touchscreens at front of house, and a compact overlay window.
- AI agents can configure and operate it: a plain config file, a command line, and a built-in MCP
  server. See the [guide for agents](docs/agent-guide.md).

## Status

Early development. **Nobody has run it on a real Mac with an audio interface, Dante or a touchscreen
yet. Do not depend on it in a show.**

| Where | What is checked |
|---|---|
| Linux | The whole path from a recording to the log with the real speech models, the interface, and all automatic tests |
| Mac in continuous integration (Apple Silicon, virtual audio devices, no person) | Each change is built and tested. The app bundle starts without a window, plays a WAV file, answers on the command line and stops. Its window opens for 10 seconds with the demonstration. The [CI runs](https://github.com/armio/opencomm/actions/workflows/ci.yml) show whether that passes at the moment |
| A real Mac | Nothing yet: no audio interface, Dante Virtual Soundcard, touchscreen, notifications, or speed of the models |
| Intel Mac | Nothing. `scripts/bundle-macos.sh --universal` exists, but no Intel build has been tried |

Audio safety: OpenComm opens only the input that you choose and never another one. It must not change
the sample rate or the format of a device, and it never plays an alert on the system default output,
which may feed the PA. That it leaves the settings of the device alone is a design rule. The tests for
it run on the virtual audio devices of the CI Mac only, so for a real interface or Dante it is
**unproven**. Try the app on a system that is not in a show first.

## Privacy

OpenComm itself sends no audio and no text anywhere. The only thing it fetches from the internet is a
speech model, when you ask for it.

An AI agent that you connect is different. **It reads the transcript, and an agent that runs on a
cloud service sends what it reads to its provider.** The words of the crew then leave your computer.
Check the confidentiality rules of the production and tell the crew before you connect one. To keep
agents out, set `mcp.enabled = false` and do not register the bridge (`opencomm mcp`) with any agent.
`mcp.access = "read_only"` stops changes, but not reading.

The session logs, and the audio clips if you turn them on, stay on your disk as plain files until you
delete them.

## Download

There is no release yet. Every successful CI run keeps a disk image for 30 days:

1. Sign in to GitHub and open the
   [CI runs](https://github.com/armio/opencomm/actions/workflows/ci.yml). Choose the newest one with a
   green check mark.
2. Under "Artifacts", download `OpenComm-macOS-Apple-Silicon-...` and open the zip file. The disk
   image is inside. It needs Apple Silicon and macOS 14.2 or newer.
3. Drag OpenComm to Applications.

The app has only an ad-hoc signature and is not notarized by Apple. Expect these questions:

- The first start is blocked, because macOS cannot check the developer. Open System Settings, Privacy &
  Security, scroll down and choose "Open Anyway".
- OpenComm asks for the microphone when you start listening. macOS uses this permission for every
  audio input, Dante too.
- It asks for notifications the first time that you start listening.
- After an update macOS can ask for the microphone again, because each build has another signature.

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

Move the app to `/Applications`. Use the bundle and not the bare program, because macOS gives the
microphone permission to an app. By default the script signs ad hoc, and macOS asks for the microphone
again after every build. `SIGN_IDENTITY="name of a certificate in your keychain"` avoids that.
`--dmg` also writes a disk image. [CONTRIBUTING.md](CONTRIBUTING.md#releases) lists what a public
release still needs.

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
it while the app runs. A change by an agent, the command line or the settings first copies the old
file; the last ten copies are beside it, as `config.toml.bak-` and the time.

### Dante

OpenComm hears a Dante network through
[Dante Virtual Soundcard](https://www.audinate.com), a
product of Audinate with its own licence. Nobody has tried this combination yet.

1. Start Dante Virtual Soundcard on the Mac. Only then does it appear as an input.
2. In Dante Controller, route the comms and talkback channels to the receive channels of the Mac.
   Their sample rate must match the rate set in Dante Virtual Soundcard.
3. In OpenComm, choose "Dante Virtual Soundcard" as the input and allow the microphone when macOS
   asks. Without the permission macOS delivers silence.
4. Choose the channels. The numbers are those of the receive channels in Dante Controller.
5. Ask somebody to talk and look at the meters. If a meter does not move, check the route in Dante
   Controller, then the permission in System Settings, Privacy & Security, Microphone.

### When it falls behind

If more people talk than the computer can transcribe in time, OpenComm says so, drops speech that has
waited longer than `transcription.max_wait_s` (12 s), and puts a line in the log for what is missing.
A faster model helps.

## Speech models

The app downloads a model from [Hugging Face](https://huggingface.co/handy-computer) when you ask for
it, and checks its size and SHA-256. Nothing is downloaded by itself. Models are not part of this
repository or of the app, and each has its own licence. The first and the third are by Cohere, converted
to GGUF by handy-computer. [Parakeet Ultra](https://huggingface.co/moondream/parakeet-ultra) is by
Moondream, based on Parakeet TDT 0.6B v3 by NVIDIA, converted by handy-computer, and licensed under
[CC BY 4.0](https://creativecommons.org/licenses/by/4.0/).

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
| Cohere Transcribe 2.0 | 3.4 % | 2.8 s | 1.4 GB |
| Parakeet Ultra | 4.4 % | 1.6 s | 1.2 GB |
| Cohere Transcribe 2.0 Nano | 4.9 % | 2.1 s | 0.6 GB |

The delay includes the 0.7 s of silence that ends a message. There are no measurements on a Mac yet.

These recordings are clean, and a show is not. On a separate set of 546 clips with loud music, crowd,
other voices and an intercom sound, the models got this many words wrong, as the average of eight
kinds of noise. For the first model the 2.4 GB file was used; the 1.4 GB file that the app downloads
was half a point worse in a smaller test.

| Model | All | Sentences that mix both languages | Short commands exactly right |
|---|---|---|---|
| Cohere Transcribe 2.0 | 13 % | 33 % | 64 % |
| Parakeet Ultra | 20 % | 35 % | 54 % |
| Cohere Transcribe 2.0 Nano | 19 % | 39 % | 57 % |

Next to a crowd as loud as the voice, about half of the words are wrong, and the text can still look
like a good sentence. OpenComm marks doubtful text as unclear. In tests with noisy clips that found
about half of the badly wrong messages, and fewer on a slow computer, because it needs a second
transcription. Short words are the hardest: "Go" can become "Yeah" without a mark. Confirm anything
that matters on comms.

## Development

[CONTRIBUTING.md](CONTRIBUTING.md) has the commands for the checks, the tests with recorded speech and
the releases. [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) explains how the code is organized. Report
security problems as [SECURITY.md](SECURITY.md) says. Changes are in [CHANGELOG.md](CHANGELOG.md).

## License

GPL-3.0-or-later. See [LICENSE](LICENSE). The app contains third-party code, a voice detection model
and icons under other licences: [THIRD-PARTY-NOTICES.txt](THIRD-PARTY-NOTICES.txt), also inside the app
in `Contents/Resources`.

`.claude/skills/ui-ux-pro-max/` is a vendored third-party design skill for AI coding agents (MIT,
see the license in that folder). It is not part of the application.
