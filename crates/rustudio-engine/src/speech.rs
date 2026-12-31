//! Roblox's speech services for the engine: generated speech is kept in
//! memory and asked for once however many objects want it, requests are
//! limited and paused after a refusal, and everything runs on worker threads
//! (the game polls a [`Pending`]). rustudio-core's speech.rs decides whether
//! anything may be sent; nothing is ever sent twice by itself.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use rustudio_core::time::{Duration, Instant};

use rustudio_account::speech::Failure;
pub use rustudio_account::speech::Speech;
use rustudio_core::{mech, speech as gate};

use crate::audio::Pcm;

/// Speech as it came and decoded.
pub struct Spoken {
    pub pcm: Arc<Pcm>,
    pub file: Vec<u8>,
}

/// An answer that comes later.
pub struct Pending<T>(Arc<Mutex<Option<Result<T, String>>>>);

impl<T> Clone for Pending<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<T: Clone> Pending<T> {
    fn new() -> Self {
        Self(Arc::new(Mutex::new(None)))
    }

    fn done(result: Result<T, String>) -> Self {
        Self(Arc::new(Mutex::new(Some(result))))
    }

    fn set(&self, result: Result<T, String>) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = Some(result);
    }

    pub fn get(&self) -> Option<Result<T, String>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

/// When requests to one service may go.
struct Limit {
    recent: VecDeque<Instant>,
    paused_until: Option<Instant>,
    failures: u32,
}

impl Limit {
    const fn new() -> Self {
        Self { recent: VecDeque::new(), paused_until: None, failures: 0 }
    }

    /// Seconds until the pause after a failure ends.
    fn paused(&self, now: Instant) -> Option<f32> {
        self.paused_until.filter(|t| *t > now).map(|t| (t - now).as_secs_f32())
    }

    fn admit(&mut self, now: Instant) -> Result<(), String> {
        if let Some(s) = self.paused(now) {
            return Err(format!("requests to Roblox are paused for {} s after a failure", s.ceil()));
        }
        while self.recent.front().is_some_and(|t| now - *t >= Duration::from_secs(1)) {
            self.recent.pop_front();
        }
        if self.recent.len() >= mech::SPEECH_REQUESTS_PER_S {
            return Err(format!("more than {} requests a second", mech::SPEECH_REQUESTS_PER_S));
        }
        self.recent.push_back(now);
        Ok(())
    }

    fn note<T>(&mut self, result: &Result<T, Failure>, now: Instant) {
        let asked = match result {
            Ok(_) | Err(Failure::Refused(_)) => {
                self.failures = 0;
                self.paused_until = None;
                return;
            }
            Err(Failure::Limited(asked)) => *asked,
            Err(Failure::Unavailable(_)) => None,
        };
        let own = (mech::SPEECH_BACKOFF_S * 2f32.powi(self.failures.min(10) as i32)).min(mech::SPEECH_BACKOFF_MAX_S);
        self.failures += 1;
        let wait = asked.map_or(Duration::from_secs_f32(own), |s| Duration::from_secs(s.min(3600)));
        self.paused_until = Some(now + wait);
    }
}

struct Service {
    /// Least recently used first.
    spoken: Vec<(Speech, Arc<Spoken>)>,
    under_way: Vec<(Speech, Pending<Arc<Spoken>>)>,
    refused: Vec<(Speech, Instant, String)>,
    speaking: Limit,
    listening: Limit,
}

static SERVICE: Mutex<Service> =
    Mutex::new(Service { spoken: Vec::new(), under_way: Vec::new(), refused: Vec::new(), speaking: Limit::new(), listening: Limit::new() });

fn service() -> std::sync::MutexGuard<'static, Service> {
    SERVICE.lock().unwrap_or_else(|e| e.into_inner())
}

impl Service {
    fn keep(&mut self, speech: Speech, spoken: Arc<Spoken>) {
        let size = |s: &Spoken| s.pcm.bytes() + s.file.len();
        self.spoken.push((speech, spoken));
        let mut total: usize = self.spoken.iter().map(|(_, s)| size(s)).sum();
        while total > mech::SPEECH_CACHE_BYTES && self.spoken.len() > 1 {
            total -= size(&self.spoken.remove(0).1);
        }
    }

    fn known(&mut self, speech: &Speech) -> Option<Pending<Arc<Spoken>>> {
        if let Some(i) = self.spoken.iter().position(|(s, _)| s == speech) {
            let entry = self.spoken.remove(i);
            let spoken = entry.1.clone();
            self.spoken.push(entry);
            return Some(Pending::done(Ok(spoken)));
        }
        if let Some((_, p)) = self.under_way.iter().find(|(s, _)| s == speech) {
            return Some(p.clone());
        }
        self.refused.retain(|(_, at, _)| at.elapsed().as_secs_f32() < mech::SPEECH_REFUSED_KEEP_S);
        self.refused.iter().find(|(s, ..)| s == speech).map(|(.., why)| Pending::done(Err(why.clone())))
    }
}

const SIGNED_OUT: &str = "sign in to Roblox to use it";

/// Whether someone is signed in; None while that is being checked.
pub fn signed_in() -> Option<bool> {
    #[cfg(test)]
    if tests::mock().is_some() {
        return Some(true);
    }
    if rustudio_core::assets::session_is_checking() {
        return None;
    }
    Some(rustudio_core::assets::signed_in())
}

/// `speech` spoken: from memory, or by one request to Roblox.
pub fn speak(speech: Speech, universe: i64) -> Pending<Arc<Spoken>> {
    if let Err(why) = gate::text_to_speech() {
        return Pending::done(Err(why.into()));
    }
    if speech.text.trim().is_empty() {
        return Pending::done(Err("Text is empty".into()));
    }
    if speech.text.chars().count() > mech::SPEECH_TEXT_MAX_CHARS {
        return Pending::done(Err(format!("Text is longer than {} characters", mech::SPEECH_TEXT_MAX_CHARS)));
    }
    let mut s = service();
    if let Some(known) = s.known(&speech) {
        return known;
    }
    if signed_in() == Some(false) {
        return Pending::done(Err(SIGNED_OUT.into()));
    }
    if let Err(why) = s.speaking.admit(Instant::now()) {
        return Pending::done(Err(why));
    }
    let pending = Pending::new();
    s.under_way.push((speech.clone(), pending.clone()));
    drop(s);
    web::speak(speech, universe, pending.clone());
    pending
}

/// Whether a recording may be sent now (not paused after a failure).
pub fn can_transcribe() -> bool {
    service().listening.paused(Instant::now()).is_none()
}

/// The words in `clip` (48 kHz mono), sent only while the person's yes of
/// `epoch` still holds.
pub fn transcribe(clip: Vec<f32>, universe: i64, epoch: u64) -> Pending<String> {
    if let Err(why) = service().listening.admit(Instant::now()) {
        return Pending::done(Err(why));
    }
    let pending = Pending::new();
    web::transcribe(clip, universe, epoch, pending.clone());
    pending
}

#[cfg(target_arch = "wasm32")]
mod web {
    use super::*;

    // The browser reaches Roblox through a proxy, and the session cookie
    // goes to Roblox alone.
    const NONE: &str = "not available in the web version";

    pub fn speak(speech: Speech, _: i64, pending: Pending<Arc<Spoken>>) {
        service().under_way.retain(|(s, _)| *s != speech);
        pending.set(Err(NONE.into()));
    }

    pub fn transcribe(_: Vec<f32>, _: i64, _: u64, pending: Pending<String>) {
        pending.set(Err(NONE.into()));
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod web {
    use super::*;
    use crate::runtime::domains::spawn_io;
    use rustudio_account::{Endpoints, Session, speech as api};

    fn session() -> Result<(Session, Endpoints), Failure> {
        #[cfg(test)]
        if let Some(mock) = super::tests::mock() {
            return Ok(mock);
        }
        let out = || Failure::Refused(SIGNED_OUT.into());
        if !rustudio_core::assets::wait_for_session(Duration::from_secs(20)) {
            return Err(out());
        }
        let shared = rustudio_core::assets::session_client().ok_or_else(out)?;
        let client = shared.lock().map_err(|_| out())?;
        Ok((client.as_ref().ok_or_else(out)?.session.downloader(), Endpoints::default()))
    }

    fn timeout() -> Duration {
        Duration::from_secs_f32(mech::SPEECH_TIMEOUT_S)
    }

    struct SpeakGuard {
        pending: Pending<Arc<Spoken>>,
        done: bool,
    }

    impl Drop for SpeakGuard {
        fn drop(&mut self) {
            if !self.done {
                let mut s = service();
                s.under_way.retain(|(_, p)| !Arc::ptr_eq(&p.0, &self.pending.0));
                drop(s);
                self.pending.set(Err("speech synthesis failed unexpectedly".into()));
            }
        }
    }

    struct TranscribeGuard {
        pending: Pending<String>,
        done: bool,
    }

    impl Drop for TranscribeGuard {
        fn drop(&mut self) {
            if !self.done {
                self.pending.set(Err("speech recognition failed unexpectedly".into()));
            }
        }
    }

    pub fn speak(speech: Speech, universe: i64, pending: Pending<Arc<Spoken>>) {
        spawn_io(move || {
            let mut guard = SpeakGuard { pending, done: false };
            let prep = session().and_then(|pair| {
                // (turned off while it waited)
                gate::text_to_speech().map_err(|why| Failure::Refused(why.into()))?;
                Ok(pair)
            });
            let answer = match prep {
                Ok((session, ep)) => {
                    let answer = api::generate(&session, &ep, &speech, universe, timeout());
                    let mut s = service();
                    s.speaking.note(&answer, Instant::now());
                    if let Err(Failure::Refused(why)) = &answer {
                        if why != SIGNED_OUT {
                            s.refused.push((speech.clone(), Instant::now(), why.clone()));
                        }
                    }
                    answer
                }
                Err(local) => Err(local),
            };
            let result = answer.map_err(|e| e.to_string()).and_then(|file| {
                let pcm = Arc::new(decode(&file)?);
                Ok(Arc::new(Spoken { pcm, file }))
            });
            let mut s = service();
            s.under_way.retain(|(_, p)| !Arc::ptr_eq(&p.0, &guard.pending.0));
            if let Ok(spoken) = &result {
                s.keep(speech, spoken.clone());
            }
            drop(s);
            guard.done = true;
            guard.pending.set(result);
        });
    }

    fn decode(file: &[u8]) -> Result<Pcm, String> {
        let pcm = if file[..file.len().min(64)].windows(8).any(|w| w == b"OpusHead") {
            Pcm { rate: crate::opus::RATE as u32, chans: crate::opus::from_ogg(file)? }
        } else {
            crate::audio::decode_pcm(&Arc::new(file.to_vec()))?
        };
        if pcm.chans.first().is_none_or(|c| c.is_empty()) {
            return Err("the speech is empty".into());
        }
        Ok(pcm)
    }

    pub fn transcribe(clip: Vec<f32>, universe: i64, epoch: u64, pending: Pending<String>) {
        spawn_io(move || {
            let mut guard = TranscribeGuard { pending, done: false };
            let prep = crate::opus::to_ogg(&clip).map_err(Failure::Refused).and_then(|file| {
                let (session, ep) = session()?;
                if !gate::still(epoch) {
                    return Err(Failure::Refused("it is no longer allowed".into()));
                }
                Ok((session, ep, file))
            });
            let answer = match prep {
                Ok((session, ep, file)) => {
                    let answer = api::transcribe(&session, &ep, &file, universe, timeout());
                    service().listening.note(&answer, Instant::now());
                    answer
                }
                Err(local) => Err(local),
            };
            guard.done = true;
            guard.pending.set(answer.map_err(|e| e.to_string()));
        });
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use rustudio_account::mock::{MockReply, MockServer};
    use rustudio_account::{Cookie, Endpoints, Profile, Session};

    static MOCK: Mutex<Option<String>> = Mutex::new(None);
    static ALONE: Mutex<()> = Mutex::new(());

    pub fn mock() -> Option<(Session, Endpoints)> {
        let base = MOCK.lock().unwrap_or_else(|e| e.into_inner()).clone()?;
        let profile = Profile { id: 42, name: "tester".into(), display_name: "tester".into() };
        Some((Session::unchecked(Cookie::new("mock-session").unwrap(), profile), Endpoints::mock(&base)))
    }

    /// A run a person drives, signed in at `server` (None: signed out), with
    /// nothing remembered. One at a time.
    pub struct Signed(#[allow(dead_code)] std::sync::MutexGuard<'static, ()>);

    impl Signed {
        pub fn at(server: Option<&MockServer>) -> Self {
            let alone = ALONE.lock().unwrap_or_else(|e| e.into_inner());
            *MOCK.lock().unwrap_or_else(|e| e.into_inner()) = server.map(|s| s.base.clone());
            let mut s = service();
            s.spoken.clear();
            s.under_way.clear();
            s.refused.clear();
            s.speaking = Limit::new();
            s.listening = Limit::new();
            drop(s);
            gate::allow_run();
            Signed(alone)
        }
    }

    impl Drop for Signed {
        fn drop(&mut self) {
            *MOCK.lock().unwrap_or_else(|e| e.into_inner()) = None;
        }
    }

    /// Half a second of 0.5, as the service's answer.
    pub fn spoken() -> MockReply {
        use base64::Engine;
        let samples = 24_000u32;
        let mut wav = Vec::new();
        wav.extend(b"RIFF");
        wav.extend((36 + samples * 2).to_le_bytes());
        wav.extend(b"WAVEfmt ");
        wav.extend(16u32.to_le_bytes());
        wav.extend([1, 0, 1, 0]);
        wav.extend(48_000u32.to_le_bytes());
        wav.extend(96_000u32.to_le_bytes());
        wav.extend([2, 0, 16, 0]);
        wav.extend(b"data");
        wav.extend((samples * 2).to_le_bytes());
        wav.extend((0..samples).flat_map(|_| 16_384i16.to_le_bytes()));
        let audio = base64::engine::general_purpose::STANDARD.encode(wav);
        MockReply::json(200, &format!(r#"{{"audio":"{audio}"}}"#))
    }

    #[test]
    fn requests_pause_longer_after_each_failure() {
        let t = Instant::now();
        let mut l = Limit::new();
        for _ in 0..mech::SPEECH_REQUESTS_PER_S {
            assert!(l.admit(t).is_ok());
        }
        assert!(l.admit(t).is_err(), "over the limit of a second");
        assert!(l.admit(t + Duration::from_secs(1)).is_ok());
        l.note::<()>(&Err(Failure::Limited(Some(30))), t);
        assert_eq!(l.paused(t), Some(30.0));
        l.note::<()>(&Err(Failure::Unavailable(String::new())), t);
        assert_eq!(l.paused(t), Some(mech::SPEECH_BACKOFF_S * 2.0));
        l.note(&Ok(()), t);
        assert_eq!(l.paused(t), None);
    }
}
