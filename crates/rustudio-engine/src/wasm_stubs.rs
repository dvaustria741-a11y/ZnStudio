//! Browser (`wasm32`) pieces of the engine with no native counterpart.
//! The Luau 745 VM, runtime, reflection, replication, and API domains run natively on WASM.

/// Smoke-tests the embedded Luau 745 VM + Wasm C++ exception handling (`pcall`/`error`).
pub fn luau_smoke_test() -> Result<String, String> {
    let lua = mlua::Lua::new();
    let sum: i64 = lua
        .load("return 40 + 2")
        .eval()
        .map_err(|e| format!("eval failed: {e}"))?;
    let (ok, msg): (bool, String) = lua
        .load(r#"return pcall(function() error("boom") end)"#)
        .eval()
        .map_err(|e| format!("pcall failed: {e}"))?;
    let clk: f64 = lua
        .load("return os.clock()")
        .eval()
        .map_err(|e| format!("os.clock failed: {e}"))?;
    Ok(format!("sum={sum}, pcall_ok={ok}, err={msg:?}, clock={clk:.4}"))
}

/// Browser Gamepad API (`navigator.getGamepads()`) reader using `web_sys::window()`
/// and `js_sys::Reflect` so no extra `web-sys` feature flags are required.
pub mod wasm_gamepad {
    use wasm_bindgen::{JsCast as _, JsValue};

    /// Raw snapshot of one browser `GamepadButton`.
    #[derive(Clone, Copy, Debug, Default, PartialEq)]
    pub struct ButtonSnapshot {
        pub pressed: bool,
        pub value: f32,
    }

    /// Raw snapshot of one connected browser `Gamepad`.
    #[derive(Clone, Debug, Default, PartialEq)]
    pub struct GamepadSnapshot {
        pub index: u32,
        pub connected: bool,
        pub standard_mapping: bool,
        pub buttons: Vec<ButtonSnapshot>,
        pub axes: Vec<f32>,
    }

    const MAX_GAMEPADS: u32 = 16;
    const MAX_BUTTONS: u32 = 32;
    const MAX_AXES: u32 = 16;

    fn js_len(obj: &JsValue) -> u32 {
        if obj.is_null() || obj.is_undefined() {
            return 0;
        }
        js_sys::Reflect::get(obj, &JsValue::from_str("length"))
            .ok()
            .and_then(|v| v.as_f64())
            .filter(|n| n.is_finite() && *n > 0.0)
            .map(|n| n as u32)
            .unwrap_or(0)
    }

    fn read_buttons(gp: &JsValue) -> Vec<ButtonSnapshot> {
        let Ok(list) = js_sys::Reflect::get(gp, &JsValue::from_str("buttons")) else {
            return Vec::new();
        };
        let len = js_len(&list).min(MAX_BUTTONS);
        let mut buttons = Vec::with_capacity(len as usize);
        let key_pressed = JsValue::from_str("pressed");
        let key_value = JsValue::from_str("value");
        for i in 0..len {
            let Ok(btn) = js_sys::Reflect::get(&list, &JsValue::from(i)) else {
                buttons.push(ButtonSnapshot::default());
                continue;
            };
            if btn.is_null() || btn.is_undefined() {
                buttons.push(ButtonSnapshot::default());
                continue;
            }
            let pressed = js_sys::Reflect::get(&btn, &key_pressed)
                .ok()
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let value = js_sys::Reflect::get(&btn, &key_value)
                .ok()
                .and_then(|v| v.as_f64())
                .map(|v| v as f32)
                .filter(|v| v.is_finite())
                .map(|v| v.clamp(0.0, 1.0))
                .unwrap_or(if pressed { 1.0 } else { 0.0 });
            buttons.push(ButtonSnapshot { pressed, value });
        }
        buttons
    }

    fn read_axes(gp: &JsValue) -> Vec<f32> {
        let Ok(list) = js_sys::Reflect::get(gp, &JsValue::from_str("axes")) else {
            return Vec::new();
        };
        let len = js_len(&list).min(MAX_AXES);
        let mut axes = Vec::with_capacity(len as usize);
        for i in 0..len {
            let raw = js_sys::Reflect::get(&list, &JsValue::from(i))
                .ok()
                .and_then(|v| v.as_f64())
                .map(|v| v as f32)
                .filter(|v| v.is_finite())
                .map(|v| v.clamp(-1.0, 1.0))
                .unwrap_or(0.0);
            axes.push(raw);
        }
        axes
    }

    /// Polls `navigator.getGamepads()` and returns snapshots for all connected
    /// gamepads. Safely returns an empty list if unavailable or blocked by
    /// permissions policy.
    pub fn poll_gamepads() -> Vec<GamepadSnapshot> {
        let Some(win) = web_sys::window() else {
            return Vec::new();
        };
        let Ok(nav) = js_sys::Reflect::get(&win, &JsValue::from_str("navigator")) else {
            return Vec::new();
        };
        if nav.is_null() || nav.is_undefined() {
            return Vec::new();
        }
        let Ok(get_val) = js_sys::Reflect::get(&nav, &JsValue::from_str("getGamepads")) else {
            return Vec::new();
        };
        let Ok(get_fn) = get_val.dyn_into::<js_sys::Function>() else {
            return Vec::new();
        };
        let Ok(raw_list) = get_fn.call0(&nav) else {
            return Vec::new();
        };
        let len = js_len(&raw_list).min(MAX_GAMEPADS);
        let mut out = Vec::new();
        let key_connected = JsValue::from_str("connected");
        let key_index = JsValue::from_str("index");
        let key_mapping = JsValue::from_str("mapping");
        for i in 0..len {
            let Ok(gp) = js_sys::Reflect::get(&raw_list, &JsValue::from(i)) else {
                continue;
            };
            if gp.is_null() || gp.is_undefined() {
                continue;
            }
            let connected = js_sys::Reflect::get(&gp, &key_connected)
                .ok()
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            if !connected {
                continue;
            }
            let index = js_sys::Reflect::get(&gp, &key_index)
                .ok()
                .and_then(|v| v.as_f64())
                .filter(|n| n.is_finite() && *n >= 0.0)
                .map(|n| n as u32)
                .unwrap_or(i);
            let standard_mapping = js_sys::Reflect::get(&gp, &key_mapping)
                .ok()
                .and_then(|v| v.as_string())
                .is_some_and(|m| m == "standard");
            let buttons = read_buttons(&gp);
            let axes = read_axes(&gp);
            if buttons.is_empty() && axes.is_empty() {
                continue;
            }
            out.push(GamepadSnapshot {
                index,
                connected,
                standard_mapping,
                buttons,
                axes,
            });
        }
        out
    }
}
