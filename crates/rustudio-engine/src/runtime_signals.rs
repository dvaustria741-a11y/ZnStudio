//! When signal handlers run: Workspace.SignalBehavior.
//!
//! Studio's own docs (content/api_docs/en-us.json): `Default` is "currently
//! equivalent to Immediate"; `Immediate` resumes handlers when the event
//! occurs; `Deferred` resumes them at resumption points; `AncestryDeferred`
//! defers only events triggered by changes in ancestry. The property is
//! NotScriptable (scripts can't read or set it); place files save it as
//! `SignalBehavior2` (rbx-dom's database), so both names are read here.
//!
//! Immediate fires are queued in `World::now` by `World::fire` (it holds the
//! World borrow, so it can't call Lua) and run by `flush_immediate` at the
//! script API boundary: after the engine call (method, property read/write,
//! the Lua services' `__rs_fire`) has returned and dropped every engine
//! borrow, before control goes back to the calling script. So, as in
//! Studio, `x.Value = 1` has run every Changed handler when the next line
//! starts, CaptureFocus has run Focused, and Parent set has run ChildAdded /
//! DescendantAdded. A flush never starts while World, Signals, Sched or
//! Cache is borrowed further up the stack (Rust code calling into Lua while
//! holding one); those fires stay queued and run at the next boundary or at
//! `Runtime::dispatch`. Engine fires made outside scripts (frame steps,
//! input) run at the next `dispatch`, before deferred threads.
//!
//! Re-entrancy limits :
//! - Deferred: handlers and task.defer share one invocation depth. A rejected
//!   wait stays suspended; a rejected Once is consumed just like a normal fire.
//! - Immediate: "Maximum event re-entrancy depth exceeded for {}.{} when
//! calling {} on line {} in {}". The
//!   depth constant for this path wasn't located; it uses the same 80.
//! - ScriptContext.Error, immediate: an error its own handler raises fires it
//!   again inside that handler, so the depth above ends a handler that always
//!   raises. At the limit the outermost fire drops the errors still queued:
//!   with two such handlers each level would otherwise fire two more, and the
//!   script timeout can't end that (past it every handler raises at once).
//!   Dropping them is an estimate: Studio's own cut wasn't measured.

use super::*;

/// Deferred and immediate re-entrancy limit (MaxDeferReentrancyDepth's default).
pub const MAX_REENTRANCY: u32 = 80;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SignalMode {
    Immediate,
    Deferred,
    AncestryDeferred,
}

/// Events an ancestry change fires (AncestryDeferred defers only these).
const ANCESTRY_EVENTS: &[&str] = &[
    "AncestryChanged",
    "ChildAdded",
    "ChildRemoved",
    "DescendantAdded",
    "DescendantRemoving",
    "Changed:Parent",
];

impl SignalMode {
    /// Workspace.SignalBehavior of a loaded place (Default = Immediate).
    /// AuthorityMode Server plays Deferred whatever the file says
    /// (rustudio_core::authority).
    pub fn of(doc: &Document) -> Self {
        if rustudio_core::authority::mode(doc) == rustudio_core::authority::Mode::Server {
            return SignalMode::Deferred;
        }
        let dom = &doc.dom;
        let Some(ws) = doc.find_child(dom.root_ref(), "Workspace") else {
            return SignalMode::Immediate;
        };
        let Some(inst) = dom.get_by_ref(ws) else {
            return SignalMode::Immediate;
        };
        let v = ["SignalBehavior", "SignalBehavior2", "SignalBehaviorStorage"]
            .iter()
            .find_map(|k| match inst.properties.get(&ustr(k)) {
                Some(Variant::Enum(e)) => Some(e.to_u32()),
                _ => None,
            });
        Self::from_value(v.unwrap_or(0))
    }

    pub fn from_value(v: u32) -> Self {
        match v {
            2 => SignalMode::Deferred,
            3 => SignalMode::AncestryDeferred,
            _ => SignalMode::Immediate,
        }
    }

    /// Whether a fire of `name` waits for a resumption point.
    pub fn defers(self, name: &str, args: &[Value]) -> bool {
        match self {
            SignalMode::Immediate => false,
            SignalMode::Deferred => true,
            SignalMode::AncestryDeferred => {
                ANCESTRY_EVENTS.contains(&name)
                    || name == "Changed"
                        && matches!(args.first(), Some(Value::String(s)) if s.as_bytes() == b"Parent".as_slice())
            }
        }
    }
}

/// Immediate re-entrancy depth per (instance, event) while its handlers run.
#[derive(Default)]
pub struct Reentry {
    pub map: rustc_hash::FxHashMap<(Ref, rbx_dom_weak::Ustr), u32>,
    pub inline: Option<((Ref, rbx_dom_weak::Ustr), u32)>,
    /// ScriptContext.Error reached the limit: its fires are dropped until
    /// the outermost one returns.
    errors_cut: bool,
}

impl Reentry {
    #[inline(always)]
    pub fn enter(&mut self, key: (Ref, rbx_dom_weak::Ustr)) -> u32 {
        match &mut self.inline {
            None if self.map.is_empty() => {
                self.inline = Some((key, 1));
                1
            }
            Some((k, d)) if *k == key => {
                *d += 1;
                *d
            }
            _ => {
                if let Some((ik, id)) = self.inline.take() {
                    *self.map.entry(ik).or_default() += id;
                }
                let d = self.map.entry(key).or_default();
                *d += 1;
                *d
            }
        }
    }

    #[inline(always)]
    pub fn leave(&mut self, key: &(Ref, rbx_dom_weak::Ustr)) {
        if let Some((k, d)) = &mut self.inline {
            if k == key {
                if *d <= 1 {
                    self.inline = None;
                } else {
                    *d -= 1;
                }
                return;
            }
        }
        if let Some(d) = self.map.get_mut(key) {
            *d = d.saturating_sub(1);
            if *d == 0 {
                self.map.remove(key);
            }
        }
    }
}

/// Whether every piece of runtime state a handler touches is free to borrow.
fn state_free(lua: &Lua) -> bool {
    fn free<T: 'static>(lua: &Lua) -> bool {
        matches!(lua.try_app_data_mut::<T>(), Ok(Some(_)))
    }
    free::<Signals>(lua) && free::<Sched>(lua) && free::<Cache>(lua) && free::<Reentry>(lua)
}

/// Runs the handlers of every immediate fire queued so far, in fire order.
/// Fires their handlers make run inside them (depth first), as in Studio.
pub fn flush_immediate(lua: &Lua) {
    loop {
        let batch = match lua.try_app_data_mut::<World>() {
            Ok(Some(mut w)) if !w.now.is_empty() => std::mem::take(&mut w.now),
            _ => return,
        };
        if !state_free(lua) {
            if let Ok(Some(mut w)) = lua.try_app_data_mut::<World>() {
                let later = std::mem::replace(&mut w.now, batch);
                w.now.extend(later);
            }
            return;
        }
        let mut it = batch.into_iter();
        while let Some((r, name, args, seq)) = it.next() {
            // A native frame step (domains::anim::hook_after) at its place.
            if name.as_str().starts_with('\0') {
                domains::anim::run_hook(lua, name.as_str(), &args);
                continue;
            }
            if !deliver_immediate(lua, r, name, args, seq) {
                // State got borrowed under us: keep the rest for later.
                if let Ok(Some(mut w)) = lua.try_app_data_mut::<World>() {
                    let later = std::mem::take(&mut w.now);
                    w.now.extend(it);
                    w.now.extend(later);
                }
                return;
            }
        }
    }
}

/// The event's name as Studio prints it ("Changed:Value" → "Changed").
fn event_name(key: &str) -> &str {
    key.split(':').next().unwrap_or(key)
}

fn class_of(lua: &Lua, r: Ref) -> String {
    world(lua)
        .ok()
        .and_then(|w| w.d().dom.get_by_ref(r).map(|i| i.class.to_string()))
        .unwrap_or_default()
}

fn deliver_immediate(lua: &Lua, r: Ref, name: rbx_dom_weak::Ustr, args: Vec<Value>, seq: u64) -> bool {
    let key = (r, name);
    let depth = match unsafe { lua.with_fast_slot_mut::<SLOT_REENTRY, Reentry, _>(|re| re.enter(key)) } {
        Some(d) => d,
        None => return false,
    };
    let is_error = name == rustudio_core::ukey!("Error");
    if is_error && unsafe { lua.with_fast_slot_mut::<SLOT_REENTRY, Reentry, _>(|re| re.errors_cut) } == Some(true) {
        // Dropped: this chain of errors was cut already.
    } else if depth > MAX_REENTRANCY && has_handlers(lua, &key, seq) {
        let (func, line, src) = signals(lua)
            .ok()
            .and_then(|s| s.conns.get(&key).and_then(|v| v.first().map(|c| c.func.info())))
            .map(|i| {
                (
                    i.name.unwrap_or_default(),
                    i.line_defined.unwrap_or(0),
                    i.short_src.or(i.source).unwrap_or_default().trim_start_matches('=').to_string(),
                )
            })
            .unwrap_or_default();
        let msg = format!(
            "Maximum event re-entrancy depth exceeded for {}.{} when calling {} on line {} in {}",
            class_of(lua, r),
            event_name(&super::sig_text(lua, key.1.as_str())),
            func,
            line,
            src
        );
        if let Ok(mut w) = world(lua) {
            w.output.push((Level::Error, msg));
        }
        if is_error {
            unsafe {
                lua.with_fast_slot_mut::<SLOT_REENTRY, Reentry, _>(|re| re.errors_cut = true);
            }
        }
    } else {
        deliver(lua, &key, args, seq);
        if is_error {
            // The errors its handlers raised, one level deeper. Left to
            // flush_immediate's own loop they'd start again from depth 1,
            // forever when a handler always raises.
            flush_immediate(lua);
        }
    }
    unsafe {
        lua.with_fast_slot_mut::<SLOT_REENTRY, Reentry, _>(|re| {
            re.leave(&key);
            if is_error && depth == 1 {
                re.errors_cut = false;
            }
        });
    }
    true
}

/// At the limit a Wait subscription is consumed at the fire, even though
/// its thread cannot be resumed. Later subscriptions are unaffected.
fn reject_waiters(s: &mut Signals, key: &(Ref, rbx_dom_weak::Ustr), seq: u64) -> usize {
    let Some(list) = s.waiters.get_mut(key) else { return 0 };
    let before = list.len();
    list.retain(|(id, th)| {
        if *id > seq { return true }
        s.waiter_threads.remove(&(th.to_pointer() as usize));
        false
    });
    let count = before - list.len();
    if list.is_empty() { s.waiters.remove(key); }
    count
}

fn log_waiter_cuts(w: &mut World, count: usize) {
    for _ in 0..count {
        w.output.push((Level::Error, format!("Maximum re-entrancy depth ({MAX_REENTRANCY}) exceeded")));
    }
}

pub(super) fn reject_defer(lua: &Lua) {
    let Ok(mut w) = world(lua) else { return };
    // A Wait resumption and task.defer report at scheduling time, before
    // the corresponding handler diagnostics at the next dispatch point.
    if let Ok(mut s) = signals(lua) {
        if !s.waiters.is_empty() {
            let count = w.events.iter().filter(|e| e.4 >= MAX_REENTRANCY)
                .map(|e| reject_waiters(&mut s, &(e.0, e.1), e.3)).sum();
            log_waiter_cuts(&mut w, count);
        }
    }
    w.output.push((Level::Error, format!("Maximum re-entrancy depth ({MAX_REENTRANCY}) exceeded calling task.defer")));
}

fn reject_signal(lua: &Lua, key: &(Ref, rbx_dom_weak::Ustr), seq: u64) {
    let Ok(mut s) = signals(lua) else { return };
    let waits = reject_waiters(&mut s, key, seq);
    let mut errors = Vec::new();
    for retired in [false, true] {
        let list = if retired {
            s.retired.get(key).filter(|(cut, _)| seq <= *cut).map(|(_, v)| v)
        } else {
            s.conns.get(key).map(|v| &**v)
        };
        let Some(list) = list else { continue };
        let mut once = false;
        for c in list.iter().rev().filter(|c| c.id <= seq) {
            errors.push(c.func.info());
            once |= c.once;
        }
        if once { s.remove_connections(key, retired, |c| c.once && c.id <= seq); }
    }
    drop(s);
    if waits != 0 || !errors.is_empty() {
        actor_scheduler::forget(lua, key);
        prune_listener(lua, key.0);
    }
    let name = super::sig_text(lua, key.1.as_str());
    let event = match name.strip_prefix("Changed:") {
        Some(prop) => format!("Object.{prop}Changed"),
        None => format!("{}.{}", class_of(lua, key.0), event_name(&name)),
    };
    if let Ok(mut w) = world(lua) {
        log_waiter_cuts(&mut w, waits);
        for info in errors {
            let func = info.name.as_deref().filter(|n| !n.is_empty()).unwrap_or("anonymous function");
            let line = info.line_defined.unwrap_or(0);
            let src = info.short_src.or(info.source).unwrap_or_default();
            w.output.push((Level::Error, format!(
                "Maximum event re-entrancy depth exceeded for {event} when calling {func} on line {line} in {}",
                src.trim_start_matches('='))));
        }
    }
}

pub(super) fn deliver_collection(lua: &Lua, args: &[Value], depth: u32) {
    if depth >= MAX_REENTRANCY { return }
    let prev = world(lua).map(|mut w| std::mem::replace(&mut w.defer_depth, depth + 1)).ok();
    domains::services::run_collection_hook(lua, args);
    if let (Some(p), Ok(mut w)) = (prev, world(lua)) { w.defer_depth = p; }
}

/// Runs a deferred fire's handlers at a resumption point; fires they make
/// are one level deeper.
pub fn deliver_deferred(lua: &Lua, r: Ref, name: rbx_dom_weak::Ustr, args: Vec<Value>, seq: u64, depth: u32) {
    let key = (r, name);
    if depth >= MAX_REENTRANCY {
        reject_signal(lua, &key, seq);
        return;
    }
    let prev = world(lua).map(|mut w| std::mem::replace(&mut w.defer_depth, depth + 1)).ok();
    deliver(lua, &key, args, seq);
    if let (Some(p), Ok(mut w)) = (prev, world(lua)) {
        w.defer_depth = p;
    }
}

/// Whether anything is connected to (or waiting on) the event.
fn has_handlers(lua: &Lua, key: &(Ref, rbx_dom_weak::Ustr), seq: u64) -> bool {
    signals(lua).is_ok_and(|s| {
        s.conns.get(key).is_some_and(|v| !v.is_empty())
            || s.waiters.get(key).is_some_and(|v| !v.is_empty())
            || !s.retired.is_empty()
                && s.retired.get(key)
                    .is_some_and(|(cutoff, v)| seq <= *cutoff && !v.is_empty())
    })
}

/// Whether any event in `names` has a live connection or waiter on `r`.
pub(crate) fn has_any_handler(lua: &Lua, r: Ref, names: &[&str]) -> bool {
    if !world(lua).is_ok_and(|w| w.listening.contains(&r)) {
        return false;
    }
    signals(lua).is_ok_and(|s| {
        names.iter().any(|&name| {
            let key = (r, rbx_dom_weak::ustr(name));
            s.conns.get(&key).is_some_and(|v| !v.is_empty())
                || s.waiters.get(&key).is_some_and(|v| !v.is_empty())
        })
    })
}

/// Delivers an event immediately to either non-CORE (`core_only = false`) or
/// CORE (`core_only = true`) connections. Used by TextChatService so game
/// listeners on MessageReceived / BubbleDisplayed run in Studio's exact order
/// before OnChatWindowAdded / OnBubbleAdded populate message properties for
/// CoreScripts (ExpChat).
pub(crate) fn deliver_filtered(lua: &Lua, r: Ref, name: &str, args: &[Value], core_only: bool) {
    let seq = world(lua).map(|w| w.conn_seq).unwrap_or(u64::MAX);
    let key = (r, rbx_dom_weak::ustr(name));
    let (funcs, waiters, removed) = {
        let Ok(mut s) = signals(lua) else { return };
        let funcs: Vec<(Function, u8, Option<Ref>, Option<Table>, bool)> = s
            .conns
            .get(&key)
            .map(|v| {
                v.iter()
                    .filter(|c| c.id <= seq && ((c.ident >= super::security::CORE) == core_only))
                    .map(|c| (c.func.clone(), c.ident, c.owner, c.env.clone(), c.parallel))
                    .collect()
            })
            .unwrap_or_default();
        let mut removed = s.remove_connections(&key, false, |c| {
            c.once && c.id <= seq && ((c.ident >= super::security::CORE) == core_only)
        });
        let waiters = if !core_only {
            let now = s.take_waiters(&key, seq);
            removed |= !now.is_empty() && !s.waiters.contains_key(&key);
            now.into_iter().map(|(_, t)| t).collect::<Vec<Thread>>()
        } else {
            Vec::new()
        };
        (funcs, waiters, removed)
    };
    if removed {
        actor_scheduler::forget(lua, &key);
        super::prune_listener(lua, key.0);
    }
    for (f, ident, owner, env, parallel) in funcs {
        let th = actor_vm::signal_thread(lua, &f, parallel).inspect(|th| {
            super::security::set(th, ident);
            super::security::set_script(lua, th, owner);
            crate::globals_parity::set_thread_env(lua, th, env.as_ref());
        });
        match th {
            Ok(th) => resume(lua, &th, args.to_vec()),
            Err(e) => report(lua, &e),
        }
    }
    for th in waiters {
        resume(lua, &th, args.to_vec());
    }
}

/// Pushes `args` directly onto Luau thread stack `co` (fast primitive C pushes,
/// zero `MultiValue` / `VecDeque` allocation).
#[inline]
unsafe fn push_args_raw(raw: &mlua::state::RawLua, cur: *mut mlua::ffi::lua_State, co: *mut mlua::ffi::lua_State, args: &[Value]) -> std::ffi::c_int {
    use mlua::ffi;
    unsafe {
        let n = args.len() as std::ffi::c_int;
        if n == 0 {
            return 0;
        }
        ffi::luaL_checkstack(co, n + 2, std::ptr::null());
        for v in args {
            match v {
                Value::Nil => ffi::lua_pushnil(co),
                Value::Boolean(b) => ffi::lua_pushboolean(co, *b as _),
                Value::Integer(i) => ffi::lua_pushnumber(co, *i as f64),
                Value::Number(x) => ffi::lua_pushnumber(co, *x),
                Value::Vector(vec) => ffi::lua_pushvector(co, vec.x(), vec.y(), vec.z()),
                other => {
                    let _ = raw.push_value(other);
                    ffi::lua_xmove(cur, co, 1);
                }
            }
        }
        n
    }
}

/// The thread a run of connection `c`'s handler starts on, and whether it is
/// new (its function already on it). Measured in a 0.747 client and server
/// (REE engine_threads "handler-threads two-connections 010010" and
/// "after-wait-and-error", callback_threads "handler-delay",
/// "handler-setfenv"): the thread the connection's last run returned on
/// (not one that yielded or raised), rawequal to the one before, keeping
/// what that run gave it (its memory category, its `getfenv(0)`) even while
/// a resumption it queued is pending (task.wait in it then raises); else a
/// new one, taking the memory category its connecting thread has now
/// ("connector m1:parity-connector") and the connection's environment.
fn conn_thread(lua: &Lua, c: &Conn) -> mlua::Result<(Thread, bool)> {
    if let Some(th) = c.kept.take() {
        if th.status() == ThreadStatus::Finished {
            return Ok((th, false));
        }
    }
    let th = if c.parallel || super::in_actor_vm(lua) {
        actor_vm::signal_thread(lua, &c.func, c.parallel)?
    } else {
        domains::assets_cloud::scene::create_thread(lua, c.func.clone())?
    };
    super::security::set_fresh(&th, c.ident);
    super::security::set_script(lua, &th, c.owner);
    crate::globals_parity::set_thread_env(lua, &th, c.env.as_ref());
    crate::globals_parity::copy_memory_category(c.connector, th.to_pointer() as usize);
    Ok((th, true))
}

/// Runs a handler on `th` straight through `lua_resume`: `f` first goes back
/// to the bottom of a reused thread. True when the run returned.
#[inline]
fn run_handler_direct(lua: &Lua, th: &Thread, f: Option<&Function>, args: &[Value]) -> bool {
    use mlua::ffi;
    let co = th.state();
    let status = unsafe {
        lua.exec_raw_lua(|raw| {
            let cur = raw.state();
            ffi::luaL_checkstack(co, args.len() as std::ffi::c_int + 4, std::ptr::null());
            if let Some(f) = f {
                ffi::lua_xpush(Lua::rs_ref_thread(cur), co, f.rs_ref_index());
            }
            let nargs = push_args_raw(raw, cur, co, args);
            let mut nres: std::ffi::c_int = 0;
            super::note_entry_raw(cur);
            let st = ffi::lua_resume(co, cur, nargs, &mut nres);
            if st == ffi::LUA_OK || st == ffi::LUA_YIELD {
                ffi::lua_settop(co, 0);
            }
            st
        })
    };
    if status == ffi::LUA_OK {
        return true;
    }
    if status != ffi::LUA_YIELD {
        let err = unsafe { lua.exec_raw_lua(|raw| raw.rs_pop_error(co, status)) };
        report_frames(lua, &err, thread_frames(lua, th));
    }
    false
}

/// Runs connection `id` of `key` alone, if it is still connected (a fire
/// replayed for it: runtime.rs replay_equipped); a Once one is used up.
pub(super) fn run_connection(lua: &Lua, key: &(Ref, rbx_dom_weak::Ustr), id: u64, args: Vec<Value>) {
    let (conn, removed) = {
        let Ok(mut s) = signals(lua) else { return };
        let conn = s.conns.get(key).and_then(|v| v.iter().find(|c| c.id == id).cloned());
        let removed = conn.as_ref().is_some_and(|c| c.once) && s.remove_conn_by_id(key, id);
        (conn, removed)
    };
    let Some(conn) = conn else { return };
    invoke_handler(lua, &key.1, &conn, std::borrow::Cow::Owned(args));
    if removed {
        actor_scheduler::forget(lua, key);
        super::prune_listener(lua, key.0);
    }
}

/// Runs connection `c`'s handler for one fire of `event` (conn_thread).
fn invoke_handler(lua: &Lua, event: &str, c: &Conn, args: std::borrow::Cow<'_, [Value]>) {
    let (th, fresh) = match conn_thread(lua, c) {
        Ok(t) => t,
        Err(e) => {
            report(lua, &e);
            return;
        }
    };
    // (An Actor's VM routes each resumption by phase: actor_vm::route.)
    let direct = !c.parallel
        && !super::in_actor_vm(lua)
        && !rustudio_core::bench::lua_prof_on()
        && !crate::script_profiler::on()
        && !rustudio_core::bench::hitch_on();
    if direct {
        let outermost = super::begin_budget(lua);
        let returned = run_handler_direct(lua, &th, (!fresh).then_some(&c.func), &args);
        if outermost {
            super::end_budget(lua);
        }
        if returned && !c.once {
            c.kept.set(Some(th));
        }
        return;
    }
    if !fresh {
        // SAFETY: `th` returned (dead, its stack empty): its function goes
        // back to its bottom, as a new thread's.
        unsafe {
            lua.exec_raw_lua(|raw| {
                let co = th.state();
                mlua::ffi::luaL_checkstack(co, 2, std::ptr::null());
                mlua::ffi::lua_xpush(Lua::rs_ref_thread(raw.state()), co, c.func.rs_ref_index());
            })
        };
    }
    let call_args = args.into_owned();
    let f = &c.func;
    if rustudio_core::bench::lua_prof_on() {
        rustudio_core::bench::lua_timed(
            f.to_pointer() as usize ^ name_key(event),
            || format!("{} {}", function_label(f), super::sig_text(lua, event)),
            || resume(lua, &th, call_args),
        )
    } else {
        crate::script_profiler::with_entry(
            crate::script_profiler::EntryKind::Event,
            || (Some(function_label(f)), Some(super::sig_text(lua, event))),
            || resume(lua, &th, call_args),
        );
    }
    if th.status() == ThreadStatus::Finished && !c.once {
        c.kept.set(Some(th));
    }
}

/// Zero-allocation direct C fast path for `BindableEvent:Fire(...)`:
/// reads args `2..=n` straight off Luau stack `l`, clones only `Arc<Vec<Conn>>`,
/// and resumes each handler on its connection's thread (conn_thread).
/// Returns `true` if handled completely, `false` to fall back to standard `World::fire`.
pub(crate) unsafe fn fire_bindable_direct(
    l: *mut mlua::ffi::lua_State,
    r: Ref,
    n: std::ffi::c_int,
) -> bool {
    use mlua::ffi;
    use std::sync::atomic::Ordering;
    if rustudio_core::bench::lua_prof_on()
        || crate::script_profiler::on()
        || rustudio_core::bench::hitch_on()
    {
        return false;
    }
    unsafe {
        for i in 2..=n {
            if matches!(ffi::lua_type(l, i), ffi::LUA_TTABLE | ffi::LUA_TBUFFER) {
                return false;
            }
        }
        let Some((immediate, seq)) = Lua::rs_fast_app_ref::<SLOT_WORLD, World, _>(l, |w| {
            (w.signal_mode != SignalMode::Deferred && w.now.is_empty() && w.actor_owner.is_none() && !w.has_actors, w.conn_seq)
        }) else {
            return false;
        };
        if !immediate {
            return false;
        }
        let key = (r, rustudio_core::ukey!("Event"));
        let snap = Lua::rs_fast_app_ref::<SLOT_SIGNALS, Signals, _>(l, |s| {
            if !s.waiters.is_empty() && s.waiters.get(&key).is_some_and(|w| !w.is_empty()) {
                return None;
            }
            let Some(arc) = s.conns.get(&key) else {
                return Some(None);
            };
            if arc.is_empty() {
                return Some(None);
            }
            // (a stopped script's connection goes as the event delivers: the
            // general path purges it, runtime.rs Signals::dead)
            if arc.iter().any(|c| c.id <= seq && (c.once || c.parallel)) || !s.dead.is_empty() {
                return None;
            }
            let gen_arc = s.disconnect_gen.clone();
            let init_gen = gen_arc.load(Ordering::Relaxed);
            Some(Some((arc.clone(), gen_arc, init_gen)))
        });
        let Some(Some(opt)) = snap else { return false };
        let Some((conns, gen_arc, init_gen)) = opt else {
            // No listeners and no waiters: Fire is a complete no-op.
            return true;
        };
        let depth = match Lua::rs_fast_app_mut::<SLOT_REENTRY, Reentry, _>(l, |re| re.enter(key)) {
            Some(d) => d,
            None => return false,
        };
        if depth > MAX_REENTRANCY {
            Lua::rs_fast_app_mut::<SLOT_REENTRY, Reentry, _>(l, |re| re.leave(&key));
            return false;
        }
        let nargs = n - 1;
        let outermost = super::begin_budget_raw(l);
        let ref_thread = Lua::rs_ref_thread(l);
        let lua = Lua::get_or_init_from_ptr(l);
        let mut i = conns.len();
        while i > 0 {
            i -= 1;
            let c = &conns[i];
            if c.id > seq {
                continue;
            }
            if gen_arc.load(Ordering::Relaxed) != init_gen {
                let live = Lua::rs_fast_app_ref::<SLOT_SIGNALS, Signals, _>(l, |s| {
                    s.conns
                        .get(&key)
                        .is_some_and(|v| v.binary_search_by_key(&c.id, |x| x.id).is_ok())
                        && !s.dead.contains(&c.id)
                })
                .unwrap_or(false);
                if !live {
                    continue;
                }
            }
            let (th, fresh) = match conn_thread(lua, c) {
                Ok(t) => t,
                Err(e) => {
                    report(lua, &e);
                    continue;
                }
            };
            let co = th.state();
            ffi::luaL_checkstack(co, nargs + 4, std::ptr::null());
            if !fresh {
                ffi::lua_xpush(ref_thread, co, c.func.rs_ref_index());
            }
            for a in 2..=n {
                ffi::lua_xpush(l, co, a);
            }
            let mut nres: std::ffi::c_int = 0;
            super::note_entry_raw(l);
            let st = ffi::lua_resume(co, l, nargs, &mut nres);
            if st == ffi::LUA_OK {
                ffi::lua_settop(co, 0);
                c.kept.set(Some(th));
            } else if st == ffi::LUA_YIELD {
                ffi::lua_settop(co, 0);
            } else {
                let err = lua.exec_raw_lua(|raw| raw.rs_pop_error(co, st));
                report_frames(lua, &err, thread_frames(lua, &th));
            }
        }
        if outermost {
            super::end_budget_raw(l);
        }
        Lua::rs_fast_app_mut::<SLOT_REENTRY, Reentry, _>(l, |re| re.leave(&key));
        if Lua::rs_fast_app_ref::<SLOT_WORLD, World, _>(l, |w| !w.now.is_empty()).unwrap_or(false) {
            let lua = Lua::get_or_init_from_ptr(l);
            flush_immediate(lua);
        }
        true
    }
}

/// Resumes the handlers connected (and waiters waiting) when the event fired.
/// While LogService.MessageOut's handlers run, what they log is dropped:
/// it reaches neither MessageOut nor the history (REE logservice "nested
/// |Hear,nested-after-call,out(MessageWarning:parity-log outer)",
/// logservice_edit "nested history MessageWarning:parity-log outer").
fn deliver(lua: &Lua, key: &(Ref, rbx_dom_weak::Ustr), args: Vec<Value>, seq: u64) {
    if key.1 != rustudio_core::ukey!("MessageOut") {
        return deliver_to(lua, key, args, seq);
    }
    if let Ok(mut w) = world(lua) {
        w.message_out_depth += 1;
    }
    deliver_to(lua, key, args, seq);
    if let Ok(mut w) = world(lua) {
        w.message_out_depth -= 1;
    }
}

fn deliver_to(lua: &Lua, key: &(Ref, rbx_dom_weak::Ustr), args: Vec<Value>, seq: u64) {
    if key.1 == rustudio_core::ukey!("Equipped") {
        if let Ok(mut w) = world(lua) {
            w.tools_equipped.insert(key.0);
        }
    }
    // Fast path: no waiters and no retired AncestryChanged handlers (the 99% case:
    // Heartbeat, RenderStepped, Changed, BindableEvent:Fire, etc.).
    enum FastPlan {
        Empty,
        One {
            conn: Conn,
            removed: bool,
        },
        Many {
            conns: std::sync::Arc<Vec<Conn>>,
            gen_arc: std::sync::Arc<std::sync::atomic::AtomicU64>,
            init_gen: u64,
            count: usize,
        },
        Fallback,
    }
    let has_sent = args.iter().any(super::table_copy::is_sent_arg);
    // An Actor's VM takes the general path: each handler thread carries its
    // phase (ConnectParallel) and resumes through actor_vm::route.
    let in_actor = super::in_actor_vm(lua);
    let plan = match unsafe {
        lua.with_fast_slot_mut::<SLOT_SIGNALS, Signals, _>(|s| {
            // (a stopped script's connections go as their event delivers:
            // runtime.rs Signals::dead)
            if !s.dead.is_empty() {
                s.purge_dead(key);
            }
            let has_waiters = !s.waiters.is_empty() && s.waiters.get(key).is_some_and(|w| !w.is_empty());
            let has_retired = !s.retired.is_empty()
                && s.retired.get(key)
                    .is_some_and(|(cutoff, v)| seq <= *cutoff && !v.is_empty());
            if has_sent || has_waiters || has_retired || in_actor {
                FastPlan::Fallback
            } else {
                let Some(v) = s.conns.get(key) else {
                    return FastPlan::Empty;
                };
                let count = if v.last().is_some_and(|c| c.id <= seq) {
                    v.len()
                } else {
                    v.iter().filter(|c| c.id <= seq).count()
                };
                if count == 0 {
                    FastPlan::Empty
                } else if count == 1 {
                    let conn = v.iter().find(|c| c.id <= seq).unwrap().clone();
                    let removed = if conn.once {
                        s.remove_conn_by_id(key, conn.id)
                    } else {
                        false
                    };
                    FastPlan::One { conn, removed }
                } else {
                    let gen_arc = s.disconnect_gen.clone();
                    let init_gen = gen_arc.load(std::sync::atomic::Ordering::Relaxed);
                    let conns = v.clone();
                    FastPlan::Many { conns, gen_arc, init_gen, count }
                }
            }
        })
    } {
        Some(p) => p,
        None => return,
    };

    match plan {
        FastPlan::Empty => return,
        FastPlan::One { conn, removed } => {
            rustudio_core::bench::add("dis_resumes", 0.0, 1);
            let call_args = super::table_copy::materialize_args_owned(lua, args);
            invoke_handler(lua, &key.1, &conn, std::borrow::Cow::Owned(call_args));
            if removed {
                actor_scheduler::forget(lua, key);
                super::prune_listener(lua, key.0);
            }
            return;
        }
        FastPlan::Many { conns, gen_arc, init_gen, count } => {
            use std::sync::atomic::Ordering;
            rustudio_core::bench::add("dis_resumes", 0.0, count as u64);
            let has_tables = args.iter().any(|v| matches!(v, Value::Table(_)));
            let mut removed = false;
            let mut seen = 0usize;
            let mut i = conns.len();
            while i > 0 {
                i -= 1;
                let c = &conns[i];
                if c.id > seq {
                    continue;
                }
                let idx = seen;
                seen += 1;
                let gen_changed = idx > 0 && gen_arc.load(Ordering::Relaxed) != init_gen;
                if gen_changed || c.once {
                    let still_live = {
                        let Ok(mut s) = signals(lua) else { continue };
                        let live = s
                            .conns
                            .get(key)
                            .is_some_and(|l| l.binary_search_by_key(&c.id, |x| x.id).is_ok())
                            && !s.dead.contains(&c.id);
                        if live && c.once {
                            removed |= s.remove_conn_by_id(key, c.id);
                        }
                        live
                    };
                    if !still_live {
                        continue;
                    }
                }
                let call_args = if has_tables {
                    std::borrow::Cow::Owned(super::table_copy::materialize_args(lua, &args))
                } else {
                    std::borrow::Cow::Borrowed(args.as_slice())
                };
                invoke_handler(lua, &key.1, c, call_args);
            }
            if removed {
                actor_scheduler::forget(lua, key);
                super::prune_listener(lua, key.0);
            }
            return;
        }
        FastPlan::Fallback => {}
    }

    // General path: handlers + waiters and/or retired AncestryChanged handlers,
    // interleaved in LIFO (newest-connected first) order.
    enum Target {
        Handler {
            conn: Conn,
            retired: bool,
        },
        Waiter {
            id: u64,
            th: Thread,
        },
    }
    let (mut targets, mut removed) = {
        let Ok(mut s) = signals(lua) else { return };
        let mut targets: Vec<Target> = Vec::new();
        if let Some(v) = s.conns.get(key) {
            for c in v.iter().filter(|c| c.id <= seq) {
                targets.push(Target::Handler { conn: c.clone(), retired: false });
            }
        }
        if !s.retired.is_empty() {
            if let Some((cutoff, v)) = s.retired.get(key) {
                if seq <= *cutoff {
                    for c in v.iter().filter(|c| c.id <= seq) {
                        targets.push(Target::Handler { conn: c.clone(), retired: true });
                    }
                }
            }
        }
        let now = s.take_waiters(key, seq);
        let removed = !now.is_empty() && !s.waiters.contains_key(key);
        for (id, th) in now {
            targets.push(Target::Waiter { id, th });
        }
        (targets, removed)
    };
    // Sort descending by connection/waiter id (LIFO).
    targets.sort_by(|a, b| {
        let id_of = |t: &Target| match t {
            Target::Handler { conn, .. } => conn.id,
            Target::Waiter { id, .. } => *id,
        };
        id_of(b).cmp(&id_of(a))
    });
    let len = targets.len();
    rustudio_core::bench::add("dis_resumes", 0.0, len as u64);

    let mut args_opt = Some(args);
    for (idx, target) in targets.into_iter().enumerate() {
        match target {
            Target::Handler { conn, retired } => {
                let (id, once) = (conn.id, conn.once);
                // Verify connection was not disconnected by an earlier handler in this fire,
                // and consume `Once` connections atomically before invoking them.
                let still_live = {
                    let Ok(mut s) = signals(lua) else { continue };
                    let list = if retired {
                        s.retired.get(key).map(|(_, l)| l)
                    } else {
                        s.conns.get(key).map(|v| &**v)
                    };
                    let live = list.is_some_and(|l| l.iter().any(|c| c.id == id)) && !s.dead.contains(&id);
                    if live && once {
                        removed |= s.remove_connections(key, retired, |c| c.id == id);
                    }
                    live
                };
                if !still_live {
                    continue;
                }
                let call_args = if idx + 1 == len {
                    super::table_copy::materialize_args_owned(lua, args_opt.take().unwrap())
                } else {
                    super::table_copy::materialize_args(lua, args_opt.as_deref().unwrap())
                };
                invoke_handler(lua, &key.1, &conn, std::borrow::Cow::Owned(call_args));
            }
            Target::Waiter { th, .. } => {
                let call_args = if idx + 1 == len {
                    super::table_copy::materialize_args_owned(lua, args_opt.take().unwrap())
                } else {
                    super::table_copy::materialize_args(lua, args_opt.as_deref().unwrap())
                };
                if rustudio_core::bench::lua_prof_on() {
                    rustudio_core::bench::lua_timed(
                        name_key(&key.1),
                        || format!("(Wait) {}", key.1),
                        || resume(lua, &th, call_args),
                    )
                } else {
                    crate::script_profiler::with_entry(
                        crate::script_profiler::EntryKind::Wait,
                        || (None, Some(key.1.to_string())),
                        || resume(lua, &th, call_args),
                    );
                }
            }
        }
    }
    if removed {
        actor_scheduler::forget(lua, key);
        super::prune_listener(lua, key.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbx_dom_weak::types::Enum as DomEnum;

    /// Runs `src` as a server Script in a place whose Workspace has
    /// SignalBehavior2 = `mode` (None: not saved, i.e. Default).
    fn run(mode: Option<u32>, src: &str) -> Vec<(Level, String)> {
        let mut d = Document::new_place();
        let root = d.dom.root_ref();
        if let Some(m) = mode {
            let ws = d.find_child(root, "Workspace").unwrap();
            d.dom
                .get_by_ref_mut(ws)
                .unwrap()
                .properties
                .insert(ustr("SignalBehavior2"), Variant::Enum(DomEnum::from_u32(m)));
        }
        let sss = d.find_child(root, "ServerScriptService").unwrap();
        let s = d.dom.insert(
            sss,
            InstanceBuilder::new("Script").with_name("T").with_property("Source", src.to_string()),
        );
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(d, RunMode::Run));
        rt.bind_globals().unwrap();
        rt.run_script(s);
        for _ in 0..30 {
            rt.step(1.0 / 60.0);
        }
        rt.leave().output
    }

    fn line(out: &[(Level, String)], tag: &str) -> String {
        out.iter()
            .find_map(|(_, s)| s.strip_prefix(tag).map(|r| r.split("  —  ").next().unwrap_or(r).trim().to_string()))
            .unwrap_or_else(|| panic!("no {tag} in {out:?}"))
    }

    const ORDER: &str = r#"
        local log = {}
        local v = Instance.new("IntValue")
        v.Changed:Connect(function(x) table.insert(log, "changed" .. x) end)
        v:GetPropertyChangedSignal("Value"):Connect(function() table.insert(log, "prop") end)
        v.Value = 5
        table.insert(log, "a")
        local f = Instance.new("Folder")
        f.ChildAdded:Connect(function(c) table.insert(log, "child" .. c.Name) end)
        f.DescendantAdded:Connect(function(c) table.insert(log, "desc" .. c.Name) end)
        local p = Instance.new("Part")
        p.Name = "P"
        p.Parent = f
        table.insert(log, "b")
        local b = Instance.new("BindableEvent")
        b.Event:Connect(function(n)
            table.insert(log, "bind" .. n)
            if n == 1 then b:Fire(2) table.insert(log, "inner") end
        end)
        b:Fire(1)
        table.insert(log, "c")
        print("SYNC", table.concat(log, ","))
        task.wait()
        print("LATER", table.concat(log, ","))
    "#;

    #[test]
    fn default_place_is_immediate() {
        let out = run(None, ORDER);
        assert!(out.iter().all(|(l, _)| *l != Level::Error), "{out:?}");
        assert_eq!(
            line(&out, "SYNC"),
            "changed5,prop,a,descP,childP,b,bind1,bind2,inner,c",
            "{out:?}"
        );
    }

    #[test]
    fn signal_behavior_storage_property_is_recognized() {
        let mut d = Document::new_place();
        let ws = d.workspace().unwrap();
        d.dom
            .get_by_ref_mut(ws)
            .unwrap()
            .properties
            .insert("SignalBehaviorStorage".into(), Variant::Enum(rbx_dom_weak::types::Enum::from_u32(2)));
        assert_eq!(SignalMode::of(&d), SignalMode::Deferred);
        d.dom
            .get_by_ref_mut(ws)
            .unwrap()
            .properties
            .insert("SignalBehaviorStorage".into(), Variant::Enum(rbx_dom_weak::types::Enum::from_u32(0)));
        assert_eq!(SignalMode::of(&d), SignalMode::Immediate);
    }

    #[test]
    fn immediate_runs_handlers_before_the_call_returns() {
        let out = run(Some(1), ORDER);
        assert!(out.iter().all(|(l, _)| *l != Level::Error), "{out:?}");
        assert_eq!(line(&out, "SYNC"), "changed5,prop,a,descP,childP,b,bind1,bind2,inner,c");
        assert_eq!(line(&out, "LATER"), "changed5,prop,a,descP,childP,b,bind1,bind2,inner,c");
    }

    #[test]
    fn deferred_runs_handlers_at_the_next_resumption_point() {
        let out = run(Some(2), ORDER);
        assert!(out.iter().all(|(l, _)| *l != Level::Error), "{out:?}");
        assert_eq!(line(&out, "SYNC"), "a,b,c");
        assert_eq!(line(&out, "LATER"), "a,b,c,prop,changed5,descP,childP,bind1,inner,bind2");
    }

    #[test]
    fn deferred_values_only_notify_eligible_listeners_in_class_order() {
        let out = run(Some(2), r#"
            local log = {}
            local n = Instance.new('NumberValue')
            local b = Instance.new('BoolValue')
            assert(n.Changed ~= n.changed)
            n.Changed:Connect(function(v) table.insert(log, 'n' .. tostring(v)) end)
            n.Value = 1
            n:GetPropertyChangedSignal('Value'):Connect(function() table.insert(log, 'prop') end)
            n:GetPropertyChangedSignal('Name'):Connect(function() table.insert(log, 'rename') end)
            n.changed:Once(function(v) table.insert(log, 'once' .. tostring(v)) end)
            n.Name = 'New'
            n.Parent = workspace
            n.Value = 2
            b.Changed:Connect(function(v) table.insert(log, tostring(v)) end)
            b:GetPropertyChangedSignal('Value'):Connect(function() table.insert(log, 'bool') end)
            b.Value = true
            task.wait()
            print('ORDER', table.concat(log, ','))
        "#);
        assert_eq!(line(&out, "ORDER"), "n1,rename,prop,once2,n2,true,bool", "{out:?}");
    }

    #[test]
    fn ancestry_deferred_defers_only_ancestry_events() {
        let out = run(Some(3), ORDER);
        assert!(out.iter().all(|(l, _)| *l != Level::Error), "{out:?}");
        assert_eq!(line(&out, "SYNC"), "changed5,prop,a,b,bind1,bind2,inner,c");
        assert_eq!(line(&out, "LATER"), "changed5,prop,a,b,bind1,bind2,inner,c,descP,childP");
    }

    #[test]
    fn destroy_only_wakes_waiters_for_fires_from_before_disconnection() {
        let src = r#"
            local f = Instance.new("Folder", workspace)
            local e = Instance.new("BindableEvent", f)
            local stale, dead, prior, fresh = 0, 0, 0, 0
            for i = 1, 2 do
                task.spawn(function()
                    if e.Event:Wait() == "before" then prior += 1 else stale += 1 end
                end)
            end
            task.spawn(function() f.Destroying:Wait() dead += 1 end)
            task.spawn(function() f:GetAttributeChangedSignal("X"):Wait() stale += 1 end)
            local other = Instance.new("BindableEvent", f)
            task.spawn(function() other.Event:Wait() stale += 1 end)
            e:Fire("before")
            f:Destroy()
            task.spawn(function()
                if other.Event:Wait() == "after" then fresh += 1 end
            end)
            other:Fire("after")
            e:Fire("after")
            task.wait()
            f:SetAttribute("X", true)
            task.wait()
            print("COUNTS", prior, stale, dead, fresh)
        "#;
        for mode in [1, 2, 3] {
            let out = run(Some(mode), src);
            assert!(out.iter().all(|(l, _)| *l != Level::Error), "{out:?}");
            assert_eq!(line(&out, "COUNTS"), "2 0 1 1");
        }
    }

    #[test]
    fn destroying_unfired_waits_releases_reverse_entries() {
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(Document::new_place(), RunMode::Run));
        rt.bind_globals().unwrap();
        rt.lua.load(r#"
            local b = Instance.new("BindableEvent")
            task.spawn(function() b.Event:Wait() end)
            b:Destroy()
        "#).exec().unwrap();
        rt.dispatch();
        let s = signals(&rt.lua).unwrap();
        assert!(s.retired.is_empty() && s.waiters.is_empty() && s.waiter_threads.is_empty());
    }

    #[test]
    fn destroy_disconnects_now_but_preserves_prior_fires_unless_cancelled() {
        let src = r#"
            local parent = Instance.new("Folder", workspace)
            local part = Instance.new("Part", parent)
            local seen, root, child, cancelled = 0, 0, 0, 0
            local a = parent.Destroying:Connect(function() root += 1 end)
            local b = part.Destroying:Once(function() child += 1 end)
            local c = part:GetAttributeChangedSignal("X"):Connect(function() seen += 1 end)
            local d = part.Destroying:Connect(function() cancelled += 1 end)
            part:SetAttribute("X", 1)
            parent:Destroy()
            assert(not a.Connected and not b.Connected and not c.Connected and not d.Connected)
            d:Disconnect()
            part:SetAttribute("X", 2)
            task.wait()
            part:Destroy()
            part:SetAttribute("X", 3)
            task.wait()
            print("DELIVERED", seen, root, child, cancelled)
        "#;
        for mode in [1, 2, 3] {
            let out = run(Some(mode), src);
            assert!(out.iter().all(|(l, _)| *l != Level::Error), "{out:?}");
            assert_eq!(line(&out, "DELIVERED"), if mode == 2 { "1 1 1 0" } else { "1 1 1 1" });
        }
    }

    #[test]
    fn ancestry_changed_reports_the_moved_instance_through_destroy() {
        let src = r#"
            local function subtree()
                local f = Instance.new("Folder", workspace)
                local m = Instance.new("Model", f)
                local p = Instance.new("Part", m)
                return f, m, p
            end
            local log = {}
            local function watch(label, inst)
                return inst.AncestryChanged:Connect(function(child, parent)
                    table.insert(log, label .. ":" .. child.Name .. "->" .. tostring(parent))
                end)
            end
            local f, m, p = subtree()
            local conn = watch("model", m)
            watch("part", p)
            local parents = {}
            p.AncestryChanged:Connect(function()
                table.insert(parents, tostring(p.Parent))
            end)
            m.AncestryChanged:Once(function(child)
                print("ONCE", child == f)
            end)
            f:Destroy()
            assert(not conn.Connected)
            print("SYNC", #log)
            task.wait()
            print("TREE", table.concat(log, " | "))
            print("PARENTS", table.concat(parents, ","))

            table.clear(log)
            f, m = subtree()
            local target = Instance.new("Folder", workspace)
            target.Name = "Target"
            watch("model", m)
            f.Parent = target
            f.Parent = nil
            task.wait()
            print("MOVE", table.concat(log, " | "))

            table.clear(log)
            m = Instance.new("Model", workspace)
            watch("self", m)
            local cancelled = watch("cancelled", m)
            m:Destroy()
            cancelled:Disconnect()
            task.wait()
            print("SELF", table.concat(log, " | "))
        "#;
        for mode in [1, 2, 3] {
            let out = run(Some(mode), src);
            assert!(out.iter().all(|(l, _)| *l != Level::Error), "{out:?}");
            assert_eq!(line(&out, "SYNC"), if mode == 1 { "5" } else { "0" });
            assert_eq!(
                line(&out, "TREE"),
                "part:Folder->nil | model:Folder->nil | part:Model->nil | model:Model->nil | part:Part->nil"
            );
            assert_eq!(line(&out, "PARENTS"), if mode == 1 { "Model,Model,nil" } else { "nil,nil,nil" });
            assert_eq!(line(&out, "MOVE"), "model:Folder->Target | model:Folder->nil");
            let expected_self = if mode == 1 { "cancelled:Model->nil | self:Model->nil" } else { "self:Model->nil" };
            assert_eq!(line(&out, "SELF"), expected_self);
            assert_eq!(line(&out, "ONCE"), "true");
            assert_eq!(out.iter().filter(|(_, s)| s.starts_with("ONCE ")).count(), 1);
        }
    }

    const RECURSE: &str = r#"
        local v = Instance.new("IntValue")
        v.Changed:Connect(function() v.Value += 1 end)
        v.Value = 1
        task.wait(0.2)
        print("VALUE", v.Value)
    "#;

    #[test]
    fn immediate_reentrancy_stops_at_the_limit() {
        let out = run(Some(1), RECURSE);
        assert_eq!(line(&out, "VALUE"), (MAX_REENTRANCY + 1).to_string(), "{out:?}");
        let errs: Vec<_> = out.iter().filter(|(l, _)| *l == Level::Error).collect();
        assert_eq!(errs.len(), 1, "{out:?}");
        assert!(
            errs[0].1.starts_with("Maximum event re-entrancy depth exceeded for IntValue.Changed when calling "),
            "{out:?}"
        );
    }

    #[test]
    fn deferred_reentrancy_stops_at_the_limit() {
        let out = run(Some(2), RECURSE);
        assert_eq!(line(&out, "VALUE"), (MAX_REENTRANCY + 1).to_string(), "{out:?}");
        let errs: Vec<_> = out.iter().filter(|(l, _)| *l == Level::Error).collect();
        assert_eq!(errs.len(), 1, "{out:?}");
        assert!(errs[0].1.starts_with("Maximum event re-entrancy depth exceeded for IntValue.Changed when calling anonymous function on line "), "{out:?}");
    }

    #[test]
    fn an_error_listener_that_raises_stops_at_the_limit() {
        // (one listener, then two: each level would fire two more)
        for listeners in [1, 2] {
            let src = format!(
                r#"
                local n = 0
                for i = 1, {listeners} do
                    game:GetService("ScriptContext").Error:Connect(function()
                        n += 1
                        error("heard")
                    end)
                end
                task.spawn(function() error("first") end)
                task.wait(0.1)
                print("HEARD", n)
                n = 0
                task.spawn(function() error("second") end)
                task.wait(0.1)
                print("AGAIN", n)
                "#
            );
            let out = run(Some(1), &src);
            let limit = (listeners * MAX_REENTRANCY).to_string();
            assert_eq!(line(&out, "HEARD"), limit, "{out:?}");
            assert_eq!(line(&out, "AGAIN"), limit, "{out:?}");
            let cuts = out
                .iter()
                .filter(|(_, m)| m.starts_with("Maximum event re-entrancy depth exceeded for ScriptContext.Error when calling "))
                .count();
            assert_eq!(cuts, 2, "{out:?}");
        }
    }

    #[test]
    fn deferred_tasks_and_fires_share_order_and_depth() {
        let out = run(Some(2), r#"
            local e, log = Instance.new('BindableEvent'), {}
            local function mark(n) table.insert(log, n) end
            e.Event:Connect(mark)
            for i = 1, 128 do
                task.defer(mark, i*3-2)
                e:Fire(i*3-1)
                task.defer(function() mark(i*3) end)
            end
            task.wait()
            for i = 1, 384 do assert(log[i] == i) end
            local n = 0
            local chain = Instance.new('BindableEvent')
            chain.Event:Connect(function()
                n += 1
                task.defer(function() n += 1; chain:Fire() end)
            end)
            chain:Fire()
            task.wait()
            task.wait()
            print('DEPTH', n)
        "#);
        assert_eq!(line(&out, "DEPTH"), MAX_REENTRANCY.to_string());
        assert_eq!(out.iter().filter(|(l, _)| *l == Level::Error).count(), 1, "{out:?}");
    }

    #[test]
    fn collection_callbacks_ignore_changes_before_entry_and_between_visits() {
        let out = run(Some(2), r#"
            local root = Instance.new('Folder', workspace)
            local h = game:GetService('CollectionService'):CreateCollection('.Tracked', root)
            local log = {}
            local function mark(v) table.insert(log, v) end
            h.OnAdded = function() mark('added') end
            h.OnChanged = function(_, key) mark(key) end
            local p = Instance.new('Part')
            p.Name = 'outside'
            p:AddTag('Tracked')
            task.defer(mark, 'before')
            p.Parent = root
            task.defer(mark, 'after')
            task.wait()
            p.Parent = nil
            p.Name = 'away'
            p.Parent = root
            task.wait()
            print('ORDER', table.concat(log, ','))
        "#);
        assert_eq!(line(&out, "ORDER"), "before,added,Parent,after,Parent", "{out:?}");
    }

    #[test]
    fn destroyed_signal_delivers_pending_work_unless_disconnected() {
        let out = run(Some(2), r#"
            local e, log = Instance.new('BindableEvent'), {}
            local function mark(n) table.insert(log, n) end
            local removed = e.Event:Connect(mark)
            e.Event:Once(mark)
            e:Fire('first')
            e:Fire('second')
            e:Destroy()
            removed:Disconnect()
            task.wait()
            print('SEEN', table.concat(log, ','))
        "#);
        assert_eq!(line(&out, "SEEN"), "first");
    }

    /// Runs `src` as a deferred-mode server Script through `frames` play
    /// frames as Game::play_tick drives them: task waits and delays (one
    /// deferred round), Heartbeat (the rest), the legacy queue, then the
    /// BindToRenderStep functions.
    fn run_frames(src: &str, frames: usize) -> Vec<(Level, String)> {
        let mut d = Document::new_place();
        let root = d.dom.root_ref();
        let ws = d.find_child(root, "Workspace").unwrap();
        d.dom.get_by_ref_mut(ws).unwrap().properties.insert(ustr("SignalBehavior2"), Variant::Enum(DomEnum::from_u32(2)));
        let sss = d.find_child(root, "ServerScriptService").unwrap();
        let s = d.dom.insert(sss, InstanceBuilder::new("Script").with_name("T").with_property("Source", src.to_string()));
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(d, RunMode::Run));
        rt.bind_globals().unwrap();
        rt.run_script(s);
        let rs = rt.world_mut().and_then(|w| w.d().find_child(root, "RunService")).expect("RunService");
        let dt = 1.0 / 60.0;
        for _ in 0..frames {
            rt.step_tasks(dt);
            rt.fire_event_now_then_dispatch(rs, "Heartbeat", vec![Value::Number(dt)]);
            rt.resume_legacy(dt);
            let render: mlua::Function = rt.lua.globals().get("__rs_run_render_steps").unwrap();
            render.call::<()>(dt).unwrap();
        }
        rt.leave().output
    }

    /// BindToRenderStep calls share pooled threads: a call that returned
    /// leaves its thread to the next, even one the script holds; a call that
    /// yields keeps it; each starts in its binder's memory category (Roblox
    /// 0.747: REE render_step_threads).
    #[test]
    fn bound_calls_reuse_the_threads_returned_calls_left() {
        let out = run_frames(
            r#"
            local seen, cats, n = {}, {}, 0
            debug.setmemorycategory("binder")
            game:GetService("RunService"):BindToRenderStep("t", 1, function()
                n += 1
                if n > 4 then return end
                table.insert(seen, coroutine.running())
                table.insert(cats, debug.getmemorycategory())
                debug.setmemorycategory("inside")
                if n == 2 then task.wait() end
            end)
            for _ = 1, 8 do task.wait() end
            local ids = {}
            for _, th in seen do
                ids[#ids + 1] = tostring(table.find(seen, th))
            end
            print("BOUND", table.concat(ids, " "), table.concat(cats, " "))
            "#,
            12,
        );
        assert_eq!(line(&out, "BOUND"), "1 1 3 3 binder binder binder binder", "{out:?}");
    }

    /// The legacy queue resumes after Heartbeat, and the work it defers runs
    /// to the end there; a task wait's deferred work gets one round before
    /// Heartbeat.
    #[test]
    fn legacy_queue_resumes_after_heartbeat_with_a_full_flush() {
        let out = run_frames(
            r#"
            local log = {}
            local function chain(tag)
                table.insert(log, tag)
                task.defer(function()
                    table.insert(log, tag .. "1")
                    task.defer(function()
                        table.insert(log, tag .. "2")
                        if tag == "l" then print("ORDER", table.concat(log, " ")) end
                    end)
                end)
            end
            game:GetService("RunService").Heartbeat:Connect(function() table.insert(log, "|") end)
            task.wait()
            task.spawn(function() task.wait() chain("t") end)
            task.spawn(function() wait() chain("l") end)
            "#,
            10,
        );
        // (the wait() made at frame F's task point is due after frame F+1's
        // Heartbeat: the legacy clock reads a frame ahead)
        assert_eq!(line(&out, "ORDER"), "| t t1 | t2 l l1 l2", "{out:?}");
    }

    /// A WaitForChild that a delay's child ends resumes after Heartbeat, at
    /// the legacy queue's point and before the legacy waits due there
    /// (Roblox 0.747: REE waiter_expiry "added at delay").
    #[test]
    fn wait_for_child_resumes_first_at_the_legacy_point() {
        let out = run_frames(
            r#"
            local log = {}
            game:GetService("RunService").Heartbeat:Connect(function() table.insert(log, "|") end)
            local p = Instance.new("Folder")
            p.Parent = workspace
            task.wait()
            task.spawn(function() table.insert(log, "wfc=" .. p:WaitForChild("C").Name) end)
            task.spawn(function() wait() table.insert(log, "legacy") end)
            task.delay(0, function()
                local c = Instance.new("Folder")
                c.Name = "C"
                c.Parent = p
                table.insert(log, "add")
            end)
            task.wait()
            task.wait()
            task.wait()
            print("ORDER", table.concat(log, " "))
            "#,
            10,
        );
        assert_eq!(line(&out, "ORDER"), "| add | wfc=C legacy |", "{out:?}");
    }

    /// Threads deferred to one flush share the script timeout's time: the
    /// second of two 0.25 s threads under a 0.3 s limit is cut "for the
    /// current resumption point"; a wait resumed alone has its own time; a
    /// thread busy in a function it called is cut at the line of the call.
    #[test]
    fn script_timeout_is_shared_by_a_resumption_point() {
        let mut d = Document::new_place();
        let root = d.dom.root_ref();
        let ws = d.find_child(root, "Workspace").unwrap();
        d.dom.get_by_ref_mut(ws).unwrap().properties.insert(ustr("SignalBehavior2"), Variant::Enum(DomEnum::from_u32(2)));
        let sss = d.find_child(root, "ServerScriptService").unwrap();
        let s = d.dom.insert(
            sss,
            InstanceBuilder::new("Script").with_name("T").with_property(
                "Source",
                // (level 1: the stack names `spin`'s caller, which -O2 inlines)
                r#"--!optimize 1
                local done = {}
                local function spin(t) local s = os.clock() while os.clock() - s < t do end end
                local function busy(name, t)
                    return function() spin(t) done[name] = true end
                end
                task.wait()
                task.defer(busy("a", 0.25))
                task.defer(busy("b", 0.25))
                task.wait()
                task.wait()
                task.spawn(function() task.wait() busy("c", 0.25)() end)
                task.spawn(function() task.wait() busy("d", 0.25)() end)
                task.wait()
                task.wait()
                task.defer(function()
                    spin(0.35)
                end)
                task.wait()
                task.wait()
                print("DONE", tostring(done.a), tostring(done.b), tostring(done.c), tostring(done.d))
                "#
                .to_string(),
            ),
        );
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(d, RunMode::Run));
        rt.bind_globals().unwrap();
        rt.world_mut().unwrap().script_timeout = Some(0.3);
        // (on the game clock: the spins and the timeout count os.clock's
        // virtual time, so each thread is cut at the same call on a loaded
        // machine; on the wall the timeout is checked every 100 ms, and the
        // 0.35 s spin outran a 0.3 s limit when a check fell past its end)
        crate::runtime::use_game_clock(&rt.lua);
        rt.run_script(s);
        for _ in 0..12 {
            rt.step(1.0 / 60.0);
        }
        let out = rt.leave().output;
        assert_eq!(line(&out, "DONE"), "true nil true true", "{out:?}");
        let errors: Vec<&str> = out.iter().filter(|(l, _)| *l == Level::Error).map(|(_, m)| m.as_str()).collect();
        assert_eq!(errors.len(), 2, "{out:?}");
        assert!(errors[0].starts_with("Script timeout: exhausted allowed execution time for the current resumption point\n"), "{out:?}");
        // (the line of the spin call in the deferred function: 17 of the source)
        assert!(errors[1].contains(":17: Script timeout: exhausted allowed execution time"), "{out:?}");
    }

    /// Roblox's chat scripts listen to ScriptContext.Error: past the script
    /// timeout each error makes that listener time out too, which is one more
    /// error to hear.
    #[test]
    fn a_script_timeout_heard_by_an_error_listener_ends() {
        let mut d = Document::new_place();
        let root = d.dom.root_ref();
        let sss = d.find_child(root, "ServerScriptService").unwrap();
        let s = d.dom.insert(
            sss,
            InstanceBuilder::new("Script").with_name("T").with_property(
                "Source",
                r#"
                game:GetService("ScriptContext").Error:Connect(function()
                    os.clock()
                end)
                task.delay(0.1, function() print("DONE", "yes") end)
                local v = Instance.new("IntValue")
                v.Changed:Connect(function()
                    local s = os.clock()
                    while os.clock() - s < 5 do end
                end)
                v.Value = 1
                "#
                .to_string(),
            ),
        );
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(d, RunMode::Run));
        rt.bind_globals().unwrap();
        rt.world_mut().unwrap().script_timeout = Some(0.3);
        crate::runtime::use_game_clock(&rt.lua);
        rt.run_script(s);
        for _ in 0..12 {
            rt.step(1.0 / 60.0);
        }
        let out = rt.leave().output;
        assert_eq!(line(&out, "DONE"), "yes", "{out:?}");
        // (line 3 of the source: the listener's os.clock)
        let heard = out.iter().filter(|(l, m)| *l == Level::Error && m.contains("Script timeout") && m.contains(", Line 3\n")).count();
        assert_eq!(heard, MAX_REENTRANCY as usize, "{out:?}");
    }
}
