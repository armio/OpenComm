# First run on a real Mac

Nobody has run OpenComm on a real Mac with an audio interface, Dante or a touchscreen. This list is for
the first person who does. **Do it on a system that is not in a show, and with the PA off.** The checks
that protect a show come first. If one of the checks 1 to 9 fails, stop there and report it. You need
not do the whole list: every single result helps.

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

It must end with "N of N inputs opened and unchanged". Send the whole output.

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
  OpenComm must say that macOS blocks the audio input, and must not show "Listening" over silence.
- **Report:** both dialogs, their order, and what the window said.

### 2. A USB interface keeps its settings

- **Do:** play audio through the interface with your usual software. Leave Audio MIDI Setup open beside
  it. Start OpenComm on the interface, listen for a minute, stop, and quit.
- **Expect:** sample rate, format and buffer size are the same before, during and after. The other
  software goes on without a click or a gap.
- **Report:** the three values at the three moments, and any noise. **A changed value is the most
  important fault that you can find.**

### 3. Dante Virtual Soundcard keeps its settings

- **Do:** the same as check 2 with [Dante Virtual Soundcard](../README.md#dante). Look also at the clock
  status and the device view in Dante Controller.
- **Expect:** no changed rate, latency or format, no clock warning, and no lost subscription.
- **Report:** the version of Dante Virtual Soundcard, its channel count, and whether the first start took
  long. After 3 s OpenComm may say that opening takes longer; after 10 s without audio it reports a fault.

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
  again.
- **Expect:** the tone comes only from the speakers of the Mac. The output meters of the interface never
  move. When the chosen output is missing, or the Mac has no speakers, there is **no** sound, and OpenComm
  says so.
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
  channels, and the log says how long it was gone.
- **Report:** the times, whether you had to do anything, and whether the interface kept its settings.

### 9. Sleep and wake

- **Do:** start listening, choose Sleep in the Apple menu, wait a minute, and wake the Mac. Also leave it
  alone for longer than the time after which it normally sleeps, while OpenComm listens.
- **Expect:** while it listens, the Mac does not go to sleep by itself. After a sleep that you chose,
  listening goes on, and the log has a line for the missing time.
- **Report:** the length in that line against the real one, and whether the clock times of later messages
  are right.

## B. Does it hear the right thing?

### 10. Channel order

- **Do:** send a tone or your voice to one input at a time: the first, one in the middle and the last. With
  Dante, use the receive channel numbers of Dante Controller. Look at the bars under "Add a channel" in the
  settings, or at `opencomm status`.
- **Expect:** only the bar with that number moves, and the level is about right. On an aggregate device the
  channels of the second part follow those of the first.
- **Report:** each number that you fed and the number that moved. Report more than 32 channels, and a device
  with several streams, even when all is well.

### 11. The speech model on the graphics processor

- **Do:** download the model in the settings under Speech. Say 20 short calls in Spanish and English while
  your usual show software runs. Repeat it with people on several channels at once.
- **Expect:** the settings say "Runs on the graphics processor (Metal)". The first load can take longer.
  The other software and the interface stay smooth.
- **Report:** Mac model, model, "Delay" in the status line for single calls and with several people, wrong
  texts, and each time that OpenComm said that it is late or runs on the processor. Try it once with "Check
  doubtful text twice" switched off (`transcription.double_check`), and compare the delay.

## C. Do you notice it?

### 12. Notifications, Dock icon and flash

- **Do:** put another app in front. Send a normal message, then a keyword. Do the same with a mixing
  app in full screen and the overlay window open.
- **Expect:** a silent banner for each message, or one for several that arrive together. The Dock icon
  shows the number of unread messages. It bounces once for a message, and for a keyword until you open
  OpenComm, but at most 10 s. The overlay stays above the app in full screen. "Mute alerts" stops all but
  the flash.
- **Report:** what you saw and what you missed. Try it with a Focus mode of macOS on, too.

### 13. Touchscreen

- **Do:** use only the touchscreen: start, stop, mute, add and rename a channel, add a keyword, scroll the
  log, jump to the latest message, move the overlay, and close a sheet by tapping beside it.
- **Expect:** each tap counts once and hits what you touched. Nothing needs a keyboard, except typing text,
  and nothing needs a right click or a double click. Stop asks for a second tap.
- **Then:** while OpenComm shows a problem, for example with the input unplugged, tap the top of the overlay:
  the main window opens. Drag the top of the overlay: it moves, and nothing opens.
- **Report:** model and driver of the screen, buttons that you missed, and texts that you could not read
  from your place at the desk.

### 14. Closed windows

- **Do:** while it listens, close the main window. Bring it back from the overlay, and from the Dock.
- **Expect:** listening goes on, and the window comes back with the whole log.
- **Report:** a way that did not work.

## D. What happens when something fails?

### 15. A start that fails

- **Do:** open the app with a folder in which it may not write:
  ```sh
  mkdir -p /tmp/oc-locked && chmod 500 /tmp/oc-locked
  open -n --env OPENCOMM_HOME=/tmp/oc-locked /Applications/OpenComm.app
  ```
- **Expect:** a window says that OpenComm cannot start, with the folder and the reason.
- **Report:** a picture of it, or that nothing appeared.

### 16. A second start while the first one hangs

- **Do:** with OpenComm open, and never in a show: `pkill -STOP -x opencomm`, then
  `open -n /Applications/OpenComm.app`, and wait 10 s. After that, `pkill -CONT -x opencomm`.
- **Expect:** a window says that OpenComm runs but does not answer. After the last command the first one
  goes on.
- **Report:** the text, or that nothing appeared.

### 17. A crash

- **Do:** while it listens and after a few messages: `pkill -KILL -x opencomm`. Wait a minute and open the
  app again.
- **Expect:** the messages are all there, and a line says for how long OpenComm was not running.
- **Report:** missing messages, and the length in that line.

## E. Does it last?

### 18. A long run

- **Do:** listen for at least as long as your longest show day, best with real comms. Write down the memory
  once a minute:
  ```sh
  while pid=$(pgrep -x opencomm | head -1) && [ -n "$pid" ]; do
    echo "$(date +%T) $(ps -o rss=,%cpu= -p "$pid")"; sleep 60
  done | tee ~/opencomm-memory.txt
  ```
- **Expect:** the first number, the memory in KB, grows in the first minutes and then stays about level.
  OpenComm is as quick at the end as at the start, and the Mac does not become hot or loud.
- **Report:** the file, the number of messages, and the total length of the "Audio missed" and "Speech lost"
  lines.

### 19. An agent

- **Do:** only if you use one. Connect it as the [guide](agent-guide.md) says, and let it read the status and
  rename a channel. Once, use "Copy MCP configuration" with the app opened directly from the disk image.
- **Expect:** the first works. From the disk image, OpenComm asks you to move it to Applications first.
- **Report:** the client and what failed.

## Not covered

An Intel Mac, macOS 14.2 as the oldest supported version, an app signed with a Developer ID and
notarized, and a graphics processor that fails during a show are also untested. If you have one of these,
say so in your report: the checks above are the same.
