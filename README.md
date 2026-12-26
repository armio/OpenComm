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
yet. Do not depend on it in a show.** If you are the first one, [this checklist](docs/first-run-on-a-mac.md)
says what to try, what to expect and what to report.

| Where | What is checked |
|---|---|
| Linux | The whole path from a recording to the log with the real speech models, the interface, and all automatic tests |
| Mac in continuous integration (Apple Silicon, virtual audio devices, no person) | Each pull request and each change of main is built and tested. The app bundle starts without a window, plays a WAV file, answers on the command line and stops. Its window opens for 10 seconds with the demonstration. The [CI runs](https://github.com/armio/OpenComm/actions/workflows/ci.yml) show whether that passes at the moment |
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

There is no release yet. Every successful CI run of a pull request or of main keeps a disk image for 30
days. A branch without a pull request has no run.

1. Sign in to GitHub and open the
   [CI runs](https://github.com/armio/OpenComm/actions/workflows/ci.yml). Choose the newest one with a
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
settings.

### The configuration file

The configuration is in `~/Library/Application Support/OpenComm/config.toml`. You can edit it while the
app runs, and the app reads it again when you save.

- **Copies.** Before a change by you, an agent, the command line or the settings, the old file is copied
  to `config.toml.bak-` and the time, in the same folder. The last ten copies from before a change of
  channels, keywords, vocabulary or the input device stay, and the last five others, which end in `-minor`.
  To go back, copy one over `config.toml`.
- **A file with an error** does not stop the app. The last valid settings stay active, and the window shows
  the line. You can still mute the alerts; that is saved with the next valid file. The notice has a button
  that writes the running settings back and keeps the broken file as a copy. `opencomm config restore`
  does the same. An agent cannot do it.
- **A file with an error and no valid copy** leaves only the built-in settings, without your channels. Then
  nothing can be restored, and OpenComm does not write over your file. Correct the line that it names, or
  delete the file.
- **A file from an older version** can have more than a newer limit allows: 20 other spellings for a keyword,
  60 characters for a word. It stays valid. OpenComm uses what is within the limit and names the rest. The
  next change removes the rest from the file and says so, and the copy from before keeps it.
- **A file that lost its end** can still be valid, and then it counts: channels that are not in it are gone.
  If none is left while OpenComm should listen, it says so. The copy from before has them.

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

### Keywords with numbers

A keyword such as `Q42` also finds "cue 42", "cue forty two", "cue four two", "cue number 42", "the next cue is
42", "el cue es el 42" and "pie cuarenta y dos". When a text can be read in two ways and one of them is a call of
your keyword, OpenComm raises the alert, because a missed call is worse than a false one.

These words count as the cue word: Q, cue, queue and pie, with their plurals, and also "kiu", "kiú", "kyu", "kius" and
"Hugh", because the speech models write these for a spoken "cue". "Hugh" counts only directly before a number, so a
person called Hugh in "Hugh 5" raises `Q5`. The rules:

- **One number stays whole.** "Cue 42" and "cue forty two" never raise `Q4`, and "cue 42.5" does not raise `Q42`.
- **Separate numbers:** the longest beginning that is one of your keywords counts. "Cue four two" is `Q42`,
  or `Q4` when you have no `Q42`.
- **A countdown** of three or more steps to one does not belong to the cue: "cue five, three, two, one" is `Q5`,
  and "cue twenty three, two, one" and "cue twenty five, four, three, two, one" are `Q20`. Only when `Q20` is no
  keyword of yours are they `Q23` and `Q25`. But a countdown starts at three or at five, so "cue twenty four, three,
  two, one" is `Q24`, and "twenty six" stays whole in the same way. A pause before the countdown helps: a full stop in
  "cue twenty five. Four, three, two, one" keeps `Q25`, and a comma behind "twenty" keeps `Q20`. "Q5321", as a model
  can write it, is `Q5` too. An "and", "y" or "&" before a step changes nothing: "cue twenty three, two and one" is
  `Q20`, and never `Q2` or `Q1`. A spoken "cue twenty, three, two and one" is `Q23` when the text has it in digits,
  "Q23, 2 and 1", or with another word for the "and", "cue twenty three, two in one". In Spanish, "cue veintitrés,
  dos y uno" is `Q23`. When you have no `Q23`, the digits and the Spanish form raise `Q20`, and "two in one" nothing.
- **A count-in** after the cue raises nothing of its own: "cue five, one and two and three and four" is `Q5`.
- **A time** does not either: "cue three two minutes" is `Q3`, and "cue twenty five minutes" is `Q20`.
- **A count is no call:** "cue 42 seconds", "cue 42 times", "cue one more time" and "cue two of them" raise nothing.
  Bars, beats, measures and people (compases, tiempos, personas) make a count only at the end of the sentence: "cue two
  bars." raises nothing, but "cue 12 people are clear" is `Q12`. After "is" or "es" they always do: "the cue is 8 bars
  long" and "the cue is five or six seconds late" raise nothing, and neither does "my cue is one of the best". But a cue
  with its time is a call when "el" stands before the number, "el próximo cue es el 42 a dos minutos", or when the
  second number is not larger, "the next cue is 42 or 2 minutes from now". Both are `Q42`. No other noun makes a count:
  "cue 3 mics" raises `Q3`, and "cue 42 and 3 mics" raises `Q42` and `Q3`, if you have these keywords.
- **A letter:** `Q42A` finds "Q 42 A", "Q42/A" and "cue forty two A". A letter that stands alone must be a capital in
  the text. `Q42` is found there too, unless `Q42A` is also a keyword.
- **Several cues:** "cues 5, 6 and 7", "cue 5, 6 and 7" and "cue 42 and 43" raise each of them. So do "cues three, two
  and one", because of the plural, and "cue five, two and one" and "cue five, one and two", because two numbers are no
  countdown and no count-in. "Cues 42 to 45" and "from cue 42 to cue 45" raise all your cues in between, for up to 100
  numbers. After the plural, a list is complete when a number has followed "and" or "to", and a countdown behind it is
  no part of it: "cues five and six, three, two and one, go" raises `Q5` and `Q6`. The last number of such a list is
  read as after one "cue" when the list goes up with that: "cues ten and twenty, five, four, three, two, one, go"
  raises `Q10` and `Q20`, also when the model writes "twenty five four three two one", but "cues twenty four and twenty
  five, four, three, two, one" raises `Q24` and `Q25`. If the model writes "cue five six and seven" without a comma and
  `Q56` is one of your keywords, `Q56` and `Q7` are raised.

These alerts can come although nobody called the cue:

- After "is" or "es", a number with any other word behind it: "the queue is twenty deep" raises `Q20`, and "the cue is
  5 secs late" raises `Q5`.
- A person called Hugh directly before a number: "Hugh 5" raises `Q5`.
- A count-in without a comma behind the cue: "cue five one and two and three" raises `Q51`, `Q2` and `Q3`, and "Q
  five one two three and four" raises `Q51` and `Q4`. `Q5` comes only when you have no `Q51`.
- A countdown behind a plural whose list is not complete. "Pies cinco, tres y dos y uno", which a model can write for
  "pie cinco", raises `Q5`, `Q3`, `Q2` and `Q1`, and so does "cues five, three, two and one".
- A spoken "cue twenty, four, three, two, one" raises `Q24` when the text has no comma behind "twenty".
- A countdown to zero without commas is not seen as one: "cue five three two one zero" raises `Q53`.
- A countdown behind a list with "two in one" for "two and one": "cues twenty and thirty three two in one go" raises
  `Q20`, `Q33` and `Q2`. With the last number in digits, "cues 10 and 23, 2 and 1" raises `Q10`, `Q23`, `Q2` and `Q1`.
- A count-in behind a plural: "cues five and six, one, two and three" raises `Q5`, `Q6`, `Q1`, `Q2` and `Q3`.
- A countdown with "and" that the model writes as sentences: "cue five and three. Two. One." raises `Q5` and `Q3`.
- A Spanish countdown from ten with "y", because "diez y nueve" is also a way to write 19: "cue doce, diez y nueve y
  ocho" raises `Q12`, `Q19` and `Q8`. When it goes on down to one, only `Q12` is raised.

These calls are still missed:

- A cue whose word the model writes as something else, such as "Que cinco" or "Yo cinco". This happens often in
  Spanish, see [Speech models](#speech-models). These are ordinary words before a number, so they do not count.
- "Hughes 42" and "LXQs 42", which a model can write for "cues 42" and "LX cues 42", and "Pie, 42", with a comma
  directly behind the cue word. "LXQ 42" and "LX Qs 42 and 43" are found.
- A list that begins with a round hundred in words: "cues one hundred and one ten" is read as 101, so `Q100` and
  `Q110` are missed. "Cues 100 and 110" and "cues one hundred, one ten", with a comma, are found.
- Words and numbers that the model joins in a way that no rule covers: "Kiutras" for "cue tres", or "Q2321" for "cue
  veinte, tres, dos, uno", which raises `Q2` when you have it, and never `Q20`.
- A cue after "is" or "es" with a time that has a larger number, unless "el" stands directly before it: "the next
  cue is 5 to 10 minutes away", "the next cue is 5 or 10 minutes from now", "el próximo cue es el número 5 a diez
  minutos". It is written like "the cue is five or six seconds late".
- The last cues of a list when they go down to 1 like a countdown: "cues 5 and 4, 3, 2 and 1" is read as `Q5` and `Q4`
  with a countdown.
- Another word between the cue and its number: "cue uh 42", "cue el 42", "cue a cuarenta y dos", "cue number is 42".
  Also "the next cue is the 42", "el próximo cue es la 42" and "the next cues are 42 and 43"; "the next cue is 42" is
  found.
- The letter in "cue forty-two, A" or "cue 42. A", where a comma or a full stop stands before it. That is `Q42`.
- "Cues between 42 and 45", completely. The second number in "cue 42 or 43" and "cue 42 then 43". The others in "cue
  42 to 45" and "cue numbers 42 to 45", without "cues" or "from", and in "cue 5, 6, 7", without "cues" or "and".
- Lists of anything but cues: "mics 3 and 4" does not find `mic 3`. With `LX 42` as the keyword, "LX cues 42 and
  43" is not found; use `Q42`.

A keyword with `exact = true` has none of these other spellings.

### The order of the messages

A new message always appears at the bottom of the log, in the order in which the texts are ready. The time on
it is when its speech began. So a long call can stand below a short one that somebody else said later.

### When it falls behind

If more people talk than the computer can transcribe in time, OpenComm says so, drops speech that has
waited longer than `transcription.max_wait_s` (12 s), and puts a line in the log for what is missing.
A faster model helps.

A message has the tag "Late" when its text came more than 8 s after its last word, or more than 12 s after
its first word. Then it is an old call, not a new one. Several calls in a row on one channel can become one
message, and the first of them waits for the last. A long announcement without a pause can have the tag too,
because its beginning is old by then. Agents and the command line get the same as `late`.

### When nothing is heard

If you start listening and no channel is on, OpenComm warns you, and puts a line in the log when that begins
and when a channel is on again. When the input does not open, it names the reason if the system gives one,
and goes on trying. It never opens an input with another name.

OpenComm finds an input by its id. Some interfaces get another id in another socket, so when the id is gone, it
takes the only input with the same name. Once it has seen two inputs with that name at the same time, it
remembers this, also after a restart, and goes by the id only: if your input is gone, it says so, and you
choose. That stays so when you choose the other one, or the same one again. It ends when you choose an input with
another name. The price is that OpenComm asks you once more when such an interface comes back in another socket.
It cannot know about a second one that it never saw together with the first. So with two interfaces of
the same model, connect both before you choose one.

**Choose an input while it is connected.** In the window you cannot do otherwise, but an agent, the command line and
an edit of `config.toml` can. If the input was not connected then, and OpenComm closes before it sees that input,
OpenComm can forget that two inputs share the name. Later, with only the other one connected, it can open that one
without a warning. If that can have happened, connect both and press Start once: then it remembers it again. Then
look in Settings, Input, which one is chosen, and choose yours again if it is the other one.

### When the log cannot be saved

If the disk is full or the folder cannot be written, OpenComm says so, keeps the messages in memory and
saves them as soon as it can. Until then they are lost if the app closes. From the first such message, the
message ids go on from a much higher number, so that an agent does not mistake later messages for old ones.
When only a text file cannot be written, nothing is lost: it is written again, complete, from the session.

After a crash, the session goes on if OpenComm starts again within two hours of the last message. A line says for
how long it was not running, and the text files are written again from the session. What you typed into them by hand
is gone then. After more than two hours a new session begins, and a text file of the old one can lack messages. The
session itself has them all: `opencomm session list` shows its id, and `opencomm export txt --session <id>` writes the
whole text.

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
people at the same time, on 2, 4 and 16 channels. The delays go from the lowest to the highest value of all runs.

| Model | Runs | Wrong words | Delay after the last word of a message, median | Delay after the end of each utterance, median | The same, longest | Memory |
|---|---|---|---|---|---|---|
| Cohere Transcribe 2.0 | 10 | 3.4 % | 2.2 to 3.1 s | 2.5 to 3.7 s | 7.8 to 10.1 s | 1.5 GB |
| Parakeet Ultra | 3 | 4.4 % | 1.3 to 1.8 s | 1.5 to 2.0 s | 6.4 to 7.7 s | 1.2 GB |
| Cohere Transcribe 2.0 Nano | 3 | 4.9 % | 1.5 to 2.0 s | 1.9 to 2.4 s | 6.9 to 7.2 s | 0.6 GB |

The wrong words were the same in every run of a model. The delays differ with what else the computer does, but
two runs of the default model on a quiet computer also had medians of 2.6 and 2.7 s. Plan with the higher values.

The delays include the 0.7 s of silence that ends a message. The second one is longer because several calls
in a row can become one message, and the first call then waits until the last one ends. There are no
measurements on a Mac yet.

After 10 s of speech a message ends at the next short pause. Shorter limits were tried with these recordings:
8 s changed nothing. 6 s took 1.3 to 1.5 s off the longest delays (95 % of all are shorter) with the default model,
but it cut sentences apart, gave 4.1 % wrong words instead of 3.4 %, and lost a "go". So it stayed at 10 s.

These recordings are clean, and a show is not. A separate set has 546 clips: 99 clean ones, and 447 with
loud music, crowd, other voices or an intercom sound. The table gives the wrong words as the average of
eight kinds of noise. The values of the first model are from its 2.4 GB file. The 1.4 GB file that the app
downloads had 13.4 % wrong words in the same test, against 13.2 %. Before rounding, the difference is 0.1
points (95 % interval from -0.4 to +0.7), so the test shows no difference between the two files.

| Model | All | Sentences that mix both languages | Short commands exactly right |
|---|---|---|---|
| Cohere Transcribe 2.0 | 13 % | 33 % | 64 % |
| Parakeet Ultra | 20 % | 35 % | 54 % |
| Cohere Transcribe 2.0 Nano | 19 % | 39 % | 57 % |

Next to a crowd as loud as the voice, about half of the words are wrong, and the text can still look
like a good sentence. OpenComm marks doubtful text as unclear. The Cohere models do not say how sure they
are, so for them the app transcribes a message a second time, with slightly shorter audio, and compares the
two texts. When the texts of a message of up to four words differ, a third transcription decides. The message
appears after this check, so a short message can cost three transcriptions.

The check gives way to other speech. It is left out when the first transcription took more than a second,
when other speech is waiting, and when `vad.advanced` leaves too little audio around the speech. When
other speech arrives during a check, no further transcription begins and the message appears without the
mark. The one that is running may still need most of its time, up to about a second.
`transcription.double_check = false`, or the switch "Check doubtful text twice" under Speech in the settings, turns it off: messages come sooner, and fewer
wrong ones are marked.

So on a computer that needs more than a second for most messages, mostly short commands are checked. On the
Linux computer of the first table and with the default model, the check ran for 1 or 2 of 21 messages on four
busy channels, and for 19 of 21 short commands with silence between them. With the Nano model it was 11 of 21
and 20 of 20.

Two tests measured the check when it always ran, with the default model and mostly noisy clips of synthetic
voices:

| | Badly wrong messages that got the mark | Correct short commands marked by mistake |
|---|---|---|
| Our own sets, 1256 clips | 60 of 149 (40 %) | 3 of 429 (0.7 %) |
| The set of an independent checker, 314 clips | 18 of 55 (33 %) | 4 of 148 (2.7 %) |

So more than half of the badly wrong messages have no mark, and on a slow or busy computer more. Short words
are the hardest: "Go" can become "Yeah" without a mark. Keywords raise their alert in unclear messages too,
because a missed call is worse than a doubtful alert.

**The word "cue" can be lost, and then no keyword finds the call.** In Spanish that is about half of the calls. The
numbers are clips that raised every expected keyword, without noise, in one run of each model. All voices are
synthetic: no real crew has been recorded yet.

| Calls | Cohere Transcribe 2.0 | Parakeet Ultra |
|---|---|---|
| English, a cue with a countdown: "cue five, three, two, one, go" | 10 of 12 | 11 of 12 |
| English, chosen because they are hard, with the 12 above | 106 of 126 | 102 of 126 |
| Spanish, chosen because they are hard, "cue" said as crews do ("kiu") | 31 of 60 | 36 of 60 |
| Spanish, plain calls with "kiu": "luces cue veinte, va" | 34 of 60 | 35 of 60 |
| Spanish, with "pie" | 16 of 30 | 17 of 30 |

When the model hears the Spanish word, it usually writes "Q", and then the alert nearly always comes (144 of 152
clips). Otherwise it writes "que" or "yo", or joins the word with the number. The voice matters as much as the word:
with the default model, one voice had 33 of 40 calls and another one 10 of 40. The two models are too close to say
which is better for Spanish. Earlier versions of this page said 9 of 60 for the hard Spanish calls, and 3 of 12
for those with a countdown. Those voices read "cue" by Spanish rules, "kwe", which no crew says.

So try it with the people who will call your show, and compare "cue" with "pie":
[check 13](docs/first-run-on-a-mac.md#13-calls-that-are-hard) of the list for a real Mac says how.
Confirm anything that matters on comms.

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
