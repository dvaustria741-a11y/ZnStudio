//! Luau run for an outside caller (the editor's MCP server) that wants the
//! chunk's return values back, not only its errors: the command bar's way
//! (a thread at the given identity, scripts' `_G` / `shared`, free to yield
//! with `task.wait`), with the outcome kept in a registry table the caller
//! polls each frame until the thread has finished.
//!
//! [`start`] loads the chunk and runs it up to its first yield; [`poll`]
//! reads the outcome once it is there (and drops the registry entry). The
//! values come back as JSON: numbers, strings, booleans and nil as they are,
//! tables as arrays or objects (nested up to [`MAX_DEPTH`], cycles cut),
//! Instances as their full name, other userdata as `tostring` gives them.

use mlua::{Lua, Table, Value};
use serde_json::{json, Map, Value as J};

use rustudio_engine::runtime::Side;

/// Nesting kept when a returned table is turned into JSON.
pub const MAX_DEPTH: usize = 8;
/// Entries kept per returned table.
pub const MAX_ITEMS: usize = 2000;

const WRAPPER: &str = r##"local f, sink = ...
local function keep(ok, ...)
	sink.n = select("#", ...)
	sink.values = { ... }
	sink.ok = ok
	sink.done = true
end
keep(xpcall(f, function(e)
	return debug.traceback(tostring(e), 2)
end))"##;

fn key(id: u64) -> String {
    format!("rustudio_mcp_eval_{id}")
}

/// Loads `code` and runs it on a new thread at identity `identity` until it
/// finishes or first yields. The runtime must be entered; call
/// `Runtime::dispatch` after.
pub fn start(lua: &Lua, code: &str, id: u64, identity: u8) -> Result<(), String> {
    start_with_env(lua, code, id, identity, "=mcp", |_| Ok(()))
}

/// Bind editor context as Luau values, without injecting source or changing shared globals.
pub fn start_with_env(
    lua: &Lua, code: &str, id: u64, identity: u8, label: &str,
    bind: impl FnOnce(&Table) -> mlua::Result<()>,
) -> Result<(), String> {
    rustudio_engine::runtime::security::with_main_identity(lua, identity, || -> mlua::Result<()> {
        // A script's environment (public globals, locked), as Studio's
        // command bar has: not the harness one, whose host globals (rustudio
        // internals) a game function called from here could reach with
        // getfenv(0).
        let env = rustudio_engine::globals_parity::new_env(lua, None)?;
        bind(&env)?;
        let f = lua.load(code).set_name(label).set_environment(env).into_function()?;
        let sink = lua.create_table()?;
        lua.set_named_registry_value(&key(id), sink.clone())?;
        let wrapper = lua.load(WRAPPER).set_name("=mcp").into_function()?;
        let th = rustudio_engine::runtime::domains::assets_cloud::scene::create_thread(lua, wrapper)?;
        th.resume::<mlua::MultiValue>((f, sink)).map(|_| ())
    })
    .map_err(|e| rustudio_engine::runtime::describe_error(&e))
}

/// The outcome of a [`start`]ed run once its thread is done:
/// `{"ok": true, "values": [...]}` or `{"ok": false, "error": "..."}`.
/// None while it is still running (yielded).
pub fn poll(lua: &Lua, id: u64) -> Option<J> {
    let sink: Table = lua.named_registry_value(&key(id)).ok()?;
    if !sink.raw_get::<bool>("done").unwrap_or(false) {
        return None;
    }
    let _ = lua.unset_named_registry_value(&key(id));
    let ok = sink.raw_get::<bool>("ok").unwrap_or(false);
    let n = sink.raw_get::<i64>("n").unwrap_or(0).max(0) as usize;
    let values: Option<Table> = sink.raw_get("values").ok();
    let list: Vec<Value> = (1..=n).map(|i| values.as_ref().and_then(|t| t.raw_get(i).ok()).unwrap_or(Value::Nil)).collect();
    if ok {
        Some(json!({ "ok": true, "values": list.iter().map(|v| to_json(lua, v, 0, &mut Vec::new())).collect::<Vec<_>>() }))
    } else {
        let error = list.first().map(|v| display(lua, v)).unwrap_or_else(|| "error".into());
        Some(json!({ "ok": false, "error": error }))
    }
}

/// Forgets a run (the caller gave up waiting); its thread may still finish.
pub fn forget(lua: &Lua, id: u64) {
    let _ = lua.unset_named_registry_value(&key(id));
}

fn display(lua: &Lua, v: &Value) -> String {
    match v {
        Value::String(s) => s.to_string_lossy(),
        _ => lua
            .globals()
            .get::<mlua::Function>("tostring")
            .and_then(|f| f.call::<String>(v.clone()))
            .unwrap_or_else(|_| format!("{v:?}")),
    }
}

fn typeof_name(lua: &Lua, v: &Value) -> Option<String> {
    lua.globals().get::<mlua::Function>("typeof").ok()?.call::<String>(v.clone()).ok()
}

/// A Lua value as JSON (see the module doc).
pub fn to_json(lua: &Lua, v: &Value, depth: usize, seen: &mut Vec<*const std::ffi::c_void>) -> J {
    match v {
        Value::Nil => J::Null,
        Value::Boolean(b) => J::Bool(*b),
        Value::Integer(i) => json!(i),
        Value::Number(n) if n.is_finite() => json!(n),
        Value::Number(n) => J::String(n.to_string()),
        Value::String(s) => J::String(s.to_string_lossy()),
        Value::Table(t) => {
            let ptr = t.to_pointer();
            if depth >= MAX_DEPTH || seen.contains(&ptr) {
                return J::String(if depth >= MAX_DEPTH { "<table: nested too deep>".into() } else { "<table: cycle>".into() });
            }
            seen.push(ptr);
            let len = t.raw_len();
            let mut count = 0usize;
            let mut sequence = true;
            let mut entries: Vec<(Value, Value)> = Vec::new();
            for pair in t.pairs::<Value, Value>() {
                let Ok((k, val)) = pair else { continue };
                count += 1;
                if !matches!(k, Value::Integer(i) if i >= 1 && (i as usize) <= len) {
                    sequence = false;
                }
                if entries.len() < MAX_ITEMS {
                    entries.push((k, val));
                }
            }
            let out = if sequence && count == len {
                let mut items = vec![J::Null; len.min(MAX_ITEMS)];
                for (k, val) in &entries {
                    if let Value::Integer(i) = k {
                        if let Some(slot) = items.get_mut(*i as usize - 1) {
                            *slot = to_json(lua, val, depth + 1, seen);
                        }
                    }
                }
                if len > MAX_ITEMS {
                    items.push(J::String(format!("<{} more>", len - MAX_ITEMS)));
                }
                J::Array(items)
            } else {
                let mut map = Map::new();
                for (k, val) in &entries {
                    map.insert(display(lua, k), to_json(lua, val, depth + 1, seen));
                }
                if count > MAX_ITEMS {
                    map.insert("<more>".into(), json!(count - MAX_ITEMS));
                }
                J::Object(map)
            };
            seen.pop();
            out
        }
        Value::UserData(_) => match typeof_name(lua, v).as_deref() {
            Some("Instance") => {
                let full = lua
                    .load("local v = ... return v:GetFullName()")
                    .into_function()
                    .and_then(|f| f.call::<String>(v.clone()))
                    .ok();
                J::String(full.unwrap_or_else(|| display(lua, v)))
            }
            Some(t) => J::String(format!("{t}({})", display(lua, v))),
            None => J::String(display(lua, v)),
        },
        _ => J::String(display(lua, v)),
    }
}

/// Bind a yielding command to the same VM even after switching views.
#[derive(Clone, Copy)]
pub enum CommandTarget {
    Server,
    Client(u64),
}

impl crate::game::Game {
    pub fn command_target(&self) -> Option<CommandTarget> {
        let s = self.play.as_ref()?;
        let client = if s.multi_window {
            s.inspected_client.or(s.focused_client)
        } else {
            (s.showing == Side::Client).then_some(s.viewed_client)
        };
        Some(match client {
            Some(i) => {
                let id = if s.multi_window {
                    s.client_windows.get(i).map(|w| w.client_id)
                } else {
                    None
                }
                .or_else(|| s.client_ids.get(i).copied())
                .unwrap_or((i + 1) as u64);
                CommandTarget::Client(id)
            }
            None => CommandTarget::Server,
        })
    }

    /// Run or poll in the target client, never in the worker's current slot.
    fn with_command_target<T: Send + 'static>(
        &mut self, target: CommandTarget,
        f: impl FnOnce(&Lua) -> T + Send + 'static,
    ) -> Option<T> {
        if let CommandTarget::Client(id) = target {
            if self.local_client_in_front().is_some() {
                return self
                    .on_local_client(id, move |game| {
                        game.with_side(Side::Client, |rt, _, _| {
                            let value = f(&rt.lua);
                            rt.dispatch();
                            value
                        })
                    })
                    .flatten();
            }
        }
        if self.play_thread.is_some() {
            return self.on_play_worker(move |game| game.with_command_target(target, f)).flatten();
        }
        let slot = match target {
            CommandTarget::Server => None,
            CommandTarget::Client(id) => {
                let s = self.play.as_ref()?;
                let idx = s.client_ids.iter().position(|&cid| cid == id).or_else(|| {
                    (s.client_ids.is_empty() && id == 1 && s.client.is_some()).then_some(0)
                })?;
                Some(idx)
            }
        };
        self.server_front();
        let side = if let Some(idx) = slot {
            self.swap_client(idx);
            Side::Client
        } else {
            Side::Server
        };
        let result = self.with_side(side, |rt, _, _| {
            let value = f(&rt.lua);
            rt.dispatch();
            value
        });
        self.shown_front();
        result
    }

    pub fn command_start(&mut self, target: CommandTarget, code: &str, id: u64) -> Result<(), String> {
        let code = code.to_owned();
        self.with_command_target(target, move |lua| {
            start(lua, &code, id, rustudio_engine::runtime::security::COMMAND)
        }).unwrap_or_else(|| Err("Play target is no longer available".into()))
    }

    pub fn command_poll(&mut self, target: CommandTarget, id: u64) -> Option<J> {
        self.with_command_target(target, move |lua| poll(lua, id)).unwrap_or_else(|| {
            Some(json!({"ok": false, "error": "Play target closed before the command finished"}))
        })
    }

    /// [`start`] on a Play side (the worker's game when Play is threaded; the
    /// client in front, on its own thread, when it has one).
    pub fn mcp_eval_start(&mut self, side: Side, code: &str, id: u64) -> Result<(), String> {
        if let Some(client) = (side == Side::Client).then(|| self.local_client_in_front()).flatten() {
            let code = code.to_owned();
            self.on_local_client(client, move |game| game.mcp_eval_start(side, &code, id))
                .unwrap_or_else(|| Err("The client has not joined yet".into()))?;
            self.note_client_eval(id, client);
            return Ok(());
        }
        if self.play_thread.is_some() {
            let code = code.to_owned();
            return self.on_play_worker(move |game| game.mcp_eval_start(side, &code, id)).unwrap_or_else(|| Err("Play stopped".into()));
        }
        let identity = rustudio_engine::runtime::security::COMMAND;
        if side == Side::Client {
            let Some((target, prev, cid)) = self.play.as_ref().and_then(|s| {
                if s.client_count == 0 {
                    return None;
                }
                let target = self
                    .focused_play_client()
                    .unwrap_or(s.viewed_client)
                    .min(s.client_count - 1);
                let cid = s.client_ids.get(target).copied().unwrap_or(target as u64 + 1);
                Some((target, s.active_client, cid))
            }) else {
                return Err(format!("Play has no {side:?} side"));
            };
            self.server_front();
            self.swap_client(target);
            let res = self
                .with_side(Side::Client, |rt, _, _| {
                    let r = start(&rt.lua, code, id, identity);
                    rt.dispatch();
                    r
                })
                .unwrap_or_else(|| Err(format!("Play has no {side:?} side")));
            self.swap_client(prev);
            self.shown_front();
            if res.is_ok() {
                if let Some(s) = self.play.as_mut() {
                    s.client_evals.insert(id, cid);
                }
            }
            return res;
        }
        self.with_play_side(side, |rt, _, _| {
            let r = start(&rt.lua, code, id, identity);
            rt.dispatch();
            r
        })
        .unwrap_or_else(|| Err(format!("Play has no {side:?} side")))
    }

    /// [`poll`] on a Play side: Some(outcome) once done, or an error outcome
    /// when the side is gone.
    pub fn mcp_eval_poll(&mut self, side: Side, id: u64) -> Option<J> {
        if let Some(client) = self.client_eval(id) {
            let outcome = self
                .on_local_client(client, move |game| game.mcp_eval_poll(side, id))
                .unwrap_or_else(|| Some(json!({ "ok": false, "error": "The client left before the chunk finished" })));
            if outcome.is_some() {
                self.end_client_eval(id);
            }
            return outcome;
        }
        if self.play_thread.is_some() {
            return self.on_play_worker(move |game| game.mcp_eval_poll(side, id)).unwrap_or_else(|| Some(json!({ "ok": false, "error": "Play stopped" })));
        }
        if !self.is_playing() {
            return Some(json!({ "ok": false, "error": "Play stopped before the chunk finished" }));
        }
        if side == Side::Client {
            let pinned = self.play.as_ref().and_then(|s| s.client_evals.get(&id).copied());
            if let Some(cid) = pinned {
                let slot = self.play.as_ref().and_then(|s| {
                    if s.client_ids.is_empty() {
                        (s.client_count > 0).then_some(0)
                    } else {
                        s.client_ids.iter().position(|&c| c == cid)
                    }
                });
                let Some(target) = slot else {
                    if let Some(s) = self.play.as_mut() {
                        s.client_evals.remove(&id);
                    }
                    return Some(json!({ "ok": false, "error": "The client left before the chunk finished" }));
                };
                let prev = self.play.as_ref().map_or(0, |s| s.active_client);
                self.server_front();
                self.swap_client(target);
                let outcome = self
                    .with_side(Side::Client, |rt, _, _| poll(&rt.lua, id))
                    .unwrap_or_else(|| Some(json!({ "ok": false, "error": format!("Play has no {side:?} side") })));
                self.swap_client(prev);
                self.shown_front();
                if outcome.is_some() {
                    if let Some(s) = self.play.as_mut() {
                        s.client_evals.remove(&id);
                    }
                }
                return outcome;
            }
        }
        self.with_play_side(side, |rt, _, _| poll(&rt.lua, id)).unwrap_or_else(|| Some(json!({ "ok": false, "error": format!("Play has no {side:?} side") })))
    }

    /// Drops a run's outcome slot (the caller timed out).
    pub fn mcp_eval_forget(&mut self, side: Side, id: u64) {
        if let Some(client) = self.client_eval(id) {
            let _ = self.on_local_client(client, move |game| game.mcp_eval_forget(side, id));
            self.end_client_eval(id);
            return;
        }
        if self.play_thread.is_some() {
            let _ = self.on_play_worker(move |game| game.mcp_eval_forget(side, id));
            return;
        }
        if side == Side::Client {
            let pinned = self.play.as_mut().and_then(|s| s.client_evals.remove(&id));
            if let Some(cid) = pinned {
                if let Some(target) = self.play.as_ref().and_then(|s| {
                    if s.client_ids.is_empty() {
                        (s.client_count > 0).then_some(0)
                    } else {
                        s.client_ids.iter().position(|&c| c == cid)
                    }
                }) {
                    let prev = self.play.as_ref().map_or(0, |s| s.active_client);
                    self.server_front();
                    self.swap_client(target);
                    let _ = self.with_side(Side::Client, |rt, _, _| forget(&rt.lua, id));
                    self.swap_client(prev);
                    self.shown_front();
                }
                return;
            }
        }
        let _ = self.with_play_side(side, |rt, _, _| forget(&rt.lua, id));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_become_json() {
        let lua = Lua::new();
        let t: Value = lua.load(r#"return { 1, "two", true, { x = 1.5 } }"#).eval().unwrap();
        let j = to_json(&lua, &t, 0, &mut Vec::new());
        assert_eq!(j, json!([1, "two", true, { "x": 1.5 }]));
        let m: Value = lua.load(r#"local t = { a = 1 } t.self = t return t"#).eval().unwrap();
        let j = to_json(&lua, &m, 0, &mut Vec::new());
        assert_eq!(j["a"], json!(1));
        assert_eq!(j["self"], json!("<table: cycle>"));
        let holes: Value = lua.load(r#"return { [1] = 1, [3] = 3 }"#).eval().unwrap();
        assert!(to_json(&lua, &holes, 0, &mut Vec::new()).is_object());
    }

    /// The chunk runs in a script's environment: neither its env nor its
    /// thread's (getfenv(0)) reaches the host globals (rustudio internals).
    #[test]
    fn eval_env_hides_host_globals() {
        use rustudio_engine::runtime::{RunMode, Runtime, World};
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(rustudio_core::doc::Document::new_place(), RunMode::Run));
        rt.bind_globals().unwrap();
        let code = "return getfenv(0).__rs_caller_script == nil, getfenv().__rs_caller_script == nil, typeof(game)";
        start(&rt.lua, code, 1, rustudio_engine::runtime::security::COMMAND).unwrap();
        rt.dispatch();
        assert_eq!(poll(&rt.lua, 1), Some(json!({ "ok": true, "values": [true, true, "Instance"] })));
        rt.leave();
    }
}
