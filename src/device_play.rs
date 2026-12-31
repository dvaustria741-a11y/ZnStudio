//! One opt-in editor and one device. A control connection survives Stop.
//! Each Play gets a fresh server and a fresh game admission key.
mod artwork;
mod discovery;
mod media;
mod ui;
pub(crate) use ui::DeviceCard;

use crate::app::Editor;
use discovery::{Computer, DeviceKind, Discovery};
use rustudio_player::{
    device_play::{is_clean_peer_close, Link, Listener, Session},
    game::{Game, GameHost},
};
use std::{
    collections::HashSet,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc, Arc,
    },
    time::{Duration, Instant},
};

const ARTWORK_FRAME_TAG: u8 = 0x01;
const ASSET_BATCH_FRAME_TAG: u8 = 0x02;
const ASSET_STREAM_FRAME_TAG: u8 = 0x03;
const GUEST_CONTROL_FRAME_LIMIT: usize = 6 * 1024 * 1024;
const HOST_CONTROL_FRAME_LIMIT: usize = 4096;
const ASSETS_CHUNK_EST_BYTES: usize = 1024 * 1024;

#[derive(serde::Serialize, serde::Deserialize)]
enum Msg {
    Hello { name: String, kind: DeviceKind },
    Approved(String),
    PlaceTitle(String),
    PlaceMeta { instances: usize, local_content: bool },
    Play,
    Launch,
    Preparing(usize),
    AssetsPart(Vec<media::Entry>),
    Assets(Vec<media::Entry>),
    Batch(Vec<String>),
    FetchAsset {
        seq: u64,
        id: String,
        #[serde(default)]
        known_hash: Option<String>,
        #[serde(default)]
        priority: u8,
    },
    AssetNotModified { seq: u64 },
    AssetMissing { seq: u64, reason: String },
    Ready,
    ReadyAt(u16, String),
    Started,
    Join(u16, String),
    Stop,
    Cancel,
    Retry(String),
}

type Job<T> = mpsc::Receiver<Result<T, String>>;
fn worker<T: Send + 'static>(f: impl FnOnce() -> Result<T, String> + Send + 'static) -> Job<T> {
    let (tx, rx) = mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let _ = tx.send(f());
    });
    rx
}
fn poll<T>(job: &Job<T>) -> Result<Option<T>, String> {
    match job.try_recv() {
        Ok(v) => v.map(Some),
        Err(mpsc::TryRecvError::Empty) => Ok(None),
        Err(_) => Err("Device Play worker stopped".into()),
    }
}

fn chunk_assets(entries: Vec<media::Entry>) -> Vec<Msg> {
    let mut frames = Vec::new();
    let mut chunk = Vec::new();
    let mut est = 0usize;
    for entry in entries {
        // Worst-case JSON escaping is 6x per byte plus fixed field overhead.
        let entry_est = entry.id.len().saturating_mul(6) + 128;
        if !chunk.is_empty() && est + entry_est > ASSETS_CHUNK_EST_BYTES {
            frames.push(Msg::AssetsPart(std::mem::take(&mut chunk)));
            est = 0;
        }
        est += entry_est;
        chunk.push(entry);
    }
    frames.push(Msg::Assets(chunk));
    frames
}

#[derive(Default)]
enum Phase {
    #[default]
    Idle,
    #[cfg_attr(any(target_os = "android", target_os = "ios"), allow(dead_code))]
    Advertising(Listener, Option<Job<Link>>),
    Browsing,
    #[cfg_attr(target_os = "ios", allow(dead_code))]
    Connecting(Job<Link>, Computer),
    AwaitEditor(Listener),
    AwaitGame(Listener),
    Verify(String),
    Paired,
    Requested,
    Preparing(Job<media::Pack>, u64),
    Sending(Arc<media::Pack>, u64),
    Encoding(Arc<media::Pack>, u64, u64, usize, Job<Vec<u8>>),
    Saving(Job<media::Downloads>, u64, u64, usize, usize),
    Waiting,
    Receiving,
    Joining(Job<Session>),
    Running,
}

#[derive(Default)]
pub(crate) struct DevicePlay {
    phase: Phase,
    discovery: Option<Discovery>,
    peer: Option<SocketAddr>, // Some on the guest
    peer_addrs: Vec<Ipv4Addr>,
    peer_name: String,
    peer_kind: DeviceKind,
    tried_joins: HashSet<String>,
    pending_assets: Vec<media::Entry>,
    cancel: Arc<AtomicBool>,
    preparing_counter: Arc<AtomicUsize>,
    preparing_scanned: usize,
    last_heartbeat: Option<Instant>,
    guest_content_active: bool,
    reverse: bool,
    ever_paired: bool,
    was_connected: bool,
    link: Option<Link>,
    doc: u64,
    place: String,
    #[cfg_attr(any(target_os = "android", target_os = "ios"), allow(dead_code))]
    last_doc_title: String,
    #[cfg_attr(any(target_os = "android", target_os = "ios"), allow(dead_code))]
    artwork_revision: u64,
    sync_total_bytes: u64,
    sync_sent_bytes: u64,
    sync_total_files: usize,
    sync_sent_files: usize,
    host_instances: usize,
    host_local_content: bool,
    local_stream: Option<media::LocalStreamCache>,
    local_server: Option<media::LocalAssetServer>,
    pending_stream_reply: Option<media::StreamReply>,
    connect_started_at: Option<Instant>,
    sync_started_at: Option<Instant>,
    join_started_at: Option<Instant>,
    downloads: media::Downloads,
    session: Option<Session>,
    started: bool,
    open: bool,
    toolbar_popover: bool,
    computer: String,
    note: String,
    since: Option<Instant>,
    from_start: bool,
    reveal_card: bool,
    cached_devices: Vec<Computer>,
    devices_refreshed_at: Option<Instant>,
    passive_browse: bool,
    user_stopped_search: bool,
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    artwork_job: Option<artwork::CaptureJob>,
    artwork: Option<egui::TextureHandle>,
}

impl Drop for DevicePlay {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        if let Some(stream) = &self.local_stream {
            stream.deactivate();
        }
        if self.guest_content_active {
            self.guest_content_active = false;
            rustudio_core::assets::set_device_content(None);
            rustudio_core::assets::set_device_local_fetch(None);
        }
    }
}

impl DevicePlay {
    pub fn stop(&mut self) -> bool {
        if !self.running() {
            return false;
        }
        self.end(true, false);
        self.from_start
    }
    #[cfg(test)]
    pub fn paired(&self) -> bool {
        matches!(self.phase, Phase::Paired)
    }
    pub fn running(&self) -> bool {
        self.session.is_some()
    }
    pub(crate) fn peer_display_name(&self) -> &str {
        if !self.peer_name.is_empty() {
            &self.peer_name
        } else if !self.computer.is_empty() {
            &self.computer
        } else {
            self.peer_kind.noun()
        }
    }
    pub(crate) fn peer_ip_string(&self) -> Option<String> {
        self.link
            .as_ref()
            .map(|l| l.remote_address().ip().to_string())
            .or_else(|| self.peer.map(|a| a.ip().to_string()))
    }
    pub(crate) fn rtt_ms(&self) -> Option<u32> {
        let d = self
            .session
            .as_ref()
            .and_then(|s| s.rtt())
            .or_else(|| self.link.as_ref().map(|l| l.rtt()))?;
        let ms = d.as_secs_f64() * 1000.0;
        if ms.is_finite() && ms > 0.0 {
            Some(ms.round().max(1.0) as u32)
        } else {
            None
        }
    }
    fn set(&mut self, phase: Phase) {
        // The start page may have clamped its scroll offset while joining.
        self.reveal_card = self.from_start && matches!(phase, Phase::Paired);
        self.phase = phase;
        self.since = Some(Instant::now());
    }
    fn touch_activity(&mut self) {
        self.since = Some(Instant::now());
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    pub fn advertise(&mut self, game: &Game) {
        match self.phase {
            Phase::Idle => {}
            Phase::Advertising(..) | Phase::Verify(_) => {
                self.open = true;
                return;
            }
            Phase::Paired => {
                if let Err(e) = self.replay_on_device() {
                    self.fail(e);
                }
                return;
            }
            Phase::Preparing(..)
            | Phase::Sending(..)
            | Phase::Encoding(..)
            | Phase::Requested
            | Phase::Joining(_) => {
                self.toolbar_popover = true;
                return;
            }
            _ => return,
        }
        *self = Self::default();
        self.open = true;
        self.doc = game.doc.id;
        self.place = game.doc.title.clone();
        self.last_doc_title = game.doc.title.clone();
        let result = Listener::bind(([0, 0, 0, 0], 0).into()).and_then(|listener| {
            self.discovery = Some(Discovery::advertise(&listener)?);
            self.set(Phase::Advertising(listener, None));
            Ok(())
        });
        if let Err(e) = result {
            self.note = e;
        }
    }

    fn browse(&mut self, game: &Game) {
        *self = Self::default();
        self.doc = game.doc.id;
        self.from_start = true;
        match Discovery::browse() {
            Ok(browser) => {
                self.discovery = Some(browser);
                self.set(Phase::Browsing);
            }
            Err(e) => self.fail(e),
        }
    }

    fn connect(&mut self, pc: Computer) -> Result<(), String> {
        self.computer = pc.display_name().to_owned();
        self.peer_name = self.computer.clone();
        self.peer_kind = DeviceKind::Desktop;
        self.connect_started_at = Some(Instant::now());
        self.open = true;
        #[cfg(target_os = "ios")]
        return self.request_editor(pc);
        #[cfg(not(target_os = "ios"))]
        {
            self.discovery = None;
            let addrs = pc.candidate_addrs();
            let lobby = pc.lobby.clone();
            self.peer = Some(pc.addr);
            self.peer_addrs = pc.addrs.clone();
            self.set(Phase::Connecting(
                worker(move || {
                    discovery::connect_any_with_timeout(addrs, lobby, Duration::from_secs(2))
                }),
                pc,
            ));
            Ok(())
        }
    }

    fn request_editor(&mut self, pc: Computer) -> Result<(), String> {
        self.discovery = None;
        let listener = Listener::bind(([0, 0, 0, 0], 0).into())?;
        self.discovery = Some(Discovery::request(&listener, &pc.lobby)?);
        self.peer = Some(pc.addr);
        self.peer_addrs = pc.addrs;
        self.reverse = true;
        self.set(Phase::AwaitEditor(listener));
        Ok(())
    }

    fn matches_peer_ip(&self, ip: IpAddr) -> bool {
        if self.link.as_ref().is_some_and(|l| l.remote_address().ip() == ip) {
            return true;
        }
        if self.peer.is_some_and(|pc| pc.ip() == ip) {
            return true;
        }
        matches!(ip, IpAddr::V4(v4) if self.peer_addrs.contains(&v4))
    }

    fn fail(&mut self, note: String) {
        let from_start = self.from_start;
        let was_connected = self.was_connected || self.ever_paired;
        *self = Self::default();
        self.note = note;
        self.open = true;
        self.from_start = from_start;
        self.was_connected = was_connected;
    }

    fn verify(&mut self, link: Link) -> Result<(), String> {
        let code = link.pairing_code()?;
        self.link = Some(link);
        self.discovery = None;
        self.was_connected = true;
        self.set(Phase::Verify(code));
        self.open = true;
        let (name, kind) = discovery::local_device_info();
        let _ = self.send(Msg::Hello { name, kind });
        Ok(())
    }
    fn send(&self, msg: Msg) -> Result<(), String> {
        let bytes = serde_json::to_vec(&msg).map_err(|e| e.to_string())?;
        self.link
            .as_ref()
            .ok_or("No device connected")?
            .send(bytes, false)
    }
    fn send_assets(&self, entries: Vec<media::Entry>) -> Result<(), String> {
        for frame in chunk_assets(entries) {
            self.send(frame)?;
        }
        Ok(())
    }
    fn send_asset_batch(&self, compressed: Vec<u8>) -> Result<(), String> {
        let mut frame = Vec::with_capacity(1 + compressed.len());
        frame.push(ASSET_BATCH_FRAME_TAG);
        frame.extend_from_slice(&compressed);
        self.link
            .as_ref()
            .ok_or("Device disconnected")?
            .send(frame, false)
    }
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    fn send_artwork(&self, png: Vec<u8>) -> Result<(), String> {
        let mut frame = Vec::with_capacity(1 + png.len());
        frame.push(ARTWORK_FRAME_TAG);
        frame.extend_from_slice(&png);
        self.link
            .as_ref()
            .ok_or("No device connected")?
            .send(frame, false)
    }
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    fn refresh_place_title(&mut self, game: &Game) {
        if self.peer.is_none()
            && self.doc == game.doc.id
            && !self.last_doc_title.is_empty()
            && game.doc.title != self.last_doc_title
        {
            self.last_doc_title = game.doc.title.clone();
            self.place = game.doc.title.clone();
            if self.ever_paired && self.link.is_some() {
                let _ = self.send(Msg::PlaceTitle(self.place.clone()));
            }
        }
    }
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    fn approve(&mut self, game: &Game) -> Result<(), String> {
        self.refresh_place_title(game);
        if self.place.is_empty() {
            self.place = game.doc.title.clone();
        }
        self.ever_paired = true;
        self.send(Msg::Approved(self.place.clone()))?;
        self.artwork_revision = game.doc.place_revision;
        self.artwork_job = artwork::capture(game);
        self.open = false;
        self.set(Phase::Requested);
        Ok(())
    }
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    fn replay_on_device(&mut self) -> Result<(), String> {
        self.send(Msg::Launch)?;
        self.note.clear();
        self.toolbar_popover = false;
        self.set(Phase::Requested);
        Ok(())
    }

    fn play(&mut self) -> Result<(), String> {
        self.open = true;
        self.pending_assets.clear();
        self.preparing_scanned = 0;
        self.sync_started_at = None;
        self.join_started_at = None;
        self.cancel.store(true, Ordering::Relaxed);
        self.cancel = Arc::new(AtomicBool::new(false));
        self.send(Msg::Play)?;
        self.note.clear();
        self.set(Phase::Waiting);
        Ok(())
    }
    fn next_asset(&mut self) -> Result<(), String> {
        let batch = self.downloads.next();
        if !batch.is_empty() {
            self.send(Msg::Batch(batch))?;
            self.set(Phase::Receiving);
        } else if self.reverse {
            let listener = Listener::bind(([0, 0, 0, 0], 0).into())?;
            self.send(Msg::ReadyAt(listener.addr().port(), listener.invite()))?;
            self.set(Phase::AwaitGame(listener));
        } else {
            self.send(Msg::Ready)?;
            self.set(Phase::Waiting);
        }
        Ok(())
    }

    fn receive(
        &mut self,
        game: &mut Game,
        ctx: &egui::Context,
        bytes: Vec<u8>,
    ) -> Result<(), String> {
        if bytes.first() == Some(&ASSET_STREAM_FRAME_TAG) {
            if self.peer.is_none() {
                return Err("Unexpected Device Play asset stream".into());
            }
            if let Some(stream) = &self.local_stream {
                stream.receive_frame(&bytes[1..])?;
            }
            return Ok(());
        }
        if bytes.first() == Some(&ASSET_BATCH_FRAME_TAG) {
            if !matches!(self.phase, Phase::Receiving) {
                if self.ever_paired && matches!(self.phase, Phase::Paired | Phase::Waiting) {
                    // Late batch arriving after a local cancel (or racing a rapid replay); safely ignore.
                    return Ok(());
                }
                return Err("Unexpected Device Play asset batch".into());
            }
            let payload = bytes[1..].to_vec();
            let mut downloads = self.downloads.take_for_saving();
            let (done, total, done_files, total_files) = (
                downloads.done,
                downloads.total,
                downloads.done_files,
                downloads.total_files,
            );
            let cancel = Arc::clone(&self.cancel);
            self.set(Phase::Saving(
                worker(move || {
                    downloads.receive_cancelable(payload, &cancel)?;
                    Ok(downloads)
                }),
                done,
                total,
                done_files,
                total_files,
            ));
            return Ok(());
        }
        if bytes.first() == Some(&ARTWORK_FRAME_TAG) {
            if self.peer.is_none()
                || bytes.len() > 1 + artwork::MAX_ENCODED_BYTES
                || !matches!(
                    self.phase,
                    Phase::AwaitGame(_)
                        | Phase::Joining(_)
                        | Phase::Running
                        | Phase::Paired
                        | Phase::Waiting
                        | Phase::Receiving
                        | Phase::Saving(..)
                )
            {
                return Err("Unexpected Device Play message".into());
            }
            if let Some(image) = artwork::decode(&bytes[1..]) {
                self.artwork = Some(ctx.load_texture(
                    "device-place",
                    image,
                    egui::TextureOptions::LINEAR,
                ));
            }
            return Ok(());
        }
        if bytes.len()
            > if self.peer.is_some() {
                GUEST_CONTROL_FRAME_LIMIT
            } else {
                HOST_CONTROL_FRAME_LIMIT
            }
        {
            return Err("Invalid control frame".into());
        }
        let msg: Msg =
            serde_json::from_slice(&bytes).map_err(|_| "Incompatible Device Play message")?;
        match (self.peer, &self.phase, msg) {
            (_, _, Msg::Hello { name, kind })
                if !matches!(self.phase, Phase::Idle | Phase::Advertising(..) | Phase::Browsing) =>
            {
                self.peer_kind = kind;
                let fallback = kind.noun();
                let sanitized = discovery::sanitize_peer_name(&name, fallback);
                self.peer_name = sanitized.clone();
                if self.peer.is_some() && self.computer.is_empty() {
                    self.computer = sanitized;
                }
            }
            (Some(_), Phase::Verify(_), Msg::Approved(place)) => {
                self.ever_paired = true;
                self.place = place.chars().take(120).collect();
                self.play()?;
            }
            (Some(_), _, Msg::PlaceTitle(place)) if self.ever_paired => {
                self.place = place.chars().take(120).collect();
            }
            (Some(_), Phase::Paired, Msg::Launch) => self.play()?,
            // Simultaneous Play taps already have a request in flight.
            (Some(_), Phase::Waiting, Msg::Launch) => {}
            (Some(_), Phase::Waiting, Msg::PlaceMeta { instances, local_content }) => {
                self.host_instances = instances;
                self.host_local_content = local_content;
                if local_content && self.local_stream.is_none() {
                    self.local_stream = Some(media::LocalStreamCache::new()?);
                } else if !local_content {
                    self.local_stream = None;
                }
                self.touch_activity();
            }
            (Some(_), Phase::Waiting, Msg::Preparing(scanned)) => {
                self.preparing_scanned = scanned;
                self.touch_activity();
            }
            (
                None,
                Phase::Paired
                | Phase::Requested
                | Phase::Preparing(..)
                | Phase::Sending(..)
                | Phase::Encoding(..),
                Msg::Play,
            ) => {
                self.note.clear();
                self.sync_total_bytes = 0;
                self.sync_sent_bytes = 0;
                self.sync_total_files = 0;
                self.sync_sent_files = 0;
                self.pending_stream_reply = None;
                self.host_instances = game.doc.dom.descendants().count();
                self.local_server = media::opted_in_place_dir(game.doc.path.as_deref())
                    .map(|root| media::LocalAssetServer::start(root, ASSET_STREAM_FRAME_TAG));
                self.cancel.store(true, Ordering::Relaxed);
                self.cancel = Arc::new(AtomicBool::new(false));
                let cancel = Arc::clone(&self.cancel);
                self.preparing_counter = Arc::new(AtomicUsize::new(0));
                let counter = Arc::clone(&self.preparing_counter);
                self.last_heartbeat = Some(Instant::now());
                let snapshot = game.doc.save_snapshot_async();
                #[cfg(not(any(target_os = "android", target_os = "ios")))]
                if self.artwork_revision != game.doc.place_revision && self.artwork_job.is_none() {
                    self.artwork_revision = game.doc.place_revision;
                    self.artwork_job = artwork::capture(game);
                }
                self.set(Phase::Preparing(
                    worker(move || media::pack_cancelable(snapshot, &cancel, Some(&counter))),
                    game.doc.place_revision,
                ));
            }
            (Some(_), Phase::Waiting, Msg::AssetsPart(part)) => {
                if self.pending_assets.len().saturating_add(part.len()) > media::MAX_COUNT {
                    return Err("Too many device assets".into());
                }
                self.pending_assets.extend(part);
                self.touch_activity();
            }
            (Some(_), Phase::Waiting, Msg::Assets(entries)) => {
                let mut all = std::mem::take(&mut self.pending_assets);
                if all.len().saturating_add(entries.len()) > media::MAX_COUNT {
                    return Err("Too many device assets".into());
                }
                all.extend(entries);
                #[cfg(not(test))]
                self.downloads.enable_persistent_cache();
                self.downloads.begin(all)?;
                self.sync_started_at = Some(Instant::now());
                self.next_asset()?;
            }
            (
                None,
                Phase::Running | Phase::Joining(_) | Phase::Paired,
                Msg::FetchAsset {
                    seq,
                    id,
                    known_hash,
                    priority,
                },
            ) => {
                if let Some(server) = &self.local_server {
                    if !server.enqueue(seq, id, known_hash, priority) {
                        self.send(Msg::AssetMissing {
                            seq,
                            reason: "Host asset server busy".into(),
                        })?;
                    }
                } else {
                    self.send(Msg::AssetMissing {
                        seq,
                        reason: "Host place has no opted-in local content folder".into(),
                    })?;
                }
            }
            (
                Some(_),
                Phase::Running | Phase::Joining(_) | Phase::Paired,
                Msg::AssetNotModified { seq },
            ) => {
                if let Some(stream) = &self.local_stream {
                    stream.receive_not_modified(seq);
                }
            }
            (
                Some(_),
                Phase::Running | Phase::Joining(_) | Phase::Paired,
                Msg::AssetMissing { seq, reason },
            ) => {
                if let Some(stream) = &self.local_stream {
                    stream.receive_missing(seq, reason);
                }
            }
            (None, Phase::Sending(pack, revision), Msg::Batch(hashes)) => {
                let batch_bytes = pack.batch_bytes(&hashes);
                let batch_files = hashes.len();
                let sender = pack.clone();
                let cancel = Arc::clone(&self.cancel);
                self.set(Phase::Encoding(
                    pack.clone(),
                    *revision,
                    batch_bytes,
                    batch_files,
                    worker(move || sender.encode_cancelable(&hashes, &cancel)),
                ));
            }
            (None, Phase::Sending(_, revision), ready @ (Msg::Ready | Msg::ReadyAt(..))) => {
                if *revision != game.doc.place_revision {
                    self.send(Msg::Retry(
                        "The place changed while loading. Tap Play again.".into(),
                    ))?;
                    self.set(Phase::Paired);
                } else if let Msg::ReadyAt(port, key) = ready {
                    if port < 1024 || !self.reverse {
                        return Err("Invalid device game request".into());
                    }
                    // Only connect back to the paired phone. The invitation
                    // is private to this control link and changes every Play.
                    let mut addr = self
                        .link
                        .as_ref()
                        .ok_or("Device disconnected")?
                        .remote_address();
                    addr.set_port(port);
                    self.set(Phase::Joining(worker(move || {
                        Session::dial_device(addr, &key)
                    })));
                } else {
                    let (session, port, key) = Session::host()?;
                    self.send(Msg::Join(port, key))?;
                    self.begin(session);
                }
            }
            (None, Phase::Running | Phase::Joining(_) | Phase::Paired, Msg::Started) => {
                game.info(format!(
                    "Device Play: {} loaded the game",
                    self.peer_display_name()
                ));
            }
            (Some(mut addr), Phase::Waiting, Msg::Join(port, key)) => {
                if port < 1024 {
                    return Err("Invalid device game port".into());
                }
                if let Some(link) = &self.link {
                    addr = link.remote_address();
                }
                addr.set_port(port);
                self.set(Phase::Joining(worker(move || Session::join(addr, &key))));
            }
            // Late in-flight sync/join messages after a local cancel or retry.
            (
                Some(_),
                Phase::Paired,
                Msg::PlaceMeta { .. }
                | Msg::Preparing(_)
                | Msg::AssetsPart(_)
                | Msg::Assets(_)
                | Msg::Join(..),
            )
            | (None, Phase::Paired, Msg::Batch(_) | Msg::Ready | Msg::ReadyAt(..)) => {}
            (Some(_), Phase::Paired, Msg::Retry(reason)) => {
                self.note = reason;
            }
            (
                Some(_),
                Phase::Waiting | Phase::Receiving | Phase::Saving(..) | Phase::AwaitGame(_),
                Msg::Retry(reason),
            ) => {
                self.cancel.store(true, Ordering::Relaxed);
                self.cancel = Arc::new(AtomicBool::new(false));
                self.pending_assets.clear();
                self.set(Phase::Paired);
                self.note = reason;
                self.open = false;
            }
            (
                _,
                Phase::Requested
                | Phase::Preparing(..)
                | Phase::Sending(..)
                | Phase::Encoding(..)
                | Phase::Waiting
                | Phase::Receiving
                | Phase::Saving(..)
                | Phase::AwaitGame(_)
                | Phase::Joining(_),
                Msg::Cancel,
            ) => {
                self.end(false, false);
            }
            (_, Phase::Paired, Msg::Cancel) => {}
            (
                _,
                Phase::Running | Phase::Joining(_) | Phase::AwaitGame(_) | Phase::Paired,
                Msg::Stop,
            ) => {
                self.end(false, false);
            }
            // Ignore stale Stop racing an immediately following Play/Launch request.
            (_, Phase::Waiting | Phase::Requested, Msg::Stop) => {}
            _ => return Err("Unexpected Device Play message".into()),
        }
        Ok(())
    }

    fn begin_guest(&mut self, game: &mut Game, session: Session) -> Result<(), String> {
        let content = self.downloads.content()?;
        game.reset_place_caches();
        rustudio_core::assets::set_device_content(Some(content));
        if self.host_local_content {
            if self.local_stream.is_none() {
                self.local_stream = Some(media::LocalStreamCache::new()?);
            }
            if let Some(stream) = &self.local_stream {
                rustudio_core::assets::set_device_local_fetch(Some(stream.activate()));
            }
        } else {
            rustudio_core::assets::set_device_local_fetch(None);
        }
        self.guest_content_active = true;
        self.join_started_at = Some(Instant::now());
        self.begin(session);
        Ok(())
    }

    fn begin(&mut self, session: Session) {
        self.session = Some(session);
        self.started = false;
        self.toolbar_popover = false;
        self.set(Phase::Running);
        // Keep the joining indicator visible until the guest receives its replica.
        self.open = self.peer.is_some();
    }
    fn end(&mut self, notify: bool, cancel_launch: bool) {
        if notify {
            let _ = self.send(if cancel_launch { Msg::Cancel } else { Msg::Stop });
        }
        self.cancel.store(true, Ordering::Relaxed);
        self.cancel = Arc::new(AtomicBool::new(false));
        self.pending_assets.clear();
        self.sync_total_bytes = 0;
        self.sync_sent_bytes = 0;
        self.sync_total_files = 0;
        self.sync_sent_files = 0;
        self.preparing_scanned = 0;
        self.session = None;
        self.local_server = None;
        self.pending_stream_reply = None;
        self.sync_started_at = None;
        self.join_started_at = None;
        if let Some(stream) = &self.local_stream {
            stream.deactivate();
        }
        if self.guest_content_active {
            self.guest_content_active = false;
            rustudio_core::assets::set_device_content(None);
            rustudio_core::assets::set_device_local_fetch(None);
        }
        self.started = false;
        self.open = false;
        self.toolbar_popover = false;
        self.set(Phase::Paired);
    }

    fn phase_timeout(&self) -> Option<Duration> {
        match self.phase {
            Phase::Idle | Phase::Paired | Phase::Advertising(..) | Phase::Browsing => None,
            Phase::Connecting(..) | Phase::AwaitEditor(_) => Some(Duration::from_secs(15)),
            Phase::Verify(_) => Some(Duration::from_secs(180)),
            Phase::Requested | Phase::AwaitGame(_) | Phase::Joining(_) => {
                Some(Duration::from_secs(30))
            }
            Phase::Preparing(..)
            | Phase::Sending(..)
            | Phase::Encoding(..)
            | Phase::Waiting
            | Phase::Receiving
            | Phase::Saving(..) => Some(Duration::from_secs(90)),
            Phase::Running if !self.started => Some(Duration::from_secs(120)),
            Phase::Running => None,
        }
    }

    fn update(&mut self, game: &mut Game, ctx: &egui::Context) -> Result<(), String> {
        if !self.running()
            && !matches!(self.phase, Phase::Idle)
            && (game.doc.id != self.doc || game.is_playing() || game.is_play_starting())
        {
            // Leaving the Start page or starting a local session is intentional.
            *self = Self::default();
            return Ok(());
        }
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        self.refresh_place_title(game);
        if let Some(limit) = self.phase_timeout() {
            if self.since.is_some_and(|s| s.elapsed() > limit) {
                let msg = match self.phase {
                    Phase::Verify(_) => "Pairing code expired. Try connecting again.",
                    Phase::Connecting(..) | Phase::AwaitEditor(_) => {
                        "No response from the PC. Check that both devices are on the same Wi-Fi network and allow local network access."
                    }
                    _ => "Device Play timed out. Check your Wi-Fi connection and try again.",
                };
                return Err(msg.into());
            }
        }
        match &self.phase {
            Phase::Advertising(listener, dialing) => {
                if let Some(link) = listener.accept() {
                    self.reverse = false;
                    self.verify(link)?;
                } else {
                    let dial_result = dialing.as_ref().map(poll);
                    match dial_result {
                        Some(Ok(Some(link))) => {
                            self.reverse = true;
                            self.verify(link)?;
                        }
                        Some(Ok(None)) => {}
                        Some(Err(_)) => {
                            // Keep listening if an outbound join dial fails (e.g. spoofed
                            // or stale `_rustudio-join._udp` announcement).
                            if let Phase::Advertising(_, ref mut slot) = self.phase {
                                *slot = None;
                            }
                        }
                        None => {
                            if let Some(discovery) = &mut self.discovery {
                                for device in discovery.list()? {
                                    let key = format!("{}|{}", device.addr, device.lobby);
                                    if self.tried_joins.len() < 128 && self.tried_joins.insert(key)
                                    {
                                        let addrs = device.candidate_addrs();
                                        let lobby = device.lobby;
                                        let job = worker(move || {
                                            discovery::connect_any(addrs, lobby)
                                        });
                                        if let Phase::Advertising(_, ref mut slot) = self.phase {
                                            *slot = Some(job);
                                        }
                                        break;
                                    }
                                }
                            }
                        }
                    }
                }
            }
            Phase::AwaitEditor(listener) => {
                if let Some(link) = listener.accept() {
                    if self.matches_peer_ip(link.remote_address().ip()) {
                        self.peer = Some(link.remote_address());
                        self.verify(link)?;
                    }
                } else if let Some(discovery) = &mut self.discovery {
                    let _ = discovery.list()?;
                }
            }
            Phase::AwaitGame(listener) => {
                if let Some(link) = listener.accept() {
                    if self.matches_peer_ip(link.remote_address().ip()) {
                        self.begin_guest(game, Session::accept_host(link))?;
                    }
                }
            }
            Phase::Connecting(job, _) => match poll(job) {
                Ok(Some(link)) => {
                    self.peer = Some(link.remote_address());
                    self.verify(link)?;
                }
                Ok(None) => {}
                Err(_) => {
                    // Direct UDP to the host failed or timed out (often a host firewall
                    // dropping unsolicited inbound UDP). Fall back to advertising a join
                    // request so the host dials outbound to this device instead.
                    let Phase::Connecting(_, pc) = std::mem::take(&mut self.phase) else {
                        unreachable!();
                    };
                    self.request_editor(pc)?;
                }
            },
            Phase::Preparing(job, revision) => {
                let rev = *revision;
                let polled = poll(job);
                match polled {
                    Ok(Some(mut pack)) => {
                        if pack.missing > 0 {
                            game.info(format!(
                                "Device Play skipped {} unavailable local assets",
                                pack.missing
                            ));
                        }
                        self.sync_total_bytes = pack.total_bytes;
                        self.sync_total_files = pack.unique_count();
                        self.sync_sent_bytes = 0;
                        self.sync_sent_files = 0;
                        self.sync_started_at = Some(Instant::now());
                        self.send(Msg::PlaceMeta {
                            instances: self.host_instances,
                            local_content: self.local_server.is_some(),
                        })?;
                        self.send_assets(std::mem::take(&mut pack.entries))?;
                        self.set(Phase::Sending(Arc::new(pack), rev));
                    }
                    Err(e) => {
                        if !self.cancel.load(Ordering::Relaxed) {
                            let _ = self.send(Msg::Retry(e.clone()));
                            self.note = e;
                            self.toolbar_popover = true;
                        }
                        self.set(Phase::Paired);
                    }
                    Ok(None) => {
                        if self
                            .last_heartbeat
                            .is_none_or(|t| t.elapsed() >= Duration::from_secs(2))
                        {
                            let scanned = self.preparing_counter.load(Ordering::Relaxed);
                            self.preparing_scanned = scanned;
                            self.last_heartbeat = Some(Instant::now());
                            self.touch_activity();
                            let _ = self.send(Msg::Preparing(scanned));
                        }
                    }
                }
            }
            Phase::Encoding(pack, revision, batch_bytes, batch_files, job) => match poll(job) {
                Ok(Some(bytes)) => {
                    let next_pack = pack.clone();
                    let rev = *revision;
                    let added_bytes = *batch_bytes;
                    let added_files = *batch_files;
                    self.send_asset_batch(bytes)?;
                    self.sync_sent_bytes = self.sync_sent_bytes.saturating_add(added_bytes);
                    self.sync_sent_files = self.sync_sent_files.saturating_add(added_files);
                    self.set(Phase::Sending(next_pack, rev));
                }
                Err(e) => {
                    if !self.cancel.load(Ordering::Relaxed) {
                        let _ = self.send(Msg::Retry(e.clone()));
                        self.note = e;
                        self.toolbar_popover = true;
                    }
                    self.set(Phase::Paired);
                }
                Ok(None) => (),
            },
            Phase::Saving(job, ..) => match poll(job) {
                Ok(Some(downloads)) => {
                    self.downloads = downloads;
                    self.next_asset()?;
                }
                Err(e) => {
                    if self.cancel.load(Ordering::Relaxed) {
                        self.set(Phase::Paired);
                    } else {
                        return Err(e);
                    }
                }
                Ok(None) => (),
            },
            Phase::Joining(job) => {
                if let Some(session) = poll(job)? {
                    if self.peer.is_some() {
                        self.begin_guest(game, session)?;
                    } else {
                        self.begin(session);
                    }
                }
            }
            _ => (),
        }
        // Keep optional artwork off the launch path and out of the media batch stream.
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        if matches!(self.phase, Phase::Running | Phase::Paired) {
            let next = match &self.artwork_job {
                Some(artwork::CaptureJob::Icon(job)) => match poll(job) {
                    Ok(None) => None,
                    Ok(Some(Some(png))) => Some(Ok(Some(png))),
                    Ok(Some(None)) | Err(_) => Some(Ok(None)),
                },
                Some(artwork::CaptureJob::Viewport(job)) => match poll(job) {
                    Ok(None) => None,
                    Ok(Some(png)) => Some(Ok(Some(png))),
                    Err(_) => Some(Err(())),
                },
                None => None,
            };
            match next {
                Some(Ok(Some(png))) => {
                    self.artwork_job = None;
                    self.send_artwork(png)?;
                }
                Some(Ok(None)) => {
                    // Cloud icon fetch failed; fall back to a viewport readback.
                    self.artwork_job = artwork::capture_viewport(game);
                }
                Some(Err(())) => {
                    self.artwork_job = None;
                }
                None => {}
            }
        }
        for _ in 0..64 {
            let Some(link) = &self.link else { break };
            let Some(bytes) = link.recv()? else { break };
            self.receive(game, ctx, bytes)?;
        }
        // Pump on-demand local-content asset requests (guest) and replies (host).
        if self.peer.is_some() && matches!(self.phase, Phase::Running) {
            if let Some(stream) = &self.local_stream {
                loop {
                    let Some(link) = &self.link else { break };
                    if link.reliable_headroom().0 < 32 {
                        break;
                    }
                    let Some(req) = stream.next_request() else { break };
                    self.send(Msg::FetchAsset {
                        seq: req.seq,
                        id: req.id,
                        known_hash: req.known_hash,
                        priority: req.priority,
                    })?;
                }
            }
        } else if self.peer.is_none() {
            for _ in 0..32 {
                let reply = self
                    .pending_stream_reply
                    .take()
                    .or_else(|| self.local_server.as_ref().and_then(|s| s.try_recv()));
                let Some(reply) = reply else { break };
                let Some(link) = &self.link else { break };
                let (slots, avail_bytes) = link.reliable_headroom();
                match reply {
                    media::StreamReply::Data(frame) => {
                        if slots < 16 || avail_bytes < frame.len().saturating_add(2 * 1024 * 1024) {
                            self.pending_stream_reply = Some(media::StreamReply::Data(frame));
                            break;
                        }
                        let len = frame.len() as u64;
                        link.send(frame, false)?;
                        if let Some(srv) = &mut self.local_server {
                            srv.served_files += 1;
                            srv.served_bytes += len;
                        }
                    }
                    media::StreamReply::NotModified(seq) => {
                        if slots < 16 || avail_bytes < 4096 {
                            self.pending_stream_reply = Some(media::StreamReply::NotModified(seq));
                            break;
                        }
                        self.send(Msg::AssetNotModified { seq })?;
                        if let Some(srv) = &mut self.local_server {
                            srv.validated_hits += 1;
                        }
                    }
                    media::StreamReply::Missing(seq, reason) => {
                        if slots < 16 || avail_bytes < 4096 {
                            self.pending_stream_reply = Some(media::StreamReply::Missing(seq, reason));
                            break;
                        }
                        self.send(Msg::AssetMissing { seq, reason })?;
                    }
                }
            }
        }
        Ok(())
    }

    fn step(
        &mut self,
        game: &mut Game,
        host: &mut dyn GameHost,
        ctx: &egui::Context,
        dt: f32,
        shift: bool,
    ) -> Result<(), String> {
        if let Some(net) = &mut self.session {
            net.tick(game, host, ctx, dt, shift)?;
            self.started |= game.is_playing();
        }
        Ok(())
    }
}

impl Editor {
    pub(crate) fn tick_device_play(&mut self, ctx: &egui::Context, dt: f32) -> bool {
        if matches!(self.device_play.phase, Phase::Idle) {
            return false;
        }
        let mut state = std::mem::take(&mut self.device_play);
        let was_running = state.running();
        let was_paired_before = matches!(state.phase, Phase::Paired);
        let update_res = state.update(&mut self.game, ctx);
        let running = state.running();
        let step_res = if update_res.is_ok() && running {
            ctx.request_repaint();
            if !state.started && state.peer.is_none() {
                self.release_anim_editor_for_play();
                self.plugins.stop_edit_audio_vm_state();
            }
            let joining_guest = !state.started && state.peer.is_some();
            let step = self.game.play_step(dt);
            let shift = self.harness.run.input.shift;
            let mut res = Ok(());
            self.with_game_host(|game, host| res = state.step(game, host, ctx, step, shift));
            res.and_then(|_| {
                if joining_guest && state.started {
                    state.open = false;
                    if state.from_start {
                        self.start.visible = false;
                    }
                    state.send(Msg::Started)?;
                    #[cfg(target_os = "ios")]
                    {
                        let pref = ui::discovery_pref();
                        if let Some(dir) = pref.parent() {
                            let _ = std::fs::create_dir_all(dir);
                        }
                        let _ = std::fs::write(pref, b"");
                    }
                }
                Ok(())
            })
        } else {
            Ok(())
        };

        let mut stopped_play = was_running && !running;
        if let Err(e) = update_res {
            let was_paired = was_paired_before && matches!(state.phase, Phase::Paired);
            if state.running() {
                state.end(false, false);
                stopped_play = true;
            }
            if stopped_play || was_running || running {
                if self.game.is_playing() {
                    self.stop_play();
                }
                if state.from_start {
                    self.game.reset_place_caches();
                    self.show_start_page();
                }
            }
            self.game.info(format!("Device Play: {e}"));
            if was_paired && is_clean_peer_close(&e) {
                // A deliberate unpair on the other end needs no dismissal.
                state = DevicePlay::default();
            } else {
                state.fail(e);
            }
        } else if let Err(e) = step_res {
            // Game session ended while control link is still alive: return to Paired
            // rather than tearing down the pairing.
            state.end(false, false);
            if self.game.is_playing() {
                self.stop_play();
            }
            if state.from_start {
                self.game.reset_place_caches();
                self.show_start_page();
            }
            self.game.info(format!("Device Play: {e}"));
            if !is_clean_peer_close(&e) && e != "Device left the game" {
                state.note = e;
            }
        } else if stopped_play {
            if self.game.is_playing() {
                self.stop_play();
            }
            if state.from_start {
                self.game.reset_place_caches();
                self.show_start_page();
            }
        }

        if matches!(
            state.phase,
            Phase::Sending(..) | Phase::Encoding(..) | Phase::Saving(..) | Phase::Receiving
        ) {
            ctx.request_repaint_after(Duration::from_millis(8));
        } else if matches!(
            state.phase,
            Phase::Paired | Phase::Advertising(..) | Phase::Browsing
        ) {
            ctx.request_repaint_after(Duration::from_millis(500));
        } else if !matches!(state.phase, Phase::Idle) {
            ctx.request_repaint_after(Duration::from_millis(80));
        }
        self.device_play = state;
        was_running || running
    }
}

#[cfg(all(test, not(any(target_os = "android", target_os = "ios"))))]
mod tests;
