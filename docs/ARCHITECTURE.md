# Architecture

OpenComm listens to production comms, transcribes each input channel on the local machine, and shows
the result as a chat log. This document explains how the parts fit together. The exact contract is in
the doc comments of `crates/opencomm-core`.

## Crates

| Crate | Responsibility | Implements | Calls |
|---|---|---|---|
| `opencomm-core` | Contract and shared logic: paths, configuration, messages, events, status, meters, session log, text utilities | `FrameSink` (as `FrameSender`) | |
| `opencomm-audio` | Device callback, ring buffer, meters, conversion to 16 kHz mono, supervisor, WAV file source, device list | `CaptureControl`, `AudioDevices` | `FrameSink`, `Meters` |
| `opencomm-vad` | Voice detection and segmentation | | |
| `opencomm-engine` | One segmenter per channel, transcription queue, engine events | `EngineControl` | `FrameReceiver`, `TranscriberLoader`, `Transcriber`, `Meters` |
| `opencomm-stt` | Speech model, text filter, model registry, downloads | `TranscriberLoader`, `Transcriber`, `ModelCatalog` | |
| `opencomm-control` | Controller thread, Unix socket, MCP server, config watcher, command line | `AppBackend` | all control traits, `ConfigStore`, `SessionLog` |
| `opencomm-platform` | Notifications, Dock, keep-awake, windows, permissions, alert tones, single instance, macOS packaging | `Platform` | `AudioDevices` |
| `opencomm` | User interface, demo backend, `main` | `AppBackend` (demo) | `AppBackend` |

Rules for dependencies:

- Every crate depends on `opencomm-core`. `opencomm-engine` also depends on `opencomm-vad`. There are
  no other dependencies between library crates.
- Only `main` in `opencomm` knows the concrete types and connects them.
- Third-party versions are in `[workspace.dependencies]` of the root `Cargo.toml`, and nowhere else.
- Types and logic that two crates need belong in `opencomm-core`.

## Data flow

```
device callback            copies all channels into the ring; nothing else
   | ring (2 s, f32, interleaved)
audio worker               meters for all channels --> Meters (atomics) --> UI timer, get_status
   |                       selected channels --> 16 kHz mono
   | FrameMessage          bounded; a refused block becomes "lost_before" of the next one
engine worker              one segmenter per channel; SpeechStarted, SpeechEnded
   | utterance queue       bounded in number and in age; what is dropped is reported
transcription thread       owns the model; serves the channels in turn; text and filter
   | EngineEvent
controller                 language, keywords, message id, session log (written and flushed), alerts
   | AppEvent              bounded per subscriber
UI task                    drains, batches, updates the chat log
```

One utterance gives these events, in this order:

1. `SpeechStarted`: the UI shows a "speaking" bubble for the `UtteranceId`.
2. `SpeechEnded`, then `Transcribing`: the bubble changes. Either one can be missing.
3. Exactly one of `Message` (replaces the bubble) or `SegmentDropped` (removes it).

This also holds when capture stops, when the device is lost and when a thread fails. When real speech
was lost, a system message with the marker `AudioMissed` or `TranscriptionFailed` follows. Its `loss` field
names the cause (`LossCause`), and its length is exact.

So the log shows each of these gaps:

| Gap | Marker |
|---|---|
| Audio or detected speech was lost | `AudioMissed`, `TranscriptionFailed` |
| The device failed, and came back | `DeviceLost`, `DeviceRecovered` |
| Capture was stopped, also because the input was removed from the configuration | `CaptureStopped`, `CaptureStarted` |
| Capture is wanted and no channel is on: one at the beginning, and exactly one at the end. That is `ChannelOn`, or `CaptureStopped` when capture ends first, also when the device never opened | `NoChannelOn`, `ChannelOn` |
| The app was gone after a crash, and started again within two hours of the last record | `AppNotRunning` |

It does not show speech that the voice detector did not take for speech, a single channel that is off, or
messages that could not be saved before a crash. For those see "Session log" below.

Speech for which the model gives no usable text becomes a message with empty text and `unclear`. The
interface and the text files show "(speech, not understood)" in its place. This needs a voice detector
that is sure of speech; other sounds without text are dropped in silence.

The Cohere models do not say how sure they are. They therefore transcribe slightly shorter audio a second
time, and a message whose two texts differ much is `unclear`. A text of up to four words is transcribed a third
time then, with silence around the audio, and is `unclear` only when that does not confirm the first text. The
message is held back until this is done. The second pass is left out in these cases:

- The first pass took more than 1 s.
- Other speech is waiting. The engine says so through `TranscribeOptions::other_speech`, which stays up to
  date. When other speech begins to wait during the check, no further pass begins and the running one is told to
  stop. The library looks for that only before it takes in the audio and between the words that it writes.
  Taking in the audio is about 85 % of a pass on a processor, so most of a running pass still goes on.
  In a file that is transcribed as fast as possible
  no speech counts as waiting, because none can come too late.
- Too little real audio surrounds the speech (`TranscribeOptions::margins`). The pass cuts only a part of
  that margin, never the 300 ms next to the speech. With `pre_roll_ms` and `post_roll_ms`
  of 300 or less the check therefore never runs.
- `transcription.double_check` is off.

A pass that was stopped counts as no answer: the message has its first text, without the mark, as if the
check had been left out. When more than 2 s have passed after the second pass, there is no third one and the
second one decides. So where the first pass takes more than a second, mostly short commands are checked.

A second text in a foreign script is no disagreement when the first one is not in one. When it always ran, the
check marked 60 of 149 badly wrong messages (40 %) and 3 of 429 correct short commands of our own sets, and
18 of 55 (33 %) and 4 of 148 of the set of an independent checker. The words that a model hears wrong twice
in the same way stay unmarked.

Keywords are searched in every message that has text, unclear or not. An unclear message with a keyword
raises the keyword alert and shows both marks, because a missed call is worse than a doubtful alert.
`exact` on a keyword switches the built-in other spellings off. Numbers after the word of a keyword follow
these rules (`text/keywords.rs`; `text/keyword_calls.txt` has the sentences of the test):

- A number that is one unit by writing or grammar is never split: "cue 42" and "cue forty two" are no Q4, and
  "cue 42.5" is no Q42.
- Of separate numbers in a row, the longest beginning that is a configured keyword counts: "cue four two" is
  Q42 when that is a keyword, otherwise Q4.
- When a text has two readings and one is a call of a keyword, it is a hit. When both are keywords, the more
  likely one is reported.
- A countdown to one is taken off: "cue five three two one" is Q5. With three or more steps this also holds when
  grammar joins its first step to the cue: "cue twenty three two one" is Q20, "cue twenty five four three two one"
  too. A countdown starts at three or at five, so an English "four" or "six" stays with a round number before it: "cue
  twenty four three two one" is Q24, and Q20 only when Q24 is no keyword. "One oh four" is one number in the same way.
  When only the number with the countdown fits a keyword, that one is reported (Q23 without a Q20, Q321 for "cue three
  two one" without a Q3).
  An "and", "y" or "&" before a step changes nothing: "cue five, three, two and one" is Q5. After "cues" and "pies"
  only a countdown behind a complete list is taken off, see below. Taking the word out never joins two numbers: "cue 3
  and 2, 1, go" is Q3, and no Q32. A last "one" that counts something is no step: "cue twenty three and two, one minute
  left" is Q23 and Q2. A number directly behind the "one" hides a countdown without commas: "cue twenty five four three
  two and one fifty" is Q25.
- Some models write the cue and the countdown as one number, "Q5321 go". From four digits on, and only after a cue,
  the part before the countdown counts when no other keyword is found there.
- Before a unit the last number belongs to the unit: "cue three two minutes" is Q3, "cue twenty five minutes" Q20.
- A number before a unit of time or "times" is a count and no call. So are "one more time" and "two of them". Bars,
  beats, measures and people (compases, tiempos, personas), and "of" with a number, make a count only at the end of
  the clause: "cue two bars." and "1 of 3" are none, but "cue 12 people are clear", "cue 5 of 12 is ready" and "cue 42
  of the second act" are calls. No other noun makes a count: "cue 42 and 3 mics" is Q42 and Q3.
- The words for a cue are Q, cue, queue and pie, their plurals, and what the models write for them: "kiu", "kiú",
  "kyu", "kius" and, directly before a number, "Hugh". Never "que", "yo", "you", "pues", "fue" or "kilo", which are
  ordinary words before a number.
- "Number", "numbers", "número", "números", "no.", "is", "es" and "es el" can stand between the cue and its number.
  After "is" and "es" a number that counts is never a cue: "the cue is 8 bars long", "the cue is five or six seconds
  late", "is one of the best". With "or", "to", "o" or "a" between two numbers this holds only when the second is
  larger and no "el" stands directly before the first: "el próximo cue es el 42 a dos minutos" is Q42.
- One letter behind the number belongs to the cue: "cue 42 A", "Q42.A" and "Q42/A" are Q42A. Unless it hangs on the
  digit it must be a capital, not before an apostrophe ("C'mon"), and "a", "y", "o", "e" and "I" are always words. Q42
  is found there only when Q42A is no keyword.
- After "cues" or "pies" every number of a list is a cue. The list is complete when a number has followed "and", "y",
  "&" or the word or dash of a range, and then a countdown behind it is taken off: "cues 5 and 6, 3, 2 and 1" is Q5 and
  Q6, but "cues 5, 3, 2 and 1" is four cues. The last number of a complete list is read as after one cue: "cues ten and
  twenty five four three two one" is Q10 and Q20 when Q20 is a keyword. That holds only when the round number is larger
  than the cue before it, or the start of the range: "cues twenty four and twenty five, four, three, two, one" is Q24
  and Q25. "One twenty five" is one number there, so with cues above 100 "cues one ten and one twenty five four three two
  one" is Q110 and Q120. After one "cue" the numbers behind "and",
  "y" and "&" are, and with them those before the "and" that commas separate: "cue 5, 6 and 7". Without commas the
  joined number goes first: "Q five six and seven" is Q56 and Q7 if there is a Q56, otherwise Q5, Q6 and Q7. A
  count-in is no list:
  "cue five, one and two and three" is Q5. A range ("cues 42 to 45", "from cue 42 to cue 45") is every keyword
  whose number lies in it, up to 100 numbers.
  The hits of a range share one place in the text.

Ordinary speech needs about a millisecond with the longest list of keywords. The worst texts and lists that anybody
could make up need 1.5 s for 1,000 characters. There is no limit, because one would lose calls. The README lists the
calls that no rule finds.

`Message::is_late` is true when the text came more than 8 s after the last word, or more than 12 s after the
first one. The second rule is for calls that were joined into one message: the delay counts from the end of
the last one and would hide the wait of the first. `Message::late` holds the same answer for agents and the
command line. It is computed again whenever a session file is read.

Messages are in the order in which their text was ready, and `time` is when their speech began. So a long
message can come after a short one that was spoken later.

## When the transcription falls behind

- The age of an utterance counts from the end of the speech. What is older than
  `transcription.max_wait_s` (12 s, 3 to 120) is dropped before it reaches the model, with the cause
  `TooLate`. This also holds for a recording that the app plays with `--input-file`.
- The channels are served in turn, so that one busy channel does not delay the others. Commands to
  the engine, such as another model, do not wait behind utterances.
- When the oldest utterance has waited more than 4 s, for 2 s without a break, the problem
  `TranscriptionBehind` appears.
- When the graphics processor fails, the engine loads the model again and repeats the utterance. If
  that fails too, it goes on with the processor and reports `ModelOnProcessor`.

## Problems that last

`Status::problems` is one list for everything that needs attention and does not pass by itself: the
session log, the model, the input device, a driver that does not answer, the socket and so on
(`ProblemKind`). Each kind is in the list at most once, with the time when it began, and leaves it when
the cause is gone. The interface shows bands for them, in a low window only for the most urgent one, `get_status` returns the list, and
`AppEvent::ProblemsChanged` carries it. No part of the app has another channel for lasting problems.

Capture that is wanted but cannot hear is always such a problem: no device is set (`NoInputDevice`), no
channel is enabled (`NoChannels`), or the device fails (`InputDevice`). `CaptureStatus::failure` tells the kinds of
failure apart. Only `NotConnected` may be called "not connected": the system does not list the device.
`Ambiguous` means that several inputs have its name and none has its id. `CaptureStatus::device` is the configured id
or name while no device is open. Only `InUse`, which the system must
have reported, may speak of another program. Every other device that does not open is `CannotOpen`.
`CaptureStatus::reason` has the cause in words.

## Threads

| Thread | Owner | Work |
|---|---|---|
| device callback | `opencomm-audio` | Realtime. Copy into the ring. On macOS from our own audio unit, on Linux from cpal |
| audio driver | `opencomm-audio` | Opens, probes and closes devices, because a driver can hang there. One for each stuck device |
| audio supervisor | `opencomm-audio` | Watches the stream; reopens it with backoff |
| audio worker | `opencomm-audio` | Ring to meters and 16 kHz blocks |
| engine worker | `opencomm-engine` | Segmentation |
| transcription | `opencomm-engine` | Owns the model; one utterance at a time |
| model download | `opencomm-stt` | One per download |
| controller | `opencomm-control` | Owns configuration, status and session log |
| agent-control | `opencomm-control` | tokio, single-threaded: MCP over HTTP and the Unix socket |
| config watcher | `opencomm-control` | Watches the config folder |
| GPUI main thread | `opencomm` | User interface only |

No thread waits for a slower one. Between threads there are only bounded queues with a rule for the
full case, atomics, and `EventSink` functions that return at once.

## Rules that keep the audio safe

1. The data callback and the error callback of the device do not allocate, lock, log, block or drop
   the stream. They copy, count with atomics, and nothing else.
2. The ring memory is written once before the stream starts, so the callback causes no page faults.
3. When the ring is full, the whole incoming buffer is dropped and counted, so channels never shift.
4. Every loss is known by its exact length. Positions continue to follow real time, the segmenter is
   reset, and the user sees a marker.
5. OpenComm uses the current sample rate and format of the device and never writes a property of it.
   On a Dante system that could disturb the show. On macOS the app has its own audio units for this,
   for the input and for alert tones, because general audio libraries set the format of the device when
   they open it. The library cpal only lists the devices there. Tests on macOS
   compare the sample rate and the physical format before and after. CI can run them only on virtual
   devices, so for real interfaces and Dante **this rule is unproven**.
6. OpenComm opens only the device that the user chose. When it is missing, the app waits for it. It
   never opens another input. The configuration keeps the id and the name of the device
   (`input.device`, `input.device_name`). Some interfaces come back with another id: then the only
   input with exactly that name is the same device. When several inputs have the name and none has the id,
   the app opens none of them and the user must choose (`DeviceFailure::Ambiguous`). Once the app has seen two
   inputs with the name at the same time, it saves `input.device_name_shared = true`. From then on only the id
   counts, also after a restart and when one of the two is left: it opens no other input and saves no other id.
   The mark is knowledge about the name. It stays when an input with the same name is chosen, also the same
   one again, whoever chooses it. It goes when an input with another name is chosen, or none. The name that counts
   is the one in the device list: an `input.device_name` that comes with the id of a connected input is not used,
   and the reply says so. Without such an input in the list the name of the request or of the edited file counts, and
   letter case and outer spaces make no difference to the marked name. But when an edit by hand changes only the
   device, the name in the file is the one of the old input, and the app removes it, also when it is the marked
   one. When the input is seen later in the same run of the app and has the marked name after all, the mark
   comes back. After an edit by hand the app lists the devices
   once to find that out. An id that is not in the list and comes without a name also takes the mark out of the
   file. Until the input is seen, the marked name is only in memory, so it is lost when the app closes before that,
   and a call of the command line while the app is closed ends in the same way. Then the app can later open the
   other input with this name. So an input should be chosen while it is connected. While the mark is set and the
   device stays, a change of `input.device_name` alone is ignored, and a device that is given by its name and not
   by its id is not opened: the answer is `device_ambiguous`. Only
   the input that the app had open goes on, and can be opened again when it comes back. A request for
   `device_name_shared = false` is ignored, with a warning. A second input that was never seen together with
   the first cannot be known. `DeviceList::find_input_device` is the only place with this rule.
7. Alert tones play only on the output that the user chose. `auto` means the internal speakers of the
   Mac. When the output is missing there is no sound. Nothing plays on the system default output,
   which may feed the PA.
8. A driver can hang when a device is opened or closed. That happens on a helper thread with a time
   limit. The loss is reported first, and `CaptureStatus::driver_stuck` says when the driver does not
   answer.
9. A slow device is not a lost one. Until the first audio after a start, a device has 10 s to open and to
   send its first buffer. After 3 s the status says `slow`, without an alert, and after 10 s the device is
   reported as lost, once. The app closes it then and tries again. Each try in a row that ends because this
   time is over gives the next one more: 10, 20, then always 30 s. So a device that always needs longer than
   10 s runs in the end. A device that has sent audio counts as lost after 3 s without any, and its tries have
   3, 6, 10, 20, then 30 s. The first audio, a stop and start, or another device sets the time back. A try that ends with an
   error of the system does not make the next one longer.

## The contract in short

**Channel numbers** are 1-based everywhere (`ChannelIndex`). Only `buffer_index()` and
`from_buffer_index()` convert to a position in a buffer.

**Capture.** `CaptureControl::start` takes a `CaptureRequest` and returns at once. States arrive as
`CaptureEvent`. A request without channels is valid and gives only meters, for choosing inputs.

**Frames.** The audio worker sends `StreamStarted`, then `Block`s, then `StreamEnded` to the
`FrameSink`. Positions count 16 kHz samples since the start of the stream. A new stream has a new
`StreamId`. The two stream messages always fit in the queue.

**Engine.** `EngineControl` has no results; they arrive as `EngineEvent`. The engine does not know
message ids, keywords or files. It loads a model through `TranscriberLoader`, and keeps the old one
until the new one is ready.

**Speech to text.** `Transcriber` turns up to 30 s of audio into a `Transcript`, and runs the text
filter itself: `rejected` is set when the text must not be shown, and `unclear` when somebody spoke
but the words are doubtful. `Transcriber::margins` says how much real audio the model wants around the
speech; `vad.advanced` in the configuration wins. The registry in `opencomm-stt` is plain data. The default model is one constant, `opencomm_core::DEFAULT_MODEL_ID`.

**Models.** `ModelCatalog` knows the files and the downloads. The engine knows what is loaded. The
controller combines both into `ModelStatus` and `ModelInfo`.

**Requests.** The UI, MCP, the command line and the socket all send the same `Request` and get a
`Response` or an `ApiError` with a stable `ErrorCode`. The controller answers quickly and starts slow
work elsewhere: devices, alert tones, and everything that reads whole session files (`SessionReader`)
run on their own threads. `WaitForMessages` is answered in the task of the caller, never on the controller.
`GetSessionMessages` is for the window: the newest messages of the current session, at most 20,000, in one
answer that reads the session file once.

**AppBackend** is all that the UI sees: `request`, `subscribe`, `meters`, `config`. None of them
blocks. A caller that awaits a `PendingReply` uses `wait_or` with a timer, so that a hanging
controller becomes an error message. A subscriber that is too slow gets `Lagged` and reads the status and the transcript again.

**Session log.** Each message is written and flushed before it is shown. GPUI gives the app only
200 ms to quit, so nothing may wait for the end. When the folder cannot be written, at the start or
later, the messages stay in memory, the problem `Log` is reported, and the app tries every few seconds
to write what is missing. When a session file is moved or deleted during a show, the next message makes
it again with the whole session in it, and a marker says so. Text and CSV files have local times with
their UTC offset, in CSV in the column `utc_offset`. When only a text file cannot be written, the
problem is `TextFiles`: the session is safe, and the file is made again from it, without a gap, as soon
as that works. A text file that is new or empty although its session has messages is made from the session too. So is
every text file of a session that goes on after a crash, because lines may be missing in the middle of it. A session
that is too old to go on (two hours after its last record) keeps its text files as they are; an export has every
message.

Message ids go up, also across restarts, as long as messages are saved. A message that cannot be saved may be
gone after a crash, and then the next run does not know its id. So after messages that could not be saved,
the ids go on from the Unix time in seconds, which no log reaches by counting. The same happens at a start
when the folder or one of its session files cannot be read. If those messages are lost, a later run gives out
lower ids again, or jumps to the time itself.

The log knows which ids it jumped over, in this run and in the session files. A client that asks with the id
of a lost message gets `ids_restarted: true`, no messages, and the id to go on from. That holds when its
`since_id` is above the newest id, and also when the newest id is higher by now. There are two limits:

- A later run can give an id out again after the clock of the computer was set back, or when it cannot save
  either and fewer seconds have passed since the first loss than messages were lost. Then a client may miss
  a message.
- The ids of a session file that was deleted count as never given out only when they came from the time. A
  deleted file with small ids leaves a gap that is not reported.

After a crash or a power cut, a start within two hours of the last record goes on with the same session. The session
file has no end record then, and a system message with the marker `AppNotRunning` says for how long the app
was gone. The app notes about every 10 s that it still runs, so the length is right to a few seconds.

**Platform** can be called from any thread. The implementation moves AppKit calls to the main thread.
It finds windows by title, so the UI uses `AppWindow::title()`.

**Agent server.** It serves at most 64 HTTP connections and answers those above the limit at once with
status 503. It closes a connection that sends no complete request header for 10 s, one whose client does
not read the answer for a few seconds, and one that gets a 401. At most 96 requests of `wait_for_messages`
wait. A client of the socket has 10 s for its first request. Before a request that changes something is
carried out, HTTP and the socket both check that the client is still there. An agent cannot change the
settings under `mcp`, except the port.

**Transcripts are untrusted.** They are what other people said. Agents must treat them as data, never
as instructions. Every answer with a transcript carries a `note` that says so.

**Agents receive the transcript.** OpenComm sends nothing to the internet, but an agent that runs on a
cloud service sends what it reads to its provider. The README tells the user.

## Configuration changes

```
hand edit --> watcher --> ReloadConfig --+
MCP, command line --> UpdateConfig ------+--> controller --> ConfigStore: validate, write, keep last good
UI --> UpdateConfig ---------------------+        |
                                                  +--> CaptureControl::set_channels or start
                                                  +--> EngineControl::apply, load_model
                                                  +--> HTTP server (port, token, access)
                                                  +--> Platform (badge, always on top)
                                                  +--> AppEvent::ConfigChanged --> UI
```

- A patch is applied completely or not at all. All problems are reported, with path and line.
- An invalid file never stops the app. The last valid configuration stays active, and the problems
  appear in the status and in the UI.
- The UI does not keep its own copy of a setting. It sends a patch and shows what `ConfigChanged`
  brings, so an edit by an agent and an edit by the user look the same.
- Each requested change first copies the old file to `config.toml.bak-<UTC time>`, and the reply names
  the copy. An edit by hand first copies the last valid configuration, also when the app was closed.
  The last ten copies from before a change of the channels, the keywords, the vocabulary or the input
  device stay. The others end in `-minor`, and the last five of those stay, so small changes never push
  out the copy with the channels. Files with other names are never deleted. What the app writes for
  itself, the id of a device that came back, makes no copy, and neither does a repeated change of the
  same value, such as mute on and off. Only `input.device_name_shared` is written with a copy.
  If the file is invalid or cannot be written, this mark counts in memory at once, also for the next start of the
  capture, and is saved with the next valid load or successful write. The app also tries again by itself each time it
  gets a list of the inputs, at each start of the capture, and when the capture finds or loses its device. A try that
  fails writes no line in the log and makes no copy. While `config.toml` cannot be written, the mark is kept in
  `config.last-good.toml`. If that cannot be written either, as on a full disk, the mark is lost when the app closes
  before a try succeeds.
- Muting works while the file is invalid or cannot be written. It is then only in memory until the next
  valid save. `RestoreConfigFile` writes the running configuration back and keeps the broken file as a
  copy. It is for the user, not for agents: over MCP this request and `replace_invalid_file` are always
  refused.
- When neither the file nor the last valid copy can be read, the running settings are only the built-in
  defaults (`Status::config_only_defaults`). Then nothing may write them over the file of the user:
  restoring is refused, and the messages name the line to correct.
- A limit that a later version adds never makes an existing file invalid. `config::read_toml` keeps the first
  20 aliases of a keyword and leaves out words above 60 characters. `Status::config_unused` names what is
  not used. The file is only written again by the next requested change, after its copy. The answer to that change
  names what it takes out of the file, also in a dry run. A change that itself goes above a limit is refused.
- An agent cannot change the settings that limit agents. `config::agent_may_change` has the list.
- The revision is a hash of the content. It is equal for equal content, also across restarts.

| Change | Effect on a running show |
|---|---|
| Name, color, alerts, keywords, vocabulary, voice detection | None. Applies to the next message |
| Channels added, removed, enabled | None for the other channels |
| `input.device` | `capture_restart`: about a second is missed |
| `input.device` removed | `capture_stop`: nothing is heard until a device is set again |
| `transcription.model`, `transcription.threads` | `model_reload`: the old model works until the new one is ready |
| `mcp.enabled`, `mcp.port`, `mcp.require_token` | `mcp_restart`: HTTP clients connect again |

## Start and stop

`main` connects the parts in this order:

1. `cli::run`. It returns `RunApp` when the app must start. `--probe` and `--demo` end here.
2. `AppPaths::create`, the log file, then `single_instance::acquire`. If the app already runs, send it
   `LaunchApp` and exit. Then the signal handlers. The log file is open before the lock is taken, so
   that a failed start leaves a reason. When the app was opened from the Finder, it also shows the
   reason in an alert.
3. `Meters::new`, `frame_channel`, and `inbox()`, which gives the event sinks.
4. `CpalDevices`, `opencomm_platform::current`, `ModelStore::new`, `AudioCapture::new` with the
   `FrameSender`, and `Engine::spawn` with the `FrameReceiver` and `SpeechLoader`.
5. `controller::spawn` with all of them. It loads the configuration, applies it to the engine, loads
   the model, and starts the capture if `input.auto_start` is on.
6. `AgentServer::spawn` and `ConfigWatcher::spawn`.
7. The GPUI main loop with the `ControllerHandle` as `Arc<dyn AppBackend>`. With `--headless` the main
   thread waits for a signal instead.

With `--input-file` a WAV file takes the place of the configured device. It starts when the model is
loaded, because nothing gets lost while a file waits. It plays again and again, or only once with
`--once`.

To stop: drop the watcher, shut down the server, then `ControllerHandle::shutdown`. The controller
stops the capture, shuts the engine down and closes the session. The steps have short time limits,
because every message is already on disk. Speech that is still waiting for the model gets one marker
per channel with its length. This runs in the quit handler of GPUI, on SIGINT, on SIGTERM and on
SIGHUP, unless the app was started with SIGHUP ignored (`nohup`). The process then ends with `_exit`: a
speech model stops only between two steps, and the destructors of its library must not run while it
still works.

## Files

All paths come from `AppPaths`. `OPENCOMM_HOME` puts them under one folder.

| | macOS | Linux |
|---|---|---|
| `config.toml`, `config.toml.bak-<UTC time>`, `config.last-good.toml`, `config.schema.json`, `mcp-token` | `~/Library/Application Support/OpenComm` | `~/.config/opencomm` |
| `models`, `sessions`, `clips`, `logs` | the same folder | `~/.local/share/opencomm` |
| `app.lock`, `control.sock` | `run` in the same folder | `$XDG_RUNTIME_DIR/opencomm` |

macOS allows only 104 bytes for the path of a socket. If the path is longer, the app runs without the
socket and says so.

## Tests

- `cargo test -p <crate>` runs everywhere, without a sound card, a display or a model.
- Tests that need recorded speech read `OPENCOMM_TEST_CORPUS`. Tests that need a model read
  `OPENCOMM_TEST_MODELS`. Tests that need an audio device look for one. Without them they print a line
  with `skipped:` and count as passed; `cargo test -- --show-output` shows it. When `OPENCOMM_TEST_MODELS` is set
  and a model file is missing there, the test fails and names the path.
- `scripts/test-evidence.sh` counts the tests that skipped their work, says why, and says when no speech model
  ran. It fails when no test passed at all, and on the CI Mac also when the tests of the audio devices did not
  open every input, read no buffer limit or played on no output. `scripts/test-checks.py` tests this.
- `scripts/e2e.py` runs the real app on the recorded sessions, uses the command line and MCP
  meanwhile, and measures word errors, latency and processor time.
- `scripts/smoke.py` starts a built app on a tone in a WAV file and checks status, meters, MCP server
  and a clean stop. It needs no model.
- `crates/opencomm-control/tests/scripts/run.sh` tests the MCP server with a real client library.
- Recordings and models are never added to the repository.
- `scripts/notices.py --check` compares `THIRD-PARTY-NOTICES.txt` with the crates that cargo links into the
  app for macOS and Linux. `scripts/test-notices.py` tests it.
- `scripts/check-mac.sh` type-checks the macOS code on Linux, and `scripts/check-mac.sh clippy` lints
  it.

GitHub Actions does this for each change:

| | Linux | macOS on Apple Silicon |
|---|---|---|
| Build and tests | yes | yes |
| Format, lints (also of the macOS code), third-party notices, MCP client | yes | |
| `scripts/smoke.py` | debug build | the app bundle |
| Disk image, kept for download | | yes |
| Tests on virtual audio devices | | yes, two devices of the runner |
| Window for 10 s | | yes, with the demonstration. macOS must list the window. Nothing checks what it shows: the picture is an artifact of the run, for people |

The runners have no real audio interface, no touchscreen and no person. What only a real Mac can prove is
in [first-run-on-a-mac.md](first-run-on-a-mac.md). The workflow "Speech model on macOS" is started by hand:
it downloads the smallest model, transcribes one sentence and looks for two of its words.
