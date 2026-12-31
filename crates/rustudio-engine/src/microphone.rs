//! The player's microphone, and when it may be open.
//!
//! It is open only while all of this holds:
//! - a person drives this window ([`Microphone::arm`], called by the
//!   windowed app alone: headless runs, screenshots, benches, tests and
//!   `rustudio mcp` never do),
//! - the person allowed it in rustudio (`rustudio_settings::microphone`; the
//!   default is to ask),
//! - a running Play session's client asks for it, again every frame
//!   ([`User::claim`]: it has an unmuted voice that can be heard),
//! - no program (an MCP client, the assistant, the control socket) ran
//!   anything since the person last pressed Play, the rule of
//!   rustudio-core's speech.rs ([`permission`]),
//! - the person hasn't muted it in the indicator shown while it is open
//!   (rustudio-player's microphone_ui.rs).
//!
//! Scripts have no way in: they can only make a client ask.
//!
//! A thread of its own opens the system's default input, follows it when it
//! changes or is unplugged, and hands the sound over at 48 kHz mono: as
//! samples for the audio graph and as Opus packets for the other players. The
//! device's callback only writes to a lock-free ring.

use std::any::Any;
use std::collections::{HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};

use rustudio_core::mech;
use rustudio_core::rustudio_settings::Permission;
use rustudio_core::time::{Duration, Instant};

use crate::voice_stream::{Packet, Playout, Sender, ToGraphRate};

/// Mono samples from the device's callback, which must not wait.
pub struct Ring {
    samples: Box<[AtomicU32]>,
    written: AtomicUsize,
    read: AtomicUsize,
}

impl Ring {
    fn new() -> Self {
        // (over a second at any rate a microphone has)
        let samples = (0..1 << 18).map(|_| AtomicU32::new(0)).collect();
        Self { samples, written: AtomicUsize::new(0), read: AtomicUsize::new(0) }
    }

    /// The callback's side. What doesn't fit is dropped.
    pub fn push(&self, samples: impl Iterator<Item = f32>) {
        let mut at = self.written.load(Ordering::Relaxed);
        let end = self.read.load(Ordering::Acquire).wrapping_add(self.samples.len());
        for s in samples {
            if at == end {
                break;
            }
            self.samples[at % self.samples.len()].store(s.to_bits(), Ordering::Relaxed);
            at = at.wrapping_add(1);
        }
        self.written.store(at, Ordering::Release);
    }

    fn take(&self, out: &mut Vec<f32>) {
        let end = self.written.load(Ordering::Acquire);
        let mut at = self.read.load(Ordering::Relaxed);
        while at != end {
            out.push(f32::from_bits(self.samples[at % self.samples.len()].load(Ordering::Relaxed)));
            at = at.wrapping_add(1);
        }
        self.read.store(at, Ordering::Release);
    }
}

/// An open input device. Dropping `stream` closes it.
pub struct Device {
    pub rate: u32,
    /// Whether it is gone, or no longer the system's default.
    pub is_lost: Box<dyn FnMut() -> bool>,
    pub stream: Box<dyn Any>,
}

type Open = dyn Fn(Arc<Ring>) -> Result<Device, String> + Send + Sync;

/// What the window shows about the microphone.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Status {
    /// The person has to be asked whether it may be used.
    pub is_asking: bool,
    /// The game uses it, or would if it weren't muted.
    pub is_wanted: bool,
    /// The game shows a button that says whether it is on, and mutes it.
    pub has_button: bool,
    pub is_open: bool,
    pub is_muted: bool,
    /// Why it isn't open although it may be.
    pub problem: Option<String>,
}

pub struct Microphone {
    state: Mutex<State>,
    permission: Box<dyn Fn() -> Permission + Send + Sync>,
    open: Arc<Open>,
    /// Packets sent so far: a stream goes on where the last one ended.
    sent: Arc<AtomicU32>,
}

#[derive(Default)]
struct State {
    is_armed: bool,
    /// Counts the Play sessions: users of an ended one get nothing more.
    session: u64,
    last_user: u64,
    claim: Option<Claim>,
    /// The Player.UserId of the client that claimed it last.
    speaker: Option<i64>,
    /// Clients whose own microphone mute is currently on.
    muted_users: HashSet<u64>,
    /// Clients that already applied their initial start-muted state.
    started_muted: HashSet<u64>,
    /// The client that shows a microphone button of its own, and when it did.
    has_button: Option<(u64, Instant)>,
    capture: Option<Capture>,
}

impl State {
    fn is_user_muted(&self, user: u64) -> bool {
        self.muted_users.contains(&user)
    }

    fn is_claim_muted(&self) -> bool {
        self.claim.as_ref().is_some_and(|c| self.is_user_muted(c.user))
    }
}

struct Claim {
    user: u64,
    at: Instant,
    is_sending: bool,
}

/// The thread that has the device.
struct Capture {
    user: u64,
    shared: Arc<Shared>,
}

struct Shared {
    is_stopped: AtomicBool,
    is_open: AtomicBool,
    is_sending: AtomicBool,
    claimed_at: Mutex<Instant>,
    problem: Mutex<Option<String>>,
    heard: Mutex<Heard>,
}

struct Heard {
    samples: Playout,
    packets: VecDeque<Packet>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// This computer's microphone.
pub fn shared() -> &'static Arc<Microphone> {
    static MICROPHONE: LazyLock<Arc<Microphone>> =
        LazyLock::new(|| Microphone::new(device::open_default, permission));
    &MICROPHONE
}

/// The person's answer, or no while a program controls rustudio: it isn't
/// opened then and nobody is asked.
pub fn permission() -> Permission {
    if rustudio_core::speech::agent_controls() {
        return Permission::Denied;
    }
    rustudio_core::rustudio_settings::microphone()
}

impl Microphone {
    /// A microphone behind the same rules: `open` opens the device,
    /// `permission` is what the person answered. (Tests bring their own.)
    pub fn new(
        open: impl Fn(Arc<Ring>) -> Result<Device, String> + Send + Sync + 'static,
        permission: impl Fn() -> Permission + Send + Sync + 'static,
    ) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::default(),
            permission: Box::new(permission),
            open: Arc::new(open),
            sent: Arc::default(),
        })
    }

    /// A person drives this window. Without this the device is never opened
    /// and nobody is asked.
    pub fn arm(&self) {
        if cfg!(target_arch = "wasm32") {
            return;
        }
        lock(&self.state).is_armed = true;
    }

    /// A client of the running Play session.
    pub fn user(self: &Arc<Self>) -> User {
        let mut s = lock(&self.state);
        s.last_user += 1;
        User { microphone: Arc::clone(self), id: s.last_user, session: s.session }
    }

    /// Play stopped: closes the microphone, for good for its clients.
    pub fn end_session(&self) {
        let mut s = lock(&self.state);
        s.session += 1;
        s.claim = None;
        s.speaker = None;
        s.muted_users.clear();
        s.started_muted.clear();
        self.settle(&mut s);
    }

    /// The indicator's mute (applies to the client currently claiming the mic).
    pub fn set_muted(&self, on: bool) {
        let mut s = lock(&self.state);
        if let Some(user) = s.claim.as_ref().map(|c| c.user) {
            if on {
                s.muted_users.insert(user);
            } else {
                s.muted_users.remove(&user);
            }
        }
        self.settle(&mut s);
    }

    pub fn status(&self) -> Status {
        let mut s = lock(&self.state);
        self.settle(&mut s);
        let is_wanted = s.is_armed && s.claim.is_some();
        let permission = (self.permission)();
        let capture = s.capture.as_ref().map(|c| &c.shared);
        let user = s.claim.as_ref().map(|c| c.user);
        let is_muted = s.is_claim_muted();
        Status {
            is_asking: is_wanted && permission == Permission::Ask && !is_muted,
            // (muted before it was ever asked for: unmuting asks)
            is_wanted: is_wanted && (permission == Permission::Allowed || permission == Permission::Ask && is_muted),
            has_button: s.has_button.is_some_and(|(by, at)| {
                Some(by) == user && at.elapsed().as_secs_f64() < mech::MICROPHONE_LEASE_S
            }),
            is_open: capture.is_some_and(|c| c.is_open.load(Ordering::Acquire)),
            is_muted,
            problem: capture.and_then(|c| lock(&c.problem).clone()),
        }
    }

    /// Opens or closes the device by the rules above.
    fn settle(&self, s: &mut State) {
        let lease = Duration::from_secs_f64(mech::MICROPHONE_LEASE_S);
        s.claim.take_if(|c| c.at.elapsed() > lease);
        let claim = s
            .claim
            .as_ref()
            .filter(|c| s.is_armed && !s.is_user_muted(c.user) && (self.permission)() == Permission::Allowed);
        // (a capture whose lease ran out has stopped by itself)
        let is_kept = match (claim, &s.capture) {
            (Some(claim), Some(c)) => claim.user == c.user && !c.shared.is_stopped.load(Ordering::Acquire),
            (None, None) => return,
            _ => false,
        };
        if !is_kept {
            if let Some(c) = s.capture.take() {
                c.shared.is_stopped.store(true, Ordering::Release);
            }
        }
        let Some(claim) = claim else { return };
        let capture = s.capture.get_or_insert_with(|| self.start(claim));
        *lock(&capture.shared.claimed_at) = claim.at;
        capture.shared.is_sending.store(claim.is_sending, Ordering::Relaxed);
    }

    fn start(&self, claim: &Claim) -> Capture {
        let shared = Arc::new(Shared {
            is_stopped: AtomicBool::new(false),
            is_open: AtomicBool::new(false),
            is_sending: AtomicBool::new(claim.is_sending),
            claimed_at: Mutex::new(claim.at),
            problem: Mutex::default(),
            heard: Mutex::new(Heard { samples: Playout::new(mech::MICROPHONE_DELAY_S), packets: VecDeque::new() }),
        });
        #[cfg(not(target_arch = "wasm32"))]
        {
            let (thread, open, sent) = (Arc::clone(&shared), Arc::clone(&self.open), Arc::clone(&self.sent));
            let spawned = std::thread::Builder::new()
                .name("rustudio-microphone".into())
                .spawn(move || thread.run(&*open, &sent));
            if let Err(e) = spawned {
                *lock(&shared.problem) = Some(format!("cannot start its thread: {e}"));
            }
        }
        #[cfg(target_arch = "wasm32")]
        {
            *lock(&shared.problem) = Some("not available in the web version".into());
            shared.is_stopped.store(true, Ordering::Release);
        }
        Capture { user: claim.user, shared }
    }
}

impl Shared {
    fn is_over(&self) -> bool {
        self.is_stopped.load(Ordering::Acquire)
            || lock(&self.claimed_at).elapsed() > Duration::from_secs_f64(mech::MICROPHONE_LEASE_S)
    }

    fn run(&self, open: &Open, sent: &AtomicU32) {
        while !self.is_over() {
            let ring = Arc::new(Ring::new());
            match open(Arc::clone(&ring)) {
                Ok(device) => {
                    *lock(&self.problem) = None;
                    self.is_open.store(true, Ordering::Release);
                    self.listen(device, &ring, sent);
                    self.is_open.store(false, Ordering::Release);
                }
                Err(e) => {
                    *lock(&self.problem) = Some(e);
                    let retry_at = Instant::now() + Duration::from_secs_f64(mech::MICROPHONE_RETRY_S);
                    while Instant::now() < retry_at && !self.is_over() {
                        std::thread::sleep(Duration::from_millis(20));
                    }
                }
            }
        }
        self.is_stopped.store(true, Ordering::Release);
    }

    /// Until the device is lost or no longer wanted. Closes it.
    fn listen(&self, mut device: Device, ring: &Ring, sent: &AtomicU32) {
        let mut to_graph_rate = ToGraphRate::new(device.rate);
        let mut sender = Sender::default();
        let (mut raw, mut samples) = (Vec::new(), Vec::new());
        while !self.is_over() && !(device.is_lost)() {
            raw.clear();
            samples.clear();
            ring.take(&mut raw);
            to_graph_rate.run(&raw, &mut samples);
            if !samples.is_empty() {
                let mut packets = Vec::new();
                if self.is_sending.load(Ordering::Relaxed) {
                    sender.run(&samples, |opus| {
                        packets.push(Packet { seq: sent.fetch_add(1, Ordering::Relaxed), opus: opus.to_vec() });
                    });
                }
                let mut heard = lock(&self.heard);
                heard.samples.push(&samples);
                heard.packets.extend(packets);
                let old = heard.packets.len().saturating_sub(mech::VOICE_QUEUE_PACKETS);
                heard.packets.drain(..old);
            }
            std::thread::sleep(Duration::from_secs_f64(mech::MICROPHONE_POLL_S));
        }
    }
}

/// One client's use of the microphone. The focused client has it, as it has
/// the speakers; dropping this gives it back.
pub struct User {
    microphone: Arc<Microphone>,
    id: u64,
    session: u64,
}

impl User {
    /// Asks for the microphone for `speaker` (a Player.UserId) for now: again
    /// every frame. `is_sending`: as packets for other players too.
    pub fn claim(&self, speaker: i64, is_sending: bool) {
        let mut s = lock(&self.microphone.state);
        if s.session == self.session {
            s.speaker = Some(speaker);
            s.claim = Some(Claim { user: self.id, at: Instant::now(), is_sending });
            self.microphone.settle(&mut s);
        }
    }

    /// Who speaks into this computer's microphone, or did last: a
    /// Player.UserId.
    pub fn speaker(&self) -> Option<i64> {
        lock(&self.microphone.state).speaker
    }

    /// Doesn't need it: closed at once.
    pub fn release(&self) {
        let mut s = lock(&self.microphone.state);
        if s.claim.take_if(|c| c.user == self.id).is_some() {
            self.microphone.settle(&mut s);
        }
    }

    /// Whether nobody may be recorded or asked: there is no person, they
    /// refused, or a program controls rustudio.
    pub fn is_refused(&self) -> bool {
        !self.is_armed() || (self.microphone.permission)() == Permission::Denied
    }

    /// Whether a person drives this window.
    pub fn is_armed(&self) -> bool {
        lock(&self.microphone.state).is_armed
    }

    /// Whether this client has the microphone, and nothing keeps it from
    /// being on: it is, or opens now.
    pub fn is_live(&self) -> bool {
        let s = lock(&self.microphone.state);
        let is_mine = s.claim.as_ref().is_some_and(|c| c.user == self.id);
        let has_problem = s.capture.as_ref().is_some_and(|c| lock(&c.shared.problem).is_some());
        s.is_armed
            && is_mine
            && !s.is_user_muted(self.id)
            && !has_problem
            && (self.microphone.permission)() == Permission::Allowed
    }

    pub fn set_muted(&self, on: bool) {
        let mut s = lock(&self.microphone.state);
        if s.session == self.session {
            if on {
                s.muted_users.insert(self.id);
            } else {
                s.muted_users.remove(&self.id);
            }
            self.microphone.settle(&mut s);
        }
    }

    /// Mutes this client for the start of its session, once.
    pub fn start_muted(&self) {
        let mut s = lock(&self.microphone.state);
        if s.session == self.session && s.started_muted.insert(self.id) {
            s.muted_users.insert(self.id);
            self.microphone.settle(&mut s);
        }
    }

    /// The game of this client shows a microphone button: again while it does.
    /// Only that of the client that has the microphone counts.
    pub fn show_button(&self) {
        let mut s = lock(&self.microphone.state);
        if s.claim.as_ref().is_some_and(|c| c.user == self.id) {
            s.has_button = Some((self.id, Instant::now()));
        }
    }

    /// Whether this client is being recorded.
    pub fn is_open(&self) -> bool {
        self.capture(|c| c.is_open.load(Ordering::Acquire)).unwrap_or(false)
    }

    /// The next `n` samples at 48 kHz mono; None while there are none.
    pub fn read(&self, n: usize) -> Option<Vec<f32>> {
        self.capture(|c| lock(&c.heard).samples.read(n)).flatten()
    }

    /// What was recorded for the other players since the last call.
    pub fn take_packets(&self) -> Vec<Packet> {
        self.capture(|c| lock(&c.heard).packets.drain(..).collect()).unwrap_or_default()
    }

    fn capture<R>(&self, f: impl FnOnce(&Shared) -> R) -> Option<R> {
        let s = lock(&self.microphone.state);
        let c = s.capture.as_ref().filter(|c| c.user == self.id && !c.shared.is_stopped.load(Ordering::Acquire))?;
        Some(f(&c.shared))
    }
}

impl Drop for User {
    fn drop(&mut self) {
        let mut s = lock(&self.microphone.state);
        s.muted_users.remove(&self.id);
        s.started_muted.remove(&self.id);
        if s.claim.take_if(|c| c.user == self.id).is_some() {
            self.microphone.settle(&mut s);
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod device {
    use super::{Device, Ring};
    use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
    use cpal::{ErrorKind, SampleFormat};
    use rustudio_core::mech;
    use rustudio_core::time::{Duration, Instant};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    pub fn open_default(ring: Arc<Ring>) -> Result<Device, String> {
        let system = rustudio_core::platform::use_microphone()?;
        let host = cpal::default_host();
        let device = host.default_input_device().ok_or("no microphone is connected")?;
        let id = device.id().ok();
        let config = device.default_input_config().map_err(|e| e.to_string())?;
        let is_lost = Arc::new(AtomicBool::new(false));
        let lost = Arc::clone(&is_lost);
        let stream = match config.sample_format() {
            SampleFormat::F32 => listen::<f32>(&device, &config, ring, lost),
            SampleFormat::F64 => listen::<f64>(&device, &config, ring, lost),
            SampleFormat::I8 => listen::<i8>(&device, &config, ring, lost),
            SampleFormat::I16 => listen::<i16>(&device, &config, ring, lost),
            SampleFormat::I24 => listen::<cpal::I24>(&device, &config, ring, lost),
            SampleFormat::I32 => listen::<i32>(&device, &config, ring, lost),
            SampleFormat::U8 => listen::<u8>(&device, &config, ring, lost),
            SampleFormat::U16 => listen::<u16>(&device, &config, ring, lost),
            other => return Err(format!("its sample format {other} isn't supported")),
        }
        .map_err(|e| e.to_string())?;
        stream.play().map_err(|e| e.to_string())?;
        let mut checked = Instant::now();
        let every = Duration::from_secs_f64(mech::MICROPHONE_DEFAULT_CHECK_S);
        Ok(Device {
            rate: config.sample_rate(),
            is_lost: Box::new(move || {
                if checked.elapsed() >= every {
                    checked = Instant::now();
                    if host.default_input_device().and_then(|d| d.id().ok()) != id {
                        return true;
                    }
                }
                is_lost.load(Ordering::Acquire)
            }),
            // (the stream closes before the system is told)
            stream: Box::new((stream, system)),
        })
    }

    fn listen<T: cpal::SizedSample>(
        device: &cpal::Device,
        config: &cpal::SupportedStreamConfig,
        ring: Arc<Ring>,
        lost: Arc<AtomicBool>,
    ) -> Result<cpal::Stream, cpal::Error>
    where
        f32: cpal::FromSample<T>,
    {
        let channels = config.channels().max(1) as usize;
        device.build_input_stream(
            config.config(),
            move |data: &[T], _: &cpal::InputCallbackInfo| {
                ring.push(data.chunks_exact(channels).map(|frame| {
                    frame.iter().map(|s| s.to_sample::<f32>()).sum::<f32>() / channels as f32
                }));
            },
            move |e| {
                // These the stream goes on after.
                if !matches!(e.kind(), ErrorKind::Xrun | ErrorKind::RealtimeDenied | ErrorKind::DeviceChanged) {
                    lost.store(true, Ordering::Release);
                }
            },
            None,
        )
    }
}

#[cfg(target_arch = "wasm32")]
mod device {
    pub fn open_default(_: std::sync::Arc<super::Ring>) -> Result<super::Device, String> {
        Err("the browser version doesn't record yet".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A microphone that hums, and how often it was opened and closed.
    #[derive(Default)]
    struct Fake {
        opened: AtomicUsize,
        closed: AtomicUsize,
        is_unplugged: AtomicBool,
        permission: Mutex<Option<Permission>>,
    }

    struct Closing(Arc<Fake>);
    impl Drop for Closing {
        fn drop(&mut self) {
            self.0.closed.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn microphone(permission: Permission) -> (Arc<Microphone>, Arc<Fake>) {
        let fake = Arc::new(Fake::default());
        *lock(&fake.permission) = Some(permission);
        let (device, answer) = (Arc::clone(&fake), Arc::clone(&fake));
        let open = move |ring: Arc<Ring>| {
            device.opened.fetch_add(1, Ordering::SeqCst);
            if device.is_unplugged.load(Ordering::SeqCst) {
                return Err("no microphone is connected".to_string());
            }
            let (plug, closing) = (Arc::clone(&device), Closing(Arc::clone(&device)));
            let (start, mut made) = (Instant::now(), 0);
            Ok(Device {
                rate: 44_100,
                is_lost: Box::new(move || {
                    let due = (start.elapsed().as_secs_f64() * 44_100.0) as usize;
                    ring.push((made..due).map(|i| (i as f32 * 0.03).sin() * 0.5));
                    made = due;
                    plug.is_unplugged.load(Ordering::SeqCst)
                }),
                stream: Box::new(closing),
            })
        };
        (Microphone::new(open, move || lock(&answer.permission).unwrap()), fake)
    }

    fn wait(what: &str, mut is_done: impl FnMut() -> bool) {
        let start = Instant::now();
        while !is_done() {
            assert!(start.elapsed() < Duration::from_secs(5), "{what}");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    impl Fake {
        fn is_closed(&self) -> bool {
            self.opened.load(Ordering::SeqCst) == self.closed.load(Ordering::SeqCst)
        }
    }

    #[test]
    fn it_is_never_opened_without_a_person_or_permission() {
        for (is_armed, permission) in
            [(false, Permission::Allowed), (true, Permission::Ask), (true, Permission::Denied)]
        {
            let (mic, fake) = microphone(permission);
            if is_armed {
                mic.arm();
            }
            let user = mic.user();
            for _ in 0..20 {
                user.claim(1, true);
                std::thread::sleep(Duration::from_millis(2));
            }
            assert_eq!(fake.opened.load(Ordering::SeqCst), 0, "armed {is_armed}, {permission:?}");
            assert!(!user.is_open() && user.read(480).is_none() && user.take_packets().is_empty());
            // Only a person can be asked.
            assert_eq!(mic.status().is_asking, is_armed && permission == Permission::Ask);
        }
    }

    #[test]
    fn it_records_while_claimed_and_closes_for_every_reason() {
        type End = fn(&Arc<Microphone>, &Arc<Fake>, &User);
        let ends: [(&str, End); 5] = [
            ("release", |_, _, u| u.release()),
            ("mute", |m, _, _| m.set_muted(true)),
            ("stop", |m, _, u| {
                m.end_session();
                u.claim(1, true);
            }),
            ("denied", |_, f, u| {
                *lock(&f.permission) = Some(Permission::Denied);
                u.claim(1, true);
            }),
            // (its game hangs)
            ("lease", |_, _, _| {}),
        ];
        for (why, end) in ends {
            let (mic, fake) = microphone(Permission::Allowed);
            mic.arm();
            let user = mic.user();
            let (mut samples, mut packets) = (0, Vec::new());
            wait("sound", || {
                user.claim(1, true);
                samples += user.read(480).map_or(0, |b| b.len());
                packets.extend(user.take_packets());
                samples > 2000 && packets.len() > 3
            });
            assert!(user.is_open() && mic.status().is_open);
            assert!(packets.windows(2).all(|p| p[1].seq == p[0].seq + 1));
            end(&mic, &fake, &user);
            wait(why, || fake.is_closed());
            assert!(!user.is_open() && !mic.status().is_open, "{why}");
            assert_eq!(fake.opened.load(Ordering::SeqCst), 1, "{why}: opened again");
        }
    }

    #[test]
    fn it_comes_back_after_being_unplugged() {
        let (mic, fake) = microphone(Permission::Allowed);
        mic.arm();
        let user = mic.user();
        let open = |is_open: bool| {
            wait("open", || {
                user.claim(1, false);
                user.is_open() == is_open
            })
        };
        open(true);
        fake.is_unplugged.store(true, Ordering::SeqCst);
        open(false);
        wait("the reason", || mic.status().problem.is_some());
        fake.is_unplugged.store(false, Ordering::SeqCst);
        open(true);
        assert_eq!(mic.status().problem, None);
    }

    #[test]
    fn the_client_that_asked_last_has_it_alone() {
        let (mic, _fake) = microphone(Permission::Allowed);
        mic.arm();
        let (a, b) = (mic.user(), mic.user());
        wait("a", || {
            a.claim(1, true);
            a.is_open()
        });
        // The focus moves.
        a.release();
        wait("b", || {
            b.claim(1, true);
            b.is_open()
        });
        assert!(!a.is_open() && a.take_packets().is_empty());
    }

    #[test]
    fn each_client_keeps_its_own_mute_state() {
        let (mic, fake) = microphone(Permission::Allowed);
        mic.arm();
        let (a, b) = (mic.user(), mic.user());
        a.start_muted();
        b.start_muted();

        // Client A unmutes and talks.
        a.set_muted(false);
        wait("a opens", || {
            a.claim(1, true);
            a.is_open()
        });
        assert!(a.is_live() && !mic.status().is_muted);

        // Switching focus to Client B keeps Client B muted and closes the mic.
        a.release();
        b.claim(2, true);
        wait("mic closes on muted b", || fake.is_closed());
        assert!(!b.is_live() && !b.is_open() && mic.status().is_muted);

        // Switching back to Client A remembers that Client A was unmuted.
        b.release();
        wait("a reopens", || {
            a.claim(1, true);
            a.is_open()
        });
        assert!(a.is_live() && !mic.status().is_muted);
    }

    #[test]
    fn this_computers_microphone_stays_shut_in_tests() {
        let user = shared().user();
        user.claim(1, true);
        assert_eq!(shared().status(), Status::default());
        assert!(!user.is_open());
    }
}
