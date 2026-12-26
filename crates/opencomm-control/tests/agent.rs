//! MCP over HTTP, the Unix socket and the config watcher, with real sockets and files.

mod support;

use opencomm_control::Client;
use opencomm_core::{
    api::{ErrorCode, Request, SetAlertsMuted, UpdateConfig, UpdateReply, WaitQuery, WaitReply},
    backend::AppBackend,
    config::{Config, McpAccess},
    events::{CaptureEvent, DropReason},
    model::LossCause,
    paths::AppPaths,
    status::{McpHttpState, Status},
};
use serde_json::{Value, json};
use std::{
    fs::File,
    io::{ErrorKind, Read, Write},
    net::{TcpListener, TcpStream},
    os::unix::{fs::PermissionsExt, net::UnixStream},
    path::Path,
    process::Command,
    time::{Duration, Instant},
};
use support::{App, channel, or_closed, until};

fn free_port() -> u16 {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.local_addr().unwrap().port()
}

/// Each test has its own port.
fn start(home: &Path) -> (App, u16) {
    let port = free_port();
    let paths = AppPaths::under(home);
    paths.create().unwrap();
    std::fs::write(paths.config_file(), format!("[mcp]\nport = {port}\n")).unwrap();
    let app = App::full(home).unwrap();
    listening(&app, port);
    (app, port)
}

fn listening(app: &App, port: u16) -> Duration {
    until("the server listens", || {
        let http = app.status().mcp_http;
        http.state == McpHttpState::Listening
            && http.url == Some(format!("http://127.0.0.1:{port}/mcp"))
    })
}

struct Http {
    port: u16,
    token: Option<String>,
    headers: Vec<(&'static str, String)>,
}

impl Http {
    fn new(app: &App, port: u16) -> Self {
        let token = std::fs::read_to_string(app.paths.mcp_token_file()).unwrap();
        Self {
            port,
            token: Some(token),
            headers: vec![("MCP-Protocol-Version", "2025-11-25".into())],
        }
    }

    fn send(&self, method: &str, path: &str, body: &str) -> (u16, String) {
        let mut stream = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        or_closed(stream.set_read_timeout(Some(Duration::from_secs(60))));
        let mut head = format!(
            "{method} {path} HTTP/1.1\r\nConnection: close\r\nContent-Type: application/json\r\nAccept: application/json, text/event-stream\r\nContent-Length: {}\r\n",
            body.len()
        );
        if !self.headers.iter().any(|(name, _)| *name == "Host") {
            head.push_str(&format!("Host: 127.0.0.1:{}\r\n", self.port));
        }
        if let Some(token) = &self.token {
            head.push_str(&format!("Authorization: Bearer {token}\r\n"));
        }
        for (name, value) in &self.headers {
            head.push_str(&format!("{name}: {value}\r\n"));
        }
        // The server may refuse a large body before it has read all of it.
        let _ = stream.write_all(format!("{head}\r\n{body}").as_bytes());
        let mut answer = Vec::new();
        let _ = stream.read_to_end(&mut answer);
        let answer = String::from_utf8_lossy(&answer).into_owned();
        let status = answer.split(' ').nth(1).and_then(|s| s.parse().ok());
        let body = answer.split_once("\r\n\r\n").map_or("", |(_, b)| b);
        (status.unwrap_or(0), body.to_owned())
    }

    fn rpc(&self, method: &str, params: Value) -> Value {
        let body = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
        let (status, text) = self.send("POST", "/mcp", &body.to_string());
        assert_eq!(status, 200, "{method}: {text}");
        serde_json::from_str(&text).unwrap()
    }

    fn call(&self, tool: &str, arguments: Value) -> Value {
        let params = json!({ "name": tool, "arguments": arguments });
        self.rpc("tools/call", params)["result"].clone()
    }
}

fn error_text(result: &Value) -> &str {
    assert_eq!(result["isError"], true, "{result}");
    result["content"][0]["text"].as_str().unwrap()
}

#[test]
fn both_protocol_eras_work_without_a_session() {
    let home = tempfile::tempdir().unwrap();
    let (app, port) = start(home.path());
    app.set_up();
    let mut http = Http::new(&app, port);
    let info = http.rpc(
        "initialize",
        json!({
            "protocolVersion": "2025-11-25",
            "capabilities": {},
            "clientInfo": { "name": "test", "version": "1" },
        }),
    );
    assert_eq!(info["result"]["protocolVersion"], "2025-11-25");
    assert_eq!(info["result"]["serverInfo"]["name"], "opencomm");
    let tools = http.rpc("tools/list", json!({}));
    let tools = tools["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 16);
    for tool in tools {
        assert_eq!(tool["outputSchema"]["type"], "object", "{tool}");
        assert_eq!(tool["inputSchema"]["type"], "object", "{tool}");
    }
    let status = http.call("get_status", json!({}));
    assert_eq!(
        status["structuredContent"]["channels"][1]["name"],
        "Director"
    );
    let resources = http.rpc("resources/list", json!({}));
    assert_eq!(
        resources["result"]["resources"].as_array().unwrap().len(),
        3
    );
    for uri in [
        "opencomm://guide",
        "opencomm://config/schema",
        "opencomm://transcript/recent",
    ] {
        let read = http.rpc("resources/read", json!({ "uri": uri }));
        let text = read["result"]["contents"][0]["text"].as_str();
        assert!(text.is_some_and(|t| t.len() > 20), "{uri}: {read}");
    }

    // The stateless protocol: no initialize, the version in the headers and in _meta.
    http.headers = vec![
        ("MCP-Protocol-Version", "2026-07-28".into()),
        ("Mcp-Method", "tools/call".into()),
        ("Mcp-Name", "get_transcript".into()),
    ];
    let reply = http.rpc(
        "tools/call",
        json!({
            "name": "get_transcript",
            "arguments": { "limit": 1 },
            "_meta": {
                "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                "io.modelcontextprotocol/clientInfo": { "name": "test", "version": "1" },
                "io.modelcontextprotocol/clientCapabilities": {},
            },
        }),
    );
    let content = &reply["result"]["structuredContent"];
    assert_eq!(content["has_more"], false, "{reply}");
    app.stop();
}

#[test]
fn strangers_are_refused() {
    let home = tempfile::tempdir().unwrap();
    let (app, port) = start(home.path());
    let ping = json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" }).to_string();
    let code = |change: &dyn Fn(&mut Http)| {
        let mut http = Http::new(&app, port);
        change(&mut http);
        http.send("POST", "/mcp", &ping).0
    };
    let header = |name, value: &str| {
        let value = value.to_owned();
        move |h: &mut Http| h.headers.push((name, value.clone()))
    };
    assert_eq!(code(&|_| {}), 200);
    assert_eq!(code(&|h| h.token = None), 401);
    assert_eq!(code(&|h| h.token = Some("wrong".into())), 401);
    assert_eq!(code(&|h| h.token.as_mut().unwrap().push('x')), 401);
    assert_eq!(code(&header("Host", &format!("evil.example:{port}"))), 403);
    assert_eq!(code(&header("Host", &format!("localhost:{port}"))), 200);
    assert_eq!(code(&header("Origin", "http://evil.example")), 403);
    assert_eq!(code(&header("Origin", "http://localhost:3000")), 403);
    let http = Http::new(&app, port);
    assert_eq!(http.send("POST", "/mcp", &"a".repeat(2_000_000)).0, 413);
    assert_eq!(http.send("GET", "/mcp", "").0, 405);
    assert_eq!(http.send("GET", "/", "").0, 404);

    let mode = |path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(app.paths.mcp_token_file()), 0o600);
    assert_eq!(mode(app.paths.socket_file().unwrap()), 0o600);
    assert_eq!(mode(app.paths.run.clone()), 0o700);

    // A new token file counts at once, and the old token ends with it.
    let new = "n".repeat(40);
    std::fs::write(app.paths.mcp_token_file(), &new).unwrap();
    assert_eq!(code(&|h| h.token = http.token.clone()), 401);
    assert_eq!(code(&|_| {}), 200);
    app.stop();
}

#[test]
fn mistakes_of_an_agent_come_back_as_readable_errors() {
    let home = tempfile::tempdir().unwrap();
    let (app, port) = start(home.path());
    let http = Http::new(&app, port);
    let before = app.status().config_revision;
    let patch = json!({ "vad": { "sensitivity": 300 }, "ui": { "font_scale": 9 } });
    let result = http.call("update_config", json!({ "patch": patch }));
    let text = error_text(&result);
    assert!(text.starts_with("invalid_config"), "{text}");
    assert!(text.contains("vad.sensitivity") && text.contains("ui.font_scale"));
    assert!(text.contains("Next step"));
    let typo = json!({ "patch": { "vad": { "sensitivty": 30 } } });
    assert!(error_text(&http.call("update_config", typo)).contains("sensitivty"));
    let stale = json!({ "patch": {}, "if_revision": 1 });
    assert!(error_text(&http.call("update_config", stale)).starts_with("conflict"));
    let start = http.call("start_capture", json!({}));
    assert!(error_text(&start).starts_with("no_input_device"));
    assert_eq!(app.status().config_revision, before);

    let dry = json!({ "patch": { "vad": { "sensitivity": 70 } }, "dry_run": true });
    let result = http.call("update_config", dry);
    assert_eq!(result["structuredContent"]["applied"], false);
    assert_eq!(result["structuredContent"]["changed"][0], "vad.sensitivity");
    assert_eq!(app.status().config_revision, before);
    app.stop();
}

#[test]
fn a_long_poll_wakes_up_and_does_not_block_others() {
    let home = tempfile::tempdir().unwrap();
    let (app, port) = start(home.path());
    app.set_up();
    let http = Http::new(&app, port);
    let query = json!({ "since_id": 0, "timeout_s": 20, "keywords_only": true });
    std::thread::scope(|scope| {
        let polls: Vec<_> = (0..20)
            .map(|_| {
                scope.spawn(|| {
                    let result = http.call("wait_for_messages", query.clone());
                    (result, Instant::now())
                })
            })
            .collect();
        std::thread::sleep(Duration::from_millis(400));
        let start = Instant::now();
        app.engine.say(channel(2), "standby para el cue 42");
        http.call("get_status", json!({}));
        assert!(start.elapsed() < Duration::from_secs(2));
        std::thread::sleep(Duration::from_millis(200));
        assert!(polls.iter().all(|p| !p.is_finished()));
        let said = Instant::now();
        app.engine.say(channel(1), "FOH, sube monitores");
        for poll in polls {
            let (result, at) = poll.join().unwrap();
            let reply = &result["structuredContent"];
            assert_eq!(reply["messages"][0]["sender"], "Stage Manager", "{result}");
            assert_eq!(reply["next_since_id"], 2);
            assert!(at - said < Duration::from_secs(2), "{:?}", at - said);
        }
    });
    let timeout = http.call("wait_for_messages", json!({ "timeout_s": 0 }));
    assert_eq!(timeout["structuredContent"]["timed_out"], true);
    app.stop();
}

#[test]
fn a_new_port_ends_pending_polls_with_an_answer() {
    let home = tempfile::tempdir().unwrap();
    let (app, old) = start(home.path());
    let new = free_port();
    let http = Http::new(&app, old);
    std::thread::scope(|scope| {
        let poll = scope.spawn(|| http.call("wait_for_messages", json!({ "timeout_s": 40 })));
        std::thread::sleep(Duration::from_millis(400));
        let start = Instant::now();
        // Over the server that must move: its answer still arrives.
        let change = json!({ "patch": { "mcp": { "port": new } } });
        let reply = http.call("update_config", change);
        assert_eq!(reply["structuredContent"]["effects"][0], "mcp_restart");
        let result = poll.join().unwrap();
        assert_eq!(result["structuredContent"]["timed_out"], true, "{result}");
        assert!(start.elapsed() < Duration::from_secs(3));
    });
    listening(&app, new);
    assert!(TcpStream::connect(("127.0.0.1", old)).is_err());
    let http = Http::new(&app, new);
    http.call("get_status", json!({}));

    app.patch(json!({ "mcp": { "enabled": false } })).unwrap();
    until("HTTP is off", || {
        app.status().mcp_http.state == McpHttpState::Disabled
    });
    assert!(TcpStream::connect(("127.0.0.1", new)).is_err());
    app.stop();
}

#[test]
fn a_busy_port_is_reported_and_tried_again() {
    let home = tempfile::tempdir().unwrap();
    let (app, _) = start(home.path());
    let squatter = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = squatter.local_addr().unwrap().port();
    app.patch(json!({ "mcp": { "port": port } })).unwrap();
    until("the busy port is reported", || {
        app.status().mcp_http.state == McpHttpState::PortBusy
    });
    let status = app.status().mcp_http;
    assert!(status.url.is_none() && status.detail.is_some());
    // The socket does not care.
    let mut client = Client::connect(&app.paths).unwrap();
    client
        .call(&Request::GetStatus, Duration::from_secs(5))
        .unwrap();
    drop(squatter);
    let waited = listening(&app, port);
    assert!(waited < Duration::from_secs(7), "{waited:?}");
    app.stop();
}

#[test]
fn read_only_agents_can_read_but_the_command_line_can_write() {
    let home = tempfile::tempdir().unwrap();
    let (app, port) = start(home.path());
    app.patch(json!({ "mcp": { "access": "read_only" } }))
        .unwrap();
    let http = Http::new(&app, port);
    assert_eq!(http.call("get_status", json!({}))["isError"], false);
    for (tool, arguments) in [
        ("stop_capture", json!({})),
        (
            "update_config",
            json!({ "patch": { "mcp": { "access": "full" } } }),
        ),
        ("launch_app", json!({})),
    ] {
        let result = http.call(tool, arguments);
        assert!(error_text(&result).starts_with("read_only"), "{tool}");
    }
    // The bridge says that it is an agent, and gets the same answer.
    let mut stream = UnixStream::connect(app.paths.socket_file().unwrap()).unwrap();
    stream
        .write_all(b"{\"client\":\"mcp\",\"request\":{\"cmd\":\"stop_capture\"}}\n")
        .unwrap();
    let mut answer = [0; 4096];
    let n = stream.read(&mut answer).unwrap();
    assert!(String::from_utf8_lossy(&answer[..n]).contains("read_only"));

    let mut client = Client::connect(&app.paths).unwrap();
    let mut update = UpdateConfig::default();
    update
        .patch
        .insert("mcp".into(), json!({ "access": "full" }));
    client
        .call(&Request::UpdateConfig(update), Duration::from_secs(5))
        .unwrap();
    assert_eq!(app.handle.config().mcp.access, McpAccess::Full);
    app.stop();
}

#[test]
fn the_socket_survives_garbage_and_a_crash() {
    let home = tempfile::tempdir().unwrap();
    let paths = AppPaths::under(home.path());
    let error = Client::connect(&paths).err().unwrap();
    assert_eq!(error.code, ErrorCode::AppNotRunning);

    let (app, _) = start(home.path());
    let path = paths.socket_file().unwrap();
    for garbage in [
        "\n",
        "{}\n",
        "{\"client\":\"cli\",\"request\":{\"cmd\":\"x\"}}\n",
    ] {
        let mut stream = UnixStream::connect(&path).unwrap();
        stream.write_all(garbage.as_bytes()).unwrap();
        let mut answer = [0; 4096];
        let n = stream.read(&mut answer).unwrap();
        let answer = String::from_utf8_lossy(&answer[..n]).into_owned();
        assert!(answer.contains("bad_request"), "{answer}");
    }
    let mut client = Client::connect(&paths).unwrap();
    for _ in 0..3 {
        let reply = client.call(&Request::GetStatus, Duration::from_secs(5));
        Status::try_from(reply.unwrap()).unwrap();
    }
    // After a timeout the late answer must not be taken for the next one.
    let wait = Request::WaitForMessages(WaitQuery {
        timeout_s: Some(1),
        ..Default::default()
    });
    let late = client.call(&wait, Duration::from_millis(100)).unwrap_err();
    assert_eq!(late.code, ErrorCode::Timeout);
    let reply = client.call(&Request::GetStatus, Duration::from_secs(5));
    Status::try_from(reply.unwrap()).unwrap();
    app.stop();

    // A crash leaves the socket file behind, and nobody listens on it.
    assert!(path.exists());
    let error = Client::connect(&paths).err().unwrap();
    assert_eq!(error.code, ErrorCode::AppNotRunning);
    let app = App::full(home.path()).unwrap();
    Client::connect(&paths)
        .unwrap()
        .call(&Request::GetStatus, Duration::from_secs(5))
        .unwrap();
    assert!(App::full(home.path()).is_err(), "only one app per home");
    app.stop();
}

#[test]
fn idle_connections_do_not_use_up_the_http_server() {
    let home = tempfile::tempdir().unwrap();
    let (app, port) = start(home.path());
    // Some send nothing, some half a request.
    let idle: Vec<_> = (0..100)
        .map(|i| {
            let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
            if i % 2 == 0 {
                stream.write_all(b"POST /mcp HTTP/1.1\r\nHost: ").unwrap();
            }
            stream
        })
        .collect();
    // Longer than a client that is refused may take to read why.
    std::thread::sleep(Duration::from_millis(1500));
    // The rest of the app is not disturbed.
    let mut client = Client::connect(&app.paths).unwrap();
    client
        .call(&Request::GetStatus, Duration::from_secs(5))
        .unwrap();
    // One more is told so at once. In the queue of the system its request could be carried out long
    // after it gave up.
    let http = Http::new(&app, port);
    let begin = Instant::now();
    let (status, text) = http.send("GET", "/mcp", "");
    assert_eq!(status, 503, "{text}");
    assert!(text.contains("nothing was done"), "{text}");
    assert!(begin.elapsed() < Duration::from_secs(2));
    // The idle ones are closed after ten seconds, and then everybody is served again.
    until("a free connection", || {
        http.send("GET", "/mcp", "").0 == 405
    });
    http.call("get_status", json!({}));
    for mut stream in idle {
        or_closed(stream.set_read_timeout(Some(Duration::from_secs(15))));
        let mut rest = Vec::new();
        // Closed, perhaps with an answer. Still open would be a timeout.
        if let Err(e) = stream.read_to_end(&mut rest) {
            assert_eq!(e.kind(), std::io::ErrorKind::ConnectionReset, "{e}");
        }
    }
    app.stop();
}

#[test]
fn a_crowd_of_long_polls_gets_one_message_without_an_error() {
    let home = tempfile::tempdir().unwrap();
    let (app, _) = start(home.path());
    app.set_up();
    let paths = &app.paths;
    std::thread::scope(|scope| {
        let polls: Vec<_> = (0..96)
            .map(|_| {
                scope.spawn(move || {
                    let wait = Request::WaitForMessages(WaitQuery {
                        since_id: Some(0),
                        timeout_s: Some(20),
                        ..Default::default()
                    });
                    let mut client = Client::connect(paths)?;
                    WaitReply::try_from(client.call(&wait, Duration::from_secs(30))?)
                })
            })
            .collect();
        std::thread::sleep(Duration::from_secs(1));
        // The command line still gets a connection, and one poll too many a clear answer.
        let mut client = Client::connect(paths).unwrap();
        client
            .call(&Request::GetStatus, Duration::from_secs(5))
            .unwrap();
        let one_more = Request::WaitForMessages(WaitQuery::default());
        let error = client.call(&one_more, Duration::from_secs(5)).unwrap_err();
        assert_eq!(error.code, ErrorCode::Busy);
        let said = Instant::now();
        app.engine.say(channel(1), "FOH, copy?");
        for poll in polls {
            let reply = poll.join().unwrap().unwrap();
            assert_eq!(reply.messages.len(), 1);
        }
        assert!(said.elapsed() < Duration::from_secs(5));
    });

    // The controller is busy for a moment, so all of them wait in front of it at the same time.
    let blocked = app.capture.calls.lock().unwrap();
    let stop = app.handle.request(Request::StopCapture);
    std::thread::scope(|scope| {
        let polls: Vec<_> = (0..90)
            .map(|_| {
                scope.spawn(move || {
                    let wait = Request::WaitForMessages(WaitQuery {
                        since_id: Some(0),
                        timeout_s: Some(5),
                        ..Default::default()
                    });
                    Client::connect(paths)?.call(&wait, Duration::from_secs(20))
                })
            })
            .collect();
        std::thread::sleep(Duration::from_secs(1));
        // There is still room for others in the queue.
        let status = app.handle.request(Request::GetStatus);
        drop(blocked);
        status.wait_blocking().unwrap();
        for poll in polls {
            poll.join().unwrap().unwrap();
        }
    });
    stop.wait_blocking().unwrap();
    app.stop();
}

#[test]
fn silent_socket_connections_do_not_lock_out_the_command_line() {
    let home = tempfile::tempdir().unwrap();
    let (app, _) = start(home.path());
    let path = app.paths.socket_file().unwrap();
    let mut silent: Vec<_> = (0..128)
        .map(|_| {
            let stream = UnixStream::connect(&path).unwrap();
            or_closed(stream.set_read_timeout(Some(Duration::from_secs(20))));
            stream
        })
        .collect();
    silent[0].write_all(b"{\"client\":").unwrap();
    // As long as the command line waits.
    let mut client = Client::connect(&app.paths).unwrap();
    client
        .call(&Request::GetStatus, Duration::from_secs(15))
        .unwrap();
    for mut stream in silent {
        assert_eq!(stream.read(&mut [0; 16]).unwrap(), 0);
    }
    app.stop();
}

/// Keeps the one thread of the server busy while `work` runs, here with a token file that gives no
/// answer to `request`, which needs a token. So the server sees nothing of `work` before it is done.
fn while_the_server_is_busy(app: &App, port: u16, request: &str, work: impl FnOnce()) {
    let file = app.paths.mcp_token_file();
    let token = std::fs::read(&file).unwrap();
    std::fs::remove_file(&file).unwrap();
    let made = Command::new("mkfifo").arg(&file).status().unwrap();
    assert!(made.success());
    let mut waiting = TcpStream::connect(("127.0.0.1", port)).unwrap();
    waiting.write_all(request.as_bytes()).unwrap();
    // This returns when the server reads the file.
    let mut blocked = File::options().write(true).open(&file).unwrap();
    work();
    drop(waiting);
    std::fs::remove_file(&file).unwrap();
    std::fs::write(&file, &token).unwrap();
    blocked.write_all(&token).unwrap();
}

#[test]
fn a_client_that_is_gone_changes_nothing() {
    let home = tempfile::tempdir().unwrap();
    let (app, port) = start(home.path());
    let mute =
        "{\"client\":\"cli\",\"request\":{\"cmd\":\"set_alerts_muted\",\"args\":{\"muted\":true}}}";
    // The server may carry out a complete request that it reads before the client leaves. So it is busy
    // until all of them are gone.
    let any =
        format!("GET /mcp HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer any\r\n\r\n");
    while_the_server_is_busy(&app, port, &any, || {
        // Complete, without the end of the line, and cut off in the middle.
        for request in [format!("{mute}\n"), mute.into(), mute[..60].into()] {
            for _ in 0..20 {
                let mut stream = UnixStream::connect(app.paths.socket_file().unwrap()).unwrap();
                stream.write_all(request.as_bytes()).unwrap();
            }
        }
    });
    // The server takes this client after them.
    let mut client = Client::connect(&app.paths).unwrap();
    client
        .call(&Request::GetStatus, Duration::from_secs(20))
        .unwrap();
    std::thread::sleep(Duration::from_millis(500));
    assert!(!app.handle.config().alerts.muted);
    // The same request of a client that waits for the answer.
    let mut stream = UnixStream::connect(app.paths.socket_file().unwrap()).unwrap();
    or_closed(stream.set_read_timeout(Some(Duration::from_secs(20))));
    stream.write_all(format!("{mute}\n").as_bytes()).unwrap();
    assert_ne!(stream.read(&mut [0; 16]).unwrap(), 0);
    assert!(app.handle.config().alerts.muted);
    app.stop();
}

#[test]
fn an_http_client_that_is_gone_changes_nothing() {
    let home = tempfile::tempdir().unwrap();
    let (app, port) = start(home.path());
    let http = Http::new(&app, port);
    let session = app.status().session.id;
    let token = http.token.as_deref().unwrap();
    let params = json!({ "name": "new_session", "arguments": {} });
    let body = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": params });
    let body = body.to_string();
    let request = format!(
        "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nAccept: application/json, text/event-stream\r\nMCP-Protocol-Version: 2025-11-25\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    // Until the server goes on, the clients are gone.
    while_the_server_is_busy(&app, port, &request, || {
        for _ in 0..20 {
            let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
            stream.write_all(request.as_bytes()).unwrap();
        }
    });
    http.call("get_status", json!({}));
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(app.status().session.id, session);
    // The same request of a client that waits for the answer.
    let reply = http.call("new_session", json!({}));
    assert_eq!(reply["isError"], false, "{reply}");
    assert_ne!(app.status().session.id, session);
    app.stop();
}

/// Sends `request` again and again without reading an answer, until the server has closed the
/// connection.
fn never_read(port: u16, request: &str) -> Duration {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    or_closed(stream.set_write_timeout(Some(Duration::from_millis(100))));
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(20) {
        match stream.write(request.as_bytes()) {
            Err(e) if !matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => break,
            _ => {}
        }
    }
    start.elapsed()
}

#[test]
fn http_clients_that_read_no_answer_lose_the_connection() {
    let home = tempfile::tempdir().unwrap();
    let (app, port) = start(home.path());
    let http = Http::new(&app, port);
    // Without the token after the first answer, so that nobody can take the places of the agents.
    let stranger = format!("GET /mcp HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n").repeat(200);
    std::thread::scope(|scope| {
        let clients: Vec<_> = (0..64)
            .map(|_| scope.spawn(|| never_read(port, &stranger)))
            .collect();
        for client in clients {
            let time = client.join().unwrap();
            assert!(time < Duration::from_secs(4), "{time:?}");
        }
    });
    http.call("get_status", json!({}));
    // With the token after 5 s without progress.
    let token = http.token.as_deref().unwrap();
    let agent = format!(
        "GET /mcp HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {token}\r\n\r\n"
    );
    let time = never_read(port, &agent.repeat(200));
    assert!((4..15).contains(&time.as_secs()), "{time:?}");
    app.stop();
}

#[test]
fn a_broken_file_does_not_stop_mute_and_only_a_person_restores_it() {
    let home = tempfile::tempdir().unwrap();
    let (app, port) = start(home.path());
    let http = Http::new(&app, port);
    let file = app.paths.config_file();
    let good = std::fs::read_to_string(&file).unwrap();
    let broken = format!("{good}[vad]\nsensitivity = 700\n");
    std::fs::write(&file, &broken).unwrap();
    until("the bad edit is reported", || {
        !app.status().config_issues.is_empty()
    });

    // For the window and the command line, but an agent does not go around the edit of a person.
    let mute = Request::SetAlertsMuted(SetAlertsMuted { muted: true });
    let mut client = Client::connect(&app.paths).unwrap();
    let reply = client.call(&mute, Duration::from_secs(5)).unwrap();
    let reply = UpdateReply::try_from(reply).unwrap();
    assert!(reply.applied && reply.warnings.iter().any(|w| w.contains("not saved yet")));
    assert!(app.handle.config().alerts.muted);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), broken);

    // Neither over the bridge nor with a tool, whatever `mcp.access` says.
    let mut stream = UnixStream::connect(app.paths.socket_file().unwrap()).unwrap();
    stream
        .write_all(b"{\"client\":\"mcp\",\"request\":{\"cmd\":\"restore_config_file\"}}\n")
        .unwrap();
    let mut answer = [0; 4096];
    let n = stream.read(&mut answer).unwrap();
    let answer = String::from_utf8_lossy(&answer[..n]).into_owned();
    assert!(answer.contains("read_only"), "{answer}");
    let tools = http.rpc("tools/list", json!({})).to_string();
    assert!(!tools.contains("restore_config"));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), broken);

    let restore = Request::RestoreConfigFile;
    let reply = client.call(&restore, Duration::from_secs(5)).unwrap();
    let backup = UpdateReply::try_from(reply).unwrap().backup.unwrap();
    assert_eq!(std::fs::read_to_string(backup).unwrap(), broken);
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(text.contains("muted = true") && !text.contains("700"));
    assert!(app.status().config_issues.is_empty());
    app.stop();
}

/// A person locks the agents out and makes a mistake in the same edit. With this option an agent could
/// write the old settings over it, and nobody would see that the lock is gone.
#[test]
fn an_agent_cannot_write_over_a_broken_file() {
    let home = tempfile::tempdir().unwrap();
    let (app, port) = start(home.path());
    let http = Http::new(&app, port);
    let file = app.paths.config_file();
    let good = std::fs::read_to_string(&file).unwrap();
    let broken = format!("{good}access = \"read_only\"\n[vad]\nsensitivity = 700\n");
    std::fs::write(&file, &broken).unwrap();
    until("the bad edit is reported", || {
        !app.status().config_issues.is_empty()
    });
    let backups = || {
        let files = std::fs::read_dir(&app.paths.config_dir).unwrap();
        let names = files.map(|f| f.unwrap().file_name().into_string().unwrap());
        names.filter(|n| n.contains(".bak")).count()
    };
    let before = (app.status().config_revision, backups());
    let unchanged = |what: &str| {
        assert_eq!(std::fs::read_to_string(&file).unwrap(), broken, "{what}");
        assert_eq!((app.status().config_revision, backups()), before, "{what}");
    };
    let asks_the_user = |text: &str, code: &str| {
        assert!(text.contains(code), "{text}");
        assert!(text.contains("ask the user"), "{text}");
        assert!(text.contains("opencomm config restore"), "{text}");
    };
    for arguments in [
        json!({ "patch": {}, "replace_invalid_file": true }),
        json!({ "patch": { "mcp": { "access": "full" } }, "replace_invalid_file": true }),
        json!({ "patch": { "vad": { "sensitivity": 60 } }, "replace_invalid_file": true }),
        json!({ "patch": {}, "replace_invalid_file": true, "dry_run": true }),
    ] {
        let result = http.call("update_config", arguments.clone());
        asks_the_user(error_text(&result), "read_only");
        unchanged(&arguments.to_string());
        // The bridge sends the same over the socket.
        let call =
            json!({ "client": "mcp", "request": { "cmd": "update_config", "args": arguments } });
        let mut stream = UnixStream::connect(app.paths.socket_file().unwrap()).unwrap();
        stream.write_all(format!("{call}\n").as_bytes()).unwrap();
        let mut answer = [0; 4096];
        let n = stream.read(&mut answer).unwrap();
        asks_the_user(&String::from_utf8_lossy(&answer[..n]), "read_only");
        unchanged("over the bridge");
    }
    // Without the option the error does not offer it.
    let result = http.call("update_config", json!({ "patch": {} }));
    asks_the_user(error_text(&result), "config_file_invalid");
    assert!(!error_text(&result).contains("replace_invalid_file"));
    unchanged("without the option");

    // A person may, on the command line and in the window.
    let mut client = Client::connect(&app.paths).unwrap();
    let mut update = UpdateConfig {
        replace_invalid_file: true,
        ..Default::default()
    };
    update
        .patch
        .insert("vad".into(), json!({ "sensitivity": 60 }));
    let reply = client
        .call(&Request::UpdateConfig(update), Duration::from_secs(5))
        .unwrap();
    assert!(UpdateReply::try_from(reply).unwrap().applied);
    std::fs::write(&file, broken.replace("700", "800")).unwrap();
    until("the next bad edit is reported", || {
        !app.status().config_issues.is_empty()
    });
    let reply = app.handle.request(Request::RestoreConfigFile);
    UpdateReply::try_from(reply.wait_blocking().unwrap()).unwrap();
    assert!(app.status().config_issues.is_empty());

    // With a valid file the option was without effect, but it is refused all the same.
    let arguments = json!({ "patch": {}, "replace_invalid_file": true });
    let result = http.call("update_config", arguments);
    assert!(error_text(&result).starts_with("read_only"));
    app.stop();
}

/// Nobody has a copy of the settings, so the defaults must not replace what the user wrote.
#[test]
fn nobody_writes_the_defaults_over_a_broken_file() {
    let home = tempfile::tempdir().unwrap();
    let paths = AppPaths::under(home.path());
    paths.create().unwrap();
    let port = free_port();
    let broken = format!("[mcp]\nport = {port}\n[vad]\nsensitivity = 700\n");
    std::fs::write(paths.config_file(), &broken).unwrap();
    // The controller without HTTP: its port would be the default one.
    let app = App::controller(home.path());
    assert!(app.status().config_only_defaults);
    for request in [
        Request::RestoreConfigFile,
        Request::UpdateConfig(UpdateConfig {
            replace_invalid_file: true,
            ..Default::default()
        }),
    ] {
        let error = app.ask(request).unwrap_err();
        assert_eq!(error.code, ErrorCode::ConfigFileInvalid);
        assert_eq!(error.issues[0].path, "vad.sensitivity");
        assert!(error.hint.unwrap().contains("by hand"));
    }
    assert_eq!(
        std::fs::read_to_string(paths.config_file()).unwrap(),
        broken
    );
    app.stop();
}

#[test]
fn an_agent_learns_that_no_channel_is_on() {
    let home = tempfile::tempdir().unwrap();
    let (app, port) = start(home.path());
    app.set_up();
    let http = Http::new(&app, port);
    http.call("start_capture", json!({}));
    until("capture runs", || app.status().last_message_id == 1);
    let switch = |on: bool| {
        let channels = json!([{ "index": 1, "enabled": on }, { "index": 2, "enabled": false }]);
        let result = http.call("set_input", json!({ "channels": channels }));
        assert_eq!(result["isError"], false, "{result}");
    };
    let mut since = 1;
    // Without a filter, and with the one of the guide for whoever follows single channels.
    let guide = json!(["Stage Manager", "OpenComm"]);
    for (on, marker, channels) in [
        (false, "no_channel_on", json!([])),
        (true, "channel_on", guide),
    ] {
        std::thread::scope(|scope| {
            let wait = json!({ "since_id": since, "timeout_s": 20, "channels": channels });
            let poll = scope.spawn(|| http.call("wait_for_messages", wait));
            std::thread::sleep(Duration::from_millis(300));
            switch(on);
            let reply = poll.join().unwrap()["structuredContent"].clone();
            assert_eq!(reply["messages"][0]["marker"], marker, "{reply}");
            assert_eq!(reply["messages"].as_array().unwrap().len(), 1);
            since = reply["next_since_id"].as_u64().unwrap();
        });
    }
    app.stop();
}

#[test]
fn a_wrong_channel_name_gives_a_warning() {
    let home = tempfile::tempdir().unwrap();
    let (app, port) = start(home.path());
    app.set_up();
    let http = Http::new(&app, port);
    app.engine.say(channel(1), "FOH, copy?");
    until("the message", || app.status().last_message_id == 1);
    for (name, wrong) in [
        ("Stage Manger", true),
        ("stage manager", false),
        ("OpenComm", false),
    ] {
        for (tool, arguments) in [
            ("get_transcript", json!({ "channels": [name] })),
            (
                "wait_for_messages",
                json!({ "channels": [name], "timeout_s": 0 }),
            ),
        ] {
            let result = http.call(tool, arguments);
            assert_eq!(result["isError"], false, "{result}");
            let warnings = result["structuredContent"]["warnings"].to_string();
            assert_eq!(warnings.contains(name), wrong, "{tool} {name}: {warnings}");
        }
    }
    // Its old messages keep the name, so it is no mistake to ask for it. But nothing new comes under it.
    let rename = json!({ "channels": [{ "index": 1, "name": "SM" }] });
    http.call("set_input", rename);
    let result = http.call("get_transcript", json!({ "channels": ["Stage Manager"] }));
    let reply = &result["structuredContent"];
    assert!(reply["warnings"].is_null(), "{reply}");
    assert_eq!(reply["messages"].as_array().unwrap().len(), 1);
    let old = json!({ "channels": ["Stage Manager"], "timeout_s": 0 });
    let reply = http.call("wait_for_messages", old)["structuredContent"].clone();
    let warnings = reply["warnings"].to_string();
    assert!(warnings.contains("Stage Manager"), "{reply}");
    app.stop();
}

/// An agent that waits for what cannot come takes a missed call for a quiet show.
#[test]
fn filters_that_match_no_speech_give_a_warning() {
    let home = tempfile::tempdir().unwrap();
    let (app, port) = start(home.path());
    app.set_up();
    app.patch(json!({ "alerts": { "keywords": ["Q42"] } }))
        .unwrap();
    let http = Http::new(&app, port);
    app.engine.say(channel(1), "FOH, standby cue 42");
    until("the message", || app.status().last_message_id == 1);
    let ask = |tool: &str, mut arguments: Value| {
        if tool == "wait_for_messages" {
            arguments["timeout_s"] = 0.into();
        }
        let result = http.call(tool, arguments);
        assert_eq!(result["isError"], false, "{result}");
        let reply = result["structuredContent"].clone();
        let found = reply["messages"].as_array().unwrap().len();
        (found, reply["warnings"].to_string())
    };
    for tool in ["get_transcript", "wait_for_messages"] {
        let keywords = |channels: Value| {
            let arguments = json!({ "since_id": 0, "keywords_only": true, "channels": channels });
            ask(tool, arguments)
        };
        let (found, warnings) = keywords(json!(["OpenComm"]));
        assert!(
            found == 0 && warnings.contains("keywords_only"),
            "{warnings}"
        );
        for channels in [json!([]), json!(["OpenComm", 1]), json!(["Stage Manager"])] {
            assert_eq!(keywords(channels), (1, "null".into()));
        }
        let system = json!({ "since_id": 0, "channels": ["OpenComm"] });
        assert_eq!(ask(tool, system).1, "null");
    }
    let number = json!({ "since_id": 0, "channels": [1, 99] });
    assert_eq!(ask("get_transcript", number.clone()), (1, "null".into()));
    let (found, warnings) = ask("wait_for_messages", number);
    assert!(found == 1 && warnings.contains("99"), "{warnings}");
    app.stop();
}

#[test]
fn an_agent_sees_which_message_is_late() {
    let home = tempfile::tempdir().unwrap();
    let (app, port) = start(home.path());
    app.set_up();
    let http = Http::new(&app, port);
    app.engine.say(channel(1), "standby");
    app.engine.say_after(channel(1), "go", 9000);
    until("the messages", || app.status().last_message_id == 2);
    for (tool, arguments) in [
        ("get_transcript", json!({})),
        (
            "wait_for_messages",
            json!({ "since_id": 0, "timeout_s": 0 }),
        ),
    ] {
        let messages = http.call(tool, arguments)["structuredContent"]["messages"].clone();
        assert!(messages[0].get("late").is_none(), "{messages}");
        assert_eq!(messages[1]["late"], true, "{messages}");
    }
    app.stop();
}

#[test]
fn an_agent_cannot_change_its_own_limits() {
    let home = tempfile::tempdir().unwrap();
    let (app, port) = start(home.path());
    let http = Http::new(&app, port);
    let before = app.status().config_revision;
    for patch in [
        json!({ "mcp": { "require_token": false } }),
        json!({ "mcp": { "access": "read_only" }, "vad": { "sensitivity": 70 } }),
        json!({ "mcp": { "enabled": false, "port": free_port() } }),
    ] {
        let result = http.call("update_config", json!({ "patch": patch }));
        let text = error_text(&result);
        assert!(text.starts_with("read_only"), "{text}");
        assert!(text.contains("nothing was changed") && text.contains("opencomm config set"));
        assert_eq!(app.status().config_revision, before);
    }
    app.stop();

    // The port is allowed, also inside a larger patch, and the bridge has the same rule.
    let home = tempfile::tempdir().unwrap();
    let (app, port) = start(home.path());
    let new = free_port();
    let patch = json!({ "mcp": { "port": new }, "vad": { "sensitivity": 70 } });
    let result = Http::new(&app, port).call("update_config", json!({ "patch": patch }));
    assert_eq!(result["structuredContent"]["applied"], true, "{result}");
    listening(&app, new);
    let mut stream = UnixStream::connect(app.paths.socket_file().unwrap()).unwrap();
    stream
        .write_all(b"{\"client\":\"mcp\",\"request\":{\"cmd\":\"update_config\",\"args\":{\"patch\":{\"mcp\":{\"enabled\":false}}}}}\n")
        .unwrap();
    let mut answer = [0; 4096];
    let n = stream.read(&mut answer).unwrap();
    let answer = String::from_utf8_lossy(&answer[..n]).into_owned();
    assert!(answer.contains("read_only"), "{answer}");
    app.stop();
}

#[test]
fn a_socket_path_that_is_too_long_is_reported() {
    let home = tempfile::tempdir().unwrap();
    let long = home.path().join("x".repeat(100));
    let paths = AppPaths::under(&long);
    paths.create().unwrap();
    let text = "[mcp]\nenabled = false\n";
    std::fs::write(paths.config_file(), text).unwrap();
    let app = App::full(&long).unwrap();
    until("the problem is reported", || {
        let error = app.status().last_error;
        error.is_some_and(|e| e.message.contains("command line"))
    });
    app.stop();
}

#[test]
fn an_edit_by_hand_is_applied_and_a_bad_one_is_not() {
    let home = tempfile::tempdir().unwrap();
    let (app, port) = start(home.path());
    let file = app.paths.config_file();
    let sensitivity = || app.handle.config().vad.sensitivity;
    let text =
        |value: u32| format!("# my show\n[mcp]\nport = {port}\n[vad]\nsensitivity = {value}\n");

    std::fs::write(&file, text(70)).unwrap();
    let in_place = until("an edit in place", || sensitivity() == 70);
    // The way of vim and VS Code.
    let temporary = app.paths.config_dir.join("config.toml.swp");
    std::fs::write(&temporary, text(80)).unwrap();
    std::fs::rename(&temporary, &file).unwrap();
    let replaced = until("a replaced file", || sensitivity() == 80);
    println!("in place {in_place:?}, replaced {replaced:?}");

    let revision = app.status().config_revision;
    std::fs::write(&file, text(700)).unwrap();
    until("the bad edit is reported", || {
        !app.status().config_issues.is_empty()
    });
    let issue = app.status().config_issues.remove(0);
    assert_eq!(
        (issue.path.as_str(), issue.line),
        ("vad.sensitivity", Some(5))
    );
    assert_eq!(sensitivity(), 80);
    assert_eq!(app.status().config_revision, revision);

    // An agent does not write over the unfinished edit of a person.
    let error = app
        .patch(json!({ "ui": { "font_scale": 2.0 } }))
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::ConfigFileInvalid);
    assert!(std::fs::read_to_string(&file).unwrap().contains("700"));

    // A restart with the bad file uses the last good one.
    app.stop();
    let app = App::full(home.path()).unwrap();
    assert_eq!(app.handle.config().vad.sensitivity, 80);
    assert!(!app.status().config_issues.is_empty());

    std::fs::write(&file, text(60)).unwrap();
    until("the corrected file", || {
        app.status().config_issues.is_empty()
    });
    assert_eq!(app.handle.config().vad.sensitivity, 60);

    // Changes by the app itself cause no second change, and keep the comment.
    let events = app.handle.subscribe();
    app.patch(json!({ "ui": { "font_scale": 2.0 } })).unwrap();
    std::thread::sleep(Duration::from_millis(600));
    let changes = std::iter::from_fn(|| events.try_recv().ok())
        .filter(|e| matches!(e, opencomm_core::events::AppEvent::ConfigChanged { .. }));
    assert_eq!(changes.count(), 1);
    assert!(
        std::fs::read_to_string(&file)
            .unwrap()
            .contains("# my show")
    );
    assert_ne!(*app.handle.config(), Config::default());
    app.stop();
}

/// As much of JSON Schema as the output schemas of the tools use. An unknown keyword is an error, so
/// that nothing passes unseen.
fn validate(root: &Value, schema: &Value, value: &Value, path: &str) -> Result<(), String> {
    let Some(schema) = schema.as_object() else {
        return Ok(());
    };
    let wrong = |what: &str| Err(format!("{path}: {what}: {value}"));
    let is = |name: &str| match name {
        "null" => value.is_null(),
        "boolean" => value.is_boolean(),
        "string" => value.is_string(),
        "array" => value.is_array(),
        "object" => value.is_object(),
        "integer" => value.is_i64() || value.is_u64(),
        "number" => value.is_number(),
        _ => false,
    };
    let any = |list: &Value| {
        let mut list = list.as_array().unwrap().iter();
        list.any(|s| validate(root, s, value, path).is_ok())
    };
    for (key, rule) in schema {
        match key.as_str() {
            "$ref" => {
                let at = rule.as_str().unwrap().trim_start_matches('#');
                validate(root, root.pointer(at).unwrap(), value, path)?;
            }
            "type" => {
                let fits = match rule {
                    Value::Array(names) => names.iter().any(|n| is(n.as_str().unwrap())),
                    name => is(name.as_str().unwrap()),
                };
                if !fits {
                    return wrong(&format!("not {rule}"));
                }
            }
            "enum" if !rule.as_array().unwrap().contains(value) => return wrong("not in enum"),
            "const" if rule != value => return wrong("not the constant"),
            "anyOf" | "oneOf" if !any(rule) => return wrong("fits nothing"),
            "allOf" => {
                for part in rule.as_array().unwrap() {
                    validate(root, part, value, path)?;
                }
            }
            "minimum" if value.as_f64() < rule.as_f64() => return wrong("too small"),
            "maximum" if value.as_f64().is_some_and(|v| Some(v) > rule.as_f64()) => {
                return wrong("too large");
            }
            "required" => {
                for name in rule.as_array().unwrap() {
                    if value.get(name.as_str().unwrap()).is_none() {
                        return wrong(&format!("{name} is missing"));
                    }
                }
            }
            "properties" => {
                for (name, part) in rule.as_object().unwrap() {
                    if let Some(value) = value.get(name) {
                        validate(root, part, value, &format!("{path}.{name}"))?;
                    }
                }
            }
            "additionalProperties" if *rule == json!(true) => {}
            "items" => {
                for (i, value) in value.as_array().into_iter().flatten().enumerate() {
                    validate(root, rule, value, &format!("{path}[{i}]"))?;
                }
            }
            "enum" | "const" | "anyOf" | "oneOf" | "minimum" | "maximum" | "$schema" | "$defs"
            | "title" | "description" | "default" | "format" | "examples" => {}
            other => return Err(format!("{path}: this test does not know {other}")),
        }
    }
    Ok(())
}

#[test]
fn the_answers_fit_the_schemas_that_the_tools_promise() {
    let home = tempfile::tempdir().unwrap();
    let (app, port) = start(home.path());
    let http = Http::new(&app, port);
    app.set_up();
    app.ask(Request::StartCapture).unwrap();
    app.capture.send(CaptureEvent::AudioLost {
        cause: LossCause::Paused,
        lost_ms: 1200,
        at: chrono::Utc::now(),
    });
    app.engine.drop_speech(channel(1), DropReason::TooLate);
    app.engine.say(channel(1), "FOH, sube monitores");
    app.engine.say_unclear(channel(2), "");
    app.capture.get_stuck();
    until("all messages", || app.status().last_message_id == 5);

    let tools = http.rpc("tools/list", json!({}));
    let tools = tools["result"]["tools"].as_array().unwrap();
    for (name, arguments) in [
        ("get_status", json!({})),
        ("get_transcript", json!({ "since_id": 0 })),
        ("get_transcript", json!({ "since_id": 900 })),
        ("wait_for_messages", json!({ "since_id": 0 })),
        ("wait_for_messages", json!({ "timeout_s": 0 })),
        ("wait_for_messages", json!({ "since_id": 900 })),
        (
            "update_config",
            json!({ "patch": { "input": { "device": null } } }),
        ),
    ] {
        let tool = tools.iter().find(|t| t["name"] == name).unwrap();
        let schema = &tool["outputSchema"];
        let answer = http.call(name, arguments);
        let answer = &answer["structuredContent"];
        assert!(answer.is_object(), "{name}: {answer}");
        validate(schema, schema, answer, name).unwrap();
    }
    app.stop();
}
