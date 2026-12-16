//! December easter egg: Christmas icon switch, falling snow overlay, and a
//! tiny embedded Santa "Ho! Ho! Ho!" + sleighbells audio clip.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use egui::{Color32, ColorImage, Pos2, Rect, Sense, TextureHandle, TextureOptions};

/// True during December (local clock), except under `RUSTUDIO_DETERMINISTIC`
/// so automated checks stay stable year-round.
/// `RUSTUDIO_CHRISTMAS=1` / `0` overrides for local testing.
pub fn is_active() -> bool {
    static ACTIVE: OnceLock<bool> = OnceLock::new();
    *ACTIVE.get_or_init(|| {
        if std::env::var_os("RUSTUDIO_DETERMINISTIC").is_some() {
            return false;
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(v) = std::env::var_os("RUSTUDIO_CHRISTMAS") {
            return v != "0" && !v.is_empty();
        }
        use chrono::Datelike;
        chrono::Local::now().month() == 12
    })
}

struct Flake {
    x: f32,
    y: f32,
    vy: f32,
    radius: f32,
    phase: f32,
    sway: f32,
    alpha: u8,
}

static SNOW_ACTIVE: AtomicBool = AtomicBool::new(false);
static SNOW: Mutex<Vec<Flake>> = Mutex::new(Vec::new());
static RNG_STATE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0xDEC2_5C1A_5A47_A001);

fn next_f32() -> f32 {
    let mut x = RNG_STATE.load(Ordering::Relaxed);
    loop {
        let mut n = x ^ (x << 13);
        n ^= n >> 7;
        n ^= n << 17;
        match RNG_STATE.compare_exchange_weak(x, n, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => return ((n >> 40) as f32) / ((1u32 << 24) as f32),
            Err(cur) => x = cur,
        }
    }
}

/// Triggered when clicking the Christmas logo: spawns falling snow from the
/// top of the window and plays the Santa "Ho! Ho! Ho!" + sleighbells chime.
pub fn trigger(ctx: &egui::Context) {
    let rect = ctx.content_rect();
    let w = rect.width().max(320.0);

    if let Ok(mut flakes) = SNOW.lock() {
        const MAX_FLAKES: usize = 200;
        let add = 85usize.min(MAX_FLAKES.saturating_sub(flakes.len()));
        flakes.reserve(add);
        for _ in 0..add {
            let depth = next_f32(); // 0 = far/small/slow, 1 = near/large/fast
            flakes.push(Flake {
                x: rect.left() + next_f32() * w,
                y: rect.top() - 8.0 - next_f32() * 220.0,
                vy: 55.0 + depth * 95.0,
                radius: 1.6 + depth * 3.0,
                phase: next_f32() * std::f32::consts::TAU,
                sway: 14.0 + (1.0 - depth * 0.4) * 24.0,
                alpha: (155.0 + depth * 95.0) as u8,
            });
        }
        SNOW_ACTIVE.store(!flakes.is_empty(), Ordering::Relaxed);
    }

    trigger_strip_flurry(ctx.input(|i| i.time));
    ctx.request_repaint();

    #[cfg(not(target_arch = "wasm32"))]
    play_santa_and_bells();
}

/// Renders and steps falling snow particles when active; a single relaxed
/// atomic check (zero allocations / repaints) when idle.
pub fn paint_overlay(ctx: &egui::Context) {
    if !SNOW_ACTIVE.load(Ordering::Relaxed) {
        return;
    }
    let dt = ctx.input(|i| i.stable_dt).clamp(0.001, 0.05);
    let t = ctx.input(|i| i.time) as f32;
    let rect = ctx.content_rect();
    let painter = ctx.layer_painter(egui::LayerId::new(
        egui::Order::Foreground,
        egui::Id::new("christmas_snow_overlay"),
    ));

    let Ok(mut flakes) = SNOW.lock() else {
        return;
    };
    flakes.retain_mut(|f| {
        f.y += f.vy * dt;
        let dx = (t * (1.2 + f.radius * 0.15) + f.phase).sin() * f.sway * dt;
        f.x += dx;

        if f.y > rect.bottom() + f.radius + 4.0 {
            return false;
        }
        if f.y >= rect.top() - f.radius * 2.0 {
            // Fade gently near the bottom edge.
            let fade = ((rect.bottom() - f.y) / 70.0).clamp(0.0, 1.0);
            let a = (f.alpha as f32 * fade) as u8;
            if a > 2 {
                let pos = Pos2::new(f.x, f.y);
                // Soft icy halo so flakes stay crisp on both dark and light themes.
                painter.circle_filled(
                    pos,
                    f.radius + 1.1,
                    Color32::from_rgba_unmultiplied(150, 200, 245, a / 3),
                );
                painter.circle_filled(pos, f.radius, Color32::from_rgba_unmultiplied(255, 255, 255, a));
            }
        }
        true
    });

    if flakes.is_empty() {
        flakes.shrink_to_fit();
        SNOW_ACTIVE.store(false, Ordering::Relaxed);
    } else {
        ctx.request_repaint();
    }
}

#[cfg(not(target_arch = "wasm32"))]
const CHRISTMAS_AUDIO_OGG: &[u8] = include_bytes!("../assets/audio/christmas-hohoho.ogg");

#[cfg(not(target_arch = "wasm32"))]
static AUDIO_PLAYING: AtomicBool = AtomicBool::new(false);

#[cfg(not(target_arch = "wasm32"))]
fn decode_santa_audio() -> Result<rodio::Decoder<std::io::Cursor<&'static [u8]>>, rodio::decoder::DecoderError> {
    rodio::Decoder::builder()
        .with_data(std::io::Cursor::new(CHRISTMAS_AUDIO_OGG))
        .with_byte_len(CHRISTMAS_AUDIO_OGG.len() as u64)
        .build()
}

#[cfg(not(target_arch = "wasm32"))]
fn play_santa_and_bells() {
    if AUDIO_PLAYING
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed)
        .is_err()
    {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("rustudio-christmas-sfx".into())
        .spawn(|| {
            struct Guard;
            impl Drop for Guard {
                fn drop(&mut self) {
                    AUDIO_PLAYING.store(false, Ordering::Release);
                }
            }
            let _guard = Guard;

            let Ok(source) = decode_santa_audio() else {
                return;
            };
            let Ok(mut sink) = rodio::DeviceSinkBuilder::open_default_sink() else {
                return;
            };
            sink.log_on_drop(false);
            let player = rodio::Player::connect_new(sink.mixer());
            player.append(source);
            player.sleep_until_end();
        });
    if spawned.is_err() {
        AUDIO_PLAYING.store(false, Ordering::Release);
    }
}

// ---------------------------------------------------------------------------
// Mobile/touch menu-bar December pixel diorama (58×15 integer grid)
// ---------------------------------------------------------------------------

pub const STRIP_W: usize = 58;
pub const STRIP_H: usize = 15;

const STRIP_TICK_SECS: f64 = 0.25; // calm 4 fps stepped pixel cadence
const STRIP_IDLE_PAUSE_SECS: f64 = 15.0; // auto-pause repaints when idle so battery stays at 0 fps

const STRIP_BASE: [&[u8; STRIP_W]; STRIP_H] = [
    b"..........................................................",
    b".......Mm...............Y.................................",
    b"......Mm................G.................................",
    b"......m................G1d................................",
    b"......Mm..............GGGd................................",
    b".......Mm............GG2GGd..........h.k..................",
    b"......................GGGdd.........hhhk.........g........",
    b".............g.......G3GGGdd.......hHHhh........gGd.......",
    b"............gGd.....GGGG1GGdd.....hhccchh......gGGdd......",
    b"...........gGGdd.....GGGGGdd.......cwwwc........gGd.......",
    b"............gGd....G2GGGG3Gdd......cwwwc.......gGGdd......",
    b"...........gGGdd........t......rPr.CcccC.........t........",
    b"....SSSSSSSgGGddSSSSSSSStTSSSSSrPrSllllllSSSSSSSStTSS.....",
    b"..SSssssssssssssssssssssssssssssssssssssssssssssssssss.s..",
    b"sszzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz.z....",
];

const STRIP_HILLS: [(usize, usize, usize); 4] = [
    (8, 11, 13),
    (19, 10, 28),
    (30, 11, 34),
    (43, 10, 49),
];

struct StripStar {
    x: usize,
    y: usize,
    phase: u32,
    period: u32,
    tint: [u8; 3],
}

const STRIP_STARS: [StripStar; 4] = [
    StripStar { x: 16, y: 2, phase: 2, period: 16, tint: [0xd9, 0xe7, 0xff] },
    StripStar { x: 31, y: 1, phase: 7, period: 14, tint: [0xff, 0xf0, 0xb8] },
    StripStar { x: 47, y: 2, phase: 11, period: 18, tint: [0xd9, 0xe7, 0xff] },
    StripStar { x: 42, y: 4, phase: 4, period: 20, tint: [0xa8, 0xe6, 0xe2] },
];

#[derive(Clone, Copy)]
struct StripFlake {
    x: i16,
    y: i16,
    phase: u32,
    bright: bool,
    ttl: i16, // < 0 for ambient persistent flakes
}

#[derive(Clone, Copy)]
struct SmokePuff {
    x: i16,
    y: i16,
    age: u8,
}

struct MenuStripState {
    tick: u32,
    last_tick_time: f64,
    last_activity_time: f64,
    initialized: bool,
    dirty: bool,
    ambient: [StripFlake; 6],
    flurry: Vec<StripFlake>,
    smoke: Vec<SmokePuff>,
    rgba: Vec<u8>,
}

impl MenuStripState {
    fn new() -> Self {
        Self {
            tick: 0,
            last_tick_time: 0.0,
            last_activity_time: 0.0,
            initialized: false,
            dirty: true,
            ambient: [
                StripFlake { x: 4, y: 3, phase: 0, bright: false, ttl: -1 },
                StripFlake { x: 14, y: 7, phase: 2, bright: true, ttl: -1 },
                StripFlake { x: 25, y: 0, phase: 4, bright: false, ttl: -1 },
                StripFlake { x: 35, y: 4, phase: 1, bright: true, ttl: -1 },
                StripFlake { x: 45, y: 9, phase: 3, bright: false, ttl: -1 },
                StripFlake { x: 51, y: 1, phase: 5, bright: false, ttl: -1 },
            ],
            flurry: Vec::new(),
            smoke: vec![
                SmokePuff { x: 39, y: 4, age: 0 },
                SmokePuff { x: 40, y: 2, age: 3 },
            ],
            rgba: vec![0u8; STRIP_W * STRIP_H * 4],
        }
    }

    fn spawn_flurry(&mut self, now: f64) {
        self.last_activity_time = now;
        self.dirty = true;
        let max_extra = 24usize.saturating_sub(self.flurry.len());
        let count = 14usize.min(max_extra);
        for _ in 0..count {
            let x = 2 + (next_f32() * 50.0) as i16;
            let y = -((next_f32() * 5.0) as i16);
            let ttl = 14 + (next_f32() * 10.0) as i16;
            self.flurry.push(StripFlake {
                x,
                y,
                phase: 0,
                bright: next_f32() > 0.35,
                ttl,
            });
        }
    }

    fn step(&mut self) {
        self.tick = self.tick.wrapping_add(1);
        let t = self.tick;

        if t % 2 == 0 {
            for f in &mut self.ambient {
                f.y += 1;
                if (t.wrapping_add(f.phase)) % 4 == 0 {
                    f.x += 1;
                }
                if f.y > 12 || f.x >= 54 {
                    f.y = 0;
                    f.x = ((f.x + 17).rem_euclid(51)) + 2;
                }
            }
        }

        self.flurry.retain_mut(|f| {
            f.y += 1;
            if t % 2 == 0 {
                f.x += 1;
            }
            f.ttl -= 1;
            f.y <= 12 && f.x < 54 && f.ttl > 0
        });

        if t % 2 == 0 {
            for p in &mut self.smoke {
                p.age = p.age.saturating_add(1);
                p.y -= 1;
                if p.age % 2 == 1 {
                    p.x += 1;
                }
            }
            self.smoke.retain(|p| p.y >= 0 && p.age <= 5);
            if t % 6 == 0 {
                self.smoke.push(SmokePuff { x: 39, y: 4, age: 0 });
            }
        }
        self.dirty = true;
    }

    fn rasterize(&mut self) {
        self.rgba.fill(0);

        let put = |buf: &mut [u8], x: usize, y: usize, col: [u8; 4]| {
            if x >= STRIP_W || y >= STRIP_H {
                return;
            }
            let idx = (y * STRIP_W + x) * 4;
            if col[3] == 255 || buf[idx + 3] == 0 {
                buf[idx..idx + 4].copy_from_slice(&col);
            } else {
                // Simple straight-alpha over blend for translucent sky/smoke layers.
                let sa = col[3] as u32;
                let da = buf[idx + 3] as u32;
                let inv = 255 - sa;
                let out_a = sa + (da * inv + 127) / 255;
                if out_a > 0 {
                    for c in 0..3 {
                        let num = col[c] as u32 * sa + buf[idx + c] as u32 * da * inv / 255;
                        buf[idx + c] = ((num + out_a / 2) / out_a).min(255) as u8;
                    }
                }
                buf[idx + 3] = out_a.min(255) as u8;
            }
        };

        // 1. Subtle stepped winter twilight tint (translucent, dithered out before right edge).
        for y in 0..12 {
            for x in 0..54 {
                if x > 46 && (x + y) % 2 == 0 {
                    continue;
                }
                if x > 50 && (x + y) % 3 != 0 {
                    continue;
                }
                if y < 4 {
                    put(&mut self.rgba, x, y, [14, 20, 42, 78]);
                } else if y < 8 {
                    let a = if y == 4 && x % 2 == 0 { 78 } else { 44 };
                    put(&mut self.rgba, x, y, [14, 20, 42, a]);
                }
            }
        }

        // 2. Distant blue-slate snow hills behind treeline.
        for &(x1, y_top, x2) in &STRIP_HILLS {
            for y in y_top..12 {
                let shrink = 11 - y;
                let a = x1 + shrink;
                let b = x2.saturating_sub(shrink);
                for x in a..b {
                    put(&mut self.rgba, x, y, [0x2c, 0x34, 0x45, 225]);
                }
            }
        }

        // 3. Quiet twinkling sky stars.
        let t = self.tick;
        for st in &STRIP_STARS {
            let k = (t.wrapping_add(st.phase)) % st.period;
            let col = if k < 2 {
                [st.tint[0], st.tint[1], st.tint[2], 235]
            } else if k < 4 {
                [0x8d, 0x9b, 0xb5, 195]
            } else {
                [0x6b, 0x77, 0x91, 110]
            };
            put(&mut self.rgba, st.x, st.y, col);
        }

        // 4. Rising chimney smoke puffs.
        const SMOKE_ALPHA: [u8; 5] = [145, 105, 68, 38, 18];
        for p in &self.smoke {
            if p.y >= 0 && (p.y as usize) < 5 && p.x >= 0 && (p.x as usize) < STRIP_W {
                let a = SMOKE_ALPHA[(p.age as usize).min(SMOKE_ALPHA.len() - 1)];
                put(&mut self.rgba, p.x as usize, p.y as usize, [0xc8, 0xd6, 0xeb, a]);
            }
        }

        // 5. Base pixel diorama with animated fairy lights + hearth flicker.
        const HEARTH_MAIN: [[u8; 3]; 8] = [
            [0xf5, 0xc7, 0x58],
            [0xf5, 0xc7, 0x58],
            [0xf7, 0xd0, 0x6b],
            [0xf5, 0xc7, 0x58],
            [0xe8, 0xb4, 0x48],
            [0xf5, 0xc7, 0x58],
            [0xfa, 0xd7, 0x7a],
            [0xf5, 0xc7, 0x58],
        ];
        let hearth_main = HEARTH_MAIN[(t as usize) % HEARTH_MAIN.len()];
        let hearth_bright = if t % 4 == 0 { [0xff, 0xf0, 0xb3] } else { [0xff, 0xe2, 0x8a] };
        let spill_col = if t % 4 == 0 { [0xb3, 0xa0, 0x78] } else { [0x9c, 0x8d, 0x6a] };
        let star_col = if t % 6 == 0 { [0xff, 0xf1, 0xa8] } else { [0xff, 0xd9, 0x5e] };
        let light1 = if (t / 4) % 2 == 0 { [0xf0, 0x5b, 0x5b] } else { [0xa8, 0x3b, 0x3b] };
        let light2 = if ((t + 2) / 4) % 2 == 0 { [0xff, 0xd9, 0x5e] } else { [0xb5, 0x92, 0x38] };
        let light3 = if ((t + 3) / 4) % 2 == 0 { [0x63, 0xb3, 0xff] } else { [0x3a, 0x73, 0xb0] };

        for (y, row) in STRIP_BASE.iter().enumerate() {
            for (x, &ch) in row.iter().enumerate() {
                if ch == b'.' {
                    continue;
                }
                let rgb = match ch {
                    b'M' => [0xfa, 0xea, 0xaf],
                    b'm' => [0xd6, 0xbe, 0x7a],
                    b'Y' => star_col,
                    b'G' => [0x3f, 0x96, 0x68],
                    b'g' => [0x2d, 0x70, 0x53],
                    b'd' => [0x1f, 0x4f, 0x3e],
                    b'1' => light1,
                    b'2' => light2,
                    b'3' => light3,
                    b't' => [0x6e, 0x47, 0x36],
                    b'T' => [0x4a, 0x30, 0x26],
                    b'r' => [0xd9, 0x4b, 0x4b],
                    b'P' => [0xff, 0xd4, 0x5c],
                    b'h' => [0xdc, 0xea, 0xff],
                    b'H' => [0xa6, 0xbd, 0xdb],
                    b'k' => [0x8a, 0x47, 0x3e],
                    b'c' => [0x6e, 0x46, 0x3a],
                    b'C' => [0x4f, 0x32, 0x2a],
                    b'w' => {
                        if y == 10 && x == 37 {
                            hearth_bright
                        } else {
                            hearth_main
                        }
                    }
                    b'l' => spill_col,
                    b'S' => [0xc2, 0xd6, 0xf0],
                    b's' => [0x81, 0x97, 0xb8],
                    b'z' => [0x54, 0x65, 0x82],
                    _ => continue,
                };
                put(&mut self.rgba, x, y, [rgb[0], rgb[1], rgb[2], 255]);
            }
        }

        // 6. Stepped falling snow pixels.
        let mut draw_flake = |f: StripFlake| {
            if f.y < 0 || f.y > 11 || f.x < 0 || f.x >= 54 {
                return;
            }
            let (fx, fy) = (f.x as usize, f.y as usize);
            let underneath = STRIP_BASE[fy][fx];
            if matches!(underneath, b'M' | b'm' | b'w' | b'h' | b'Y') {
                return;
            }
            if fx > 49 && !f.bright {
                return;
            }
            let col = if f.bright {
                [0xdb, 0xe8, 0xfa, 235]
            } else {
                [0x90, 0xa4, 0xc2, 195]
            };
            put(&mut self.rgba, fx, fy, col);
        };
        for f in self.ambient {
            draw_flake(f);
        }
        for &f in &self.flurry {
            draw_flake(f);
        }

        self.dirty = false;
    }
}

static MENU_STRIP: OnceLock<Mutex<MenuStripState>> = OnceLock::new();

fn menu_strip_state() -> &'static Mutex<MenuStripState> {
    MENU_STRIP.get_or_init(|| Mutex::new(MenuStripState::new()))
}

fn trigger_strip_flurry(now: f64) {
    if let Ok(mut st) = menu_strip_state().lock() {
        st.spawn_flurry(now);
    }
}

/// Paints the animated 58×15 December winter pixel diorama inside `rect`
/// (intended for the left safe-area strip of the mobile/touch menu bar).
/// Uses a single nearest-filtered 3.4 KB texture and auto-pauses repaints
/// after [`STRIP_IDLE_PAUSE_SECS`] of inactivity so idle battery stays at 0 fps.
pub fn paint_menu_strip(ui: &mut egui::Ui, rect: Rect) -> egui::Response {
    let ctx = ui.ctx();
    let (now, user_active) = ctx.input(|i| (i.time, !i.events.is_empty() || i.pointer.any_down()));
    let snow_running = SNOW_ACTIVE.load(Ordering::Relaxed);

    let mut need_upload = false;
    let mut repaint_after: Option<Duration> = None;

    if let Ok(mut st) = menu_strip_state().lock() {
        if !st.initialized {
            st.initialized = true;
            st.last_tick_time = now;
            st.last_activity_time = now;
            st.dirty = true;
        }
        if user_active || snow_running || !st.flurry.is_empty() {
            st.last_activity_time = now;
        }
        let active = (now - st.last_activity_time) <= STRIP_IDLE_PAUSE_SECS;
        if active {
            if now - st.last_tick_time >= STRIP_TICK_SECS {
                st.step();
                st.last_tick_time = now;
            }
            let remaining = (STRIP_TICK_SECS - (now - st.last_tick_time)).clamp(0.016, STRIP_TICK_SECS);
            repaint_after = Some(Duration::from_secs_f64(remaining));
        }
        if st.dirty {
            st.rasterize();
            need_upload = true;
        }
    }

    let tex_id = egui::Id::new("rustudio-christmas-menu-strip-tex");
    let mut tex = ctx.data_mut(|d| d.get_temp::<TextureHandle>(tex_id));
    if tex.is_none() || need_upload {
        if let Ok(st) = menu_strip_state().lock() {
            let image = ColorImage::from_rgba_unmultiplied([STRIP_W, STRIP_H], &st.rgba);
            if let Some(handle) = tex.as_mut() {
                handle.set(image, TextureOptions::NEAREST);
            } else {
                let handle = ctx.load_texture(
                    "rustudio-christmas-menu-strip",
                    image,
                    TextureOptions::NEAREST,
                );
                ctx.data_mut(|d| d.insert_temp(tex_id, handle.clone()));
                tex = Some(handle);
            }
        }
    }

    if let Some(handle) = tex {
        ui.painter().image(
            handle.id(),
            rect,
            Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(1.0, 1.0)),
            Color32::WHITE,
        );
    }

    if let Some(delay) = repaint_after {
        ctx.request_repaint_after(delay);
    }

    let resp = ui.interact(rect, egui::Id::new("rustudio-christmas-menu-strip-hit"), Sense::click());
    if resp.hovered() {
        ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_strip_rasterizes_and_steps() {
        let mut st = MenuStripState::new();
        st.rasterize();
        let opaque_before = st.rgba.chunks_exact(4).filter(|p| p[3] > 0).count();
        assert!(opaque_before > 200, "expected winter scene pixels, got {opaque_before}");
        let snap = st.rgba.clone();

        st.spawn_flurry(1.0);
        for _ in 0..8 {
            st.step();
        }
        st.rasterize();
        assert_ne!(st.rgba, snap, "stepping should animate snow, smoke, and lights");
    }

    #[test]
    fn embedded_santa_audio_decodes() {
        #[cfg(not(target_arch = "wasm32"))]
        {
            use rodio::Source;
            let dec = decode_santa_audio().expect("embedded christmas-hohoho.ogg should decode");
            assert_eq!(dec.channels().get(), 1);
            assert_eq!(dec.sample_rate().get(), 32_000);
            let mut count = 0usize;
            let mut peak = 0.0f32;
            for s in dec {
                assert!(s.is_finite());
                peak = peak.max(s.abs());
                count += 1;
            }
            assert!(count > 32_000, "clip too short: {count} samples");
            assert!(peak > 0.1, "clip unexpectedly quiet: {peak}");
        }
    }
}
