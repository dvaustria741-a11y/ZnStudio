//! Crash reports: a panic (any thread) or a fatal signal writes
//! `~/.cache/rustudio/crash/<timestamp>-<pid>.txt` with a backtrace, and the
//! next start lists any report it hasn't mentioned yet in Output. A crash is
//! never silent, even when rustudio was started from a launcher with no
//! terminal.

use std::backtrace::Backtrace;
use std::ffi::CString;
use std::io::Write;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

/// Where reports go.
pub fn dir() -> PathBuf {
    #[cfg(target_os = "android")]
    if let Some(ext) = crate::android_ffi::logs_dir() {
        return ext.join("crash");
    }
    crate::paths::cache().join("rustudio").join("crash")
}

/// The report file named for this process (made at install, so the signal
/// handler needs no allocation to find it).
static SIGNAL_PATH: OnceLock<CString> = OnceLock::new();
/// The first fatal event writes the report; a panic that then aborts must
/// not overwrite its own report with the abort's.
static WRITTEN: AtomicBool = AtomicBool::new(false);

thread_local! {
    /// Inside `recoverable`: a panic here is caught and handled, not a crash.
    static RECOVERING: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// Run `f`, catching a panic in it (the caller falls back). Such a panic is
/// expected, so it writes no crash report.
pub fn recoverable<R>(f: impl FnOnce() -> R) -> std::thread::Result<R> {
    RECOVERING.with(|r| r.set(r.get() + 1));
    let out = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
    RECOVERING.with(|r| r.set(r.get() - 1));
    out
}

fn stamp() -> String {
    chrono::Local::now().format("%Y%m%d-%H%M%S").to_string()
}

/// Command-line arguments with anything that looks like a credential removed.
fn args_line() -> String {
    std::env::args()
        .map(|a| {
            if a.contains("ROBLOSECURITY") || a.contains("WARNING:-DO-NOT-SHARE") || a.len() > 200 {
                "<redacted>".to_string()
            } else {
                a
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn header(kind: &str) -> String {
    format!(
        "rustudio {} ({}) crashed: {kind}\npid {}\nargs: {}\n\n",
        env!("CARGO_PKG_VERSION"),
        option_env!("RUSTUDIO_GIT_SHA")
            .or(option_env!("RUSTUDIO_GIT"))
            .unwrap_or("unknown commit"),
        std::process::id(),
        args_line()
    )
}

fn write_report(body: &str) -> Option<PathBuf> {
    let d = dir();
    std::fs::create_dir_all(&d).ok()?;
    let path = d.join(format!("{}-{}.txt", stamp(), std::process::id()));
    let mut f = std::fs::File::create(&path).ok()?;
    f.write_all(body.as_bytes()).ok()?;
    Some(path)
}

/// Install the panic hook and the fatal-signal handlers. Call first in main.
pub fn install() {
    let path = dir().join(format!("{}-{}.txt", stamp(), std::process::id()));
    let _ = SIGNAL_PATH.set(CString::new(path.to_string_lossy().as_bytes()).unwrap_or_default());

    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if RECOVERING.with(|r| r.get()) > 0 {
            return;
        }
        // Write first, then let the default hook print to stderr as before.
        if !WRITTEN.swap(true, Ordering::SeqCst) {
            let thread = std::thread::current();
            let name = thread.name().unwrap_or("<unnamed>").to_string();
            let msg = info
                .payload()
                .downcast_ref::<&str>()
                .map(|s| s.to_string())
                .or_else(|| info.payload().downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "<non-string panic payload>".into());
            let loc = info
                .location()
                .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
                .unwrap_or_default();
            crate::diagnostics::panic_at(&loc);
            let bt = Backtrace::force_capture();
            #[cfg(unix)]
            let native = {
                let ips = native_bt::capture(48);
                if ips.is_empty() {
                    String::new()
                } else {
                    format!("native frames:\n{}\n", native_bt::format_frames(&ips))
                }
            };
            #[cfg(not(unix))]
            let native = String::new();
            let body = format!(
                "{}panic in thread '{name}' at {loc}:\n{msg}\n\n{native}backtrace:\n{bt}\n",
                header("panic")
            );
            if let Some(p) = write_report(&body) {
                eprintln!("rustudio: crash report written to {}", p.display());
            }
        }
        default_hook(info);
    }));

    let _ = std::fs::create_dir_all(dir());

    #[cfg(target_os = "ios")]
    crate::ios_ffi::set_objc_exception_callback(on_ios_objc_exception);
    // SAFETY: plain sigaction setup; the handler below only uses
    // async-signal-safe calls until it has written the basic note.
    #[cfg(unix)]
    unsafe {
        // An alternate stack, so a stack overflow can still run the handler.
        let size = 64 * 1024;
        let stack = libc::mmap(
            std::ptr::null_mut(),
            size,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
            -1,
            0,
        );
        if stack != libc::MAP_FAILED {
            let ss = libc::stack_t {
                ss_sp: stack,
                ss_flags: 0,
                ss_size: size,
            };
            libc::sigaltstack(&ss, std::ptr::null_mut());
        }
        // (SIGTRAP: a trap instruction on arm64, e.g. Luau's __builtin_trap,
        // which is SIGILL on x86_64.)
        for sig in [libc::SIGSEGV, libc::SIGBUS, libc::SIGILL, libc::SIGFPE, libc::SIGTRAP, libc::SIGABRT] {
            let mut sa: libc::sigaction = std::mem::zeroed();
            sa.sa_sigaction = on_signal as *const () as usize;
            sa.sa_flags = libc::SA_SIGINFO | libc::SA_ONSTACK | libc::SA_RESETHAND;
            libc::sigemptyset(&mut sa.sa_mask);
            let mut old: libc::sigaction = std::mem::zeroed();
            if libc::sigaction(sig, &sa, &mut old) == 0 {
                OLD[slot(sig)] = old;
            }
        }
    }

    #[cfg(windows)]
    unsafe {
        // Reserve stack space so a STATUS_STACK_OVERFLOW can still run the filter.
        let mut guarantee: u32 = 64 * 1024;
        windows_sys::Win32::System::Threading::SetThreadStackGuarantee(&mut guarantee);
        windows_sys::Win32::System::Diagnostics::Debug::SetUnhandledExceptionFilter(Some(
            on_windows_exception,
        ));
    }
}

#[cfg(windows)]
fn windows_exception_name(code: u32) -> &'static str {
    match code {
        0xC000_0005 => "STATUS_ACCESS_VIOLATION",
        0xC000_00FD => "STATUS_STACK_OVERFLOW",
        0xC000_001D => "STATUS_ILLEGAL_INSTRUCTION",
        0xC000_0094 => "STATUS_INTEGER_DIVIDE_BY_ZERO",
        0xC000_008E => "STATUS_FLOAT_DIVIDE_BY_ZERO",
        0xC000_0374 => "STATUS_HEAP_CORRUPTION",
        0xC000_0409 => "STATUS_STACK_BUFFER_OVERRUN",
        0x8000_0003 => "STATUS_BREAKPOINT",
        _ => "WINDOWS_EXCEPTION",
    }
}

#[cfg(windows)]
unsafe extern "system" fn on_windows_exception(
    info: *const windows_sys::Win32::System::Diagnostics::Debug::EXCEPTION_POINTERS,
) -> i32 {
    if !WRITTEN.swap(true, Ordering::SeqCst) {
        let (code, addr) = if !info.is_null() {
            let rec = (*info).ExceptionRecord;
            if !rec.is_null() {
                ((*rec).ExceptionCode as u32, (*rec).ExceptionAddress as usize)
            } else {
                (0, 0)
            }
        } else {
            (0, 0)
        };
        let name = windows_exception_name(code);
        let summary = format!("{name} (0x{code:08X}) at 0x{addr:016X}");
        crate::diagnostics::fatal_note(&format!("Native exception {summary}; see crash report"));
        let bt = if code == 0xC000_00FD {
            "<skipped on stack overflow>".to_string()
        } else {
            Backtrace::force_capture().to_string()
        };
        let body = format!(
            "{}native exception: {summary}\n\nbacktrace:\n{bt}\n",
            header("windows exception")
        );
        let _ = write_report(&body);
    }
    windows_sys::Win32::System::Diagnostics::Debug::EXCEPTION_CONTINUE_SEARCH
}

#[cfg(unix)]
static mut OLD: [libc::sigaction; 6] = unsafe { std::mem::zeroed() };

#[cfg(unix)]
fn slot(sig: libc::c_int) -> usize {
    match sig {
        libc::SIGSEGV => 0,
        libc::SIGBUS => 1,
        libc::SIGILL => 2,
        libc::SIGFPE => 3,
        libc::SIGTRAP => 4,
        _ => 5,
    }
}

#[cfg(unix)]
fn sig_name(sig: libc::c_int) -> &'static [u8] {
    match sig {
        libc::SIGSEGV => b"SIGSEGV (invalid memory access)",
        libc::SIGBUS => b"SIGBUS",
        libc::SIGILL => b"SIGILL",
        libc::SIGFPE => b"SIGFPE",
        libc::SIGTRAP => b"SIGTRAP (trap instruction)",
        _ => b"SIGABRT (abort)",
    }
}

#[cfg(unix)]
mod native_bt {
    use std::ffi::{CStr, c_int, c_void};
    use std::fmt::Write as _;

    #[repr(C)]
    struct UnwindContext(c_void);

    type TraceFn = extern "C" fn(*mut UnwindContext, *mut c_void) -> c_int;

    const URC_NO_REASON: c_int = 0;
    const URC_END_OF_STACK: c_int = 5;

    unsafe extern "C" {
        fn _Unwind_Backtrace(trace: TraceFn, arg: *mut c_void) -> c_int;
    }

    #[cfg(target_arch = "arm")]
    unsafe fn unwind_get_ip(ctx: *mut UnwindContext) -> usize {
        unsafe extern "C" {
            fn _Unwind_VRS_Get(
                ctx: *mut UnwindContext,
                regclass: c_int,
                regno: u32,
                representation: c_int,
                valuep: *mut c_void,
            ) -> c_int;
        }
        let mut val: u32 = 0;
        let _ = unsafe { _Unwind_VRS_Get(ctx, 0, 15, 0, (&mut val as *mut u32).cast()) };
        (val & !1) as usize
    }

    #[cfg(not(target_arch = "arm"))]
    unsafe fn unwind_get_ip(ctx: *mut UnwindContext) -> usize {
        unsafe extern "C" {
            fn _Unwind_GetIP(ctx: *mut UnwindContext) -> usize;
        }
        unsafe { _Unwind_GetIP(ctx) }
    }

    struct State {
        ips: Vec<usize>,
        max: usize,
    }

    extern "C" fn trace_cb(ctx: *mut UnwindContext, arg: *mut c_void) -> c_int {
        let state = unsafe { &mut *arg.cast::<State>() };
        if state.ips.len() >= state.max {
            return URC_END_OF_STACK;
        }
        let ip = unsafe { unwind_get_ip(ctx) };
        if ip == 0 {
            return URC_END_OF_STACK;
        }
        state.ips.push(ip);
        URC_NO_REASON
    }

    pub fn capture(max: usize) -> Vec<usize> {
        let mut state = State {
            ips: Vec::with_capacity(max.min(64)),
            max,
        };
        unsafe {
            _Unwind_Backtrace(trace_cb, (&mut state as *mut State).cast());
        }
        state.ips
    }

    pub fn format_frames(ips: &[usize]) -> String {
        let mut out = String::new();
        for (i, &ip) in ips.iter().enumerate() {
            let mut info: libc::Dl_info = unsafe { std::mem::zeroed() };
            let ok = unsafe { libc::dladdr(ip as *const c_void, &mut info) } != 0;
            if ok {
                let fname = if info.dli_fname.is_null() {
                    None
                } else {
                    Some(unsafe { CStr::from_ptr(info.dli_fname) }.to_string_lossy())
                };
                let lib = fname
                    .as_deref()
                    .and_then(|s| s.rsplit('/').next())
                    .filter(|s| !s.is_empty())
                    .unwrap_or("<unknown>");
                let rel = ip.saturating_sub(info.dli_fbase as usize);
                if !info.dli_sname.is_null() {
                    let sym = unsafe { CStr::from_ptr(info.dli_sname) }.to_string_lossy();
                    let sym_off = ip.saturating_sub(info.dli_saddr as usize);
                    let _ = writeln!(out, "  {i}: {lib}+0x{rel:x} ({sym}+0x{sym_off:x}) [0x{ip:x}]");
                } else {
                    let _ = writeln!(out, "  {i}: {lib}+0x{rel:x} [0x{ip:x}]");
                }
            } else {
                let _ = writeln!(out, "  {i}: <unmapped> [0x{ip:x}]");
            }
        }
        out
    }

    pub fn current_thread_name() -> String {
        let mut buf = [0u8; 64];
        #[cfg(any(target_os = "linux", target_os = "android"))]
        unsafe {
            if libc::prctl(libc::PR_GET_NAME, buf.as_mut_ptr(), 0, 0, 0) == 0 {
                let len = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
                if len > 0 {
                    return String::from_utf8_lossy(&buf[..len]).into_owned();
                }
            }
        }
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        unsafe {
            if libc::pthread_getname_np(libc::pthread_self(), buf.as_mut_ptr().cast(), buf.len()) == 0 {
                let len = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
                if len > 0 {
                    return String::from_utf8_lossy(&buf[..len]).into_owned();
                }
            }
        }
        "<unnamed>".to_string()
    }

    pub unsafe fn format_siginfo(info: *const libc::siginfo_t) -> String {
        if info.is_null() {
            return String::new();
        }
        let code = unsafe { (*info).si_code };
        #[cfg(any(target_os = "linux", target_os = "android"))]
        let addr = unsafe { (*info).si_addr() as usize };
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        let addr = unsafe { (*info).si_addr as usize };
        #[cfg(not(any(
            target_os = "linux",
            target_os = "android",
            target_os = "macos",
            target_os = "ios"
        )))]
        let addr = 0usize;
        format!("fault: si_code={code} addr=0x{addr:x}\n")
    }
}

#[cfg(unix)]
extern "C" fn on_signal(sig: libc::c_int, info: *mut libc::siginfo_t, ctx: *mut libc::c_void) {
    // SAFETY: async-signal-safe calls (open/write/close/alarm/sigaction) for
    // the note; the backtrace after it is best effort under a 5 s alarm, so
    // a lock held by the faulting thread turns into an exit, not a hang.
    unsafe {
        if !WRITTEN.swap(true, Ordering::SeqCst) {
            if let Some(p) = SIGNAL_PATH.get() {
                let fd = libc::open(p.as_ptr(), libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC, 0o644);
                if fd >= 0 {
                    let w = |b: &[u8]| {
                        libc::write(fd, b.as_ptr().cast(), b.len());
                    };
                    w(b"rustudio crashed: fatal signal ");
                    w(sig_name(sig));
                    w(b"\n\n");
                    libc::alarm(5);
                    // Not async-signal-safe; we are dying anyway.
                    let thread = native_bt::current_thread_name();
                    let fault = native_bt::format_siginfo(info);
                    let ips = native_bt::capture(48);
                    let native = native_bt::format_frames(&ips);
                    let body = format!(
                        "{}thread: {thread}\n{fault}native frames:\n{native}\nbacktrace:\n{}\n",
                        header("signal"),
                        Backtrace::force_capture()
                    );
                    w(body.as_bytes());
                    libc::close(fd);
                    libc::alarm(0);
                }
            }
        }
        // Hand the signal to whoever had it before (Rust's stack-overflow
        // reporter, or the default action that dumps core).
        let old = &raw const OLD;
        let old = &(*old)[slot(sig)];
        libc::sigaction(sig, old, std::ptr::null_mut());
        if old.sa_sigaction != libc::SIG_DFL && old.sa_sigaction != libc::SIG_IGN {
            if old.sa_flags & libc::SA_SIGINFO != 0 {
                let f: extern "C" fn(libc::c_int, *mut libc::siginfo_t, *mut libc::c_void) =
                    std::mem::transmute(old.sa_sigaction);
                f(sig, info, ctx);
            } else {
                let f: extern "C" fn(libc::c_int) = std::mem::transmute(old.sa_sigaction);
                f(sig);
            }
            return;
        }
        if sig == libc::SIGABRT {
            libc::raise(sig);
        }
        // Returning re-runs the faulting instruction under the default action.
    }
}

/// Record an unhandled platform exception (for example an iOS Objective-C
/// `NSException`) before the runtime aborts. Sets `WRITTEN` so the subsequent
/// `SIGABRT` signal handler does not overwrite the structured exception report.
pub fn record_platform_exception(kind: &str, summary: &str, details: &str) {
    if !WRITTEN.swap(true, Ordering::SeqCst) {
        crate::diagnostics::fatal_note(&format!("{kind}: {summary}"));
        let body = format!(
            "rustudio crashed: fatal {kind}: {summary}\n\n{}{details}\n",
            header(kind)
        );
        if let Some(p) = write_report(&body) {
            eprintln!("rustudio: crash report written to {}", p.display());
        }
    }
}

#[cfg(target_os = "ios")]
extern "C" fn on_ios_objc_exception(
    name: *const std::os::raw::c_char,
    reason: *const std::os::raw::c_char,
    stack: *const std::os::raw::c_char,
) {
    let to_str = |p: *const std::os::raw::c_char| -> String {
        if p.is_null() {
            String::new()
        } else {
            // SAFETY: `IosBridge.swift` passes NUL-terminated UTF-8 strings alive for this call.
            unsafe { std::ffi::CStr::from_ptr(p).to_string_lossy().into_owned() }
        }
    };
    let name = to_str(name);
    let reason = to_str(reason);
    let stack = to_str(stack);
    let summary = if reason.is_empty() {
        name.clone()
    } else {
        format!("{name}: {reason}")
    };
    let details = format!("NSException: {name}\nreason: {reason}\n\ncallStackSymbols:\n{stack}");
    record_platform_exception("objc exception", &summary, &details);
}

/// Reports from earlier runs not yet shown, oldest first, as Output lines.
/// Each is shown once (`.shown` remembers them).
pub fn unseen_reports() -> Vec<String> {
    let d = dir();
    let seen_file = d.join(".shown");
    let seen = std::fs::read_to_string(&seen_file).unwrap_or_default();
    let mine = SIGNAL_PATH
        .get()
        .and_then(|p| p.to_str().ok())
        .map(|s| s.to_string())
        .unwrap_or_default();
    let mut found: Vec<PathBuf> = std::fs::read_dir(&d)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            let n = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
            n.len() > 16
                && n.ends_with(".txt")
                && n.as_bytes()[..8].iter().all(u8::is_ascii_digit)
                && n.as_bytes()[8] == b'-'
                && !seen.lines().any(|l| l == n)
                && p.to_str() != Some(mine.as_str())
        })
        .collect();
    found.sort();
    let mut lines = Vec::new();
    let mut add = String::new();
    for p in found {
        let text = std::fs::read_to_string(&p).unwrap_or_default();
        // The first line after the header that says what happened.
        let what = text
            .lines()
            .find(|l| l.starts_with("panic in thread") || l.starts_with("rustudio crashed: fatal"))
            .unwrap_or("crash")
            .to_string();
        let msg = text
            .lines()
            .skip_while(|l| !l.starts_with("panic in thread"))
            .nth(1)
            .map(|m| format!(" — {m}"))
            .unwrap_or_default();
        lines.push(format!(
            "rustudio crashed last time: {what}{msg}. Report: {}",
            p.display()
        ));
        if let Some(n) = p.file_name().and_then(|n| n.to_str()) {
            add.push_str(n);
            add.push('\n');
        }
    }
    if !add.is_empty() {
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&seen_file) {
            let _ = f.write_all(add.as_bytes());
        }
    }
    lines
}

#[cfg(all(test, unix))]
mod tests {
    use super::native_bt;

    #[test]
    fn native_backtrace_formats_module_relative_offsets() {
        let ips = native_bt::capture(16);
        assert!(!ips.is_empty(), "expected at least one native frame");
        let text = native_bt::format_frames(&ips);
        assert!(
            text.contains("+0x"),
            "expected dladdr module+0xoffset in native frames:\n{text}"
        );
        for line in text.lines() {
            // Ensure directory paths were stripped to module basenames.
            let module = line.split_whitespace().nth(1).unwrap_or("");
            assert!(
                !module.contains('/'),
                "module name should be basename only, got {module:?} in {line:?}"
            );
        }
    }
}
