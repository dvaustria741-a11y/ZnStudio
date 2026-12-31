//! Consolidated integration tests for `rustudio-net` (1 linked binary instead of 3).

mod csg_transfer;
mod terrain_packets;
#[cfg(not(target_arch = "wasm32"))]
mod ws_udp_relay_e2e;
