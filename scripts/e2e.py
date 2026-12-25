#!/usr/bin/env python3
"""Runs the real app without a window on the recorded test sessions and measures the result.

    scripts/e2e.py --corpus DIR --models DIR [options]

It needs a built `opencomm` binary, the test corpus (manifest.json and the session WAV files) and
the model files. Nothing is downloaded and nothing of yours is changed: each run has its own
temporary OPENCOMM_HOME, with links to the model files.

Checks: every utterance found, nothing on channels without speech, word error rate, time from the
end of the speech to the message, processor time. The latency in a message counts from the end of its
last word. When two calls become one message, the first one waits longer, so the script also gives the
time from the end of each utterance to its text ("on screen"). During the first run it also uses the
command line and MCP on the running app.

At the end the app gets more speech than the model can transcribe: the delay must stay below the limit,
the problem must appear in the status and go away, and the log must say what is missing, also when the
app is closed in the middle. The exit code is 0 when all checks pass.
"""

import argparse
import array
import json
import os
import re
import signal
import statistics
import subprocess
import sys
import tempfile
import threading
import time
import unicodedata
import wave
from datetime import datetime
from itertools import pairwise
from pathlib import Path

START_TIMEOUT_S = 180
# The onset of the first word and the end of a session are not exact.
SLACK_S = 0.3
OVERLOAD_CHANNELS = 16
OVERLOAD_S = 40
OVERLOAD_MAX_WAIT_S = 6


def arguments():
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument("--corpus", type=Path, default=os.environ.get("OPENCOMM_TEST_CORPUS"))
    parser.add_argument("--models", type=Path, default=os.environ.get("OPENCOMM_TEST_MODELS"))
    parser.add_argument("--binary", type=Path, help="default: target/release or target/debug")
    parser.add_argument(
        "--model", action="append", help="model id, can be repeated; default: the default model"
    )
    parser.add_argument(
        "--rolls",
        action="append",
        help="PRE/POST in ms, can be repeated; default: what the model asks for",
    )
    parser.add_argument(
        "--preset", choices=("default", "party-line"), default="default", help="vad.preset"
    )
    parser.add_argument("--session", action="append", help="part of a WAV name; default: all")
    parser.add_argument("--threads", type=int, default=2)
    parser.add_argument("--port", type=int, default=47923, help="for MCP; must be free")
    parser.add_argument("--max-wer", type=float, default=15.0, help="percent, over all sessions")
    parser.add_argument("--json", type=Path, help="write all messages and numbers to this file")
    parser.add_argument("--no-control", action="store_true", help="without the CLI and MCP checks")
    parser.add_argument("--no-overload", action="store_true", help="without the overload checks")
    options = parser.parse_args()
    if not options.corpus or not options.models:
        parser.error("--corpus and --models are needed")
    if not options.binary:
        root = Path(__file__).resolve().parent.parent
        metadata = subprocess.run(
            ["cargo", "metadata", "--no-deps", "--format-version", "1"],
            cwd=root, capture_output=True, text=True, check=True,
        )  # fmt: skip
        target = Path(json.loads(metadata.stdout)["target_directory"])
        built = [target / kind / "opencomm" for kind in ("release", "debug")]
        found = [path for path in built if path.exists()]
        if not found:
            parser.error("no binary: run cargo build --release")
        options.binary = max(found, key=lambda path: path.stat().st_mtime)
    return options


# Word error rate. The rules match crates/opencomm-stt/tests/common/mod.rs.

EN = (
    "zero one two three four five six seven eight nine ten eleven twelve thirteen fourteen fifteen "
    "sixteen seventeen eighteen nineteen"
).split()
EN_TENS = "zero ten twenty thirty forty fifty sixty seventy eighty ninety".split()
ES = (
    "cero uno dos tres cuatro cinco seis siete ocho nueve diez once doce trece catorce quince "
    "dieciseis diecisiete dieciocho diecinueve veinte veintiuno veintidos veintitres veinticuatro "
    "veinticinco veintiseis veintisiete veintiocho veintinueve"
).split()
ES_TENS = "cero diez veinte treinta cuarenta cincuenta sesenta setenta ochenta noventa".split()
VARIANTS = [
    (r"\bq ?(\d+)", r"cue \1"),
    (r"\blxq(\d+)", r"lx cue \1"),
    (r"\bq\b", "cue"),
    (r"\bkhz\b", "kilohertz"),
    (r"\binears\b", "in ears"),
    (r"\bstand by\b", "standby"),
    (r"\bf o h\b", "foh"),
    (r"\bl x\b", "lx"),
    (r"\br f\b", "rf"),
    (r"\ba (2|two)\b", "a2"),
    (r"\bplay back\b", "playback"),
    (r"\bblack out\b", "blackout"),
    (r"\bback stage\b", "backstage"),
    (r"\bhand held\b", "handheld"),
]


def number(text, spanish):
    value = int(text)
    if value >= 100:
        return text
    if spanish:
        if value < 30:
            return ES[value]
        rest = value % 10
        return ES_TENS[value // 10] + (f" y {ES[rest]}" if rest else "")
    if value < 20:
        return EN[value]
    rest = value % 10
    return EN_TENS[value // 10] + (f" {EN[rest]}" if rest else "")


def words(text, spanish):
    text = unicodedata.normalize("NFD", text.lower())
    text = "".join(c for c in text if not unicodedata.combining(c) and c not in "'’")
    text = " ".join(re.findall(r"[^\W_]+", text))
    for pattern, replacement in VARIANTS:
        text = re.sub(pattern, replacement, text)
    text = re.sub(r"\b\d+\b", lambda m: number(m.group(), spanish), text)
    return text.split()


def errors(reference, heard):
    row = list(range(len(heard) + 1))
    for i, a in enumerate(reference):
        previous, row[0] = row[0], i + 1
        for j, b in enumerate(heard):
            previous, row[j + 1] = row[j + 1], min(row[j + 1] + 1, row[j] + 1, previous + (a != b))
    return row[-1]


# The app


def config_text(options, session, model, rolls):
    lines = [
        "[transcription]",
        f'model = "{model}"',
        f"threads = {options.threads}",
        "[mcp]",
        f"port = {options.port}",
        "[logging]",
        'formats = ["jsonl", "txt"]',
        "[vad]",
        f'preset = "{options.preset}"',
    ]
    if rolls:
        pre, post = rolls.split("/")
        lines += ["[vad.advanced]", f"pre_roll_ms = {pre}", f"post_roll_ms = {post}"]
    return "\n".join(lines) + "\n" + channels_text(session["channels"])


def channels_text(count):
    return "".join(
        f'[[channels]]\nindex = {index}\nname = "Channel {index}"\n'
        for index in range(1, count + 1)
    )


def make_home(options, folder, config):
    home = Path(folder)
    (home / "models").mkdir()
    for file in Path(options.models).rglob("*.gguf"):
        link = home / "models" / file.name
        if not link.exists():
            link.symlink_to(file.resolve())
    (home / "config.toml").write_text(config)
    return home


def log_lines(home):
    files = sorted((home / "sessions").glob("*.jsonl"))
    return [json.loads(line) for file in files for line in file.read_text().splitlines()]


class App:
    def __init__(self, options, home, wav, log):
        self.binary, self.home = str(options.binary), home
        self.environment = {**os.environ, "OPENCOMM_HOME": str(home)}
        self.process = subprocess.Popen(
            [self.binary, "run", "--headless", "--input-file", str(wav), "--once"],
            env=self.environment,
            stdout=log,
            stderr=log,
        )

    def cli(self, *args, check=True):
        result = subprocess.run(
            [self.binary, "--json", *args],
            env=self.environment, capture_output=True, text=True, timeout=30,
        )  # fmt: skip
        if check and result.returncode != 0:
            raise RuntimeError(f"opencomm {' '.join(args)}: {result.stderr or result.stdout}")
        return result

    def status(self):
        return json.loads(self.cli("status").stdout)

    def wait(self, what, condition, timeout):
        end = time.monotonic() + timeout
        while time.monotonic() < end:
            if self.process.poll() is not None:
                raise RuntimeError(f"the app ended with {self.process.returncode}")
            result = self.cli("status", check=False)
            if result.returncode == 0:
                status = json.loads(result.stdout)
                if condition(status):
                    return status
            time.sleep(0.25)
        raise RuntimeError(f"no {what} after {timeout} s")

    def wait_until_idle(self, timeout=120):
        """The last utterance can still be inside the model, which keeps the processor busy."""
        end = time.monotonic() + timeout
        quiet, last = 0, None
        while quiet < 3:
            if time.monotonic() > end:
                raise RuntimeError(f"the app is still busy after {timeout} s")
            before = self.cpu_seconds()
            time.sleep(1)
            status = self.status()
            now = (status["last_message_id"], status["queue"]["dropped"])
            idle = self.cpu_seconds() - before < 0.3 and status["queue"]["depth"] == 0
            quiet = quiet + 1 if idle and now == last else 0
            last = now

    def cpu_seconds(self):
        try:
            fields = Path(f"/proc/{self.process.pid}/stat").read_text().rsplit(")", 1)[1].split()
            return (int(fields[11]) + int(fields[12])) / os.sysconf("SC_CLK_TCK")
        except OSError:
            text = subprocess.run(
                ["ps", "-o", "time=", "-p", str(self.process.pid)], capture_output=True, text=True
            ).stdout
            return sum(float(p) * 60**i for i, p in enumerate(reversed(text.strip().split(":"))))

    def memory_mb(self):
        result = subprocess.run(
            ["ps", "-o", "rss=", "-p", str(self.process.pid)], capture_output=True, text=True
        )
        return int(result.stdout or 0) // 1024

    def stop(self):
        if self.process.poll() is None:
            self.process.send_signal(signal.SIGTERM)
        try:
            return self.process.wait(10)
        except subprocess.TimeoutExpired:
            self.process.kill()
            return None


class Mcp:
    """The smallest MCP client that works, over the stdio bridge."""

    def __init__(self, app):
        self.process = subprocess.Popen(
            [app.binary, "mcp"],
            env=app.environment,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            text=True,
        )
        self.id = 0
        client = {"name": "e2e", "version": "1"}
        self.call(
            "initialize", protocolVersion="2025-06-18", capabilities={}, clientInfo=client
        )
        self.send({"jsonrpc": "2.0", "method": "notifications/initialized"})

    def send(self, message):
        self.process.stdin.write(json.dumps(message) + "\n")
        self.process.stdin.flush()

    def call(self, method, **params):
        self.id += 1
        self.send({"jsonrpc": "2.0", "id": self.id, "method": method, "params": params})
        for line in self.process.stdout:
            message = json.loads(line)
            if message.get("id") == self.id:
                if "error" in message:
                    raise RuntimeError(f"{method}: {message['error']}")
                return message["result"]
        raise RuntimeError("the MCP bridge ended")

    def tool(self, name, **arguments):
        result = self.call("tools/call", name=name, arguments=arguments)
        return result.get("structuredContent", result), result.get("isError", False)

    def close(self):
        self.process.stdin.close()
        self.process.wait(10)


def expect(condition, what, detail=""):
    if not condition:
        raise RuntimeError(f"{what}: {detail}")
    print(f"    ok  {what}")


def control_checks(app, follow_output):
    """Uses the running app like an agent and like a person at a terminal."""
    process = app.process.pid
    expect(app.status()["capture"]["state"] == "running", "status over the command line")
    mcp = Mcp(app)
    try:
        tools = {tool["name"] for tool in mcp.call("tools/list")["tools"]}
        wanted = {"get_status", "wait_for_messages", "update_config", "get_transcript"}
        expect(wanted <= tools, f"MCP bridge lists {len(tools)} tools", tools)
        status, failed = mcp.tool("get_status")
        expect(not failed and status["model"]["state"] == "ready", "MCP get_status", status)
        waited, failed = mcp.tool("wait_for_messages", timeout_s=40)
        expect(not failed and waited["messages"], "MCP wait_for_messages gives a new message", waited)

        # A new channel name and a new keyword, while the audio goes on.
        config, _ = mcp.tool("get_config")
        channels = config["config"]["channels"]
        channels[1]["name"] = "Sala"
        keywords = [*config["config"]["alerts"]["keywords"], "monitor", "luces", "handheld"]
        patch = {"channels": channels, "alerts": {"keywords": keywords}}
        changed, failed = mcp.tool("update_config", patch=patch, if_revision=config["revision"])
        expect(not failed, "MCP update_config with a channel name and keywords", changed)
        names = [channel["name"] for channel in app.status()["channels"]]
        expect(names[1] == "Sala", "the name is active at once", names)

        bad, failed = mcp.tool("update_config", patch={"vad": {"sensitivity": 900}})
        expect(failed and "vad.sensitivity" in json.dumps(bad), "a bad value is refused", bad)

        # A person makes a mistake in the file: the app goes on and says what is wrong.
        file = app.home / "config.toml"
        good = file.read_text()
        file.write_text(good.replace("[transcription]", "[transcription]\ncolour = 3\n", 1))
        status = app.wait("config issue", lambda s: s["config_issues"], 10)
        expect(status["capture"]["state"] == "running", "a bad config.toml does not stop the audio")
        shown = json.dumps(status["config_issues"])
        expect("colour" in shown, "the status names the wrong key", shown)
        checked = app.cli("config", "validate", check=False)
        expect(checked.returncode == 4, "config validate gives exit code 4", checked.returncode)
        file.write_text(good)
        status = app.wait("recovery", lambda s: not s["config_issues"], 10)
        expect(app.process.poll() is None and app.process.pid == process, "still the same process")
    finally:
        mcp.close()
    expect(follow_output, "transcript --follow prints messages while they arrive")


def run_session(options, session, model, rolls, control):
    wav = Path(options.corpus) / Path(session["file"]).name
    result = {"session": wav.stem, "model": model, "rolls": rolls or "model default"}
    with tempfile.TemporaryDirectory(prefix="oc-") as folder:
        home = make_home(options, folder, config_text(options, session, model, rolls))
        with open(home / "output.txt", "w") as log:
            app = App(options, home, wav, log)
            follow, follow_output = None, []
            try:
                began = time.monotonic()
                app.wait(
                    "capture", lambda s: s["capture"]["state"] == "running", START_TIMEOUT_S
                )
                result["seconds_to_start"] = round(time.monotonic() - began, 1)
                cpu = app.cpu_seconds()
                if control:
                    follow = subprocess.Popen(
                        [app.binary, "transcript", "--follow", "-n", "0"],
                        env=app.environment, stdout=subprocess.PIPE, text=True,
                    )  # fmt: skip
                    reader = threading.Thread(
                        target=lambda: follow_output.extend(iter(follow.stdout.readline, "")),
                        daemon=True,
                    )
                    reader.start()
                    control_checks(app, follow_output)
                app.wait(
                    "end of the file",
                    lambda s: s["capture"]["state"] == "stopped" and s["queue"]["depth"] == 0,
                    session["duration_s"] + 120,
                )
                app.wait_until_idle()
                result["cpu_seconds"] = round(app.cpu_seconds() - cpu, 1)
                result["memory_mb"] = app.memory_mb()
                result["dropped"] = app.status()["queue"]["dropped"]
            except Exception:
                log.flush()
                print((home / "output.txt").read_text()[-3000:], file=sys.stderr)
                raise
            finally:
                if follow:
                    follow.terminate()
                result["exit_code"] = app.stop()
        lines = log_lines(home)
        warnings = [
            line for line in (home / "logs/opencomm.log").read_text().splitlines()
            if (" WARN " in line or " ERROR " in line)
            and not (control and "config.toml is invalid" in line)
        ]  # fmt: skip
        # Says something about this computer. The latency shows how much.
        result["fell_behind"] = sum("TranscriptionBehind" in line for line in warnings)
        result["log_problems"] = [w for w in warnings if "TranscriptionBehind" not in w]
    score(result, session, lines)
    return result


def score(result, session, lines):
    messages = [line for line in lines if "kind" in line]
    started = next(m for m in messages if m.get("marker") == "capture_started")
    origin = datetime.fromisoformat(started["time"])
    heard = []
    for message in messages:
        if message["kind"] == "system":
            continue
        start = (datetime.fromisoformat(message["time"]) - origin).total_seconds()
        heard.append(
            {
                "channel": message["channel"],
                "start": round(start, 2),
                "end": round(start + message["duration_ms"] / 1000, 2),
                "text": message["text"],
                "latency_ms": message["latency_ms"],
                "unclear": message.get("unclear", False),
                "late": message.get("late", False),
                "sender": message["sender"],
                "keywords": [hit["keyword"] for hit in message.get("keywords", [])],
            }
        )

    def overlap(message, event):
        return (
            message["channel"] == event["channel"]
            and message["start"] < event["end_s"] + SLACK_S
            and message["end"] > event["start_s"] - SLACK_S
        )

    events = session["events"]
    result["utterances"] = len(events)
    result["missed"] = [
        e["utterance_id"] for e in events if not any(overlap(m, e) for m in heard)
    ]
    result["invented"] = [m for m in heard if not any(overlap(m, e) for e in events)]
    # Neighbours with 2 s between them are two messages in every setting.
    neighbours = [
        pair
        for channel in {e["channel"] for e in events}
        for pair in pairwise(e for e in events if e["channel"] == channel)
    ]
    result["merged"] = [
        f"{a['utterance_id']}+{b['utterance_id']}"
        for a, b in neighbours
        if b["gap_before_s"] >= 1.9 and any(overlap(m, a) and overlap(m, b) for m in heard)
    ]
    # A message with two calls shows the first one only after the second one. Time from the end of each
    # utterance until the message that has its last word is there.
    result["joined_messages"] = sum(
        sum(overlap(m, e) for e in events) > 1 for m in heard
    )
    result["on_screen_ms"] = []
    for event in events:
        shown = [
            m["end"] + m["latency_ms"] / 1000
            for m in heard
            if overlap(m, event) and m["end"] > event["end_s"] - SLACK_S
        ]
        if shown:
            result["on_screen_ms"].append(round(1000 * (min(shown) - event["end_s"])))
    # Compared per channel, so that a split or joined message is not an error by itself.
    result["words"] = result["errors"] = 0
    result["by_channel"] = []
    for channel in sorted({e["channel"] for e in events}):
        said = [e for e in events if e["channel"] == channel]
        spanish = sum(e["lang"] != "en" for e in said) * 2 > len(said)
        reference = [w for e in said for w in words(e["text"], e["lang"] != "en")]
        hypothesis = [
            w
            for m in sorted(heard, key=lambda m: m["start"])
            if m["channel"] == channel
            for w in words(m["text"], next((e["lang"] != "en" for e in said if overlap(m, e)), spanish))
        ]  # fmt: skip
        wrong = errors(reference, hypothesis)
        result["words"] += len(reference)
        result["errors"] += wrong
        result["by_channel"].append((channel, len(reference), wrong))
    result["messages"] = heard
    result["system"] = [m["marker"] for m in messages if m["kind"] == "system"]
    result["latencies_ms"] = [m["latency_ms"] for m in heard]


def spread(milliseconds):
    values = sorted(milliseconds)
    if not values:
        return "unknown"
    p95 = values[int(0.95 * (len(values) - 1))]
    return (
        f"median {statistics.median(values) / 1000:.2f} s, p95 {p95 / 1000:.2f} s, "
        f"max {values[-1] / 1000:.2f} s"
    )


def report(result, duration):
    latencies = result["latencies_ms"]
    load = 100 * result["cpu_seconds"] / duration
    print(
        f"  {result['session']}: {result['utterances'] - len(result['missed'])}"
        f"/{result['utterances']} utterances in {len(latencies)} messages "
        f"({result['joined_messages']} with several utterances), "
        f"WER {100 * result['errors'] / result['words']:.1f} % "
        f"({result['errors']}/{result['words']}), latency {spread(latencies)}, "
        f"on screen after the end of each utterance {spread(result['on_screen_ms'])}, "
        f"{sum(m['late'] for m in result['messages'])} marked late, "
        f"CPU {load:.0f} % of one core, "
        f"{result['memory_mb']} MB, ready after {result['seconds_to_start']} s"
    )
    for message in result["messages"]:
        mark = "".join(f" ({tag})" for tag in ("unclear", "late") if message[tag])
        print(
            f"    {message['start']:7.2f}  {message['channel']:2}  "
            f"{message['latency_ms']:5} ms  {message['text']}{mark}"
        )
    if result["fell_behind"]:
        print("    note  the model was too slow for this session for a while: see the latency")
    problems = []
    for key in ("missed", "invented", "merged", "dropped", "log_problems"):
        if result[key]:
            problems.append(f"{key}: {result[key]}")
    if result["exit_code"] != 0:
        problems.append(f"exit code {result['exit_code']}")
    if result["system"] != ["capture_started", "capture_stopped"]:
        problems.append(f"system messages: {result['system']}")
    for problem in problems:
        print(f"    PROBLEM  {problem}")
    return not problems


# More speech than the model can take


def write_overload(corpus, manifest, path):
    """All channels talk almost without a pause. Only for this run, in a temporary folder."""
    clips = []
    for utterance in manifest["utterances"]:
        with wave.open(str(Path(corpus) / utterance["files"]["clean16k"])) as clip:
            clips.append(array.array("h", clip.readframes(clip.getnframes())))
            rate = clip.getframerate()
    length = OVERLOAD_S * rate
    mixed = array.array("h", bytes(2 * length * OVERLOAD_CHANNELS))
    for channel in range(OVERLOAD_CHANNELS):
        track, index = array.array("h", bytes(rate // 10 * channel)), 5 * channel
        while len(track) < length:
            track.extend(clips[index % len(clips)])
            track.extend(array.array("h", bytes(2 * rate)))
            index += 1
        mixed[channel::OVERLOAD_CHANNELS] = track[:length]
    with wave.open(str(path), "wb") as out:
        out.setnchannels(OVERLOAD_CHANNELS)
        out.setsampwidth(2)
        out.setframerate(rate)
        out.writeframes(mixed.tobytes())


def losses(lines):
    return [line["loss"] for line in lines if line.get("loss")]


def overload_run(options, model, wav, folder, body):
    config = (
        f'[transcription]\nmodel = "{model}"\nthreads = 1\nmax_wait_s = {OVERLOAD_MAX_WAIT_S}\n'
        f'[mcp]\nport = {options.port}\n[logging]\nformats = ["jsonl"]\n'
    )
    Path(folder).mkdir()
    home = make_home(options, folder, config + channels_text(OVERLOAD_CHANNELS))
    with open(home / "output.txt", "w") as log:
        app = App(options, home, wav, log)
        try:
            app.wait("capture", lambda s: s["capture"]["state"] == "running", START_TIMEOUT_S)
            body(app)
        finally:
            code = app.stop()
    expect(code == 0, "the app ends in time", code)
    return log_lines(home)


def is_behind(status):
    return any(p["kind"] == "transcription_behind" for p in status["problems"])


def overload_checks(options, manifest, model):
    print(f"{model}, {OVERLOAD_CHANNELS} channels that never stop talking")

    def through_the_overload(app):
        app.wait("problem in the status", is_behind, OVERLOAD_S)
        print("    ok  the status says that the transcription is behind")
        app.wait("end of the file", lambda s: s["capture"]["state"] == "stopped", 2 * OVERLOAD_S)
        app.wait("recovery", lambda s: not is_behind(s) and s["queue"]["depth"] == 0, 120)
        print("    ok  the problem goes away when the model has caught up")
        app.wait_until_idle()

    def close_in_the_middle(app):
        app.wait("waiting speech", lambda s: s["queue"]["depth"] >= 5, OVERLOAD_S)

    with tempfile.TemporaryDirectory(prefix="oc-") as folder:
        wav = Path(folder) / "overload.wav"
        write_overload(options.corpus, manifest, wav)
        lines = overload_run(options, model, wav, f"{folder}/1", through_the_overload)
        found = losses(lines)
        expect("too_late" in found, f"the log says what came too late ({len(found)} entries)", found)
        speech = [line for line in lines if line.get("kind") == "speech"]
        delays = [line["latency_ms"] for line in speech]
        # The limit counts until the transcription starts. The rest is the transcription itself.
        limit = 1000 * OVERLOAD_MAX_WAIT_S + 15_000
        expect(delays and max(delays) < limit, f"{len(delays)} messages, delay {spread(delays)}")
        channels = {line["channel"] for line in speech}
        expect(len(channels) == OVERLOAD_CHANNELS, "every channel gets its turn", channels)
        lines = overload_run(options, model, wav, f"{folder}/2", close_in_the_middle)
        found = losses(lines)
        expect("shutdown" in found, "the log says what was lost when the app was closed", found)


def main():
    options = arguments()
    manifest = json.loads((Path(options.corpus) / "manifest.json").read_text())
    sessions = [
        session
        for session in manifest["sessions"]
        if not options.session or any(part in Path(session["file"]).name for part in options.session)
    ]
    models = options.model or ["cohere-transcribe-2"]
    print(f"{options.binary}, {options.threads} threads")
    good, results, control = True, [], not options.no_control
    for model in models:
        for rolls in options.rolls or [None]:
            print(f"{model}, margins {rolls or 'of the model'}")
            total = []
            for session in sessions:
                result = run_session(options, session, model, rolls, control)
                control = False
                good &= report(result, session["duration_s"])
                total.append(result)
            wrong, spoken = sum(r["errors"] for r in total), sum(r["words"] for r in total)
            latencies = [ms for r in total for ms in r["latencies_ms"]]
            shown = [ms for r in total for ms in r["on_screen_ms"]]
            joined = sum(r["joined_messages"] for r in total)
            late = sum(m["late"] for r in total for m in r["messages"])
            rate = 100 * wrong / spoken
            print(
                f"  TOTAL {model} {rolls or 'default'}: WER {rate:.1f} % ({wrong}/{spoken}), "
                f"{sum(r['utterances'] - len(r['missed']) for r in total)}"
                f"/{sum(r['utterances'] for r in total)} utterances in {len(latencies)} messages "
                f"({joined} with several), latency {spread(latencies)}, on screen {spread(shown)}, "
                f"{late} marked late"
            )
            if rate > options.max_wer:
                print(f"    PROBLEM  the word error rate is above {options.max_wer} %")
                good = False
            results += total
    if not options.no_overload:
        try:
            overload_checks(options, manifest, models[0])
        except RuntimeError as problem:
            print(f"    PROBLEM  {problem}")
            good = False
    if options.json:
        options.json.write_text(json.dumps(results, ensure_ascii=False, indent=1))
    print("all checks passed" if good else "SOME CHECKS FAILED")
    return 0 if good else 1


if __name__ == "__main__":
    sys.exit(main())
