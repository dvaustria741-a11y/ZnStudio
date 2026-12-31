//! Uniforms the host fills in: `uniform float t < source = "timer"; >`.

use rustudio_core::time::Instant;
use rustudio_reshade_fx::{Annotations, Effect, Uniform};

/// The mouse and keys as effects see them.
#[derive(Clone, Debug, Default)]
pub struct Inputs {
    /// Pointer position in the view's pixels.
    pub mouse: [f32; 2],
    pub mouse_delta: [f32; 2],
    pub wheel: f32,
    /// Left, right, middle, ...: held, as bits.
    pub buttons: u8,
    pub buttons_pressed: u8,
    /// Held and just pressed keys by Windows virtual key code.
    pub keys: std::collections::HashSet<u32>,
    pub keys_pressed: std::collections::HashSet<u32>,
    pub panel_open: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    FrameTime,
    FrameCount,
    Random,
    PingPong,
    Date,
    Timer,
    Key,
    MousePoint,
    MouseDelta,
    MouseButton,
    MouseWheel,
    PanelOpen,
    /// Always the same.
    Fixed(u32),
}

pub struct Source {
    /// Index of the uniform.
    uniform: usize,
    kind: Kind,
}

impl Source {
    /// The effect's sources, and the names of ones rustudio doesn't have.
    pub fn of(effect: &Effect) -> (Vec<Source>, Vec<String>) {
        let (mut known, mut unknown) = (Vec::new(), Vec::new());
        for (uniform, u) in effect.uniforms.iter().enumerate().filter(|(_, u)| !u.source().is_empty()) {
            let kind = match u.source() {
                "frametime" => Kind::FrameTime,
                "framecount" => Kind::FrameCount,
                "random" => Kind::Random,
                "pingpong" => Kind::PingPong,
                "date" => Kind::Date,
                "timer" => Kind::Timer,
                "key" => Kind::Key,
                "mousepoint" => Kind::MousePoint,
                "mousedelta" => Kind::MouseDelta,
                "mousebutton" => Kind::MouseButton,
                "mousewheel" => Kind::MouseWheel,
                "ui_open" | "overlay_open" => Kind::PanelOpen,
                "bufready_depth" => Kind::Fixed(1),
                "ui_active" | "overlay_active" | "ui_hovered" | "overlay_hovered" | "screenshot" => Kind::Fixed(0),
                other => {
                    unknown.push(other.to_owned());
                    continue;
                }
            };
            known.push(Source { uniform, kind });
        }
        (known, unknown)
    }

    /// Whether it changes from frame to frame by itself.
    pub fn animates(&self) -> bool {
        matches!(
            self.kind,
            Kind::FrameTime | Kind::FrameCount | Kind::Random | Kind::PingPong | Kind::Date | Kind::Timer
        )
    }
}

/// Time as one view sees it.
pub struct Clock {
    start: Instant,
    last: Instant,
    /// Milliseconds since the start and since the frame before.
    time: f64,
    frame: f64,
    count: u32,
    random: u32,
}

impl Clock {
    pub fn new() -> Self {
        let now = Instant::now();
        Clock { start: now, last: now, time: 0.0, frame: 1000.0 / 60.0, count: 0, random: 0x2545_F491 }
    }

    pub fn next_frame(&mut self) {
        if rustudio_core::deterministic() {
            self.time = f64::from(self.count) * self.frame;
        } else {
            let now = Instant::now();
            self.time = (now - self.start).as_secs_f64() * 1e3;
            if self.count > 0 {
                self.frame = (now - self.last).as_secs_f64() * 1e3;
            }
            self.last = now;
        }
        self.count = self.count.wrapping_add(1);
    }

    pub fn is_first_frame(&self) -> bool {
        self.count == 1
    }

    fn random(&mut self) -> u32 {
        // (xorshift: any even spread will do)
        self.random ^= self.random << 13;
        self.random ^= self.random >> 17;
        self.random ^= self.random << 5;
        self.random
    }
}

/// Values of numbers in the type a uniform has.
fn write(u: &Uniform, block: &mut [u8], values: &[f64]) {
    let one = |v: &f64| {
        if u.ty.is_floating() {
            (*v as f32).to_bits()
        } else if *v < 0.0 {
            *v as i32 as u32
        } else {
            *v as u32
        }
    };
    let bits: Vec<u32> = values.iter().map(one).collect();
    u.write(block, 0, &bits);
}

/// Year, month, day and seconds of the day (UTC).
fn date() -> [f64; 4] {
    if rustudio_core::deterministic() {
        return [2026.0, 1.0, 1.0, 43_200.0];
    }
    let seconds = rustudio_core::time::SystemTime::now().duration_since(rustudio_core::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let [year, month, day] = civil(seconds / 86_400);
    [year as f64, month as f64, day as f64, (seconds % 86_400) as f64]
}

/// The date of a day counted from 1970-01-01.
fn civil(days: u64) -> [u64; 3] {
    let z = days + 719_468;
    let era = z / 146_097;
    let doe = z % 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    [yoe + era * 400 + u64::from(month <= 2), month, doy - (153 * mp + 2) / 5 + 1]
}

/// Fills in an effect's sources. `states`: what each keeps between frames.
pub fn update(
    effect: &Effect,
    sources: &[Source],
    states: &mut [[f64; 2]],
    block: &mut [u8],
    clock: &mut Clock,
    inputs: &Inputs,
) {
    for (s, state) in sources.iter().zip(states) {
        let u = &effect.uniforms[s.uniform];
        let note = &u.annotations;
        let toggled = |pressed: bool, held: bool, state: &mut [f64; 2]| {
            let mode = note.text("mode");
            if mode == "toggle" || note.flag("toggle") {
                if pressed {
                    state[0] = 1.0 - state[0];
                }
                state[0]
            } else {
                f64::from(u8::from(if mode == "press" { pressed } else { held }))
            }
        };
        let range = |name: &str, or: f64| note.float(name).map_or(or, f64::from);
        let values = match s.kind {
            Kind::FrameTime => vec![clock.frame],
            Kind::FrameCount if u.ty.is_boolean() => vec![f64::from(clock.count % 2)],
            Kind::FrameCount => vec![clock.count.into()],
            Kind::Random => {
                let (min, max) = (note.int("min").unwrap_or(0), note.int("max").unwrap_or(32_767));
                let span = (i64::from(max) - i64::from(min)).unsigned_abs() + 1;
                vec![(i64::from(min) + (u64::from(clock.random()) % span) as i64) as f64]
            }
            Kind::PingPong => {
                // Back and forth between min and max, `step` a second.
                let (min, max) = (range("min", 0.0), range("max", 1.0));
                let step = note.float_at("step", 0).map_or(0.0, f64::from);
                let speed = match note.float_at("step", 1).map(f64::from) {
                    Some(most) if most != 0.0 => step + f64::from(clock.random()) / 4_294_967_296.0 * (most - step),
                    _ => step,
                };
                let up = state[1] >= 0.0;
                let left = if up { max - state[0] } else { state[0] - min };
                let by = (speed - (range("smoothing", 0.0) - left).max(0.0)).max(0.05) * clock.frame / 1000.0;
                state[0] += if up { by } else { -by };
                if up && state[0] >= max {
                    *state = [max, -1.0];
                } else if !up && state[0] <= min {
                    *state = [min, 1.0];
                }
                state.to_vec()
            }
            Kind::Date => date().to_vec(),
            Kind::Timer => vec![clock.time],
            Kind::Key => {
                let code = note.int("keycode").unwrap_or(0) as u32;
                vec![toggled(inputs.keys_pressed.contains(&code), inputs.keys.contains(&code), state)]
            }
            Kind::MouseButton => {
                let bit = 1u8.checked_shl(note.int("keycode").unwrap_or(0) as u32).unwrap_or(0);
                vec![toggled(inputs.buttons_pressed & bit != 0, inputs.buttons & bit != 0, state)]
            }
            Kind::MousePoint => inputs.mouse.map(f64::from).to_vec(),
            Kind::MouseDelta => inputs.mouse_delta.map(f64::from).to_vec(),
            Kind::MouseWheel => {
                let step = Some(range("step", 1.0)).filter(|s| *s != 0.0).unwrap_or(1.0);
                state[0] += f64::from(inputs.wheel) * step;
                let (min, max) = (range("min", 0.0), range("max", 0.0));
                if min < max {
                    state[0] = state[0].clamp(min, max);
                }
                vec![state[0], inputs.wheel.into()]
            }
            Kind::PanelOpen => vec![f64::from(u8::from(inputs.panel_open))],
            Kind::Fixed(v) => vec![v.into()],
        };
        write(u, block, &values);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn dates_from_day_numbers() {
        assert_eq!(super::civil(0), [1970, 1, 1]);
        assert_eq!(super::civil(19_782), [2024, 2, 29]);
        assert_eq!(super::civil(20_454), [2026, 1, 1]);
    }
}
