//! Only advertise a lobby, never a game invitation or document name.
use super::*;
use std::net::{IpAddr, Ipv4Addr};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(super) enum DeviceKind {
    #[default]
    Phone,
    Tablet,
    Desktop,
}

impl DeviceKind {
    pub fn icon(self) -> &'static str {
        match self {
            Self::Phone => "device-mobile",
            Self::Tablet => "device-tablet",
            Self::Desktop => "device-desktop",
        }
    }

    pub fn noun(self) -> &'static str {
        match self {
            Self::Phone => "phone",
            Self::Tablet => "tablet",
            Self::Desktop => "computer",
        }
    }
}

#[derive(Clone, serde::Deserialize)]
pub(super) struct Computer {
    pub name: String,
    pub addr: SocketAddr,
    #[serde(default)]
    pub addrs: Vec<Ipv4Addr>,
    pub lobby: String,
}

impl Computer {
    pub fn display_name(&self) -> &str {
        let name = self.name.strip_prefix("Rustudio - ").unwrap_or(&self.name);
        name.strip_suffix(&format!(" ({})", self.addr.port()))
            .unwrap_or(name)
    }

    pub fn candidate_addrs(&self) -> Vec<SocketAddr> {
        let port = self.addr.port();
        let mut out = Vec::with_capacity(self.addrs.len().max(1));
        for &ip in &self.addrs {
            let addr = SocketAddr::new(IpAddr::V4(ip), port);
            if !out.contains(&addr) {
                out.push(addr);
            }
        }
        if !out.contains(&self.addr) {
            out.insert(0, self.addr);
        }
        out
    }
}

/// Race up to 4 candidate LAN addresses in parallel so multi-NIC machines
/// (Docker, WSL, VPN, VM bridges) connect on the first reachable IP immediately
/// instead of timing out on an unreachable virtual adapter.
pub(super) fn connect_any(addrs: Vec<SocketAddr>, invite: String) -> Result<Link, String> {
    connect_any_with_timeout(addrs, invite, Duration::from_secs(5))
}

pub(super) fn connect_any_with_timeout(
    addrs: Vec<SocketAddr>,
    invite: String,
    timeout: Duration,
) -> Result<Link, String> {
    let mut unique = Vec::new();
    for addr in addrs {
        if !unique.contains(&addr) {
            unique.push(addr);
        }
        if unique.len() >= 4 {
            break;
        }
    }
    if unique.is_empty() {
        return Err("No reachable LAN address found for this device.".into());
    }
    if unique.len() == 1 {
        return Link::connect_with_timeout(unique[0], &invite, timeout);
    }
    let count = unique.len();
    let (tx, rx) = mpsc::channel();
    for addr in unique {
        let tx = tx.clone();
        let invite = invite.clone();
        std::thread::spawn(move || {
            let _ = tx.send(Link::connect_with_timeout(addr, &invite, timeout));
        });
    }
    drop(tx);
    let mut last_err = "Could not reach the device on the local network.".to_string();
    for _ in 0..count {
        match rx.recv() {
            Ok(Ok(link)) => return Ok(link),
            Ok(Err(e)) => last_err = e,
            Err(_) => break,
        }
    }
    Err(last_err)
}

pub(super) fn sanitize_peer_name(raw: &str, fallback: &str) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .filter(|c| {
            !c.is_control()
                && !matches!(*c as u32, 0x200E..=0x200F | 0x202A..=0x202E | 0x2066..=0x2069)
        })
        .take(48)
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        fallback.to_owned()
    } else {
        trimmed.to_owned()
    }
}

pub(super) fn local_device_info() -> (String, DeviceKind) {
    #[cfg(target_os = "ios")]
    {
        ("iOS Device".to_owned(), DeviceKind::Phone)
    }
    #[cfg(target_os = "android")]
    {
        ("Android Device".to_owned(), DeviceKind::Phone)
    }
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        (advertised_name(), DeviceKind::Desktop)
    }
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
mod platform {
    use super::*;
    use mdns_sd::{Receiver, ServiceDaemon, ServiceEvent, ServiceInfo};
    const TYPE: &str = "_rustudio._udp.local.";

    const JOIN: &str = "_rustudio-join._udp.local.";

    // A Bonjour answer is untrusted. Only dial a high port on a directly
    // attached LAN, never an arbitrary destination supplied by a responder.
    fn nearby(ip: Ipv4Addr) -> bool {
        if !(ip.is_private() || ip.is_link_local()) {
            return false;
        }
        if_addrs::get_if_addrs().is_ok_and(|interfaces| {
            interfaces.iter().any(|iface| {
                let if_addrs::IfAddr::V4(v4) = &iface.addr else {
                    return false;
                };
                let mask = u32::from(v4.netmask);
                let network = u32::from(v4.ip) & mask;
                let subnet_broadcast = network | !mask;
                let candidate = u32::from(ip);
                mask != 0
                    && candidate & mask == network
                    && candidate != network
                    && candidate != subnet_broadcast
                    && Some(ip) != v4.broadcast
            })
        })
    }

    pub(in crate::device_play) fn local_lan_ipv4() -> Option<Ipv4Addr> {
        let mut candidates: Vec<(bool, Ipv4Addr)> = if_addrs::get_if_addrs()
            .ok()?
            .into_iter()
            .filter_map(|iface| {
                if iface.is_loopback() {
                    return None;
                }
                let if_addrs::IfAddr::V4(v4) = iface.addr else {
                    return None;
                };
                if !(v4.ip.is_private() || v4.ip.is_link_local()) {
                    return None;
                }
                let name = iface.name.to_ascii_lowercase();
                let virtual_iface = name.starts_with("docker")
                    || name.starts_with("br-")
                    || name.starts_with("veth")
                    || name.starts_with("virbr")
                    || name.starts_with("tun")
                    || name.starts_with("tap")
                    || name.starts_with("wg")
                    || name.starts_with("tailscale");
                Some((virtual_iface, v4.ip))
            })
            .collect();
        candidates.sort_by_key(|(virt, ip)| (*virt, !ip.is_private(), *ip));
        candidates.first().map(|(_, ip)| *ip)
    }

    #[cfg(unix)]
    fn unix_hostname() -> Option<String> {
        let mut buf = [0 as libc::c_char; 256];
        // SAFETY: `buf` is valid for writes of `buf.len()` bytes.
        if unsafe { libc::gethostname(buf.as_mut_ptr(), buf.len()) } != 0 {
            return None;
        }
        buf[buf.len() - 1] = 0;
        // SAFETY: `buf` is NUL-terminated above.
        let name = unsafe { std::ffi::CStr::from_ptr(buf.as_ptr()) }
            .to_str()
            .ok()?
            .trim();
        let short = name.strip_suffix(".local").unwrap_or(name);
        (!short.is_empty()).then(|| short.to_owned())
    }

    #[cfg(not(unix))]
    fn unix_hostname() -> Option<String> {
        None
    }

    pub(in crate::device_play) fn advertised_name() -> String {
        let raw = std::env::var("COMPUTERNAME")
            .or_else(|_| std::env::var("HOSTNAME"))
            .or_else(|_| std::fs::read_to_string("/etc/hostname"))
            .ok()
            .filter(|s| !s.trim().is_empty())
            .or_else(unix_hostname)
            .unwrap_or_else(|| "PC".into());
        let name: String = raw
            .trim()
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(*c, '-' | '_' | ' '))
            .take(28)
            .collect();
        let trimmed = name.trim();
        if trimmed.is_empty() {
            "PC".into()
        } else {
            trimmed.to_owned()
        }
    }

    pub struct Discovery {
        target: Option<String>,
        daemon: ServiceDaemon,
        registration: Option<String>,
        events: Option<Receiver<ServiceEvent>>,
        list: Vec<(String, Computer)>,
    }
    impl Discovery {
        fn new() -> Result<Self, String> {
            Ok(Self {
                daemon: ServiceDaemon::new().map_err(|e| e.to_string())?,
                target: None,
                registration: None,
                events: None,
                list: vec![],
            })
        }
        pub fn advertise(listener: &Listener) -> Result<Self, String> {
            let mut this = Self::new()?;
            this.target = Some(listener.invite());
            this.events = Some(this.daemon.browse(JOIN).map_err(|e| e.to_string())?);
            let name = advertised_name();
            let port = listener.addr().port();
            let label = format!("Rustudio - {name} ({port})");
            let service = ServiceInfo::new(
                TYPE,
                &label,
                &format!("rustudio-{port}.local."),
                "",
                port,
                &[("lobby", listener.invite().as_str())][..],
            )
            .map_err(|e| e.to_string())?
            .enable_addr_auto();
            this.registration = Some(service.get_fullname().into());
            this.daemon.register(service).map_err(|e| e.to_string())?;
            Ok(this)
        }
        pub fn request(listener: &Listener, target: &str) -> Result<Self, String> {
            let mut this = Self::new()?;
            let port = listener.addr().port();
            let invite = listener.invite();
            let tag = &invite[..invite.len().min(8)];
            let service = ServiceInfo::new(
                JOIN,
                &format!("Rustudio-{port}-{tag}"),
                &format!("device-{port}-{tag}.local."),
                "",
                port,
                &[("target", target), ("lobby", invite.as_str())][..],
            )
            .map_err(|e| e.to_string())?
            .enable_addr_auto();
            this.registration = Some(service.get_fullname().into());
            this.daemon.register(service).map_err(|e| e.to_string())?;
            Ok(this)
        }
        pub fn browse() -> Result<Self, String> {
            let mut this = Self::new()?;
            this.events = Some(this.daemon.browse(TYPE).map_err(|e| e.to_string())?);
            Ok(this)
        }
        pub fn list(&mut self) -> Result<Vec<Computer>, String> {
            let Some(rx) = &self.events else {
                return Ok(vec![]);
            };
            let kind = if self.target.is_some() { JOIN } else { TYPE };
            for event in rx.try_iter().take(32) {
                match event {
                    ServiceEvent::ServiceResolved(s) => {
                        if s.get_port() < 1024 {
                            continue;
                        }
                        if let Some(target) = &self.target {
                            if s.get_property_val_str("target") != Some(target.as_str()) {
                                continue;
                            }
                        }
                        let fullname = s.get_fullname().to_owned();
                        if self.registration.as_deref() == Some(fullname.as_str()) {
                            continue;
                        }
                        let name: String = fullname
                            .trim_end_matches(kind)
                            .trim_end_matches('.')
                            .to_owned();
                        self.list.retain(|(f, _)| f != &fullname);
                        if let Some(lobby) = s.get_property_val_str("lobby") {
                            // A single editor may announce on several adapters.
                            // Keep all directly attached LAN addresses, prefer primary
                            // RFC1918 LAN adapters over virtual bridges/link-local.
                            let primary = local_lan_ipv4();
                            let mut addrs: Vec<Ipv4Addr> = s
                                .get_addresses_v4()
                                .into_iter()
                                .filter(|ip| nearby(*ip))
                                .collect();
                            addrs.sort_by_key(|ip| {
                                let same_slash24 = primary.is_some_and(|p| {
                                    p.octets()[..3] == ip.octets()[..3]
                                });
                                (!same_slash24, !ip.is_private(), *ip)
                            });
                            addrs.dedup();
                            if let Some(&ip) = addrs.first() {
                                if self.list.len() < 32 {
                                    self.list.push((
                                        fullname,
                                        Computer {
                                            name: name.into(),
                                            addr: (ip, s.get_port()).into(),
                                            addrs,
                                            lobby: lobby.into(),
                                        },
                                    ));
                                }
                            }
                        }
                    }
                    ServiceEvent::ServiceRemoved(_, full) => {
                        self.list.retain(|(f, _)| f != &full);
                    }
                    _ => (),
                }
            }
            Ok(self.list.iter().map(|(_, pc)| pc.clone()).collect())
        }
    }
    impl Drop for Discovery {
        fn drop(&mut self) {
            if let Some(name) = &self.registration {
                if let Ok(rx) = self.daemon.unregister(name) {
                    let _ = rx.recv_timeout(Duration::from_millis(80));
                }
            }
            let _ = self.daemon.shutdown();
        }
    }
}

#[cfg(any(target_os = "android", target_os = "ios"))]
mod platform {
    use super::*;
    #[cfg(target_os = "android")]
    use rustudio_core::android_ffi as native;
    #[cfg(target_os = "ios")]
    use rustudio_core::ios_ffi as native;

    enum Mode {
        Browse,
        Request,
    }

    pub struct Discovery(Mode);

    impl Discovery {
        pub fn request(listener: &Listener, target: &str) -> Result<Self, String> {
            native::device_request(listener.addr().port(), target, &listener.invite());
            Ok(Self(Mode::Request))
        }
        pub fn browse() -> Result<Self, String> {
            native::browse_devices(true);
            Ok(Self(Mode::Browse))
        }
        pub fn list(&mut self) -> Result<Vec<Computer>, String> {
            let result = native::nearby_devices();
            let raw: Vec<serde_json::Value> = serde_json::from_str(&result).map_err(|_| {
                "Local discovery failed. Check local network access and retry.".to_string()
            })?;
            let mut out = Vec::new();
            for item in raw {
                if out.len() >= 32 {
                    break;
                }
                let Ok(mut pc) = serde_json::from_value::<Computer>(item) else {
                    continue;
                };
                if pc.addr.port() < 1024 {
                    continue;
                }
                let IpAddr::V4(ip) = pc.addr.ip() else {
                    continue;
                };
                if !(ip.is_private() || ip.is_link_local()) {
                    continue;
                }
                pc.addrs.retain(|a| a.is_private() || a.is_link_local());
                if !pc.addrs.contains(&ip) {
                    pc.addrs.insert(0, ip);
                }
                out.push(pc);
            }
            Ok(out)
        }
    }
    impl Drop for Discovery {
        fn drop(&mut self) {
            match self.0 {
                Mode::Browse => native::browse_devices(false),
                Mode::Request => native::device_request(0, "", ""),
            }
        }
    }
}
#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub(super) use platform::{advertised_name, local_lan_ipv4};
pub(super) use platform::Discovery;
