//! Cross-platform OS clipboard support for Roblox Studio instances.
//!
//! Roblox Studio serialises copied instances as raw binary `.rbxm` bytes (no
//! wrapper header) under the MIME type `application/x-roblox-studio`, and on
//! paste accepts either binary `.rbxm` or XML `.rbxmx` bytes under that same
//! MIME type.
//!
//! Platform format mapping (matching Qt5, which Roblox Studio uses):
//! - **Linux (Wayland):** `application/x-roblox-studio` via
//!   `ext_data_control_manager_v1` / `zwlr_data_control_manager_v1`, with a
//!   `wl_data_device_manager` fallback on the app's `wl_display` (GNOME/Mutter).
//! - **Linux (X11):** `application/x-roblox-studio` selection target via `x11rb`
//!   (supports ICCCM `INCR` for multi-megabyte models; bridges directly with
//!   Wine/Vinegar `winex11.drv`).
//! - **Windows:** `RegisterClipboardFormatW("application/x-roblox-studio")`.
//! - **macOS:** `NSPasteboard` UTI `com.trolltech.anymime.application--x-roblox-studio`
//!   (Qt5's `QMacPasteboardMimeAny` encoding of `application/x-roblox-studio`).
//! - **Web / Android / headless:** returns `false` / `None` so the editor falls
//!   back to its in-memory clipboard.

use std::sync::atomic::{AtomicU8, Ordering};

/// MIME type used by Roblox Studio for copied instances.
pub const ROBLOX_STUDIO_MIME: &str = "application/x-roblox-studio";

/// Pending paste shortcut captured by [`crate::native_loop`] before `egui-winit`
/// can drop `Ctrl+V` when the OS clipboard holds only custom binary data (no
/// `text/plain`).
///
/// Encoding: `0` = none, `1` = Paste (`Shift` not held), `2` = Paste Into
/// (`Shift` held).
static PENDING_PASTE_KEY: AtomicU8 = AtomicU8::new(0);

/// Records a raw OS paste shortcut (`Ctrl+V` / `Cmd+V` / `Ctrl+Shift+V`).
#[cfg(not(target_arch = "wasm32"))]
pub fn note_paste_key(shift: bool) {
    PENDING_PASTE_KEY.store(if shift { 2 } else { 1 }, Ordering::Release);
}

/// Consumes any paste shortcut recorded since the previous frame.
/// Returns `Some(shift_held)` if one was pressed.
pub fn take_pending_paste_key() -> Option<bool> {
    match PENDING_PASTE_KEY.swap(0, Ordering::AcqRel) {
        1 => Some(false),
        2 => Some(true),
        _ => None,
    }
}

/// Registers the application's native Wayland `wl_display` pointer so the Linux
/// backend can fall back to core `wl_data_device_manager` on compositors without
/// `ext_data_control_v1` / `zwlr_data_control_v1` (such as GNOME/Mutter).
///
/// # Safety
/// `display_ptr` must be a valid `*mut wl_display` that stays alive for the
/// lifetime of the process (as winit's root display does).
#[allow(unused_variables)]
pub unsafe fn init_wayland_display(display_ptr: *mut std::ffi::c_void) {
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "android"), not(target_os = "ios")))]
    linux::init_wayland_display(display_ptr);
}

/// Unit tests copy and paste in memory, never through the developer's own
/// clipboard; only the ignored live test turns this on.
#[cfg(test)]
static LIVE_IN_TESTS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn disabled() -> bool {
    #[cfg(test)]
    return !LIVE_IN_TESTS.load(Ordering::Relaxed);
    #[cfg(not(test))]
    false
}

/// Publishes raw `.rbxm` instance bytes to the OS clipboard under
/// [`ROBLOX_STUDIO_MIME`]. Returns `true` if the OS clipboard accepted them.
pub fn set_roblox_instances(bytes: &[u8]) -> bool {
    if bytes.is_empty() || disabled() {
        return false;
    }
    imp::set_roblox_instances(bytes)
}

/// Reads raw `.rbxm` / `.rbxmx` bytes from the OS clipboard under
/// [`ROBLOX_STUDIO_MIME`], if present.
pub fn get_roblox_instances() -> Option<Vec<u8>> {
    if disabled() {
        return None;
    }
    imp::get_roblox_instances()
}

/// Fast check for whether the OS clipboard currently advertises
/// [`ROBLOX_STUDIO_MIME`]. Safe to call during UI frame rendering (cached).
pub fn has_roblox_instances() -> bool {
    !disabled() && imp::has_roblox_instances()
}

/// Invalidates any short-lived probe cache (e.g. when the window regains focus
/// after the user copied something in Roblox Studio).
pub fn invalidate_probe_cache() {
    imp::invalidate_probe_cache();
}

// =============================================================================
// Linux (Wayland data-control / core wl_data_device + X11 via x11rb)
// =============================================================================

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "android"), not(target_os = "ios")))]
mod linux {
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicPtr, Ordering};
    use std::sync::OnceLock;

    static FOREIGN_WL_DISPLAY: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
    static BACKEND: OnceLock<Option<LinuxBackend>> = OnceLock::new();

    pub(super) fn init_wayland_display(display_ptr: *mut c_void) {
        if !display_ptr.is_null() {
            let _ = FOREIGN_WL_DISPLAY.compare_exchange(
                std::ptr::null_mut(),
                display_ptr,
                Ordering::Release,
                Ordering::Relaxed,
            );
        }
    }

    enum LinuxBackend {
        Wayland(wayland::WaylandClipboard),
        X11(x11::X11Clipboard),
    }

    fn backend() -> Option<&'static LinuxBackend> {
        BACKEND
            .get_or_init(|| {
                let has_wayland = std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty());
                if has_wayland {
                    if let Some(wl) = wayland::WaylandClipboard::new(FOREIGN_WL_DISPLAY.load(Ordering::Acquire)) {
                        return Some(LinuxBackend::Wayland(wl));
                    }
                }
                let has_x11 = std::env::var_os("DISPLAY").is_some_and(|v| !v.is_empty());
                if has_x11 {
                    if let Some(x) = x11::X11Clipboard::new() {
                        return Some(LinuxBackend::X11(x));
                    }
                }
                None
            })
            .as_ref()
    }

    pub(super) fn set_roblox_instances(bytes: &[u8]) -> bool {
        match backend() {
            Some(LinuxBackend::Wayland(wl)) => wl.set(bytes),
            Some(LinuxBackend::X11(x)) => x.set(bytes),
            None => false,
        }
    }

    pub(super) fn get_roblox_instances() -> Option<Vec<u8>> {
        match backend() {
            Some(LinuxBackend::Wayland(wl)) => wl.get(),
            Some(LinuxBackend::X11(x)) => x.get(),
            None => None,
        }
    }

    pub(super) fn has_roblox_instances() -> bool {
        match backend() {
            Some(LinuxBackend::Wayland(wl)) => wl.has(),
            Some(LinuxBackend::X11(x)) => x.has(),
            None => false,
        }
    }

    pub(super) fn invalidate_probe_cache() {
        if let Some(LinuxBackend::X11(x)) = BACKEND.get().and_then(Option::as_ref) {
            x.invalidate_probe_cache();
        }
    }

    // -------------------------------------------------------------------------
    // Wayland backend: ext_data_control_v1 -> zwlr_data_control_v1 -> wl_data_device
    // -------------------------------------------------------------------------
    mod wayland {
        use std::collections::HashMap;
        use std::ffi::c_void;
        use std::fs::File;
        use std::io::{Read, Write};
        use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd, RawFd};
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::{mpsc, Arc};
        use std::time::{Duration, Instant};

        use wayland_client::backend::{Backend, ObjectId};
        use wayland_client::globals::{registry_queue_init, GlobalListContents};
        use wayland_client::protocol::{
            wl_data_device::{self, WlDataDevice},
            wl_data_device_manager::WlDataDeviceManager,
            wl_data_offer::{self, WlDataOffer},
            wl_data_source::{self, WlDataSource},
            wl_keyboard::{self, WlKeyboard},
            wl_pointer::{self, WlPointer},
            wl_registry,
            wl_seat::{self, WlSeat},
        };
        use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle};
        use wayland_protocols::ext::data_control::v1::client::{
            ext_data_control_device_v1::{self, ExtDataControlDeviceV1},
            ext_data_control_manager_v1::ExtDataControlManagerV1,
            ext_data_control_offer_v1::{self, ExtDataControlOfferV1},
            ext_data_control_source_v1::{self, ExtDataControlSourceV1},
        };
        use wayland_protocols_wlr::data_control::v1::client::{
            zwlr_data_control_device_v1::{self, ZwlrDataControlDeviceV1},
            zwlr_data_control_manager_v1::ZwlrDataControlManagerV1,
            zwlr_data_control_offer_v1::{self, ZwlrDataControlOfferV1},
            zwlr_data_control_source_v1::{self, ZwlrDataControlSourceV1},
        };

        use crate::os_clipboard::ROBLOX_STUDIO_MIME;

        enum Cmd {
            Set(Arc<[u8]>, mpsc::Sender<bool>),
            Get(mpsc::Sender<Option<Vec<u8>>>),
        }

        pub(super) struct WaylandClipboard {
            tx: mpsc::Sender<Cmd>,
            wake_tx: OwnedFd,
            has_roblox: Arc<AtomicBool>,
        }

        impl WaylandClipboard {
            pub(super) fn new(foreign_display: *mut c_void) -> Option<Self> {
                let (wake_rx, wake_tx) = make_nonblocking_pipe()?;
                let (cmd_tx, cmd_rx) = mpsc::channel();
                let has_roblox = Arc::new(AtomicBool::new(false));
                let has_flag = Arc::clone(&has_roblox);
                let (init_tx, init_rx) = mpsc::channel::<bool>();
                let foreign_addr = foreign_display as usize;

                std::thread::Builder::new()
                    .name("rustudio-wl-clip".into())
                    .spawn(move || {
                        run_worker(foreign_addr as *mut c_void, wake_rx, cmd_rx, has_flag, init_tx);
                    })
                    .ok()?;

                if init_rx.recv_timeout(Duration::from_secs(2)).ok() == Some(true) {
                    Some(Self { tx: cmd_tx, wake_tx, has_roblox })
                } else {
                    None
                }
            }

            fn wake(&self) {
                let b = [1u8];
                // SAFETY: valid open pipe write fd, 1-byte nonblocking write.
                unsafe {
                    libc::write(self.wake_tx.as_raw_fd(), b.as_ptr().cast(), 1);
                }
            }

            pub(super) fn set(&self, bytes: &[u8]) -> bool {
                let (reply_tx, reply_rx) = mpsc::channel();
                let data: Arc<[u8]> = Arc::from(bytes);
                if self.tx.send(Cmd::Set(data, reply_tx)).is_err() {
                    return false;
                }
                self.wake();
                reply_rx.recv_timeout(Duration::from_millis(500)).unwrap_or(false)
            }

            pub(super) fn get(&self) -> Option<Vec<u8>> {
                let (reply_tx, reply_rx) = mpsc::channel();
                if self.tx.send(Cmd::Get(reply_tx)).is_err() {
                    return None;
                }
                self.wake();
                reply_rx.recv_timeout(Duration::from_secs(6)).ok().flatten()
            }

            pub(super) fn has(&self) -> bool {
                self.has_roblox.load(Ordering::Acquire)
            }
        }

        enum Protocol {
            Ext {
                manager: ExtDataControlManagerV1,
                device: ExtDataControlDeviceV1,
                owned_source: Option<ExtDataControlSourceV1>,
                current_offer: Option<ExtDataControlOfferV1>,
            },
            Wlr {
                manager: ZwlrDataControlManagerV1,
                device: ZwlrDataControlDeviceV1,
                owned_source: Option<ZwlrDataControlSourceV1>,
                current_offer: Option<ZwlrDataControlOfferV1>,
            },
            Core {
                manager: WlDataDeviceManager,
                device: WlDataDevice,
                owned_source: Option<WlDataSource>,
                current_offer: Option<WlDataOffer>,
                _keyboard: Option<WlKeyboard>,
                _pointer: Option<WlPointer>,
                last_serial: u32,
            },
        }

        struct State {
            proto: Protocol,
            has_roblox: Arc<AtomicBool>,
            owned_data: Option<Arc<[u8]>>,
            /// Pending/known offers indexed by Wayland object ID -> advertises ROBLOX_STUDIO_MIME.
            offer_has_roblox: HashMap<ObjectId, bool>,
            finished: bool,
        }

        impl State {
            fn refresh_flag(&self) {
                let has_offer = match &self.proto {
                    Protocol::Ext { current_offer, .. } => current_offer.is_some(),
                    Protocol::Wlr { current_offer, .. } => current_offer.is_some(),
                    Protocol::Core { current_offer, .. } => current_offer.is_some(),
                };
                self.has_roblox
                    .store(self.owned_data.is_some() || has_offer, Ordering::Release);
            }

            fn handle_set(&mut self, data: Arc<[u8]>, qh: &QueueHandle<Self>, conn: &Connection) -> bool {
                self.owned_data = Some(Arc::clone(&data));
                match &mut self.proto {
                    Protocol::Ext { manager, device, owned_source, .. } => {
                        let source = manager.create_data_source(qh, data);
                        source.offer(ROBLOX_STUDIO_MIME.to_string());
                        device.set_selection(Some(&source));
                        if let Some(old) = owned_source.replace(source) {
                            old.destroy();
                        }
                    }
                    Protocol::Wlr { manager, device, owned_source, .. } => {
                        let source = manager.create_data_source(qh, data);
                        source.offer(ROBLOX_STUDIO_MIME.to_string());
                        device.set_selection(Some(&source));
                        if let Some(old) = owned_source.replace(source) {
                            old.destroy();
                        }
                    }
                    Protocol::Core { manager, device, owned_source, last_serial, .. } => {
                        let source = manager.create_data_source(qh, data);
                        source.offer(ROBLOX_STUDIO_MIME.to_string());
                        device.set_selection(Some(&source), *last_serial);
                        if let Some(old) = owned_source.replace(source) {
                            old.destroy();
                        }
                    }
                }
                let _ = conn.flush();
                self.refresh_flag();
                true
            }

            fn handle_get(&self, reply: mpsc::Sender<Option<Vec<u8>>>, conn: &Connection) {
                if let Some(owned) = &self.owned_data {
                    let _ = reply.send(Some(owned.to_vec()));
                    return;
                }
                let Some((read_fd, write_fd)) = make_blocking_pipe() else {
                    let _ = reply.send(None);
                    return;
                };
                match &self.proto {
                    Protocol::Ext { current_offer: Some(offer), .. } => {
                        offer.receive(ROBLOX_STUDIO_MIME.to_string(), write_fd.as_fd());
                    }
                    Protocol::Wlr { current_offer: Some(offer), .. } => {
                        offer.receive(ROBLOX_STUDIO_MIME.to_string(), write_fd.as_fd());
                    }
                    Protocol::Core { current_offer: Some(offer), .. } => {
                        offer.receive(ROBLOX_STUDIO_MIME.to_string(), write_fd.as_fd());
                    }
                    _ => {
                        let _ = reply.send(None);
                        return;
                    }
                }
                let _ = conn.flush();
                // Close our write end immediately so the reader sees EOF once the
                // selection owner finishes writing.
                drop(write_fd);

                let _ = std::thread::Builder::new()
                    .name("rustudio-wl-read".into())
                    .spawn(move || {
                        let data = read_fd_with_timeout(read_fd, Duration::from_secs(5));
                        let _ = reply.send(data.filter(|b| !b.is_empty()));
                    });
            }
        }

        fn run_worker(
            foreign_display: *mut c_void,
            wake_rx: OwnedFd,
            cmd_rx: mpsc::Receiver<Cmd>,
            has_roblox: Arc<AtomicBool>,
            init_tx: mpsc::Sender<bool>,
        ) {
            let Some((conn, mut queue, mut state)) = connect_wayland(foreign_display, has_roblox) else {
                let _ = init_tx.send(false);
                return;
            };
            // Do one initial roundtrip so any existing clipboard selection offer
            // is populated before we report ready.
            let _ = queue.roundtrip(&mut state);
            let _ = init_tx.send(true);

            let qh = queue.handle();
            let wake_fd = wake_rx.as_raw_fd();

            loop {
                while let Ok(cmd) = cmd_rx.try_recv() {
                    match cmd {
                        Cmd::Set(data, reply) => {
                            let ok = state.handle_set(data, &qh, &conn);
                            let _ = reply.send(ok);
                        }
                        Cmd::Get(reply) => state.handle_get(reply, &conn),
                    }
                }
                if queue.dispatch_pending(&mut state).is_err() || state.finished {
                    break;
                }
                if conn.flush().is_err() {
                    break;
                }

                if let Some(guard) = queue.prepare_read() {
                    let wl_fd = guard.connection_fd().as_raw_fd();
                    let mut fds = [
                        libc::pollfd { fd: wl_fd, events: libc::POLLIN, revents: 0 },
                        libc::pollfd { fd: wake_fd, events: libc::POLLIN, revents: 0 },
                    ];
                    // SAFETY: valid pollfd array of length 2.
                    let rc = unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) };
                    if rc < 0 {
                        let err = std::io::Error::last_os_error();
                        if err.kind() == std::io::ErrorKind::Interrupted {
                            continue;
                        }
                        break;
                    }
                    if (fds[0].revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL)) != 0 {
                        break;
                    }
                    if (fds[0].revents & libc::POLLIN) != 0 {
                        if let Err(wayland_client::backend::WaylandError::Io(e)) = guard.read() {
                            if e.kind() != std::io::ErrorKind::WouldBlock {
                                break;
                            }
                        }
                    } else {
                        drop(guard);
                    }
                    if (fds[1].revents & libc::POLLIN) != 0 {
                        drain_nonblocking_fd(wake_fd);
                    }
                }
            }
        }

        fn connect_wayland(
            foreign_display: *mut c_void,
            has_roblox: Arc<AtomicBool>,
        ) -> Option<(Connection, EventQueue<State>, State)> {
            // Prefer an independent connection with ext_data_control_v1 or
            // zwlr_data_control_v1 (no focus/serial requirements).
            if let Ok(conn) = Connection::connect_to_env() {
                if let Ok((globals, queue)) = registry_queue_init::<State>(&conn) {
                    let qh = queue.handle();
                    if let Ok(seat) = globals.bind::<WlSeat, _, _>(&qh, 1..=9, ()) {
                        if let Ok(manager) = globals.bind::<ExtDataControlManagerV1, _, _>(&qh, 1..=1, ()) {
                            let device = manager.get_data_device(&seat, &qh, ());
                            return Some((
                                conn,
                                queue,
                                State {
                                    proto: Protocol::Ext {
                                        manager,
                                        device,
                                        owned_source: None,
                                        current_offer: None,
                                    },
                                    has_roblox,
                                    owned_data: None,
                                    offer_has_roblox: HashMap::new(),
                                    finished: false,
                                },
                            ));
                        }
                        if let Ok(manager) = globals.bind::<ZwlrDataControlManagerV1, _, _>(&qh, 1..=2, ()) {
                            let device = manager.get_data_device(&seat, &qh, ());
                            return Some((
                                conn,
                                queue,
                                State {
                                    proto: Protocol::Wlr {
                                        manager,
                                        device,
                                        owned_source: None,
                                        current_offer: None,
                                    },
                                    has_roblox,
                                    owned_data: None,
                                    offer_has_roblox: HashMap::new(),
                                    finished: false,
                                },
                            ));
                        }
                    }
                }
            }

            // Fallback for GNOME/Mutter: bind core wl_data_device_manager on the
            // application's own wl_display so it shares focus with the window.
            if !foreign_display.is_null() {
                // SAFETY: caller guarantees `foreign_display` is winit's live `wl_display`.
                let backend = unsafe { Backend::from_foreign_display(foreign_display.cast()) };
                let conn = Connection::from_backend(backend);
                if let Ok((globals, queue)) = registry_queue_init::<State>(&conn) {
                    let qh = queue.handle();
                    if let (Ok(seat), Ok(manager)) = (
                        globals.bind::<WlSeat, _, _>(&qh, 1..=9, ()),
                        globals.bind::<WlDataDeviceManager, _, _>(&qh, 1..=3, ()),
                    ) {
                        let device = manager.get_data_device(&seat, &qh, ());
                        return Some((
                            conn,
                            queue,
                            State {
                                proto: Protocol::Core {
                                    manager,
                                    device,
                                    owned_source: None,
                                    current_offer: None,
                                    _keyboard: None,
                                    _pointer: None,
                                    last_serial: 0,
                                },
                                has_roblox,
                                owned_data: None,
                                offer_has_roblox: HashMap::new(),
                                finished: false,
                            },
                        ));
                    }
                }
            }
            None
        }

        fn spawn_send_writer(fd: OwnedFd, data: Arc<[u8]>) {
            let _ = std::thread::Builder::new()
                .name("rustudio-wl-send".into())
                .spawn(move || {
                    let mut file = File::from(fd);
                    let _ = file.write_all(&data);
                });
        }

        fn make_nonblocking_pipe() -> Option<(OwnedFd, OwnedFd)> {
            let mut fds = [0 as libc::c_int; 2];
            // SAFETY: valid 2-element int array.
            if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) } != 0 {
                return None;
            }
            // SAFETY: `pipe2` succeeded and returned two newly opened fds.
            unsafe { Some((OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1]))) }
        }

        fn make_blocking_pipe() -> Option<(OwnedFd, OwnedFd)> {
            let mut fds = [0 as libc::c_int; 2];
            // SAFETY: valid 2-element int array.
            if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
                return None;
            }
            // SAFETY: `pipe2` succeeded and returned two newly opened fds.
            unsafe { Some((OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1]))) }
        }

        fn drain_nonblocking_fd(fd: RawFd) {
            let mut buf = [0u8; 64];
            loop {
                // SAFETY: nonblocking read into stack buffer.
                let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
                if n <= 0 {
                    break;
                }
            }
        }

        fn read_fd_with_timeout(fd: OwnedFd, timeout: Duration) -> Option<Vec<u8>> {
            let raw = fd.as_raw_fd();
            // Switch read end to non-blocking so we can bound waits with poll().
            // SAFETY: valid fd.
            unsafe {
                let flags = libc::fcntl(raw, libc::F_GETFL);
                if flags >= 0 {
                    libc::fcntl(raw, libc::F_SETFL, flags | libc::O_NONBLOCK);
                }
            }
            let mut file = File::from(fd);
            let mut out = Vec::new();
            let mut chunk = [0u8; 65536];
            let deadline = Instant::now() + timeout;

            loop {
                match file.read(&mut chunk) {
                    Ok(0) => return Some(out),
                    Ok(n) => out.extend_from_slice(&chunk[..n]),
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                            return None;
                        };
                        let ms = rem.as_millis().min(i32::MAX as u128) as libc::c_int;
                        let mut pfd = libc::pollfd { fd: raw, events: libc::POLLIN, revents: 0 };
                        // SAFETY: valid pollfd pointer of length 1.
                        let rc = unsafe { libc::poll(&mut pfd, 1, ms) };
                        if rc <= 0 {
                            return None;
                        }
                    }
                    Err(_) => return None,
                }
            }
        }

        // --- Wayland Dispatch implementations ---

        impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
            fn event(
                _: &mut Self,
                _: &wl_registry::WlRegistry,
                _: wl_registry::Event,
                _: &GlobalListContents,
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }

        impl Dispatch<WlSeat, ()> for State {
            fn event(
                state: &mut Self,
                seat: &WlSeat,
                event: wl_seat::Event,
                _: &(),
                _: &Connection,
                qh: &QueueHandle<Self>,
            ) {
                if let wl_seat::Event::Capabilities { capabilities: wayland_client::WEnum::Value(caps) } = event {
                    if let Protocol::Core { _keyboard, _pointer, .. } = &mut state.proto {
                        if caps.contains(wl_seat::Capability::Keyboard) && _keyboard.is_none() {
                            *_keyboard = Some(seat.get_keyboard(qh, ()));
                        }
                        if caps.contains(wl_seat::Capability::Pointer) && _pointer.is_none() {
                            *_pointer = Some(seat.get_pointer(qh, ()));
                        }
                    }
                }
            }
        }

        impl Dispatch<WlKeyboard, ()> for State {
            fn event(
                state: &mut Self,
                _: &WlKeyboard,
                event: wl_keyboard::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                let serial = match event {
                    wl_keyboard::Event::Enter { serial, .. }
                    | wl_keyboard::Event::Key { serial, .. }
                    | wl_keyboard::Event::Modifiers { serial, .. } => Some(serial),
                    _ => None,
                };
                if let (Some(s), Protocol::Core { last_serial, .. }) = (serial, &mut state.proto) {
                    *last_serial = s;
                }
            }
        }

        impl Dispatch<WlPointer, ()> for State {
            fn event(
                state: &mut Self,
                _: &WlPointer,
                event: wl_pointer::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                let serial = match event {
                    wl_pointer::Event::Enter { serial, .. }
                    | wl_pointer::Event::Button { serial, .. } => Some(serial),
                    _ => None,
                };
                if let (Some(s), Protocol::Core { last_serial, .. }) = (serial, &mut state.proto) {
                    *last_serial = s;
                }
            }
        }

        // ext_data_control_v1
        impl Dispatch<ExtDataControlManagerV1, ()> for State {
            fn event(_: &mut Self, _: &ExtDataControlManagerV1, _: <ExtDataControlManagerV1 as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
        }

        impl Dispatch<ExtDataControlDeviceV1, ()> for State {
            fn event(
                state: &mut Self,
                _: &ExtDataControlDeviceV1,
                event: ext_data_control_device_v1::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                match event {
                    ext_data_control_device_v1::Event::DataOffer { id } => {
                        state.offer_has_roblox.insert(id.id(), false);
                    }
                    ext_data_control_device_v1::Event::Selection { id } => {
                        if let Protocol::Ext { current_offer, .. } = &mut state.proto {
                            if let Some(old) = current_offer.take() {
                                state.offer_has_roblox.remove(&old.id());
                                old.destroy();
                            }
                            if let Some(offer) = id {
                                let has = state.offer_has_roblox.remove(&offer.id()).unwrap_or(false);
                                if has {
                                    *current_offer = Some(offer);
                                } else {
                                    offer.destroy();
                                }
                            }
                        }
                        state.refresh_flag();
                    }
                    ext_data_control_device_v1::Event::PrimarySelection { id } => {
                        if let Some(offer) = id {
                            state.offer_has_roblox.remove(&offer.id());
                            offer.destroy();
                        }
                    }
                    ext_data_control_device_v1::Event::Finished => {
                        state.finished = true;
                    }
                    _ => {}
                }
            }

            wayland_client::event_created_child!(State, ExtDataControlDeviceV1, [
                ext_data_control_device_v1::EVT_DATA_OFFER_OPCODE => (ExtDataControlOfferV1, ()),
            ]);
        }

        impl Dispatch<ExtDataControlOfferV1, ()> for State {
            fn event(
                state: &mut Self,
                offer: &ExtDataControlOfferV1,
                event: ext_data_control_offer_v1::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let ext_data_control_offer_v1::Event::Offer { mime_type } = event {
                    if mime_type == ROBLOX_STUDIO_MIME {
                        state.offer_has_roblox.insert(offer.id(), true);
                    }
                }
            }
        }

        impl Dispatch<ExtDataControlSourceV1, Arc<[u8]>> for State {
            fn event(
                state: &mut Self,
                source: &ExtDataControlSourceV1,
                event: ext_data_control_source_v1::Event,
                data: &Arc<[u8]>,
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                match event {
                    ext_data_control_source_v1::Event::Send { mime_type, fd } => {
                        if mime_type == ROBLOX_STUDIO_MIME {
                            spawn_send_writer(fd, Arc::clone(data));
                        }
                    }
                    ext_data_control_source_v1::Event::Cancelled => {
                        if let Protocol::Ext { owned_source, .. } = &mut state.proto {
                            if owned_source.as_ref().is_some_and(|s| s.id() == source.id()) {
                                *owned_source = None;
                                state.owned_data = None;
                            }
                        }
                        source.destroy();
                        state.refresh_flag();
                    }
                    _ => {}
                }
            }
        }

        // zwlr_data_control_v1
        impl Dispatch<ZwlrDataControlManagerV1, ()> for State {
            fn event(_: &mut Self, _: &ZwlrDataControlManagerV1, _: <ZwlrDataControlManagerV1 as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
        }

        impl Dispatch<ZwlrDataControlDeviceV1, ()> for State {
            fn event(
                state: &mut Self,
                _: &ZwlrDataControlDeviceV1,
                event: zwlr_data_control_device_v1::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                match event {
                    zwlr_data_control_device_v1::Event::DataOffer { id } => {
                        state.offer_has_roblox.insert(id.id(), false);
                    }
                    zwlr_data_control_device_v1::Event::Selection { id } => {
                        if let Protocol::Wlr { current_offer, .. } = &mut state.proto {
                            if let Some(old) = current_offer.take() {
                                state.offer_has_roblox.remove(&old.id());
                                old.destroy();
                            }
                            if let Some(offer) = id {
                                let has = state.offer_has_roblox.remove(&offer.id()).unwrap_or(false);
                                if has {
                                    *current_offer = Some(offer);
                                } else {
                                    offer.destroy();
                                }
                            }
                        }
                        state.refresh_flag();
                    }
                    zwlr_data_control_device_v1::Event::PrimarySelection { id } => {
                        if let Some(offer) = id {
                            state.offer_has_roblox.remove(&offer.id());
                            offer.destroy();
                        }
                    }
                    zwlr_data_control_device_v1::Event::Finished => {
                        state.finished = true;
                    }
                    _ => {}
                }
            }

            wayland_client::event_created_child!(State, ZwlrDataControlDeviceV1, [
                zwlr_data_control_device_v1::EVT_DATA_OFFER_OPCODE => (ZwlrDataControlOfferV1, ()),
            ]);
        }

        impl Dispatch<ZwlrDataControlOfferV1, ()> for State {
            fn event(
                state: &mut Self,
                offer: &ZwlrDataControlOfferV1,
                event: zwlr_data_control_offer_v1::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let zwlr_data_control_offer_v1::Event::Offer { mime_type } = event {
                    if mime_type == ROBLOX_STUDIO_MIME {
                        state.offer_has_roblox.insert(offer.id(), true);
                    }
                }
            }
        }

        impl Dispatch<ZwlrDataControlSourceV1, Arc<[u8]>> for State {
            fn event(
                state: &mut Self,
                source: &ZwlrDataControlSourceV1,
                event: zwlr_data_control_source_v1::Event,
                data: &Arc<[u8]>,
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                match event {
                    zwlr_data_control_source_v1::Event::Send { mime_type, fd } => {
                        if mime_type == ROBLOX_STUDIO_MIME {
                            spawn_send_writer(fd, Arc::clone(data));
                        }
                    }
                    zwlr_data_control_source_v1::Event::Cancelled => {
                        if let Protocol::Wlr { owned_source, .. } = &mut state.proto {
                            if owned_source.as_ref().is_some_and(|s| s.id() == source.id()) {
                                *owned_source = None;
                                state.owned_data = None;
                            }
                        }
                        source.destroy();
                        state.refresh_flag();
                    }
                    _ => {}
                }
            }
        }

        // Core wl_data_device_manager fallback (GNOME/Mutter)
        impl Dispatch<WlDataDeviceManager, ()> for State {
            fn event(_: &mut Self, _: &WlDataDeviceManager, _: <WlDataDeviceManager as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
        }

        impl Dispatch<WlDataDevice, ()> for State {
            fn event(
                state: &mut Self,
                _: &WlDataDevice,
                event: wl_data_device::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                match event {
                    wl_data_device::Event::DataOffer { id } => {
                        state.offer_has_roblox.insert(id.id(), false);
                    }
                    wl_data_device::Event::Selection { id } => {
                        if let Protocol::Core { current_offer, .. } = &mut state.proto {
                            if let Some(old) = current_offer.take() {
                                state.offer_has_roblox.remove(&old.id());
                                old.destroy();
                            }
                            if let Some(offer) = id {
                                let has = state.offer_has_roblox.remove(&offer.id()).unwrap_or(false);
                                if has {
                                    *current_offer = Some(offer);
                                } else {
                                    offer.destroy();
                                }
                            }
                        }
                        state.refresh_flag();
                    }
                    _ => {}
                }
            }

            wayland_client::event_created_child!(State, WlDataDevice, [
                wl_data_device::EVT_DATA_OFFER_OPCODE => (WlDataOffer, ()),
            ]);
        }

        impl Dispatch<WlDataOffer, ()> for State {
            fn event(
                state: &mut Self,
                offer: &WlDataOffer,
                event: wl_data_offer::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let wl_data_offer::Event::Offer { mime_type } = event {
                    if mime_type == ROBLOX_STUDIO_MIME {
                        state.offer_has_roblox.insert(offer.id(), true);
                    }
                }
            }
        }

        impl Dispatch<WlDataSource, Arc<[u8]>> for State {
            fn event(
                state: &mut Self,
                source: &WlDataSource,
                event: wl_data_source::Event,
                data: &Arc<[u8]>,
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                match event {
                    wl_data_source::Event::Send { mime_type, fd } => {
                        if mime_type == ROBLOX_STUDIO_MIME {
                            spawn_send_writer(fd, Arc::clone(data));
                        }
                    }
                    wl_data_source::Event::Cancelled => {
                        if let Protocol::Core { owned_source, .. } = &mut state.proto {
                            if owned_source.as_ref().is_some_and(|s| s.id() == source.id()) {
                                *owned_source = None;
                                state.owned_data = None;
                            }
                        }
                        source.destroy();
                        state.refresh_flag();
                    }
                    _ => {}
                }
            }
        }
    }

    // -------------------------------------------------------------------------
    // X11 backend via x11rb (supports TARGETS + bidirectional ICCCM INCR)
    // -------------------------------------------------------------------------
    mod x11 {
        use std::sync::{Arc, Mutex};
        use std::time::{Duration, Instant};

        use x11rb::connection::{Connection, RequestConnection as _};
        use x11rb::protocol::xproto::{
            Atom, AtomEnum, ChangeWindowAttributesAux, ConnectionExt as _, CreateWindowAux,
            EventMask, PropMode, Property, SelectionNotifyEvent, SelectionRequestEvent, Time,
            Window, WindowClass, SELECTION_NOTIFY_EVENT,
        };
        use x11rb::protocol::Event;
        use x11rb::rust_connection::RustConnection;
        use x11rb::wrapper::ConnectionExt as _;
        use x11rb::{COPY_DEPTH_FROM_PARENT, COPY_FROM_PARENT, NONE};

        use crate::os_clipboard::ROBLOX_STUDIO_MIME;

        x11rb::atom_manager! {
            Atoms: AtomCookies {
                CLIPBOARD,
                TARGETS,
                TIMESTAMP,
                ATOM,
                INCR,
                ROBLOX_STUDIO: ROBLOX_STUDIO_MIME.as_bytes(),
                RUSTUDIO_CLIPBOARD,
            }
        }

        const INCR_CHUNK_SIZE: usize = 256 * 1024;
        const PROBE_CACHE_TTL: Duration = Duration::from_millis(250);
        const READ_TIMEOUT: Duration = Duration::from_secs(5);
        const PROBE_TIMEOUT: Duration = Duration::from_millis(200);

        struct XWin {
            conn: RustConnection,
            win: Window,
            atoms: Atoms,
        }

        impl XWin {
            fn new() -> Option<Self> {
                let (conn, screen_num) = RustConnection::connect(None).ok()?;
                let screen = conn.setup().roots.get(screen_num)?;
                let win = conn.generate_id().ok()?;
                let atoms = Atoms::new(&conn).ok()?.reply().ok()?;
                conn.create_window(
                    COPY_DEPTH_FROM_PARENT,
                    win,
                    screen.root,
                    0,
                    0,
                    1,
                    1,
                    0,
                    WindowClass::COPY_FROM_PARENT,
                    COPY_FROM_PARENT,
                    &CreateWindowAux::new()
                        .event_mask(EventMask::PROPERTY_CHANGE | EventMask::STRUCTURE_NOTIFY),
                )
                .ok()?;
                conn.flush().ok()?;
                Some(Self { conn, win, atoms })
            }
        }

        struct IncrTransfer {
            requestor: Window,
            property: Atom,
            target: Atom,
            data: Arc<[u8]>,
            offset: usize,
            last_activity: Instant,
        }

        struct Shared {
            owned: Mutex<Option<Arc<[u8]>>>,
            probe_cache: Mutex<Option<(Instant, bool)>>,
        }

        pub(super) struct X11Clipboard {
            shared: Arc<Shared>,
            server_conn: Arc<RustConnection>,
            server_win: Window,
            server_atoms: Atoms,
            reader: Mutex<XWin>,
        }

        impl X11Clipboard {
            pub(super) fn new() -> Option<Self> {
                let server = XWin::new()?;
                let reader = XWin::new()?;
                let server_conn = Arc::new(server.conn);
                let server_win = server.win;
                let server_atoms = server.atoms;
                let shared = Arc::new(Shared {
                    owned: Mutex::new(None),
                    probe_cache: Mutex::new(None),
                });

                let bg_conn = Arc::clone(&server_conn);
                let bg_shared = Arc::clone(&shared);
                std::thread::Builder::new()
                    .name("rustudio-x11-clip".into())
                    .spawn(move || serve_loop(bg_conn, server_win, server_atoms, bg_shared))
                    .ok()?;

                Some(Self {
                    shared,
                    server_conn,
                    server_win,
                    server_atoms,
                    reader: Mutex::new(reader),
                })
            }

            pub(super) fn set(&self, bytes: &[u8]) -> bool {
                let data: Arc<[u8]> = Arc::from(bytes);
                if let Ok(mut g) = self.shared.owned.lock() {
                    *g = Some(data);
                }
                let ok = self
                    .server_conn
                    .set_selection_owner(self.server_win, self.server_atoms.CLIPBOARD, Time::CURRENT_TIME)
                    .and_then(|_| self.server_conn.flush())
                    .is_ok();
                if ok {
                    if let Ok(mut c) = self.shared.probe_cache.lock() {
                        *c = Some((Instant::now(), true));
                    }
                } else if let Ok(mut g) = self.shared.owned.lock() {
                    *g = None;
                }
                ok
            }

            pub(super) fn get(&self) -> Option<Vec<u8>> {
                if let Ok(g) = self.shared.owned.lock() {
                    if let Some(owned) = g.as_ref() {
                        return Some(owned.to_vec());
                    }
                }
                let reader = self.reader.lock().ok()?;
                read_selection(&reader, reader.atoms.ROBLOX_STUDIO, READ_TIMEOUT)
            }

            pub(super) fn has(&self) -> bool {
                if let Ok(g) = self.shared.owned.lock() {
                    if g.is_some() {
                        return true;
                    }
                }
                if let Ok(c) = self.shared.probe_cache.lock() {
                    if let Some((at, val)) = *c {
                        if at.elapsed() < PROBE_CACHE_TTL {
                            return val;
                        }
                    }
                }
                let found = self
                    .reader
                    .lock()
                    .ok()
                    .and_then(|r| {
                        let owner = r.conn.get_selection_owner(r.atoms.CLIPBOARD).ok()?.reply().ok()?.owner;
                        if owner == NONE {
                            return Some(false);
                        }
                        let raw = read_selection(&r, r.atoms.TARGETS, PROBE_TIMEOUT)?;
                        Some(
                            raw.chunks_exact(4)
                                .any(|c| u32::from_ne_bytes([c[0], c[1], c[2], c[3]]) == r.atoms.ROBLOX_STUDIO),
                        )
                    })
                    .unwrap_or(false);
                if let Ok(mut c) = self.shared.probe_cache.lock() {
                    *c = Some((Instant::now(), found));
                }
                found
            }

            pub(super) fn invalidate_probe_cache(&self) {
                if let Ok(mut c) = self.shared.probe_cache.lock() {
                    *c = None;
                }
            }
        }

        fn read_selection(reader: &XWin, target: Atom, timeout: Duration) -> Option<Vec<u8>> {
            let _ = reader.conn.delete_property(reader.win, reader.atoms.RUSTUDIO_CLIPBOARD);
            reader
                .conn
                .convert_selection(
                    reader.win,
                    reader.atoms.CLIPBOARD,
                    target,
                    reader.atoms.RUSTUDIO_CLIPBOARD,
                    Time::CURRENT_TIME,
                )
                .ok()?;
            reader.conn.flush().ok()?;

            let mut deadline = Instant::now() + timeout;
            let mut incr_mode = false;
            let mut incr_buf = Vec::new();

            while Instant::now() < deadline {
                match reader.conn.poll_for_event().ok()? {
                    None => {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                    Some(Event::SelectionNotify(ev)) => {
                        if ev.selection != reader.atoms.CLIPBOARD || ev.target != target {
                            continue;
                        }
                        if ev.property == NONE {
                            return None;
                        }
                        let reply = reader
                            .conn
                            .get_property(
                                true,
                                reader.win,
                                ev.property,
                                AtomEnum::ANY,
                                0,
                                u32::MAX / 4,
                            )
                            .ok()?
                            .reply()
                            .ok()?;
                        if reply.type_ == reader.atoms.INCR {
                            incr_mode = true;
                            deadline = Instant::now() + READ_TIMEOUT;
                            continue;
                        }
                        return Some(reply.value);
                    }
                    Some(Event::PropertyNotify(ev)) if incr_mode => {
                        if ev.window != reader.win
                            || ev.atom != reader.atoms.RUSTUDIO_CLIPBOARD
                            || ev.state != Property::NEW_VALUE
                        {
                            continue;
                        }
                        let reply = reader
                            .conn
                            .get_property(
                                true,
                                reader.win,
                                reader.atoms.RUSTUDIO_CLIPBOARD,
                                AtomEnum::ANY,
                                0,
                                u32::MAX / 4,
                            )
                            .ok()?
                            .reply()
                            .ok()?;
                        if reply.value.is_empty() {
                            return Some(incr_buf);
                        }
                        incr_buf.extend_from_slice(&reply.value);
                        deadline = Instant::now() + READ_TIMEOUT;
                    }
                    _ => {}
                }
            }
            None
        }

        fn serve_loop(
            conn: Arc<RustConnection>,
            win: Window,
            atoms: Atoms,
            shared: Arc<Shared>,
        ) {
            let max_direct = (conn.maximum_request_bytes() / 2).min(INCR_CHUNK_SIZE).max(4096);
            let mut transfers: Vec<IncrTransfer> = Vec::new();

            while let Ok(event) = conn.wait_for_event() {
                match event {
                    Event::DestroyNotify(_) => break,
                    Event::SelectionClear(ev) if ev.selection == atoms.CLIPBOARD => {
                        if let Ok(mut g) = shared.owned.lock() {
                            *g = None;
                        }
                        if let Ok(mut c) = shared.probe_cache.lock() {
                            *c = None;
                        }
                        transfers.clear();
                    }
                    Event::SelectionRequest(req) if req.selection == atoms.CLIPBOARD => {
                        handle_request(&conn, win, &atoms, &shared, max_direct, &mut transfers, req);
                    }
                    Event::PropertyNotify(ev) if ev.state == Property::DELETE => {
                        transfers.retain(|t| t.last_activity.elapsed() < Duration::from_secs(10));
                        if let Some(idx) = transfers
                            .iter()
                            .position(|t| t.requestor == ev.window && t.property == ev.atom)
                        {
                            let finished = {
                                let t = &mut transfers[idx];
                                let end = (t.offset + max_direct).min(t.data.len());
                                let chunk = &t.data[t.offset..end];
                                let _ = conn.change_property8(
                                    PropMode::REPLACE,
                                    t.requestor,
                                    t.property,
                                    t.target,
                                    chunk,
                                );
                                let _ = conn.flush();
                                t.offset = end;
                                t.last_activity = Instant::now();
                                chunk.is_empty()
                            };
                            if finished {
                                transfers.remove(idx);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }

        fn handle_request(
            conn: &RustConnection,
            _win: Window,
            atoms: &Atoms,
            shared: &Shared,
            max_direct: usize,
            transfers: &mut Vec<IncrTransfer>,
            req: SelectionRequestEvent,
        ) {
            let prop = if req.property == NONE { req.target } else { req.property };
            let owned = shared.owned.lock().ok().and_then(|g| g.clone());
            let mut reply_prop = NONE;

            if let Some(data) = owned {
                if req.target == atoms.TARGETS {
                    let supported = [atoms.TARGETS, atoms.TIMESTAMP, atoms.ROBLOX_STUDIO];
                    if conn
                        .change_property32(PropMode::REPLACE, req.requestor, prop, atoms.ATOM, &supported)
                        .is_ok()
                    {
                        reply_prop = prop;
                    }
                } else if req.target == atoms.TIMESTAMP {
                    if conn
                        .change_property32(
                            PropMode::REPLACE,
                            req.requestor,
                            prop,
                            AtomEnum::INTEGER,
                            &[Time::CURRENT_TIME.into()],
                        )
                        .is_ok()
                    {
                        reply_prop = prop;
                    }
                } else if req.target == atoms.ROBLOX_STUDIO {
                    if data.len() <= max_direct {
                        if conn
                            .change_property8(PropMode::REPLACE, req.requestor, prop, req.target, &data)
                            .is_ok()
                        {
                            reply_prop = prop;
                        }
                    } else {
                        // Large payload: ICCCM INCR protocol.
                        let _ = conn.change_window_attributes(
                            req.requestor,
                            &ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE),
                        );
                        let total = data.len().min(u32::MAX as usize) as u32;
                        if conn
                            .change_property32(PropMode::REPLACE, req.requestor, prop, atoms.INCR, &[total])
                            .is_ok()
                        {
                            transfers.retain(|t| !(t.requestor == req.requestor && t.property == prop));
                            transfers.push(IncrTransfer {
                                requestor: req.requestor,
                                property: prop,
                                target: req.target,
                                data,
                                offset: 0,
                                last_activity: Instant::now(),
                            });
                            reply_prop = prop;
                        }
                    }
                }
            }

            let notify = SelectionNotifyEvent {
                response_type: SELECTION_NOTIFY_EVENT,
                sequence: req.sequence,
                time: req.time,
                requestor: req.requestor,
                selection: req.selection,
                target: req.target,
                property: reply_prop,
            };
            let _ = conn.send_event(false, req.requestor, EventMask::NO_EVENT, notify);
            let _ = conn.flush();
        }
    }
}

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "android"), not(target_os = "ios")))]
use linux as imp;

// =============================================================================
// Windows (Win32 RegisterClipboardFormatW)
// =============================================================================

#[cfg(windows)]
mod win {
    use std::ptr;
    use std::sync::{Mutex, OnceLock};
    use std::time::Duration;

    use windows_sys::Win32::Foundation::{GlobalFree, HGLOBAL};
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber,
        IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
    };
    use windows_sys::Win32::System::Memory::{
        GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE,
    };

    use crate::os_clipboard::ROBLOX_STUDIO_MIME;

    static FORMAT_ID: OnceLock<u32> = OnceLock::new();
    static PROBE_CACHE: Mutex<Option<(u32, bool)>> = Mutex::new(None);

    fn format_id() -> Option<u32> {
        let id = *FORMAT_ID.get_or_init(|| {
            let wide: Vec<u16> = ROBLOX_STUDIO_MIME.encode_utf16().chain(Some(0)).collect();
            // SAFETY: NUL-terminated UTF-16 string.
            unsafe { RegisterClipboardFormatW(wide.as_ptr()) }
        });
        (id != 0).then_some(id)
    }

    struct ClipboardGuard;

    impl ClipboardGuard {
        fn open() -> Option<Self> {
            for _ in 0..10 {
                // SAFETY: NULL owner opens clipboard for current task.
                if unsafe { OpenClipboard(ptr::null_mut()) } != 0 {
                    return Some(Self);
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            None
        }
    }

    impl Drop for ClipboardGuard {
        fn drop(&mut self) {
            // SAFETY: paired with successful OpenClipboard.
            unsafe {
                CloseClipboard();
            }
        }
    }

    pub(super) fn set_roblox_instances(bytes: &[u8]) -> bool {
        let Some(fmt) = format_id() else { return false };
        let Some(_guard) = ClipboardGuard::open() else { return false };
        // SAFETY: clipboard is open; we allocate a moveable global block,
        // copy `bytes` into it, unlock, and transfer ownership to SetClipboardData.
        unsafe {
            if EmptyClipboard() == 0 {
                return false;
            }
            let hmem: HGLOBAL = GlobalAlloc(GMEM_MOVEABLE, bytes.len());
            if hmem.is_null() {
                return false;
            }
            let dst = GlobalLock(hmem) as *mut u8;
            if dst.is_null() {
                GlobalFree(hmem);
                return false;
            }
            ptr::copy_nonoverlapping(bytes.as_ptr(), dst, bytes.len());
            GlobalUnlock(hmem);
            if SetClipboardData(fmt, hmem).is_null() {
                GlobalFree(hmem);
                return false;
            }
            invalidate_probe_cache();
            true
        }
    }

    pub(super) fn get_roblox_instances() -> Option<Vec<u8>> {
        let fmt = format_id()?;
        // SAFETY: IsClipboardFormatAvailable does not require OpenClipboard.
        if unsafe { IsClipboardFormatAvailable(fmt) } == 0 {
            return None;
        }
        let _guard = ClipboardGuard::open()?;
        // SAFETY: clipboard is open; handle is owned by the system and valid
        // until CloseClipboard.
        unsafe {
            let handle = GetClipboardData(fmt);
            if handle.is_null() {
                return None;
            }
            let size = GlobalSize(handle);
            if size == 0 {
                return None;
            }
            let src = GlobalLock(handle) as *const u8;
            if src.is_null() {
                return None;
            }
            let out = std::slice::from_raw_parts(src, size).to_vec();
            GlobalUnlock(handle);
            Some(out)
        }
    }

    pub(super) fn has_roblox_instances() -> bool {
        let Some(fmt) = format_id() else { return false };
        // SAFETY: lockless sequence number read.
        let seq = unsafe { GetClipboardSequenceNumber() };
        if seq != 0 {
            if let Ok(c) = PROBE_CACHE.lock() {
                if let Some((cached_seq, val)) = *c {
                    if cached_seq == seq {
                        return val;
                    }
                }
            }
        }
        // SAFETY: valid registered format id.
        let avail = unsafe { IsClipboardFormatAvailable(fmt) } != 0;
        if seq != 0 {
            if let Ok(mut c) = PROBE_CACHE.lock() {
                *c = Some((seq, avail));
            }
        }
        avail
    }

    pub(super) fn invalidate_probe_cache() {
        if let Ok(mut c) = PROBE_CACHE.lock() {
            *c = None;
        }
    }
}

#[cfg(windows)]
use win as imp;

// =============================================================================
// macOS (NSPasteboard via objc2-app-kit)
// =============================================================================

#[cfg(target_os = "macos")]
mod mac {
    use std::sync::Mutex;

    use objc2::rc::autoreleasepool;
    use objc2_app_kit::NSPasteboard;
    use objc2_foundation::{NSArray, NSData, NSString};

    use crate::os_clipboard::ROBLOX_STUDIO_MIME;

    /// Qt5's `QMacPasteboardMimeAny` UTI for `application/x-roblox-studio`.
    const QT_MAC_ROBLOX_UTI: &str = "com.trolltech.anymime.application--x-roblox-studio";

    static PROBE_CACHE: Mutex<Option<(isize, bool)>> = Mutex::new(None);

    pub(super) fn set_roblox_instances(bytes: &[u8]) -> bool {
        autoreleasepool(|_| {
            let pb = NSPasteboard::generalPasteboard();
            pb.clearContents();
            let data = NSData::with_bytes(bytes);
            let qt_type = NSString::from_str(QT_MAC_ROBLOX_UTI);
            let ok = pb.setData_forType(Some(&data), &qt_type);
            if ok {
                invalidate_probe_cache();
            }
            ok
        })
    }

    pub(super) fn get_roblox_instances() -> Option<Vec<u8>> {
        autoreleasepool(|_| {
            let pb = NSPasteboard::generalPasteboard();
            let qt_type = NSString::from_str(QT_MAC_ROBLOX_UTI);
            let raw_type = NSString::from_str(ROBLOX_STUDIO_MIME);
            let data = pb
                .dataForType(&qt_type)
                .or_else(|| pb.dataForType(&raw_type))?;
            let bytes = data.to_vec();
            (!bytes.is_empty()).then_some(bytes)
        })
    }

    pub(super) fn has_roblox_instances() -> bool {
        autoreleasepool(|_| {
            let pb = NSPasteboard::generalPasteboard();
            let count = pb.changeCount();
            if let Ok(c) = PROBE_CACHE.lock() {
                if let Some((cached_count, val)) = *c {
                    if cached_count == count {
                        return val;
                    }
                }
            }
            let qt_type = NSString::from_str(QT_MAC_ROBLOX_UTI);
            let raw_type = NSString::from_str(ROBLOX_STUDIO_MIME);
            let types = NSArray::from_slice(&[&*qt_type, &*raw_type]);
            let avail = pb.availableTypeFromArray(&types).is_some();
            if let Ok(mut c) = PROBE_CACHE.lock() {
                *c = Some((count, avail));
            }
            avail
        })
    }

    pub(super) fn invalidate_probe_cache() {
        if let Ok(mut c) = PROBE_CACHE.lock() {
            *c = None;
        }
    }
}

#[cfg(target_os = "macos")]
use mac as imp;

// =============================================================================
// Fallback (WASM, Android, other targets)
// =============================================================================

#[cfg(not(any(
    windows,
    target_os = "macos",
    all(unix, not(target_os = "macos"), not(target_os = "android"), not(target_os = "ios"))
)))]
mod imp {
    pub(super) fn set_roblox_instances(_bytes: &[u8]) -> bool {
        false
    }
    pub(super) fn get_roblox_instances() -> Option<Vec<u8>> {
        None
    }
    pub(super) fn has_roblox_instances() -> bool {
        false
    }
    pub(super) fn invalidate_probe_cache() {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paste_key_roundtrip() {
        assert_eq!(take_pending_paste_key(), None);
        #[cfg(not(target_arch = "wasm32"))]
        {
            note_paste_key(false);
            assert_eq!(take_pending_paste_key(), Some(false));
            assert_eq!(take_pending_paste_key(), None);

            note_paste_key(true);
            assert_eq!(take_pending_paste_key(), Some(true));
            assert_eq!(take_pending_paste_key(), None);
        }
    }

    #[test]
    fn empty_bytes_rejected() {
        assert!(!set_roblox_instances(&[]));
    }

    /// Live desktop clipboard roundtrip (ignored by default so `cargo test`
    /// never overwrites the developer's clipboard).
    #[test]
    #[ignore]
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "android"), not(target_os = "ios")))]
    fn live_os_clipboard_roundtrip() {
        LIVE_IN_TESTS.store(true, Ordering::Relaxed);
        let mut doc = rustudio_core::doc::Document::new_place();
        let ws = doc.workspace().unwrap();
        let part = doc.insert(
            ws,
            rbx_dom_weak::InstanceBuilder::new("Part").with_name("ClipboardTestPart"),
        );
        let bytes = doc.copy(&[part]).expect("Document::copy");
        assert!(bytes.starts_with(b"<roblox!"));

        assert!(set_roblox_instances(&bytes), "set_roblox_instances failed");
        assert!(has_roblox_instances(), "has_roblox_instances was false");
        let got = get_roblox_instances().expect("get_roblox_instances returned None");
        assert_eq!(got, bytes);

        // Verify an external Wayland reader (`wl-paste`) sees the exact MIME & bytes
        // when running under Wayland.
        if std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty()) {
            let types = std::process::Command::new("wl-paste")
                .arg("--list-types")
                .output()
                .expect("wl-paste --list-types");
            let types_str = String::from_utf8_lossy(&types.stdout);
            assert!(
                types_str.lines().any(|l| l.trim() == ROBLOX_STUDIO_MIME),
                "expected {ROBLOX_STUDIO_MIME} in wl-paste --list-types, got:\n{types_str}"
            );
            let out = std::process::Command::new("wl-paste")
                .args(["-t", ROBLOX_STUDIO_MIME])
                .output()
                .expect("wl-paste -t");
            assert_eq!(out.stdout, bytes, "wl-paste payload mismatch");

            // Now publish a >512 KiB payload from an external process (`wl-copy`)
            // and verify Rustudio reads it back verbatim.
            let big: Vec<u8> = (0..(600 * 1024)).map(|i| (i % 251) as u8).collect();
            let mut child = std::process::Command::new("wl-copy")
                .args(["-t", ROBLOX_STUDIO_MIME])
                .stdin(std::process::Stdio::piped())
                .spawn()
                .expect("wl-copy");
            use std::io::Write;
            child.stdin.take().unwrap().write_all(&big).unwrap();
            assert!(child.wait().unwrap().success());

            // Give the Wayland compositor a moment to deliver the new offer.
            std::thread::sleep(std::time::Duration::from_millis(100));
            assert!(has_roblox_instances(), "expected has_roblox_instances after external wl-copy");
            let read_big = get_roblox_instances().expect("get_roblox_instances after external wl-copy");
            assert_eq!(read_big.len(), big.len());
            assert_eq!(read_big, big);
        }
    }
}
