//! Classic Animator graph overrides. A snapshot is shared between frames,
//! cloned on a write, and encoded only when a slot changes. Keeping the
//! latest values lets a new observer start from the current graph state.
use mlua::Value;
use rustudio_core::mech::{
    ATTRIBUTE_NAME_MAX, GRAPH_PARAM_ASSERT, GRAPH_PARAM_LIMIT, GRAPH_PARAM_MAX, GRAPH_PARAM_SEND_HZ,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) enum Parameter {
    Number(f64),
    Bool(bool),
}

impl Parameter {
    pub(crate) fn read(value: &Value) -> Option<Self> {
        match value {
            Value::Boolean(b) => Some(Self::Bool(*b)),
            Value::Integer(n) => Some(Self::Number(*n as f64)),
            Value::Number(n) if (*n as f32).is_finite() => Some(Self::Number(*n)),
            _ => None,
        }
    }

    pub(crate) fn with_default(self, default: &Value) -> Option<Value> {
        match (self, default) {
            (Self::Bool(b), Value::Boolean(_)) => Some(Value::Boolean(b)),
            (Self::Number(n), Value::Number(_) | Value::Integer(_)) => Some(Value::Number(n)),
            _ => None,
        }
    }
}

type Entries = Vec<(String, Parameter)>;

#[derive(Default, Clone, Debug, Serialize, Deserialize)]
#[serde(transparent)]
pub struct GraphParams(Option<Arc<Overrides>>);

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
struct Overrides(Entries);

impl<'de> Deserialize<'de> for Overrides {
    fn deserialize<D: serde::Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        use serde::de::{Error, SeqAccess, Visitor};

        struct ReadOverrides;
        impl<'de> Visitor<'de> for ReadOverrides {
            type Value = Overrides;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a bounded, sorted graph parameter snapshot")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut entries = Entries::new();
                while let Some((key, value)) = seq.next_element::<(String, Parameter)>()? {
                    if entries.len() == GRAPH_PARAM_LIMIT
                        || key.is_empty()
                        || key.len() > ATTRIBUTE_NAME_MAX
                        || entries.last().is_some_and(|(prev, _)| prev >= &key)
                        || matches!(value, Parameter::Number(n) if !(n as f32).is_finite())
                    {
                        return Err(A::Error::custom("invalid animation graph parameters"));
                    }
                    entries.push((key, value));
                }
                if entries.is_empty() {
                    return Err(A::Error::custom("empty animation graph snapshot"));
                }
                Ok(Overrides(entries))
            }
        }
        de.deserialize_seq(ReadOverrides)
    }
}

impl PartialEq for GraphParams {
    fn eq(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (None, None) => true,
            (Some(a), Some(b)) => Arc::ptr_eq(a, b) || a == b,
            _ => false,
        }
    }
}

impl GraphParams {
    pub fn is_empty(&self) -> bool {
        self.0.is_none()
    }

    pub(crate) fn entries(&self) -> &[(String, Parameter)] {
        self.0.as_deref().map_or(&[], |p| p.0.as_slice())
    }

    pub(crate) fn get(&self, name: &str) -> Option<Parameter> {
        let entries = self.entries();
        let idx = entries
            .binary_search_by(|(key, _)| key.as_str().cmp(name))
            .ok()?;
        Some(entries[idx].1)
    }

    pub(crate) fn set(&mut self, name: &str, value: Parameter) {
        if name.is_empty() || name.len() > ATTRIBUTE_NAME_MAX {
            return;
        }
        let entries = self.entries();
        let pos = entries.binary_search_by(|(k, _)| k.as_str().cmp(name));
        match pos {
            Ok(i) if entries[i].1 == value => return,
            Err(_) if entries.len() >= GRAPH_PARAM_LIMIT => return,
            _ => {}
        }
        let entries = &mut Arc::make_mut(self.0.get_or_insert_with(Default::default)).0;
        match pos {
            Ok(i) => entries[i].1 = value,
            Err(i) => entries.insert(i, (name.to_owned(), value)),
        }
    }
}

#[derive(Default)]
pub(crate) struct GraphUpdates {
    current: GraphParams,
    published: GraphParams,
    dirty: bool,
    next: f64,
}

impl GraphUpdates {
    pub fn record(&mut self, name: &str, value: Parameter) {
        self.current.set(name, value);
        self.dirty = self.current != self.published;
    }

    pub fn snapshot(&mut self, now: f64) -> GraphParams {
        // Studio uses the graph clock for dirty updates. Play uses
        // simulation time and allows the first snapshot on the Play edge.
        if self.dirty && now >= self.next {
            self.published = self.current.clone();
            self.dirty = false;
            self.next = now + 1.0 / GRAPH_PARAM_SEND_HZ;
        }
        self.published.clone()
    }
}

/// The receiver charges one changed dictionary per Animator event. The
/// accumulator decays between updates, with no timer work on idle frames.
#[derive(Default)]
pub(super) struct GraphRate {
    last: f64,
    debt: f64,
}

impl GraphRate {
    pub(super) fn allow(&mut self, now: f64) -> bool {
        let elapsed = (now - self.last).max(0.0);
        self.last = now;
        self.debt = ((self.debt - elapsed * GRAPH_PARAM_MAX).max(0.0) + 1.0).min(GRAPH_PARAM_MAX);
        self.debt <= GRAPH_PARAM_ASSERT
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dirty_values_coalesce_and_stop_sending_when_unchanged() {
        let mut updates = GraphUpdates::default();
        updates.record("Rate", Parameter::Number(2.0));
        let initial = updates.snapshot(0.0);
        updates.record("Rate", Parameter::Number(3.0));
        updates.record("Rate", Parameter::Number(4.0));
        updates.record("Reverse", Parameter::Bool(true));
        assert_eq!(updates.snapshot(0.05), initial);
        let latest = updates.snapshot(1.0 / GRAPH_PARAM_SEND_HZ);
        assert_eq!(initial.get("Rate"), Some(Parameter::Number(2.0)));
        assert_eq!(latest.get("Rate"), Some(Parameter::Number(4.0)));
        assert_eq!(latest.get("Reverse"), Some(Parameter::Bool(true)));
        assert!(!updates.dirty);
        updates.record("Rate", Parameter::Number(4.0));
        assert!(!updates.dirty);
        assert_eq!(updates.snapshot(2.0), latest);
    }

    #[test]
    fn incoming_graph_rate_recovers_and_newer_values_cannot_grow_the_packet() {
        let mut limiter = GraphRate::default();
        for n in 1..=400 {
            assert_eq!(limiter.allow(0.0), n <= 300);
        }
        assert!(!limiter.allow(0.1));
        assert!(limiter.allow(0.2));
        let mut params = GraphParams::default();
        for n in 0..=GRAPH_PARAM_LIMIT {
            params.set(&format!("A{n:02}"), Parameter::Bool(true));
        }
        assert_eq!(params.entries().len(), GRAPH_PARAM_LIMIT);
        params.set("A00", Parameter::Bool(false));
        assert_eq!(params.get("A00"), Some(Parameter::Bool(false)));
        let bytes = serde_json::to_vec(&params).unwrap();
        assert_eq!(
            serde_json::from_slice::<GraphParams>(&bytes).unwrap(),
            params
        );
        let mut oversized = params.entries().to_vec();
        oversized.push(("Z".to_string(), Parameter::Number(4.0)));
        assert!(
            serde_json::from_slice::<GraphParams>(&serde_json::to_vec(&oversized).unwrap())
                .is_err()
        );
        for bad in [
            r#"[["Rate",{"Number":1e250}]]"#,
            r#"[["Rate",{"Bool":true}],["Rate",{"Bool":false}]]"#,
            r#"[["",{"Bool":false}]]"#,
            r#"[["Rate",{"String":"wrong"}]]"#,
        ] {
            assert!(serde_json::from_str::<GraphParams>(bad).is_err(), "{bad}");
        }
    }
}
