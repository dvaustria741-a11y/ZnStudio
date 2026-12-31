//! The float mode scripts run in. Roblox runs its scripts with x86's SSE
//! flush-to-zero on and denormals-are-zero off (MXCSR bit 15 set, bit 6
//! clear): an operation whose result is subnormal gives zero, while a
//! subnormal operand is still read as itself, so reads, comparisons and
//! scaling keep one. A client runs its render step without it:
//! RenderStepped, PreRender and the render-step bindings, the threads those
//! resume, the tween step and the deferred work flushed in the step keep
//! subnormals; a server's tween step flushes. Its C library's number
//! formatting (string.format's %e, %f and %g) reads a subnormal as zero in
//! the flushing mode, and its ldexp keeps a subnormal result.
//!
//! Measured (Studio 0.747; REE tools/parity/probes/float_flush.luau and
//! tween_subnormal.luau, client and server; REE src/lua/float_mode.rs).
//!
//! The mode is the calling thread's, as the hardware's is. Scripts enter it
//! where the runtime runs them ([`FloatFlushGuard`]); the client's render
//! step pins the default mode for everything it runs ([`RenderStepFloat`]).
//! Only x86-64 has a mode that flushes results alone; elsewhere nothing
//! changes and scripts keep subnormals everywhere.

use std::cell::Cell;

/// MXCSR's flush-to-zero and denormals-are-zero bits.
#[cfg(target_arch = "x86_64")]
const MODE_BITS: u32 = 0x8040;
/// Flush-to-zero alone: the scripts' mode.
#[cfg(target_arch = "x86_64")]
const FLUSH: u32 = 0x8000;

thread_local! {
    /// Set while a client's render step runs: scripts keep subnormals there.
    static KEEP: Cell<bool> = const { Cell::new(false) };
}

#[cfg(target_arch = "x86_64")]
#[inline]
fn csr() -> u32 {
    let mut v: u32 = 0;
    // SAFETY: stores the mode register into a local.
    unsafe { std::arch::asm!("stmxcsr [{}]", in(reg) &mut v, options(nostack, preserves_flags)) };
    v
}

#[cfg(target_arch = "x86_64")]
#[inline]
fn set_csr(v: u32) {
    // SAFETY: only the two mode bits differ from the value read before
    // (Rust's code generation assumes them clear; a script's call runs Rust
    // with flush-to-zero on, as Roblox's engine code runs in its scripts' mode).
    unsafe { std::arch::asm!("ldmxcsr [{}]", in(reg) &v, options(nostack, readonly, preserves_flags)) };
}

/// Sets the mode bits to `bits`; the previous register value when that
/// changed it.
#[cfg(target_arch = "x86_64")]
#[inline]
fn apply(bits: u32) -> Option<u32> {
    let prev = csr();
    let next = (prev & !MODE_BITS) | bits;
    (next != prev).then(|| {
        set_csr(next);
        prev
    })
}

/// Whether script work on this thread flushes subnormal results now.
#[inline]
pub fn flushing() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        csr() & MODE_BITS == FLUSH
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        false
    }
}

/// Runs scripts in the flushing mode while it lives (inside a client's
/// render step, the default mode stays); the caller's mode comes back on
/// drop.
pub struct FloatFlushGuard {
    #[cfg(target_arch = "x86_64")]
    prev: Option<u32>,
}

impl FloatFlushGuard {
    #[inline]
    pub fn enter() -> Self {
        #[cfg(target_arch = "x86_64")]
        {
            Self { prev: if KEEP.get() { None } else { apply(FLUSH) } }
        }
        #[cfg(not(target_arch = "x86_64"))]
        {
            Self {}
        }
    }
}

impl Drop for FloatFlushGuard {
    #[inline]
    fn drop(&mut self) {
        #[cfg(target_arch = "x86_64")]
        if let Some(prev) = self.prev {
            set_csr(prev);
        }
    }
}

/// A client's render step while it lives: everything it runs keeps
/// subnormals, the flushing mode's guards inside it included.
pub struct RenderStepFloat {
    #[cfg(target_arch = "x86_64")]
    prev: Option<u32>,
    keep: bool,
}

impl RenderStepFloat {
    pub fn enter() -> Self {
        let keep = KEEP.replace(true);
        #[cfg(target_arch = "x86_64")]
        {
            Self { prev: apply(0), keep }
        }
        #[cfg(not(target_arch = "x86_64"))]
        {
            Self { keep }
        }
    }
}

impl Drop for RenderStepFloat {
    fn drop(&mut self) {
        KEEP.set(self.keep);
        #[cfg(target_arch = "x86_64")]
        if let Some(prev) = self.prev {
            set_csr(prev);
        }
    }
}

/// Runs `f` in the flushing mode: engine work a server does in its scripts'
/// mode (its tween step).
pub fn flushed<R>(f: impl FnOnce() -> R) -> R {
    #[cfg(target_arch = "x86_64")]
    let _prev = Restore(apply(FLUSH));
    f()
}

/// Runs `f` in the default mode, which keeps subnormals: a client's tween
/// step, wherever it runs.
pub fn default_mode<R>(f: impl FnOnce() -> R) -> R {
    #[cfg(target_arch = "x86_64")]
    let _prev = Restore(apply(0));
    f()
}

/// Puts back the register value a mode change replaced.
#[cfg(target_arch = "x86_64")]
struct Restore(Option<u32>);

#[cfg(target_arch = "x86_64")]
impl Drop for Restore {
    fn drop(&mut self) {
        if let Some(prev) = self.0 {
            set_csr(prev);
        }
    }
}

mod format {
    use mlua::ffi;
    use std::ffi::c_int;
    use std::sync::OnceLock;

    /// Luau's string.format.
    static LUAU_FORMAT: OnceLock<ffi::lua_CFunction> = OnceLock::new();

    /// string.format: in the flushing mode a subnormal number that a %e, %f
    /// or %g conversion reads prints as a zero of its sign (REE float_flush
    /// "format 0 0 0 0.000e+00"); %s, %q and %* print it as tostring does.
    unsafe extern "C-unwind" fn format(l: *mut ffi::lua_State) -> c_int {
        let Some(&luau) = LUAU_FORMAT.get() else { return 0 };
        if super::flushing() {
            flush_float_args(l);
        }
        luau(l)
    }

    unsafe fn flush_float_args(l: *mut ffi::lua_State) {
        let top = ffi::lua_gettop(l);
        let subnormal = |i: c_int| ffi::lua_type(l, i) == ffi::LUA_TNUMBER && ffi::lua_tonumber(l, i).is_subnormal();
        if ffi::lua_type(l, 1) != ffi::LUA_TSTRING || !(2..=top).any(subnormal) {
            return;
        }
        let mut len = 0usize;
        let ptr = ffi::lua_tolstring(l, 1, &mut len);
        let spec = std::slice::from_raw_parts(ptr as *const u8, len);
        let mut arg: c_int = 1;
        let mut i = 0;
        while i < spec.len() {
            if spec[i] != b'%' {
                i += 1;
                continue;
            }
            i += 1;
            match spec.get(i) {
                Some(b'%') => {
                    i += 1;
                    continue;
                }
                None => break,
                _ => {}
            }
            while spec.get(i).is_some_and(|c| b"-+ #0".contains(c)) {
                i += 1;
            }
            while spec.get(i).is_some_and(u8::is_ascii_digit) {
                i += 1;
            }
            if spec.get(i) == Some(&b'.') {
                i += 1;
                while spec.get(i).is_some_and(u8::is_ascii_digit) {
                    i += 1;
                }
            }
            let Some(&conv) = spec.get(i) else { break };
            i += 1;
            arg += 1;
            if arg > top {
                break;
            }
            if matches!(conv, b'e' | b'E' | b'f' | b'F' | b'g' | b'G') && subnormal(arg) {
                let v = ffi::lua_tonumber(l, arg);
                ffi::lua_pushnumber(l, 0.0_f64.copysign(v));
                ffi::lua_replace(l, arg);
            }
        }
    }

    /// Puts the flushing string.format in the string library (before it is
    /// frozen and copied into the public globals).
    pub fn install(lua: &mlua::Lua) -> mlua::Result<()> {
        let string: mlua::Table = lua.globals().raw_get("string")?;
        let luau: mlua::Function = string.raw_get("format")?;
        // SAFETY: reads the C function behind Luau's string.format, then
        // pushes a C closure named as Luau's for its error messages.
        let wrapped = unsafe {
            lua.exec_raw::<mlua::Function>(luau, |l| {
                if let Some(f) = ffi::lua_tocfunction(l, -1) {
                    let _ = LUAU_FORMAT.set(f);
                }
                ffi::lua_pop(l, 1);
                ffi::lua_pushcclosurek(l, format, c"format".as_ptr(), 0, None);
            })?
        };
        if LUAU_FORMAT.get().is_some() {
            string.raw_set("format", wrapped)?;
        }
        // (keeps the C library's replacement linked in ahead of libm's)
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        std::hint::black_box(super::ldexp as extern "C" fn(f64, c_int) -> f64);
        Ok(())
    }
}

pub use format::install;

/// ldexp as Roblox's C library computes it: exact, with a subnormal result
/// rounded to nearest even and kept in the flushing mode (REE float_flush
/// "ldexp 0000000000000001 0000100000000000", run time and folded), where
/// glibc's multiplies and flushes it. Luau's math.ldexp, its fast call and
/// its compiler's folding all call the C library's ldexp, so this one takes
/// its place in the process (Linux; elsewhere the platform's own).
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[no_mangle]
pub extern "C" fn ldexp(x: f64, e: std::ffi::c_int) -> f64 {
    ldexp_exact(x, e)
}

/// `x * 2^e` from the bits alone (no float operation, so no mode applies).
pub fn ldexp_exact(x: f64, e: i32) -> f64 {
    const MANT: u64 = (1 << 52) - 1;
    let bits = x.to_bits();
    let sign = bits & (1 << 63);
    let mut exp = ((bits >> 52) & 0x7ff) as i64;
    let mut mant = bits & MANT;
    if exp == 0x7ff || (exp == 0 && mant == 0) {
        return x;
    }
    if exp == 0 {
        let shift = i64::from(mant.leading_zeros()) - 11;
        mant <<= shift;
        exp = 1 - shift;
    } else {
        mant |= 1 << 52;
    }
    let to = exp + i64::from(e);
    if to >= 0x7ff {
        return f64::from_bits(sign | (0x7ff << 52));
    }
    if to >= 1 {
        return f64::from_bits(sign | ((to as u64) << 52) | (mant & MANT));
    }
    let shift = 1 - to;
    if shift > 53 {
        return f64::from_bits(sign);
    }
    let q = mant >> shift;
    let rest = mant & ((1 << shift) - 1);
    let half = 1 << (shift - 1);
    let q = if rest > half || (rest == half && q & 1 == 1) { q + 1 } else { q };
    f64::from_bits(sign | q)
}

#[cfg(test)]
mod tests {
    use super::ldexp_exact;

    /// Whether a turn has a length, and its quaternion's CFrame is a number.
    fn turn(spin: f32) -> (bool, bool) {
        use rustudio_core::math::cf32;
        let v = std::hint::black_box([0.0, spin, 0.0f32]);
        let half = cf32::dot3(v, v).sqrt() * 0.5;
        let rot = cf32::rot_from_quat(std::hint::black_box([0.0, half * spin, 0.0, 2.0 * half]));
        (half > 0.0, rot.iter().flatten().all(|x| x.is_finite()))
    }

    const SPINS: [f32; 5] = [1e-3, 1.1e-19, 4e-20, 1e-21, 4e-23];

    /// The square of a tiny turn is subnormal. A client's render step keeps
    /// it, and so does every script where there is no flushing mode: the turn
    /// has a length and a CFrame.
    #[test]
    fn a_tiny_turn_is_kept_in_the_render_step() {
        let _render = super::RenderStepFloat::enter();
        let _flush = super::FloatFlushGuard::enter();
        for spin in SPINS {
            assert_eq!(turn(spin), (true, true), "{spin}");
        }
    }

    /// The flushing mode has neither, as measured.
    #[cfg(target_arch = "x86_64")]
    #[test]
    fn a_tiny_turn_is_flushed_elsewhere() {
        let _flush = super::FloatFlushGuard::enter();
        for spin in SPINS {
            let is_normal = spin * spin >= f32::MIN_POSITIVE;
            assert_eq!(turn(spin), (is_normal, is_normal), "{spin}");
        }
    }

    #[test]
    fn ldexp_rounds_subnormal_results_to_nearest_even() {
        let cases: &[(f64, i32)] = &[
            (1.0, -1074),
            (1.0, -1030),
            (1.0, -1075),
            (3.0, -1076),
            (1.5, -1075),
            (-1.0, -1074),
            (5e-324, 1074),
            (1e-310, 10),
            (0.75, -1073),
            (1.0, 1023),
            (1.0, 1024),
            (-3.5, -2000),
            (123.456, -1060),
        ];
        for &(x, e) in cases {
            let exact = x * 2f64.powi(e.clamp(-1000, 1000)) * 2f64.powi(e - e.clamp(-1000, 1000));
            assert_eq!(ldexp_exact(x, e).to_bits(), exact.to_bits(), "{x} {e}");
        }
        // (2^1024 (1 - 2^-53) * 2^-2097 rounds to 2^-1073)
        assert_eq!(ldexp_exact(f64::MAX, -2097).to_bits(), 2);
        assert!(ldexp_exact(f64::NAN, 3).is_nan());
        assert_eq!(ldexp_exact(f64::INFINITY, -3), f64::INFINITY);
        assert_eq!(ldexp_exact(-0.0, 5).to_bits(), (-0.0f64).to_bits());
    }
}
