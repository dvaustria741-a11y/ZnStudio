//! Voice chat between the players of a session: the server takes what each
//! client's player says and gives it to the players who may hear it (the
//! engine's media_voice.rs decides who).
use super::*;
use rustudio_core::time::Instant;
use rustudio_engine::runtime::domains::media::voice;
use rustudio_engine::voice_stream::Packet;

impl Game {
    /// What the active client's player said since the last call.
    pub(super) fn take_voice(&mut self) -> voice::Outgoing {
        self.with_side(Side::Client, |rt, _, _| voice::take_outgoing(&rt.lua)).unwrap_or_default()
    }

    /// A client that runs in this Game (without a network link) speaks.
    pub(super) fn relay_own_voice(&mut self) {
        let is_here = self.play.as_ref().is_some_and(|s| s.server.is_some() && !s.network_proxy());
        if !is_here {
            return;
        }
        let said = self.take_voice();
        if let Some(is_on) = said.active {
            self.set_speaking(is_on);
        }
        self.relay_voice(said.packets, Instant::now());
    }

    /// The server learns that the active client's microphone went on or off.
    pub(super) fn set_speaking(&mut self, is_on: bool) {
        let Some(player) = self.play.as_ref().map(|s| s.player) else { return };
        self.with_side(Side::Server, |rt, _, _| voice::set_speaking(&rt.lua, player, is_on));
    }

    /// The active client's player says `packets`, which arrived at `now`.
    /// Whose voice it is follows from the slot, so from the connection, and
    /// never from what it sent.
    /// Malformed packets and those over the player's allowance are dropped.
    pub(super) fn relay_voice(&mut self, mut packets: Vec<Packet>, now: Instant) {
        packets.retain(Packet::is_valid);
        let Some(s) = self.play.as_mut() else { return };
        let (speaker, from, clients) = (s.player, s.active_client, s.client_count);
        let proxy = s.client.as_mut().and_then(|c| c.world.as_mut()?.play_peer.as_deref_mut());
        if let Some(peer) = proxy {
            packets.retain(|_| peer.voice_allowance.take(now));
        }
        if packets.is_empty() {
            return;
        }
        let hearers = self
            .with_side(Side::Server, |rt, _, _| voice::hearers(&rt.lua, speaker))
            .and_then(Result::ok)
            .unwrap_or_default();
        if hearers.is_empty() {
            return;
        }
        for idx in (0..clients).filter(|i| *i != from) {
            self.swap_client(idx);
            let Some(s) = self.play.as_mut().filter(|s| hearers.contains(&s.player)) else { continue };
            let world = s.client.as_mut().and_then(|c| c.world.as_mut());
            if let Some(peer) = world.and_then(|w| w.play_peer.as_deref_mut()) {
                peer.voice.extend(packets.iter().map(|p| (speaker, p.clone())));
                let old = peer.voice.len().saturating_sub(mech::VOICE_QUEUE_PACKETS);
                peer.voice.drain(..old);
                continue;
            }
            self.with_side(Side::Client, |rt, _, map| {
                if let Some(&speaker) = map.s2c.get(&speaker) {
                    for p in &packets {
                        voice::receive(&rt.lua, speaker, p.clone());
                    }
                }
            });
        }
        self.swap_client(from);
    }
}
