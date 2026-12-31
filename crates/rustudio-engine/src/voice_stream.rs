//! Speech on its way to the listener's ears: the packets players send each
//! other, and the buffers between two clocks (a microphone's and the
//! speakers', here or on another computer).

use std::collections::{BTreeMap, VecDeque};

use rustudio_core::mech;
use rustudio_core::time::Instant;
use serde::{Deserialize, Serialize};

use crate::opus::{self, FRAME, RATE};

/// 20 ms of one player's speech. It names no speaker: the server knows whose
/// connection it came in on.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Packet {
    /// Counts the packets the speaker sent.
    pub seq: u32,
    #[serde(with = "bytes")]
    pub opus: Vec<u8>,
}

impl Packet {
    /// What a rustudio player sends is never outside this.
    pub fn is_valid(&self) -> bool {
        (1..=mech::VOICE_MAX_PACKET_BYTES).contains(&self.opus.len())
    }
}

/// (serde writes a Vec<u8> number by number)
mod bytes {
    use serde::de::{Deserializer, SeqAccess, Visitor};
    use serde::Serializer;

    pub fn serialize<S: Serializer>(v: &[u8], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_bytes(v)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        struct Bytes;
        impl<'de> Visitor<'de> for Bytes {
            type Value = Vec<u8>;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("bytes")
            }
            fn visit_bytes<E>(self, v: &[u8]) -> Result<Vec<u8>, E> {
                Ok(v.to_vec())
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Vec<u8>, A::Error> {
                let mut out = Vec::new();
                while let Some(b) = seq.next_element()? {
                    out.push(b);
                }
                Ok(out)
            }
        }
        d.deserialize_bytes(Bytes)
    }
}

/// How many packets one player may send, whatever its client does. It counts
/// real time, like the microphones: the game's time falls behind when frames
/// are slow.
#[derive(Clone, Debug)]
pub struct Allowance {
    left: f64,
    /// The latest time it was asked.
    at: Option<Instant>,
}

impl Default for Allowance {
    fn default() -> Self {
        Self { left: mech::VOICE_BURST_PACKETS, at: None }
    }
}

impl Allowance {
    /// Whether a packet arriving at `now` is within the limit.
    pub fn take(&mut self, now: Instant) -> bool {
        let last = self.at.unwrap_or(now);
        let earned = now.saturating_duration_since(last).as_secs_f64() * mech::VOICE_PACKETS_PER_SECOND;
        self.left = (self.left + earned).min(mech::VOICE_BURST_PACKETS);
        self.at = Some(last.max(now));
        let is_within = self.left >= 1.0;
        if is_within {
            self.left -= 1.0;
        }
        is_within
    }
}

/// Samples waiting to be played. Whoever fills it and whoever empties it run
/// on different clocks: it plays up to `VOICE_RATE_SHIFT` faster or slower to
/// stay `delay` samples ahead.
pub struct Playout {
    queue: VecDeque<f32>,
    delay: usize,
    is_playing: bool,
    /// Where between the first two samples the next one is read.
    phase: f64,
    /// How far ahead it is beyond `delay`, smoothed.
    excess: f64,
}

impl Playout {
    pub fn new(delay_s: f64) -> Self {
        Self { queue: VecDeque::new(), delay: (delay_s * RATE as f64) as usize, is_playing: false, phase: 0.0, excess: 0.0 }
    }

    pub fn push(&mut self, samples: &[f32]) {
        self.queue.extend(samples);
        // Far behind (nobody read it, or the network caught up at once): on
        // to the newest.
        let most = self.delay + (mech::VOICE_MAX_EXTRA_DELAY_S * RATE as f64) as usize;
        if self.queue.len() > most {
            self.queue.drain(..self.queue.len() - self.delay);
        }
    }

    /// The next `n` samples; None while it is filling up.
    pub fn read(&mut self, n: usize) -> Option<Vec<f32>> {
        if !self.is_playing {
            if self.queue.len() < self.delay + n {
                return None;
            }
            self.is_playing = true;
            self.excess = 0.0;
        }
        let ahead = self.queue.len() as f64 - n as f64 - self.delay as f64;
        self.excess += (ahead - self.excess) * mech::VOICE_DRIFT_SMOOTHING;
        let shift = self.excess / self.delay.max(1) as f64 * mech::VOICE_RATE_SHIFT;
        let step = 1.0 + shift.clamp(-mech::VOICE_RATE_SHIFT, mech::VOICE_RATE_SHIFT);
        let mut out = Vec::with_capacity(n);
        let mut at = self.phase;
        while out.len() < n {
            let i = at as usize;
            let (Some(a), Some(b)) = (self.queue.get(i), self.queue.get(i + 1)) else { break };
            out.push(a + (b - a) * (at - i as f64) as f32);
            at += step;
        }
        if out.len() < n {
            // Ran dry: silence until there is enough again.
            self.queue.clear();
            self.phase = 0.0;
            self.is_playing = false;
            out.resize(n, 0.0);
        } else {
            self.queue.drain(..at as usize);
            self.phase = at.fract();
        }
        Some(out)
    }

    /// Whether reading `n` more would run it dry.
    fn is_short_of(&self, n: usize) -> bool {
        // (the most `read` takes for `n`, and the sample after)
        let needs = n + (n as f64 * mech::VOICE_RATE_SHIFT) as usize + 3;
        self.is_playing && self.queue.len() < needs
    }
}

/// Another player's voice: puts the packets in order, fills in lost ones and
/// evens out their arrival.
pub struct Speaker {
    codec: opus::Decoder,
    /// Packets after a gap, by number.
    waiting: BTreeMap<u32, Vec<u8>>,
    next: Option<u32>,
    out: Playout,
    /// Frames made up since the last packet.
    made_up: u32,
}

impl Default for Speaker {
    fn default() -> Self {
        Self {
            codec: opus::Decoder::new(),
            waiting: BTreeMap::new(),
            next: None,
            out: Playout::new(mech::VOICE_JITTER_DELAY_S),
            made_up: 0,
        }
    }
}

impl Speaker {
    pub fn receive(&mut self, packet: Packet) {
        let next = *self.next.get_or_insert(packet.seq);
        if packet.seq.abs_diff(next) > mech::VOICE_MAX_GAP_PACKETS {
            // Not the same stream any more.
            self.waiting.clear();
            self.next = Some(packet.seq);
        } else if packet.seq < next {
            return; // too late: its place was filled in
        }
        self.waiting.insert(packet.seq, packet.opus);
        self.decode_ready();
        while self.waiting.len() >= mech::VOICE_REORDER_PACKETS {
            self.skip_gap();
        }
    }

    /// The next `n` samples; None while the player is silent.
    pub fn read(&mut self, n: usize) -> Option<Vec<f32>> {
        while self.out.is_short_of(n) {
            if !self.waiting.is_empty() {
                self.skip_gap();
            } else if self.made_up < mech::VOICE_CONCEAL_FRAMES {
                // The next packet is late. It is still played when it comes.
                self.made_up += 1;
                match self.codec.conceal() {
                    Ok(pcm) => self.out.push(pcm),
                    Err(_) => break,
                }
            } else {
                break;
            }
        }
        self.out.read(n)
    }

    /// Decodes the packets there is no gap before.
    fn decode_ready(&mut self) {
        while let Some(opus) = self.next.and_then(|n| self.waiting.remove(&n)) {
            self.next = self.next.map(|n| n.wrapping_add(1));
            self.made_up = 0;
            // (a packet that isn't Opus is as good as lost)
            if let Ok(pcm) = self.codec.decode(&opus) {
                self.out.push(pcm);
            }
        }
    }

    /// Gives up on the packets before the first one waiting.
    fn skip_gap(&mut self) {
        let (Some(next), Some((&first, opus))) = (self.next, self.waiting.first_key_value()) else { return };
        // Cap concealment across large gaps so crafted sequence jumps cannot
        // amplify CPU work on listeners' main threads (Playout drops excess
        // frames anyway).
        let start = first.saturating_sub(mech::VOICE_CONCEAL_FRAMES as u32).max(next);
        for lost in start..first {
            let pcm = if lost + 1 == first { self.codec.recover(opus) } else { self.codec.conceal() };
            if let Ok(pcm) = pcm {
                self.out.push(pcm);
            }
        }
        self.next = Some(first);
        self.decode_ready();
    }
}

/// Samples at some other rate, to 48 kHz.
pub struct ToGraphRate {
    step: f64,
    /// Where the next output sample lies, from `last` on.
    at: f64,
    last: f32,
}

impl ToGraphRate {
    pub fn new(rate: u32) -> Self {
        Self { step: rate.max(1) as f64 / RATE as f64, at: 0.0, last: 0.0 }
    }

    pub fn run(&mut self, input: &[f32], out: &mut Vec<f32>) {
        let before = self.last;
        let sample = |i: usize| if i == 0 { before } else { input[i - 1] };
        while (self.at as usize) < input.len() {
            let i = self.at as usize;
            let (a, b) = (sample(i), sample(i + 1));
            out.push(a + (b - a) * (self.at - i as f64) as f32);
            self.at += self.step;
        }
        self.at -= input.len() as f64;
        self.last = input.last().copied().unwrap_or(before);
    }
}

/// Splits speech into frames and encodes those in which somebody speaks.
#[derive(Default)]
pub struct Sender {
    codec: opus::Encoder,
    frame: Vec<f32>,
    /// Frames still sent after the last loud one.
    hold: u32,
}

impl Sender {
    pub fn run(&mut self, samples: &[f32], mut send: impl FnMut(&[u8])) {
        for &s in samples {
            self.frame.push(s);
            let Ok(frame) = <&[f32; FRAME]>::try_from(self.frame.as_slice()) else { continue };
            let level = (frame.iter().map(|s| s * s).sum::<f32>() / FRAME as f32).sqrt();
            if level > mech::VOICE_GATE_LEVEL {
                self.hold = mech::VOICE_GATE_HOLD_FRAMES;
            }
            if self.hold > 0 {
                self.hold -= 1;
                if let Ok(packet) = self.codec.encode(frame) {
                    send(packet);
                }
            }
            self.frame.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use rustudio_core::time::Duration;

    use super::*;

    fn tone(from: usize, samples: usize) -> Vec<f32> {
        (from..from + samples).map(|i| (i as f32 / RATE as f32 * std::f32::consts::TAU * 200.0).sin() * 0.5).collect()
    }

    fn rms(x: &[f32]) -> f32 {
        (x.iter().map(|s| s * s).sum::<f32>() / x.len().max(1) as f32).sqrt()
    }

    /// Speech in packets, as `Sender` makes them.
    fn packets(count: usize) -> Vec<Packet> {
        let mut out = Vec::new();
        Sender::default().run(&tone(0, count * FRAME), |opus| out.push(Packet { seq: out.len() as u32, opus: opus.to_vec() }));
        assert_eq!(out.len(), count);
        out
    }

    #[test]
    fn a_fast_or_slow_clock_never_runs_the_buffer_dry_or_over() {
        for clock in [0.998, 1.0, 1.002] {
            let mut p = Playout::new(0.04);
            let (mut made, mut owed, mut silent) = (0, 0.0, 0);
            // A minute of 60 Hz frames, the input 0.2 % off.
            for frame in 0..3600 {
                owed += 800.0 * clock;
                let n = owed as usize;
                owed -= n as f64;
                p.push(&tone(made, n));
                made += n;
                match p.read(800) {
                    Some(b) => assert!(frame < 60 || rms(&b) > 0.3, "clock {clock}: a hole at frame {frame}"),
                    None => silent += 1,
                }
                assert!(p.queue.len() < RATE / 5, "clock {clock}: {} samples behind", p.queue.len());
            }
            assert!(silent < 6, "clock {clock}: {silent} silent frames");
        }
    }

    #[test]
    fn a_stream_with_lost_late_and_swapped_packets_plays_through() {
        let mut all = packets(100);
        all.swap(40, 41);
        let mut s = Speaker::default();
        let mut heard = Vec::new();
        for (i, p) in all.into_iter().enumerate() {
            // 20 and 21 never arrive.
            if i != 20 && i != 21 {
                s.receive(p);
            }
            heard.extend(s.read(FRAME).unwrap_or_default());
        }
        let starts = heard.iter().position(|s| s.abs() > 0.1).unwrap();
        assert!(heard.len() - starts > 90 * FRAME, "only {} samples", heard.len());
        for (i, block) in heard[starts + 5 * FRAME..].chunks_exact(FRAME).enumerate() {
            assert!(rms(block) > 0.1, "a hole at block {i}");
        }
        // Nothing more comes: it fades out and stops.
        for _ in 0..20 {
            s.read(FRAME);
        }
        assert!(s.read(FRAME).is_none());
    }

    #[test]
    fn a_speaker_who_paused_is_heard_again() {
        let all = packets(60);
        let mut s = Speaker::default();
        for p in &all[..30] {
            s.receive(p.clone());
            s.read(FRAME);
        }
        for _ in 0..100 {
            s.read(FRAME);
        }
        let mut loud = 0;
        for p in &all[30..] {
            s.receive(p.clone());
            loud += usize::from(s.read(FRAME).is_some_and(|b| rms(&b) > 0.1));
        }
        assert!(loud >= 24, "{loud} of 30 frames");
    }

    #[test]
    fn large_sequence_gap_caps_concealment_work() {
        let all = packets(55);
        let mut s = Speaker::default();
        s.receive(all[0].clone());
        // Jump ahead by 50 packets (within VOICE_MAX_GAP_PACKETS) with 3 out-of-order packets.
        s.receive(all[50].clone());
        s.receive(all[51].clone());
        s.receive(all[52].clone());
        // Only VOICE_CONCEAL_FRAMES + the 3 decoded packets + the initial packet should be queued.
        let max_expected = (1 + mech::VOICE_CONCEAL_FRAMES as usize + 3) * FRAME;
        assert!(s.out.queue.len() <= max_expected, "queued {} > {max_expected}", s.out.queue.len());
    }

    #[test]
    fn silence_is_not_sent() {
        let mut sent = 0;
        let mut s = Sender::default();
        s.run(&vec![0.0; RATE], |_| sent += 1);
        assert_eq!(sent, 0);
        s.run(&tone(0, FRAME * 10), |_| sent += 1);
        s.run(&vec![0.0; RATE * 2], |_| sent += 1);
        assert_eq!(sent, 9 + mech::VOICE_GATE_HOLD_FRAMES);
    }

    #[test]
    fn a_flood_is_cut_to_the_allowance() {
        let start = Instant::now();
        let after = |ms: u64| start + Duration::from_millis(ms);
        let mut a = Allowance::default();
        let passed = (0..10_000).filter(|ms| a.take(after(*ms))).count() as f64;
        let most = mech::VOICE_BURST_PACKETS + 10.0 * mech::VOICE_PACKETS_PER_SECOND;
        assert!(passed <= most && passed > most * 0.9, "{passed} of at most {most}");
        // After an hour's pause it has no more than the burst, and a time that
        // is not later than the last adds nothing.
        let hour = 3_600_000;
        let burst = (0..1000).filter(|_| a.take(after(hour))).count();
        assert_eq!(burst, mech::VOICE_BURST_PACKETS as usize);
        assert!(![0, hour, hour - 1000, hour].into_iter().any(|ms| a.take(after(ms))));
        assert!(a.take(after(hour + 20)));
        // An honest speaker sends 50 a second.
        let mut a = Allowance::default();
        assert!((0..3000).all(|i| a.take(after(i * 20))));
    }

    #[test]
    fn other_rates_become_48_khz() {
        for rate in [16_000u32, 44_100, 96_000] {
            let mut to = ToGraphRate::new(rate);
            let input: Vec<f32> =
                (0..rate).map(|i| (i as f32 / rate as f32 * std::f32::consts::TAU * 200.0).sin() * 0.5).collect();
            let mut out = Vec::new();
            for part in input.chunks(441) {
                to.run(part, &mut out);
            }
            assert!(out.len().abs_diff(RATE) < 3, "{rate}: {}", out.len());
            // (one input sample late)
            let late = RATE / rate as usize;
            let off = out[late..].iter().zip(tone(0, RATE)).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
            assert!(off < 0.03, "{rate}: off by {off}");
        }
    }
}
