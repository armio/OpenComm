# Changelog

The format follows [Keep a Changelog](https://keepachangelog.com). There has been no release.

## Unreleased

The first version, 0.1.0:

- Listens to up to 64 channels of an audio input and transcribes them on the computer, in Spanish,
  English and sentences that mix both.
- Chat log with one sender per channel, alerts for messages and stronger ones for keywords, a compact
  overlay window, large touch targets.
- Shows lost audio, late or missed speech, and lasting problems.
- Marks doubtful text as unclear and old calls as late. Keywords raise their alert in unclear text too.
- Copies of the configuration before each change, and a button and a command that repair a broken file.
- Session logs as JSON lines, text, CSV and SRT.
- Control through a configuration file, a command line and an MCP server.
- macOS app bundle and disk image for Apple Silicon, signed ad hoc and not notarized.

Not yet proven on a real Mac: see "Status" in the [README](README.md#status) and the
[list of checks](docs/first-run-on-a-mac.md).
