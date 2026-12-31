//! What differs between desktops besides folders (crates/rustudio-core/src/paths.rs): process
//! statistics, the desktop trash, system fonts, shared library names.

use std::path::Path;
use crate::time::{Duration, SystemTime};

/// The system's leave to record, for as long as it is held. The phones ask
/// the person themselves the first time; until they answered this is an
/// error, so ask again later. (macOS asks when the device opens.)
pub struct MicrophoneUse(());

pub fn use_microphone() -> Result<MicrophoneUse, String> {
    #[cfg(target_os = "android")]
    let answer = crate::android_ffi::microphone_permission();
    #[cfg(target_os = "ios")]
    let answer = crate::ios_ffi::use_microphone(true);
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    let answer = 1;
    match answer {
        0 => Err("waiting for the system's permission".into()),
        1 => Ok(MicrophoneUse(())),
        _ => Err("the system's settings don't let rustudio use the microphone".into()),
    }
}

impl Drop for MicrophoneUse {
    fn drop(&mut self) {
        #[cfg(target_os = "ios")]
        crate::ios_ffi::use_microphone(false);
    }
}

/// This process's resident memory in bytes, where the system tells it.
pub fn resident_bytes() -> Option<u64> {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        let pages: u64 = std::fs::read_to_string("/proc/self/statm").ok()?.split_whitespace().nth(1)?.parse().ok()?;
        // SAFETY: sysconf has no preconditions.
        let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        Some(pages * u64::try_from(page).ok()?)
    }
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    {
        // SAFETY: task_info on our own task, into a buffer of the size given.
        unsafe {
            let mut info: libc::mach_task_basic_info = std::mem::zeroed();
            let mut count = (std::mem::size_of::<libc::mach_task_basic_info>() / std::mem::size_of::<libc::natural_t>())
                as libc::mach_msg_type_number_t;
            #[allow(deprecated)]
            let task = libc::mach_task_self();
            let r = libc::task_info(task, libc::MACH_TASK_BASIC_INFO, (&raw mut info).cast(), &mut count);
            (r == libc::KERN_SUCCESS).then_some(info.resident_size)
        }
    }
    #[cfg(windows)]
    {
        #[repr(C)]
        struct ProcessMemoryCounters {
            cb: u32,
            page_fault_count: u32,
            peak_working_set_size: usize,
            working_set_size: usize,
            quota_peak_paged_pool_usage: usize,
            quota_paged_pool_usage: usize,
            quota_peak_non_paged_pool_usage: usize,
            quota_non_paged_pool_usage: usize,
            pagefile_usage: usize,
            peak_pagefile_usage: usize,
        }
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn K32GetProcessMemoryInfo(
                process: *mut core::ffi::c_void,
                ppsmem_counters: *mut ProcessMemoryCounters,
                cb: u32,
            ) -> i32;
        }
        // SAFETY: GetCurrentProcess returns the pseudo-handle for this process;
        // K32GetProcessMemoryInfo fills our sized POD struct.
        unsafe {
            let mut pmc: ProcessMemoryCounters = std::mem::zeroed();
            pmc.cb = std::mem::size_of::<ProcessMemoryCounters>() as u32;
            let h = windows_sys::Win32::System::Threading::GetCurrentProcess();
            (K32GetProcessMemoryInfo(h, &raw mut pmc, pmc.cb) != 0)
                .then_some(pmc.working_set_size as u64)
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "android", target_os = "macos", target_os = "ios", windows)))]
    {
        None
    }
}

/// Whether the host is under physical memory pressure.
pub fn low_memory() -> bool {
    #[cfg(windows)]
    {
        use windows_sys::Win32::{
            Foundation::CloseHandle,
            System::Memory::{
                CreateMemoryResourceNotification, LowMemoryResourceNotification,
                QueryMemoryResourceNotification,
            },
        };
        // The notification handle belongs to this call.
        unsafe {
            let handle = CreateMemoryResourceNotification(LowMemoryResourceNotification);
            if handle.is_null() {
                return false;
            }
            let mut low = 0;
            let ok = QueryMemoryResourceNotification(handle, &mut low);
            CloseHandle(handle);
            ok != 0 && low != 0
        }
    }
    #[cfg(target_os = "linux")]
    {
        // MemAvailable includes reclaimable caches and is reported in KiB.
        std::fs::read_to_string("/proc/meminfo")
            .ok()
            .and_then(|info| {
                info.lines().find_map(|line| {
                    line.strip_prefix("MemAvailable:")?.split_whitespace().next()?.parse::<u64>().ok()
                })
            })
            .is_some_and(|available| available < 256 * 1024)
    }
    #[cfg(target_os = "ios")]
    {
        crate::ios_ffi::low_memory()
    }
    #[cfg(target_os = "android")]
    {
        if crate::android_ffi::low_memory() {
            return true;
        }
        std::fs::read_to_string("/proc/meminfo")
            .ok()
            .and_then(|info| {
                info.lines().find_map(|line| {
                    line.strip_prefix("MemAvailable:")?.split_whitespace().next()?.parse::<u64>().ok()
                })
            })
            .is_some_and(|available| available < 256 * 1024)
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "ios", target_os = "android")))]
    {
        false
    }
}

/// Physical RAM thresholds on iOS (`sysctlbyname("hw.memsize")`).
/// `hw.memsize` reports usable DRAM after carveouts (~1.9–2.0 GiB on 2 GB
/// iPhones like iPhone 7/8/iPad 6, ~2.85–3.0 GiB on 3 GB iPhone 8 Plus/X/XR/SE 2,
/// and ~3.75–4.0 GiB on 4 GB iPhone 11/12/13), so 2.5 GB and 3.5 GB cleanly
/// separate 2 GB and 3 GB devices without ever affecting 4 GB+ devices.
pub const IOS_ULTRA_LOW_RAM_BYTES: u64 = 2_500_000_000;
pub const IOS_LOW_RAM_BYTES: u64 = 3_500_000_000;

/// Total device RAM in bytes on iOS (read once via `sysctlbyname("hw.memsize")`).
pub fn ios_total_ram_bytes() -> Option<u64> {
    #[cfg(target_os = "ios")]
    {
        static TOTAL: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
        *TOTAL.get_or_init(|| {
            let mut mem: u64 = 0;
            let mut size = std::mem::size_of::<u64>();
            // SAFETY: `"hw.memsize\0"` is a valid NUL-terminated C string and
            // `mem` is a properly aligned writable `u64` of `size` bytes.
            let rc = unsafe {
                libc::sysctlbyname(
                    b"hw.memsize\0".as_ptr().cast(),
                    (&raw mut mem).cast(),
                    &mut size,
                    std::ptr::null_mut(),
                    0,
                )
            };
            (rc == 0 && mem > 0).then_some(mem)
        })
    }
    #[cfg(not(target_os = "ios"))]
    {
        None
    }
}

/// True when `total_ram_bytes` corresponds to a 2–3 GB iOS device (<= 3.5 GB).
pub fn ios_is_low_ram_for(total_ram_bytes: Option<u64>) -> bool {
    total_ram_bytes.is_some_and(|b| b <= IOS_LOW_RAM_BYTES)
}

/// True when `total_ram_bytes` corresponds to a 2 GB iOS device (<= 2.5 GB).
pub fn ios_is_ultra_low_ram_for(total_ram_bytes: Option<u64>) -> bool {
    total_ram_bytes.is_some_and(|b| b <= IOS_ULTRA_LOW_RAM_BYTES)
}

/// True on 2–3 GB iOS devices (iPhone 7/8/8 Plus/X/XR/SE 2, iPad 6–9th gen).
/// Always false on 4 GB+ iOS devices and non-iOS platforms.
pub fn ios_is_low_ram() -> bool {
    ios_is_low_ram_for(ios_total_ram_bytes())
}

/// True on 2 GB iOS devices (iPhone 7/8, iPad 6th gen).
/// Always false on 3 GB+ iOS devices and non-iOS platforms.
pub fn ios_is_ultra_low_ram() -> bool {
    ios_is_ultra_low_ram_for(ios_total_ram_bytes())
}

/// Returns `(phys_footprint_mib, available_mib)` on iOS/Android for memory diagnostics.
pub fn memory_stats_mb() -> Option<(u64, u64)> {
    #[cfg(target_os = "ios")]
    {
        Some(crate::ios_ffi::memory_stats_mb())
    }
    #[cfg(target_os = "android")]
    {
        crate::android_ffi::memory_stats_mb()
    }
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    {
        None
    }
}

/// Returns `(heap_used_mib, heap_allocated_mib, metal_allocated_mib)` on iOS.
pub fn memory_breakdown_mb() -> Option<(u64, u64, u64)> {
    #[cfg(target_os = "ios")]
    {
        Some(crate::ios_ffi::memory_breakdown_mb())
    }
    #[cfg(not(target_os = "ios"))]
    {
        None
    }
}

/// Logs current iOS Jetsam footprint + remaining headroom at `stage` (no-op on other OSes).
pub fn log_memory(stage: &str) {
    if let Some((used, avail)) = memory_stats_mb() {
        if let Some((h_used, h_alloc, metal)) = memory_breakdown_mb() {
            log::info!(
                target: "rustudio::mem",
                "[mem] {stage}: footprint={used} MiB, avail={avail} MiB, heap={h_used}/{h_alloc} MiB, metal={metal} MiB"
            );
        } else {
            log::info!(
                target: "rustudio::mem",
                "[mem] {stage}: footprint={used} MiB, avail={avail} MiB"
            );
        }
    }
}

/// The 1-minute load average as text, "?" where unknown.
pub fn load_average() -> String {
    #[cfg(all(unix, not(target_os = "android")))]
    {
        let mut l = [0f64; 1];
        // SAFETY: getloadavg writes at most the one entry asked for.
        if unsafe { libc::getloadavg(l.as_mut_ptr(), 1) } == 1 {
            return format!("{:.2}", l[0]);
        }
    }
    "?".into()
}

/// Percent-encodes a filesystem path for `shareddocuments://` URLs on iOS.
fn percent_encode_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for b in path.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Formats a filesystem path as an iOS Files app (`shareddocuments://`) URL.
pub fn ios_shared_documents_url(path: &Path) -> String {
    let abs = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    format!("shareddocuments://{}", percent_encode_path(&abs.to_string_lossy()))
}

/// Whether the session that wrote a file at `written` still runs as process
/// `pid`. Tells live sibling sessions from crashed ones during local
/// auto-recovery scanning.
///
/// An id alone doesn't tell: the system gives it to another process or thread
/// later, soon after a restart and often on a phone (Linux's default is 32,768
/// ids, threads included). So a process of another user isn't ours, and neither
/// is one started after the file was written.
pub fn session_alive(pid: u32, written: SystemTime) -> bool {
    /// Room for file systems that store times to 2 seconds (FAT).
    const FILE_TIME_STEP: Duration = Duration::from_secs(2);
    process_alive(pid) && process_started(pid).is_none_or(|started| started <= written + FILE_TIME_STEP)
}

/// When process `pid` started, where the system tells it.
fn process_started(pid: u32) -> Option<SystemTime> {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        // Field 22 of proc_pid_stat(5), in clock ticks since boot. The name
        // before it may hold spaces and brackets.
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let ticks: u64 = stat.rsplit_once(')')?.1.split_whitespace().nth(19)?.parse().ok()?;
        // The boot time in /proc/stat can't be read by an Android app.
        // SAFETY: sysconf has no preconditions; clock_gettime fills `up`.
        let (hz, up) = unsafe {
            let mut up: libc::timespec = std::mem::zeroed();
            if libc::clock_gettime(libc::CLOCK_BOOTTIME, &raw mut up) != 0 {
                return None;
            }
            (libc::sysconf(libc::_SC_CLK_TCK), up)
        };
        let hz = u64::try_from(hz).ok().filter(|hz| *hz > 0)?;
        let up = Duration::new(u64::try_from(up.tv_sec).ok()?, u32::try_from(up.tv_nsec).ok()?);
        let started = Duration::from_secs_f64(ticks as f64 / hz as f64);
        SystemTime::now().checked_sub(up)?.checked_add(started)
    }
    #[cfg(target_os = "macos")]
    {
        // SAFETY: proc_pidinfo writes at most the size given into `info`.
        let info = unsafe {
            let mut info: libc::proc_bsdinfo = std::mem::zeroed();
            let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
            let pid = libc::c_int::try_from(pid).ok()?;
            if libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, (&raw mut info).cast(), size) != size {
                return None;
            }
            info
        };
        let started = Duration::from_secs(info.pbi_start_tvsec) + Duration::from_micros(info.pbi_start_tvusec);
        SystemTime::UNIX_EPOCH.checked_add(started)
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::{
            Foundation::{CloseHandle, FILETIME},
            System::Threading::{GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION},
        };
        /// 1601 to 1970, in the 100 ns units of FILETIME.
        const UNIX_EPOCH_FILETIME: u64 = 116_444_736_000_000_000;
        // SAFETY: standard Win32 calls, on a handle checked and closed here.
        let created = unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if handle.is_null() {
                return None;
            }
            let mut times: [FILETIME; 4] = std::mem::zeroed();
            let [created, exited, kernel, user] = &mut times;
            let ok = GetProcessTimes(handle, created, exited, kernel, user);
            CloseHandle(handle);
            if ok == 0 {
                return None;
            }
            times[0]
        };
        let units = (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime);
        let units = units.checked_sub(UNIX_EPOCH_FILETIME)?;
        SystemTime::UNIX_EPOCH.checked_add(Duration::from_nanos(units.checked_mul(100)?))
    }
    #[cfg(not(any(target_os = "linux", target_os = "android", target_os = "macos", windows)))]
    {
        let _ = pid;
        None
    }
}

/// Whether process `pid` runs right now, as this user.
pub fn process_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    #[cfg(target_arch = "wasm32")]
    {
        false
    }
    #[cfg(all(unix, not(target_arch = "wasm32")))]
    {
        if pid == std::process::id() {
            return true;
        }
        let Ok(raw_pid) = libc::pid_t::try_from(pid) else {
            return false;
        };
        // SAFETY: kill(pid, 0) only probes process existence and delivers no signal.
        // It fails with EPERM for another user's process, on Android any other app's.
        if unsafe { libc::kill(raw_pid, 0) } != 0 {
            return false;
        }
        // On Linux, treat zombie processes ('Z' / 'X') as dead so a defunct
        // child never blocks recovery.
        #[cfg(any(target_os = "linux", target_os = "android"))]
        if let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) {
            if let Some(after_comm) = stat.rsplit_once(')').map(|(_, rest)| rest.trim_start()) {
                if let Some(state) = after_comm.chars().next() {
                    if matches!(state, 'Z' | 'X' | 'x') {
                        return false;
                    }
                }
            }
        }
        true
    }
    #[cfg(windows)]
    {
        if pid == std::process::id() {
            return true;
        }
        use windows_sys::Win32::{
            Foundation::CloseHandle,
            System::Threading::{GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION},
        };
        const STILL_ACTIVE: u32 = 259;
        // SAFETY: OpenProcess/GetExitCodeProcess/CloseHandle are standard Win32 calls.
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            // Access denied: a process of the system or of another user.
            if handle.is_null() {
                return false;
            }
            let mut exit_code: u32 = 0;
            let ok = GetExitCodeProcess(handle, &raw mut exit_code);
            CloseHandle(handle);
            ok != 0 && exit_code == STILL_ACTIVE
        }
    }
    #[cfg(not(any(unix, windows, target_arch = "wasm32")))]
    {
        false
    }
}

/// Opens a file or folder with the system's default handler (the Files app via
/// `shareddocuments://` on iOS).
pub fn open_path(path: &Path) -> std::io::Result<()> {
    #[cfg(target_os = "ios")]
    {
        let url = ios_shared_documents_url(path);
        crate::ios_ffi::open_url(&url);
        Ok(())
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = path;
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "opening local folders is not supported on web",
        ))
    }
    #[cfg(target_os = "android")]
    {
        crate::android_ffi::open_path(path).map_err(std::io::Error::other)
    }
    #[cfg(not(any(target_os = "ios", target_os = "android", target_arch = "wasm32")))]
    {
        let opener = if cfg!(windows) {
            "explorer"
        } else if cfg!(target_os = "macos") {
            "open"
        } else {
            "xdg-open"
        };
        std::process::Command::new(opener).arg(path).spawn().map(|_| ())
    }
}

/// Opens a web address in the default browser.
pub fn open_url(url: &str) -> std::io::Result<()> {
    #[cfg(target_os = "ios")]
    {
        crate::ios_ffi::open_url(url);
        Ok(())
    }
    #[cfg(target_os = "android")]
    {
        crate::android_ffi::open_url(url);
        Ok(())
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = url;
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "use browser window.open on web",
        ))
    }
    #[cfg(target_os = "windows")]
    {
        std::process::Command::new("cmd")
            .args(["/C", "start", "", url])
            .spawn()
            .map(|_| ())
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open").arg(url).spawn().map(|_| ())
    }
    #[cfg(not(any(target_os = "ios", target_os = "android", target_arch = "wasm32", target_os = "windows", target_os = "macos")))]
    {
        std::process::Command::new("xdg-open").arg(url).spawn().map(|_| ())
    }
}

/// Whether `a` and `b` name the same file or folder: on a case-insensitive
/// disk (macOS and Windows by default) "Foo.luau" and "foo.luau" do.
pub fn same_file(a: &Path, b: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        match (std::fs::metadata(a), std::fs::metadata(b)) {
            (Ok(x), Ok(y)) => x.dev() == y.dev() && x.ino() == y.ino(),
            _ => false,
        }
    }
    #[cfg(not(unix))]
    {
        // Windows' canonical form is the name as stored on disk.
        match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
            (Ok(x), Ok(y)) => x == y,
            _ => false,
        }
    }
}

/// Moves `path` to the desktop's own trash where rustudio uses it (macOS:
/// the Finder Trash, so Put Back works; Windows: the Recycle Bin, so Restore
/// works). None where the caller keeps the XDG trash itself
/// (project_write.rs).
pub fn native_trash(path: &Path) -> Option<Result<(), String>> {
    #[cfg(target_os = "macos")]
    {
        Some(trash_item(path).map(|_| ()))
    }
    #[cfg(windows)]
    {
        Some(recycle(path))
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = path;
        None
    }
}

/// The shell's delete with undo: the item goes to the Recycle Bin. Where the
/// drive has no Recycle Bin (some network and removable drives) the shell
/// would delete it outright, so it asks first (FOF_WANTNUKEWARNING), and
/// answering No leaves the item where it is.
#[cfg(windows)]
fn recycle(path: &Path) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::Shell::{
        SHFileOperationW, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_SILENT, FOF_WANTNUKEWARNING, FO_DELETE,
        SHFILEOPSTRUCTW,
    };
    let abs = std::path::absolute(path).map_err(|e| e.to_string())?;
    // pFrom is a list of paths, each ended by a NUL, the list by another.
    let from: Vec<u16> = abs.as_os_str().encode_wide().chain([0, 0]).collect();
    let mut op = SHFILEOPSTRUCTW {
        wFunc: FO_DELETE,
        pFrom: from.as_ptr(),
        fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT | FOF_WANTNUKEWARNING) as u16,
        ..Default::default()
    };
    // SAFETY: `op` is fully initialised and `from` outlives the call.
    let r = unsafe { SHFileOperationW(&mut op) };
    if r != 0 {
        return Err(format!("the shell refused (error {r:#x})"));
    }
    if op.fAnyOperationsAborted != 0 {
        return Err("cancelled".into());
    }
    Ok(())
}

/// NSFileManager's trash: where the item ended up.
#[cfg(target_os = "macos")]
fn trash_item(path: &Path) -> Result<Option<std::path::PathBuf>, String> {
    use objc2_foundation::{NSFileManager, NSString, NSURL};
    let abs = std::path::absolute(path).map_err(|e| e.to_string())?;
    let url = NSURL::fileURLWithPath(&NSString::from_str(&abs.to_string_lossy()));
    let mut out = None;
    NSFileManager::defaultManager()
        .trashItemAtURL_resultingItemURL_error(&url, Some(&mut out))
        .map_err(|e| e.localizedDescription().to_string())?;
    Ok(out.and_then(|u| u.path()).map(|p| p.to_string().into()))
}

/// System fonts for the symbols and scripts rustudio's own fonts lack, in
/// the order to try them.
pub fn fallback_font_files() -> &'static [&'static str] {
    #[cfg(target_os = "macos")]
    {
        &["/System/Library/Fonts/Apple Symbols.ttf", "/System/Library/Fonts/Supplemental/Arial Unicode.ttf"]
    }
    #[cfg(target_os = "ios")]
    {
        static FILES: std::sync::OnceLock<Vec<&'static str>> = std::sync::OnceLock::new();
        FILES
            .get_or_init(|| {
                let mut found: Vec<&'static str> = crate::ios_ffi::fallback_font_files()
                    .into_iter()
                    .map(|p| &*Box::leak(p.into_boxed_str()))
                    .collect();
                if found.is_empty() {
                    found.push("/System/Library/Fonts/Core/AppleSymbols.ttf");
                }
                found
            })
            .as_slice()
    }
    #[cfg(target_os = "android")]
    {
        &[
            "/system/fonts/NotoSansSymbols2-Regular.ttf",
            "/system/fonts/NotoSansSymbols-Regular-Subsetted.ttf",
            "/system/fonts/NotoSansSymbols-Regular-Subsetted2.ttf",
            "/system/fonts/Roboto-Regular.ttf",
            "/system/fonts/DroidSansFallback.ttf",
        ]
    }
    #[cfg(target_os = "windows")]
    {
        static FILES: std::sync::OnceLock<Vec<&'static str>> = std::sync::OnceLock::new();
        FILES
            .get_or_init(|| {
                let windir = std::env::var("WINDIR").unwrap_or_else(|_| r"C:\Windows".to_string());
                ["seguisym.ttf", "seguiemj.ttf"]
                    .iter()
                    .map(|f| format!(r"{windir}\Fonts\{f}"))
                    .map(|p| &*Box::leak(p.into_boxed_str()))
                    .collect()
            })
            .as_slice()
    }
    #[cfg(not(any(target_os = "macos", target_os = "ios", target_os = "android", target_os = "windows")))]
    {
        &[
            "/usr/share/fonts/noto/NotoSansSymbols2-Regular.ttf",
            "/usr/share/fonts/truetype/noto/NotoSansSymbols2-Regular.ttf",
            "/usr/share/fonts/noto/NotoSansSymbols-Regular.ttf",
            "/usr/share/fonts/truetype/noto/NotoSansSymbols-Regular.ttf",
            "/usr/share/fonts/TTF/DejaVuSans.ttf",
            "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
        ]
    }
}

/// First available system CJK fallback font (Chinese / Japanese / Korean) when
/// Studio's own `PlatformContent/pc/fonts/NotoSansCJK*` is unavailable.
pub fn cjk_fallback_font_file() -> Option<std::path::PathBuf> {
    #[cfg(target_os = "macos")]
    {
        const CANDIDATES: &[&str] = &[
            "/System/Library/Fonts/PingFang.ttc",
            "/System/Library/Fonts/Hiragino Sans GB.ttc",
            "/System/Library/Fonts/STHeiti Light.ttc",
            "/System/Library/Fonts/Hiragino Sans W3.ttc",
            "/System/Library/Fonts/AppleSDGothicNeo.ttc",
        ];
        CANDIDATES.iter().map(std::path::PathBuf::from).find(|p| p.is_file())
    }
    #[cfg(target_os = "ios")]
    {
        const CANDIDATES: &[&str] = &[
            "/System/Library/Fonts/Core/PingFang.ttc",
            "/System/Library/Fonts/LanguageSupport/PingFang.ttc",
        ];
        CANDIDATES.iter().map(std::path::PathBuf::from).find(|p| p.is_file())
    }
    #[cfg(target_os = "android")]
    {
        const CANDIDATES: &[&str] = &[
            "/system/fonts/NotoSansCJK-Regular.ttc",
            "/system/fonts/DroidSansFallback.ttf",
        ];
        CANDIDATES.iter().map(std::path::PathBuf::from).find(|p| p.is_file())
    }
    #[cfg(target_os = "windows")]
    {
        let windir = std::env::var("WINDIR").unwrap_or_else(|_| r"C:\Windows".to_string());
        const CANDIDATES: &[&str] = &[
            "msyh.ttc",
            "msyhl.ttc",
            "simsun.ttc",
            "YuGothR.ttc",
            "malgun.ttf",
        ];
        CANDIDATES
            .iter()
            .map(|f| std::path::PathBuf::from(format!(r"{windir}\Fonts\{f}")))
            .find(|p| p.is_file())
    }
    #[cfg(not(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "android",
        target_os = "windows",
        target_arch = "wasm32"
    )))]
    {
        const CANDIDATES: &[&str] = &[
            "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
            "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
            "/usr/share/fonts/google-noto-cjk/NotoSansCJK-Regular.ttc",
            "/usr/share/fonts/noto-cjk/NotoSansCJKsc-Regular.otf",
            "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.otf",
            "/usr/share/fonts/adobe-source-han-sans/SourceHanSansCN-Regular.otf",
            "/usr/share/fonts/wenquanyi/wqy-zenhei/wqy-zenhei.ttc",
            "/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc",
            "/usr/share/fonts/truetype/wqy/wqy-microhei.ttc",
            "/usr/share/fonts/truetype/droid/DroidSansFallbackFull.ttf",
        ];
        if let Some(p) = CANDIDATES.iter().map(std::path::PathBuf::from).find(|p| p.is_file()) {
            return Some(p);
        }
        // Fallback to fontconfig (`fc-match`) for distros with custom font paths.
        if let Ok(out) = std::process::Command::new("fc-match")
            .args(["-f", "%{file}", ":lang=zh-cn"])
            .output()
        {
            if out.status.success() {
                let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if !s.is_empty() {
                    let p = std::path::PathBuf::from(s);
                    if p.is_file() {
                        return Some(p);
                    }
                }
            }
        }
        None
    }
    #[cfg(target_arch = "wasm32")]
    {
        None
    }
}

/// The names to dlopen a shared library by: `stem` without prefix or suffix
/// ("vpx"), `versions` the sonames to try first ("12" -> libvpx.so.12).
/// macOS also looks in Homebrew's and MacPorts' lib folders, which aren't on
/// the default search path.
#[cfg(unix)]
pub fn shared_library_names(stem: &str, versions: &[&str]) -> Vec<std::ffi::CString> {
    let mut v: Vec<String> = Vec::new();
    if cfg!(target_os = "macos") {
        for dir in ["", "/opt/homebrew/lib/", "/usr/local/lib/", "/opt/local/lib/"] {
            for ver in versions {
                v.push(format!("{dir}lib{stem}.{ver}.dylib"));
            }
            v.push(format!("{dir}lib{stem}.dylib"));
        }
    } else {
        for ver in versions {
            v.push(format!("lib{stem}.so.{ver}"));
        }
        v.push(format!("lib{stem}.so"));
    }
    v.into_iter().filter_map(|s| std::ffi::CString::new(s).ok()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    #[test]
    fn a_session_is_alive_only_since_its_process_started() {
        let pid = std::process::id();
        let started = process_started(pid).expect("start time");
        let age = started.elapsed().expect("started in the past");
        assert!(age < Duration::from_secs(24 * 3600), "{age:?}");
        assert!(session_alive(pid, SystemTime::now()));
        assert!(!session_alive(pid, started - Duration::from_secs(60)));
        assert!(!session_alive(0, SystemTime::now()));
    }

    #[test]
    fn process_stats() {
        if cfg!(any(target_os = "linux", target_os = "macos")) {
            let rss = resident_bytes().expect("resident memory");
            assert!(rss > 1 << 20, "{rss}");
        }
        if cfg!(unix) {
            assert_ne!(load_average(), "?");
        }
    }

    #[cfg(unix)]
    #[test]
    fn library_names() {
        let n: Vec<String> = shared_library_names("vpx", &["9"]).iter().map(|c| c.to_string_lossy().into_owned()).collect();
        if cfg!(target_os = "macos") {
            assert!(n.contains(&"/opt/homebrew/lib/libvpx.dylib".to_string()), "{n:?}");
        } else {
            assert_eq!(n, ["libvpx.so.9", "libvpx.so"]);
        }
    }

    #[cfg(windows)]
    #[test]
    fn trash_goes_to_recycle_bin() {
        let dir = std::env::temp_dir().join(format!("rustudio-recycle-test-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("folder")).unwrap();
        let f = dir.join("gone.txt");
        std::fs::write(&f, "x").unwrap();
        for p in [f, dir.join("folder")] {
            match recycle(&p) {
                Ok(()) => assert!(!p.exists(), "{}", p.display()),
                // A CI runner's profile may have no Recycle Bin.
                Err(e) => eprintln!("Recycle Bin unavailable here: {e}"),
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn trash_goes_to_finder_trash() {
        let dir = std::env::temp_dir().join(format!("rustudio-trash-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("gone.txt");
        std::fs::write(&f, "x").unwrap();
        match trash_item(&f) {
            Ok(put) => {
                assert!(!f.exists());
                // Leave nothing behind in the person's Trash.
                if let Some(p) = put {
                    let _ = std::fs::remove_file(p);
                }
            }
            // A CI runner may have no Trash.
            Err(e) => eprintln!("trash unavailable here: {e}"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    // An iOS path: on a Windows host `std::path::absolute` puts a drive in
    // front of it (`C:\var\mobile\...`), which no iOS build ever sees.
    #[cfg(unix)]
    #[test]
    fn shared_documents_url_percent_encodes_spaces() {
        let u = ios_shared_documents_url(Path::new("/var/mobile/Application Support/My Place"));
        assert_eq!(u, "shareddocuments:///var/mobile/Application%20Support/My%20Place");
    }

    #[test]
    fn ios_ram_tier_thresholds_separate_2gb_3gb_and_4gb_devices() {
        const MIB: u64 = 1024 * 1024;
        // 2 GB iPhone 8 / iPad 6 (~1.92–2.0 GiB usable)
        assert!(ios_is_ultra_low_ram_for(Some(1950 * MIB)));
        assert!(ios_is_low_ram_for(Some(1950 * MIB)));
        assert!(ios_is_ultra_low_ram_for(Some(2048 * MIB)));
        assert!(ios_is_low_ram_for(Some(2048 * MIB)));
        // 3 GB iPhone 8 Plus / X / XR (~2.85–3.0 GiB usable)
        assert!(!ios_is_ultra_low_ram_for(Some(2900 * MIB)));
        assert!(ios_is_low_ram_for(Some(2900 * MIB)));
        assert!(!ios_is_ultra_low_ram_for(Some(3072 * MIB)));
        assert!(ios_is_low_ram_for(Some(3072 * MIB)));
        // 4 GB iPhone 11 / 12 / 13 (~3.75–4.0 GiB usable) -> unchanged standard tier
        assert!(!ios_is_ultra_low_ram_for(Some(3800 * MIB)));
        assert!(!ios_is_low_ram_for(Some(3800 * MIB)));
        assert!(!ios_is_low_ram_for(Some(4096 * MIB)));
        // Unknown RAM -> unchanged standard tier
        assert!(!ios_is_ultra_low_ram_for(None));
        assert!(!ios_is_low_ram_for(None));
    }
}
