//! Cross-platform background work seam.
//!
//! Native builds spawn a named OS thread (`std::thread::Builder`). On
//! `wasm32`, OS threads are unavailable on the main browser thread without
//! `SharedArrayBuffer` workers, so callers can either schedule a local async
//! task (`spawn_local`) or run a lightweight fallback (`spawn_named`).

/// Spawns a named background closure on native targets.
///
/// On `wasm32`, executes the closure via a microtask on the browser event loop
/// (`wasm_bindgen_futures::spawn_local`) so callers do not panic on
/// `std::thread::spawn`. Heavy CPU tasks on the web should be migrated to Web
/// Workers in M5.
#[cfg(not(target_arch = "wasm32"))]
pub fn spawn_named<F>(name: &str, f: F) -> Result<(), String>
where
    F: FnOnce() + Send + 'static,
{
    std::thread::Builder::new()
        .name(name.to_owned())
        .spawn(crate::loading::counted(f))
        .map(|_| ())
        .map_err(|e| format!("failed to spawn thread '{name}': {e}"))
}

/// Spawns a named background closure on `wasm32` onto the JS microtask queue.
#[cfg(target_arch = "wasm32")]
pub fn spawn_named<F>(_name: &str, f: F) -> Result<(), String>
where
    F: FnOnce() + 'static,
{
    wasm_bindgen_futures::spawn_local(async move {
        f();
    });
    Ok(())
}

/// Spawns a `!Send` async future on `wasm32` via `wasm_bindgen_futures`.
#[cfg(target_arch = "wasm32")]
pub fn spawn_local<F>(fut: F)
where
    F: std::future::Future<Output = ()> + 'static,
{
    wasm_bindgen_futures::spawn_local(fut);
}
