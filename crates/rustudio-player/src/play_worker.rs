//! A Play worker owns its Game and both Lua VMs for their entire lifetime.
//! Messages contain input and published frame data; Lua handles never cross
//! the boundary.

use std::io;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc::{self, Receiver, Sender},
    Arc, Mutex,
};
use std::thread::{self, JoinHandle};

use crate::game::Game;

#[path = "play_local_clients.rs"]
mod local_clients;
use local_clients::{
    ClientCmd, ClientInitCfg, ClientInputFrame, ClientPublishedFrame, LocalClientWorker,
};

/// Opt-in, zero-overhead stall diagnostic gated by `RUSTUDIO_STALL_TRACE=<path>`.
/// When the env var is unset or empty, `enabled()` is a single `LazyLock` check
/// with zero allocations, zero syscalls, and zero clock reads on hot paths.
pub(super) mod stall_trace {
    use std::fmt;
    use std::fs::{File, OpenOptions};
    use std::io::Write;
    use std::sync::{LazyLock, Mutex};
    use rustudio_core::time::Instant;

    pub(super) const THRESHOLD_MS: f64 = 80.0;

    struct Writer {
        t0: Instant,
        file: File,
    }

    static TRACE: LazyLock<Option<Mutex<Writer>>> = LazyLock::new(|| {
        let path = std::env::var("RUSTUDIO_STALL_TRACE").ok()?;
        let path = path.trim();
        if path.is_empty() {
            return None;
        }
        let file = OpenOptions::new().create(true).append(true).open(path).ok()?;
        Some(Mutex::new(Writer {
            t0: Instant::now(),
            file,
        }))
    });

    #[inline]
    pub(super) fn enabled() -> bool {
        TRACE.is_some()
    }

    pub(super) fn write_line(args: fmt::Arguments<'_>) {
        let Some(lock) = TRACE.as_ref() else {
            return;
        };
        if let Ok(mut w) = lock.lock() {
            let elapsed_s = w.t0.elapsed().as_secs_f64();
            let _ = writeln!(w.file, "t={elapsed_s:.3}s {args}");
            let _ = w.file.flush();
        }
    }

    #[cfg(test)]
    pub(super) fn write_to_file(path: &std::path::Path, elapsed_s: f64, args: fmt::Arguments<'_>) -> std::io::Result<()> {
        let mut file = OpenOptions::new().create(true).append(true).open(path)?;
        writeln!(file, "t={elapsed_s:.3}s {args}")?;
        file.flush()
    }
}

const SERVER_CRASHED: &str = "The Play server crashed: Play stopped";

type Job = Box<dyn FnOnce(&mut Game, &mut WorkerHost) + Send>;

pub(crate) struct PlayWorker {
    jobs: Option<Sender<Job>>,
    shutdown: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

/// Flushes a finished async physics job between server ticks, and when local
/// peers are hosted on this worker, immediately publishes their updated poses
/// and velocities instead of waiting for the next 60 Hz tick's `pre_physics`.
fn flush_idle_physics_and_peers(game: &mut Game, host: &mut WorkerHost) {
    if !game.play_worker_idle_due() {
        return;
    }
    if !host.local_peers.is_empty() {
        if game.play_worker_idle_for_peers(host) {
            let mut peers = std::mem::take(&mut host.local_peers);
            {
                let _pub = rustudio_core::bench::scope("local_peers_pub");
                crate::play::network::publish_local_peers(game, &mut peers, host);
            }
            host.local_peers = peers;
        }
    } else {
        game.play_worker_idle();
    }
}

/// Evaluates whether the self-paced server worker should run a step now
/// (either its regular 60 Hz `next_step_at` elapsed, or an urgent Guest→Host
/// `CharacterControl` edge arrived after `MIN_URGENT_SERVER_GAP`), and returns
/// `(step_now, urgent_early, wait_duration)`.
fn eval_auto_step_schedule(
    urgent: bool,
    now: rustudio_core::time::Instant,
    last_step: rustudio_core::time::Instant,
    next_step_at: rustudio_core::time::Instant,
    physics_pending: bool,
) -> (bool, bool, std::time::Duration) {
    if now >= next_step_at {
        return (true, false, std::time::Duration::ZERO);
    }
    let regular_wait = next_step_at.saturating_duration_since(now);
    if urgent && !physics_pending {
        let earliest = last_step + MIN_URGENT_SERVER_GAP;
        if now >= earliest {
            return (true, true, std::time::Duration::ZERO);
        }
        return (false, false, earliest.saturating_duration_since(now).min(regular_wait));
    }
    (false, false, regular_wait)
}

impl PlayWorker {
    fn spawn(
        hooks: Box<dyn GameHost + Send>,
        init: impl FnOnce(&mut Game, &mut WorkerHost) + Send + 'static,
    ) -> io::Result<Self> {
        let (jobs, queue) = mpsc::channel::<Job>();
        let wake_tx = jobs.clone();
        let host_wake_flag = Arc::new(AtomicBool::new(false));
        let shutdown = Arc::new(AtomicBool::new(false));
        let shutdown_worker = Arc::clone(&shutdown);
        let thread = thread::Builder::new()
            .name("rustudio-gameplay".into())
            .stack_size(8 * 1024 * 1024)
            .spawn(move || {
            let mut game = Game::new(None);
            let mut host = WorkerHost {
                hooks,
                end_test: None,
                local_peers: Vec::new(),
                auto_step: None,
                host_wake_flag: Some(Arc::clone(&host_wake_flag)),
                wake_tx: Some(wake_tx),
            };
            init(&mut game, &mut host);
            loop {
                if shutdown_worker.load(Ordering::Acquire) {
                    break;
                }
                // Always check whether a recently launched async physics job
                // already completed so local peers get poses with sub-ms lag.
                flush_idle_physics_and_peers(&mut game, &mut host);
                // When self-paced parallel Play is active, step the server at
                // 60 Hz independently of Main's display/VSync cadence while
                // waking promptly on urgent CharacterControl edges and posted
                // UI/RPC jobs.
                let wait = if let Some(auto) = host.auto_step.as_ref() {
                    let now = rustudio_core::time::Instant::now();
                    let urgent = host_wake_flag.load(Ordering::Acquire);
                    let phys_pending = game.play_worker_idle_due();
                    let (_, _, step_wait) = eval_auto_step_schedule(
                        urgent,
                        now,
                        auto.last_step,
                        auto.next_step_at,
                        phys_pending,
                    );
                    if phys_pending {
                        step_wait.min(std::time::Duration::from_micros(250))
                    } else {
                        step_wait
                    }
                } else if game.play_worker_idle_due() {
                    std::time::Duration::from_micros(250)
                } else {
                    match queue.recv() {
                        Ok(job) => {
                            if shutdown_worker.load(Ordering::Acquire) {
                                break;
                            }
                            job(&mut game, &mut host);
                            continue;
                        }
                        Err(_) => break,
                    }
                };
                if wait.is_zero() {
                    while let Ok(job) = queue.try_recv() {
                        if shutdown_worker.load(Ordering::Acquire) {
                            break;
                        }
                        job(&mut game, &mut host);
                    }
                } else {
                    match queue.recv_timeout(wait) {
                        Ok(job) => {
                            if shutdown_worker.load(Ordering::Acquire) {
                                break;
                            }
                            job(&mut game, &mut host);
                            while let Ok(job) = queue.try_recv() {
                                if shutdown_worker.load(Ordering::Acquire) {
                                    break;
                                }
                                job(&mut game, &mut host);
                            }
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                }
                if shutdown_worker.load(Ordering::Acquire) {
                    break;
                }
                flush_idle_physics_and_peers(&mut game, &mut host);
                let step_due = host.auto_step.as_ref().map(|a| {
                    let now = rustudio_core::time::Instant::now();
                    let urgent = host_wake_flag.load(Ordering::Acquire);
                    let (due, early, _) = eval_auto_step_schedule(
                        urgent,
                        now,
                        a.last_step,
                        a.next_step_at,
                        game.play_worker_idle_due(),
                    );
                    (due, early)
                });
                if let Some((true, urgent_early)) = step_due {
                    host_wake_flag.store(false, Ordering::Release);
                    for peer in &host.local_peers {
                        if let Some(w) = peer.host_wake_handle() {
                            w.clear();
                        }
                    }
                    let mut auto = host.auto_step.take().unwrap();
                    let keep_running = run_auto_server_step(&mut game, &mut host, &mut auto, urgent_early);
                    if keep_running {
                        host.auto_step = Some(auto);
                    } else if let Ok(mut mb) = auto.mailbox.lock() {
                        mb.stopped = true;
                    }
                }
            }
            if let Some(auto) = host.auto_step.take() {
                if let Ok(mut mb) = auto.mailbox.lock() {
                    mb.stopped = true;
                }
            }
            host.local_peers.clear();
            host.wake_tx = None;
            // (a stopped one is over: by now the next may run)
            if game.is_playing() {
                game.stop_play(&mut host);
            }
            // Release the stopped session's DataModels and VMs here, then have
            // the freed pages go back to the system, so repeated Play/Stop
            // cycles do not ratchet RSS.
            let trim_after = game.ended_play.take().is_some();
            drop(game);
            if trim_after {
                rustudio_core::heap::trim_after_stop();
            }
        })?;
        Ok(Self { jobs: Some(jobs), shutdown, thread: Some(thread) })
    }

    /// Frame steps have one outstanding publication. UI commands share
    /// the same ordered queue and can arrive while that frame renders.
    fn submit<R: Send + 'static>(
        &self,
        run: impl FnOnce(&mut Game, &mut WorkerHost) -> R + Send + 'static,
    ) -> Result<Receiver<R>, mpsc::RecvError> {
        let (done, reply) = mpsc::sync_channel(1);
        self.post(move |game, host| {
            let _ = done.send(run(game, host));
        })?;
        Ok(reply)
    }

    /// Lets the thread end alone, freeing its stopped session's DataModels
    /// and VMs.
    fn detach(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        if let Some(tx) = self.jobs.take() {
            let _ = tx.send(Box::new(|_, _| {}));
        }
        self.thread = None;
    }

    /// The thread is gone though nobody ended it: it crashed.
    fn is_dead(&self) -> bool {
        self.thread.as_ref().is_some_and(JoinHandle::is_finished)
    }

    fn post(&self, run: impl FnOnce(&mut Game, &mut WorkerHost) + Send + 'static) -> Result<(), mpsc::RecvError> {
        self.jobs.as_ref().expect("live Play worker").send(Box::new(run)).map_err(|_| mpsc::RecvError)
    }
}

impl Drop for PlayWorker {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        if let Some(tx) = self.jobs.take() {
            let _ = tx.send(Box::new(|_, _| {}));
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbx_dom_weak::{types::Variant, InstanceBuilder};

    /// Review Focus 3: the fixed simulation's clock and callbacks live in the
    /// Game the worker owns, so a threaded Play runs 60 simulation frames a
    /// simulated second like the direct one.
    #[test]
    fn fixed_sim_runs_on_the_play_worker() {
        let mut game = Game::new(None);
        rustudio_core::authority::set_server(&mut game.doc);
        game.fixed_dt = Some(1.0 / 60.0);
        game.start_play_threaded(RunMode::Play, &mut (), false, None);
        assert!(game.has_play_worker());
        let ctx = egui::Context::default();
        for _ in 0..10 {
            game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
        }
        let bind = r#"
            _G.n = 0
            game:GetService("RunService"):BindToSimulation(function() _G.n += 1 end, Enum.StepFrequency.Hz60)
        "#;
        assert_eq!(game.run_luau_as(Side::Server, bind, rustudio_engine::runtime::security::GAME), None);
        for _ in 0..60 {
            game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
        }
        let e = game.run_luau(Side::Server, "error('N[' .. tostring(_G.n) .. ']', 0)").unwrap_or_default();
        let n: i32 = e.split("N[").nth(1).and_then(|r| r.split(']').next()).and_then(|v| v.parse().ok()).unwrap_or(-1);
        assert!((59..=61).contains(&n), "{e}");
    }

    #[test]
    fn gameplay_commands_execute_in_order_on_one_thread() {
        let worker = PlayWorker::spawn(Box::new(()), |game, _| { game.frame_no = 12; }).unwrap();
        let update = |game: &mut Game, _: &mut WorkerHost| {
            game.frame_no += 1;
            (thread::current().id(), game.frame_no)
        };
        let first = worker.submit(update).unwrap().recv().unwrap();
        let second = worker.submit(update).unwrap().recv().unwrap();
        assert_ne!(first.0, thread::current().id());
        assert_eq!(first.0, second.0);
        assert_eq!((first.1, second.1), (13, 14));
    }

    /// A `--fixed-dt` replay with the worker (RUSTUDIO_PLAY_WORKER=1) steps
    /// the same simulation as the direct path: every display joins its
    /// step, the worker knows the fixed step, and no step is skipped.
    #[test]
    fn fixed_step_worker_publishes_every_step() {
        let mut game = Game::new(None);
        game.fixed_dt = Some(1.0 / 60.0);
        game.start_play_threaded(RunMode::Run, &mut (), false, None);
        let ctx = egui::Context::default();
        let start = game.play.as_ref().unwrap().time;
        for _ in 0..30 {
            game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
        }
        let worker = &game.play_thread.as_ref().unwrap().worker;
        assert_eq!(worker.submit(|game, _| game.fixed_dt).unwrap().recv().unwrap(), Some(1.0 / 60.0));
        // (the view shows the state published before the last step)
        let shown = game.play.as_ref().unwrap().time - start;
        assert!((shown - 29.0 / 60.0).abs() < 1e-4, "{shown}");
        game.stop_play(&mut ());
    }

    /// A gameplay step longer than a display frame (a server script busy for
    /// 8 ms each Heartbeat, past a 144 Hz refresh) is waited for: every
    /// display shows a new state, none the last one again.
    #[test]
    fn display_waits_for_a_step_longer_than_its_frame() {
        let mut game = Game::new(None);
        let sss = game.doc.find_child(game.doc.dom.root_ref(), "ServerScriptService").unwrap();
        game.doc.dom.insert(
            sss,
            rbx_dom_weak::InstanceBuilder::new("Script").with_name("Slow").with_property(
                "Source",
                r#"game:GetService("RunService").Heartbeat:Connect(function()
                    local t = os.clock()
                    while os.clock() - t < 0.008 do end
                end)"#
                    .to_string(),
            ),
        );
        game.start_play_threaded(RunMode::Run, &mut (), false, None);
        // Keep scheduler delays on busy CI runners out of the overrun/poll path.
        let worker = game.play_thread.as_mut().unwrap();
        assert!(worker.join_budget > std::time::Duration::from_millis(8));
        worker.join_budget = std::time::Duration::from_secs(2);
        let ctx = egui::Context::default();
        for _ in 0..3 {
            game.play_tick(&ctx, 1.0 / 144.0, &mut (), true, false);
        }
        // The first step also starts the scripts. When it outlasts JOIN_BUDGET,
        // displays stop waiting until steps are well under it again.
        let overruns = |game: &Game| game.play_thread.as_ref().unwrap().worker_overrunning;
        let started = std::time::Instant::now();
        while (overruns(&game) || game.play.as_ref().unwrap().time == 0.0) && started.elapsed().as_secs() < 10 {
            std::thread::sleep(std::time::Duration::from_millis(7));
            game.play_tick(&ctx, 1.0 / 144.0, &mut (), true, false);
        }
        let mut shown = game.play.as_ref().unwrap().time;
        for frame in 0..12 {
            game.play_tick(&ctx, 1.0 / 144.0, &mut (), true, false);
            let now = game.play.as_ref().unwrap().time;
            // (a busy computer can make a later step outlast it too)
            assert!(now > shown || overruns(&game), "display {frame} showed the last state again ({now} after {shown})");
            shown = now;
        }
        game.stop_play(&mut ());
    }

    #[test]
    fn datamodel_shutdown_returns_to_the_edit_document() {
        use rustudio_engine::runtime::security;
        let mut game = Game::new(None);
        let original = game.doc.dom.root_ref();
        let mut host = ();
        game.start_play(RunMode::Run, &mut host, false, None);
        game.with_side(Side::Server, |rt, _, _| {
            security::with_main_identity(&rt.lua, security::CORE, || rt.lua.load(r#"
                local part = Instance.new("Part", workspace)
                part.Name = "PlayOnly"
                game:Shutdown()
            "#).exec())
        }).unwrap().unwrap();
        let ctx = egui::Context::default();
        game.play_tick(&ctx, 1.0 / 60.0, &mut host, true, false);
        assert!(!game.is_playing());
        assert_eq!(game.doc.dom.root_ref(), original);
        assert!(game.doc.find_named(game.doc.workspace().unwrap(), "PlayOnly").is_none());
    }

    #[test]
    fn worker_mutates_the_live_world_and_publishes_to_the_view_in_order() {
        let mut game = Game::new(None);
        game.start_play_threaded(RunMode::Run, &mut (), false, Some((731, 419)));
        assert!(game.is_playing());
        assert!(game.run_luau(Side::Server, "assert(game.GameId == 731 and game.PlaceId == 419)").is_none());
        let original = game.doc.dom.root_ref();
        assert!(game.run_luau(Side::Server, r#"
            local value = Instance.new("IntValue", workspace)
            value.Name = "PublicationTest"
            value.Value = 17
        "#).is_none());
        let find = |doc: &Document| {
            let ws = doc.workspace().unwrap();
            doc.dom.get_by_ref(ws).unwrap().children().iter().find_map(|r| {
                let i = doc.dom.get_by_ref(*r)?;
                (i.name == "PublicationTest").then(|| doc.prop(*r, "Value")).flatten()
            })
        };
        assert!(find(&game.doc).is_none());
        let ctx = egui::Context::default();
        game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
        game.play_thread.as_ref().unwrap().worker.submit(|_, _| ()).unwrap().recv().unwrap();
        assert!(find(&game.doc).is_none());
        game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
        game.play_thread.as_ref().unwrap().worker.submit(|_, _| ()).unwrap().recv().unwrap();
        assert_eq!(find(&game.doc), Some(rbx_dom_weak::types::Variant::Int64(17)));
        assert_eq!(game.doc.dom.root_ref(), original);

        let ws = game.doc.workspace().unwrap();
        let r = game.doc.insert(ws, InstanceBuilder::new("IntValue").with_name("EditorValue"));
        game.doc.rename(r, "RenamedValue");
        game.doc.set_props("Set Value", vec![(r, rbx_dom_weak::ustr("Value"), Variant::Int64(42))], None);
        game.doc.selection = vec![r];
        assert!(game.run_luau(Side::Server, "assert(workspace.RenamedValue.Value == 42)").is_none());
        game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
        game.play_thread.as_ref().unwrap().worker.submit(|_, _| ()).unwrap().recv().unwrap();
        game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
        game.play_thread.as_ref().unwrap().worker.submit(|_, _| ()).unwrap().recv().unwrap();
        assert_eq!(game.doc.selection, vec![r]);
        assert_eq!(game.doc.remove(&[r]), 1);
        assert!(game.run_luau(Side::Server, "assert(workspace:FindFirstChild('RenamedValue') == nil)").is_none());
        game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
        game.play_thread.as_ref().unwrap().worker.submit(|_, _| ()).unwrap().recv().unwrap();
        game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
        game.play_thread.as_ref().unwrap().worker.submit(|_, _| ()).unwrap().recv().unwrap();
        game.doc.undo();
        assert!(game.run_luau(Side::Server, "assert(workspace.RenamedValue.Value == 42)").is_none());

        game.stop_play(&mut ());
        assert!(!game.is_playing());
        assert!(find(&game.doc).is_none());
        game.start_play_threaded(RunMode::Run, &mut (), false, None);
        assert!(find(&game.doc).is_none());
        game.stop_play(&mut ());
    }

    /// With the Play worker on, the main thread has no client VM of its own:
    /// the in-game menu's Settings page reads UserGameSettings published in
    /// PlayView.settings so toggling CameraYInverted On then Off (even after
    /// the 1 s `shown` window expires), changing MouseSensitivity, and
    /// changing MasterVolume all round-trip cleanly.
    /// A threaded Play on a phone: the client's scripts, starting when the
    /// player joins (mech::PLAY_JOIN_DELAY_S), see the phone, not a desktop.
    #[test]
    fn threaded_play_starts_with_the_simulated_flags() {
        let mut game = Game::new(None);
        let root = game.doc.dom.root_ref();
        let rf = game.doc.find_child(root, "ReplicatedFirst")
            .unwrap_or_else(|| game.doc.dom.insert(root, rbx_dom_weak::InstanceBuilder::new("ReplicatedFirst").with_name("ReplicatedFirst")));
        game.doc.dom.insert(rf, rbx_dom_weak::InstanceBuilder::new("LocalScript").with_property("Source", r#"
            _G.pref = game:GetService("UserInputService").PreferredInput.Name
        "#.to_string()));
        let panel = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1914.0, 718.0));
        let view = crate::device_view::DeviceView::layout(panel, rustudio_core::devices::preset("iphone_14").unwrap(),
            rustudio_core::devices::Orientation::Landscape, crate::device_view::Scaling::FitToWindow,
            rustudio_core::devices::Insets::default(), 96.0, 1.0);
        game.viewport_rect = view.screen_win;
        game.device = Some(view);
        game.fixed_dt = Some(1.0 / 60.0);
        game.start_play_threaded(RunMode::Play, &mut (), false, None);
        assert!(game.has_play_worker());
        let ctx = egui::Context::default();
        for _ in 0..10 {
            game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
        }
        let e = game.run_luau(Side::Client, "error('PREF[' .. tostring(_G.pref) .. ']', 0)").unwrap_or_default();
        assert!(e.contains("PREF[Touch]"), "{e}");
    }

    #[test]
    fn game_menu_settings_round_trip_with_play_worker() {
        use crate::play::game::game_menu::MenuPage;

        let mut game = Game::new(None);
        game.keep_game_settings = false;
        game.fixed_dt = Some(1.0 / 60.0);
        game.start_play_threaded(RunMode::Play, &mut (), false, None);
        assert!(game.has_play_worker());
        assert!(game.play_side_lua(Side::Client).is_none(), "client VM lives on the worker");

        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        if let Some(prop) = fonts.families.get(&egui::FontFamily::Proportional).cloned() {
            for fam in ["medium", "bold", "tabler", "tabler-filled", "mono-bold"] {
                fonts.families.insert(egui::FontFamily::Name(fam.into()), prop.clone());
            }
        }
        ctx.set_fonts(fonts);
        let rect = Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1200.0, 800.0));
        let mut time = 10.0f64;

        let step_worker = |game: &mut Game, ctx: &egui::Context| {
            for _ in 0..3 {
                game.play_tick(ctx, 1.0 / 60.0, &mut (), false, false);
                game.play_thread.as_ref().unwrap().worker.submit(|_, _| ()).unwrap().recv().unwrap();
            }
        };

        let draw_menu = |game: &mut Game, ctx: &egui::Context, t: f64, click: Option<egui::Pos2>| {
            let mut run_frame = |events: Vec<egui::Event>, ft: f64| {
                let raw = egui::RawInput {
                    screen_rect: Some(rect),
                    time: Some(ft),
                    events,
                    ..Default::default()
                };
                let mut out = ctx.run_ui(raw, |ui| {
                    game.game_menu(ui, rect);
                });
                out.textures_delta.clear();
            };
            if let Some(pos) = click {
                run_frame(
                    vec![
                        egui::Event::PointerMoved(pos),
                        egui::Event::PointerButton {
                            pos,
                            button: egui::PointerButton::Primary,
                            pressed: true,
                            modifiers: egui::Modifiers::NONE,
                        },
                    ],
                    t,
                );
                run_frame(
                    vec![
                        egui::Event::PointerMoved(pos),
                        egui::Event::PointerButton {
                            pos,
                            button: egui::PointerButton::Primary,
                            pressed: false,
                            modifiers: egui::Modifiers::NONE,
                        },
                    ],
                    t + 0.02,
                );
            } else {
                run_frame(Vec::new(), t);
            }
        };

        let read_client_ugs = |game: &Game| {
            game.play_thread
                .as_ref()
                .unwrap()
                .worker
                .submit(|g, _| {
                    g.with_play_side(Side::Client, |rt, _, _| {
                        crate::play::game::game_menu::user_game_settings(&rt.lua)
                    })
                    .flatten()
                })
                .unwrap()
                .recv()
                .unwrap()
                .expect("client UserGameSettings")
        };

        step_worker(&mut game, &ctx);
        let initial = game
            .play
            .as_ref()
            .and_then(|s| s.presentation.as_ref())
            .and_then(|v| v.settings)
            .expect("PlayView publishes initial UserGameSettings");
        assert!(!initial.inverted);

        // Open the menu directly onto the Settings page with the open tween
        // complete so the controls are on-screen and interactive.
        game.toggle_game_menu();
        {
            let m = &mut game.play.as_mut().unwrap().game.menu;
            m.page = MenuPage::Settings;
            m.changed_at = None;
        }
        draw_menu(&mut game, &ctx, time, None);

        let view = game.play.as_ref().unwrap().game.menu.rects["page"];
        let w = view.width();
        let top = view.min + egui::vec2(0.0, 5.0);
        let sens_more = egui::pos2(view.max.x - 96.0, top.y + 25.0);
        let vol_less = egui::pos2(view.max.x - 0.6 * w + 16.0, top.y + 75.0);
        let inv_arrow = egui::pos2(view.max.x - 16.0, top.y + 125.0);

        // 1. Toggle CameraYInverted Off -> On.
        time += 0.1;
        draw_menu(&mut game, &ctx, time, Some(inv_arrow));
        step_worker(&mut game, &ctx);
        let after_on = read_client_ugs(&game);
        assert!(after_on.inverted, "CameraYInverted should become true: {after_on:?}");
        let published_on = game.play.as_ref().unwrap().presentation.as_ref().unwrap().settings.unwrap();
        assert!(published_on.inverted, "PlayView.settings should publish inverted=true: {published_on:?}");

        // 2. Advance past the 1 s `shown` hold so the menu must read
        // PlayView.settings, then toggle CameraYInverted On -> Off.
        time += 2.0;
        draw_menu(&mut game, &ctx, time, None);
        time += 0.1;
        draw_menu(&mut game, &ctx, time, Some(inv_arrow));
        step_worker(&mut game, &ctx);
        let after_off = read_client_ugs(&game);
        assert!(!after_off.inverted, "CameraYInverted should toggle back to false: {after_off:?}");
        let published_off = game.play.as_ref().unwrap().presentation.as_ref().unwrap().settings.unwrap();
        assert!(!published_off.inverted, "PlayView.settings should publish inverted=false: {published_off:?}");

        // 3. Increment Camera Sensitivity and decrement Volume, then verify
        // both update on the client VM and publish back in PlayView.settings.
        time += 2.0;
        draw_menu(&mut game, &ctx, time, Some(sens_more));
        step_worker(&mut game, &ctx);
        let after_sens = read_client_ugs(&game);
        assert!(
            after_sens.sensitivity > initial.sensitivity + 0.01,
            "MouseSensitivity should increase: {} -> {}",
            initial.sensitivity,
            after_sens.sensitivity
        );
        let published_sens = game.play.as_ref().unwrap().presentation.as_ref().unwrap().settings.unwrap();
        assert!((published_sens.sensitivity - after_sens.sensitivity).abs() < 1e-4);

        time += 2.0;
        draw_menu(&mut game, &ctx, time, Some(vol_less));
        step_worker(&mut game, &ctx);
        let after_vol = read_client_ugs(&game);
        assert!(
            after_vol.volume < initial.volume - 0.05,
            "MasterVolume should decrease: {} -> {}",
            initial.volume,
            after_vol.volume
        );
        let published_vol = game.play.as_ref().unwrap().presentation.as_ref().unwrap().settings.unwrap();
        assert!((published_vol.volume - after_vol.volume).abs() < 1e-4);

        game.stop_play(&mut ());
    }

    /// The menu is drawn on this thread and the client's scripts run on
    /// another. A reset they turned off (SetCore ResetButtonCallback) is off
    /// here too, and its question closes if it was up.
    #[test]
    fn a_reset_turned_off_by_the_workers_client_is_off_in_the_menu() {
        use crate::play::game::game_menu::MenuPage;

        let mut game = Game::new(None);
        game.keep_game_settings = false;
        game.fixed_dt = Some(1.0 / 60.0);
        game.start_play_threaded(RunMode::Play, &mut (), false, None);
        let ctx = egui::Context::default();
        ctx.set_fonts(rustudio_engine::ti::build_font_definitions(&Default::default()));
        let rect = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1200.0, 800.0));
        let mut frame = |game: &mut Game, events: Vec<egui::Event>| {
            let raw = egui::RawInput { screen_rect: Some(rect), events, ..Default::default() };
            ctx.run_ui(raw, |ui| game.game_menu(ui, rect)).textures_delta.clear();
        };
        let set = |game: &mut Game, value: &str| {
            let code = format!("game.StarterGui:SetCore('ResetButtonCallback', {value})");
            assert_eq!(game.run_luau(Side::Client, &code), None);
            for _ in 0..3 {
                game.play_tick(&egui::Context::default(), 1.0 / 60.0, &mut (), false, false);
                game.play_thread.as_ref().unwrap().worker.submit(|_, _| ()).unwrap().recv().unwrap();
            }
        };
        let page = |game: &Game| game.play.as_ref().unwrap().game.menu.page;
        for _ in 0..2 {
            set(&mut game, "true");
        }
        game.toggle_game_menu();
        game.play.as_mut().unwrap().game.menu.changed_at = None;
        frame(&mut game, Vec::new());
        let button = game.play.as_ref().unwrap().game.menu.rects["reset"].center();
        let mut click = |game: &mut Game| {
            for pressed in [true, false] {
                let press = egui::Event::PointerButton {
                    pos: button,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                };
                frame(game, vec![egui::Event::PointerMoved(button), press]);
            }
            page(game)
        };

        set(&mut game, "false");
        assert_eq!(click(&mut game), MenuPage::People);
        set(&mut game, "true");
        assert_eq!(click(&mut game), MenuPage::ConfirmReset);
        set(&mut game, "false");
        assert!(game.game_menu_keys(&[egui::Key::Enter]));
        let g = &game.play.as_ref().unwrap().game;
        assert_eq!((g.menu.page, g.menu_open, g.reset_request), (MenuPage::People, true, false));
        game.stop_play(&mut ());
    }

    #[test]
    fn async_play_start_finishes_via_poll_without_blocking() {
        let mut game = Game::new(None);
        game.start_play_threaded_async(RunMode::Run, &mut (), false, None);
        assert!(game.is_play_starting());
        assert!(!game.is_playing());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while game.poll_play_start(&mut ()) {
            assert!(std::time::Instant::now() < deadline, "async play startup timed out");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(!game.is_play_starting());
        assert!(game.is_playing());
        assert!(game.has_play_worker());
        // Worker's throwaway saved_doc DOM was discarded to avoid holding a duplicate copy.
        let worker_saved_len = game.on_play_worker(|g| g.play_saved_doc().map_or(0, |d| d.dom.len())).unwrap();
        assert!(worker_saved_len <= 1, "worker saved_doc should be a placeholder, got {worker_saved_len}");
        game.stop_play(&mut ());
        assert!(!game.is_playing());
    }

    #[test]
    fn async_play_start_can_be_cancelled_mid_boot() {
        let mut game = Game::new(None);
        game.start_play_threaded_async(RunMode::Run, &mut (), false, None);
        assert!(game.is_play_starting());
        game.cancel_play_start();
        assert!(!game.is_play_starting());
        assert!(!game.is_playing());
    }

    #[test]
    fn repeated_play_presses_and_cancel_mid_solo_boot_recover() {
        let mut game = Game::new(None);
        game.default_player_scripts = false;
        game.keep_game_settings = false;
        game.start_play_threaded_async(RunMode::Play, &mut (), false, None);
        // Pressing Play again while booting must be a no-op.
        game.start_play_threaded_async(RunMode::Play, &mut (), false, None);
        assert!(game.is_play_starting());
        game.cancel_play_start();
        assert!(!game.is_play_starting() && !game.is_playing());
        // Starting again right after cancel succeeds and ignores extra Play presses.
        game.start_play_threaded_async(RunMode::Play, &mut (), false, None);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
        while game.poll_play_start(&mut ()) {
            assert!(std::time::Instant::now() < deadline, "second solo start timed out");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(game.is_playing());
        game.start_play_threaded_async(RunMode::Play, &mut (), false, None);
        game.stop_play(&mut ());
        assert!(!game.is_playing());
    }

    /// ThreadedPlay mirrors the client document into a new `Document` with a
    /// distinct `doc.id`. StyleSheet properties written on the worker thread
    /// must still be visible when `Gui::draw` lays out the mirrored `game.doc`
    /// on the main thread (CoreGui Escape Menu, Chat, PlayerList).
    #[test]
    fn styled_properties_render_on_mirrored_play_document() {
        use rbx_dom_weak::types::{UDim, UDim2};
        let mut game = Game::new(None);
        let sg_parent = game.doc.find_child(game.doc.dom.root_ref(), "StarterGui").unwrap();
        let sg = game.doc.dom.insert(sg_parent, InstanceBuilder::new("ScreenGui").with_name("StyledTestGui"));
        let sheet = game.doc.dom.insert(sg, InstanceBuilder::new("StyleSheet").with_name("Sheet"));
        let _rule = game.doc.dom.insert(
            sheet,
            InstanceBuilder::new("StyleRule").with_name("Rule").with_property("Selector", ".StyledBtn"),
        );
        let _link = game.doc.dom.insert(
            sg,
            InstanceBuilder::new("StyleLink").with_property("StyleSheet", sheet),
        );
        let _frame = game.doc.dom.insert(
            sg,
            InstanceBuilder::new("Frame")
                .with_name("Btn")
                .with_property("Size", UDim2::new(UDim::new(0.0, 0), UDim::new(0.0, 0))),
        );
        let _script = game.doc.dom.insert(
            sg,
            InstanceBuilder::new("LocalScript").with_name("Apply").with_property(
                "Source",
                r#"
local sg = script.Parent
sg:WaitForChild("Sheet"):WaitForChild("Rule"):SetProperties({ Size = UDim2.fromOffset(180, 44) })
sg:WaitForChild("Btn"):AddTag("StyledBtn")
"#,
            ),
        );
        game.fixed_dt = Some(1.0 / 60.0);
        game.start_play_threaded(RunMode::Play, &mut (), false, None);
        let mut found = None;
        let ctx = egui::Context::default();
        let mut gui = rustudio_engine::gui::Gui::default();
        let mut store = rustudio_core::assets::AssetStore::default();
        let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1280.0, 720.0));
        for _ in 0..40 {
            game.threaded_step(PlayKeyboard::unfocused(), 1.0 / 60.0, &mut ());
            let mut out = ctx.run_ui(Default::default(), |ui| {
                let painter = ui.painter();
                gui.draw(
                    ui.ctx(),
                    painter,
                    rustudio_engine::gui::DrawIn {
                        render_state: None,
                        doc: &game.doc,
                        cam: &game.cam,
                        rect,
                        store: &mut store,
                        doc_dir: None,
                        playing: true,
                        fixed_step: true,
                        roots: rustudio_engine::gui::Roots::View,
                    },
                );
            });
            out.textures_delta.clear();
            for inst in game.doc.dom.descendants_of(game.doc.dom.root_ref()) {
                if inst.name == "Btn" && inst.class == "Frame" {
                    if let Some(b) = gui.layout.get(&inst.referent()) {
                        if (b.size[0] - 180.0).abs() < 1.0 && (b.size[1] - 44.0).abs() < 1.0 {
                            found = Some(b.size);
                            break;
                        }
                    }
                }
            }
            if found.is_some() {
                break;
            }
        }
        let diag = {
            let sh = rustudio_engine::gui::share();
            let btns: Vec<_> = game
                .doc
                .dom
                .descendants_of(game.doc.dom.root_ref())
                .into_iter()
                .filter(|i| i.name == "Btn" && i.class == "Frame")
                .map(|i| (i.referent(), gui.layout.get(&i.referent()).map(|b| b.size)))
                .collect();
            format!(
                "mirror_doc_id={} aliases={:?} styled_docs={:?} btns={:?} log={:?}",
                game.doc.id,
                sh.styled_doc_alias,
                sh.styled_by_doc.iter().map(|(&k, v)| (k, v.len())).collect::<Vec<_>>(),
                btns,
                game.log.iter().map(|l| &l.text).collect::<Vec<_>>(),
            )
        };
        game.stop_play(&mut ());
        assert!(
            found.is_some(),
            "ThreadedPlay mirror must inherit StyleSheet properties from the live client doc ({diag})"
        );
    }

    #[test]
    fn styled_snapshot_isolates_mirror_from_later_source_mutations_and_cleans_up() {
        use rbx_dom_weak::types::{UDim, UDim2, Variant};
        use rustudio_engine::runtime::{Runtime, World};
        let mut src_doc = Document::new_place();
        let src_id = src_doc.id;
        let players = src_doc
            .find_child(src_doc.dom.root_ref(), "Players")
            .unwrap_or_else(|| {
                src_doc
                    .dom
                    .insert(src_doc.dom.root_ref(), InstanceBuilder::new("Players").with_name("Players"))
            });
        let player = src_doc
            .dom
            .insert(players, InstanceBuilder::new("Player").with_name("Player"));
        src_doc
            .dom
            .get_by_ref_mut(players)
            .unwrap()
            .properties
            .insert(rbx_dom_weak::ustr("LocalPlayer"), Variant::Ref(player));
        let sg_parent = src_doc
            .dom
            .insert(player, InstanceBuilder::new("PlayerGui").with_name("PlayerGui"));
        let sg = src_doc.dom.insert(sg_parent, InstanceBuilder::new("ScreenGui").with_name("SnapGui"));
        let sheet = src_doc.dom.insert(sg, InstanceBuilder::new("StyleSheet").with_name("Sheet"));
        let _rule = src_doc.dom.insert(
            sheet,
            InstanceBuilder::new("StyleRule").with_name("Rule").with_property("Selector", ".SnapBtn"),
        );
        let _link = src_doc.dom.insert(
            sg,
            InstanceBuilder::new("StyleLink").with_property("StyleSheet", sheet),
        );
        let frame = src_doc.dom.insert(
            sg,
            InstanceBuilder::new("Frame")
                .with_name("Btn")
                .with_property("Size", UDim2::new(UDim::new(0.0, 0), UDim::new(0.0, 0))),
        );
        let mirror_doc = Document::from_play_dom(src_doc.dom.clone(), "mirror".into());
        let mirror_id = mirror_doc.id;

        let rt = Runtime::new().unwrap();
        let mut w = World::new(src_doc, RunMode::Play);
        w.side = Side::Client;
        rt.enter(w);
        rt.bind_globals().unwrap();
        rt.lua
            .load(
                r#"
                local sg = game:GetService("Players").LocalPlayer:WaitForChild("PlayerGui"):WaitForChild("SnapGui")
                _G.rule = sg:WaitForChild("Sheet"):WaitForChild("Rule")
                _G.rule:SetProperties({ Size = UDim2.fromOffset(120, 40) })
                sg:WaitForChild("Btn"):AddTag("SnapBtn")
                "#,
            )
            .exec()
            .unwrap();
        rt.step(1.0 / 60.0);
        rustudio_engine::runtime::domains::gui_input::restyle_dt(&rt.lua, 1.0 / 60.0);

        // Capture tick-1 StyleSheet snapshot on the simulation side.
        let snap1 = rustudio_engine::gui::capture_styled_snapshot(src_id);

        // Advance simulation to tick 2, mutating the StyleSheet rule on src_id.
        rt.lua
            .load("_G.rule:SetProperties({ Size = UDim2.fromOffset(320, 90) })")
            .exec()
            .unwrap();
        rt.step(1.0 / 60.0);
        rustudio_engine::runtime::domains::gui_input::restyle_dt(&rt.lua, 1.0 / 60.0);
        let src_doc = rt.leave().doc.unwrap();

        // Applying snap1 onto mirror_doc must lay out tick-1's 120x40 without tearing to 320x90.
        rustudio_engine::gui::apply_styled_snapshot(mirror_id, snap1);
        let draw_size = |doc: &Document| -> [f32; 2] {
            let ctx = egui::Context::default();
            let mut gui = rustudio_engine::gui::Gui::default();
            let mut store = rustudio_core::assets::AssetStore::default();
            let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1280.0, 720.0));
            let cam = rustudio_render::camera::Camera::default();
            let mut out = ctx.run_ui(Default::default(), |ui| {
                let painter = ui.painter();
                gui.draw(
                    ui.ctx(),
                    painter,
                    rustudio_engine::gui::DrawIn {
                        render_state: None,
                        doc,
                        cam: &cam,
                        rect,
                        store: &mut store,
                        doc_dir: None,
                        playing: true,
                        fixed_step: true,
                        roots: rustudio_engine::gui::Roots::View,
                    },
                );
            });
            out.textures_delta.clear();
            gui.layout.get(&frame).expect("styled frame must lay out").size
        };
        let mirror_sz = draw_size(&mirror_doc);
        assert!(
            (mirror_sz[0] - 120.0).abs() < 1.0 && (mirror_sz[1] - 40.0).abs() < 1.0,
            "mirror doc must retain tick-1 snapshot 120x40 after source mutation, got {mirror_sz:?}"
        );
        let src_sz = draw_size(&src_doc);
        assert!(
            (src_sz[0] - 320.0).abs() < 1.0 && (src_sz[1] - 90.0).abs() < 1.0,
            "source doc must lay out tick-2 320x90, got {src_sz:?}"
        );
        let _ = Variant::Bool(true);

        // Cleanup must remove styled_by_doc entries for finished/dropped documents.
        rustudio_engine::gui::clear_styled_doc(mirror_id);
        rustudio_engine::gui::clear_styled_doc(src_id);
        let sh = rustudio_engine::gui::share();
        assert!(!sh.styled_by_doc.contains_key(&mirror_id));
        assert!(!sh.styled_by_doc.contains_key(&src_id));
        assert!(!sh.styled_doc_alias.contains_key(&mirror_id));
    }

    /// A StyleSheet's `::UIListLayout` is a detached component the worker
    /// creates; the presentation mirror `Gui::draw` lays out has no such
    /// instance. Its host must still lay its children out in a row there
    /// (ExperienceChat's input bar and the escape menu are Foundation rows:
    /// without it the bar's text box was 0 wide and wrapped a character a
    /// line, the menu's buttons piled up in a corner).
    #[test]
    fn styled_list_layout_lays_out_on_mirrored_play_document() {
        use rbx_dom_weak::types::{UDim, UDim2};
        let mut game = Game::new(None);
        let sg_parent = game.doc.find_child(game.doc.dom.root_ref(), "StarterGui").unwrap();
        let sg = game.doc.dom.insert(sg_parent, InstanceBuilder::new("ScreenGui").with_name("StyledRowGui"));
        let sheet = game.doc.dom.insert(sg, InstanceBuilder::new("StyleSheet").with_name("Sheet"));
        game.doc.dom.insert(
            sheet,
            InstanceBuilder::new("StyleRule").with_name("Row").with_property("Selector", ".Row::UIListLayout"),
        );
        game.doc.dom.insert(sg, InstanceBuilder::new("StyleLink").with_property("StyleSheet", sheet));
        let row = game.doc.dom.insert(
            sg,
            InstanceBuilder::new("Frame")
                .with_name("RowFrame")
                .with_property("Size", UDim2::new(UDim::new(0.0, 300), UDim::new(0.0, 40))),
        );
        for (name, order) in [("A", 1), ("B", 2)] {
            game.doc.dom.insert(
                row,
                InstanceBuilder::new("Frame")
                    .with_name(name)
                    .with_property("LayoutOrder", order)
                    .with_property("Size", UDim2::new(UDim::new(0.0, 50), UDim::new(0.0, 20))),
            );
        }
        game.doc.dom.insert(
            sg,
            InstanceBuilder::new("LocalScript").with_name("Apply").with_property(
                "Source",
                r#"
local sg = script.Parent
sg:WaitForChild("Sheet"):WaitForChild("Row"):SetProperties({ FillDirection = Enum.FillDirection.Horizontal, SortOrder = Enum.SortOrder.LayoutOrder })
sg:WaitForChild("RowFrame"):AddTag("Row")
"#,
            ),
        );
        game.fixed_dt = Some(1.0 / 60.0);
        game.start_play_threaded(RunMode::Play, &mut (), false, None);
        let ctx = egui::Context::default();
        let mut gui = rustudio_engine::gui::Gui::default();
        let mut store = rustudio_core::assets::AssetStore::default();
        let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1280.0, 720.0));
        let mut gap = None;
        for _ in 0..40 {
            game.threaded_step(PlayKeyboard::unfocused(), 1.0 / 60.0, &mut ());
            let mut out = ctx.run_ui(Default::default(), |ui| {
                gui.draw(
                    ui.ctx(),
                    ui.painter(),
                    rustudio_engine::gui::DrawIn {
                        render_state: None,
                        doc: &game.doc,
                        cam: &game.cam,
                        rect,
                        store: &mut store,
                        doc_dir: None,
                        playing: true,
                        fixed_step: true,
                        roots: rustudio_engine::gui::Roots::View,
                    },
                );
            });
            out.textures_delta.clear();
            // (the PlayerGui copy: StarterGui's is not laid out)
            let pos = |name: &str| {
                game.doc
                    .dom
                    .descendants_of(game.doc.dom.root_ref())
                    .into_iter()
                    .filter(|i| i.name == name && game.doc.dom.get_by_ref(i.parent()).is_some_and(|p| p.name == "RowFrame"))
                    .find_map(|i| gui.layout.get(&i.referent()).map(|b| b.pos))
            };
            if let (Some(a), Some(b)) = (pos("A"), pos("B")) {
                gap = Some([b[0] - a[0], b[1] - a[1]]);
                if gap == Some([50.0, 0.0]) {
                    break;
                }
            }
        }
        game.stop_play(&mut ());
        assert_eq!(gap, Some([50.0, 0.0]), "B beside A in the styled row on the mirror");
    }

    /// An edit to a client's mirror made before that client's next frame is
    /// drained in the same UI pass still reaches the client, and only it.
    #[test]
    fn client_window_edits_reach_only_their_client_thread() {
        let mut game = Game::new(None);
        game.default_player_scripts = false;
        let ws = game.doc.workspace().unwrap();
        game.doc.insert(ws, InstanceBuilder::new("Part").with_name("Target").with_property("Anchored", true));
        game.start_play_multi_threaded(2, &mut (), false, None);
        let _ = game.on_play_worker(|g| {
            let s = g.play.as_mut().unwrap();
            s.multi_window = true;
            s.showing = Side::Server;
        });
        let find = |doc: &Document| doc.workspace().and_then(|ws| doc.find_named(ws, "Target"));
        let until = |game: &mut Game, what: &str, done: &mut dyn FnMut(&mut Game) -> bool| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
            loop {
                game.frame_no += 1;
                game.threaded_step(PlayKeyboard::unfocused(), 1.0 / 60.0, &mut ());
                if done(game) {
                    return;
                }
                assert!(std::time::Instant::now() < deadline, "{what}");
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        };
        until(&mut game, "both windows show the part", &mut |g| {
            g.drain_play_clients_for_render(None);
            let s = g.play.as_ref().unwrap();
            s.multi_window && s.client_windows.len() == 2 && s.client_windows.iter().all(|w| find(&w.doc).is_some())
        });

        // (windows made this late are in the order their first frames came)
        let id = game.play_thread.as_ref().unwrap().local_clients[0].client_id;
        let windows = &mut game.play.as_mut().unwrap().client_windows;
        windows.sort_by_key(|w| w.client_id != id);
        let win = &mut windows[0];
        let part = find(&win.doc).unwrap();
        win.doc.set_prop_live(part, rbx_dom_weak::ustr("Transparency"), Variant::Float32(0.5));
        win.doc.selection = vec![part];
        std::thread::sleep(std::time::Duration::from_millis(60));
        game.frame_no += 1;
        game.drain_play_clients_for_render(Some(0));

        let at = |v: &str| format!("assert(workspace.Target.Transparency == {v})");
        until(&mut game, "the client heard the edit", &mut |g| {
            g.threaded_luau_client(0, &at("0.5"), rustudio_engine::runtime::security::COMMAND).is_none()
        });
        let other = game.threaded_luau_client(1, &at("0"), rustudio_engine::runtime::security::COMMAND);
        assert_eq!(other, None, "the other client");
        let server = game.threaded_luau(Side::Server, &at("0"), rustudio_engine::runtime::security::COMMAND);
        assert_eq!(server, None, "the server");
        assert_eq!(game.play.as_ref().unwrap().client_windows[0].doc.selection, vec![part]);

        // The server's own selection reaches the server's DataModel.
        let part = find(&game.doc).unwrap();
        game.doc.selection = vec![part];
        until(&mut game, "the server heard the selection", &mut |g| {
            g.on_play_worker(|g| g.doc.selection.clone()) == Some(vec![part])
        });
        game.stop_play(&mut ());
    }

    /// Parallel multi-client Play (`fixed_dt = None`, 2 clients): each client
    /// runs on its own OS thread via `LocalTransport`, replicates instances and
    /// RemoteEvents with the server, evaluates client Luau independently,
    /// switches views cleanly, and tears down all threads without deadlock.
    #[test]
    fn parallel_local_multi_client_replicates_remotes_and_stops_cleanly() {
        let mut game = Game::new(None);
        let rs = game
            .doc
            .find_child(game.doc.dom.root_ref(), "ReplicatedStorage")
            .unwrap();
        let sss = game
            .doc
            .find_child(game.doc.dom.root_ref(), "ServerScriptService")
            .unwrap();
        let sps = game
            .doc
            .find_child(game.doc.dom.root_ref(), "StarterPlayer")
            .and_then(|sp| game.doc.find_child(sp, "StarterPlayerScripts"))
            .unwrap();
        game.doc
            .dom
            .insert(rs, InstanceBuilder::new("RemoteEvent").with_name("Ping"));
        game.doc.dom.insert(
            sss,
            InstanceBuilder::new("Script")
                .with_name("PongServer")
                .with_property(
                    "Source",
                    r#"
                    local ping = game:GetService("ReplicatedStorage"):WaitForChild("Ping")
                    _G.heard = {}
                    ping.OnServerEvent:Connect(function(plr, tag)
                        _G.heard[plr.Name] = tag
                        ping:FireClient(plr, "pong:" .. tag)
                    end)
                    "#,
                ),
        );
        game.doc.dom.insert(
            sps,
            InstanceBuilder::new("LocalScript")
                .with_name("PingClient")
                .with_property(
                    "Source",
                    r#"
                    local plr = game:GetService("Players").LocalPlayer
                    local ping = game:GetService("ReplicatedStorage"):WaitForChild("Ping")
                    _G.reply = nil
                    _G.waited = false
                    ping.OnClientEvent:Connect(function(msg)
                        _G.reply = msg
                    end)
                    task.spawn(function()
                        wait()
                        _G.waited = true
                    end)
                    ping:FireServer(plr.Name)
                    "#,
                ),
        );
        // Real-time (fixed_dt = None) activates parallel client threads.
        assert!(game.fixed_dt.is_none());
        game.start_play_multi_threaded(2, &mut (), false, None);
        assert!(game.has_play_worker());
        assert!(
            game.play_thread.as_ref().is_some_and(|t| t.parallel_clients && t.local_clients.len() == 2),
            "expected 2 parallel local client workers"
        );

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
        let mut ok = false;
        while std::time::Instant::now() < deadline {
            game.threaded_step(PlayKeyboard::unfocused(), 1.0 / 60.0, &mut ());
            let r1 = game
                .threaded_luau_client(
                    0,
                    "error('R=' .. tostring(_G.reply) .. ':' .. tostring(_G.waited), 0)",
                    rustudio_engine::runtime::security::GAME,
                )
                .unwrap_or_default();
            let r2 = game
                .threaded_luau_client(
                    1,
                    "error('R=' .. tostring(_G.reply) .. ':' .. tostring(_G.waited), 0)",
                    rustudio_engine::runtime::security::GAME,
                )
                .unwrap_or_default();
            if r1.contains("R=pong:Player1:true") && r2.contains("R=pong:Player2:true") {
                ok = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(ok, "both parallel client threads should complete RemoteEvent round-trips");

        assert!(
            game.log.iter().any(|l| l.text.contains("1 server and 2 clients running")),
            "expected startup banner with 2 clients"
        );
        assert!(
            !game.doc.title.contains("(Play: Server) (Play:"),
            "client title should not duplicate server suffix: {}",
            game.doc.title
        );

        // Switch single-window target between Player2, Server, and Player1.
        game.show_worker_target(Side::Client, 1, &mut ());
        assert_eq!(game.play.as_ref().unwrap().showing, Side::Client);
        assert_eq!(game.play.as_ref().unwrap().viewed_client, 1);
        game.show_worker_target(Side::Server, 0, &mut ());
        assert_eq!(game.play.as_ref().unwrap().showing, Side::Server);
        game.show_worker_target(Side::Client, 0, &mut ());
        assert_eq!(game.play.as_ref().unwrap().viewed_client, 0);

        game.stop_play(&mut ());
        assert!(!game.is_playing());
        assert!(!game.has_play_worker());
    }

    /// Real-time parallel Play (`fixed_dt = None`) runs the server worker on
    /// its own self-paced 60 Hz loop so Main thread stalls (VSync double-vblank,
    /// UI layout, GPU) cannot freeze server Heartbeat or server->client
    /// replication, while RPCs and `stop_play` still run promptly.
    #[test]
    fn parallel_play_worker_self_paces_while_main_is_idle() {
        let mut game = Game::new(None);
        let rs = game
            .doc
            .find_child(game.doc.dom.root_ref(), "ReplicatedStorage")
            .unwrap();
        let sss = game
            .doc
            .find_child(game.doc.dom.root_ref(), "ServerScriptService")
            .unwrap();
        let sps = game
            .doc
            .find_child(game.doc.dom.root_ref(), "StarterPlayer")
            .and_then(|sp| game.doc.find_child(sp, "StarterPlayerScripts"))
            .unwrap();
        game.doc
            .dom
            .insert(rs, InstanceBuilder::new("RemoteEvent").with_name("Beat"));
        game.doc.dom.insert(
            sss,
            InstanceBuilder::new("Script")
                .with_name("BeatServer")
                .with_property(
                    "Source",
                    r#"
                    local RunService = game:GetService("RunService")
                    local beat = game:GetService("ReplicatedStorage"):WaitForChild("Beat")
                    _G.server_ticks = 0
                    RunService.Heartbeat:Connect(function()
                        _G.server_ticks += 1
                        beat:FireAllClients(_G.server_ticks)
                    end)
                    "#,
                ),
        );
        game.doc.dom.insert(
            sps,
            InstanceBuilder::new("LocalScript")
                .with_name("BeatClient")
                .with_property(
                    "Source",
                    r#"
                    local beat = game:GetService("ReplicatedStorage"):WaitForChild("Beat")
                    _G.client_beats = 0
                    beat.OnClientEvent:Connect(function()
                        _G.client_beats += 1
                    end)
                    "#,
                ),
        );

        assert!(game.fixed_dt.is_none());
        game.start_play_threaded(RunMode::Play, &mut (), false, None);
        assert!(game.has_play_worker());
        assert!(game.play_thread.as_ref().is_some_and(|t| t.parallel_clients));

        // Do not count script installation as part of the idle window.
        // Even the initial join must complete without Main polling.
        let deadline = rustudio_core::time::Instant::now() + std::time::Duration::from_secs(15);
        while !game.parallel_client_joined() {
            assert!(rustudio_core::time::Instant::now() < deadline, "client failed to join without Main");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }

        let parse_count = |res: Option<String>, tag: &str| -> u64 {
            res.and_then(|s| {
                let idx = s.find(tag)?;
                let rest = &s[idx + tag.len()..];
                let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
                digits.parse::<u64>().ok()
            })
            .unwrap_or(0)
        };
        // Count only new events during the idle window without Main stepping.
        let game_id = rustudio_engine::runtime::security::GAME;
        assert_eq!(game.threaded_luau(Side::Server, "_G.server_ticks = 0", game_id), None);
        assert_eq!(game.threaded_luau_client(0, "_G.client_beats = 0", game_id), None);
        // Poll the counters until both thresholds are met or the deadline passes. The
        // deadline only bounds slow (loaded debug) runs; the assertions below decide.
        let poll_deadline = rustudio_core::time::Instant::now() + std::time::Duration::from_secs(5);
        let (server_ticks, client_beats) = loop {
            let server_ticks = parse_count(
                game.threaded_luau(
                    Side::Server,
                    "error('ST=' .. tostring(_G.server_ticks or 0), 0)",
                    game_id,
                ),
                "ST=",
            );
            let client_beats = parse_count(
                game.threaded_luau_client(
                    0,
                    "error('CB=' .. tostring(_G.client_beats or 0), 0)",
                    game_id,
                ),
                "CB=",
            );
            if (server_ticks >= 10 && client_beats >= 5)
                || rustudio_core::time::Instant::now() >= poll_deadline
            {
                break (server_ticks, client_beats);
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        };
        assert!(
            server_ticks >= 10,
            "self-paced server should tick autonomously while Main is idle (got {server_ticks})"
        );
        assert!(
            client_beats >= 5,
            "client should receive server RemoteEvents while Main is idle (got {client_beats})"
        );

        // One Main poll drains queued publications cleanly, then Stop terminates promptly.
        game.threaded_step(PlayKeyboard::unfocused(), 1.0 / 60.0, &mut ());
        game.stop_play(&mut ());
        assert!(!game.is_playing());
        assert!(!game.has_play_worker());
    }

    #[test]
    fn stall_trace_writes_compact_breakdown_line() {
        let dir = std::env::temp_dir();
        let path = dir.join(format!("rustudio-stall-trace-test-{}.log", std::process::id()));
        let _ = std::fs::remove_file(&path);
        stall_trace::write_to_file(
            &path,
            12.345,
            format_args!(
                "CLIENT id=1 gap_ms=112.4 wait_ms=5.0 cmd_drain_ms=0.2 poll_assets_ms=0.1 recv_drain_ms=1.5 tick_ms=102.0 capture_ms=3.1 mailbox_ms=0.5 play_time_s=9.120 cmds_drained=2 host_msgs_drained=4"
            ),
        )
        .expect("write stall trace line");
        let text = std::fs::read_to_string(&path).expect("read stall trace line");
        let _ = std::fs::remove_file(&path);
        assert!(text.starts_with("t=12.345s CLIENT id=1 gap_ms=112.4 "), "{text}");
        assert!(text.contains("tick_ms=102.0") && text.contains("host_msgs_drained=4"), "{text}");
    }

    /// Real-time parallel Play Solo on a `StreamingEnabled` place where a t=0
    /// server script creates a nearby `Part` and >64 nearby parts trigger
    /// `apply_immediate_with_deferred` must keep the local client connected,
    /// spawn and replicate its character, and switch `CurrentCamera` to
    /// `Custom` following the `Humanoid`.
    #[test]
    fn parallel_solo_streaming_t0_part_and_backlog_stays_connected_with_custom_camera() {
        use rbx_dom_weak::types::{CFrame, Enum, Matrix3, Vector3};

        let mut game = Game::new(None);
        let root = game.doc.dom.root_ref();
        let ws = game.doc.workspace().unwrap();
        if let Some(inst) = game.doc.dom.get_by_ref_mut(ws) {
            inst.properties.insert(rbx_dom_weak::ustr("StreamingEnabled"), Variant::Bool(true));
            inst.properties.insert(rbx_dom_weak::ustr("StreamingMinRadius"), Variant::Int32(64));
            inst.properties.insert(rbx_dom_weak::ustr("StreamingTargetRadius"), Variant::Int32(1024));
            inst.properties.insert(
                rbx_dom_weak::ustr("StreamingIntegrityMode"),
                Variant::Enum(Enum::from_u32(3)),
            );
        }
        let spawn_cf = CFrame::new(Vector3::new(335.0, 12.91, 181.0), Matrix3::identity());
        game.doc.dom.insert(
            ws,
            InstanceBuilder::new("Part")
                .with_name("Floor")
                .with_property("Anchored", true)
                .with_property("Size", Vector3::new(64.0, 4.0, 64.0))
                .with_property("CFrame", CFrame::new(Vector3::new(335.0, 10.0, 181.0), Matrix3::identity())),
        );
        game.doc.dom.insert(
            ws,
            InstanceBuilder::new("SpawnLocation")
                .with_name("SpawnLocation")
                .with_property("Anchored", true)
                .with_property("Size", Vector3::new(8.0, 1.0, 8.0))
                .with_property("CFrame", spawn_cf),
        );
        let folder = game.doc.dom.insert(ws, InstanceBuilder::new("Folder").with_name("NearbyParts"));
        for i in 0..72 {
            game.doc.dom.insert(
                folder,
                InstanceBuilder::new("Part")
                    .with_name(format!("P{i}"))
                    .with_property("Anchored", true)
                    .with_property("Size", Vector3::new(2.0, 2.0, 2.0))
                    .with_property(
                        "CFrame",
                        CFrame::new(Vector3::new(325.0 + (i % 8) as f32, 15.0, 175.0), Matrix3::identity()),
                    ),
            );
        }
        let sss = game.doc.find_child(root, "ServerScriptService").unwrap();
        game.doc.dom.insert(
            sss,
            InstanceBuilder::new("Script")
                .with_name("StartupPart")
                .with_property(
                    "Source",
                    r#"
                    local p = Instance.new("Part")
                    p.Name = "StartupHitBox"
                    p.Size = Vector3.new(5, 3, 4)
                    p.Anchored = true
                    p.CanCollide = false
                    p.CFrame = CFrame.new(335, 15, 181)
                    p.Parent = workspace
                    "#,
                ),
        );

        assert!(game.fixed_dt.is_none());
        game.start_play_threaded(RunMode::Play, &mut (), false, None);
        assert!(game.has_play_worker());
        assert!(game.play_thread.as_ref().is_some_and(|t| t.parallel_clients));

        let game_id = rustudio_engine::runtime::security::GAME;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
        let mut last_probe = String::new();
        let mut ok = false;
        while std::time::Instant::now() < deadline {
            game.threaded_step(PlayKeyboard::unfocused(), 1.0 / 60.0, &mut ());
            let res = game
                .threaded_luau_client(
                    0,
                    r#"
                    local lp = game:GetService("Players").LocalPlayer
                    local cam = workspace.CurrentCamera
                    local ch = lp and lp.Character
                    local hrp = ch and ch:FindFirstChild("HumanoidRootPart")
                    local hum = ch and ch:FindFirstChildOfClass("Humanoid")
                    local hb = workspace:FindFirstChild("StartupHitBox")
                    local pos = hrp and hrp.Position
                    error(string.format(
                        "STATE char=%s hb=%s cam=%s subj=%s pos=%s",
                        tostring(ch ~= nil),
                        tostring(hb ~= nil),
                        tostring(cam and cam.CameraType),
                        tostring(cam and cam.CameraSubject == hum and hum ~= nil),
                        pos and string.format("%.1f,%.1f,%.1f", pos.X, pos.Y, pos.Z) or "nil"
                    ), 0)
                    "#,
                    game_id,
                )
                .unwrap_or_default();
            if !res.is_empty() {
                last_probe = res;
            }
            if last_probe.contains("STATE char=true hb=true cam=Enum.CameraType.Custom subj=true") {
                ok = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(15));
        }

        let logs: Vec<String> = game.log.iter().map(|l| l.text.clone()).collect();
        assert!(ok, "client did not reach spawned Custom camera state; last_probe={last_probe:?}, logs={logs:?}");
        assert!(
            !logs.iter().any(|l| l.contains("Invalid Play creation") || l.contains("Play peer 1 left") || l.contains("Stopped after 0.0 s")),
            "unexpected disconnect/stop log during parallel Play Solo: {logs:?}"
        );

        game.stop_play(&mut ());
        assert!(!game.is_playing());
        assert!(!game.has_play_worker());
    }

    #[test]
    fn parallel_clients_disabled_by_default_on_mobile_platforms() {
        use std::ffi::OsStr;
        assert!(parallel_clients_enabled(RunMode::Play, None, None, false, None));
        assert!(!parallel_clients_enabled(RunMode::Play, None, None, true, None));
        assert!(!parallel_clients_enabled(RunMode::Play, Some(2), None, true, None));
        assert!(parallel_clients_enabled(RunMode::Play, None, None, true, Some(OsStr::new("1"))));
        assert!(!parallel_clients_enabled(RunMode::Play, None, None, false, Some(OsStr::new("0"))));
        assert!(!parallel_clients_enabled(RunMode::Run, None, None, false, Some(OsStr::new("1"))));
        assert!(!parallel_clients_enabled(RunMode::Play, Some(0), None, false, Some(OsStr::new("1"))));
        assert!(!parallel_clients_enabled(RunMode::Play, None, Some(1.0 / 60.0), false, Some(OsStr::new("1"))));
    }
}
use egui::Rect;
use rbx_dom_weak::types::Ref;
use rustudio_core::{doc::{Document, Reader}, log::LogLine};
use rustudio_engine::{
    gui::{GuiBox, GuiEvent},
    runtime::{ext, RunMode, Side},
};
use rustudio_render::{
    camera::Camera,
    snapshot::{RenderSnapshot, SnapshotReceiver, SnapshotSource},
};

use crate::{
    editor_edits::{apply_doc_edits, take_doc_edits, EditorEdit},
    game::GameHost,
    keys::PhysicalKeys,
    play::{PlayKeyboard, PlaySession, game::{Flash, PlayInput}},
};

/// Information needed by the Play chrome and the game viewport. The
/// presentation copy contains no Runtime, simulated bodies, or Lua values.
#[derive(Clone)]
pub struct PlayView {
    pub(crate) has_character: bool,
    pub(crate) skip: rustc_hash::FxHashSet<Ref>,
    pub(crate) chat_on: bool,
    pub(crate) topbar_inset: Option<rustudio_engine::ltypes::LRect>,
    pub(crate) backpack_on: bool,
    pub(crate) emotes_on: bool,
    pub(crate) hotbar: Vec<rustudio_engine::gui::HotbarSlot>,
    status: String,
    /// The client's UserGameSettings (the in-game menu's Settings page
    /// shows them; the main thread has no client to ask).
    pub(crate) settings: Option<crate::play::game::game_menu::MenuSettings>,
    /// A script turned the menu's reset off (SetCore ResetButtonCallback).
    pub(crate) reset_off: bool,
    /// Completed physics steps of the session's world, `None` while in flight.
    pub(crate) sim_steps: Option<u64>,
}

struct ClientWindowFrame {
    client_id: u64,
    name: String,
    snapshot: Option<RenderSnapshot>,
    styled: rustudio_engine::gui::StyledSnapshot,
    mouse_behavior: u32,
    mouse_icon: bool,
    cursor_image: Option<String>,
    clickable: bool,
    kicked: Option<String>,
    core_scripts_active: bool,
    chat_on: bool,
    topbar_inset: Option<rustudio_engine::ltypes::LRect>,
    flashes: Vec<Flash>,
    has_character: bool,
    tb_ack_seq: u64,
}

#[derive(Default)]
struct SnapshotSources {
    main: SnapshotSource,
    /// Keyed by stable monotonic `client_id` so disconnecting one client never
    /// shifts another surviving client's delta snapshot base.
    clients: rustc_hash::FxHashMap<u64, SnapshotSource>,
    /// Previous `(Side, viewed_client)` captured on `main`, so `Replace`
    /// snapshots attach the exact `old_ref -> new_ref` rekey map.
    last_main: Option<(Side, usize)>,
}

struct Presentation {
    snapshot: Option<RenderSnapshot>,
    styled: rustudio_engine::gui::StyledSnapshot,
    skip_client_frames: bool,
    view: PlayView,
    time: f64,
    showing: Side,
    client_count: usize,
    viewed_client: usize,
    multi_client: bool,
    multi_window: bool,
    focused_client: Option<usize>,
    client_ids: Vec<u64>,
    client_names: Vec<String>,
    client_frames: Vec<ClientWindowFrame>,
    mouse_behavior: u32,
    mouse_icon: bool,
    camera_scriptable: bool,
    cursor_image: Option<String>,
    clickable: bool,
    kicked: Option<String>,
    /// The session's close (Stop) finished.
    close_done: bool,
    flashes: Vec<Flash>,
    /// Roblox's CoreScripts started on the worker's client (Escape and the
    /// Play chrome then belong to them, not rustudio's own menu).
    core_scripts_active: bool,
    tb_ack_seq: u64,
}

enum PublishedFrame {
    Updated(Presentation),
    Reuse,
    Stopped,
}

struct Publication {
    frame: PublishedFrame,
    log: Vec<LogLine>,
    end_test: Option<String>,
    scopes: Vec<(&'static str, f64, u64)>,
    follow_local_input: bool,
    publish_ui: Option<Box<dyn FnOnce() + Send>>,
    /// The coarse terrain levels' chunks the step changed, meshed on the
    /// worker (`Game::terrain_lod`).
    terrain_lod: Vec<rustudio_core::terrain::LodMesh>,
}

pub(crate) struct ThreadedPlay {
    worker: PlayWorker,
    pending: Option<Receiver<(Publication, SnapshotSources)>>,
    source: Option<SnapshotSources>,
    receiver: SnapshotReceiver,
    follow_local_input: bool,
    join_budget: std::time::Duration,
    /// The worker's steps outlast the display's join budget: the display
    /// polls instead of waiting until they come back under it.
    worker_overrunning: bool,
    /// When the step in flight was submitted.
    submitted: Option<std::time::Instant>,
    /// Running average of a step's submit-to-publication time, in seconds.
    step_secs: f32,
    /// One-shot keyboard taps of display frames the worker could not take.
    carried_taps: (bool, bool),
    deferred_dt: f32,
    queued_edits: Option<EditorEdits>,
    /// True when in-process multi-client Play runs each client on its own
    /// dedicated OS thread via `LocalTransport`.
    parallel_clients: bool,
    local_clients: Vec<LocalClientWorker>,
    local_showing: Side,
    local_viewed: usize,
    local_client_receiver: SnapshotReceiver,
    /// Whether the main viewport currently shows a client thread's document
    /// (so switching back to Server resets the server snapshot receiver).
    main_showing_local_client: bool,
    /// Present when `PlayWorker` runs its own self-paced 60 Hz simulation loop
    /// (`parallel_clients && fixed_dt.is_none()`), decoupling server physics
    /// and replication from Main's display/VSync cadence.
    server_mailbox: Option<Arc<Mutex<ServerMailbox>>>,
    /// Shared flag telling the self-paced server worker whether Main currently
    /// needs server viewport delta snapshots (`true` = skip main snapshot).
    skip_main_snapshot: Arc<AtomicBool>,
    /// Last `lua_prof_on()` state forwarded to the self-paced server worker.
    last_profile_lua: bool,
    /// Per-client previous `PhysicalKeys` snapshot on `Main` so
    /// `dispatch_local_clients` can flag urgent input edges for `JoinTracker`.
    last_sent_phys: rustc_hash::FxHashMap<u64, crate::keys::PhysicalKeys>,
    /// Latest `main.frame_no` drained for rendering so multi-client render
    /// passes stay coordinated within a single display frame.
    last_drained_frame: u64,
    /// True once `drain_local_clients` has run since the last
    /// `dispatch_local_clients` (handles hidden windows & unit tests where
    /// `render_client_window_opts` is not called and `frame_no` may stay 0).
    drained_since_dispatch: bool,
    /// Set by `drain_local_clients` when any local client requests Leave /
    /// `game:Shutdown()` so `threaded_step` can run `stop_play(host)` while
    /// `main.play` (`saved_doc` / `saved_cam`) is still intact.
    leave_requested: bool,
    /// Clients that ended by themselves, and how: `(client_id, name, how)`.
    failed_clients: Vec<(u64, String, String)>,
    /// Editor changes to a client's mirror found when its next frame arrived
    /// (made earlier in the same UI pass), waiting for the next dispatch:
    /// `(client_id, edits)`.
    early_client_edits: Vec<(u64, Vec<EditorEdit>)>,
    /// Luau chunks running on a client's thread: chunk id to client id.
    client_evals: rustc_hash::FxHashMap<u64, u64>,
    /// Opt-in `RUSTUDIO_STALL_TRACE` timestamps for Main client-frame staleness.
    stall_last_main_at: Option<rustudio_core::time::Instant>,
    stall_last_client_apply_at: Option<rustudio_core::time::Instant>,
    stall_last_emit_at: Option<rustudio_core::time::Instant>,
}

/// Target server simulation interval for self-paced parallel Play (60 Hz).
const SERVER_STEP_INTERVAL: std::time::Duration = std::time::Duration::from_nanos(16_666_667);
/// Minimum spacing between an urgent Guest→Host `CharacterControl` early wake
/// and the previous server step, preventing input bursts from spinning the
/// server while cutting worst-case key-edge wait from 16.67 ms to 6 ms.
const MIN_URGENT_SERVER_GAP: std::time::Duration = std::time::Duration::from_millis(6);
/// Maximum queued server delta snapshots waiting for the UI thread; once full,
/// the server keeps simulating at 60 Hz and defers capturing a fresh UI mirror
/// snapshot until Main drains, so simulation never stalls on UI VSync/hitches.
const MAX_QUEUED_SERVER_SNAPSHOTS: usize = 4;

#[derive(Default)]
struct ServerMailbox {
    publications: Vec<Publication>,
    stopped: bool,
}

impl ServerMailbox {
    fn snapshot_count(&self) -> usize {
        self.publications.iter().filter(|p| p.has_snapshot()).count()
    }

    fn push(&mut self, mut pub_: Publication) {
        if pub_.replaces_document() {
            let mut logs = Vec::new();
            let mut scopes = Vec::new();
            let mut terrain_lod = Vec::new();
            let mut end_test = None;
            let mut follow = false;
            let mut max_tb_ack_seq = 0u64;
            for old in self.publications.drain(..) {
                logs.extend(old.log);
                scopes.extend(old.scopes);
                terrain_lod.extend(old.terrain_lod);
                if end_test.is_none() {
                    end_test = old.end_test;
                }
                follow |= old.follow_local_input;
                if let PublishedFrame::Updated(old_p) = old.frame {
                    max_tb_ack_seq = max_tb_ack_seq.max(old_p.tb_ack_seq);
                }
            }
            logs.extend(pub_.log);
            scopes.extend(pub_.scopes);
            terrain_lod.extend(pub_.terrain_lod);
            pub_.log = logs;
            pub_.scopes = scopes;
            pub_.terrain_lod = terrain_lod;
            if pub_.end_test.is_none() {
                pub_.end_test = end_test;
            }
            pub_.follow_local_input |= follow;
            if let PublishedFrame::Updated(new_p) = &mut pub_.frame {
                new_p.tb_ack_seq = new_p.tb_ack_seq.max(max_tb_ack_seq);
            }
            self.publications.push(pub_);
            return;
        }
        if !pub_.has_snapshot() && !matches!(pub_.frame, PublishedFrame::Stopped) {
            if let Some(prev) = self.publications.last_mut() {
                if !prev.has_snapshot() && !matches!(prev.frame, PublishedFrame::Stopped) {
                    let old = std::mem::replace(prev, pub_);
                    let mut logs = old.log;
                    logs.extend(std::mem::take(&mut prev.log));
                    prev.log = logs;
                    let mut scopes = old.scopes;
                    scopes.extend(std::mem::take(&mut prev.scopes));
                    prev.scopes = scopes;
                    let mut terrain_lod = old.terrain_lod;
                    terrain_lod.extend(std::mem::take(&mut prev.terrain_lod));
                    prev.terrain_lod = terrain_lod;
                    if prev.end_test.is_none() {
                        prev.end_test = old.end_test;
                    }
                    prev.follow_local_input |= old.follow_local_input;
                    if prev.publish_ui.is_none() {
                        prev.publish_ui = old.publish_ui;
                    }
                    if let (PublishedFrame::Updated(old_p), PublishedFrame::Updated(new_p)) =
                        (old.frame, &mut prev.frame)
                    {
                        new_p.tb_ack_seq = new_p.tb_ack_seq.max(old_p.tb_ack_seq);
                        if !old_p.flashes.is_empty() {
                            let mut flashes = old_p.flashes;
                            flashes.extend(std::mem::take(&mut new_p.flashes));
                            new_p.flashes = flashes;
                        }
                    }
                    return;
                }
            }
        }
        self.publications.push(pub_);
    }
}

struct AutoStep {
    source: SnapshotSources,
    mailbox: Arc<Mutex<ServerMailbox>>,
    skip_main_snapshot: Arc<AtomicBool>,
    next_step_at: rustudio_core::time::Instant,
    last_step: rustudio_core::time::Instant,
}

fn run_auto_server_step(
    game: &mut Game,
    worker_host: &mut WorkerHost,
    auto: &mut AutoStep,
    urgent_early: bool,
) -> bool {
    let trace = stall_trace::enabled();
    let started = rustudio_core::time::Instant::now();
    let dt = started
        .duration_since(auto.last_step)
        .as_secs_f32()
        .clamp(1.0 / 240.0, rustudio_core::mech::MAX_FRAME_DT);
    auto.last_step = started;
    auto.next_step_at = if urgent_early {
        // Re-anchor 60 Hz phase cleanly from the early urgent step so
        // steady-state ticks never double-step or burst above 60 Hz.
        started + SERVER_STEP_INTERVAL
    } else {
        let target = auto.next_step_at + SERVER_STEP_INTERVAL;
        if target + SERVER_STEP_INTERVAL < started {
            started + SERVER_STEP_INTERVAL
        } else {
            target
        }
    };
    let mut poll_assets_ms = 0.0f64;
    let mut recv_peers_ms = 0.0f64;
    let mut step_play_ms = 0.0f64;
    let mut pub_peers_ms = 0.0f64;
    let updated = {
        let _tick = rustudio_core::bench::scope("gameplay_step");
        let t_poll = trace.then(rustudio_core::time::Instant::now);
        game.poll_assets();
        if let Some(t) = t_poll {
            poll_assets_ms = t.elapsed().as_secs_f64() * 1000.0;
        }
        let mut peers = std::mem::take(&mut worker_host.local_peers);
        {
            let _recv = rustudio_core::bench::scope("local_peers_recv");
            let t_recv = trace.then(rustudio_core::time::Instant::now);
            crate::play::network::receive_local_peers(game, &mut peers, worker_host);
            if let Some(t) = t_recv {
                recv_peers_ms = t.elapsed().as_secs_f64() * 1000.0;
            }
        }
        let mut published_peers = false;
        let t_step = trace.then(rustudio_core::time::Instant::now);
        let updated = game.step_play_with_pre_physics(
            dt,
            worker_host,
            &PlayKeyboard::unfocused(),
            true,
            |game, host| {
                let _pub = rustudio_core::bench::scope("local_peers_pub");
                let t_pub = trace.then(rustudio_core::time::Instant::now);
                crate::play::network::publish_local_peers(game, &mut peers, host);
                if let Some(t) = t_pub {
                    pub_peers_ms += t.elapsed().as_secs_f64() * 1000.0;
                }
                published_peers = true;
            },
        );
        if let Some(t) = t_step {
            step_play_ms = (t.elapsed().as_secs_f64() * 1000.0 - pub_peers_ms).max(0.0);
        }
        // When physics ran synchronously (no pending async job), `step_play_with_pre_physics`
        // already finished and replicated the current tick's poses AFTER `before_async_physics`
        // ran; publish immediately so local peers do not wait an extra 16.67 ms tick.
        if !published_peers || !game.play_worker_idle_due() {
            let _pub = rustudio_core::bench::scope("local_peers_pub");
            let t_pub = trace.then(rustudio_core::time::Instant::now);
            crate::play::network::publish_local_peers(game, &mut peers, worker_host);
            if let Some(t) = t_pub {
                pub_peers_ms += t.elapsed().as_secs_f64() * 1000.0;
            }
        }
        worker_host.local_peers = peers;
        game.update_close_state();
        game.own_tables(rustudio_core::mech::OWN_TABLE_AFTER_S[1]);
        updated
    };
    let _capture = rustudio_core::bench::scope("gameplay_capture");
    let t_cap = trace.then(rustudio_core::time::Instant::now);
    let queue_full = auto
        .mailbox
        .lock()
        .map(|mb| mb.snapshot_count() >= MAX_QUEUED_SERVER_SNAPSHOTS)
        .unwrap_or(false);
    let skip_snap = auto.skip_main_snapshot.load(Ordering::Relaxed) || queue_full;
    let ui = updated.then(|| worker_host.hooks.capture_play_ui(game)).flatten();
    let pub_ = Publication::capture_opts(
        game,
        &mut auto.source,
        worker_host.end_test.take(),
        updated,
        ui,
        skip_snap,
        true,
    );
    let still_running = !matches!(pub_.frame, PublishedFrame::Stopped);
    if rustudio_core::motion_trace::on() {
        rustudio_core::motion_trace::record(
            'W',
            format_args!("{:.3} {dt:.6} {}", started.elapsed().as_secs_f64() * 1000.0, u8::from(updated)),
        );
    }
    let capture_ms = t_cap.map_or(0.0, |t| t.elapsed().as_secs_f64() * 1000.0);
    drop(_capture);
    if let Ok(mut mb) = auto.mailbox.lock() {
        mb.push(pub_);
    }
    if trace {
        let total_ms = started.elapsed().as_secs_f64() * 1000.0;
        if total_ms > stall_trace::THRESHOLD_MS {
            let play_time_s = game.play.as_ref().map_or(0.0, |s| s.time);
            stall_trace::write_line(format_args!(
                "PLAY_WORKER total_ms={total_ms:.1} dt_ms={:.1} poll_assets_ms={poll_assets_ms:.1} recv_peers_ms={recv_peers_ms:.1} step_play_ms={step_play_ms:.1} pub_peers_ms={pub_peers_ms:.1} capture_ms={capture_ms:.1} play_time_s={play_time_s:.3} updated={}",
                f64::from(dt) * 1000.0,
                u8::from(updated),
            ));
        }
    }
    still_running
}

impl Drop for ThreadedPlay {
    fn drop(&mut self) {
        // Shut down parallel client threads before `self.worker` drops its
        // host peers, matching `stop_play_worker`.
        for lc in &mut self.local_clients {
            lc.signal_shutdown();
        }
        for lc in self.local_clients.drain(..) {
            let _ = lc.join();
        }
    }
}

/// Longest the display waits for a step in flight before it shows the last
/// publication again.
const JOIN_BUDGET: std::time::Duration = std::time::Duration::from_millis(33);
/// A display that stopped waiting waits again once the average step is
/// this far under `JOIN_BUDGET`, so it does not stall on every other step
/// of a worker that hovers around the budget.
const JOIN_RESUME: f32 = 0.75;

/// Non-blocking two-phase Play startup state machine so `android_main` (and
/// desktop UI) never stalls on avatar HTTP checks, `DataModelPatch.rbxm`,
/// DataModel replication, Physics init, or Luau compilation.
pub(crate) struct PendingPlayStart(PendingPlayStartInner);

enum PendingPlayStartInner {
    WaitAccount {
        mode: RunMode,
        multi_clients: Option<usize>,
        clear: bool,
        live_ids: Option<(u64, u64)>,
        started: rustudio_core::time::Instant,
        max: std::time::Duration,
        default_hq: bool,
    },
    WaitWorker { mode: RunMode, clear: bool, default_hq: bool, booting: BootingPlay },
}

/// A session's threads while its server loads the place.
struct BootingPlay {
    worker: PlayWorker,
    /// The server's first frame, and what its later ones continue from when
    /// it doesn't step on its own.
    startup_rx: Receiver<(Publication, Option<SnapshotSources>)>,
    parallel_clients: bool,
    local_clients: Vec<LocalClientWorker>,
    local_showing: Side,
    /// Where a server that steps on its own leaves its frames: from the
    /// moment its scripts have started, whenever the first one is shown.
    server_mailbox: Option<Arc<Mutex<ServerMailbox>>>,
    skip_main_snapshot: Arc<AtomicBool>,
}

struct WorkerHost {
    hooks: Box<dyn GameHost + Send>,
    end_test: Option<String>,
    /// In-process local peers hosted on this server worker thread (parallel
    /// multi-client Play). Empty for single-client / `fixed_dt` sessions.
    local_peers: Vec<crate::play::network::Peer>,
    /// Autonomous 60 Hz server stepping state for realtime parallel Play.
    auto_step: Option<AutoStep>,
    /// Coalesced flag set by Guest→Host `LocalWake` on urgent `CharacterControl` edges.
    host_wake_flag: Option<Arc<AtomicBool>>,
    /// Channel sender used to wake `PlayWorker::spawn`'s `recv_timeout` on urgent edges.
    wake_tx: Option<Sender<Job>>,
}

impl WorkerHost {
    fn bind_peer_wake(&self, peer: &crate::play::network::Peer) {
        let (Some(flag), Some(tx), Some(wake)) = (
            self.host_wake_flag.as_ref(),
            self.wake_tx.as_ref(),
            peer.host_wake_handle(),
        ) else {
            return;
        };
        let flag = Arc::clone(flag);
        let tx = tx.clone();
        wake.bind(move || {
            flag.store(true, Ordering::Release);
            let _ = tx.send(Box::new(|_, _| {}));
        });
    }
}

impl GameHost for WorkerHost {
    fn load_plugins(&mut self, runtime: &rustudio_engine::runtime::Runtime) {
        self.hooks.load_plugins(runtime);
    }

    fn unload_plugins(&mut self, runtime: &rustudio_engine::runtime::Runtime) {
        self.hooks.unload_plugins(runtime);
    }

    fn plugin_pins(&self, lua: &mlua::Lua) -> std::collections::HashSet<Ref> {
        self.hooks.plugin_pins(lua)
    }

    fn keep_play_layout(&self, old: &rustudio_engine::gui::GuiLayoutMap, new: &mut rustudio_engine::gui::GuiLayoutMap) {
        self.hooks.keep_play_layout(old, new);
    }

    fn end_test(&mut self, value: String, _: &[LogLine]) {
        self.end_test = Some(value);
    }
}

struct Input {
    keyboard: PlayKeyboard,
    phys: PhysicalKeys,
    viewport: Rect,
    native_safe_insets: [f32; 4],
    device: Option<crate::device_view::DeviceView>,
    input_flip: crate::game::InputFlip,
    controller_on: bool,
    editor_camera: Option<Camera>,
    frame_no: u64,
    profile_lua: bool,
    events: PlayInput,
    gui_events: Vec<GuiEvent>,
    gui_layout_delta: rustudio_engine::gui::GuiLayoutDelta,
    mouse_delta: glam::Vec2,
    mouse_moved: bool,
    mouse_move_processed: bool,
    mouse_buttons: Vec<(u8, bool, bool)>,
    touch_input: Vec<(crate::touch::TouchEvent, bool)>,
    wheel: Vec<f32>,
    wheel_processed: bool,
    menu_open: bool,
    menu_events: Vec<bool>,
    settings: Vec<String>,
    reset: bool,
    leave: bool,
    key_taps: Vec<(egui::Key, bool)>,
    active: bool,
    edits: EditorEdits,
    /// Multi-window mode: which Client OS window currently has focus (`None`
    /// when the Server window is focused).
    multi_window_focused: Option<Option<usize>>,
    /// Per-client GUI layout boxes and viewport rects from all open Client OS
    /// windows so every client keeps accurate AbsoluteSize/AbsolutePosition.
    client_gui_layouts: Vec<(usize, rustudio_engine::gui::GuiLayoutDelta)>,
    client_viewports: Vec<(usize, Rect)>,
    /// Per-client Full Quality (HQ) overrides keyed by `client_id`.
    client_full_quality: Vec<(u64, bool)>,
}

impl Input {
    /// Minimal server-only input frame used when clients run on dedicated
    /// `LocalClientWorker` threads.
    fn take_server_only(game: &mut Game, edits: EditorEdits) -> Self {
        let showing_server = game
            .play
            .as_ref()
            .is_some_and(|s| s.multi_window || s.showing == Side::Server);
        Self {
            keyboard: PlayKeyboard::unfocused(),
            phys: PhysicalKeys::default(),
            viewport: game.viewport_rect,
            native_safe_insets: game.native_safe_insets,
            device: game.device.clone(),
            input_flip: game.input_flip,
            controller_on: game.controller_on,
            editor_camera: showing_server.then(|| game.cam.clone()),
            frame_no: game.frame_no,
            profile_lua: rustudio_core::bench::lua_prof_on(),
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
            active: false,
            edits,
            multi_window_focused: None,
            client_gui_layouts: Vec::new(),
            client_viewports: Vec::new(),
            client_full_quality: Vec::new(),
        }
    }

    fn take(game: &mut Game, keyboard: PlayKeyboard, edits: EditorEdits) -> Self {
        let s = game.play.as_mut().expect("Play presentation session");
        if s.multi_window {
            let focused = s.focused_client;
            let mut client_gui_layouts = Vec::new();
            let mut client_viewports = Vec::new();
            let mut client_full_quality = Vec::with_capacity(s.client_windows.len());
            for (idx, win) in s.client_windows.iter_mut().enumerate() {
                client_full_quality.push((win.client_id, win.full_quality));
                if win.viewport_rect != Rect::NOTHING {
                    client_viewports.push((idx, win.viewport_rect));
                }
                if !win.pending_gui_layout_delta.is_empty() {
                    client_gui_layouts.push((idx, std::mem::take(&mut win.pending_gui_layout_delta)));
                }
                if focused != Some(idx) {
                    win.pending_keyboard = None;
                    win.pending_input = PlayInput::default();
                    win.pending_gui_events.clear();
                    win.pending_mouse_delta = glam::Vec2::ZERO;
                    win.pending_mouse_moved = false;
                    win.pending_mouse_move_processed = false;
                    win.pending_uis_mouse.clear();
                    win.pending_touch_input.clear();
                    win.pending_wheel.clear();
                    win.pending_wheel_processed = false;
                    win.pending_key_taps.clear();
                    win.pending_active = false;
                }
            }
            let (
                keyboard,
                phys,
                viewport,
                events,
                gui_events,
                mouse_delta,
                mouse_moved,
                mouse_move_processed,
                mouse_buttons,
                touch_input,
                wheel,
                wheel_processed,
                key_taps,
                active,
            ) = if let Some(idx) = focused.filter(|&i| i < s.client_windows.len()) {
                let win = &mut s.client_windows[idx];
                let kb = win.pending_keyboard.take().unwrap_or_else(PlayKeyboard::unfocused);
                let vp = if win.viewport_rect != Rect::NOTHING {
                    win.viewport_rect
                } else {
                    game.viewport_rect
                };
                (
                    kb,
                    win.phys.clone(),
                    vp,
                    std::mem::take(&mut win.pending_input),
                    std::mem::take(&mut win.pending_gui_events),
                    std::mem::take(&mut win.pending_mouse_delta),
                    std::mem::take(&mut win.pending_mouse_moved),
                    std::mem::take(&mut win.pending_mouse_move_processed),
                    std::mem::take(&mut win.pending_uis_mouse),
                    std::mem::take(&mut win.pending_touch_input),
                    std::mem::take(&mut win.pending_wheel),
                    std::mem::take(&mut win.pending_wheel_processed),
                    std::mem::take(&mut win.pending_key_taps),
                    std::mem::take(&mut win.pending_active),
                )
            } else {
                (
                    PlayKeyboard::unfocused(),
                    PhysicalKeys::default(),
                    game.viewport_rect,
                    PlayInput::default(),
                    Vec::new(),
                    glam::Vec2::ZERO,
                    false,
                    false,
                    Vec::new(),
                    Vec::new(),
                    Vec::new(),
                    false,
                    Vec::new(),
                    false,
                )
            };
            let p = &mut s.game;
            return Self {
                keyboard,
                phys,
                viewport,
                native_safe_insets: game.native_safe_insets,
                device: game.device.clone(),
                input_flip: game.input_flip,
                controller_on: game.controller_on,
                editor_camera: (s.showing == Side::Server).then(|| game.cam.clone()),
                frame_no: game.frame_no,
                profile_lua: rustudio_core::bench::lua_prof_on(),
                events,
                gui_events,
                gui_layout_delta: Default::default(),
                mouse_delta,
                mouse_moved,
                mouse_move_processed,
                mouse_buttons,
                touch_input,
                wheel,
                wheel_processed,
                menu_open: p.menu_open,
                menu_events: std::mem::take(&mut p.menu_events),
                settings: std::mem::take(&mut p.menu.lua),
                reset: std::mem::take(&mut p.reset_request),
                leave: std::mem::take(&mut p.leave_request),
                key_taps,
                active,
                edits,
                multi_window_focused: Some(focused),
                client_gui_layouts,
                client_viewports,
                client_full_quality,
            };
        }
        let p = &mut s.game;
        let gui_layout_delta = std::mem::take(&mut p.gui_layout_delta);
        Self {
            keyboard,
            phys: game.phys.clone(),
            viewport: game.viewport_rect,
            native_safe_insets: game.native_safe_insets,
            device: game.device.clone(),
            input_flip: game.input_flip,
            controller_on: game.controller_on,
            editor_camera: (s.showing == Side::Server).then(|| game.cam.clone()),
            frame_no: game.frame_no,
            profile_lua: rustudio_core::bench::lua_prof_on(),
            events: std::mem::take(&mut p.input),
            gui_events: std::mem::take(&mut p.gui_events),
            gui_layout_delta,
            mouse_delta: std::mem::take(&mut s.mouse_delta),
            mouse_moved: std::mem::take(&mut s.mouse_moved),
            mouse_move_processed: std::mem::take(&mut s.mouse_move_processed),
            mouse_buttons: std::mem::take(&mut p.uis_mouse),
            touch_input: std::mem::take(&mut p.touch_input),
            wheel: std::mem::take(&mut s.wheel),
            wheel_processed: std::mem::take(&mut s.wheel_processed),
            menu_open: p.menu_open,
            menu_events: std::mem::take(&mut p.menu_events),
            settings: std::mem::take(&mut p.menu.lua),
            reset: std::mem::take(&mut p.reset_request),
            leave: std::mem::take(&mut p.leave_request),
            key_taps: std::mem::take(&mut p.key_taps),
            active: std::mem::take(&mut p.input_active),
            edits,
            multi_window_focused: None,
            client_gui_layouts: Vec::new(),
            client_viewports: Vec::new(),
            client_full_quality: Vec::new(),
        }
    }

    fn apply(self, game: &mut Game) -> PlayKeyboard {
        rustudio_core::bench::set_lua_profiling(self.profile_lua);
        self.edits.apply(game);
        if let Some(focused) = self.multi_window_focused {
            game.set_focused_client(focused);
        }
        game.phys = self.phys;
        game.viewport_rect = self.viewport;
        game.native_safe_insets = self.native_safe_insets;
        game.device = self.device;
        game.input_flip = self.input_flip;
        game.controller_on = self.controller_on;
        if let Some(camera) = self.editor_camera {
            game.cam = camera;
        }
        game.frame_no = self.frame_no;
        if !self.client_gui_layouts.is_empty()
            || !self.client_viewports.is_empty()
            || !self.client_full_quality.is_empty()
        {
            game.server_front();
            let prev = game.play.as_ref().map_or(0, |s| s.active_client);
            for (cid, hq) in self.client_full_quality {
                let idx = game
                    .play
                    .as_ref()
                    .and_then(|s| s.client_ids.iter().position(|&id| id == cid));
                if let Some(idx) = idx {
                    game.swap_client(idx);
                    if let Some(s) = game.play.as_mut() {
                        s.full_quality = hq;
                    }
                }
            }
            for (idx, delta) in self.client_gui_layouts {
                game.swap_client(idx);
                if let Some(s) = game.play.as_mut() {
                    s.game.gui_layout_delta.merge(delta);
                }
            }
            for (idx, rect) in self.client_viewports {
                game.swap_client(idx);
                if let Some(s) = game.play.as_mut() {
                    if let Some(w) = s.client.as_mut().and_then(|c| c.world.as_mut()) {
                        w.input.view_size = [rect.width(), rect.height()];
                    }
                }
            }
            game.swap_client(prev);
            game.shown_front();
        }
        let multi_window = self.multi_window_focused.is_some();
        let target_idx = self.multi_window_focused.flatten();
        if multi_window {
            let Some(idx) = target_idx else {
                return self.keyboard;
            };
            game.server_front();
            let prev = game.play.as_ref().map_or(0, |s| s.active_client);
            game.swap_client(idx);
            let pointer = self.events.pointer.map(|pointer| game.resolve_play_pointer(pointer));
            let ray_clicks = self.events.ray_clicks.into_iter()
                .filter_map(|(pointer, button)| game.resolve_play_pointer(pointer).click.map(|(r, at)| (r, at, button)))
                .collect::<Vec<_>>();
            if let Some(s) = game.play.as_mut() {
                let p = &mut s.game;
                p.input.pointer = pointer;
                p.input.clicks.extend(self.events.clicks);
                p.input.clicks.extend(ray_clicks);
                p.input.buttons.extend(self.events.buttons);
                p.input.chat.extend(self.events.chat);
                p.input.slots.extend(self.events.slots);
                p.input.slot_moves.extend(self.events.slot_moves);
                p.input.drop_tool |= self.events.drop_tool;
                p.gui_events.extend(self.gui_events);
                s.mouse_delta += self.mouse_delta;
                s.mouse_moved |= self.mouse_moved;
                s.mouse_move_processed |= self.mouse_move_processed;
                p.uis_mouse.extend(self.mouse_buttons);
                p.touch_input.extend(self.touch_input);
                s.wheel.extend(self.wheel);
                s.wheel_processed |= self.wheel_processed;
                p.menu_open = self.menu_open;
                p.menu_events.extend(self.menu_events);
                p.menu.lua.extend(self.settings);
                p.reset_request |= self.reset;
                p.leave_request |= self.leave;
                p.key_taps.extend(self.key_taps);
                if self.active {
                    p.last_activity = s.time;
                }
            }
            game.swap_client(prev);
            game.shown_front();
            return self.keyboard;
        }
        let pointer = self.events.pointer.map(|pointer| game.resolve_play_pointer(pointer));
        let ray_clicks = self.events.ray_clicks.into_iter()
            .filter_map(|(pointer, button)| game.resolve_play_pointer(pointer).click.map(|(r, at)| (r, at, button)))
            .collect::<Vec<_>>();

        if let Some(s) = game.play.as_mut() {
            let p = &mut s.game;
            p.input.pointer = pointer;
            p.input.clicks.extend(self.events.clicks);
            p.input.clicks.extend(ray_clicks);
            p.input.buttons.extend(self.events.buttons);
            p.input.chat.extend(self.events.chat);
            p.input.slots.extend(self.events.slots);
            p.input.slot_moves.extend(self.events.slot_moves);
            p.input.drop_tool |= self.events.drop_tool;
            p.gui_events.extend(self.gui_events);
            if !self.gui_layout_delta.is_empty() {
                p.gui_layout_delta.merge(self.gui_layout_delta);
            }
            s.mouse_delta += self.mouse_delta;
            s.mouse_moved |= self.mouse_moved;
            s.mouse_move_processed |= self.mouse_move_processed;
            p.uis_mouse.extend(self.mouse_buttons);
            p.touch_input.extend(self.touch_input);
            s.wheel.extend(self.wheel);
            s.wheel_processed |= self.wheel_processed;
            p.menu_open = self.menu_open;
            p.menu_events.extend(self.menu_events);
            p.menu.lua.extend(self.settings);
            p.reset_request |= self.reset;
            p.leave_request |= self.leave;
            p.key_taps.extend(self.key_taps);
            if self.active {
                p.last_activity = s.time;
            }
        }

        self.keyboard
    }
}

struct EditorEdits {
    side: Side,
    edits: Vec<EditorEdit>,
    /// Edits made to a specific Client window's DataModel (Explorer,
    /// Properties, the transform tools) in `multi_window` mode
    /// (`(client_id, edits)`).
    client_edits: Vec<(u64, Vec<EditorEdit>)>,
}

impl EditorEdits {
    /// Whether any of it changes a DataModel: a new selection alone is not
    /// worth waiting for.
    fn changes_model(&self) -> bool {
        self.edits
            .iter()
            .chain(self.client_edits.iter().flat_map(|(_, edits)| edits))
            .any(EditorEdit::changes_model)
    }

    fn take(game: &mut Game) -> Self {
        let s = game.play.as_mut().expect("live Play presentation");
        let edits = take_doc_edits(&mut game.doc, &mut s.sent_selection);
        Self { side: s.showing, edits, client_edits: s.take_client_window_edits() }
    }

    fn apply(self, game: &mut Game) {
        if !self.edits.is_empty() {
            game.with_play_side(self.side, |rt, _, _| apply_doc_edits(rt, self.edits));
        }
        game.apply_client_window_edits(self.client_edits);
    }
}

impl Publication {
    fn has_snapshot(&self) -> bool {
        matches!(&self.frame, PublishedFrame::Updated(p) if p.snapshot.is_some())
    }

    fn replaces_document(&self) -> bool {
        matches!(
            &self.frame,
            PublishedFrame::Updated(p) if p.snapshot.as_ref().is_some_and(|s| s.replaces_document())
        )
    }

    fn capture(
        game: &mut Game,
        sources: &mut SnapshotSources,
        end_test: Option<String>,
        updated: bool,
        publish_ui: Option<Box<dyn FnOnce() + Send>>,
    ) -> Self {
        Self::capture_opts(game, sources, end_test, updated, publish_ui, false, false)
    }

    fn capture_opts(
        game: &mut Game,
        sources: &mut SnapshotSources,
        end_test: Option<String>,
        updated: bool,
        publish_ui: Option<Box<dyn FnOnce() + Send>>,
        skip_main_snapshot: bool,
        skip_client_frames: bool,
    ) -> Self {
        let frame = if game.play.is_none() {
            PublishedFrame::Stopped
        } else if !updated {
            PublishedFrame::Reuse
        } else {
            let (chat_on, topbar_inset) = game.play_topbar();
            let (backpack_on, emotes_on, settings, reset_off) = game.with_play_side(Side::Client, |rt, _, _| {
                let (backpack_on, emotes_on) = rt.world_mut().map_or((true, true), |w| {
                    (!w.core_gui_off.contains("Backpack"), !w.core_gui_off.contains("EmotesMenu"))
                });
                let settings = crate::play::game::game_menu::user_game_settings(&rt.lua);
                let reset_off = ext::reset_button(&rt.lua) == ext::ResetButton::Off;
                (backpack_on, emotes_on, settings, reset_off)
            }).unwrap_or((true, true, None, false));
            let status = game.play_status().unwrap_or_default();
            let (
                showing,
                client_count,
                viewed_client,
                multi_client,
                multi_window,
                focused_client,
                client_ids,
                client_names,
                time,
                mouse_behavior,
                mouse_icon,
                camera_scriptable,
                cursor_image,
                clickable,
                kicked,
                close_done,
                core_scripts_active,
                flashes,
                tb_ack_seq,
                view,
                snapshot,
                styled,
            ) = {
                let s = game.play.as_ref().expect("live Play publication");
                let skip = s.physics_skip();
                let skip = match s.showing {
                    Side::Server => skip.clone(),
                    Side::Client => skip.iter().filter_map(|r| s.map.s2c.get(r).copied()).collect(),
                };
                let view = PlayView {
                    has_character: game.play_has_character(),
                    skip,
                    chat_on,
                    topbar_inset,
                    backpack_on,
                    emotes_on,
                    hotbar: game.play_hotbar(),
                    status,
                    settings,
                    reset_off,
                    sim_steps: s.physics.sim_steps().or(s.last_sim_steps),
                };
                let server_id = (s.showing == Side::Client).then(|| s.other_doc_id()).flatten();
                let map = |r| s.map.s2c.get(&r).copied();
                let server = server_id.map(|id| (id, &map as &dyn Fn(Ref) -> Option<Ref>));
                let (snapshot, styled) = if skip_main_snapshot {
                    (None, rustudio_engine::gui::StyledSnapshot::default())
                } else {
                    let mut snapshot = sources.main.capture_with_server(&mut game.doc, &game.cam, server);
                    if snapshot.replaces_document() {
                        let rekey = match (sources.last_main, s.showing) {
                            (None, Side::Server) => {
                                if s.server_is_edit_identity {
                                    Some(crate::play::workspace_identity_rekey(&game.doc))
                                } else {
                                    s.edit_to_server.clone()
                                }
                            }
                            (None, Side::Client) => {
                                if s.server_is_edit_identity {
                                    Some(s.map.s2c.clone())
                                } else {
                                    s.edit_to_server.as_ref().map(|e2s| {
                                        e2s.iter()
                                            .filter_map(|(&er, &sr)| s.map.s2c.get(&sr).map(|&cr| (er, cr)))
                                            .collect()
                                    })
                                }
                            }
                            (Some((Side::Server, _)), Side::Client) => Some(s.map.s2c.clone()),
                            (Some((Side::Client, _)), Side::Server) => Some(s.map.c2s.clone()),
                            (Some((prev_side, prev_cli)), side)
                                if prev_side == side && prev_cli == s.viewed_client =>
                            {
                                Some(crate::play::workspace_identity_rekey(&game.doc))
                            }
                            _ => None,
                        };
                        if let Some(rekey) = rekey {
                            snapshot = snapshot.with_rekey(rekey);
                        }
                    }
                    sources.last_main = Some((s.showing, s.viewed_client));
                    let styled = rustudio_engine::gui::capture_styled_snapshot(snapshot.source_document_id());
                    (Some(snapshot), styled)
                };
                (
                    s.showing,
                    s.client_count,
                    s.viewed_client,
                    s.multi_client,
                    s.multi_window,
                    s.focused_client,
                    s.client_ids.clone(),
                    s.client_names.clone(),
                    s.time,
                    s.mouse_behavior,
                    s.mouse_icon,
                    s.camera_scriptable,
                    s.cursor_image.clone(),
                    s.game.clickable,
                    s.game.kicked.clone(),
                    s.close_done,
                    s.game.core_scripts_active,
                    s.game.flashes.clone(),
                    s.game.tb_ack_seq,
                    view,
                    snapshot,
                    styled,
                )
            };
            let mut client_frames = Vec::new();
            if multi_window && !skip_client_frames {
                sources.clients.retain(|cid, _| client_ids.contains(cid));
                if client_count > 0 {
                    game.server_front();
                    let server_doc_id = game.doc.id;
                    let fallback_cam = game.cam.clone();
                    let prev_active = game.play.as_ref().map_or(0, |s| s.active_client);
                    for idx in 0..client_count {
                        game.swap_client(idx);
                        if let Some(s) = game.play.as_mut() {
                            let client_id = client_ids.get(idx).copied().unwrap_or((idx + 1) as u64);
                            let name = s
                                .client_names
                                .get(idx)
                                .cloned()
                                .unwrap_or_else(|| format!("Player{}", idx + 1));
                            let has_character = s.character.as_ref().is_some_and(|c| !c.dead);
                            let mb = s.mouse_behavior;
                            let mi = s.mouse_icon;
                            let ci = s.cursor_image.clone();
                            let cl = s.game.clickable;
                            let kk = s.game.kicked.clone();
                            let csa = s.game.core_scripts_active;
                            let (chat_on, topbar_inset) = s
                                .client
                                .as_ref()
                                .and_then(|c| c.world.as_ref())
                                .map_or((true, None), |w| (!w.core_gui_off.contains("Chat"), w.topbar_inset));
                            let fl = s.game.flashes.clone();
                            let win_tb_ack_seq = s.game.tb_ack_seq;
                            let src = sources.clients.entry(client_id).or_default();
                            let needs_snapshot = s.bg_stepped || !src.has_captured();
                            let map_ref = &s.map.s2c;
                            let lookup = |r: Ref| map_ref.get(&r).copied();
                            if let Some(cd) = s.other_doc.as_mut() {
                                let (snap, styled) = if needs_snapshot {
                                    let cam = Game::camera_from_doc(cd).unwrap_or_else(|| fallback_cam.clone());
                                    let snap = src.capture_with_server(
                                        cd,
                                        &cam,
                                        Some((server_doc_id, &lookup as &dyn Fn(Ref) -> Option<Ref>)),
                                    );
                                    let styled = rustudio_engine::gui::capture_styled_snapshot(
                                        snap.source_document_id(),
                                    );
                                    (Some(snap), styled)
                                } else {
                                    (None, rustudio_engine::gui::StyledSnapshot::default())
                                };
                                client_frames.push(ClientWindowFrame {
                                    client_id,
                                    name,
                                    snapshot: snap,
                                    styled,
                                    mouse_behavior: mb,
                                    mouse_icon: mi,
                                    cursor_image: ci,
                                    clickable: cl,
                                    kicked: kk,
                                    core_scripts_active: csa,
                                    chat_on,
                                    topbar_inset,
                                    flashes: fl,
                                    has_character,
                                    tb_ack_seq: win_tb_ack_seq,
                                });
                            }
                        }
                    }
                    game.swap_client(prev_active);
                    game.shown_front();
                }
            }
            PublishedFrame::Updated(Presentation {
                snapshot,
                styled,
                skip_client_frames,
                view,
                time,
                showing,
                client_count,
                viewed_client,
                multi_client,
                multi_window,
                focused_client,
                client_ids,
                client_names,
                client_frames,
                mouse_behavior,
                mouse_icon,
                camera_scriptable,
                cursor_image,
                clickable,
                kicked,
                close_done,
                core_scripts_active,
                flashes,
                tb_ack_seq,
            })
        };
        Self {
            frame,
            log: std::mem::take(&mut game.log),
            end_test,
            scopes: rustudio_core::bench::take_sections(),
            follow_local_input: std::mem::take(&mut game.play_input_pose_due),
            publish_ui,
            terrain_lod: game.mesh_terrain_lod(),
        }
    }

    fn apply(self, game: &mut Game, receiver: &mut SnapshotReceiver, host: &mut dyn GameHost) {
        let _ = self.apply_with_keep_old(game, receiver, host, false);
    }

    fn apply_with_keep_old(
        self,
        game: &mut Game,
        receiver: &mut SnapshotReceiver,
        host: &mut dyn GameHost,
        keep_old: bool,
    ) -> Option<Document> {
        game.append_play_output(self.log);
        game.terrain_lod_meshes.extend(self.terrain_lod);
        for (name, amount, calls) in self.scopes {
            rustudio_core::bench::add(name, amount, calls);
        }
        let frame = match self.frame {
            PublishedFrame::Updated(frame) => frame,
            PublishedFrame::Reuse => return None,
            PublishedFrame::Stopped => {
                game.stop_play(host);
                if let Some(value) = self.end_test {
                    host.end_test(value, &game.log);
                }
                return None;
            }
        };
        let replaced_doc = if let Some(snapshot) = frame.snapshot {
            let src_doc_id = snapshot.source_document_id();
            let editor_camera = (frame.showing == Side::Server).then(|| game.cam.clone());
            let replaced = snapshot
                .apply(receiver, &mut game.doc, &mut game.cam)
                .expect("Play publications arrive in order");
            if let Some((old_doc, _)) = &replaced {
                if old_doc.id != game.doc.id {
                    rustudio_engine::gui::clear_styled_doc(old_doc.id);
                    rustudio_engine::runtime::domains::world::misc::clear_wireframe_doc(old_doc.id);
                }
            }
            rustudio_engine::gui::apply_styled_snapshot(game.doc.id, frame.styled);
            rustudio_engine::runtime::domains::world::misc::set_wireframe_doc_alias(game.doc.id, src_doc_id);
            if let Some(camera) = editor_camera {
                game.cam = camera;
            }
            let _ = game.doc.marks_for(Reader::RenderSnapshot);
            game.gui.ack_textbox_edit(frame.tb_ack_seq, &game.doc);
            replaced
        } else {
            None
        };
        if let Some(publish) = self.publish_ui {
            publish();
        }
        let mut dropped_wins: Vec<crate::play::ClientWindowState> = Vec::new();
        {
            let s = game.play.as_mut().expect("Play presentation retained");
            let had_windows = !s.client_windows.is_empty();
            if !frame.skip_client_frames {
                s.showing = frame.showing;
                s.viewed_client = frame.viewed_client;
            }
            s.client_count = frame.client_count;
            s.multi_client = frame.multi_client;
            s.multi_window = frame.multi_window;
            s.client_ids = frame.client_ids;
            s.client_names = frame.client_names;
            if frame.multi_window && !frame.skip_client_frames {
                let mut existing: rustc_hash::FxHashMap<u64, crate::play::ClientWindowState> = s
                    .client_windows
                    .drain(..)
                    .map(|w| (w.client_id, w))
                    .collect();
                let mut newly_added_idx: Option<usize> = None;
                for (idx, cf) in frame.client_frames.into_iter().enumerate() {
                    let is_new = !existing.contains_key(&cf.client_id);
                    let mut win = existing
                        .remove(&cf.client_id)
                        .unwrap_or_else(|| {
                            let mut w = crate::play::ClientWindowState::new(cf.client_id, cf.name.clone());
                            w.full_quality = s.default_full_quality;
                            w
                        });
                    if is_new && had_windows {
                        win.focus_requested = true;
                        newly_added_idx = Some(idx);
                    }
                    win.name = cf.name;
                    if let Some(snap) = cf.snapshot {
                        let src_doc_id = snap.source_document_id();
                        if let Ok(Some((old_win_doc, _))) = snap.apply(&mut win.receiver, &mut win.doc, &mut win.cam) {
                            if old_win_doc.id != win.doc.id {
                                rustudio_engine::gui::clear_styled_doc(old_win_doc.id);
                                rustudio_engine::runtime::domains::world::misc::clear_wireframe_doc(old_win_doc.id);
                            }
                            egui_wgpu::prewarm::drop_later(old_win_doc);
                        }
                        let _ = win.doc.marks_for(Reader::RenderSnapshot);
                        rustudio_engine::gui::apply_styled_snapshot(win.doc.id, cf.styled);
                        rustudio_engine::runtime::domains::world::misc::set_wireframe_doc_alias(win.doc.id, src_doc_id);
                        win.gui.ack_textbox_edit(cf.tb_ack_seq, &win.doc);
                    }
                    win.mouse_behavior = cf.mouse_behavior;
                    win.mouse_icon = cf.mouse_icon;
                    win.cursor_image = cf.cursor_image;
                    win.clickable = cf.clickable;
                    win.kicked = cf.kicked;
                    win.core_scripts_active = cf.core_scripts_active;
                    win.chat_on = cf.chat_on;
                    win.topbar_inset = cf.topbar_inset;
                    win.flashes = cf.flashes;
                    win.has_character = cf.has_character;
                    s.client_windows.push(win);
                }
                dropped_wins.extend(existing.into_values());
                if !had_windows && !s.client_windows.is_empty() {
                    s.focused_client = frame.focused_client;
                } else if let Some(idx) = newly_added_idx {
                    s.focused_client = Some(idx);
                } else {
                    s.focused_client = s.focused_client.filter(|&i| i < s.client_windows.len());
                }
                s.inspected_client = s.inspected_client.filter(|&i| i < s.client_windows.len());
            } else if !frame.multi_window {
                if !frame.skip_client_frames {
                    s.focused_client = frame.focused_client;
                }
                s.inspected_client = None;
            }
            s.time = frame.time;
            s.close_done = frame.close_done;
            if !frame.skip_client_frames || s.showing == Side::Server {
                s.mouse_behavior = frame.mouse_behavior;
                s.mouse_icon = frame.mouse_icon;
                s.camera_scriptable = frame.camera_scriptable;
                s.cursor_image = frame.cursor_image;
                s.game.clickable = frame.clickable;
                s.game.kicked = frame.kicked;
                s.game.core_scripts_active = frame.core_scripts_active;
                s.game.flashes = frame.flashes;
                let mut view = frame.view;
                if view.sim_steps.is_none() {
                    view.sim_steps = s.presentation.as_ref().and_then(|p| p.sim_steps);
                }
                s.presentation = Some(view);
            } else if let Some(steps) = frame.view.sim_steps {
                // Parallel client frames own the rendered client presentation,
                // while the server worker still owns simulation steps.
                if let Some(pres) = s.presentation.as_mut() {
                    pres.sim_steps = Some(steps);
                } else {
                    s.presentation = Some(frame.view);
                }
            }
            // Track the inverse mapping back to `saved_doc` so Stop Play can
            // seamlessly rekey back to Edit mode too.
            if let Some((_, ref rekey_map)) = replaced_doc {
                match rekey_map {
                    Some(map) => {
                        let is_id = map.iter().all(|(a, b)| a == b);
                        if s.current_is_edit_identity {
                            if !is_id {
                                s.current_to_edit = Some(map.iter().map(|(&old, &new)| (new, old)).collect());
                                s.current_is_edit_identity = false;
                            }
                        } else if let Some(prev_to_edit) = s.current_to_edit.take() {
                            if is_id {
                                s.current_to_edit = Some(prev_to_edit);
                            } else {
                                let mut next = rustc_hash::FxHashMap::with_capacity_and_hasher(
                                    map.len(),
                                    Default::default(),
                                );
                                for (&old, &new) in map {
                                    if let Some(&edit) = prev_to_edit.get(&old) {
                                        next.insert(new, edit);
                                    }
                                }
                                s.current_to_edit = Some(next);
                            }
                        }
                    }
                    None => {
                        s.current_is_edit_identity = false;
                        s.current_to_edit = None;
                    }
                }
            }
        }
        if !dropped_wins.is_empty() {
            for win in &dropped_wins {
                rustudio_engine::gui::clear_styled_doc(win.doc.id);
                rustudio_engine::runtime::domains::world::misc::clear_wireframe_doc(win.doc.id);
            }
            if let (Some(r), Some(rs)) = (game.renderer.as_mut(), game.render_state.as_ref()) {
                for mut win in dropped_wins {
                    win.draw_cache.forget_skin_slots(r);
                    r.drop_extra_viewport(rs, win.client_id);
                }
            }
        }
        if let Some((old_doc, rekey_map)) = replaced_doc {
            game.apply_rekeyed_document(old_doc, rekey_map, keep_old, host)
        } else {
            None
        }
    }
}

/// Whether Play spawns dedicated `LocalClientWorker` threads communicating with
/// `PlayWorker` over `LocalTransport`.
///
/// Desktop uses parallel client threads so multi-window viewports and high-Hz
/// displays stay decoupled from server ticks. On mobile (iOS and Android),
/// keeping Server + Client in lockstep on `PlayWorker` avoids duplicating extra
/// proxy/mirror DataModels and thread contention on mobile SoCs while still
/// keeping `android_main` ANR-free via `PlayWorker`.
pub(crate) fn parallel_clients_enabled(
    mode: RunMode,
    multi_clients: Option<usize>,
    fixed_dt: Option<f32>,
    is_mobile_platform: bool,
    env_override: Option<&std::ffi::OsStr>,
) -> bool {
    if mode != RunMode::Play || multi_clients == Some(0) || fixed_dt.is_some() {
        return false;
    }
    match env_override {
        Some(v) if v == std::ffi::OsStr::new("0") => false,
        Some(v) if v == std::ffi::OsStr::new("1") => true,
        _ => !is_mobile_platform,
    }
}

impl Game {
    /// On for Play and Run; `RUSTUDIO_PLAY_WORKER=0` steps on the main
    /// thread. A `--fixed-dt` replay steps directly unless it is set to 1:
    /// the worker's GUI boxes reach scripts a step later than direct ones.
    pub fn use_gameplay_worker(&self) -> bool {
        match std::env::var("RUSTUDIO_PLAY_WORKER").as_deref() {
            Ok("0") => false,
            Ok("1") => true,
            // Enabled on Desktop and Android (COW PropMap sharing, stripped
            // CorePackages in the presentation mirror, and discarded worker
            // `saved_doc` keep mobile RAM tight while pipelining gameplay +
            // rendering and keeping `android_main` ANR-free).
            _ => !cfg!(target_os = "ios") && self.fixed_dt.is_none(),
        }
    }

    /// True while a non-blocking background Play startup is in flight.
    pub fn is_play_starting(&self) -> bool {
        self.play_starting.is_some()
    }

    /// Cancels an in-flight non-blocking Play startup without blocking the UI thread.
    pub fn cancel_play_start(&mut self) {
        if let Some(PendingPlayStart(pending)) = self.play_starting.take() {
            if let PendingPlayStartInner::WaitWorker { booting, .. } = pending {
                let BootingPlay { worker, mut local_clients, .. } = booting;
                // Join/drop the booting workers off the UI thread so cancelling
                // mid-startup never stalls input handling.
                let _ = thread::Builder::new()
                    .name("play-cancel-drop".into())
                    .spawn(move || {
                        for c in &mut local_clients {
                            c.signal_shutdown();
                        }
                        drop(local_clients);
                        drop(worker);
                    });
            }
        }
    }

    /// Starts a session whose live DataModels stay on the gameplay worker.
    /// The edit document remains local; its copy only seeds the session.
    pub fn start_play_threaded(&mut self, mode: RunMode, host: &mut dyn GameHost, clear: bool, live_ids: Option<(u64, u64)>) {
        self.start_play_threaded_inner(mode, None, host, clear, live_ids);
    }

    /// Starts a multi-client (`Server & Clients`) session on the gameplay worker (`0..=8` clients).
    pub fn start_play_multi_threaded(&mut self, client_count: usize, host: &mut dyn GameHost, clear: bool, live_ids: Option<(u64, u64)>) {
        self.start_play_threaded_inner(RunMode::Play, Some(client_count.min(8)), host, clear, live_ids);
    }

    /// Non-blocking Play start for interactive Studio sessions (avoids Android ANR
    /// and desktop UI freezes during avatar check, CoreScripts decode, Physics init,
    /// and initial script compilation). Call [`poll_play_start`] each frame.
    pub fn start_play_threaded_async(
        &mut self,
        mode: RunMode,
        host: &mut dyn GameHost,
        clear: bool,
        live_ids: Option<(u64, u64)>,
    ) {
        self.begin_play_threaded_async(mode, None, host, clear, live_ids, false);
    }

    /// Non-blocking multi-client (`Server & Clients`) Play start.
    pub fn start_play_multi_threaded_async(
        &mut self,
        client_count: usize,
        host: &mut dyn GameHost,
        clear: bool,
        live_ids: Option<(u64, u64)>,
        default_hq: bool,
    ) {
        self.begin_play_threaded_async(RunMode::Play, Some(client_count.min(8)), host, clear, live_ids, default_hq);
    }

    fn begin_play_threaded_async(
        &mut self,
        mode: RunMode,
        multi_clients: Option<usize>,
        host: &mut dyn GameHost,
        clear: bool,
        live_ids: Option<(u64, u64)>,
        default_hq: bool,
    ) {
        if self.play.is_some() || self.play_starting.is_some() {
            return;
        }
        rustudio_core::load_trace::mark("session: Play asked");
        self.play_failure = None;
        self.edit_audio.stop_playback();
        let wait_account = mode == RunMode::Play && multi_clients.is_none();
        if wait_account {
            let max = if cfg!(any(target_os = "android", target_os = "ios")) {
                std::time::Duration::from_secs(6)
            } else {
                std::time::Duration::from_secs(20)
            };
            let started = rustudio_core::time::Instant::now();
            let (logs, ready) = self.account.poll_settle_for_play(started, max, true);
            for (level, text) in logs {
                self.push_log(level, text);
            }
            if !ready {
                self.play_starting = Some(PendingPlayStart(PendingPlayStartInner::WaitAccount {
                    mode,
                    multi_clients,
                    clear,
                    live_ids,
                    started,
                    max,
                    default_hq,
                }));
                return;
            }
        }
        self.spawn_play_worker_async(mode, multi_clients, host, clear, live_ids, default_hq);
    }

    /// Advances an in-flight async Play startup without blocking. Returns `true`
    /// while startup is still in progress (caller should keep repainting).
    pub fn poll_play_start(&mut self, host: &mut dyn GameHost) -> bool {
        let Some(PendingPlayStart(pending)) = self.play_starting.take() else {
            return false;
        };
        match pending {
            PendingPlayStartInner::WaitAccount {
                mode,
                multi_clients,
                clear,
                live_ids,
                started,
                max,
                default_hq,
            } => {
                let (logs, ready) = self.account.poll_settle_for_play(started, max, true);
                for (level, text) in logs {
                    self.push_log(level, text);
                }
                if !ready {
                    self.play_starting = Some(PendingPlayStart(PendingPlayStartInner::WaitAccount {
                        mode,
                        multi_clients,
                        clear,
                        live_ids,
                        started,
                        max,
                        default_hq,
                    }));
                    return true;
                }
                self.spawn_play_worker_async(mode, multi_clients, host, clear, live_ids, default_hq);
                self.play_starting.is_some()
            }
            PendingPlayStartInner::WaitWorker { mode, clear, default_hq, booting } => match booting.startup_rx.try_recv() {
                Ok((startup, source)) => {
                    self.finish_play_worker_startup(mode, clear, default_hq, booting, startup, source, host);
                    false
                }
                Err(mpsc::TryRecvError::Empty) => {
                    self.play_starting =
                        Some(PendingPlayStart(PendingPlayStartInner::WaitWorker { mode, clear, default_hq, booting }));
                    true
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    drop(booting.local_clients);
                    self.error("Play worker stopped during startup");
                    false
                }
            },
        }
    }

    fn spawn_play_worker_common(
        &mut self,
        mode: RunMode,
        multi_clients: Option<usize>,
        host: &mut dyn GameHost,
        live_ids: Option<(u64, u64)>,
        default_hq: bool,
    ) -> Result<BootingPlay, String> {
        rustudio_core::load_trace::mark("session: account ready");
        // Share immutable property maps via COW before cloning so the edit
        // document, worker DataModels, and mirror do not duplicate payloads.
        self.doc.dom.share_properties();
        let mut doc = Document::from_play_dom(self.doc.dom.clone(), self.doc.title.clone());
        rustudio_core::load_trace::mark("session: place copied for the server");
        doc.kind = self.doc.kind;
        doc.path.clone_from(&self.doc.path);
        doc.cloud.clone_from(&self.doc.cloud);
        let cam = self.cam.clone();
        let account = self.account.play_copy();
        let play_rig = self.play_rig;
        let play_here = self.play_here;
        let show_client = self.play_shows_client;
        let keep_game_settings = self.keep_game_settings;
        let fixed_dt = self.fixed_dt;
        // The view and the simulated device as Play starts: client scripts
        // that start with it (the PlayerModule) read the device's input
        // before the first frame's input reaches the worker.
        let (viewport_rect, native_safe_insets, device, input_flip, controller_on) = (
            self.viewport_rect,
            self.native_safe_insets,
            self.device.clone(),
            self.input_flip,
            self.controller_on,
        );
        let teleport = self.teleport_to.take();
        if teleport.is_none() {
            self.play_origin = live_ids;
        }

        let multi_window = mode == RunMode::Play && self.render_state.is_some() && self.allow_multi_window;
        let parallel_clients = parallel_clients_enabled(
            mode,
            multi_clients,
            fixed_dt,
            cfg!(any(target_os = "ios", target_os = "android")),
            std::env::var_os("RUSTUDIO_PARALLEL_PLAY").as_deref(),
        );
        let local_showing = if multi_window {
            Side::Server
        } else if show_client {
            Side::Client
        } else {
            Side::Server
        };

        let mut peer_links = Vec::new();
        let mut local_clients = Vec::new();
        if parallel_clients {
            let is_solo = multi_clients.is_none();
            let n = multi_clients.unwrap_or(1);
            // (a teleport's client reads what the server sets up for it)
            let starts_early = teleport.is_none() && crate::play::runs_core_scripts() && !rustudio_core::deterministic();
            if is_solo {
                if let Some(uid) = self.account.user_id() {
                    rustudio_engine::runtime::domains::players_chat::prefetch_account_identity(uid as i64);
                }
            }
            rustudio_engine::runtime::domains::services::set_keep_game_settings(keep_game_settings);
            crate::play::reset_gui_share();
            let solo_avatar = is_solo.then(|| account.avatar().cloned()).flatten();
            for i in 0..n {
                let (peer_link, guest_link) = crate::play::network::local_pair();
                let client_id = (i + 1) as u64;
                let name = if is_solo {
                    "Client".to_string()
                } else {
                    format!("Player{}", i + 1)
                };
                let is_focused = i == 0 && (multi_window || local_showing == Side::Client);
                let cfg = ClientInitCfg {
                    viewport_rect,
                    native_safe_insets,
                    device: device.clone(),
                    input_flip,
                    controller_on,
                    keep_game_settings,
                    multi_window,
                    default_full_quality: default_hq,
                    needs_snapshot: multi_window || (local_showing == Side::Client && i == 0),
                    is_focused,
                    audible: is_solo || is_focused,
                    avatar: if is_solo { solo_avatar.clone() } else { None },
                    early: starts_early.then(|| self.early_place(i, is_solo, live_ids)).flatten(),
                    account: self.account.play_copy(),
                    place_path: self.doc.path.clone(),
                };
                let cw = LocalClientWorker::spawn(
                    client_id,
                    name,
                    guest_link,
                    host.play_worker_host(),
                    cfg,
                )
                .map_err(|e| e.to_string())?;
                peer_links.push(peer_link);
                local_clients.push(cw);
            }
        }

        let worker = PlayWorker::spawn(host.play_worker_host(), move |game, worker_host| {
            game.is_play_worker_game = true;
            game.doc = doc;
            game.teleport_to = teleport;
            game.cam = cam;
            game.account = account;
            game.play_rig = play_rig;
            game.play_here = play_here;
            // In multi-window or parallel Server & Clients mode, the server
            // worker stays on Side::Server while each client thread owns its
            // own Client DataModel and Luau VM.
            game.play_shows_client = show_client && !multi_window && !parallel_clients;
            game.keep_game_settings = keep_game_settings;
            game.fixed_dt = fixed_dt;
            game.viewport_rect = viewport_rect;
            game.native_safe_insets = native_safe_insets;
            game.device = device;
            game.input_flip = input_flip;
            game.controller_on = controller_on;
            if parallel_clients {
                if multi_clients.is_none() {
                    game.start_play_solo_hosted(mode, worker_host, false, live_ids);
                } else {
                    game.start_play_multi_hosted(peer_links.len(), worker_host, false, live_ids);
                }
                for peer_link in peer_links {
                    if let Some(slot) = game.add_play_slot(worker_host, true) {
                        if let Some(id) = game.play.as_ref().and_then(|s| s.client_ids.get(slot).copied()) {
                            let peer = crate::play::network::Peer::new_local(id, peer_link);
                            worker_host.bind_peer_wake(&peer);
                            worker_host.local_peers.push(peer);
                        }
                    }
                }
                game.server_front();
                if let Some(s) = game.play.as_mut() {
                    s.multi_window = multi_window;
                    s.showing = Side::Server;
                    s.focused_client = (!worker_host.local_peers.is_empty() && (multi_clients.is_some() || show_client)).then_some(0);
                }
                game.sync_audio_mutes();
                game.shown_front();
            } else if let Some(n) = multi_clients {
                game.start_play_multi(n, worker_host, false, live_ids);
                if multi_window {
                    game.server_front();
                    if let Some(s) = game.play.as_mut() {
                        s.multi_window = true;
                        s.showing = Side::Server;
                        s.focused_client = (n > 0).then_some(0);
                    }
                    game.sync_audio_mutes();
                    game.shown_front();
                }
            } else {
                game.start_play(mode, worker_host, false, live_ids);
                if multi_window {
                    game.server_front();
                    if let Some(s) = game.play.as_mut() {
                        s.multi_window = true;
                        s.showing = Side::Server;
                        s.focused_client = show_client.then_some(0);
                        s.inspected_client = show_client.then_some(0);
                    }
                    game.sync_audio_mutes();
                    game.shown_front();
                }
            }
            // Free the worker's throwaway copy of the edit DOM immediately;
            // the main thread holds the real `saved_doc` restored on Stop.
            if let Some(s) = game.play.as_mut() {
                s.discard_worker_saved_dom();
            }
            rustudio_core::load_trace::mark("session: server ready");
        })
        .map_err(|err| err.to_string())?;
        let skip_main_snapshot = Arc::new(AtomicBool::new(false));
        let server_mailbox = (parallel_clients && fixed_dt.is_none()).then(Arc::<Mutex<ServerMailbox>>::default);
        let auto = server_mailbox.clone().map(|mailbox| (mailbox, Arc::clone(&skip_main_snapshot)));
        let startup_rx = worker
            .submit(move |game, host| {
                let mut source = SnapshotSources::default();
                let ui = host.hooks.capture_play_ui(game);
                let first = Publication::capture_opts(game, &mut source, None, true, ui, false, parallel_clients);
                rustudio_core::load_trace::mark("session: first server frame captured");
                let Some((mailbox, skip_main_snapshot)) = auto else { return (first, Some(source)) };
                let now = rustudio_core::time::Instant::now();
                host.auto_step =
                    Some(AutoStep { source, mailbox, skip_main_snapshot, next_step_at: now, last_step: now });
                (first, None)
            })
            .map_err(|_| "Play worker stopped during startup".to_string())?;
        rustudio_core::load_trace::mark("session: threads started");
        Ok(BootingPlay {
            worker,
            startup_rx,
            parallel_clients,
            local_clients,
            local_showing,
            server_mailbox,
            skip_main_snapshot,
        })
    }

    fn spawn_play_worker_async(
        &mut self,
        mode: RunMode,
        multi_clients: Option<usize>,
        host: &mut dyn GameHost,
        clear: bool,
        live_ids: Option<(u64, u64)>,
        default_hq: bool,
    ) {
        match self.spawn_play_worker_common(mode, multi_clients, host, live_ids, default_hq) {
            Ok(booting) => {
                self.play_starting =
                    Some(PendingPlayStart(PendingPlayStartInner::WaitWorker { mode, clear, default_hq, booting }));
            }
            Err(err) => {
                self.warn(format!("Play worker could not start ({err})"));
                if let Some(n) = multi_clients {
                    self.start_play_multi(n, host, clear, live_ids);
                } else {
                    self.start_play(mode, host, clear, live_ids);
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn finish_play_worker_startup(
        &mut self,
        mode: RunMode,
        clear: bool,
        default_hq: bool,
        booting: BootingPlay,
        startup: Publication,
        source: Option<SnapshotSources>,
        host: &mut dyn GameHost,
    ) {
        let BootingPlay {
            worker,
            startup_rx: _,
            parallel_clients,
            local_clients,
            local_showing,
            server_mailbox,
            skip_main_snapshot,
        } = booting;
        if clear {
            self.log.clear();
            self.log_cleared = true;
            self.log_drained = 0;
        }
        if matches!(startup.frame, PublishedFrame::Stopped) {
            self.append_play_output(startup.log);
            return;
        }
        rustudio_core::load_trace::mark("session: first server frame received");
        self.play_here = None;
        let saved_sel = self.doc.selection.clone();
        // Keep `self.doc` installed during `startup.apply_with_keep_old` so
        // `Scene::rekey_and_diff` diffs directly from the live Edit Document to
        // the Play mirror without rebuilding 70k GPU parts or the lightgrid.
        let mut session = PlaySession::new(mode, Document::placeholder(), self.cam.clone(), saved_sel);
        session.current_is_edit_identity = true;
        self.play = Some(session);
        let mut receiver = SnapshotReceiver::default();
        #[cfg_attr(not(any(target_os = "ios", target_os = "android")), allow(unused_mut))]
        let mut saved_doc = startup
            .apply_with_keep_old(self, &mut receiver, host, true)
            .unwrap_or_else(|| std::mem::replace(&mut self.doc, Document::placeholder()));
        #[cfg(any(target_os = "ios", target_os = "android"))]
        let spilled_saved_blobs = if saved_doc.dom.len() > 2000 {
            static SPILL_SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(1);
            let seq = SPILL_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let spill_path = rustudio_core::paths::state()
                .join(format!("play-threaded-saved-doc-{}-{seq}.spill", std::process::id()));
            match saved_doc.spill_heavy_blobs(&spill_path) {
                Ok(s) => {
                    rustudio_core::platform::log_memory(&format!(
                        "play(threaded): spilled {} MiB of saved_doc blobs ({} props, kept {})",
                        s.total_bytes >> 20,
                        s.spilled_props,
                        s.kept_props,
                    ));
                    Some(s)
                }
                Err(e) => {
                    rustudio_core::platform::log_memory(&format!(
                        "play(threaded): failed to spill saved_doc blobs: {e}"
                    ));
                    None
                }
            }
        } else {
            None
        };
        #[cfg(not(any(target_os = "ios", target_os = "android")))]
        let spilled_saved_blobs: Option<rustudio_core::doc::SpilledBlobs> = None;

        if let Some(s) = self.play.as_mut() {
            s.saved_doc = Some(saved_doc);
            s.spilled_saved_blobs = spilled_saved_blobs;
        }
        if default_hq {
            if let Some(s) = self.play.as_mut() {
                s.default_full_quality = true;
                s.server_full_quality = true;
                for w in &mut s.client_windows {
                    w.full_quality = true;
                }
            }
        }
        if parallel_clients {
            let show_client = self.play_shows_client;
            if let Some(s) = self.play.as_mut() {
                s.showing = local_showing;
                s.viewed_client = 0;
                if s.multi_window && s.client_windows.is_empty() {
                    for lc in &local_clients {
                        let mut w = crate::play::ClientWindowState::new(lc.client_id, lc.name.clone());
                        w.full_quality = s.default_full_quality;
                        s.client_windows.push(w);
                    }
                    let focus_client = !s.client_windows.is_empty() && (s.multi_client || show_client);
                    s.focused_client = focus_client.then_some(0);
                    if !s.multi_client && focus_client {
                        s.inspected_client = Some(0);
                        if let Some(w) = s.client_windows.first_mut() {
                            w.focus_requested = true;
                        }
                    }
                }
            }
        } else if self.is_multi_window() {
            let show_client = self.play_shows_client;
            if let Some(s) = self.play.as_mut() {
                if !s.multi_client && show_client && !s.client_windows.is_empty() {
                    s.focused_client = Some(0);
                    s.inspected_client = Some(0);
                    s.client_windows[0].focus_requested = true;
                }
            }
        }
        self.play_thread = Some(ThreadedPlay {
            worker,
            pending: None,
            source,
            receiver,
            follow_local_input: false,
            join_budget: JOIN_BUDGET,
            worker_overrunning: false,
            submitted: None,
            step_secs: 0.0,
            carried_taps: (false, false),
            deferred_dt: 0.0,
            queued_edits: None,
            parallel_clients,
            local_clients,
            local_showing,
            local_viewed: 0,
            local_client_receiver: SnapshotReceiver::default(),
            main_showing_local_client: false,
            server_mailbox,
            skip_main_snapshot,
            last_profile_lua: rustudio_core::bench::lua_prof_on(),
            last_sent_phys: Default::default(),
            last_drained_frame: 0,
            drained_since_dispatch: true,
            leave_requested: false,
            failed_clients: Vec::new(),
            early_client_edits: Vec::new(),
            client_evals: Default::default(),
            stall_last_main_at: None,
            stall_last_client_apply_at: None,
            stall_last_emit_at: None,
        });
        rustudio_core::load_trace::mark("session: server shown");
    }

    fn start_play_threaded_inner(
        &mut self,
        mode: RunMode,
        multi_clients: Option<usize>,
        host: &mut dyn GameHost,
        clear: bool,
        live_ids: Option<(u64, u64)>,
    ) {
        if self.play.is_some() || self.play_starting.is_some() {
            return;
        }
        rustudio_core::load_trace::mark("session: Play asked");
        self.play_failure = None;
        self.edit_audio.stop_playback();
        if mode == RunMode::Play && multi_clients.is_none() {
            for (level, text) in self.account.settle_for_play(std::time::Duration::from_secs(20), true) {
                self.push_log(level, text);
            }
        }
        let booting = match self.spawn_play_worker_common(mode, multi_clients, host, live_ids, false) {
            Ok(booting) => booting,
            Err(err) => {
                self.warn(format!("Play worker could not start ({err})"));
                return if let Some(n) = multi_clients {
                    self.start_play_multi(n, host, clear, live_ids)
                } else {
                    self.start_play(mode, host, clear, live_ids)
                };
            }
        };
        let Ok((startup, source)) = booting.startup_rx.recv() else {
            drop(booting.local_clients);
            self.error("Play worker stopped during startup");
            return;
        };
        self.finish_play_worker_startup(mode, clear, false, booting, startup, source, host);
    }

    /// Drains published frames from in-process parallel `LocalClientWorker`
    /// threads right before the 3D client viewport renders (after `Main`'s
    /// non-client UI pass overlapped with `LocalClientWorker`'s step for this
    /// frame), using a bounded join on the focused client so frame `N`'s
    /// input lands on frame `N` instead of slipping to frame `N+1`.
    pub fn drain_play_clients_for_render(&mut self, target_idx: Option<usize>) {
        let Some(mut threaded) = self.play_thread.take() else { return };
        if threaded.parallel_clients {
            threaded.drain_local_clients(self, target_idx, true);
        }
        self.play_thread = Some(threaded);
    }

    /// Joins the preceding publication only at the display boundary. The
    /// next step runs while the viewport reads the completed mirror.
    pub(crate) fn threaded_step(&mut self, mut keyboard: PlayKeyboard, dt: f32, host: &mut dyn GameHost) {
        let failed = self.play_thread.as_mut().map(|t| std::mem::take(&mut t.failed_clients));
        for (id, name, how) in failed.into_iter().flatten() {
            self.client_failed(id, &name, &how, host);
        }
        if self.play_thread.as_ref().is_some_and(|t| t.leave_requested) && self.leave_step(host) {
            return;
        }
        let Some(mut threaded) = self.play_thread.take() else { return };
        let mut taken = EditorEdits::take(self);
        if threaded.parallel_clients {
            // 1. Dispatch frame `N`'s input FIRST so `LocalClientWorker` steps
            //    frame `N` in parallel with `Main`'s non-client UI work; the
            //    3D client viewport then calls `drain_play_clients_for_render`
            //    right before drawing. If the previous frame had no render
            //    drain (hidden window / Server-only view), do a non-blocking
            //    catch-up drain first so logs and deltas never accumulate.
            if !threaded.drained_since_dispatch {
                threaded.drain_local_clients(self, None, false);
                if self.play.is_none() {
                    self.play_thread = Some(threaded);
                    self.stop_play(host);
                    return;
                }
            }
            threaded.dispatch_local_clients(self, &mut keyboard, &mut taken);
            if self.play.is_none() {
                self.play_thread = Some(threaded);
                self.stop_play(host);
                return;
            }
        }
        let has_editor_edits = taken.changes_model();
        threaded.queue_edits(taken);
        // The viewport applies TextBox edits using the mirrored Text and its
        // local caret. Publish a queued edit before the viewport edits again
        // so it cannot apply that caret to the preceding Text.
        let textbox_edit = self.play.as_ref().is_some_and(|play| {
            play.game.gui_events.iter().any(|event| matches!(event, GuiEvent::TextBoxUpdate { .. }))
                || (play.multi_window
                    && play.client_windows.iter().any(|w| {
                        w.pending_gui_events
                            .iter()
                            .any(|event| matches!(event, GuiEvent::TextBoxUpdate { .. }))
                    }))
        });
        // Self-paced parallel server: PlayWorker runs its own 60 Hz tick loop
        // decoupled from Main's display/VSync frames. Main only pushes editor
        // edits / Server-view state updates and drains queued publications.
        if threaded.server_mailbox.is_some() {
            let skip_snap = threaded.local_showing == Side::Client
                && !self.is_multi_window()
                && threaded.main_showing_local_client;
            threaded.skip_main_snapshot.store(skip_snap, Ordering::Relaxed);
            let edits = threaded.queued_edits.take().unwrap_or(EditorEdits {
                side: Side::Server,
                edits: Vec::new(),
                client_edits: Vec::new(),
            });
            let profile_lua = rustudio_core::bench::lua_prof_on();
            let profile_changed = profile_lua != threaded.last_profile_lua;
            threaded.last_profile_lua = profile_lua;
            let showing_server = self.is_multi_window() || threaded.local_showing == Side::Server;
            if has_editor_edits || showing_server || profile_changed {
                let input = Input::take_server_only(self, edits);
                if has_editor_edits {
                    if let Ok(reply) = threaded.worker.submit(move |game, _| {
                        let _ = input.apply(game);
                    }) {
                        if self.fixed_dt.is_some() {
                            let _ = reply.recv();
                        } else {
                            let _ = reply.recv_timeout(std::time::Duration::from_millis(250));
                        }
                    }
                } else {
                    let _ = threaded.worker.post(move |game, _| {
                        let _ = input.apply(game);
                    });
                }
            }
            if matches!(threaded.receive(self, host, Join::Poll), Receive::Available) {
                self.play_thread = Some(threaded);
            }
            return;
        }
        // A fixed-step replay also joins every preceding step. With parallel
        // client threads, local clients already tick and publish independently
        // on their own threads, so polling the server worker avoids stalling
        // the display and Client viewport down to the server's tick rate.
        // Otherwise wait up to JOIN_BUDGET for a normal step so 60-240 Hz
        // gameplay never triggers false frame-reuse/double-dt judder on
        // 16-25 ms frames; while steps outlast it, poll (0 ms wait) so the
        // viewport and UI stay smooth instead of stalling on every step.
        let join = if self.fixed_dt.is_some() {
            Join::Block
        } else if textbox_edit || has_editor_edits {
            Join::Upto(std::time::Duration::from_millis(250))
        } else if threaded.parallel_clients || threaded.worker_overrunning {
            Join::Poll
        } else {
            Join::Upto(threaded.join_budget)
        };
        match threaded.receive(self, host, join) {
            Receive::Available => {}
            Receive::Pending => {
                // Shift-lock and stats toggles happen once; the frame the
                // worker takes next must still see them.
                let (shift, perf) = keyboard.taps();
                threaded.carried_taps.0 |= shift;
                threaded.carried_taps.1 |= perf;
                threaded.deferred_dt = (threaded.deferred_dt + dt).min(rustudio_core::mech::MAX_FRAME_DT);
                rustudio_core::bench::add("gameplay_reused_frames", 0.0, 1);
                self.play_thread = Some(threaded);
                return;
            }
            Receive::Stopped => return,
        }
        let dt = (dt + std::mem::take(&mut threaded.deferred_dt)).min(rustudio_core::mech::MAX_FRAME_DT);
        let parallel = threaded.parallel_clients;
        let wait_for_publication =
            (!parallel && !threaded.worker_overrunning && std::mem::take(&mut threaded.follow_local_input))
                || textbox_edit
                || has_editor_edits;
        let edits = threaded.queued_edits.take().expect("edits scanned at this boundary");
        let skip_main_snapshot =
            parallel && threaded.local_showing == Side::Client && !self.is_multi_window() && threaded.main_showing_local_client;
        let input = if parallel {
            Input::take_server_only(self, edits)
        } else {
            keyboard.add_taps(std::mem::take(&mut threaded.carried_taps));
            Input::take(self, keyboard, edits)
        };
        let mut source = threaded.source.take().expect("last snapshot was applied");
        let pending = threaded.worker.submit(move |game, worker_host| {
            let started = std::time::Instant::now();
            let updated = {
                let _tick = rustudio_core::bench::scope("gameplay_step");
                game.poll_assets();
                let keyboard = input.apply(game);
                let mut peers = if parallel {
                    std::mem::take(&mut worker_host.local_peers)
                } else {
                    Vec::new()
                };
                if parallel {
                    let _recv = rustudio_core::bench::scope("local_peers_recv");
                    crate::play::network::receive_local_peers(game, &mut peers, worker_host);
                }
                let mut published_peers = false;
                let updated = game.step_play_with_pre_physics(
                    dt,
                    worker_host,
                    &keyboard,
                    true,
                    |game, host| {
                        if parallel {
                            let _pub = rustudio_core::bench::scope("local_peers_pub");
                            crate::play::network::publish_local_peers(game, &mut peers, host);
                            published_peers = true;
                        }
                    },
                );
                if parallel && (!published_peers || !game.play_worker_idle_due()) {
                    let _pub = rustudio_core::bench::scope("local_peers_pub");
                    crate::play::network::publish_local_peers(game, &mut peers, worker_host);
                }
                if parallel {
                    worker_host.local_peers = peers;
                }
                game.update_close_state();
                game.own_tables(rustudio_core::mech::OWN_TABLE_AFTER_S[1]);
                updated
            };
            let _capture = rustudio_core::bench::scope("gameplay_capture");
            let ui = updated.then(|| worker_host.hooks.capture_play_ui(game)).flatten();
            let frame = Publication::capture_opts(
                game,
                &mut source,
                worker_host.end_test.take(),
                updated,
                ui,
                skip_main_snapshot,
                parallel,
            );
            if rustudio_core::motion_trace::on() {
                rustudio_core::motion_trace::record('W', format_args!("{:.3} {dt:.6} {}", started.elapsed().as_secs_f64() * 1000.0, u8::from(updated)));
            }
            drop(_capture);
            (frame, source)
        });
        match pending {
            Ok(pending) => {
                threaded.pending = Some(pending);
                threaded.submitted = Some(std::time::Instant::now());
                // InputBegan was delivered while the last viewport drew.
                // Give the following RenderStepped's pose and camera the
                // next presentation slot instead of queueing it one deeper,
                // bounded in interactive Play so a slow worker cannot freeze
                // the UI / Android main thread indefinitely.
                let post_wait = if self.fixed_dt.is_some() {
                    Join::Block
                } else {
                    Join::Upto(threaded.join_budget)
                };
                if !wait_for_publication || !matches!(threaded.receive(self, host, post_wait), Receive::Stopped) {
                    self.play_thread = Some(threaded);
                }
            }
            Err(_) => {
                self.error("Play worker stopped before accepting its next frame");
                self.stop_play(host);
            }
        }
    }

    /// A client ended by itself. Its view would stand still without a word:
    /// the last one ends Play as its Leave would, another only leaves.
    fn client_failed(&mut self, id: u64, name: &str, how: &str, host: &mut dyn GameHost) {
        let Some(t) = self.play_thread.as_mut() else { return };
        let Some(idx) = t.local_clients.iter().position(|c| c.client_id == id) else { return };
        let is_last = t.local_clients.len() == 1;
        t.leave_requested |= is_last;
        let after = if is_last { "Play stopped" } else { "it left Play" };
        let who = if name == "Client" { "The client".to_owned() } else { format!("{name}'s client") };
        self.play_failed(format!("{who} {how}: {after}"));
        if !is_last {
            self.remove_worker_client(idx, host);
        }
    }

    /// Play lost its server or a client: says so in Output, in the editor's
    /// message and at the end of a --playtest-only run.
    fn play_failed(&mut self, what: String) {
        self.error(what.clone());
        self.play_failure = Some(what);
    }

    pub(crate) fn threaded_luau(&mut self, side: Side, code: &str, identity: u8) -> Option<String> {
        let edits = EditorEdits::take(self);
        let multi_window = self.is_multi_window();
        let worker = self.play_thread.as_mut()?;
        worker.flush_edits(multi_window, edits);
        let edits = worker.queued_edits.take().expect("edits scanned before Lua command");
        let code = code.to_owned();
        worker.worker.submit(move |game, _| {
            edits.apply(game);
            game.run_luau_as(side, &code, identity)
        })
            .and_then(|reply| reply.recv()).ok().flatten()
    }

    pub(crate) fn threaded_luau_client(&mut self, client_idx: usize, code: &str, identity: u8) -> Option<String> {
        let edits = EditorEdits::take(self);
        let multi_window = self.is_multi_window();
        let worker = self.play_thread.as_mut()?;
        worker.flush_edits(multi_window, edits);
        if worker.parallel_clients {
            let lc = worker.local_clients.get(client_idx)?;
            return lc.eval_luau(code.to_owned(), identity);
        }
        let edits = worker.queued_edits.take().expect("edits scanned before Lua command");
        let code = code.to_owned();
        worker.worker.submit(move |game, _| {
            edits.apply(game);
            game.run_luau_client_as(client_idx, &code, identity)
        })
            .and_then(|reply| reply.recv()).ok().flatten()
    }

    /// Runs `f` on the Play worker's game (editor edits flushed to it
    /// first, as for a Luau command) and waits for its answer. None when
    /// Play isn't threaded or the worker is gone.
    pub(crate) fn on_play_worker<R: Send + 'static>(&mut self, f: impl FnOnce(&mut Game) -> R + Send + 'static) -> Option<R> {
        self.play_thread.as_ref()?;
        let edits = EditorEdits::take(self);
        let multi_window = self.is_multi_window();
        let worker = self.play_thread.as_mut()?;
        worker.flush_edits(multi_window, edits);
        let edits = worker.queued_edits.take().expect("edits scanned before the call");
        worker.worker.submit(move |game, _| {
            edits.apply(game);
            f(game)
        })
            .and_then(|reply| reply.recv()).ok()
    }

    /// The client `Side::Client` means to the editor when clients run on their
    /// own threads: the one in front, else the one last viewed. None when they
    /// don't (the Play worker's game then has the clients itself).
    pub(crate) fn local_client_in_front(&self) -> Option<u64> {
        let worker = self.play_thread.as_ref().filter(|t| t.parallel_clients)?;
        if let Some(idx) = self.focused_play_client() {
            // In multi-window mode, `focused_client` indexes `client_windows`,
            // whose order can differ from `local_clients` (first-frame order).
            if self.is_multi_window() {
                if let Some(cid) = self
                    .play
                    .as_ref()
                    .and_then(|s| s.client_windows.get(idx))
                    .map(|w| w.client_id)
                {
                    if worker.local_clients.iter().any(|c| c.client_id == cid) {
                        return Some(cid);
                    }
                }
            }
            return worker
                .local_clients
                .get(idx)
                .or(worker.local_clients.first())
                .map(|c| c.client_id);
        }
        worker
            .local_clients
            .get(worker.local_viewed)
            .or(worker.local_clients.first())
            .map(|c| c.client_id)
    }

    /// `on_play_worker` for a client that runs on its own thread. (The Play
    /// worker's own copy of it only relays: no script of the player runs
    /// there and what a chunk makes there never reaches the client.) None when
    /// the client has not joined yet or is gone.
    pub(crate) fn on_local_client<R: Send + 'static>(
        &mut self,
        client_id: u64,
        f: impl FnOnce(&mut Game) -> R + Send + 'static,
    ) -> Option<R> {
        self.play_thread.as_ref()?;
        let edits = EditorEdits::take(self);
        let multi_window = self.is_multi_window();
        let worker = self.play_thread.as_mut()?;
        worker.flush_edits(multi_window, edits);
        worker.local_clients.iter().find(|c| c.client_id == client_id)?.run(f)
    }

    /// Which client a chunk of `luau_eval` runs on, by the chunk's id: its
    /// outcome is there whichever client is in front by then.
    pub(crate) fn note_client_eval(&mut self, id: u64, client_id: u64) {
        if let Some(t) = self.play_thread.as_mut() {
            t.client_evals.insert(id, client_id);
        }
    }

    pub(crate) fn client_eval(&self, id: u64) -> Option<u64> {
        self.play_thread.as_ref()?.client_evals.get(&id).copied()
    }

    pub(crate) fn end_client_eval(&mut self, id: u64) {
        if let Some(t) = self.play_thread.as_mut() {
            t.client_evals.remove(&id);
        }
    }

    pub(crate) fn threaded_status(&self) -> Option<String> {
        self.play.as_ref()?.presentation.as_ref().map(|view| view.status.clone())
    }

    pub(crate) fn threaded_sim_steps(&self) -> Option<u64> {
        self.play.as_ref()?.presentation.as_ref()?.sim_steps
    }
}

/// How long `ThreadedPlay::receive` waits for the step in flight.
#[derive(Clone, Copy)]
enum Join {
    Block,
    Upto(std::time::Duration),
    Poll,
}

enum Receive {
    Available,
    Pending,
    Stopped,
}

impl ThreadedPlay {
    fn apply_main_client_frame(&mut self, main: &mut Game, frame: ClientPublishedFrame) {
        if let Some(snap) = frame.snapshot {
            if self.main_showing_local_client {
                if let Some(s) = main.play.as_mut() {
                    let edits = take_doc_edits(&mut main.doc, &mut s.sent_selection);
                    if !edits.is_empty() {
                        self.early_client_edits.push((frame.client_id, edits));
                    }
                }
            }
            let src_doc_id = snap.source_document_id();
            let replaced = snap
                .apply(&mut self.local_client_receiver, &mut main.doc, &mut main.cam)
                .expect("client publications arrive in order");
            if let Some((old_doc, _)) = replaced {
                if old_doc.id != main.doc.id {
                    rustudio_engine::gui::clear_styled_doc(old_doc.id);
                    rustudio_engine::runtime::domains::world::misc::clear_wireframe_doc(old_doc.id);
                }
                egui_wgpu::prewarm::drop_later(old_doc);
            }
            rustudio_engine::gui::apply_styled_snapshot(main.doc.id, frame.styled);
            rustudio_engine::runtime::domains::world::misc::set_wireframe_doc_alias(main.doc.id, src_doc_id);
            let _ = main.doc.marks_for(Reader::RenderSnapshot);
            main.gui.ack_textbox_edit(frame.tb_ack_seq, &main.doc);
            if !self.main_showing_local_client {
                rustudio_core::load_trace::mark("session: client shown");
            }
            self.main_showing_local_client = true;
        }
        if let Some(s) = main.play.as_mut() {
            s.showing = Side::Client;
            s.viewed_client = self.local_viewed;
            s.mouse_behavior = frame.mouse_behavior;
            s.mouse_icon = frame.mouse_icon;
            s.camera_scriptable = frame.camera_scriptable;
            s.cursor_image = frame.cursor_image;
            s.game.clickable = frame.clickable;
            s.game.kicked = frame.kicked;
            s.game.core_scripts_active = frame.core_scripts_active;
            s.game.flashes = frame.flashes;
            let mut view = frame.view;
            if view.sim_steps.is_none() {
                view.sim_steps = s.presentation.as_ref().and_then(|p| p.sim_steps);
            }
            s.presentation = Some(view);
        }
    }

    /// Drains published frames from `LocalClientWorker` threads into `Main`.
    /// When `allow_join` is true (called right before rendering the 3D client
    /// viewport after `Main`'s non-client UI pass overlapped with the client
    /// step), uses a bounded frame-period-scaled `Condvar` join on the focused
    /// client so frame `N`'s input lands on frame `N`.
    fn drain_local_clients(
        &mut self,
        main: &mut Game,
        target_idx: Option<usize>,
        allow_join: bool,
    ) {
        let multi_window = main.is_multi_window();
        let viewed = self.local_viewed;
        let showing_client = self.local_showing == Side::Client;
        let focused_multi = multi_window
            .then(|| main.play.as_ref().and_then(|s| s.focused_client))
            .flatten();

        let trace = stall_trace::enabled();
        let trace_now = trace.then(rustudio_core::time::Instant::now);
        let main_dt_ms = trace_now.map_or(0.0, |now| {
            let dt = self
                .stall_last_main_at
                .map_or(0.0, |prev| now.saturating_duration_since(prev).as_secs_f64() * 1000.0);
            self.stall_last_main_at = Some(now);
            dt
        });
        let active_tracked_idx = if multi_window {
            focused_multi.or((!self.local_clients.is_empty()).then_some(0))
        } else if showing_client && viewed < self.local_clients.len() {
            Some(viewed)
        } else {
            None
        };
        let mut tracked_frames_drained = 0usize;
        let mut tracked_join_waited_ms = 0.0f64;

        let mut main_frames: Vec<ClientPublishedFrame> = Vec::new();
        let mut any_leave = false;
        let already_drained_this_frame = self.drained_since_dispatch && self.last_drained_frame == main.frame_no;
        for (idx, lc) in self.local_clients.iter_mut().enumerate() {
            if let Some(how) = lc.take_failure() {
                self.failed_clients.push((lc.client_id, lc.name.clone(), how));
            }
            // If another client tab already drained all mailboxes on this
            // frame, only re-poll the specific target client being rendered now.
            if already_drained_this_frame && target_idx != Some(idx) {
                continue;
            }
            let is_join_target = allow_join
                && if multi_window {
                    focused_multi == Some(idx) && target_idx.is_none_or(|t| t == idx)
                } else {
                    showing_client && idx == viewed
                };
            let join_budget = lc.join_budget(is_join_target);
            let t_join = (trace && active_tracked_idx == Some(idx)).then(rustudio_core::time::Instant::now);
            let Some((frames, log, scopes, terrain_lod)) = lc.drain_for_display(join_budget) else {
                continue;
            };
            if let Some(t) = t_join {
                tracked_join_waited_ms = t.elapsed().as_secs_f64() * 1000.0;
                tracked_frames_drained = frames.len();
            }
            if !log.is_empty() {
                main.append_play_output(log);
            }
            if !terrain_lod.is_empty() {
                main.terrain_lod_meshes.extend(terrain_lod);
            }
            for (name, amount, calls) in scopes {
                rustudio_core::bench::add(name, amount, calls);
            }
            for frame in frames {
                if frame.leave_requested {
                    any_leave = true;
                }
                if multi_window {
                    if let Some(s) = main.play.as_mut() {
                        let win = match s.client_windows.iter_mut().find(|w| w.client_id == frame.client_id) {
                            Some(w) => w,
                            None => {
                                let mut w = crate::play::ClientWindowState::new(frame.client_id, frame.name.clone());
                                w.full_quality = s.default_full_quality;
                                s.client_windows.push(w);
                                s.client_windows.last_mut().unwrap()
                            }
                        };
                        win.name = frame.name;
                        if let Some(snap) = frame.snapshot {
                            let edits = take_doc_edits(&mut win.doc, &mut win.sent_selection);
                            if !edits.is_empty() {
                                self.early_client_edits.push((win.client_id, edits));
                            }
                            let src_doc_id = snap.source_document_id();
                            if win.view.is_none() {
                                rustudio_core::load_trace::mark("session: client shown");
                            }
                            if let Ok(Some((old_win_doc, _))) =
                                snap.apply(&mut win.receiver, &mut win.doc, &mut win.cam)
                            {
                                if old_win_doc.id != win.doc.id {
                                    rustudio_engine::gui::clear_styled_doc(old_win_doc.id);
                                    rustudio_engine::runtime::domains::world::misc::clear_wireframe_doc(old_win_doc.id);
                                }
                                egui_wgpu::prewarm::drop_later(old_win_doc);
                            }
                            let _ = win.doc.marks_for(Reader::RenderSnapshot);
                            rustudio_engine::gui::apply_styled_snapshot(win.doc.id, frame.styled);
                            rustudio_engine::runtime::domains::world::misc::set_wireframe_doc_alias(win.doc.id, src_doc_id);
                            win.gui.ack_textbox_edit(frame.tb_ack_seq, &win.doc);
                        }

                        win.mouse_behavior = frame.mouse_behavior;
                        win.mouse_icon = frame.mouse_icon;
                        win.cursor_image = frame.cursor_image;
                        win.clickable = frame.clickable;
                        win.kicked = frame.kicked;
                        win.core_scripts_active = frame.core_scripts_active;
                        win.chat_on = frame.chat_on;
                        win.topbar_inset = frame.topbar_inset;
                        win.flashes = frame.flashes;
                        win.has_character = frame.has_character;
                        win.view = Some(frame.view.clone());
                        if s.focused_client == Some(idx) || (!s.multi_client && idx == 0) {
                            let mut mirrored = frame.view;
                            if let Some(prev) = s.presentation.as_ref() {
                                mirrored.skip = prev.skip.clone();
                                mirrored.status = prev.status.clone();
                                if mirrored.sim_steps.is_none() {
                                    mirrored.sim_steps = prev.sim_steps;
                                }
                            }
                            s.presentation = Some(mirrored);
                        }
                    }
                } else if showing_client && idx == viewed {
                    main_frames.push(frame);
                }
            }
        }
        let t_apply = trace.then(rustudio_core::time::Instant::now);
        for frame in main_frames {
            self.apply_main_client_frame(main, frame);
        }
        let apply_ms = t_apply.map_or(0.0, |t| t.elapsed().as_secs_f64() * 1000.0);
        if let (Some(now), Some(_)) = (trace_now, active_tracked_idx) {
            let play_time_s = main.play.as_ref().map_or(0.0, |s| s.time);
            if tracked_frames_drained > 0 {
                if let Some(prev) = self.stall_last_client_apply_at {
                    let client_age_ms = now.saturating_duration_since(prev).as_secs_f64() * 1000.0;
                    if client_age_ms > stall_trace::THRESHOLD_MS {
                        stall_trace::write_line(format_args!(
                            "MAIN event=RECOVERED main_dt_ms={main_dt_ms:.1} client_age_ms={client_age_ms:.1} frames_drained={tracked_frames_drained} join_waited_ms={tracked_join_waited_ms:.1} apply_ms={apply_ms:.1} play_time_s={play_time_s:.3}"
                        ));
                    }
                }
                self.stall_last_client_apply_at = Some(now);
                self.stall_last_emit_at = None;
            } else if let Some(prev) = self.stall_last_client_apply_at {
                let client_age_ms = now.saturating_duration_since(prev).as_secs_f64() * 1000.0;
                let due = self.stall_last_emit_at.is_none_or(|e| {
                    now.saturating_duration_since(e) >= rustudio_core::time::Duration::from_millis(250)
                });
                if client_age_ms > stall_trace::THRESHOLD_MS && due {
                    stall_trace::write_line(format_args!(
                        "MAIN event=STALLED main_dt_ms={main_dt_ms:.1} client_age_ms={client_age_ms:.1} frames_drained=0 join_waited_ms={tracked_join_waited_ms:.1} apply_ms={apply_ms:.1} play_time_s={play_time_s:.3}"
                    ));
                    self.stall_last_emit_at = Some(now);
                }
            }
        }
        self.last_drained_frame = main.frame_no;
        self.drained_since_dispatch = true;
        if any_leave {
            self.leave_requested = true;
        }
    }

    /// Dispatches frame `N`'s UI input and Explorer edits to every
    /// `LocalClientWorker` so the client thread simulates frame `N` in
    /// parallel with `Main`'s non-client UI pass before `drain_local_clients`
    /// runs ahead of the 3D client viewport render.
    fn dispatch_local_clients(
        &mut self,
        main: &mut Game,
        keyboard: &mut PlayKeyboard,
        taken_edits: &mut EditorEdits,
    ) {
        self.drained_since_dispatch = false;
        let multi_window = main.is_multi_window();
        let profile_lua = rustudio_core::bench::lua_prof_on();
        let viewed = self.local_viewed;
        let showing_client = self.local_showing == Side::Client;

        let mut client_edits_by_id = self.split_client_edits(multi_window, taken_edits);

        let is_solo = main.play.as_ref().is_some_and(|s| !s.multi_client);
        if multi_window {
            let focused = main.play.as_ref().and_then(|s| s.focused_client);
            let menu_target = focused.or_else(|| is_solo.then_some(0));
            let (menu_open, menu_events, settings, reset, leave, touch_input) = main
                .play
                .as_mut()
                .filter(|_| menu_target.is_some())
                .map(|s| {
                    let p = &mut s.game;
                    (
                        p.menu_open,
                        std::mem::take(&mut p.menu_events),
                        std::mem::take(&mut p.menu.lua),
                        std::mem::take(&mut p.reset_request),
                        std::mem::take(&mut p.leave_request),
                        std::mem::take(&mut p.touch_input),
                    )
                })
                .unwrap_or_default();
            let mut menu_bundle = Some((menu_open, menu_events, settings, reset, leave, touch_input));
            for (idx, lc) in self.local_clients.iter_mut().enumerate() {
                let is_focused = focused == Some(idx);
                let audible = is_solo || is_focused;
                let edits = client_edits_by_id.remove(&lc.client_id).unwrap_or_default();
                let target_menu = (menu_target == Some(idx)).then(|| menu_bundle.take()).flatten();
                let has_menu_work = target_menu.as_ref().is_some_and(|(_, ev, st, rst, lv, ti)| {
                    !ev.is_empty() || !st.is_empty() || *rst || *lv || !ti.is_empty()
                });
                let input = if let Some(win) = main
                    .play
                    .as_mut()
                    .and_then(|s| s.client_windows.iter_mut().find(|w| w.client_id == lc.client_id))
                {
                    let full_quality = win.full_quality;
                    let viewport = if win.viewport_rect != Rect::NOTHING {
                        win.viewport_rect
                    } else {
                        main.viewport_rect
                    };
                    let gui_layout_delta = std::mem::take(&mut win.pending_gui_layout_delta);
                    if is_focused {
                        let kb = win.pending_keyboard.take().unwrap_or_else(PlayKeyboard::unfocused);
                        let (mo, me, st, rst, lv, mut ti) = target_menu.unwrap_or_default();
                        ti.extend(std::mem::take(&mut win.pending_touch_input));
                        Some(ClientInputFrame {
                            keyboard: kb,
                            phys: win.phys.clone(),
                            viewport,
                            native_safe_insets: main.native_safe_insets,
                            device: main.device.clone(),
                            input_flip: main.input_flip,
                            controller_on: main.controller_on,
                            frame_no: main.frame_no,
                            profile_lua,
                            events: std::mem::take(&mut win.pending_input),
                            gui_events: std::mem::take(&mut win.pending_gui_events),
                            gui_layout_delta,
                            mouse_delta: std::mem::take(&mut win.pending_mouse_delta),
                            mouse_moved: std::mem::take(&mut win.pending_mouse_moved),
                            mouse_move_processed: std::mem::take(&mut win.pending_mouse_move_processed),
                            mouse_buttons: std::mem::take(&mut win.pending_uis_mouse),
                            touch_input: ti,
                            wheel: std::mem::take(&mut win.pending_wheel),
                            wheel_processed: std::mem::take(&mut win.pending_wheel_processed),
                            menu_open: mo,
                            menu_events: me,
                            settings: st,
                            reset: rst,
                            leave: lv,
                            key_taps: std::mem::take(&mut win.pending_key_taps),
                            active: std::mem::take(&mut win.pending_active),
                            edits,
                            is_focused: true,
                            needs_snapshot: true,
                            full_quality,
                            audible,
                        })
                    } else {
                        win.pending_keyboard = None;
                        win.pending_input = PlayInput::default();
                        win.pending_gui_events.clear();
                        win.pending_mouse_delta = glam::Vec2::ZERO;
                        win.pending_mouse_moved = false;
                        win.pending_mouse_move_processed = false;
                        win.pending_uis_mouse.clear();
                        win.pending_touch_input.clear();
                        win.pending_wheel.clear();
                        win.pending_wheel_processed = false;
                        win.pending_key_taps.clear();
                        win.pending_active = false;
                        if !gui_layout_delta.is_empty() || !edits.is_empty() || has_menu_work {
                            let (mo, me, st, rst, lv, ti) = target_menu.unwrap_or_default();
                            Some(ClientInputFrame {
                                keyboard: PlayKeyboard::unfocused(),
                                phys: PhysicalKeys::default(),
                                viewport,
                                native_safe_insets: main.native_safe_insets,
                                device: main.device.clone(),
                                input_flip: main.input_flip,
                                controller_on: main.controller_on,
                                frame_no: main.frame_no,
                                profile_lua,
                                events: PlayInput::default(),
                                gui_events: Vec::new(),
                                gui_layout_delta,
                                mouse_delta: glam::Vec2::ZERO,
                                mouse_moved: false,
                                mouse_move_processed: false,
                                mouse_buttons: Vec::new(),
                                touch_input: ti,
                                wheel: Vec::new(),
                                wheel_processed: false,
                                menu_open: mo,
                                menu_events: me,
                                settings: st,
                                reset: rst,
                                leave: lv,
                                key_taps: Vec::new(),
                                active: false,
                                edits,
                                is_focused: false,
                                needs_snapshot: true,
                                full_quality,
                                audible,
                            })
                        } else {
                            lc.send(ClientCmd::SetMode {
                                frame_no: main.frame_no,
                                needs_snapshot: true,
                                is_focused: false,
                                full_quality,
                                audible,
                                profile_lua,
                            });
                            None
                        }
                    }
                } else {
                    if !edits.is_empty() {
                        lc.send(ClientCmd::Edits(edits));
                    }
                    None
                };
                if let Some(frame) = input {
                    if is_focused {
                        let prev = self.last_sent_phys.entry(lc.client_id).or_default();
                        let urgent = frame.has_urgent_input(prev);
                        *prev = frame.phys.clone();
                        lc.note_sent_frame(frame.frame_no, urgent);
                    }
                    lc.send(ClientCmd::Input(Box::new(frame)));
                }
            }
        } else {
            for (idx, lc) in self.local_clients.iter_mut().enumerate() {
                let edits = client_edits_by_id.remove(&lc.client_id).unwrap_or_default();
                let audible = is_solo || (showing_client && idx == viewed);
                if showing_client && idx == viewed {
                    let kb = std::mem::replace(keyboard, PlayKeyboard::unfocused());
                    let s = main.play.as_mut().expect("Play presentation session");
                    let p = &mut s.game;
                    let gui_layout_delta = std::mem::take(&mut p.gui_layout_delta);
                    let frame = ClientInputFrame {
                        keyboard: kb,
                        phys: main.phys.clone(),
                        viewport: main.viewport_rect,
                        native_safe_insets: main.native_safe_insets,
                        device: main.device.clone(),
                        input_flip: main.input_flip,
                        controller_on: main.controller_on,
                        frame_no: main.frame_no,
                        profile_lua,
                        events: std::mem::take(&mut p.input),
                        gui_events: std::mem::take(&mut p.gui_events),
                        gui_layout_delta,
                        mouse_delta: std::mem::take(&mut s.mouse_delta),
                        mouse_moved: std::mem::take(&mut s.mouse_moved),
                        mouse_move_processed: std::mem::take(&mut s.mouse_move_processed),
                        mouse_buttons: std::mem::take(&mut p.uis_mouse),
                        touch_input: std::mem::take(&mut p.touch_input),
                        wheel: std::mem::take(&mut s.wheel),
                        wheel_processed: std::mem::take(&mut s.wheel_processed),
                        menu_open: p.menu_open,
                        menu_events: std::mem::take(&mut p.menu_events),
                        settings: std::mem::take(&mut p.menu.lua),
                        reset: std::mem::take(&mut p.reset_request),
                        leave: std::mem::take(&mut p.leave_request),
                        key_taps: std::mem::take(&mut p.key_taps),
                        active: std::mem::take(&mut p.input_active),
                        edits,
                        is_focused: true,
                        needs_snapshot: true,
                        full_quality: true,
                        audible,
                    };
                    let prev = self.last_sent_phys.entry(lc.client_id).or_default();
                    let urgent = frame.has_urgent_input(prev);
                    *prev = frame.phys.clone();
                    lc.note_sent_frame(frame.frame_no, urgent);
                    lc.send(ClientCmd::Input(Box::new(frame)));
                } else {
                    if !edits.is_empty() {
                        lc.send(ClientCmd::Edits(edits));
                    }
                    lc.send(ClientCmd::SetMode {
                        frame_no: main.frame_no,
                        needs_snapshot: false,
                        is_focused: false,
                        full_quality: false,
                        audible,
                        profile_lua,
                    });
                }
            }
        }
    }

    /// Takes the edits that belong to `LocalClientWorker` threads out of
    /// `taken`, oldest first per client; what stays is the server's.
    fn split_client_edits(
        &mut self,
        multi_window: bool,
        taken: &mut EditorEdits,
    ) -> rustc_hash::FxHashMap<u64, Vec<EditorEdit>> {
        let mut by_id: rustc_hash::FxHashMap<u64, Vec<EditorEdit>> = Default::default();
        for (cid, ops) in self
            .early_client_edits
            .drain(..)
            .chain(std::mem::take(&mut taken.client_edits))
        {
            by_id.entry(cid).or_default().extend(ops);
        }
        // In single-window mode while viewing a Client, main-doc Explorer edits
        // belong to that client thread, not the server. (A stopping server has
        // no client threads left: the view shows a client that is gone.)
        if !multi_window && self.local_showing == Side::Client && !taken.edits.is_empty() {
            let edits = std::mem::take(&mut taken.edits);
            if let Some(lc) = self.local_clients.get(self.local_viewed) {
                by_id.entry(lc.client_id).or_default().extend(edits);
            }
        }
        taken.side = Side::Server;
        by_id
    }

    /// Hands over the editor's edits ahead of a command that must see them:
    /// the client threads' at once, the rest queued for the worker.
    fn flush_edits(&mut self, multi_window: bool, mut edits: EditorEdits) {
        if self.parallel_clients {
            for (cid, ops) in self.split_client_edits(multi_window, &mut edits) {
                if let Some(lc) = self.local_clients.iter().find(|c| c.client_id == cid) {
                    lc.send(ClientCmd::Edits(ops));
                }
            }
        }
        self.queue_edits(edits);
    }

    fn queue_edits(&mut self, edits: EditorEdits) {
        if let Some(queued) = &mut self.queued_edits {
            debug_assert_eq!(queued.side, edits.side);
            queued.edits.extend(edits.edits);
            queued.client_edits.extend(edits.client_edits);
        } else {
            self.queued_edits = Some(edits);
        }
    }

    fn receive(&mut self, main: &mut Game, host: &mut dyn GameHost, wait: Join) -> Receive {
        if let Some(mailbox) = self.server_mailbox.as_ref() {
            let (pubs, stopped) = mailbox
                .lock()
                .map(|mut mb| (std::mem::take(&mut mb.publications), mb.stopped))
                .unwrap_or((Vec::new(), true));
            let stopped = stopped || self.worker.is_dead();
            for mut frame in pubs {
                if self.parallel_clients && self.main_showing_local_client {
                    if let PublishedFrame::Updated(pres) = &mut frame.frame {
                        pres.snapshot = None;
                    }
                }
                self.follow_local_input |= frame.follow_local_input;
                frame.apply(main, &mut self.receiver, host);
                if main.play.is_none() {
                    return Receive::Stopped;
                }
            }
            if stopped && main.play.is_some() {
                main.play_failed(SERVER_CRASHED.into());
                main.stop_play(host);
                return Receive::Stopped;
            }
            if self.pending.is_none() {
                return if main.play.is_some() { Receive::Available } else { Receive::Stopped };
            }
        }
        if let Some(pending) = self.pending.as_ref() {
            let _join = rustudio_core::bench::scope("gameplay_publish_wait");
            let result = match wait {
                Join::Block => pending.recv().ok(),
                Join::Poll => match pending.try_recv() {
                    Ok(frame) => Some(frame),
                    Err(mpsc::TryRecvError::Empty) => {
                        rustudio_core::bench::add("gameplay_wait_timeouts", 0.0, 1);
                        return Receive::Pending;
                    }
                    Err(mpsc::TryRecvError::Disconnected) => None,
                },
                Join::Upto(budget) => match pending.recv_timeout(budget) {
                    Ok(frame) => Some(frame),
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        self.worker_overrunning = true;
                        rustudio_core::bench::add("gameplay_wait_timeouts", 0.0, 1);
                        return Receive::Pending;
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => None,
                },
            };
            drop(_join);
            if let Some(submitted) = self.submitted.take() {
                let secs = submitted.elapsed().as_secs_f32();
                self.step_secs = if self.step_secs == 0.0 { secs } else { self.step_secs * 0.8 + secs * 0.2 };
            }
            if self.step_secs > self.join_budget.as_secs_f32() {
                self.worker_overrunning = true;
            } else if self.step_secs < self.join_budget.as_secs_f32() * JOIN_RESUME {
                self.worker_overrunning = false;
            }
            self.pending = None;
            let Some((frame, source)) = result else {
                main.play_failed(SERVER_CRASHED.into());
                main.stop_play(host);
                return Receive::Stopped;
            };
            let mut frame = frame;
            if self.parallel_clients && self.main_showing_local_client {
                if let PublishedFrame::Updated(pres) = &mut frame.frame {
                    pres.snapshot = None;
                }
            }
            self.source = Some(source);
            self.follow_local_input |= frame.follow_local_input;
            frame.apply(main, &mut self.receiver, host);
        }
        if main.play.is_some() { Receive::Available } else { Receive::Stopped }
    }
}

impl Game {
    pub(super) fn show_worker_target(&mut self, side: Side, client_idx: usize, host: &mut dyn GameHost) {
        let Some(mut threaded) = self.play_thread.take() else { return };
        if threaded.parallel_clients {
            if self.is_multi_window() && side == Side::Client {
                self.play_thread = Some(threaded);
                return;
            }
            // The displayed document still belongs to the outgoing side. Route
            // its last edits before changing the client id or replacing the mirror.
            threaded.flush_edits(self.is_multi_window(), EditorEdits::take(self));
            if let Some(edits) = threaded.queued_edits.take().filter(|e| !e.edits.is_empty()) {
                // Ordered before any subsequent server capture or command.
                let _ = threaded.worker.post(move |game, _| edits.apply(game));
            }
            let old_showing = threaded.local_showing;
            if old_showing == Side::Server && side == Side::Client {
                if let Some(s) = self.play.as_mut() {
                    s.server_cam = self.cam.clone();
                }
            }
            threaded.local_showing = side;
            let idx = client_idx.min(threaded.local_clients.len().saturating_sub(1));
            threaded.local_viewed = idx;
            if let Some(s) = self.play.as_mut() {
                s.showing = side;
                s.viewed_client = idx;
            }
            if side == Side::Client {
                threaded.skip_main_snapshot.store(!self.is_multi_window(), Ordering::Relaxed);
                threaded.local_client_receiver = SnapshotReceiver::default();
                if let Some(lc) = threaded.local_clients.get(idx) {
                    // Discard any stale queued deltas for this client before resetting its source.
                    if let Ok(mut mb) = lc.mailbox.lock() {
                        mb.frames.clear();
                    }
                    if let Some(frame) = lc.reset_and_capture() {
                        threaded.apply_main_client_frame(self, frame);
                    }
                }
                self.play_thread = Some(threaded);
                return;
            }
            // Switching back to Server: drain any in-flight server publication
            // FIRST (with `main_showing_local_client` still active so stale
            // deltas are discarded), then reset server snapshot receiver/source.
            let saved_server_cam = (old_showing == Side::Client)
                .then(|| self.play.as_ref().map(|s| s.server_cam.clone()))
                .flatten();
            if !matches!(threaded.receive(self, host, Join::Block), Receive::Available) {
                return;
            }
            threaded.skip_main_snapshot.store(false, Ordering::Relaxed);
            threaded.main_showing_local_client = false;
            threaded.receiver = SnapshotReceiver::default();
            let worker_cam = saved_server_cam.clone();
            if threaded.server_mailbox.is_some() {
                let Ok(reply) = threaded.worker.submit(move |game, worker_host| {
                    if let Some(cam) = worker_cam {
                        game.cam = cam;
                    }
                    if let Some(auto) = worker_host.auto_step.as_mut() {
                        if let Ok(mut mb) = auto.mailbox.lock() {
                            for p in &mut mb.publications {
                                if let PublishedFrame::Updated(pres) = &mut p.frame {
                                    pres.snapshot = None;
                                }
                            }
                        }
                        auto.source.main = SnapshotSource::default();
                        let ui = worker_host.hooks.capture_play_ui(game);
                        let pub_ = Publication::capture_opts(
                            game,
                            &mut auto.source,
                            None,
                            true,
                            ui,
                            false,
                            true,
                        );
                        if let Ok(mut mb) = auto.mailbox.lock() {
                            mb.push(pub_);
                        }
                    }
                }) else {
                    self.error("Play worker stopped before changing sides");
                    self.stop_play(host);
                    return;
                };
                let _ = reply.recv();
                if matches!(threaded.receive(self, host, Join::Block), Receive::Available) {
                    if let Some(cam) = saved_server_cam {
                        self.cam = cam;
                    }
                    self.play_thread = Some(threaded);
                }
                return;
            }
            let mut source = threaded.source.take().expect("last snapshot was applied");
            source.main = SnapshotSource::default();
            let Ok(reply) = threaded.worker.submit(move |game, worker_host| {
                if let Some(cam) = worker_cam {
                    game.cam = cam;
                }
                let ui = worker_host.hooks.capture_play_ui(game);
                (
                    Publication::capture_opts(game, &mut source, None, true, ui, false, true),
                    source,
                )
            }) else {
                self.error("Play worker stopped before changing sides");
                self.stop_play(host);
                return;
            };
            threaded.pending = Some(reply);
            if matches!(threaded.receive(self, host, Join::Block), Receive::Available) {
                if let Some(cam) = saved_server_cam {
                    self.cam = cam;
                }
                self.play_thread = Some(threaded);
            }
            return;
        }
        threaded.flush_edits(self.is_multi_window(), EditorEdits::take(self));
        if !matches!(threaded.receive(self, host, Join::Block), Receive::Available) {
            return;
        }
        let edits = threaded.queued_edits.take().expect("edits scanned before side change");
        let mut source = threaded.source.take().expect("last snapshot was applied");
        let Ok(reply) = threaded.worker.submit(move |game, worker_host| {
            edits.apply(game);
            game.show_play_target(side, client_idx, worker_host);
            let ui = worker_host.hooks.capture_play_ui(game);
            (Publication::capture(game, &mut source, None, true, ui), source)
        }) else {
            self.error("Play worker stopped before changing sides");
            self.stop_play(host);
            return;
        };
        threaded.pending = Some(reply);
        if matches!(threaded.receive(self, host, Join::Block), Receive::Available) {
            self.play_thread = Some(threaded);
        }
    }

    pub(super) fn add_worker_client(&mut self, host: &mut dyn GameHost) -> Option<usize> {
        let Some(mut threaded) = self.play_thread.take() else { return None };
        if threaded.parallel_clients {
            if !matches!(threaded.receive(self, host, Join::Block), Receive::Available) {
                return None;
            }
            let (peer_link, guest_link) = crate::play::network::local_pair();
            let Ok(added_rx) = threaded.worker.submit(move |game, worker_host| {
                let slot = game.add_play_slot(worker_host, true)?;
                let (id, name) = {
                    let s = game.play.as_ref()?;
                    (
                        *s.client_ids.get(slot)?,
                        s.client_names.get(slot).cloned().unwrap_or_else(|| format!("Player{}", slot + 1)),
                    )
                };
                let peer = crate::play::network::Peer::new_local(id, peer_link);
                worker_host.bind_peer_wake(&peer);
                worker_host.local_peers.push(peer);
                Some((slot, id, name))
            }) else {
                self.error("Play worker stopped before adding client");
                self.stop_play(host);
                return None;
            };
            let Some((slot, client_id, name)) = added_rx.recv().ok().flatten() else {
                self.play_thread = Some(threaded);
                return None;
            };
            let multi_window = self.is_multi_window();
            let default_hq = self.play.as_ref().is_some_and(|s| s.default_full_quality);
            let cfg = ClientInitCfg {
                viewport_rect: self.viewport_rect,
                native_safe_insets: self.native_safe_insets,
                device: self.device.clone(),
                input_flip: self.input_flip,
                controller_on: self.controller_on,
                keep_game_settings: self.keep_game_settings,
                multi_window,
                default_full_quality: default_hq,
                needs_snapshot: multi_window,
                is_focused: multi_window,
                audible: multi_window,
                avatar: None,
                early: None,
                account: self.account.play_copy(),
                place_path: self.doc.path.clone(),
            };
            match LocalClientWorker::spawn(client_id, name.clone(), guest_link, host.play_worker_host(), cfg) {
                Ok(cw) => {
                    threaded.local_clients.push(cw);
                    if let Some(s) = self.play.as_mut() {
                        s.client_count = threaded.local_clients.len();
                        if multi_window {
                            let mut w = crate::play::ClientWindowState::new(client_id, name);
                            w.full_quality = default_hq;
                            w.focus_requested = true;
                            s.client_windows.push(w);
                            s.focused_client = Some(s.client_windows.len() - 1);
                        }
                    }
                    self.play_thread = Some(threaded);
                    return Some(slot);
                }
                Err(e) => {
                    self.error(format!("Failed to start client thread: {e}"));
                    self.play_thread = Some(threaded);
                    return None;
                }
            }
        }
        threaded.flush_edits(self.is_multi_window(), EditorEdits::take(self));
        if !matches!(threaded.receive(self, host, Join::Block), Receive::Available) {
            return None;
        }
        let edits = threaded.queued_edits.take().expect("edits scanned before adding client");
        let mut source = threaded.source.take().expect("last snapshot was applied");
        let Ok(reply) = threaded.worker.submit(move |game, worker_host| {
            edits.apply(game);
            let _ = game.add_play_client(worker_host);
            let ui = worker_host.hooks.capture_play_ui(game);
            (Publication::capture(game, &mut source, None, true, ui), source)
        }) else {
            self.error("Play worker stopped before adding client");
            self.stop_play(host);
            return None;
        };
        let prev_count = self.play.as_ref().map_or(0, |s| s.client_count);
        threaded.pending = Some(reply);
        if matches!(threaded.receive(self, host, Join::Block), Receive::Available) {
            self.play_thread = Some(threaded);
            let now_count = self.play.as_ref().map_or(0, |s| s.client_count);
            if now_count > prev_count {
                return Some(now_count - 1);
            }
        }
        None
    }

    pub(super) fn remove_worker_client(&mut self, idx: usize, host: &mut dyn GameHost) -> bool {
        let Some(mut threaded) = self.play_thread.take() else { return false };
        if threaded.parallel_clients {
            if idx >= threaded.local_clients.len() {
                self.play_thread = Some(threaded);
                return false;
            }
            if !matches!(threaded.receive(self, host, Join::Block), Receive::Available) {
                return false;
            }
            let removed = threaded.local_clients.remove(idx);
            let cid = removed.client_id;
            let logs = removed.join();
            self.append_play_output(logs);
            let Ok(reply) = threaded.worker.submit(move |game, worker_host| {
                worker_host.local_peers.retain(|p| p.id() != cid);
                if let Some(slot) = game
                    .play
                    .as_ref()
                    .and_then(|s| s.client_ids.iter().position(|&id| id == cid))
                {
                    game.remove_play_client(slot, worker_host);
                }
            }) else {
                self.error("Play worker stopped before removing client");
                self.stop_play(host);
                return false;
            };
            let _ = reply.recv();
            if let Some(s) = self.play.as_mut() {
                s.client_count = threaded.local_clients.len();
                if s.multi_window {
                    s.client_windows.retain(|w| w.client_id != cid);
                    s.focused_client = s.focused_client.filter(|&i| i < s.client_windows.len());
                    s.inspected_client = s.inspected_client.filter(|&i| i < s.client_windows.len());
                }
            }
            if threaded.local_viewed >= threaded.local_clients.len() {
                threaded.local_viewed = threaded.local_clients.len().saturating_sub(1);
            }
            self.play_thread = Some(threaded);
            return true;
        }
        threaded.flush_edits(self.is_multi_window(), EditorEdits::take(self));
        if !matches!(threaded.receive(self, host, Join::Block), Receive::Available) {
            return false;
        }
        let edits = threaded.queued_edits.take().expect("edits scanned before removing client");
        let mut source = threaded.source.take().expect("last snapshot was applied");
        let prev_count = self.play.as_ref().map_or(0, |s| s.client_count);
        let Ok(reply) = threaded.worker.submit(move |game, worker_host| {
            edits.apply(game);
            let _ = game.remove_play_client(idx, worker_host);
            let ui = worker_host.hooks.capture_play_ui(game);
            (Publication::capture(game, &mut source, None, true, ui), source)
        }) else {
            self.error("Play worker stopped before removing client");
            self.stop_play(host);
            return false;
        };
        threaded.pending = Some(reply);
        if matches!(threaded.receive(self, host, Join::Block), Receive::Available) {
            self.play_thread = Some(threaded);
            let now_count = self.play.as_ref().map_or(0, |s| s.client_count);
            return now_count < prev_count;
        }
        false
    }

    pub fn has_play_worker(&self) -> bool {
        self.play_thread.is_some()
    }

    /// True when Play is running with parallel `LocalClientWorker` thread(s).
    pub fn is_parallel_play(&self) -> bool {
        self.play_thread
            .as_ref()
            .is_some_and(|t| t.parallel_clients)
    }

    #[cfg(test)]
    pub(crate) fn parallel_client_joined(&self) -> bool {
        self.play_thread
            .as_ref()
            .and_then(|t| t.local_clients.first())
            .is_some_and(|lc| lc.mailbox.lock().is_ok_and(|mb| mb.joined))
    }

    pub fn queue_play_side(
        &mut self,
        side: Side,
        run: impl FnOnce(
            &rustudio_engine::runtime::Runtime,
            Option<&Document>,
            &mut rustudio_engine::replicate::RepMap,
        ) + Send + 'static,
    ) {
        if let Some(threaded) = self.play_thread.as_ref() {
            let _ = threaded.worker.post(move |game, _| {
                game.with_play_side(side, run);
            });
        } else {
            self.with_play_side(side, run);
        }
    }

    pub(crate) fn worker_physics_report(&self) -> Option<(serde_json::Value, serde_json::Value)> {
        self.play_thread.as_ref()?.worker.submit(|game, _| game.physics_report())
            .and_then(|reply| reply.recv()).ok().flatten()
    }

    pub(crate) fn worker_lua_profile(&self, frames: f64) -> Option<serde_json::Value> {
        let threaded = self.play_thread.as_ref()?;
        let mut merged: std::collections::HashMap<String, (f64, u64)> = Default::default();
        let rows = threaded
            .worker
            .submit(|_, _| rustudio_core::bench::take_lua())
            .and_then(|reply| reply.recv())
            .ok()?;
        for (label, ms, calls) in rows {
            let e = merged.entry(label).or_insert((0.0, 0));
            e.0 += ms;
            e.1 += calls;
        }
        for lc in &threaded.local_clients {
            for (label, ms, calls) in lc.take_lua_profile() {
                let e = merged.entry(label).or_insert((0.0, 0));
                e.0 += ms;
                e.1 += calls;
            }
        }
        let mut out: Vec<(String, f64, u64)> = merged.into_iter().map(|(k, (ms, c))| (k, ms, c)).collect();
        out.sort_by(|a, b| b.1.total_cmp(&a.1));
        Some(serde_json::json!(out.into_iter().take(30)
            .map(|(label, ms, calls)| serde_json::json!({
                "what": label, "ms_per_frame": ms / frames, "calls": calls,
            })).collect::<Vec<_>>()))
    }

    /// The worker's engine calls from Lua (the bench's `api`, slowest first),
    /// and its RUSTUDIO_API_SITES file.
    pub(crate) fn worker_api_profile(&self, frames: f64) -> Option<serde_json::Value> {
        let threaded = self.play_thread.as_ref()?;
        let mut merged: std::collections::HashMap<String, (f64, u64)> = Default::default();
        let rows = threaded
            .worker
            .submit(move |_, _| {
                rustudio_core::bench::write_sites(frames as usize);
                rustudio_core::bench::take_api()
            })
            .and_then(|reply| reply.recv())
            .ok()?;
        for (label, ms, calls) in rows {
            let e = merged.entry(label).or_insert((0.0, 0));
            e.0 += ms;
            e.1 += calls;
        }
        for lc in &threaded.local_clients {
            for (label, ms, calls) in lc.take_api_profile() {
                let e = merged.entry(label).or_insert((0.0, 0));
                e.0 += ms;
                e.1 += calls;
            }
        }
        let mut out: Vec<(String, f64, u64)> = merged.into_iter().map(|(k, (ms, c))| (k, ms, c)).collect();
        out.sort_by(|a, b| b.1.total_cmp(&a.1));
        Some(serde_json::json!(out.into_iter().take(30)
            .map(|(label, ms, calls)| serde_json::json!({
                "what": label, "ms_per_frame": ms / frames, "calls": calls,
            })).collect::<Vec<_>>()))
    }
}

impl Game {
    /// Begins the close (Stop) on the gameplay worker, where the runtimes are.
    /// Shuts down any parallel `LocalClientWorker` threads first so the client
    /// disconnects before Server `BindToClose` runs.
    pub(crate) fn begin_close_worker(&mut self) {
        let mut client_logs = Vec::new();
        {
            let Some(t) = self.play_thread.as_mut() else { return };
            for lc in &mut t.local_clients {
                lc.signal_shutdown();
            }
            for lc in t.local_clients.drain(..) {
                client_logs.extend(lc.join());
            }
        }
        rustudio_core::load_trace::mark("session: clients stopped");
        if !client_logs.is_empty() {
            self.append_play_output(client_logs);
        }
        let Some(t) = self.play_thread.as_mut() else { return };
        if let Ok(Ok(logs)) = t
            .worker
            .submit(|game, worker_host| {
                // (a self-paced server keeps stepping: BindToClose callbacks
                // that wait finish, and its frames say when they have)
                worker_host.local_peers.clear();
                game.begin_close(worker_host);
                std::mem::take(&mut game.log)
            })
            .map(|reply| reply.recv())
        {
            self.append_play_output(logs);
        }
    }

    pub(super) fn stop_play_worker(&mut self) {
        let Some(mut worker) = self.play_thread.take() else { return };
        // Signal all parallel client threads to shut down concurrently, then
        // join them cleanly before stopping the server worker.
        for lc in &mut worker.local_clients {
            lc.signal_shutdown();
        }
        for lc in worker.local_clients.drain(..) {
            let logs = lc.join();
            self.append_play_output(logs);
        }
        if let Some(mailbox) = worker.server_mailbox.as_ref() {
            if let Ok(mut mb) = mailbox.lock() {
                for pub_ in mb.publications.drain(..) {
                    self.append_play_output(pub_.log);
                }
            }
        }
        if let Some(Ok((publication, _))) = worker.pending.take().map(|reply| reply.recv()) {
            self.append_play_output(publication.log);
        }
        let quiet = self.quiet_stop;
        if let Ok(Ok(logs)) = worker.worker.submit(move |game, worker_host| {
            worker_host.auto_step = None;
            worker_host.local_peers.clear();
            game.quiet_stop = quiet;
            game.stop_play_now(worker_host);
            std::mem::take(&mut game.log)
        }).map(|reply| reply.recv()) {
            self.append_play_output(logs);
            worker.worker.detach();
        }
    }
}

#[cfg(test)]
mod server_mailbox_tests {
    use super::*;

    fn dummy_pub(tb_ack_seq: u64) -> Publication {
        Publication {
            frame: PublishedFrame::Updated(Presentation {
                snapshot: None,
                styled: Default::default(),
                skip_client_frames: false,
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
                time: 0.0,
                showing: Side::Server,
                client_count: 1,
                viewed_client: 0,
                multi_client: false,
                multi_window: false,
                focused_client: None,
                client_ids: Vec::new(),
                client_names: Vec::new(),
                client_frames: Vec::new(),
                mouse_behavior: 0,
                mouse_icon: true,
                camera_scriptable: false,
                cursor_image: None,
                clickable: false,
                kicked: None,
                close_done: false,
                flashes: Vec::new(),
                core_scripts_active: false,
                tb_ack_seq,
            }),
            log: Vec::new(),
            end_test: None,
            scopes: Vec::new(),
            follow_local_input: false,
            publish_ui: None,
            terrain_lod: Vec::new(),
        }
    }

    #[test]
    fn server_mailbox_coalescing_preserves_max_tb_ack_seq() {
        let mut mb = ServerMailbox::default();
        mb.push(dummy_pub(7));
        mb.push(dummy_pub(3));
        assert_eq!(mb.publications.len(), 1);
        match &mb.publications[0].frame {
            PublishedFrame::Updated(pres) => assert_eq!(pres.tb_ack_seq, 7),
            _ => panic!("expected updated publication"),
        }
    }

    /// P4: Urgent Guest→Host CharacterControl wake respects `MIN_URGENT_SERVER_GAP`
    /// and never fires while an async physics batch is still running.
    #[test]
    fn urgent_auto_step_schedule_respects_min_gap_and_physics_guard() {
        let t0 = rustudio_core::time::Instant::now();
        let next = t0 + SERVER_STEP_INTERVAL;

        // Non-urgent: waits until full 16.67 ms boundary.
        let (due, early, wait) = eval_auto_step_schedule(false, t0 + std::time::Duration::from_millis(8), t0, next, false);
        assert!(!due && !early);
        assert!(wait > std::time::Duration::from_millis(8));

        // Urgent before MIN_URGENT_SERVER_GAP (2 ms < 6 ms): sleeps only the remaining 4 ms.
        let (due, early, wait) = eval_auto_step_schedule(true, t0 + std::time::Duration::from_millis(2), t0, next, false);
        assert!(!due && !early);
        assert_eq!(wait, std::time::Duration::from_millis(4));

        // Urgent at/after MIN_URGENT_SERVER_GAP (7 ms >= 6 ms) with physics idle: steps early immediately.
        let (due, early, wait) = eval_auto_step_schedule(true, t0 + std::time::Duration::from_millis(7), t0, next, false);
        assert!(due && early);
        assert!(wait.is_zero());

        // Urgent while async physics is still pending: defers until physics finishes.
        let (due, early, _) = eval_auto_step_schedule(true, t0 + std::time::Duration::from_millis(7), t0, next, true);
        assert!(!due && !early);
    }

    /// P0: `play_worker_idle_for_peers` immediately finishes the proxy mirror and
    /// replicates moved poses once async physics completes so `publish_local_peers`
    /// delivers them without waiting for the next 60 Hz server tick.
    #[test]
    fn post_physics_idle_publishes_local_peers_without_waiting_for_next_tick() {
        use crate::play::network::{local_pair, publish_local_peers, receive_local_peers, Guest, Peer};
        use rbx_dom_weak::{types::Variant, InstanceBuilder};
        use rustudio_core::time::{Duration, Instant};

        let mut host = Game::new(None);
        host.default_player_scripts = false;
        host.doc.ensure_services();
        let ws = host.doc.workspace().unwrap();
        host.doc.dom.insert(
            ws,
            InstanceBuilder::new("Part")
                .with_name("Floor")
                .with_property("Anchored", Variant::Bool(true))
                .with_property("Size", Variant::Vector3(rbx_dom_weak::types::Vector3::new(128.0, 2.0, 128.0)))
                .with_property(
                    "CFrame",
                    Variant::CFrame(rbx_dom_weak::types::CFrame::new(
                        rbx_dom_weak::types::Vector3::new(0.0, -1.0, 0.0),
                        rbx_dom_weak::types::Matrix3::identity(),
                    )),
                ),
        );
        let (peer_link, guest_link) = local_pair();
        host.start_play_solo_hosted(RunMode::Play, &mut (), false, None);
        let slot = host.add_play_slot(&mut (), true).expect("add proxy slot");
        let id = host.play.as_ref().unwrap().client_ids[slot];
        let mut peers = vec![Peer::new_local(id, peer_link)];
        let mut guest_game = Game::new(None);
        guest_game.default_player_scripts = false;
        let mut guest = Guest::new_local(guest_link, "Client".into(), None);
        let kb = PlayKeyboard::focused();

        // Advance until character spawns, lands on the floor, and guest joins.
        let mut joined = false;
        let mut settled = 0u32;
        let guest_has_char = |gg: &Game| {
            gg.play.as_ref().is_some_and(|s| {
                let Some(&lp) = s.map.s2c.get(&s.player) else { return false };
                let Some(Variant::Ref(m)) = gg.doc.prop(lp, "Character") else { return false };
                m.is_some() && gg.doc.find_named(m, "HumanoidRootPart").is_some()
            })
        };
        for _ in 0..120 {
            receive_local_peers(&mut host, &mut peers, &mut ());
            let mut published = false;
            host.step_play_with_pre_physics(1.0 / 60.0, &mut (), &kb, true, |g, h| {
                publish_local_peers(g, &mut peers, h);
                published = true;
            });
            if !published {
                publish_local_peers(&mut host, &mut peers, &mut ());
            }
            let deadline = Instant::now() + Duration::from_secs(2);
            while host.play_worker_idle_due() && Instant::now() < deadline {
                if host.play_worker_idle_for_peers(&mut ()) {
                    publish_local_peers(&mut host, &mut peers, &mut ());
                    break;
                }
                std::thread::sleep(Duration::from_micros(250));
            }
            if guest.tick_with_keyboard(&mut guest_game, &mut (), &kb, 1.0 / 60.0, true).unwrap() {
                joined = true;
                if host.play_has_character() && guest_has_char(&guest_game) {
                    settled += 1;
                    if settled >= 20 {
                        break;
                    }
                }
            }
        }
        assert!(joined && guest_has_char(&guest_game), "guest must join with character");

        // Trigger a Space jump on the guest, deliver it to the host, launch ONE
        // realtime server tick with async physics, and verify `play_worker_idle_for_peers`
        // + `publish_local_peers` immediately emits the post-physics jump velocity
        // BEFORE any second server tick runs.
        guest_game.phys.ingest_events(&[egui::Event::Key {
            key: egui::Key::Space,
            physical_key: Some(egui::Key::Space),
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }]);
        let _ = guest.tick_with_keyboard(&mut guest_game, &mut (), &kb, 1.0 / 60.0, true);
        receive_local_peers(&mut host, &mut peers, &mut ());

        host.step_play_with_pre_physics(1.0 / 60.0, &mut (), &kb, true, |g, h| {
            publish_local_peers(g, &mut peers, h);
        });
        // Mirror the exact AutoStep post-physics publish contract: if physics
        // ran asynchronously, wait for `play_worker_idle_for_peers` and publish;
        // if physics ran synchronously, publish immediately without waiting for
        // a second server tick.
        if !host.play_worker_idle_due() {
            publish_local_peers(&mut host, &mut peers, &mut ());
        } else {
            // Drain any pre-physics packet first.
            let _ = guest.tick_with_keyboard(&mut guest_game, &mut (), &kb, 1.0 / 60.0, true);
            let deadline = Instant::now() + Duration::from_secs(2);
            let mut idle_published = false;
            while host.play_worker_idle_due() && Instant::now() < deadline {
                if host.play_worker_idle_for_peers(&mut ()) {
                    publish_local_peers(&mut host, &mut peers, &mut ());
                    idle_published = true;
                    break;
                }
                std::thread::sleep(Duration::from_micros(250));
            }
            assert!(idle_published, "play_worker_idle_for_peers must complete and publish after async physics");
        }
        // Guest receives the post-physics jump velocity BEFORE any second server tick runs!
        let _ = guest.tick_with_keyboard(&mut guest_game, &mut (), &kb, 1.0 / 60.0, true);
        let err = guest_game.run_luau(
            Side::Client,
            r#"
                local hrp = game.Players.LocalPlayer.Character.HumanoidRootPart
                assert(hrp.AssemblyLinearVelocity.Y > 5.0, "expected post-physics jump velocity immediately, got " .. tostring(hrp.AssemblyLinearVelocity.Y))
            "#,
        );
        assert_eq!(err, None, "guest did not receive immediate post-physics jump velocity: {err:?}");
    }

    /// A solo Play with `source` as its server script, its client shown.
    fn parallel_solo_play(source: &str) -> Game {
        parallel_solo_play_with(source, "", "")
    }

    /// `parallel_solo_play` with a LocalScript in ReplicatedFirst and a module
    /// "Shared" in ReplicatedStorage.
    fn parallel_solo_play_with(source: &str, client: &str, shared: &str) -> Game {
        let mut game = Game::new(None);
        game.default_player_scripts = false;
        game.keep_game_settings = false;
        let root = game.doc.dom.root_ref();
        let sss = game.doc.find_child(root, "ServerScriptService").unwrap();
        let script = |class: &str, source: &str| {
            rbx_dom_weak::InstanceBuilder::new(class).with_property("Source", source.to_string())
        };
        game.doc.dom.insert(sss, script("Script", source));
        for (service, class, source) in [("ReplicatedFirst", "LocalScript", client), ("ReplicatedStorage", "ModuleScript", shared)] {
            if !source.is_empty() {
                let parent = game.doc.find_child(root, service).unwrap();
                game.doc.dom.insert(parent, script(class, source).with_name("Shared"));
            }
        }
        game.start_play_threaded(RunMode::Play, &mut (), false, None);
        assert!(game.is_parallel_play());
        game.show_play_target(Side::Client, 0, &mut ());
        game
    }

    fn play_until(game: &mut Game, what: &str, done: impl Fn(&Game) -> bool) {
        let ctx = egui::Context::default();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !done(game) {
            assert!(std::time::Instant::now() < deadline, "{what}: {:?}", game.log.iter().map(|l| &l.text).collect::<Vec<_>>());
            game.frame_no += 1;
            game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
            game.drain_play_clients_for_render(None);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    #[test]
    fn switching_views_flushes_the_outgoing_edit_before_the_next_tick() {
        let mut game = Game::new(None);
        game.default_player_scripts = false;
        game.keep_game_settings = false;
        let players = game.doc.find_child(game.doc.dom.root_ref(), "Players").unwrap();
        game.doc.set_prop_live(players, "CharacterAutoLoads".into(), rbx_dom_weak::types::Variant::Bool(false));
        let ws = game.doc.workspace().unwrap();
        game.doc.insert(ws, rbx_dom_weak::InstanceBuilder::new("Part").with_name("Target").with_property("Anchored", true));
        game.start_play_threaded(RunMode::Play, &mut (), false, None);
        game.show_play_target(Side::Client, 0, &mut ());
        let target = |g: &Game| g.doc.workspace().and_then(|ws| g.doc.find_named(ws, "Target"));
        play_until(&mut game, "the client shows the part", |g| {
            g.parallel_client_joined() && g.play_thread.as_ref().is_some_and(|t| t.main_showing_local_client)
                && target(g).is_some()
        });
        assert_eq!(game.run_luau_client(0, "assert(workspace.Target.Transparency == 0)"), None);
        let edit = |g: &mut Game, value| {
            let part = target(g).unwrap();
            g.doc.set_prop_live(part, rbx_dom_weak::ustr("Transparency"), rbx_dom_weak::types::Variant::Float32(value));
        };
        edit(&mut game, 0.5);
        game.show_play_target(Side::Server, 0, &mut ());
        assert_eq!(game.run_luau_client(0, "assert(workspace.Target.Transparency == 0.5)"), None);
        assert_eq!(game.run_luau(Side::Server, "assert(workspace.Target.Transparency == 0)"), None);
        edit(&mut game, 0.25);
        game.show_play_target(Side::Client, 0, &mut ());
        assert_eq!(game.run_luau(Side::Server, "assert(workspace.Target.Transparency == 0.25)"), None);
        game.stop_play(&mut ());
    }

    /// Leave closes the server as Stop does: a BindToClose callback that waits
    /// finishes before the session ends, and the player leaves once.
    #[test]
    fn leave_waits_for_bind_to_close() {
        let mut game = parallel_solo_play(
            "game:BindToClose(function() task.wait(0.2) print('server saved') end)
            game.Players.PlayerAdded:Connect(function(p)
                p.CharacterRemoving:Connect(function() print('character leaves') end)
            end)
            game.Players.PlayerRemoving:Connect(function() print('player leaves') end)",
        );
        play_until(&mut game, "the character spawns", |g| g.log.iter().any(|l| l.text.starts_with("Character body")));
        game.play.as_mut().unwrap().game.leave_request = true;
        play_until(&mut game, "Leave ends Play", |g| !g.is_playing());
        let count = |text: &str| game.log.iter().filter(|l| l.text.contains(text)).count();
        assert_eq!(["character leaves", "player leaves", "server saved"].map(count), [1, 1, 1]);
    }

    /// The editor's live edits while a stopping server runs its BindToClose
    /// callback: the server's still arrive, one on the client that has left
    /// goes nowhere, and neither keeps the session from ending.
    #[test]
    fn edits_while_the_server_stops() {
        for (side, closed) in [(Side::Client, "closed <0>"), (Side::Server, "closed <0.5>")] {
            let mut game = parallel_solo_play(
                "local part = Instance.new('Part') part.Name = 'Target' part.Anchored = true part.Parent = workspace
                game:BindToClose(function() task.wait(0.5) print(`closed <{part.Transparency}>`) end)",
            );
            game.show_play_target(side, 0, &mut ());
            let target = |g: &Game| g.doc.workspace().and_then(|ws| g.doc.find_named(ws, "Target"));
            play_until(&mut game, "the view shows the part", |g| target(g).is_some());
            game.request_stop(&mut ());
            assert!(game.is_closing() && !game.close_finished());
            let part = target(&game).unwrap();
            let half = rbx_dom_weak::types::Variant::Float32(0.5);
            game.doc.set_prop_live(part, rbx_dom_weak::ustr("Transparency"), half);
            game.doc.selection = vec![part];
            play_until(&mut game, "the server closes", |g| g.close_finished());
            game.stop_play(&mut ());
            assert!(!game.is_playing() && !game.has_play_worker());
            let log: Vec<_> = game.log.iter().map(|l| &l.text).collect();
            assert!(log.iter().any(|l| l.contains(closed)), "{side:?}: {log:?}");
        }
    }

    /// The client's thread and the server's stand still for a while, so what
    /// was sent meanwhile comes at once; Play goes on as before. (The server
    /// tells of something every 0.1 s: longer than the client's clock may lag.)
    #[test]
    fn a_client_carries_on_after_updates_stalled() {
        let mut game = parallel_solo_play(
            "local beat = Instance.new('IntValue') beat.Name = 'Beat' beat.Parent = workspace
            while task.wait(0.1) do beat.Value += 1 workspace:SetAttribute('Beat', beat.Value) end",
        );
        play_until(&mut game, "the character spawns", |g| g.log.iter().any(|l| l.text.starts_with("Character body")));
        let beat = |g: &Game| {
            let value = g.doc.find_named(g.doc.workspace()?, "Beat")?;
            match g.doc.prop(value, "Value") {
                Some(rbx_dom_weak::types::Variant::Int64(n)) => Some(n),
                _ => None,
            }
        };
        let identity = rustudio_engine::runtime::security::COMMAND;
        // (the view shows the server until the client's first frame is there)
        play_until(&mut game, "the client is shown", |g| {
            g.play_thread.as_ref().is_some_and(|t| t.main_showing_local_client) && beat(g).is_some_and(|b| b > 15)
        });
        assert_eq!(game.threaded_luau_client(0, "assert(workspace:GetAttribute('Beat') > 15)", identity), None);
        for stall in [0.2, 2.0] {
            let wait = format!("local t = os.clock() while os.clock() - t < {stall} do end");
            for is_client in [true, false] {
                let before = beat(&game).unwrap();
                let err = if is_client {
                    game.threaded_luau_client(0, &wait, identity)
                } else {
                    game.threaded_luau(Side::Server, &wait, identity)
                };
                assert_eq!(err, None);
                play_until(&mut game, "the client goes on", |g| beat(g).is_some_and(|b| b > before + 5));
            }
        }
        assert_eq!(game.play_failure, None);
        let move_it = "local c = game.Players.LocalPlayer.Character \
            _G.from = c.HumanoidRootPart.Position c.Humanoid:MoveTo(_G.from + Vector3.new(10, 0, 0))";
        assert_eq!(game.threaded_luau_client(0, move_it, identity), None);
        let moved = "assert((game.Players.LocalPlayer.Character.HumanoidRootPart.Position - _G.from).Magnitude > 4)";
        let ctx = egui::Context::default();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while game.threaded_luau_client(0, moved, identity).is_some() {
            assert!(std::time::Instant::now() < deadline, "the character moves");
            game.frame_no += 1;
            game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
            game.drain_play_clients_for_render(None);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        game.stop_play(&mut ());
    }

    /// One tick of a turning body, as a physics engine written in Luau makes
    /// it: its spin dies away and its CFrame turns by a quaternion.
    const TURNING_BODY: &str = "
        local Body = {}
        function Body.new() return { cframe = CFrame.new(0, 3, 0), spin = 0, time = 0 } end
        function Body.step(body, input)
            for _ = 1, 4 do
                body.spin += (input.turn * 6 - body.spin) * 0.42
                local turn = Vector3.new(0, body.spin / 240, 0)
                local at = body.cframe.Position + body.cframe.LookVector * input.walk / 240
                local half = turn.Magnitude * 0.5
                if half > 0 then
                    local sin = math.sin(half)
                    body.cframe = CFrame.new(at.X, at.Y, at.Z, sin * turn.X, sin * turn.Y, sin * turn.Z, 2 * math.cos(half) * half)
                        * body.cframe.Rotation
                else
                    body.cframe = CFrame.new(at) * body.cframe.Rotation
                end
            end
            body.time += 1 / 60
        end
        return Body";

    /// A client that predicts its body in the render step and a server that
    /// steps it in Heartbeat with the same input for the same tick agree on
    /// every tick: from the join on, while the input changes, after either
    /// side stood still for 0.2 s and 2 s, and after a respawn.
    #[test]
    fn a_client_that_predicts_in_its_render_step_agrees_with_the_server() {
        let mut game = parallel_solo_play_with(
            "local Body = require(game.ReplicatedStorage.Shared)
            local commands = Instance.new('RemoteEvent') commands.Name = 'Commands' commands.Parent = game.ReplicatedStorage
            local queue, body = {}, Body.new()
            commands.OnServerEvent:Connect(function(_, command) table.insert(queue, command) end)
            game:GetService('RunService').Heartbeat:Connect(function()
                for _, command in queue do
                    if command.respawn then
                        body = Body.new()
                        task.spawn(function() game.Players:GetPlayers()[1]:LoadCharacter() end)
                    end
                    Body.step(body, command)
                    workspace:SetAttribute('Time', body.time)
                    commands:FireAllClients(command.tick, body.time, { body.cframe:GetComponents() })
                end
                table.clear(queue)
            end)",
            "local Run = game:GetService('RunService')
            local Body = require(game:GetService('ReplicatedStorage'):WaitForChild('Shared'))
            local commands = game.ReplicatedStorage:WaitForChild('Commands')
            local body, tick, start, predicted = Body.new(), 0, os.clock(), {}
            _G.confirmed, _G.corrected, _G.bad = 0, 0, 0
            Run:BindToRenderStep('Predict', Enum.RenderPriority.Camera.Value - 1, function()
                while tick < (os.clock() - start) * 60 do
                    tick += 1
                    local command = { tick = tick, turn = if tick % 90 < 20 then (tick // 90) % 3 - 1 else 0, walk = tick // 50 % 2 * 16 }
                    if _G.respawn then _G.respawn, command.respawn, body = nil, true, Body.new() end
                    Body.step(body, command)
                    if body.cframe ~= body.cframe then _G.bad += 1 end
                    predicted[tick] = { body.time, body.cframe }
                    commands:FireServer(command)
                end
            end)
            commands.OnClientEvent:Connect(function(at, time, parts)
                local mine = predicted[at]
                local is_same = mine[1] == time
                for i, value in { mine[2]:GetComponents() } do is_same = is_same and math.abs(value - parts[i]) < 1e-5 end
                if not is_same then
                    _G.corrected += 1
                    _G.last = `tick {at}: {time} {CFrame.new(table.unpack(parts))} ~= {mine[1]} {mine[2]}`
                end
                _G.confirmed, predicted[at] = at, nil
            end)",
            TURNING_BODY,
        );
        let identity = rustudio_engine::runtime::security::COMMAND;
        let until = |game: &mut Game, holds: &str| {
            let ctx = egui::Context::default();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
            while let Some(err) = game.threaded_luau_client(0, holds, identity) {
                assert!(std::time::Instant::now() < deadline, "{holds}: {err}");
                game.frame_no += 1;
                game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
                game.drain_play_clients_for_render(None);
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        };
        let agree = |game: &mut Game, ticks: u32| {
            let from = format!("_G.goal = _G.confirmed + {ticks}");
            assert_eq!(game.threaded_luau_client(0, &from, identity), None);
            until(game, "assert(_G.confirmed >= _G.goal)");
            let check = "assert(_G.corrected == 0 and _G.bad == 0, `{_G.corrected} corrected, {_G.bad} not a number, {_G.last}`)";
            assert_eq!(game.threaded_luau_client(0, check, identity), None);
        };
        play_until(&mut game, "the client joins", |g| g.parallel_client_joined());
        until(&mut game, "assert(_G.confirmed)");
        agree(&mut game, 200);
        for stall in [0.2, 2.0] {
            let wait = format!("local t = os.clock() while os.clock() - t < {stall} do end");
            assert_eq!(game.threaded_luau_client(0, &wait, identity), None);
            agree(&mut game, 120);
            assert_eq!(game.threaded_luau(Side::Server, &wait, identity), None);
            agree(&mut game, 120);
        }
        assert_eq!(game.threaded_luau_client(0, "_G.respawn = true", identity), None);
        agree(&mut game, 120);
        game.stop_play(&mut ());
    }

    /// ReplicatedFirst's scripts start before the place counts as loaded, the
    /// others after it, whether or not CoreScripts start first.
    #[test]
    fn a_solo_client_loads_after_replicated_first() {
        let mut game = parallel_solo_play_with(
            "",
            "local before = game:IsLoaded()
            game.Loaded:Wait()
            print(`loaded: {before} then {game:IsLoaded()}`)",
            "",
        );
        play_until(&mut game, "the script goes on", |g| g.log.iter().any(|l| l.text.contains("loaded: false then true")));
        game.stop_play(&mut ());
    }

    /// A chunk for the client (the command bar, MCP) runs in the client's own
    /// DataModel: what it makes is there and not on the server, and it prints
    /// as the client; one that yields is answered too.
    #[test]
    fn a_client_chunk_runs_on_the_clients_own_thread() {
        let mut game = parallel_solo_play("");
        play_until(&mut game, "the client joins", |g| g.parallel_client_joined());
        assert_eq!(
            game.run_luau_client(0, "game.Players.LocalPlayer:SetAttribute('Own', 'client')"),
            None
        );
        let run = |game: &mut Game, side: Side, id: u64, code: &str| {
            game.mcp_eval_start(side, code, id).unwrap();
            let ctx = egui::Context::default();
            for _ in 0..200 {
                if let Some(outcome) = game.mcp_eval_poll(side, id) {
                    return outcome;
                }
                game.frame_no += 1;
                game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            panic!("no outcome for {code}");
        };
        let made = run(
            &mut game,
            Side::Client,
            1,
            "Instance.new('Sound', workspace).Name = 'FromClient'
            task.wait()
            print('client chunk ran')
            return game.Players.LocalPlayer:GetAttribute('Own')",
        );
        assert_eq!(made["values"][0], "client", "{made}");
        let made = run(&mut game, Side::Server, 2, "Instance.new('Sound', workspace).Name = 'FromServer' print('server chunk ran')");
        assert_eq!(made["ok"], true, "{made}");
        assert_eq!(game.run_luau_client(0, "assert(workspace:FindFirstChild('FromClient'))"), None);
        assert_eq!(game.run_luau(Side::Server, "assert(not workspace:FindFirstChild('FromClient'))"), None);
        assert_eq!(game.run_luau(Side::Server, "assert(workspace:FindFirstChild('FromServer'))"), None);
        play_until(&mut game, "both print as their side", |g| {
            let printed = |text: &str| g.log.iter().any(|l| l.text.starts_with(text));
            printed("[Client] client chunk ran") && printed("[Server] server chunk ran")
        });
        game.stop_play(&mut ());
    }

    /// What the editor deletes stays usable for a script that holds it.
    #[test]
    fn a_script_keeps_what_the_editor_deletes() {
        let mut game = parallel_solo_play(
            "local part = Instance.new('Part') part.Name = 'Target' part.Anchored = true part.Parent = workspace
            part.AncestryChanged:Wait()
            print(`{part.Name} went to {part.Parent}`)",
        );
        game.show_play_target(Side::Server, 0, &mut ());
        let target = |g: &Game| g.doc.workspace().and_then(|ws| g.doc.find_named(ws, "Target"));
        play_until(&mut game, "the view shows the part", |g| target(g).is_some());
        let part = target(&game).unwrap();
        game.doc.mark_tree(part);
        game.doc.dom.destroy(part);
        play_until(&mut game, "the script goes on", |g| g.log.iter().any(|l| l.text.contains("Target went to nil")));
        assert!(target(&game).is_none());
        game.stop_play(&mut ());
    }

    /// A client that crashes: alone it ends Play, and the server's callbacks
    /// run; with others it only leaves. It is said either way.
    #[test]
    fn a_crashed_client_is_not_left_standing() {
        let crash = |game: &Game, idx: usize| {
            game.play_thread.as_ref().unwrap().local_clients[idx].send(local_clients::ClientCmd::Panic);
        };
        let mut game = parallel_solo_play("game:BindToClose(function() task.wait(0.2) print('server saved') end)");
        play_until(&mut game, "the client joins", |g| g.parallel_client_joined());
        crash(&game, 0);
        play_until(&mut game, "Play ends", |g| !g.is_playing());
        let what = game.play_failure.take().expect("told");
        assert!(what.contains("The client crashed (a test's panic") && what.ends_with("Play stopped"), "{what}");
        assert!(game.log.iter().any(|l| l.level == rustudio_core::log::Level::Error && l.text == what));
        assert!(game.log.iter().any(|l| l.text.contains("server saved")));

        let mut game = Game::new(None);
        game.default_player_scripts = false;
        game.keep_game_settings = false;
        game.start_play_multi_threaded(2, &mut (), false, None);
        play_until(&mut game, "a client joins", |g| g.parallel_client_joined());
        crash(&game, 1);
        play_until(&mut game, "it leaves", |g| g.play_failure.is_some());
        let what = game.play_failure.clone().unwrap();
        assert!(what.starts_with("Player2's client crashed") && what.ends_with("it left Play"), "{what}");
        assert!(game.is_playing());
        assert_eq!(game.play_thread.as_ref().unwrap().local_clients.len(), 1);
        game.stop_play(&mut ());
    }

    /// The server's thread is gone: Play stops and it is said.
    #[test]
    fn a_crashed_server_stops_play() {
        let mut game = parallel_solo_play("");
        play_until(&mut game, "the client joins", |g| g.parallel_client_joined());
        let _ = game.play_thread.as_ref().unwrap().worker.post(|_, _| panic!("a test's panic"));
        play_until(&mut game, "Play stops", |g| !g.is_playing());
        assert_eq!(game.play_failure.as_deref(), Some(SERVER_CRASHED));
    }

    /// A server script's Kick reaches the client on its own thread: its
    /// message shows, and Play goes on until the player leaves.
    #[test]
    fn a_server_kick_shows_on_the_client_until_it_leaves() {
        let mut game = parallel_solo_play(
            "game.Players.PlayerAdded:Connect(function(p) task.wait(0.2) p:Kick('Come back later') end)
            game:BindToClose(function() print('server saved') end)",
        );
        let message = |g: &Game| g.play.as_ref().and_then(|s| s.game.kicked.clone());
        play_until(&mut game, "the kick shows", |g| message(g).is_some());
        assert_eq!(message(&game).as_deref(), Some("Come back later"));
        let shown = game.frame_no;
        play_until(&mut game, "the message stays", |g| g.frame_no > shown + 30);
        assert!(message(&game).is_some());
        game.play.as_mut().unwrap().game.leave_request = true;
        play_until(&mut game, "Leave ends Play", |g| !g.is_playing());
        assert!(game.log.iter().any(|l| l.text.contains("server saved")));
    }

    #[test]
    fn parallel_play_leave_restores_saved_doc_and_stops_workers() {
        use glam::Vec3;
        use rbx_dom_weak::InstanceBuilder;
        use rustudio_core::doc::Document;

        let mut game = Game::new(None);
        game.default_player_scripts = false;
        game.play_shows_client = true;
        game.fixed_dt = None;
        game.doc = Document::new_place();
        let ws = game.doc.workspace().unwrap();
        let marker = game
            .doc
            .dom
            .insert(ws, InstanceBuilder::new("Part").with_name("SavedEditMarker"));
        let saved_cam_pos = Vec3::new(11.0, 22.0, 33.0);
        game.cam.pos = saved_cam_pos;

        game.start_play_threaded(RunMode::Play, &mut (), false, None);
        assert!(game.play.is_some());
        assert!(game.play_thread.as_ref().is_some_and(|t| t.parallel_clients));

        game.show_play_target(Side::Client, 0, &mut ());
        let ctx = egui::Context::default();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let mut saw_leave_before_stop = false;
        let mut stopped = false;
        let mut f = 0u64;
        while std::time::Instant::now() < deadline {
            f += 1;
            game.frame_no = f;
            if f == 2 {
                // Trigger Escape-menu Leave on the parallel local client.
                game.play.as_mut().unwrap().game.leave_request = true;
            }
            game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
            if !game.is_playing() {
                stopped = true;
                break;
            }
            game.drain_play_clients_for_render(Some(0));
            if game.play_thread.as_ref().is_some_and(|t| t.leave_requested) {
                saw_leave_before_stop = true;
                // `drain_play_clients_for_render` must keep `game.play` intact
                // so the upcoming `threaded_step` -> `stop_play` restores `saved_doc`.
                assert!(game.play.is_some(), "drain_local_clients must not drop PlaySession before stop_play");
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(stopped, "parallel Play must stop after client Leave");
        assert!(saw_leave_before_stop || game.play_thread.is_none());
        assert!(game.play.is_none(), "PlaySession must be cleared by stop_play");
        assert!(game.play_thread.is_none(), "PlayWorker and LocalClientWorker must be shut down");
        assert!(
            game.doc.exists(marker),
            "saved_doc must be restored when leaving parallel Play"
        );
        assert!(
            (game.cam.pos - saved_cam_pos).length() < 1e-3,
            "saved_cam must be restored when leaving parallel Play (got {:?})",
            game.cam.pos
        );
    }

    #[test]
    fn edit_right_before_play_is_seen_and_undone_on_stop() {
        let mut game = Game::new(None);
        game.default_player_scripts = false;
        game.keep_game_settings = false;
        let ws = game.doc.workspace().unwrap();
        let part = game.doc.dom.insert(ws, rbx_dom_weak::InstanceBuilder::new("Part").with_name("FreshBeforePlay"));
        let sss = game.doc.find_child(game.doc.dom.root_ref(), "ServerScriptService").unwrap();
        game.doc.dom.insert(
            sss,
            rbx_dom_weak::InstanceBuilder::new("Script").with_property(
                "Source",
                "assert(workspace:FindFirstChild('FreshBeforePlay') ~= nil, 'missing edit')\n\
                 workspace.FreshBeforePlay.Name = 'MutatedInPlay'\n\
                 print('SAW_FRESH_EDIT')",
            ),
        );
        game.start_play_threaded(RunMode::Play, &mut (), false, None);
        play_until(&mut game, "server saw edit", |g| g.log.iter().any(|l| l.text.contains("SAW_FRESH_EDIT")));
        game.stop_play(&mut ());
        assert_eq!(game.doc.dom.get_by_ref(part).map(|i| i.name.as_str()), Some("FreshBeforePlay"));

        // Immediate second Play sees a new edit made right after Stop.
        game.doc.dom.get_by_ref_mut(part).unwrap().name = "SecondEdit".to_string();
        game.doc.dom.insert(
            sss,
            rbx_dom_weak::InstanceBuilder::new("Script").with_property(
                "Source",
                "if workspace:FindFirstChild('SecondEdit') then print('SAW_SECOND_EDIT') end",
            ),
        );
        game.start_play_threaded(RunMode::Play, &mut (), false, None);
        play_until(&mut game, "server saw second edit", |g| {
            g.log.iter().any(|l| l.text.contains("SAW_SECOND_EDIT"))
        });
        game.stop_play(&mut ());
        assert_eq!(game.doc.dom.get_by_ref(part).map(|i| i.name.as_str()), Some("SecondEdit"));
    }

    #[test]
    fn broken_server_and_client_scripts_do_not_block_play_or_stop() {
        let mut game = Game::new(None);
        game.default_player_scripts = false;
        game.keep_game_settings = false;
        let root = game.doc.dom.root_ref();
        let sss = game.doc.find_child(root, "ServerScriptService").unwrap();
        game.doc.dom.insert(
            sss,
            rbx_dom_weak::InstanceBuilder::new("Script")
                .with_name("BrokenSyntax")
                .with_property("Source", "local = @@@"),
        );
        game.doc.dom.insert(
            sss,
            rbx_dom_weak::InstanceBuilder::new("Script")
                .with_name("BrokenRuntime")
                .with_property("Source", "error('boom server')"),
        );
        let rf = game.doc.find_child(root, "ReplicatedFirst").unwrap();
        game.doc.dom.insert(
            rf,
            rbx_dom_weak::InstanceBuilder::new("LocalScript")
                .with_name("BrokenClient")
                .with_property("Source", "error('boom client')"),
        );
        game.doc.dom.insert(
            rf,
            rbx_dom_weak::InstanceBuilder::new("LocalScript")
                .with_name("HealthyClient")
                .with_property("Source", "print('HEALTHY_CLIENT_RAN')"),
        );
        game.start_play_threaded(RunMode::Play, &mut (), false, None);
        play_until(&mut game, "healthy client script ran", |g| {
            g.parallel_client_joined() && g.log.iter().any(|l| l.text.contains("HEALTHY_CLIENT_RAN"))
        });
        game.stop_play(&mut ());
        assert!(!game.is_playing());
    }
}
