//! A cancellable Team Create connection for the editor.
//!
//! Call `LiveSession::connect` only in response to the user's live-open action.
//! The four embedded Studio 0.751 templates contain flag names/build constants,
//! never player JSON, tickets, cookies, or a captured shared-string cache.
//!
//! `Ready` waits for the initial place data's end marker and a 1.5-second
//! settle period for follow-up instances. Updates continue after `Ready`;
//! callers must continue draining `events`.

use crate::error::{NetError, Result};
use crate::handshake::{ProtocolSyncTemplate, TicketTemplate};
#[cfg(not(target_arch = "wasm32"))]
use crate::handshake;
#[cfg(not(target_arch = "wasm32"))]
use crate::matchmaker::{LiveJoinConsent, Matchmaker, PollBudget};
use crate::replicator::{PropValue, RepOp, Schema};
#[cfg(not(target_arch = "wasm32"))]
use crate::replicator::{packet_id, Decoder};
#[cfg(not(target_arch = "wasm32"))]
use crate::rtcio::{self, lane_tag, CH_CONTROL0, CH_PING, CH_REPLICATION, TAG_CTRL};
#[cfg(not(target_arch = "wasm32"))]
use crate::sessioncrypto::Hello;
#[cfg(not(target_arch = "wasm32"))]
use crate::transport::{connect_quic, QuicTarget};
use rustudio_core::time::{Duration, Instant};
#[cfg(not(target_arch = "wasm32"))]
use rustudio_core::time::{SystemTime, UNIX_EPOCH};
use std::sync::{
    atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    mpsc, Arc, Mutex,
};

pub(crate) const REP_CONTROL: [u8; 7] = [0x83, 0x23, 0, 0, 0, 0, 0];
// Studio grants an initial instance quota when the streaming join completes.
// A smaller radius on later quota reports limits the incremental stream.
const INITIAL_STREAM_QUOTA: i32 = 10_000;
const EDITOR_STREAM_REGION_RADIUS: i64 = 65_536;

fn stream_credit(instances: i32, radius: i16) -> [u8; 10] {
    let mut frame = [0x83, 0x1c, 0, 0, 0, 0, 0, 0, 0, 0];
    frame[3..7].copy_from_slice(&instances.to_le_bytes());
    frame[7..9].copy_from_slice(&radius.to_le_bytes());
    frame
}

pub(crate) fn initial_stream_request(schema: &Schema, player: u64) -> std::result::Result<Vec<u8>, String> {
    let mut frame = crate::writer::property(
        schema, player, "Player", "ChararacterRegionId", &PropValue::Vector3([0.0; 3]),
    )?;
    let radius = PropValue::Int(EDITOR_STREAM_REGION_RADIUS);
    let override_radii = crate::writer::event(
        schema, player, "Player", "OverrideStreamRadii", &[radius.clone(), radius],
    )?;
    frame.pop();
    frame.extend_from_slice(&stream_credit(INITIAL_STREAM_QUOTA, i16::MAX)[1..9]);
    frame.extend_from_slice(&override_radii[1..]);
    Ok(frame)
}

pub(crate) const BATCH_SIZE: usize = 2048;
pub(crate) const MAX_FRAME_SIZE: usize = 64 << 20;
pub(crate) const QUIET_PERIOD: Duration = Duration::from_millis(1500);
/// Outgoing replication tick interval (~60 Hz, matching Studio's data sender).
pub(crate) const DATA_SENDER_TICK_MS: u64 = 16;
/// Steady-state outgoing data bandwidth target (~378.5 KiB/s, matching Studio's
/// default data sender cap).
pub(crate) const DATA_SENDER_MAX_BPS: usize = 387_600;
/// Maximum single-tick burst budget (5× the per-tick steady budget).
pub(crate) const DATA_SENDER_MAX_BURST_BYTES: usize = 32_300;
/// Hard cap on dequeued items per tick so heartbeats and incoming reads stay responsive.
pub(crate) const DATA_SENDER_MAX_ITEMS_PER_TICK: usize = 256;
/// Written edits kept for the log line a server-ended session prints.
pub(crate) const RECENT_EDITS: usize = 32;

/// Token-bucket pacer matching Studio's 60 Hz / 387.6 KB/s outgoing data budget
/// with bounded catch-up burst and debt payback for oversized single items.
pub(crate) struct BandwidthPacer {
    rate_bps: f64,
    max_burst: f64,
    budget: f64,
    last: Instant,
}

impl BandwidthPacer {
    pub(crate) fn new(rate_bps: usize, max_burst: usize, now: Instant) -> Self {
        let rate = rate_bps.max(10_000) as f64;
        let burst = max_burst.max(crate::writer::ADJUSTED_MTU) as f64;
        Self {
            rate_bps: rate,
            max_burst: burst,
            budget: burst,
            last: now,
        }
    }

    pub(crate) fn studio_default(now: Instant) -> Self {
        #[cfg(not(target_arch = "wasm32"))]
        let rate_bps = std::env::var("RUSTUDIO_TC_MAX_BPS")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .map(|v| v.clamp(10_000, 10_000_000))
            .unwrap_or(DATA_SENDER_MAX_BPS);
        #[cfg(target_arch = "wasm32")]
        let rate_bps = DATA_SENDER_MAX_BPS;
        let max_burst = if rate_bps == DATA_SENDER_MAX_BPS {
            DATA_SENDER_MAX_BURST_BYTES
        } else {
            (rate_bps / 60).saturating_mul(5).max(crate::writer::ADJUSTED_MTU)
        };
        Self::new(rate_bps, max_burst, now)
    }

    pub(crate) fn replenish(&mut self, now: Instant) {
        let dt = now.duration_since(self.last).as_secs_f64().min(2.5);
        self.last = now;
        self.budget = (self.budget + dt * self.rate_bps).min(self.max_burst);
    }

    /// Whether another edit may be dequeued on this tick. Once `budget` goes
    /// negative from an oversized single item, subsequent ticks wait until the
    /// debt is paid back before sending more.
    pub(crate) fn can_send(&self, items_this_tick: usize) -> bool {
        if items_this_tick == 0 {
            self.budget >= 0.0
        } else {
            self.budget > 0.0
        }
    }

    pub(crate) fn consume(&mut self, wire_bytes: usize) {
        self.budget -= wire_bytes as f64;
    }
}

pub(crate) fn maybe_compress_outgoing(packet: Vec<u8>) -> Vec<u8> {
    #[cfg(not(target_arch = "wasm32"))]
    if std::env::var_os("RUSTUDIO_TC_NO_COMPRESS").is_some_and(|v| v == "1") {
        return packet;
    }
    crate::writer::compress_packet(&packet).unwrap_or(packet)
}

/// The initial place snapshot built off the UI thread during join.
#[cfg(not(target_arch = "wasm32"))]
pub struct InitialLiveData {
    pub model: crate::model::LiveModel,
    pub terrain: Vec<(u64, Vec<crate::replicator::TerrainChunk>)>,
    pub selections: Vec<(u64, Vec<u64>)>,
}

#[cfg(not(target_arch = "wasm32"))]
impl std::fmt::Debug for InitialLiveData {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InitialLiveData")
            .field("instances", &self.model.instance_count())
            .field("terrain_packets", &self.terrain.len())
            .finish()
    }
}

/// Placeholder for `wasm32` where `InitialModel` is not emitted.
#[cfg(target_arch = "wasm32")]
#[derive(Debug)]
pub struct InitialLiveData;

#[derive(Debug)]
pub enum LiveEvent {
    /// Join progress, for the joining dialog: a step starting.
    Stage(JoinStage),
    /// The matchmaker is still preparing the server: (attempt, its message).
    Waiting(u32, String),
    /// Live join counters from the background model builder.
    InitialProgress { instances: usize, batches: usize },
    /// Complete initial place snapshot built on the background worker.
    InitialModel(Box<InitialLiveData>),
    Batch(Vec<RepOp>),
    Ready,
    Identity(u64),
    /// The server's replication schema: which properties it sends at all, so
    /// one left out of a record can be told from one it never sends.
    #[cfg(not(target_arch = "wasm32"))]
    Schema(Arc<Schema>),
    Notice(String),
    /// A persistent document edit was not transmitted; saving must stay blocked.
    EditRejected(String),
    /// The edit of instance `id` (its referent as sent) was not transmitted:
    /// it could not be encoded, or it depends on an instance that was not
    /// created. Saving stays blocked, as for `EditRejected`.
    EditFailed { id: u64, error: String },
    /// Instance `id` was created without property `name`, which this server
    /// cannot take from rustudio (`reason`). The rest of it was sent.
    PropertySkipped { id: u64, name: String, reason: String },
    Error(String),
    Disconnected(String),
}

/// The steps of a join, in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum JoinStage {
    SignIn,
    Matchmaking,
    Connecting,
    Handshake,
    Receiving,
}

impl JoinStage {
    pub const ALL: [JoinStage; 5] = [
        JoinStage::SignIn,
        JoinStage::Matchmaking,
        JoinStage::Connecting,
        JoinStage::Handshake,
        JoinStage::Receiving,
    ];
    pub fn label(self) -> &'static str {
        match self {
            JoinStage::SignIn => "Checking your sign-in",
            JoinStage::Matchmaking => "Asking Roblox for the Team Create server",
            JoinStage::Connecting => "Connecting to the server",
            JoinStage::Handshake => "Joining the session",
            JoinStage::Receiving => "Downloading the place",
        }
    }
}

/// Owns the lifetime of the live connection. Dropping it cancels the
/// worker; drop never joins a network thread or blocks the UI. An already
/// running synchronous account/matchmaker request can finish before noticing
/// cancellation, but cancellation prevents subsequent connection work.
pub(crate) enum LiveEdit {
    Event {id: u64, class: String, name: String, args: Vec<PropValue>},
    Property {
        id: u64,
        class: String,
        name: String,
        value: PropValue,
    },
    Create {
        id: u64,
        class: String,
        parent: u64,
        props: Vec<(String, PropValue)>,
    },
    Delete(u64),
    ChangeAttribute {
        id: u64,
        name: String,
        value_bytes: Vec<u8>,
    },
    Reparent {
        id: u64,
        parent: u64,
    },
    Terrain {
        id: u64,
        chunks: Vec<crate::replicator::TerrainChunk>,
    },
}

fn estimate_prop_bytes(v: &PropValue) -> usize {
    match v {
        PropValue::String(s) => s.len() + 8,
        PropValue::BinaryString(b) | PropValue::SharedString(b) | PropValue::Raw(b) => b.len() + 8,
        PropValue::CachedSharedString { bytes, .. } => bytes.len() + 24,
        PropValue::Typed { bytes, .. } => bytes.len() + 8,
        PropValue::Array(items) => 8 + items.iter().map(estimate_prop_bytes).sum::<usize>(),
        PropValue::Dictionary(entries) => {
            8 + entries
                .iter()
                .map(|(k, v)| k.len() + 4 + estimate_prop_bytes(v))
                .sum::<usize>()
        }
        PropValue::CFrame { .. } => 48,
        _ => 16,
    }
}

impl LiveEdit {
    /// Approximate outgoing payload bytes for queue backlog tracking.
    pub(crate) fn estimated_bytes(&self) -> usize {
        match self {
            LiveEdit::Event { args, .. } => {
                24 + args.iter().map(estimate_prop_bytes).sum::<usize>()
            }
            LiveEdit::Property { value, .. } => 24 + estimate_prop_bytes(value),
            LiveEdit::Create { props, .. } => {
                32 + props
                    .iter()
                    .map(|(_, v)| 4 + estimate_prop_bytes(v))
                    .sum::<usize>()
            }
            LiveEdit::Delete(_) => 12,
            LiveEdit::ChangeAttribute { name, value_bytes, .. } => {
                20 + name.len() + value_bytes.len()
            }
            LiveEdit::Reparent { .. } => 16,
            LiveEdit::Terrain { chunks, .. } => 32 + chunks.len() * 128,
        }
    }

    /// One line for the log: kind, class, referent and property names.
    pub(crate) fn describe(&self) -> String {
        match self {
            LiveEdit::Event { id, class, name, .. } => format!("event {class}.{name} on {id:#x}"),
            LiveEdit::Property { id, class, name, .. } => format!("set {class}.{name} on {id:#x}"),
            LiveEdit::Create { id, class, parent, props } => format!(
                "create {class} {id:#x} under {parent:#x} [{}]",
                props.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>().join(", ")
            ),
            LiveEdit::Delete(id) => format!("delete {id:#x}"),
            LiveEdit::ChangeAttribute { id, name, .. } => format!("set attribute {name} on {id:#x}"),
            LiveEdit::Reparent { id, parent } => format!("move {id:#x} under {parent:#x}"),
            LiveEdit::Terrain { id, chunks } => format!("terrain {} chunks on {id:#x}", chunks.len()),
        }
    }
}

fn now_wall_ms() -> u64 {
    #[cfg(not(target_arch = "wasm32"))]
    {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis()
            .min(u64::MAX as u128) as u64
    }
    #[cfg(target_arch = "wasm32")]
    {
        0
    }
}

#[derive(Clone, Default)]
pub(crate) struct WakeSlot(Arc<Mutex<Option<Arc<dyn Fn() + Send + Sync>>>>);

impl WakeSlot {
    pub(crate) fn new() -> Self {
        Self(Arc::new(Mutex::new(None)))
    }

    pub(crate) fn set(&self, wake: Arc<dyn Fn() + Send + Sync>) {
        if let Ok(mut slot) = self.0.lock() {
            *slot = Some(wake);
        }
    }

    pub(crate) fn notify(&self) {
        let cb = self.0.lock().ok().and_then(|g| g.clone());
        if let Some(cb) = cb {
            cb();
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone)]
struct EventTx {
    tx: mpsc::SyncSender<LiveEvent>,
    wake: WakeSlot,
}

#[cfg(not(target_arch = "wasm32"))]
impl EventTx {
    fn send(&self, event: LiveEvent) -> std::result::Result<(), mpsc::SendError<LiveEvent>> {
        self.tx.send(event)?;
        self.wake.notify();
        Ok(())
    }

    fn try_send(&self, event: LiveEvent) -> std::result::Result<(), mpsc::TrySendError<LiveEvent>> {
        self.tx.try_send(event)?;
        self.wake.notify();
        Ok(())
    }
}

pub struct LiveSession {
    pub events: mpsc::Receiver<LiveEvent>,
    pub(crate) cancel: Arc<AtomicBool>,
    pub(crate) commands: mpsc::Sender<LiveEdit>,
    /// Latest pending outgoing `Player.CloudEditCameraCoordinateFrame`,
    /// coalesced to at most one send per 60 Hz `DataSender` tick (matching
    /// Studio's `RunService::heartbeatSignal` + `Network::Replicator`
    /// dirty-property coalescing).
    pub(crate) latest_camera: Arc<Mutex<Option<(u64, PropValue)>>>,
    /// Optional UI wakeup invoked whenever a `LiveEvent` is delivered so
    /// incoming collaborator presence renders without polling delay.
    pub(crate) wake: WakeSlot,
    pub(crate) next_id: Arc<AtomicU64>,
    pub(crate) rtt_ms: Arc<std::sync::atomic::AtomicU32>,
    /// Wall-clock epoch milliseconds when the last packet/frame arrived from
    /// the Team Create server (0 until connected / first packet received).
    pub(crate) last_rx_wall_ms: Arc<AtomicU64>,
    /// Set once the underlying QUIC transport reports closure or a send/recv
    /// disconnect, so `on_app_resumed` knows immediately whether the socket died.
    pub(crate) transport_closed: Arc<AtomicBool>,
    /// When true, blocks all outgoing place/script/annotation/publish mutations
    /// at the session boundary while still allowing passive reads and presence.
    pub(crate) read_only: Arc<AtomicBool>,
    /// Number of queued outgoing edits not yet drained by the network worker.
    pub(crate) pending_edits: Arc<AtomicUsize>,
    /// Approximate queued outgoing payload bytes not yet drained by the worker.
    pub(crate) pending_bytes: Arc<AtomicUsize>,
}

impl LiveSession {
    pub fn connect(universe: u64, place: u64) -> Result<Self> {
        Self::connect_as(universe, place, None)
    }

    /// Connect for the editor UI: builds the initial `LiveModel` and runs
    /// property sharing on a background worker thread, emitting lightweight
    /// `InitialProgress` ticks and a single `InitialModel` before `Ready`.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn connect_for_editor(universe: u64, place: u64) -> Result<Self> {
        Self::connect_inner(universe, place, None, None, true)
    }

    /// Connect for the editor UI pinned to a specific window's signed-in
    /// account so multiple Rustudio windows signed into different accounts
    /// never read each other's active keyring cookie and kick one another with
    /// `0x114` (`duplicate player`).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn connect_for_editor_as(
        universe: u64,
        place: u64,
        account: Option<u64>,
        fallback_cookie: Option<rustudio_account::Cookie>,
    ) -> Result<Self> {
        Self::connect_inner(universe, place, account, fallback_cookie, true)
    }

    #[cfg(target_arch = "wasm32")]
    pub fn connect_for_editor(universe: u64, place: u64) -> Result<Self> {
        Self::connect(universe, place)
    }

    /// [`LiveSession::connect`] as a saved account (account switching's
    /// `roblox-account-<id>` keyring entry) instead of the active session.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn connect_as(universe: u64, place: u64, account: Option<u64>) -> Result<Self> {
        Self::connect_inner(universe, place, account, None, false)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn connect_inner(
        universe: u64,
        place: u64,
        account: Option<u64>,
        fallback_cookie: Option<rustudio_account::Cookie>,
        build_in_background: bool,
    ) -> Result<Self> {
        if universe == 0 || place == 0 {
            return Err(NetError::Other("A universe and place are required".into()));
        }
        // Generous event queue capacity prevents large initial joins (500k+
        // instances) and Play Solo pauses from stalling incoming QUIC streams
        // while still bounding memory.
        let (raw_tx, events) = mpsc::sync_channel(4096);
        let wake = WakeSlot::new();
        let tx = EventTx { tx: raw_tx, wake: wake.clone() };
        // Unbounded: every queued edit must reach the worker in order (a
        // dropped one leaves the server half-edited); the worker paces them.
        let (commands, command_rx) = mpsc::channel();
        let latest_camera = Arc::new(Mutex::new(None));
        let worker_camera = latest_camera.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = cancel.clone();
        let next_id = Arc::new(AtomicU64::new(0));
        let worker_id = next_id.clone();
        let rtt_ms = Arc::new(std::sync::atomic::AtomicU32::new(u32::MAX));
        let worker_rtt = rtt_ms.clone();
        let last_rx_wall_ms = Arc::new(AtomicU64::new(0));
        let worker_last_rx = last_rx_wall_ms.clone();
        let transport_closed = Arc::new(AtomicBool::new(false));
        let worker_closed = transport_closed.clone();
        let pending_edits = Arc::new(AtomicUsize::new(0));
        let worker_pending_edits = pending_edits.clone();
        let pending_bytes = Arc::new(AtomicUsize::new(0));
        let worker_pending_bytes = pending_bytes.clone();
        std::thread::Builder::new()
            .name("rustudio-team-create".into())
            .spawn(move || {
                log::info!("Team Create join started (place={place}, universe={universe})");
                let result = prepare_and_run(
                    universe,
                    place,
                    account,
                    fallback_cookie,
                    build_in_background,
                    &tx,
                    worker_cancel.clone(),
                    command_rx,
                    worker_camera,
                    worker_id,
                    worker_rtt,
                    worker_last_rx,
                    worker_closed.clone(),
                    worker_pending_edits,
                    worker_pending_bytes,
                );
                if let Err(error) = result {
                    worker_closed.store(true, Ordering::Release);
                    if !worker_cancel.load(Ordering::Acquire) {
                        // Errors created by this module contain fixed context,
                        // never response bodies or secret-bearing packet bytes.
                        log::error!("Team Create worker failed (place={place}): {error}");
                        let _ = tx.send(LiveEvent::Error(error.to_string()));
                    }
                }
            })
            .map_err(|_| NetError::Other("Could not start Team Create worker".into()))?;
        Ok(Self {
            events,
            cancel,
            commands,
            latest_camera,
            wake,
            next_id,
            rtt_ms,
            last_rx_wall_ms,
            transport_closed,
            read_only: Arc::new(AtomicBool::new(false)),
            pending_edits,
            pending_bytes,
        })
    }
    #[cfg(target_arch = "wasm32")]
    pub fn connect_as(universe: u64, place: u64, account: Option<u64>) -> Result<Self> {
        crate::live_web::connect_web(universe, place, account)
    }

    /// Last measured round-trip ping time in milliseconds, if known.
    pub fn rtt_ms(&self) -> Option<u32> {
        let v = self.rtt_ms.load(Ordering::Relaxed);
        (v != u32::MAX).then_some(v)
    }

    /// Wall-clock duration elapsed since the last packet/frame arrived from the
    /// Team Create server, or `None` before the first server packet arrives.
    /// Uses wall-clock time so deep mobile CPU sleep is still counted accurately.
    pub fn time_since_last_rx(&self) -> Option<Duration> {
        let last = self.last_rx_wall_ms.load(Ordering::Relaxed);
        if last == 0 {
            return None;
        }
        let now = now_wall_ms();
        Some(Duration::from_millis(now.saturating_sub(last)))
    }

    /// True once the underlying transport closed or errored out.
    pub fn is_transport_closed(&self) -> bool {
        self.transport_closed.load(Ordering::Acquire)
    }

    /// Number of queued outgoing edits waiting in the network worker channel.
    pub fn pending_edits(&self) -> usize {
        self.pending_edits.load(Ordering::Relaxed)
    }

    /// Approximate queued outgoing payload bytes waiting in the network worker channel.
    pub fn pending_bytes(&self) -> usize {
        self.pending_bytes.load(Ordering::Relaxed)
    }

    /// Enables or disables protocol-level Read-Only (Safe) mode on this session.
    /// While enabled, every outgoing instance, property, terrain, script,
    /// annotation, and cloud-save mutation is rejected before it can enter the
    /// transport queue.
    pub fn set_read_only(&self, read_only: bool) {
        self.read_only.store(read_only, Ordering::Release);
    }

    /// True when this Team Create session blocks all outgoing mutations.
    pub fn is_read_only(&self) -> bool {
        self.read_only.load(Ordering::Acquire)
    }

    fn is_read_only_safe(edit: &LiveEdit) -> bool {
        match edit {
            LiveEdit::Property { class, name, .. } => {
                class == "Player"
                    && matches!(
                        name.as_str(),
                        "CloudEditCameraCoordinateFrame" | "CloudEditPlayerActive"
                    )
            }
            LiveEdit::Event { class, name, .. } => matches!(
                (class.as_str(), name.as_str()),
                ("Player", "CloudEditSelectionChanged")
                    | ("VersionControlService", "RequestAllEditorsSignal")
                    | (
                        "AnnotationsService",
                        "ServerLoadAnnotations"
                            | "ServerLoadAnnotationReplies"
                            | "ServerLoadResolvedAnnotations"
                    )
                    | (
                        "CollaboratorsService",
                        "CollaboratorStatusUpdateRequestedSignal"
                    )
            ),
            LiveEdit::Create { .. }
            | LiveEdit::Delete(_)
            | LiveEdit::ChangeAttribute { .. }
            | LiveEdit::Reparent { .. }
            | LiveEdit::Terrain { .. } => false,
        }
    }
    /// Registers a wakeup callback invoked whenever a `LiveEvent` is pushed to `events`.
    pub fn set_wake(&self, wake: impl Fn() + Send + Sync + 'static) {
        self.wake.set(Arc::new(wake));
    }

    /// Stages the local editor's latest `Player.CloudEditCameraCoordinateFrame`
    /// for transmission on the next 60 Hz `DataSender` tick, coalescing any
    /// superseded camera pose from the same tick (matching Studio's `RunService`
    /// heartbeat + `Network::Replicator` property coalescing). Always allowed in
    /// Read-Only mode.
    pub fn set_camera_cframe(&self, player_id: u64, value: PropValue) {
        if let Ok(mut slot) = self.latest_camera.lock() {
            *slot = Some((player_id, value));
        }
    }

    pub fn send_property(
        &self,
        id: u64,
        class: String,
        name: String,
        value: PropValue,
    ) -> Result<()> {
        self.send_edit(LiveEdit::Property {
            id,
            class,
            name,
            value,
        })
    }
    pub fn send_event(&self, id: u64, class: String, name: String, args: Vec<PropValue>) -> Result<()> {
        self.send_edit(LiveEdit::Event {id,class,name,args})
    }
    pub fn allocate_id(&self) -> Result<u64> {
        if self.is_read_only() {
            return Err(NetError::Other("Team Create session is in Read-Only mode".into()));
        }
        self.next_id
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |id| {
                (id != 0 && id as u32 != u32::MAX).then_some(id + 1)
            })
            .map_err(|_| NetError::Other("Team Create instance namespace is unavailable".into()))
    }
    fn send_edit(&self, edit: LiveEdit) -> Result<()> {
        if self.is_read_only() && !Self::is_read_only_safe(&edit) {
            return Err(NetError::Other("Team Create session is in Read-Only mode".into()));
        }
        let est = edit.estimated_bytes();
        self.pending_edits.fetch_add(1, Ordering::Relaxed);
        self.pending_bytes.fetch_add(est, Ordering::Relaxed);
        if self.commands.send(edit).is_err() {
            let _ = self.pending_edits.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                Some(n.saturating_sub(1))
            });
            let _ = self.pending_bytes.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                Some(n.saturating_sub(est))
            });
            return Err(NetError::Other("Team Create edit queue is unavailable".into()));
        }
        Ok(())
    }
    pub fn send_create(
        &self,
        id: u64,
        class: String,
        parent: u64,
        props: Vec<(String, PropValue)>,
    ) -> Result<()> {
        self.send_edit(LiveEdit::Create {
            id,
            class,
            parent,
            props,
        })
    }
    pub fn send_delete(&self, id: u64) -> Result<()> {
        self.send_edit(LiveEdit::Delete(id))
    }
    pub fn send_change_attribute(&self, id: u64, name: String, value_bytes: Vec<u8>) -> Result<()> {
        self.send_edit(LiveEdit::ChangeAttribute {
            id,
            name,
            value_bytes,
        })
    }
    pub fn send_reparent(&self, id: u64, parent: u64) -> Result<()> {
        self.send_edit(LiveEdit::Reparent { id, parent })
    }

    pub fn send_terrain(&self, id: u64, chunks: Vec<crate::replicator::TerrainChunk>) -> Result<()> {
        if chunks.is_empty() {
            return Ok(());
        }
        self.send_edit(LiveEdit::Terrain { id, chunks })
    }
}

impl Drop for LiveSession {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }
}

pub(crate) fn templates() -> (ProtocolSyncTemplate, TicketTemplate) {
    (
        ProtocolSyncTemplate {
            head: include_bytes!("templates/studio_0751_sync_head.bin").to_vec(),
            tail: include_bytes!("templates/studio_0751_sync_tail.bin").to_vec(),
        },
        TicketTemplate {
            middle: include_bytes!("templates/studio_0751_ticket_middle.bin").to_vec(),
            tail: include_bytes!("templates/studio_0751_ticket_tail.bin").to_vec(),
        },
    )
}

/// Maximum automatic retries when an RCC server transiently resets the opening
/// handshake with `0x101` (`DisconnectBadhash`, QUIC app error `1099511628033`)
/// before sending any schema/place data. A fresh matchmaker join + `0x92` nonce
/// is requested for each retry; if `0x101` persists past this cap, the error is
/// surfaced normally so a genuine protocol-retirement failure never loops.
#[cfg(not(target_arch = "wasm32"))]
const MAX_BADHASH_JOIN_RETRIES: u32 = 2;

/// Roblox's QUIC application error code for `DisconnectBadhash` (`0x100_0000_0101`).
const DISCONNECT_BADHASH_CODE: u64 = 0x101;
const DISCONNECT_BADHASH_QUIC_ERROR: &str = "1099511628033";

/// True when a pre-schema handshake disconnect carries Roblox's `0x101`
/// (`DisconnectBadhash`) code either via the control notice or QUIC stream reset.
pub(crate) fn is_badhash_disconnect(control_reason: u64, message: &str) -> bool {
    control_reason == DISCONNECT_BADHASH_CODE
        || message.contains(DISCONNECT_BADHASH_QUIC_ERROR)
        || message.contains("error 257")
}

#[cfg(not(target_arch = "wasm32"))]
enum RunOutcome {
    Finished,
    BadhashHandshakeRejected,
}

#[cfg(not(target_arch = "wasm32"))]
fn sleep_cancellable(duration: Duration, cancel: &AtomicBool) -> bool {
    let start = Instant::now();
    while start.elapsed() < duration {
        if cancel.load(Ordering::Acquire) {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    !cancel.load(Ordering::Acquire)
}

#[cfg(not(target_arch = "wasm32"))]
#[allow(clippy::too_many_arguments)]
fn prepare_and_run(
    universe: u64,
    place: u64,
    account: Option<u64>,
    fallback_cookie: Option<rustudio_account::Cookie>,
    build_in_background: bool,
    tx: &EventTx,
    cancel: Arc<AtomicBool>,
    mut commands: mpsc::Receiver<LiveEdit>,
    latest_camera: Arc<Mutex<Option<(u64, PropValue)>>>,
    next_id: Arc<AtomicU64>,
    rtt_ms: Arc<std::sync::atomic::AtomicU32>,
    last_rx_wall_ms: Arc<AtomicU64>,
    transport_closed: Arc<AtomicBool>,
    pending_edits: Arc<AtomicUsize>,
    pending_bytes: Arc<AtomicUsize>,
) -> Result<()> {
    if cancel.load(Ordering::Acquire) {
        return Ok(());
    }
    let _ = tx.send(LiveEvent::Stage(JoinStage::SignIn));
    let cookie = match account {
        Some(id) => rustudio_account::session::account_cookie(id)
            .or(fallback_cookie)
            .ok_or_else(|| NetError::Other(format!("No saved sign-in for account {id}")))?,
        // The same sign-in the editor uses (Client::open): the cookie file is
        // read too unless the person signed out (it is the only copy where no
        // keyring exists).
        None => match fallback_cookie {
            Some(cookie) => cookie,
            None => rustudio_account::session::load_cookie(
                !rustudio_account::AccountConfig::load().map(|c| c.signed_out).unwrap_or(false),
            )
                .map_err(|_| NetError::Other("Could not load your Roblox sign-in".into()))?
                .ok_or_else(|| NetError::Other("Sign in to Roblox before joining Team Create".into()))?
                .0,
        },
    };
    let session = rustudio_account::Session::validate(cookie)
        .map_err(|_| NetError::Other("Your Roblox sign-in could not be validated".into()))?;
    if let Some(expected_id) = account {
        if session.profile.id != expected_id {
            return Err(NetError::Other(format!(
                "Signed-in session resolved to account {} instead of expected account {expected_id}",
                session.profile.id
            )));
        }
    }
    log::info!(
        "Team Create signed in as @{} ({}) for place {place}",
        session.profile.name,
        session.profile.id
    );
    if cancel.load(Ordering::Acquire) {
        return Ok(());
    }
    let _ = tx.send(LiveEvent::Identity(session.profile.id));
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| NetError::Other("Could not start Team Create network runtime".into()))?;

    for badhash_attempt in 0..=MAX_BADHASH_JOIN_RETRIES {
        if cancel.load(Ordering::Acquire) {
            return Ok(());
        }
        if badhash_attempt == 0 {
            let _ = tx.send(LiveEvent::Stage(JoinStage::Matchmaking));
        } else {
            let backoff = Duration::from_millis(if badhash_attempt == 1 { 400 } else { 1000 });
            log::warn!(
                "Team Create handshake hit transient DisconnectBadhash (0x101) (place={place}, retry {badhash_attempt}/{MAX_BADHASH_JOIN_RETRIES}); retrying with fresh ticket in {}ms",
                backoff.as_millis()
            );
            let _ = tx.send(LiveEvent::Waiting(
                badhash_attempt + 1,
                "Retrying Team Create handshake…".into(),
            ));
            if !sleep_cancellable(backoff, &cancel) {
                return Ok(());
            }
        }
        let joined = match Matchmaker::new(&session).join_with_progress_cancel(
            universe,
            place,
            LiveJoinConsent::user_requested_live_join(),
            PollBudget::default(),
            &cancel,
            &mut |attempt, message| {
                if attempt > 1 {
                    let _ = tx.send(LiveEvent::Waiting(attempt, message.to_string()));
                }
            },
        ) {
            Ok(joined) => joined,
            Err(_) if cancel.load(Ordering::Acquire) => return Ok(()),
            Err(error) => {
                return Err(match error {
                    NetError::Http { status, .. } => {
                        NetError::Other(format!("Team Create request returned HTTP {status}"))
                    }
                    NetError::CannotCollaborate(reason) => NetError::Other(reason),
                    NetError::MatchmakerTimeout(detail) => NetError::MatchmakerTimeout(detail),
                    NetError::Other(reason) if reason.starts_with("matchmaker status ") => {
                        NetError::Other(reason)
                    }
                    other => {
                        log::warn!("Team Create matchmaker failed (place={place}): {other}");
                        NetError::Other("Roblox could not prepare this Team Create session".into())
                    }
                });
            }
        };
        if cancel.load(Ordering::Acquire) {
            return Ok(());
        }
        // Which server instance this is: a place left by its last editor saves
        // and shuts down, and the next join may land on a new server loaded from
        // that save (edits of the last moments can be missing there for a while).
        log::info!(
            "Team Create server for place {place}: job {}",
            joined.join.game_id.as_deref().unwrap_or("unknown")
        );
        let raw: serde_json::Value = serde_json::from_str(joined.raw.expose())
            .map_err(|_| NetError::Other("Roblox returned invalid join information".into()))?;
        let targets = QuicTarget::candidates_from_join(&joined.join)
            .map_err(|_| NetError::Other("Roblox returned unsupported transport information".into()))?;
        let (sync, ticket) = templates();
        let opening = vec![
            Hello::from_client_ticket(joined.join.client_ticket.expose())
                .and_then(|hello| hello.encode())
                .map_err(|_| NetError::Other("Roblox returned an unsupported session ticket".into()))?,
            handshake::shared_string_cache_message(&[])?,
            handshake::protocol_sync(&sync, &raw),
            handshake::fresh_place_verification()?,
            handshake::submit_ticket(&ticket, &joined.join, &raw),
            vec![0x8f, 0],
        ];
        let allow_badhash_retry = badhash_attempt < MAX_BADHASH_JOIN_RETRIES;
        let outcome = runtime
            .block_on(run(
                place,
                targets,
                opening,
                build_in_background,
                allow_badhash_retry,
                tx.clone(),
                cancel.clone(),
                &mut commands,
                latest_camera.clone(),
                next_id.clone(),
                rtt_ms.clone(),
                last_rx_wall_ms.clone(),
                transport_closed.clone(),
                pending_edits.clone(),
                pending_bytes.clone(),
                session.profile.id,
            ))
            .map_err(|_| NetError::Other("The Team Create network session failed".into()))?;
        match outcome {
            RunOutcome::Finished => return Ok(()),
            RunOutcome::BadhashHandshakeRejected => {
                last_rx_wall_ms.store(0, Ordering::Relaxed);
                continue;
            }
        }
    }
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) enum BuilderMsg {
    Ops(Vec<RepOp>),
    Finish(mpsc::SyncSender<()>),
}

#[derive(Default)]
pub(crate) struct InitialState {
    pub(crate) streaming: bool,
    pub(crate) local_user: u64,
    pub(crate) local_player: Option<u64>,
    pub(crate) schema: bool,
    pub(crate) marker: bool,
    pub(crate) instances: bool,
    pub(crate) initial_data_complete: bool,
    pub(crate) streamed_since_quota: usize,
    pub(crate) last_batch: Option<Instant>,
    pub(crate) delivering: bool,
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) builder: Option<mpsc::Sender<BuilderMsg>>,
}

impl InitialState {
    pub(crate) fn can_finish(&self, now: Instant) -> bool {
        self.schema
            && self.marker
            && self.instances
            && self.initial_data_complete
            && !self.delivering
            && self.last_batch.is_some_and(|at| now.duration_since(at) >= QUIET_PERIOD)
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn emit_blocking(tx: &EventTx, cancel: &AtomicBool, mut event: LiveEvent) -> bool {
    loop {
        if cancel.load(Ordering::Acquire) {
            return false;
        }
        match tx.try_send(event) {
            Ok(()) => return true,
            Err(mpsc::TrySendError::Disconnected(_)) => return false,
            Err(mpsc::TrySendError::Full(value)) => event = value,
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn spawn_initial_builder(
    tx: EventTx,
    cancel: Arc<AtomicBool>,
) -> mpsc::Sender<BuilderMsg> {
    let (btx, brx) = mpsc::channel::<BuilderMsg>();
    let _ = std::thread::Builder::new()
        .name("rustudio-tc-builder".into())
        .spawn(move || {
            let mut model = crate::model::LiveModel::new();
            let mut terrain: Vec<(u64, Vec<crate::replicator::TerrainChunk>)> = Vec::new();
            let mut selections: rustc_hash::FxHashMap<u64, Vec<u64>> = Default::default();
            let mut batches: usize = 0;
            let mut last_progress = Instant::now();
            while let Ok(msg) = brx.recv() {
                match msg {
                    BuilderMsg::Ops(ops) => {
                        if cancel.load(Ordering::Acquire) {
                            return;
                        }
                        batches += (ops.len() + BATCH_SIZE - 1) / BATCH_SIZE;
                        for op in ops {
                            match op {
                                RepOp::Terrain { id, chunks } => {
                                    terrain.push((id, chunks));
                                }
                                RepOp::Event { id, name, args }
                                    if name == "Player.CloudEditSelectionChanged" =>
                                {
                                    if let Some(PropValue::Array(values)) = args.first() {
                                        let sel = values
                                            .iter()
                                            .filter_map(|v| match v {
                                                PropValue::Ref(Some(r)) => Some(*r),
                                                _ => None,
                                            })
                                            .take(512)
                                            .collect();
                                        selections.insert(id, sel);
                                    }
                                }
                                other => {
                                    model.apply_prepared(crate::model::prepare(other));
                                }
                            }
                        }
                        if last_progress.elapsed() >= Duration::from_millis(40) {
                            let _ = tx.try_send(LiveEvent::InitialProgress {
                                instances: model.instance_count(),
                                batches,
                            });
                            last_progress = Instant::now();
                        }
                    }
                    BuilderMsg::Finish(done_tx) => {
                        if cancel.load(Ordering::Acquire) {
                            return;
                        }
                        let _ = tx.try_send(LiveEvent::InitialProgress {
                            instances: model.instance_count(),
                            batches,
                        });
                        if model.dom_mut().share_properties() >= 10_000 {
                            rustudio_core::heap::trim();
                        }
                        let init = InitialLiveData {
                            model,
                            terrain,
                            selections: selections.into_iter().collect(),
                        };
                        if !emit_blocking(&tx, &cancel, LiveEvent::InitialModel(Box::new(init))) {
                            return;
                        }
                        if !emit_blocking(&tx, &cancel, LiveEvent::Ready) {
                            return;
                        }
                        let _ = done_tx.send(());
                        return;
                    }
                }
            }
        });
    btx
}

#[cfg(not(target_arch = "wasm32"))]
async fn emit(tx: &EventTx, cancel: &AtomicBool, mut event: LiveEvent) -> bool {
    loop {
        if cancel.load(Ordering::Acquire) {
            return false;
        }
        match tx.try_send(event) {
            Ok(()) => return true,
            Err(mpsc::TrySendError::Disconnected(_)) => return false,
            Err(mpsc::TrySendError::Full(value)) => event = value,
        }
        // Yield briefly so QUIC keeps servicing ACKs while the UI catches up.
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
}

/// Buffered reader for length-prefixed RTCIO frames over a QUIC `RecvStream`.
/// Pulling 64 KiB chunks eliminates per-frame `read_exact` overhead and lets
/// `receive_lane` coalesce bursty micro-frames (1–2 instances each) into full
/// `BATCH_SIZE` batches without adding any idle latency.
#[cfg(not(target_arch = "wasm32"))]
struct FrameReader {
    buf: Vec<u8>,
    pos: usize,
}

#[cfg(not(target_arch = "wasm32"))]
impl FrameReader {
    fn new() -> Self {
        Self {
            buf: Vec::with_capacity(64 * 1024),
            pos: 0,
        }
    }

    fn buffered(&self) -> usize {
        self.buf.len() - self.pos
    }

    fn compact_if_needed(&mut self) {
        if self.pos == self.buf.len() {
            self.buf.clear();
            self.pos = 0;
        } else if self.pos >= 64 * 1024 {
            self.buf.drain(..self.pos);
            self.pos = 0;
        }
    }

    /// Returns `true` when at least one complete frame is already buffered in memory.
    fn has_complete_frame(&self) -> bool {
        if self.buffered() < 4 {
            return false;
        }
        let word = u32::from_be_bytes([
            self.buf[self.pos],
            self.buf[self.pos + 1],
            self.buf[self.pos + 2],
            self.buf[self.pos + 3],
        ]);
        let size = (word & 0x7fff_ffff) as usize;
        if word & 0x8000_0000 == 0 || size > MAX_FRAME_SIZE {
            return true; // Let `next_frame` return the framing error.
        }
        self.buffered() >= 4 + size
    }

    fn pop_buffered_frame(&mut self) -> Option<Result<Vec<u8>>> {
        if self.buffered() < 4 {
            return None;
        }
        let word = u32::from_be_bytes([
            self.buf[self.pos],
            self.buf[self.pos + 1],
            self.buf[self.pos + 2],
            self.buf[self.pos + 3],
        ]);
        let size = (word & 0x7fff_ffff) as usize;
        if word & 0x8000_0000 == 0 || size > MAX_FRAME_SIZE {
            return Some(Err(NetError::Other(
                "The server sent an unsupported replication frame".into(),
            )));
        }
        if self.buffered() < 4 + size {
            return None;
        }
        let start = self.pos + 4;
        let end = start + size;
        let frame = self.buf[start..end].to_vec();
        self.pos = end;
        self.compact_if_needed();
        Some(Ok(frame))
    }

    async fn next_frame(&mut self, stream: &mut quinn::RecvStream) -> Result<Vec<u8>> {
        let mut scratch = [0u8; 64 * 1024];
        loop {
            if let Some(res) = self.pop_buffered_frame() {
                return res;
            }
            if self.pos > 0 && self.buffered() > 0 && self.pos >= 32 * 1024 {
                self.buf.drain(..self.pos);
                self.pos = 0;
            }
            match stream.read(&mut scratch).await {
                Ok(Some(n)) => {
                    self.buf.extend_from_slice(&scratch[..n]);
                }
                Ok(None) => {
                    return Err(NetError::Other(if self.buffered() > 0 {
                        "The replication stream ended during a frame".into()
                    } else {
                        "The replication stream ended: stream finished".into()
                    }));
                }
                Err(e) => {
                    return Err(NetError::Other(format!("The replication stream ended: {e}")));
                }
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
enum ProtocolReply {
    PingBack(crate::replicator::PingData),
    LargeReplicatorAck { channel_id: u8, frame_id: u32 },
    Marker(u32),
}

#[cfg(not(target_arch = "wasm32"))]
#[allow(clippy::too_many_arguments)]
async fn receive_lane(
    place: u64,
    mut stream: quinn::RecvStream,
    tx: EventTx,
    cancel: Arc<AtomicBool>,
    seen_sync: Arc<AtomicBool>,
    initial: Arc<Mutex<InitialState>>,
    ready_done: Arc<AtomicBool>,
    lane_ended: Arc<AtomicBool>,
    shared_schema: Arc<Mutex<Option<Schema>>>,
    shared_sent: Arc<Mutex<crate::writer::SharedSent>>,
    shared_received: Arc<Mutex<crate::writer::SharedReceived>>,
    control_reason: Arc<AtomicU64>,
    allow_badhash_retry: bool,
    badhash_rejected: Arc<AtomicBool>,
    next_id: Arc<AtomicU64>,
    reply_tx: tokio::sync::mpsc::UnboundedSender<ProtocolReply>,
    last_rx_wall_ms: Arc<AtomicU64>,
    transport_closed: Arc<AtomicBool>,
) {
    let Some((channel, tag)) = rtcio::read_header(&mut stream).await else {
        return;
    };
    let primary = channel == CH_REPLICATION && tag == lane_tag(1);
    let large_rep_rx = channel == CH_REPLICATION && tag == lane_tag(12);
    let rep_ctrl = channel == CH_REPLICATION && tag == TAG_CTRL;
    let mut decoder = Decoder::new();
    decoder.set_sent_shared(shared_sent);
    decoder.set_received_shared(shared_received);
    let mut reader = FrameReader::new();
    let mut pending: Vec<RepOp> = Vec::with_capacity(BATCH_SIZE);
    let mut schema_frame = Vec::new();
    let mut warned_terrain = false;
    let mut capture = if primary {
        std::env::var("RUSTUDIO_TC_STREAM_OUT")
            .ok()
            .and_then(|path| {
                use std::io::Write;
                let mut options = std::fs::OpenOptions::new();
                options.write(true).create(true).truncate(true);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::OpenOptionsExt;
                    options.mode(0o600);
                }
                let mut f = options.open(path).ok()?;
                f.write_all(&[6, 1, 4, 0, 0, 0, 1]).ok()?;
                Some(f)
            })
    } else {
        None
    };
    // RUSTUDIO_TC_LANES_OUT=DIR: every other lane's frames too, one file per
    // channel and lane (same format), for offline decoding.
    let mut lane_capture = if primary {
        None
    } else {
        std::env::var("RUSTUDIO_TC_LANES_OUT").ok().and_then(|dir| {
            use std::io::Write;
            let name = format!("ch{channel}-{}.stream", tag.iter().map(|b| format!("{b:02x}")).collect::<String>());
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create(true).truncate(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            let mut f = options.open(std::path::Path::new(&dir).join(name)).ok()?;
            f.write_all(&[6, 1, channel, tag[0], tag[1], tag[2], tag[3]]).ok()?;
            Some(f)
        })
    };
    loop {
        let frame = match reader.next_frame(&mut stream).await {
            Ok(frame) => frame,
            Err(error) => {
                if primary {
                    let mut msg = error.to_string();
                    let ctrl = control_reason.load(Ordering::Acquire);
                    if allow_badhash_retry
                        && !initial.lock().unwrap().schema
                        && is_badhash_disconnect(ctrl, &msg)
                    {
                        badhash_rejected.store(true, Ordering::Release);
                        lane_ended.store(true, Ordering::Release);
                        return;
                    }
                    transport_closed.store(true, Ordering::Release);
                    if !pending.is_empty() {
                        let _ = emit(&tx, &cancel, LiveEvent::Batch(std::mem::take(&mut pending))).await;
                    }
                    if ctrl != 0 && !msg.contains("error ") {
                        let name = rtcio::disconnect_reason_name(ctrl).unwrap_or("Disconnect");
                        msg = format!("{msg} ({name}: error {ctrl})");
                    }
                    emit(&tx, &cancel, LiveEvent::Disconnected(msg)).await;
                    lane_ended.store(true, Ordering::Release);
                }
                return;
            }
        };
        last_rx_wall_ms.store(now_wall_ms(), Ordering::Relaxed);
        if cancel.load(Ordering::Acquire) {
            return;
        }
        if let Some(file) = lane_capture.as_mut() {
            use std::io::Write;
            let _ = file.write_all(&rtcio::frame(&frame));
        }
        if frame.is_empty() {
            continue;
        }
        if !primary {
            if large_rep_rx {
                let frame = if frame[0] == packet_id::COMPRESSED {
                    match crate::replicator::decompress_packet(&frame[1..]) {
                        Ok(inner) if !inner.is_empty() => inner,
                        Ok(_) => continue,
                        Err(error) => {
                            log::warn!(
                                "Team Create lane 12 compressed packet error (place={place}, bytes={}): {error:?}",
                                frame.len()
                            );
                            continue;
                        }
                    }
                } else {
                    frame
                };
                if let Some((channel_id, frame_id)) =
                    crate::replicator::decode_large_replicator_frame_end(frame[0], &frame[1..])
                {
                    let _ = reply_tx.send(ProtocolReply::LargeReplicatorAck { channel_id, frame_id });
                }
                if matches!(frame[0], packet_id::SOLID_MESH | packet_id::LARGE_REPLICATOR_PULL) {
                    let prev_errors = decoder.errors.len();
                    let ops = decoder.decode_frame(frame[0], &frame[1..]);
                    if decoder.errors.len() != prev_errors {
                        if let Some(error) = decoder.errors.last() {
                            log::warn!(
                                "Team Create lane 12 LargeReplicator decode warning (place={place}): {error}"
                            );
                        }
                        decoder.errors.truncate(prev_errors);
                    }
                    if !ops.is_empty() {
                        let remaining = {
                            let state = initial.lock().unwrap();
                            if let Some(btx) = state.builder.as_ref() {
                                let _ = btx.send(BuilderMsg::Ops(ops));
                                None
                            } else {
                                Some(ops)
                            }
                        };
                        if let Some(ops) = remaining {
                            while !ready_done.load(Ordering::Acquire) {
                                if cancel.load(Ordering::Acquire) {
                                    return;
                                }
                                tokio::time::sleep(Duration::from_millis(2)).await;
                            }
                            if !emit(&tx, &cancel, LiveEvent::Batch(ops)).await {
                                return;
                            }
                        }
                    }
                }
            } else if rep_ctrl {
                if let Some(notice) = rtcio::decode_control_notice(&frame) {
                    if notice.reason != 0 {
                        control_reason.store(notice.reason, Ordering::Release);
                    }
                    let name = rtcio::disconnect_reason_name(notice.reason).unwrap_or("Unknown");
                    log::warn!(
                        "Team Create control stream notice (place={place}, kind={}, channel={}, reason={name} ({:#x} / {}))",
                        notice.kind,
                        notice.channel,
                        notice.reason,
                        notice.reason
                    );
                } else if frame[0] == 0x01 {
                    let hex: String = frame.iter().take(24).map(|b| format!("{b:02x}")).collect();
                    log::warn!(
                        "Team Create control stream notice (place={place}, len={}, head={hex})",
                        frame.len()
                    );
                }
            } else if channel == CH_REPLICATION && !rep_ctrl {
                log::debug!(
                    "Team Create non-primary replication lane frame (place={place}, lane={tag:02x?}, packet={:#04x}, bytes={})",
                    frame[0],
                    frame.len()
                );
            }
            continue;
        }
        if let Some(file) = capture.as_mut() {
            use std::io::Write;
            let _ = file.write_all(&rtcio::frame(&frame));
        }
        let frame = if frame[0] == packet_id::COMPRESSED {
            match crate::replicator::decompress_packet(&frame[1..]) {
                Ok(inner) => inner,
                Err(error) => {
                    log::error!(
                        "Team Create compressed packet error (place={place}, channel={channel}, lane={tag:02x?}, bytes={}): {error:?}",
                        frame.len()
                    );
                    transport_closed.store(true, Ordering::Release);
                    emit(
                        &tx,
                        &cancel,
                        LiveEvent::Error(
                            "Some live place data could not be decoded; the session was stopped".into(),
                        ),
                    )
                    .await;
                    lane_ended.store(true, Ordering::Release);
                    return;
                }
            }
        } else {
            frame
        };
        if let Some((channel_id, frame_id)) =
            crate::replicator::decode_large_replicator_frame_end(frame[0], &frame[1..])
        {
            let _ = reply_tx.send(ProtocolReply::LargeReplicatorAck { channel_id, frame_id });
        }
        if let Some(marker_id) = crate::replicator::decode_marker_request(frame[0], &frame[1..]) {
            let _ = reply_tx.send(ProtocolReply::Marker(marker_id));
        }
        if frame[0] == packet_id::SET_GLOBALS {
            initial.lock().unwrap().streaming = frame.get(1) == Some(&1);
            match crate::replicator::assigned_peer_scope(&frame[1..]) {
                Ok(scope) => {
                    next_id.store((u64::from(scope) << 32) | 1, Ordering::Release);
                }
                Err(_) => {
                    emit(
                        &tx,
                        &cancel,
                        LiveEvent::Notice(
                            "Instance creation is unavailable for this server configuration".into(),
                        ),
                    )
                    .await;
                }
            }
        }
        if frame[0] == packet_id::PROTOCOL_SYNC {
            seen_sync.store(true, Ordering::Release);
        }
        initial.lock().unwrap().delivering = true;
        if frame[0] == packet_id::NEW_SCHEMA {
            schema_frame = frame.clone();
        }
        let errors = decoder.errors.len();
        let ops = decoder.decode_frame(frame[0], &frame[1..]);
        if !decoder.skipped.is_empty() {
            let kinds: Vec<String> = decoder.skipped.drain(..).map(|k| format!("{k:#04x}")).collect();
            let saved = save_unknown_frame(&schema_frame, &frame, &kinds.join("-"));
            log::warn!(
                "Team Create skipped unknown item {} (place={place}, packet={:#04x}, bytes={}){}",
                kinds.join(", "),
                frame[0],
                frame.len(),
                saved.as_ref().map(|p| format!(", saved to {}", p.display())).unwrap_or_default()
            );
            emit(
                &tx,
                &cancel,
                LiveEvent::Notice(format!(
                    "skipped a live update rustudio can't read yet (item {}); the session continues, but a change from a collaborator may be missing",
                    kinds.join(", ")
                )),
            )
            .await;
        }
        if decoder.errors.len() != errors {
            if frame[0] == packet_id::TERRAIN {
                if !pending.is_empty() && !reader.has_complete_frame() {
                    let _ = emit(
                        &tx,
                        &cancel,
                        LiveEvent::Batch(std::mem::replace(&mut pending, Vec::with_capacity(BATCH_SIZE))),
                    )
                    .await;
                }
                initial.lock().unwrap().delivering = !pending.is_empty();
                if !warned_terrain {
                    let error = decoder.errors.last().unwrap();
                    log::warn!("Team Create skipped an unreadable terrain packet (place={place}): {error}");
                    warned_terrain = true;
                }
                decoder.errors.truncate(errors);
                continue;
            }
            let unknown_value = frame[0] != packet_id::NEW_SCHEMA
                && decoder
                    .errors
                    .get(errors..)
                    .is_some_and(|es| !es.is_empty() && es.iter().all(|e| e.contains("value type ") || e.contains("content kind ")));
            if unknown_value {
                let err_text = decoder.errors.last().cloned().unwrap_or_default();
                let saved = save_unknown_frame(&schema_frame, &frame, "unknown-value");
                log::warn!(
                    "Team Create skipped frame with unsupported value type (place={place}, packet={:#04x}, bytes={}): {err_text}{}",
                    frame[0],
                    frame.len(),
                    saved.as_ref().map(|p| format!(", saved to {}", p.display())).unwrap_or_default()
                );
                emit(
                    &tx,
                    &cancel,
                    LiveEvent::Notice(format!(
                        "skipped a live update with an unsupported property type ({err_text}); the session continues, but a change from a collaborator may be missing"
                    )),
                )
                .await;
                decoder.errors.truncate(errors);
                if !pending.is_empty() && !reader.has_complete_frame() {
                    let _ = emit(
                        &tx,
                        &cancel,
                        LiveEvent::Batch(std::mem::replace(&mut pending, Vec::with_capacity(BATCH_SIZE))),
                    )
                    .await;
                }
                initial.lock().unwrap().delivering = !pending.is_empty();
                continue;
            }
            if let Some(error) = decoder.errors.last() {
                eprintln!("Team Create decode error: {error}");
                log::error!(
                    "Team Create decode error (place={place}, channel={channel}, lane={tag:02x?}, packet={:#04x}, bytes={}): {error}",
                    frame[0],
                    frame.len()
                );
            }
            if let Ok(path) = std::env::var("RUSTUDIO_TC_BAD_FRAME") {
                use std::io::Write;
                let mut options = std::fs::OpenOptions::new();
                options.write(true).create(true).truncate(true);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::OpenOptionsExt;
                    options.mode(0o600);
                }
                if let Ok(mut file) = options.open(path) {
                    let _ = file.write_all(&[6, 1, 4, 0, 0, 0, 1]);
                    let _ = file.write_all(&rtcio::frame(&schema_frame));
                    let _ = file.write_all(&rtcio::frame(&frame));
                }
            }
            transport_closed.store(true, Ordering::Release);
            emit(
                &tx,
                &cancel,
                LiveEvent::Error(
                    "Some live place data could not be decoded; the session was stopped".into(),
                ),
            )
            .await;
            lane_ended.store(true, Ordering::Release);
            return;
        }
        if frame[0] == packet_id::NEW_SCHEMA {
            *shared_schema.lock().unwrap() = decoder.schema.clone();
            if let Some(schema) = decoder.schema.clone() {
                if !emit(&tx, &cancel, LiveEvent::Schema(Arc::new(schema))).await {
                    return;
                }
            }
        }
        for op in &ops {
            if let RepOp::Ping(ping) = op {
                let _ = reply_tx.send(ProtocolReply::PingBack(*ping));
            }
        }
        reserve_seen_ids(&next_id, &ops);
        let new_instances = ops.iter().filter(|op| matches!(op, RepOp::NewInstance { .. })).count();
        let instances = new_instances > 0;
        let remaining_ops = {
            let mut state = initial.lock().unwrap();
            if state.local_player.is_none() {
                state.local_player = ops.iter().find_map(|op| match op {
                    RepOp::NewInstance { id, class, props, .. }
                        if class == "Player" && props.iter().any(|(name, value)| {
                            name == "UserId" && matches!(value, PropValue::Int(user) | PropValue::Int64(user) if *user as u64 == state.local_user)
                        }) => Some(*id),
                    _ => None,
                });
            }
            state.schema |= decoder.schema.is_some();
            state.marker |= frame[0] == packet_id::MARKER;
            if instances || (decoder.initial_data_complete && !state.initial_data_complete) {
                state.last_batch = Some(Instant::now());
            }
            if new_instances > 0 && state.streaming && state.initial_data_complete {
                state.streamed_since_quota = state.streamed_since_quota.saturating_add(new_instances);
            }
            state.instances |= instances;
            state.initial_data_complete = decoder.initial_data_complete;
            if let Some(btx) = state.builder.as_ref() {
                if !ops.is_empty() {
                    let _ = btx.send(BuilderMsg::Ops(ops));
                }
                state.delivering = false;
                None
            } else {
                Some(ops)
            }
        };
        let Some(ops) = remaining_ops else {
            continue;
        };
        while !ready_done.load(Ordering::Acquire) {
            if cancel.load(Ordering::Acquire) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        for op in ops {
            pending.push(op);
            if pending.len() >= BATCH_SIZE {
                if !emit(
                    &tx,
                    &cancel,
                    LiveEvent::Batch(std::mem::replace(
                        &mut pending,
                        Vec::with_capacity(BATCH_SIZE),
                    )),
                )
                .await
                {
                    return;
                }
            }
        }
        // Coalesce bursty micro-frames (often 1–2 instances per QUIC frame) that
        // are already sitting in our 64 KiB read buffer, and flush immediately
        // as soon as the buffer is caught up or a join boundary arrives.
        let flush_now = !pending.is_empty()
            && (!reader.has_complete_frame() || frame[0] == packet_id::MARKER);
        if flush_now
            && !emit(
                &tx,
                &cancel,
                LiveEvent::Batch(std::mem::replace(
                    &mut pending,
                    Vec::with_capacity(BATCH_SIZE),
                )),
            )
            .await
        {
            return;
        }
        initial.lock().unwrap().delivering = !pending.is_empty();
    }
}

/// Keeps this session's next instance referent past every referent in its
/// scope the server has: scopes are a per-server-run counter, and instances
/// a peer made keep their scoped referents in the saved place (Place A holds 765
/// scope-5 instances while its session got scope 8; a game's first
/// session got 5, later ones 13 and 16 alongside 1462 scope-5 instances).
/// A later server run can hand the same scope out again; allocating from
/// index 1 then reused a saved instance's referent, so a new script took
/// LocalMapAssets' referent and its Destroy() was never sent.
pub(crate) fn reserve_seen_ids(next_id: &AtomicU64, ops: &[RepOp]) {
    let scope = next_id.load(Ordering::Acquire) >> 32;
    if scope <= 1 {
        return;
    }
    let highest = ops
        .iter()
        .filter_map(|op| match op {
            RepOp::NewInstance { id, .. } => Some(*id),
            _ => None,
        })
        .filter(|id| id >> 32 == scope && *id as u32 != u32::MAX)
        .max();
    if let Some(id) = highest {
        next_id.fetch_max(id + 1, Ordering::AcqRel);
    }
}

#[cfg(not(target_arch = "wasm32"))]
async fn wait_cancelled(cancel: &AtomicBool) {
    while !cancel.load(Ordering::Acquire) {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[allow(clippy::too_many_arguments)]
async fn run(
    place: u64,
    targets: Vec<QuicTarget>,
    opening: Vec<Vec<u8>>,
    build_in_background: bool,
    allow_badhash_retry: bool,
    tx: EventTx,
    cancel: Arc<AtomicBool>,
    commands: &mut mpsc::Receiver<LiveEdit>,
    latest_camera: Arc<Mutex<Option<(u64, PropValue)>>>,
    next_id: Arc<AtomicU64>,
    rtt_ms: Arc<std::sync::atomic::AtomicU32>,
    last_rx_wall_ms: Arc<AtomicU64>,
    transport_closed: Arc<AtomicBool>,
    pending_edits: Arc<AtomicUsize>,
    pending_bytes: Arc<AtomicUsize>,
    local_user: u64,
) -> Result<RunOutcome> {
    emit(&tx, &cancel, LiveEvent::Stage(JoinStage::Connecting)).await;
    let total = targets.len();
    let mut connected_pair = None;
    for (idx, target) in targets.into_iter().enumerate() {
        if cancel.load(Ordering::Acquire) {
            return Ok(RunOutcome::Finished);
        }
        let per_relay = if total > 1 { Duration::from_secs(5) } else { Duration::from_secs(15) };
        let attempt = tokio::select! {
            res = tokio::time::timeout(per_relay, connect_quic(&target)) => res,
            _ = wait_cancelled(&cancel) => return Ok(RunOutcome::Finished),
        };
        match attempt {
            Ok(Ok(pair)) => {
                connected_pair = Some(pair);
                break;
            }
            Ok(Err(err)) => {
                log::warn!(
                    "Team Create relay {}/{total} ({}) failed: {err}",
                    idx + 1,
                    target.relay
                );
            }
            Err(_) => {
                log::warn!(
                    "Team Create relay {}/{total} ({}) timed out after {}s",
                    idx + 1,
                    target.relay,
                    per_relay.as_secs()
                );
            }
        }
    }
    let (_endpoint, connection, _socket) = connected_pair
        .ok_or_else(|| NetError::Other("Could not connect to the Team Create server".into()))?;
    if cancel.load(Ordering::Acquire) {
        connection.close(0u32.into(), b"cancelled");
        return Ok(RunOutcome::Finished);
    }
    let shared_schema = Arc::new(Mutex::new(None::<Schema>));
    let shared_sent = Arc::new(Mutex::new(crate::writer::SharedSent::default()));
    let shared_received = Arc::new(Mutex::new(crate::writer::SharedReceived::default()));
    let control_reason = Arc::new(AtomicU64::new(0));
    let badhash_rejected = Arc::new(AtomicBool::new(false));
    let seen_sync = Arc::new(AtomicBool::new(false));
    let lane_ended = Arc::new(AtomicBool::new(false));
    let builder = build_in_background.then(|| spawn_initial_builder(tx.clone(), cancel.clone()));
    let ready_done = Arc::new(AtomicBool::new(!build_in_background));
    let initial = Arc::new(Mutex::new(InitialState {
        local_user,
        builder,
        ..InitialState::default()
    }));
    let mut finish_rx: Option<mpsc::Receiver<()>> = None;
    let mut held_lanes = vec![rtcio::open_lane(&connection, CH_REPLICATION, lane_tag(0)).await?];
    let mut replication = rtcio::open_lane(&connection, CH_REPLICATION, lane_tag(1)).await?;
    for seq in [2, 4, 7, 8, 9, 10] {
        held_lanes.push(rtcio::open_lane(&connection, CH_REPLICATION, lane_tag(seq)).await?);
    }
    let mut large_rep_lane = rtcio::open_lane(&connection, CH_REPLICATION, lane_tag(12)).await?;
    held_lanes.push(rtcio::open_lane(&connection, CH_REPLICATION, lane_tag(13)).await?);
    let mut replication_control = rtcio::open_lane(&connection, CH_REPLICATION, TAG_CTRL).await?;
    rtcio::send(&mut replication_control, &[0, 0]).await?;
    for (lane, stream) in [(3u32, 2u32), (5, 4), (6, 6), (11, 8)] {
        let mut msg = vec![2, CH_REPLICATION];
        msg.extend_from_slice(&lane.to_be_bytes());
        msg.extend_from_slice(&stream.to_be_bytes());
        rtcio::send(&mut replication_control, &msg).await?;
    }
    let mut ping_control = rtcio::open_lane(&connection, CH_PING, TAG_CTRL).await?;
    rtcio::send(&mut ping_control, &[0, 0]).await?;
    for (lane, stream) in [(2u32, 10u32), (3, 12)] {
        let mut msg = vec![2, CH_PING];
        msg.extend_from_slice(&lane.to_be_bytes());
        msg.extend_from_slice(&stream.to_be_bytes());
        rtcio::send(&mut ping_control, &msg).await?;
    }
    let mut zero_control = rtcio::open_lane(&connection, CH_CONTROL0, TAG_CTRL).await?;
    rtcio::send(&mut zero_control, &[0, 0]).await?;
    let mut ping = rtcio::open_lane(&connection, CH_PING, lane_tag(1)).await?;
    emit(&tx, &cancel, LiveEvent::Stage(JoinStage::Handshake)).await;
    for message in opening {
        rtcio::send(&mut replication, &message).await?;
    }
    let mut interval = tokio::time::interval(Duration::from_millis(DATA_SENDER_TICK_MS));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut last_ping = Instant::now();
    let mut pacer = BandwidthPacer::studio_default(Instant::now());
    let mut packetizer = crate::writer::ItemPacketizer::default();
    let mut out_packets: Vec<Vec<u8>> = Vec::with_capacity(16);
    let mut control_started = false;
    let mut ready = false;
    let mut sent_stream_request = false;
    let mut rejected_document_edit = false;
    let mut gate = EditGate::with_shared_and_received(shared_sent.clone(), shared_received.clone());
    // The last edits written, logged if the server ends the session, so a
    // reset ("Error while receiving data") can be traced to an item.
    let mut recent: std::collections::VecDeque<(Instant, String)> = Default::default();
    let mut dgram_capture = std::env::var("RUSTUDIO_TC_LANES_OUT").ok().and_then(|dir| {
        std::fs::File::create(std::path::Path::new(&dir).join("datagrams.bin")).ok()
    });
    let (reply_tx, mut reply_rx) =
        tokio::sync::mpsc::unbounded_channel::<ProtocolReply>();
    let mut dgram_ping_seq: u64 = 1;
    let mut dgram_ping_backs: u64 = 0;
    let mut reliable_ping_backs: u64 = 0;
    let mut lr_acks: u64 = 0;
    let mut marker_replies: u64 = 0;
    let mut dgram_closed = false;
    let mut last_rx_dgrams = connection.stats().udp_rx.datagrams;
    last_rx_wall_ms.store(now_wall_ms(), Ordering::Relaxed);
    'session: loop {
        tokio::select! {
            dgram = connection.read_datagram(), if !dgram_closed => {
                match dgram {
                    Ok(d) => {
                        last_rx_wall_ms.store(now_wall_ms(), Ordering::Relaxed);
                        if let Some(f) = dgram_capture.as_mut() {
                            use std::io::Write;
                            let _ = f.write_all(&rtcio::frame(&d));
                        }
                        if let Some((_lane, _seq, payload)) = rtcio::split_datagram(&d) {
                            if let Some(ping) = crate::replicator::decode_ping_packet(payload, true) {
                                let body = crate::writer::ping_back(&ping);
                                let wire = rtcio::datagram(rtcio::DATAGRAM_LANE_REP_PING, dgram_ping_seq, &body);
                                dgram_ping_seq = dgram_ping_seq.wrapping_add(1);
                                if connection.send_datagram(wire.into()).is_ok() {
                                    dgram_ping_backs += 1;
                                    if dgram_ping_backs == 1 {
                                        log::info!(
                                            "Team Create: answered server datagram PingItem (place={place}, ts={})",
                                            ping.ts
                                        );
                                    }
                                }
                            }
                        }
                    }
                    Err(_) => {
                        dgram_capture = None;
                        dgram_closed = true;
                    }
                }
            }
            Some(reply) = reply_rx.recv() => {
                match reply {
                    ProtocolReply::PingBack(ping) => {
                        let body = crate::writer::ping_back(&ping);
                        if let Err(error) = rtcio::send(&mut replication, &body).await {
                            transport_closed.store(true, Ordering::Release);
                            emit(&tx, &cancel, LiveEvent::Disconnected(format!("The Team Create connection ended: {error}"))).await;
                            break 'session;
                        }
                        reliable_ping_backs += 1;
                        if reliable_ping_backs == 1 {
                            log::info!(
                                "Team Create: answered server reliable PingItem (place={place}, ts={})",
                                ping.ts
                            );
                        }
                    }
                    ProtocolReply::LargeReplicatorAck { channel_id, frame_id } => {
                        let body = crate::writer::large_replicator_ack(channel_id, frame_id);
                        if let Err(error) = rtcio::send(&mut large_rep_lane, &body).await {
                            transport_closed.store(true, Ordering::Release);
                            emit(&tx, &cancel, LiveEvent::Disconnected(format!("The Team Create connection ended: {error}"))).await;
                            break 'session;
                        }
                        lr_acks += 1;
                        if lr_acks == 1 {
                            log::info!(
                                "Team Create: sent LargeReplicator ACK (place={place}, ch={channel_id}, frame={frame_id})"
                            );
                        }
                    }
                    ProtocolReply::Marker(id) => {
                        let body = crate::writer::marker(id);
                        if let Err(error) = rtcio::send(&mut replication, &body).await {
                            transport_closed.store(true, Ordering::Release);
                            emit(&tx, &cancel, LiveEvent::Disconnected(format!("The Team Create connection ended: {error}"))).await;
                            break 'session;
                        }
                        marker_replies += 1;
                        log::info!("Team Create: answered server Marker request (place={place}, id={id})");
                    }
                }
            }
            incoming = connection.accept_uni() => {
                match incoming {
                    Ok(stream) => {
                        tokio::spawn(receive_lane(place, stream, tx.clone(), cancel.clone(), seen_sync.clone(), initial.clone(), ready_done.clone(), lane_ended.clone(), shared_schema.clone(), shared_sent.clone(), shared_received.clone(), control_reason.clone(), allow_badhash_retry, badhash_rejected.clone(), next_id.clone(), reply_tx.clone(), last_rx_wall_ms.clone(), transport_closed.clone()));
                    }
                    Err(err) => {
                        let reason_text = err.to_string();
                        if badhash_rejected.load(Ordering::Acquire)
                            || (allow_badhash_retry
                                && !initial.lock().unwrap().schema
                                && is_badhash_disconnect(
                                    control_reason.load(Ordering::Acquire),
                                    &reason_text,
                                ))
                        {
                            badhash_rejected.store(true, Ordering::Release);
                            break 'session;
                        }
                        transport_closed.store(true, Ordering::Release);
                        emit(&tx, &cancel, LiveEvent::Disconnected("The Team Create connection ended".into())).await;
                        break 'session;
                    }
                }
            }
            _ = interval.tick() => {
                if cancel.load(Ordering::Acquire) || lane_ended.load(Ordering::Acquire) { break 'session; }
                let rx_dgrams = connection.stats().udp_rx.datagrams;
                if rx_dgrams != last_rx_dgrams {
                    last_rx_dgrams = rx_dgrams;
                    last_rx_wall_ms.store(now_wall_ms(), Ordering::Relaxed);
                }
                if let Some(close_reason) = connection.close_reason() {
                    let reason_text = close_reason.to_string();
                    if badhash_rejected.load(Ordering::Acquire)
                        || (allow_badhash_retry
                            && !initial.lock().unwrap().schema
                            && is_badhash_disconnect(
                                control_reason.load(Ordering::Acquire),
                                &reason_text,
                            ))
                    {
                        badhash_rejected.store(true, Ordering::Release);
                        break 'session;
                    }
                    transport_closed.store(true, Ordering::Release);
                    emit(&tx, &cancel, LiveEvent::Disconnected("The Team Create connection ended".into())).await;
                    break 'session;
                }
                if seen_sync.swap(false, Ordering::AcqRel) {
                    if let Err(error) = rtcio::send(&mut replication, &REP_CONTROL).await {
                        transport_closed.store(true, Ordering::Release);
                        emit(&tx, &cancel, LiveEvent::Disconnected(format!("The Team Create connection ended: {error}"))).await;
                        break 'session;
                    }
                    control_started = true;
                }
                let streaming_player = {
                    let state = initial.lock().unwrap();
                    if !sent_stream_request && state.streaming && state.initial_data_complete {
                        state.local_player
                    } else {
                        None
                    }
                };
                if let Some(player) = streaming_player {
                    let request = shared_schema.lock().unwrap().as_ref()
                        .map(|schema| initial_stream_request(schema, player));
                    match request {
                        Some(Ok(frame)) => {
                            if let Err(error) = rtcio::send(&mut replication, &frame).await {
                                transport_closed.store(true, Ordering::Release);
                                emit(&tx, &cancel, LiveEvent::Disconnected(format!("The Team Create connection ended: {error}"))).await;
                                break 'session;
                            }
                            log::info!("Team Create requested initial terrain streaming (place={place})");
                        }
                        Some(Err(error)) => log::warn!("Team Create initial streaming request: {error}"),
                        None => {}
                    }
                    sent_stream_request = true;
                }
                // Dynamically replenish 0x1c StreamQuotaItem based on actual streamed
                // instances so places with >10,000 streamed instances never stall.
                let quota_delta = {
                    let mut state = initial.lock().unwrap();
                    if sent_stream_request && state.streaming && state.streamed_since_quota >= 2_000 {
                        let delta = state.streamed_since_quota.min(i32::MAX as usize) as i32;
                        state.streamed_since_quota -= delta as usize;
                        delta
                    } else {
                        0
                    }
                };
                if quota_delta > 0 {
                    let _ = rtcio::send(&mut replication, &crate::writer::stream_quota(quota_delta, i16::MAX)).await;
                }
                // Publish QUIC's measured RTT for the UI status indicator.
                rtt_ms.store(
                    connection.rtt().as_millis().min(u32::MAX as u128 - 1) as u32,
                    Ordering::Relaxed,
                );
                pacer.replenish(Instant::now());
                let mut items_this_tick = 0usize;
                out_packets.clear();
                while items_this_tick < DATA_SENDER_MAX_ITEMS_PER_TICK
                    && pacer.can_send(items_this_tick)
                {
                    let edit = match commands.try_recv() {
                        Ok(edit) => {
                            let est = edit.estimated_bytes();
                            let _ = pending_edits.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                                Some(n.saturating_sub(1))
                            });
                            let _ = pending_bytes.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                                Some(n.saturating_sub(est))
                            });
                            edit
                        }
                        Err(_) => {
                            let Some((id, value)) = latest_camera.lock().ok().and_then(|mut g| g.take()) else {
                                break;
                            };
                            LiveEdit::Property {
                                id,
                                class: "Player".into(),
                                name: "CloudEditCameraCoordinateFrame".into(),
                                value,
                            }
                        }
                    };
                    if rejected_document_edit && matches!(&edit,LiveEdit::Event {class,name,..} if class=="TeamCreatePublishService" && name=="TeamCreatePlaceUploadRequest") {
                        emit(&tx,&cancel,LiveEvent::EditRejected("Save blocked because a local edit could not be synchronized; retain a local copy and reopen the live place".into())).await;
                        continue;
                    }
                    let what = edit.describe();
                    let streaming = initial.lock().unwrap().streaming;
                    gate.set_terrain_streaming(streaming);
                    let outcomes = {
                        let schema = shared_schema.lock().unwrap();
                        gate.encode(schema.as_ref(), edit)
                    };
                    for outcome in outcomes {
                        match outcome {
                            Outcome::Frame(frame) => {
                                items_this_tick += 1;
                                if recent.len() == RECENT_EDITS { recent.pop_front(); }
                                recent.push_back((Instant::now(), format!("{what} ({} bytes)", frame.len())));
                                log::debug!("Team Create queued {what} ({} bytes)", frame.len());
                                packetizer.push(frame, &mut out_packets);
                                for pkt in out_packets.drain(..) {
                                    let wire = maybe_compress_outgoing(pkt);
                                    pacer.consume(wire.len() + 4);
                                    if let Err(error) = rtcio::send(&mut replication, &wire).await {
                                        transport_closed.store(true, Ordering::Release);
                                        emit(&tx, &cancel, LiveEvent::Disconnected(format!("The Team Create connection ended: {error}"))).await;
                                        break 'session;
                                    }
                                }
                            }
                            Outcome::Failed { id, error } => {
                                rejected_document_edit = true;
                                emit(&tx, &cancel, LiveEvent::EditFailed { id, error }).await;
                            }
                            Outcome::Skipped { id, name, reason } => {
                                emit(&tx, &cancel, LiveEvent::PropertySkipped { id, name, reason }).await;
                            }
                            Outcome::Notice(message) => {
                                emit(&tx, &cancel, LiveEvent::Notice(message)).await;
                            }
                        }
                    }
                }
                packetizer.flush(&mut out_packets);
                for pkt in out_packets.drain(..) {
                    let wire = maybe_compress_outgoing(pkt);
                    pacer.consume(wire.len() + 4);
                    if let Err(error) = rtcio::send(&mut replication, &wire).await {
                        transport_closed.store(true, Ordering::Release);
                        emit(&tx, &cancel, LiveEvent::Disconnected(format!("The Team Create connection ended: {error}"))).await;
                        break 'session;
                    }
                }
                if last_ping.elapsed() >= Duration::from_secs(1) {
                    let timestamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_micros() as u64;
                    if let Err(error) = rtcio::send(&mut ping, &rtcio::ping_message(timestamp)).await {
                        transport_closed.store(true, Ordering::Release);
                        emit(&tx, &cancel, LiveEvent::Disconnected(format!("The Team Create connection ended: {error}"))).await;
                        break 'session;
                    }
                    if control_started {
                        if let Err(error) = rtcio::send(&mut replication, &REP_CONTROL).await {
                            transport_closed.store(true, Ordering::Release);
                            emit(&tx, &cancel, LiveEvent::Disconnected(format!("The Team Create connection ended: {error}"))).await;
                            break 'session;
                        }
                    }
                    last_ping = Instant::now();
                }
                if let Some(rx) = finish_rx.as_ref() {
                    match rx.try_recv() {
                        Ok(()) => {
                            finish_rx = None;
                            ready_done.store(true, Ordering::Release);
                            ready = true;
                        }
                        Err(mpsc::TryRecvError::Disconnected) => {
                            // Do not fall through to the non-builder Ready path without a model.
                            return Err(NetError::Other("Team Create model builder stopped".into()));
                        }
                        Err(mpsc::TryRecvError::Empty) => {}
                    }
                }
                let can_finish = !ready && finish_rx.is_none() && initial.lock().unwrap().can_finish(Instant::now());
                if can_finish {
                    let btx = initial.lock().unwrap().builder.take();
                    if let Some(btx) = btx {
                        let (done_tx, done_rx) = mpsc::sync_channel(1);
                        btx.send(BuilderMsg::Finish(done_tx))
                            .map_err(|_| NetError::Other("Team Create model builder stopped".into()))?;
                        finish_rx = Some(done_rx);
                    } else {
                        if !emit(&tx, &cancel, LiveEvent::Ready).await { break 'session; }
                        ready = true;
                    }
                }
            }
        }
    }
    let retry_badhash = badhash_rejected.load(Ordering::Acquire);
    connection.close(0u32.into(), b"editor closed session");
    if retry_badhash {
        return Ok(RunOutcome::BadhashHandshakeRejected);
    }
    transport_closed.store(true, Ordering::Release);
    if !cancel.load(Ordering::Acquire) {
        log::info!(
            "Team Create session ended (place={place}, ping_backs: dgram={dgram_ping_backs}, reliable={reliable_ping_backs}, lr_acks={lr_acks}, markers={marker_replies})"
        );
        if !recent.is_empty() {
            log::warn!("Team Create session ended (place={place}); the last {} edit(s) written, oldest first:", recent.len());
            for (at, what) in &recent {
                log::warn!("  {:.1} s before the end: {what}", at.elapsed().as_secs_f32());
            }
        }
    }
    Ok(RunOutcome::Finished)
}

/// What one queued edit turns into on the wire.
#[derive(Debug)]
pub(crate) enum Outcome {
    Frame(Vec<u8>),
    /// A document edit that was not sent.
    Failed { id: u64, error: String },
    /// A created instance's property that was left out.
    Skipped { id: u64, name: String, reason: String },
    /// A non-document message (presence, events) that could not be sent.
    Notice(String),
}

/// Encodes queued edits against the server schema and keeps the stream
/// causally valid: an instance whose create was not sent never has a child
/// created under it, a reparent into or of it, a property change or a
/// reference to it written, since the server drops the whole session on an
/// item naming an instance it doesn't have ("Error while receiving data").
#[derive(Default)]
pub(crate) struct EditGate {
    failed: std::collections::HashSet<u64>,
    /// Shared strings (script Source, Tags, etc.) already sent from this client
    /// to the server on this connection (never populated from server-received
    /// strings, because the server keeps separate sent/received dictionaries).
    shared: Arc<Mutex<crate::writer::SharedSent>>,
    /// Hashes of shared strings received inline from the server on this
    /// connection, eligible for compact `<hash> 0x01` echo markers.
    received: Option<Arc<Mutex<crate::writer::SharedReceived>>>,
    /// Mirrors `SET_GLOBALS` byte 0 (streaming enabled): gates the `0x8d` mode byte.
    terrain_streaming: bool,
}

impl EditGate {
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn with_shared(shared: Arc<Mutex<crate::writer::SharedSent>>) -> Self {
        Self {
            failed: std::collections::HashSet::new(),
            shared,
            received: None,
            terrain_streaming: false,
        }
    }

    pub(crate) fn with_shared_and_received(
        shared: Arc<Mutex<crate::writer::SharedSent>>,
        received: Arc<Mutex<crate::writer::SharedReceived>>,
    ) -> Self {
        Self {
            failed: std::collections::HashSet::new(),
            shared,
            received: Some(received),
            terrain_streaming: false,
        }
    }

    pub(crate) fn set_terrain_streaming(&mut self, streaming: bool) {
        self.terrain_streaming = streaming;
    }

    pub(crate) fn encode(&mut self, schema: Option<&Schema>, edit: LiveEdit) -> Vec<Outcome> {
        let Some(schema) = schema else {
            let error = "The live schema is not ready".to_string();
            return vec![match edit {
                LiveEdit::Event { .. } => Outcome::Notice(error),
                LiveEdit::Property { class, .. } if class == "Player" => Outcome::Notice(error),
                LiveEdit::Property { id, .. }
                | LiveEdit::Create { id, .. }
                | LiveEdit::Reparent { id, .. }
                | LiveEdit::Delete(id)
                | LiveEdit::ChangeAttribute { id, .. }
                | LiveEdit::Terrain { id, .. } => {
                    self.failed.insert(id);
                    Outcome::Failed { id, error }
                }
            }];
        };
        let failed_ref = |failed: &std::collections::HashSet<u64>, value: &PropValue| {
            matches!(value, PropValue::Ref(Some(target)) if failed.contains(target))
        };
        match edit {
            LiveEdit::Event { id, class, name, args } => vec![match crate::writer::event(schema, id, &class, &name, &args) {
                Ok(frame) => Outcome::Frame(frame),
                Err(error) => Outcome::Notice(error),
            }],
            LiveEdit::Property { id, class, name, value } => {
                let document = class != "Player";
                if self.failed.contains(&id) || failed_ref(&self.failed, &value) {
                    return vec![Outcome::Failed { id, error: format!("{class}.{name} refers to an instance that was not created on the server") }];
                }
                let mut shared = self.shared.lock().unwrap_or_else(|e| e.into_inner());
                let recv_guard = self.received.as_ref().map(|r| r.lock().unwrap_or_else(|e| e.into_inner()));
                vec![match crate::writer::property_with_received(
                    schema,
                    id,
                    &class,
                    &name,
                    &value,
                    &mut shared,
                    recv_guard.as_deref(),
                ) {
                    Ok(frame) => Outcome::Frame(frame),
                    Err(error) if document => Outcome::Failed { id, error },
                    Err(error) => Outcome::Notice(error),
                }]
            }
            LiveEdit::Create { id, class, parent, mut props } => {
                if self.failed.contains(&parent) {
                    self.failed.insert(id);
                    return vec![Outcome::Failed { id, error: format!("{class} was not created because its parent was not") }];
                }
                let mut out = Vec::new();
                props.retain(|(name, value)| {
                    let keep = !failed_ref(&self.failed, value);
                    if !keep {
                        out.push(Outcome::Skipped { id, name: name.clone(), reason: "it refers to an instance that was not created".into() });
                    }
                    keep
                });
                let mut shared = self.shared.lock().unwrap_or_else(|e| e.into_inner());
                let recv_guard = self.received.as_ref().map(|r| r.lock().unwrap_or_else(|e| e.into_inner()));
                match crate::writer::create_partial_with_received(
                    schema,
                    id,
                    &class,
                    parent,
                    &props,
                    &mut shared,
                    recv_guard.as_deref(),
                ) {
                    Ok((frame, skipped)) => {
                        out.extend(skipped.into_iter().map(|(name, reason)| Outcome::Skipped { id, name, reason }));
                        out.insert(0, Outcome::Frame(frame));
                    }
                    Err(error) => {
                        self.failed.insert(id);
                        out = vec![Outcome::Failed { id, error }];
                    }
                }
                out
            }
            // Never created there: nothing to delete.
            LiveEdit::Delete(id) if self.failed.contains(&id) => Vec::new(),
            LiveEdit::Delete(id) => vec![Outcome::Frame(crate::writer::delete(id))],
            LiveEdit::ChangeAttribute { id, name, value_bytes } => {
                if self.failed.contains(&id) {
                    return vec![Outcome::Failed {
                        id,
                        error: format!("Attribute {name} refers to an instance that was not created on the server"),
                    }];
                }
                vec![Outcome::Frame(crate::writer::change_attribute(
                    id,
                    &name,
                    &value_bytes,
                    true,
                ))]
            }
            LiveEdit::Reparent { id, parent } => {
                if self.failed.contains(&id) || self.failed.contains(&parent) {
                    return vec![Outcome::Failed { id, error: "The move was not sent because the instance or its new parent was not created on the server".into() }];
                }
                vec![match crate::writer::reparent(schema, id, parent) {
                    Ok(frame) => Outcome::Frame(frame),
                    Err(error) => Outcome::Failed { id, error },
                }]
            }
            LiveEdit::Terrain { id, chunks } => {
                if self.failed.contains(&id) {
                    return vec![Outcome::Failed { id, error: "Terrain edit refers to an instance that was not created on the server".into() }];
                }
                vec![match crate::writer::terrain(id, self.terrain_streaming, &chunks) {
                    Ok(frame) => Outcome::Frame(frame),
                    Err(error) => Outcome::Failed { id, error },
                }]
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::replicator::{SchemaClass, SchemaProp};

    #[test]
    fn initial_stream_request_matches_studio() {
        use crate::replicator::SchemaEvent;
        let mut schema = Schema {
            classes: vec![SchemaClass {
                name: "Player".into(),
                props: vec![SchemaProp { name: "ChararacterRegionId".into(), ty: 0x16 }],
                events: vec![SchemaEvent {
                    name: "OverrideStreamRadii".into(), arg_types: vec![0x0a, 0x0a],
                }],
            }],
            ..Schema::default()
        };
        schema.global_props.resize(0x1c96, (0, 1));
        schema.global_props[0x1c95] = (0, 0);
        schema.global_events.resize(0x104f, (0, 1));
        schema.global_events[0x104e] = (0, 0);
        // Reserve the preceding indices for other descriptors.
        schema.classes[0].props.push(SchemaProp { name: "Name".into(), ty: 0x31 });
        schema.classes[0].events.push(SchemaEvent { name: "Other".into(), arg_types: vec![] });
        let frame = initial_stream_request(&schema, 0x30aa).unwrap();
        assert_eq!(frame, [
            0x83, 0x03, 0x01, 0xaa, 0x30, 0, 0, 0x95, 0x1c, 0,
            0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
            0x1c, 0, 0x10, 0x27, 0, 0, 0xff, 0x7f,
            0x07, 0x01, 0xaa, 0x30, 0, 0, 0x4e, 0x10,
            0x80, 0x80, 0x08, 0x80, 0x80, 0x08, 0,
        ]);
    }

    fn schema() -> Schema {
        let prop = |name: &str, ty| SchemaProp { name: name.into(), ty };
        Schema {
            classes: vec![
                SchemaClass { name: "Folder".into(), props: vec![prop("Name", 0x31), prop("Capabilities", 0x37)], events: vec![] },
                SchemaClass { name: "ModuleScript".into(), props: vec![prop("Name", 0x31), prop("Source", 0x06)], events: vec![] },
                SchemaClass { name: "ObjectValue".into(), props: vec![prop("Name", 0x31), prop("Value", 0x1c)], events: vec![] },
            ],
            global_props: vec![(0, 0), (0, 1), (1, 0), (1, 1), (2, 0), (2, 1)],
            ..Default::default()
        }
    }

    fn create(id: u64, class: &str, parent: u64, props: Vec<(&str, PropValue)>) -> LiveEdit {
        LiveEdit::Create { id, class: class.into(), parent, props: props.into_iter().map(|(n, v)| (n.into(), v)).collect() }
    }

    /// A reused scope: new referents start past the saved instances' ones.
    #[test]
    fn allocation_skips_referents_the_server_already_has() {
        let next = AtomicU64::new((5 << 32) | 1);
        let new = |id: u64| RepOp::NewInstance { id, class: "Folder".into(), parent: Some(1), props: vec![] };
        reserve_seen_ids(&next, &[new((5 << 32) | 0xa709e), new((5 << 32) | 0x10), new(0x3d6d), new((7 << 32) | 0xffff_fff0)]);
        assert_eq!(next.load(Ordering::Acquire), (5 << 32) | 0xa709f);
        reserve_seen_ids(&next, &[new((5 << 32) | 3)]);
        assert_eq!(next.load(Ordering::Acquire), (5 << 32) | 0xa709f, "never goes back");
        let unassigned = AtomicU64::new(0);
        reserve_seen_ids(&unassigned, &[new((5 << 32) | 3)]);
        assert_eq!(unassigned.load(Ordering::Acquire), 0);
    }

    fn frames(out: &[Outcome]) -> usize {
        out.iter().filter(|o| matches!(o, Outcome::Frame(_))).count()
    }

    /// A create that can't be sent takes down every edit that names it:
    /// children, moves into it, property changes and references.
    #[test]
    fn a_failed_create_blocks_every_edit_that_names_it() {
        let s = schema();
        let mut gate = EditGate::default();
        let out = gate.encode(Some(&s), create(10, "NotAClass", 1, vec![]));
        assert!(matches!(out[..], [Outcome::Failed { id: 10, .. }]));
        let out = gate.encode(Some(&s), create(11, "Folder", 10, vec![("Name", PropValue::String("Child".into()))]));
        assert!(matches!(out[..], [Outcome::Failed { id: 11, .. }]), "{out:?}");
        let out = gate.encode(Some(&s), create(12, "ModuleScript", 11, vec![]));
        assert!(matches!(out[..], [Outcome::Failed { id: 12, .. }]), "grandchildren too");
        let out = gate.encode(Some(&s), LiveEdit::Reparent { id: 5, parent: 11 });
        assert!(matches!(out[..], [Outcome::Failed { id: 5, .. }]));
        let out = gate.encode(Some(&s), LiveEdit::Property { id: 6, class: "ObjectValue".into(), name: "Value".into(), value: PropValue::Ref(Some(12)) });
        assert!(matches!(out[..], [Outcome::Failed { id: 6, .. }]));
        assert!(gate.encode(Some(&s), LiveEdit::Delete(10)).is_empty(), "nothing to delete on the server");
        // Unrelated edits still go out.
        assert_eq!(frames(&gate.encode(Some(&s), create(13, "Folder", 1, vec![]))), 1);
        assert_eq!(frames(&gate.encode(Some(&s), LiveEdit::Delete(7))), 1);
    }

    /// One property the server can't take drops only itself.
    #[test]
    fn unsupported_properties_are_skipped_not_the_instance() {
        let s = schema();
        let mut gate = EditGate::default();
        let out = gate.encode(Some(&s), create(20, "Folder", 1, vec![
            ("Name", PropValue::String("Kit".into())),
            ("Capabilities", PropValue::Bool(true)),
            ("NotReplicated", PropValue::Bool(true)),
        ]));
        assert!(matches!(out[0], Outcome::Frame(_)), "{out:?}");
        let skipped: Vec<_> = out.iter().filter_map(|o| match o { Outcome::Skipped { name, .. } => Some(name.as_str()), _ => None }).collect();
        assert_eq!(skipped, ["Capabilities", "NotReplicated"]);
        let Outcome::Frame(frame) = &out[0] else { unreachable!() };
        let mut dec = crate::replicator::Decoder::new();
        dec.schema = Some(s.clone());
        let ops = dec.decode_frame(frame[0], &frame[1..]);
        assert!(dec.errors.is_empty(), "{:?}", dec.errors);
        assert!(matches!(&ops[0], RepOp::NewInstance { id: 20, props, .. } if props.len() == 1));
        // A reference to an instance that wasn't created is dropped too.
        gate.encode(Some(&s), create(21, "Nope", 1, vec![]));
        let out = gate.encode(Some(&s), create(22, "ObjectValue", 1, vec![("Value", PropValue::Ref(Some(21)))]));
        assert!(matches!(out[..], [Outcome::Frame(_), Outcome::Skipped { id: 22, .. }]), "{out:?}");
    }

    #[test]
    fn quiet_gap_before_the_end_of_initial_data_cannot_finish_a_join() {
        let start = Instant::now();
        let mut state = InitialState {
            schema: true,
            marker: true,
            instances: true,
            last_batch: Some(start),
            ..InitialState::default()
        };
        let mut decoder = Decoder::new();
        decoder.decode_frame(packet_id::DATA, &[0x10, 12, 0, 0, 0, 0]);
        state.initial_data_complete = decoder.initial_data_complete;
        assert!(!state.can_finish(start + QUIET_PERIOD));

        decoder.decode_frame(packet_id::DATA, &[0x10, 13, 0, 0, 0, 0]);
        assert!(decoder.errors.is_empty());
        state.initial_data_complete = decoder.initial_data_complete;
        let finished_at = start + QUIET_PERIOD * 2;
        state.last_batch = Some(finished_at);
        assert!(!state.can_finish(finished_at));
        assert!(state.can_finish(finished_at + QUIET_PERIOD));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn background_initial_builder_emits_populated_model_before_ready() {
        let (raw_tx, rx) = mpsc::sync_channel(16);
        let tx = EventTx { tx: raw_tx, wake: WakeSlot::new() };
        let cancel = Arc::new(AtomicBool::new(false));
        let btx = spawn_initial_builder(tx, cancel);
        btx.send(BuilderMsg::Ops(vec![
            RepOp::NewInstance {
                id: 1,
                class: "DataModel".into(),
                parent: None,
                props: vec![],
            },
            RepOp::NewInstance {
                id: 2,
                class: "Workspace".into(),
                parent: Some(1),
                props: vec![],
            },
            RepOp::NewInstance {
                id: 3,
                class: "Part".into(),
                parent: Some(2),
                props: vec![("Name".into(), PropValue::String("Block".into()))],
            },
            RepOp::Event {
                id: 10,
                name: "Player.CloudEditSelectionChanged".into(),
                args: vec![PropValue::Array(vec![PropValue::Ref(Some(3))])],
            },
        ]))
        .unwrap();
        let (done_tx, done_rx) = mpsc::sync_channel(1);
        btx.send(BuilderMsg::Finish(done_tx)).unwrap();
        done_rx.recv_timeout(Duration::from_secs(5)).unwrap();

        let events: Vec<LiveEvent> = rx.try_iter().collect();
        let model_idx = events
            .iter()
            .position(|e| matches!(e, LiveEvent::InitialModel(_)))
            .expect("InitialModel emitted");
        let ready_idx = events
            .iter()
            .position(|e| matches!(e, LiveEvent::Ready))
            .expect("Ready emitted");
        assert!(model_idx < ready_idx, "InitialModel must precede Ready");
        let LiveEvent::InitialModel(init) = &events[model_idx] else { unreachable!() };
        assert_eq!(init.model.instance_count(), 3);
        assert_eq!(init.selections, vec![(10, vec![3])]);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn edit_gate_sends_inline_shared_string_even_after_server_sent_same_source() {
        let s = schema();
        let src = "print('hello from replicated script')\n".repeat(12);
        // Server → client sends a script with `src` (populates server's sent
        // table and client's received table, NOT server's received table).
        let server_initial = crate::writer::create(
            &s,
            10,
            "ModuleScript",
            1,
            &[
                ("Name".into(), PropValue::String("Orig".into())),
                ("Source".into(), PropValue::String(src.clone())),
            ],
        )
        .unwrap();
        let shared_sent = Arc::new(Mutex::new(crate::writer::SharedSent::default()));
        let mut client_dec = Decoder::new();
        client_dec.schema = Some(s.clone());
        client_dec.set_sent_shared(shared_sent.clone());
        let _ = client_dec.decode_frame(server_initial[0], &server_initial[1..]);
        assert!(client_dec.errors.is_empty(), "{:?}", client_dec.errors);
        assert!(!client_dec.shared.is_empty());

        // Client → server creates a new script with the same `src` (e.g.
        // pasting a playtest character whose Health / Animate Source matches
        // an existing script in the place). The server's received table is
        // still empty, so the first client send MUST include inline bytes.
        let mut gate = EditGate::with_shared(shared_sent.clone());
        let first_out = gate.encode(
            Some(&s),
            create(
                11,
                "ModuleScript",
                1,
                vec![
                    ("Name", PropValue::String("Copy1".into())),
                    ("Source", PropValue::String(src.clone())),
                ],
            ),
        );
        let Outcome::Frame(first_frame) = &first_out[0] else {
            panic!("expected Frame, got {first_out:?}");
        };
        assert_eq!(
            first_frame.len(),
            server_initial.len() + 1, // "Copy1" vs "Orig"
            "first client send must include inline shared bytes even if server already sent the same source"
        );

        // Fresh server-side receive decoder (separate from server's sent table).
        let mut server_recv = Decoder::new();
        server_recv.schema = Some(s.clone());
        let ops = server_recv.decode_frame(first_frame[0], &first_frame[1..]);
        assert!(server_recv.errors.is_empty(), "decode errors: {:?}", server_recv.errors);
        match &ops[0] {
            RepOp::NewInstance { id: 11, props, .. } => {
                assert!(
                    props.iter().any(|(n, v)| n == "Source"
                        && matches!(v, PropValue::CachedSharedString { bytes, .. } if bytes.as_slice() == src.as_bytes())),
                    "server should resolve first client copy from inline bytes: {props:?}"
                );
            }
            other => panic!("expected NewInstance, got {other:?}"),
        }

        // Second client → server send of the same `src` omits inline bytes
        // because the server now has it in its received table.
        let second_out = gate.encode(
            Some(&s),
            create(
                12,
                "ModuleScript",
                1,
                vec![
                    ("Name", PropValue::String("Copy2".into())),
                    ("Source", PropValue::String(src.clone())),
                ],
            ),
        );
        let Outcome::Frame(second_frame) = &second_out[0] else {
            panic!("expected Frame, got {second_out:?}");
        };
        assert!(
            second_frame.len() + 100 < first_frame.len(),
            "second client send ({}) should omit inline shared bytes (first {})",
            second_frame.len(),
            first_frame.len()
        );
        let ops2 = server_recv.decode_frame(second_frame[0], &second_frame[1..]);
        assert!(server_recv.errors.is_empty(), "decode errors: {:?}", server_recv.errors);
        match &ops2[0] {
            RepOp::NewInstance { id: 12, props, .. } => {
                assert!(
                    props.iter().any(|(n, v)| n == "Source"
                        && matches!(v, PropValue::CachedSharedString { bytes, .. } if bytes.as_slice() == src.as_bytes())),
                    "server should resolve second client copy from received table: {props:?}"
                );
            }
            other => panic!("expected NewInstance, got {other:?}"),
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn decoder_resolves_server_echo_shared_string_marker() {
        let s = schema();
        let src = "return 'brand new client script'\n".repeat(8);
        let shared_sent = Arc::new(Mutex::new(crate::writer::SharedSent::default()));
        let mut gate = EditGate::with_shared(shared_sent.clone());
        let out = gate.encode(
            Some(&s),
            create(
                20,
                "ModuleScript",
                1,
                vec![
                    ("Name", PropValue::String("ClientNew".into())),
                    ("Source", PropValue::String(src.clone())),
                ],
            ),
        );
        assert!(matches!(&out[0], Outcome::Frame(_)));
        let hash = *shared_sent.lock().unwrap().keys().next().unwrap();

        // Simulate the server later sending a NewObject referencing `hash`
        // with the `<hash> 0x01` echo marker (no inline body).
        let mut echo_frame = vec![0x83, 2, 1, 21, 0, 0, 0, 1, 0];
        // Group 1 (early): prop 1 (Source, ty 0x06) = 16-byte hash, then 0xff.
        echo_frame.push(1);
        echo_frame.extend_from_slice(&hash);
        echo_frame.push(0xff);
        // Group 2 (normal): prop 0 (Name, ty 0x31) = "Echoed", then 0xff.
        echo_frame.push(0);
        echo_frame.push(6);
        echo_frame.extend_from_slice(b"Echoed");
        echo_frame.push(0xff);
        // Inline shared string echo marker: <hash> 0x01.
        echo_frame.extend_from_slice(&hash);
        echo_frame.push(1);
        // Parent ref 1, end sentinel 0.
        echo_frame.extend_from_slice(&[1, 1, 0, 0, 0, 0]);

        let mut client_dec = Decoder::new();
        client_dec.schema = Some(s);
        client_dec.set_sent_shared(shared_sent);
        let ops = client_dec.decode_frame(echo_frame[0], &echo_frame[1..]);
        assert!(client_dec.errors.is_empty(), "decode errors: {:?}", client_dec.errors);
        match &ops[0] {
            RepOp::NewInstance { id: 21, props, .. } => {
                assert!(
                    props.iter().any(|(n, v)| n == "Source"
                        && matches!(v, PropValue::CachedSharedString { bytes, .. } if bytes.as_slice() == src.as_bytes())),
                    "echo marker 0x01 should resolve Source from shared_sent: {props:?}"
                );
            }
            other => panic!("expected NewInstance, got {other:?}"),
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn frame_reader_splits_coalesced_frames_and_rejects_bad_header() {
        let mut r = FrameReader::new();
        r.buf.extend_from_slice(&rtcio::frame(&[0x83, 1, 2]));
        r.buf.extend_from_slice(&rtcio::frame(&[0x83, 3, 4, 5]));
        assert!(r.has_complete_frame());
        assert_eq!(r.pop_buffered_frame().unwrap().unwrap(), vec![0x83, 1, 2]);
        assert!(r.has_complete_frame());
        assert_eq!(r.pop_buffered_frame().unwrap().unwrap(), vec![0x83, 3, 4, 5]);
        assert!(!r.has_complete_frame());
        assert!(r.pop_buffered_frame().is_none());

        // Partial frame waits cleanly until remaining bytes arrive.
        let full = rtcio::frame(&[0x83, 9, 8, 7]);
        r.buf.extend_from_slice(&full[..5]);
        assert!(!r.has_complete_frame());
        assert!(r.pop_buffered_frame().is_none());
        r.buf.extend_from_slice(&full[5..]);
        assert!(r.has_complete_frame());
        assert_eq!(r.pop_buffered_frame().unwrap().unwrap(), vec![0x83, 9, 8, 7]);

        // Unmarked length header (high bit clear) returns an error.
        r.buf.extend_from_slice(&[0x00, 0x00, 0x00, 0x02, 0xaa, 0xbb]);
        assert!(r.has_complete_frame());
        assert!(r.pop_buffered_frame().unwrap().is_err());
    }

    #[test]
    fn read_only_session_blocks_all_mutations_and_allows_reads_and_presence() {
        let (_evt_tx, events) = mpsc::channel();
        let (commands, cmd_rx) = mpsc::channel();
        let session = LiveSession {
            events,
            cancel: Arc::new(AtomicBool::new(false)),
            commands,
            latest_camera: Arc::new(Mutex::new(None)),
            wake: WakeSlot::new(),
            next_id: Arc::new(AtomicU64::new(100)),
            rtt_ms: Arc::new(std::sync::atomic::AtomicU32::new(u32::MAX)),
            last_rx_wall_ms: Arc::new(AtomicU64::new(0)),
            transport_closed: Arc::new(AtomicBool::new(false)),
            read_only: Arc::new(AtomicBool::new(true)),
            pending_edits: Arc::new(AtomicUsize::new(0)),
            pending_bytes: Arc::new(AtomicUsize::new(0)),
        };

        assert!(session.is_read_only());
        assert!(session.allocate_id().is_err());
        assert!(session.send_create(1, "Part".into(), 2, vec![]).is_err());
        assert!(session.send_delete(1).is_err());
        assert!(session.send_reparent(1, 2).is_err());
        assert!(session.send_change_attribute(1, "Attr".into(), vec![1]).is_err());
        assert!(session
            .send_property(1, "Part".into(), "Name".into(), PropValue::String("X".into()))
            .is_err());
        assert!(session
            .send_property(1, "Player".into(), "Name".into(), PropValue::String("X".into()))
            .is_err());
        assert!(session
            .send_terrain(
                1,
                vec![crate::replicator::TerrainChunk {
                    mode: None,
                    origin: [0, 0, 0],
                    size_log2: 4,
                    lod: 0,
                    runs: vec![],
                    boxes: vec![],
                }],
            )
            .is_err());
        assert!(session
            .send_event(
                1,
                "TeamCreatePublishService".into(),
                "TeamCreatePlaceUploadRequest".into(),
                vec![],
            )
            .is_err());
        assert!(session
            .send_event(1, "LiveScriptingService".into(), "SendAtomicOperation".into(), vec![])
            .is_err());
        assert!(session
            .send_event(1, "AnnotationsService".into(), "AnnotationAdded".into(), vec![])
            .is_err());
        assert!(cmd_rx.try_recv().is_err(), "no mutation may enter the command queue");

        // Harmless presence and read queries still pass through.
        assert!(session
            .send_property(1, "Player".into(), "CloudEditPlayerActive".into(), PropValue::Bool(true))
            .is_ok());
        assert!(session
            .send_event(1, "VersionControlService".into(), "RequestAllEditorsSignal".into(), vec![])
            .is_ok());
        assert!(session
            .send_event(1, "AnnotationsService".into(), "ServerLoadAnnotations".into(), vec![])
            .is_ok());
        assert_eq!(cmd_rx.try_iter().count(), 3);
    }

    #[test]
    fn edit_gate_blocks_non_creatable_service_class_and_its_descendants() {
        let mut s = schema();
        s.classes.push(SchemaClass {
            name: "Packages".into(),
            props: vec![SchemaProp { name: "Name".into(), ty: 0x31 }],
            events: vec![],
        });
        let mut gate = EditGate::default();
        let out = gate.encode(
            Some(&s),
            create(100, "Packages", 1, vec![("Name", PropValue::String("Packages".into()))]),
        );
        assert!(matches!(out.as_slice(), [Outcome::Failed { id: 100, error }] if error.contains("not creatable")));
        let child = gate.encode(
            Some(&s),
            create(101, "ModuleScript", 100, vec![("Name", PropValue::String("GoodSignal".into()))]),
        );
        assert!(matches!(child.as_slice(), [Outcome::Failed { id: 101, .. }]), "{child:?}");
        // Unrelated creatable folder still encodes cleanly.
        let ok = gate.encode(
            Some(&s),
            create(102, "Folder", 1, vec![("Name", PropValue::String("Good".into()))]),
        );
        assert_eq!(frames(&ok), 1);
    }

    #[test]
    fn bandwidth_pacer_enforces_burst_cap_and_oversized_item_debt_payback() {
        let t0 = Instant::now();
        let mut pacer = BandwidthPacer::new(387_600, 32_300, t0);
        assert!(pacer.can_send(0));
        // Consuming an oversized 64 KiB item pushes budget negative.
        pacer.consume(65_536);
        assert!(!pacer.can_send(1));
        assert!(!pacer.can_send(0), "debt must pause next tick until paid back");
        // After 50 ms (~19,380 B), still in debt.
        pacer.replenish(t0 + Duration::from_millis(50));
        assert!(!pacer.can_send(0));
        // After another 100 ms (~38,760 B), debt is paid off and sending resumes.
        pacer.replenish(t0 + Duration::from_millis(150));
        assert!(pacer.can_send(0));
        // Long idle clamps to max_burst, never accumulating unbounded credit.
        pacer.replenish(t0 + Duration::from_secs(10));
        assert!((pacer.budget - 32_300.0).abs() < 1.0);
    }

    #[test]
    fn camera_cframe_coalesces_to_latest_and_event_tx_notifies_wake() {
        let (raw_tx, events) = mpsc::sync_channel(8);
        let wake = WakeSlot::new();
        let tx = EventTx { tx: raw_tx, wake: wake.clone() };
        let (commands, _cmd_rx) = mpsc::channel();
        let latest_camera = Arc::new(Mutex::new(None));
        let session = LiveSession {
            events,
            cancel: Arc::new(AtomicBool::new(false)),
            commands,
            latest_camera: latest_camera.clone(),
            wake,
            next_id: Arc::new(AtomicU64::new(100)),
            rtt_ms: Arc::new(std::sync::atomic::AtomicU32::new(u32::MAX)),
            last_rx_wall_ms: Arc::new(AtomicU64::new(0)),
            transport_closed: Arc::new(AtomicBool::new(false)),
            read_only: Arc::new(AtomicBool::new(true)),
            pending_edits: Arc::new(AtomicUsize::new(0)),
            pending_bytes: Arc::new(AtomicUsize::new(0)),
        };

        // Multiple camera updates within a single 16 ms tick coalesce to the latest
        // pose without incrementing pending_edits or being blocked by read-only mode.
        let p1 = PropValue::CFrame { pos: [1.0, 2.0, 3.0], rot: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0] };
        let p2 = PropValue::CFrame { pos: [4.0, 5.0, 6.0], rot: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0] };
        session.set_camera_cframe(77, p1);
        session.set_camera_cframe(77, p2.clone());
        assert_eq!(session.pending_edits(), 0);
        assert_eq!(latest_camera.lock().unwrap().take(), Some((77, p2)));
        assert_eq!(latest_camera.lock().unwrap().take(), None);

        // Delivering an event through EventTx immediately triggers the wake callback.
        let wakes = Arc::new(AtomicUsize::new(0));
        let wakes_cb = wakes.clone();
        session.set_wake(move || {
            wakes_cb.fetch_add(1, Ordering::SeqCst);
        });
        tx.send(LiveEvent::Ready).unwrap();
        assert_eq!(wakes.load(Ordering::SeqCst), 1);
        assert!(matches!(session.events.try_recv(), Ok(LiveEvent::Ready)));
    }

    #[test]
    fn badhash_disconnect_detection_matches_only_0x101() {
        assert!(is_badhash_disconnect(
            0x101,
            "The replication stream ended: stream finished"
        ));
        assert!(is_badhash_disconnect(
            0,
            "The replication stream ended: stream reset by peer: error 1099511628033"
        ));
        assert!(!is_badhash_disconnect(
            0x104,
            "The replication stream ended: stream reset by peer: error 1099511628036"
        ));
        assert!(!is_badhash_disconnect(
            0x114,
            "The replication stream ended: stream reset by peer: error 1099511628052"
        ));
        assert!(!is_badhash_disconnect(
            0,
            "The replication stream ended: connection lost"
        ));
    }

    #[test]
    fn embedded_studio_0751_templates_have_expected_sizes() {
        let (sync, ticket) = templates();
        assert_eq!(sync.head.len(), 1745);
        assert_eq!(&sync.head[..10], &[0x90, 0x01, 0x24, 0x00, 0x00, 0x00, 0x03, 0x0e, 56, 0x00]);
        assert_eq!(sync.tail.len(), 24);
        assert_eq!(ticket.middle.len(), 87);
        assert_eq!(ticket.tail, [0x00, 0x00, 0x00, 0x40]);
    }
}

/// Writes a message with an unknown item (after its schema message, in the
/// `RUSTUDIO_TC_BAD_FRAME` format) to `<cache>/rustudio/tc-unknown/` so the
/// item can be decoded later. Keeps the newest 20.
#[cfg(not(target_arch = "wasm32"))]
fn save_unknown_frame(schema: &[u8], frame: &[u8], kinds: &str) -> Option<std::path::PathBuf> {
    use std::io::Write;
    let dir = std::env::var("RUSTUDIO_CACHE_DIR")
        .ok()
        .filter(|s| !s.is_empty())
        .map(std::path::PathBuf::from)
        .or_else(|| {
            std::env::var_os("XDG_CACHE_HOME")
                .filter(|s| !s.is_empty())
                .map(std::path::PathBuf::from)
                .or_else(|| std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".cache")))
                .map(|d| d.join("rustudio"))
        })?
        .join("tc-unknown");
    std::fs::create_dir_all(&dir).ok()?;
    if let Ok(entries) = std::fs::read_dir(&dir) {
        let mut files: Vec<_> = entries.flatten().map(|e| e.path()).collect();
        if files.len() >= 20 {
            files.sort();
            for old in &files[..files.len() - 19] {
                let _ = std::fs::remove_file(old);
            }
        }
    }
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
    let path = dir.join(format!("{stamp}-item-{kinds}.stream"));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&path).ok()?;
    file.write_all(&[6, 1, 4, 0, 0, 0, 1]).ok()?;
    file.write_all(&rtcio::frame(schema)).ok()?;
    file.write_all(&rtcio::frame(frame)).ok()?;
    Some(path)
}
