use egui::{Event, Modifiers, MouseWheelUnit, Pos2, TouchId, TouchPhase, Vec2};
use rustudio_core::time::Instant;

const START_DISTANCE: f32 = 10.0;
const VERTICAL_START_DISTANCE: f32 = 6.5;
const HOLD_PASS_S: f32 = 0.36;
const MIN_FLING: f32 = 240.0;
const STOP_SPEED: f32 = 40.0;
const FRICTION: f32 = 3.2;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Idle,
    Pending,
    Scrolling,
    Passing,
}

/// Converts single-finger vertical touch drags over scrollable UI into
/// `Event::MouseWheel` deltas with fling inertia, while passing short taps,
/// stationary long-press holds, horizontal drags, multi-touch gestures, and
/// ineligible regions (viewport, joystick, customizer) through unchanged.
pub struct TouchScroll {
    mode: Mode,
    id: Option<TouchId>,
    start: Pos2,
    pending_pos: Pos2,
    last: Pos2,
    hold_elapsed: f32,
    held: Vec<Event>,
    velocity: Vec2,
    fling: bool,
    tick: Instant,
}

impl Default for TouchScroll {
    fn default() -> Self {
        Self {
            mode: Mode::Idle,
            id: None,
            start: Pos2::ZERO,
            pending_pos: Pos2::ZERO,
            last: Pos2::ZERO,
            hold_elapsed: 0.0,
            held: Vec::new(),
            velocity: Vec2::ZERO,
            fling: false,
            tick: Instant::now(),
        }
    }
}

fn wheel(delta: Vec2) -> Event {
    Event::MouseWheel {
        unit: MouseWheelUnit::Point,
        delta,
        phase: TouchPhase::Move,
        modifiers: Modifiers::NONE,
    }
}

impl TouchScroll {
    /// True while a single finger is held still awaiting either a scroll drag
    /// or the stationary long-press timeout (`HOLD_PASS_S`).
    pub fn pending_hold(&self) -> bool {
        self.mode == Mode::Pending
    }

    /// Discards any buffered `PointerButton { pressed: true }` from an active
    /// stationary hold (e.g. when a touch text long-press fires before
    /// `HOLD_PASS_S`) and resets the touch tracker so lifting the finger never
    /// turns into a stray click that collapses an active text selection.
    pub fn cancel_pending_press(&mut self) {
        self.finish(false);
    }

    pub fn process(&mut self, raw: &mut egui::RawInput, eligible: impl Fn(Pos2) -> bool) -> bool {
        let now = Instant::now();
        let dt = now.duration_since(self.tick).as_secs_f32().clamp(0.008, 0.1);
        self.tick = now;
        self.process_with_dt(raw, dt, eligible)
    }

    fn process_with_dt(
        &mut self,
        raw: &mut egui::RawInput,
        dt: f32,
        eligible: impl Fn(Pos2) -> bool,
    ) -> bool {
        let events = std::mem::take(&mut raw.events);
        let mut out = Vec::with_capacity(events.len() + 2);
        let mut moved = Vec2::ZERO;
        let mut started_this_frame = false;
        let mut moved_vertically = false;
        for event in events {
            match &event {
                Event::Touch { id, phase, pos, .. } => {
                    match phase {
                        TouchPhase::Start if self.id.is_none() => {
                            self.id = Some(*id);
                            self.start = *pos;
                            self.pending_pos = *pos;
                            self.last = *pos;
                            self.hold_elapsed = 0.0;
                            started_this_frame = true;
                            self.held.clear();
                            self.velocity = Vec2::ZERO;
                            self.fling = false;
                            self.mode = if eligible(*pos) { Mode::Pending } else { Mode::Passing };
                        }
                        TouchPhase::Start if self.id != Some(*id) => {
                            // Second finger touched down (pinch/multi-touch): bail out cleanly.
                            if self.mode == Mode::Pending {
                                out.append(&mut self.held);
                            }
                            self.mode = Mode::Passing;
                            self.fling = false;
                            self.velocity = Vec2::ZERO;
                        }
                        TouchPhase::Move if self.id == Some(*id) => {
                            if self.mode == Mode::Pending {
                                let travel = *pos - self.start;
                                let delta = *pos - self.pending_pos;
                                self.pending_pos = *pos;
                                let engage_dist = if travel.y.abs() > travel.x.abs() * 1.5 {
                                    VERTICAL_START_DISTANCE
                                } else {
                                    START_DISTANCE
                                };
                                if travel.length() > engage_dist {
                                    if travel.y.abs() > travel.x.abs() {
                                        self.mode = Mode::Scrolling;
                                        self.held.clear();
                                    } else {
                                        self.mode = Mode::Passing;
                                        out.append(&mut self.held);
                                    }
                                } else if (delta.y.abs() > 0.25 || travel.y.abs() > 0.75)
                                    && travel.y.abs() >= travel.x.abs()
                                {
                                    // A slow continuous vertical drag is not a stationary
                                    // long-press: reset hold timer on any incremental
                                    // vertical motion while awaiting engage_dist.
                                    self.hold_elapsed = 0.0;
                                    moved_vertically = true;
                                }
                            }
                            if self.mode == Mode::Scrolling {
                                moved += *pos - self.last;
                                self.last = *pos;
                            }
                        }
                        TouchPhase::Cancel if self.id == Some(*id) => {
                            // Never flush buffered `PointerButton { pressed: true }` when the OS
                            // or a native UIKit gesture (e.g. `UITextInteraction` long-press/loupe)
                            // cancels the touch — otherwise cancelling turns into a synthetic click
                            // that clears text selections.
                            self.finish(false);
                        }
                        _ => {}
                    }
                    out.push(event);
                }
                Event::PointerMoved(_) if self.mode == Mode::Scrolling => {
                    // Keep egui's hover position anchored inside the panel where
                    // the scroll started so dragging a finger out into the 3D
                    // viewport keeps scrolling the panel instead of zooming the camera.
                    out.push(Event::PointerMoved(self.start));
                }
                Event::PointerButton { pressed: true, .. } if self.mode == Mode::Pending => {
                    self.held.push(event);
                }
                Event::PointerButton { pressed: false, .. } => match self.mode {
                    Mode::Pending => {
                        out.append(&mut self.held);
                        out.push(event);
                        self.finish(false);
                    }
                    Mode::Scrolling => {
                        let fling = self.velocity.length() > MIN_FLING;
                        self.finish(fling);
                    }
                    Mode::Passing => {
                        out.push(event);
                        self.finish(false);
                    }
                    Mode::Idle => out.push(event),
                },
                _ => out.push(event),
            }
        }
        let mut repaint = false;
        // A finger held stationary longer than `HOLD_PASS_S` is a long-press
        // (e.g. Explorer context menu / drag hold), not a vertical scroll —
        // release the buffered `PointerButton { pressed: true }` into egui.
        if self.mode == Mode::Pending && !started_this_frame && !moved_vertically {
            self.hold_elapsed += dt;
            if self.hold_elapsed >= HOLD_PASS_S {
                self.mode = Mode::Passing;
                out.append(&mut self.held);
                repaint = true;
            }
        }
        if moved != Vec2::ZERO {
            out.push(Event::PointerMoved(self.start));
            out.push(wheel(moved));
            self.velocity = self.velocity * 0.5 + (moved / dt) * 0.5;
            repaint = true;
        } else if self.mode == Mode::Scrolling {
            self.velocity *= 0.6;
        }
        if self.fling && self.mode == Mode::Idle {
            out.push(Event::PointerMoved(self.start));
            out.push(wheel(self.velocity * dt));
            self.velocity *= (-FRICTION * dt).exp();
            if self.velocity.length() < STOP_SPEED {
                self.fling = false;
                self.velocity = Vec2::ZERO;
            }
            repaint = true;
        }
        raw.events = out;
        repaint
    }

    fn finish(&mut self, fling: bool) {
        self.mode = Mode::Idle;
        self.id = None;
        self.held.clear();
        self.fling = fling;
        if !fling {
            self.velocity = Vec2::ZERO;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{PointerButton, TouchDeviceId};

    fn touch(id: u64, phase: TouchPhase, x: f32, y: f32) -> Event {
        Event::Touch {
            device_id: TouchDeviceId(1),
            id: TouchId(id),
            phase,
            pos: Pos2::new(x, y),
            force: None,
        }
    }

    fn ptr_btn(pressed: bool, x: f32, y: f32) -> Event {
        Event::PointerButton {
            pos: Pos2::new(x, y),
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        }
    }

    #[test]
    fn short_tap_passes_press_and_release() {
        let mut ts = TouchScroll::default();
        let mut raw = egui::RawInput {
            events: vec![touch(1, TouchPhase::Start, 50.0, 50.0), ptr_btn(true, 50.0, 50.0)],
            ..Default::default()
        };
        assert!(!ts.process_with_dt(&mut raw, 0.016, |_| true));
        assert!(!raw.events.iter().any(|e| matches!(e, Event::PointerButton { .. })));

        let mut raw = egui::RawInput {
            events: vec![touch(1, TouchPhase::End, 52.0, 52.0), ptr_btn(false, 52.0, 52.0)],
            ..Default::default()
        };
        assert!(!ts.process_with_dt(&mut raw, 0.016, |_| true));
        let buttons: Vec<bool> = raw
            .events
            .iter()
            .filter_map(|e| match e {
                Event::PointerButton { pressed, .. } => Some(*pressed),
                _ => None,
            })
            .collect();
        assert_eq!(buttons, vec![true, false]);
    }

    #[test]
    fn vertical_drag_emits_wheel_and_fling_without_click() {
        let mut ts = TouchScroll::default();
        let mut raw = egui::RawInput {
            events: vec![touch(1, TouchPhase::Start, 50.0, 200.0), ptr_btn(true, 50.0, 200.0)],
            ..Default::default()
        };
        ts.process_with_dt(&mut raw, 0.016, |_| true);

        let mut raw = egui::RawInput {
            events: vec![touch(1, TouchPhase::Move, 50.0, 160.0)],
            ..Default::default()
        };
        assert!(ts.process_with_dt(&mut raw, 0.016, |_| true));
        assert!(raw.events.iter().any(|e| matches!(
            e,
            Event::MouseWheel { delta, .. } if delta.y < -30.0
        )));

        let mut raw = egui::RawInput {
            events: vec![touch(1, TouchPhase::End, 50.0, 160.0), ptr_btn(false, 50.0, 160.0)],
            ..Default::default()
        };
        assert!(ts.process_with_dt(&mut raw, 0.016, |_| true));
        assert!(!raw.events.iter().any(|e| matches!(e, Event::PointerButton { .. })));
        assert!(raw.events.iter().any(|e| matches!(e, Event::MouseWheel { .. })));
    }

    #[test]
    fn horizontal_drag_passes_through_without_scrolling() {
        let mut ts = TouchScroll::default();
        let mut raw = egui::RawInput {
            events: vec![touch(1, TouchPhase::Start, 50.0, 200.0), ptr_btn(true, 50.0, 200.0)],
            ..Default::default()
        };
        ts.process_with_dt(&mut raw, 0.016, |_| true);

        let mut raw = egui::RawInput {
            events: vec![touch(1, TouchPhase::Move, 80.0, 202.0)],
            ..Default::default()
        };
        assert!(!ts.process_with_dt(&mut raw, 0.016, |_| true));
        assert!(raw.events.iter().any(|e| matches!(e, Event::PointerButton { pressed: true, .. })));
        assert!(!raw.events.iter().any(|e| matches!(e, Event::MouseWheel { .. })));
    }

    #[test]
    fn ineligible_region_passes_immediately() {
        let mut ts = TouchScroll::default();
        let mut raw = egui::RawInput {
            events: vec![touch(1, TouchPhase::Start, 10.0, 10.0), ptr_btn(true, 10.0, 10.0)],
            ..Default::default()
        };
        assert!(!ts.process_with_dt(&mut raw, 0.016, |_| false));
        assert!(raw.events.iter().any(|e| matches!(e, Event::PointerButton { pressed: true, .. })));
    }

    #[test]
    fn stationary_hold_flushes_pointer_down_for_long_press() {
        let mut ts = TouchScroll::default();
        let mut raw = egui::RawInput {
            events: vec![touch(1, TouchPhase::Start, 50.0, 50.0), ptr_btn(true, 50.0, 50.0)],
            ..Default::default()
        };
        assert!(!ts.process_with_dt(&mut raw, 0.016, |_| true));
        assert!(ts.pending_hold());
        assert!(!raw.events.iter().any(|e| matches!(e, Event::PointerButton { .. })));

        // Advance time while finger stays stationary until HOLD_PASS_S (0.36s) is reached.
        let mut raw = egui::RawInput::default();
        assert!(!ts.process_with_dt(&mut raw, 0.20, |_| true));
        assert!(ts.pending_hold());

        let mut raw = egui::RawInput::default();
        assert!(ts.process_with_dt(&mut raw, 0.17, |_| true));
        assert!(!ts.pending_hold());
        assert!(raw.events.iter().any(|e| matches!(e, Event::PointerButton { pressed: true, .. })));
    }

    #[test]
    fn scrolling_pins_pointer_to_start_when_finger_drags_into_viewport() {
        let mut ts = TouchScroll::default();
        let start = Pos2::new(50.0, 350.0);
        let mut raw = egui::RawInput {
            events: vec![
                touch(1, TouchPhase::Start, start.x, start.y),
                Event::PointerMoved(start),
                ptr_btn(true, start.x, start.y),
            ],
            ..Default::default()
        };
        ts.process_with_dt(&mut raw, 0.016, |p| p.y >= 250.0);

        // Finger drags far up into the 3D viewport (y = 100, outside Output).
        let mut raw = egui::RawInput {
            events: vec![
                touch(1, TouchPhase::Move, 50.0, 100.0),
                Event::PointerMoved(Pos2::new(50.0, 100.0)),
            ],
            ..Default::default()
        };
        assert!(ts.process_with_dt(&mut raw, 0.016, |p| p.y >= 250.0));
        assert!(raw.events.iter().any(|e| matches!(e, Event::MouseWheel { .. })));
        let ptr_positions: Vec<Pos2> = raw
            .events
            .iter()
            .filter_map(|e| match e {
                Event::PointerMoved(p) => Some(*p),
                _ => None,
            })
            .collect();
        assert!(!ptr_positions.is_empty());
        assert!(
            ptr_positions.iter().all(|&p| p == start),
            "all PointerMoved events during scroll must stay pinned to start, got {ptr_positions:?}"
        );

        // Lift finger over the viewport -> fling inertia also keeps pointer at start.
        let mut raw = egui::RawInput {
            events: vec![touch(1, TouchPhase::End, 50.0, 100.0), ptr_btn(false, 50.0, 100.0)],
            ..Default::default()
        };
        ts.process_with_dt(&mut raw, 0.016, |p| p.y >= 250.0);
        let mut raw = egui::RawInput::default();
        assert!(ts.process_with_dt(&mut raw, 0.016, |p| p.y >= 250.0));
        assert!(raw.events.iter().any(|e| matches!(e, Event::PointerMoved(p) if *p == start)));
        assert!(raw.events.iter().any(|e| matches!(e, Event::MouseWheel { .. })));
    }

    #[test]
    fn slow_vertical_drag_does_not_expire_into_long_press() {
        let mut ts = TouchScroll::default();
        let mut y = 300.0_f32;
        let mut raw = egui::RawInput {
            events: vec![
                touch(1, TouchPhase::Start, 50.0, y),
                Event::PointerMoved(Pos2::new(50.0, y)),
                ptr_btn(true, 50.0, y),
            ],
            ..Default::default()
        };
        ts.process_with_dt(&mut raw, 0.016, |_| true);

        // Drag slowly at ~31 dp/s (0.5 dp per 16 ms frame, taking ~0.32s to cross 10 dp).
        let mut emitted_wheel = false;
        for _ in 0..30 {
            y -= 0.5;
            let mut raw = egui::RawInput {
                events: vec![
                    touch(1, TouchPhase::Move, 50.0, y),
                    Event::PointerMoved(Pos2::new(50.0, y)),
                ],
                ..Default::default()
            };
            ts.process_with_dt(&mut raw, 0.016, |_| true);
            if raw.events.iter().any(|e| matches!(e, Event::MouseWheel { .. })) {
                emitted_wheel = true;
            }
        }
        assert!(
            emitted_wheel,
            "slow continuous vertical drag must enter Scrolling instead of timing out into Passing"
        );
    }

    #[test]
    fn very_slow_10dps_vertical_drag_engages_scrolling_not_passing() {
        let mut ts = TouchScroll::default();
        let mut y = 400.0_f32;
        let mut raw = egui::RawInput {
            events: vec![
                touch(1, TouchPhase::Start, 60.0, y),
                Event::PointerMoved(Pos2::new(60.0, y)),
                ptr_btn(true, 60.0, y),
            ],
            ..Default::default()
        };
        ts.process_with_dt(&mut raw, 0.016, |_| true);

        // Drag very slowly at ~10 dp/s (0.16 dp per 16 ms frame):
        // after 0.5 s (~32 frames, 5.12 dp) it must NOT have expired into Passing;
        // once it crosses 6.5 dp (~0.67 s) it must engage Scrolling and emit MouseWheel.
        let mut emitted_wheel = false;
        let mut emitted_press = false;
        for frame in 0..50 {
            y -= 0.16;
            let mut raw = egui::RawInput {
                events: vec![
                    touch(1, TouchPhase::Move, 60.0, y),
                    Event::PointerMoved(Pos2::new(60.0, y)),
                ],
                ..Default::default()
            };
            ts.process_with_dt(&mut raw, 0.016, |_| true);
            if raw.events.iter().any(|e| matches!(e, Event::MouseWheel { .. })) {
                emitted_wheel = true;
            }
            if raw.events.iter().any(|e| matches!(e, Event::PointerButton { .. })) {
                emitted_press = true;
            }
            if frame == 31 {
                // At ~0.51 s (~5.12 dp travel), still Pending — never Passing.
                assert_eq!(ts.mode == Mode::Passing, false, "10 dp/s drag must not fall into Passing at 0.5s");
                assert!(!emitted_press, "10 dp/s drag must not leak PointerButton press");
            }
        }
        assert!(emitted_wheel, "10 dp/s vertical drag must engage Mode::Scrolling");
        assert!(!emitted_press, "10 dp/s vertical drag must never emit PointerButton");
        assert!(ts.mode == Mode::Scrolling);
    }

    #[test]
    fn predominantly_vertical_drag_engages_at_lower_threshold() {
        let mut ts = TouchScroll::default();
        let mut raw = egui::RawInput {
            events: vec![
                touch(1, TouchPhase::Start, 50.0, 200.0),
                ptr_btn(true, 50.0, 200.0),
            ],
            ..Default::default()
        };
        ts.process_with_dt(&mut raw, 0.016, |_| true);

        // 7.0 dp straight vertical (> 6.5 dp) engages Scrolling immediately.
        let mut raw = egui::RawInput {
            events: vec![touch(1, TouchPhase::Move, 50.0, 193.0)],
            ..Default::default()
        };
        assert!(ts.process_with_dt(&mut raw, 0.016, |_| true));
        assert!(ts.mode == Mode::Scrolling);
        assert!(raw.events.iter().any(|e| matches!(e, Event::MouseWheel { .. })));

        // Diagonal 7.5 dp drag (dx=4.5, dy=6.0 -> |dy| <= 1.5*|dx|) keeps 10.0 dp threshold.
        let mut ts_diag = TouchScroll::default();
        let mut raw = egui::RawInput {
            events: vec![
                touch(2, TouchPhase::Start, 50.0, 200.0),
                ptr_btn(true, 50.0, 200.0),
            ],
            ..Default::default()
        };
        ts_diag.process_with_dt(&mut raw, 0.016, |_| true);
        let mut raw = egui::RawInput {
            events: vec![touch(2, TouchPhase::Move, 54.5, 194.0)],
            ..Default::default()
        };
        ts_diag.process_with_dt(&mut raw, 0.016, |_| true);
        assert!(ts_diag.pending_hold(), "diagonal 7.5 dp drag must wait for 10.0 dp threshold");
    }

    #[test]
    fn cancelled_pending_touch_discards_buffered_press() {
        let mut ts = TouchScroll::default();
        let mut raw = egui::RawInput {
            events: vec![
                touch(1, TouchPhase::Start, 100.0, 200.0),
                ptr_btn(true, 100.0, 200.0),
            ],
            ..Default::default()
        };
        ts.process_with_dt(&mut raw, 0.016, |_| true);
        assert!(ts.pending_hold());

        // OS / UIKit gesture recognizer claims and cancels the touch.
        let mut raw = egui::RawInput {
            events: vec![
                touch(1, TouchPhase::Cancel, 100.0, 200.0),
                ptr_btn(false, 100.0, 200.0),
            ],
            ..Default::default()
        };
        ts.process_with_dt(&mut raw, 0.016, |_| true);
        assert!(
            !raw.events
                .iter()
                .any(|e| matches!(e, Event::PointerButton { pressed: true, .. })),
            "cancelled touch must not flush buffered PointerButton press as a synthetic click"
        );
    }
}
