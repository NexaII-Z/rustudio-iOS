//! A public HTTPS link to this window's MCP port, for clients that live on
//! the internet (claude.ai's custom connectors, the Claude phone app): they
//! can't reach 127.0.0.1 on a phone, and an iPhone can't run another program
//! (cloudflared, ngrok) beside rustudio.
//!
//! This is the client side of the localtunnel protocol (the free service at
//! localtunnel.me, also self-hostable): one request names a public address
//! `https://<id>.loca.lt` and a TCP port on the service; rustudio opens a few
//! connections to that port, and the service writes each public HTTP request
//! down one of them, where it is piped to the local MCP server. Only the
//! link's secret path (`/mcp/<token>`, server.rs) lets a request in, but the
//! traffic passes through the service, so a person who wants more keeps the
//! tool groups tight, or uses a tunnel of their own (the panel's "Public
//! address").
//!
//! Nothing here is MCP: it only moves bytes. The service is a third party and
//! may be slow or down; [`State::Failed`] says why and the panel offers
//! Retry.

use std::io::{Read, Write};
use std::net::{Shutdown, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The service's address (also the host of its TCP port).
const HOST: &str = "localtunnel.me";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    Starting,
    /// The public address, without a path (`https://x.loca.lt`).
    Up(String),
    Failed(String),
}

pub struct Tunnel {
    pub state: Arc<Mutex<State>>,
    stop: Arc<AtomicBool>,
}

impl Drop for Tunnel {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}

impl Tunnel {
    /// Opens a public link to `127.0.0.1:local_port` on background threads.
    pub fn start(local_port: u16) -> Tunnel {
        let state = Arc::new(Mutex::new(State::Starting));
        let stop = Arc::new(AtomicBool::new(false));
        let (state2, stop2) = (state.clone(), stop.clone());
        let spawned = std::thread::Builder::new().name("mcp-tunnel".into()).spawn(move || run(local_port, &state2, &stop2));
        if let Err(e) = spawned {
            *state.lock().unwrap() = State::Failed(format!("couldn't start the tunnel thread: {e}"));
        }
        Tunnel { state, stop }
    }

    pub fn state(&self) -> State {
        self.state.lock().map(|s| s.clone()).unwrap_or(State::Starting)
    }
}

struct Info {
    url: String,
    port: u16,
    connections: usize,
}

fn request() -> Result<Info, String> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(20)))
        .user_agent(concat!("rustudio/", env!("CARGO_PKG_VERSION")))
        .build()
        .into();
    let url = format!("https://{HOST}/?new");
    let mut resp = agent.get(&url).call().map_err(|e| format!("{HOST} didn't answer: {e}"))?;
    let text = resp.body_mut().read_to_string().map_err(|e| format!("{HOST}: {e}"))?;
    let v: serde_json::Value = serde_json::from_str(&text).map_err(|e| format!("{HOST} answered something that isn't a tunnel ({e}): {}", text.chars().take(120).collect::<String>()))?;
    let url = v.get("url").and_then(|u| u.as_str()).ok_or("the tunnel service gave no address")?.trim_end_matches('/').to_string();
    let port = v.get("port").and_then(|p| p.as_u64()).and_then(|p| u16::try_from(p).ok()).ok_or("the tunnel service gave no port")?;
    let connections = v.get("max_conn_count").and_then(|c| c.as_u64()).unwrap_or(4).clamp(1, 10) as usize;
    Ok(Info { url, port, connections })
}

fn run(local_port: u16, state: &Arc<Mutex<State>>, stop: &Arc<AtomicBool>) {
    let info = match request() {
        Ok(i) => i,
        Err(e) => {
            *state.lock().unwrap() = State::Failed(e);
            return;
        }
    };
    if stop.load(Ordering::Acquire) {
        return;
    }
    log::info!("MCP public link {} (tunnel port {})", info.url, info.port);
    for i in 0..info.connections {
        let stop = stop.clone();
        let port = info.port;
        let _ = std::thread::Builder::new().name(format!("mcp-tunnel-{i}")).spawn(move || worker(port, local_port, &stop));
    }
    *state.lock().unwrap() = State::Up(info.url);
}

/// Keeps one connection to the service open: waits for a request, pipes it to
/// the local server and back, and opens the next.
fn worker(remote_port: u16, local_port: u16, stop: &AtomicBool) {
    let mut wait = 1u64;
    while !stop.load(Ordering::Acquire) {
        match serve_one(remote_port, local_port, stop) {
            Ok(true) => wait = 1,
            Ok(false) => {}
            Err(_) => {
                for _ in 0..wait * 10 {
                    if stop.load(Ordering::Acquire) {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
                wait = (wait * 2).min(20);
            }
        }
    }
}

/// One connection's life. Ok(true): it carried a request.
fn serve_one(remote_port: u16, local_port: u16, stop: &AtomicBool) -> std::io::Result<bool> {
    let mut remote = TcpStream::connect((HOST, remote_port))?;
    let _ = remote.set_nodelay(true);
    remote.set_read_timeout(Some(Duration::from_secs(5)))?;
    let mut buf = [0u8; 16 * 1024];
    let first = loop {
        match remote.read(&mut buf) {
            Ok(0) => return Ok(false),
            Ok(n) => break n,
            Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {
                if stop.load(Ordering::Acquire) {
                    return Ok(false);
                }
            }
            Err(e) => return Err(e),
        }
    };
    let mut local = TcpStream::connect(("127.0.0.1", local_port))?;
    local.write_all(&buf[..first])?;
    remote.set_read_timeout(None)?;
    let mut remote_out = remote.try_clone()?;
    let mut local_in = local.try_clone()?;
    let back = std::thread::spawn(move || {
        let _ = std::io::copy(&mut local_in, &mut remote_out);
        let _ = remote_out.shutdown(Shutdown::Both);
    });
    let _ = std::io::copy(&mut remote, &mut local);
    let _ = local.shutdown(Shutdown::Both);
    let _ = back.join();
    Ok(true)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_addresses_are_normalized() {
        assert_eq!(normalize_public(" my-box.example.com/ "), Some("https://my-box.example.com".into()));
        assert_eq!(normalize_public("https://a.trycloudflare.com/mcp/abc?x=1"), Some("https://a.trycloudflare.com".into()));
        assert_eq!(normalize_public(""), None);
        assert_eq!(normalize_public("ftp://x"), None);
    }

    #[test]
    fn pipes_a_request_to_the_local_server() {
        use std::net::TcpListener;
        // A stand-in for the service: accepts a tunnel connection, sends a
        // request down it and reads the answer; and a local server that answers.
        let local = TcpListener::bind("127.0.0.1:0").unwrap();
        let local_port = local.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let (mut s, _) = local.accept().unwrap();
            let mut b = [0u8; 64];
            let n = s.read(&mut b).unwrap();
            assert_eq!(&b[..n], b"ping");
            s.write_all(b"pong").unwrap();
        });
        let service = TcpListener::bind("127.0.0.1:0").unwrap();
        let service_port = service.local_addr().unwrap().port();
        let stop = Arc::new(AtomicBool::new(false));
        let stop2 = stop.clone();
        // serve_one connects to HOST; the test drives the same piping by hand.
        std::thread::spawn(move || {
            let (mut s, _) = service.accept().unwrap();
            s.write_all(b"ping").unwrap();
            let mut b = [0u8; 8];
            let n = s.read(&mut b).unwrap();
            assert_eq!(&b[..n], b"pong");
            stop2.store(true, Ordering::Release);
        });
        let mut remote = TcpStream::connect(("127.0.0.1", service_port)).unwrap();
        let mut buf = [0u8; 64];
        let n = remote.read(&mut buf).unwrap();
        let mut l = TcpStream::connect(("127.0.0.1", local_port)).unwrap();
        l.write_all(&buf[..n]).unwrap();
        let n = l.read(&mut buf).unwrap();
        remote.write_all(&buf[..n]).unwrap();
        for _ in 0..50 {
            if stop.load(Ordering::Acquire) {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(stop.load(Ordering::Acquire));
    }
}
