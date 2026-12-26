"""A real MCP client against the running fake app: HTTP and stdio, both protocol eras.

usage: client_test.py BINARY PORT, with OPENCOMM_HOME set. Needs the Python package mcp 2.4.
"""
import asyncio
import json
import os
import subprocess
import sys
import time

import httpx2
from mcp import Client
from mcp.client.stdio import StdioServerParameters
from mcp.client.streamable_http import streamable_http_client

BIN, PORT = sys.argv[1], sys.argv[2]
HOME = os.environ["OPENCOMM_HOME"]
TOKEN = subprocess.run([BIN, "mcp", "token"], check=True, capture_output=True, text=True).stdout.strip()


def short(r):
    s = json.dumps(r.structured_content, ensure_ascii=False) if r.structured_content is not None else r.content[0].text
    return ("ERROR " if r.is_error else "ok    ") + s[:300].replace("\n", " | ")


async def call(c, name, args=None, fails=None):
    r = await c.call_tool(name, args or {})
    print(f"  {name} {json.dumps(args or {}, ensure_ascii=False)}\n    -> {short(r)}")
    if fails:
        assert r.is_error and r.content[0].text.startswith(fails), f"expected {fails}"
        return r
    assert not r.is_error
    return r.structured_content


def inject(channel, text):
    subprocess.run([BIN, "inject", str(channel), text], check=True, stdout=subprocess.DEVNULL)


async def scenario(label, server, mode):
    print(f"\n=== {label}, mode={mode}")
    async with Client(server, mode=mode) as c:
        print(f"  protocol {c.protocol_version}, server {c.server_info.name}, instructions {len(c.instructions)} chars")
        assert c.server_info.name == "opencomm" and len(c.instructions) < 2000
        tools = (await c.list_tools()).tools
        print("  tools (* = changes something):", ", ".join(t.name + ("" if t.annotations.read_only_hint else "*") for t in tools))
        assert len(tools) == 16 and all(t.output_schema and t.input_schema for t in tools)
        await call(c, "list_audio_devices")
        await call(c, "set_input", {"device": "coreaudio:DVS-0001", "channels": [{"index": 1, "name": "Stage Manager"}, {"index": 2, "name": "Director"}]})
        await call(c, "start_capture")
        assert (await call(c, "get_status"))["capture"]["state"] == "running"
        revision = (await call(c, "get_config"))["revision"]
        await call(c, "update_config", {"patch": {"vad": {"sensitivity": 300}, "channels": [{"index": 0, "name": ""}]}}, fails="invalid_config")
        await call(c, "update_config", {"patch": {"vad": {"sensitivty": 30}}}, fails="invalid_config")
        assert (await call(c, "get_config"))["revision"] == revision
        assert not (await call(c, "update_config", {"patch": {"vad": {"sensitivity": 71}}, "dry_run": True}))["applied"]
        await call(c, "update_config", {"patch": {"alerts": {"keywords": ["audio", "FOH", "monitores"]}}})
        await call(c, "update_config", {"patch": {}, "if_revision": 1}, fails="conflict")

        since = (await call(c, "get_transcript"))["next_since_id"]
        assert (await call(c, "wait_for_messages", {"since_id": since, "timeout_s": 1}))["timed_out"]
        waiter = asyncio.create_task(c.call_tool("wait_for_messages", {"since_id": since, "timeout_s": 20, "keywords_only": True}))
        await asyncio.sleep(0.7)
        assert not waiter.done()
        await call(c, "get_status")
        await asyncio.to_thread(inject, 2, "Standby para el cue 42")
        await asyncio.sleep(0.5)
        assert not waiter.done(), "a message without a keyword must not wake it"
        start = time.time()
        await asyncio.to_thread(inject, 1, "FOH, sube los monitores por favor")
        r = await waiter
        print(f"  long poll woke {1000 * (time.time() - start):.0f} ms after the inject command started\n    -> {short(r)}")
        assert [m["sender"] for m in r.structured_content["messages"]] == ["Stage Manager"]
        assert len((await call(c, "get_transcript", {"since_id": since, "channels": ["director"]}))["messages"]) == 1

        await call(c, "list_models")
        await call(c, "download_model", {"model": "small-model"})
        await call(c, "test_alert", {"keyword": True})
        path = (await call(c, "export_session", {"format": "srt"}))["path"]
        assert "monitores" in open(path, encoding="utf-8").read()
        await call(c, "new_session", {"title": "Show"})
        await call(c, "launch_app")
        await call(c, "stop_capture")
        schema = await c.call_tool("get_config_schema", {})
        print("  schema keys:", list(schema.structured_content["schema"]["properties"]))
        resources = [str(r.uri) for r in (await c.list_resources()).resources]
        print("  resources:", resources)
        assert len(resources) == 3
        guide = (await c.read_resource("opencomm://guide")).contents[0].text
        assert guide.startswith("# OpenComm: guide for AI agents")
        try:
            r = await c.call_tool("set_input", {"channels": [{"index": "one"}]})
            refused, text = r.is_error, r.content[0].text
        except Exception as e:
            refused, text = True, f"{type(e).__name__} {e}"
        print("  wrong argument type ->", text[:200])
        assert refused, "a wrong type was accepted"


async def main():
    for mode in ("auto", "legacy"):
        async with httpx2.AsyncClient(headers={"Authorization": f"Bearer {TOKEN}"}, timeout=60) as h:
            await scenario("streamable HTTP", streamable_http_client(f"http://127.0.0.1:{PORT}/mcp", http_client=h), mode)
        await scenario("stdio bridge", StdioServerParameters(command=BIN, args=["mcp"], env={"OPENCOMM_HOME": HOME}), mode)
    print("\nclient_test: ALL PASSED")


asyncio.run(main())
