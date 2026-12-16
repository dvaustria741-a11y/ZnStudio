//! Native networked Play. A host slot keeps the filtered replica and runs
//! character physics. The peer runs the actual client VM and viewport.
//! The transport is opt-in. Local Play never creates a socket or codec.
use super::*;
use crate::play_link::{Link, Listener};
use rustudio_engine::anim_replicate::{collect_client_tracks, ClientTrackSnap, SLOTS};
use rustudio_engine::runtime::RemoteMsg;
use std::net::SocketAddr;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
#[path = "play_network_bodies.rs"]
mod bodies;
#[path = "play_network_input.rs"]
pub(super) mod input;
#[path = "play_network_prediction.rs"]
mod sync;
#[path = "play_network_streams.rs"]
mod streams;
#[path = "play_network_simulation.rs"]
mod simulation;
#[path = "play_wire.rs"]
mod wire;
use wire::{decode, encode, Call, CallKind, Motion, ToHost, Update};

pub(crate) enum Network {
    Host(Listener, Vec<Peer>),
    Guest(Guest),
}

pub(crate) struct Peer {
    simulation: simulation::Host,
    next_ping: f64,
    id: u64,
    bodies: bodies::Host,
    link: Link,
    publisher: wire::Publisher,
    targets: sync::Targets,
    sent_fields: HashMap<Ref, usize>,
    joined: bool,
    invokes: HashSet<u64>,
    streams: Vec<(u64, Arc<AtomicBool>)>,
}

pub(crate) struct Guest {
    simulation: simulation::Guest,
    link: Link,
    bodies: bodies::Guest,
    terrain: wire::TerrainMirror,
    movement: Option<[f32; 3]>,
    tracks: Option<(Ref, Vec<ClientTrackSnap>)>,
    camera_subject: Option<Ref>,
    targets: sync::Targets,
    streams: streams::Requests,
    memory_check_at: f64,
    low_memory: bool,
}

impl Network {
    pub fn host(addr: SocketAddr, invite_file: &std::path::Path) -> Result<Self, String> {
        use std::io::Write;
        let listener = Listener::bind(addr)?;
        let mut options = std::fs::OpenOptions::new();
        options.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options
            .open(invite_file)
            .map_err(|e| format!("Create a new Play invite file: {e}"))?;
        writeln!(file, "{}", listener.invite()).map_err(|e| e.to_string())?;
        eprintln!("Play server listening on {}", listener.addr());
        Ok(Self::Host(listener, Vec::new()))
    }

    pub fn connect(addr: SocketAddr, invite: &str) -> Result<Self, String> {
        let link = Link::connect(addr, invite.trim())?;
        Ok(Self::Guest(Guest {
            simulation: Default::default(),
            link,
            bodies: Default::default(),
            movement: None,
            terrain: Default::default(),
            tracks: None,
            targets: Default::default(),
            camera_subject: None,
            memory_check_at: 0.0,
            low_memory: false,
            streams: streams::Requests::default(),
        }))
    }

    pub fn tick(
        &mut self,
        game: &mut Game,
        host: &mut dyn GameHost,
        ctx: &egui::Context,
        dt: f32,
        shift: bool,
    ) -> Result<(), String> {
        match self {
            Network::Host(listener, peers) => {
                if game.play.is_none() {
                    game.start_play_multi(0, host, false, None);
                    if game.play.is_none() {
                        return Err("Unable to start Play server".into());
                    }
                }
                // Slot numbers shift on disconnect. Resolve by session ID,
                // never by a user ID or player supplied by a client.
                if let Some(link) = listener.accept() {
                    if let Some(slot) = game.add_play_slot(host, true) {
                        let id = game.play.as_ref().unwrap().client_ids[slot];
                        peers.push(Peer {
                            next_ping: 0.0,
                            simulation: Default::default(),
                            id,
                            link,
                            bodies: Default::default(),
                            publisher: Default::default(),
                            targets: Default::default(),
                            sent_fields: HashMap::new(),
                            joined: false,
                            invokes: HashSet::new(),
                            streams: Vec::new(),
                        });
                    }
                }
                for publish in [false, true] {
                    if publish {
                        game.play_tick(ctx, dt, host, true, shift);
                    }
                    if !peers.is_empty() {
                        game.wait_for_play_physics();
                    }
                    peers.retain_mut(|peer| {
                        let Some(slot) = game
                            .play
                            .as_ref()
                            .and_then(|p| p.client_ids.iter().position(|&id| id == peer.id))
                        else {
                            if let Some(s) = game.play.as_mut() {
                                peer.bodies.release(s);
                            }
                            return false;
                        };
                        game.server_front();
                        game.swap_client(slot);
                        let result = if publish {
                            let schemas = input::schemas(game, &mut peer.sent_fields);
                            let ack = peer.targets.capture(game);
                            peer.publish(game.play.as_mut().unwrap(), schemas, ack)
                        } else {
                            peer.receive(game.play.as_mut().unwrap())
                        };
                        game.shown_front();
                        if let Err(e) = result {
                            game.info(format!("Play peer {} left ({e})", peer.id));
                            if let Some(s) = game.play.as_mut() {
                                peer.bodies.release(s);
                            }
                            game.remove_play_client(slot, host);
                            return false;
                        }
                        true
                    });
                }
                Ok(())
            }
            Network::Guest(guest) => guest.tick(game, host, ctx, dt, shift),
        }
    }
}

fn send_update(link: &Link, mut update: Update) -> Result<(), String> {
    // Unreliable signals bypass the ordered stream. The initial snapshot
    // always travels reliably, before peers can address its instances.
    if update.welcome.is_none() {
        for call in update.calls.extract_if(.., |c| matches!(c.kind, CallKind::Unreliable)) {
            let frame = Update {
                simulation: None,
                lifecycle: vec![],
                bodies: vec![],
                ack: None,
                welcome: None,
                rtt: None,
                persistent_loaded: false,
                changes: vec![],
                calls: vec![call],
                scripts: vec![],
                streamed: vec![],
                schemas: vec![],
            };
            link.send(encode(&frame)?, true)?;
        }
        if !update.persistent_loaded
            && update.rtt.is_none()
            && update.simulation.is_none()
            && update.lifecycle.is_empty()
            && update.bodies.is_empty()
            && update.ack.is_none()
            && update.changes.is_empty()
            && update.calls.is_empty()
            && update.scripts.is_empty()
            && update.streamed.is_empty()
            && update.schemas.is_empty()
        {
            return Ok(());
        }
    }
    link.send(encode(&update)?, false)
}

/// These engine requests use the event queue but have no RemoteEvent
/// instance. The host identifies the player from its authenticated slot.
fn gui_request(class: &str, args: &[rustudio_engine::runtime::Xfer]) -> bool {
    use rustudio_engine::runtime::{domains::gui_input, Xfer};
    if !gui_input::is_engine_msg(args) {
        return false;
    }
    match (class, args) {
        ("ProximityPrompt", [_, Xfer::Str(event)]) => matches!(
            event.as_ref(),
            b"Triggered" | b"TriggerEnded" | b"PromptButtonHoldBegan" | b"PromptButtonHoldEnded"
        ),
        ("Dialog", [_, Xfer::Str(event), Xfer::Bool(_)]) => event.as_ref() == b"SetDialogInUse",
        _ => false,
    }
}

impl Peer {
    fn publish(
        &mut self,
        s: &mut PlaySession,
        schemas: input::Schemas,
        ack: Option<sync::Ack>,
    ) -> Result<(), String> {
        let Some(&player) = s.map.s2c.get(&s.player) else {
            return Ok(());
        };
        if s.join_pending.is_some() {
            return Ok(());
        }
        // Only the host samples the connection. Both VMs read the same
        // RTT, including any configured asymmetric test delay exactly once.
        let rtt = if s.time >= self.next_ping {
            self.next_ping = s.time + mech::PLAYER_PING_INTERVAL_S;
            let server = s.server.as_mut().and_then(|side| side.world.as_mut())
                .ok_or("missing server")?;
            let seconds = (server.network_ping + self.link.rtt().as_secs_f64()) as f32;
            (server.player_pings.insert(s.player, seconds) != Some(seconds)).then_some(seconds)
        } else {
            None
        };
        let simulation = self.simulation.capture(s);
        let doc = s.other_doc.as_mut().ok_or("missing player replica")?;
        let w = s
            .client
            .as_mut()
            .and_then(|c| c.world.as_mut())
            .ok_or("missing player world")?;
        let proxy = w.play_peer.as_mut().ok_or("missing player link")?;
        s.map.retain_published(|id| self.publisher.published(id));
        let mut changes = self.publisher.collect(
            doc,
            std::mem::take(&mut proxy.attributes),
            &proxy.authored_poses,
            |id| s.map.parked_generation(id),
        );
        proxy.authored_poses.clear();
        let departures = s.map.take_departures();
        if self.joined {
            changes.extend(departures.into_iter().map(wire::Change::Departure));
        }
        let welcome = (!self.joined).then(|| (doc.title.clone(), player));
        self.joined = true;
        let calls = proxy
            .calls
            .drain(..)
            .filter_map(|m| Call::from_vm(m, &s.map.s2c))
            .collect::<Vec<_>>();
        for c in &calls {
            if let CallKind::Invoke(id) = c.kind {
                self.invokes.insert(id);
            }
        }
        let streamed = self
            .streams
            .extract_if(.., |(_, done)| done.load(Ordering::Acquire))
            .map(|(id, _)| id)
            .collect();
        let scripts = std::mem::take(&mut proxy.scripts);
        let lifecycle = std::mem::take(&mut proxy.lifecycle);
        let persistent_loaded = std::mem::take(&mut proxy.persistent_loaded);
        let bodies = self.bodies.publish(s, &mut changes);
        send_update(
            &self.link,
            Update {
                simulation,
                lifecycle,
                bodies,
                ack,
                welcome,
                rtt,
                persistent_loaded,
                changes,
                scripts,
                calls,
                streamed,
                schemas,
            },
        )
    }

    fn receive(&mut self, s: &mut PlaySession) -> Result<(), String> {
        let mut bytes = 0;
        for _ in 0..32 {
            let Some(data) = self.link.recv()? else { break };
            if !self.joined || data.len() > 1024 * 1024 {
                return Err("invalid client packet".into());
            }
            bytes += data.len();
            let w = s
                .client
                .as_mut()
                .and_then(|c| c.world.as_mut())
                .ok_or("missing player world")?;
            let doc = s.other_doc.as_ref().ok_or("missing client replica")?;
            match decode::<ToHost>(&data)? {
                ToHost::Collected(ids) => s.map.release_parked(&ids),
                ToHost::TouchInterest(ids) => {
                    // A guest can request overlap tests for visible objects.
                    // Contact pairs and begin/end decisions only come from the solver.
                    for id in ids {
                        if s.map.c2s.contains_key(&id) && doc.dom.get_by_ref(id).is_some_and(|i| {
                            i.class == "Humanoid" || doc::is_a(&i.class, "BasePart")
                        }) {
                            w.note_touch_interest(id, "Touched");
                        }
                    }
                }
                ToHost::MemoryPressure(low) => s.map.set_guest_pressure(low),
                ToHost::Tracks(animator, tracks) => {
                    if s.authority.server {
                        continue;
                    }
                    if !valid_tracks(&tracks) {
                        return Err("invalid animation slot update".into());
                    }
                    w.play_peer.as_mut().ok_or("missing peer")?.tracks = Some((animator, tracks));
                }
                ToHost::Simulated(states) => self.bodies.receive(s, states)?,
                ToHost::Predict(ids) => self.targets.subscribe(ids, s)?,
                ToHost::Input(frame) => {
                    if s.authority.server {
                        input::queue(w.play_peer.as_mut().ok_or("missing peer")?, frame);
                    }
                }
                ToHost::Bodies(commands) => {
                    if s.authority.server {
                        continue;
                    }
                    let server = s
                        .server
                        .as_ref()
                        .and_then(|c| c.world.as_ref())
                        .ok_or("missing server")?;
                    for (id, motion) in commands {
                        let Some(&part) = s.map.c2s.get(&id) else { continue };
                        if self.bodies.holds(part)
                            || s.player.is_none()
                            || !s.physics.loose_members(part).is_some_and(|parts| {
                                parts.iter().any(|r| server.network_owners.owner(*r) == s.player)
                            })
                        {
                            continue;
                        }
                        match motion {
                            Motion::Pose(x)
                                if x.pos.is_finite()
                                    && x.rot.is_finite()
                                    && (x.rot.determinant() - 1.).abs() < 0.01
                                    && (x.rot.transpose() * x.rot).abs_diff_eq(glam::Mat3::IDENTITY, 0.01) =>
                            {
                                s.physics.set_loose_root_pose(part, &x.orthonormalized());
                            }
                            Motion::Linear(v) if v.is_finite() => s.physics.set_velocity(part, v),
                            Motion::Angular(v, add) if v.is_finite() => s.physics.set_spin(part, v, add),
                            _ => return Err("invalid body motion".into()),
                        }
                    }
                }
                ToHost::Movement(dir, jump) => {
                    if s.authority.server {
                        continue;
                    }
                    let dir = Vec3::from_array(dir);
                    if !dir.is_finite() {
                        return Err("invalid movement".into());
                    }
                    w.play_peer.as_mut().ok_or("missing peer")?.direction = dir.clamp_length_max(1.0);
                    s.game.jump |= jump;
                }
                ToHost::CancelStream(id) => {
                    // IDs are scoped to this peer. A late cancellation can
                    // race a completion already travelling in the other direction.
                    if let Some((_, done)) = self.streams.iter().find(|(pending, _)| *pending == id) {
                        done.store(true, Ordering::Release);
                    }
                }
                ToHost::Stream(id, pos) => {
                    let position = Vec3::from_array(pos);
                    if !position.is_finite() || self.streams.len() >= streams::WINDOW {
                        return Err("invalid stream request".into());
                    }
                    let complete = Arc::new(AtomicBool::new(false));
                    self.streams.push((id, complete.clone()));
                    let server = s
                        .server
                        .as_mut()
                        .and_then(|c| c.world.as_mut())
                        .ok_or("missing server")?;
                    server.stream_requests.push(replicate::StreamRequest {
                        player: s.player,
                        position,
                        complete,
                    });
                }
                ToHost::Calls(calls) => {
                    for call in calls {
                        let class = doc.dom.get_by_ref(call.inst).map(|i| i.class.as_str()).unwrap_or("");
                        let kind = match call.kind {
                            CallKind::Event if class == "RemoteEvent" || gui_request(class, &call.args) => {
                                RemoteKind::Event
                            }
                            CallKind::Unreliable if class == "UnreliableRemoteEvent" => {
                                if !rustudio_engine::runtime::remote_xfer::check_unreliable_send(
                                    w, None, &call.args,
                                ) {
                                    continue;
                                }
                                RemoteKind::UnreliableEvent
                            }
                            CallKind::Invoke(id) if class == "RemoteFunction" => RemoteKind::Invoke(id),
                            CallKind::Reply(id, ok) if self.invokes.remove(&id) => RemoteKind::Reply(id, ok),
                            CallKind::Tool(on) if class == "Tool" => {
                                RemoteKind::ToolEvent(if on { "Activated" } else { "Deactivated" })
                            }
                            // An instance may have left the interest set in flight.
                            _ => continue,
                        };
                        w.outbox.push(RemoteMsg {
                            inst: call.inst,
                            target: None,
                            kind,
                            args: call.args,
                        });
                    }
                }
            }
            if bytes >= 1024 * 1024 {
                break;
            }
        }
        Ok(())
    }
}

fn valid_tracks(tracks: &[ClientTrackSnap]) -> bool {
    tracks.len() <= SLOTS && tracks.iter().enumerate().all(|(i, t)| {
        t.track.is_some() && !tracks[..i].iter().any(|prior| prior.track == t.track)
            && !t.id.is_empty() && t.id.len() <= 4096
            && t.time.is_finite() && t.speed.is_finite()
            && t.fade.is_finite() && t.target.is_finite()
            && matches!(t.priority, 0..=6 | 1000)
            && t.play_gen <= 0x00ff_ffff
    })
}

impl Guest {
    fn send_tracks(&mut self, game: &mut Game) -> Result<(), String> {
        let pair = game.play.as_ref().and_then(|s| {
            let doc = s.other_doc.as_ref()?;
            let local = *s.map.s2c.get(&s.player)?;
            let Variant::Ref(model) = doc.prop(local, "Character")? else { return None };
            let hum = doc.find_child(model, "Humanoid")?;
            let animator = doc.find_child(hum, "Animator")?;
            Some((animator, *s.map.c2s.get(&animator)?))
        });
        let Some((animator, wire)) = pair else {
            self.tracks = None;
            return Ok(());
        };
        let Some(tracks) = game.with_side(Side::Client, |rt, _, _| collect_client_tracks(&rt.lua, animator)) else {
            return Ok(());
        };
        // As in the in-process slot protocol, use the clock only on play
        // and restart. Each observer advances its own Animator in between.
        let same = self.tracks.as_ref().is_some_and(|(prev, old)| {
            *prev == wire && old.len() == tracks.len() && old.iter().zip(&tracks).all(|(a, b)| {
                a.track == b.track && a.id == b.id && a.play_gen == b.play_gen
                    && a.graph == b.graph
                    && a.speed == b.speed && a.target == b.target && a.fade == b.fade
                    && a.playing == b.playing && a.looped == b.looped && a.priority == b.priority
            })
        });
        if !same && valid_tracks(&tracks) {
            if !tracks.is_empty() || self.tracks.as_ref().is_some_and(|(r, t)| *r == wire && !t.is_empty()) {
                self.link.send(encode(&ToHost::Tracks(wire, tracks.clone()))?, false)?;
            }
            self.tracks = Some((wire, tracks));
        }
        Ok(())
    }

    fn join(game: &mut Game, mut mirror: Document, player: Ref) -> Result<(), String> {
        if !mirror.class_of(player).is_some_and(|c| c == "Player") {
            return Err("Missing joining player".into());
        }
        let scripts_running = rustudio_core::assets::ScriptsRunning::new();
        let (mut client, mut map) = replicate::initial_streamed_client(&mirror, player);
        let local = *map.s2c.get(&player).ok_or("Missing local player")?;
        let players = client
            .find_child(client.dom.root_ref(), "Players")
            .ok_or("Missing Players")?;
        client.set_prop_live(players, ustr("LocalPlayer"), Variant::Ref(local));
        map.joined = true;
        rustudio_engine::runtime::domains::services::populate_starting_tree(&mut client, Side::Client);
        let core = init_client_core_scripts(&mut client);
        if let Some(cam) = Game::doc_camera(&client) {
            client.set_prop_live(
                cam,
                ustr("CameraType"),
                Variant::Enum(rbx_dom_weak::types::Enum::from_u32(mech::CAMERA_TYPE_CUSTOM)),
            );
        }
        let mut side = new_side(RunMode::Play, Side::Client, true, SignalMode::of(&client))?;
        let authority = rustudio_core::authority::effective(&mirror);
        let w = side.world.as_mut().unwrap();
        w.realtime = game.fixed_dt.is_none();
        w.groups = rustudio_core::collision_groups::shared_from_place(&mirror);
        w.authority = authority;
        w.guest_touch_interest = Some(Vec::new());
        if !authority.server {
            w.guest_writes = Some(Default::default());
        }
        w.sim.fixed = authority.fixed_simulation;
        let physics = Physics::new(&mut mirror);
        let saved = std::mem::replace(&mut game.doc, mirror);
        let mut session = PlaySession::new(RunMode::Play, saved, game.cam.clone(), Vec::new());
        session._scripts_running = Some(scripts_running);
        session.client = Some(side);
        session.other_doc = Some(client);
        session.player = player;
        session.map = map;
        session.physics = PlayPhysics(Some(Box::new(physics)));
        session.authority = authority;
        session.showing = Side::Client;
        game.play = Some(session);
        game.with_side(Side::Client, |rt, _, map| {
            rt.bind_globals()
                .and_then(|_| rustudio_engine::runtime::domains::services::wrap_post_bind(&rt.lua))
                .map_err(|e| rustudio_engine::runtime::describe_error(&e))?;
            replicate::note_server_humanoids(rt, &map.c2s.keys().copied().collect::<Vec<_>>());
            Ok::<_, String>(())
        })
        .ok_or("missing Play client")??;
        game.sync_view_size();
        if let Some(core) = core {
            match core {
                Ok((installed, note)) => {
                    game.info(note);
                    match game.with_side(Side::Client, |rt, _, _| rt.start_core_scripts(installed)) {
                        Some(Ok(())) => game.play.as_mut().unwrap().game.core_scripts_active = true,
                        Some(Err(e)) => game.error(format!("CoreScripts: {e}")),
                        None => {}
                    }
                }
                Err(e) => game.error(e),
            }
        }
        Ok(())
    }

    fn deliver(&mut self, game: &mut Game, mut frame: Update) -> Result<(), String> {
        let joining = frame.welcome.is_some();
        let delta = if let Some((title, player)) = frame.welcome {
            if game.play.is_some() {
                return Err("Duplicate Play join".into());
            }
            let mirror = wire::bootstrap(title, frame.changes)?;
            Self::join(game, mirror, player)?;
            wire::Delta::default()
        } else {
            if game.play.is_none() {
                return Ok(());
            } // early unreliable datagram
            wire::apply(&mut game.doc, frame.changes, &mut self.terrain)?
        };
        self.bodies.deliver_with_mirror(game.play.as_mut().unwrap(), &game.doc, frame.bodies);
        let player = game.play.as_ref().unwrap().player;
        game.with_side(Side::Client, |rt, mirror, map| {
            if let Some(rtt) = frame.rtt.filter(|v| v.is_finite() && *v >= 0.0) {
                if let Some(mut w) = rt.world_mut() {
                    w.network_ping = f64::from(rtt);
                }
            }
            // Removing listeners must still be able to inspect the departing
            // instances. Added listeners need the new references and camera.
            let notify = |map: &RepMap, removing: bool| {
                for &(owner, signal, arg) in &frame.lifecycle {
                    if signal.removing() != removing {
                        continue;
                    }
                    if let (Some(&target), Some(&value)) = (map.s2c.get(&owner), map.s2c.get(&arg)) {
                        rt.fire(target, signal.name(), vec![rt.inst(value)]);
                        rt.dispatch();
                    }
                }
            };
            notify(map, true);
            // Unlink parked IDs before applying a deletion of their
            // previous parent in the same publication.
            if !delta.parked.is_empty() {
                map.guest_park(rt, &delta.park_roots, &delta.parked);
            }
            if !delta.ops.is_empty() {
                replicate::apply(mirror.unwrap(), rt, map, delta.ops);
            }
            for event in delta.departures {
                map.guest_departure(rt, mirror.unwrap(), event);
            }
            for (r, key) in delta.cleared {
                if let Some(&c) = map.s2c.get(&r) {
                    rt.clear_replicated_prop(c, &key);
                }
            }
            // Cameras are client-local. Match the normal first-spawn setup
            // and leave subsequent edits to CameraModule or the place.
            let subject = rt.world_mut().and_then(|w| {
                let doc = w.d();
                let cam = Game::doc_camera(doc)?;
                let local = *map.s2c.get(&player)?;
                let Variant::Ref(model) = doc.prop(local, "Character")? else {
                    return None;
                };
                Some((cam, doc.find_child(model, "Humanoid")?))
            });
            if let Some((cam, hum)) = subject {
                if self.camera_subject != Some(hum) {
                    if self.camera_subject.is_none() {
                        rt.apply_prop(
                            cam,
                            "CameraType",
                            Variant::Enum(rbx_dom_weak::types::Enum::from_u32(mech::CAMERA_TYPE_CUSTOM)),
                        );
                    }
                    rt.set(cam, "CameraSubject", rt.inst(hum));
                    self.camera_subject = Some(hum);
                }
            }
            input::import(rt, map, frame.schemas);
            notify(map, false);
            let remap = |r: Ref| map.s2c.get(&r).copied();
            for r in frame.scripts {
                if let Some(script) = remap(r) {
                    rt.start_collected(script);
                }
            }
            if joining {
                rt.finish_client_loading();
            }
            // ReplicatedFirst can connect in the same ordered update
            // that completes initial streaming. Its listener must see
            // the mapped persistent descendants, including on welcome.
            if frame.persistent_loaded {
                if let Some(ws) = rt.world_mut().and_then(|w| w.d().workspace()) {
                    rt.fire(ws, "PersistentLoaded", Vec::new());
                }
            }
            for call in &mut frame.calls {
                replicate::wire_xfer(&mut call.args);
                if let CallKind::Reply(id, ok) = call.kind {
                    rt.finish_invoke(id, ok, &call.args, &remap);
                    continue;
                }
                let Some(r) = remap(call.inst) else { continue };
                match call.kind {
                    CallKind::Event | CallKind::Unreliable => {
                        rt.deliver_event(r, "OnClientEvent", None, &call.args, &remap)
                    }
                    CallKind::Invoke(id) => rt.serve_client_invoke(r, id, &call.args, &remap),
                    _ => {}
                }
            }
            rt.dispatch();
        });
        if let Some(sim) = frame.simulation {
            let own = self.camera_subject.and_then(|h| game.play.as_ref()?.map.c2s.get(&h).copied());
            self.simulation.receive(*sim, own);
        }
        if let Some(ack) = frame.ack {
            ack.reconcile(game);
        }
        Ok(())
    }

    fn tick(
        &mut self,
        game: &mut Game,
        host: &mut dyn GameHost,
        ctx: &egui::Context,
        dt: f32,
        shift: bool,
    ) -> Result<(), String> {
        game.server_front();
        for _ in 0..32 {
            let Some(buf) = self.link.recv()? else { break };
            let frame: Update = decode(&buf)?;
            for id in &frame.streamed {
                self.streams.finish(*id);
            }
            self.deliver(game, frame)?;
        }
        let Some(s) = game.play.as_mut() else { return Ok(()) };
        self.simulation.publish_motion(game.doc.id);
        self.bodies.prepare(s, &mut game.doc);
        s.time += dt as f64;
        // The guest mirror is already filtered. Only the host owns an
        // interest map. Send transitions reliably, including recovery.
        if s.authority.streaming {
            if let Some(low) = replicate::sample_stream_pressure(s.time, &mut self.memory_check_at) {
                if low != self.low_memory {
                    self.link.send(encode(&ToHost::MemoryPressure(low))?, false)?;
                    self.low_memory = low;
                    if low {
                        self.streams.abandon();
                    }
                }
            }
        }
        let keyboard = PlayKeyboard::read(ctx, game.gui.focus.is_some(), true, shift);
        let mut keys = game.capture_play_keys(&keyboard);
        let held = |k: &str| i32::from(keys.keys.contains(k)) as f32;
        let forward = (game.cam.forward() * Vec3::new(1., 0., 1.)).normalize_or_zero();
        let mut direction = (forward * (held("W") - held("S")) + forward.cross(Vec3::Y) * (held("D") - held("A")))
            .clamp_length_max(1.);
        let jump = keys.began.iter().any(|(key, consumed)| key == "Space" && !consumed);
        let sim_frames = input::step(game, dt, |frame| self.link.send(encode(&ToHost::Input(frame))?, false))?;
        if sim_frames.is_none() {
            // Classic guests have no host simulation phase of their own.
            // Run the same PreAnimation, Animator and PreSimulation work as
            // the local client before Heartbeat and RenderStepped.
            game.lua_pre_physics(RunMode::Play, dt, 0);
            game.lua_pre_physics(RunMode::Play, dt, 1);
        }
        if sim_frames.is_some_and(|n| n > 0) {
            self.targets.update(game.play.as_ref().unwrap(), &self.link)?;
        }
        let mut phase = ServerPhase {
            mode: RunMode::Play,
            dt,
            realtime: game.fixed_dt.is_none(),
            part_touches: vec![],
            client_only: Default::default(),
            velocities: Default::default(),
            state_names: Default::default(),
            npc_events: vec![],
            hum_events: vec![],
            server_out: Default::default(),
            sim_frames,
        };
        self.simulation.prepare(&mut phase);
        game.finish_one_client(
            host,
            &phase,
            dt,
            0,
            true,
            &mut keys,
            &phase.velocities,
            &phase.state_names,
        );
        self.simulation.recycle(phase);
        if sim_frames.is_none() {
            self.send_tracks(game)?;
        }
        game.collect_garbage(dt, host);
        let s = game.play.as_mut().unwrap();
        self.bodies.send(s, &self.link)?;
        for batch in s.map.guest_collected().chunks(4096) {
            self.link.send(encode(&ToHost::Collected(batch.to_vec()))?, false)?;
        }
        let w = s
            .client
            .as_mut()
            .and_then(|c| c.world.as_mut())
            .ok_or("missing Play client")?;
        if let Some(pending) = &mut w.guest_touch_interest {
            if !pending.is_empty() {
                let mut ids = pending.drain(..).filter_map(|r| s.map.c2s.get(&r).copied());
                loop {
                    let batch: Vec<_> = ids.by_ref().take(4096).collect();
                    if batch.is_empty() { break; }
                    self.link.send(encode(&ToHost::TouchInterest(batch))?, false)?;
                }
            }
        }
        if let Some(writes) = &mut w.guest_writes {
            let motions = writes
                .poses
                .drain()
                .map(|(r, x)| (r, Motion::Pose(x)))
                .chain(writes.linear.drain(..).map(|(r, v)| (r, Motion::Linear(v))))
                .chain(writes.angular.drain(..).map(|(r, v, add)| (r, Motion::Angular(v, add))))
                .filter_map(|(r, v)| Some((*s.map.c2s.get(&r)?, v)))
                .collect::<Vec<_>>();
            if !motions.is_empty() {
                self.link.send(encode(&ToHost::Bodies(motions))?, false)?;
            }
        }
        let mut calls = w
            .outbox
            .drain(..)
            .filter_map(|m| Call::from_vm(m, &s.map.c2s))
            .collect::<Vec<_>>();
        for call in calls.extract_if(.., |c| matches!(c.kind, CallKind::Unreliable)) {
            self.link.send(encode(&ToHost::Calls(vec![call]))?, true)?;
        }
        if !calls.is_empty() {
            self.link.send(encode(&ToHost::Calls(calls))?, false)?;
        }
        if !w.stream_requests.is_empty() {
            let local = s.map.s2c.get(&s.player).copied().filter(|_| !self.low_memory);
            self.streams.queue(&mut w.stream_requests, local);
        }
        for id in self.streams.cancellations() {
            self.link.send(encode(&ToHost::CancelStream(id))?, false)?;
        }
        while let Some(message) = self.streams.take() {
            self.link.send(encode(&message)?, false)?;
        }
        let doc = s.other_doc.as_ref().unwrap();
        if let Some(&local) = s.map.s2c.get(&s.player) {
            if let Some(Variant::Ref(model)) = doc.prop(local, "Character") {
                if let Some(h) = doc.find_child(model, "Humanoid") {
                    if let Some(Variant::Vector3(v)) = doc.prop(h, "MoveDirection") {
                        if direction == Vec3::ZERO && v.x.is_finite() && v.z.is_finite() {
                            direction = Vec3::new(v.x, 0., v.z).clamp_length_max(1.);
                        }
                    }
                }
            }
        }
        if let Some(cam) = Game::camera_from_doc(doc) {
            game.cam = cam;
        }
        let movement = direction.to_array();
        if !s.authority.server && (self.movement != Some(movement) || jump) {
            self.link.send(encode(&ToHost::Movement(movement, jump))?, false)?;
            self.movement = Some(movement);
        }
        game.shown_front();
        Ok(())
    }
}

#[cfg(test)]
mod pressure_tests {
    use super::*;
    use rbx_dom_weak::types::{CFrame, Matrix3, Vector3};
    use std::time::{Duration, Instant};

    #[test]
    fn guest_pressure_accepts_only_a_boolean() {
        #[derive(serde::Serialize)]
        enum Packet<T> {
            MemoryPressure(T),
        }
        let valid = encode(&Packet::MemoryPressure(true)).unwrap();
        assert!(matches!(decode::<ToHost>(&valid), Ok(ToHost::MemoryPressure(true))));
        let number = encode(&Packet::MemoryPressure(1)).unwrap();
        let targeted = encode(&Packet::MemoryPressure((Ref::new(), true))).unwrap();
        assert!(decode::<ToHost>(&number).is_err());
        assert!(decode::<ToHost>(&targeted).is_err());
    }

    #[test]
    fn guest_pressure_restricts_only_its_own_view_until_recovery_or_disconnect() {
        let mut game = Game::new(None);
        game.fixed_dt = Some(1.0 / 60.0);
        let ws = game.doc.workspace().unwrap();
        let props = &mut game.doc.dom.get_by_ref_mut(ws).unwrap().properties;
        props.insert(ustr("StreamingEnabled"), Variant::Bool(true));
        props.insert(ustr("StreamingMinRadius"), Variant::Int32(64));
        props.insert(ustr("StreamingTargetRadius"), Variant::Int32(512));
        for (name, x) in [("Near", 0.0), ("Outer", 320.0)] {
            game.doc.dom.insert(
                ws,
                InstanceBuilder::new("Part")
                    .with_name(name)
                    .with_property("Anchored", true)
                    .with_property("Size", Vector3::new(32.0, 1.0, 32.0))
                    .with_property("CFrame", CFrame::new(Vector3::new(x, 0.0, 0.0), Matrix3::identity())),
            );
        }

        let listener = Listener::bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let (addr, invite) = (listener.addr(), listener.invite());
        let mut server = Network::Host(listener, Vec::new());
        let ctx = egui::Context::default();
        let mut wait_views = |outer: &[bool]| {
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                server.tick(&mut game, &mut (), &ctx, 1.0 / 60.0, false).unwrap();
                let s = game.play.as_ref().unwrap();
                let Network::Host(_, peers) = &server else { unreachable!() };
                if peers.len() == outer.len() && peers.iter().all(|p| p.joined)
                    && outer.iter().enumerate().all(|(idx, &expected)| {
                        let Some(doc) = s.client_doc(idx, &game.doc) else { return false };
                        let ws = doc.workspace().unwrap();
                        doc.find_named(ws, "Near").is_some() && doc.find_named(ws, "Outer").is_some() == expected
                    })
                {
                    return;
                }
                assert!(Instant::now() < deadline, "waiting for guest views {outer:?}");
                std::thread::yield_now();
            }
        };
        let first = Link::connect(addr, &invite).unwrap();
        wait_views(&[true]);
        let _second = Link::connect(addr, &invite).unwrap();
        wait_views(&[true, true]);
        let hint = |low| encode(&ToHost::MemoryPressure(low)).unwrap();
        first.send(hint(true), false).unwrap();
        wait_views(&[false, true]);
        first.send(hint(false), false).unwrap();
        wait_views(&[true, true]);
        first.send(hint(true), false).unwrap();
        wait_views(&[false, true]);
        drop(first);
        wait_views(&[true]);
        let _replacement = Link::connect(addr, &invite).unwrap();
        wait_views(&[true, true]);
    }
}

#[cfg(test)]
mod animation_tests {
    use super::*;

    #[test]
    fn track_packets_preserve_controls_and_reject_invalid_slots() {
        let animator = Ref::new();
        let track = ClientTrackSnap {
            graph: Default::default(),
            track: Ref::new(),
            id: "rbxassetid://1234".into(),
            playing: true,
            speed: -1.0,
            target: 0.5,
            fade: 0.2,
            time: 1.75,
            looped: true,
            priority: 1000,
            play_gen: 7,
        };
        let data = encode(&ToHost::Tracks(animator, vec![track.clone()])).unwrap();
        let ToHost::Tracks(target, tracks) = decode(&data).unwrap() else { panic!("wrong message") };
        assert_eq!(target, animator);
        assert_eq!(tracks, [track.clone()]);
        assert!(valid_tracks(&tracks));
        assert!(valid_tracks(&[]));
        assert!(!valid_tracks(&[track.clone(), track.clone()]));
        let mut slots = (0..SLOTS).map(|_| ClientTrackSnap {
            track: Ref::new(), ..track.clone()
        }).collect::<Vec<_>>();
        assert!(valid_tracks(&slots));
        slots.push(track.clone());
        assert!(!valid_tracks(&slots));
        assert!(!valid_tracks(&[ClientTrackSnap { speed: f32::NAN, ..track.clone() }]));
        assert!(!valid_tracks(&[ClientTrackSnap { time: f64::INFINITY, ..track }]));
    }
}
