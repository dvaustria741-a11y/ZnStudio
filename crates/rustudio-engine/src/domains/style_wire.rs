//! A StyleRule's tables as the rule's own values: its properties as
//! `PropertiesSerialize` (Roblox's attribute encoding) and its transitions as
//! `PropertyTransitionsSerialize` (packed by gui_input.luau), as a model file
//! keeps them, so a clone and replication carry them; gui_input.luau keeps
//! the working tables and writes these after each change (REE src/styles/
//! mod.rs, codec.rs; tools/parity/expected/loopback/style_replication.txt).
//! Stored raw: neither fires Changed nor is a member scripts see.

use mlua::{Lua, Table, Value};
use rbx_dom_weak::types::{Attributes, Variant};
use rbx_dom_weak::ustr;

use crate::runtime::{attribute_value, opt_inst, variant_to_lua, world, RepOp};

pub const PROPERTIES: &str = "PropertiesSerialize";
pub const TRANSITIONS: &str = "PropertyTransitionsSerialize";

/// Whether `name` is one of a StyleRule's tables.
pub fn is_table(name: &str) -> bool {
    name == PROPERTIES || name == TRANSITIONS
}

/// `G.style_put(rule, properties, transitions)` and `G.style_get(rule)`.
pub fn install(lua: &Lua, g: &Table) -> mlua::Result<()> {
    g.set(
        "style_put",
        lua.create_function(|lua, (rule, props, trans): (Value, Table, mlua::String)| {
            let Some(r) = opt_inst(&rule) else { return Ok(()) };
            let mut attributes = Attributes::new();
            for pair in props.pairs::<mlua::String, Value>() {
                let (k, v) = pair?;
                if let Ok(Some(v)) = attribute_value(&v) {
                    attributes.insert(String::from_utf8_lossy(&k.as_bytes()).into_owned(), v);
                }
            }
            let trans = trans.as_bytes().to_vec();
            let mut w = world(lua)?;
            let Some(i) = w.dm().dom.get_by_ref_mut(r) else { return Ok(()) };
            i.properties.insert(ustr(PROPERTIES), Variant::Attributes(attributes));
            i.properties.insert(ustr(TRANSITIONS), Variant::BinaryString(trans.into()));
            w.record(RepOp::Prop(r, PROPERTIES.into()));
            w.record(RepOp::Prop(r, TRANSITIONS.into()));
            Ok(())
        })?,
    )?;
    g.set(
        "style_get",
        lua.create_function(|lua, rule: Value| {
            let Some(r) = opt_inst(&rule) else { return Ok((Value::Nil, Value::Nil)) };
            let (props, trans) = {
                let w = world(lua)?;
                let Some(i) = w.d().dom.get_by_ref(r) else { return Ok((Value::Nil, Value::Nil)) };
                (i.properties.get(&ustr(PROPERTIES)).cloned(), i.properties.get(&ustr(TRANSITIONS)).cloned())
            };
            let props = match props {
                Some(Variant::Attributes(a)) => {
                    let t = lua.create_table()?;
                    for (k, v) in a.iter() {
                        t.raw_set(k.as_str(), variant_to_lua(lua, v, None)?)?;
                    }
                    Value::Table(t)
                }
                _ => Value::Nil,
            };
            let trans = match trans {
                Some(Variant::BinaryString(b)) => Value::String(lua.create_string(AsRef::<[u8]>::as_ref(&b))?),
                _ => Value::Nil,
            };
            Ok((props, trans))
        })?,
    )?;
    Ok(())
}
