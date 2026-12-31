//! Frame-time driven viewport quality: Studio's automatic graphics level as
//! observed on Windows, mapped to this renderer's passes.

const MAX_LEVEL: u8 = 21;
const START_LEVEL: u8 = 5;
const HISTORY: usize = 32;
// The Windows stepped profile is 34 ms through level 13, then
// ramps to the 19 ms endpoint at level 16.
const TARGET_MS: [f32; 21] = [
    34., 34., 34., 34., 34., 34., 34., 34., 34., 34., 34., 34., 34., 29., 24., 19., 19., 19., 19.,
    19., 19.,
];
const DRAW_DISTANCE: [f32; 21] = [
    500., 800., 1200., 1600., 1600., 1600., 1600., 1600., 1600., 1600., 1600., 1600., 2200., 3000.,
    4000., 6000., 10000., 100000., 100000., 100000., 100000.,
];
const SPRITE_QUALITY: [u8; 21] = [
    0, 0, 0, 0, 0, 0, 1, 2, 3, 3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Profile(u8);

impl Profile {
    /// The profile of quality level `level` (1..=21).
    pub fn at(level: u8) -> Self {
        Self(level.clamp(1, MAX_LEVEL))
    }
    pub fn level(self) -> u8 {
        self.0
    }
    pub fn distance(self) -> f32 {
        DRAW_DISTANCE[usize::from(self.0 - 1)]
    }
    /// Small-part screen-size cull radius in viewport pixels.
    /// Studio 0.748: `max(0.05, low + (high - low) * min(level / 21, 1)) / 1080`
    /// where `0.05` is the floor clamp, `1.0` is the
    /// high-level pixel cutoff, and `low = 8.0` is the desktop profile override
    /// (`4.0` built-in default).
    pub fn lod_radius_pixels(self, height: u32) -> f32 {
        let cutoff = (8.0 + (1.0 - 8.0) * f32::from(self.0) / f32::from(MAX_LEVEL)).max(0.05);
        0.5 * cutoff * height as f32 / 1080.0
    }
    /// Small-caster cull radius in shadow-map texels: a caster whose
    /// bounding radius covers fewer texels of a sun cascade's tile is not
    /// drawn into it. [verified: Studio 0.748
    /// `FrameRateManager::getCullPixelsOverTargetHeightShadowMap(chart)` =
    /// `max(0.05, 8 + (2 - 8) * level / 21) / chart`, built-in
    /// CullPixelsShadowMapLow 8 and High 2, called with the cascade's
    /// atlas chart size by `ShadowCascadeDispatchView::reset`]; halved
    /// into a radius as lod_radius_pixels does (an estimate, as there).
    pub fn shadow_cull_texels(self) -> f32 {
        0.5 * (8.0 + (2.0 - 8.0) * f32::from(self.0) / f32::from(MAX_LEVEL)).max(0.05)
    }
    pub fn detail(self) -> f32 {
        match self.0 {
            1..=6 => 0.0,
            7..=14 => 1.0,
            _ => 2.0,
        }
    }
    /// How far away, in studs, sky reflections fade out (0 = no reflections).
    /// PrioritizeLightingQuality keeps them further out at the same level.
    pub fn reflection_reach(self, prioritize_lighting: bool) -> f32 {
        rustudio_core::mech::ENV_SPEC_REACH[usize::from(prioritize_lighting)][usize::from(self.0 - 1)]
    }
    pub fn samples(self) -> u32 {
        match self.0 {
            1..=16 => 1,
            17 => 2,
            _ => 4,
        }
    }
    pub fn ssao(self) -> bool {
        self.0 >= 20
    }
    pub fn shadow_tile_divisor(self) -> u32 {
        #[cfg(target_arch = "wasm32")]
        {
            return match self.0 {
                1..=3 => 0,
                4..=13 => 2,
                _ => 1,
            };
        }
        #[cfg(not(target_arch = "wasm32"))]
        match self.0 {
            1..=3 => 0,
            4..=5 => 4,
            6..=13 => 2,
            _ => 1,
        }
    }
    pub fn grass(self) -> usize {
        // (weak-GPU mode: off below level 4, where sun shadows start)
        if self.0 <= 3 && rustudio_core::rustudio_settings::weak_gpu() {
            2
        } else if cfg!(target_arch = "wasm32") {
            // Keep grass density constant across automatic levels on wasm32 so
            // stepping across L6 <-> L7 never tears down and rebuilds every
            // grass chunk on the main thread (which caused ~10s oscillation
            // spikes and visible grass popping on terrain places like Castle).
            if rustudio_core::rustudio_settings::mobile_ui() { 1 } else { 0 }
        } else if self.0 <= 6 {
            1
        } else {
            0
        }
    }
    pub fn bloom(self) -> bool {
        self.0 >= 6
    }
    /// Studio post-FX quality tier:
    /// L1..7 = 0, L8..11 = 1, L12..15 = 2, L16..21 = 3.
    pub fn post_fx_tier(self) -> u8 {
        match self.0 {
            1..=7 => 0,
            8..=11 => 1,
            12..=15 => 2,
            _ => 3,
        }
    }
    pub fn clouds(self) -> bool {
        self.0 >= Self::clouds_min_level(cfg!(any(target_os = "ios", target_os = "android")))
    }

    /// Minimum quality level at which volumetric `Terrain.Clouds` render.
    /// Desktop matches Studio (`> 10`, i.e. L11+). Native mobile caps
    /// Automatic quality at L10 (`max_auto_level`), so mobile enables clouds
    /// from L7+ while keeping struggling/low-end devices at L1..6 cloud-free.
    fn clouds_min_level(mobile_native: bool) -> u8 {
        if mobile_native { 7 } else { 11 }
    }
    pub fn depth_of_field(self) -> bool {
        self.post_fx_tier() >= 3
    }
    pub fn sun_rays(self) -> bool {
        self.post_fx_tier() >= 3
    }
    pub fn particle_budget(self) -> usize {
        let sprite = usize::from(SPRITE_QUALITY[usize::from(self.0 - 1)]);
        rustudio_core::mech::FX_PARTICLES_MAX * (sprite + 3) / 20
    }
    /// Maximum summed viewport-clipped particle quad area per frame (`1.0` =
    /// one full screen of blended fragment overdraw). Prevents fill-rate
    /// collapse when the camera moves inside or very close to dense particle
    /// clouds (e.g. stacked `Fire` or high-rate `ParticleEmitter` balls)
    /// while leaving normal scenes untouched.
    pub fn particle_overdraw_budget(self) -> f32 {
        let t = f32::from(SPRITE_QUALITY[usize::from(self.0 - 1)]) / 17.0;
        if cfg!(any(target_os = "ios", target_os = "android"))
            || (cfg!(target_arch = "wasm32") && rustudio_core::rustudio_settings::mobile_ui())
        {
            20.0 + 60.0 * t
        } else if rustudio_core::rustudio_settings::weak_gpu() {
            20.0 + 60.0 * t
        } else {
            20.0 + 100.0 * t
        }
    }
}

/// Particle screen-area overdraw budget when manual quality mode is active
/// (`FrameIn::quality == None`).
pub fn default_particle_overdraw_budget() -> f32 {
    if cfg!(any(target_os = "ios", target_os = "android"))
        || (cfg!(target_arch = "wasm32") && rustudio_core::rustudio_settings::mobile_ui())
    {
        96.0
    } else if rustudio_core::rustudio_settings::weak_gpu() {
        96.0
    } else {
        128.0
    }
}

struct History {
    data: [f32; HISTORY],
    count: usize,
    next: usize,
}

impl Default for History {
    fn default() -> Self {
        Self {
            data: [0.0; HISTORY],
            count: 0,
            next: 0,
        }
    }
}

impl History {
    fn push(&mut self, value: f32) {
        self.data[self.next] = value;
        self.next = (self.next + 1) % HISTORY;
        self.count = (self.count + 1).min(HISTORY);
    }

    fn mean(&self) -> f32 {
        self.data[..self.count].iter().sum::<f32>() / self.count as f32
    }

    fn variance(&self) -> f32 {
        let average = self.mean();
        self.data[..self.count]
            .iter()
            .map(|value| (value - average).powi(2))
            .sum::<f32>()
            / self.count.saturating_sub(1).max(1) as f32
    }
}

pub struct Automatic {
    level: u8,
    times: History,
    averages: History,
    render_times: History,
    up_delay: u16,
    down_delay: u16,
    over_budget: u8,
    backoff: u16,
    last_up: bool,
    step_hill: [f32; 21],
    gpu_key: Option<String>,
    /// The open place (`enter_place`): its document and the key its level is saved under.
    place: Option<(u64, Option<String>)>,
}

const AUTO_QUALITY_KEY: &str = "auto_quality_level";
/// Places whose learned level is kept, most recent first.
const SAVED_PLACES: usize = 24;

/// The levels learned on `gpu`, a place key each, most recent first.
fn saved_places(gpu: &str) -> Vec<(String, u8)> {
    let Some(saved) = rustudio_core::rustudio_settings::saved_value(AUTO_QUALITY_KEY) else {
        return Vec::new();
    };
    if saved.get("gpu").and_then(|v| v.as_str()) != Some(gpu) {
        return Vec::new();
    }
    let places = saved.get("places").and_then(|v| v.as_array()).map(Vec::as_slice).unwrap_or_default();
    places
        .iter()
        .filter_map(|p| {
            let level = u8::try_from(p.get(1)?.as_u64()?).ok().filter(|l| (1..=MAX_LEVEL).contains(l))?;
            Some((p.get(0)?.as_str()?.to_owned(), level))
        })
        .collect()
}

/// Maximum automatic / Play-slider quality level for the current platform:
/// - Mobile web (`wasm32` + `mobile_ui`): L3 by default so iOS Safari stays
///   under its per-tab Jetsam memory limit (explicit Manual mode is still honored).
/// - Desktop web (`wasm32` + `!mobile_ui`): L15 (reaches `detail() == 2.0` for
///   full PBR and Realistic per-pixel local lights while staying below
///   DoF/SunRays [L16], MSAA [L17/18], and SSAO [L20] so Automatic never
///   oscillates into target reallocations or shader recompiles).
/// - Native iOS/Android: L15 on normal-RAM devices (full PBR and Realistic
///   lighting, 1× MSAA, no DoF/SunRays/SSAO); L10 on ultra-low-RAM iOS
///   (<= 2.5 GB) and low-RAM Android (<= 4 GB / 32-bit).
/// - Native desktop: L21.
pub fn max_auto_level() -> u8 {
    let base = max_auto_level_for(
        cfg!(target_arch = "wasm32"),
        cfg!(any(target_os = "ios", target_os = "android")),
        rustudio_core::rustudio_settings::mobile_ui(),
        if cfg!(target_os = "ios") {
            rustudio_core::platform::ios_is_ultra_low_ram()
        } else if cfg!(target_os = "android") {
            crate::gpu_caps::android_is_low_ram()
        } else {
            false
        },
    );
    apply_thermal_cap(base, rustudio_core::thermal::pressure())
}

/// Applies the proactive thermal quality ceiling to a platform's automatic
/// quality cap. `ThermalPressure::Nominal` leaves `base_cap` untouched.
pub fn apply_thermal_cap(
    base_cap: u8,
    pressure: rustudio_core::thermal::ThermalPressure,
) -> u8 {
    base_cap.min(pressure.quality_cap()).clamp(1, MAX_LEVEL)
}

pub fn max_auto_level_for(
    is_wasm: bool,
    is_mobile_native: bool,
    mobile_ui: bool,
    mobile_low_ram: bool,
) -> u8 {
    if is_wasm {
        if mobile_ui { 3 } else { 15 }
    } else if is_mobile_native {
        if mobile_low_ram { 10 } else { 15 }
    } else {
        MAX_LEVEL
    }
}

/// `RenderSettings.FrameRateManager` (`Enum.FramerateManagerMode`) values.
pub const FRM_AUTOMATIC: u32 = 0;
pub const FRM_ON: u32 = 1;
pub const FRM_OFF: u32 = 2;

/// `RenderSettings.EditQualityLevel` (`Enum.QualityLevel`) sentinel values.
pub const QUALITY_LEVEL_AUTOMATIC: u32 = 0;
pub const QUALITY_LEVEL_MAX: u32 = MAX_LEVEL as u32;

/// Resolved viewport quality choice for a single frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QualitySelection {
    /// Profile passed to the renderer (`None` = Manual mode honoring rustudio's
    /// individual Performance settings).
    pub profile: Option<Profile>,
    /// True when the automatic FRM ladder should observe this frame's timing
    /// and adjust its level.
    pub observe_auto: bool,
    /// Upper quality level ceiling for the automatic FRM ladder.
    pub auto_cap: u8,
}

/// Resolves the active Edit-mode viewport quality from Studio Settings
/// (`RenderSettings.EditQualityLevel`, `FrameRateManager`, `AutoFRMLevel`),
/// rustudio's Performance quality mode (`automatic` vs `manual`), the current
/// FRM ladder level, and the platform automatic ceiling.
///
/// - Explicit `EditQualityLevel` `1..=20` (`Level 01`..`Level 20`) is strictly
///   honored: pinned fixed when `FrameRateManager` is `Automatic` or `Off`, or
///   used as the FRM ceiling when `FrameRateManager` is explicitly `On`.
/// - `EditQualityLevel == Automatic (0)` runs Automatic FRM unless
///   `FrameRateManager == Off`, in which case Manual mode is used.
/// - `EditQualityLevel == Level 21` (the Studio schema default) defers to
///   `FrameRateManager` (`Off` -> Manual, `On` -> Automatic FRM,
///   `Automatic` -> rustudio's Performance quality setting).
pub fn resolve_editor_quality(
    edit_quality_level: u32,
    frame_rate_manager: u32,
    auto_frm_level: u8,
    rustudio_quality_automatic: bool,
    auto_level: u8,
    platform_auto_cap: u8,
) -> QualitySelection {
    let base_cap = platform_auto_cap.clamp(1, MAX_LEVEL).min(auto_frm_level.clamp(1, MAX_LEVEL));
    match edit_quality_level {
        // Explicit fixed Editor Quality Level (Level 01 .. Level 20).
        1..=20 => {
            let level = edit_quality_level as u8;
            if frame_rate_manager == FRM_ON {
                let cap = base_cap.min(level);
                QualitySelection {
                    profile: Some(Profile::at(auto_level.min(cap))),
                    observe_auto: true,
                    auto_cap: cap,
                }
            } else {
                QualitySelection {
                    profile: Some(Profile::at(level)),
                    observe_auto: false,
                    auto_cap: level,
                }
            }
        }
        // Explicit Automatic Editor Quality Level.
        QUALITY_LEVEL_AUTOMATIC => {
            if frame_rate_manager == FRM_OFF {
                QualitySelection {
                    profile: None,
                    observe_auto: false,
                    auto_cap: base_cap,
                }
            } else {
                QualitySelection {
                    profile: Some(Profile::at(auto_level.min(base_cap))),
                    observe_auto: true,
                    auto_cap: base_cap,
                }
            }
        }
        // Level 21 (the Studio schema default when untouched).
        _ => match frame_rate_manager {
            FRM_OFF => QualitySelection {
                profile: None,
                observe_auto: false,
                auto_cap: base_cap,
            },
            FRM_ON => QualitySelection {
                profile: Some(Profile::at(auto_level.min(base_cap))),
                observe_auto: true,
                auto_cap: base_cap,
            },
            _ => {
                if rustudio_quality_automatic {
                    QualitySelection {
                        profile: Some(Profile::at(auto_level.min(base_cap))),
                        observe_auto: true,
                        auto_cap: base_cap,
                    }
                } else {
                    QualitySelection {
                        profile: None,
                        observe_auto: false,
                        auto_cap: base_cap,
                    }
                }
            }
        },
    }
}

/// Resolves Play-mode viewport quality from `UserGameSettings.SavedQualityLevel`,
/// `RenderSettings.FrameRateManager`, `AutoFRMLevel`, rustudio's Performance
/// quality mode, and the platform automatic ceiling.
pub fn resolve_play_quality(
    saved_quality: Option<u8>,
    frame_rate_manager: u32,
    auto_frm_level: u8,
    rustudio_quality_automatic: bool,
    auto_level: u8,
    platform_auto_cap: u8,
) -> QualitySelection {
    let base_cap = platform_auto_cap.clamp(1, MAX_LEVEL).min(auto_frm_level.clamp(1, MAX_LEVEL));
    if let Some(level) = saved_quality {
        return match level {
            0 => QualitySelection {
                profile: Some(Profile::at(auto_level.min(base_cap))),
                observe_auto: true,
                auto_cap: base_cap,
            },
            1..=9 => QualitySelection {
                profile: cap_profile(Some(Profile::at(level * 2)), platform_auto_cap),
                observe_auto: false,
                auto_cap: base_cap,
            },
            _ => QualitySelection {
                profile: cap_profile(Some(Profile::at(MAX_LEVEL)), platform_auto_cap),
                observe_auto: false,
                auto_cap: base_cap,
            },
        };
    }
    match frame_rate_manager {
        FRM_OFF => QualitySelection {
            profile: None,
            observe_auto: false,
            auto_cap: base_cap,
        },
        FRM_ON => QualitySelection {
            profile: Some(Profile::at(auto_level.min(base_cap))),
            observe_auto: true,
            auto_cap: base_cap,
        },
        _ if rustudio_quality_automatic => QualitySelection {
            profile: Some(Profile::at(auto_level.min(base_cap))),
            observe_auto: true,
            auto_cap: base_cap,
        },
        _ => QualitySelection {
            profile: None,
            observe_auto: false,
            auto_cap: base_cap,
        },
    }
}

/// Computes the render-time sample fed to [`Automatic::observe`].
///
/// On mobile TBDR GPUs (e.g. Mali Vulkan), encoder timestamp queries can
/// severely under-report tiled fragment/present stalls while wall frame time
/// sits at 65 ms (15 FPS) with only 5 ms of CPU work. When wall frame time
/// exceeds the frame budget and non-render CPU work does not explain the stall,
/// the unaccounted GPU/present wait (`frame_ms - non_render_cpu`) is included
/// so the FRM ladder steps down instead of staying locked at a high level.
pub fn effective_render_ms(
    frame_ms: f32,
    gpu_ms: Option<f32>,
    render_cpu_ms: f32,
    total_cpu_ms: Option<f32>,
    is_mobile: bool,
) -> Option<f32> {
    let base = gpu_ms.map(|gpu| gpu.max(render_cpu_ms));
    let Some(total_cpu) = total_cpu_ms.filter(|v| v.is_finite() && *v >= 0.0) else {
        return base;
    };
    let budget_ms = if is_mobile { 22.0 } else { 36.0 };
    if frame_ms <= budget_ms {
        return base;
    }
    let non_render_cpu = (total_cpu - render_cpu_ms).max(0.0);
    let implied_render_ms = (frame_ms - non_render_cpu).max(render_cpu_ms);
    if implied_render_ms > budget_ms {
        Some(base.unwrap_or(0.0).max(implied_render_ms))
    } else {
        base.or(Some(implied_render_ms))
    }
}

/// Applies the platform ceiling to an Automatic / Play-slider `Profile`.
/// `None` (explicit Manual quality mode) is preserved so the user's Manual
/// settings (`detail`, `shadows`, `bloom`, `grass`, `ssao`) are honored.
pub fn cap_profile(profile: Option<Profile>, cap: u8) -> Option<Profile> {
    profile.map(|p| Profile::at(p.level().min(cap)))
}

/// Shading detail value (`0.0` low, `1.0` medium, `2.0` high) for Manual mode.
pub fn manual_detail_value() -> f32 {
    match rustudio_core::rustudio_settings::performance_value("detail") {
        "low" => 0.0,
        "medium" => 1.0,
        _ => 2.0,
    }
}

/// Whether the renderer should use its low-detail fast paths (`opaque_low`,
/// `decal_low`, `terrain_low`, `grass_low`, and voxel-grid local lights
/// instead of per-pixel local lights + light-occlusion uploads).
///
/// - Automatic / Play slider (`Some(profile)`): any level with `detail() < 2.0`
///   (L1..=L14).
/// - Manual mode (`None`): always at Low detail (`< 0.5`), and also at Medium
///   detail (`< 1.5`) on mobile or weak GPUs so Manual Low/Med never falls back
///   to the desktop PBR uber-shader on entry-level mobile GPUs.
pub fn use_low_detail_path(quality: Option<Profile>, detail: f32) -> bool {
    let weak_or_mobile = cfg!(any(target_os = "ios", target_os = "android"))
        || rustudio_core::rustudio_settings::weak_gpu();
    use_low_detail_path_for(quality, detail, weak_or_mobile)
}

pub fn use_low_detail_path_for(quality: Option<Profile>, detail: f32, weak_or_mobile: bool) -> bool {
    match quality {
        Some(profile) => profile.detail() < 2.0,
        None => detail < 0.5 || (weak_or_mobile && detail < 1.5),
    }
}

/// Weak-GPU mode's first level: the lowest, with HBAO, sun and light
/// shadows, clouds, depth of field, bloom and the scene probe off, and
/// (weak GPUs only) no grass, so the first frames stay far below a Windows
/// TDR (2 s) on an HD 4600 or WARP. Automatic raises it as frame times allow.
const WEAK_START_LEVEL: u8 = 1;

impl Default for Automatic {
    fn default() -> Self {
        Self {
            level: if rustudio_core::rustudio_settings::weak_gpu() { WEAK_START_LEVEL } else { START_LEVEL },
            times: History::default(),
            averages: History::default(),
            render_times: History::default(),
            up_delay: 100,
            down_delay: 100,
            over_budget: 0,
            backoff: 1,
            last_up: false,
            step_hill: [1.0; 21],
            gpu_key: None,
            place: None,
        }
    }
}

impl Automatic {
    /// Creates an automatic quality ladder keyed to `gpu_name`, restoring the
    /// last settled level for that GPU if saved in `rustudio_settings`.
    /// In weak-GPU mode, startup begins at `WEAK_START_LEVEL` (level 1) so
    /// weak/mobile GPUs do not boot straight into a previously saved high level
    /// from an empty or lighter scene (per-place learned levels in `enter_place`
    /// still apply when reopening a known place).
    pub fn for_gpu(gpu_name: &str) -> Self {
        Self::for_gpu_with(gpu_name, rustudio_core::rustudio_settings::weak_gpu(), max_auto_level())
    }

    fn for_gpu_with(gpu_name: &str, is_weak_gpu: bool, max_level: u8) -> Self {
        let mut me = Self {
            level: if is_weak_gpu { WEAK_START_LEVEL } else { START_LEVEL },
            ..Self::default()
        };
        if gpu_name.is_empty() {
            return me;
        }
        if !is_weak_gpu {
            if let Some(saved) = rustudio_core::rustudio_settings::saved_value(AUTO_QUALITY_KEY) {
                let saved_gpu = saved.get("gpu").and_then(|v| v.as_str());
                let saved_level = saved.get("level").and_then(|v| v.as_u64()).and_then(|v| u8::try_from(v).ok());
                if saved_gpu == Some(gpu_name) {
                    if let Some(level) = saved_level.filter(|l| (1..=MAX_LEVEL).contains(l)) {
                        me.level = level.clamp(1, max_level);
                    }
                }
            }
        }
        me.gpu_key = Some(gpu_name.to_owned());
        me
    }

    /// Tells the ladder which place is open (`key`: its Roblox place id or
    /// file path, None for an unsaved one; asked only when `doc` changes).
    /// A place seen before starts at the level learned on it instead of the
    /// last place's: a heavy place opened after a light one began at the
    /// light one's level, and spent its first seconds far over budget.
    pub fn enter_place(&mut self, doc: u64, key: impl FnOnce() -> Option<String>) {
        if self.place.as_ref().is_some_and(|(d, _)| *d == doc) {
            return;
        }
        let key = key();
        let learned = self.gpu_key.as_deref().zip(key.as_deref()).and_then(|(gpu, key)| {
            saved_places(gpu).into_iter().find(|(k, _)| k == key).map(|(_, level)| level)
        });
        self.place = Some((doc, key));
        if let Some(level) = learned {
            self.level = level.clamp(1, max_auto_level());
            self.times = History::default();
            self.averages = History::default();
            self.render_times = History::default();
            self.over_budget = 0;
        }
    }

    pub fn profile(&self) -> Profile {
        static FIXED: std::sync::OnceLock<Option<u8>> = std::sync::OnceLock::new();
        let fixed = FIXED.get_or_init(|| {
            std::env::var("RUSTUDIO_AUTO_QUALITY_LEVEL")
                .ok()?
                .parse::<u8>()
                .ok()
                .filter(|level| (1..=MAX_LEVEL).contains(level))
        });
        Profile(fixed.unwrap_or(self.level))
    }

    /// Feed the interval between consecutive rendered frames in milliseconds.
    /// An edit viewport can sleep until input arrives, so idle gaps must not
    /// become render-pressure samples.
    pub fn observe(&mut self, ms: f32, render_ms: Option<f32>) {
        self.observe_for(
            ms,
            render_ms,
            cfg!(any(target_os = "ios", target_os = "android")),
            max_auto_level(),
        );
    }

    /// Same as [`observe`], enforcing an explicit upper level ceiling
    /// (e.g. `max_auto_level().min(AutoFRMLevel)`).
    pub fn observe_with_cap(&mut self, ms: f32, render_ms: Option<f32>, max_level: u8) {
        self.observe_for(
            ms,
            render_ms,
            cfg!(any(target_os = "ios", target_os = "android")),
            max_level,
        );
    }

    pub(crate) fn observe_for(
        &mut self,
        ms: f32,
        render_ms: Option<f32>,
        is_mobile: bool,
        max_level: u8,
    ) {
        let max_level = max_level.clamp(1, MAX_LEVEL);
        if self.level > max_level {
            self.level = max_level;
            self.times = History::default();
            self.averages = History::default();
            self.render_times = History::default();
            self.over_budget = 0;
        }
        if !ms.is_finite() || !(0.1..=500.0).contains(&ms) {
            self.times = History::default();
            self.averages = History::default();
            self.render_times = History::default();
            self.over_budget = 0;
            return;
        }
        self.times.push(ms);
        self.render_times.push(render_ms.unwrap_or(ms));
        self.up_delay = self.up_delay.saturating_sub(1);
        self.down_delay = self.down_delay.saturating_sub(1);

        let average = self.times.mean();
        self.averages.push(average);
        let row = usize::from(self.level - 1);
        let target_ms = if is_mobile {
            TARGET_MS[row].min(20.0)
        } else {
            TARGET_MS[row]
        };
        let next_target_ms = if is_mobile {
            TARGET_MS[(row + 1).min(MAX_LEVEL as usize - 1)].min(20.0)
        } else {
            TARGET_MS[(row + 1).min(MAX_LEVEL as usize - 1)]
        };
        let render_average = self.render_times.mean();
        // Rendering is the cause when it is most of the frame, or when it
        // alone is over the level's budget: a 136 ms frame with 56 ms of
        // GPU scene (the rest loading) stayed at level 17 as "not render".
        let render_bound = render_average > average * 0.625 || render_average > target_ms;
        let fast_drop_ms = if is_mobile { 38.0 } else { 60.0 };
        if self.level > 1 && average > fast_drop_ms && render_bound {
            self.over_budget = self.over_budget.saturating_add(1);
            if self.over_budget == 5 {
                // Far over budget, a level at a time took a minute of 150 ms
                // frames to reach one that draws: several levels go at once.
                let levels = ((render_average / target_ms).round() as u8).saturating_sub(1).clamp(1, 4);
                self.step_for(false, true, levels, is_mobile);
                return;
            }
        } else {
            self.over_budget = 0;
        }
        if self.times.count < HISTORY
            || (self.down_delay != 0 && self.up_delay != 0)
            || self.averages.variance() > 5.0
        {
            return;
        }
        if self.down_delay == 0
            && self.level > 1
            && average > target_ms + 2.0
            && render_bound
        {
            self.step_for(false, false, 1, is_mobile);
        } else if self.up_delay == 0
            && self.level < max_level
            // Never climb quality when total wall frame time is already over
            // budget (e.g. mobile TBDR GPU/swapchain stalls where scene
            // timestamps under-report GPU work while running at 15 FPS).
            && average <= next_target_ms
            // Floor under a 60 Hz refresh (17.5 ms already misses vsync), and the hill is
            // taken after it: flooring after the hill undid it and a level bounced forever.
            && render_average < (next_target_ms * 0.8).max(14.5) - self.step_hill[row + 1]
        {
            self.step_for(true, false, 1, is_mobile);
        }
    }

    #[cfg(test)]
    fn step(&mut self, up: bool, fast: bool, levels: u8) {
        self.step_for(up, fast, levels, cfg!(any(target_os = "ios", target_os = "android")));
    }

    fn step_for(&mut self, up: bool, fast: bool, levels: u8, is_mobile: bool) {
        let previous = self.level;
        let next = if up { self.level + 1 } else { self.level.saturating_sub(levels).max(1) };
        if std::env::var_os("RUSTUDIO_QUALITY_TRACE").is_some() {
            eprintln!(
                "render quality {} -> {next} (frame {:.2} ms, render {:.2} ms, fast={fast})",
                self.level, self.times.mean(), self.render_times.mean(),
            );
        }
        self.level = next;
        self.times = History::default();
        self.averages = History::default();
        self.render_times = History::default();
        self.over_budget = 0;
        self.down_delay = if is_mobile { 30 } else { 100 };
        self.up_delay = if up { 150 } else { 150 * self.backoff };
        if self.level > 1 {
            if up == self.last_up || self.backoff >= 10 {
                self.backoff = self.backoff.saturating_sub(1).max(1);
            } else {
                if !up {
                    let hill = &mut self.step_hill[usize::from(previous - 1)];
                    *hill = (*hill + if fast { 0.5 } else { 1.0 }).min(8.0);
                }
                self.backoff += 1;
            }
        }
        self.last_up = up;
        if self.level != previous {
            if let Some(gpu) = self.gpu_key.as_deref() {
                let mut places = saved_places(gpu);
                if let Some((_, Some(key))) = &self.place {
                    places.retain(|(k, _)| k != key);
                    places.insert(0, (key.clone(), self.level));
                    places.truncate(SAVED_PLACES);
                }
                rustudio_core::rustudio_settings::set(
                    AUTO_QUALITY_KEY,
                    Some(serde_json::json!({ "gpu": gpu, "level": self.level, "places": places })),
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fast_backoff_and_slow_recovery() {
        let mut automatic = Automatic::default();
        for _ in 0..5 {
            automatic.observe(80.0, None);
        }
        assert_eq!(automatic.level, START_LEVEL - 1);
        for _ in 0..149 {
            automatic.observe(16.0, None);
        }
        assert_eq!(automatic.level, START_LEVEL - 1);
        automatic.observe(16.0, None);
        assert_eq!(automatic.level, START_LEVEL);
    }

    #[test]
    fn non_render_work_does_not_trigger_a_normal_downshift() {
        let mut automatic = Automatic::default();
        for _ in 0..100 {
            automatic.observe(50.0, Some(12.0));
        }
        assert_ne!(automatic.level, START_LEVEL - 1);
    }

    #[test]
    fn sustained_non_render_work_does_not_trigger_fast_backoff() {
        let mut automatic = Automatic::default();
        for _ in 0..32 {
            automatic.observe(90.0, Some(14.0));
        }
        assert_eq!(automatic.level, START_LEVEL);
    }

    #[test]
    fn top_levels_do_not_climb_past_a_60hz_frame() {
        // Measured on a Radeon 780M at 2240x1400: L20 renders in 17.47 ms.
        let mut automatic = Automatic { level: 20, up_delay: 0, down_delay: 100, ..Automatic::default() };
        for _ in 0..HISTORY * 4 {
            automatic.observe(19.8, Some(17.47));
        }
        assert_eq!(automatic.level, 20);
        for _ in 0..HISTORY {
            automatic.observe(16.7, Some(12.0));
        }
        assert_eq!(automatic.level, 21);
    }

    #[test]
    fn a_bouncing_level_settles() {
        // Measured: L14 renders in 14.3 ms, L15 in 22 ms; it bounced 14 <-> 15 for minutes.
        let mut automatic = Automatic { level: 14, up_delay: 0, ..Automatic::default() };
        let mut ups = 0;
        for _ in 0..20_000 {
            let before = automatic.level;
            if automatic.level >= 15 {
                automatic.observe(26.5, Some(22.0));
            } else {
                automatic.observe(20.5, Some(14.3));
            }
            ups += usize::from(automatic.level > before);
        }
        assert_eq!(automatic.level, 14);
        assert!(ups <= 8, "climbed {ups} times");
    }

    #[test]
    fn a_long_idle_gap_does_not_lower_quality() {
        let mut automatic = Automatic::default();
        for _ in 0..200 {
            automatic.observe(1000.0, None);
        }
        assert_eq!(automatic.level, START_LEVEL);
    }

    #[test]
    fn lower_levels_reduce_draw_distance_and_optional_passes() {
        assert_eq!(Profile(1).distance(), 500.0);
        assert!(!Profile(1).ssao());
        assert!(!Profile(1).clouds());
        assert_eq!(Profile::clouds_min_level(false), 11);
        assert_eq!(Profile::clouds_min_level(true), 7);
        assert!(Profile::clouds_min_level(true) <= 10, "mobile auto quality cap must allow clouds");
        assert_eq!(Profile(21).distance(), 100000.0);
        assert!(Profile(21).ssao());
        assert_eq!(
            Profile(21).particle_budget(),
            rustudio_core::mech::FX_PARTICLES_MAX
        );
    }

    #[test]
    fn platform_auto_caps_allow_realistic_lighting_and_preserve_manual_mode() {
        // Explicit Manual mode (`None`) must never be replaced with a capped
        // Automatic profile on iOS, Android, or Web.
        assert!(cap_profile(None, 3).is_none());
        assert!(cap_profile(None, 10).is_none());
        assert!(cap_profile(None, 15).is_none());

        // Normal-RAM native mobile & desktop web cap Automatic/Play-slider at
        // L15: full PBR + Realistic per-pixel local lights (`detail == 2.0`)
        // without MSAA, SSAO, DoF, or SunRays.
        let mobile_cap = max_auto_level_for(false, true, true, false);
        let desktop_web_cap = max_auto_level_for(true, false, false, false);
        assert_eq!(mobile_cap, 15);
        assert_eq!(desktop_web_cap, 15);
        let p15 = cap_profile(Some(Profile::at(21)), mobile_cap).unwrap();
        assert_eq!(p15.level(), 15);
        assert_eq!(p15.detail(), 2.0);
        assert_eq!(p15.samples(), 1);
        assert!(!p15.ssao());
        assert!(!p15.depth_of_field());
        assert!(!p15.sun_rays());

        // Low-RAM native mobile and mobile web keep their conservative caps
        // for Automatic mode.
        assert_eq!(max_auto_level_for(false, true, true, true), 10);
        assert_eq!(max_auto_level_for(true, false, true, false), 3);
        assert_eq!(max_auto_level_for(false, false, false, false), 21);
    }

    #[test]
    fn small_part_cull_cutoff_matches_studio_endpoints() {
        // At 1080p, diameter cutoff interpolates linearly from 8.0 px (L0) to
        // 1.0 px (L21), with radius = half diameter.
        assert!((Profile::at(21).lod_radius_pixels(1080) - 0.5).abs() < 1e-5);
        assert!((Profile::at(8).lod_radius_pixels(1080) - (0.5 * (8.0 - 7.0 * 8.0 / 21.0))).abs() < 1e-5);
        assert!((Profile::at(1).lod_radius_pixels(1080) - (0.5 * (8.0 - 7.0 / 21.0))).abs() < 1e-5);
    }

    #[test]
    fn post_fx_tier_and_cutoffs_match_studio() {
        assert_eq!(Profile::at(1).post_fx_tier(), 0);
        assert_eq!(Profile::at(7).post_fx_tier(), 0);
        assert_eq!(Profile::at(8).post_fx_tier(), 1);
        assert_eq!(Profile::at(11).post_fx_tier(), 1);
        assert_eq!(Profile::at(12).post_fx_tier(), 2);
        assert_eq!(Profile::at(15).post_fx_tier(), 2);
        assert_eq!(Profile::at(16).post_fx_tier(), 3);
        assert_eq!(Profile::at(21).post_fx_tier(), 3);
        assert!(!Profile::at(5).bloom());
        assert!(Profile::at(6).bloom());
        assert!(!Profile::at(15).depth_of_field());
        assert!(Profile::at(16).depth_of_field());
        assert!(!Profile::at(15).sun_rays());
        assert!(Profile::at(16).sun_rays());
    }

    #[test]
    fn particle_overdraw_budget_scales_monotonically_with_quality() {
        let mut prev = Profile::at(1).particle_overdraw_budget();
        assert!(prev >= 16.0 && prev <= 40.0, "L1 overdraw budget out of range: {prev}");
        for lvl in 2..=21 {
            let cur = Profile::at(lvl).particle_overdraw_budget();
            assert!(cur >= prev, "L{lvl} overdraw budget {cur} < L{} {prev}", lvl - 1);
            prev = cur;
        }
        assert!(prev <= 160.0, "L21 overdraw budget should stay bounded: {prev}");
        assert!(default_particle_overdraw_budget() >= Profile::at(1).particle_overdraw_budget());
    }

    static AUTO_KEY_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn automatic_persists_and_restores_learned_level_per_gpu() {
        let _guard = AUTO_KEY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        rustudio_core::rustudio_settings::set(AUTO_QUALITY_KEY, None);
        let mut first = Automatic::for_gpu("TestGPU-Alpha");
        assert_eq!(first.level, START_LEVEL);
        // Trigger a fast downshift so the ladder learns START_LEVEL - 1.
        for _ in 0..5 {
            first.observe(80.0, None);
        }
        assert_eq!(first.level, START_LEVEL - 1);

        // Next session on the same GPU starts at the learned level.
        let restored = Automatic::for_gpu("TestGPU-Alpha");
        assert_eq!(restored.level, START_LEVEL - 1);

        // A different GPU ignores the saved level and starts at the default.
        let other = Automatic::for_gpu("TestGPU-Beta");
        assert_eq!(other.level, START_LEVEL);

        // A place keeps its own learned level (same test: the setting is global).
        rustudio_core::rustudio_settings::set(AUTO_QUALITY_KEY, None);
        let mut heavy = Automatic::for_gpu("TestGPU-Places");
        heavy.enter_place(1, || Some("heavy.rbxl".into()));
        for _ in 0..5 {
            heavy.observe(80.0, None);
        }
        assert_eq!(heavy.level, START_LEVEL - 1);
        // Another place raises the GPU's last level.
        let mut light = Automatic::for_gpu("TestGPU-Places");
        light.enter_place(2, || Some("light.rbxl".into()));
        light.step(true, false, 1);
        light.step(true, false, 1);
        assert_eq!(light.level, START_LEVEL + 1);
        // The heavy place comes back at its own level, a new one at the GPU's.
        let mut again = Automatic::for_gpu("TestGPU-Places");
        assert_eq!(again.level, START_LEVEL + 1);
        again.enter_place(3, || Some("heavy.rbxl".into()));
        assert_eq!(again.level, START_LEVEL - 1);
        again.enter_place(4, || Some("new.rbxl".into()));
        assert_eq!(again.level, START_LEVEL - 1);
        // Clean up global in-memory setting.
        rustudio_core::rustudio_settings::set(AUTO_QUALITY_KEY, None);
    }

    #[test]
    fn rendering_over_its_budget_lowers_quality_whatever_else_is_slow() {
        let mut automatic = Automatic::default();
        automatic.level = 17;
        for _ in 0..5 {
            automatic.observe(136.0, Some(56.0));
        }
        assert_eq!(automatic.level, 15);
    }

    #[test]
    fn far_over_budget_drops_several_levels() {
        let mut automatic = Automatic::default();
        automatic.level = 17;
        for _ in 0..5 {
            automatic.observe(140.0, None);
        }
        assert_eq!(automatic.level, 13);
    }

    #[test]
    fn editor_quality_level_and_frm_selection_honors_level01_and_frm_off() {
        // Explicit Editor Quality Level = Level 01 with FRM Off or Automatic
        // must pin strictly to L1 and disable FRM observation (even if the
        // automatic ladder previously sat at L10).
        let sel_off = resolve_editor_quality(1, FRM_OFF, 21, true, 10, 10);
        assert_eq!(sel_off.profile, Some(Profile::at(1)));
        assert!(!sel_off.observe_auto);

        let sel_auto = resolve_editor_quality(1, FRM_AUTOMATIC, 21, true, 10, 10);
        assert_eq!(sel_auto.profile, Some(Profile::at(1)));
        assert!(!sel_auto.observe_auto);

        // Explicit Level 01 with FRM On caps FRM at L1 so it never climbs above L1.
        let sel_on = resolve_editor_quality(1, FRM_ON, 21, true, 10, 10);
        assert_eq!(sel_on.profile, Some(Profile::at(1)));
        assert!(sel_on.observe_auto);
        assert_eq!(sel_on.auto_cap, 1);

        // Explicit Level 05 with FRM Off pins to L5.
        let sel_l5 = resolve_editor_quality(5, FRM_OFF, 21, true, 10, 10);
        assert_eq!(sel_l5.profile, Some(Profile::at(5)));
        assert!(!sel_l5.observe_auto);

        // Default Level 21 + FRM Off disables automatic FRM (Manual mode).
        let sel_default_frm_off = resolve_editor_quality(21, FRM_OFF, 21, true, 10, 10);
        assert_eq!(sel_default_frm_off.profile, None);
        assert!(!sel_default_frm_off.observe_auto);

        // Default Level 21 + FRM Automatic preserves rustudio_settings "quality".
        let sel_default_auto = resolve_editor_quality(21, FRM_AUTOMATIC, 21, true, 7, 10);
        assert_eq!(sel_default_auto.profile, Some(Profile::at(7)));
        assert!(sel_default_auto.observe_auto);
        assert_eq!(sel_default_auto.auto_cap, 10);

        let sel_default_manual = resolve_editor_quality(21, FRM_AUTOMATIC, 21, false, 7, 10);
        assert_eq!(sel_default_manual.profile, None);
        assert!(!sel_default_manual.observe_auto);

        // Auto FRM Level caps Automatic FRM ceiling.
        let sel_capped = resolve_editor_quality(QUALITY_LEVEL_AUTOMATIC, FRM_AUTOMATIC, 4, true, 10, 10);
        assert_eq!(sel_capped.profile, Some(Profile::at(4)));
        assert!(sel_capped.observe_auto);
        assert_eq!(sel_capped.auto_cap, 4);

        // Play mode: manual slider disables FRM observation; Automatic enables it.
        let play_manual = resolve_play_quality(Some(3), FRM_AUTOMATIC, 21, true, 10, 10);
        assert_eq!(play_manual.profile, Some(Profile::at(6)));
        assert!(!play_manual.observe_auto);

        let play_auto = resolve_play_quality(Some(0), FRM_AUTOMATIC, 21, true, 5, 10);
        assert_eq!(play_auto.profile, Some(Profile::at(5)));
        assert!(play_auto.observe_auto);
    }

    #[test]
    fn mobile_weak_gpu_does_not_climb_or_stick_at_l10_at_15fps() {
        // Reproduces Android Mali-G57 MC2 log 0f36: dt_ms=65ms (15 FPS),
        // cpu_ms=5ms, while TBDR encoder timestamp queries under-report 6ms.
        // 1) Starting at L1, Automatic must NEVER climb while running at 65ms.
        let mut from_l1 = Automatic { level: 1, up_delay: 0, down_delay: 0, ..Automatic::default() };
        for _ in 0..500 {
            from_l1.observe_for(65.0, Some(6.0), true, 10);
        }
        assert_eq!(from_l1.level, 1, "must not climb quality while running at 15 FPS");

        // 2) Starting at L10 with dt_ms=65ms and cpu_ms=5ms (Mali TBDR gpu_ms=6ms),
        // effective_render_ms catches the 60ms GPU/present stall and fast-drops to L1.
        let mut from_l10 = Automatic { level: 10, up_delay: 0, down_delay: 0, ..Automatic::default() };
        for _ in 0..25 {
            let render_ms = effective_render_ms(65.0, Some(6.0), 4.0, Some(5.0), true);
            from_l10.observe_for(65.0, render_ms, true, 10);
        }
        assert_eq!(from_l10.level, 1, "L10 at 15 FPS must fast-drop to L1");

        // 3) Mobile render_bound must use mobile's 20ms target (not desktop's 34ms).
        let mut mid = Automatic { level: 8, up_delay: 0, down_delay: 0, ..Automatic::default() };
        for _ in 0..5 {
            mid.observe_for(45.0, Some(25.0), true, 10);
        }
        assert!(mid.level < 8, "25ms render over mobile 20ms target must downshift, stayed at {}", mid.level);
    }

    #[test]
    fn effective_render_ms_catches_mobile_gpu_stall_without_penalizing_cpu_load() {
        // GPU-bound at 15 FPS: 65ms wall, 5ms total CPU, 4ms render CPU, Mali gpu_ms=6ms.
        let stall = effective_render_ms(65.0, Some(6.0), 4.0, Some(5.0), true).unwrap();
        assert!(stall >= 60.0, "expected stall >= 60ms, got {stall}");

        // CPU-bound asset/script loading: 90ms wall, 85ms total CPU, 10ms render CPU, gpu_ms=8ms.
        let cpu_load = effective_render_ms(90.0, Some(8.0), 10.0, Some(85.0), true).unwrap();
        assert!(cpu_load <= 16.0, "CPU loading must not inflate render_ms, got {cpu_load}");

        // Normal 60 Hz vsync frame: 16.67ms wall, 5ms total CPU, gpu_ms=6ms.
        let vsync = effective_render_ms(16.67, Some(6.0), 4.0, Some(5.0), true).unwrap();
        assert!((vsync - 6.0).abs() < 1e-4, "vsync sleep must not inflate render_ms, got {vsync}");
    }

    #[test]
    fn weak_gpu_starts_at_level_1_ignoring_global_saved_level() {
        let _guard = AUTO_KEY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        rustudio_core::rustudio_settings::set(
            AUTO_QUALITY_KEY,
            Some(serde_json::json!({ "gpu": "TestWeakMali", "level": 10, "places": [] })),
        );
        let auto = Automatic::for_gpu_with("TestWeakMali", true, 10);
        rustudio_core::rustudio_settings::set(AUTO_QUALITY_KEY, None);
        assert_eq!(auto.level, WEAK_START_LEVEL);
    }

    #[test]
    fn low_detail_fast_path_covers_manual_low_and_mobile_medium() {
        // Automatic mode: L1..=L14 use the low-detail path; L15..=L21 use full PBR.
        assert!(use_low_detail_path_for(Some(Profile::at(1)), 2.0, false));
        assert!(use_low_detail_path_for(Some(Profile::at(10)), 2.0, false));
        assert!(use_low_detail_path_for(Some(Profile::at(14)), 2.0, false));
        assert!(!use_low_detail_path_for(Some(Profile::at(15)), 0.0, true));

        // Manual Low always uses the low-detail path.
        assert!(use_low_detail_path_for(None, 0.0, false));
        assert!(use_low_detail_path_for(None, 0.0, true));

        // Manual Medium uses the low-detail path on mobile / weak GPUs,
        // while capable desktops keep their desktop Medium shader path.
        assert!(use_low_detail_path_for(None, 1.0, true));
        assert!(!use_low_detail_path_for(None, 1.0, false));

        // Manual High always uses full PBR (even on mobile / weak GPUs).
        assert!(!use_low_detail_path_for(None, 2.0, true));
        assert!(!use_low_detail_path_for(None, 2.0, false));
    }

    #[test]
    fn thermal_pressure_proactively_caps_auto_quality_before_frame_drop() {
        use rustudio_core::thermal::ThermalPressure;

        // Nominal leaves platform cap untouched; higher pressure steps down monotonically.
        assert_eq!(apply_thermal_cap(15, ThermalPressure::Nominal), 15);
        assert_eq!(apply_thermal_cap(15, ThermalPressure::Light), 14);
        assert_eq!(apply_thermal_cap(15, ThermalPressure::Moderate), 10);
        assert_eq!(apply_thermal_cap(15, ThermalPressure::Severe), 6);
        assert_eq!(apply_thermal_cap(15, ThermalPressure::Critical), 3);
        // Never raises above a lower platform cap (e.g. low-RAM Android at 10).
        assert_eq!(apply_thermal_cap(10, ThermalPressure::Light), 10);
        assert_eq!(apply_thermal_cap(10, ThermalPressure::Severe), 6);

        // Even while frames are still hitting 16 ms (before SoC hard-throttles),
        // dropping max_level immediately clamps Automatic down to the thermal cap.
        let mut auto = Automatic { level: 15, up_delay: 0, down_delay: 0, ..Automatic::default() };
        auto.observe_for(16.0, Some(10.0), true, apply_thermal_cap(15, ThermalPressure::Moderate));
        assert_eq!(auto.level, 10);
        auto.observe_for(16.0, Some(10.0), true, apply_thermal_cap(15, ThermalPressure::Severe));
        assert_eq!(auto.level, 6);
    }
}
