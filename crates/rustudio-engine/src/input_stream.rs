//! Server Authority's input stream: what the owner's client sends the
//! server each simulation frame.
//!
//! - The state of every InputAction under the client's Player ("input
//!   actions that are under a player node are replicated from the client to
//!   the server": Roblox's docs; the actions themselves are the server's
//!   copies, cloned under the Player by Roblox's PlayerModule).
//! - The fields of every ControlState whose Owner is the player (Roblox's
//!   PlayerModule writes Move, Jump, RotateToLookDirection and
//!   LookDirection on the client and moves the Humanoid from them on the
//!   server in a 60 Hz BindToAnimation callback).
//! - The client's camera, for `Player:GetCameraState()` on the server.
//!
//! Play copies it at the start of each simulation frame, before the
//! callbacks (play_fixed_sim.rs). With simulated latency, those frames
//! are queued for the server and retained for client replay.

use glam::{Vec2, Vec3};
use mlua::{Function, Lua, Table, Value};
use rbx_dom_weak::types::{Ref, Variant};
use rustudio_core::math::Xform;

use crate::ltypes::{LVector2, LVector3};
use crate::runtime::domains::world::controls::{self as world_controls, Val as ControlValue};
use crate::runtime::{inst_value, opt_inst, opt_ud, world};

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum ActionValue {
    Bool(bool),
    Num(f64),
    V2(Vec2),
    V3(Vec3),
}

impl ActionValue {
    fn from_lua(v: &Value) -> Option<ActionValue> {
        Some(match v {
            Value::Boolean(b) => ActionValue::Bool(*b),
            Value::Number(n) => ActionValue::Num(*n),
            Value::Integer(n) => ActionValue::Num(*n as f64),
            v => match (opt_ud::<LVector2>(v), opt_ud::<LVector3>(v)) {
                (Some(x), _) => ActionValue::V2(x.0),
                (_, Some(x)) => ActionValue::V3(x.0),
                _ => return None,
            },
        })
    }

    fn to_lua(&self, lua: &Lua) -> mlua::Result<Value> {
        Ok(match self {
            ActionValue::Bool(b) => Value::Boolean(*b),
            ActionValue::Num(n) => Value::Number(*n),
            ActionValue::V2(v) => Value::UserData(lua.create_userdata(LVector2(*v))?),
            ActionValue::V3(v) => LVector3(*v).into_value(),
        })
    }
}

/// `Player:GetCameraState()`'s three values.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct CameraState {
    pub cframe: Xform,
    pub fov: f32,
    pub viewport: Vec2,
}

impl Default for CameraState {
    /// Before the client's first camera arrives: identity, 70, (1, 1)
    /// (measured in Studio 0.749).
    fn default() -> Self {
        CameraState {
            cframe: Xform { pos: Vec3::ZERO, rot: glam::Mat3::IDENTITY },
            fov: 70.0,
            viewport: Vec2::ONE,
        }
    }
}

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct InputFrame {
    pub frame: u64,
    /// Predicted server simulation step for this input. `None` falls back to
    /// FIFO consumption for synthetic tests without clock sync.
    #[serde(default)]
    pub intended_frame: Option<u64>,
    /// (client InputAction, its state).
    pub actions: Vec<(Ref, ActionValue)>,
    /// (client ControlState, its fields).
    pub control: Vec<(Ref, Vec<(String, ControlValue)>)>,
    pub camera: Option<CameraState>,
}

/// The client's camera now: its CurrentCamera's CFrame and FieldOfView and
/// the view's size.
pub fn client_camera(lua: &Lua) -> Option<CameraState> {
    let w = world(lua).ok()?;
    let d = w.d();
    let ws = d.workspace()?;
    let cam = match d.prop(ws, "CurrentCamera") {
        Some(Variant::Ref(r)) if d.exists(r) => r,
        _ => d.find_child(ws, "Camera")?,
    };
    let cframe = match d.prop(cam, "CFrame") {
        Some(Variant::CFrame(c)) => Xform::from_cframe(&c),
        _ => return None,
    };
    let fov = match d.prop(cam, "FieldOfView") {
        Some(Variant::Float32(f)) => f,
        Some(Variant::Float64(f)) => f as f32,
        _ => 70.0,
    };
    let v = w.input.view_size;
    let viewport = if v[0] > 0.0 { Vec2::new(v[0], v[1]) } else { Vec2::new(1265.0, 836.0) };
    Some(CameraState { cframe, fov, viewport })
}

/// On the client: the frame's inputs (its Player's actions, the
/// ControlStates it owns, its camera).
pub fn collect_client(lua: &Lua, frame: u64) -> mlua::Result<InputFrame> {
    let player = {
        let w = world(lua)?;
        let d = w.d();
        d.find_child(d.dom.root_ref(), "Players").and_then(|p| match d.prop(p, "LocalPlayer") {
            Some(Variant::Ref(r)) if d.exists(r) => Some(r),
            _ => None,
        })
    };
    let mut out = InputFrame { frame, ..Default::default() };
    let Some(player) = player else { return Ok(out) };
    if let Ok(f) = lua.globals().get::<Function>("__rs_ias_owned_states") {
        let t: Table = f.call(())?;
        for pair in t.sequence_values::<Table>() {
            let pair = pair?;
            let (a, v): (Value, Value) = (pair.get(1)?, pair.get(2)?);
            if let (Some(a), Some(v)) = (opt_inst(&a), ActionValue::from_lua(&v)) {
                out.actions.push((a, v));
            }
        }
    }
    out.control = world_controls::owned_fields(lua, player);
    out.camera = client_camera(lua);
    Ok(out)
}

/// On the server: `input` (client refs, mapped by `c2s`) becomes the
/// state of the server's copies; the camera is `player`'s.
pub fn apply_server(lua: &Lua, input: &InputFrame, c2s: &rustudio_core::RefMap, player: Ref) -> mlua::Result<()> {
    if !input.actions.is_empty() {
        if let Ok(f) = lua.globals().get::<Function>("__rs_ias_set_remote_state") {
            for (a, v) in &input.actions {
                let Some(sa) = c2s.get(a).copied() else { continue };
                if !world(lua)?.d().exists(sa) {
                    continue;
                }
                f.call::<()>((inst_value(lua, sa)?, v.to_lua(lua)?))?;
            }
        }
    }
    for (cs, fields) in &input.control {
        if let Some(scs) = c2s.get(cs).copied() {
            world_controls::set_remote_fields(lua, scs, fields);
        }
    }
    if let Some(cam) = input.camera {
        world(lua)?.camera_states.insert(player, cam);
    }
    Ok(())
}

/// View of one historical input frame. Leave the live input devices,
/// staged control changes and their event queues alone during resimulation.
pub struct ReplayInput {
    actions: Option<Function>,
    _controls: world_controls::ReplayControls,
}

impl Drop for ReplayInput {
    fn drop(&mut self) {
        if let Some(f) = &self.actions {
            let _ = f.call::<()>(Value::Nil);
        }
    }
}

pub fn apply_client_replay(lua: &Lua, input: &InputFrame, previous: Option<&InputFrame>) -> mlua::Result<ReplayInput> {
    let id = world(lua)?.d().id;
    let actions = lua.globals().get::<Function>("__rs_ias_replay").ok();
    if let Some(f) = &actions {
        let states = lua.create_table_with_capacity(0, input.actions.len())?;
        for (a, value) in &input.actions {
            if world(lua)?.d().exists(*a) {
                states.raw_set(inst_value(lua, *a)?, value.to_lua(lua)?)?;
            }
        }
        f.call::<()>(states)?;
    }
    Ok(ReplayInput {
        actions,
        _controls: world_controls::replay_fields(id, input, previous),
    })
}
