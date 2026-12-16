//! ClipNode playback through SpeedNodes, binary compositors, expressions, and
//! state machines. The graph is a zero-length AnimationClip with its own
//! priority. Its input uses the normal sequence cache and pose sampler, with a
//! separate clock per input per track.

#[path = "anim_expr.rs"]
mod anim_expr;

use std::ops::Range;

use anim_expr::{CompiledExpr, ExprType, ExprVal, ParamTable};
use super::{LEnumItem, Lua, Mat3, Quat, Rc, Seq, Table, Value, Xform, me_ref, tracks};
use crate::anim_replicate::{GraphUpdates, Parameter};

const MAX_DEPTH: usize = 16;

enum NumericBinding {
    Const,
    Param(usize),
    Expr(CompiledExpr),
}

impl NumericBinding {
    fn eval(&self, params: &ParamTable) -> Option<f64> {
        match self {
            Self::Const => None,
            Self::Param(slot) => match params.get(*slot)? {
                ExprVal::Number(n) if n.is_finite() => Some(n),
                _ => None,
            },
            Self::Expr(expr) => expr.eval_number(params),
        }
    }
}

enum BoolBinding {
    Const,
    Param(usize),
    Expr(CompiledExpr),
}

impl BoolBinding {
    fn eval(&self, params: &ParamTable) -> Option<bool> {
        match self {
            Self::Const => None,
            Self::Param(slot) => match params.get(*slot)? {
                ExprVal::Bool(b) => Some(b),
                _ => None,
            },
            Self::Expr(expr) => expr.eval_bool(params),
        }
    }
}

fn parse_numeric(
    table: &Table,
    key: &str,
    default: f64,
    params: &ParamTable,
) -> (f64, NumericBinding) {
    let authored = table
        .raw_get::<Value>(key)
        .ok()
        .and_then(|v| number(&v))
        .unwrap_or(default);
    let authored_binding = table
        .raw_get::<String>(format!("{key}Binding"))
        .ok()
        .and_then(|name| {
            let (slot, ty) = params.slot(&name)?;
            (ty == ExprType::Number).then_some(NumericBinding::Param(slot))
        })
        .unwrap_or(NumericBinding::Const);
    if let Ok(expr_text) = table.raw_get::<String>(format!("{key}Expr")) {
        if let Some(compiled) = CompiledExpr::parse(&expr_text, params, ExprType::Number) {
            let val = compiled.eval_number(params).unwrap_or(authored);
            return (val, NumericBinding::Expr(compiled));
        }
    }
    (authored, authored_binding)
}

fn parse_bool(
    table: &Table,
    key: &str,
    default: bool,
    params: &ParamTable,
) -> (bool, BoolBinding) {
    let authored = match table.raw_get::<Value>(key) {
        Ok(Value::Boolean(b)) => b,
        _ => default,
    };
    let authored_binding = table
        .raw_get::<String>(format!("{key}Binding"))
        .ok()
        .and_then(|name| {
            let (slot, ty) = params.slot(&name)?;
            (ty == ExprType::Bool).then_some(BoolBinding::Param(slot))
        })
        .unwrap_or(BoolBinding::Const);
    if let Ok(expr_text) = table.raw_get::<String>(format!("{key}Expr")) {
        if let Some(compiled) = CompiledExpr::parse(&expr_text, params, ExprType::Bool) {
            let val = compiled.eval_bool(params).unwrap_or(authored);
            return (val, BoolBinding::Expr(compiled));
        }
    }
    (authored, authored_binding)
}

fn enum_or_int(value: &Value, default: i32) -> i32 {
    match value {
        Value::UserData(u) => u.borrow::<LEnumItem>().map(|e| e.value as i32).unwrap_or(default),
        v => number(v).map(|n| n as i32).unwrap_or(default),
    }
}

struct SpeedNode {
    binding: NumericBinding,
    scale: f32,
}

pub(super) struct GraphPlayback {
    pub graph_id: String,
    pub updates: GraphUpdates,
    params: ParamTable,
    root: Input,
    clips: Vec<ClipNode>,
    pending: usize,
    samples: Vec<Sample>,
    has_state_machines: bool,
}

enum Input {
    Empty,
    Clip(usize),
    Mix(Box<Mix>),
    StateMachine(Box<StateMachine>),
}

struct Mix {
    first: Input,
    second: Input,
    second_first: bool,
    composition: Composition,
    binding: NumericBinding,
}

struct StateMachine {
    entry: usize,
    states: Vec<SmState>,
    transitions: Vec<SmTransition>,
    active: usize,
    transition: Option<ActiveTransition>,
}

struct SmState {
    #[allow(dead_code)]
    name: String,
    input: Input,
    clip_range: Range<usize>,
}

enum TransitionCondition {
    Const(bool),
    Param(usize),
    Expr(CompiledExpr),
}

impl TransitionCondition {
    fn eval(&self, params: &ParamTable) -> bool {
        match self {
            Self::Const(b) => *b,
            Self::Param(slot) => matches!(params.get(*slot), Some(ExprVal::Bool(true))),
            Self::Expr(expr) => expr.eval_bool(params).unwrap_or(false),
        }
    }
}

struct SmTransition {
    from: Option<usize>,
    to: usize,
    priority: i32,
    condition: Option<TransitionCondition>,
    duration: f32,
    duration_binding: NumericBinding,
    wait_finished: bool,
    interruptible: i32,
    can_transition_to_self: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct ActiveTransition {
    from: usize,
    elapsed: f32,
    duration: f32,
    interruptible: i32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct StateMachineClock {
    active: usize,
    transition: Option<ActiveTransition>,
}

type Sample = (Option<usize>, Option<Composition>);

#[derive(Clone, Debug)]
pub(super) struct GraphClock {
    clips: Box<[ClipClock]>,
    machines: Box<[StateMachineClock]>,
}

#[derive(Clone, Copy, Debug, Default)]
struct ClipClock {
    elapsed: f32,
    duration: f32,
    previous: f32,
    time: f32,
    reversed: bool,
    returning: bool,
    finished: bool,
}

struct ClipNode {
    pending: Option<String>,
    source: Option<Rc<Seq>>,
    clock: ClipClock,
    speed: f64,
    speed_binding: NumericBinding,
    speeds: Vec<SpeedNode>,
    reverse: bool,
    reverse_binding: BoolBinding,
    has_markers: bool,
    forward_markers: bool,
    play_mode: i32,
    trim: bool,
    trim_binding: BoolBinding,
    trim_start: f64,
    trim_start_binding: NumericBinding,
    trim_end: f64,
    trim_end_binding: NumericBinding,
}

// Keep the clip alive through callbacks that can replace or restart its track.
type MarkerFrames = Vec<(Rc<Seq>, usize)>;

fn number(value: &Value) -> Option<f64> {
    match value {
        Value::Integer(i) => Some(*i as f64),
        Value::Number(n) if n.is_finite() => Some(*n),
        _ => None,
    }
}

impl GraphPlayback {
    pub fn new(seq: &Seq, graph_id: &str) -> Option<Box<Self>> {
        let graph_table = seq.graph.as_ref()?;
        let params = graph_table
            .raw_get::<Table>("defaults")
            .map(|t| ParamTable::from_defaults(&t))
            .unwrap_or_default();
        let mut clips = Vec::new();
        let mut has_state_machines = false;
        let root = Input::parse(
            graph_table,
            &params,
            &mut clips,
            &mut has_state_machines,
            MAX_DEPTH,
        )?;
        if clips.is_empty() {
            return None;
        }
        let mut node = Box::new(Self {
            graph_id: graph_id.to_owned(),
            updates: GraphUpdates::default(),
            params,
            root,
            pending: clips.len(),
            samples: Vec::with_capacity(clips.len()),
            clips,
            has_state_machines,
        });
        node.compile();
        Some(node)
    }

    // Only weights and state machine transitions can change the sample program
    // or marker routing.
    fn compile(&mut self) {
        self.samples.clear();
        self.root.emit(&mut self.samples);
        self.root
            .route_markers(&mut self.clips, &mut [1.0; MAX_DEPTH], 0);
    }

    pub fn primary(&self) -> Option<(&Rc<Seq>, f64, f64)> {
        let mut input = &self.root;
        loop {
            match input {
                Input::Mix(mix) => input = &mix.first,
                Input::StateMachine(sm) => input = &sm.states.get(sm.active)?.input,
                Input::Clip(i) => {
                    let clip = &self.clips[*i];
                    return Some((
                        clip.source.as_ref()?,
                        clip.clock.previous as f64,
                        clip.clock.time as f64,
                    ));
                }
                Input::Empty => return None,
            }
        }
    }

    pub fn pending_inputs(&self) -> Option<Vec<(usize, String)>> {
        (self.pending != 0).then(|| {
            self.clips
                .iter()
                .enumerate()
                .filter_map(|(index, clip)| Some((index, clip.pending.clone()?)))
                .collect()
        })
    }

    pub fn attach(&mut self, index: usize, id: &str, source: Option<Rc<Seq>>, time: f64) {
        let Some(input) = self.clips.get_mut(index) else { return };
        if input.pending.as_deref() == Some(id) {
            self.pending -= 1;
            input.pending = None;
            input.attach(source.filter(|s| s.graph.is_none()), time);
        }
    }

    pub fn seek(&mut self, time: f64) {
        if self.has_state_machines {
            self.root.seek(time, &self.params, &mut self.clips);
            self.compile();
        } else {
            for clip in &mut self.clips {
                clip.seek(time);
            }
        }
    }

    // Studio dispatches the same dt to both connected inputs.
    pub fn advance(&mut self, dt: f64, mut markers: Option<&mut MarkerFrames>) {
        if self.has_state_machines {
            let dirty = self
                .root
                .advance(dt, &self.params, &mut self.clips, true, &mut markers);
            if dirty {
                self.compile();
            }
        } else {
            for clip in &mut self.clips {
                let events = markers.as_deref_mut().filter(|_| clip.forward_markers);
                clip.advance(dt, events);
            }
        }
    }

    pub fn clock(&self) -> GraphClock {
        let mut machines = Vec::new();
        if self.has_state_machines {
            self.root.save_machines(&mut machines);
        }
        GraphClock {
            clips: self.clips.iter().map(|clip| clip.clock).collect(),
            machines: machines.into_boxed_slice(),
        }
    }

    pub fn rewind(&mut self, clock: &GraphClock) {
        for (clip, saved) in self.clips.iter_mut().zip(&clock.clips) {
            clip.clock = *saved;
        }
        if self.has_state_machines && !clock.machines.is_empty() {
            let mut cursor = 0;
            self.root.restore_machines(&clock.machines, &mut cursor);
            self.compile();
        }
    }

    pub fn samples(
        &self,
        empty: &Rc<Seq>,
        mut push: impl FnMut(&Rc<Seq>, f64, Option<Composition>),
    ) {
        for &(index, op) in &self.samples {
            let input = index.map(|i| &self.clips[i]);
            if let Some(ClipNode {
                source: Some(seq),
                clock,
                ..
            }) = input
            {
                push(seq, clock.time as f64, op);
            } else {
                // A missing clip or an operator has no channels of its
                // own. Reuse the enclosing graph's empty channel maps.
                push(empty, 0.0, op);
            }
        }
    }

    fn set_parameter(&mut self, name: &str, value: &Value) {
        if !self.params.set(name, value) {
            return;
        }
        if self
            .root
            .refresh_parameters(&self.params, &mut self.clips)
        {
            self.compile();
        }
    }
}

impl Input {
    // The Luau loader validates the connected tree before publishing
    // its immutable paths. Flatten its clocks in update order.
    fn parse(
        path: &Table,
        params: &ParamTable,
        clips: &mut Vec<ClipNode>,
        has_state_machines: &mut bool,
        remaining: usize,
    ) -> Option<Self> {
        if let Ok(kind) = path.raw_get::<String>("kind") {
            let remaining = remaining.checked_sub(1)?;
            if kind == "StateMachineNode" {
                *has_state_machines = true;
                return StateMachine::parse(path, params, clips, has_state_machines, remaining)
                    .map(|sm| Self::StateMachine(Box::new(sm)));
            }
            let kind = match kind.as_str() {
                "OverNode" => Operation::Over,
                "AddNode" => Operation::Add,
                "SubtractNode" => Operation::Subtract,
                _ => return None,
            };
            // Visit in connection order for marker dispatch. Pose
            // collection still reads the two operands by pin name.
            let second_first = path.raw_get::<bool>("secondFirst").unwrap_or(false);
            let (first, second) = if second_first {
                let second_tbl: Table = path.raw_get("second").ok()?;
                let first_tbl: Table = path.raw_get("first").ok()?;
                let second =
                    Self::parse(&second_tbl, params, clips, has_state_machines, remaining)?;
                let first =
                    Self::parse(&first_tbl, params, clips, has_state_machines, remaining)?;
                (first, second)
            } else {
                let first_tbl: Table = path.raw_get("first").ok()?;
                let second_tbl: Table = path.raw_get("second").ok()?;
                let first =
                    Self::parse(&first_tbl, params, clips, has_state_machines, remaining)?;
                let second =
                    Self::parse(&second_tbl, params, clips, has_state_machines, remaining)?;
                (first, second)
            };
            let nested = !matches!(first, Input::Clip(_) | Input::Empty)
                || !matches!(second, Input::Clip(_) | Input::Empty);
            let (weight_val, binding) = parse_numeric(path, "Weight", 1.0, params);
            let weight = finite_f32(weight_val).unwrap_or(1.0);
            return Some(Self::Mix(Box::new(Mix {
                first,
                second,
                second_first,
                composition: Composition { kind, weight, nested },
                binding,
            })));
        }
        let Some(clip) = ClipNode::new(path, params) else {
            return Some(Self::Empty);
        };
        let index = clips.len();
        clips.push(clip);
        Some(Self::Clip(index))
    }

    fn clip(&self) -> Option<usize> {
        match self {
            Self::Clip(index) => Some(*index),
            _ => None,
        }
    }

    // Compile prefix operations. A pair of leaves stores its operation
    // on the first leaf, keeping the common case at two scratch slots.
    fn emit(&self, out: &mut Vec<Sample>) {
        match self {
            Self::Empty | Self::Clip(_) => {
                out.push((self.clip(), None));
            }
            Self::Mix(mix) => {
                let op = mix.composition;
                if op.weight == 0.0 || matches!(mix.second, Self::Empty) {
                    mix.first.emit(out);
                } else if op.nested {
                    out.push((None, Some(op)));
                    mix.first.emit(out);
                    mix.second.emit(out);
                } else {
                    out.push((mix.first.clip(), Some(op)));
                    out.push((mix.second.clip(), None));
                }
            }
            Self::StateMachine(sm) => sm.emit(out),
        }
    }

    // Studio applies each parent's event transform from the child
    // up. Only the second input of Over scales the event.
    fn route_markers(
        &self,
        clips: &mut [ClipNode],
        weights: &mut [f32; MAX_DEPTH],
        count: usize,
    ) {
        match self {
            Self::Empty => {}
            Self::Clip(i) => {
                let mut weight = 1.0;
                for scale in weights[..count].iter().rev() {
                    weight *= scale;
                    if weight <= 0.0 {
                        break;
                    }
                }
                clips[*i].forward_markers = weight > 0.0;
            }
            Self::Mix(mix) => {
                mix.first.route_markers(clips, weights, count);
                let over = matches!(mix.composition.kind, Operation::Over);
                if over && count < MAX_DEPTH {
                    weights[count] = mix.composition.weight;
                }
                mix.second
                    .route_markers(clips, weights, count + usize::from(over && count < MAX_DEPTH));
            }
            Self::StateMachine(sm) => {
                for (idx, state) in sm.states.iter().enumerate() {
                    let is_active = idx == sm.active;
                    let is_from = sm.transition.is_some_and(|tr| tr.from == idx);
                    if is_active || is_from {
                        state.input.route_markers(clips, weights, count);
                    } else {
                        for c in state.clip_range.clone() {
                            clips[c].forward_markers = false;
                        }
                    }
                }
            }
        }
    }

    fn refresh_parameters(&mut self, params: &ParamTable, clips: &mut [ClipNode]) -> bool {
        match self {
            Self::Empty => false,
            Self::Clip(i) => {
                clips[*i].refresh_parameters(params);
                false
            }
            Self::Mix(mix) => {
                let mut changed = false;
                if let Some(w) = mix.binding.eval(params).and_then(finite_f32) {
                    changed = w != mix.composition.weight;
                    mix.composition.weight = w;
                }
                changed |= mix.first.refresh_parameters(params, clips);
                changed |= mix.second.refresh_parameters(params, clips);
                changed
            }
            Self::StateMachine(sm) => {
                for tr in &mut sm.transitions {
                    if let Some(d) = tr.duration_binding.eval(params).and_then(finite_f32) {
                        tr.duration = d.max(0.0);
                    }
                }
                let mut changed = false;
                for state in &mut sm.states {
                    changed |= state.input.refresh_parameters(params, clips);
                }
                changed
            }
        }
    }

    fn reset(&mut self, clips: &mut [ClipNode]) {
        match self {
            Self::Empty => {}
            Self::Clip(i) => clips[*i].seek(0.0),
            Self::Mix(mix) => {
                mix.first.reset(clips);
                mix.second.reset(clips);
            }
            Self::StateMachine(sm) => {
                sm.active = sm.entry;
                sm.transition = None;
                for state in &mut sm.states {
                    state.input.reset(clips);
                }
            }
        }
    }

    fn seek(&mut self, time: f64, params: &ParamTable, clips: &mut [ClipNode]) {
        match self {
            Self::Empty => {}
            Self::Clip(i) => clips[*i].seek(time),
            Self::Mix(mix) => {
                mix.first.seek(time, params, clips);
                mix.second.seek(time, params, clips);
            }
            Self::StateMachine(sm) => {
                sm.active = sm.entry;
                sm.transition = None;
                for state in &mut sm.states {
                    state.input.reset(clips);
                }
                if time != 0.0 {
                    let mut no_markers: Option<&mut MarkerFrames> = None;
                    sm.advance(time, params, clips, false, &mut no_markers);
                    for state in &sm.states {
                        for i in state.clip_range.clone() {
                            clips[i].clock.previous = clips[i].clock.time;
                        }
                    }
                }
            }
        }
    }

    fn advance(
        &mut self,
        dt: f64,
        params: &ParamTable,
        clips: &mut [ClipNode],
        forward_markers: bool,
        markers: &mut Option<&mut MarkerFrames>,
    ) -> bool {
        match self {
            Self::Empty => false,
            Self::Clip(i) => {
                let events = markers.as_deref_mut().filter(|_| forward_markers);
                clips[*i].advance(dt, events);
                false
            }
            Self::Mix(mix) => {
                let second_fwd = forward_markers
                    && (!matches!(mix.composition.kind, Operation::Over)
                        || mix.composition.weight > 0.0);
                if mix.second_first {
                    let a = mix.second.advance(dt, params, clips, second_fwd, markers);
                    let b = mix.first.advance(dt, params, clips, forward_markers, markers);
                    a || b
                } else {
                    let a = mix.first.advance(dt, params, clips, forward_markers, markers);
                    let b = mix.second.advance(dt, params, clips, second_fwd, markers);
                    a || b
                }
            }
            Self::StateMachine(sm) => sm.advance(dt, params, clips, forward_markers, markers),
        }
    }

    fn save_machines(&self, out: &mut Vec<StateMachineClock>) {
        match self {
            Self::Empty | Self::Clip(_) => {}
            Self::Mix(mix) => {
                mix.first.save_machines(out);
                mix.second.save_machines(out);
            }
            Self::StateMachine(sm) => {
                out.push(StateMachineClock {
                    active: sm.active,
                    transition: sm.transition,
                });
                for state in &sm.states {
                    state.input.save_machines(out);
                }
            }
        }
    }

    fn restore_machines(&mut self, saved: &[StateMachineClock], cursor: &mut usize) {
        match self {
            Self::Empty | Self::Clip(_) => {}
            Self::Mix(mix) => {
                mix.first.restore_machines(saved, cursor);
                mix.second.restore_machines(saved, cursor);
            }
            Self::StateMachine(sm) => {
                if let Some(st) = saved.get(*cursor) {
                    sm.active = st.active.min(sm.states.len().saturating_sub(1));
                    sm.transition = st.transition;
                }
                *cursor += 1;
                for state in &mut sm.states {
                    state.input.restore_machines(saved, cursor);
                }
            }
        }
    }
}

impl StateMachine {
    fn parse(
        path: &Table,
        params: &ParamTable,
        clips: &mut Vec<ClipNode>,
        has_state_machines: &mut bool,
        remaining: usize,
    ) -> Option<Self> {
        let states_tbl: Table = path.raw_get("states").ok()?;
        let mut states = Vec::new();
        for entry in states_tbl.sequence_values::<Table>() {
            let entry = entry.ok()?;
            let name = entry.raw_get::<String>("name").unwrap_or_default();
            let input_tbl: Table = entry.raw_get("input").ok()?;
            let start = clips.len();
            let input = Input::parse(&input_tbl, params, clips, has_state_machines, remaining)?;
            let end = clips.len();
            states.push(SmState {
                name,
                input,
                clip_range: start..end,
            });
        }
        if states.is_empty() {
            return None;
        }
        let entry = path
            .raw_get::<usize>("entry")
            .ok()
            .and_then(|idx| idx.checked_sub(1))
            .filter(|&idx| idx < states.len())
            .unwrap_or(0);

        let mut transitions = Vec::new();
        if let Ok(trans_tbl) = path.raw_get::<Table>("transitions") {
            for (order, tr_entry) in trans_tbl.sequence_values::<Table>().enumerate() {
                let tr = tr_entry.ok()?;
                let to = match tr.raw_get::<usize>("to").ok().and_then(|i| i.checked_sub(1)) {
                    Some(i) if i < states.len() => i,
                    _ => continue,
                };
                let from = match tr.raw_get::<Value>("from").ok() {
                    Some(Value::Nil) | None => None,
                    Some(v) => match number(&v).and_then(|n| (n as usize).checked_sub(1)) {
                        Some(i) if i < states.len() => Some(i),
                        _ => continue,
                    },
                };
                let priority = tr
                    .raw_get::<Value>("priority")
                    .ok()
                    .and_then(|v| number(&v))
                    .map(|n| n as i32)
                    .unwrap_or(0);
                let (dur_val, duration_binding) = parse_numeric(&tr, "Duration", 0.0, params);
                let duration = finite_f32(dur_val).unwrap_or(0.0).max(0.0);
                let wait_finished = tr
                    .raw_get::<Value>("TransitionWhen")
                    .ok()
                    .is_some_and(|v| enum_or_int(&v, 1) == 0);
                let interruptible = tr
                    .raw_get::<Value>("Interruptible")
                    .ok()
                    .map(|v| enum_or_int(&v, 0))
                    .unwrap_or(0);
                let can_transition_to_self =
                    matches!(tr.raw_get::<Value>("CanTransitionToSelf"), Ok(Value::Boolean(true)));

                let condition = parse_transition_condition(&tr, params);
                transitions.push((
                    order,
                    SmTransition {
                        from,
                        to,
                        priority,
                        condition,
                        duration,
                        duration_binding,
                        wait_finished,
                        interruptible,
                        can_transition_to_self,
                    },
                ));
            }
        }
        // Higher Priority first; ties broken by authored order.
        transitions.sort_by(|(ord_a, a), (ord_b, b)| {
            b.priority.cmp(&a.priority).then_with(|| ord_a.cmp(ord_b))
        });
        let transitions = transitions.into_iter().map(|(_, tr)| tr).collect();

        Some(Self {
            entry,
            states,
            transitions,
            active: entry,
            transition: None,
        })
    }

    fn state_finished(&self, state_idx: usize, clips: &[ClipNode]) -> bool {
        let Some(state) = self.states.get(state_idx) else { return false };
        if state.clip_range.is_empty() {
            return false;
        }
        state.clip_range.clone().all(|i| {
            let clip = &clips[i];
            clip.clock.finished
                || (clip.play_mode == 2
                    && clip.clock.duration > 0.0
                    && clip.clock.elapsed >= clip.clock.duration)
        })
    }

    fn find_transition(
        &self,
        params: &ParamTable,
        clips: &[ClipNode],
        only_finished: bool,
    ) -> Option<usize> {
        for (idx, tr) in self.transitions.iter().enumerate() {
            if only_finished && !tr.wait_finished {
                continue;
            }
            if tr.from.is_some_and(|f| f != self.active) {
                continue;
            }
            if tr.from.is_none() && tr.to == self.active && !tr.can_transition_to_self {
                continue;
            }
            if tr.wait_finished && !self.state_finished(self.active, clips) {
                continue;
            }
            let cond_ok = match &tr.condition {
                Some(cond) => cond.eval(params),
                None => tr.wait_finished,
            };
            if cond_ok {
                return Some(idx);
            }
        }
        None
    }

    fn trigger_transition(&mut self, tr_idx: usize, clips: &mut [ClipNode]) {
        let prev = self.active;
        let tr = &self.transitions[tr_idx];
        let to = tr.to;
        let dur = tr.duration.max(0.0);
        let interruptible = tr.interruptible;
        self.states[to].input.reset(clips);
        if to == prev || dur <= 0.0 {
            self.active = to;
            self.transition = None;
        } else {
            self.active = to;
            self.transition = Some(ActiveTransition {
                from: prev,
                elapsed: 0.0,
                duration: dur,
                interruptible,
            });
        }
    }

    fn advance(
        &mut self,
        dt: f64,
        params: &ParamTable,
        clips: &mut [ClipNode],
        forward_markers: bool,
        markers: &mut Option<&mut MarkerFrames>,
    ) -> bool {
        let mut dirty = false;
        let can_transition = self.transition.map_or(true, |tr| tr.interruptible == 0);
        if can_transition {
            if let Some(tr_idx) = self.find_transition(params, clips, false) {
                self.trigger_transition(tr_idx, clips);
                dirty = true;
            }
        }

        if let Some(mut tr) = self.transition {
            if tr.from != self.active {
                let _ = self.states[tr.from]
                    .input
                    .advance(dt, params, clips, forward_markers, markers);
            }
            let _ = self.states[self.active]
                .input
                .advance(dt, params, clips, forward_markers, markers);
            tr.elapsed += dt.abs() as f32;
            if tr.elapsed >= tr.duration {
                self.transition = None;
            } else {
                self.transition = Some(tr);
            }
            dirty = true;
        } else {
            dirty |= self.states[self.active]
                .input
                .advance(dt, params, clips, forward_markers, markers);
            if dt != 0.0 {
                if let Some(tr_idx) = self.find_transition(params, clips, true) {
                    self.trigger_transition(tr_idx, clips);
                    dirty = true;
                }
            }
        }
        dirty
    }

    fn emit(&self, out: &mut Vec<Sample>) {
        if let Some(tr) = self.transition {
            let alpha = (tr.elapsed / tr.duration).clamp(0.0, 1.0);
            if alpha <= 0.0 {
                self.states[tr.from].input.emit(out);
                return;
            }
            if alpha >= 1.0 {
                self.states[self.active].input.emit(out);
                return;
            }
            let from_input = &self.states[tr.from].input;
            let to_input = &self.states[self.active].input;
            let both_clips =
                matches!(from_input, Input::Clip(_)) && matches!(to_input, Input::Clip(_));
            if both_clips {
                out.push((
                    from_input.clip(),
                    Some(Composition {
                        kind: Operation::Over,
                        weight: alpha,
                        nested: false,
                    }),
                ));
                out.push((to_input.clip(), None));
            } else {
                out.push((
                    None,
                    Some(Composition {
                        kind: Operation::Over,
                        weight: alpha,
                        nested: true,
                    }),
                ));
                from_input.emit(out);
                to_input.emit(out);
            }
        } else if let Some(state) = self.states.get(self.active) {
            state.input.emit(out);
        } else {
            out.push((None, None));
        }
    }
}

fn parse_transition_condition(tr: &Table, params: &ParamTable) -> Option<TransitionCondition> {
    if let Ok(expr_text) = tr.raw_get::<String>("ConditionExpr") {
        if let Some(compiled) = CompiledExpr::parse(&expr_text, params, ExprType::Bool) {
            return Some(TransitionCondition::Expr(compiled));
        }
        // Invalid expression must not spuriously fire; fall back to authored bool if any.
        return match tr.raw_get::<Value>("Condition") {
            Ok(Value::Boolean(b)) => Some(TransitionCondition::Const(b)),
            _ => Some(TransitionCondition::Const(false)),
        };
    }
    if let Ok(binding) = tr.raw_get::<String>("ConditionBinding") {
        return match params.slot(&binding) {
            Some((slot, ExprType::Bool)) => Some(TransitionCondition::Param(slot)),
            _ => Some(TransitionCondition::Const(false)),
        };
    }
    match tr.raw_get::<Value>("Condition") {
        Ok(Value::Boolean(b)) => Some(TransitionCondition::Const(b)),
        _ => None,
    }
}

#[derive(Clone, Copy)]
enum Operation {
    Over,
    Add,
    Subtract,
}

#[derive(Clone, Copy)]
pub(super) struct Composition {
    kind: Operation,
    weight: f32,
    pub nested: bool,
}

impl Composition {
    pub fn scalar(self, base: Option<f64>, layer: Option<f64>) -> Option<f64> {
        let Some(b) = layer else { return base };
        let w = self.weight as f64;
        Some(match self.kind {
            Operation::Over => base.map_or(b, |a| a + (b - a) * w),
            Operation::Add => base.unwrap_or(0.0) + b * w,
            Operation::Subtract => base.unwrap_or(0.0) - b * w,
        })
    }

    pub fn pose(self, base: Option<Xform>, layer: Option<Xform>) -> Option<Xform> {
        let Some(b) = layer else { return base };
        let w = self.weight;
        // Over copies a sparse layer at full strength.
        // Add and Subtract apply their weighted delta even without a base.
        if base.is_none() && matches!(self.kind, Operation::Over) {
            return Some(b);
        }
        let a = base.unwrap_or_else(super::super::anim_ik::ident);
        let qa = Quat::from_mat3(&a.rot);
        let qb = Quat::from_mat3(&b.rot);
        let (pos, q) = match self.kind {
            Operation::Over => {
                if w == 1.0 {
                    return Some(b);
                }
                // Studio align hemispheres and
                // normalize the linear sum with the raw, unclamped weight.
                let qa = if qa.dot(qb) < 0.0 { -qa } else { qa };
                (a.pos + (b.pos - a.pos) * w, qa * (1.0 - w) + qb * w)
            }
            // Studio use opposite multiplication
            // orders. Translation is component-wise in both operations.
            Operation::Add => (a.pos + b.pos * w, qa * weighted_rotation(qb, w)),
            Operation::Subtract => (a.pos - b.pos * w, weighted_rotation(qb, w).conjugate() * qa),
        };
        // An extreme authored weight can overflow a finite input or cancel
        // both coefficients. Never write an invalid pose to the rig.
        let norm = q.length_squared();
        if !pos.is_finite() || !norm.is_finite() || norm <= 0.0 {
            return base;
        }
        Some(Xform { pos, rot: Mat3::from_quat(q.normalize()) })
    }
}

// Studio, SLERP from identity with the near-parallel NLERP
// threshold. The composed result is normalized above.
fn weighted_rotation(q: Quat, w: f32) -> Quat {
    let q = if q.w < 0.0 { -q } else { q };
    if w == 1.0 {
        return q;
    }
    if q.w > 1.0 - 0.001 {
        return Quat::from_xyzw(q.x * w, q.y * w, q.z * w, (q.w - 1.0) * w + 1.0);
    }
    let theta = q.w.acos();
    let inv_sin = (1.0 - q.w * q.w).sqrt().recip();
    Quat::IDENTITY * (((1.0 - w) * theta).sin() * inv_sin) + q * ((w * theta).sin() * inv_sin)
}

fn finite_f32(n: f64) -> Option<f32> {
    let f = n as f32;
    f.is_finite().then_some(f)
}

impl ClipNode {
    fn new(graph: &Table, params: &ParamTable) -> Option<Self> {
        let clip: Table = graph.raw_get("clip").ok()?;
        let mut speeds = Vec::new();
        if let Ok(nodes) = graph.raw_get::<Table>("speeds") {
            for node in nodes.sequence_values::<Table>() {
                let node = node.ok()?;
                let (scale, binding) = parse_numeric(&node, "Speed", 1.0, params);
                speeds.push(SpeedNode {
                    binding,
                    scale: finite_f32(scale).unwrap_or(1.0),
                });
            }
        }
        let id: String = clip.raw_get("AnimationId").ok()?;
        if id.is_empty() {
            return None;
        }
        // 0.750 ClipAnimationNode property registration.
        let play_mode = clip
            .raw_get::<Value>("PlayMode")
            .ok()
            .map(|v| enum_or_int(&v, 0))
            .unwrap_or(0);
        let (speed, speed_binding) = parse_numeric(&clip, "Speed", 1.0, params);
        let (reverse, reverse_binding) = parse_bool(&clip, "Reverse", false, params);
        let (trim, trim_binding) = parse_bool(&clip, "Trim", false, params);
        let (trim_start, trim_start_binding) = parse_numeric(&clip, "TrimStart", 0.0, params);
        let (trim_end, trim_end_binding) = parse_numeric(&clip, "TrimEnd", 0.0, params);
        Some(Self {
            pending: Some(id),
            source: None,
            clock: ClipClock::default(),
            speeds,
            speed,
            speed_binding,
            reverse,
            reverse_binding,
            has_markers: false,
            forward_markers: false,
            play_mode,
            trim,
            trim_binding,
            trim_start,
            trim_start_binding,
            trim_end,
            trim_end_binding,
        })
    }

    fn refresh_parameters(&mut self, params: &ParamTable) {
        for input in &mut self.speeds {
            if let Some(scale) = input.binding.eval(params).and_then(finite_f32) {
                input.scale = scale;
            }
        }
        if let Some(v) = self.speed_binding.eval(params) {
            self.speed = v;
        }
        if let Some(v) = self.reverse_binding.eval(params) {
            self.reverse = v;
        }
        if let Some(v) = self.trim_binding.eval(params) {
            self.trim = v;
        }
        if let Some(v) = self.trim_start_binding.eval(params) {
            self.trim_start = v;
        }
        if let Some(v) = self.trim_end_binding.eval(params) {
            self.trim_end = v;
        }
    }

    // SpeedAnimationNode::update multiplies the f32 delta,
    // including its sign, before dispatching to the connected input.
    fn input_dt(&self, dt: f64) -> f32 {
        self.speeds.iter().fold(dt as f32, |t, node| t * node.scale)
    }

    fn attach(&mut self, source: Option<Rc<Seq>>, time: f64) {
        self.has_markers = source
            .as_ref()
            .is_some_and(|s| s.frames.iter().any(|f| f.fire && !f.markers.is_empty()));
        self.source = source;
        self.seek(time);
    }

    fn seek(&mut self, time: f64) {
        self.clock = ClipClock::default();
        self.advance(time, None);
        self.clock.previous = self.clock.time;
    }

    fn advance(&mut self, dt: f64, markers: Option<&mut MarkerFrames>) {
        let Some(clip) = &self.source else { return };
        let dt = self.input_dt(dt);
        let clock = &mut self.clock;
        clock.previous = clock.time;
        if clock.finished {
            return;
        }
        // Studio reflects the local clock against the previous
        // interval before reading this update's trim bindings.
        let reversed = self.reverse ^ (self.speed < 0.0) ^ (dt < 0.0);
        if reversed != clock.reversed && clock.duration > 0.0 {
            clock.elapsed = clock.duration - clock.elapsed;
        }
        clock.reversed = reversed;
        let (start, end) = if self.trim {
            let end = (self.trim_end as f32).min(clip.length as f32).max(0.0);
            ((self.trim_start as f32).clamp(0.0, end), end)
        } else {
            (0.0, clip.length as f32)
        };
        let duration = end - start;
        clock.duration = duration;
        if duration <= 0.0 {
            clock.time = start;
            return;
        }
        let before = clock.elapsed;
        let step = (dt * self.speed as f32).abs();
        let mut wrapped = false;
        if step > 0.0 {
            clock.elapsed += step;
            match self.play_mode {
                1 => {
                    // Studio keeps elapsed within one leg. The sign
                    // flag flips only on an odd number of crossings.
                    let local = (clock.elapsed % duration + duration) % duration;
                    let legs = ((clock.elapsed - local) / duration).round() as i32;
                    clock.returning ^= legs & 1 != 0;
                    clock.elapsed = local;
                    wrapped = legs != 0;
                }
                2 | 3 => {
                    // A paused trim followed by a reversal can also
                    // overshoot the near endpoint.
                    let clamped = clock.elapsed.clamp(0.0, duration);
                    if clock.elapsed != clamped {
                        clock.finished = true;
                        clock.elapsed = if self.play_mode == 2 { clamped } else { 0.0 };
                    }
                }
                _ => {
                    wrapped = clock.elapsed < 0.0 || clock.elapsed >= duration;
                    clock.elapsed = clock.elapsed.rem_euclid(duration);
                }
            }
        }
        // Both pose sampling and marker queries
        // map both endpoints using the updated leg.
        let sample = |local| {
            let t = if clock.returning { duration - local } else { local };
            if reversed { end - t } else { start + t }
        };
        clock.time = sample(clock.elapsed);
        clock.previous = sample(before);
        if !self.has_markers || step == 0.0 {
            return;
        }
        let Some(out) = markers else { return };
        collect_markers(
            clip,
            clock.previous,
            clock.time,
            reversed,
            wrapped,
            clock.finished && !self.trim,
            out,
        );
    }
}

// The ClipNode makes one range query even if an update spans several
// periods. Both directions include departure and exclude arrival. Packed
// keyframes and curves detect a wrap from the sampled times alone.
fn collect_markers(
    clip: &Rc<Seq>,
    from: f32,
    to: f32,
    reverse: bool,
    wrapped: bool,
    terminal: bool,
    out: &mut MarkerFrames,
) {
    let frames = &clip.frames;
    let mut push = |i: usize| {
        if frames[i].fire && !frames[i].markers.is_empty() {
            out.push((clip.clone(), i));
        }
    };
    let can_wrap = wrapped || clip.packed || clip.curve;
    if reverse {
        // Unpacked reverse lookup returns frame zero
        // even before the first authored key. Its marker is delivered
        // by the endpoint query, never twice on the same crossing.
        let first = usize::from(!clip.packed && !clip.curve && !frames.is_empty());
        let upper = |t| frames.partition_point(|f| f.t as f32 <= t).max(first);
        let (a, b) = (upper(from), upper(to));
        if from < to && can_wrap {
            (0..a).rev().for_each(&mut push);
            (b..frames.len()).rev().for_each(&mut push);
        } else {
            (b..a).rev().for_each(&mut push);
        }
    } else {
        let lower = |t| frames.partition_point(|f| (f.t as f32) < t);
        let (a, b) = (lower(from), lower(to));
        if to < from && can_wrap {
            (a..frames.len()).for_each(&mut push);
            (0..b).for_each(&mut push);
        } else {
            (a..b).for_each(&mut push);
        }
    }
    if terminal {
        // The separate 0x2b0 endpoint query is skipped on trimmed clips.
        if clip.curve {
            let t = if reverse { 0.0 } else { clip.length };
            let start = frames.partition_point(|f| f.t < t);
            let end = frames.partition_point(|f| f.t <= t);
            (start..end).for_each(push);
        } else if !frames.is_empty() {
            push(if reverse { 0 } else { frames.len() - 1 });
        }
    }
}

/// Parameters are updated only by SetParameter. The per-frame pose path
/// never crosses into Luau to resolve bindings or revisit the authoring DOM.
pub(super) fn parameters(
    lua: &Lua,
    (me, name, value): (Value, Option<String>, Value),
) -> mlua::Result<Option<Table>> {
    let Some(r) = me_ref(&me) else {
        return Ok(None);
    };
    let mut state = tracks(lua);
    let Some(track) = state.all.get_mut(&r) else {
        return Ok(None);
    };
    if track.pending.is_some() {
        if let Value::Function(resolve) = value {
            track.resolve_parameters = Some(resolve);
        }
        return Ok(None);
    }
    let Some(graph) = track.seq.as_ref().and_then(|s| s.graph.as_ref()) else {
        return Ok(None);
    };
    if let (Some(node), Some(name)) = (&mut track.graph, name.as_deref()) {
        if !track.mirrored || track.origin_player.is_some() {
            if let Some(param) = Parameter::read(&value) {
                if crate::runtime::world(lua).is_ok_and(|w| !w.authority.server && w.has_peer) {
                    node.updates.record(name, param);
                }
            }
        }
        node.set_parameter(name, &value);
    }
    graph.raw_get("defaults")
}
