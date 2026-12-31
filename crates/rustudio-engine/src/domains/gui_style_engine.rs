//! Native Rust steady-state StyleSheet evaluation, nearest-link cascade,
//! `$token` resolution, property casting, detached pseudo-instance lifecycle,
//! and isolated `GuiShare` overlay updates.
//!
//! Runs when no active `StyleTransition` tween is in flight, avoiding per-node
//! Lua userdata wrapping, Lua table churn, `pcall`, and Lua↔Rust boundary
//! crossings for every matched/mounted/destroyed GUI instance.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use mlua::{Lua, Table, Value};
use rbx_dom_weak::types::{
    BrickColor, Color3, ColorSequence, ColorSequenceKeypoint, Content, Enum, Font, NumberRange,
    NumberSequence, NumberSequenceKeypoint, Rect as RbxRect, Ref, UDim, UDim2, Variant,
    VariantType, Vector2,
};
use rbx_dom_weak::{Instance, InstanceBuilder, Ustr, WeakDom, ustr};
use rustc_hash::{FxHashMap, FxHashSet};
use rustudio_core::doc::{self, Document};

use crate::ltypes::{
    LBrickColor, LColor3, LColorSequence, LEnumItem, LFont, LNumberRange, LNumberSequence, LRect,
    LUDim, LUDim2, LVector2,
};
use crate::runtime::{
    inst_value, opt_inst, opt_ud, prop_desc, variant_to_lua, world,
};

use super::style_match::{self, LinkMatch};
use super::{
    stored, style_apply_number_limit, style_format_g6, style_prop_target_for, style_text_number,
};

/// Lossless native representation of a `StyleRule:SetProperty` value.
#[derive(Clone, Debug)]
enum StyleRawVal {
    Bool(bool),
    Num(f64),
    Str(String),
    Color3([f32; 3]),
    BrickColor(BrickColor),
    UDim(f32, i32),
    UDim2(f32, i32, f32, i32),
    Vec2(f32, f32),
    Rect(f32, f32, f32, f32),
    Font(Font),
    Enum(String, String, u32),
    NumSeq(NumberSequence),
    ColSeq(ColorSequence),
    NumRange(f32, f32),
    Unsupported,
}

impl StyleRawVal {
    fn from_lua(val: &Value) -> Self {
        match val {
            Value::Boolean(b) => Self::Bool(*b),
            Value::Number(n) => Self::Num(*n),
            Value::Integer(n) => Self::Num(*n as f64),
            Value::String(s) => match s.to_str() {
                Ok(t) => Self::Str(t.to_string()),
                Err(_) => Self::Unsupported,
            },
            _ => {
                if let Some(c) = opt_ud::<LColor3>(val) {
                    Self::Color3(c.0)
                } else if let Some(bc) = opt_ud::<LBrickColor>(val) {
                    Self::BrickColor(bc.0)
                } else if let Some(u) = opt_ud::<LUDim>(val) {
                    Self::UDim(u.scale, u.offset)
                } else if let Some(u) = opt_ud::<LUDim2>(val) {
                    Self::UDim2(u.x.scale, u.x.offset, u.y.scale, u.y.offset)
                } else if let Some(v) = opt_ud::<LVector2>(val) {
                    Self::Vec2(v.0.x, v.0.y)
                } else if let Some(r) = opt_ud::<LRect>(val) {
                    Self::Rect(r.min.x, r.min.y, r.max.x, r.max.y)
                } else if let Some(f) = opt_ud::<LFont>(val) {
                    Self::Font(f.0.clone())
                } else if let Some(e) = opt_ud::<LEnumItem>(val) {
                    Self::Enum(e.enum_type.clone(), e.name.clone(), e.value)
                } else if let Some(ns) = opt_ud::<LNumberSequence>(val) {
                    Self::NumSeq(NumberSequence {
                        keypoints: ns
                            .keypoints
                            .iter()
                            .map(|k| NumberSequenceKeypoint::new(k.time, k.value, k.envelope))
                            .collect(),
                    })
                } else if let Some(cs) = opt_ud::<LColorSequence>(val) {
                    Self::ColSeq(ColorSequence {
                        keypoints: cs
                            .keypoints
                            .iter()
                            .map(|k| {
                                ColorSequenceKeypoint::new(
                                    k.time,
                                    Color3::new(k.value[0], k.value[1], k.value[2]),
                                )
                            })
                            .collect(),
                    })
                } else if let Some(nr) = opt_ud::<LNumberRange>(val) {
                    Self::NumRange(nr.min, nr.max)
                } else if let Some(c) = opt_ud::<crate::runtime::editable::LContent>(val) {
                    Self::Str(c.0.as_uri().unwrap_or("").to_string())
                } else {
                    Self::Unsupported
                }
            }
        }
    }

    fn from_variant(v: &Variant) -> Option<Self> {
        Some(match v {
            Variant::Bool(b) => Self::Bool(*b),
            Variant::Float32(f) => Self::Num(*f as f64),
            Variant::Float64(f) => Self::Num(*f),
            Variant::Int32(n) => Self::Num(*n as f64),
            Variant::Int64(n) => Self::Num(*n as f64),
            Variant::String(s) => Self::Str(s.clone()),
            Variant::Color3(c) => Self::Color3([c.r, c.g, c.b]),
            Variant::Color3uint8(c) => {
                Self::Color3([c.r as f32 / 255.0, c.g as f32 / 255.0, c.b as f32 / 255.0])
            }
            Variant::BrickColor(bc) => Self::BrickColor(*bc),
            Variant::UDim(u) => Self::UDim(u.scale, u.offset),
            Variant::UDim2(u) => Self::UDim2(u.x.scale, u.x.offset, u.y.scale, u.y.offset),
            Variant::Vector2(v) => Self::Vec2(v.x, v.y),
            Variant::Rect(r) => Self::Rect(r.min.x, r.min.y, r.max.x, r.max.y),
            Variant::Font(f) => Self::Font(f.clone()),
            Variant::EnumItem(e) => Self::Enum(e.ty.clone(), String::new(), e.value),
            Variant::NumberSequence(ns) => Self::NumSeq(ns.clone()),
            Variant::ColorSequence(cs) => Self::ColSeq(cs.clone()),
            Variant::NumberRange(nr) => Self::NumRange(nr.min, nr.max),
            Variant::Content(c) => Self::Str(c.as_uri().unwrap_or("").to_string()),
            Variant::ContentId(c) => Self::Str(c.as_str().to_string()),
            _ => return None,
        })
    }

    fn type_name(&self) -> &'static str {
        match self {
            Self::Bool(_) => "bool",
            Self::Num(_) => "double",
            Self::Str(_) => "string",
            Self::Color3(_) => "Color3",
            Self::BrickColor(_) => "BrickColor",
            Self::UDim(..) => "UDim",
            Self::UDim2(..) => "UDim2",
            Self::Vec2(..) => "Vector2",
            Self::Rect(..) => "Rect",
            Self::Font(_) => "Font",
            Self::Enum(..) => "token",
            Self::NumSeq(_) => "NumberSequence",
            Self::ColSeq(_) => "ColorSequence",
            Self::NumRange(..) => "NumberRange",
            Self::Unsupported => "Variant",
        }
    }
}

fn token_name(s: &str) -> Option<&str> {
    let trimmed = s.trim_matches(|c| matches!(c, ' ' | '\t' | '\n' | '\r'));
    let rest = trimmed.strip_prefix('$')?;
    if rest.is_empty()
        || !rest
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return None;
    }
    Some(rest)
}

enum CastOut {
    Ok(Ustr, Variant),
    Warn(String),
    Skip,
}

fn cast_style_val_native(cls: &str, prop: &str, val: &StyleRawVal) -> CastOut {
    let Some(canon) = style_prop_target_for(cls, prop) else {
        return CastOut::Skip;
    };
    let from_name = val.type_name();
    if prop == "Font" && canon == "FontFace" {
        if let StyleRawVal::Enum(ty, _, ev) = val {
            if ty == "Font" {
                if let Some(face) = crate::font_enum::face_of_enum(*ev) {
                    return CastOut::Ok(ustr("FontFace"), Variant::Font(face));
                }
            }
        }
        return CastOut::Warn("Variant cast failed".to_string());
    }
    let is_legacy_bc = (prop == "BackgroundColor" && canon == "BackgroundColor3")
        || (prop == "TextColor" && canon == "TextColor3");
    if is_legacy_bc && !matches!(val, StyleRawVal::Color3(_) | StyleRawVal::BrickColor(_)) {
        return CastOut::Warn(format!("Unable to cast {from_name} to BrickColor"));
    }
    let (canon_key, vt, en_owned): (&str, VariantType, Option<String>) =
        if let Some((ck, dt, ro)) = prop_desc(cls, canon) {
            if ro {
                return CastOut::Skip;
            }
            match dt {
                rbx_reflection::DataType::Value(t) => (ck, t, None),
                rbx_reflection::DataType::Enum(e) => (ck, VariantType::Enum, Some(e.to_owned())),
                _ => return CastOut::Skip,
            }
        } else if let Some(s) = stored(cls, canon) {
            (s.1, s.2, (!s.3.is_empty()).then(|| s.3.to_string()))
        } else if cls == "Path2D" {
            match canon {
                "Closed" | "Visible" => (canon, VariantType::Bool, None),
                "Color3" => (canon, VariantType::Color3, None),
                "Thickness" => (canon, VariantType::Float32, None),
                "ZIndex" => (canon, VariantType::Int32, None),
                _ => return CastOut::Skip,
            }
        } else {
            return CastOut::Skip;
        };
    let en = en_owned.as_deref();
    let ck = ustr(canon_key);
    match vt {
        VariantType::Float32 | VariantType::Float64 | VariantType::Int32 | VariantType::Int64 => {
            let to_name = match vt {
                VariantType::Int32 => "int",
                VariantType::Int64 => "int64",
                VariantType::Float32 => "float",
                _ => "double",
            };
            let num_val = match val {
                StyleRawVal::Num(n) => Some(*n),
                StyleRawVal::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
                StyleRawVal::Str(s) => style_text_number(s),
                _ => None,
            };
            let Some(n) = num_val else {
                return CastOut::Warn(format!("Unable to cast {from_name} to {to_name}"));
            };
            let typed = match vt {
                VariantType::Int32 => {
                    let r = n.round() + 0.0;
                    if r >= i32::MIN as f64 && r <= i32::MAX as f64 {
                        r
                    } else {
                        i32::MIN as f64
                    }
                }
                VariantType::Int64 => {
                    let r = n.round() + 0.0;
                    if r.is_finite() && r.abs() < 9.223372036854775808e18 {
                        r
                    } else {
                        0.0
                    }
                }
                VariantType::Float32 => (n as f32) as f64,
                _ => n,
            };
            let Some(clamped) = style_apply_number_limit(cls, canon_key, typed) else {
                return CastOut::Skip;
            };
            let var = match vt {
                VariantType::Int32 => Variant::Int32(clamped as i32),
                VariantType::Int64 => Variant::Int64(clamped as i64),
                VariantType::Float32 => Variant::Float32(clamped as f32),
                _ => Variant::Float64(clamped),
            };
            CastOut::Ok(ck, var)
        }
        VariantType::Bool => {
            let b = match val {
                StyleRawVal::Bool(b) => Some(*b),
                StyleRawVal::Num(n) => Some(*n != 0.0),
                StyleRawVal::Str(s) => match s.as_str() {
                    "true" => Some(true),
                    "false" => Some(false),
                    _ => None,
                },
                _ => None,
            };
            match b {
                Some(b) => CastOut::Ok(ck, Variant::Bool(b)),
                None => CastOut::Warn(format!("Unable to cast {from_name} to bool")),
            }
        }
        VariantType::String => {
            let text = match val {
                StyleRawVal::Str(s) => Some(s.clone()),
                StyleRawVal::Num(n) => Some(crate::runtime::cast_number_text(*n)),
                StyleRawVal::Bool(b) => Some(if *b { "true" } else { "false" }.to_string()),
                StyleRawVal::Color3(c) => Some(format!(
                    "{}, {}, {}",
                    style_format_g6(c[0] as f64),
                    style_format_g6(c[1] as f64),
                    style_format_g6(c[2] as f64),
                )),
                StyleRawVal::Enum(_, name, _) if !name.is_empty() => Some(name.clone()),
                _ => None,
            };
            match text {
                Some(s) => CastOut::Ok(ck, Variant::String(s)),
                None => CastOut::Warn(format!("Unable to cast {from_name} to string")),
            }
        }
        VariantType::Color3 => {
            let rgb = match val {
                StyleRawVal::Color3(c) => Some(*c),
                StyleRawVal::BrickColor(bc) => {
                    let c = bc.to_color3uint8();
                    Some([c.r as f32 / 255.0, c.g as f32 / 255.0, c.b as f32 / 255.0])
                }
                _ => None,
            };
            match rgb {
                Some([r, g, b]) => CastOut::Ok(ck, Variant::Color3(Color3::new(r, g, b))),
                None => CastOut::Warn(format!("Unable to cast {from_name} to Color3")),
            }
        }
        VariantType::Enum => {
            if let (StyleRawVal::Enum(ty, _, ev), Some(expected)) = (val, en) {
                if ty == expected {
                    return CastOut::Ok(ck, Variant::Enum(Enum::from_u32(*ev)));
                }
            }
            CastOut::Warn("Variant cast failed".to_string())
        }
        VariantType::Vector2 => match val {
            StyleRawVal::Vec2(x, y) => {
                let (x, y) = if canon_key == "AnchorPoint" && doc::is_a(cls, "GuiObject") {
                    (x.clamp(0.0, 1.0), y.clamp(0.0, 1.0))
                } else {
                    (*x, *y)
                };
                CastOut::Ok(ck, Variant::Vector2(Vector2::new(x, y)))
            }
            _ => CastOut::Warn(format!("Unable to cast {from_name} to Vector2")),
        },
        VariantType::UDim => match val {
            StyleRawVal::UDim(s, o) => CastOut::Ok(ck, Variant::UDim(UDim::new(*s, *o))),
            _ => CastOut::Warn(format!("Unable to cast {from_name} to UDim")),
        },
        VariantType::UDim2 => match val {
            StyleRawVal::UDim2(xs, xo, ys, yo) => {
                CastOut::Ok(ck, Variant::UDim2(UDim2::new(UDim::new(*xs, *xo), UDim::new(*ys, *yo))))
            }
            _ => CastOut::Warn(format!("Unable to cast {from_name} to UDim2")),
        },
        VariantType::Rect => match val {
            StyleRawVal::Rect(x0, y0, x1, y1) => {
                CastOut::Ok(ck, Variant::Rect(RbxRect::new(Vector2::new(*x0, *y0), Vector2::new(*x1, *y1))))
            }
            _ => CastOut::Warn(format!("Unable to cast {from_name} to Rect")),
        },
        VariantType::Font => match val {
            StyleRawVal::Font(f) => CastOut::Ok(ck, Variant::Font(f.clone())),
            _ => CastOut::Warn(format!("Unable to cast {from_name} to Font")),
        },
        VariantType::NumberSequence => match val {
            StyleRawVal::NumSeq(ns) => CastOut::Ok(ck, Variant::NumberSequence(ns.clone())),
            _ => CastOut::Warn(format!("Unable to cast {from_name} to NumberSequence")),
        },
        VariantType::ColorSequence => match val {
            StyleRawVal::ColSeq(cs) => CastOut::Ok(ck, Variant::ColorSequence(cs.clone())),
            _ => CastOut::Warn(format!("Unable to cast {from_name} to ColorSequence")),
        },
        VariantType::NumberRange => match val {
            StyleRawVal::NumRange(lo, hi) => CastOut::Ok(ck, Variant::NumberRange(NumberRange::new(*lo, *hi))),
            _ => CastOut::Warn(format!("Unable to cast {from_name} to NumberRange")),
        },
        VariantType::Content => match val {
            StyleRawVal::Str(s) => {
                let c = if s.is_empty() {
                    Content::none()
                } else {
                    Content::from(s.clone())
                };
                CastOut::Ok(ck, Variant::Content(c))
            }
            _ => CastOut::Warn(format!("Unable to cast {from_name} to Content")),
        },
        VariantType::ContentId => match val {
            StyleRawVal::Str(s) => CastOut::Ok(ck, Variant::ContentId(s.clone().into())),
            _ => CastOut::Warn(format!("Unable to cast {from_name} to Content")),
        },
        _ => CastOut::Warn(format!("Unable to cast {from_name} to {vt:?}")),
    }
}

pub(super) type DirtyRootsStash = Rc<RefCell<FxHashMap<Ref, Vec<Ref>>>>;

#[derive(Clone, Default)]
struct CachedRuleCast {
    props: Vec<(Ustr, Variant)>,
    warnings: Vec<String>,
}

#[derive(Clone, Default)]
struct NativeRuleData {
    props: Vec<(Ustr, StyleRawVal)>,
    has_transitions: bool,
    has_tokens: bool,
    has_unsupported: bool,
    has_corner_conflict: bool,
    rev: u64,
    /// Per-class pre-cast `(canon_prop, Variant)` + warnings cache when `!has_tokens`.
    cast_cache: FxHashMap<Ustr, CachedRuleCast>,
}

#[derive(Clone)]
struct NativeSheetRule {
    rule_ref: Ref,
    rank: u32,
    kids: Vec<u32>, // 0-based indices into `NativeSheet::rules`
}

struct NativeSheet {
    rules: Vec<NativeSheetRule>,
    /// Per-sheet direct `StyleDerive` list in ascending `(Priority, child_order)` order
    /// (matching `StyleSheet:GetDerives()`).
    derive_map: FxHashMap<Ref, Vec<Ref>>,
    token_cache: FxHashMap<(Ref, String), Option<StyleRawVal>>,
}

struct NativePseudo {
    comp_ref: Ref,
    class: Ustr,
    name: Option<Ustr>,
    is_named: bool,
    values: Vec<(Ustr, Variant)>,
}

struct NativeLinkState {
    root: Ref,
    sheet: Ref,
    spec_gen: u64,
    props_gen: u64,
    matcher: LinkMatch,
}

#[derive(Default)]
pub(super) struct StyleEngine {
    doc_id: u64,
    pub(super) active_fast: bool,
    rules: FxHashMap<Ref, NativeRuleData>,
    sheets: FxHashMap<Ref, NativeSheet>,
    links: FxHashMap<Ref, NativeLinkState>,
    last_ran: Vec<(Ref, Ref)>, // (link_ref, root_ref) shallow -> deep
    styled: FxHashMap<Ref, Vec<(Ustr, Variant)>>,
    pseudos: FxHashMap<Ref, Vec<(Ustr, NativePseudo)>>,
    matched_ever: FxHashSet<Ref>,
    reached: FxHashMap<Ref, bool>,
}

fn is_descendant_or_eq(d: &Document, anc: Ref, r: Ref) -> bool {
    let mut cur = r;
    while cur.is_some() {
        if cur == anc {
            return true;
        }
        cur = d.dom.get_by_ref(cur).map_or(Ref::none(), |i| i.parent());
    }
    false
}

fn variant_eq_style(a: &Variant, b: &Variant) -> bool {
    if a == b {
        return true;
    }
    match (a, b) {
        (Variant::Float32(x), Variant::Float64(y)) => (*x as f64 - *y).abs() <= 1e-5,
        (Variant::Float64(x), Variant::Float32(y)) => (*x - *y as f64).abs() <= 1e-5,
        (Variant::Color3(x), Variant::Color3uint8(y)) => {
            (x.r - y.r as f32 / 255.0).abs() <= 0.004
                && (x.g - y.g as f32 / 255.0).abs() <= 0.004
                && (x.b - y.b as f32 / 255.0).abs() <= 0.004
        }
        (Variant::Color3uint8(x), Variant::Color3(y)) => {
            (x.r as f32 / 255.0 - y.r).abs() <= 0.004
                && (x.g as f32 / 255.0 - y.g).abs() <= 0.004
                && (x.b as f32 / 255.0 - y.b).abs() <= 0.004
        }
        (Variant::Content(x), Variant::ContentId(y)) => x.as_uri().unwrap_or("") == y.as_str(),
        (Variant::ContentId(x), Variant::Content(y)) => x.as_str() == y.as_uri().unwrap_or(""),
        (Variant::Content(x), Variant::String(y)) => x.as_uri().unwrap_or("") == y.as_str(),
        (Variant::String(x), Variant::Content(y)) => x.as_str() == y.as_uri().unwrap_or(""),
        (Variant::ContentId(x), Variant::String(y)) => x.as_str() == y.as_str(),
        (Variant::String(x), Variant::ContentId(y)) => x.as_str() == y.as_str(),
        _ => false,
    }
}

fn resolve_token_native(
    d: &Document,
    sheet: &mut NativeSheet,
    rule_ref: Ref,
    raw: &str,
) -> Option<StyleRawVal> {
    if token_name(raw).is_none() {
        return Some(StyleRawVal::Str(raw.to_string()));
    }
    let cache_key = (rule_ref, raw.to_string());
    if let Some(cached) = sheet.token_cache.get(&cache_key) {
        return cached.clone();
    }
    // Build attribute lookup scope: rule -> ancestor rules up to StyleSheet -> derived sheets.
    let mut scope: Vec<Ref> = Vec::new();
    let mut cur = rule_ref;
    let mut found_sheet = None;
    while cur.is_some() {
        scope.push(cur);
        if let Some(inst) = d.dom.get_by_ref(cur) {
            if inst.class.as_str() == "StyleSheet" {
                found_sheet = Some(cur);
                break;
            }
            cur = inst.parent();
        } else {
            break;
        }
    }
    if let Some(sh) = found_sheet {
        // Walk only `sh`'s own StyleDerive chain (BFS, iterating each sheet's derives
        // in reverse order `for i = #ds, 1, -1`) so higher-priority/later derives win
        // and sibling or deriving sheets never leak into `sh`'s token scope.
        let mut seen_sheets: FxHashSet<Ref> = FxHashSet::default();
        seen_sheets.insert(sh);
        let mut qi = scope.len() - 1;
        while qi < scope.len() {
            let cur_sh = scope[qi];
            if let Some(ds) = sheet.derive_map.get(&cur_sh) {
                for &dref in ds.iter().rev() {
                    if seen_sheets.insert(dref) {
                        scope.push(dref);
                    }
                }
            }
            qi += 1;
        }
    }

    let attr_key = rustudio_core::ukey!("Attributes");
    let mut cur_val = StyleRawVal::Str(raw.to_string());
    let mut seen_names: Vec<String> = Vec::new();
    let mut next_name = token_name(raw).map(|s| s.to_string());
    while let Some(name) = next_name {
        if seen_names.iter().any(|s| s == &name) {
            // Cycle: return original string unchanged (matches Lua resolve_token).
            cur_val = StyleRawVal::Str(raw.to_string());
            break;
        }
        seen_names.push(name.clone());
        let mut found: Option<StyleRawVal> = None;
        for &sref in &scope {
            if let Some(Variant::Attributes(attrs)) =
                d.dom.get_by_ref(sref).and_then(|i| i.properties.get(&attr_key))
            {
                if let Some(av) = attrs.get(name.as_str()) {
                    found = StyleRawVal::from_variant(av);
                    break;
                }
            }
        }
        let Some(fv) = found else {
            cur_val = StyleRawVal::Str(raw.to_string());
            break;
        };
        next_name = match &fv {
            StyleRawVal::Str(s) => token_name(s).map(|t| t.to_string()),
            _ => None,
        };
        cur_val = fv;
    }
    let out = Some(cur_val);
    sheet.token_cache.insert(cache_key, out.clone());
    out
}

fn parse_pseudo_key(key: Ustr) -> (Ustr, Option<Ustr>, bool) {
    let s = key.as_str();
    match s.split_once('#') {
        Some((cls, name)) => (ustr(cls), Some(ustr(name)), true),
        None => (key, None, false),
    }
}

fn selector_error_for_rule(d: &Document, r: Ref) -> String {
    style_match::selector::rule_selector_error(d, r)
}

#[inline]
fn prop_vec_set(v: &mut Vec<(Ustr, Variant)>, key: Ustr, val: Variant) {
    if let Some((_, existing)) = v.iter_mut().find(|(k, _)| *k == key) {
        *existing = val;
    } else {
        v.push((key, val));
    }
}

#[inline]
fn prop_vec_get(v: &[(Ustr, Variant)], key: Ustr) -> Option<&Variant> {
    v.iter().find(|(k, _)| *k == key).map(|(_, val)| val)
}

fn build_detached_instance_cached(
    p: &NativePseudo,
    cache: &mut Vec<(Ustr, Option<Ustr>, Vec<(Ustr, Variant)>, Arc<Instance>)>,
) -> Arc<Instance> {
    if let Some((_, _, _, inst)) = cache.iter().find(|(cls, name, vals, _)| {
        *cls == p.class && *name == p.name && vals.len() == p.values.len() && *vals == p.values
    }) {
        return Arc::clone(inst);
    }
    let mut builder = InstanceBuilder::new(p.class.as_str());
    if let Some(n) = p.name {
        builder = builder.with_name(n.as_str());
    }
    for (k, v) in &p.values {
        builder = builder.with_property(*k, v.clone());
    }
    let arc = Arc::new(WeakDom::new(builder).root().clone());
    if cache.len() < 128 {
        cache.push((p.class, p.name, p.values.clone(), Arc::clone(&arc)));
    }
    arc
}

/// Evaluates sorted rule indices for `(cls, rule_seqs)` into `(prop, Variant)`
/// entries + any warnings tagged by target `Ref`.
fn eval_rules_native(
    d: &Document,
    sheet: &mut NativeSheet,
    rules_map: &mut FxHashMap<Ref, NativeRuleData>,
    target_ref: Ref,
    cls_u: Ustr,
    rule_seqs: &[u32],
    out_props: &mut Vec<(Ustr, Variant)>,
    warnings: &mut Vec<(Ref, String)>,
) {
    out_props.clear();
    let cls = cls_u.as_str();
    let mut sorted_buf: Vec<u32> = Vec::new();
    let seqs: &[u32] = if rule_seqs.len() > 1 {
        sorted_buf.extend_from_slice(rule_seqs);
        sorted_buf.sort_by_key(|&seq| sheet.rules.get(seq as usize).map_or(u32::MAX, |r| r.rank));
        &sorted_buf
    } else {
        rule_seqs
    };
    let k_corner_radius = rustudio_core::ukey!("CornerRadius");
    let corner_keys = [
        rustudio_core::ukey!("TopLeftRadius"),
        rustudio_core::ukey!("TopRightRadius"),
        rustudio_core::ukey!("BottomLeftRadius"),
        rustudio_core::ukey!("BottomRightRadius"),
    ];
    for &seq in seqs {
        let Some(sr) = sheet.rules.get(seq as usize) else { continue };
        let rule_ref = sr.rule_ref;
        let Some(rd) = rules_map.get_mut(&rule_ref) else { continue };
        if rd.props.is_empty() {
            continue;
        }
        if !rd.has_tokens {
            let cached = rd.cast_cache.entry(cls_u).or_insert_with(|| {
                let mut c = CachedRuleCast::default();
                let uniform = cls == "UICorner" && rd.has_corner_conflict;
                if uniform {
                    let rname = d.dom.get_by_ref(rule_ref).map_or("", |i| i.name.as_str());
                    c.warnings.push(format!(
                        "StyleRule '{rname}': 'CornerRadius' and individual corner radius properties cannot be styled simultaneously. Use 'CornerRadius' for uniform corners or individual properties for per-corner control."
                    ));
                }
                for (k, raw) in &rd.props {
                    let ks = k.as_str();
                    if uniform && *k != k_corner_radius && ks.ends_with("Radius") {
                        continue;
                    }
                    if style_prop_target_for(cls, ks).is_none() {
                        continue;
                    }
                    match cast_style_val_native(cls, ks, raw) {
                        CastOut::Ok(ck, cval) => {
                            if uniform && ck == k_corner_radius {
                                for ckey in corner_keys {
                                    prop_vec_set(&mut c.props, ckey, cval.clone());
                                }
                            }
                            prop_vec_set(&mut c.props, ck, cval);
                        }
                        CastOut::Warn(msg) => {
                            let rname = d.dom.get_by_ref(rule_ref).map_or("", |i| i.name.as_str());
                            c.warnings.push(format!(
                                "Failed to apply StyleRule property '{ks}' from '{rname}': {msg}"
                            ));
                        }
                        CastOut::Skip => {}
                    }
                }
                c
            });
            for w in &cached.warnings {
                warnings.push((target_ref, w.clone()));
            }
            for (k, v) in &cached.props {
                prop_vec_set(out_props, *k, v.clone());
            }
            continue;
        }
        let uniform = cls == "UICorner" && rd.has_corner_conflict;
        if uniform {
            let rname = d.dom.get_by_ref(rule_ref).map_or("", |i| i.name.as_str());
            warnings.push((
                target_ref,
                format!(
                    "StyleRule '{rname}': 'CornerRadius' and individual corner radius properties cannot be styled simultaneously. Use 'CornerRadius' for uniform corners or individual properties for per-corner control."
                ),
            ));
        }
        for (k, raw) in &rd.props {
            let ks = k.as_str();
            if uniform && *k != k_corner_radius && ks.ends_with("Radius") {
                continue;
            }
            if style_prop_target_for(cls, ks).is_none() {
                continue;
            }
            let resolved_val;
            let effective = if let StyleRawVal::Str(s) = raw {
                if s.contains('$') {
                    match resolve_token_native(d, sheet, rule_ref, s) {
                        Some(v) => {
                            resolved_val = v;
                            &resolved_val
                        }
                        None => continue,
                    }
                } else {
                    raw
                }
            } else {
                raw
            };
            match cast_style_val_native(cls, ks, effective) {
                CastOut::Ok(ck, cval) => {
                    if uniform && ck == k_corner_radius {
                        for ckey in corner_keys {
                            prop_vec_set(out_props, ckey, cval.clone());
                        }
                    }
                    prop_vec_set(out_props, ck, cval);
                }
                CastOut::Warn(msg) => {
                    let rname = d.dom.get_by_ref(rule_ref).map_or("", |i| i.name.as_str());
                    warnings.push((
                        target_ref,
                        format!(
                            "Failed to apply StyleRule property '{ks}' from '{rname}': {msg}"
                        ),
                    ));
                }
                CastOut::Skip => {}
            }
        }
    }
}

pub(super) fn install(lua: &Lua, g: &Table, dirty_stash: DirtyRootsStash) -> mlua::Result<()> {
    let engine = Rc::new(RefCell::new(StyleEngine::default()));

    // Sync a single StyleRule's properties & transition presence into Rust.
    {
        let eng = engine.clone();
        g.set(
            "style_engine_sync_rule",
            lua.create_function(
                move |_, (rule_v, props_tbl, has_trans, rev): (Value, Option<Table>, bool, u64)| {
                    let Some(r) = opt_inst(&rule_v) else { return Ok(()) };
                    let mut props = Vec::new();
                    let mut has_tokens = false;
                    let mut has_unsupported = false;
                    let mut has_cr = false;
                    let mut has_indiv_cr = false;
                    if let Some(tbl) = props_tbl {
                        for pair in tbl.pairs::<mlua::LuaString, Value>() {
                            let (k, v) = pair?;
                            let ks = k.to_str()?;
                            let uk = ustr(&ks);
                            let raw = StyleRawVal::from_lua(&v);
                            if matches!(raw, StyleRawVal::Unsupported) {
                                has_unsupported = true;
                            }
                            if let StyleRawVal::Str(s) = &raw {
                                if s.contains('$') {
                                    has_tokens = true;
                                }
                            }
                            if ks.as_ref() == "CornerRadius" {
                                has_cr = true;
                            } else if matches!(
                                ks.as_ref(),
                                "TopLeftRadius" | "TopRightRadius" | "BottomLeftRadius" | "BottomRightRadius"
                            ) {
                                has_indiv_cr = true;
                            }
                            props.push((uk, raw));
                        }
                    }
                    let mut eng = eng.borrow_mut();
                    eng.rules.insert(
                        r,
                        NativeRuleData {
                            props,
                            has_transitions: has_trans,
                            has_tokens,
                            has_unsupported,
                            has_corner_conflict: has_cr && has_indiv_cr,
                            rev,
                            cast_cache: FxHashMap::default(),
                        },
                    );
                    Ok(())
                },
            )?,
        )?;
    }

    // Sync compiled sheet rule order, rank, nested rule kids, and derive chain.
    {
        let eng = engine.clone();
        g.set(
            "style_engine_sync_sheet",
            lua.create_function(
                move |_,
                      (sheet_v, rules_tbl, ranks_tbl, kids_tbl, derives_tbl): (
                    Value,
                    Table,
                    Table,
                    Option<Table>,
                    Table,
                )| {
                    let Some(sheet_ref) = opt_inst(&sheet_v) else {
                        return Ok(false);
                    };
                    let n = rules_tbl.raw_len();
                    let mut rules = Vec::with_capacity(n);
                    for i in 1..=n {
                        let entry: Table = rules_tbl.raw_get(i)?;
                        let rv: Value = entry.raw_get("rule")?;
                        let Some(rule_ref) = opt_inst(&rv) else {
                            return Ok(false);
                        };
                        let rank: u32 = ranks_tbl.raw_get(i).unwrap_or(i as u32);
                        let mut kids = Vec::new();
                        if let Some(kt) = &kids_tbl {
                            if let Ok(Some(list)) = kt.raw_get::<Option<Table>>(i) {
                                let kn = list.raw_len();
                                for j in 1..=kn {
                                    if let Ok(k_idx) = list.raw_get::<u32>(j) {
                                        if k_idx >= 1 {
                                            kids.push(k_idx - 1);
                                        }
                                    }
                                }
                            }
                        }
                        rules.push(NativeSheetRule { rule_ref, rank, kids });
                    }
                    let mut derive_map: FxHashMap<Ref, Vec<Ref>> = FxHashMap::default();
                    for pair in derives_tbl.pairs::<Value, Table>() {
                        let Ok((sk, list)) = pair else { continue };
                        let Some(sref) = opt_inst(&sk) else { continue };
                        let dn = list.raw_len();
                        let mut ds = Vec::with_capacity(dn);
                        for i in 1..=dn {
                            if let Ok(dv) = list.raw_get::<Value>(i) {
                                if let Some(dr) = opt_inst(&dv) {
                                    ds.push(dr);
                                }
                            }
                        }
                        derive_map.insert(sref, ds);
                    }
                    let mut eng = eng.borrow_mut();
                    let can_fast = rules.iter().all(|sr| {
                        eng.rules
                            .get(&sr.rule_ref)
                            .is_none_or(|rd| !rd.has_transitions && !rd.has_unsupported)
                    });
                    eng.sheets.insert(
                        sheet_ref,
                        NativeSheet {
                            rules,
                            derive_map,
                            token_cache: FxHashMap::default(),
                        },
                    );
                    Ok(can_fast)
                },
            )?,
        )?;
    }

    // Check whether all active sheets can run on the native Rust fast path.
    {
        let eng = engine.clone();
        g.set(
            "style_engine_can_fast",
            lua.create_function(move |_, sheets_tbl: Table| {
                let eng = eng.borrow();
                let n = sheets_tbl.raw_len();
                for i in 1..=n {
                    let Ok(sv) = sheets_tbl.raw_get::<Value>(i) else { continue };
                    let Some(sr) = opt_inst(&sv) else { return Ok(false) };
                    let Some(sh) = eng.sheets.get(&sr) else { return Ok(false) };
                    for r in &sh.rules {
                        if eng
                            .rules
                            .get(&r.rule_ref)
                            .is_some_and(|rd| rd.has_transitions || rd.has_unsupported)
                        {
                            return Ok(false);
                        }
                    }
                }
                Ok(true)
            })?,
        )?;
    }

    // Clear native engine state (called when all StyleLinks go away or when
    // falling back to Lua StyleTransition mode). When `emit_sigs` is true,
    // returns `(was_active, sigs)` so Luau fires `StyledPropertiesChanged` /
    // `StyledProp:*` teardown signals for listened instances before clearing.
    {
        let eng = engine.clone();
        g.set(
            "style_engine_clear",
            lua.create_function(move |lua, (drop_overlay, emit_sigs): (bool, Option<bool>)| {
                let mut eng = eng.borrow_mut();
                let was_active = eng.active_fast;
                eng.active_fast = false;
                let doc_id = eng.doc_id;
                let mut dels = Vec::new();
                let mut mods = Vec::new();
                let mut marks = Vec::new();
                let mut signals_out: Vec<(Ref, Option<Vec<String>>)> = Vec::new();
                if drop_overlay && was_active {
                    let want_sigs = emit_sigs.unwrap_or(false);
                    if want_sigs {
                        if let Ok(w) = world(lua) {
                            let d = w.d();
                            let mut signaled: FxHashSet<Ref> = FxHashSet::default();
                            for (&r, vals) in &eng.styled {
                                dels.push((r, None));
                                marks.push(rustudio_core::doc::Mark::Tree(r));
                                if w.listening.contains(&r) {
                                    if let Some(inst) = d.dom.get_by_ref(r) {
                                        let cls = inst.class.as_str();
                                        let mut changed_props: Option<Vec<String>> = None;
                                        if eng.reached.get(&r) == Some(&true) {
                                            let watched = crate::runtime::watched_style_props(lua, r)?;
                                            changed_props = (!watched.is_empty()).then_some(watched);
                                        } else {
                                            for (k, prev_v) in vals {
                                                let own_v = inst
                                                    .properties
                                                    .get(k)
                                                    .cloned()
                                                    .or_else(|| doc::class_default(cls, k.as_str()));
                                                let same = own_v
                                                    .as_ref()
                                                    .is_some_and(|b| variant_eq_style(prev_v, b));
                                                if !same {
                                                    changed_props
                                                        .get_or_insert_with(Vec::new)
                                                        .push(k.as_str().to_string());
                                                }
                                            }
                                        }
                                        signals_out.push((r, changed_props));
                                        signaled.insert(r);
                                    }
                                }
                            }
                            for &host in eng.pseudos.keys() {
                                mods.push((host, Vec::new()));
                                marks.push(rustudio_core::doc::Mark::Tree(host));
                                if w.listening.contains(&host)
                                    && d.dom.get_by_ref(host).is_some()
                                    && signaled.insert(host)
                                {
                                    let changed_props = if eng.reached.get(&host) == Some(&true) {
                                        let watched = crate::runtime::watched_style_props(lua, host)?;
                                        (!watched.is_empty()).then_some(watched)
                                    } else {
                                        None
                                    };
                                    signals_out.push((host, changed_props));
                                }
                            }
                            for (&r, &was_inside) in &eng.reached {
                                if was_inside
                                    && w.listening.contains(&r)
                                    && d.dom.get_by_ref(r).is_some()
                                    && signaled.insert(r)
                                {
                                    let watched = crate::runtime::watched_style_props(lua, r)?;
                                    let changed_props = (!watched.is_empty()).then_some(watched);
                                    signals_out.push((r, changed_props));
                                }
                            }
                            if signals_out.len() > 1 {
                                style_match::post_order_sort_doc(d, &mut signals_out);
                            }
                        }
                    } else {
                        for &r in eng.styled.keys() {
                            dels.push((r, None));
                            marks.push(rustudio_core::doc::Mark::Tree(r));
                        }
                        for &host in eng.pseudos.keys() {
                            mods.push((host, Vec::new()));
                            marks.push(rustudio_core::doc::Mark::Tree(host));
                        }
                    }
                }
                eng.links.clear();
                eng.last_ran.clear();
                eng.styled.clear();
                eng.pseudos.clear();
                eng.matched_ever.clear();
                eng.reached.clear();
                eng.sheets.clear();
                drop(eng);
                if !dels.is_empty() || !mods.is_empty() {
                    crate::gui::update_styled_props(doc_id, &[], &dels, mods);
                    if let Ok(mut w) = world(lua) {
                        crate::runtime::ext::note_styled_marks(&mut w, &marks);
                    }
                }
                let sig_tbl = if signals_out.is_empty() {
                    Value::Nil
                } else {
                    let t = lua.create_table_with_capacity(signals_out.len(), 0)?;
                    for (i, (r, props)) in signals_out.into_iter().enumerate() {
                        let row = lua.create_table_with_capacity(2, 0)?;
                        row.raw_set(1, inst_value(lua, r)?)?;
                        if let Some(ps) = props {
                            row.raw_set(2, lua.create_sequence_from(ps)?)?;
                        }
                        t.raw_set(i + 1, row)?;
                    }
                    Value::Table(t)
                };
                Ok((was_active, sig_tbl))
            })?,
        )?;
    }

    // Full steady-state restyle pass in pure Rust.
    {
        let eng = engine.clone();
        let dirty_stash = dirty_stash.clone();
        g.set(
            "style_engine_step",
            lua.create_function(
                move |lua,
                      (
                    active_links_tbl,
                    dirty_roots_tbl,
                    dirty_roots_native,
                    dirty_all,
                    active_queries_val,
                    props_gen,
                    links_moved,
                    changed_link_roots_tbl,
                    pending_dirty_tbl,
                    pending_all,
                    at_query_parents_tbl,
                ): (
                    Table,
                    Option<Table>,
                    bool,
                    bool,
                    Value,
                    u64,
                    bool,
                    Option<Table>,
                    Option<Table>,
                    bool,
                    Option<Table>,
                )| {
                    let _scope = rustudio_core::bench::scope("input_style_engine_step");
                    let active_queries = style_match::read_active_queries(&active_queries_val);
                    let (hovered, pressed) = {
                        let sh = crate::gui::share();
                        (sh.hovered.iter().copied().collect::<FxHashSet<_>>(), sh.pressed)
                    };

                    // Take native dirty_roots directly from Rust stash (zero Lua userdata wrapping).
                    let mut dirty_roots: FxHashMap<Ref, Vec<Ref>> = if dirty_roots_native {
                        std::mem::take(&mut *dirty_stash.borrow_mut())
                    } else {
                        FxHashMap::default()
                    };
                    if let Some(dr) = dirty_roots_tbl {
                        for pair in dr.pairs::<Value, Table>() {
                            let (rk, list) = pair?;
                            let Some(rr) = opt_inst(&rk) else { continue };
                            let n = list.raw_len();
                            let mut v = Vec::with_capacity(n);
                            for i in 1..=n {
                                if let Ok(iv) = list.raw_get::<Value>(i) {
                                    if let Some(r) = opt_inst(&iv) {
                                        v.push(r);
                                    }
                                }
                            }
                            dirty_roots.insert(rr, v);
                        }
                    }

                    // Parse active non-skipped links: { link, sheet, root, specs, spec_gen, at_query }.
                    struct LinkArg {
                        link: Ref,
                        sheet: Ref,
                        root: Ref,
                        specs_tbl: Table,
                        spec_gen: u64,
                        at_query: bool,
                    }
                    let n_links = active_links_tbl.raw_len();
                    let mut ran_args: Vec<LinkArg> = Vec::with_capacity(n_links);
                    let mut ran_set: FxHashSet<Ref> = FxHashSet::default();
                    for i in 1..=n_links {
                        let entry: Table = active_links_tbl.raw_get(i)?;
                        let Some(link) = opt_inst(&entry.raw_get::<Value>("link")?) else { continue };
                        if !ran_set.insert(link) {
                            continue;
                        }
                        let Some(sheet) = opt_inst(&entry.raw_get::<Value>("sheet")?) else { continue };
                        let Some(root) = opt_inst(&entry.raw_get::<Value>("root")?) else { continue };
                        let specs_tbl: Table = entry.raw_get("specs")?;
                        let spec_gen: u64 = entry.raw_get("spec_gen").unwrap_or(0);
                        let at_query: bool = entry.raw_get("at_query").unwrap_or(false);
                        ran_args.push(LinkArg {
                            link,
                            sheet,
                            root,
                            specs_tbl,
                            spec_gen,
                            at_query,
                        });
                    }

                    let changed_link_roots: Option<Vec<Ref>> = changed_link_roots_tbl.map(|tbl| {
                        tbl.pairs::<Value, Value>()
                            .flatten()
                            .filter_map(|(k, _)| opt_inst(&k))
                            .collect()
                    });
                    let at_query_parents: Vec<Ref> = at_query_parents_tbl
                        .map(|tbl| {
                            let n = tbl.raw_len();
                            let mut v = Vec::with_capacity(n);
                            for i in 1..=n {
                                if let Ok(iv) = tbl.raw_get::<Value>(i) {
                                    if let Some(r) = opt_inst(&iv) {
                                        v.push(r);
                                    }
                                }
                            }
                            v
                        })
                        .unwrap_or_default();

                    let mut cand: FxHashSet<Ref> = FxHashSet::default();
                    let mut pseudo_cand: FxHashSet<(Ref, Ustr)> = FxHashSet::default();
                    let mut need_hover = false;
                    let mut sets: Vec<(Ref, Ustr, Variant)> = Vec::new();
                    let mut dels: Vec<(Ref, Option<Ustr>)> = Vec::new();
                    let mut marks: Vec<rustudio_core::doc::Mark> = Vec::new();
                    let mut modifiers_out: Vec<(Ref, Vec<(Ref, Arc<Instance>)>)> = Vec::new();
                    let mut signals_out: Vec<(Ref, Option<Vec<String>>)> = Vec::new();
                    let mut warnings_out: Vec<(Ref, String)> = Vec::new();
                    let mut eng = eng.borrow_mut();

                    let doc_id = {
                        let w = world(lua)?;
                        let d = w.d();
                        if eng.doc_id != d.id {
                            eng.doc_id = d.id;
                            eng.links.clear();
                            eng.last_ran.clear();
                            eng.styled.clear();
                            eng.pseudos.clear();
                            eng.matched_ever.clear();
                            eng.reached.clear();
                        }
                        eng.active_fast = true;

                        // 1. Update each active link's matcher directly in Rust.
                        for arg in &ran_args {
                            let need_reset = dirty_all
                                || !eng.links.get(&arg.link).is_some_and(|st| {
                                    st.root == arg.root
                                        && st.sheet == arg.sheet
                                        && st.spec_gen == arg.spec_gen
                                });
                            if need_reset {
                                if let Some(old) = eng.links.remove(&arg.link) {
                                    cand.extend(old.matcher.matched_nodes());
                                    pseudo_cand.extend(old.matcher.matched_pseudos());
                                }
                                eng.links.insert(
                                    arg.link,
                                    NativeLinkState {
                                        root: arg.root,
                                        sheet: arg.sheet,
                                        spec_gen: arg.spec_gen,
                                        props_gen,
                                        matcher: LinkMatch::default(),
                                    },
                                );
                            }
                            let tops = dirty_roots.get(&arg.root).cloned().unwrap_or_default();
                            let link_st = eng.links.get_mut(&arg.link).unwrap();
                            let diff = link_st.matcher.update_native(
                                d,
                                arg.root,
                                || style_match::read_specs(&arg.specs_tbl),
                                tops,
                                &hovered,
                                pressed,
                                &active_queries,
                            )?;
                            if diff.need_hover {
                                need_hover = true;
                            }
                            cand.extend(diff.changed_nodes);
                            pseudo_cand.extend(diff.changed_pseudos);

                            if link_st.props_gen != props_gen {
                                let since = link_st.props_gen;
                                link_st.props_gen = props_gen;
                                let sheet_changed = eng.sheets.get(&arg.sheet).is_some_and(|sh| {
                                    sh.rules.iter().any(|sr| {
                                        eng.rules.get(&sr.rule_ref).is_some_and(|rd| rd.rev > since)
                                    })
                                });
                                if sheet_changed {
                                    if let Some(sh) = eng.sheets.get_mut(&arg.sheet) {
                                        sh.token_cache.clear();
                                    }
                                    let link_st = eng.links.get(&arg.link).unwrap();
                                    cand.extend(link_st.matcher.matched_nodes());
                                    pseudo_cand.extend(link_st.matcher.matched_pseudos());
                                    if arg.at_query {
                                        for &p in &at_query_parents {
                                            if is_descendant_or_eq(d, arg.root, p) {
                                                cand.insert(p);
                                            }
                                        }
                                    }
                                }
                            }
                        }

                        // 2. Drop links that stopped running.
                        let old_ran = std::mem::take(&mut eng.last_ran);
                        let new_ran: Vec<(Ref, Ref)> =
                            ran_args.iter().map(|a| (a.link, a.root)).collect();
                        let ran_list_changed = old_ran != new_ran;
                        for &(old_link, _) in &old_ran {
                            if !ran_set.contains(&old_link) {
                                if let Some(old) = eng.links.remove(&old_link) {
                                    cand.extend(old.matcher.matched_nodes());
                                    pseudo_cand.extend(old.matcher.matched_pseudos());
                                }
                            }
                        }

                        if links_moved || ran_list_changed {
                            if let Some(ch_roots) = &changed_link_roots {
                                if !ch_roots.is_empty() {
                                    let touches = |r: Ref| {
                                        ch_roots.iter().any(|&cr| is_descendant_or_eq(d, cr, r))
                                    };
                                    let overlaps = |lr: Ref| {
                                        ch_roots.iter().any(|&cr| {
                                            is_descendant_or_eq(d, cr, lr)
                                                || is_descendant_or_eq(d, lr, cr)
                                        })
                                    };
                                    for &(link_ref, lroot) in &new_ran {
                                        if overlaps(lroot) {
                                            if let Some(st) = eng.links.get(&link_ref) {
                                                for r in st.matcher.matched_nodes() {
                                                    if touches(r) {
                                                        cand.insert(r);
                                                    }
                                                }
                                                for (h, k) in st.matcher.matched_pseudos() {
                                                    if touches(h) {
                                                        pseudo_cand.insert((h, k));
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    for &r in eng.styled.keys() {
                                        if touches(r) {
                                            cand.insert(r);
                                        }
                                    }
                                    for (&h, list) in &eng.pseudos {
                                        if touches(h) {
                                            for (k, _) in list {
                                                pseudo_cand.insert((h, *k));
                                            }
                                        }
                                    }
                                }
                            } else {
                                for &(link_ref, _) in &new_ran {
                                    if let Some(st) = eng.links.get(&link_ref) {
                                        cand.extend(st.matcher.matched_nodes());
                                        pseudo_cand.extend(st.matcher.matched_pseudos());
                                    }
                                }
                                cand.extend(eng.styled.keys().copied());
                                for (&h, list) in &eng.pseudos {
                                    for (k, _) in list {
                                        pseudo_cand.insert((h, *k));
                                    }
                                }
                            }
                        }
                        eng.last_ran = new_ran;

                        if let Some(pd) = pending_dirty_tbl {
                            for pair in pd.pairs::<Value, Value>().flatten() {
                                if let Some(r) = opt_inst(&pair.0) {
                                    cand.insert(r);
                                }
                            }
                        }
                        if pending_all {
                            cand.extend(eng.styled.keys().copied());
                            for (&h, list) in &eng.pseudos {
                                for (k, _) in list {
                                    pseudo_cand.insert((h, *k));
                                }
                            }
                        }

                        // Reusable scratch buffers to keep allocations near zero.
                        // Post-order sorting is deferred exclusively to `warnings_out`
                        // and `signals_out` (both usually empty!), preserving exact
                        // Studio warning/signal order with zero sort cost in the common case.
                        let mut new_props: Vec<(Ustr, Variant)> = Vec::with_capacity(8);
                        let mut dirty_mod_hosts: FxHashSet<Ref> = FxHashSet::default();
                        let mut sp_pseudo_hosts: FxHashSet<Ref> = FxHashSet::default();

                        // 4. Evaluate and diff normal instances.
                        let StyleEngine {
                            rules,
                            sheets,
                            links,
                            last_ran,
                            styled,
                            pseudos,
                            matched_ever,
                            reached,
                            ..
                        } = &mut *eng;

                        let single_link = if last_ran.len() == 1 { Some(last_ran[0]) } else { None };

                        for &r in &cand {
                            let Some(inst) = d.dom.get_by_ref(r) else {
                                // Destroyed or removed from DOM: fast drop!
                                if styled.remove(&r).is_some() {
                                    dels.push((r, None));
                                    marks.push(rustudio_core::doc::Mark::Tree(r));
                                }
                                if pseudos.remove(&r).is_some() {
                                    dirty_mod_hosts.insert(r);
                                }
                                matched_ever.remove(&r);
                                reached.remove(&r);
                                continue;
                            };
                            let cls_u = inst.class;
                            let cls = cls_u.as_str();
                            // Nearest active link above `r` (`last_ran` is shallow -> deep).
                            let nearest = if let Some((lref, lroot)) = single_link {
                                is_descendant_or_eq(d, lroot, r).then_some(lref)
                            } else {
                                last_ran
                                    .iter()
                                    .rev()
                                    .find(|&&(_, root)| is_descendant_or_eq(d, root, r))
                                    .map(|&(link_ref, _)| link_ref)
                            };
                            let inside = nearest.is_some();
                            new_props.clear();
                            if let Some(link_ref) = nearest {
                                if let Some(link_st) = links.get(&link_ref) {
                                    if let Some(rule_seqs) = link_st.matcher.node_emitted_rules(r) {
                                        matched_ever.insert(r);
                                        if let Some(sheet) = sheets.get_mut(&link_st.sheet) {
                                            eval_rules_native(
                                                d,
                                                sheet,
                                                rules,
                                                r,
                                                cls_u,
                                                &rule_seqs,
                                                &mut new_props,
                                                &mut warnings_out,
                                            );
                                        }
                                    }
                                }
                            }

                            let listens = w.listening.contains(&r);
                            let mut changed_props: Option<Vec<String>> = None;
                            let prev_entry = styled.get_mut(&r);
                            if !new_props.is_empty() {
                                let vals = match prev_entry {
                                    Some(v) => v,
                                    None => styled.entry(r).or_insert_with(|| Vec::with_capacity(new_props.len())),
                                };
                                for (k, new_v) in &new_props {
                                    let old_v = prop_vec_get(vals, *k);
                                    let same = old_v.is_some_and(|ov| variant_eq_style(ov, new_v));
                                    if !same {
                                        let prev_eff = if listens {
                                            old_v
                                                .cloned()
                                                .or_else(|| inst.properties.get(k).cloned())
                                                .or_else(|| doc::class_default(cls, k.as_str()))
                                        } else {
                                            None
                                        };
                                        prop_vec_set(vals, *k, new_v.clone());
                                        sets.push((r, *k, new_v.clone()));
                                        marks.push(rustudio_core::doc::Mark::Prop(r, *k));
                                        if listens {
                                            let vis_same = prev_eff
                                                .as_ref()
                                                .is_some_and(|pv| variant_eq_style(pv, new_v));
                                            if !vis_same {
                                                changed_props
                                                    .get_or_insert_with(Vec::new)
                                                    .push(k.as_str().to_string());
                                            }
                                        }
                                    }
                                }
                                let mut i = 0;
                                while i < vals.len() {
                                    let k = vals[i].0;
                                    if prop_vec_get(&new_props, k).is_none() {
                                        let (_, prev_v) = vals.swap_remove(i);
                                        dels.push((r, Some(k)));
                                        marks.push(rustudio_core::doc::Mark::Prop(r, k));
                                        if listens {
                                            let own_v = inst
                                                .properties
                                                .get(&k)
                                                .cloned()
                                                .or_else(|| doc::class_default(cls, k.as_str()));
                                            let same = own_v
                                                .as_ref()
                                                .is_some_and(|b| variant_eq_style(&prev_v, b));
                                            if !same {
                                                changed_props
                                                    .get_or_insert_with(Vec::new)
                                                    .push(k.as_str().to_string());
                                            }
                                        }
                                    } else {
                                        i += 1;
                                    }
                                }
                            } else if let Some(vals) = prev_entry {
                                for (k, prev_v) in vals.drain(..) {
                                    dels.push((r, Some(k)));
                                    marks.push(rustudio_core::doc::Mark::Prop(r, k));
                                    if listens {
                                        let own_v = inst
                                            .properties
                                            .get(&k)
                                            .cloned()
                                            .or_else(|| doc::class_default(cls, k.as_str()));
                                        let same = own_v
                                            .as_ref()
                                            .is_some_and(|b| variant_eq_style(&prev_v, b));
                                        if !same {
                                            changed_props
                                                .get_or_insert_with(Vec::new)
                                                .push(k.as_str().to_string());
                                        }
                                    }
                                }
                                styled.remove(&r);
                            }

                            let prev_reached = reached.insert(r, inside);
                            if listens {
                                let reach_flipped = prev_reached.is_some_and(|p| p != inside);
                                if reach_flipped {
                                    let watched = crate::runtime::watched_style_props(lua, r)?;
                                    changed_props = (!watched.is_empty()).then_some(watched);
                                }
                                signals_out.push((r, changed_props));
                            }
                        }

                        // 5. Evaluate and diff detached pseudo-instances (`::UICorner`, `::UIStroke#Name`, etc.).
                        for (host, key) in pseudo_cand {
                            let Some(_) = d.dom.get_by_ref(host) else {
                                if pseudos.remove(&host).is_some() {
                                    dirty_mod_hosts.insert(host);
                                }
                                continue;
                            };
                            let nearest = if let Some((lref, lroot)) = single_link {
                                is_descendant_or_eq(d, lroot, host).then_some(lref)
                            } else {
                                last_ran
                                    .iter()
                                    .rev()
                                    .find(|&&(_, root)| is_descendant_or_eq(d, root, host))
                                    .map(|&(link_ref, _)| link_ref)
                            };
                            let matched_seqs: Option<(Ref, Vec<u32>)> = nearest.and_then(|link_ref| {
                                let link_st = links.get(&link_ref)?;
                                let base_seqs = link_st.matcher.pseudo_rules(host, key)?;
                                let mut out = base_seqs.to_vec();
                                // Expand nested rules inside pseudo rules (REE style_pseudo_edges).
                                if let Some(sh) = sheets.get(&link_st.sheet) {
                                    let mut idx = 0usize;
                                    while idx < out.len() {
                                        let seq = out[idx];
                                        if let Some(sr) = sh.rules.get(seq as usize) {
                                            for &kseq in &sr.kids {
                                                if !out.contains(&kseq) {
                                                    if let Some(ksr) = sh.rules.get(kseq as usize) {
                                                        let err = selector_error_for_rule(d, ksr.rule_ref);
                                                        if err.is_empty() || err.contains(" name") {
                                                            out.push(kseq);
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                        idx += 1;
                                    }
                                }
                                Some((link_st.sheet, out))
                            });

                            let (pcls, pname, is_named) = parse_pseudo_key(key);
                            if let Some((sheet_ref, rule_seqs)) = matched_seqs {
                                matched_ever.insert(host);
                                if pcls.as_str() == "UITableLayout" {
                                    continue;
                                }
                                new_props.clear();
                                if let Some(sheet) = sheets.get_mut(&sheet_ref) {
                                    eval_rules_native(
                                        d,
                                        sheet,
                                        rules,
                                        host,
                                        pcls,
                                        &rule_seqs,
                                        &mut new_props,
                                        &mut warnings_out,
                                    );
                                }
                                let list = pseudos.entry(host).or_default();
                                let mut changed = false;
                                if let Some((_, existing)) = list.iter_mut().find(|(k, _)| *k == key) {
                                    if existing.values.len() != new_props.len()
                                        || new_props.iter().any(|(k, v)| {
                                            !prop_vec_get(&existing.values, *k)
                                                .is_some_and(|ov| variant_eq_style(ov, v))
                                        })
                                    {
                                        existing.values.clear();
                                        existing.values.extend(new_props.iter().cloned());
                                        changed = true;
                                    }
                                } else {
                                    list.push((
                                        key,
                                        NativePseudo {
                                            comp_ref: Ref::new(),
                                            class: pcls,
                                            name: pname,
                                            is_named,
                                            values: new_props.clone(),
                                        },
                                    ));
                                    changed = true;
                                }
                                if changed {
                                    if !is_named {
                                        dirty_mod_hosts.insert(host);
                                    }
                                    if w.listening.contains(&host) && !cand.contains(&host) {
                                        sp_pseudo_hosts.insert(host);
                                    }
                                }
                            } else if let Some(list) = pseudos.get_mut(&host) {
                                if let Some(pos) = list.iter().position(|(k, _)| *k == key) {
                                    let (_, removed) = list.swap_remove(pos);
                                    if list.is_empty() {
                                        pseudos.remove(&host);
                                    }
                                    if !removed.is_named {
                                        dirty_mod_hosts.insert(host);
                                    }
                                    if w.listening.contains(&host) && !cand.contains(&host) {
                                        sp_pseudo_hosts.insert(host);
                                    }
                                }
                            }
                        }

                        let mut pseudo_templates: Vec<(Ustr, Option<Ustr>, Vec<(Ustr, Variant)>, Arc<Instance>)> =
                            Vec::new();
                        for host in dirty_mod_hosts {
                            let comps = match pseudos.get(&host) {
                                Some(list) => list
                                    .iter()
                                    .filter(|(_, p)| !p.is_named)
                                    .map(|(_, p)| {
                                        (p.comp_ref, build_detached_instance_cached(p, &mut pseudo_templates))
                                    })
                                    .collect(),
                                None => Vec::new(),
                            };
                            modifiers_out.push((host, comps));
                            marks.push(rustudio_core::doc::Mark::Tree(host));
                        }
                        for host in sp_pseudo_hosts {
                            signals_out.push((host, None));
                        }
                        if signals_out.len() > 1 {
                            style_match::post_order_sort_doc(d, &mut signals_out);
                        }
                        if warnings_out.len() > 1 {
                            style_match::post_order_sort_doc(d, &mut warnings_out);
                        }
                        d.id
                    };

                    if !sets.is_empty() || !dels.is_empty() || !modifiers_out.is_empty() {
                        crate::gui::update_styled_props(doc_id, &sets, &dels, modifiers_out);
                        if let Ok(mut w) = world(lua) {
                            crate::runtime::ext::note_styled_marks(&mut w, &marks);
                        }
                    }

                    // Return ONLY listened signals & warnings to Luau (usually empty!).
                    let sig_tbl = if signals_out.is_empty() {
                        Value::Nil
                    } else {
                        let t = lua.create_table_with_capacity(signals_out.len(), 0)?;
                        for (i, (r, props)) in signals_out.into_iter().enumerate() {
                            let row = lua.create_table_with_capacity(2, 0)?;
                            row.raw_set(1, inst_value(lua, r)?)?;
                            if let Some(ps) = props {
                                row.raw_set(2, lua.create_sequence_from(ps)?)?;
                            }
                            t.raw_set(i + 1, row)?;
                        }
                        Value::Table(t)
                    };
                    let warn_tbl = if warnings_out.is_empty() {
                        Value::Nil
                    } else {
                        let msgs: Vec<String> = warnings_out.into_iter().map(|(_, m)| m).collect();
                        Value::Table(lua.create_sequence_from(msgs)?)
                    };
                    Ok((need_hover, sig_tbl, warn_tbl))
                },
            )?,
        )?;
    }

    // `GetStyled` / `inst_has_active_styles` queries directly against `StyleEngine`.
    {
        let eng = engine.clone();
        g.set(
            "style_engine_has_active",
            lua.create_function(move |_, inst_v: Value| {
                let Some(r) = opt_inst(&inst_v) else { return Ok(false) };
                let eng = eng.borrow();
                Ok(eng.active_fast
                    && (eng.styled.contains_key(&r)
                        || eng.pseudos.contains_key(&r)
                        || eng.matched_ever.contains(&r)))
            })?,
        )?;
    }
    {
        let eng = engine.clone();
        g.set(
            "style_engine_get_styled",
            lua.create_function(move |lua, (inst_v, canon): (Value, String)| {
                let Some(r) = opt_inst(&inst_v) else { return Ok(Value::Nil) };
                let var = {
                    let eng = eng.borrow();
                    if !eng.active_fast {
                        return Ok(Value::Nil);
                    }
                    eng.styled.get(&r).and_then(|v| prop_vec_get(v, ustr(&canon)).cloned())
                };
                match var {
                    Some(v) => {
                        let cls = world(lua)?.d().class_of(r).map(|c| c.to_string()).unwrap_or_default();
                        let en_owned = prop_desc(&cls, &canon).and_then(|(_, dt, _)| match dt {
                            rbx_reflection::DataType::Enum(e) => Some(e.to_owned()),
                            _ => None,
                        });
                        variant_to_lua(lua, &v, en_owned.as_deref())
                    }
                    None => Ok(Value::Nil),
                }
            })?,
        )?;
    }
    {
        let eng = engine.clone();
        g.set(
            "style_engine_get_pseudo",
            lua.create_function(move |lua, (host_v, key, prop): (Value, String, String)| {
                let Some(host) = opt_inst(&host_v) else {
                    return Ok((false, Value::Nil));
                };
                let found = {
                    let eng = eng.borrow();
                    if !eng.active_fast {
                        return Ok((false, Value::Nil));
                    }
                    let uk = ustr(&key);
                    eng.pseudos
                        .get(&host)
                        .and_then(|list| list.iter().find(|(k, _)| *k == uk))
                        .map(|(_, p)| {
                            let canon = style_prop_target_for(p.class.as_str(), &prop).unwrap_or(prop.as_str());
                            let val = prop_vec_get(&p.values, ustr(canon))
                                .cloned()
                                .or_else(|| doc::class_default(p.class.as_str(), canon));
                            (p.class.as_str().to_string(), canon.to_string(), val)
                        })
                };
                let Some((cls, canon, var_opt)) = found else {
                    return Ok((false, Value::Nil));
                };
                let out_v = match var_opt {
                    Some(v) => {
                        let en_owned = prop_desc(&cls, &canon).and_then(|(_, dt, _)| match dt {
                            rbx_reflection::DataType::Enum(e) => Some(e.to_owned()),
                            _ => None,
                        });
                        variant_to_lua(lua, &v, en_owned.as_deref())?
                    }
                    None => Value::Nil,
                };
                Ok((true, out_v))
            })?,
        )?;
    }
    {
        let eng = engine.clone();
        g.set(
            "style_engine_prune",
            lua.create_function(move |lua, ()| {
                let w = world(lua)?;
                let d = w.d();
                let mut eng = eng.borrow_mut();
                eng.rules.retain(|r, _| d.exists(*r));
                eng.sheets.retain(|r, _| d.exists(*r));
                eng.styled.retain(|r, _| d.exists(*r));
                eng.pseudos.retain(|r, _| d.exists(*r));
                eng.matched_ever.retain(|r| d.exists(*r));
                eng.reached.retain(|r, _| d.exists(*r));
                Ok(())
            })?,
        )?;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbx_dom_weak::types::Attributes;

    fn attrs_with(k: &str, v: Variant) -> Variant {
        let mut a = Attributes::new();
        a.insert(k.to_string(), v);
        Variant::Attributes(a)
    }

    #[test]
    fn resolve_token_native_respects_reverse_derive_priority_and_isolates_siblings() {
        let mut d = Document::new_place();
        let rs = d.find_child(d.dom.root_ref(), "ReplicatedStorage").unwrap();

        let root_sh = d.dom.insert(
            rs,
            InstanceBuilder::new("StyleSheet")
                .with_name("Root")
                .with_property("Attributes", attrs_with("RootOnly", Variant::Float32(99.0))),
        );
        let root_rule = d.dom.insert(root_sh, InstanceBuilder::new("StyleRule").with_name("RootRule"));

        let sib_a = d.dom.insert(
            rs,
            InstanceBuilder::new("StyleSheet")
                .with_name("SibA")
                .with_property("Attributes", attrs_with("Shared", Variant::Float32(10.0))),
        );
        let sib_a_rule = d.dom.insert(sib_a, InstanceBuilder::new("StyleRule").with_name("SibARule"));

        let sib_b = d.dom.insert(
            rs,
            InstanceBuilder::new("StyleSheet")
                .with_name("SibB")
                .with_property("Attributes", {
                    let mut a = Attributes::new();
                    a.insert("Shared".into(), Variant::Float32(20.0));
                    a.insert("SibBOnly".into(), Variant::Float32(77.0));
                    Variant::Attributes(a)
                }),
        );

        let mut derive_map: FxHashMap<Ref, Vec<Ref>> = FxHashMap::default();
        // Root derives SibA (lower priority) then SibB (higher priority).
        derive_map.insert(root_sh, vec![sib_a, sib_b]);
        derive_map.insert(sib_a, vec![]);
        derive_map.insert(sib_b, vec![]);
        let mut sheet = NativeSheet {
            rules: Vec::new(),
            derive_map,
            token_cache: FxHashMap::default(),
        };

        // 1. Reverse StyleDerive priority: SibB (later/higher priority) overrides SibA!
        match resolve_token_native(&d, &mut sheet, root_rule, "$Shared") {
            Some(StyleRawVal::Num(n)) => assert_eq!(n, 20.0, "later StyleDerive must win"),
            other => panic!("expected Num(20.0), got {other:?}"),
        }

        // 2. Sibling isolation: SibA's rule must NOT see SibB's `$SibBOnly` nor Root's `$RootOnly`.
        match resolve_token_native(&d, &mut sheet, sib_a_rule, "$SibBOnly") {
            Some(StyleRawVal::Str(s)) => assert_eq!(s, "$SibBOnly", "sibling sheet token leaked into SibA"),
            other => panic!("expected unresolved Str(\"$SibBOnly\"), got {other:?}"),
        }
        match resolve_token_native(&d, &mut sheet, sib_a_rule, "$RootOnly") {
            Some(StyleRawVal::Str(s)) => assert_eq!(s, "$RootOnly", "deriving sheet token leaked into SibA"),
            other => panic!("expected unresolved Str(\"$RootOnly\"), got {other:?}"),
        }
        // SibA's rule still sees its own `$Shared = 10.0`.
        match resolve_token_native(&d, &mut sheet, sib_a_rule, "$Shared") {
            Some(StyleRawVal::Num(n)) => assert_eq!(n, 10.0),
            other => panic!("expected Num(10.0), got {other:?}"),
        }
    }
}
