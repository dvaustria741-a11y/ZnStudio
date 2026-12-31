//! Native Cloud MCP relay transport (`ios` / `android`, and testable on desktop):
//! outbound TLS WebSocket (`tungstenite`) to the Rustudio MCP relay
//! (`wss://web.rustudio.org/__mcp_ws`), exposing a public HTTPS endpoint
//! (`https://web.rustudio.org/__mcp/<session_id>`) with OAuth 2.1 approval so
//! mobile AI apps and remote MCP clients can connect to native mobile
//! builds the same way they connect to Rustudio Web.

#![cfg(not(target_arch = "wasm32"))]

use std::collections::VecDeque;
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread;

use rustudio_core::time::{Duration, Instant};
use serde_json::{json, Value as J};
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{Message, WebSocket};

use super::server::{handle_message, ClientInfo, Job, ReplySink, ToolResult};

pub const DEFAULT_RELAY_WS_URL: &str = "wss://web.rustudio.org/__mcp_ws";
pub const DEFAULT_PUBLIC_ORIGIN: &str = "https://web.rustudio.org";
const MAX_AUTH_REQUESTS: usize = 32;

/// Connection phase shown in the MCP top-bar button & panel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WebState {
    Connecting,
    Connected,
    Reconnecting { attempt: u32, reason: String },
    Error(String),
}

/// An incoming OAuth 2.1 client asking for permission to connect to this device.
#[derive(Clone, Debug)]
pub struct PendingAuth {
    pub auth_id: String,
    pub client_name: String,
    pub client_id: String,
    pub asked: Instant,
}

/// A paired OAuth client reported by the relay (can be revoked from the panel).
#[derive(Clone, Debug)]
pub struct OAuthClient {
    pub client_id: String,
    pub name: String,
}

enum OutMsg {
    SendJson(String),
    SyncSettings {
        token: String,
        require_token: bool,
        info: J,
    },
    ReconnectNow,
    Shutdown,
}

struct SharedState {
    state: WebState,
    mcp_url: Option<String>,
    incoming_jobs: VecDeque<Job>,
    auth_requests: VecDeque<PendingAuth>,
    clients: Vec<ClientInfo>,
    oauth_clients: Vec<OAuthClient>,
    info: J,
    session_id: String,
    token: String,
    require_token: bool,
    ctx: Option<egui::Context>,
}

impl SharedState {
    fn repaint(&self) {
        if let Some(c) = &self.ctx {
            crate::native_loop::wake(c);
        }
    }
}

/// Computes the relay WebSocket URL, honoring `RUSTUDIO_MCP_RELAY_URL`.
pub fn relay_ws_url() -> String {
    std::env::var("RUSTUDIO_MCP_RELAY_URL")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_RELAY_WS_URL.to_string())
}

/// Computes the expected HTTPS MCP endpoint URL for `session_id` before the
/// WebSocket finishes registering, honoring `RUSTUDIO_MCP_PUBLIC_ORIGIN`.
pub fn fallback_mcp_url(session_id: &str) -> String {
    let origin = std::env::var("RUSTUDIO_MCP_PUBLIC_ORIGIN")
        .ok()
        .map(|s| s.trim().trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_PUBLIC_ORIGIN.to_string());
    format!("{origin}/__mcp/{session_id}")
}

fn configure_stream(stream: &mut MaybeTlsStream<TcpStream>) {
    let configure_tcp = |tcp: &TcpStream| {
        let _ = tcp.set_nodelay(true);
        let _ = tcp.set_read_timeout(Some(Duration::from_millis(50)));
        let _ = tcp.set_write_timeout(Some(Duration::from_secs(10)));
    };
    match stream {
        MaybeTlsStream::Plain(tcp) => configure_tcp(tcp),
        MaybeTlsStream::Rustls(tls) => configure_tcp(tls.get_ref()),
        _ => {}
    }
}

fn is_poll_timeout(err: &tungstenite::Error) -> bool {
    matches!(
        err,
        tungstenite::Error::Io(io)
            if matches!(io.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut)
    )
}

fn sid_prefix(sid: &str) -> &str {
    sid.get(..6).unwrap_or("hidden")
}

/// Parses `(host, port)` from a `ws://` or `wss://` URL (supporting IPv6 literals).
fn parse_ws_host_port(ws_url: &str) -> Result<(String, u16), String> {
    let (default_port, rest) = if let Some(r) = ws_url.strip_prefix("wss://") {
        (443u16, r)
    } else if let Some(r) = ws_url.strip_prefix("ws://") {
        (80u16, r)
    } else {
        return Err(format!("unsupported WebSocket URL scheme: {ws_url}"));
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host_port = authority.rsplit_once('@').map_or(authority, |(_, hp)| hp);
    if host_port.is_empty() {
        return Err(format!("missing host in WebSocket URL: {ws_url}"));
    }
    if let Some(bracketed) = host_port.strip_prefix('[') {
        let Some((host, after)) = bracketed.split_once(']') else {
            return Err(format!("unclosed IPv6 literal in WebSocket URL: {ws_url}"));
        };
        let port = if let Some(p) = after.strip_prefix(':') {
            p.parse::<u16>().map_err(|_| format!("invalid port in WebSocket URL: {ws_url}"))?
        } else if after.is_empty() {
            default_port
        } else {
            return Err(format!("invalid host/port in WebSocket URL: {ws_url}"));
        };
        Ok((host.to_string(), port))
    } else if let Some((host, p)) = host_port.rsplit_once(':') {
        let port = p.parse::<u16>().map_err(|_| format!("invalid port in WebSocket URL: {ws_url}"))?;
        Ok((host.to_string(), port))
    } else {
        Ok((host_port.to_string(), default_port))
    }
}

/// Interleaves IPv4 and IPv6 addresses (IPv4 first) so a broken mobile IPv6
/// route cannot stall connection setup behind a 75s kernel SYN timeout while
/// IPv6-only NAT64 networks still work immediately.
fn order_socket_addrs(addrs: impl IntoIterator<Item = SocketAddr>) -> Vec<SocketAddr> {
    let mut v4 = Vec::new();
    let mut v6 = Vec::new();
    for addr in addrs {
        if addr.is_ipv4() {
            v4.push(addr);
        } else {
            v6.push(addr);
        }
    }
    let mut out = Vec::with_capacity(v4.len() + v6.len());
    let mut i4 = v4.into_iter();
    let mut i6 = v6.into_iter();
    loop {
        match (i4.next(), i6.next()) {
            (Some(a), Some(b)) => {
                out.push(a);
                out.push(b);
            }
            (Some(a), None) => out.push(a),
            (None, Some(b)) => out.push(b),
            (None, None) => break,
        }
    }
    out
}

/// Connects to `ws_url` with bounded TCP connect and TLS/HTTP upgrade timeouts
/// so mobile carriers or stalled proxies never strand `relay_worker` forever
/// in `WebState::Connecting`.
fn connect_ws_with_timeout(
    ws_url: &str,
    total_timeout: Duration,
) -> Result<WebSocket<MaybeTlsStream<TcpStream>>, String> {
    let (host, port) = parse_ws_host_port(ws_url)?;
    let resolved = (host.as_str(), port)
        .to_socket_addrs()
        .map_err(|e| format!("DNS lookup failed for {host}:{port}: {e}"))?;
    let addrs = order_socket_addrs(resolved);
    if addrs.is_empty() {
        return Err(format!("no addresses resolved for {host}:{port}"));
    }

    let deadline = Instant::now() + total_timeout;
    let mut last_err = None;
    let mut connected = None;
    let per_addr_cap = (total_timeout / 2).max(Duration::from_millis(250)).min(Duration::from_secs(4));
    for addr in addrs {
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            break;
        }
        let step = rem.min(per_addr_cap);
        match TcpStream::connect_timeout(&addr, step) {
            Ok(tcp) => {
                connected = Some(tcp);
                break;
            }
            Err(e) => {
                last_err = Some(format!("{addr}: {e}"));
            }
        }
    }

    let tcp = match connected {
        Some(t) => t,
        None => {
            return Err(last_err.unwrap_or_else(|| format!("connect timed out for {host}:{port}")));
        }
    };
    let rem = deadline
        .saturating_duration_since(Instant::now())
        .max(Duration::from_millis(200));
    let _ = tcp.set_nodelay(true);
    let _ = tcp.set_read_timeout(Some(rem));
    let _ = tcp.set_write_timeout(Some(rem));
    tungstenite::client_tls(ws_url, tcp)
        .map(|(ws, _)| ws)
        .map_err(|e| format!("WebSocket handshake failed: {e}"))
}

fn is_retryable_relay_error(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("session id is already in use")
        || lower.contains("already registered")
        || lower.contains("temporarily unavailable")
        || lower.contains("try again")
}

#[derive(Clone, Copy)]
struct KeepaliveConfig {
    connect_timeout: Duration,
    ping_interval: Duration,
    ping_timeout: Duration,
    resume_probe_timeout: Duration,
}

impl Default for KeepaliveConfig {
    fn default() -> Self {
        Self {
            connect_timeout: Duration::from_secs(10),
            ping_interval: Duration::from_secs(25),
            ping_timeout: Duration::from_secs(10),
            resume_probe_timeout: Duration::from_secs(4),
        }
    }
}

fn relay_worker(
    ws_url: String,
    shared: Arc<Mutex<SharedState>>,
    rx: Receiver<OutMsg>,
    keepalive: KeepaliveConfig,
) {
    let mut attempt: u32 = 0;
    let sid_tag = {
        let st = shared.lock().unwrap();
        sid_prefix(&st.session_id).to_string()
    };

    loop {
        {
            let mut st = shared.lock().unwrap();
            if attempt == 0 {
                st.state = WebState::Connecting;
            }
            st.repaint();
        }
        log::info!(target: "rustudio::mcp", "relay connecting (sid={sid_tag}, attempt={attempt})");

        let conn = connect_ws_with_timeout(&ws_url, keepalive.connect_timeout);
        let mut ws = match conn {
            Ok(mut ws) => {
                configure_stream(ws.get_mut());
                let reg = {
                    let st = shared.lock().unwrap();
                    json!({
                        "type": "register",
                        "session": st.session_id,
                        "token": st.token,
                        "require_token": st.require_token,
                        "info": st.info,
                        "visible": true,
                    })
                    .to_string()
                };
                if let Err(e) = ws.send(Message::Text(reg.into())) {
                    attempt = attempt.saturating_add(1);
                    log::warn!(target: "rustudio::mcp", "relay register send failed (sid={sid_tag}, attempt={attempt}): {e}");
                    let mut st = shared.lock().unwrap();
                    st.state = WebState::Reconnecting {
                        attempt,
                        reason: format!("register failed: {e}"),
                    };
                    st.repaint();
                    drop(st);
                    if wait_backoff(&rx, attempt) {
                        return;
                    }
                    continue;
                }
                ws
            }
            Err(e) => {
                attempt = attempt.saturating_add(1);
                log::warn!(target: "rustudio::mcp", "relay connect failed (sid={sid_tag}, attempt={attempt}): {e}");
                {
                    let mut st = shared.lock().unwrap();
                    st.state = WebState::Reconnecting {
                        attempt,
                        reason: e.to_string(),
                    };
                    st.repaint();
                }
                if wait_backoff(&rx, attempt) {
                    return;
                }
                continue;
            }
        };

        let mut last_ping = Instant::now();
        // Track unanswered pings / register handshake so half-open mobile TCP
        // sockets (NAT timeout, Wi-Fi <-> cellular switch, iOS/Android suspend)
        // don't stay stuck in `Connected` while the relay returns 503/timeout.
        // Transport keepalives do not confirm the session exists on the relay.
        let registration_deadline = Instant::now() + keepalive.ping_timeout;
        let mut registered = false;
        let mut ping_deadline: Option<Instant> = None;
        let mut reconnect_now = false;
        let mut disconnect_reason = String::new();

        'connected: loop {
            // Drain all outbound commands from the UI thread.
            loop {
                match rx.try_recv() {
                    Ok(OutMsg::Shutdown) => {
                        log::info!(target: "rustudio::mcp", "relay shutting down (sid={sid_tag})");
                        let _ = ws.close(None);
                        return;
                    }
                    Ok(OutMsg::ReconnectNow) => {
                        // Probe an already-open socket with a ping instead of
                        // tearing it down: closing a healthy socket on mobile
                        // resume would abort any in-flight MCP tool call. If the
                        // OS dropped the TCP stream while asleep, either the send
                        // fails immediately or the probe deadline fires within a
                        // few seconds and forces a fresh connection.
                        last_ping = Instant::now();
                        let probe_deadline = Instant::now() + keepalive.resume_probe_timeout;
                        ping_deadline = Some(match ping_deadline {
                            Some(prev) => prev.min(probe_deadline),
                            None => probe_deadline,
                        });
                        let ping = json!({ "type": "ping" }).to_string();
                        if let Err(e) = ws.send(Message::Text(ping.into())) {
                            log::info!(target: "rustudio::mcp", "relay probe on resume failed, reconnecting (sid={sid_tag}): {e}");
                            reconnect_now = true;
                            break 'connected;
                        }
                    }
                    Ok(OutMsg::SendJson(payload)) => {
                        if let Err(e) = ws.send(Message::Text(payload.into())) {
                            disconnect_reason = format!("send failed: {e}");
                            break 'connected;
                        }
                    }
                    Ok(OutMsg::SyncSettings {
                        token,
                        require_token,
                        info,
                    }) => {
                        let payload = json!({
                            "type": "settings",
                            "token": token,
                            "require_token": require_token,
                            "info": info,
                        })
                        .to_string();
                        if let Err(e) = ws.send(Message::Text(payload.into())) {
                            disconnect_reason = format!("settings sync failed: {e}");
                            break 'connected;
                        }
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        let _ = ws.close(None);
                        return;
                    }
                }
            }

            if last_ping.elapsed() >= keepalive.ping_interval {
                last_ping = Instant::now();
                let deadline = Instant::now() + keepalive.ping_timeout;
                ping_deadline = Some(match ping_deadline {
                    Some(prev) => prev.min(deadline),
                    None => deadline,
                });
                let ping = json!({ "type": "ping" }).to_string();
                if let Err(e) = ws.send(Message::Text(ping.into())) {
                    disconnect_reason = format!("keepalive failed: {e}");
                    break 'connected;
                }
            }

            if !registered && Instant::now() >= registration_deadline {
                disconnect_reason = "relay did not confirm session registration".into();
                let _ = ws.close(None);
                break 'connected;
            }
            if ping_deadline.is_some_and(|d| Instant::now() >= d) {
                log::warn!(target: "rustudio::mcp", "relay keepalive timeout, reconnecting (sid={sid_tag})");
                disconnect_reason = "keepalive timeout".to_string();
                let _ = ws.close(None);
                reconnect_now = true;
                break 'connected;
            }

            match ws.read() {
                Ok(Message::Text(text)) => {
                    ping_deadline = None;
                    if let Some(reply) = handle_relay_frame(text.as_str(), &shared, &mut attempt) {
                        if let Err(e) = ws.send(Message::Text(reply.into())) {
                            disconnect_reason = format!("reply send failed: {e}");
                            break 'connected;
                        }
                    }
                    if !registered {
                        let st = shared.lock().unwrap();
                        match &st.state {
                            WebState::Connected => registered = true,
                            WebState::Error(_) => break 'connected,
                            WebState::Reconnecting { reason, .. } => {
                                disconnect_reason = reason.clone();
                                break 'connected;
                            }
                            WebState::Connecting => {}
                        }
                    }
                }
                Ok(Message::Ping(payload)) => {
                    ping_deadline = None;
                    let _ = ws.send(Message::Pong(payload));
                }
                Ok(Message::Pong(_)) => {
                    ping_deadline = None;
                }
                Ok(Message::Close(frame)) => {
                    disconnect_reason = frame
                        .map(|f| {
                            if f.reason.is_empty() {
                                format!("closed ({})", f.code)
                            } else {
                                f.reason.to_string()
                            }
                        })
                        .unwrap_or_else(|| "relay closed".to_string());
                    break 'connected;
                }
                Ok(_) => {}
                Err(e) if is_poll_timeout(&e) => {}
                Err(e) => {
                    disconnect_reason = e.to_string();
                    break 'connected;
                }
            }
        }

        if reconnect_now {
            attempt = 0;
            continue;
        }

        let is_fatal = {
            let mut st = shared.lock().unwrap();
            if matches!(st.state, WebState::Error(_)) {
                true
            } else {
                attempt = attempt.saturating_add(1);
                let reason = if disconnect_reason.is_empty() {
                    "disconnected".to_string()
                } else {
                    disconnect_reason
                };
                log::warn!(target: "rustudio::mcp", "relay disconnected (sid={sid_tag}, attempt={attempt}): {reason}");
                st.state = WebState::Reconnecting { attempt, reason };
                st.repaint();
                false
            }
        };
        if is_fatal {
            // Stay parked until Shutdown or ReconnectNow.
            loop {
                match rx.recv() {
                    Ok(OutMsg::Shutdown) | Err(_) => return,
                    Ok(OutMsg::ReconnectNow) => {
                        attempt = 0;
                        break;
                    }
                    Ok(_) => {}
                }
            }
        } else if wait_backoff(&rx, attempt) {
            return;
        }
    }
}

/// Sleeps for exponential backoff while listening for `Shutdown` (returns `true`)
/// or `ReconnectNow` (returns `false` immediately).
fn wait_backoff(rx: &Receiver<OutMsg>, attempt: u32) -> bool {
    let delay_ms = (500u64 << attempt.min(4)).min(8000);
    let deadline = Instant::now() + Duration::from_millis(delay_ms);
    loop {
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            return false;
        }
        match rx.recv_timeout(rem) {
            Ok(OutMsg::Shutdown) | Err(RecvTimeoutError::Disconnected) => return true,
            Ok(OutMsg::ReconnectNow) => return false,
            Ok(_) => {}
            Err(RecvTimeoutError::Timeout) => return false,
        }
    }
}

/// Processes one JSON text frame from the MCP relay. Returns an optional
/// immediate JSON response frame to send back over the WebSocket.
fn handle_relay_frame(text: &str, shared: &Arc<Mutex<SharedState>>, attempt: &mut u32) -> Option<String> {
    let msg: J = serde_json::from_str(text).ok()?;
    let kind = msg.get("type").and_then(|t| t.as_str()).unwrap_or("");
    match kind {
        "registered" => {
            *attempt = 0;
            let mut st = shared.lock().unwrap();
            st.state = WebState::Connected;
            if let Some(u) = msg.get("mcp_url").and_then(|v| v.as_str()) {
                st.mcp_url = Some(u.to_string());
            }
            log::info!(
                target: "rustudio::mcp",
                "relay registered (sid={})",
                sid_prefix(&st.session_id)
            );
            st.repaint();
            None
        }
        "clients" => {
            let mut st = shared.lock().unwrap();
            let now = Instant::now();
            if let Some(arr) = msg.get("clients").and_then(|v| v.as_array()) {
                st.clients = arr
                    .iter()
                    .filter_map(|c| {
                        let name = c.get("name")?.as_str()?.to_string();
                        Some(ClientInfo { name, last_seen: now })
                    })
                    .collect();
            }
            if let Some(arr) = msg.get("oauth_clients").and_then(|v| v.as_array()) {
                st.oauth_clients = arr
                    .iter()
                    .filter_map(|c| {
                        Some(OAuthClient {
                            client_id: c.get("client_id")?.as_str()?.to_string(),
                            name: c.get("name")?.as_str()?.to_string(),
                        })
                    })
                    .collect();
            }
            st.repaint();
            None
        }
        "auth_request" => {
            let auth_id = msg.get("auth_id").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let client_name = msg
                .get("client_name")
                .and_then(|v| v.as_str())
                .unwrap_or("AI Client")
                .to_string();
            let client_id = msg.get("client_id").and_then(|v| v.as_str()).unwrap_or("").to_string();
            if !auth_id.is_empty() {
                let mut st = shared.lock().unwrap();
                if !st.auth_requests.iter().any(|a| a.auth_id == auth_id) {
                    log::info!(
                        target: "rustudio::mcp",
                        "oauth request received (sid={}, client={client_name})",
                        sid_prefix(&st.session_id)
                    );
                    while st.auth_requests.len() >= MAX_AUTH_REQUESTS {
                        st.auth_requests.pop_front();
                    }
                    st.auth_requests.push_back(PendingAuth {
                        auth_id,
                        client_name,
                        client_id,
                        asked: Instant::now(),
                    });
                    st.repaint();
                }
            }
            None
        }
        "request" => {
            let req_id = msg.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let client = msg.get("client").and_then(|v| v.as_str()).unwrap_or("client").to_string();
            let rpc = msg.get("message").cloned().unwrap_or(J::Null);
            let method = rpc.get("method").and_then(|m| m.as_str()).unwrap_or("");
            if method == "tools/call" {
                let rpc_id = rpc.get("id").cloned().unwrap_or(J::Null);
                let params = rpc.get("params").cloned().unwrap_or(J::Null);
                let Some(name) = params.get("name").and_then(|n| n.as_str()) else {
                    let resp = json!({
                        "jsonrpc": "2.0",
                        "id": rpc_id,
                        "error": { "code": -32602, "message": "tools/call needs a name" }
                    });
                    return Some(json!({ "type": "response", "id": req_id, "response": resp }).to_string());
                };
                if super::tools::find(name).is_none() {
                    let resp = json!({
                        "jsonrpc": "2.0",
                        "id": rpc_id,
                        "error": { "code": -32602, "message": format!("Unknown tool: {name}") }
                    });
                    return Some(json!({ "type": "response", "id": req_id, "response": resp }).to_string());
                }
                let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
                let mut st = shared.lock().unwrap();
                log::info!(
                    target: "rustudio::mcp",
                    "tool call queued (sid={}, tool={name}, client={client})",
                    sid_prefix(&st.session_id)
                );
                st.incoming_jobs.push_back(Job {
                    tool: name.to_string(),
                    args,
                    client,
                    reply: ReplySink::Web { req_id, rpc_id },
                });
                st.repaint();
                None
            } else {
                let info = shared.lock().unwrap().info.clone();
                let mut unused = |_: &str, _: J| ToolResult::error("unexpected sync tool call");
                let reply = handle_message(&rpc, &info, &mut unused);
                let out = json!({
                    "type": "response",
                    "id": req_id,
                    "response": reply.response,
                    "initialized": reply.initialized,
                })
                .to_string();
                shared.lock().unwrap().repaint();
                Some(out)
            }
        }
        "error" => {
            let message = msg
                .get("message")
                .and_then(|v| v.as_str())
                .unwrap_or("relay error")
                .to_string();
            let mut st = shared.lock().unwrap();
            log::warn!(
                target: "rustudio::mcp",
                "relay error (sid={}): {message}",
                sid_prefix(&st.session_id)
            );
            if is_retryable_relay_error(&message) {
                // Transient races (such as rotating the token while a stale
                // socket is still tearing down on the relay) must retry with
                // backoff rather than parking the relay thread permanently.
                *attempt = attempt.saturating_add(1);
                st.state = WebState::Reconnecting {
                    attempt: *attempt,
                    reason: message,
                };
            } else {
                st.state = WebState::Error(message);
            }
            st.repaint();
            None
        }
        _ => None,
    }
}

pub struct WebTransport {
    shared: Arc<Mutex<SharedState>>,
    tx: Sender<OutMsg>,
}

impl Drop for WebTransport {
    fn drop(&mut self) {
        let _ = self.tx.send(OutMsg::Shutdown);
    }
}

impl WebTransport {
    pub fn start(
        session_id: String,
        token: String,
        require_token: bool,
        info: J,
        ctx: egui::Context,
    ) -> Self {
        Self::start_with_url(relay_ws_url(), session_id, token, require_token, info, ctx)
    }

    pub fn start_with_url(
        ws_url: String,
        session_id: String,
        token: String,
        require_token: bool,
        info: J,
        ctx: egui::Context,
    ) -> Self {
        Self::start_with_config(
            ws_url,
            session_id,
            token,
            require_token,
            info,
            ctx,
            KeepaliveConfig::default(),
        )
    }

    fn start_with_config(
        ws_url: String,
        session_id: String,
        token: String,
        require_token: bool,
        info: J,
        ctx: egui::Context,
        keepalive: KeepaliveConfig,
    ) -> Self {
        let shared = Arc::new(Mutex::new(SharedState {
            state: WebState::Connecting,
            mcp_url: Some(fallback_mcp_url(&session_id)),
            incoming_jobs: VecDeque::new(),
            auth_requests: VecDeque::new(),
            clients: Vec::new(),
            oauth_clients: Vec::new(),
            info,
            session_id,
            token,
            require_token,
            ctx: Some(ctx),
        }));
        let (tx, rx) = mpsc::channel();
        let worker_shared = shared.clone();
        let _ = thread::Builder::new()
            .name("mcp-relay".into())
            .spawn(move || relay_worker(ws_url, worker_shared, rx, keepalive));
        Self { shared, tx }
    }

    pub fn state(&self) -> WebState {
        self.shared.lock().unwrap().state.clone()
    }

    pub fn mcp_url(&self) -> Option<String> {
        self.shared.lock().unwrap().mcp_url.clone()
    }

    pub fn clients(&self) -> Vec<ClientInfo> {
        self.shared.lock().unwrap().clients.clone()
    }

    pub fn oauth_clients(&self) -> Vec<OAuthClient> {
        self.shared.lock().unwrap().oauth_clients.clone()
    }

    pub fn session_id(&self) -> String {
        self.shared.lock().unwrap().session_id.clone()
    }

    /// Updates token / require_token / place info and syncs to the relay.
    pub fn sync_settings(&mut self, token: &str, require_token: bool, info: &J, ctx: &egui::Context) {
        let (changed, was_error) = {
            let mut st = self.shared.lock().unwrap();
            st.ctx = Some(ctx.clone());
            let changed = st.token != token || st.require_token != require_token || st.info != *info;
            let was_error = matches!(st.state, WebState::Error(_));
            st.token = token.to_string();
            st.require_token = require_token;
            st.info = info.clone();
            (changed, was_error)
        };
        if changed {
            if was_error {
                let _ = self.tx.send(OutMsg::ReconnectNow);
            } else {
                let _ = self.tx.send(OutMsg::SyncSettings {
                    token: token.to_string(),
                    require_token,
                    info: info.clone(),
                });
            }
        }
    }

    /// Keeps the UI repainting gently while connecting / reconnecting.
    pub fn tick(&mut self, ctx: &egui::Context) {
        let state = self.state();
        if matches!(state, WebState::Connecting | WebState::Reconnecting { .. }) {
            ctx.request_repaint_after(Duration::from_millis(500));
        }
    }

    /// Triggers an immediate reconnect when returning from mobile background.
    pub fn on_resumed(&self) {
        let _ = self.tx.send(OutMsg::ReconnectNow);
    }

    pub fn has_pending_work(&self) -> bool {
        let st = self.shared.lock().unwrap();
        !st.incoming_jobs.is_empty() || !st.auth_requests.is_empty()
    }

    pub fn drain_jobs(&mut self) -> Vec<Job> {
        self.shared.lock().unwrap().incoming_jobs.drain(..).collect()
    }

    pub fn drain_auth_requests(&mut self) -> Vec<PendingAuth> {
        self.shared.lock().unwrap().auth_requests.drain(..).collect()
    }

    pub fn send_tool_result(&self, req_id: &str, rpc_id: &J, r: &ToolResult) {
        let response = json!({
            "jsonrpc": "2.0",
            "id": rpc_id,
            "result": { "content": r.content, "isError": r.is_error },
        });
        self.send_json(&json!({
            "type": "response",
            "id": req_id,
            "response": response,
        }));
    }

    pub fn send_auth_decision(&self, auth_id: &str, approved: bool) {
        self.send_json(&json!({
            "type": "auth_decision",
            "auth_id": auth_id,
            "approved": approved,
        }));
    }

    pub fn revoke_client(&self, client_id: &str) {
        self.send_json(&json!({
            "type": "revoke_client",
            "client_id": client_id,
        }));
    }

    pub fn revoke_all_oauth(&self) {
        self.send_json(&json!({ "type": "revoke_all" }));
    }

    fn send_json(&self, v: &J) {
        let _ = self.tx.send(OutMsg::SendJson(v.to_string()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn native_relay_registers_handles_oauth_and_tool_calls() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let ws_url = format!("ws://{addr}/__mcp_ws");

        let server = thread::spawn(move || {
            let (sock, _) = listener.accept().unwrap();
            let mut ws = tungstenite::accept(sock).unwrap();

            // 1. Expect register frame
            let Message::Text(reg_txt) = ws.read().unwrap() else {
                panic!("expected text register frame");
            };
            let reg: J = serde_json::from_str(reg_txt.as_str()).unwrap();
            assert_eq!(reg["type"], "register");
            assert_eq!(reg["session"], "abc123def4567890");
            assert_eq!(reg["token"], "tok_secret_123456");

            // 2. Reply with registered + clients + auth_request
            ws.send(Message::Text(
                json!({
                    "type": "registered",
                    "session": "abc123def4567890",
                    "mcp_url": "https://web.rustudio.org/__mcp/abc123def4567890"
                })
                .to_string()
                .into(),
            ))
            .unwrap();
            ws.send(Message::Text(
                json!({
                    "type": "clients",
                    "clients": [{"name": "Mobile Agent"}],
                    "oauth_clients": [{"client_id": "cid_1", "name": "TestClient"}]
                })
                .to_string()
                .into(),
            ))
            .unwrap();
            ws.send(Message::Text(
                json!({
                    "type": "auth_request",
                    "auth_id": "auth_42",
                    "client_name": "TestClient",
                    "client_id": "cid_1"
                })
                .to_string()
                .into(),
            ))
            .unwrap();

            // 3. Send initialize -> expect immediate synchronous response
            ws.send(Message::Text(
                json!({
                    "type": "request",
                    "id": "r_init",
                    "client": "TestClient",
                    "message": {
                        "jsonrpc": "2.0",
                        "id": 1,
                        "method": "initialize",
                        "params": {"clientInfo": {"name": "TestClient"}}
                    }
                })
                .to_string()
                .into(),
            ))
            .unwrap();
            let Message::Text(init_resp_txt) = ws.read().unwrap() else {
                panic!("expected init response");
            };
            let init_resp: J = serde_json::from_str(init_resp_txt.as_str()).unwrap();
            assert_eq!(init_resp["type"], "response");
            assert_eq!(init_resp["id"], "r_init");
            assert_eq!(init_resp["initialized"], "TestClient");

            // 4. Send tools/call -> expect auth_decision and tool response
            ws.send(Message::Text(
                json!({
                    "type": "request",
                    "id": "r_call",
                    "client": "TestClient",
                    "message": {
                        "jsonrpc": "2.0",
                        "id": 2,
                        "method": "tools/call",
                        "params": {"name": "session_info", "arguments": {}}
                    }
                })
                .to_string()
                .into(),
            ))
            .unwrap();

            let mut saw_auth = false;
            let mut saw_tool = false;
            for _ in 0..4 {
                let Message::Text(txt) = ws.read().unwrap() else {
                    continue;
                };
                let v: J = serde_json::from_str(txt.as_str()).unwrap();
                if v["type"] == "auth_decision" {
                    assert_eq!(v["auth_id"], "auth_42");
                    assert_eq!(v["approved"], true);
                    saw_auth = true;
                } else if v["type"] == "response" && v["id"] == "r_call" {
                    assert_eq!(v["response"]["id"], 2);
                    assert_eq!(v["response"]["result"]["content"][0]["text"], "ok from ios");
                    saw_tool = true;
                }
                if saw_auth && saw_tool {
                    break;
                }
            }
            assert!(saw_auth, "missing auth_decision");
            assert!(saw_tool, "missing tool response");
        });

        let ctx = egui::Context::default();
        let mut t = WebTransport::start_with_url(
            ws_url,
            "abc123def4567890".into(),
            "tok_secret_123456".into(),
            true,
            json!({"title": "Baseplate"}),
            ctx,
        );

        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if t.state() == WebState::Connected
                && !t.clients().is_empty()
                && !t.oauth_clients().is_empty()
            {
                break;
            }
            thread::sleep(Duration::from_millis(15));
        }
        assert_eq!(t.state(), WebState::Connected);
        assert_eq!(
            t.mcp_url().as_deref(),
            Some("https://web.rustudio.org/__mcp/abc123def4567890")
        );
        assert_eq!(t.clients()[0].name, "Mobile Agent");
        assert_eq!(t.oauth_clients()[0].name, "TestClient");

        let mut got_auth = false;
        let mut got_job = false;
        while Instant::now() < deadline && !(got_auth && got_job) {
            for auth in t.drain_auth_requests() {
                assert_eq!(auth.auth_id, "auth_42");
                t.send_auth_decision(&auth.auth_id, true);
                got_auth = true;
            }
            for job in t.drain_jobs() {
                assert_eq!(job.tool, "session_info");
                if let ReplySink::Web { req_id, rpc_id } = job.reply {
                    t.send_tool_result(&req_id, &rpc_id, &ToolResult::text("ok from ios"));
                    got_job = true;
                }
            }
            thread::sleep(Duration::from_millis(15));
        }
        assert!(got_auth && got_job);
        server.join().unwrap();
    }

    #[test]
    fn on_resumed_probes_connected_socket_without_closing() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let ws_url = format!("ws://{addr}/__mcp_ws");

        let server = thread::spawn(move || {
            let (sock, _) = listener.accept().unwrap();
            sock.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut ws = tungstenite::accept(sock).unwrap();

            let Message::Text(reg_txt) = ws.read().unwrap() else {
                panic!("expected register text");
            };
            let reg: J = serde_json::from_str(reg_txt.as_str()).unwrap();
            assert_eq!(reg["type"], "register");

            ws.send(Message::Text(
                json!({
                    "type": "registered",
                    "session": "resumesession123",
                    "mcp_url": "https://web.rustudio.org/__mcp/resumesession123"
                })
                .to_string()
                .into(),
            ))
            .unwrap();

            // After client calls on_resumed(), it must probe with a ping rather
            // than closing the live WebSocket.
            let Message::Text(ping_txt) = ws.read().unwrap() else {
                panic!("expected ping text frame, got close/other");
            };
            let ping: J = serde_json::from_str(ping_txt.as_str()).unwrap();
            assert_eq!(ping["type"], "ping");
            ws.send(Message::Text(json!({ "type": "pong" }).to_string().into()))
                .unwrap();
            // Send a clients update on the SAME socket to prove it stayed open.
            ws.send(Message::Text(
                json!({
                    "type": "clients",
                    "clients": [{ "name": "Still Alive" }],
                    "oauth_clients": []
                })
                .to_string()
                .into(),
            ))
            .unwrap();
            // Keep socket open briefly until the client drops.
            let _ = ws.read();
        });

        let ctx = egui::Context::default();
        let t = WebTransport::start_with_url(
            ws_url,
            "resumesession123".into(),
            "tok_secret_123456".into(),
            true,
            json!({"title": "Baseplate"}),
            ctx,
        );

        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && t.state() != WebState::Connected {
            thread::sleep(Duration::from_millis(15));
        }
        assert_eq!(t.state(), WebState::Connected);
        t.on_resumed();
        while Instant::now() < deadline && t.clients().is_empty() {
            thread::sleep(Duration::from_millis(15));
        }
        assert_eq!(t.state(), WebState::Connected);
        assert_eq!(t.clients()[0].name, "Still Alive");
        drop(t);
        server.join().unwrap();
    }

    #[test]
    fn relay_keepalive_does_not_replace_registration() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("ws://{}", listener.local_addr().unwrap());
        let server = thread::spawn(move || {
            let (sock, _) = listener.accept().unwrap();
            sock.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut ws = tungstenite::accept(sock).unwrap();
            assert!(matches!(ws.read(), Ok(Message::Text(_))));
            ws.send(Message::Text(json!({"type": "pong"}).to_string().into())).unwrap();
            // A relay answering keepalives but losing registration must be retried.
            assert!(matches!(ws.read(), Ok(Message::Close(_))));
        });
        let t = WebTransport::start_with_config(
            url, "registrationsession".into(), "stub".into(), true, json!({}),
            egui::Context::default(), KeepaliveConfig {
                ping_timeout: Duration::from_millis(180), ..Default::default()
            },
        );
        let deadline = Instant::now() + Duration::from_secs(4);
        while Instant::now() < deadline && !matches!(t.state(), WebState::Reconnecting { .. }) {
            thread::sleep(Duration::from_millis(15));
        }
        assert!(matches!(t.state(), WebState::Reconnecting { reason, .. } if reason.contains("registration")));
        drop(t);
        server.join().unwrap();
    }

    #[test]
    fn zombie_socket_reconnects_on_resume_probe_timeout() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let ws_url = format!("ws://{addr}/__mcp_ws");

        let server = thread::spawn(move || {
            // Connection 1: accepts register, then silently black-holes the resume ping
            // (simulating a half-open mobile TCP socket after NAT/Doze timeout).
            let (sock1, _) = listener.accept().unwrap();
            sock1.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut ws1 = tungstenite::accept(sock1).unwrap();
            let Message::Text(_) = ws1.read().unwrap() else {
                panic!("expected register 1");
            };
            ws1.send(Message::Text(
                json!({
                    "type": "registered",
                    "session": "zombiesess123",
                    "mcp_url": "https://web.rustudio.org/__mcp/zombiesess123"
                })
                .to_string()
                .into(),
            ))
            .unwrap();
            // Read the resume probe ping and intentionally DO NOT send a pong.
            let Message::Text(ping_txt) = ws1.read().unwrap() else {
                panic!("expected probe ping");
            };
            let ping: J = serde_json::from_str(ping_txt.as_str()).unwrap();
            assert_eq!(ping["type"], "ping");

            // Connection 2: client must detect the zombie socket and reconnect.
            let (sock2, _) = listener.accept().unwrap();
            sock2.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut ws2 = tungstenite::accept(sock2).unwrap();
            let Message::Text(_) = ws2.read().unwrap() else {
                panic!("expected register 2");
            };
            ws2.send(Message::Text(
                json!({
                    "type": "registered",
                    "session": "zombiesess123",
                    "mcp_url": "https://web.rustudio.org/__mcp/zombiesess123"
                })
                .to_string()
                .into(),
            ))
            .unwrap();
            ws2.send(Message::Text(
                json!({
                    "type": "clients",
                    "clients": [{ "name": "Recovered" }],
                    "oauth_clients": []
                })
                .to_string()
                .into(),
            ))
            .unwrap();
            let _ = ws2.read();
            drop(ws1);
        });

        let ctx = egui::Context::default();
        let t = WebTransport::start_with_config(
            ws_url,
            "zombiesess123".into(),
            "tok_secret_123456".into(),
            true,
            json!({"title": "Baseplate"}),
            ctx,
            KeepaliveConfig {
                connect_timeout: Duration::from_secs(5),
                ping_interval: Duration::from_secs(30),
                ping_timeout: Duration::from_secs(5),
                resume_probe_timeout: Duration::from_millis(180),
            },
        );

        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && t.state() != WebState::Connected {
            thread::sleep(Duration::from_millis(15));
        }
        assert_eq!(t.state(), WebState::Connected);
        t.on_resumed();
        while Instant::now() < deadline && t.clients().is_empty() {
            thread::sleep(Duration::from_millis(15));
        }
        assert_eq!(t.state(), WebState::Connected);
        assert_eq!(t.clients()[0].name, "Recovered");
        drop(t);
        server.join().unwrap();
    }

    #[test]
    fn parse_ws_host_port_and_order_socket_addrs_prefer_ipv4_interleaved() {
        assert_eq!(
            parse_ws_host_port("wss://web.rustudio.org/__mcp_ws").unwrap(),
            ("web.rustudio.org".into(), 443)
        );
        assert_eq!(
            parse_ws_host_port("ws://127.0.0.1:8080/ws").unwrap(),
            ("127.0.0.1".into(), 8080)
        );
        assert_eq!(
            parse_ws_host_port("wss://[::1]:9443/__mcp_ws").unwrap(),
            ("::1".into(), 9443)
        );
        let v6a: SocketAddr = "[::1]:443".parse().unwrap();
        let v6b: SocketAddr = "[2001:db8::1]:443".parse().unwrap();
        let v4a: SocketAddr = "1.2.3.4:443".parse().unwrap();
        let ordered = order_socket_addrs([v6a, v6b, v4a]);
        assert_eq!(ordered, vec![v4a, v6a, v6b]);
    }

    #[test]
    fn stalled_handshake_respects_connect_timeout() {
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let accept_thread = thread::spawn(move || {
            // Accept TCP connection and stay silent so HTTP upgrade stalls.
            let _hold = listener.accept();
            thread::sleep(Duration::from_millis(700));
        });
        let start = Instant::now();
        let res = connect_ws_with_timeout(
            &format!("ws://{addr}/__mcp_ws"),
            Duration::from_millis(250),
        );
        assert!(res.is_err(), "silent peer must time out instead of hanging");
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "connect timeout took too long: {:?}",
            start.elapsed()
        );
        let _ = accept_thread.join();
    }

    #[test]
    fn session_in_use_error_retries_instead_of_parking_permanently() {
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let ws_url = format!("ws://{addr}/__mcp_ws");

        let server = thread::spawn(move || {
            // Connection 1: reject with transient "Session id is already in use".
            let (sock1, _) = listener.accept().unwrap();
            sock1.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut ws1 = tungstenite::accept(sock1).unwrap();
            let _ = ws1.read();
            let _ = ws1.send(Message::Text(
                json!({ "type": "error", "message": "Session id is already in use" })
                    .to_string()
                    .into(),
            ));
            let _ = ws1.close(None);

            // Connection 2: accept and register cleanly.
            let (sock2, _) = listener.accept().unwrap();
            sock2.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut ws2 = tungstenite::accept(sock2).unwrap();
            let _ = ws2.read();
            let _ = ws2.send(Message::Text(
                json!({
                    "type": "registered",
                    "session": "retrysess123",
                    "mcp_url": "https://web.rustudio.org/__mcp/retrysess123"
                })
                .to_string()
                .into(),
            ));
            let _ = ws2.read();
        });

        let ctx = egui::Context::default();
        let t = WebTransport::start_with_config(
            ws_url,
            "retrysess123".into(),
            "tok_secret_123456".into(),
            true,
            json!({ "title": "Baseplate" }),
            ctx,
            KeepaliveConfig {
                connect_timeout: Duration::from_secs(3),
                ping_interval: Duration::from_secs(30),
                ping_timeout: Duration::from_secs(5),
                resume_probe_timeout: Duration::from_secs(2),
            },
        );

        let deadline = Instant::now() + Duration::from_secs(6);
        while Instant::now() < deadline && t.state() != WebState::Connected {
            thread::sleep(Duration::from_millis(25));
        }
        assert_eq!(t.state(), WebState::Connected);
        drop(t);
        server.join().unwrap();
    }

    #[test]
    #[ignore = "requires live internet access to web.rustudio.org"]
    fn live_relay_tls_register_smoke() {
        let sid = super::super::settings::new_session_id();
        let tok = super::super::settings::new_token();
        let ctx = egui::Context::default();
        let t = WebTransport::start(
            sid.clone(),
            tok,
            true,
            json!({ "title": "Smoke Test", "platform": "ios" }),
            ctx,
        );
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            match t.state() {
                WebState::Connected => break,
                WebState::Error(e) => panic!("relay error: {e}"),
                _ => thread::sleep(Duration::from_millis(50)),
            }
        }
        assert_eq!(t.state(), WebState::Connected, "state={:?}", t.state());
        let url = t.mcp_url().expect("mcp_url should be set on register");
        assert!(url.starts_with("https://"), "expected https url, got {url}");
        assert!(url.contains(&sid), "expected session id {sid} in {url}");
    }
}
