//! Glue between the editor and the standalone player's network loop.
//! A discovery endpoint never accepts gameplay. Only an approved control
//! connection gets the invitation to a fresh, independent game listener.
pub use crate::play_link::{is_clean_peer_close, Link, Listener};
use crate::{
    game::{Game, GameHost},
    play::network::{DeviceSlot, Network},
};
use std::net::SocketAddr;

#[derive(Clone, Copy, Debug, Default)]
pub struct JoinProgress {
    pub bytes_received: u64,
    pub instances_received: usize,
    pub chunks_received: u32,
}

pub struct Session(Box<Network>);

impl Session {
    pub fn host() -> Result<(Self, u16, String), String> {
        let listener = Listener::bind(([0, 0, 0, 0], 0).into())?;
        let port = listener.addr().port();
        let invite = listener.invite();
        Ok((
            Self(Box::new(Network::DeviceHost(
                DeviceSlot::Listening(listener),
                Vec::new(),
            ))),
            port,
            invite,
        ))
    }

    pub fn dial_device(addr: SocketAddr, invite: &str) -> Result<Self, String> {
        let link = Link::connect(addr, invite)?;
        Ok(Self(Box::new(Network::DeviceHost(
            DeviceSlot::Dialed(link),
            Vec::new(),
        ))))
    }

    pub fn accept_host(link: Link) -> Self {
        Self(Box::new(Network::device_guest(link)))
    }

    pub fn join(addr: SocketAddr, invite: &str) -> Result<Self, String> {
        Network::connect(addr, invite).map(|net| Self(Box::new(net)))
    }

    pub fn rtt(&self) -> Option<std::time::Duration> {
        self.0.rtt()
    }

    pub fn join_progress(&self) -> Option<JoinProgress> {
        self.0.join_progress()
    }

    pub fn tick(
        &mut self,
        game: &mut Game,
        host: &mut dyn GameHost,
        ctx: &egui::Context,
        dt: f32,
        shift: bool,
    ) -> Result<(), String> {
        self.0.tick(game, host, ctx, dt, shift)
    }
}
