//! MCP over HTTP, the Unix socket and the config watcher, with real sockets and files.

mod support;

use opencomm_control::Client;
use opencomm_core::{
    api::{ErrorCode, Request, UpdateConfig, WaitQuery},
    backend::AppBackend,
    config::{Config, McpAccess},
    paths::AppPaths,
    status::{McpHttpState, Status},
};
use serde_json::{Value, json};
use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    os::unix::{fs::PermissionsExt, net::UnixStream},
    path::Path,
    time::{Duration, Instant},
};
use support::{App, channel, until};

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
        stream
            .set_read_timeout(Some(Duration::from_secs(60)))
            .unwrap();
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
