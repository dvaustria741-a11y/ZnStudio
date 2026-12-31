//! Dedicated per-client worker threads for in-process multi-client Play.
//!
//! Each `LocalClientWorker` creates and permanently owns its own `Game`,
//! `!Send` `mlua::Lua` client VM, `Guest` (`GuestLink::Local`), and
//! `SnapshotSource` on an OS thread (`rustudio-client-N`), communicating with
//! the server (`PlayWorker`) via zero-copy in-process `mpsc` channels and with
//! the main UI thread via non-blocking command/mailbox channels.

use std::collections::HashMap;
use std::io;
use std::sync::{
    mpsc::{self, Receiver, Sender, SyncSender},
    Arc, Condvar, Mutex,
};
use std::thread::{self, JoinHandle};
use rustudio_core::time::{Duration, Instant};

use egui::Rect;
use rbx_dom_weak::types::Ref;
use rustudio_core::log::LogLine;
use rustudio_engine::{
    gui::{GuiBox, GuiEvent},
    runtime::{ext, Side},
};
use rustudio_render::snapshot::{RenderSnapshot, SnapshotSource};

use crate::{
    game::{Game, GameHost, InputFlip},
    keys::PhysicalKeys,
    play::{
        game::{Flash, PlayInput},
        network::{Guest, GuestLink},
        PlayKeyboard,
    },
};

use super::{apply_doc_edits, EditorEdit, PlayView, WorkerHost};

/// Fallback periodic step interval for active client threads (60 Hz) when the
/// main thread is not actively presenting new display frames.
const ACTIVE_CLIENT_STEP: Duration = Duration::from_nanos(16_666_667);
/// Minimum spacing between active display-rate client steps (~333 Hz guard),
/// staying safely below 240 Hz VSync (4.167 ms) so display-paced frames never
/// enter a spurious `recv_timeout` sleep while still preventing unpaced
/// headless benchmarks from spinning Lua at thousands of Hz.
const MIN_DISPLAY_STEP: Duration = Duration::from_nanos(3_000_000);
/// Bounded wait budget on `Main` when joining the focused client thread's
/// in-flight display frame before presenting on high-refresh / unpaced runs.
pub(super) const CLIENT_JOIN_BUDGET: Duration = Duration::from_millis(3);
/// Bounded wait budget on `Main` when paced near 60 Hz (<=75 Hz) and overlapping
/// `Main` UI work with `LocalClientWorker` before rendering the 3D client view.
pub(super) const CLIENT_PACED_JOIN_BUDGET: Duration = Duration::from_millis(5);
/// Extended bounded wait budget on frames carrying fresh local input (key press,
/// jump, mouse look, clicks, scroll) so the response renders on the same display frame.
pub(super) const CLIENT_URGENT_JOIN_BUDGET: Duration = Duration::from_millis(11);
/// Active-presentation recency window: while `Main` is actively advancing
/// `frame_no`, live host packets are delivered cleanly at the top of each
/// display step rather than mid-sleep inside `client_wait`.
const ACTIVE_PRESENT_WINDOW: Duration = Duration::from_millis(50);
/// Budget for receive-only streaming packet draining between client steps.
const STREAM_DRAIN_BUDGET: Duration = Duration::from_millis(4);
/// Short sleep between consecutive receive-only drain passes when a large
/// streaming burst still has unread messages queued.
const STREAM_DRAIN_WAIT: Duration = Duration::from_millis(2);
/// Target step interval for unfocused background multi-window client threads (~30 Hz).
const BG_CLIENT_STEP: Duration = Duration::from_millis(33);
/// Poll interval while waiting for the server's initial `WelcomeDoc`.
const JOIN_POLL: Duration = Duration::from_millis(1);
/// Client step gap threshold (ms) that emits a MicroProfiler stall mark.
const CLIENT_STALL_MS: f64 = 50.0;

/// Advances `next_step_at` by `interval` without drifting ahead of
/// `step_start + interval` after early display/input/host wakes, and without
/// accumulating catch-up debt after a stall.
fn advance_next_step_at(next_step_at: Instant, step_start: Instant, interval: Duration) -> Instant {
    let latest = step_start + interval;
    let target = (next_step_at + interval).min(latest);
    if target < step_start + MIN_DISPLAY_STEP {
        latest
    } else {
        target
    }
}

/// Computes the next step deadline for `run_client_thread`.
///
/// While `Main` is actively presenting display frames (`active_presenting`),
/// wait for the next display frame (up to `last_display_at + ACTIVE_PRESENT_WINDOW`)
/// instead of waking early on `ACTIVE_CLIENT_STEP` (16.667 ms) between 60 Hz
/// VSync frames (~16.76 ms), which would otherwise insert spurious extra steps.
/// Once `Main` stops presenting past `ACTIVE_PRESENT_WINDOW`, `active_presenting`
/// turns false and the worker falls back to `next_step_at` background stepping.
#[allow(clippy::too_many_arguments)]
fn compute_step_deadline(
    joined: bool,
    join_deadline: Instant,
    active: bool,
    active_presenting: bool,
    last_display_at: Option<Instant>,
    urgent: bool,
    has_new_display_frame: bool,
    dirty_live: bool,
    last_step: Instant,
    next_step_at: Instant,
) -> Instant {
    if !joined {
        join_deadline
    } else if active && urgent {
        // Urgent user input (key edge, jump, mouse delta) wakes immediately
        // without waiting out `MIN_DISPLAY_STEP` so high-refresh / unpaced
        // frames never add an extra 3 ms sleep before processing input.
        last_step
    } else if active && has_new_display_frame {
        last_step + MIN_DISPLAY_STEP
    } else if active_presenting {
        last_display_at
            .map(|t| t + ACTIVE_PRESENT_WINDOW)
            .unwrap_or(next_step_at)
    } else if active && dirty_live {
        next_step_at.min(last_step + ACTIVE_CLIENT_STEP)
    } else {
        next_step_at
    }
}

pub(super) struct ClientInitCfg {
    pub viewport_rect: Rect,
    pub native_safe_insets: [f32; 4],
    pub device: Option<crate::device_view::DeviceView>,
    pub input_flip: InputFlip,
    pub controller_on: bool,
    pub keep_game_settings: bool,
    pub multi_window: bool,
    pub default_full_quality: bool,
    pub needs_snapshot: bool,
    pub is_focused: bool,
    pub audible: bool,
    pub avatar: Option<rustudio_engine::avatar::AvatarLook>,
    pub account: crate::account::Account,
    /// What the client starts on while its server loads the place (none: it
    /// waits for the place).
    pub early: Option<crate::play::network::EarlyPlace>,
    pub place_path: Option<std::path::PathBuf>,
}

pub(super) struct ClientInputFrame {
    pub keyboard: PlayKeyboard,
    pub phys: PhysicalKeys,
    pub viewport: Rect,
    pub native_safe_insets: [f32; 4],
    pub device: Option<crate::device_view::DeviceView>,
    pub input_flip: InputFlip,
    pub controller_on: bool,
    pub frame_no: u64,
    pub profile_lua: bool,
    pub events: PlayInput,
    pub gui_events: Vec<GuiEvent>,
    pub gui_layout_delta: rustudio_engine::gui::GuiLayoutDelta,
    pub mouse_delta: glam::Vec2,
    pub mouse_moved: bool,
    pub mouse_move_processed: bool,
    pub mouse_buttons: Vec<(u8, bool, bool)>,
    pub touch_input: Vec<(crate::touch::TouchEvent, bool)>,
    pub wheel: Vec<f32>,
    pub wheel_processed: bool,
    pub menu_open: bool,
    pub menu_events: Vec<bool>,
    pub settings: Vec<String>,
    pub reset: bool,
    pub leave: bool,
    pub key_taps: Vec<(egui::Key, bool)>,
    pub active: bool,
    pub edits: Vec<EditorEdit>,
    pub is_focused: bool,
    pub needs_snapshot: bool,
    pub full_quality: bool,
    pub audible: bool,
}

/// True for interactive GUI events (clicks, presses, wheel scroll, touch,
/// text edits, gamepad selection) and false for passive cursor hover events
/// (`MouseMoved`, `MouseEnter`, `MouseLeave`, `GuiStateChanged`, and
/// button-0 pointer movement `InputBegan`/`InputChanged`/`InputEnded`).
fn is_urgent_gui_event(ev: &GuiEvent) -> bool {
    match ev {
        GuiEvent::GuiStateChanged(_) => false,
        GuiEvent::Fire(_, "MouseMoved" | "MouseEnter" | "MouseLeave", _) => false,
        GuiEvent::Fire(_, "InputBegan" | "InputChanged" | "InputEnded", args) => {
            args.iter().any(|arg| match arg {
                rustudio_engine::gui::GuiArg::Input { button, .. } => *button != 0,
                rustudio_engine::gui::GuiArg::Touch { .. } => true,
                _ => false,
            })
        }
        _ => true,
    }
}

impl ClientInputFrame {
    /// True only when this UI frame carries a fresh user interaction or edit
    /// that warrants waking the client thread ahead of its regular 60 Hz tick
    /// or waiting to join the matching frame on `Main`. Plain ungrabbed cursor
    /// hover (`mouse_moved` with zero locked `mouse_delta` and hover-only
    /// `GuiEvent`s) is intentionally non-urgent so spam-hovering never stalls `Main`.
    pub(super) fn has_urgent_input(&self, prev_phys: &PhysicalKeys) -> bool {
        !self.key_taps.is_empty()
            || self.phys != *prev_phys
            || !self.events.clicks.is_empty()
            || !self.events.ray_clicks.is_empty()
            || !self.events.buttons.is_empty()
            || self.gui_events.iter().any(is_urgent_gui_event)
            || !self.mouse_buttons.is_empty()
            || !self.touch_input.is_empty()
            || !self.wheel.is_empty()
            || self.mouse_delta != glam::Vec2::ZERO
            || !self.menu_events.is_empty()
            || !self.settings.is_empty()
            || self.reset
            || self.leave
            || !self.edits.is_empty()
    }
}

pub(super) enum ClientCmd {
    Input(Box<ClientInputFrame>),
    SetMode {
        frame_no: u64,
        needs_snapshot: bool,
        is_focused: bool,
        full_quality: bool,
        audible: bool,
        profile_lua: bool,
    },
    /// Coalesced event-driven wake from `PeerLink::Local` when a new `HostMsg` arrives.
    Wake,
    Edits(Vec<EditorEdit>),
    EvalLuau {
        code: String,
        identity: u8,
        reply: SyncSender<Option<String>>,
    },
    /// Runs on the client's own game (`Game::on_local_client`).
    Run(Box<dyn FnOnce(&mut Game) + Send>),
    ResetSnapshot {
        reply: SyncSender<Option<ClientPublishedFrame>>,
    },
    TakeLuaProfile {
        reply: SyncSender<Vec<(String, f64, u64)>>,
    },
    TakeApiProfile {
        reply: SyncSender<Vec<(String, f64, u64)>>,
    },
    Shutdown,
    #[cfg(test)]
    Panic,
}

pub(super) struct ClientPublishedFrame {
    pub client_id: u64,
    pub name: String,
    pub snapshot: Option<RenderSnapshot>,
    pub styled: rustudio_engine::gui::StyledSnapshot,
    pub view: PlayView,
    pub mouse_behavior: u32,
    pub mouse_icon: bool,
    pub camera_scriptable: bool,
    pub cursor_image: Option<String>,
    pub clickable: bool,
    pub kicked: Option<String>,
    pub core_scripts_active: bool,
    pub chat_on: bool,
    pub topbar_inset: Option<rustudio_engine::ltypes::LRect>,
    pub flashes: Vec<Flash>,
    pub has_character: bool,
    pub leave_requested: bool,
    pub tb_ack_seq: u64,
}

/// Maximum queued delta snapshots waiting for the UI thread; once full, the
/// client thread keeps simulating at full rate and defers the next snapshot
/// capture until the UI thread drains (so deltas are never dropped out of order).
const MAX_QUEUED_CLIENT_SNAPSHOTS: usize = 4;

#[derive(Default)]
pub(super) struct ClientMailbox {
    /// Ordered client frames awaiting application on the UI thread (deltas must
    /// be applied in order; a `Replace` snapshot supersedes any queued deltas).
    pub frames: Vec<ClientPublishedFrame>,
    pub log: Vec<LogLine>,
    pub scopes: Vec<(&'static str, f64, u64)>,
    pub terrain_lod: Vec<rustudio_core::terrain::LodMesh>,
    pub joined: bool,
    pub disconnected: Option<String>,
    /// The session is over and its last log lines are in `log`.
    has_ended: bool,
    /// How the client ended when nobody asked it to ("crashed (…)"), until
    /// `take_failure`.
    failure: Option<String>,
    /// Highest display `frame_no` whose step has finished publishing.
    pub published_frame: u64,
    /// Wall duration (seconds) of the client thread's most recent step.
    pub last_step_secs: f32,
}

#[derive(Default)]
struct JoinTracker {
    last_sent_frame: u64,
    last_sent_urgent: bool,
    last_sent_at: Option<Instant>,
    frame_period_ema: f32,
    frame_jitter_ema: f32,
    period_samples: u32,
    overrunning: bool,
    step_secs_ema: f32,
    last_observed_published_frame: u64,
}

impl JoinTracker {
    /// Minimum overrun enter threshold (8 ms, suited for 120+ Hz / unpaced displays).
    const OVERRUN_ENTER_MIN_SECS: f32 = 0.008;
    /// Maximum overrun enter threshold (13 ms, suited for steady 60 Hz VSync displays
    /// where client steps of 8–11 ms still fit cleanly inside a 16.67 ms budget).
    const OVERRUN_ENTER_MAX_SECS: f32 = 0.013;
    /// Bounded ~60 Hz VSync cadence band (~54–64.5 Hz) and maximum jitter (2.5 ms).
    /// Requiring both a tight band around 16.67 ms and low frame-to-frame jitter
    /// prevents CPU-bound 73 FPS (13.7 ms), stalled 35 FPS (28.5 ms), or erratic
    /// unpaced frames from being misclassified as 60 Hz VSync pacing.
    const PACED_MIN_PERIOD_SECS: f32 = 1.0 / 64.5;
    const PACED_MAX_PERIOD_SECS: f32 = 1.0 / 54.0;
    const PACED_MAX_JITTER_SECS: f32 = 0.0025;
    const PACED_MIN_SAMPLES: u32 = 4;

    fn overrun_enter_secs(&self) -> f32 {
        if self.frame_period_ema <= 0.0 {
            0.012
        } else if self.is_paced_display() {
            (self.frame_period_ema * 0.72).clamp(Self::OVERRUN_ENTER_MIN_SECS, Self::OVERRUN_ENTER_MAX_SECS)
        } else {
            Self::OVERRUN_ENTER_MIN_SECS
        }
    }

    fn overrun_resume_secs(&self) -> f32 {
        self.overrun_enter_secs() * 0.80
    }

    fn is_paced_display(&self) -> bool {
        self.period_samples >= Self::PACED_MIN_SAMPLES
            && self.frame_period_ema >= Self::PACED_MIN_PERIOD_SECS
            && self.frame_period_ema <= Self::PACED_MAX_PERIOD_SECS
            && self.frame_jitter_ema <= Self::PACED_MAX_JITTER_SECS
    }

    #[cfg(test)]
    fn note_sent(&mut self, frame_no: u64) {
        self.note_sent_at(frame_no, false, Instant::now());
    }

    fn note_sent_at(&mut self, frame_no: u64, urgent: bool, now: Instant) {
        if let Some(prev) = self.last_sent_at {
            let dt = now.saturating_duration_since(prev).as_secs_f32();
            if (0.002..=0.050).contains(&dt) {
                if self.frame_period_ema == 0.0 {
                    self.frame_period_ema = dt;
                    self.frame_jitter_ema = 0.0;
                } else {
                    let jitter = (dt - self.frame_period_ema).abs();
                    self.frame_period_ema = self.frame_period_ema * 0.85 + dt * 0.15;
                    self.frame_jitter_ema = self.frame_jitter_ema * 0.85 + jitter * 0.15;
                }
                self.period_samples = self.period_samples.saturating_add(1);
            }
        }
        self.last_sent_at = Some(now);
        if frame_no > self.last_sent_frame {
            self.last_sent_frame = frame_no;
            self.last_sent_urgent = urgent;
        } else if frame_no == self.last_sent_frame {
            self.last_sent_urgent |= urgent;
        }
    }

    fn join_budget(&self, allow_join: bool) -> Duration {
        if !allow_join {
            return Duration::ZERO;
        }
        let paced = self.is_paced_display();
        if self.last_sent_urgent {
            if paced {
                CLIENT_URGENT_JOIN_BUDGET
            } else {
                CLIENT_PACED_JOIN_BUDGET
            }
        } else if paced {
            CLIENT_PACED_JOIN_BUDGET
        } else {
            CLIENT_JOIN_BUDGET
        }
    }

    fn drain(
        &mut self,
        mailbox: &Mutex<ClientMailbox>,
        ready: &Condvar,
        wait_budget: Duration,
    ) -> Option<(
        Vec<ClientPublishedFrame>,
        Vec<LogLine>,
        Vec<(&'static str, f64, u64)>,
        Vec<rustudio_core::terrain::LodMesh>,
    )> {
        let mut mb = mailbox.lock().ok()?;
        let budget_secs = wait_budget.as_secs_f32();
        let enter_secs = self.overrun_enter_secs();
        // Only wait for an urgent target frame when the worker's step time
        // actually fits inside the join budget; never block `Main` for a
        // guaranteed timeout when `client_step` averages 12–15 ms.
        let step_fits_budget = self.step_secs_ema <= 0.0 || self.step_secs_ema < budget_secs;
        let urgent_override =
            self.last_sent_urgent && self.step_secs_ema < budget_secs.min(enter_secs);
        let wait_for_urgent = self.last_sent_urgent && !self.overrunning && step_fits_budget;
        let need_target_frame = mb.frames.is_empty() || wait_for_urgent;
        let should_wait = !wait_budget.is_zero()
            && mb.joined
            && mb.disconnected.is_none()
            && need_target_frame
            && (!self.overrunning || urgent_override)
            && self.last_sent_frame > 0
            && mb.published_frame < self.last_sent_frame;
        if should_wait {
            let deadline = Instant::now() + wait_budget;
            while (mb.frames.is_empty() || wait_for_urgent)
                && mb.disconnected.is_none()
                && mb.published_frame < self.last_sent_frame
            {
                let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                    self.overrunning = true;
                    break;
                };
                let (guard, timeout) = match ready.wait_timeout(mb, rem) {
                    Ok(pair) => pair,
                    Err(poison) => poison.into_inner(),
                };
                mb = guard;
                if timeout.timed_out() {
                    if mb.published_frame < self.last_sent_frame {
                        self.overrunning = true;
                    }
                    break;
                }
            }
        }
        let observed_new_step = mb.published_frame > self.last_observed_published_frame
            || (!mb.frames.is_empty() && self.step_secs_ema == 0.0);
        if mb.published_frame > self.last_observed_published_frame {
            self.last_observed_published_frame = mb.published_frame;
        }
        if mb.last_step_secs > 0.0 && observed_new_step {
            self.step_secs_ema = if self.step_secs_ema == 0.0 {
                mb.last_step_secs
            } else {
                self.step_secs_ema * 0.8 + mb.last_step_secs * 0.2
            };
            let enter = self.overrun_enter_secs();
            let resume = self.overrun_resume_secs();
            if self.step_secs_ema > enter {
                self.overrunning = true;
            } else if self.overrunning
                && mb.published_frame >= self.last_sent_frame
                && self.step_secs_ema < resume
            {
                self.overrunning = false;
            }
        }
        if mb.published_frame >= self.last_sent_frame {
            self.last_sent_urgent = false;
        }
        Some((
            std::mem::take(&mut mb.frames),
            std::mem::take(&mut mb.log),
            std::mem::take(&mut mb.scopes),
            std::mem::take(&mut mb.terrain_lod),
        ))
    }
}

pub(super) struct LocalClientWorker {
    pub client_id: u64,
    pub name: String,
    cmd_tx: Option<Sender<ClientCmd>>,
    pub mailbox: Arc<Mutex<ClientMailbox>>,
    mailbox_ready: Arc<Condvar>,
    join_tracker: JoinTracker,
    thread: Option<JoinHandle<()>>,
}

struct PendingClientInput {
    keyboard: PlayKeyboard,
    carried_taps: (bool, bool),
    has_unconsumed_phys: bool,
    is_focused: bool,
    needs_snapshot: bool,
    full_quality: bool,
    audible: bool,
    multi_window: bool,
    queued_edits: Vec<EditorEdit>,
    /// Preserves a Leave request arriving before the client finishes joining
    /// so `apply_frame` never drops it while `game.play` is still `None`.
    pending_leave: bool,
    /// The place is there: until then there is nothing to edit, run on,
    /// show or leave, though an early client's session runs.
    is_joined: bool,
}

impl PendingClientInput {
    fn active(&self) -> bool {
        self.is_focused || self.full_quality || (!self.multi_window && self.needs_snapshot)
    }

    fn new(cfg: &ClientInitCfg) -> Self {
        Self {
            keyboard: PlayKeyboard::unfocused(),
            carried_taps: (false, false),
            has_unconsumed_phys: false,
            is_focused: cfg.is_focused,
            needs_snapshot: cfg.needs_snapshot,
            full_quality: cfg.default_full_quality,
            audible: cfg.audible,
            multi_window: cfg.multi_window,
            queued_edits: Vec::new(),
            pending_leave: false,
            is_joined: false,
        }
    }

    fn sync_audio(&self, game: &mut Game) {
        if let Some(s) = game.play.as_mut() {
            if s.guest_audible_override != Some(self.audible) {
                s.guest_audible_override = Some(self.audible);
                game.sync_audio_mutes();
            }
        }
    }

    fn apply_frame(&mut self, game: &mut Game, frame: ClientInputFrame) {
        rustudio_core::bench::set_lua_profiling(frame.profile_lua);
        self.is_focused = frame.is_focused;
        self.needs_snapshot = frame.needs_snapshot;
        self.full_quality = frame.full_quality;
        self.audible = frame.audible;
        self.sync_audio(game);
        let taps = frame.keyboard.taps();
        self.carried_taps.0 |= taps.0;
        self.carried_taps.1 |= taps.1;
        self.keyboard = frame.keyboard;
        // If multiple UI input frames coalesce before one client step, preserve
        // any key pressed in an earlier unconsumed frame and released in this one
        // as a key tap so short Space jumps are never dropped.
        if self.has_unconsumed_phys {
            if let Some(s) = game.play.as_mut() {
                for k in game.phys.iter() {
                    if !frame.phys.down(k) {
                        s.game.key_taps.push((k, false));
                    }
                }
            }
        }
        game.phys = frame.phys;
        self.has_unconsumed_phys = true;
        if frame.viewport != Rect::NOTHING {
            game.viewport_rect = frame.viewport;
        }
        game.native_safe_insets = frame.native_safe_insets;
        game.device = frame.device;
        game.input_flip = frame.input_flip;
        game.controller_on = frame.controller_on;
        game.frame_no = frame.frame_no;
        if !frame.edits.is_empty() {
            self.queued_edits.extend(frame.edits);
        }
        self.pending_leave |= frame.leave;
        if let Some(s) = game.play.as_mut() {
            if let Some(w) = s.client.as_mut().and_then(|c| c.world.as_mut()) {
                if frame.viewport != Rect::NOTHING {
                    w.input.view_size = [frame.viewport.width(), frame.viewport.height()];
                }
            }
            let pointer = frame.events.pointer.map(|p| game.resolve_play_pointer(p));
            let ray_clicks = frame
                .events
                .ray_clicks
                .into_iter()
                .filter_map(|(p, btn)| game.resolve_play_pointer(p).click.map(|(r, at)| (r, at, btn)))
                .collect::<Vec<_>>();
            let s = game.play.as_mut().unwrap();
            let p = &mut s.game;
            if pointer.is_some() {
                p.input.pointer = pointer;
            }
            p.input.clicks.extend(frame.events.clicks);
            p.input.clicks.extend(ray_clicks);
            p.input.buttons.extend(frame.events.buttons);
            p.input.chat.extend(frame.events.chat);
            p.input.slots.extend(frame.events.slots);
            p.input.slot_moves.extend(frame.events.slot_moves);
            p.input.drop_tool |= frame.events.drop_tool;
            p.gui_events.extend(frame.gui_events);
            if !frame.gui_layout_delta.is_empty() {
                p.gui_layout_delta.merge(frame.gui_layout_delta);
            }
            s.mouse_delta += frame.mouse_delta;
            s.mouse_moved |= frame.mouse_moved;
            s.mouse_move_processed |= frame.mouse_move_processed;
            p.uis_mouse.extend(frame.mouse_buttons);
            p.touch_input.extend(frame.touch_input);
            s.wheel.extend(frame.wheel);
            s.wheel_processed |= frame.wheel_processed;
            p.menu_open = frame.menu_open;
            p.menu_events.extend(frame.menu_events);
            p.menu.lua.extend(frame.settings);
            p.reset_request |= frame.reset;
            p.leave_request |= std::mem::take(&mut self.pending_leave);
            p.key_taps.extend(frame.key_taps);
            if frame.active {
                p.last_activity = s.time;
            }
        }
    }

    fn take_keyboard(&mut self) -> PlayKeyboard {
        self.has_unconsumed_phys = false;
        let mut kb = std::mem::replace(&mut self.keyboard, PlayKeyboard::unfocused());
        // Preserve held state by keeping a copy of non-edge flags for subsequent
        // frames until the next UI Input arrives.
        let mut next = PlayKeyboard::unfocused();
        next.copy_held_from(&kb);
        self.keyboard = next;
        kb.add_taps(std::mem::take(&mut self.carried_taps));
        kb
    }
}

fn capture_client_frame(
    game: &mut Game,
    source: &mut SnapshotSource,
    client_id: u64,
    name: &str,
    capture_snapshot: bool,
) -> Option<ClientPublishedFrame> {
    game.play.as_ref()?;
    let (chat_on, topbar_inset) = game.play_topbar();
    let (backpack_on, emotes_on, settings, reset_off) = game
        .with_play_side(Side::Client, |rt, _, _| {
            let (backpack_on, emotes_on) = rt.world_mut().map_or((true, true), |w| {
                (!w.core_gui_off.contains("Backpack"), !w.core_gui_off.contains("EmotesMenu"))
            });
            let settings = crate::play::game::game_menu::user_game_settings(&rt.lua);
            let reset_off = ext::reset_button(&rt.lua) == ext::ResetButton::Off;
            (backpack_on, emotes_on, settings, reset_off)
        })
        .unwrap_or((true, true, None, false));
    let status = game.play_status().unwrap_or_default();
    let has_character = game.play_has_character();
    let hotbar = game.play_hotbar();
    let s = game.play.as_ref()?;
    let view = PlayView {
        has_character,
        skip: Default::default(),
        chat_on,
        topbar_inset,
        backpack_on,
        emotes_on,
        hotbar,
        status,
        settings,
        reset_off,
        // Guest clients do not own server simulation physics; keep `None` so
        // applying a parallel client frame never overwrites the server's count.
        sim_steps: None,
    };
    let mouse_behavior = s.mouse_behavior;
    let mouse_icon = s.mouse_icon;
    let camera_scriptable = s.camera_scriptable;
    let cursor_image = s.cursor_image.clone();
    let clickable = s.game.clickable;
    let kicked = s.game.kicked.clone();
    let core_scripts_active = s.game.core_scripts_active;
    let flashes = s.game.flashes.clone();
    let tb_ack_seq = s.game.tb_ack_seq;
    let leave_requested = s.game.leave_request
        || s.client
            .as_ref()
            .and_then(|c| c.world.as_ref())
            .is_some_and(|w| w.shutdown_requested);
    let (snapshot, styled) = if capture_snapshot {
        let snap = source.capture(&mut game.doc, &game.cam);
        let styled = rustudio_engine::gui::capture_styled_snapshot(snap.source_document_id());
        (Some(snap), styled)
    } else {
        (None, rustudio_engine::gui::StyledSnapshot::default())
    };
    Some(ClientPublishedFrame {
        client_id,
        name: name.to_string(),
        snapshot,
        styled,
        view,
        mouse_behavior,
        mouse_icon,
        camera_scriptable,
        cursor_image,
        clickable,
        kicked,
        core_scripts_active,
        chat_on,
        topbar_inset,
        flashes,
        has_character,
        leave_requested,
        tb_ack_seq,
    })
}

impl LocalClientWorker {
    pub(super) fn spawn(
        client_id: u64,
        name: String,
        guest_link: GuestLink,
        hooks: Box<dyn GameHost + Send>,
        cfg: ClientInitCfg,
    ) -> io::Result<Self> {
        let (cmd_tx, cmd_rx) = mpsc::channel::<ClientCmd>();
        let wake = guest_link.wake_handle();
        if let Some(w) = wake.as_ref() {
            let wake_tx = cmd_tx.clone();
            w.bind(move || {
                let _ = wake_tx.send(ClientCmd::Wake);
            });
        }
        let mailbox = Arc::new(Mutex::new(ClientMailbox::default()));
        let mailbox_ready = Arc::new(Condvar::new());
        let mb = Arc::clone(&mailbox);
        let ready = Arc::clone(&mailbox_ready);
        let thread_name = format!("rustudio-client-{client_id}");
        let cname = name.clone();
        let thread = thread::Builder::new()
            .name(thread_name)
            .stack_size(8 * 1024 * 1024)
            .spawn(move || {
                let (end, ended) = (Arc::clone(&mb), Arc::clone(&ready));
                let run = move || run_client_thread(client_id, cname, guest_link, wake, hooks, cfg, cmd_rx, mb, ready);
                let Err(panic) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(run)) else { return };
                let what = panic
                    .downcast_ref::<String>()
                    .map(String::as_str)
                    .or_else(|| panic.downcast_ref::<&str>().copied())
                    .unwrap_or("no message");
                let reports = rustudio_core::crash::dir();
                let mut mb = end.lock().unwrap_or_else(|e| e.into_inner());
                mb.failure = Some(format!("crashed ({what}; the report is in {})", reports.display()));
                mb.disconnected = Some("crashed".into());
                mb.has_ended = true;
                ended.notify_all();
            })?;
        Ok(Self {
            client_id,
            name,
            cmd_tx: Some(cmd_tx),
            mailbox,
            mailbox_ready,
            join_tracker: JoinTracker::default(),
            thread: Some(thread),
        })
    }

    pub(super) fn send(&self, cmd: ClientCmd) {
        if let Some(tx) = &self.cmd_tx {
            let _ = tx.send(cmd);
        }
    }

    /// How the client ended by itself, told once.
    pub(super) fn take_failure(&self) -> Option<String> {
        self.mailbox.lock().unwrap_or_else(|e| e.into_inner()).failure.take()
    }

    pub(super) fn note_sent_frame(&mut self, frame_no: u64, urgent: bool) {
        self.join_tracker.note_sent_at(frame_no, urgent, Instant::now());
    }

    pub(super) fn join_budget(&self, allow_join: bool) -> Duration {
        self.join_tracker.join_budget(allow_join)
    }

    pub(super) fn drain_for_display(
        &mut self,
        wait_budget: Duration,
    ) -> Option<(
        Vec<ClientPublishedFrame>,
        Vec<LogLine>,
        Vec<(&'static str, f64, u64)>,
        Vec<rustudio_core::terrain::LodMesh>,
    )> {
        self.join_tracker.drain(&self.mailbox, &self.mailbox_ready, wait_budget)
    }

    pub(super) fn eval_luau(&self, code: String, identity: u8) -> Option<String> {
        let tx = self.cmd_tx.as_ref()?;
        let (reply, rx) = mpsc::sync_channel(1);
        tx.send(ClientCmd::EvalLuau { code, identity, reply }).ok()?;
        rx.recv().ok().flatten()
    }

    /// Runs `f` on this client's game and waits for its answer: None when the
    /// client has not joined yet or is gone.
    pub(super) fn run<R: Send + 'static>(&self, f: impl FnOnce(&mut Game) -> R + Send + 'static) -> Option<R> {
        let tx = self.cmd_tx.as_ref()?;
        let (reply, rx) = mpsc::sync_channel(1);
        tx.send(ClientCmd::Run(Box::new(move |game| {
            let _ = reply.send(f(game));
        })))
        .ok()?;
        rx.recv().ok()
    }

    pub(super) fn reset_and_capture(&self) -> Option<ClientPublishedFrame> {
        let tx = self.cmd_tx.as_ref()?;
        let (reply, rx) = mpsc::sync_channel(1);
        tx.send(ClientCmd::ResetSnapshot { reply }).ok()?;
        rx.recv().ok().flatten()
    }

    pub(super) fn take_lua_profile(&self) -> Vec<(String, f64, u64)> {
        let Some(tx) = &self.cmd_tx else { return Vec::new() };
        let (reply, rx) = mpsc::sync_channel(1);
        if tx.send(ClientCmd::TakeLuaProfile { reply }).is_err() {
            return Vec::new();
        }
        rx.recv().unwrap_or_default()
    }

    pub(super) fn take_api_profile(&self) -> Vec<(String, f64, u64)> {
        let Some(tx) = &self.cmd_tx else { return Vec::new() };
        let (reply, rx) = mpsc::sync_channel(1);
        if tx.send(ClientCmd::TakeApiProfile { reply }).is_err() {
            return Vec::new();
        }
        rx.recv().unwrap_or_default()
    }

    /// Signals the client thread to exit without blocking yet (so multiple
    /// client threads can shut down concurrently before `join`).
    pub(super) fn signal_shutdown(&mut self) {
        if let Some(tx) = self.cmd_tx.take() {
            let _ = tx.send(ClientCmd::Shutdown);
        }
    }

    /// Waits until the client has ended its session and takes its final logs.
    /// The thread goes on alone to free its DataModel and VM, which takes
    /// longer than all the rest and nobody waits for. So does one that has
    /// not joined: no script of the place ran there, and its CoreScripts may
    /// still be in their first run, most of a second in one go.
    pub(super) fn join(mut self) -> Vec<LogLine> {
        self.signal_shutdown();
        let Some(thread) = self.thread.take() else { return Vec::new() };
        let mut mailbox = self.mailbox.lock().unwrap_or_else(|e| e.into_inner());
        while mailbox.joined && !mailbox.has_ended && !thread.is_finished() {
            let wait = self.mailbox_ready.wait_timeout(mailbox, rustudio_core::mech::CLIENT_END_CHECK);
            mailbox = wait.unwrap_or_else(|e| e.into_inner()).0;
        }
        std::mem::take(&mut mailbox.log)
    }
}

impl Drop for LocalClientWorker {
    fn drop(&mut self) {
        self.signal_shutdown();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn run_client_thread(
    client_id: u64,
    name: String,
    guest_link: GuestLink,
    wake: Option<Arc<crate::play::network::LocalWake>>,
    hooks: Box<dyn GameHost + Send>,
    cfg: ClientInitCfg,
    cmd_rx: Receiver<ClientCmd>,
    mailbox: Arc<Mutex<ClientMailbox>>,
    mailbox_ready: Arc<Condvar>,
) {
    let mut game = Game::new(None);
    game.is_play_worker_game = true;
    game.doc.path = cfg.place_path.clone();
    game.viewport_rect = cfg.viewport_rect;
    game.native_safe_insets = cfg.native_safe_insets;
    game.device = cfg.device.clone();
    game.input_flip = cfg.input_flip;
    game.controller_on = cfg.controller_on;
    game.keep_game_settings = cfg.keep_game_settings;

    let mut host = WorkerHost {
        hooks,
        end_test: None,
        local_peers: Vec::new(),
        auto_step: None,
        host_wake_flag: None,
        wake_tx: None,
    };
    let mut guest = Guest::new_local(guest_link, name.clone(), cfg.avatar.clone());
    let mut source = SnapshotSource::default();
    let mut pending = PendingClientInput::new(&cfg);
    game.account = cfg.account;
    game.assets.set_client(game.account.shared_client());
    let mut joined = false;
    if let Some(place) = cfg.early {
        guest.start_early(&mut game, place);
    }
    let mut last_step = Instant::now();
    let mut next_step_at = last_step;
    let mut last_display_at: Option<Instant> = None;
    let mut last_publish_at: Option<Instant> = None;
    let mut is_playable = false;
    rustudio_core::load_trace::mark("session: client thread ready");

    'outer: loop {
        let trace = super::stall_trace::enabled();
        let wait_start = trace.then(Instant::now);
        let mut cmds_drained = 0u32;
        // Coalesce display requests until the next allowed step. Host traffic
        // can shorten the background deadline on focus gain, but must not
        // insert a second Lua frame between two regular display requests.
        let last_display = game.frame_no;
        let mut urgent = false;
        let mut dirty_live = false;
        let join_deadline = if guest.is_starting_early() { last_step + rustudio_core::mech::EARLY_CLIENT_STEP } else { Instant::now() + JOIN_POLL };
        loop {
            let now = Instant::now();
            let active_presenting = joined
                && pending.active()
                && last_display_at.is_some_and(|t| now.saturating_duration_since(t) < ACTIVE_PRESENT_WINDOW);
            let deadline = compute_step_deadline(
                joined,
                join_deadline,
                pending.active(),
                active_presenting,
                last_display_at,
                urgent,
                game.frame_no != last_display,
                dirty_live,
                last_step,
                next_step_at,
            );
            if now >= deadline {
                break;
            }
            // After acknowledging a wake, always check the queue before
            // sleeping: a producer may have coalesced another packet with it.
            let mut wait = deadline.duration_since(now);
            if guest.has_pending_messages() {
                if !joined {
                    break;
                }
                if !active_presenting {
                    wait = wait.min(STREAM_DRAIN_WAIT);
                }
            }
            let received = {
                let _wait = rustudio_core::profiler::scope("client_wait", rustudio_core::profiler::Cat::Script);
                cmd_rx.recv_timeout(wait)
            };
            match received {
                Ok(ClientCmd::Wake) => {
                    cmds_drained += 1;
                    if let Some(w) = wake.as_ref() {
                        w.clear();
                    }
                }
                Ok(cmd) => {
                    cmds_drained += 1;
                    let prev_frame = game.frame_no;
                    if let ClientCmd::Input(frame) = &cmd {
                        urgent |= frame.has_urgent_input(&game.phys);
                    }
                    if handle_cmd(cmd, &mut game, &mut source, &mut pending, &mailbox, wake.as_deref(), client_id, &name) {
                        break 'outer;
                    }
                    if game.frame_no != prev_frame {
                        last_display_at = Some(Instant::now());
                    }
                    continue;
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break 'outer,
            }
            if !joined || Instant::now() >= deadline {
                break;
            }
            // Active display-paced clients step every 4–16 ms, so deliver host
            // updates cleanly at the top of `tick_with_keyboard_inner` instead
            // of running Lua dispatch mid-sleep inside `client_wait`.
            if !active_presenting && guest.has_pending_messages() {
                let budget = STREAM_DRAIN_BUDGET.min(deadline.saturating_duration_since(Instant::now()));
                match guest.drain_pending_messages(&mut game, &mut host, budget) {
                    Ok(live) => dirty_live |= live,
                    Err(err) => {
                        note_broken_link(&mut game, &mailbox, &name, err);
                        mailbox_ready.notify_all();
                        break 'outer;
                    }
                }
            }
        }
        let wait_ms = wait_start.map_or(0.0, |t| t.elapsed().as_secs_f64() * 1000.0);
        let cmd_drain_start = trace.then(Instant::now);
        // Drain any remaining queued commands before stepping. Each `ClientCmd::Wake`
        // clears `LocalWake::pending` inside `handle_cmd` so a concurrent `notify()`
        // during the drain can never leave `pending == true` with an empty queue.
        let before_drain_frame = game.frame_no;
        let (stopped, extra_cmds) = drain_queued_cmds(
            cmd_rx.try_iter().take(64),
            &mut game,
            &mut source,
            &mut pending,
            &mailbox,
            wake.as_deref(),
            client_id,
            &name,
        );
        cmds_drained += extra_cmds;
        if stopped {
            break 'outer;
        }
        if game.frame_no != before_drain_frame {
            last_display_at = Some(Instant::now());
        }
        // Apply any deferred Explorer edits once joined.
        if joined && !pending.queued_edits.is_empty() {
            let edits = std::mem::take(&mut pending.queued_edits);
            game.with_play_side(Side::Client, |rt, _, _| apply_doc_edits(rt, edits));
        }
        let cmd_drain_ms = cmd_drain_start.map_or(0.0, |t| t.elapsed().as_secs_f64() * 1000.0);

        let step_start = Instant::now();
        let raw_gap_ms = step_start.duration_since(last_step).as_secs_f64() * 1000.0;
        let dt = step_start
            .duration_since(last_step)
            .as_secs_f32()
            .clamp(1.0 / 360.0, rustudio_core::mech::MAX_FRAME_DT);
        last_step = step_start;

        if joined {
            if rustudio_core::profiler::active() {
                use rustudio_core::profiler::{counter_unit, mark, Cat, Unit};
                counter_unit("Client step gap", Cat::Script, Unit::Ms, raw_gap_ms);
                if raw_gap_ms >= CLIENT_STALL_MS {
                    mark("client_step_stall", Cat::Script);
                }
            }
            if raw_gap_ms >= CLIENT_STALL_MS {
                rustudio_core::bench::add("client_step_stalls", raw_gap_ms, 1);
            }
        }

        let kb = pending.take_keyboard();
        let had_play = game.play.is_some();
        let mut poll_assets_ms = 0.0f64;
        let mut tick_ms = 0.0f64;
        let step_result = {
            let _scope = rustudio_core::bench::scope("client_step");
            let t_poll = trace.then(Instant::now);
            game.poll_assets();
            if let Some(t) = t_poll {
                poll_assets_ms = t.elapsed().as_secs_f64() * 1000.0;
            }
            let t_tick = trace.then(Instant::now);
            let res = guest.tick_with_keyboard(&mut game, &mut host, &kb, dt, pending.is_focused);
            if let Some(t) = t_tick {
                tick_ms = t.elapsed().as_secs_f64() * 1000.0;
            }
            res
        };
        match step_result {
            Ok(is_joined) => {
                if is_joined && !joined {
                    rustudio_core::load_trace::mark("session: client joined");
                    joined = true;
                    pending.is_joined = true;
                    pending.sync_audio(&mut game);
                    game.sync_view_size();
                }
                if joined {
                    game.own_tables(rustudio_core::mech::OWN_TABLE_AFTER_S[2]);
                }
                if joined && pending.pending_leave {
                    if let Some(s) = game.play.as_mut() {
                        s.game.leave_request = true;
                        pending.pending_leave = false;
                    }
                }
                if joined {
                    let t_cap = trace.then(Instant::now);
                    let queue_has_room = mailbox
                        .lock()
                        .map(|mb| mb.frames.len() < MAX_QUEUED_CLIENT_SNAPSHOTS)
                        .unwrap_or(false);
                    let want_snap = (pending.needs_snapshot || !source.has_captured()) && queue_has_room;
                    let left_session = had_play && game.play.is_none();
                    let frame = {
                        let _cap = rustudio_core::bench::scope("client_capture");
                        capture_client_frame(&mut game, &mut source, client_id, &name, want_snap)
                            .or_else(|| {
                                left_session.then(|| ClientPublishedFrame {
                                    client_id,
                                    name: name.clone(),
                                    snapshot: None,
                                    styled: Default::default(),
                                    view: PlayView {
                                        has_character: false,
                                        skip: Default::default(),
                                        chat_on: true,
                                        topbar_inset: None,
                                        backpack_on: true,
                                        emotes_on: true,
                                        hotbar: Default::default(),
                                        status: Default::default(),
                                        settings: None,
                                        reset_off: false,
                                        sim_steps: None,
                                    },
                                    mouse_behavior: 0,
                                    mouse_icon: true,
                                    camera_scriptable: false,
                                    cursor_image: None,
                                    clickable: false,
                                    kicked: None,
                                    core_scripts_active: false,
                                    chat_on: true,
                                    topbar_inset: None,
                                    flashes: Vec::new(),
                                    has_character: false,
                                    leave_requested: true,
                                    tb_ack_seq: 0,
                                })
                            })
                    };
                    let capture_ms = t_cap.map_or(0.0, |t| t.elapsed().as_secs_f64() * 1000.0);
                    if !is_playable && rustudio_core::load_trace::on() && guest.is_playable(&game) {
                        is_playable = true;
                        rustudio_core::load_trace::mark("session: client plays its character");
                    }
                    let log = std::mem::take(&mut game.log);
                    let scopes = rustudio_core::bench::take_sections();
                    let terrain_lod = game.mesh_terrain_lod();
                    let step_secs = step_start.elapsed().as_secs_f32();
                    let t_mb = trace.then(Instant::now);
                    if let Ok(mut mb) = mailbox.lock() {
                        mb.joined = true;
                        mb.published_frame = mb.published_frame.max(game.frame_no);
                        mb.last_step_secs = step_secs;
                        if let Some(frame) = frame {
                            let is_leave = frame.leave_requested;
                            if frame.snapshot.as_ref().is_some_and(|s| s.replaces_document()) {
                                mb.frames.clear();
                            }
                            if frame.snapshot.is_some() {
                                mb.frames.push(frame);
                            } else if let Some(last) = mb.frames.last_mut().filter(|f| f.snapshot.is_none()) {
                                let prev_ack = last.tb_ack_seq;
                                let prev_leave = last.leave_requested;
                                *last = frame;
                                last.tb_ack_seq = last.tb_ack_seq.max(prev_ack);
                                last.leave_requested |= prev_leave;
                            } else if mb.frames.is_empty() {
                                mb.frames.push(frame);
                            } else if is_leave {
                                if let Some(last) = mb.frames.last_mut() {
                                    last.leave_requested = true;
                                }
                            }
                        }
                        if !log.is_empty() {
                            mb.log.extend(log);
                        }
                        if !scopes.is_empty() {
                            mb.scopes.extend(scopes);
                        }
                        if !terrain_lod.is_empty() {
                            mb.terrain_lod.extend(terrain_lod);
                        }
                    }
                    mailbox_ready.notify_all();
                    if trace {
                        let now_pub = Instant::now();
                        let mailbox_ms = t_mb.map_or(0.0, |t| t.elapsed().as_secs_f64() * 1000.0);
                        if let Some(prev_pub) = last_publish_at {
                            let gap_ms = now_pub.saturating_duration_since(prev_pub).as_secs_f64() * 1000.0;
                            if gap_ms > super::stall_trace::THRESHOLD_MS {
                                let play_time_s = game.play.as_ref().map_or(0.0, |s| s.time);
                                super::stall_trace::write_line(format_args!(
                                    "CLIENT id={client_id} gap_ms={gap_ms:.1} wait_ms={wait_ms:.1} cmd_drain_ms={cmd_drain_ms:.1} poll_assets_ms={poll_assets_ms:.1} recv_drain_ms={:.1} tick_ms={tick_ms:.1} capture_ms={capture_ms:.1} mailbox_ms={mailbox_ms:.1} play_time_s={play_time_s:.3} cmds_drained={cmds_drained} host_msgs_drained={}",
                                    guest.last_recv_drain_ms,
                                    guest.last_host_msgs_drained,
                                ));
                            }
                        }
                        last_publish_at = Some(now_pub);
                    }
                }
            }
            // (stopped while it started: nothing broke)
            Err(err) if !joined && err == crate::play::network::HOST_GONE => break 'outer,
            Err(err) => {
                note_broken_link(&mut game, &mailbox, &name, err);
                mailbox_ready.notify_all();
                break 'outer;
            }
        }

        let interval = if pending.active() {
            ACTIVE_CLIENT_STEP
        } else {
            BG_CLIENT_STEP
        };
        next_step_at = advance_next_step_at(next_step_at, step_start, interval);
    }

    let pre_stop_logs = std::mem::take(&mut game.log);
    game.stop_play_now(&mut host);
    let teardown_logs = std::mem::take(&mut game.log)
        .into_iter()
        .filter(|line| !line.text.starts_with("■ Stopped after "));
    if let Ok(mut mb) = mailbox.lock() {
        mb.has_ended = true;
        mb.log.extend(pre_stop_logs);
        mb.log.extend(teardown_logs);
        if mb.disconnected.is_none() {
            mb.disconnected = Some("stopped".to_string());
        }
    }
    mailbox_ready.notify_all();
    // (the DataModel and VM first, for the trim to have them)
    drop(guest);
    drop(source);
    let trim_after = game.ended_play.take().is_some();
    drop(game);
    if trim_after {
        rustudio_core::heap::trim_after_stop();
    }
}

/// The client can't go on after `err`. (When the host let go of it, whoever
/// told the host to says why.)
fn note_broken_link(game: &mut Game, mailbox: &Mutex<ClientMailbox>, name: &str, err: String) {
    game.error(format!("Local Play client {name} disconnected: {err}"));
    if let Ok(mut mb) = mailbox.lock() {
        mb.log.extend(std::mem::take(&mut game.log));
        mb.failure = (err != crate::play::network::HOST_GONE).then(|| format!("broke off ({err})"));
        mb.disconnected = Some(err);
    }
}

#[allow(clippy::too_many_arguments)]
fn drain_queued_cmds(
    cmds: impl Iterator<Item = ClientCmd>,
    game: &mut Game,
    source: &mut SnapshotSource,
    pending: &mut PendingClientInput,
    mailbox: &Arc<Mutex<ClientMailbox>>,
    wake: Option<&crate::play::network::LocalWake>,
    client_id: u64,
    name: &str,
) -> (bool, u32) {
    let mut drained = 0u32;
    for cmd in cmds {
        drained += 1;
        if handle_cmd(cmd, game, source, pending, mailbox, wake, client_id, name) {
            return (true, drained);
        }
    }
    (false, drained)
}

#[allow(clippy::too_many_arguments)]
fn handle_cmd(
    cmd: ClientCmd,
    game: &mut Game,
    source: &mut SnapshotSource,
    pending: &mut PendingClientInput,
    mailbox: &Arc<Mutex<ClientMailbox>>,
    wake: Option<&crate::play::network::LocalWake>,
    client_id: u64,
    name: &str,
) -> bool {
    match cmd {
        ClientCmd::Input(frame) => {
            // (what is pressed before the place is there reaches no script)
            let early = if pending.is_joined { None } else { game.play.take() };
            pending.apply_frame(game, *frame);
            if early.is_some() {
                game.play = early;
            }
        }
        ClientCmd::SetMode {
            frame_no,
            needs_snapshot,
            is_focused,
            full_quality,
            audible,
            profile_lua,
        } => {
            rustudio_core::bench::set_lua_profiling(profile_lua);
            if frame_no != 0 {
                game.frame_no = frame_no;
            }
            pending.needs_snapshot = needs_snapshot;
            pending.is_focused = is_focused;
            pending.full_quality = full_quality;
            pending.audible = audible;
            pending.sync_audio(game);
        }
        ClientCmd::Wake => {
            if let Some(w) = wake {
                w.clear();
            }
        }
        #[cfg(test)]
        ClientCmd::Panic => panic!("a test's panic"),
        ClientCmd::Edits(edits) => {
            if pending.is_joined && game.play.is_some() {
                game.with_play_side(Side::Client, |rt, _, _| apply_doc_edits(rt, edits));
            } else {
                pending.queued_edits.extend(edits);
            }
        }
        ClientCmd::EvalLuau { code, identity, reply } => {
            let res = if pending.is_joined && game.play.is_some() {
                game.run_luau_as(Side::Client, &code, identity)
            } else {
                Some("Client has not joined yet".into())
            };
            let _ = reply.send(res);
        }
        // (dropped before the client joins: whoever waits for it is told)
        ClientCmd::Run(f) => {
            if pending.is_joined && game.play.is_some() {
                f(game);
            }
        }
        ClientCmd::ResetSnapshot { reply } => {
            if let Ok(mut mb) = mailbox.lock() {
                mb.frames.clear();
            }
            *source = SnapshotSource::default();
            let frame = if pending.is_joined && game.play.is_some() {
                capture_client_frame(game, source, client_id, name, true)
            } else {
                None
            };
            let _ = reply.send(frame);
        }
        ClientCmd::TakeLuaProfile { reply } => {
            let _ = reply.send(rustudio_core::bench::take_lua());
        }
        ClientCmd::TakeApiProfile { reply } => {
            let _ = reply.send(rustudio_core::bench::take_api());
        }
        ClientCmd::Shutdown => return true,
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_cfg() -> ClientInitCfg {
        ClientInitCfg {
            viewport_rect: Rect::from_min_size(egui::Pos2::ZERO, egui::Vec2::new(800.0, 600.0)),
            native_safe_insets: [0.0; 4],
            device: None,
            input_flip: InputFlip::default(),
            controller_on: false,
            keep_game_settings: false,
            multi_window: false,
            default_full_quality: true,
            needs_snapshot: true,
            is_focused: true,
            audible: false,
            avatar: None,
            early: None,
            account: crate::account::Account::new(),
            place_path: None,
        }
    }

    fn input_frame(phys: PhysicalKeys) -> ClientInputFrame {
        ClientInputFrame {
            keyboard: PlayKeyboard::focused(),
            phys,
            viewport: Rect::NOTHING,
            native_safe_insets: [0.0; 4],
            device: None,
            input_flip: InputFlip::default(),
            controller_on: false,
            frame_no: 1,
            profile_lua: false,
            events: PlayInput::default(),
            gui_events: Vec::new(),
            gui_layout_delta: Default::default(),
            mouse_delta: glam::Vec2::ZERO,
            mouse_moved: false,
            mouse_move_processed: false,
            mouse_buttons: Vec::new(),
            touch_input: Vec::new(),
            wheel: Vec::new(),
            wheel_processed: false,
            menu_open: false,
            menu_events: Vec::new(),
            settings: Vec::new(),
            reset: false,
            leave: false,
            key_taps: Vec::new(),
            active: true,
            edits: Vec::new(),
            is_focused: true,
            needs_snapshot: true,
            full_quality: true,
            audible: false,
        }
    }

    #[test]
    fn coalesced_space_press_and_release_preserves_tap_for_render_step() {
        let mut game = Game::new(None);
        game.start_play_joined();
        let mut pending = PendingClientInput::new(&test_cfg());

        // Frame 1: Space pressed (held in phys, not in key_taps).
        let mut phys1 = PhysicalKeys::default();
        phys1.ingest_events(&[egui::Event::Key {
            key: egui::Key::Space,
            physical_key: Some(egui::Key::Space),
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }]);
        pending.apply_frame(&mut game, input_frame(phys1));

        // Frame 2 arrives before client ticks: Space released.
        pending.apply_frame(&mut game, input_frame(PhysicalKeys::default()));

        let kb = pending.take_keyboard();
        let keys_n = game.capture_play_keys(&kb);
        assert!(
            keys_n.began.iter().any(|(k, p)| k == "Space" && !p),
            "coalesced Space tap must emit InputBegan on frame N: {:?}",
            keys_n.began
        );
        assert!(
            !keys_n.ended.iter().any(|(k, _)| k == "Space"),
            "unprocessed Space tap must not fire InputEnded before RenderStepped on frame N: {:?}",
            keys_n.ended
        );

        // Next frame with no keys down fires InputEnded naturally.
        let keys_n1 = game.capture_play_keys(&kb);
        assert!(
            keys_n1.ended.iter().any(|(k, _)| k == "Space"),
            "Space tap must emit InputEnded on frame N+1: {:?}",
            keys_n1.ended
        );
    }

    #[test]
    fn early_wakes_never_drift_next_step_at_into_the_future() {
        let base = Instant::now();
        let mut step_start = base;
        let mut next_step_at = base;
        for i in 0..200u64 {
            // Simulate continuous 109–240 Hz display/input wakes (4 ms and 9 ms apart).
            let delta = if i % 2 == 0 {
                Duration::from_millis(4)
            } else {
                Duration::from_millis(9)
            };
            step_start += delta;
            next_step_at = advance_next_step_at(next_step_at, step_start, ACTIVE_CLIENT_STEP);
            assert!(
                next_step_at <= step_start + ACTIVE_CLIENT_STEP,
                "wake {i} drifted next_step_at beyond step_start + ACTIVE_CLIENT_STEP: {:?}",
                next_step_at.saturating_duration_since(step_start)
            );
        }
        // Stall recovery: after a 250 ms gap, next_step_at snaps to step_start + interval.
        let after_stall = step_start + Duration::from_millis(250);
        let recovered = advance_next_step_at(next_step_at, after_stall, ACTIVE_CLIENT_STEP);
        assert_eq!(recovered, after_stall + ACTIVE_CLIENT_STEP);
    }

    #[test]
    fn concurrent_wake_during_cmd_drain_never_strands_pending() {
        let wake = crate::play::network::LocalWake::new_for_test();
        let (tx, rx) = mpsc::channel::<ClientCmd>();
        let wake_tx = tx.clone();
        wake.bind(move || {
            let _ = wake_tx.send(ClientCmd::Wake);
        });

        let mut game = Game::new(None);
        let mut source = SnapshotSource::default();
        let mut pending = PendingClientInput::new(&test_cfg());
        let mailbox = Arc::new(Mutex::new(ClientMailbox::default()));

        // Force the producer to notify after the first dequeue but before
        // the consumer fetches the second command. No sleep or race lottery.
        tx.send(ClientCmd::Input(Box::new(input_frame(PhysicalKeys::default())))).unwrap();
        let (start, ready) = mpsc::sync_channel(0);
        let (sent, done) = mpsc::sync_channel(0);
        let producer = Arc::clone(&wake);
        let thread = thread::spawn(move || {
            ready.recv().unwrap();
            producer.trigger_for_test();
            sent.send(()).unwrap();
        });
        let cmds = rx.try_iter().inspect(|cmd| {
            if matches!(cmd, ClientCmd::Input(_)) {
                start.send(()).unwrap();
                done.recv().unwrap();
                assert!(wake.is_pending_for_test());
            }
        });
        let (stopped, drained) =
            drain_queued_cmds(cmds, &mut game, &mut source, &mut pending, &mailbox, Some(&*wake), 1, "Client");
        assert!(!stopped);
        assert_eq!(drained, 2);
        thread.join().unwrap();
        assert!(
            !wake.is_pending_for_test(),
            "draining a queued ClientCmd::Wake must clear LocalWake::pending"
        );

        // A subsequent host update must still deliver a fresh Wake command.
        wake.trigger_for_test();
        assert!(matches!(rx.try_recv(), Ok(ClientCmd::Wake)));
    }

    fn dummy_published_frame(client_id: u64) -> ClientPublishedFrame {
        ClientPublishedFrame {
            client_id,
            name: "Client".to_string(),
            snapshot: None,
            styled: Default::default(),
            view: PlayView {
                has_character: true,
                skip: Default::default(),
                chat_on: true,
                topbar_inset: None,
                backpack_on: true,
                emotes_on: true,
                hotbar: Default::default(),
                status: Default::default(),
                settings: None,
                reset_off: false,
                sim_steps: None,
            },
            mouse_behavior: 0,
            mouse_icon: true,
            camera_scriptable: false,
            cursor_image: None,
            clickable: false,
            kicked: None,
            core_scripts_active: false,
            chat_on: true,
            topbar_inset: None,
            flashes: Vec::new(),
            has_character: true,
            leave_requested: false,
            tb_ack_seq: 0,
        }
    }

    #[test]
    fn bounded_join_hands_off_frames_1_to_1_and_bypasses_on_overrun() {
        let mailbox = Arc::new(Mutex::new(ClientMailbox {
            joined: true,
            ..Default::default()
        }));
        let ready = Arc::new(Condvar::new());
        let mut tracker = JoinTracker::default();

        // 1) In-budget handoff: worker publishes frame 10 ~1 ms after Main begins
        // draining; Main receives it in 1:1 lockstep without entering overrun.
        tracker.note_sent(10);
        let mb_w = Arc::clone(&mailbox);
        let ready_w = Arc::clone(&ready);
        let worker = thread::spawn(move || {
            thread::sleep(Duration::from_millis(1));
            let mut mb = mb_w.lock().unwrap();
            mb.published_frame = 10;
            mb.last_step_secs = 0.0015;
            mb.frames.push(dummy_published_frame(1));
            drop(mb);
            ready_w.notify_all();
        });
        let (frames, ..) = tracker.drain(&mailbox, &ready, Duration::from_millis(20)).unwrap();
        worker.join().unwrap();
        assert_eq!(frames.len(), 1, "Main must receive frame 10 in lockstep");
        assert!(!tracker.overrunning);

        // 2) Overrun bypass: worker stalls past the budget; Main returns cleanly
        // without deadlocking and flips into non-blocking overrun mode.
        tracker.note_sent(11);
        let t0 = Instant::now();
        let (frames, ..) = tracker.drain(&mailbox, &ready, Duration::from_millis(4)).unwrap();
        let elapsed = t0.elapsed();
        assert!(frames.is_empty());
        assert!(tracker.overrunning);
        assert!(elapsed < Duration::from_millis(40), "overrun wait stalled: {elapsed:?}");

        // 3) While overrunning, subsequent drains are immediate non-blocking polls.
        let t1 = Instant::now();
        let (frames, ..) = tracker.drain(&mailbox, &ready, Duration::from_millis(50)).unwrap();
        assert!(frames.is_empty());
        assert!(t1.elapsed() < Duration::from_millis(10), "overrunning poll must not wait");

        // 4) Recovery: once worker catches up with fast steps, bounded join resumes.
        {
            let mut mb = mailbox.lock().unwrap();
            mb.published_frame = 11;
            mb.last_step_secs = 0.002;
            mb.frames.push(dummy_published_frame(1));
        }
        let (frames, ..) = tracker.drain(&mailbox, &ready, Duration::from_millis(4)).unwrap();
        assert_eq!(frames.len(), 1);
        assert!(!tracker.overrunning, "tracker must resume bounded join after recovery");
    }

    #[test]
    fn active_presenting_waits_for_next_display_frame_instead_of_extra_timer_step() {
        let t0 = Instant::now();
        let join_deadline = t0 + JOIN_POLL;
        let last_step = t0;
        let next_step_at = t0 + ACTIVE_CLIENT_STEP;
        let last_display_at = Some(t0);

        // 1) While Main is actively presenting at ~59.5 Hz (16.8 ms), 16.7 ms
        //    after last_step there is no new display frame yet; the worker must
        //    keep waiting until ACTIVE_PRESENT_WINDOW instead of taking a
        //    spurious extra ACTIVE_CLIENT_STEP timer step.
        let at_16_7ms = t0 + Duration::from_micros(16_700);
        let active_presenting = at_16_7ms.saturating_duration_since(t0) < ACTIVE_PRESENT_WINDOW;
        assert!(active_presenting);
        let deadline = compute_step_deadline(
            true,
            join_deadline,
            true,
            active_presenting,
            last_display_at,
            false,
            false,
            false,
            last_step,
            next_step_at,
        );
        assert_eq!(deadline, t0 + ACTIVE_PRESENT_WINDOW);
        assert!(at_16_7ms < deadline, "must not wake early at 16.7 ms during active presentation");

        // 2) As soon as Main's next display frame arrives, deadline snaps to
        //    last_step + MIN_DISPLAY_STEP for 1:1 lockstep.
        let deadline_new_frame = compute_step_deadline(
            true,
            join_deadline,
            true,
            true,
            last_display_at,
            false,
            true,
            false,
            last_step,
            next_step_at,
        );
        assert_eq!(deadline_new_frame, last_step + MIN_DISPLAY_STEP);

        // 3) Once Main stops presenting past ACTIVE_PRESENT_WINDOW, the worker
        //    falls back to next_step_at background stepping.
        let deadline_bg = compute_step_deadline(
            true,
            join_deadline,
            true,
            false,
            last_display_at,
            false,
            false,
            false,
            last_step,
            next_step_at,
        );
        assert_eq!(deadline_bg, next_step_at);

        // 4) Urgent user input (key edge / mouse move) wakes immediately without
        //    waiting out `MIN_DISPLAY_STEP`.
        let deadline_urgent = compute_step_deadline(
            true,
            join_deadline,
            true,
            true,
            last_display_at,
            true,
            true,
            false,
            last_step,
            next_step_at,
        );
        assert_eq!(deadline_urgent, last_step);
    }

    #[test]
    fn join_tracker_scales_overrun_threshold_for_60hz_vs_unpaced() {
        let mailbox = Arc::new(Mutex::new(ClientMailbox {
            joined: true,
            ..Default::default()
        }));
        let ready = Arc::new(Condvar::new());
        let mut tracker = JoinTracker::default();
        let mut t = Instant::now();

        // Simulate 60 Hz display cadence (16.67 ms period) with 8.5 ms client steps:
        // must NOT trip overrun (threshold scales to ~12.0 ms at 60 Hz).
        for f in 1..=12u64 {
            tracker.note_sent_at(f, f == 12, t);
            t += Duration::from_micros(16_667);
            {
                let mut mb = mailbox.lock().unwrap();
                mb.published_frame = f;
                mb.last_step_secs = 0.0085;
                mb.frames.push(dummy_published_frame(1));
            }
            let _ = tracker.drain(&mailbox, &ready, tracker.join_budget(true));
        }
        assert!(
            !tracker.overrunning,
            "8.5 ms client steps must stay within 60 Hz join threshold ({:.4}s)",
            tracker.overrun_enter_secs()
        );
        assert!(tracker.is_paced_display());
        tracker.note_sent_at(13, true, t);
        assert_eq!(tracker.join_budget(true), CLIENT_URGENT_JOIN_BUDGET);

        // Switch to unpaced 144 Hz display cadence (6.9 ms period) with 9.0 ms steps:
        // threshold drops back to 8.0 ms and trips overrun so Main stays fast.
        for f in 14..=40u64 {
            t += Duration::from_micros(6_944);
            tracker.note_sent_at(f, false, t);
            {
                let mut mb = mailbox.lock().unwrap();
                mb.published_frame = f;
                mb.last_step_secs = 0.009;
                mb.frames.push(dummy_published_frame(1));
            }
            let _ = tracker.drain(&mailbox, &ready, tracker.join_budget(true));
        }
        assert!(
            tracker.overrunning,
            "9.0 ms client steps must trip overrun on 144 Hz unpaced display"
        );
        assert!(!tracker.is_paced_display());
    }

    #[test]
    fn hover_only_input_is_not_urgent_while_interactive_inputs_stay_urgent() {
        let phys = PhysicalKeys::default();
        let mut hover = input_frame(phys.clone());
        hover.mouse_moved = true;
        hover.gui_events.push(GuiEvent::Fire(
            Ref::none(),
            "MouseMoved",
            vec![rustudio_engine::gui::GuiArg::Num(10.0), rustudio_engine::gui::GuiArg::Num(20.0)],
        ));
        hover.gui_events.push(GuiEvent::Fire(Ref::none(), "MouseEnter", vec![]));
        hover.gui_events.push(GuiEvent::Fire(Ref::none(), "MouseLeave", vec![]));
        hover.gui_events.push(GuiEvent::GuiStateChanged(Ref::none()));
        hover.gui_events.push(GuiEvent::Fire(
            Ref::none(),
            "InputChanged",
            vec![rustudio_engine::gui::GuiArg::Input {
                button: 0,
                began: false,
                x: 10.0,
                y: 20.0,
            }],
        ));
        assert!(
            !hover.has_urgent_input(&phys),
            "plain cursor hover and hover-only GuiEvents must not be urgent"
        );

        let mut look = input_frame(phys.clone());
        look.mouse_delta = glam::Vec2::new(4.0, -2.0);
        assert!(look.has_urgent_input(&phys), "locked mouse-look delta must be urgent");

        let mut click = input_frame(phys.clone());
        click.gui_events.push(GuiEvent::Fire(Ref::none(), "MouseButton1Down", vec![]));
        assert!(click.has_urgent_input(&phys), "GUI button press must be urgent");

        let mut wheel_gui = input_frame(phys.clone());
        wheel_gui.gui_events.push(GuiEvent::Fire(
            Ref::none(),
            "InputChanged",
            vec![rustudio_engine::gui::GuiArg::Input {
                button: 3,
                began: false,
                x: 10.0,
                y: 20.0,
            }],
        ));
        assert!(wheel_gui.has_urgent_input(&phys), "wheel InputChanged must be urgent");

        let mut key = input_frame(phys.clone());
        key.key_taps.push((egui::Key::Space, false));
        assert!(key.has_urgent_input(&phys), "key tap must be urgent");
    }

    #[test]
    fn cpu_bound_and_stalled_frames_do_not_trigger_paced_11ms_death_spiral() {
        let mailbox = Arc::new(Mutex::new(ClientMailbox {
            joined: true,
            ..Default::default()
        }));
        let ready = Arc::new(Condvar::new());
        let mut tracker = JoinTracker::default();
        let mut t = Instant::now();

        // 73 FPS CPU-bound frames (13.7 ms) with 13.5 ms client steps must NOT
        // be misclassified as 60 Hz VSync pacing and must trip overrun.
        for f in 1..=16u64 {
            tracker.note_sent_at(f, false, t);
            t += Duration::from_micros(13_700);
            {
                let mut mb = mailbox.lock().unwrap();
                mb.published_frame = f;
                mb.last_step_secs = 0.0135;
                mb.frames.push(dummy_published_frame(1));
            }
            let _ = tracker.drain(&mailbox, &ready, tracker.join_budget(true));
        }
        assert!(!tracker.is_paced_display(), "73 FPS CPU-bound frames must not look like 60 Hz VSync");
        assert!(tracker.overrunning, "13.5 ms steps must stay in overrun");

        // Even on an urgent frame while slow, Main must NOT block for a guaranteed
        // timeout — and must immediately drain an already-ready published frame.
        {
            let mut mb = mailbox.lock().unwrap();
            mb.frames.push(dummy_published_frame(1));
        }
        tracker.note_sent_at(17, true, t);
        let budget = tracker.join_budget(true);
        assert_eq!(budget, CLIENT_PACED_JOIN_BUDGET, "unpaced urgent budget must not escalate to 11 ms");
        let t0 = Instant::now();
        let (frames, ..) = tracker.drain(&mailbox, &ready, budget).unwrap();
        assert_eq!(frames.len(), 1, "already-ready published frame must drain immediately");
        assert!(
            t0.elapsed() < Duration::from_millis(2),
            "overrunning slow client must not block Main on urgent frame (waited {:?})",
            t0.elapsed()
        );

        // Stalled 35 FPS frames (28.5 ms) must also never look like 60 Hz VSync.
        for f in 18..=36u64 {
            t += Duration::from_micros(28_500);
            tracker.note_sent_at(f, false, t);
        }
        assert!(!tracker.is_paced_display(), "35 FPS stalled frames must not look like 60 Hz VSync");

        // Erratic CPU-bound frames alternating 12 ms / 22 ms (mean 17 ms, high jitter)
        // must also not be mistaken for steady 60 Hz VSync.
        let mut jittery = JoinTracker::default();
        let mut tj = Instant::now();
        for f in 1..=24u64 {
            jittery.note_sent_at(f, false, tj);
            tj += Duration::from_millis(if f % 2 == 0 { 12 } else { 22 });
        }
        assert!(!jittery.is_paced_display(), "jittery 12/22 ms frames must not look like 60 Hz VSync");
    }
}
