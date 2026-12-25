#!/usr/bin/env python3
"""Starts a built app, checks that it works, and stops it. CI runs this on the macOS bundle.

    scripts/smoke.py BINARY                       without a window, on a tone in a WAV file
    scripts/smoke.py BINARY --window PICTURE      the window with invented messages, 10 s. On a Mac
                                                  the system must list it. PICTURE is for people
    scripts/smoke.py BINARY --model ID --speech WAV [--models DIR] [--expect WORD]
                                                  a real transcription. Downloads the model, or
                                                  takes the files in DIR. WORD must be in the text

Every run has its own temporary OPENCOMM_HOME. Every wait has a limit, and nothing here needs a
sound card, a permission or a person. When a check fails, the status and the log are printed.
"""

import argparse
import json
import math
import os
import shutil
import signal
import struct
import subprocess
import sys
import tempfile
import time
import wave
from pathlib import Path

RATE = 48000


class Failed(Exception):
    pass


def check(condition, what, detail=""):
    if not condition:
        raise Failed(f"{what}: {detail}")
    print(f"ok    {what}", flush=True)


def write_tone(path, seconds):
    """Two channels: 440 Hz at -12 dBFS, and silence."""
    peak = 32767 * 10 ** (-12 / 20)
    frames = bytearray()
    for i in range(RATE * seconds):
        frames += struct.pack("<hh", round(peak * math.sin(2 * math.pi * 440 * i / RATE)), 0)
    with wave.open(str(path), "wb") as file:
        file.setnchannels(2)
        file.setsampwidth(2)
        file.setframerate(RATE)
        file.writeframes(frames)


class App:
    def __init__(self, binary, home, wav, port, model=None):
        self.binary, self.home = binary, home
        self.environment = {**os.environ, "OPENCOMM_HOME": str(home)}
        lines = ["[mcp]", f"port = {port}"]
        if model:
            lines += ["[transcription]", f'model = "{model}"']
        for index in (1, 2):
            lines += ["[[channels]]", f"index = {index}", f'name = "Input {index}"']
        (home / "config.toml").write_text("\n".join(lines) + "\n")
        self.output = open(home / "output.txt", "w")
        self.process = subprocess.Popen(
            [binary, "run", "--headless", "--input-file", str(wav)],
            env=self.environment, stdin=subprocess.DEVNULL, stdout=self.output, stderr=self.output,
        )  # fmt: skip

    def cli(self, *arguments):
        """(exit code, what it printed)"""
        try:
            result = subprocess.run(
                [self.binary, "--json", *arguments],
                env=self.environment, capture_output=True, text=True, timeout=20,
            )  # fmt: skip
        except subprocess.TimeoutExpired:
            return None, "no answer after 20 s"
        return result.returncode, result.stdout.strip() or result.stderr.strip()

    def wait(self, what, seconds, condition):
        """Asks for the status until the condition is true."""
        began, last = time.monotonic(), "nothing"
        while time.monotonic() < began + seconds:
            ended = self.process.poll()
            if ended is not None:
                raise Failed(f"{what}: the app ended with exit code {ended}")
            code, last = self.cli("status")
            if code == 0:
                status = json.loads(last)
                if condition(status):
                    print(f"ok    {what} after {time.monotonic() - began:.1f} s", flush=True)
                    return status
            time.sleep(0.25)
        raise Failed(f"{what}: not after {seconds} s; last answer: {last}")

    def stop(self):
        self.process.send_signal(signal.SIGTERM)
        try:
            return self.process.wait(10)
        except subprocess.TimeoutExpired:
            return "none, it did not stop within 10 s"

    def end(self):
        if self.process.poll() is None:
            self.process.kill()
            self.process.wait()
        self.output.close()

    def log(self):
        files = [self.home / "output.txt", *sorted((self.home / "logs").glob("*"))]
        return {f.name: f.read_text(errors="replace") for f in files if f.is_file()}


def peak(status, index):
    channel = next(c for c in status["channels"] if c["index"] == index)
    return channel["peak_dbfs"]


def tone_checks(app):
    app.wait("the command line gets a status", 60, lambda s: True)
    code, answer = app.cli("start")
    check(code == 0, "start", answer)
    app.wait("the file plays", 20, lambda s: s["capture"]["state"] == "running")
    status = app.wait("the tone is on channel 1", 10, lambda s: (peak(s, 1) or -200) > -20)
    silent = peak(status, 2)
    check(silent is None or silent < -80, "channel 2 is silent", silent)
    check(status["mcp_http"]["state"] == "listening", "the MCP server listens", status["mcp_http"])


def speech_checks(app, model, words):
    app.wait("the command line gets a status", 60, lambda s: True)
    if not any((app.home / "models").glob("*.gguf")):
        code, answer = app.cli("models", "download", model)
        check(code == 0, "the download starts", answer)
    status = app.wait("the model is loaded", 900, lambda s: s["model"]["state"] == "ready")
    print(f"      model: {json.dumps(status['model'])}")
    speech, text, end = [], "", time.monotonic() + 180
    # The words can be in different messages. A model that hears something else gives a text too.
    while not (text and all(w.lower() in text for w in words)) and time.monotonic() < end:
        code, answer = app.cli("transcript")
        if code != 0:
            raise Failed(f"the transcript: {answer}")
        # One message per line.
        messages = [json.loads(line) for line in answer.splitlines()]
        speech = [m for m in messages if m["kind"] == "speech"]
        text = " ".join(m["text"] for m in speech).strip().lower()
        time.sleep(3)
    for message in speech:
        print(f"      {message['latency_ms']} ms: {message['text']}")
    check(text, "speech became text", answer)
    for word in words:
        check(word.lower() in text, f"the text has the word {word}", text)


def headless(options):
    # A short path: macOS allows 104 bytes for the path of a socket, and its TMPDIR is long.
    home = Path(tempfile.mkdtemp(prefix="oc-", dir="/tmp"))
    app = None
    try:
        wav = options.speech
        if not options.model:
            wav = home / "tone.wav"
            write_tone(wav, 5)
        if options.models:
            (home / "models").mkdir()
            for file in options.models.rglob("*.gguf"):
                (home / "models" / file.name).symlink_to(file.resolve())
        app = App(options.binary, home, Path(wav).resolve(), options.port, options.model)
        if options.model:
            speech_checks(app, options.model, options.expect)
        else:
            tone_checks(app)
        code = app.stop()
        check(code == 0, "a clean stop gives exit code 0", code)
        log = app.log()
        check(log.get("opencomm.log"), "there is a log file", list(log))
        check(
            not any(" ERROR " in text or "panicked" in text for text in log.values()),
            "no error in the log", "see below",
        )  # fmt: skip
        sessions = [p.name for p in (home / "sessions").glob("*.jsonl")]
        check(sessions, "there is a session file", sessions)
    except Failed:
        if app:
            print(f"--- status\n{app.cli('status')[1]}")
        raise
    finally:
        if app:
            app.end()
            for name, text in app.log().items():
                print(f"--- {name}\n{text[-8000:]}")
        shutil.rmtree(home, ignore_errors=True)


# JavaScript for osascript. The sizes of the windows of one process that are on the screen. Reading
# them needs no permission; only the titles would.
WINDOWS = """
ObjC.import("CoreGraphics");
function run(argv) {
    // 1: only windows on the screen. 0: relative to no other window.
    const list = $.CGWindowListCopyWindowInfo(1, 0);
    return JSON.stringify(ObjC.deepUnwrap(ObjC.castRefToObject(list))
        .filter(w => w.kCGWindowOwnerPID == Number(argv[0]))
        .map(w => [w.kCGWindowBounds.Width, w.kCGWindowBounds.Height]));
}
"""


def windows_on_screen(pid):
    """[width, height] of each window of a process, as the window system of the Mac lists them."""
    command = ["osascript", "-l", "JavaScript", "-e", WINDOWS, str(pid)]
    try:
        result = subprocess.run(command, capture_output=True, text=True, timeout=20)
    except (OSError, subprocess.TimeoutExpired) as error:
        raise Failed(f"the list of windows cannot be read, so nothing is proven: {error}")
    if result.returncode != 0:
        detail = result.stderr.strip()
        raise Failed(f"the list of windows cannot be read, so nothing is proven: {detail}")
    return json.loads(result.stdout)


def window(options):
    with tempfile.TemporaryDirectory(prefix="oc-", dir="/tmp") as home:
        process = subprocess.Popen(
            [options.binary, "--demo"],
            env={**os.environ, "OPENCOMM_HOME": home}, stdin=subprocess.DEVNULL,
        )  # fmt: skip
        try:
            end = time.monotonic() + 10
            while time.monotonic() < end:
                code = process.poll()
                if code is not None:
                    raise Failed(f"the window: the app ended with exit code {code}")
                time.sleep(0.25)
            print("ok    the app with its window runs for 10 s", flush=True)
            tool = "screencapture" if sys.platform == "darwin" else "import"
            command = [tool, "-x"] if tool == "screencapture" else [tool, "-window", "root"]
            try:
                # Only for people to look at. It is no check, because macOS can refuse it.
                subprocess.run([*command, str(options.window)], timeout=20, check=True)
                print(f"      picture: {options.window}")
            except (OSError, subprocess.SubprocessError) as error:
                print(f"      no picture: {error}")
            if sys.platform == "darwin":
                sizes = windows_on_screen(process.pid)
                # The smallest window that the app allows is 760 by 520.
                large = [size for size in sizes if size[0] >= 700 and size[1] >= 450]
                check(large, "the window is on the screen", sizes)
                print(f"      windows: {sizes}")
            else:
                print("      not checked on this system: whether a window is on the screen")
        finally:
            process.kill()
            process.wait()


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument("binary", type=lambda p: str(Path(p).resolve()))
    parser.add_argument("--window", type=Path, metavar="PICTURE")
    parser.add_argument("--model", help="model id; needs --speech")
    parser.add_argument("--speech", type=Path, metavar="WAV", help="speech on channel 1")
    parser.add_argument("--expect", action="append", default=[], metavar="WORD")
    parser.add_argument("--models", type=Path, help="folder with model files")
    parser.add_argument("--port", type=int, default=47933, help="for the MCP server")
    options = parser.parse_args()
    if bool(options.model) != bool(options.speech):
        parser.error("--model and --speech belong together")
    try:
        window(options) if options.window else headless(options)
    except Failed as error:
        # GitHub shows such a line on the run itself.
        prefix = "::error title=smoke test::" if os.environ.get("GITHUB_ACTIONS") else "FAILED  "
        sys.exit(f"{prefix}{error}")
    print("smoke test: ok")


if __name__ == "__main__":
    main()
