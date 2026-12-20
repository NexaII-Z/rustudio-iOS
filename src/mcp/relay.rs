//! A public HTTPS address for this window's MCP port, through a small relay
//! that runs on the person's own Cloudflare account (relay_worker.js, put
//! there by relay_deploy.py). Clients on the internet (claude.ai's custom
//! connectors, the Claude phone app) can't reach 127.0.0.1 on a phone, and an
//! iPhone can't run cloudflared or ngrok beside rustudio; an outgoing
//! WebSocket is all it needs.
//!
//! RuStudio connects to `wss://<relay>/_agent` with the relay key. The relay
//! turns each public request to `/mcp/<secret>` into a text message down that
//! socket; this file runs it against the local MCP server (server.rs, which
//! checks the secret) and sends the answer back, in chunks of at most
//! [`CHUNK`] characters. The relay stores nothing. It runs on the person's
//! account, not a third party's.
//!
//! Messages (JSON text): relay to RuStudio
//! `{"t":"req","id","method","path","headers":{...},"body":"..."}`; RuStudio to
//! the relay, one or more `{"t":"res","id","chunk":"...","last":bool}` (the
//! first also has `"status"` and `"headers"`). A `"ping"` text every 25 s keeps
//! the socket up (the relay answers `"pong"`).

use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value as J};
use tungstenite::client::IntoClientRequest;
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{Message, WebSocket};

/// Characters per response message (a WebSocket message through the relay
/// stays well under its size limit; UTF-8 is at most 4 bytes a character).
const CHUNK: usize = 100_000;
/// How long a local call may take (a tool can wait minutes for Play or a load).
const LOCAL_TIMEOUT: Duration = Duration::from_secs(25 * 60);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    /// Connecting.
    Starting,
    /// Connected: the relay passes requests on.
    Up,
    /// Not connected, and why (it tries again by itself).
    Failed(String),
}

pub struct Relay {
    pub state: Arc<Mutex<State>>,
    stop: Arc<AtomicBool>,
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}

impl Relay {
    /// Connects to the relay at `base` (`https://x.workers.dev`) with `key`, on
    /// a background thread, and serves requests to `127.0.0.1:local_port`.
    pub fn start(base: String, key: String, local_port: u16) -> Relay {
        let state = Arc::new(Mutex::new(State::Starting));
        let stop = Arc::new(AtomicBool::new(false));
        let (state2, stop2) = (state.clone(), stop.clone());
        let spawned = std::thread::Builder::new().name("mcp-relay".into()).spawn(move || run(&base, &key, local_port, &state2, &stop2));
        if let Err(e) = spawned {
            *state.lock().unwrap() = State::Failed(format!("couldn't start the relay thread: {e}"));
        }
        Relay { state, stop }
    }

    pub fn state(&self) -> State {
        self.state.lock().map(|s| s.clone()).unwrap_or(State::Starting)
    }
}

fn run(base: &str, key: &str, local_port: u16, state: &Arc<Mutex<State>>, stop: &Arc<AtomicBool>) {
    let mut wait = 2u64;
    while !stop.load(Ordering::Acquire) {
        match session(base, key, local_port, state, stop) {
            Ok(()) => return,
            Err(e) => {
                *state.lock().unwrap() = State::Failed(e);
                for _ in 0..wait * 10 {
                    if stop.load(Ordering::Acquire) {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
                wait = (wait * 2).min(30);
                *state.lock().unwrap() = State::Starting;
            }
        }
    }
}

type Socket = WebSocket<MaybeTlsStream<TcpStream>>;

fn set_timeout(ws: &mut Socket, d: Duration) {
    match ws.get_mut() {
        MaybeTlsStream::Plain(s) => {
            let _ = s.set_read_timeout(Some(d));
        }
        MaybeTlsStream::Rustls(s) => {
            let _ = s.sock.set_read_timeout(Some(d));
        }
        _ => {}
    }
}

/// One connection's life: Ok when stopped, Err(why) when it dropped.
fn session(base: &str, key: &str, local_port: u16, state: &Arc<Mutex<State>>, stop: &Arc<AtomicBool>) -> Result<(), String> {
    let url = if let Some(rest) = base.strip_prefix("https://") {
        format!("wss://{rest}/_agent")
    } else if let Some(rest) = base.strip_prefix("http://") {
        format!("ws://{rest}/_agent")
    } else {
        return Err("the public address must start with https://".into());
    };
    let mut request = url.as_str().into_client_request().map_err(|e| format!("bad relay address: {e}"))?;
    let auth = tungstenite::http::HeaderValue::from_str(&format!("Bearer {key}")).map_err(|_| "the relay key has odd characters".to_string())?;
    request.headers_mut().insert("Authorization", auth);
    let (mut ws, _) = tungstenite::connect(request).map_err(|e| match e {
        tungstenite::Error::Http(r) => match r.status().as_u16() {
            403 => "the relay refused the key: run the deploy script again with the key shown here".to_string(),
            404 | 530 | 1042 => format!("the relay isn't there (HTTP {}): check the address, or run the deploy script", r.status().as_u16()),
            s => format!("the relay answered HTTP {s}"),
        },
        e => format!("couldn't reach the relay: {e}"),
    })?;
    set_timeout(&mut ws, Duration::from_millis(100));
    *state.lock().unwrap() = State::Up;
    log::info!("MCP relay connected: {base}");

    let (tx, rx) = channel::<String>();
    let mut last_ping = Instant::now();
    loop {
        if stop.load(Ordering::Acquire) {
            let _ = ws.close(None);
            return Ok(());
        }
        while let Ok(text) = rx.try_recv() {
            ws.send(Message::text(text)).map_err(|e| format!("the relay connection dropped: {e}"))?;
        }
        if last_ping.elapsed() > Duration::from_secs(25) {
            ws.send(Message::text("ping")).map_err(|e| format!("the relay connection dropped: {e}"))?;
            last_ping = Instant::now();
        }
        match ws.read() {
            Ok(Message::Text(t)) => serve(t.as_str(), &tx, local_port),
            Ok(Message::Close(_)) => return Err("the relay closed the connection (another RuStudio took it?)".into()),
            Ok(_) => {}
            Err(tungstenite::Error::Io(e)) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
            Err(e) => return Err(format!("the relay connection dropped: {e}")),
        }
    }
}

/// Runs a relayed request on its own thread; the answer goes to `tx`.
fn serve(text: &str, tx: &Sender<String>, local_port: u16) {
    let Ok(v) = serde_json::from_str::<J>(text) else { return };
    if v["t"] != "req" {
        return;
    }
    let id = v["id"].as_str().unwrap_or("").to_string();
    let method = v["method"].as_str().unwrap_or("POST").to_string();
    let path = v["path"].as_str().unwrap_or("/").to_string();
    let headers = v["headers"].clone();
    let body = v["body"].as_str().unwrap_or("").to_string();
    let tx = tx.clone();
    let _ = std::thread::Builder::new().name("mcp-relay-call".into()).spawn(move || {
        let (status, headers, body) = local_request(local_port, &method, &path, &headers, &body)
            .unwrap_or_else(|e| (502, json!({ "content-type": "text/plain" }), format!("rustudio: {e}")));
        for m in response_messages(&id, status, headers, &body) {
            let _ = tx.send(m);
        }
    });
}

/// The `res` messages for an answer.
fn response_messages(id: &str, status: u16, headers: J, body: &str) -> Vec<String> {
    let chars: Vec<char> = body.chars().collect();
    let mut chunks: Vec<String> = chars.chunks(CHUNK).map(|c| c.iter().collect()).collect();
    if chunks.is_empty() {
        chunks.push(String::new());
    }
    let n = chunks.len();
    chunks
        .into_iter()
        .enumerate()
        .map(|(i, chunk)| {
            let mut m = json!({ "t": "res", "id": id, "chunk": chunk, "last": i + 1 == n });
            if i == 0 {
                m["status"] = json!(status);
                m["headers"] = headers.clone();
            }
            m.to_string()
        })
        .collect()
}

/// One HTTP request to the local MCP server: (status, the headers worth
/// passing on, body).
fn local_request(port: u16, method: &str, path: &str, headers: &J, body: &str) -> Result<(u16, J, String), String> {
    if !path.starts_with('/') || path.contains(['\r', '\n', ' ']) || !method.chars().all(|c| c.is_ascii_uppercase()) {
        return Err("odd request".into());
    }
    let mut s = TcpStream::connect(("127.0.0.1", port)).map_err(|e| format!("the local MCP server isn't answering: {e}"))?;
    let _ = s.set_read_timeout(Some(LOCAL_TIMEOUT));
    let mut head = format!("{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Length: {}\r\n", body.len());
    if let Some(map) = headers.as_object() {
        for (k, v) in map {
            let Some(v) = v.as_str() else { continue };
            let k = k.to_ascii_lowercase();
            if matches!(k.as_str(), "content-length" | "host" | "connection" | "transfer-encoding") || k.contains(['\r', '\n', ':', ' ']) || v.contains(['\r', '\n']) {
                continue;
            }
            head += &format!("{k}: {v}\r\n");
        }
    }
    head += "\r\n";
    s.write_all(head.as_bytes()).map_err(|e| e.to_string())?;
    s.write_all(body.as_bytes()).map_err(|e| e.to_string())?;
    let mut raw = Vec::new();
    s.read_to_end(&mut raw).map_err(|e| e.to_string())?;
    parse_response(&raw)
}

fn parse_response(raw: &[u8]) -> Result<(u16, J, String), String> {
    let split = raw.windows(4).position(|w| w == b"\r\n\r\n").ok_or("the local MCP server's answer was cut off")?;
    let head = String::from_utf8_lossy(&raw[..split]);
    let mut lines = head.lines();
    let status = lines
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|c| c.parse::<u16>().ok())
        .ok_or("the local MCP server's answer had no status")?;
    let mut headers = serde_json::Map::new();
    for l in lines {
        if let Some((k, v)) = l.split_once(':') {
            let k = k.trim().to_ascii_lowercase();
            if matches!(k.as_str(), "content-type" | "mcp-session-id" | "www-authenticate") {
                headers.insert(k, json!(v.trim()));
            }
        }
    }
    let body = String::from_utf8_lossy(&raw[split + 4..]).into_owned();
    Ok((status, J::Object(headers), body))
}

/// `https://host` from what a person typed (a scheme is added, the path and
/// trailing slashes dropped).
pub fn normalize_public(s: &str) -> Option<String> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    let s = if s.contains("://") { s.to_string() } else { format!("https://{s}") };
    let (scheme, rest) = s.split_once("://")?;
    let host = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    if host.is_empty() || !matches!(scheme, "https" | "http") {
        return None;
    }
    Some(format!("{scheme}://{host}"))
}

/// The Python script that deploys the relay with `key` (relay_deploy.py with
/// the key and relay_worker.js filled in).
pub fn deploy_script(key: &str) -> String {
    include_str!("relay_deploy.py").replace("__WORKER_JS__", include_str!("relay_worker.js")).replace("__AGENT_KEY__", key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_addresses_are_normalized() {
        assert_eq!(normalize_public(" my-box.example.com/ "), Some("https://my-box.example.com".into()));
        assert_eq!(normalize_public("https://a.workers.dev/mcp/abc?x=1"), Some("https://a.workers.dev".into()));
        assert_eq!(normalize_public(""), None);
        assert_eq!(normalize_public("ftp://x"), None);
    }

    #[test]
    fn answers_are_chunked_and_the_first_carries_the_status() {
        let body: String = "é".repeat(CHUNK * 2 + 5);
        let msgs = response_messages("a", 200, json!({ "content-type": "application/json" }), &body);
        assert_eq!(msgs.len(), 3);
        let first: J = serde_json::from_str(&msgs[0]).unwrap();
        let last: J = serde_json::from_str(&msgs[2]).unwrap();
        assert_eq!(first["status"], 200);
        assert_eq!(first["last"], false);
        assert!(last.get("status").is_none());
        assert_eq!(last["last"], true);
        let all: String = msgs.iter().map(|m| serde_json::from_str::<J>(m).unwrap()["chunk"].as_str().unwrap().to_string()).collect();
        assert_eq!(all, body);
        // An empty answer is still one message.
        assert_eq!(response_messages("b", 202, json!({}), "").len(), 1);
    }

    #[test]
    fn local_answers_are_parsed() {
        let raw = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nContent-Type: application/json\r\nMcp-Session-Id: abc\r\n\r\n{}";
        let (status, headers, body) = parse_response(raw).unwrap();
        assert_eq!(status, 200);
        assert_eq!(headers["content-type"], "application/json");
        assert_eq!(headers["mcp-session-id"], "abc");
        assert_eq!(body, "{}");
        assert!(parse_response(b"HTTP/1.1 200").is_err());
    }

    #[test]
    fn the_deploy_script_has_the_key_and_the_worker() {
        let s = deploy_script("abc123");
        assert!(s.contains("AGENT_KEY = \"abc123\""));
        assert!(s.contains("export class Relay"));
        assert!(!s.contains("__AGENT_KEY__") && !s.contains("__WORKER_JS__"));
    }
}
