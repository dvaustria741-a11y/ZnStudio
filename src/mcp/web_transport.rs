//! Browser (`wasm32`) MCP transport: outbound `web_sys::WebSocket` to the
//! Rustudio Web MCP relay (`/__mcp_ws`).
//!
//! Works across desktop browsers AND iPhone Safari:
//! - Automatically reconnects with backoff if the relay drops or iOS Safari
//!   suspends the tab in the background.
//! - Listens to `document.visibilitychange` to report tab visibility and
//!   reconnect immediately when Safari returns to the foreground.
//! - Forwards `initialize`, `ping`, `tools/list`, `resources/list`, and
//!   `prompts/list` immediately; queues `tools/call` as a [`Job`] for
//!   `Editor::mcp_tick` and sends the JSON-RPC response back when finished.
//! - Surfaces OAuth 2.1 `auth_request` prompts so browser-based OAuth 2.1 MCP
//!   connections can be approved with one tap inside Rustudio Web.

#![cfg(target_arch = "wasm32")]

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

use rustudio_core::time::{Duration, Instant};
use serde_json::{json, Value as J};
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};
use web_sys::{CloseEvent, ErrorEvent, Event, MessageEvent, VisibilityState, WebSocket};

use super::server::{handle_message, ClientInfo, Job, ReplySink, ToolResult};

const MAX_AUTH_REQUESTS: usize = 32;

/// Connection phase shown in the MCP top-bar button & panel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WebState {
    Connecting,
    Connected,
    Reconnecting { attempt: u32, reason: String },
    Error(String),
}

/// An incoming OAuth 2.1 client asking for permission to connect to this tab.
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

struct Inner {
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
    visible: bool,
    dirty_reconnect: bool,
    ctx: Option<egui::Context>,
    /// Closures owned by the active WebSocket so dropping them cleans up.
    ws: Option<ActiveSocket>,
}

struct ActiveSocket {
    ws: WebSocket,
    _onopen: Closure<dyn FnMut(JsValue)>,
    _onmessage: Closure<dyn FnMut(MessageEvent)>,
    _onerror: Closure<dyn FnMut(ErrorEvent)>,
    _onclose: Closure<dyn FnMut(CloseEvent)>,
}

impl Drop for ActiveSocket {
    fn drop(&mut self) {
        self.ws.set_onopen(None);
        self.ws.set_onmessage(None);
        self.ws.set_onerror(None);
        self.ws.set_onclose(None);
        let _ = self.ws.close();
    }
}

pub struct WebTransport {
    inner: Rc<RefCell<Inner>>,
    next_retry: Option<Instant>,
    retry_attempt: u32,
    last_ping: Instant,
    _vis_cb: Option<Closure<dyn FnMut(Event)>>,
}

impl Drop for WebTransport {
    fn drop(&mut self) {
        if let Some(cb) = self._vis_cb.take() {
            if let Some(doc) = web_sys::window().and_then(|w| w.document()) {
                let _ = doc.remove_event_listener_with_callback("visibilitychange", cb.as_ref().unchecked_ref());
            }
        }
        self.inner.borrow_mut().ws = None;
    }
}

/// Computes the relay WebSocket URL (`ws(s)://<host>/__mcp_ws`), honoring
/// `window.__rswMcpRelayUrl` if configured.
pub fn relay_ws_url() -> Result<String, String> {
    let win = web_sys::window().ok_or_else(|| "No browser window".to_string())?;
    if let Ok(val) = js_sys::Reflect::get(&win, &JsValue::from_str("__rswMcpRelayUrl")) {
        if let Some(s) = val.as_string() {
            if !s.is_empty() {
                return Ok(s);
            }
        }
        if let Ok(func) = val.dyn_into::<js_sys::Function>() {
            if let Ok(res) = func.call0(&JsValue::NULL) {
                if let Some(s) = res.as_string() {
                    if !s.is_empty() {
                        return Ok(s);
                    }
                }
            }
        }
    }
    let loc = win.location();
    let proto = loc.protocol().unwrap_or_else(|_| "http:".into());
    let ws_proto = if proto == "https:" { "wss:" } else { "ws:" };
    let host = loc.host().map_err(|_| "Could not read browser host".to_string())?;
    Ok(format!("{ws_proto}//{host}/__mcp_ws"))
}

/// Computes the expected HTTP(S) MCP endpoint URL for `session_id` even before
/// the WebSocket finishes registering.
pub fn fallback_mcp_url(session_id: &str) -> String {
    if let Some(win) = web_sys::window() {
        if let Ok(val) = js_sys::Reflect::get(&win, &JsValue::from_str("__rswMcpPublicOrigin")) {
            if let Some(origin) = val.as_string() {
                let origin = origin.trim_end_matches('/');
                if !origin.is_empty() {
                    return format!("{origin}/__mcp/{session_id}");
                }
            }
        }
        let loc = win.location();
        if let (Ok(proto), Ok(host)) = (loc.protocol(), loc.host()) {
            return format!("{proto}//{host}/__mcp/{session_id}");
        }
    }
    format!("/__mcp/{session_id}")
}

fn is_doc_visible() -> bool {
    web_sys::window()
        .and_then(|w| w.document())
        .map(|d| d.visibility_state() == VisibilityState::Visible)
        .unwrap_or(true)
}

impl WebTransport {
    pub fn start(
        session_id: String,
        token: String,
        require_token: bool,
        info: J,
        ctx: egui::Context,
    ) -> Self {
        let inner = Rc::new(RefCell::new(Inner {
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
            visible: is_doc_visible(),
            dirty_reconnect: false,
            ctx: Some(ctx),
            ws: None,
        }));

        // Track visibilitychange (critical for iPhone Safari resume!)
        let vis_cb = {
            let inner_vis = inner.clone();
            let cb = Closure::<dyn FnMut(Event)>::new(move |_ev: Event| {
                let vis = is_doc_visible();
                let (open_ws, repaint_ctx) = {
                    let mut st = inner_vis.borrow_mut();
                    st.visible = vis;
                    let open_ws = st
                        .ws
                        .as_ref()
                        .filter(|a| a.ws.ready_state() == WebSocket::OPEN)
                        .map(|a| a.ws.clone());
                    if open_ws.is_none() && vis {
                        // Returned to foreground on iPhone Safari: reconnect immediately.
                        st.dirty_reconnect = true;
                    }
                    (open_ws, st.ctx.clone())
                };
                if let Some(ws) = open_ws {
                    let _ = ws.send_with_str(&json!({ "type": "visibility", "visible": vis }).to_string());
                }
                if let Some(c) = repaint_ctx {
                    c.request_repaint();
                }
            });
            if let Some(doc) = web_sys::window().and_then(|w| w.document()) {
                let _ = doc.add_event_listener_with_callback("visibilitychange", cb.as_ref().unchecked_ref());
            }
            Some(cb)
        };

        let mut t = WebTransport {
            inner,
            next_retry: None,
            retry_attempt: 0,
            last_ping: Instant::now(),
            _vis_cb: vis_cb,
        };
        t.connect_now();
        t
    }

    pub fn state(&self) -> WebState {
        self.inner.borrow().state.clone()
    }

    pub fn mcp_url(&self) -> Option<String> {
        self.inner.borrow().mcp_url.clone()
    }

    pub fn clients(&self) -> Vec<ClientInfo> {
        self.inner.borrow().clients.clone()
    }

    pub fn oauth_clients(&self) -> Vec<OAuthClient> {
        self.inner.borrow().oauth_clients.clone()
    }

    pub fn session_id(&self) -> String {
        self.inner.borrow().session_id.clone()
    }

    /// Updates token / require_token / place info and syncs to the relay.
    pub fn sync_settings(&mut self, token: &str, require_token: bool, info: &J, ctx: &egui::Context) {
        let to_send = {
            let mut st = self.inner.borrow_mut();
            st.ctx = Some(ctx.clone());
            let changed = st.token != token || st.require_token != require_token || st.info != *info;
            st.token = token.to_string();
            st.require_token = require_token;
            st.info = info.clone();
            if changed {
                st.ws
                    .as_ref()
                    .filter(|a| a.ws.ready_state() == WebSocket::OPEN)
                    .map(|a| {
                        let msg = json!({
                            "type": "settings",
                            "token": st.token,
                            "require_token": st.require_token,
                            "info": st.info,
                        });
                        (a.ws.clone(), msg.to_string())
                    })
            } else {
                None
            }
        };
        if let Some((ws, payload)) = to_send {
            let _ = ws.send_with_str(&payload);
        }
    }

    /// Drives reconnect timers & periodic keepalive pings.
    pub fn tick(&mut self, ctx: &egui::Context) {
        let (should_reconnect, state) = {
            let mut st = self.inner.borrow_mut();
            let dirty = std::mem::take(&mut st.dirty_reconnect);
            (dirty, st.state.clone())
        };
        if should_reconnect {
            self.retry_attempt = 0;
            self.next_retry = None;
            self.connect_now();
            return;
        }
        match state {
            WebState::Reconnecting { .. } => {
                if let Some(at) = self.next_retry {
                    if Instant::now() >= at {
                        self.next_retry = None;
                        self.connect_now();
                    } else {
                        ctx.request_repaint_after(Duration::from_millis(500));
                    }
                } else {
                    self.retry_attempt = self.retry_attempt.saturating_add(1);
                    let delay_ms = (500u64 << self.retry_attempt.min(4)).min(8000);
                    self.next_retry = Some(Instant::now() + Duration::from_millis(delay_ms));
                    ctx.request_repaint_after(Duration::from_millis(delay_ms));
                }
            }
            WebState::Connected => {
                self.retry_attempt = 0;
                self.next_retry = None;
                if self.last_ping.elapsed() >= Duration::from_secs(25) {
                    self.last_ping = Instant::now();
                    self.send_json(&json!({ "type": "ping" }));
                }
            }
            WebState::Connecting | WebState::Error(_) => {}
        }
    }

    pub fn drain_jobs(&mut self) -> Vec<Job> {
        self.inner.borrow_mut().incoming_jobs.drain(..).collect()
    }

    pub fn drain_auth_requests(&mut self) -> Vec<PendingAuth> {
        self.inner.borrow_mut().auth_requests.drain(..).collect()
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
        let ws = {
            let st = self.inner.borrow();
            st.ws
                .as_ref()
                .filter(|a| a.ws.ready_state() == WebSocket::OPEN)
                .map(|a| a.ws.clone())
        };
        if let Some(ws) = ws {
            let _ = ws.send_with_str(&v.to_string());
        }
    }

    fn connect_now(&mut self) {
        let url = match relay_ws_url() {
            Ok(u) => u,
            Err(e) => {
                self.inner.borrow_mut().state = WebState::Error(e);
                return;
            }
        };

        // Drop any old socket OUTSIDE the RefCell borrow so closing it can never
        // re-enter `onclose` while `self.inner` is borrowed.
        let old_ws = {
            let mut st = self.inner.borrow_mut();
            st.state = WebState::Connecting;
            st.ws.take()
        };
        drop(old_ws);

        let ws = match WebSocket::new(&url) {
            Ok(w) => w,
            Err(e) => {
                self.inner.borrow_mut().state = WebState::Error(format!("WebSocket failed: {e:?}"));
                return;
            }
        };

        // onopen: send `register` frame
        let inner_open = self.inner.clone();
        let ws_open = ws.clone();
        let onopen = Closure::<dyn FnMut(JsValue)>::new(move |_| {
            let (payload, repaint_ctx) = {
                let st = inner_open.borrow();
                let reg = json!({
                    "type": "register",
                    "session": st.session_id,
                    "token": st.token,
                    "require_token": st.require_token,
                    "info": st.info,
                    "visible": st.visible,
                });
                (reg.to_string(), st.ctx.clone())
            };
            let _ = ws_open.send_with_str(&payload);
            if let Some(c) = repaint_ctx {
                c.request_repaint();
            }
        });

        // onmessage: dispatch relay frames
        let inner_msg = self.inner.clone();
        let ws_msg = ws.clone();
        let onmessage = Closure::<dyn FnMut(MessageEvent)>::new(move |ev: MessageEvent| {
            let Some(text) = ev.data().as_string() else { return };
            let Ok(msg) = serde_json::from_str::<J>(&text) else { return };
            let kind = msg.get("type").and_then(|t| t.as_str()).unwrap_or("");
            match kind {
                "registered" => {
                    let mut st = inner_msg.borrow_mut();
                    st.state = WebState::Connected;
                    if let Some(u) = msg.get("mcp_url").and_then(|v| v.as_str()) {
                        st.mcp_url = Some(u.to_string());
                    }
                    if let Some(c) = &st.ctx {
                        c.request_repaint();
                    }
                }
                "clients" => {
                    let mut st = inner_msg.borrow_mut();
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
                    if let Some(c) = &st.ctx {
                        c.request_repaint();
                    }
                }
                "auth_request" => {
                    let auth_id = msg.get("auth_id").and_then(|v| v.as_str()).unwrap_or("").to_string();
                    let client_name = msg.get("client_name").and_then(|v| v.as_str()).unwrap_or("Web AI Client").to_string();
                    let client_id = msg.get("client_id").and_then(|v| v.as_str()).unwrap_or("").to_string();
                    if !auth_id.is_empty() {
                        let mut st = inner_msg.borrow_mut();
                        if !st.auth_requests.iter().any(|a| a.auth_id == auth_id) {
                            while st.auth_requests.len() >= MAX_AUTH_REQUESTS {
                                st.auth_requests.pop_front();
                            }
                            st.auth_requests.push_back(PendingAuth {
                                auth_id,
                                client_name,
                                client_id,
                                asked: Instant::now(),
                            });
                            if let Some(c) = &st.ctx {
                                c.request_repaint();
                            }
                        }
                    }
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
                            let resp = json!({ "jsonrpc": "2.0", "id": rpc_id, "error": { "code": -32602, "message": "tools/call needs a name" } });
                            let _ = ws_msg.send_with_str(&json!({ "type": "response", "id": req_id, "response": resp }).to_string());
                            return;
                        };
                        if super::tools::find(name).is_none() {
                            let resp = json!({ "jsonrpc": "2.0", "id": rpc_id, "error": { "code": -32602, "message": format!("Unknown tool: {name}") } });
                            let _ = ws_msg.send_with_str(&json!({ "type": "response", "id": req_id, "response": resp }).to_string());
                            return;
                        }
                        let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
                        let mut st = inner_msg.borrow_mut();
                        st.incoming_jobs.push_back(Job {
                            tool: name.to_string(),
                            args,
                            client,
                            reply: ReplySink::Web { req_id, rpc_id },
                        });
                        if let Some(c) = &st.ctx {
                            c.request_repaint();
                        }
                    } else {
                        let info = inner_msg.borrow().info.clone();
                        let mut unused = |_: &str, _: J| ToolResult::error("unexpected sync tool call");
                        let reply = handle_message(&rpc, &info, &mut unused);
                        let out = json!({
                            "type": "response",
                            "id": req_id,
                            "response": reply.response,
                            "initialized": reply.initialized,
                        });
                        let _ = ws_msg.send_with_str(&out.to_string());
                        if let Some(c) = &inner_msg.borrow().ctx {
                            c.request_repaint();
                        }
                    }
                }
                "error" => {
                    let message = msg.get("message").and_then(|v| v.as_str()).unwrap_or("relay error").to_string();
                    let mut st = inner_msg.borrow_mut();
                    st.state = WebState::Error(message);
                    if let Some(c) = &st.ctx {
                        c.request_repaint();
                    }
                }
                _ => {}
            }
        });

        // onerror
        let inner_err = self.inner.clone();
        let onerror = Closure::<dyn FnMut(ErrorEvent)>::new(move |ev: ErrorEvent| {
            let msg = ev.message();
            let repaint_ctx = {
                let mut st = inner_err.borrow_mut();
                if matches!(st.state, WebState::Connecting | WebState::Connected) {
                    st.state = WebState::Reconnecting {
                        attempt: 1,
                        reason: if msg.is_empty() { "relay connection error".into() } else { msg },
                    };
                }
                st.ctx.clone()
            };
            if let Some(c) = repaint_ctx {
                c.request_repaint();
            }
        });

        // onclose
        let inner_close = self.inner.clone();
        let onclose = Closure::<dyn FnMut(CloseEvent)>::new(move |ev: CloseEvent| {
            let reason = if ev.reason().is_empty() {
                format!("closed ({})", ev.code())
            } else {
                ev.reason()
            };
            let repaint_ctx = {
                let mut st = inner_close.borrow_mut();
                if !matches!(st.state, WebState::Error(_)) {
                    let next = match &st.state {
                        WebState::Reconnecting { attempt, .. } => attempt.saturating_add(1),
                        _ => 1,
                    };
                    st.state = WebState::Reconnecting { attempt: next, reason };
                }
                st.ctx.clone()
            };
            if let Some(c) = repaint_ctx {
                c.request_repaint();
            }
        });

        ws.set_onopen(Some(onopen.as_ref().unchecked_ref()));
        ws.set_onmessage(Some(onmessage.as_ref().unchecked_ref()));
        ws.set_onerror(Some(onerror.as_ref().unchecked_ref()));
        ws.set_onclose(Some(onclose.as_ref().unchecked_ref()));

        self.inner.borrow_mut().ws = Some(ActiveSocket {
            ws,
            _onopen: onopen,
            _onmessage: onmessage,
            _onerror: onerror,
            _onclose: onclose,
        });
    }
}
