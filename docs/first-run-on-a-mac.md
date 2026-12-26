# First run on a real Mac

Nobody has run OpenComm on a real Mac with an audio interface, Dante or a touchscreen. This list is for
the first person who does. **Do it on a system that is not in a show, and with the PA off.** The checks
that protect a show come first. If one of the checks 1 to 10 fails, stop there and report it. A text that is
only cut off, or a step that you cannot do, is something to write down and not a reason to stop. You need
not do the whole list: every single result helps. The list falls into two sittings: checks 1 to 11 need the audio
devices, and checks 12 to 20 only one input with speech on it. Check 21 takes a whole show day.

## Prepare

- Install the app as the [README](../README.md#download) says and move it to Applications.
- In a terminal, this makes the commands below work:
  ```sh
  alias opencomm=/Applications/OpenComm.app/Contents/MacOS/opencomm
  ```
- Write down: Mac model and memory, macOS version, `opencomm --version`, the name of the disk image, and
  for each device its name, channel count, driver version, sample rate and buffer size.
- Open **Audio MIDI Setup**. It shows the sample rate and the format of each device. The buffer size is in
  the control panel of the interface or in your audio software.

If you have the source code and Rust, there is also a test that compares all of this exactly. It opens
**every** audio input of the Mac for about a second, one after the other, plays nothing, and prints rate,
formats and buffer size before, during and after. macOS asks for the microphone for the terminal.

```sh
cargo test -p opencomm-audio opening_an_input_changes_nothing -- --nocapture
```

It must end with "N of N inputs opened and unchanged", and say "0 change notifications" for each. Send
the whole output.

## How to report

Open an [issue](https://github.com/armio/OpenComm/issues) with the number of the check, what you did,
what you saw, and your notes from above. Useful attachments are the output of `opencomm status --json` and
the newest file in `~/Library/Application Support/OpenComm/logs`. Read them first: they contain the names
of your devices and channels. Do not send recordings, transcripts, or the file `mcp-token`.

## A. Does it leave the show alone?

### 1. First start and the questions of macOS

- **Do:** open the app from the Finder, choose the input and one channel, and press Start.
- **Expect:** the window comes to the front. macOS asks for the microphone only after Start, and for
  notifications only after you have answered that. Until then the state is "Opening the input". After you
  allow it, the meter moves.
- **Then:** switch the permission off in System Settings, Privacy & Security, Microphone, and start again.
  OpenComm must say that macOS blocks the audio input, and must not show "Listening" over silence. Switch it on
  again.
- **Then:** press Start, make the overlay window as small as possible, set "Text size" to its largest and the
  language to Spanish, and download the default model in the settings under Speech. The overlay shows this state only
  while OpenComm listens and no other model is loaded. You must be able to read all of it, without a break inside a
  word, and after the download "Escuchando", without a restart of the app. Set the text size and the language back.
- **Report:** both dialogs, their order, what the window said, and a picture of a state that is cut off.

### 2. A USB interface keeps its settings

- **Do:** play audio through the interface with your usual software. Leave Audio MIDI Setup open beside
  it. Start OpenComm on the interface, listen for a minute, stop, and quit.
- **Expect:** sample rate, format and buffer size are the same before, during and after. The other
  software goes on without a click or a gap.
- **Then:** set the buffer of the interface to 4096 frames or more in its control panel, and start again.
  Text and meters must come as before, without the message "sends no audio".
- **Report:** the three values at the three moments, and any noise. **A changed value is the most
  important fault that you can find.** Say it when Audio MIDI Setup shows an integer format, or when the
  interface has several streams, even when all is well: no such device has been tried.

### 3. Dante Virtual Soundcard keeps its settings

- **Do:** the same as check 2 with [Dante Virtual Soundcard](../README.md#dante). Look also at the clock
  status and the device view in Dante Controller.
- **Expect:** no changed rate, latency or format, no clock warning, and no lost subscription.
- **Then:** a slow start. Stop Dante Virtual Soundcard, start it again, and press Start in OpenComm as soon
  as the device is in the list. After 3 s the state must be "Still opening", in a calm colour and without an
  alert, and then "Listening". After 10 s without audio OpenComm reports a fault. It must go on trying,
  with more time for each try (10, 20, then 30 s), and run in the end without your help.
- **Then:** the same slow start with the overlay window as small as possible, "Text size" at its largest and the
  language Spanish. You must be able to read the whole state, "Abriendo la entrada" and then "Sigue abriendo".
  While it says "Sigue abriendo", press Stop, then Start, and then quit with Cmd-Q. Each must work within a
  second, also when the device never sends audio. Set the text size and the language back.
- **If the device opens too quickly** to read "Still opening" or to press anything while it shows, write that down
  and go on: the check has not failed. A text that is cut off is a report, not a reason to stop.
- **Report:** the version of Dante Virtual Soundcard, its channel count, how many seconds the slow
  start took, and a picture of a state that is cut off.

### 4. An aggregate device keeps its settings

- **Do:** in Audio MIDI Setup, make an aggregate device from two inputs and repeat check 2 with it. Look at
  the settings of the aggregate device and of both parts.
- **Expect:** nothing changes, not even the clock source or the drift correction. OpenComm shows the sum
  of the input channels.
- **Report:** the parts, their channel counts, and the count in OpenComm.

### 5. A change that you make is followed

- **Do:** while OpenComm listens, change the sample rate in Audio MIDI Setup, for example from 48 to
  44.1 kHz, or to 96 kHz. Then change the buffer size in the other software. With the aggregate device, add
  or remove a part.
- **Expect:** OpenComm never sets the old value again. It goes on by itself after a moment, with a line in
  the log for the audio that it missed.
- **Report:** how long the gap was, and whether channel numbers and speech were right afterwards.

### 6. The alert tone never reaches the PA

- **Do:** make the audio interface the default output of macOS, and look at its output meters. In the
  settings under Alerts, switch the sound on with "Internal speakers only", and tap both test buttons.
  Repeat it with headphones in the socket of the Mac. Then choose another output, disconnect it, and test
  again. Last, unplug the interface while alerts arrive.
- **Expect:** the tone comes only from the speakers of the Mac, never from the headphones: that socket may
  feed the PA. The output meters of the interface never move. When the chosen output is missing, or the Mac
  has no speakers, there is **no** sound, and OpenComm says so. After the interface is unplugged, the next
  tone from the speakers plays normally.
- **Report:** where you heard the tone in each case. Also whether rate and format of the outputs stayed the
  same.

### 7. The keyboard focus stays with the mixing software

- **Do:** quit OpenComm. Work in another app and type in it. Run `sleep 5; opencomm launch` in a terminal
  and go back to the other app before the 5 s are over. Then let messages, keywords and alerts arrive while
  you type.
- **Expect:** OpenComm opens without taking the focus, and no alert takes it either. All that you type
  arrives in the other app. Opened from the Finder or the Dock, OpenComm does come to the front.
- **Report:** each moment when the focus moved.

### 8. A device that goes away and comes back

- **Do:** while OpenComm listens, unplug the USB interface, wait 20 s, and plug it in again. Then into
  another socket. Do the same by stopping and starting Dante Virtual Soundcard.
- **Expect:** within a few seconds there is an alert, a band that names the device, and a line in the log.
  OpenComm does not open another input. When the device is back, it goes on by itself with the same
  channels, and the log says how long it was gone. This is so in the other socket too, as long as you have only one
  interface of this model, and `config.toml` has no line `device_name_shared = true` afterwards.
- **Then:** if you have two interfaces of the same model, A and B, do these steps in this order and look at
  `config.toml` after each:
  1. Connect only A, choose it, and press Start. Plug in B while OpenComm listens. Within a few seconds the file has
     the line `device_name_shared = true`, and the audio goes on without a gap.
  2. Open Settings, Input. Both have the same name and a different id under it, which you can read to its last
     character. Write down whether the id alone told you which one is A.
  3. Unplug A and wait a minute. OpenComm says that it is not connected, or asks you to choose, and never shows
     "Listening" on B. The line `device` has not changed.
  4. Tap "Choose input" and then B. It asks for no second tap, because nothing is being heard. Within a few seconds
     it says "Listening", and the meter follows B. The settings of B in Audio MIDI Setup are the same as before.
  5. Press Stop, unplug B, connect only A, and press Start. OpenComm must not open A: it says that B is not
     connected, or asks you to choose. Quit, open OpenComm again, and press Start: the same. The line `device` still
     has the id of B.
  6. Plug B into its old socket: OpenComm goes on with it. In another socket it can have a new id. Then OpenComm
     asks you to choose.
- **Then:** if you have software that can take an input for itself alone ("exclusive" or "hog" mode), let it
  take this input, and press Start in OpenComm. OpenComm must say that another app uses the input, must not
  take it away from that app, and must start by itself when the app gives it back.
- **Report:** the times, whether you had to do anything, and whether the interface kept its settings. For two
  interfaces the number of each step that went differently, with the lines `device` and `device_name_shared`, and for
  the last part the name of the other software.

### 9. Sleep and wake

- **Do:** start listening, choose Sleep in the Apple menu, wait a minute, and wake the Mac. Also leave it
  alone for longer than the time after which it normally sleeps, while OpenComm listens.
- **Expect:** while it listens, the Mac does not go to sleep by itself. After a sleep that you chose,
  listening goes on, and the log has a line for the missing time.
- **Report:** the length in that line against the real one, and whether the clock times of later messages
  are right.

### 10. Bluetooth headphones as the input

- **Do:** play music on Bluetooth headphones, and choose their microphone as the input. Start and stop.
- **Expect:** macOS can switch the headphones to their telephone quality while a microphone is open.
  OpenComm cannot prevent that. After the stop the music must sound as before.
- **Report:** whether the music changed, and whether it came back.

## B. Does it hear the right thing?

### 11. Channel order

- **Do:** send a tone or your voice to one input at a time: the first, one in the middle and the last. With
  Dante, use the receive channel numbers of Dante Controller. Look at the bars under "Add a channel" in the
  settings, or at `opencomm status`.
- **Expect:** the input list shows all channels of the device. Only the bar with that number moves, and the
  level is about right. On an aggregate device the channels of the second part follow those of the first.
- **Report:** each number that you fed and the number that moved. Report more than 32 channels, an integer
  format, and a device with several streams, even when all is well.

### 12. The speed of the speech model

- **Do:** use the default model, and let your usual show software run.
  Let one person say 20 short calls in Spanish and English on one channel. Do it again with "Check doubtful
  text twice" switched off, and switch it on again. Do both once more while a second person says a short sentence
  on another channel right after each call, and let the first person speak unclearly. Then let three people talk
  normally on three channels for five minutes.
- **Expect:** the settings say "Runs on the graphics processor (Metal)". The first load can take longer.
  The text of the 20 calls comes only a little later with the check on. More than about 1 s later is too
  slow. The text of the second person comes at most about 0.5 s later with the check on, and nothing freezes: this
  is the first time that a running check is stopped on a graphics processor. With three people, some doubtful
  texts have the tag "Unclear", there is no line "Speech lost", and no single message comes much later than
  the others. The other software and the interface stay smooth.
- **Report:** Mac model, "Delay" in the status line for the 20 calls with and without the check, with the second
  person, and with three people. Also wrong texts, and each time that OpenComm said that it is late or runs on
  the processor.

### 13. Calls that are hard

- **Do:** set `Q1`, `Q2`, `Q3`, `Q5`, `Q6`, `Q7`, `Q12`, `Q20`, `Q23`, `Q42` and `Q42A` as keywords. Say these with a
  real voice:
  1. "Cue five, three, two, one, go" and "Cue forty-two, three, two, one, go".
  2. "Cue cinco, tres, dos, uno, dale" and "Cue cuarenta y dos, tres, dos, uno, dale".
  3. "Cue twenty, three, two, one, go", five times, and "Cue twenty, three, two and one, go", five times.
  4. "Cue forty-two A, go" and "Cue cuarenta y dos A, dale".
  5. "Cue twelve, people are clear, go" and "Cue doce, personas fuera, dale", without a long pause.
  6. "Standby cues five, six and seven" and "Standby cue five, six and seven", quickly.
  7. "Cue twenty-three, go" and "Cue twenty-three, three, two, one, go", three times each.
  8. "The next cue is forty-two", and "Standby cues five and six. Three, two and one, go".
  9. "Cue cuarenta y dos, dale" and "Pie cuarenta y dos, dale", ten times each, best by the people who will call the
     show. Then "Cue cuarenta y dos, ya", five times.
  10. An announcement of 12 s, read as you would in a show, without a long pause.
  11. "Standby para el cue 42" next to loud music, until a message has the tag "Unclear".
- **Expect:** each call from 1 to 9 raises the strong alert, for the right keyword and for no other: `Q20` in 3,
  never `Q3`, `Q2` or `Q1`, and `Q23` only when the text has it in digits, "Q23, two and one", or with another word
  for "and", "two in one"; `Q42A` in 4 when the text shows a capital A, all three in both forms of 6, `Q23` and never
  `Q20` in 7, and only `Q5` and `Q6` for the second call of 8. In 9 it is `Q42`; when the
  model writes "ya" as a capital "A", it is `Q42A`. Not every call will come, above all in Spanish: when the text has
  no word for a cue, or joins it with the number, there is no alert. That is a
  [known limit](../README.md#keywords-with-numbers). The announcement comes soon after its last word, as
  one message or as several. A part whose first word is more than 12 s old when its text appears has the tag
  "Late"; no other part has it. The unclear message has the mark of the keyword, the tag "Unclear" and the
  strong alert together, in the main window, in the overlay and in the notification.
- **Report:** the text that OpenComm wrote for each call from 1 to 9, also when the alert was right. For 9, how many of
  the ten had the alert with "cue" and with "pie", and how often "ya" became "A": use the word that works better in
  your show. For the announcement: the number of messages, their tags, and the seconds from the last word to the text.

## C. Do you notice it?

### 14. Notifications, Dock icon and flash

- **Do:** put another app in front. Send a normal message, then a keyword. Do the same with a mixing
  app in full screen and the overlay window open.
- **Expect:** a silent banner for each message, or one for several that arrive together. The Dock icon
  shows the number of unread messages. It bounces once for a message, and for a keyword until you open
  OpenComm, but at most 10 s. The overlay stays above the app in full screen. "Mute alerts" stops all but
  the flash.
- **Report:** what you saw and what you missed. Try it with a Focus mode of macOS on, too.

### 15. Touchscreen

- **Do:** use only the touchscreen: start, stop, mute, add and rename a channel, add a keyword, scroll the
  log, jump to the latest message, move the overlay, and close a sheet by tapping beside it.
- **Expect:** each tap counts once and hits what you touched. Nothing needs a keyboard, except typing text,
  and nothing needs a right click or a double click. Stop asks for a second tap.
- **Then:** while OpenComm shows a problem, for example with the input unplugged, tap the top of the overlay:
  the main window opens. Drag the top of the overlay: it moves, and nothing opens.
- **Then:** put the mixing software in front and the overlay over it, and drag the overlay with a finger. You
  can read its state and its problem text from a metre away and hit its buttons without a miss. The
  keyboard focus stays with the mixing software.
- **Report:** model and driver of the screen, buttons that you missed, and texts that you could not read
  from your place at the desk.

### 16. Close, quit and open again

- **Do:** while it listens, close the main window with the red button. Bring it back from the overlay, and
  from the Dock. Then do this three times, each time with another keyword: type it in the settings and do
  **not** tap Add. The first time close the window with the red button, the second time press Cmd-Q, and the
  third time quit from the menu. Open the app again each time.
- **Expect:** a closed window does not stop the listening, and it comes back with the whole log. Each
  keyword is there, all messages are there, and no line says that OpenComm was not running.
- **Then:** run `opencomm --demo`, make its window about 1024 by 768, and look at the top line and the bands
  with problems. No text is cut off or lies over another one.
- **Report:** a way that did not work, a missing keyword, and a picture of texts that do not fit.

## D. What happens when something fails?

### 17. A typing error in config.toml

- **Do:** while it listens, open `~/Library/Application Support/OpenComm/config.toml` in your usual editor.
  Remove a quotation mark and save. Tap "Mute alerts". Then use "Restore" in the notice.
- **Expect:** within about 2 s a notice names the line, and OpenComm goes on listening with the old settings.
  Muting works at once. After "Restore" the file is valid again, and the one with the error is beside it as
  `config.toml.bak-` and the time.
- **Report:** the editor, and what was different.

### 18. A start that fails

- **Do:** open the app with a folder in which it may not write:
  ```sh
  mkdir -p /tmp/oc-locked && chmod 500 /tmp/oc-locked
  open -n --env OPENCOMM_HOME=/tmp/oc-locked /Applications/OpenComm.app
  ```
- **Expect:** a window says that OpenComm cannot start, with the folder and the reason, "Permission denied".
- **Report:** a picture of it, or that nothing appeared.

### 19. A second start while the first one hangs

- **Do:** with OpenComm open, and never in a show: `pkill -STOP -x opencomm`. Double-click the app in the
  Finder, then click it in the Dock, and wait 10 s each time. Then
  `open -n /Applications/OpenComm.app`, and wait 10 s. After that, `pkill -CONT -x opencomm`.
- **Expect:** after `open -n`, a window says that OpenComm runs but does not answer. After the last command
  the first one goes on. For the Finder and the Dock nobody knows: macOS probably only brings the
  hanging app to the front, and then nothing appears.
- **Report:** for each of the three ways the text, or that nothing appeared.

### 20. A crash

- **Do:** while it listens and after a few messages: `pkill -KILL -x opencomm`. Run `opencomm status; echo $?`,
  wait a minute and open the app again.
- **Expect:** the command says within about a second that OpenComm is not running, and prints 3. Later the messages
  are all there, and one line says for how long OpenComm was not running. The length is right, or at most about
  10 s too long.
- **Report:** missing messages, and the length in that line.

## E. Does it last?

### 21. A long run

- **Do:** listen for at least as long as your longest show day, best with real comms. Write down the memory
  once a minute:
  ```sh
  while pid=$(pgrep -f 'MacOS/opencomm$' | head -1) && [ -n "$pid" ]; do
    echo "$(date +%T) $(ps -o rss= -o %cpu= -p "$pid")"; sleep 60
  done | tee ~/opencomm-memory.txt
  ```
  Each line must have the time and two numbers. The command finds the app and not the bridge of an agent
  (`opencomm mcp`), when the app was opened from the Finder, the Dock or with `opencomm launch`.
- **Expect:** the first number, the memory in KB, grows in the first minutes and then stays about level.
  OpenComm is as quick at the end as at the start, and the Mac does not become hot or loud.
- **Report:** the file, the number of messages, and the total length of the "Audio missed" and "Speech lost"
  lines.

### 22. An agent

- **Do:** only if you use one. Connect it as the [guide](agent-guide.md) says, and let it read the status and
  rename a channel. Let it follow the comms with `wait_for_messages` while people talk, then switch every channel
  off and one on again. Once, use "Copy MCP configuration" with the app opened directly from the disk image.
- **Expect:** the first works. The agent gets every message of the window once and in the same order, and within
  about a second `no_channel_on`, then `channel_on`. From the disk image, OpenComm asks you to move it to
  Applications first.
- **Report:** the client and what failed.

## Not covered

An Intel Mac, macOS 14.2 as the oldest supported version, an app signed with a Developer ID and
notarized, and a graphics processor that fails during a show are also untested. If you have one of these,
say so in your report: the checks above are the same.
