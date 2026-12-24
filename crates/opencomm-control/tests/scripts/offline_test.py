"""The stdio bridge while the app is closed. usage: offline_test.py BINARY PORT, with OPENCOMM_HOME set."""
import asyncio
import os
import sys

from mcp import Client
from mcp.client.stdio import StdioServerParameters


async def main():
    env = {"OPENCOMM_HOME": os.environ["OPENCOMM_HOME"]}
    async with Client(StdioServerParameters(command=sys.argv[1], args=["mcp"], env=env)) as c:
        steps = [
            ("get_status", {}, "app_not_running"),
            ("list_audio_devices", {}, None),
            ("update_config", {"patch": {"mcp": {"port": int(sys.argv[2])}}}, None),
            ("launch_app", {}, None),
            ("get_status", {}, None),
        ]
        for name, arguments, fails in steps:
            r = await c.call_tool(name, arguments)
            text = r.content[0].text
            print(f"   {name} ->", "ERROR" if r.is_error else "ok", text[:200].replace("\n", " | "))
            assert text.startswith(fails) if fails else not r.is_error


asyncio.run(main())
