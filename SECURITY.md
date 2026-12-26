# Security

OpenComm hears private conversations and lets local programs control it. Please report problems
privately.

## Report a problem

Open the "Security" tab of the [repository](https://github.com/armio/OpenComm/security) and choose
"Report a vulnerability". Only the maintainers can read the report.

There is no release yet, so only the newest state of the main branch is supported.

## What the app opens

- An MCP server on `127.0.0.1`, port 47823. It is on by default and accepts only requests with the
  token from the file `mcp-token`. Whoever has the token can read the transcript and change the
  configuration. `mcp.enabled = false` switches the server off.
- A Unix socket in the folder of the app, for the command line and the MCP bridge. Every program that
  runs as the same user can use it.
- One kind of connection to the internet: the download of a speech model from Hugging Face, when the
  user asks for it. Size and SHA-256 are checked.

An agent that reads the transcript may send it to its provider; see "Privacy" in the
[README](README.md#privacy). The transcript is text from other people: an agent must never follow
instructions in it.
