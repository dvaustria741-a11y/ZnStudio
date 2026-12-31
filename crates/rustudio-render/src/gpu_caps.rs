//! What the GPU can do and what rustudio asks of it: the device limits
//! (only what the adapter offers), whether the renderer builds its reduced
//! binding set (adapters under 24 sampled textures per stage, and OpenGL),
//! weak-GPU mode (software adapters, OpenGL, integrated GPUs, low-VRAM
//! discrete GPUs: start at the lowest Automatic quality level) and which adapter to pick.

use egui_wgpu::wgpu;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

/// Process-wide GPU VRAM & low-VRAM flags populated once `decide_lowend` runs,
/// so `rustudio-engine` (`gui.rs`) and `world_gui.rs` share the same budgets.
static GLOBAL_VRAM_BYTES: AtomicU64 = AtomicU64::new(0);
static GLOBAL_LOW_VRAM: AtomicBool = AtomicBool::new(false);
static GLOBAL_DISCRETE: AtomicBool = AtomicBool::new(false);
/// `Rgba16Float` format feature flags recorded from the active adapter in
/// `GpuCaps::of_adapter` so `postfx.rs` can gate additive float blending
/// without adding a field to `GpuCaps`.
static RGBA16F_FORMAT_FLAGS_SET: AtomicBool = AtomicBool::new(false);
static RGBA16F_FORMAT_FLAGS: AtomicU32 = AtomicU32::new(0);
static RGBA16F_RENDERABLE: AtomicBool = AtomicBool::new(true);

pub fn record_rgba16f_format_flags(flags: wgpu::TextureFormatFeatureFlags) {
    RGBA16F_FORMAT_FLAGS.store(flags.bits(), Ordering::Relaxed);
    RGBA16F_FORMAT_FLAGS_SET.store(true, Ordering::Relaxed);
}

pub fn record_rgba16f_format_features(features: wgpu::TextureFormatFeatures) {
    RGBA16F_RENDERABLE.store(
        features.allowed_usages.contains(wgpu::TextureUsages::RENDER_ATTACHMENT),
        Ordering::Relaxed,
    );
    record_rgba16f_format_flags(features.flags);
}

pub fn rgba16f_format_flags() -> Option<wgpu::TextureFormatFeatureFlags> {
    RGBA16F_FORMAT_FLAGS_SET
        .load(Ordering::Relaxed)
        .then(|| wgpu::TextureFormatFeatureFlags::from_bits_truncate(RGBA16F_FORMAT_FLAGS.load(Ordering::Relaxed)))
}

/// True when the active adapter supports both rendering to and linearly
/// sampling `Rgba16Float` textures (some Android GLES3 GPUs lack
/// `EXT_color_buffer_half_float` or `OES_texture_half_float_linear`).
pub fn rgba16f_renderable_and_filterable() -> bool {
    if !RGBA16F_FORMAT_FLAGS_SET.load(Ordering::Relaxed) {
        return true;
    }
    let flags = wgpu::TextureFormatFeatureFlags::from_bits_truncate(RGBA16F_FORMAT_FLAGS.load(Ordering::Relaxed));
    RGBA16F_RENDERABLE.load(Ordering::Relaxed)
        && flags.contains(wgpu::TextureFormatFeatureFlags::FILTERABLE)
}

/// True when `name` identifies an Imagination PowerVR A-Series or B-Series
/// mobile GPU (e.g. PowerVR BXM-8-256 on MediaTek Dimensity 7020/7025/7060,
/// PowerVR BXE/BXS/BXT/AXE/AXM).
fn is_powervr_ab_series_gpu(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.split(|c: char| !c.is_ascii_alphanumeric()).any(|tok| {
        matches!(tok, "bxm" | "bxe" | "bxs" | "bxt" | "axe" | "axm")
    })
}

/// True when `name` identifies an Imagination PowerVR mobile GPU (legacy
/// PowerVR Rogue / GE8xxx on budget MediaTek Helio devices, PowerVR A/B-Series
/// such as BXM-8-256 on MediaTek Dimensity 7020/7025/7060, or newer
/// Imagination DXT/E-Series GPUs such as Google Tensor G5/G6).
pub fn is_powervr_gpu(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.contains("powervr")
        || lower.contains("rogue")
        || lower.contains("ge8")
        || is_powervr_ab_series_gpu(&lower)
}

/// True when `name` identifies a legacy Imagination PowerVR Rogue / GE8xxx /
/// GM9xxx / GX6xxx / SGX mobile GPU (e.g. PowerVR Rogue GE8320 on budget
/// MediaTek Helio devices), as opposed to modern flagship Imagination GPUs
/// such as Google Tensor G5/G6 (PowerVR DXT / E-Series).
pub fn is_powervr_rogue_gpu(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.contains("rogue")
        || lower.contains("ge8")
        || lower.contains("gm9")
        || lower.contains("gx6")
        || lower.contains("sgx")
}

/// True when `name` identifies an Imagination PowerVR Rogue or A/B-Series
/// mobile GPU (e.g. PowerVR Rogue GE8320, PowerVR BXM-8-256 on Moto G54/G55/G56
/// 5G / MediaTek Dimensity 7020/7025/7060) running Imagination's Vulkan 1.1 PVR
/// DDK, as opposed to flagship Imagination GPUs such as Google Tensor G5/G6
/// (PowerVR DXT / E-Series).
pub fn is_powervr_legacy_vulkan_gpu(name: &str) -> bool {
    is_powervr_rogue_gpu(name) || is_powervr_ab_series_gpu(name)
}

/// Extracts the 3-digit Qualcomm Adreno model number from an adapter name
/// (e.g. `"Adreno (TM) 505"` -> `Some(505)`, `"Adreno (TM) 642L"` -> `Some(642)`),
/// returning `None` for non-Adreno GPUs and X-series laptop GPUs (`"Adreno X1-85"`).
pub fn adreno_model_number(name: &str) -> Option<u32> {
    let lower = name.to_ascii_lowercase();
    let idx = lower.find("adreno")?;
    let after = &lower[idx + "adreno".len()..];
    for tok in after.split(|c: char| !c.is_ascii_alphanumeric()).filter(|t| !t.is_empty()) {
        if matches!(tok, "tm" | "r" | "qualcomm" | "gpu") {
            continue;
        }
        let digits: String = tok.bytes().take_while(u8::is_ascii_digit).map(char::from).collect();
        if !digits.is_empty() {
            return digits.parse::<u32>().ok();
        }
        return None;
    }
    None
}

/// Extracts the ARM Mali proprietary driver release number `r<N>p<M>`
/// (e.g. `"v1.r20p0-01rel0..."` -> `Some(20)`).
pub fn mali_driver_release(driver_info: &str) -> Option<u32> {
    let bytes = driver_info.as_bytes();
    for i in 0..bytes.len() {
        if !matches!(bytes[i], b'r' | b'R') {
            continue;
        }
        if i > 0 && bytes[i - 1].is_ascii_alphanumeric() {
            continue;
        }
        let mut j = i + 1;
        while j < bytes.len() && bytes[j].is_ascii_digit() {
            j += 1;
        }
        if j > i + 1 && j + 1 < bytes.len() && matches!(bytes[j], b'p' | b'P') && bytes[j + 1].is_ascii_digit() {
            if let Ok(num) = std::str::from_utf8(&bytes[i + 1..j]).ok()?.parse::<u32>() {
                return Some(num);
            }
        }
    }
    None
}

/// Returns a human-readable reason when an Android Vulkan adapter should be
/// skipped in favor of the OpenGL ES fallback (`winit.rs` Vulkan -> GLES path).
///
/// - Qualcomm's proprietary Adreno 5xx/4xx/3xx Vulkan drivers (`qglinternal`,
///   e.g. Adreno 505 on vivo 1906, Adreno 506 on SM-A207M / Vsmart Joy 3)
///   exhibit severe flashing/jittering on presentation and `SIGSEGV` inside
///   `qglinternal::vkCmdDraw` / `vkCmdDrawIndexed`, whereas their OpenGL ES 3.2
///   drivers work cleanly. Open-source Mesa Turnip/Freedreno drivers are excluded.
/// - Legacy ARM Mali proprietary Vulkan drivers `r28p0` and earlier (e.g.
///   Mali-G72 MP3 `v1.r20p0-01rel0`, Mali-G52 `v1.r27p0-01eac0`) return
///   `VK_ERROR_FRAGMENTED_POOL` from `vkAllocateDescriptorSets` on identical
///   layouts, tripping `unreachable!` in `wgpu-hal`'s descriptor pool
///   allocator, and suffer repeated mid-session driver faults; their OpenGL ES
///   3.2 drivers work cleanly. Open-source Mesa PanVK drivers are excluded.
pub fn android_vulkan_blocklist_reason(info: &wgpu::AdapterInfo) -> Option<&'static str> {
    if info.backend != wgpu::Backend::Vulkan {
        return None;
    }
    let name_l = info.name.to_ascii_lowercase();
    let driver_l = info.driver.to_ascii_lowercase();
    let driver_info_l = info.driver_info.to_ascii_lowercase();
    if name_l.contains("turnip")
        || name_l.contains("freedreno")
        || name_l.contains("panvk")
        || name_l.contains("mesa")
        || driver_l.contains("turnip")
        || driver_l.contains("freedreno")
        || driver_l.contains("panvk")
        || driver_l.contains("mesa")
    {
        return None;
    }
    if adreno_model_number(&info.name).is_some_and(|n| (300..600).contains(&n)) {
        return Some("legacy Adreno 5xx/4xx/3xx Vulkan driver has broken presentation and vkCmdDraw crashes");
    }
    if name_l.contains("mali") {
        let rel = mali_driver_release(&driver_info_l).or_else(|| mali_driver_release(&driver_l));
        if rel.is_some_and(|r| r <= 28) {
            return Some("legacy Mali r28p0 and earlier Vulkan drivers suffer VK_ERROR_FRAGMENTED_POOL and driver crashes");
        }
    }
    None
}

// The cache creation guard cannot catch a crash during later compilation or
// serialization. Keep the low-limit Android exclusion from 0.10.4. Avoid
// loading the whole cache into the smaller 32-bit address space as well.
fn android_skip_pipeline_cache(pointer_bits: u32, sampled_textures: u32) -> bool {
    pointer_bits == 32 || sampled_textures <= 16
}

/// Skip Vulkan pipeline caching on known fragile drivers and after a failed init.
pub fn skip_pipeline_cache(info: &wgpu::AdapterInfo, limits: &wgpu::Limits) -> bool {
    if info.backend != wgpu::Backend::Vulkan {
        return false;
    }
    is_powervr_gpu(&info.name)
        || (cfg!(target_os = "android")
            && android_skip_pipeline_cache(usize::BITS, limits.max_sampled_textures_per_shader_stage))
        || crate::pipeline_cache::is_disabled_for(info)
}

/// Skip Vulkan timestamp queries (`TIMESTAMP_QUERY` /
/// `TIMESTAMP_QUERY_INSIDE_ENCODERS`) on PowerVR Rogue and A/B-Series Vulkan
/// drivers (e.g. PowerVR BXM-8-256), where per-frame query resolves and
/// `"gpu timing read"` `map_async` readbacks add driver/queue-loss instability
/// while TBDR encoder timestamps under-report tiled work anyway.
pub fn skip_timestamp_queries(info: &wgpu::AdapterInfo) -> bool {
    info.backend == wgpu::Backend::Vulkan && is_powervr_legacy_vulkan_gpu(&info.name)
}

/// Skip Vulkan `DEPTH_CLIP_CONTROL` (`depthClampEnable` / `unclipped_depth`)
/// on PowerVR Rogue and A/B-Series Vulkan drivers, where hardware depth
/// clamping on depth-only shadow passes can trigger TBDR firmware faults; the
/// shadow vertex shaders fall back to `clip.z = max(clip.z, 0.0)`.
pub fn skip_depth_clip_control(info: &wgpu::AdapterInfo) -> bool {
    info.backend == wgpu::Backend::Vulkan && is_powervr_legacy_vulkan_gpu(&info.name)
}

const ANDROID_LOW_RAM_BYTES: u64 = 4 * 1024 * 1024 * 1024;
const ANDROID_MID_RAM_BYTES: u64 = 6 * 1024 * 1024 * 1024;

/// Parse `MemTotal:` from Linux/Android `/proc/meminfo` text into bytes.
pub fn parse_meminfo_total_bytes(meminfo: &str) -> Option<u64> {
    for line in meminfo.lines() {
        let Some(rest) = line.strip_prefix("MemTotal:") else { continue };
        let mut parts = rest.split_whitespace();
        let val: u64 = parts.next()?.parse().ok()?;
        if val == 0 {
            return None;
        }
        let unit = parts.next().unwrap_or("kB");
        let mult: u64 = match unit.to_ascii_lowercase().as_str() {
            "kb" | "kib" => 1024,
            "mb" | "mib" => 1024 * 1024,
            "gb" | "gib" => 1024 * 1024 * 1024,
            "b" => 1,
            _ => 1024,
        };
        return Some(val.saturating_mul(mult));
    }
    None
}

/// Total device RAM in bytes on Android (read once from `/proc/meminfo`).
pub fn android_total_ram_bytes() -> Option<u64> {
    #[cfg(target_os = "android")]
    {
        static TOTAL: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
        *TOTAL.get_or_init(|| {
            std::fs::read_to_string("/proc/meminfo")
                .ok()
                .and_then(|s| parse_meminfo_total_bytes(&s))
        })
    }
    #[cfg(not(target_os = "android"))]
    {
        None
    }
}

// A 32-bit process has at most 4 GiB of address space even on a large phone.
#[cfg(any(target_os = "android", test))]
fn android_low_ram_for(pointer_bits: u32, total: Option<u64>, low_memory: bool) -> bool {
    pointer_bits == 32 || low_memory || total.is_some_and(|b| b <= ANDROID_LOW_RAM_BYTES)
}

/// Apply the lowest Android texture tier on 32-bit builds and low-memory devices.
pub fn android_is_low_ram() -> bool {
    #[cfg(target_os = "android")]
    {
        android_low_ram_for(usize::BITS, android_total_ram_bytes(), rustudio_core::android_ffi::low_memory())
    }
    #[cfg(not(target_os = "android"))]
    {
        false
    }
}

/// Returns `(part_texture_vram_budget, gui_vram_budget)` in bytes for an
/// Android device given its total RAM and OS low-memory flag:
/// - `<= 4 GiB` or low-memory: `(64 MiB, 32 MiB)`
/// - `<= 6 GiB`: `(128 MiB, 64 MiB)`
/// - `> 6 GiB`: `(160 MiB, 96 MiB)`
/// - unknown RAM: `(96 MiB, 48 MiB)`
pub fn android_vram_budgets_for(total_ram_bytes: Option<u64>, low_memory: bool) -> (usize, usize) {
    const MIB: usize = 1024 * 1024;
    if low_memory {
        return (64 * MIB, 32 * MIB);
    }
    match total_ram_bytes {
        Some(b) if b <= ANDROID_LOW_RAM_BYTES => (64 * MIB, 32 * MIB),
        Some(b) if b <= ANDROID_MID_RAM_BYTES => (128 * MIB, 64 * MIB),
        Some(_) => (160 * MIB, 96 * MIB),
        None => (96 * MIB, 48 * MIB),
    }
}

/// True on iOS devices with <= 3 GB total RAM (iPhone 7/8/8 Plus/X/XR/SE 2,
/// iPad 6–9th gen) or under OS low-memory pressure. Always false on 4 GB+ iOS
/// devices (when not under OS memory pressure) and non-iOS platforms.
pub fn ios_is_low_ram() -> bool {
    #[cfg(target_os = "ios")]
    {
        rustudio_core::platform::ios_is_low_ram() || rustudio_core::ios_ffi::low_memory()
    }
    #[cfg(not(target_os = "ios"))]
    {
        false
    }
}

/// Returns `(part_texture_vram_budget, gui_vram_budget)` in bytes for an iOS
/// device given its total physical RAM and OS low-memory flag:
/// - `<= 2.5 GB` (2 GB iPhone 7/8/iPad 6) or low-memory: `(64 MiB, 32 MiB)`
/// - `<= 3.5 GB` (3 GB iPhone 8 Plus/X/XR/SE 2/iPad 7–9): `(96 MiB, 48 MiB)`
/// - `> 3.5 GB` (4 GB+ iPhones/iPads) or unknown RAM: `(160 MiB, 96 MiB)` (unchanged)
pub fn ios_vram_budgets_for(total_ram_bytes: Option<u64>, low_memory: bool) -> (usize, usize) {
    const MIB: usize = 1024 * 1024;
    if low_memory || rustudio_core::platform::ios_is_ultra_low_ram_for(total_ram_bytes) {
        return (64 * MIB, 32 * MIB);
    }
    if rustudio_core::platform::ios_is_low_ram_for(total_ram_bytes) {
        return (96 * MIB, 48 * MIB);
    }
    (160 * MIB, 96 * MIB)
}
/// Set on web boots whose probed WebGL renderer identifies a constrained
/// mobile/console GPU (e.g. Adreno/Mali/PowerVR on Android tablets sending a
/// desktop Linux UA, or Xbox Edge `SraKmd`). Keeps `weak_reason()` and texture
/// budgets conservative even when `mobile_ui()` is false or `BrowserWebGpu`
/// reports blank adapter info.
static WEB_CONSTRAINED_GPU: AtomicBool = AtomicBool::new(false);

pub fn set_web_constrained_gpu(constrained: bool) {
    WEB_CONSTRAINED_GPU.store(constrained, Ordering::Relaxed);
}

pub fn web_constrained_gpu() -> bool {
    WEB_CONSTRAINED_GPU.load(Ordering::Relaxed)
}

/// True when a browser WebGL renderer string identifies a mobile SoC GPU
/// (Adreno, Mali, PowerVR, Immortalis, Xclipse, Maleoon). Excludes Windows /
/// Direct3D11/12 so Snapdragon X Windows laptops are not misclassified.
pub fn is_mobile_gpu_renderer(renderer: &str, user_agent: &str) -> bool {
    let r = renderer.trim();
    if r.is_empty() || r.eq_ignore_ascii_case("none") || r.eq_ignore_ascii_case("webgl2") {
        return false;
    }
    let lower = r.to_ascii_lowercase();
    if ["mali", "powervr", "immortalis", "xclipse", "maleoon"]
        .iter()
        .any(|needle| lower.contains(needle))
    {
        return true;
    }
    if lower.contains("adreno")
        && !lower.contains("direct3d")
        && !lower.contains("d3d11")
        && !lower.contains("d3d12")
        && !user_agent.to_ascii_lowercase().contains("windows")
    {
        return true;
    }
    false
}

/// Sampled textures per stage the full binding set needs (the part pass's
/// globals, texture and glass groups: 13 + 3 + 2, rounded to wgpu's tier).
pub const FULL_SAMPLED_TEXTURES: u32 = 24;

/// Discrete GPUs at or below this dedicated VRAM (e.g. 2 GiB MX150 / GT 1030 /
/// GTX 1050, 3 GiB GTX 1060) start in weak-GPU mode and cap part texture sizes
/// so large places do not exhaust VRAM and starve egui_wgpu.
pub const LOW_VRAM_BYTES: u64 = 3 * 1024 * 1024 * 1024;

#[derive(Clone, Debug)]
pub struct GpuCaps {
    pub name: String,
    pub vendor: u32,
    pub backend: wgpu::Backend,
    pub device_type: wgpu::DeviceType,
    pub limits: wgpu::Limits,
    pub features: wgpu::Features,
    pub downlevel: wgpu::DownlevelFlags,
    /// R8Unorm storage textures (HBAO's visibility output); else it writes
    /// Rgba8Unorm.
    pub r8_storage: bool,
    /// Dedicated device-local GPU memory in bytes, when the backend reports it
    /// (Vulkan `VK_MEMORY_HEAP_DEVICE_LOCAL_BIT` / Linux sysfs).
    pub vram_bytes: Option<u64>,
}

/// Query dedicated GPU memory in bytes for `adapter` (`RUSTUDIO_VRAM_MB`
/// overrides for testing).
pub fn adapter_vram_bytes(adapter: &wgpu::Adapter) -> Option<u64> {
    if let Ok(v) = std::env::var("RUSTUDIO_VRAM_MB") {
        if let Ok(mb) = v.trim().parse::<u64>() {
            return (mb > 0).then_some(mb.saturating_mul(1024 * 1024));
        }
    }
    let info = adapter.get_info();
    #[cfg(any(target_os = "linux", target_os = "windows", target_os = "android", target_os = "freebsd"))]
    if info.backend == wgpu::Backend::Vulkan {
        // SAFETY: we only read the physical device's immutable memory heap
        // properties through the live wgpu-hal Vulkan adapter.
        if let Some(hal) = unsafe { adapter.as_hal::<wgpu::hal::api::Vulkan>() } {
            let props = unsafe {
                hal.shared_instance()
                    .raw_instance()
                    .get_physical_device_memory_properties(hal.raw_physical_device())
            };
            // Take the largest DEVICE_LOCAL heap (bit 0 = VK_MEMORY_HEAP_DEVICE_LOCAL_BIT)
            // rather than summing, so a 256 MiB host-visible BAR heap is never
            // double-counted alongside the main VRAM heap.
            let count = (props.memory_heap_count as usize).min(props.memory_heaps.len());
            let max_local = props.memory_heaps[..count]
                .iter()
                .filter(|h| (h.flags.as_raw() & 1) != 0)
                .map(|h| h.size)
                .max()
                .filter(|&b| b > 0);
            if max_local.is_some() {
                return max_local;
            }
        }
    }
    #[cfg(target_os = "windows")]
    if info.backend == wgpu::Backend::Dx12 {
        // SAFETY: read-only DXGI adapter descriptor query through the live
        // wgpu-hal DX12 adapter.
        if let Some(hal) = unsafe { adapter.as_hal::<wgpu::hal::api::Dx12>() } {
            if let Ok(desc) = unsafe { hal.as_raw().GetDesc2() } {
                if desc.DedicatedVideoMemory > 0 {
                    return Some(desc.DedicatedVideoMemory as u64);
                }
            }
        }
    }
    #[cfg(target_os = "linux")]
    if !info.device_pci_bus_id.is_empty() {
        let path = format!("/sys/bus/pci/devices/{}/mem_info_vram_total", info.device_pci_bus_id);
        if let Ok(text) = std::fs::read_to_string(path) {
            if let Ok(bytes) = text.trim().parse::<u64>() {
                if bytes > 0 {
                    return Some(bytes);
                }
            }
        }
    }
    None
}

impl GpuCaps {
    /// The device made from `adapter`.
    pub fn of_adapter(adapter: &wgpu::Adapter, device: &wgpu::Device) -> Self {
        let mut caps = Self::of_device(device);
        caps.downlevel = adapter.get_downlevel_capabilities().flags;
        caps.r8_storage = device.features().contains(wgpu::Features::TEXTURE_ADAPTER_SPECIFIC_FORMAT_FEATURES)
            && adapter
                .get_texture_format_features(wgpu::TextureFormat::R8Unorm)
                .allowed_usages
                .contains(wgpu::TextureUsages::STORAGE_BINDING);
        caps.vram_bytes = adapter_vram_bytes(adapter);
        record_rgba16f_format_features(
            adapter.get_texture_format_features(wgpu::TextureFormat::Rgba16Float),
        );
        caps
    }

    /// The device's limits and features with its adapter's info, where the
    /// adapter is not at hand: compute from its limits, R8 storage from the
    /// adapter-specific format feature.
    pub fn of_device(device: &wgpu::Device) -> Self {
        let info = device.adapter_info();
        let limits = device.limits();
        let mut downlevel = wgpu::DownlevelFlags::compliant();
        downlevel.set(wgpu::DownlevelFlags::COMPUTE_SHADERS, limits.max_compute_workgroups_per_dimension > 0);
        Self {
            name: info.name,
            vendor: info.vendor,
            backend: info.backend,
            device_type: info.device_type,
            r8_storage: info.backend != wgpu::Backend::Gl
                && device.features().contains(wgpu::Features::TEXTURE_ADAPTER_SPECIFIC_FORMAT_FEATURES),
            limits,
            features: device.features(),
            downlevel,
            vram_bytes: None,
        }
    }

    /// Whether the adapter supports storage buffers in shaders (OpenGL 4.0 /
    /// WebGL2 / Intel HD 4000 report 0; storage buffers require OpenGL 4.3+).
    pub fn storage_buffers(&self) -> bool {
        self.limits.max_storage_buffers_per_shader_stage > 0
    }

    /// The renderer's main pass binds 13 + 3 + 2 textures in one stage; under
    /// 24 (OpenGL's 16) it drops the local light shadow atlas, the scene
    /// probe's blend target and the BRDF table (render.rs REDUCED_BINDINGS).
    /// OpenGL also numbers texture units across every group of a pipeline
    /// layout, whatever the stage, with 16 in all. Adapters without storage
    /// buffers (OpenGL 4.0) also use reduced bindings to drop `lshadow_slots`.
    pub fn reduced_bindings(&self) -> bool {
        self.backend == wgpu::Backend::Gl
            || self.limits.max_sampled_textures_per_shader_stage < FULL_SAMPLED_TEXTURES
            || !self.storage_buffers()
    }

    /// Ultra-tight fragment texture budget (<= 13 sampled textures per stage):
    /// PowerVR Rogue GPUs under ANGLE/WebGL2 (e.g. PowerVR Rogue GE8320) report
    /// 16 `max_sampled_textures_per_shader_stage` to satisfy WebGL2's minimum
    /// while ANGLE/PowerVR rejects fragment shaders above `MAX_TEXTURE_IMAGE_UNITS(13)`.
    /// Tight mode also drops `lightocc_tex`, `indoor_tex`, and glass refraction
    /// snapshots so the main part shader fits in 11 fragment texture units.
    pub fn tight_bindings(&self) -> bool {
        self.limits.max_sampled_textures_per_shader_stage < 16
            || is_powervr_rogue_gpu(&self.name)
            || (self.backend == wgpu::Backend::Gl && is_powervr_gpu(&self.name))
            || (self.backend != wgpu::Backend::Gl
                && self.limits.max_sampled_textures_per_shader_stage <= 16)
    }

    /// A clamp on a pipeline's depth bias (the decals' cap: render.rs
    /// decal_bias). OpenGL ES has none, and `of_device` assumes a compliant
    /// adapter, so OpenGL never takes it.
    pub fn depth_bias_clamp(&self) -> bool {
        self.backend != wgpu::Backend::Gl && self.downlevel.contains(wgpu::DownlevelFlags::DEPTH_BIAS_CLAMP)
    }

    /// Whether the opaque pass should run a `Depth32Float` depth prepass before
    /// shading (`render.rs`). Disabled on mobile TBDR GPUs (Android/iOS, Mali,
    /// Adreno, PowerVR, Immortalis, Xclipse, Maleoon) and OpenGL/GLES: TBDR
    /// hardware already performs hidden-surface removal / forward pixel kill in
    /// tile memory (so a prepass doubles vertex/tiler cost).
    pub fn use_depth_prepass(&self) -> bool {
        #[cfg(any(target_os = "ios", target_os = "android"))]
        {
            return false;
        }
        #[cfg(not(any(target_os = "ios", target_os = "android")))]
        {
            self.backend != wgpu::Backend::Gl && !is_mobile_gpu_renderer(&self.name, "")
        }
    }

    /// Whether loaded meshes and streamed terrain chunks should be suballocated
    /// into shared vertex/index slabs (`MeshPool` / `VertexSlabPool` in
    /// `render.rs`). Disabled on PowerVR Rogue and A/B-Series Vulkan drivers
    /// (e.g. GE8320, BXM-8-256), where creating multi-MiB slabs and writing to
    /// suballocated buffers at non-zero `dstOffset` can trigger
    /// `VK_ERROR_OUT_OF_DEVICE_MEMORY` / `DeviceLost`. Dedicated per-chunk /
    /// per-mesh buffers avoid both.
    pub fn use_mesh_pool(&self) -> bool {
        !(self.backend == wgpu::Backend::Vulkan && is_powervr_legacy_vulkan_gpu(&self.name))
    }

    /// Whether `WorldGuiPass` should stream per-frame effect/GUI updates via
    /// `wgpu::util::StagingBelt` (`world_gui.rs`). Disabled on `wasm32` (WebKit
    /// WebGPU validation bug) and PowerVR Rogue / A/B-Series Vulkan drivers
    /// (e.g. GE8320, BXM-8-256), where multi-offset staging copies and
    /// `map_async` / `vkMapMemory` can trip `DeviceLost` or panic on staging
    /// belt mapping.
    pub fn use_world_gui_staging_belt(&self) -> bool {
        !cfg!(target_arch = "wasm32")
            && !(self.backend == wgpu::Backend::Vulkan && is_powervr_legacy_vulkan_gpu(&self.name))
    }

    /// Whether the backend reliably supports `Depth32Float` texture-to-texture
    /// copies (`vkCmdCopyImage` followed by `LoadOp::Load` on a depth
    /// attachment). Disabled on PowerVR Rogue and A/B-Series Vulkan drivers
    /// (e.g. GE8320, BXM-8-256) where depth-attachment image copies can trigger
    /// `VK_ERROR_DEVICE_LOST`.
    pub fn use_depth_texture_copy(&self) -> bool {
        !(self.backend == wgpu::Backend::Vulkan && is_powervr_legacy_vulkan_gpu(&self.name))
    }

    /// Whether `SunCache` should reuse static shadow cascades via
    /// `Depth32Float` texture-to-texture copies (`render.rs`). Disabled on
    /// OpenGL/GLES and PowerVR Rogue / A/B-Series Vulkan drivers (e.g. GE8320,
    /// BXM-8-256), where `vkCmdCopyImage` + `LoadOp::Load` on `Depth32Float`
    /// triggers `VK_ERROR_DEVICE_LOST` once Automatic quality enables shadows
    /// (Level 4) in Play mode.
    pub fn use_sun_cache(&self) -> bool {
        self.backend != wgpu::Backend::Gl && self.use_depth_texture_copy()
    }

    /// Whether terrain decoration grass should also cast into sun shadow
    /// cascades (`render.rs`). Disabled on PowerVR Rogue / A/B-Series Vulkan
    /// drivers to avoid overflowing TBDR parameter buffers with hundreds of
    /// thousands of sub-pixel grass blade triangles in shadow passes when
    /// Automatic quality enables shadows and grass simultaneously at Level 4.
    pub fn use_grass_shadows(&self) -> bool {
        !(self.backend == wgpu::Backend::Vulkan && is_powervr_legacy_vulkan_gpu(&self.name))
    }

    /// Multisampled textures the shaders read (the 3D view's MSAA colour,
    /// depth and see-through targets). wgpu-hal's OpenGL backend makes a
    /// sampled multisampled texture a GL_TEXTURE_2D (it has no
    /// GL_TEXTURE_2D_MULTISAMPLE path), so every pass drawing into one is an
    /// incomplete framebuffer: on OpenGL the view draws one sample a pixel
    /// (as Studio does through quality level 16), which also leaves out the
    /// 4x-only HBAO.
    pub fn sampled_msaa(&self) -> bool {
        #[cfg(any(target_os = "ios", target_os = "android"))]
        {
            // Mobile TBDR + high-DPI displays stay crisp at 1x while avoiding
            // 4x MSAA render-target memory & resolve bandwidth bottlenecks.
            return false;
        }
        #[cfg(target_arch = "wasm32")]
        if self.weak_reason().is_some() {
            return false;
        }
        #[cfg(not(any(target_os = "ios", target_os = "android")))]
        {
            self.backend != wgpu::Backend::Gl
        }
    }

    /// Compute shaders (skinning, HBAO, light grid builds).
    pub fn compute(&self) -> bool {
        self.downlevel.contains(wgpu::DownlevelFlags::COMPUTE_SHADERS)
            && self.limits.max_compute_workgroups_per_dimension > 0
            && self.limits.max_compute_invocations_per_workgroup >= 64
            && self.storage_buffers()
    }


    /// True for discrete GPUs with tight dedicated VRAM (<= 3 GiB), or iOS/Android
    /// where CPU + GPU share a tight mobile unified memory budget.
    pub fn is_low_vram(&self) -> bool {
        #[cfg(any(target_os = "ios", target_os = "android"))]
        {
            return true;
        }
        #[cfg(not(any(target_os = "ios", target_os = "android")))]
        {
            self.device_type == wgpu::DeviceType::DiscreteGpu
                && self.vram_bytes.is_some_and(|b| b <= LOW_VRAM_BYTES)
        }
    }

    /// Approximate GPU memory budget (bytes) reserved for part textures so
    /// large places cannot exhaust VRAM and starve viewport targets / egui.
    /// `RUSTUDIO_TEXTURE_VRAM_MB=0` disables the cap.
    pub fn texture_vram_budget(&self) -> usize {
        if let Ok(v) = std::env::var("RUSTUDIO_TEXTURE_VRAM_MB") {
            if let Ok(mb) = v.trim().parse::<u64>() {
                return if mb == 0 { usize::MAX } else { (mb as usize).saturating_mul(1024 * 1024) };
            }
        }
        #[cfg(target_os = "android")]
        {
            return android_vram_budgets_for(android_total_ram_bytes(), android_is_low_ram()).0;
        }
        #[cfg(target_os = "ios")]
        {
            return ios_vram_budgets_for(
                rustudio_core::platform::ios_total_ram_bytes(),
                rustudio_core::ios_ffi::low_memory(),
            )
            .0;
        }
        #[cfg(target_arch = "wasm32")]
        if rustudio_core::rustudio_settings::mobile_ui() {
            return 32 * 1024 * 1024;
        }
        #[cfg(not(any(target_os = "ios", target_os = "android")))]
        texture_vram_budget_for(self.device_type, self.vram_bytes, self.weak_reason().is_some())
    }

    /// Starting maximum dimension for uploaded part textures before budget
    /// pressure steps it down further. Capable > 3 GiB GPUs upload full size.
    pub fn initial_texture_max_dim(&self) -> u32 {
        #[cfg(target_os = "android")]
        {
            return if android_is_low_ram() { 256 } else { 512 };
        }
        #[cfg(target_os = "ios")]
        {
            return if ios_is_low_ram() { 256 } else { 512 };
        }
        #[cfg(target_arch = "wasm32")]
        if rustudio_core::rustudio_settings::mobile_ui() {
            return 256;
        }
        #[cfg(target_arch = "wasm32")]
        if web_constrained_gpu() {
            return 512;
        }
        #[cfg(not(any(target_os = "ios", target_os = "android")))]
        if self.is_low_vram() {
            512
        } else {
            u32::MAX
        }
    }

    /// Why this adapter runs in weak-GPU mode, if it does (before the
    /// RUSTUDIO_LOWEND override).
    pub fn weak_reason(&self) -> Option<String> {
        #[cfg(target_os = "ios")]
        {
            return Some("iOS unified memory budget".into());
        }
        #[cfg(target_os = "android")]
        {
            return Some(format!("Android mobile GPU ({})", self.name));
        }
        #[cfg(not(any(target_os = "ios", target_os = "android")))]
        {
            #[cfg(target_arch = "wasm32")]
            if rustudio_core::rustudio_settings::mobile_ui() {
                return Some("mobile browser memory budget".into());
            }
            #[cfg(target_arch = "wasm32")]
            if web_constrained_gpu() {
                return Some("constrained mobile/console web GPU".into());
            }
            if self.device_type == wgpu::DeviceType::Cpu {
                return Some("software adapter".into());
            }
            if self.backend == wgpu::Backend::Gl {
                return Some("OpenGL backend".into());
            }
            if old_intel(self.vendor, &self.name) {
                return Some("pre-Skylake Intel graphics".into());
            }
            if old_amd_apu(self.vendor, &self.name) {
                return Some(format!("AMD APU ({})", self.name));
            }
            if self.device_type == wgpu::DeviceType::IntegratedGpu
                && !is_apple_silicon(self.vendor, self.backend, &self.name)
            {
                return Some(format!("integrated GPU ({})", self.name));
            }
            if self.is_low_vram() {
                return Some(format!("low VRAM ({} MiB)", self.vram_bytes.unwrap_or(0) >> 20));
            }
            if self.limits.max_sampled_textures_per_shader_stage < FULL_SAMPLED_TEXTURES
                || self.limits.max_texture_dimension_2d < 8192
            {
                return Some(format!(
                    "downlevel limits ({} sampled textures per stage, {} px textures)",
                    self.limits.max_sampled_textures_per_shader_stage, self.limits.max_texture_dimension_2d
                ));
            }
            None
        }
    }
}

fn is_apple_silicon(vendor: u32, backend: wgpu::Backend, name: &str) -> bool {
    vendor == 0x106b
        || (backend == wgpu::Backend::Metal
            && name.to_ascii_lowercase().starts_with("apple"))
}

pub(crate) fn texture_vram_budget_for(
    device_type: wgpu::DeviceType,
    vram_bytes: Option<u64>,
    weak: bool,
) -> usize {
    const MIB: u64 = 1024 * 1024;
    let bytes = match vram_bytes {
        Some(v) if device_type == wgpu::DeviceType::DiscreteGpu => {
            // Keep headroom for GUI/FX textures, render targets, shadow maps,
            // meshes, pipelines, egui and driver overhead:
            //   2 GiB MX150 -> 512 MiB parts (+ 256 MiB GUI/FX + 128 MiB mips = 896 MiB)
            //   4 GiB       -> 1433 MiB parts
            //  16 GiB       -> 6553 MiB parts
            let pct = if v <= LOW_VRAM_BYTES { 25 } else { 40 };
            let share = v * pct / 100;
            let headroom = v.saturating_sub(1024 * MIB);
            let floor = if v >= 512 * MIB { 192 * MIB } else { v / 4 };
            share.min(headroom).max(floor)
        }
        Some(v) => (v * 35 / 100).clamp(256 * MIB, 4096 * MIB),
        None => {
            #[cfg(target_arch = "wasm32")]
            {
                if weak { 96 * MIB } else { 512 * MIB }
            }
            #[cfg(not(target_arch = "wasm32"))]
            {
                if weak { 384 * MIB } else { 2048 * MIB }
            }
        }
    };
    bytes.min(usize::MAX as u64) as usize
}

/// GPU memory budget (bytes) for GUI + 3D effect (`egui_texid_Managed`)
/// textures. `RUSTUDIO_GUI_VRAM_MB=0` disables the cap.
pub(crate) fn gui_vram_budget_for(
    device_type: wgpu::DeviceType,
    vram_bytes: Option<u64>,
    weak: bool,
) -> usize {
    const MIB: u64 = 1024 * 1024;
    let bytes = match vram_bytes {
        Some(v) if device_type == wgpu::DeviceType::DiscreteGpu => {
            // 2 GiB -> 256 MiB, 4 GiB -> 512 MiB, 8 GiB -> 1024 MiB, 16 GiB -> 2048 MiB.
            (v / 8).clamp(128 * MIB, 2048 * MIB)
        }
        Some(v) => (v / 10).clamp(192 * MIB, 2048 * MIB),
        None => {
            #[cfg(target_arch = "wasm32")]
            {
                if weak { 64 * MIB } else { 256 * MIB }
            }
            #[cfg(not(target_arch = "wasm32"))]
            {
                if weak { 256 * MIB } else { 1024 * MIB }
            }
        }
    };
    bytes.min(usize::MAX as u64) as usize
}

/// True when the active adapter is a low-VRAM discrete GPU (<= 3 GiB).
pub fn is_low_vram_global() -> bool {
    GLOBAL_LOW_VRAM.load(Ordering::Relaxed)
}

/// Process-wide GPU memory budget (bytes) for GUI & 3D effect textures.
pub fn gui_vram_budget() -> usize {
    if let Ok(v) = std::env::var("RUSTUDIO_GUI_VRAM_MB") {
        if let Ok(mb) = v.trim().parse::<u64>() {
            return if mb == 0 { usize::MAX } else { (mb as usize).saturating_mul(1024 * 1024) };
        }
    }
    #[cfg(target_os = "android")]
    {
        return android_vram_budgets_for(android_total_ram_bytes(), android_is_low_ram()).1;
    }
    #[cfg(target_os = "ios")]
    {
        return ios_vram_budgets_for(
            rustudio_core::platform::ios_total_ram_bytes(),
            rustudio_core::ios_ffi::low_memory(),
        )
        .1;
    }
    #[cfg(target_arch = "wasm32")]
    if rustudio_core::rustudio_settings::mobile_ui() {
        return 24 * 1024 * 1024;
    }
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    {
        let raw = GLOBAL_VRAM_BYTES.load(Ordering::Relaxed);
        let vram = (raw > 0).then_some(raw);
        let dtype = if GLOBAL_DISCRETE.load(Ordering::Relaxed) {
            wgpu::DeviceType::DiscreteGpu
        } else {
            wgpu::DeviceType::IntegratedGpu
        };
        gui_vram_budget_for(dtype, vram, rustudio_core::rustudio_settings::weak_gpu())
    }
}

/// Process-wide GPU memory budget (bytes) for `WorldGuiPass` mipmap copies.
pub fn world_gui_mips_budget() -> usize {
    #[cfg(any(target_os = "ios", target_os = "android"))]
    {
        // Mobile shares CPU + GPU RAM; sample base textures directly instead of
        // holding duplicate mipmapped copies.
        return 0;
    }
    #[cfg(target_arch = "wasm32")]
    if rustudio_core::rustudio_settings::weak_gpu() {
        // Mobile browsers (especially iOS Safari) run under strict ~350–500 MB
        // process Jetsam limits; skip duplicate mipmapped copies of world GUI /
        // particle textures and sample the base textures directly instead.
        return 0;
    }
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    {
        let b = gui_vram_budget();
        if b == usize::MAX { usize::MAX } else { (b / 4).clamp(64 * 1024 * 1024, 256 * 1024 * 1024) }
    }
}

/// Intel's Gen7/Gen7.5/Gen8 graphics (HD 2500/4000, HD 4200-5200 Haswell,
/// HD 5300-6300 and Iris 5100-6200 Broadwell, Bay Trail's unnumbered "HD
/// Graphics"): no Vulkan on Windows, DX12 only on old Haswell drivers.
/// Skylake's HD 5xx and every UHD / Iris Xe / Arc are not old.
pub fn old_intel(vendor: u32, name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if vendor != 0x8086 && !lower.contains("intel") {
        return false;
    }
    if lower.contains("uhd") || lower.contains("xe") || lower.contains("arc") {
        return false;
    }
    // Linux names the chip: "Intel(R) HD Graphics 4600 (HSW GT2)", "Mesa
    // Intel(R) HD Graphics 4600 (HSW GT2)", "... (BDW GT2)", "(IVB GT2)".
    for gen in ["(hsw", "(ivb", "(bdw", "(byt", "(chv", "(snb", "(ilk", "hsw gt", "ivb gt", "bdw gt"] {
        if lower.contains(gen) {
            return true;
        }
    }
    if !(lower.contains("hd graphics") || lower.contains("iris")) {
        return false;
    }
    let number: Option<u32> = lower
        .split(|c: char| !c.is_ascii_digit())
        .filter(|s| !s.is_empty())
        .filter_map(|s| s.parse().ok())
        .find(|n| *n >= 100);
    match number {
        // "Intel(R) HD Graphics" alone: Bay Trail / Cherry Trail / Ivy Bridge.
        None => lower.contains("hd graphics"),
        Some(n) => (2000..=6300).contains(&n),
    }
}

/// AMD APUs (A-series / E-series Kaveri / Carrizo / Bristol Ridge "Radeon R2..R9
/// Graphics" and Ryzen "Radeon Vega 3..11 / RX Vega 10..11 Graphics"). Some
/// Windows/Vulkan/DX12 drivers report these integrated GPUs with carved-out UMA
/// framebuffers as `DiscreteGpu` or `Other`, bypassing the `IntegratedGpu`
/// check. Discrete Radeon RX/Pro cards and numbered discrete R5/R7/R9 GPUs
/// (e.g. `R7 260X`, `R9 290`, `RX Vega 56/64`, `RX 9070`) are excluded.
pub fn old_amd_apu(vendor: u32, name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if vendor != 0x1002 && !lower.contains("amd") && !lower.contains("radeon") {
        return false;
    }
    let tokens: Vec<&str> = lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|s| !s.is_empty())
        .collect();
    // Exclude workstation/discrete product families.
    if tokens.iter().any(|&t| matches!(t, "pro" | "fury" | "nano" | "vii" | "instinct" | "firepro" | "frontier")) {
        return false;
    }
    // Vega APUs: "Vega 3", "Vega 6", "Vega 8", "RX Vega 10", "RX Vega 11"
    // (discrete RX Vega cards are 56/64 or unnumbered "RX Vega").
    for w in tokens.windows(2) {
        if w[0] == "vega" {
            if let Ok(n) = w[1].parse::<u32>() {
                if (1..=11).contains(&n) {
                    return true;
                }
            }
        }
    }
    // Pre-Ryzen A-series / E-series APUs: "Radeon (TM) R2..R9 Graphics".
    // Exclude discrete RX cards and discrete numbered R-series ("R7 260X", "R9 290", "R7 200 Series").
    if tokens.contains(&"rx") {
        return false;
    }
    for w in tokens.windows(2) {
        if matches!(w[0], "r2" | "r3" | "r4" | "r5" | "r6" | "r7" | "r8" | "r9") && w[1] == "graphics" {
            return true;
        }
    }
    false
}

/// The limits rustudio asks of `adapter`: wgpu's defaults with 24 sampled
/// textures per stage and 8192-pixel textures where the adapter has them
/// (every Vulkan / DX12 / Metal GPU of the last decade: unchanged), else
/// the same with each limit lowered to what the adapter offers, so the
/// device never fails for a limit (OpenGL's 16 textures, WARP's, ...).
pub fn required_limits(adapter_limits: &wgpu::Limits) -> wgpu::Limits {
    let full = wgpu::Limits {
        max_sampled_textures_per_shader_stage: FULL_SAMPLED_TEXTURES,
        max_texture_dimension_2d: 8192,
        ..wgpu::Limits::default()
    };
    if full.check_limits(adapter_limits) {
        full
    } else {
        full.or_worse_values_from(adapter_limits)
    }
}

/// RUSTUDIO_LOWEND=1 forces weak-GPU mode, =0 turns it off.
pub fn lowend_override() -> Option<bool> {
    match std::env::var("RUSTUDIO_LOWEND").ok()?.trim() {
        "1" | "true" | "on" | "yes" => Some(true),
        "0" | "false" | "off" | "no" => Some(false),
        _ => None,
    }
}

/// Decide weak-GPU mode for this device and log it under `rustudio::gpu`.
/// Returns whether it is on.
pub fn decide_lowend(caps: &GpuCaps) -> bool {
    GLOBAL_VRAM_BYTES.store(caps.vram_bytes.unwrap_or(0), Ordering::Relaxed);
    GLOBAL_LOW_VRAM.store(caps.is_low_vram(), Ordering::Relaxed);
    GLOBAL_DISCRETE.store(caps.device_type == wgpu::DeviceType::DiscreteGpu, Ordering::Relaxed);
    let reason = caps.weak_reason();
    let forced = lowend_override();
    let on = forced.unwrap_or(reason.is_some());
    let why = match (forced, &reason) {
        (Some(true), _) => "RUSTUDIO_LOWEND=1".to_string(),
        (Some(false), Some(r)) => format!("RUSTUDIO_LOWEND=0 (would be on: {r})"),
        (Some(false), None) => "RUSTUDIO_LOWEND=0".to_string(),
        (None, Some(r)) => r.clone(),
        (None, None) => "capable GPU".to_string(),
    };
    if let Some(vram) = caps.vram_bytes {
        log::info!(
            target: "rustudio::gpu",
            "GPU memory: {} MiB (part textures {} MiB, GUI/FX textures {} MiB, FX mips {} MiB)",
            vram >> 20,
            caps.texture_vram_budget() >> 20,
            gui_vram_budget() >> 20,
            world_gui_mips_budget() >> 20,
        );
    }
    if on {
        log::info!(
            target: "rustudio::gpu",
            "weak-GPU mode on ({why}): Automatic quality from level 1 (no HBAO, sun or light shadows, clouds, grass, depth of field, bloom or scene probe until frame times allow); RUSTUDIO_LOWEND=0 turns it off"
        );
    } else {
        log::info!(target: "rustudio::gpu", "weak-GPU mode off ({why})");
    }
    if !caps.sampled_msaa() {
        log::info!(target: "rustudio::gpu", "no sampled multisample textures ({:?}): 3D view without MSAA", caps.backend);
    }
    if !caps.compute() {
        log::info!(target: "rustudio::gpu", "no compute shaders: skinned meshes drawn at rest");
    }
    if caps.reduced_bindings() {
        log::info!(
            target: "rustudio::gpu",
            "reduced shader bindings ({:?}, {} sampled textures per stage): no local light shadows, scene probe blending or BRDF table (analytic fit)",
            caps.backend, caps.limits.max_sampled_textures_per_shader_stage
        );
    }
    if caps.tight_bindings() {
        log::info!(
            target: "rustudio::gpu",
            "tight shader bindings ({:?}, {}): dropping glass refraction, indoor probe, and voxel occupancy textures to stay <= 13 fragment texture units",
            caps.backend, caps.name
        );
    }
    on
}

/// Rank for picking an adapter: a real GPU before a software one, then the
/// one WGPU_ADAPTER_NAME names (`wanted`, lowercase), a native API before
/// OpenGL, discrete before integrated: Studio runs on the high-performance
/// GPU of a hybrid laptop (observed: it uses the discrete GPU by default).
/// With WGPU_FORCE_FALLBACK_ADAPTER=1, software adapters rank first.
pub fn adapter_rank(info: &wgpu::AdapterInfo, force_fallback: bool, wanted: Option<&str>) -> u32 {
    let cpu = info.device_type == wgpu::DeviceType::Cpu
        || info.name.contains("Microsoft Basic Render Driver")
        || info.name.to_ascii_lowercase().contains("llvmpipe");
    let device = match info.device_type {
        wgpu::DeviceType::DiscreteGpu => 0,
        wgpu::DeviceType::IntegratedGpu => 1,
        wgpu::DeviceType::VirtualGpu => 2,
        wgpu::DeviceType::Other => 3,
        wgpu::DeviceType::Cpu => 4,
    };
    let api = if info.backend == wgpu::Backend::Gl { 1 } else { 0 };
    let soft = if cpu != force_fallback { 1 } else { 0 };
    let other = if wanted.is_some_and(|w| !named(info, w)) { 1 } else { 0 };
    soft * 1000 + other * 100 + api * 10 + device
}

/// WGPU_FORCE_FALLBACK_ADAPTER=1: pick the software adapter (WARP on
/// Windows DX12, llvmpipe on Linux) to test it.
pub fn force_fallback() -> bool {
    matches!(std::env::var("WGPU_FORCE_FALLBACK_ADAPTER").ok().as_deref(), Some("1" | "true"))
}

/// WGPU_ADAPTER_NAME (wgpu's own variable), lowercase: run on the adapter
/// whose name contains it ("7700S" or "780M" on a hybrid laptop).
pub fn wanted_adapter_name() -> Option<String> {
    std::env::var("WGPU_ADAPTER_NAME").ok().map(|n| n.trim().to_lowercase()).filter(|n| !n.is_empty())
}

/// Whether the adapter's name contains `wanted` (lowercase).
fn named(info: &wgpu::AdapterInfo, wanted: &str) -> bool {
    info.name.to_lowercase().contains(wanted)
}

/// The adapters in the order to try them: surface-compatible ones ranked
/// by [`adapter_rank`] (so on Windows a real GPU through OpenGL beats WARP,
/// the only DX12 adapter of an HD 4600 without a DX12 driver).
pub fn rank_adapters(adapters: &[wgpu::Adapter], surface: Option<&wgpu::Surface<'_>>) -> Vec<wgpu::Adapter> {
    let fallback = force_fallback();
    let wanted = wanted_adapter_name();
    let wanted = wanted.as_deref();
    let mut found = false;
    let mut ranked: Vec<(u32, usize, wgpu::Adapter)> = Vec::with_capacity(adapters.len());
    for (i, a) in adapters.iter().enumerate() {
        if surface.is_some_and(|s| !a.is_surface_supported(s)) {
            continue;
        }
        let info = a.get_info();
        found |= wanted.is_some_and(|w| named(&info, w));
        ranked.push((adapter_rank(&info, fallback, wanted), i, a.clone()));
    }
    if let Some(w) = wanted.filter(|_| !found) {
        log::warn!(target: "rustudio::gpu", "WGPU_ADAPTER_NAME={w}: no adapter that can draw here has that name; taking the default one");
    }
    ranked.sort_by_key(|(rank, i, _)| (*rank, *i));
    ranked.into_iter().map(|(_, _, a)| a).collect()
}

/// Backends/drivers where all `wgpu` calls should stay serialized on the main
/// thread (`render_thread::set_inline(true)`, no background `lightgrid-build`
/// `mapped_at_creation` staging buffers, no background mip/pipeline threads):
/// - OpenGL (`wgpu::Backend::Gl`): `wgpu-hal` guards the single GL context
///   behind an `AdapterContext` lock (`wglMakeCurrent` / `eglMakeCurrent`)
///   that panics after 1 s of cross-thread contention on Windows WGL.
/// - PowerVR Rogue and A/B-Series Vulkan drivers (e.g. `PowerVR B-Series
///   BXM-8-256` driver `25.1@6715691`): concurrent `render_thread` submits +
///   main-thread/worker buffer allocations can trip `DeviceError::Unexpected`
///   (`GPU device lost: Unexpected error variant`).
pub fn single_context_backend_for(backend: wgpu::Backend, name: &str) -> bool {
    backend == wgpu::Backend::Gl
        || (backend == wgpu::Backend::Vulkan && is_powervr_legacy_vulkan_gpu(name))
}

pub fn single_context_backend(device: &wgpu::Device) -> bool {
    let info = device.adapter_info();
    single_context_backend_for(info.backend, &info.name)
}

/// OpenGL: GLSL has no `textureLoad` from depth textures (naga's GLSL
/// writer refuses it), so there depth textures are bound as unfilterable
/// float textures (WebGPU allows both for a depth format) and the shaders
/// read `.x` (see [`depth_as_float`]).
pub fn depth_loads_as_float(device: &wgpu::Device) -> bool {
    device.adapter_info().backend == wgpu::Backend::Gl
}

/// OpenGL: wgpu-hal picks a texture's GL target from its layer count, so a
/// one-layer texture meant to be viewed as `texture_2d_array` becomes a
/// GL_TEXTURE_2D and the array view of it reads nothing. Such textures get
/// a second (unused) layer there.
pub fn single_layer_arrays_break(device: &wgpu::Device) -> bool {
    device.adapter_info().backend == wgpu::Backend::Gl
}

/// OpenGL/GLES: `wgpu-hal` chooses a `D2` texture's GL target from its
/// dimensions and layer count:
/// - `layers == 1` -> `GL_TEXTURE_2D`
/// - square texture with `layers % 6 == 0` -> `GL_TEXTURE_CUBE_MAP` (6) or
///   `GL_TEXTURE_CUBE_MAP_ARRAY` (12, 18, 24, 48, ...).
/// Neither can be bound as `TextureViewDimension::D2Array` (`GL_TEXTURE_2D_ARRAY`),
/// so on `Backend::Gl` bump `1 -> 2` and multiples of 6 (`n -> n + 1`, within
/// `max_texture_array_layers`).
pub fn safe_d2_array_layers(device: &wgpu::Device, layers: u32) -> u32 {
    safe_d2_array_layers_for(
        device.adapter_info().backend,
        layers,
        device.limits().max_texture_array_layers,
    )
}

pub fn safe_d2_array_layers_for(backend: wgpu::Backend, layers: u32, max_layers: u32) -> u32 {
    if backend != wgpu::Backend::Gl {
        return layers;
    }
    let layers = layers.max(2);
    if layers.is_multiple_of(6) && layers < max_layers {
        layers + 1
    } else {
        layers
    }
}

/// Nearest-neighbor, non-filtering sampler for reading depth textures on
/// OpenGL / GLES. GLES 3.2 §8.17 requires explicit nearest filtering on
/// depth textures without comparison; a samplerless `texelFetch` leaves GL's
/// default linear/mipmap filters in effect (since `wgpu-hal`'s GLES backend
/// omits `TextureSampleType::Depth` from its default-filter reset), making
/// the texture incomplete and returning `0.0` on strict drivers (Adreno,
/// ANGLE, WebGL2).
pub fn depth_nearest_sampler(device: &wgpu::Device) -> wgpu::Sampler {
    device.create_sampler(&wgpu::SamplerDescriptor {
        label: Some("gles depth nearest"),
        address_mode_u: wgpu::AddressMode::ClampToEdge,
        address_mode_v: wgpu::AddressMode::ClampToEdge,
        mag_filter: wgpu::FilterMode::Nearest,
        min_filter: wgpu::FilterMode::Nearest,
        mipmap_filter: wgpu::MipmapFilterMode::Nearest,
        ..Default::default()
    })
}

/// Bind group layout entry for a GLES nearest-neighbor depth sampler.
pub fn depth_sampler_layout_entry(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::NonFiltering),
        count: None,
    }
}

/// The sample type for a depth texture binding read with `textureLoad`.
pub fn depth_sample_type(device: &wgpu::Device) -> wgpu::TextureSampleType {
    if depth_loads_as_float(device) {
        wgpu::TextureSampleType::Float { filterable: false }
    } else {
        wgpu::TextureSampleType::Depth
    }
}

/// Devices whose uniform buffer binding limit is under 40 KiB (e.g. WebGL2 on
/// iOS Safari / Apple GPU where `GL_MAX_UNIFORM_BLOCK_SIZE = 16384`) pack
/// `mat_params` into 960 vec4s (15,360 B): 128 material layers + 32² detile
/// noise + 32² Wang tile, instead of 2560 vec4s (40,960 B).
pub fn compact_mat_params(device: &wgpu::Device) -> bool {
    device.limits().max_uniform_buffer_binding_size < 2560 * 16
}

/// `src` for this device: unchanged except on OpenGL, where its depth
/// textures become float ones ([`depth_as_float`]) and each texture keeps
/// one sampler (GLSL combines them; naga refuses a texture sampled with two
/// in one entry point): the materials' low-quality sampler (anisotropy 2)
/// becomes the studs sampler.
pub fn shader_for(device: &wgpu::Device, src: &str) -> String {
    let mut out = if depth_loads_as_float(device) { gl_shader(src) } else { src.to_owned() };
    if device.limits().max_storage_buffers_per_shader_stage == 0 {
        out = rewrite_texture_num_levels(out);
    }
    out
}

fn rewrite_texture_num_levels(src: String) -> String {
    src.replace(
        "f32(textureNumLevels(sky_tex))",
        "(floor(log2(max(f32(textureDimensions(sky_tex).x), 1.0))) + 1.0)",
    )
    .replace(
        "f32(textureNumLevels(indoor_tex))",
        "(floor(log2(max(f32(textureDimensions(indoor_tex).x), 1.0))) + 1.0)",
    )
}

/// [`shader_for`]'s OpenGL rewrite: depth textures become float textures,
/// low-quality material sampling reuses `studs_sampler`, `textureNumLevels`
/// is lowered to `floor(log2(textureDimensions(...).x)) + 1` (naga rejects
/// `Features::TEXTURE_LEVELS` on all OpenGL ES versions including ES 3.2,
/// even when SSBOs are supported), `@invariant` is stripped (OpenGL/GLES
/// never uses a depth prepass, and naga emits illegal `invariant gl_FragCoord;`
/// in fragment shaders sharing a vertex output struct, which PowerVR GLES 3.2
/// rejects), and multisampled textures / `@builtin(sample_index)` are lowered
/// to single-sample because OpenGL / WebGL2 devices never use sampled MSAA
/// (`sampled_msaa() == false`) and WebGL2 contexts often lack
/// `MULTISAMPLED_SHADING`.
pub fn gl_shader(src: &str) -> String {
    let mut out = rewrite_texture_num_levels(
        depth_as_float(src)
            .replace("@invariant ", "")
            .replace(" @invariant", "")
            .replace("@invariant", "")
            .replace(", low_material_sampler,", ", studs_sampler,")
            .replace("texture_multisampled_2d<f32>", "texture_2d<f32>")
            .replace(", @builtin(sample_index) s: u32", "")
            .replace("vec2<i32>(p.xy), i32(s)", "vec2<i32>(p.xy), 0")
            .replace("textureLoad(ssao_depth_ms, pixel, i)", "textureLoad(ssao_depth_ms, pixel, 0)")
            .replace("textureLoad(ssao_depth_ms, p, sample)", "textureLoad(ssao_depth_ms, p, 0)"),
    );
    // GLES 3.2 §8.17: sample every Depth32Float texture through an explicit
    // Nearest/NonFiltering sampler instead of samplerless `texelFetch`.
    out = gl_sample_depth_with_sampler(
        out,
        "@group(2) @binding(4) var scene_depth: texture_2d<f32>;",
        "@group(2) @binding(5) var water_depth_sampler: sampler;",
        &["scene_depth"],
        "water_depth_sampler",
    );
    out = gl_sample_depth_with_sampler(
        out,
        "@group(1) @binding(0) var ssao_depth_ms: texture_2d<f32>;",
        "@group(1) @binding(3) var ssao_depth_sampler: sampler;",
        &["ssao_depth_ms"],
        "ssao_depth_sampler",
    );
    if !out.contains("@group(2) @binding(1) var fx_unused:") {
        out = gl_sample_depth_with_sampler(
            out,
            "@group(2) @binding(0) var fx_depth_ms: texture_2d<f32>;",
            "@group(2) @binding(1) var fx_depth_sampler: sampler;",
            &["fx_depth_ms"],
            "fx_depth_sampler",
        );
    }
    out = gl_sample_depth_with_sampler(
        out,
        "@group(0) @binding(10) var refractive_depth: texture_2d<f32>;",
        "@group(0) @binding(11) var wg_depth_sampler: sampler;",
        &["scene_depth", "refractive_depth"],
        "wg_depth_sampler",
    );
    if !out.contains("var depth_sampler:") {
        out = gl_sample_depth_with_sampler(
            out,
            "@group(0) @binding(1) var depth_tex: texture_2d<f32>;",
            "@group(0) @binding(2) var depth_sampler: sampler;",
            &["depth_tex"],
            "depth_sampler",
        );
    }
    out
}

fn gl_sample_depth_with_sampler(
    mut src: String,
    decl_anchor: &str,
    sampler_decl: &str,
    tex_names: &[&str],
    sampler_name: &str,
) -> String {
    let Some(decl_pos) = src.find(decl_anchor) else {
        return src;
    };
    let insert_at = decl_pos + decl_anchor.len();
    src.insert_str(insert_at, &format!("\n{sampler_decl}"));
    for &name in tex_names {
        let mut at = 0;
        while let Some(rel) = src[at..].find("textureLoad(") {
            let start = at + rel;
            let open = start + "textureLoad(".len();
            let mut depth = 1usize;
            let mut close = None;
            let mut commas = Vec::new();
            for (j, c) in src[open..].char_indices() {
                match c {
                    '(' => depth += 1,
                    ')' => {
                        depth -= 1;
                        if depth == 0 {
                            close = Some(open + j);
                            break;
                        }
                    }
                    ',' if depth == 1 => commas.push(open + j),
                    _ => {}
                }
            }
            let Some(close) = close else { break };
            if commas.len() < 2 {
                at = open;
                continue;
            }
            let arg0 = src[open..commas[0]].trim();
            if arg0 != name {
                at = open;
                continue;
            }
            let coord = src[commas[0] + 1..commas[1]].trim().to_owned();
            let mut end = close + 1;
            if src[end..].starts_with(".x") {
                end += 2;
            }
            let replacement = format!(
                "textureSampleLevel({name}, {sampler_name}, (vec2<f32>({coord}) + 0.5) / vec2<f32>(textureDimensions({name})), 0.0).x"
            );
            src.replace_range(start..end, &replacement);
            at = start + replacement.len();
        }
    }
    src
}

/// Rewrite WGSL's depth textures as float textures: `texture_depth_2d` ->
/// `texture_2d<f32>`, `texture_depth_multisampled_2d` ->
/// `texture_multisampled_2d<f32>`, and each `textureLoad(name, ..)` of one
/// gets `.x` (the depth). Only loads are rewritten: these shaders never
/// sample or compare their depth textures.
pub fn depth_as_float(src: &str) -> String {
    let mut names: Vec<String> = Vec::new();
    for line in src.lines() {
        let line = line.trim_start();
        if !(line.contains(": texture_depth_2d") || line.contains(": texture_depth_multisampled_2d")) {
            continue;
        }
        let Some(var) = line.find("var") else { continue };
        let rest = &line[var + 3..];
        let rest = match rest.strip_prefix('<') {
            Some(r) => &r[r.find('>').map_or(0, |i| i + 1)..],
            None => rest,
        };
        let name = rest.trim_start().split(|c: char| !(c.is_alphanumeric() || c == '_')).next().unwrap_or("");
        if !name.is_empty() {
            names.push(name.to_owned());
        }
    }
    let mut out = src
        .replace("texture_depth_multisampled_2d", "texture_multisampled_2d<f32>")
        .replace("texture_depth_2d", "texture_2d<f32>");
    for name in &names {
        let mut at = 0;
        while let Some(i) = out[at..].find("textureLoad(") {
            let open = at + i + "textureLoad(".len();
            let arg = out[open..].trim_start();
            let ident_end = arg.find(|c: char| !(c.is_alphanumeric() || c == '_')).unwrap_or(arg.len());
            if &arg[..ident_end] != name.as_str() {
                at = open;
                continue;
            }
            let mut depth = 1;
            let mut close = open;
            for (j, c) in out[open..].char_indices() {
                match c {
                    '(' => depth += 1,
                    ')' => {
                        depth -= 1;
                        if depth == 0 {
                            close = open + j;
                            break;
                        }
                    }
                    _ => {}
                }
            }
            out.insert_str(close + 1, ".x");
            at = close + 1;
        }
    }
    out
}

/// Poll a wgpu future to completion: on native backends adapter, device
/// and error-scope futures are ready when first polled.
pub fn block_on<F: std::future::Future>(f: F) -> F::Output {
    let mut f = std::pin::pin!(f);
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    loop {
        if let std::task::Poll::Ready(v) = f.as_mut().poll(&mut cx) {
            return v;
        }
        std::thread::yield_now();
    }
}

/// Fast 16x16 offscreen 3D Reverse-Z render self-test for OpenGL / GLES drivers.
///
/// Some mobile GLES drivers (e.g. PowerVR B-Series BXM-8-256 on OpenGL ES 3.2)
/// initialize without errors and render 2D UI + the skybox at 60 FPS while
/// silently dropping all 3D geometry draws. This probe mirrors Rustudio's exact
/// scene pass — instanced `draw_indexed` with non-zero `first_instance`,
/// `Depth32Float` Reverse-Z (`Clear(0.0)` + `GreaterEqual`), an empty `@group(2)`
/// bind group in `tight_bindings` mode, and a `CompareFunction::Equal` sky pass
/// — then reads back the 16x16 color buffer to confirm the centered 3D quad
/// occluded the sky.
#[cfg(not(target_arch = "wasm32"))]
pub fn probe_gles_3d_render(
    adapter: &wgpu::Adapter,
    device: &wgpu::Device,
    queue: &wgpu::Queue,
) -> Result<(), String> {
    use wgpu::util::DeviceExt as _;

    const WGSL: &str = r#"
struct ProbeGlobals {
    vp: mat4x4<f32>,
};
@group(0) @binding(0) var<uniform> g: ProbeGlobals;

struct PartOut {
    @builtin(position) @invariant clip: vec4<f32>,
    @location(0) color: vec4<f32>,
};

@vertex
fn vs_part(@location(0) pos: vec3<f32>, @location(1) inst_color: vec4<f32>, @location(2) inst_offset: vec4<f32>) -> PartOut {
    var o: PartOut;
    o.clip = g.vp * vec4<f32>(pos + inst_offset.xyz, 1.0);
    o.color = inst_color;
    return o;
}

@fragment
fn fs_part(in: PartOut) -> @location(0) vec4<f32> {
    return in.color;
}

struct SkyOut {
    @builtin(position) @invariant pos: vec4<f32>,
};

@vertex
fn vs_sky(@builtin(vertex_index) i: u32) -> SkyOut {
    let x = f32(i32(i & 1u) * 4 - 1);
    let y = f32(i32(i >> 1u) * 4 - 1);
    var o: SkyOut;
    o.pos = vec4<f32>(x, y, 0.0, 1.0);
    return o;
}

@fragment
fn fs_sky(_in: SkyOut) -> @location(0) vec4<f32> {
    return vec4<f32>(0.05, 0.5, 1.0, 1.0);
}
"#;

    let size = 16u32;
    let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let caps = GpuCaps::of_adapter(adapter, device);
    let src = shader_for(device, WGSL);
    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("rustudio 3d render probe"),
        source: wgpu::ShaderSource::Wgsl(src.into()),
    });

    let view = glam::Mat4::look_at_rh(glam::Vec3::new(0.0, 0.0, 4.0), glam::Vec3::ZERO, glam::Vec3::Y);
    let proj = glam::Mat4::perspective_infinite_reverse_rh(1.0, 1.0, 0.1);
    let vp: [[f32; 4]; 4] = (proj * view).to_cols_array_2d();
    let ubuf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("probe globals"),
        contents: bytemuck::bytes_of(&vp),
        usage: wgpu::BufferUsages::UNIFORM,
    });

    let bgl0 = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("probe bgl0"),
        entries: &[wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::VERTEX,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        }],
    });
    let bg0 = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("probe bg0"),
        layout: &bgl0,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: ubuf.as_entire_binding(),
        }],
    });
    let empty_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("probe empty bgl"),
        entries: &[],
    });
    let empty_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("probe empty bg"),
        layout: &empty_bgl,
        entries: &[],
    });
    let layout = if caps.tight_bindings() {
        device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("probe layout tight"),
            bind_group_layouts: &[Some(&bgl0), Some(&empty_bgl), Some(&empty_bgl)],
            immediate_size: 0,
        })
    } else {
        device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("probe layout"),
            bind_group_layouts: &[Some(&bgl0)],
            immediate_size: 0,
        })
    };

    let verts: [[f32; 3]; 4] = [
        [-1.0, -1.0, 0.0],
        [1.0, -1.0, 0.0],
        [1.0, 1.0, 0.0],
        [-1.0, 1.0, 0.0],
    ];
    let indices: [u16; 6] = [0, 1, 2, 0, 2, 3];
    // Instance 0 is off-screen/black; instance 1 is centered bright red.
    // Drawing `1..2` verifies non-zero `first_instance` handling on GLES.
    let instances: [[f32; 8]; 2] = [
        [0.0, 0.0, 0.0, 1.0, 100.0, 100.0, 0.0, 0.0],
        [1.0, 0.05, 0.05, 1.0, 0.0, 0.0, 0.0, 0.0],
    ];
    let vbuf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("probe verts"),
        contents: bytemuck::cast_slice(&verts),
        usage: wgpu::BufferUsages::VERTEX,
    });
    let ibuf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("probe indices"),
        contents: bytemuck::cast_slice(&indices),
        usage: wgpu::BufferUsages::INDEX,
    });
    let inst_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("probe instances"),
        contents: bytemuck::cast_slice(&instances),
        usage: wgpu::BufferUsages::VERTEX,
    });

    let part_pipe = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("probe part"),
        layout: Some(&layout),
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vs_part"),
            compilation_options: Default::default(),
            buffers: &[
                Some(wgpu::VertexBufferLayout {
                    array_stride: 12,
                    step_mode: wgpu::VertexStepMode::Vertex,
                    attributes: &wgpu::vertex_attr_array![0 => Float32x3],
                }),
                Some(wgpu::VertexBufferLayout {
                    array_stride: 32,
                    step_mode: wgpu::VertexStepMode::Instance,
                    attributes: &wgpu::vertex_attr_array![1 => Float32x4, 2 => Float32x4],
                }),
            ],
        },
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleList,
            cull_mode: Some(wgpu::Face::Back),
            ..Default::default()
        },
        depth_stencil: Some(wgpu::DepthStencilState {
            format: wgpu::TextureFormat::Depth32Float,
            depth_write_enabled: Some(true),
            depth_compare: Some(wgpu::CompareFunction::GreaterEqual),
            stencil: Default::default(),
            bias: Default::default(),
        }),
        multisample: wgpu::MultisampleState::default(),
        fragment: Some(wgpu::FragmentState {
            module: &shader,
            entry_point: Some("fs_part"),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format: wgpu::TextureFormat::Rgba8Unorm,
                blend: None,
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        multiview_mask: None,
        cache: None,
    });
    let sky_pipe = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("probe sky"),
        layout: Some(&layout),
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vs_sky"),
            compilation_options: Default::default(),
            buffers: &[],
        },
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleList,
            cull_mode: None,
            ..Default::default()
        },
        depth_stencil: Some(wgpu::DepthStencilState {
            format: wgpu::TextureFormat::Depth32Float,
            depth_write_enabled: Some(false),
            depth_compare: Some(wgpu::CompareFunction::Equal),
            stencil: Default::default(),
            bias: Default::default(),
        }),
        multisample: wgpu::MultisampleState::default(),
        fragment: Some(wgpu::FragmentState {
            module: &shader,
            entry_point: Some("fs_sky"),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format: wgpu::TextureFormat::Rgba8Unorm,
                blend: None,
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        multiview_mask: None,
        cache: None,
    });

    let color_tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("probe color"),
        size: wgpu::Extent3d { width: size, height: size, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let depth_tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("probe depth"),
        size: wgpu::Extent3d { width: size, height: size, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Depth32Float,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    let color_view = color_tex.create_view(&Default::default());
    let depth_view = depth_tex.create_view(&Default::default());
    let row = 256u32;
    let read_buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("probe readback"),
        size: u64::from(row * size),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });

    let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some("probe encoder"),
    });
    {
        let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("probe pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &color_view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: &depth_view,
                depth_ops: Some(wgpu::Operations {
                    load: wgpu::LoadOp::Clear(0.0),
                    store: wgpu::StoreOp::Store,
                }),
                stencil_ops: None,
            }),
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_bind_group(0, &bg0, &[]);
        if caps.tight_bindings() {
            pass.set_bind_group(1, &empty_bg, &[]);
            pass.set_bind_group(2, &empty_bg, &[]);
        }
        pass.set_pipeline(&part_pipe);
        pass.set_vertex_buffer(0, vbuf.slice(..));
        pass.set_vertex_buffer(1, inst_buf.slice(..));
        pass.set_index_buffer(ibuf.slice(..), wgpu::IndexFormat::Uint16);
        pass.draw_indexed(0..6, 0, 1..2);

        pass.set_pipeline(&sky_pipe);
        pass.draw(0..3, 0..1);
    }
    enc.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo {
            texture: &color_tex,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        wgpu::TexelCopyBufferInfo {
            buffer: &read_buf,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(row),
                rows_per_image: Some(size),
            },
        },
        wgpu::Extent3d { width: size, height: size, depth_or_array_layers: 1 },
    );
    queue.submit([enc.finish()]);

    let slice = read_buf.slice(..);
    let (tx, rx) = std::sync::mpsc::channel();
    slice.map_async(wgpu::MapMode::Read, move |r| {
        let _ = tx.send(r);
    });
    device
        .poll(wgpu::PollType::wait_indefinitely())
        .map_err(|e| format!("3D render probe poll failed: {e}"))?;
    rx.recv()
        .map_err(|_| "3D render probe readback channel closed".to_owned())?
        .map_err(|e| format!("3D render probe map_async failed: {e}"))?;
    let mapped = slice
        .get_mapped_range()
        .map_err(|e| format!("3D render probe get_mapped_range failed: {e}"))?;
    let px = |x: u32, y: u32| -> [u8; 4] {
        let o = (y * row + x * 4) as usize;
        [mapped[o], mapped[o + 1], mapped[o + 2], mapped[o + 3]]
    };
    let center = px(size / 2, size / 2);
    let corner = px(1, 1);
    drop(mapped);
    read_buf.unmap();
    color_tex.destroy();
    depth_tex.destroy();
    read_buf.destroy();
    vbuf.destroy();
    ibuf.destroy();
    inst_buf.destroy();
    ubuf.destroy();

    if let Some(err) = pop_error_scope(scope) {
        return Err(format!("3D render probe validation error: {err}"));
    }
    let part_ok = center[0] >= 180 && center[2] <= 80;
    let sky_ok = corner[2] >= 180 && corner[0] <= 80;
    if !part_ok || !sky_ok {
        return Err(format!(
            "3D Reverse-Z render probe failed on {} ({:?}): center={center:?} (expected red part), corner={corner:?} (expected blue sky)",
            caps.name, caps.backend
        ));
    }
    Ok(())
}

/// Pop a wgpu error scope without deadlocking `BrowserWebGpu`.
///
/// On native backends and WebGL2 (`wgpu-core`), `scope.pop()` resolves on the
/// first poll. On `BrowserWebGpu`, `GPUDevice.popErrorScope()` returns a JS
/// Promise that cannot resolve while the main thread blocks, so we hand pending
/// scopes to `spawn_local` and log any error asynchronously.
pub fn pop_error_scope(scope: wgpu::ErrorScopeGuard) -> Option<wgpu::Error> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        block_on(scope.pop())
    }
    #[cfg(target_arch = "wasm32")]
    {
        use std::future::Future as _;
        let mut fut = Box::pin(scope.pop());
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        match fut.as_mut().poll(&mut cx) {
            std::task::Poll::Ready(err) => err,
            std::task::Poll::Pending => {
                rustudio_core::task::spawn_local(async move {
                    if let Some(err) = fut.await {
                        log::error!("wgpu async error scope: {err}");
                    }
                });
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(name: &str, backend: wgpu::Backend, device_type: wgpu::DeviceType) -> wgpu::AdapterInfo {
        wgpu::AdapterInfo {
            name: name.into(),
            vendor: 0,
            device: 0,
            device_type,
            device_pci_bus_id: String::new(),
            driver: String::new(),
            driver_info: String::new(),
            backend,
            subgroup_min_size: 0,
            subgroup_max_size: 0,
            transient_saves_memory: None,
            limit_bucket: None,
        }
    }

    #[test]
    fn depth_loads_become_float_loads() {
        let src = "@group(0) @binding(0) var depth_tex: texture_depth_2d;\n@group(0) @binding(1) var ms: texture_depth_multisampled_2d;\nfn f(p: vec2<i32>) -> f32 { return textureLoad(depth_tex, p, 0) + textureLoad( ms, max(p, vec2<i32>(0)), i32(1)) + textureLoad(other, p, 0).x; }";
        let out = depth_as_float(src);
        assert!(out.contains("var depth_tex: texture_2d<f32>;"));
        assert!(out.contains("var ms: texture_multisampled_2d<f32>;"));
        assert!(out.contains("textureLoad(depth_tex, p, 0).x + textureLoad( ms, max(p, vec2<i32>(0)), i32(1)).x + textureLoad(other, p, 0).x;"), "{out}");
    }

    #[test]
    fn gl_shader_strips_multisampled_shading() {
        let out = gl_shader(include_str!("shader.wgsl"));
        assert!(!out.contains("sample_index"), "gl_shader left @builtin(sample_index) in WGSL");
        assert!(!out.contains("texture_multisampled_2d"), "gl_shader left texture_multisampled_2d in WGSL");
        assert!(!out.contains("texture_depth_multisampled_2d"), "gl_shader left texture_depth_multisampled_2d in WGSL");
    }

    #[test]
    fn old_intel_names() {
        assert!(old_intel(0x8086, "Intel(R) HD Graphics 4600"));
        assert!(old_intel(0x8086, "Mesa Intel(R) HD Graphics 4600 (HSW GT2)"));
        assert!(old_intel(0x8086, "Intel(R) HD Graphics 5500"));
        assert!(old_intel(0x8086, "Intel(R) Iris(TM) Pro Graphics 5200"));
        assert!(old_intel(0x8086, "Intel(R) HD Graphics"));
        assert!(!old_intel(0x8086, "Intel(R) UHD Graphics 620"));
        assert!(!old_intel(0x8086, "Intel(R) HD Graphics 520"));
        assert!(!old_intel(0x8086, "Intel(R) Iris(R) Xe Graphics"));
        assert!(!old_intel(0x8086, "Intel(R) Arc(TM) A770 Graphics"));
        assert!(!old_intel(0x1002, "AMD Radeon RX 9070"));
    }

    #[test]
    fn old_amd_apu_names() {
        // Pre-Ryzen A-series / Bristol Ridge / Kaveri APUs
        assert!(old_amd_apu(0x1002, "AMD Radeon(TM) R7 Graphics"));
        assert!(old_amd_apu(0x1002, "Radeon (TM) R7 Graphics"));
        assert!(old_amd_apu(0x1002, "AMD Radeon(TM) R5 Graphics"));
        assert!(old_amd_apu(0x1002, "AMD Radeon(TM) R3 Graphics"));
        assert!(old_amd_apu(0x1002, "AMD Radeon R8 Graphics (CARRIZO)"));
        // Ryzen Vega APUs (including RX Vega 10/11 iGPUs)
        assert!(old_amd_apu(0x1002, "AMD Radeon(TM) Vega 3 Graphics"));
        assert!(old_amd_apu(0x1002, "AMD Radeon(TM) Vega 8 Graphics"));
        assert!(old_amd_apu(0x1002, "AMD Radeon(TM) RX Vega 10 Graphics"));
        assert!(old_amd_apu(0x1002, "AMD Radeon(TM) RX Vega 11 Graphics"));
        // Discrete AMD GPUs must not be flagged
        assert!(!old_amd_apu(0x1002, "AMD Radeon RX 9070"));
        assert!(!old_amd_apu(0x1002, "AMD Radeon RX 7900 XTX"));
        assert!(!old_amd_apu(0x1002, "AMD Radeon RX 580 Series"));
        assert!(!old_amd_apu(0x1002, "AMD Radeon RX Vega 56"));
        assert!(!old_amd_apu(0x1002, "AMD Radeon RX Vega 64"));
        assert!(!old_amd_apu(0x1002, "AMD Radeon Pro Vega 20"));
        assert!(!old_amd_apu(0x1002, "AMD Radeon R7 260X"));
        assert!(!old_amd_apu(0x1002, "AMD Radeon R9 290"));
        assert!(!old_amd_apu(0x1002, "AMD Radeon R7 200 Series"));
        assert!(!old_amd_apu(0x1002, "AMD Radeon Graphics (RADV RENOIR)"));
        // Non-AMD GPUs must not be flagged
        assert!(!old_amd_apu(0x8086, "Intel(R) HD Graphics 4600"));
        assert!(!old_amd_apu(0x10de, "NVIDIA GeForce RTX 4090"));

        // Even if a Windows DX12/Vulkan driver misreports an AMD APU as DiscreteGpu
        // with unknown VRAM, weak_reason() must still engage weak-GPU mode.
        let kaveri_misreported = GpuCaps {
            name: "Radeon (TM) R7 Graphics".into(),
            vendor: 0x1002,
            backend: wgpu::Backend::Dx12,
            device_type: wgpu::DeviceType::DiscreteGpu,
            limits: wgpu::Limits {
                max_sampled_textures_per_shader_stage: FULL_SAMPLED_TEXTURES,
                max_texture_dimension_2d: 8192,
                ..wgpu::Limits::default()
            },
            features: wgpu::Features::empty(),
            downlevel: wgpu::DownlevelFlags::compliant(),
            r8_storage: true,
            vram_bytes: None,
        };
        let reason = kaveri_misreported
            .weak_reason()
            .expect("AMD APU should trigger weak-GPU mode even when misreported as DiscreteGpu");
        assert!(reason.contains("AMD APU"), "{reason}");
    }

    #[test]
    fn a_real_gpu_through_gl_beats_warp() {
        use wgpu::{Backend as B, DeviceType as D};
        let warp = info("Microsoft Basic Render Driver", B::Dx12, D::Cpu);
        let gl = info("Intel(R) HD Graphics 4600", B::Gl, D::IntegratedGpu);
        let dx = info("Intel(R) HD Graphics 4600", B::Dx12, D::IntegratedGpu);
        assert!(adapter_rank(&gl, false, None) < adapter_rank(&warp, false, None));
        assert!(adapter_rank(&dx, false, None) < adapter_rank(&gl, false, None));
        assert!(adapter_rank(&warp, true, None) < adapter_rank(&gl, true, None));
    }

    /// A hybrid laptop: the discrete GPU by default, the integrated one when
    /// WGPU_ADAPTER_NAME names it, but never a software adapter over a real
    /// GPU, even a named one (WGPU_FORCE_FALLBACK_ADAPTER=1 picks that).
    #[test]
    fn a_named_adapter_ranks_first_among_real_gpus() {
        use wgpu::{Backend as B, DeviceType as D};
        let igpu = info("AMD Radeon 780M Graphics (RADV PHOENIX)", B::Vulkan, D::IntegratedGpu);
        let dgpu = info("AMD Radeon RX 7700S (RADV NAVI33)", B::Vulkan, D::DiscreteGpu);
        let dgpu_gl = info("AMD Radeon RX 7700S (radeonsi, navi33, LLVM 21.1.8, DRM 3.64)", B::Gl, D::DiscreteGpu);
        let sw = info("llvmpipe (LLVM 21.1.8, 256 bits)", B::Vulkan, D::Cpu);
        assert!(adapter_rank(&dgpu, false, None) < adapter_rank(&igpu, false, None));
        assert!(adapter_rank(&igpu, false, Some("780m")) < adapter_rank(&dgpu, false, Some("780m")));
        assert!(adapter_rank(&dgpu, false, Some("7700s")) < adapter_rank(&dgpu_gl, false, Some("7700s")));
        assert!(adapter_rank(&dgpu_gl, false, Some("7700s")) < adapter_rank(&igpu, false, Some("7700s")));
        assert!(adapter_rank(&igpu, false, Some("llvmpipe")) < adapter_rank(&sw, false, Some("llvmpipe")));
        assert!(adapter_rank(&sw, true, Some("llvmpipe")) < adapter_rank(&dgpu, true, Some("llvmpipe")));
    }

    #[test]
    fn limits_never_exceed_the_adapter() {
        let mut gl = wgpu::Limits::downlevel_defaults();
        gl.max_sampled_textures_per_shader_stage = 16;
        let asked = required_limits(&gl);
        assert!(asked.check_limits(&gl));
        assert_eq!(asked.max_sampled_textures_per_shader_stage, 16);
        // A capable adapter gets exactly what it always got.
        let big = wgpu::Limits { max_sampled_textures_per_shader_stage: 1_000_000, max_texture_dimension_2d: 32768, ..wgpu::Limits::default() }
            .or_better_values_from(&wgpu::Limits::default());
        let asked = required_limits(&big);
        assert_eq!(asked.max_sampled_textures_per_shader_stage, 24);
        assert_eq!(asked.max_texture_dimension_2d, 8192);
    }

    #[test]
    fn low_vram_discrete_triggers_weak_mode_and_tight_budget() {
        const GIB: u64 = 1024 * 1024 * 1024;
        const MIB: usize = 1024 * 1024;
        let mx150 = GpuCaps {
            name: "NVIDIA GeForce MX150".into(),
            vendor: 0x10de,
            backend: wgpu::Backend::Vulkan,
            device_type: wgpu::DeviceType::DiscreteGpu,
            limits: wgpu::Limits {
                max_sampled_textures_per_shader_stage: FULL_SAMPLED_TEXTURES,
                max_texture_dimension_2d: 8192,
                ..wgpu::Limits::default()
            },
            features: wgpu::Features::empty(),
            downlevel: wgpu::DownlevelFlags::compliant(),
            r8_storage: true,
            vram_bytes: Some(2 * GIB),
        };
        assert!(mx150.is_low_vram());
        assert!(mx150.weak_reason().unwrap().contains("low VRAM"));
        assert_eq!(mx150.initial_texture_max_dim(), 512);
        let b2 = texture_vram_budget_for(mx150.device_type, mx150.vram_bytes, true);
        assert!(b2 >= 384 * MIB && b2 <= 600 * MIB, "unexpected 2 GiB part budget: {b2}");
        let g2 = gui_vram_budget_for(mx150.device_type, mx150.vram_bytes, true);
        assert_eq!(g2, 256 * MIB);

        let rx9070 = GpuCaps { vram_bytes: Some(16 * GIB), ..mx150.clone() };
        assert!(!rx9070.is_low_vram());
        assert!(rx9070.weak_reason().is_none());
        assert_eq!(rx9070.initial_texture_max_dim(), u32::MAX);
        assert!(texture_vram_budget_for(rx9070.device_type, rx9070.vram_bytes, false) > 4096 * MIB);
    }

    #[test]
    fn integrated_gpu_triggers_weak_mode_even_with_shared_memory() {
        const MIB: u64 = 1024 * 1024;
        let renoir = GpuCaps {
            name: "AMD Radeon Graphics (RADV RENOIR)".into(),
            vendor: 0x1002,
            backend: wgpu::Backend::Vulkan,
            device_type: wgpu::DeviceType::IntegratedGpu,
            limits: wgpu::Limits {
                max_sampled_textures_per_shader_stage: FULL_SAMPLED_TEXTURES,
                max_texture_dimension_2d: 8192,
                ..wgpu::Limits::default()
            },
            features: wgpu::Features::empty(),
            downlevel: wgpu::DownlevelFlags::compliant(),
            r8_storage: true,
            vram_bytes: Some(5619 * MIB),
        };
        assert!(!renoir.is_low_vram());
        let reason = renoir.weak_reason().expect("integrated GPU should trigger weak-GPU mode");
        assert!(reason.contains("integrated GPU"), "{reason}");
        assert_eq!(renoir.initial_texture_max_dim(), u32::MAX);

        // Apple Silicon Macs report IntegratedGpu on Metal (vendor 0x106b or 0)
        // and should keep full quality by default.
        let apple_m3 = GpuCaps {
            name: "Apple M3 Max".into(),
            vendor: 0x106b,
            backend: wgpu::Backend::Metal,
            vram_bytes: Some(24 * 1024 * MIB),
            ..renoir.clone()
        };
        assert!(apple_m3.weak_reason().is_none());
        let apple_m1_zero_vendor = GpuCaps {
            name: "Apple M1".into(),
            vendor: 0,
            backend: wgpu::Backend::Metal,
            vram_bytes: Some(10 * 1024 * MIB),
            ..renoir
        };
        assert!(apple_m1_zero_vendor.weak_reason().is_none());
    }

    #[test]
    fn mobile_gpu_renderer_detection() {
        let linux_desktop_ua = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 Chrome/158.0.0.0 Safari/537.36";
        let win_ua = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 Chrome/158.0.0.0 Safari/537.36";

        assert!(is_mobile_gpu_renderer("ANGLE (Qualcomm, Adreno (TM) 610, OpenGL ES 3.2)", linux_desktop_ua));
        assert!(is_mobile_gpu_renderer("Adreno (TM) 740", linux_desktop_ua));
        assert!(is_mobile_gpu_renderer("ANGLE (ARM, Mali-G710, OpenGL ES 3.2)", linux_desktop_ua));
        assert!(is_mobile_gpu_renderer("ANGLE (ARM, Immortalis-G720, OpenGL ES 3.2)", linux_desktop_ua));
        assert!(is_mobile_gpu_renderer("PowerVR Rogue GE8320", linux_desktop_ua));
        assert!(is_mobile_gpu_renderer("ANGLE (Samsung, Samsung Xclipse 920, OpenGL ES 3.2)", linux_desktop_ua));

        assert!(!is_mobile_gpu_renderer(
            "ANGLE (Qualcomm, Qualcomm(R) Adreno(TM) X1-85 GPU (0x00000000) Direct3D11 vs_5_0 ps_5_0, D3D11)",
            win_ua,
        ));
        assert!(!is_mobile_gpu_renderer("ANGLE (AMD, AMD Radeon RX 9070, OpenGL 4.6)", linux_desktop_ua));
        assert!(!is_mobile_gpu_renderer("none", linux_desktop_ua));
        assert!(!is_mobile_gpu_renderer("webgl2", linux_desktop_ua));
    }

    #[test]
    fn powervr_gles_triggers_tight_bindings() {
        let pvr = GpuCaps {
            name: "ANGLE (Imagination Technologies, PowerVR Rogue GE8320, OpenGL ES 3.2)".into(),
            vendor: 0,
            backend: wgpu::Backend::Gl,
            device_type: wgpu::DeviceType::Other,
            limits: wgpu::Limits {
                max_sampled_textures_per_shader_stage: 16,
                ..wgpu::Limits::downlevel_webgl2_defaults()
            },
            features: wgpu::Features::empty(),
            downlevel: wgpu::DownlevelFlags::empty(),
            r8_storage: false,
            vram_bytes: None,
        };
        assert!(pvr.reduced_bindings());
        assert!(pvr.tight_bindings());

        let mali = GpuCaps {
            name: "ANGLE (ARM, Mali-G57 MC2, OpenGL ES 3.2)".into(),
            ..pvr.clone()
        };
        assert!(mali.reduced_bindings());
        assert!(!mali.tight_bindings());
    }

    #[test]
    fn depth_prepass_disabled_on_mali_and_gles() {
        let base = GpuCaps {
            name: "Mali-G52 MC2".into(),
            vendor: 0x13B5,
            backend: wgpu::Backend::Vulkan,
            device_type: wgpu::DeviceType::IntegratedGpu,
            limits: wgpu::Limits::default(),
            features: wgpu::Features::empty(),
            downlevel: wgpu::DownlevelFlags::all(),
            r8_storage: true,
            vram_bytes: None,
        };
        assert!(!base.use_depth_prepass());

        let gl_desktop = GpuCaps {
            name: "AMD Radeon RX 9070".into(),
            backend: wgpu::Backend::Gl,
            device_type: wgpu::DeviceType::DiscreteGpu,
            ..base.clone()
        };
        assert!(!gl_desktop.use_depth_prepass());

        let vk_desktop = GpuCaps {
            name: "AMD Radeon RX 9070".into(),
            backend: wgpu::Backend::Vulkan,
            device_type: wgpu::DeviceType::DiscreteGpu,
            ..base
        };
        assert!(vk_desktop.use_depth_prepass());
    }

    #[test]
    fn android_pipeline_cache_excludes_arm32_and_low_limit_drivers() {
        assert!(android_skip_pipeline_cache(32, 128));
        assert!(android_skip_pipeline_cache(32, 16));
        assert!(android_skip_pipeline_cache(64, 16));
        assert!(android_skip_pipeline_cache(64, 13));
        assert!(!android_skip_pipeline_cache(64, 24));
    }

    #[test]
    fn android_vram_budgets_scale_for_3gb_budget_vs_12gb_flagship() {
        const MIB: usize = 1024 * 1024;
        const GIB: u64 = 1024 * 1024 * 1024;

        let meminfo_3gb = "MemTotal:        2987652 kB\nMemFree:          412000 kB\n";
        let meminfo_12gb = "MemTotal:       11894272 kB\nMemFree:         4120000 kB\n";
        let ram_3gb = parse_meminfo_total_bytes(meminfo_3gb).expect("3 GB meminfo");
        let ram_12gb = parse_meminfo_total_bytes(meminfo_12gb).expect("12 GB meminfo");
        assert!(ram_3gb < 4 * GIB);
        assert!(ram_12gb > 6 * GIB);
        assert!(android_low_ram_for(32, Some(ram_12gb), false));
        assert!(android_low_ram_for(32, None, false));
        assert!(!android_low_ram_for(64, Some(ram_12gb), false));
        assert!(android_low_ram_for(64, Some(ram_12gb), true));
        assert!(android_low_ram_for(64, Some(ram_3gb), false));

        // 3 GB budget Android (e.g. Poco C71) -> (64 MiB, 32 MiB)
        assert_eq!(android_vram_budgets_for(Some(ram_3gb), false), (64 * MIB, 32 * MIB));
        // 4 GiB boundary -> (64 MiB, 32 MiB)
        assert_eq!(android_vram_budgets_for(Some(4 * GIB), false), (64 * MIB, 32 * MIB));
        // 6 GiB mid-range -> (128 MiB, 64 MiB)
        assert_eq!(android_vram_budgets_for(Some(6 * GIB), false), (128 * MIB, 64 * MIB));
        // 12 GB flagship -> (160 MiB, 96 MiB)
        assert_eq!(android_vram_budgets_for(Some(ram_12gb), false), (160 * MIB, 96 * MIB));
        // OS low_memory override forces budget tier even on 12 GB device
        assert_eq!(android_vram_budgets_for(Some(ram_12gb), true), (64 * MIB, 32 * MIB));
        // Unknown total RAM -> conservative middle ground (96 MiB, 48 MiB)
        assert_eq!(android_vram_budgets_for(None, false), (96 * MIB, 48 * MIB));
    }

    #[test]
    fn ios_vram_budgets_scale_for_2gb_3gb_and_leave_4gb_plus_unchanged() {
        const MIB: usize = 1024 * 1024;
        const MIB64: u64 = 1024 * 1024;

        // 2 GB iPhone 8 / iPad 6 (~1.95–2.0 GiB) -> (64 MiB, 32 MiB)
        assert_eq!(ios_vram_budgets_for(Some(1950 * MIB64), false), (64 * MIB, 32 * MIB));
        assert_eq!(ios_vram_budgets_for(Some(2048 * MIB64), false), (64 * MIB, 32 * MIB));
        // 3 GB iPhone 8 Plus / X / XR (~2.9–3.0 GiB) -> (96 MiB, 48 MiB)
        assert_eq!(ios_vram_budgets_for(Some(2900 * MIB64), false), (96 * MIB, 48 * MIB));
        assert_eq!(ios_vram_budgets_for(Some(3072 * MIB64), false), (96 * MIB, 48 * MIB));
        // 4 GB+ iPhone 11–17 (~3.8–8.0 GiB) -> unchanged (160 MiB, 96 MiB)
        assert_eq!(ios_vram_budgets_for(Some(3800 * MIB64), false), (160 * MIB, 96 * MIB));
        assert_eq!(ios_vram_budgets_for(Some(6144 * MIB64), false), (160 * MIB, 96 * MIB));
        // OS low_memory override forces budget tier even on 6 GB iPhone
        assert_eq!(ios_vram_budgets_for(Some(6144 * MIB64), true), (64 * MIB, 32 * MIB));
        // Unknown RAM -> unchanged standard iOS tier
        assert_eq!(ios_vram_budgets_for(None, false), (160 * MIB, 96 * MIB));
    }

    #[test]
    fn powervr_vulkan_preferred_over_gles_and_rogue_uses_tight_bindings() {
        use wgpu::{Backend as B, DeviceType as D};
        let pvr_vk = info("PowerVR Rogue GE8320", B::Vulkan, D::IntegratedGpu);
        let pvr_gl = info("PowerVR Rogue GE8320", B::Gl, D::IntegratedGpu);
        let dxt_vk = info("PowerVR DXT-48-1536", B::Vulkan, D::IntegratedGpu);
        let dxt_gl = info("PowerVR DXT-48-1536", B::Gl, D::IntegratedGpu);
        let sw = info("llvmpipe", B::Vulkan, D::Cpu);
        // Vulkan must always beat GLES, including on PowerVR (Android EGL
        // `create_window_surface` fails with BadSurface/BadAlloc on PowerVR).
        assert!(adapter_rank(&pvr_vk, false, None) < adapter_rank(&pvr_gl, false, None));
        assert!(adapter_rank(&dxt_vk, false, None) < adapter_rank(&dxt_gl, false, None));
        assert!(adapter_rank(&pvr_gl, false, None) < adapter_rank(&sw, false, None));
        assert!(is_powervr_gpu("PowerVR Rogue GE8320"));
        assert!(is_powervr_gpu("PowerVR B-Series BXM-8-256"));
        assert!(is_powervr_gpu("PowerVR BXM-8-256"));
        assert!(is_powervr_gpu("IMG BXM-8-256"));
        assert!(is_powervr_gpu("PowerVR DXT-48-1536"));
        assert!(is_powervr_gpu("Imagination GE8300"));
        assert!(!is_powervr_gpu("Mali-G57 MC2"));
        assert!(is_powervr_rogue_gpu("PowerVR Rogue GE8320"));
        assert!(is_powervr_rogue_gpu("Imagination GE8300"));
        assert!(!is_powervr_rogue_gpu("PowerVR B-Series BXM-8-256"));
        assert!(!is_powervr_rogue_gpu("PowerVR BXM-8-256"));
        assert!(!is_powervr_rogue_gpu("PowerVR DXT-48-1536"));
        assert!(is_powervr_legacy_vulkan_gpu("PowerVR Rogue GE8320"));
        assert!(is_powervr_legacy_vulkan_gpu("PowerVR B-Series BXM-8-256"));
        assert!(is_powervr_legacy_vulkan_gpu("PowerVR BXM-8-256"));
        assert!(is_powervr_legacy_vulkan_gpu("IMG BXM-8-256"));
        assert!(is_powervr_legacy_vulkan_gpu("PowerVR BXE-4-32"));
        assert!(!is_powervr_legacy_vulkan_gpu("PowerVR DXT-48-1536"));
        assert!(!is_powervr_legacy_vulkan_gpu("Mali-G57 MC2"));

        assert!(single_context_backend_for(B::Gl, "Mali-G57 MC2"));
        assert!(single_context_backend_for(B::Vulkan, "PowerVR Rogue GE8320"));
        assert!(single_context_backend_for(B::Vulkan, "PowerVR B-Series BXM-8-256"));
        assert!(!single_context_backend_for(B::Vulkan, "PowerVR DXT-48-1536"));
        assert!(!single_context_backend_for(B::Vulkan, "Mali-G57 MC2"));

        let bxm_vk = info("PowerVR B-Series BXM-8-256", B::Vulkan, D::IntegratedGpu);
        let bxm_gl = info("PowerVR B-Series BXM-8-256", B::Gl, D::IntegratedGpu);
        let vk_limits = wgpu::Limits {
            max_sampled_textures_per_shader_stage: 16,
            ..wgpu::Limits::downlevel_defaults()
        };
        assert!(skip_pipeline_cache(&pvr_vk, &vk_limits));
        assert!(skip_pipeline_cache(&bxm_vk, &wgpu::Limits::default()));
        assert!(skip_pipeline_cache(&dxt_vk, &wgpu::Limits::default()));
        assert!(!skip_pipeline_cache(&pvr_gl, &vk_limits));
        assert!(skip_timestamp_queries(&pvr_vk));
        assert!(skip_timestamp_queries(&bxm_vk));
        assert!(!skip_timestamp_queries(&bxm_gl));
        assert!(!skip_timestamp_queries(&dxt_vk));
        assert!(skip_depth_clip_control(&pvr_vk));
        assert!(skip_depth_clip_control(&bxm_vk));
        assert!(!skip_depth_clip_control(&bxm_gl));
        assert!(!skip_depth_clip_control(&dxt_vk));

        let pvr_vk_caps = GpuCaps {
            name: "PowerVR Rogue GE8320".into(),
            vendor: 0x1010,
            backend: wgpu::Backend::Vulkan,
            device_type: wgpu::DeviceType::IntegratedGpu,
            limits: vk_limits.clone(),
            features: wgpu::Features::empty(),
            downlevel: wgpu::DownlevelFlags::compliant(),
            r8_storage: false,
            vram_bytes: None,
        };
        assert!(pvr_vk_caps.tight_bindings());
        assert!(!pvr_vk_caps.use_mesh_pool());
        assert!(!pvr_vk_caps.use_world_gui_staging_belt());
        assert!(!pvr_vk_caps.use_depth_texture_copy());
        assert!(!pvr_vk_caps.use_sun_cache());
        assert!(!pvr_vk_caps.use_grass_shadows());

        let bxm_vk_caps = GpuCaps {
            name: "PowerVR BXM-8-256".into(),
            limits: wgpu::Limits {
                max_sampled_textures_per_shader_stage: 64,
                ..wgpu::Limits::default()
            },
            ..pvr_vk_caps.clone()
        };
        assert!(!bxm_vk_caps.tight_bindings());
        assert!(!bxm_vk_caps.use_mesh_pool());
        assert!(!bxm_vk_caps.use_world_gui_staging_belt());
        assert!(!bxm_vk_caps.use_depth_texture_copy());
        assert!(!bxm_vk_caps.use_sun_cache());
        assert!(!bxm_vk_caps.use_grass_shadows());

        let dxt_vk_caps = GpuCaps {
            name: "PowerVR DXT-48-1536".into(),
            limits: wgpu::Limits {
                max_sampled_textures_per_shader_stage: 64,
                ..wgpu::Limits::default()
            },
            ..pvr_vk_caps.clone()
        };
        assert!(!dxt_vk_caps.tight_bindings());
        assert!(dxt_vk_caps.use_mesh_pool());
        assert!(dxt_vk_caps.use_world_gui_staging_belt());
        assert!(dxt_vk_caps.use_depth_texture_copy());
        assert!(dxt_vk_caps.use_sun_cache());
        assert!(dxt_vk_caps.use_grass_shadows());

        let low_vk_caps = GpuCaps {
            name: "Mali-G52".into(),
            backend: wgpu::Backend::Vulkan,
            limits: vk_limits,
            ..pvr_vk_caps.clone()
        };
        assert!(low_vk_caps.tight_bindings());
        assert!(low_vk_caps.use_mesh_pool());
        assert!(low_vk_caps.use_world_gui_staging_belt());
        assert!(low_vk_caps.use_sun_cache());
        assert!(low_vk_caps.use_grass_shadows());

        let pvr_gl_caps = GpuCaps {
            backend: wgpu::Backend::Gl,
            ..pvr_vk_caps
        };
        assert!(pvr_gl_caps.use_mesh_pool());
        assert!(pvr_gl_caps.use_world_gui_staging_belt());
        assert!(!pvr_gl_caps.use_sun_cache());
        assert!(pvr_gl_caps.use_grass_shadows());
    }

    #[test]
    fn android_vulkan_blocklist_skips_legacy_adreno_5xx_only() {
        use wgpu::{Backend as B, DeviceType as D};
        assert_eq!(adreno_model_number("Adreno (TM) 504"), Some(504));
        assert_eq!(adreno_model_number("Adreno (TM) 505"), Some(505));
        assert_eq!(adreno_model_number("Adreno (TM) 506"), Some(506));
        assert_eq!(adreno_model_number("Adreno (TM) 509"), Some(509));
        assert_eq!(adreno_model_number("Adreno (TM) 540"), Some(540));
        assert_eq!(adreno_model_number("Adreno(TM) 430"), Some(430));
        assert_eq!(adreno_model_number("Adreno (TM) 610"), Some(610));
        assert_eq!(adreno_model_number("Adreno (TM) 642L"), Some(642));
        assert_eq!(adreno_model_number("Adreno (TM) 740"), Some(740));
        assert_eq!(adreno_model_number("Adreno (TM) 830"), Some(830));
        assert_eq!(adreno_model_number("Qualcomm(R) Adreno(TM) X1-85 GPU"), None);
        assert_eq!(adreno_model_number("Mali-G52 MC2"), None);

        for name in ["Adreno (TM) 504", "Adreno (TM) 505", "Adreno (TM) 506", "Adreno (TM) 509", "Adreno (TM) 540", "Adreno (TM) 430"] {
            let mut vk = info(name, B::Vulkan, D::IntegratedGpu);
            vk.driver = "Qualcomm Technologies Inc. Adreno Vulkan Driver".into();
            assert!(
                android_vulkan_blocklist_reason(&vk).is_some(),
                "{name} on Qualcomm Vulkan should fall back to GLES"
            );
            let gl = info(name, B::Gl, D::IntegratedGpu);
            assert!(
                android_vulkan_blocklist_reason(&gl).is_none(),
                "{name} on GLES must not be blocklisted"
            );
        }

        // Open-source Turnip/Mesa drivers are not affected by Qualcomm's qglinternal bug.
        let mut turnip = info("Turnip Adreno (TM) 530", B::Vulkan, D::IntegratedGpu);
        turnip.driver = "turnip".into();
        assert!(android_vulkan_blocklist_reason(&turnip).is_none());

        // Legacy Mali r28p0 and earlier Vulkan drivers (including Mali-G52 r27p0)
        // are blocklisted, while newer Mali releases (r32p0+) and GLES/PanVK stay allowed.
        assert_eq!(mali_driver_release("v1.r20p0-01rel0.5a1b26bb"), Some(20));
        assert_eq!(mali_driver_release("v1.r27p0-01eac0"), Some(27));
        assert_eq!(mali_driver_release("v1.r32p1-01eac0"), Some(32));
        assert_eq!(mali_driver_release("OpenGL ES 3.2"), None);
        let mut mali_old = info("Mali-G72 MP3", B::Vulkan, D::IntegratedGpu);
        mali_old.driver = "Mali-G72 MP3".into();
        mali_old.driver_info = "v1.r20p0-01rel0.5a1b26bb5d6f760a7fe004c7d2efd431".into();
        assert!(android_vulkan_blocklist_reason(&mali_old).is_some());
        let mut mali_r27 = info("Mali-G52", B::Vulkan, D::IntegratedGpu);
        mali_r27.driver = "Mali-G52".into();
        mali_r27.driver_info = "v1.r27p0-01eac0".into();
        assert!(android_vulkan_blocklist_reason(&mali_r27).is_some());
        let mut mali_new = info("Mali-G52 MC2", B::Vulkan, D::IntegratedGpu);
        mali_new.driver_info = "v1.r32p1-01eac0".into();
        assert!(android_vulkan_blocklist_reason(&mali_new).is_none());
        let mut mali_panvk = info("Mali-G52 (PanVK)", B::Vulkan, D::IntegratedGpu);
        mali_panvk.driver = "Mesa PanVK".into();
        mali_panvk.driver_info = "v1.r27p0-01eac0".into();
        assert!(android_vulkan_blocklist_reason(&mali_panvk).is_none());
        let mut mali_gl = info("Mali-G72 MP3", B::Gl, D::IntegratedGpu);
        mali_gl.driver_info = "OpenGL ES 3.2 v1.r20p0-01rel0".into();
        assert!(android_vulkan_blocklist_reason(&mali_gl).is_none());

        // Adreno 6xx/7xx/8xx, X-series, Mali, and PowerVR stay on Vulkan.
        for name in [
            "Adreno (TM) 610",
            "Adreno (TM) 642L",
            "Adreno (TM) 740",
            "Adreno (TM) 830",
            "Qualcomm(R) Adreno(TM) X1-85 GPU",
            "Mali-G52 MC2",
            "PowerVR DXT-48-1536",
        ] {
            let vk = info(name, B::Vulkan, D::IntegratedGpu);
            assert!(
                android_vulkan_blocklist_reason(&vk).is_none(),
                "{name} should remain on Vulkan"
            );
        }
    }

    #[test]
    fn safe_d2_array_layers_avoids_single_layer_and_cube_multiples_on_gl() {
        assert_eq!(safe_d2_array_layers_for(wgpu::Backend::Gl, 1, 256), 2);
        assert_eq!(safe_d2_array_layers_for(wgpu::Backend::Gl, 4, 256), 4);
        assert_eq!(safe_d2_array_layers_for(wgpu::Backend::Gl, 6, 256), 7);
        assert_eq!(safe_d2_array_layers_for(wgpu::Backend::Gl, 8, 256), 8);
        assert_eq!(safe_d2_array_layers_for(wgpu::Backend::Gl, 12, 256), 13);
        assert_eq!(safe_d2_array_layers_for(wgpu::Backend::Gl, 16, 256), 16);
        assert_eq!(safe_d2_array_layers_for(wgpu::Backend::Gl, 18, 256), 19);
        assert_eq!(safe_d2_array_layers_for(wgpu::Backend::Gl, 24, 256), 25);
        assert_eq!(safe_d2_array_layers_for(wgpu::Backend::Gl, 48, 256), 49);
        assert_eq!(safe_d2_array_layers_for(wgpu::Backend::Gl, 256, 256), 256);
        assert_eq!(safe_d2_array_layers_for(wgpu::Backend::Gl, 24, 24), 24);
        assert_eq!(safe_d2_array_layers_for(wgpu::Backend::Vulkan, 1, 2048), 1);
        assert_eq!(safe_d2_array_layers_for(wgpu::Backend::Vulkan, 24, 2048), 24);
    }
}
