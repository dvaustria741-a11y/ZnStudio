//! Animation curve key datatypes Studio has and rustudio's ltypes.rs
//! doesn't: RotationCurveKey and ValueCurveKey (FloatCurveKey is in
//! ltypes.rs). Measured in Studio (offline Studio, 2026-11-07):
//! - `RotationCurveKey.new(time, cframe, interp = Cubic)` keeps only the
//!   rotation of the CFrame; LeftTangent / RightTangent start at 0 (not nil,
//!   unlike FloatCurveKey) and tostring gives
//!   `{Linear, 1, x, y, z, R00 … R22, left, right}` with %.9g numbers.
//! - `ValueCurveKey.new(time, value, interp = Constant)`: Time, Value,
//!   Interpolation, tangents; tostring gives "" (Studio prints nothing for
//!   it). See LValueCurveKey for its writes (REE proxy_values, Studio 0.747).

use glam::{Mat3, Vec3};
use mlua::{Lua, MetaMethod, UserData, UserDataFields, UserDataMethods, Value};

use crate::ltypes::{enum_arg, enum_value, rt_err, LCFrame, LEnumItem};
use rustudio_core::math::Xform;

/// Studio's `%.9g` number text ("0.540302336", "5.96046448e-08").
pub fn g9(x: f64) -> String {
    if x == 0.0 {
        return "0".into();
    }
    if !x.is_finite() {
        return if x.is_nan() { "nan".into() } else if x > 0.0 { "inf".into() } else { "-inf".into() };
    }
    let exp = x.abs().log10().floor() as i32;
    let trim = |s: String| -> String {
        if s.contains('.') {
            s.trim_end_matches('0').trim_end_matches('.').to_string()
        } else {
            s
        }
    };
    if !(-5..9).contains(&exp) {
        let s = format!("{:.8e}", x);
        let (m, e) = s.split_once('e').unwrap_or((&s, "0"));
        let e: i32 = e.parse().unwrap_or(0);
        format!("{}e{}{:02}", trim(m.to_string()), if e < 0 { '-' } else { '+' }, e.abs())
    } else {
        let decimals = (8 - exp).max(0) as usize;
        trim(format!("{:.*}", decimals, x))
    }
}

#[derive(Debug, Clone)]
pub struct LRotationCurveKey {
    pub time: f32,
    pub rot: Mat3,
    pub interp: LEnumItem,
    pub left: f32,
    pub right: f32,
}

impl LRotationCurveKey {
    pub fn cframe(&self) -> LCFrame {
        LCFrame(Xform { pos: Vec3::ZERO, rot: self.rot })
    }
}

impl UserData for LRotationCurveKey {
    fn add_fields<F: UserDataFields<Self>>(f: &mut F) {
        f.add_meta_field("__type", "RotationCurveKey");
        f.add_field_method_get("Time", |_, this| Ok(this.time as f64));
        f.add_field_method_get("Value", |_, this| Ok(this.cframe()));
        f.add_field_method_get("Interpolation", |lua, this| enum_value(lua, this.interp.clone()));
        f.add_field_method_get("LeftTangent", |_, this| Ok(this.left as f64));
        f.add_field_method_get("RightTangent", |_, this| Ok(this.right as f64));
        f.add_field_method_set("LeftTangent", |_, this, v: f32| {
            this.left = v;
            Ok(())
        });
        f.add_field_method_set("RightTangent", |_, this, v: f32| {
            this.right = v;
            Ok(())
        });
    }

    fn add_methods<M: UserDataMethods<Self>>(m: &mut M) {
        m.add_meta_method(MetaMethod::ToString, |_, this, ()| {
            let r = this.rot;
            let mut parts = vec![this.interp.name.clone(), g9(this.time as f64)];
            parts.extend(["0", "0", "0"].map(String::from));
            for row in 0..3 {
                for col in 0..3 {
                    parts.push(g9(r.col(col)[row] as f64));
                }
            }
            parts.push(g9(this.left as f64));
            parts.push(g9(this.right as f64));
            Ok(format!("{{{}}}", parts.join(", ")))
        });
        m.add_meta_method(MetaMethod::Eq, |_, this, o: mlua::AnyUserData| {
            let Ok(o) = o.borrow::<LRotationCurveKey>() else { return Ok(false) };
            Ok(this.time == o.time
                && this.rot == o.rot
                && this.interp == o.interp
                && this.left == o.left
                && this.right == o.right)
        });
    }
}

/// ValueCurveKey as Studio 0.747 has it (REE proxy_values "key-*"): a
/// time a write that is no number leaves unreadable (nil, equal to
/// nothing), a left tangent any mode takes, a right one only Cubic (which
/// leaving Cubic drops); a nil tangent write changes nothing.
#[derive(Clone)]
pub struct LValueCurveKey {
    pub time: Option<f32>,
    pub value: Value,
    pub interp: LEnumItem,
    pub left: Option<f32>,
    pub right: Option<f32>,
}

/// A key interpolation an EnumItem of KeyInterpolationMode gives, nothing
/// else ("Invalid value for enum", "Invalid type 'Material' for enum").
fn key_interp(v: &Value) -> mlua::Result<LEnumItem> {
    const ENUM: &str = "KeyInterpolationMode";
    let item = match v {
        Value::UserData(u) => u.borrow::<LEnumItem>().ok().map(|e| e.clone()),
        _ => None,
    };
    match item {
        Some(e) if e.enum_type == ENUM => Ok(e),
        Some(e) => Err(rt_err(format!("Invalid type '{}' for enum '{ENUM}'", e.enum_type))),
        None => Err(rt_err(format!("Invalid value for enum '{ENUM}'"))),
    }
}

/// A tangent write's number: a numeric string reads as its number, anything
/// else is NaN ("key-tangent-writes ... ok 2 | ok nan | ok nan").
fn key_tangent(lua: &Lua, v: Value) -> mlua::Result<f32> {
    Ok(lua.coerce_number(v)?.map_or(f32::NAN, |n| n as f32))
}

impl UserData for LValueCurveKey {
    fn add_fields<F: UserDataFields<Self>>(f: &mut F) {
        f.add_meta_field("__type", "ValueCurveKey");
        f.add_field_method_get("Time", |_, this| Ok(this.time.map(|t| t as f64)));
        f.add_field_method_set("Time", |lua, this, v: Value| {
            this.time = lua.coerce_number(v)?.map(|n| n as f32);
            Ok(())
        });
        f.add_field_method_get("Value", |lua, this| {
            crate::runtime::table_copy::materialize_value(lua, &this.value)
        });
        f.add_field_method_set("Value", |lua, this, v: Value| {
            if v.is_nil() {
                return Err(rt_err("Failed to get input value for setValue of ValueCurveKey"));
            }
            this.value = crate::runtime::table_copy::capture_value(lua, &v, 3)?;
            Ok(())
        });
        f.add_field_method_get("Interpolation", |lua, this| enum_value(lua, this.interp.clone()));
        f.add_field_method_set("Interpolation", |_, this, v: Value| {
            this.interp = key_interp(&v)?;
            if this.interp.name != "Cubic" {
                this.right = None;
            }
            Ok(())
        });
        f.add_field_method_get("LeftTangent", |_, this| Ok(this.left.map(|t| t as f64)));
        f.add_field_method_set("LeftTangent", |lua, this, v: Value| {
            if !v.is_nil() {
                this.left = Some(key_tangent(lua, v)?);
            }
            Ok(())
        });
        f.add_field_method_get("RightTangent", |_, this| Ok(this.right.map(|t| t as f64)));
        f.add_field_method_set("RightTangent", |lua, this, v: Value| {
            if v.is_nil() {
                return Ok(());
            }
            if this.interp.name != "Cubic" {
                return Err(rt_err(
                    "Attempting to set a right tangent value on a curve key for which the interpolation mode is not Cubic",
                ));
            }
            this.right = Some(key_tangent(lua, v)?);
            Ok(())
        });
    }

    fn add_methods<M: UserDataMethods<Self>>(m: &mut M) {
        m.add_meta_method(MetaMethod::ToString, |_, _, ()| Ok(""));
        // Studio returns a fresh key for each read, but compares the fields
        // by value. Captured tables retain their separate identities; a
        // function equals nothing ("key-eq ... ok false true false true").
        m.add_meta_method(MetaMethod::Eq, |_, this, other: mlua::AnyUserData| {
            let Ok(other) = other.borrow::<LValueCurveKey>() else { return Ok(false) };
            let value_eq = !matches!(this.value, Value::Function(_)) && this.value.equals(&other.value)?;
            Ok(this.time.is_some_and(|t| Some(t) == other.time)
                && this.interp == other.interp
                && this.left == other.left
                && this.right == other.right
                && value_eq)
        });
    }
}

/// A key with no value (a script-made ValueCurve's GetKeyAtIndex, which
/// ValueCurveKey.new cannot make).
pub fn empty_value_key(lua: &Lua) -> mlua::Result<mlua::Function> {
    lua.create_function(|_, ()| {
        Ok(LValueCurveKey {
            time: Some(0.0),
            value: Value::Nil,
            interp: key_interp_named("Constant"),
            left: None,
            right: None,
        })
    })
}

fn key_interp_named(name: &str) -> LEnumItem {
    LEnumItem::from_name("KeyInterpolationMode", name).unwrap_or(LEnumItem {
        enum_type: "KeyInterpolationMode".into(),
        name: name.into(),
        value: 0,
    })
}
/// Studio's cast-failure name for a Lua value ("double", "string", …).
pub fn cast_name(v: &Value) -> String {
    match v {
        Value::Nil => "nil".into(),
        Value::Boolean(_) => "bool".into(),
        Value::Integer(_) | Value::Number(_) => "double".into(),
        Value::String(_) => "string".into(),
        Value::Table(_) => "table".into(),
        Value::Function(_) => "function".into(),
        Value::UserData(u) => crate::ltypes::userdata_type_name(u),
        other => other.type_name().into(),
    }
}

pub fn install(lua: &Lua) -> mlua::Result<()> {
    let g = lua.globals();
    let rck = lua.create_table()?;
    rck.set(
        "new",
        lua.create_function(|_, (t, cf, mode): (Value, Value, Option<Value>)| {
            let time = match t {
                Value::Number(n) => n as f32,
                Value::Integer(n) => n as f32,
                ref v => return Err(rt_err(format!("Unable to cast {} to float", cast_name(v)))),
            };
            let rot = match &cf {
                Value::UserData(u) => crate::ltypes::cframe_of(u).map(|c| c.rot),
                _ => None,
            }
            .ok_or_else(|| rt_err(format!("Unable to cast {} to CoordinateFrame", cast_name(&cf))))?;
            Ok(LRotationCurveKey {
                time,
                rot,
                interp: enum_arg(mode.as_ref(), "KeyInterpolationMode", "Cubic")?,
                left: 0.0,
                right: 0.0,
            })
        })?,
    )?;
    g.set("RotationCurveKey", rck)?;
    let vck = lua.create_table()?;
    vck.set(
        "new",
        lua.create_function(|lua, args: mlua::Variadic<Value>| {
            // (REE proxy_values "key-errors": 2 or 3 arguments, a nil value
            // refused; "key-time": a time that is no number is 0; "key-new":
            // Constant unless given)
            let n = args.len();
            if !(2..=3).contains(&n) {
                return Err(rt_err("ValueCurveKey.new expects 2 or 3 input arguments"));
            }
            let time = lua.coerce_number(args[0].clone())?.unwrap_or(0.0) as f32;
            if args[1].is_nil() {
                return Err(rt_err("Failed to get value for second argument in ValueCurveKey"));
            }
            let interp = match args.get(2) {
                Some(v) => key_interp(v)?,
                None => key_interp_named("Constant"),
            };
            let value = crate::runtime::table_copy::capture_value(lua, &args[1], n)?;
            Ok(LValueCurveKey { time: Some(time), value, interp, left: None, right: None })
        })?,
    )?;
    g.set("ValueCurveKey", vck)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::g9;

    #[test]
    fn studio_number_text() {
        assert_eq!(g9(0.540302336), "0.540302336");
        assert_eq!(g9(5.96046448e-08), "5.96046448e-08");
        assert_eq!(g9(1.0), "1");
        assert_eq!(g9(-0.841470957), "-0.841470957");
        assert_eq!(g9(0.99999994), "0.99999994");
    }
}
