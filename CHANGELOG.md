# Changelog

The format follows [Keep a Changelog](https://keepachangelog.com). There has been no release.

## Unreleased

The first version, 0.1.0:

- Listens to up to 64 channels of an audio input and transcribes them on the computer, in Spanish,
  English and sentences that mix both.
- Chat log with one sender per channel, alerts for messages and stronger ones for keywords, a compact
  overlay window, large touch targets.
- Shows lost audio, late or missed speech, and lasting problems.
- Marks doubtful text as unclear and old calls as late. Keywords raise their alert in unclear text too, and
  a cue is found also before a countdown ("cue twenty, three, two and one"), a count-in, a time or a noun, with a
  letter ("cue 42 A"), after "is" ("the next cue is 42"), and in lists and ranges ("cue 5, 6 and 7", "cues 42 to
  45"). The steps of a countdown behind a complete list, "cues five and six, three, two and one, go" or "cues ten and
  twenty, five, four, three, two, one, go", raise nothing, and neither does a number that only counts, "the cue is five
  or six seconds late". A cue with its time is found: "el próximo cue es el 42 a dos minutos". "Kiu", "kyu" and "Hugh",
  which the models write for a spoken "cue", count as the word.
- Says in the window and in the log when nothing is heard, also when no channel is on, and gives the true
  reason when an input does not open: two inputs with one name, another app that uses it, or neither.
- Remembers when two inputs had the same name, and then never takes one for the other, also after another one with
  that name is chosen and while the configuration file cannot be written. It saves this by itself as soon as it
  can, and takes the name of an input from the list of devices, not from the request of an agent. Known limit: it can
  forget this when an input is chosen that is not connected, and the app closes before it sees that input.
- The overlay window shows whether OpenComm listens. Only a problem that stops the text takes that place.
- Opens a session of 100,000 messages in about two seconds.
- Names the parts of the configuration that it does not use, and says when agents must be set up again
  because the port changed.
- Copies of the configuration before each change, and a button and a command that repair a broken file.
- Session logs as JSON lines, text, CSV and SRT. After a crash the text files are written again from
  the session, if the app starts within two hours of the last message.
- Control through a configuration file, a command line and an MCP server.
- macOS app bundle and disk image for Apple Silicon, signed ad hoc and not notarized.

Not yet proven on a real Mac: see "Status" in the [README](README.md#status) and the
[list of checks](docs/first-run-on-a-mac.md).
