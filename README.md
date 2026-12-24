# OpenComm

Live show talkback transcriber for macOS. OpenComm listens to production comms from an audio
interface or a Dante network (through Dante Virtual Soundcard), transcribes it on your machine in
Spanish and English, and shows it as a chat log you can glance at while mixing.

> Status: early development. The app is being built on the `claude/initial-app` branch.

## Goals

- Capture from any CoreAudio input device, including Dante Virtual Soundcard (up to 64 channels).
  Pick the channels that carry comms and name them; each channel becomes a sender in the log.
- Local transcription, no cloud. Spanish, English, and sentences that mix both.
- Built for noisy shows: music bleed, crowd noise, band-limited intercom audio.
- Alert on every new message, with stronger alerts for keywords you choose.
- Touch-friendly interface for touchscreens at front of house.
- Configurable by an AI agent: plain config file, command line, and a built-in MCP server.

## Building

Requires Rust 1.100 or newer, CMake and a C++ compiler. The app needs macOS 14.2 or newer. It also
builds and runs on Linux, which is used for development and tests.

```sh
cargo build --release
cargo run -p opencomm -- --probe   # print the audio inputs without a window
```

[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) explains how the code is organized.

## License

GPL-3.0-or-later. See [LICENSE](LICENSE).

`.claude/skills/ui-ux-pro-max/` is a vendored third-party design skill for AI coding agents (MIT,
see the license in that folder). It is not part of the application.
