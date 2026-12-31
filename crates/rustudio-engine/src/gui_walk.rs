//! Laying out and drawing one GUI's objects into canvas-space shapes.

use egui::epaint::TextShape;
use egui::epaint::text::{GlyphOutline, OutlineJoin};
use egui::text::{Fonts, LayoutJob, TextFormat};
use egui::{FontId, Shape, Stroke};
use rustudio_core::time::{Duration, Instant};

use super::*;
use rustudio_core::mech;

/// Scroll offsets are relative to the aligned text origin. Centered and
/// right/bottom-aligned text can start before the visible area.
fn text_scroll_bounds(start: f32, end: f32, view: f32) -> std::ops::RangeInclusive<f32> {
    start.min(0.0)..=(end - view).max(0.0)
}

fn safe_font_size(size: f32) -> f32 {
    if size.is_finite() {
        size.clamp(mech::GUI_MIN_FONT_SIZE, 2048.0)
    } else {
        mech::GUI_MIN_FONT_SIZE
    }
}

/// A UITextSizeConstraint's bounds on the UIScale'd text size E
/// (`scaled_text_size`): floor(MinTextSize) and floor(MaxTextSize), at least 1
/// px and the max at least the min, the same under any UIScale, so capped
/// text is as large whatever scales it (RUR native/src/engine/text/measure.rs,
/// layout-probe-scaledcap, a Roblox 0.747 client). TextScaled's search runs
/// between them too.
pub(super) fn text_size_bounds(d: &Document, c: Ref) -> (f32, f32) {
    let lo = num(d, c, "MinTextSize", 1.0).floor().max(1.0);
    (lo, num(d, c, "MaxTextSize", 100.0).floor().max(lo))
}

/// A text object's UIScale'd text size E in logical px, as Roblox sizes it:
/// the TextSize floored into 1 ..= 100, times the accumulated UIScale in
/// float32, floored to a whole px. A Roblox 0.747 client at device scale 1
/// (RUR data/studio/whole/autosize-measure.json, layout-autotext-linefit@1x):
/// SourceSans 14, 17 and 22 under UIScale 0.7 lay out 9, 11 and 15 px lines
/// (TextBounds.Y 27 for three lines of 14, where 14 × 0.7 is 9.8), and 14
/// under 0.715 (10.01) 10 px ones. A UIScale of 0 or NaN keeps the size.
pub(super) fn scaled_text_size(text_size: f32, ui_scale: f32) -> f32 {
    let whole = if text_size.is_finite() { text_size.floor().clamp(1.0, 100.0) } else { 1.0 };
    if ui_scale > 0.0 && ui_scale.is_finite() {
        (whole * ui_scale).floor()
    } else {
        whole
    }
}

/// The size text `size` logical px (E, a UITextSizeConstraint's or
/// TextScaled's pick) is laid out at, in logical px: E × the face's size
/// multiplier (LegacyArial 1.5) × the device pixel scale, floored to whole
/// device px. A line is that many device px tall (the same client at device
/// scale 1.5, layout-autotext-linefit: those labels' lines are 13, 16 and 22
/// device px, three lines of TextSize 14 under UIScale 0.7 26 logical px).
/// epaint lays the glyphs out at the same whole device px size
/// (`FontFace::studio_pixel_size`).
pub(super) fn device_text_size(size: f32, multiplier: f32, pixels_per_point: f32) -> f32 {
    let ppp = if pixels_per_point > 0.0 && pixels_per_point.is_finite() { pixels_per_point } else { 1.0 };
    ((size as f64 * multiplier as f64 * ppp as f64 + 1e-9).floor() / ppp as f64) as f32
}

/// A TextBounds axis: the text's logical size rounded up to a whole logical
/// px (a Roblox 0.747 client at device scale 1.5: three 22 device px lines
/// read 59, not 58.667; RUR autosize-measure.json, layout-autotext-linefit).
/// Sizes laid out in whole device px come back a float32 rounding off a whole
/// logical px (39 px at 1.5 is 26.000002): within 0.001 px they are that px.
pub(super) fn text_bound(size: f32) -> f32 {
    let whole = (size - 1e-3).ceil();
    if whole > 0.0 { whole } else { 0.0 }
}

/// How GUI text advances from glyph to glyph (`TextFormat::studio_advance`
/// on every Studio text job), the way the Anime-Vanguards r-interface
/// project measured Roblox doing it (RUR native/src/engine/text/layout.rs,
/// Studio 0.746 and 0.747 clients). Each glyph's exact advance, in 64ths of
/// a device px, is its hmtx advance as FreeType reads it at the face's scale
/// (rounded to 16.16, then to 64ths), plus whatever shaping changed it by
/// (GPOS, `kern`) at HarfBuzz's own scale, floored. So a kerned pair comes
/// out a 64th tighter than rounding their shaped sum once would make it:
/// "Yo" in SourceSansPro at 12 px is 10 px, not 11. The exact advances
/// reach whole device px in one of Roblox's two text modes:
/// - whole-pixel text (FFlagLegacyTextSubpixelRendering off), the default:
///   each advance is rounded half up on its own. Every capture there is to
///   compare with was taken this way: RUR's `whole` datasets (a 0.747 client,
///   2026-11-26) and REE's text probes (0.747 clients, 2026-12-03 and -10:
///   text_fit 232 of 238 lines this way, 120 with the pen);
/// - quarter-pixel text (the flag on, as Studio 0.746 ran): one pen runs
///   through the whole job, across its runs, rows and paragraphs, and each
///   glyph advances by where that pen lands rounded half up, less where it
///   was before: "11111" in Montserrat Bold at 18 px is 31 px, five rounded
///   6.11 px advances would be 30.
///
/// `RUSTUDIO_TEXT_SUBPIXEL` set to `on`, `true` or `1` picks the pen.
pub(super) fn text_advance() -> egui::epaint::text::StudioAdvance {
    static PEN: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| {
        std::env::var("RUSTUDIO_TEXT_SUBPIXEL").is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "on" | "true" | "1"))
    });
    egui::epaint::text::StudioAdvance(if *PEN { pen_advance } else { whole_pixel_advance })
}

/// A glyph's exact advance in 64ths of a device px (`text_advance`).
fn exact_advance(g: &egui::epaint::text::StudioGlyph) -> i64 {
    let upem = i64::from(g.units_per_em.max(1));
    let read = (((i64::from(g.nominal) * g.scale + 32) >> 6) + 512) >> 10;
    let harfbuzz = (g.scale * upem + 32768) >> 16;
    read + (i64::from(g.shaped - g.nominal) * harfbuzz).div_euclid(upem)
}

fn whole_pixel_advance(g: &egui::epaint::text::StudioGlyph, _: &mut i64) -> f32 {
    ((exact_advance(g) + 32) >> 6) as f32
}

fn pen_advance(g: &egui::epaint::text::StudioGlyph, pen: &mut i64) -> f32 {
    let before = (*pen + 32) >> 6;
    *pen += exact_advance(g);
    (((*pen + 32) >> 6) - before) as f32
}

/// The width text may take in a box `width` logical px wide, as Roblox
/// wraps it: a line of W whole device px fits when W <= floor(box px) for
/// plain text and TextScaled's size search, W <= ceil(box px) for rich text
/// (RUR native/src/engine/text/measure.rs, layout-probe-autorich2/3/4: 340 of
/// 340 boxes). A Roblox 0.747 client at device scale 1 (RUR
/// autosize-measure.json, layout-autotext-linefit@1x s005) wraps "to unequip
/// now", 70 px at 12 px, out of a 69.6 px box: four lines, not three. Half a
/// device px over that whole width, so lines of whole device px compare
/// safely against it; epaint keeps a Studio job's wrap width as given
/// (fonts.rs `layout_internal`).
pub(super) fn wrap_width(width: f32, ceil: bool, pixels_per_point: f32) -> f32 {
    if !width.is_finite() {
        return width;
    }
    let ppp = if pixels_per_point > 0.0 && pixels_per_point.is_finite() { pixels_per_point } else { 1.0 };
    let px = width * ppp;
    // (whole px within 0.001 of a whole px count as it: a box placed far from
    // the origin comes back 53.99998 wide, and its 54 px line wrapped)
    ((if ceil { (px - 1e-3).ceil() } else { (px + 1e-3).floor() }).max(0.0) + 0.5) / ppp
}

/// Measures TextScaled against a canvas without laying out the same
/// single-line text again at every projected BillboardGui width.
/// Max text byte length eligible for `CachedTextNode` / `galleys` caching.
const TEXT_CACHE_MAX_LEN: usize = 4096;
/// Total text bytes retained across `TextFitCache::nodes` before clearing.
const TEXT_NODE_BYTES_BUDGET: usize = 2 * 1024 * 1024;

/// Shared pool of pre-parsed measure-only `Fonts` instances keyed by
/// `(options_hash, definitions_hash)` so new `Gui` instances (Play restarts,
/// plugin widgets, cold draws) skip re-parsing every TTF/OTF font file.
static PROBE_FONTS_POOL: std::sync::Mutex<Vec<(u64, Fonts)>> = std::sync::Mutex::new(Vec::new());

pub(super) fn clear_probe_fonts_pool() {
    if let Ok(mut pool) = PROBE_FONTS_POOL.lock() {
        pool.clear();
    }
}

fn probe_fonts_key(ctx: &egui::Context) -> u64 {
    use std::hash::{Hash, Hasher};
    ctx.fonts(|f| {
        let mut h = rustc_hash::FxHasher::default();
        let opts = f.options();
        opts.max_texture_side.hash(&mut h);
        opts.font_hinting.hash(&mut h);
        opts.subpixel_binning.hash(&mut h);
        let defs = f.definitions();
        defs.families.len().hash(&mut h);
        for (fam, names) in &defs.families {
            fam.hash(&mut h);
            names.len().hash(&mut h);
            for n in names {
                n.hash(&mut h);
            }
        }
        defs.font_data.len().hash(&mut h);
        for (name, data) in &defs.font_data {
            name.hash(&mut h);
            data.font.len().hash(&mut h);
            data.index.hash(&mut h);
        }
        h.finish()
    })
}

#[derive(Default)]
pub(super) struct TextFitCache {
    sizes: TextMemo<(LayoutJob, FitSearch), 4096>,
    wrapped: TextMemo<(LayoutJob, egui::Vec2, bool), 4096>,
    unwrapped: rustc_hash::FxHashMap<u64, UnwrappedProbes>,
    probe_fonts: Option<(u64, Fonts)>,
    /// The probe fonts being made on another thread (live runs: parsing every
    /// face is tens of millions of instructions, after each font change).
    probe_building: Option<(u64, std::sync::mpsc::Receiver<Fonts>)>,
    probe_frame: Option<u64>,
    galleys: TextMemo<Arc<egui::Galley>, 1024>,
    // Per-node resolved layout cache: on repeated root walks (e.g. animated
    // sibling/parent properties), unchanged text nodes skip rich-text parsing,
    // ligatures, TextScaled fitting, and LayoutJob allocation completely.
    nodes: rustc_hash::FxHashMap<Ref, CachedTextNode>,
    node_text_bytes: usize,
    // Each object's last drawn `(size, galley)` and contextual stroke galley,
    // drawn again while a new size or outline waits for a later frame's budget.
    drawn: rustc_hash::FxHashMap<Ref, (f32, Arc<egui::Galley>)>,
    drawn_stroke: rustc_hash::FxHashMap<Ref, Arc<egui::Galley>>,
    frame: Option<u64>,
    ppp: u32,
    // Reserve time for HUD text even when world signs fill their budget.
    spent: [Duration; 2],
    screen: bool,
    budgeted: bool,
    deferred: u64,
}

impl Drop for TextFitCache {
    fn drop(&mut self) {
        if let Some(entry) = self.probe_fonts.take() {
            if let Ok(mut pool) = PROBE_FONTS_POOL.lock() {
                if pool.len() < 4 {
                    pool.push(entry);
                }
            }
        }
    }
}

const TEXT_NODE_MAX_VARIANTS: usize = 8;

#[derive(PartialEq)]
struct TextVariantKey {
    col: [u32; 3],
    tt: u32,
    tint: [u32; 3],
    alpha: u32,
    ui_scale: u32,
    rect_w: u32,
    rect_h: u32,
    line_height: u32,
    text_size: u32,
    scaled_max_floor: u32,
    tsc_bounds: Option<(u32, u32)>,
    flags: u32,
    ppp: u32,
}

/// Exact monotonic bracket `(fitted, fitted + 1)` from a single-line `TextScaled`
/// search so sub-pixel `rect` / `UIScale` animations prove the same integer
/// fitted size in O(1) without re-running binary search or font shaping.
#[derive(Clone, Copy)]
struct FitBracket {
    max_size: f32,
    fitted: f32,
    fit_x: f32,
    fit_advance: f32,
    fit_h: f32,
    next_advance: f32,
    next_single_h: f32,
    next_two_row_h: f32,
}

impl FitBracket {
    #[inline]
    fn matches(&self, bounds: egui::Vec2, new_max: f32, ppp: f32, galley_w: f32) -> bool {
        if self.fitted > new_max || (self.fitted >= self.max_size && new_max > self.max_size) {
            return false;
        }
        let ww = wrap_width(bounds.x, false, ppp);
        let ww_clamped = wrap_width(bounds.x.max(1.0), false, ppp);
        let fits_lo = self.fit_advance <= ww_clamped
            && self.fit_x <= ww
            && self.fit_h <= bounds.y + 0.5
            && galley_w + 1.0 <= bounds.x.max(1.0);
        if !fits_lo {
            return false;
        }
        self.fitted >= new_max
            || self.fitted + 1.0 > bounds.y + 0.5 + ppp.recip()
            || self.next_single_h > bounds.y + 0.5
            || (self.next_advance > ww_clamped && self.next_two_row_h > bounds.y + 0.5)
    }
}

struct TextSizeVariant {
    key: TextVariantKey,
    size: f32,
    has_custom_size: bool,
    at_end_width: Option<f32>,
    fit_bracket: Option<FitBracket>,
    galley: Arc<egui::Galley>,
    /// Cached plain contextual `UIStroke` outline galley keyed by
    /// `(radius.to_bits(), join as u32)`.
    stroke_galley: Option<([u32; 2], Arc<egui::Galley>)>,
    /// Cached fill `UIGradient`-recolored galley keyed by local gradient geometry.
    grad_galley: Option<(GradGalleyKey, Arc<egui::Galley>)>,
    /// Cached stroke `UIGradient`-recolored galley keyed by `(stroke_grad_key, GradGalleyKey)`.
    stroke_grad_galley: Option<([u32; 6], GradGalleyKey, Arc<egui::Galley>)>,
}

struct CachedTextNode {
    text: String,
    family: FontFamily,
    font_weight: u32,
    font_italic: bool,
    legacy_scale: u32,
    max_vis: i32,
    rich: bool,
    is_placeholder: bool,
    runs: Arc<Vec<Run>>,
    run_fonts: Arc<Vec<(FontFamily, f32, bool, bool)>>,
    variants: Vec<TextSizeVariant>,
}

#[derive(Clone, Copy)]
enum FitSearch {
    Pending { lo: f32, hi: f32, step: u8 },
    Ready(f32, Option<FitBracket>),
}

struct UnwrappedProbes {
    style: LayoutJob,
    sizes: rustc_hash::FxHashMap<u32, (egui::Vec2, f32)>,
}

// Replace a single entry on collision to bound cache memory and avoid
// recurring full-cache clears during a camera sweep through new canvas sizes.
struct TextMemo<T, const N: usize>(Vec<Option<(u64, T)>>);

impl<T, const N: usize> Default for TextMemo<T, N> {
    fn default() -> Self {
        Self(Vec::new())
    }
}

impl<T, const N: usize> TextMemo<T, N> {
    fn get(&self, key: u64) -> Option<&T> {
        let (stored, value) = self.0.get(key as usize % N)?.as_ref()?;
        (*stored == key).then_some(value)
    }

    fn insert(&mut self, key: u64, value: T) {
        if self.0.is_empty() {
            self.0.resize_with(N, || None);
        }
        self.0[key as usize % N] = Some((key, value));
    }
}

fn text_job_hash(job: &LayoutJob, extra: impl std::hash::Hash) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = rustc_hash::FxHasher::default();
    job.hash(&mut h);
    extra.hash(&mut h);
    h.finish()
}

fn single_line_ascii(text: &str) -> bool {
    text.bytes().all(|byte| byte == b' ' || byte.is_ascii_graphic())
}

/// Whether epaint had to split a single word across rows because it exceeded
/// `max_width` (Roblox `TextScaled` shrinks the font size rather than breaking
/// a word mid-word).
pub(super) fn has_mid_word_break(galley: &egui::Galley) -> bool {
    galley.rows.windows(2).any(|w| {
        if w[0].ends_with_newline {
            return false;
        }
        let last = w[0].row.glyphs.last().map(|g| g.chr);
        let first = w[1].row.glyphs.first().map(|g| g.chr);
        match (last, first) {
            (Some(a), Some(b)) => !a.is_whitespace() && !b.is_whitespace() && !matches!(a, '-' | '/'),
            _ => false,
        }
    })
}

/// Trial text sizes do not use the displayed atlas. Reuse the identical
/// Roblox fallback faces so an atlas reset only parses each file once.
fn probe_font_definitions(mut definitions: egui::FontDefinitions) -> egui::FontDefinitions {
    for names in definitions.families.values_mut() {
        for name in names {
            if !name.starts_with("rbx:") {
                continue;
            }
            let Some((_, index)) = name.rsplit_once("+fallback") else { continue };
            let shared = format!("rbx:probe-fallback-{index}");
            if let Some(data) = definitions.font_data.remove(name) {
                definitions.font_data.entry(shared.clone()).or_insert(data);
            }
            *name = shared;
        }
    }
    definitions
}

impl TextFitCache {
    pub(super) fn begin_frame(&mut self, ctx: &egui::Context, budgeted: bool) {
        let frame = ctx.cumulative_frame_nr();
        let ppp = ctx.pixels_per_point().to_bits();
        if self.ppp != 0 && self.ppp != ppp {
            *self = Self::default();
        }
        if self.frame == Some(frame) && self.ppp == ppp {
            return;
        }
        if let Some((_, fonts)) = &self.probe_fonts {
            let options = ctx.fonts(|fonts| fonts.options().clone());
            if fonts.options() != &options {
                *self = Self::default();
            }
        }
        self.frame = Some(frame);
        self.ppp = ppp;
        self.spent = [Duration::ZERO; 2];
        self.budgeted = budgeted;
    }

    pub(super) fn set_screen(&mut self, screen: bool) {
        self.screen = screen;
    }

    pub(super) fn take_deferred(&mut self) -> u64 {
        std::mem::take(&mut self.deferred)
    }

    fn can_start_work(&mut self) -> bool {
        let limit = Duration::from_millis(if self.screen { 2 } else { 4 });
        if self.budgeted && self.spent[usize::from(self.screen)] >= limit {
            self.deferred += 1;
            return false;
        }
        true
    }

    fn finish_work(&mut self, start: Instant) {
        self.spent[usize::from(self.screen)] += start.elapsed();
    }

    fn probe(&mut self, ctx: &egui::Context, mut job: LayoutJob) -> Option<Arc<egui::Galley>> {
        let start = self.can_start_work().then(Instant::now)?;
        // Probe fonts copied before one of the job's faces was added: made again.
        if self.probe_fonts.as_ref().is_some_and(|(_, f)| !job_is_bound(f.definitions(), &job))
            && ctx.fonts(|f| job_is_bound(f.definitions(), &job))
        {
            self.probe_fonts = None;
        }
        // TextScaled tries fractional sizes that never get painted. Keep
        // their glyphs away from the uploaded atlas and its world-GUI mips.
        if self.probe_fonts.is_none() {
            let pkey = probe_fonts_key(ctx);
            let cur_opts = ctx.fonts(|f| f.options().clone());
            if let Ok(mut pool) = PROBE_FONTS_POOL.lock() {
                if let Some(idx) = pool.iter().position(|(k, f)| *k == pkey && *f.options() == cur_opts) {
                    self.probe_fonts = Some(pool.swap_remove(idx));
                }
            }
        }
        if self.probe_fonts.is_none() {
            let pkey = probe_fonts_key(ctx);
            let make = |options, definitions| {
                let mut probe = Fonts::new(options, probe_font_definitions(definitions));
                // Only their sizes are read: no glyphs are rasterized.
                probe.set_measure_only(true);
                probe
            };
            if let Some((bkey, rx)) = &self.probe_building {
                let bkey = *bkey;
                match rx.try_recv() {
                    Ok(fonts) => self.probe_fonts = Some((bkey, fonts)),
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => self.probe_building = None,
                    Err(std::sync::mpsc::TryRecvError::Empty) if self.budgeted => {
                        self.deferred += 1;
                        return None;
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => {
                        let _p = rustudio_core::bench::scope("gui_text_probe_wait");
                        self.probe_fonts = rx.recv().ok().map(|f| (bkey, f));
                    }
                }
                if self.probe_fonts.is_some() {
                    self.probe_building = None;
                }
            } else if self.budgeted && !cfg!(target_arch = "wasm32") {
                // (made off the main thread; fitting waits for it like text
                // over the frame's budget does)
                let (options, definitions) = ctx.fonts(|f| (f.options().clone(), f.definitions().clone()));
                let (tx, rx) = std::sync::mpsc::channel();
                let repaint = ctx.clone();
                let spawned = std::thread::Builder::new().name("gui-probe-fonts".into()).spawn(rustudio_core::loading::counted(move || {
                    let _ = tx.send(make(options, definitions));
                    repaint.request_repaint();
                }));
                if spawned.is_ok() {
                    self.probe_building = Some((pkey, rx));
                    self.deferred += 1;
                    return None;
                }
            }
            if self.probe_fonts.is_none() {
                let _p = rustudio_core::bench::scope("gui_text_probe_init");
                self.probe_fonts = Some((pkey, ctx.fonts(|f| make(f.options().clone(), f.definitions().clone()))));
            }
        }
        let (_, fonts) = self.probe_fonts.as_mut().expect("probe fonts");
        if self.probe_frame != self.frame || fonts.font_atlas_fill_ratio() > 0.8 {
            let _p = rustudio_core::bench::scope("gui_text_probe_pass");
            fonts.begin_pass(fonts.options().clone());
            self.probe_frame = self.frame;
        }
        bind_job(fonts.definitions(), &mut job);
        let galley = fonts.with_pixels_per_point(ctx.pixels_per_point()).layout_job(job);
        self.finish_work(start);
        Some(galley)
    }

    fn layout(&mut self, ctx: &egui::Context, mut job: LayoutJob) -> Option<Arc<egui::Galley>> {
        ctx.fonts(|f| bind_job(f.definitions(), &mut job));
        let ppp = ctx.pixels_per_point();
        let key = text_job_hash(&job, ppp.to_bits());
        if let Some(galley) = self
            .galleys
            .get(key)
            .filter(|g| *g.job == job && g.pixels_per_point == ppp)
        {
            return Some(galley.clone());
        }
        let start = self.can_start_work().then(Instant::now)?;
        let cache = job.text.len() <= TEXT_CACHE_MAX_LEN;
        let galley = ctx.fonts_mut(|fonts| fonts.layout_job(job));
        self.finish_work(start);
        if cache {
            self.galleys.insert(key, galley.clone());
        }
        Some(galley)
    }

    /// A layout that is never deferred: AutomaticSize and other
    /// script-visible geometry (AbsoluteSize, TextBounds) can't wait for a
    /// later frame, or a ProximityPrompt's AutomaticSize X labels stay 0 wide.
    pub(super) fn layout_now(&mut self, ctx: &egui::Context, job: LayoutJob) -> Arc<egui::Galley> {
        let budgeted = std::mem::replace(&mut self.budgeted, false);
        let galley = self.layout(ctx, job);
        self.budgeted = budgeted;
        galley.expect("an unbudgeted layout always runs")
    }

    pub(super) fn clear_galleys(&mut self) {
        self.galleys = Default::default();
        self.nodes.clear();
        self.node_text_bytes = 0;
        self.drawn.clear();
        self.drawn_stroke.clear();
    }

    fn has_drawn(&self, ctx: &egui::Context, r: Ref) -> bool {
        let ppp = ctx.pixels_per_point();
        self.drawn.get(&r).is_some_and(|(_, g)| g.pixels_per_point == ppp)
    }

    /// `(size, galley)` as `r`'s text this frame, or (None: deferred) the
    /// `(size, galley)` it last drew, so a label being resized never goes blank
    /// or jumps vertically / shrinks its `UIStroke` to `base_text_size`.
    fn drawn(
        &mut self,
        ctx: &egui::Context,
        r: Ref,
        galley: Option<(f32, Arc<egui::Galley>)>,
    ) -> Option<(f32, Arc<egui::Galley>)> {
        match galley {
            Some((size, galley)) => {
                self.drawn.insert(r, (size, galley.clone()));
                Some((size, galley))
            }
            None => {
                let ppp = ctx.pixels_per_point();
                self.drawn.get(&r).filter(|(_, g)| g.pixels_per_point == ppp).cloned()
            }
        }
    }

    fn has_drawn_stroke(&self, ctx: &egui::Context, r: Ref) -> bool {
        let ppp = ctx.pixels_per_point();
        self.drawn_stroke.get(&r).is_some_and(|g| g.pixels_per_point == ppp)
    }

    /// `galley` as `r`'s contextual `UIStroke` outline this frame, or (None:
    /// deferred) the outline it last drew so strokes never flicker off.
    fn drawn_stroke(&mut self, ctx: &egui::Context, r: Ref, galley: Option<Arc<egui::Galley>>) -> Option<Arc<egui::Galley>> {
        match galley {
            Some(galley) => {
                self.drawn_stroke.insert(r, galley.clone());
                Some(galley)
            }
            None => {
                let ppp = ctx.pixels_per_point();
                self.drawn_stroke.get(&r).filter(|g| g.pixels_per_point == ppp).cloned()
            }
        }
    }

    /// Forgets the last drawn text of objects that are gone.
    pub(super) fn retain_drawn(&mut self, mut keep: impl FnMut(Ref) -> bool) {
        self.drawn.retain(|r, _| keep(*r));
        self.drawn_stroke.retain(|r, _| keep(*r));
        let mut bytes = 0usize;
        self.nodes.retain(|r, v| {
            let k = keep(*r);
            if k {
                bytes += v.text.len();
            }
            k
        });
        self.node_text_bytes = bytes;
    }

    fn size(
        &mut self,
        ctx: &egui::Context,
        bounds: egui::Vec2,
        max: f32,
        simple: bool,
        line_height: f32,
        has_custom_size: bool,
        build: impl Fn(f32, bool) -> LayoutJob,
    ) -> Option<(f32, Option<FitBracket>)> {
        let _p = rustudio_core::bench::scope("gui_text_fit");
        let style = build(1.0, !simple);
        let key = text_job_hash(&style, (bounds.x.to_bits(), bounds.y.to_bits(), max.to_bits()));
        let max_floor = max.floor().max(1.0);
        let (mut lo, mut hi, mut step) = match self.sizes.get(key).filter(|(job, _)| *job == style) {
            Some((_, FitSearch::Ready(size, bracket))) => return Some((*size, *bracket)),
            Some((_, FitSearch::Pending { lo, hi, step })) => (*lo, *hi, *step),
            None => (1.0, max_floor + 1.0, 0),
        };
        if !self.can_start_work() {
            return None;
        }

        let style_key = text_job_hash(&style, ());
        let mut probes = if simple {
            self.unwrapped.remove(&style_key).filter(|entry| entry.style == style)
                .map(|entry| entry.sizes).unwrap_or_default()
        } else {
            Default::default()
        };
        // Roblox LineHeight scales the gap between lines only, not the single
        // or final line (`text_rows_height`). Reject sizes that cannot fit even
        // one row, allowing for physical-pixel rounding.
        let use_rows_height = !has_custom_size || (line_height - 1.0).abs() >= 1e-4;
        let measured_height = |galley: &egui::Galley, mid: f32| -> f32 {
            if use_rows_height {
                text_rows_height(galley.rows.len(), mid, line_height)
            } else {
                galley.size().y
            }
        };
        let reject_single = simple && !style.text.is_empty();
        let height_limit = bounds.y + 0.5 + ctx.pixels_per_point().recip();
        // Resume this search at the first unmeasured size next frame.
        // A probe is the smallest unit of atlas work.
        let mut search = || {
            while step < 10 && lo + 1.0 < hi {
                let mid = ((lo + hi) * 0.5).floor();
                if reject_single && mid > height_limit {
                    hi = mid;
                    step += 1;
                    continue;
                }
                let measured = if simple {
                    let (single, advance) = match probes.entry(mid.to_bits()) {
                        std::collections::hash_map::Entry::Occupied(entry) => *entry.get(),
                        std::collections::hash_map::Entry::Vacant(entry) => {
                            let probe = self.probe(ctx, build(mid, false))?;
                            let sz = egui::vec2(probe.size().x, measured_height(&probe, mid));
                            *entry.insert((sz, probe.intrinsic_size().x))
                        }
                    };
                    // epaint skips the wrapping loop when the paragraph advance
                    // fits the wrap width. No wrap fits a shorter height
                    // than the single row for this uniform text.
                    (advance <= wrap_width(bounds.x.max(1.0), false, ctx.pixels_per_point()) || single.y > bounds.y + 0.5)
                        .then_some((single, false))
                } else {
                    None
                };
                let (measured, mid_break) = if let Some(measured) = measured {
                    measured
                } else {
                    let job = build(mid, true);
                    let key = text_job_hash(&job, ());
                    if let Some((_, measure, broken)) = self.wrapped.get(key).filter(|(cached, _, _)| *cached == job) {
                        (*measure, *broken)
                    } else {
                        let _p = rustudio_core::bench::scope("gui_text_fit_wrapped");
                        let galley = self.probe(ctx, job)?;
                        let measure = egui::vec2(galley.size().x, measured_height(&galley, mid));
                        let broken = has_mid_word_break(&galley);
                        self.wrapped.insert(key, ((*galley.job).clone(), measure, broken));
                        (measure, broken)
                    }
                };
                if !mid_break && measured.x <= wrap_width(bounds.x, false, ctx.pixels_per_point()) && measured.y <= bounds.y + 0.5 {
                    lo = mid;
                } else {
                    hi = mid;
                }
                step += 1;
            }
            Some(lo.clamp(1.0, max.max(1.0)))
        };
        let size = search();
        let bracket = size.and_then(|fitted| {
            if !simple || style.text.is_empty() {
                return None;
            }
            let &(fit_sz, fit_adv) = probes.get(&fitted.to_bits())?;
            let ww_clamped = wrap_width(bounds.x.max(1.0), false, ctx.pixels_per_point());
            if fit_adv > ww_clamped {
                return None;
            }
            let next = fitted + 1.0;
            let (next_advance, next_single_h, next_two_row_h) = if fitted >= max_floor {
                (f32::INFINITY, f32::INFINITY, f32::INFINITY)
            } else if next > height_limit {
                (f32::INFINITY, f32::INFINITY, text_rows_height(2, next, line_height))
            } else if let Some(&(next_sz, next_adv)) = probes.get(&next.to_bits()) {
                (next_adv, next_sz.y, text_rows_height(2, next, line_height))
            } else {
                return None;
            };
            Some(FitBracket {
                max_size: max_floor,
                fitted,
                fit_x: fit_sz.x,
                fit_advance: fit_adv,
                fit_h: fit_sz.y,
                next_advance,
                next_single_h,
                next_two_row_h,
            })
        });
        if simple {
            if self.unwrapped.len() >= 256 || probes.len() >= 1024 {
                self.unwrapped.clear();
            } else {
                self.unwrapped.insert(style_key, UnwrappedProbes { style: style.clone(), sizes: probes });
            }
        }
        self.sizes.insert(
            key,
            (
                style,
                size.map_or(FitSearch::Pending { lo, hi, step }, |s| FitSearch::Ready(s, bracket)),
            ),
        );
        size.map(|s| (s, bracket))
    }
}

/// How far `r`'s border insets what it holds, `scale`d: all of its
/// BorderSizePixel with BorderMode Inset, half with Middle, none with
/// Outline, and none where no border is drawn (a UICorner, a Frame or
/// button Style) — as the walk lays its children out. An automatic size
/// counts it as padding: a Roblox 0.747 client (RUR
/// fixtures/layout-autosize-constraint.luau fx_border_min22, the rule the
/// Anime-Vanguards r-interface project measured) makes a frame with a 4 px
/// Inset border and MinSize 22 holding a 10 px child 30 wide.
fn border_inset(d: &Document, r: Ref, scale: f32) -> f32 {
    let border = num(d, r, "BorderSizePixel", 0.0) * scale;
    if border <= 0.0 || child_of_class(d, r, "UICorner").is_some() || enum_u32(eff_prop(d, r, "Style")).unwrap_or(0) != 0 {
        return 0.0;
    }
    match enum_u32(eff_prop(d, r, "BorderMode")).unwrap_or(0) {
        1 => border * 0.5,
        2 => border,
        _ => 0.0,
    }
}

/// What an automatic size counts of `r`'s padding on each axis, `scale`d:
/// the offsets of both sides (its Scale doesn't count, `content_size_in`)
/// and its border's inset (`border_inset`) on both.
fn pad_offsets(d: &Document, r: Ref, scale: f32) -> egui::Vec2 {
    let inset = 2.0 * border_inset(d, r, scale);
    child_of_class(d, r, "UIPadding").map_or(egui::vec2(inset, inset), |p| {
        let o = |n: &str| udim(d, p, n)[1] * scale;
        egui::vec2(o("PaddingLeft") + o("PaddingRight") + inset, o("PaddingTop") + o("PaddingBottom") + inset)
    })
}

/// `rect` inside the UIPadding of `r` (a GuiObject or a LayerCollector:
/// Studio pads a ScreenGui's children too, e.g. Laser Tag's 20 px HUD margin).
pub(crate) fn padded(d: &Document, r: Ref, rect: Rect, scale: f32) -> Rect {
    let Some(p) = child_of_class(d, r, "UIPadding") else {
        return rect;
    };
    let l = udim(d, p, "PaddingLeft");
    let rr = udim(d, p, "PaddingRight");
    let t = udim(d, p, "PaddingTop");
    let b = udim(d, p, "PaddingBottom");
    Rect::from_two_pos(
        Pos2::new(
            rect.left() + l[0] * rect.width() + l[1] * scale,
            rect.top() + t[0] * rect.height() + t[1] * scale,
        ),
        Pos2::new(
            rect.right() - rr[0] * rect.width() - rr[1] * scale,
            rect.bottom() - b[0] * rect.height() - b[1] * scale,
        ),
    )
}

/// The content box of an object `own` local px big (its Size resolved,
/// before UIScale), in local px: where it starts (its left and top UIPadding)
/// and its size, the padding's scale parts against `own`, subtracted in
/// float32 left then right as a Roblox client does (r-engine
/// gui/layout/pass.rs `place_child_resolved`). None when the padding is
/// wider than the object (its children use the content rect).
fn content_local(d: &Document, r: Ref, own: egui::Vec2) -> Option<(egui::Vec2, egui::Vec2)> {
    let Some(p) = child_of_class(d, r, "UIPadding") else {
        return Some((egui::Vec2::ZERO, own));
    };
    let side = |name: &str, along: f32| {
        let u = udim(d, p, name);
        u[0] * along + u[1]
    };
    let (left, top) = (side("PaddingLeft", own.x), side("PaddingTop", own.y));
    let w = (own.x - left) - side("PaddingRight", own.x);
    let h = (own.y - top) - side("PaddingBottom", own.y);
    (w >= 0.0 && h >= 0.0).then(|| (egui::vec2(left, top), egui::vec2(w, h)))
}

/// The local size `r`'s children size against, as the walk carries it down
/// (`Walk::object`), worked out from the document alone for a script's read
/// between walks (`gui::layout_slots`): its Size against its parent's, before
/// UIScale, less its padding. Known only down a chain of plain objects from
/// one sized by offsets alone (an object sized by Scale under a ScreenGui, a
/// laid out, automatic or constrained one, or a canvas ends it: None).
pub(super) fn read_content_basis(d: &Document, r: Ref) -> Option<egui::Vec2> {
    fn own(d: &Document, r: Ref, depth: usize) -> Option<egui::Vec2> {
        let class = d.class_of(r)?;
        if depth > 64
            || !doc::is_a(&class, "GuiObject")
            || class == "ScrollingFrame"
            || enum_u32(eff_prop(d, r, "AutomaticSize")).unwrap_or(0) != 0
            || ["UISizeConstraint", "UIAspectRatioConstraint"].iter().any(|c| child_of_class(d, r, c).is_some())
        {
            return None;
        }
        let parent = d.dom.get_by_ref(r)?.parent();
        if ["UIListLayout", "UIGridLayout", "UITableLayout", "UIPageLayout"].iter().any(|c| child_of_class(d, parent, c).is_some()) {
            return None;
        }
        let s = udim2(d, r, "Size");
        if s[0] == 0.0 && s[2] == 0.0 {
            return Some(egui::vec2(s[1].abs(), s[3].abs()));
        }
        let above = own(d, parent, depth + 1).and_then(|o| content_local(d, parent, o))?.1;
        let (along_x, along_y) = match enum_u32(eff_prop(d, r, "SizeConstraint")) {
            Some(1) => (above.x, above.x),
            Some(2) => (above.y, above.y),
            _ => (above.x, above.y),
        };
        Some(egui::vec2((s[0] * along_x + s[1]).abs(), (s[2] * along_y + s[3]).abs()))
    }
    own(d, r, 0).and_then(|o| content_local(d, r, o)).map(|(_, size)| size)
}

/// A frame a measure looks through to what it holds (`Sizer::held_extent`):
/// a plain GuiObject, not text, a canvas, automatic, constrained, scaled or
/// laying its children out.
fn plain_holder(d: &Document, k: Ref) -> bool {
    d.class_of(k).is_some_and(|c| doc::is_a(&c, "GuiObject") && !matches!(c.as_str(), "ScrollingFrame" | "TextLabel" | "TextButton" | "TextBox"))
        && enum_u32(eff_prop(d, k, "AutomaticSize")).unwrap_or(0) == 0
        && ["UIListLayout", "UIGridLayout", "UITableLayout", "UIPageLayout", "UISizeConstraint", "UIAspectRatioConstraint", "UIScale"]
            .iter()
            .all(|c| child_of_class(d, k, c).is_none())
}

/// A UIListLayout `lay` laying out `items` with none of its flex settings
/// (Wraps, HorizontalFlex, VerticalFlex, ItemLineAlignment) and items sized
/// by their own Size alone (no AutomaticSize, size or aspect constraint,
/// UIScale or UIFlexItem): `Walk::place_children` lays those out exactly in
/// float32 local units.
fn simple_list(d: &Document, lay: Ref, items: &[Ref]) -> bool {
    !boolp(d, lay, "Wraps", false)
        && ["HorizontalFlex", "VerticalFlex", "ItemLineAlignment"].iter().all(|p| enum_u32(eff_prop(d, lay, p)).unwrap_or(0) == 0)
        && items.iter().all(|k| {
            enum_u32(eff_prop(d, *k, "AutomaticSize")).unwrap_or(0) == 0
                && ["UISizeConstraint", "UIAspectRatioConstraint", "UIScale", "UIFlexItem"].iter().all(|c| child_of_class(d, *k, c).is_none())
        })
}

/// Roblox multiline text height: `LineHeight` scales the spacing between lines
/// only, not the final line's height (`(rows - 1) * size * line_height + size`).
pub(super) fn text_rows_height(rows: usize, size: f32, line_height: f32) -> f32 {
    if rows <= 1 {
        size
    } else {
        (rows - 1) as f32 * size * line_height + size
    }
}

/// How many of a wrapped plain text's `rows` its TextBounds count in a box
/// `clip` tall: those that fit (at least one). A Roblox 0.747 client: a
/// wrapped AutomaticSize Y label, one glyph a line in a frame it may grow 100
/// px into, is 100 tall with TextBounds 100 (five lines of 20 px), RUR
/// fixtures/layout-autotext-matrix.luau; r-engine `compute_size` lays the
/// text out in the height it may take (credit: the Anime-Vanguards
/// r-interface project).
pub(super) fn shown_rows(rows: usize, size: f32, line_height: f32, clip: f32) -> usize {
    if !clip.is_finite() {
        return rows;
    }
    (2..=rows).take_while(|&k| text_rows_height(k, size, line_height) <= clip + 0.5).last().unwrap_or(1.min(rows))
}

/// How far an object at `at` along an axis of `room` may grow: the room past
/// its position, drawn toward the room before it as its AnchorPoint `anchor`
/// moves to the far edge (all of it at 1; the rule the Anime-Vanguards
/// r-interface project measured, RUR layout-probe-autoavail).
fn room_to_grow(room: f32, at: f32, anchor: f32) -> f32 {
    let pull = anchor.clamp(0.0, 1.0);
    if pull == 1.0 {
        return at;
    }
    if room.is_infinite() {
        return room;
    }
    let past = room - at;
    past + pull * (at - past)
}

/// Applies `UISizeConstraint` and `UIAspectRatioConstraint` children of a
/// `UIGridLayout` to its computed cell size `(cw, ch)`.
fn apply_cell_constraints(
    d: &Document,
    lay: Ref,
    mut cw: f32,
    mut ch: f32,
    scale: f32,
    container: egui::Vec2,
) -> (f32, f32) {
    if let Some(c) = child_of_class(d, lay, "UISizeConstraint") {
        let min = vec2(d, c, "MinSize", [0.0, 0.0]);
        let max = vec2(d, c, "MaxSize", [f32::INFINITY, f32::INFINITY]);
        if min[0] <= max[0] && min[1] <= max[1] {
            cw = cw.clamp(constraint_bound(min[0], scale), constraint_bound(max[0], scale));
            ch = ch.clamp(constraint_bound(min[1], scale), constraint_bound(max[1], scale));
        }
    }
    if let Some(c) = child_of_class(d, lay, "UIAspectRatioConstraint") {
        let ratio = num(d, c, "AspectRatio", 1.0).max(1e-3);
        if enum_u32(eff_prop(d, c, "AspectType")) == Some(1) {
            if enum_u32(eff_prop(d, c, "DominantAxis")) == Some(1) {
                cw = ch * ratio;
            } else {
                ch = cw / ratio;
            }
            if container.x > 0.0 && cw > container.x {
                cw = container.x;
                ch = cw / ratio;
            }
            if container.y > 0.0 && ch > container.y {
                ch = container.y;
                cw = ch * ratio;
            }
        } else if cw / ch.max(1e-3) > ratio {
            cw = ch * ratio;
        } else {
            ch = cw / ratio;
        }
    }
    (cw, ch)
}

/// A `UIGridLayout` item with its own `UISizeConstraint` /
/// `UIAspectRatioConstraint`: the cell's size constrained (the size
/// constraint first, then the ratio), centred in the cell, whatever the
/// item's own Size, Position and AnchorPoint (Studio 0.747: REE
/// tools/parity/expected/gui_grid_constraints.txt "ImageButton ratio 1 | 80 80
/// @ 10 0", "ratio 1 and max 60 wide | 60 60 @ 20 10").
fn grid_item_rect(d: &Document, k: Ref, cell: Rect, scale: f32) -> Rect {
    let size_c = child_of_class(d, k, "UISizeConstraint");
    let ratio_c = child_of_class(d, k, "UIAspectRatioConstraint");
    if size_c.is_none() && ratio_c.is_none() {
        return cell;
    }
    let (mut w, mut h) = (cell.width(), cell.height());
    if let Some(c) = size_c {
        let min = vec2(d, c, "MinSize", [0.0, 0.0]);
        let max = vec2(d, c, "MaxSize", [f32::INFINITY, f32::INFINITY]);
        if min[0] <= max[0] && min[1] <= max[1] {
            w = w.clamp(constraint_bound(min[0], scale), constraint_bound(max[0], scale));
            h = h.clamp(constraint_bound(min[1], scale), constraint_bound(max[1], scale));
        }
    }
    if let Some(c) = ratio_c {
        let ratio = num(d, c, "AspectRatio", 1.0).max(1e-3);
        if enum_u32(eff_prop(d, c, "AspectType")) == Some(1) {
            if enum_u32(eff_prop(d, c, "DominantAxis")) == Some(1) {
                w = h * ratio;
            } else {
                h = w / ratio;
            }
        } else if w / h.max(1e-3) > ratio {
            w = h * ratio;
        } else {
            h = w / ratio;
        }
    }
    Rect::from_min_size(
        Pos2::new(cell.left() + (cell.width() - w) * 0.5, cell.top() + (cell.height() - h) * 0.5),
        egui::vec2(w, h),
    )
}

/// Sort children of a `UIGridStyleLayout` according to `SortOrder` (0 Name, 1 Custom, 2 LayoutOrder).
fn sort_layout_order(d: &Document, lay: Ref, sort_order: u32, order: &mut Vec<Ref>) {
    match sort_order {
        0 => order.sort_by_key(|k| name_of(d, *k)),
        1 => {
            if let Some(custom) = super::share().custom_sorts.get(&lay) {
                let rank: HashMap<Ref, usize> = custom
                    .iter()
                    .enumerate()
                    .map(|(i, &r)| (r, i))
                    .collect();
                let fallback = custom.len();
                order.sort_by_key(|k| rank.get(k).copied().unwrap_or(fallback));
            }
        }
        2 => order.sort_by_key(|k| num(d, *k, "LayoutOrder", 0.0) as i64),
        _ => {}
    }
}

/// Compute `(span_x, span_y)` in grid cells for a `UIGridLayout` child that has
/// its own `UISizeConstraint` or `UIAspectRatioConstraint`.
#[allow(clippy::too_many_arguments)]
fn grid_item_span(
    d: &Document,
    k: Ref,
    cw: f32,
    ch: f32,
    px: f32,
    py: f32,
    scale: f32,
    per_line: usize,
    vertical: bool,
) -> (usize, usize) {
    let k_scale = scale * child_of_class(d, k, "UIScale").map_or(1.0, |s| num(d, s, "Scale", 1.0));
    let mut want_w = cw;
    let mut want_h = ch;
    if let Some(sc) = child_of_class(d, k, "UISizeConstraint") {
        let min = vec2(d, sc, "MinSize", [0.0, 0.0]);
        let max = vec2(d, sc, "MaxSize", [f32::INFINITY, f32::INFINITY]);
        if min[0] <= max[0] && min[1] <= max[1] {
            let mn_x = constraint_bound(min[0], k_scale);
            let mn_y = constraint_bound(min[1], k_scale);
            if mn_x > want_w {
                want_w = mn_x;
            }
            if mn_y > want_h {
                want_h = mn_y;
            }
        }
    }
    let mut sx = if want_w > cw + 1e-3 {
        (((want_w + px) / (cw + px).max(1e-3)) - 1e-3).ceil().max(1.0) as usize
    } else {
        1
    };
    let mut sy = if want_h > ch + 1e-3 {
        (((want_h + py) / (ch + py).max(1e-3)) - 1e-3).ceil().max(1.0) as usize
    } else {
        1
    };
    if let Some(ar) = child_of_class(d, k, "UIAspectRatioConstraint") {
        let ratio = num(d, ar, "AspectRatio", 1.0).max(1e-3);
        let cur_w = sx as f32 * cw + sx.saturating_sub(1) as f32 * px;
        let cur_h = sy as f32 * ch + sy.saturating_sub(1) as f32 * py;
        if enum_u32(eff_prop(d, ar, "AspectType")) == Some(1) {
            if enum_u32(eff_prop(d, ar, "DominantAxis")) == Some(1) {
                let target_w = cur_h * ratio;
                if target_w > cur_w + 1e-3 {
                    sx = (((target_w + px) / (cw + px).max(1e-3)) - 1e-3).ceil().max(1.0) as usize;
                }
            } else {
                let target_h = cur_w / ratio;
                if target_h > cur_h + 1e-3 {
                    sy = (((target_h + py) / (ch + py).max(1e-3)) - 1e-3).ceil().max(1.0) as usize;
                }
            }
        }
    }
    let cap = per_line.max(1);
    if vertical {
        sy = sy.min(cap);
    } else {
        sx = sx.min(cap);
    }
    (sx.max(1), sy.max(1))
}

/// Pack grid items with per-item `(span_x, span_y)` into a 2D occupancy grid.
/// Returns `(placements: Vec<(col, row, span_x, span_y)>, total_cols, total_rows)`.
fn pack_grid_spans(
    spans: &[(usize, usize)],
    per_line: usize,
    vertical: bool,
) -> (Vec<(usize, usize, usize, usize)>, usize, usize) {
    let n = spans.len();
    if n == 0 {
        return (Vec::new(), 0, 0);
    }
    let per_line = per_line.max(1);
    let mut occ: Vec<Vec<bool>> = Vec::new();
    let mut out = Vec::with_capacity(n);
    let mut max_c = 0usize;
    let mut max_r = 0usize;
    for &(sx, sy) in spans {
        let (s_main, s_cross) = if vertical { (sy, sx) } else { (sx, sy) };
        let s_main = s_main.min(per_line).max(1);
        let s_cross = s_cross.max(1);
        let mut line = 0usize;
        let (line, slot) = 'search: loop {
            while occ.len() < line + s_cross {
                occ.push(vec![false; per_line]);
            }
            for slot in 0..=(per_line - s_main) {
                let mut free = true;
                'chk: for dl in 0..s_cross {
                    for ds in 0..s_main {
                        if occ[line + dl][slot + ds] {
                            free = false;
                            break 'chk;
                        }
                    }
                }
                if free {
                    for dl in 0..s_cross {
                        for ds in 0..s_main {
                            occ[line + dl][slot + ds] = true;
                        }
                    }
                    break 'search (line, slot);
                }
            }
            line += 1;
        };
        let (c, r) = if vertical { (line, slot) } else { (slot, line) };
        max_c = max_c.max(c + sx);
        max_r = max_r.max(r + sy);
        out.push((c, r, sx, sy));
    }
    (out, max_c, max_r)
}

/// Constrained flex distribution for `UITableLayout` tracks (`FillEmptySpaceRows` /
/// `FillEmptySpaceColumns`), growing or shrinking tracks to `avail` while respecting
/// per-track `[min, max]` bounds.
fn layout_table_tracks(sizes: &mut [f32], mins: &[f32], maxs: &[f32], avail: f32) {
    let n = sizes.len();
    if n == 0 || !avail.is_finite() {
        return;
    }
    let base: Vec<f32> = sizes.to_vec();
    for i in 0..n {
        if mins[i] <= maxs[i] {
            sizes[i] = sizes[i].clamp(mins[i], maxs[i]);
        }
    }
    let sum: f32 = sizes.iter().sum();
    if sum < avail - 1e-4 {
        let mut frozen = vec![false; n];
        for _ in 0..n {
            let cur: f32 = sizes.iter().sum();
            let rem = avail - cur;
            if rem <= 1e-4 {
                break;
            }
            let wsum: f32 = (0..n)
                .filter(|&i| !frozen[i])
                .map(|i| base[i].max(1e-3))
                .sum();
            if wsum <= 0.0 {
                break;
            }
            let mut clamped = false;
            for i in 0..n {
                if frozen[i] {
                    continue;
                }
                let want = sizes[i] + rem * base[i].max(1e-3) / wsum;
                if want > maxs[i] {
                    sizes[i] = maxs[i];
                    frozen[i] = true;
                    clamped = true;
                }
            }
            if !clamped {
                for i in 0..n {
                    if !frozen[i] {
                        sizes[i] += rem * base[i].max(1e-3) / wsum;
                    }
                }
                break;
            }
        }
    } else if sum > avail + 1e-4 {
        let mut frozen = vec![false; n];
        for _ in 0..n {
            let cur: f32 = sizes.iter().sum();
            let over = cur - avail;
            if over <= 1e-4 {
                break;
            }
            let wsum: f32 = (0..n)
                .filter(|&i| !frozen[i] && sizes[i] > mins[i] + 1e-4)
                .map(|i| sizes[i].max(1e-3))
                .sum();
            if wsum <= 0.0 {
                break;
            }
            let mut clamped = false;
            for i in 0..n {
                if frozen[i] || sizes[i] <= mins[i] + 1e-4 {
                    continue;
                }
                let want = sizes[i] - over * sizes[i].max(1e-3) / wsum;
                if want < mins[i] {
                    sizes[i] = mins[i];
                    frozen[i] = true;
                    clamped = true;
                }
            }
            if !clamped {
                for i in 0..n {
                    if !frozen[i] && sizes[i] > mins[i] + 1e-4 {
                        sizes[i] -= over * sizes[i].max(1e-3) / wsum;
                    }
                }
                break;
            }
        }
    }
}

/// Signed slot offset of page `i` relative to `cur` in a `Circular` `UIPageLayout`
/// of `n` pages. Moving forward (`dir > 0`) keeps `n/2` positive (`0,1,2,-1` for
/// `n=4`); initial or backward (`dir <= 0`) wraps `(n+1)/2` negative (`0,1,-2,-1`).
fn wrap_page_slot(i: usize, cur: usize, n: usize, dir: i8) -> i32 {
    if n == 0 {
        return 0;
    }
    let d = ((i as i32 - cur as i32).rem_euclid(n as i32)) as usize;
    let wrap_neg = if dir > 0 {
        d > n / 2
    } else {
        d >= (n + 1) / 2
    };
    if wrap_neg {
        d as i32 - n as i32
    } else {
        d as i32
    }
}

/// 2D affine map (turns of rotated GuiObjects).
#[derive(Clone, Copy, Debug)]
pub(super) struct Aff {
    m: [f32; 4],
    t: [f32; 2],
}

impl Aff {
    pub(super) const ID: Aff = Aff {
        m: [1.0, 0.0, 0.0, 1.0],
        t: [0.0, 0.0],
    };
    pub(super) fn apply(&self, p: Pos2) -> Pos2 {
        Pos2::new(
            self.m[0] * p.x + self.m[1] * p.y + self.t[0],
            self.m[2] * p.x + self.m[3] * p.y + self.t[1],
        )
    }
    /// `self` first, then `o`.
    pub(super) fn then(&self, o: &Aff) -> Aff {
        let m = [
            o.m[0] * self.m[0] + o.m[1] * self.m[2],
            o.m[0] * self.m[1] + o.m[1] * self.m[3],
            o.m[2] * self.m[0] + o.m[3] * self.m[2],
            o.m[2] * self.m[1] + o.m[3] * self.m[3],
        ];
        let t = o.apply(Pos2::new(self.t[0], self.t[1]));
        Aff { m, t: [t.x, t.y] }
    }
    pub(super) fn translate(delta: egui::Vec2) -> Aff {
        Aff { m: [1.0, 0.0, 0.0, 1.0], t: [delta.x, delta.y] }
    }
    pub(super) fn scale(sx: f32, sy: f32) -> Aff {
        Aff { m: [sx, 0.0, 0.0, sy], t: [0.0, 0.0] }
    }
    fn rotate_about(c: Pos2, deg: f32) -> Aff {
        let (s, co) = deg.to_radians().sin_cos();
        Aff {
            m: [co, -s, s, co],
            t: [c.x - co * c.x + s * c.y, c.y - s * c.x - co * c.y],
        }
    }
    pub(super) fn same(&self, o: &Aff) -> bool {
        self.m.iter().zip(&o.m).all(|(a, b)| (a - b).abs() <= 1e-5)
            && self.t.iter().zip(&o.t).all(|(a, b)| (a - b).abs() <= 1e-3)
    }
    pub(super) fn is_id(&self) -> bool {
        self.m == [1.0, 0.0, 0.0, 1.0] && self.t == [0.0, 0.0]
    }
    pub(super) fn inverse(&self) -> Option<Aff> {
        let det = self.m[0] * self.m[3] - self.m[1] * self.m[2];
        if det.abs() < 1e-6 {
            return None;
        }
        let inv = 1.0 / det;
        let m = [self.m[3] * inv, -self.m[1] * inv, -self.m[2] * inv, self.m[0] * inv];
        let tx = -(m[0] * self.t[0] + m[1] * self.t[1]);
        let ty = -(m[2] * self.t[0] + m[3] * self.t[1]);
        Some(Aff { m, t: [tx, ty] })
    }
}

/// Cached tessellation of an `Item` (shared across memo replays).
pub(super) struct CachedTess {
    /// Unexpanded visual bounds (after `aff`), used for exact `clip.contains_rect` checks.
    pub raw_b: Rect,
    /// 1-px expanded bounds (after `aff`), used for conservative screen-culling.
    pub cull_b: Rect,
    /// Unclipped turned mesh.
    pub base_mesh: Arc<Mesh>,
    /// Pre-clipped mesh cached for `(recorded_clip, rot_clips)` at `offset == Vec2::ZERO`
    /// so stationary clipped items reuse `Arc<Mesh>` with zero clones or `clip_mesh` calls.
    pub clipped_at_zero: Option<(Rect, Option<Arc<Mesh>>)>,
}

/// One shape in canvas space with its clip, turn and draw order.
#[derive(Clone)]
pub(super) struct Item {
    pub shape: Shape,
    /// Precomputed `shape.visual_bounding_rect()` (unturned, before `offset`).
    pub local_bounds: Rect,
    pub clip: Rect,
    /// Intersection of `ClipsDescendants` rects strictly inside the owning
    /// `Memo` (never polluted by ancestor viewport clips), or `Rect::EVERYTHING`.
    pub inner_clip: Rect,
    /// Canvas-space half-planes `[nx, ny, d]` (`nx*x + ny*y + d >= 0` inside)
    /// from rotated `ClipsDescendants` / `CanvasGroup` ancestors, if any.
    pub rot_clips: Option<Arc<[[f32; 3]]>>,
    pub aff: Aff,
    /// Translation applied to `shape`/`tess` when replayed from a shifted
    /// translation-invariant `Memo` (e.g., inside a scrolled `ScrollingFrame`).
    pub offset: egui::Vec2,
    pub z: i32,
    pub seq: usize,
    /// The object that drew it.
    pub by: Ref,
    /// Its unclipped canvas bounds and triangles (turned, before `clip` and
    /// `offset`) once tessellated; shared with the memo it is replayed from, so
    /// a scrolled or replayed item is tessellated once (None: draws nothing).
    pub tess: Arc<std::sync::OnceLock<Option<CachedTess>>>,
}

/// A clickable / hoverable object found while drawing (canvas space).
#[derive(Clone)]
pub(super) struct LocalHit {
    pub r: Ref,
    pub rect: Rect,
    pub aff: Aff,
    pub clip: Option<Rect>,
    /// Intersection of `ClipsDescendants` rects strictly inside the owning `Memo`.
    pub inner_clip: Rect,
    pub corner: [f32; 4],
    pub button: bool,
    pub textbox: bool,
    pub sink: bool,
    pub scrolling: bool,
    pub scroll_left: bool,
    pub scroll_thickness: f32,
    pub page_layout: Option<(Ref, bool, bool, bool)>,
    /// Draggable (with Active), or holds an enabled UIDragDetector.
    pub drag: bool,
    /// Drew something of its own (background, image, text, stroke…); an
    /// empty transparent container isn't picked by edit-mode clicks.
    pub painted: bool,
    /// Its ZIndex under a Global ZIndexBehavior root (0 otherwise): a
    /// Global root's hits are ordered by it as its drawing is.
    pub z: i32,
}

/// Cached scroll-invariant layout & `AutomaticCanvasSize` data for a
/// `ScrollingFrame`, preserved across `CanvasPosition`-only changes so
/// scrolling skips both `content_size_in` calls and `place_children`.
pub(super) struct ScrollLayoutCache {
    frame_size: [u32; 2],
    parent_size: [u32; 2],
    scale: u32,
    acs: u32,
    canvas: egui::Vec2,
    window: egui::Vec2,
    floor: egui::Vec2,
    bars: egui::Vec2,
    show_v: bool,
    show_h: bool,
    inset_v: f32,
    inset_h: f32,
    local_bar: f32,
    sf_border: f32,
    /// Direct GuiObject children in sorted draw order (under Sibling ZIndex).
    sorted_kids: Vec<Ref>,
    /// Child placements relative to `inner_canvas.min` (un-scrolled canvas origin),
    /// paired with exact `laid_sizes` when set by `place_children`.
    placed_local: rustc_hash::FxHashMap<Ref, (Rect, Option<egui::Vec2>)>,
    /// Layout modifier `GuiBox` entries emitted by `place_children` (e.g. `UIListLayout.AbsoluteContentSize`).
    layout_boxes: Vec<(Ref, GuiBox)>,
    /// Reads and child-list dependencies recorded by `children_in` + `place_children`.
    reads: Vec<(Ref, Ref)>,
    kids: Vec<Ref>,
    /// True if `r` has any `Path2D` children (those fall back to full `paths2d`).
    has_paths2d: bool,
    /// `auto_bases` and `carries` entries produced by `AutomaticCanvasSize` and
    /// `place_children` for descendants of this `ScrollingFrame`, restored on
    /// `CanvasPosition`-only scroll hits so newly revealed children lay out accurately.
    auto_bases: Vec<(Ref, egui::Vec2)>,
    carries: Vec<(Ref, [Option<f32>; 2])>,
    /// Inner canvas dimensions `(width, height)` that `placed_local` was computed for.
    inner_size: [u32; 2],
    child_basis: Option<[u32; 2]>,
    global_z: bool,
}

/// Exact float32 placement recipe for a `Memo`'s own `GuiBox.pos` so shifted
/// replays (`delta != ZERO`) reproduce the cold walk's exact IEEE-754 rounding
/// (including the centre round-trip `((abs_min + size/2) - size/2) + abs_offset`).
#[derive(Clone, Copy)]
enum OwnBoxPos {
    /// `laid.is_some()`: `abs_min = live_origin`.
    Laid,
    /// `laid.is_none() && local.is_some()`: `abs_min = (live_origin + rel_at) - anchor_off`.
    Local { rel_at: [f32; 2], anchor_off: [f32; 2] },
    /// `laid.is_none() && local.is_none()`: `abs_min = ((live_origin + p_scale) + p_off) - anchor_off`.
    Parent { p_scale: [f32; 2], p_off: [f32; 2], anchor_off: [f32; 2] },
}

impl OwnBoxPos {
    #[inline]
    fn abs_min(self, live_origin: Pos2) -> Pos2 {
        match self {
            Self::Laid => live_origin,
            Self::Local { rel_at, anchor_off } => Pos2::new(
                (live_origin.x + rel_at[0]) - anchor_off[0],
                (live_origin.y + rel_at[1]) - anchor_off[1],
            ),
            Self::Parent { p_scale, p_off, anchor_off } => Pos2::new(
                ((live_origin.x + p_scale[0]) + p_off[0]) - anchor_off[0],
                ((live_origin.y + p_scale[1]) + p_off[1]) - anchor_off[1],
            ),
        }
    }
}

/// A drawn GuiObject's output from its last walk, in order: runs of its own
/// pieces (shapes, hit boxes, layout boxes, what it read) and its children,
/// each kept in its own `Memo`. Valid while the walk would reach it with the
/// same translation-invariant inputs (`key`) and no journal mark touched it or
/// anything under it.
pub(super) struct Memo {
    key: [u32; 22],
    /// Anchor origin (`laid.min` if laid, else `parent.min`) when recorded.
    origin: Pos2,
    /// Exact float32 placement recipe for this node's own `GuiBox`.
    own_box_pos: Option<OwnBoxPos>,
    /// Clip rect when recorded (used to check whether any recorded items were
    /// culled by the clip or whether a shifted replay can reuse them directly).
    recorded_clip: Rect,
    /// `dn.aff.t` when recorded (verifies pure-translation affine consistency
    /// when replaying rotated hierarchies).
    recorded_aff_t: [f32; 2],
    /// True if this node or any descendant skipped painting/walking due to clip
    /// culling when recorded; a replay whose live clip intersects `culled_bounds`
    /// must re-walk so scrolled-in elements draw.
    had_cull: bool,
    /// Conservative visual bounds of this subtree relative to `origin`.
    local_visual_bounds: Rect,
    /// Conservative bounds of this subtree's clip-culled region relative to `origin`.
    local_cull_bounds: Rect,
    /// True if any item in this subtree requires an exact origin match on replay
    /// (e.g. rotated clips or fullscreen notch extension).
    needs_exact_origin: bool,
    pub(super) segs: Vec<Seg>,
}

pub(super) enum Seg {
    Own {
        items: Vec<Item>,
        hits: Vec<LocalHit>,
        boxes: Vec<(Ref, GuiBox)>,
        reads: Vec<(Ref, Ref)>,
        kids: Vec<Ref>,
        vfs: Vec<(Ref, [u32; 2], egui::TextureId)>,
    },
    Child {
        r: Ref,
        parent: Rect,
        laid: Option<Rect>,
        dn: Down,
        inner_clip: Rect,
        canvas: Option<egui::Vec2>,
    },
}

/// A memo being written: where its current run of own pieces starts.
pub(super) struct Rec {
    start: [usize; 6],
    clip_depth: usize,
    segs: Vec<Seg>,
    no_cache: Option<&'static str>,
    has_rot_clip: bool,
    had_cull: bool,
    needs_exact_origin: bool,
    own_box_pos: Option<OwnBoxPos>,
    visual_bounds: Rect,
    cull_bounds: Rect,
}

/// Laying out one GUI root.
pub(super) struct Walk<'a, 'b> {
    pub gui: &'a mut Gui,
    pub ctx: &'a egui::Context,
    pub input: &'a mut DrawIn<'b>,
    pub items: Vec<Item>,
    pub hits: Vec<LocalHit>,
    pub seq: usize,
    /// Every layout written, to keep for frames this GUI isn't walked.
    pub boxes: Vec<(Ref, GuiBox)>,
    pub global_z: bool,
    /// Added to canvas positions for AbsolutePosition (ScreenGui inset).
    pub abs_offset: [f32; 2],
    /// A ScreenGui's canvas origin on screen.
    pub screen: Option<Pos2>,
    /// SafeAreaCompatibility.FullscreenExtension: (safe_area, full_screen) in
    /// canvas coordinates when a simulated device has notch/home-bar insets.
    pub fullscreen_ext: Option<(Rect, Rect)>,
    /// The object being walked (none at the root): who reads what.
    pub cur: Ref,
    /// Memos being written, innermost last; and replay depth.
    pub rec: Vec<Rec>,
    pub replaying: u32,
    /// Stack of raw (un-truncated) `ClipsDescendants` rects pushed by active
    /// ancestors during this walk so inner clips stay translation-invariant.
    pub clip_stack: Vec<Rect>,
    /// Pre-computed cell rects from a parent `UITableLayout`, consumed when
    /// walking each row/column strip's direct children.
    pub table_cells: HashMap<Ref, Rect>,
}

/// Inherited while walking down the tree.
#[derive(Clone, Copy)]
pub(super) struct Down {
    pub aff: Aff,
    pub clip: Rect,
    pub alpha: f32,
    pub tint: [f32; 3],
    /// UIScale so far (offsets, text sizes and strokes grow with it).
    pub scale: f32,
    pub z: i32,
    /// The ancestors' Rotation summed (AbsoluteRotation adds its own).
    pub turn: f32,
}

impl Walk<'_, '_> {
    /// rustudio extension (not Studio): Roblox's chat input bar only takes
    /// clicks on its one-line TextBox, a thin strip inside the pill's
    /// padding. A press anywhere on the pill (ExperienceChat's InputGroup)
    /// focuses that TextBox here. The send button is drawn later, so its own
    /// hit stays on top.
    fn chat_pill_hit(&mut self, d: &Document, tb: Ref) {
        let parent = |r: Ref| d.dom.get_by_ref(r).map(|i| i.parent()).filter(|p| p.is_some());
        let named = |r: Ref, n: &str| name_of(d, r) == n;
        let group = parent(tb)
            .filter(|r| named(*r, "InputGroup"))
            .or_else(|| {
                let tbc = parent(tb).filter(|r| named(*r, "TextBoxContainer"))?;
                let tc = parent(tbc).filter(|r| named(*r, "TextContainer"))?;
                parent(tc).filter(|r| named(*r, "InputGroup"))
            });
        let Some(group) = group else { return };
        let mut a = Some(group);
        let mut in_chat = false;
        while let Some(r) = a {
            if named(r, "ExperienceChat") {
                in_chat = true;
                break;
            }
            a = parent(r);
        }
        if !in_chat {
            return;
        }
        let Some(pill) = self.hits.iter().rev().find(|h| h.r == group).cloned() else { return };
        self.hits.push(LocalHit { r: tb, button: false, textbox: true, sink: true, drag: false, painted: false, ..pill });
    }

    #[inline]
    pub(super) fn current_inner_clip(&self) -> Rect {
        let Some(top) = self.rec.last() else {
            return Rect::EVERYTHING;
        };
        let mut c = Rect::EVERYTHING;
        for &r in &self.clip_stack[top.clip_depth.min(self.clip_stack.len())..] {
            c = c.intersect(r);
        }
        c
    }

    fn push(&mut self, shape: Shape, dn: &Down) {
        self.seq += 1;
        let local_bounds = shape.visual_bounding_rect();
        let inner_clip = self.current_inner_clip();
        self.items.push(Item {
            shape,
            local_bounds,
            clip: dn.clip,
            inner_clip,
            rot_clips: self.gui.rot_clips_arc.clone(),
            aff: dn.aff,
            offset: egui::Vec2::ZERO,
            z: dn.z,
            seq: self.seq,
            by: self.cur,
            tess: Default::default(),
        });
    }

    /// Lays out and draws the GuiObject children of `parent` inside `content`.
    pub(super) fn children(&mut self, parent: Ref, content: Rect, dn: Down) {
        self.children_in(parent, content, dn, None);
    }

    fn children_in(&mut self, parent: Ref, content: Rect, dn: Down, canvas: Option<egui::Vec2>) {
        let d = self.input.doc;
        // Folders organize GUI descendants without introducing a layout box.
        // Skip script/data-only Folders (e.g. CoreGui.RobloxGui.Modules with
        // 2,250+ ModuleScripts) using a per-tree_revision memo; `cache_marks`
        // walks Folder ancestors on Mark::Tree so inserting a GuiObject into a
        // previously skipped Folder still invalidates this root.
        fn folder_has_gui(d: &Document, folder: Ref, cache: &mut rustc_hash::FxHashMap<Ref, bool>) -> bool {
            if let Some(&v) = cache.get(&folder) {
                return v;
            }
            let mut has = false;
            if let Some(inst) = d.dom.get_by_ref(folder) {
                for &child in inst.children() {
                    match d.class_of(child).as_deref() {
                        Some("Folder") => {
                            if folder_has_gui(d, child, cache) {
                                has = true;
                                break;
                            }
                        }
                        Some(class) if doc::is_a(class, "GuiObject") => {
                            has = true;
                            break;
                        }
                        _ => {}
                    }
                }
            }
            cache.insert(folder, has);
            has
        }
        fn gui_children(d: &Document, parent: Ref, out: &mut Vec<Ref>, gui: &mut Gui, by: Ref) {
            gui.walk_kids.push(parent);
            let Some(inst) = d.dom.get_by_ref(parent) else { return };
            for &child in inst.children() {
                match d.class_of(child).as_deref() {
                    Some("Folder") => {
                        gui.walk_reads.push((child, by));
                        if folder_has_gui(d, child, &mut gui.folder_has_gui) {
                            gui_children(d, child, out, gui, by);
                        } else {
                            gui.walk_kids.push(child);
                        }
                    }
                    Some(class) if doc::is_a(class, "GuiObject") => {
                        gui.walk_reads.push((child, by));
                        out.push(child);
                    }
                    Some(class) if by.is_none() && (matches!(class, "Path2D" | "ParticleEmitter2D") || doc::is_a(class, "UIBase")) => {
                        gui.walk_reads.push((child, by));
                    }
                    _ => {}
                }
            }
        }
        let rev = (d.id, d.tree_revision);
        if self.gui.folder_has_gui_rev != rev {
            self.gui.folder_has_gui.clear();
            self.gui.folder_has_gui_rev = rev;
        }
        let pnode = self.gui.node_of(d, parent);
        let has_gui_kids = pnode.is_none_or(|n| (n.mods & mod_mask::HAS_GUI_CHILDREN) != 0);
        let has_layout = pnode.is_none_or(|n| (n.mods & mod_mask::HAS_LAYOUT) != 0);
        let has_paths = pnode.is_none_or(|n| (n.mods & mod_mask::PATH2D) != 0);
        if !has_gui_kids && !has_layout && !has_paths && self.table_cells.is_empty() {
            self.gui.walk_kids.push(parent);
            return;
        }
        let mut kids = Vec::new();
        if has_gui_kids {
            gui_children(d, parent, &mut kids, self.gui, self.cur);
        } else {
            self.gui.walk_kids.push(parent);
        }
        let placed = if has_layout || !self.table_cells.is_empty() {
            self.place_children(parent, content, dn.scale, false, canvas)
        } else {
            rustc_hash::FxHashMap::default()
        };
        // Under ZIndexBehavior.Sibling, siblings draw and hit-test in ZIndex
        // order (ties by child order). Under ZIndexBehavior.Global, items and
        // hits are stably sorted by ZIndex across the entire root after walking,
        // so walking children in DOM order preserves equal-ZIndex tree order
        // (preventing a lower-ZIndex container's higher-ZIndex child buttons
        // from being pushed behind an earlier sibling with the same ZIndex).
        let mut sorted = kids;
        if !self.global_z && sorted.len() > 1 {
            sorted.sort_by_cached_key(|&k| self.gui.node_of(d, k).map_or(1, |n| n.z_index));
        }
        for k in sorted {
            self.object_memo(k, content, placed.get(&k).copied(), dn, canvas);
        }
        // Path2D children of GuiBase2d containers (drawn over siblings in ZIndex order).
        if has_paths {
            self.paths2d(parent, content, &dn);
        }
    }

    /// Variant of `children_in` for `ScrollingFrame` that captures the sorted
    /// child order, local-space child placements (relative to `content.min`),
    /// and layout modifier boxes so `ScrollLayoutCache` can replay them on
    /// `CanvasPosition`-only scroll ticks without re-running `place_children`.
    fn children_in_scroll(
        &mut self,
        parent: Ref,
        content: Rect,
        dn: Down,
        canvas: Option<egui::Vec2>,
    ) -> (
        Vec<Ref>,
        rustc_hash::FxHashMap<Ref, (Rect, Option<egui::Vec2>)>,
        Vec<(Ref, GuiBox)>,
        Vec<(Ref, Ref)>,
        Vec<Ref>,
        Vec<(Ref, egui::Vec2)>,
        Vec<(Ref, [Option<f32>; 2])>,
        bool,
    ) {
        let reads_from = self.gui.walk_reads.len();
        let kids_from = self.gui.walk_kids.len();
        let boxes_from = self.boxes.len();
        let d = self.input.doc;
        fn folder_has_gui(d: &Document, folder: Ref, cache: &mut rustc_hash::FxHashMap<Ref, bool>) -> bool {
            if let Some(&v) = cache.get(&folder) {
                return v;
            }
            let mut has = false;
            if let Some(inst) = d.dom.get_by_ref(folder) {
                for &child in inst.children() {
                    match d.class_of(child).as_deref() {
                        Some("Folder") => {
                            if folder_has_gui(d, child, cache) {
                                has = true;
                                break;
                            }
                        }
                        Some(class) if doc::is_a(class, "GuiObject") => {
                            has = true;
                            break;
                        }
                        _ => {}
                    }
                }
            }
            cache.insert(folder, has);
            has
        }
        fn gui_children(d: &Document, parent: Ref, out: &mut Vec<Ref>, gui: &mut Gui, by: Ref) {
            gui.walk_kids.push(parent);
            let Some(inst) = d.dom.get_by_ref(parent) else { return };
            for &child in inst.children() {
                match d.class_of(child).as_deref() {
                    Some("Folder") => {
                        gui.walk_reads.push((child, by));
                        if folder_has_gui(d, child, &mut gui.folder_has_gui) {
                            gui_children(d, child, out, gui, by);
                        } else {
                            gui.walk_kids.push(child);
                        }
                    }
                    Some(class) if doc::is_a(class, "GuiObject") => {
                        gui.walk_reads.push((child, by));
                        out.push(child);
                    }
                    Some(class)
                        if by.is_none()
                            && (matches!(class, "Path2D" | "ParticleEmitter2D") || doc::is_a(class, "UIBase")) =>
                    {
                        gui.walk_reads.push((child, by));
                    }
                    _ => {}
                }
            }
        }
        let rev = (d.id, d.tree_revision);
        if self.gui.folder_has_gui_rev != rev {
            self.gui.folder_has_gui.clear();
            self.gui.folder_has_gui_rev = rev;
        }
        let mut kids = Vec::new();
        gui_children(d, parent, &mut kids, self.gui, self.cur);
        let placed = self.place_children(parent, content, dn.scale, false, canvas);
        let layout_boxes = self.boxes[boxes_from..].to_vec();
        let header_reads = self.gui.walk_reads[reads_from..].to_vec();
        let header_kids = self.gui.walk_kids[kids_from..].to_vec();
        let inv_origin = -content.min.to_vec2();
        let mut placed_local: rustc_hash::FxHashMap<Ref, (Rect, Option<egui::Vec2>)> =
            rustc_hash::FxHashMap::with_capacity_and_hasher(placed.len(), Default::default());
        for (&k, &rc) in &placed {
            let laid_sz = self.gui.laid_sizes.get(&k).copied();
            placed_local.insert(k, (rc.translate(inv_origin), laid_sz));
        }
        let is_under_parent = |mut r: Ref| -> bool {
            for _ in 0..64 {
                let Some(i) = d.dom.get_by_ref(r) else { return false };
                let p = i.parent();
                if p == parent {
                    return true;
                }
                if p.is_none() {
                    return false;
                }
                r = p;
            }
            false
        };
        let saved_auto_bases: Vec<(Ref, egui::Vec2)> = self
            .gui
            .auto_bases
            .iter()
            .filter(|&(&r, _)| is_under_parent(r))
            .map(|(&r, &b)| (r, b))
            .collect();
        let saved_carries: Vec<(Ref, [Option<f32>; 2])> = self
            .gui
            .carries
            .iter()
            .filter(|&(&r, _)| is_under_parent(r))
            .map(|(&r, &c)| (r, c))
            .collect();
        let mut sorted = kids;
        if !self.global_z && sorted.len() > 1 {
            sorted.sort_by_cached_key(|&k| self.gui.node_of(d, k).map_or(1, |n| n.z_index));
        }
        for &k in &sorted {
            self.object_memo(k, content, placed.get(&k).copied(), dn, canvas);
        }
        let has_paths2d = self
            .gui
            .node_of(d, parent)
            .is_some_and(|n| (n.mods & mod_mask::PATH2D) != 0);
        if has_paths2d {
            self.paths2d(parent, content, &dn);
        }
        (
            sorted,
            placed_local,
            layout_boxes,
            header_reads,
            header_kids,
            saved_auto_bases,
            saved_carries,
            has_paths2d,
        )
    }

    /// Computes layout slots and their content extent without visiting or painting the slots.
    /// `basis`: the content's local size when the walk carries it (`children_in`'s `canvas`).
    pub(super) fn place_children(&mut self, parent: Ref, content: Rect, scale: f32, reading: bool, basis: Option<egui::Vec2>) -> rustc_hash::FxHashMap<Ref, Rect> {
        let d = self.input.doc;
        let pnode = self.gui.node_of(d, parent);
        let (list_layout, page_layout, grid_layout, table_layout) = match pnode {
            Some(n) => (n.ui_list_layout, n.ui_page_layout, n.ui_grid_layout, n.ui_table_layout),
            None => (
                child_of_class(d, parent, "UIListLayout"),
                child_of_class(d, parent, "UIPageLayout"),
                child_of_class(d, parent, "UIGridLayout"),
                child_of_class(d, parent, "UITableLayout"),
            ),
        };
        let mut placed: rustc_hash::FxHashMap<Ref, Rect> = rustc_hash::FxHashMap::default();
        if list_layout.is_none() && page_layout.is_none() && grid_layout.is_none() && table_layout.is_none() && self.table_cells.is_empty() {
            return placed;
        }
        // UIGridStyleLayouts lay out only direct visible GuiObject children of
        // `parent` (not GuiObjects nested inside a Folder child, though those
        // are still rendered via `kids`).
        let mut direct_kids: Vec<Ref> = Vec::new();
        if let Some(pinst) = d.dom.get_by_ref(parent) {
            direct_kids.reserve(pinst.children().len());
            for &k in pinst.children() {
                if let Some(kn) = self.gui.node_of(d, k) {
                    if kn.visible && (kn.class != GuiClass::Other && kn.class != GuiClass::Folder
                        && !matches!(kn.class, GuiClass::ScreenGui | GuiClass::SurfaceGui | GuiClass::BillboardGui | GuiClass::DockWidgetPluginGui)
                        || d.class_of(k).is_some_and(|c| doc::is_a(&c, "GuiObject")))
                    {
                        direct_kids.push(k);
                    }
                }
            }
        }
        let mut from_table = false;
        if !self.table_cells.is_empty() {
            for k in &direct_kids {
                if let Some(rc) = self.table_cells.remove(k) {
                    placed.insert(*k, rc);
                    from_table = true;
                }
            }
        }
        if !from_table {
        if let Some(lay) = grid_layout.or(table_layout).or(page_layout).or(list_layout) {
            let mut order: Vec<Ref> = direct_kids;
            // SortOrder: Name 0, Custom 1, LayoutOrder 2.
            let sort_order = enum_u32(eff_prop(d, lay, "SortOrder")).unwrap_or(2);
            sort_layout_order(d, lay, sort_order, &mut order);
            let halign = enum_u32(eff_prop(d, lay, "HorizontalAlignment")).unwrap_or(1); // Center 0, Left 1, Right 2
            let valign = enum_u32(eff_prop(d, lay, "VerticalAlignment")).unwrap_or(1); // Center 0, Top 1, Bottom 2
            let default_dir = if Some(lay) == page_layout { 0 } else { 1 };
            let vertical = enum_u32(eff_prop(d, lay, "FillDirection")).unwrap_or(default_dir) == 1;
            if Some(lay) == grid_layout {
                let cell = udim2(d, lay, "CellSize");
                let pad = udim2(d, lay, "CellPadding");
                let (cw, ch) = apply_cell_constraints(
                    d,
                    lay,
                    cell[0] * content.width() + cell[1] * scale,
                    cell[2] * content.height() + cell[3] * scale,
                    scale,
                    content.size(),
                );
                let px = pad[0] * content.width() + pad[1] * scale;
                let py = pad[2] * content.height() + pad[3] * scale;
                let max_cells = num(d, lay, "FillDirectionMaxCells", 0.0) as usize;
                let start_corner = enum_u32(eff_prop(d, lay, "StartCorner")).unwrap_or(0); // TL 0, TR 1, BL 2, BR 3
                let fit = if vertical {
                    ((content.height() + py) / (ch + py).max(1e-3) + 0.001).floor()
                } else {
                    ((content.width() + px) / (cw + px).max(1e-3) + 0.001).floor()
                };
                let mut per_line = (fit as usize).max(1);
                if max_cells > 0 {
                    per_line = per_line.min(max_cells);
                }
                let n = order.len();
                let spans: Vec<(usize, usize)> = order
                    .iter()
                    .map(|&k| {
                        self.gui.walk_kids.push(k);
                        grid_item_span(d, k, cw, ch, px, py, scale, per_line, vertical)
                    })
                    .collect();
                let any_multi = spans.iter().any(|&(sx, sy)| sx > 1 || sy > 1);
                let (placements, cols, rows) = if any_multi {
                    pack_grid_spans(&spans, per_line, vertical)
                } else {
                    let lines = n.div_ceil(per_line).max(1);
                    let (cols, rows) = if vertical {
                        (lines, per_line.min(n.max(1)))
                    } else {
                        (per_line.min(n.max(1)), lines)
                    };
                    let ps: Vec<(usize, usize, usize, usize)> = (0..n)
                        .map(|i| {
                            let (c, r) = if vertical {
                                (i / per_line, i % per_line)
                            } else {
                                (i % per_line, i / per_line)
                            };
                            (c, r, 1, 1)
                        })
                        .collect();
                    (ps, cols, rows)
                };
                let total_w = cols as f32 * cw + cols.saturating_sub(1) as f32 * px;
                let total_h = rows as f32 * ch + rows.saturating_sub(1) as f32 * py;
                let x0 = content.left()
                    + match halign {
                        0 => (content.width() - total_w) * 0.5,
                        2 => content.width() - total_w,
                        _ => 0.0,
                    };
                let y0 = content.top()
                    + match valign {
                        0 => (content.height() - total_h) * 0.5,
                        2 => content.height() - total_h,
                        _ => 0.0,
                    };
                let flip_x = matches!(start_corner, 1 | 3);
                let flip_y = matches!(start_corner, 2 | 3);
                // With the container's content carried in local units (`basis`),
                // its cells are worked out in float32 in those units and each
                // item is placed by its centre and sized from them, as a Roblox
                // 0.747 client does (RUR fixtures/layout-f32-grids.luau; r-engine
                // gui/layout/pass.rs `grid_layout`, `place_child_resolved`,
                // `locate`): f32(f32(content + f32(cx × s)) − f32(f32(w / 2) × s))
                // and f32(w × s), not the corners of rects built in absolute px.
                let exact = basis.filter(|_| {
                    !any_multi
                        && child_of_class(d, lay, "UIAspectRatioConstraint").is_none()
                        && child_of_class(d, lay, "UISizeConstraint").is_none()
                        && order.iter().all(|k| {
                            ["UISizeConstraint", "UIAspectRatioConstraint", "UIScale"].iter().all(|c| child_of_class(d, *k, c).is_none())
                        })
                });
                let exact_box = if let Some(b) = exact {
                    let (cell_w, cell_h) = (cell[0] * b.x + cell[1], cell[2] * b.y + cell[3]);
                    let (pad_x, pad_y) = (pad[0] * b.x + pad[1], pad[2] * b.y + pad[3]);
                    let (stride_x, stride_y) = (cell_w + pad_x, cell_h + pad_y);
                    let size = egui::vec2(stride_x - pad_x, stride_y - pad_y);
                    let fit = if vertical {
                        ((b.y + pad_y) / (cell_h + pad_y).max(1e-9) + 1e-5).floor()
                    } else {
                        ((b.x + pad_x) / (cell_w + pad_x).max(1e-9) + 1e-5).floor()
                    };
                    let mut per = (fit as usize).max(1);
                    if max_cells > 0 {
                        per = per.min(max_cells);
                    }
                    let lines = n.div_ceil(per).max(1);
                    let (columns, rows) = if vertical { (lines, per.min(n.max(1))) } else { (per.min(n.max(1)), lines) };
                    let grid_w = columns as f32 * stride_x - pad_x;
                    let grid_h = rows as f32 * stride_y - pad_y;
                    let start_x = match halign {
                        0 => (b.x - grid_w) * 0.5,
                        2 => b.x - grid_w,
                        _ => 0.0,
                    };
                    let start_y = match valign {
                        0 => (b.y - grid_h) * 0.5,
                        2 => b.y - grid_h,
                        _ => 0.0,
                    };
                    let half = size * 0.5;
                    let abs_size = size * scale;
                    let anchor = egui::vec2((0.5 * size.x) * scale, (0.5 * size.y) * scale);
                    for (i, k) in order.iter().enumerate() {
                        let (line, slot) = (i / per, i % per);
                        let (mut column, mut row) = if vertical { (line, slot) } else { (slot, line) };
                        if flip_x {
                            column = columns - 1 - column;
                        }
                        if flip_y {
                            row = rows - 1 - row;
                        }
                        let centre = egui::vec2(start_x + column as f32 * stride_x + half.x, start_y + row as f32 * stride_y + half.y);
                        let min = Pos2::new((content.min.x + centre.x * scale) - anchor.x, (content.min.y + centre.y * scale) - anchor.y);
                        placed.insert(*k, Rect::from_min_size(min, abs_size));
                        self.gui.laid_sizes.insert(*k, abs_size);
                    }
                    // (AbsoluteCellSize unscaled, AbsoluteContentSize the
                    // grid's local extent through the scale)
                    (n > 0).then(|| GuiBox {
                        size: [grid_w * scale, grid_h * scale],
                        canvas: Some([columns as f32, rows as f32]),
                        window: Some([cell_w, cell_h]),
                        ..Default::default()
                    })
                } else {
                    for (i, k) in order.iter().enumerate() {
                        let (mut c, mut r, sx, sy) = placements[i];
                        if flip_x {
                            c = cols.saturating_sub(c + sx);
                        }
                        if flip_y {
                            r = rows.saturating_sub(r + sy);
                        }
                        let w = sx as f32 * cw + sx.saturating_sub(1) as f32 * px;
                        let h = sy as f32 * ch + sy.saturating_sub(1) as f32 * py;
                        let cell = Rect::from_min_size(
                            Pos2::new(x0 + c as f32 * (cw + px), y0 + r as f32 * (ch + py)),
                            egui::vec2(w, h),
                        );
                        placed.insert(*k, grid_item_rect(d, *k, cell, scale));
                    }
                    None
                };
                let lay_box = exact_box.unwrap_or(GuiBox {
                    size: if n > 0 { [total_w, total_h] } else { [0.0, 0.0] },
                    canvas: Some(if n > 0 { [cols as f32, rows as f32] } else { [0.0, 0.0] }),
                    window: Some([cw / scale.max(1e-6), ch / scale.max(1e-6)]),
                    ..Default::default()
                });
                self.gui.layout.insert(lay, lay_box);
                self.boxes.push((lay, lay_box));
            } else if Some(lay) == table_layout {
                // MajorAxis: RowMajor 0, ColumnMajor 1; XOR with FillDirection (Vertical 1 vs Horizontal 0).
                let major_col = (enum_u32(eff_prop(d, lay, "MajorAxis")).unwrap_or(0) == 1) ^ !vertical;
                let fill_cols = boolp(d, lay, "FillEmptySpaceColumns", false);
                let fill_rows = boolp(d, lay, "FillEmptySpaceRows", false);
                let pad = udim2(d, lay, "Padding");
                let pad_x = pad[0] * content.width() + pad[1] * scale;
                let pad_y = pad[2] * content.height() + pad[3] * scale;
                let read_sc = |node: Ref| -> ([f32; 2], [f32; 2]) {
                    let k_scale = scale * child_of_class(d, node, "UIScale").map_or(1.0, |s| num(d, s, "Scale", 1.0));
                    if let Some(sc) = child_of_class(d, node, "UISizeConstraint") {
                        let mn = vec2(d, sc, "MinSize", [0.0, 0.0]);
                        let mx = vec2(d, sc, "MaxSize", [f32::INFINITY, f32::INFINITY]);
                        if mn[0] <= mx[0] && mn[1] <= mx[1] {
                            return (
                                [constraint_bound(mn[0], k_scale).max(0.0), constraint_bound(mn[1], k_scale).max(0.0)],
                                [constraint_bound(mx[0], k_scale), constraint_bound(mx[1], k_scale)],
                            );
                        }
                    }
                    ([0.0, 0.0], [f32::INFINITY, f32::INFINITY])
                };
                let mut strip_cells: Vec<(Ref, Vec<(Ref, egui::Vec2)>)> = Vec::with_capacity(order.len());
                let mut max_minor = 0usize;
                for &strip in &order {
                    self.gui.walk_kids.push(strip);
                    let mut cells: Vec<Ref> = children(d, strip)
                        .into_iter()
                        .filter(|c| {
                            d.class_of(*c).is_some_and(|k| doc::is_a(&k, "GuiObject"))
                                && boolp(d, *c, "Visible", true)
                        })
                        .collect();
                    sort_layout_order(d, lay, sort_order, &mut cells);
                    let measured: Vec<(Ref, egui::Vec2)> = cells
                        .into_iter()
                        .map(|c| {
                            self.gui.walk_reads.push((c, self.cur));
                            (c, self.own_size(c, content, scale, 0))
                        })
                        .collect();
                    max_minor = max_minor.max(measured.len());
                    strip_cells.push((strip, measured));
                }
                let n_strips = strip_cells.len();
                let (n_cols, n_rows) = if major_col { (n_strips, max_minor) } else { (max_minor, n_strips) };
                let mut col_w = vec![0.0f32; n_cols];
                let mut col_min = vec![0.0f32; n_cols];
                let mut col_max = vec![f32::INFINITY; n_cols];
                let mut row_h = vec![0.0f32; n_rows];
                let mut row_min = vec![0.0f32; n_rows];
                let mut row_max = vec![f32::INFINITY; n_rows];
                for (si, (strip, cells)) in strip_cells.iter().enumerate() {
                    let (smn, smx) = read_sc(*strip);
                    if major_col {
                        col_min[si] = col_min[si].max(smn[0]);
                        col_max[si] = col_max[si].min(smx[0]);
                    } else {
                        row_min[si] = row_min[si].max(smn[1]);
                        row_max[si] = row_max[si].min(smx[1]);
                    }
                    for (ci, (cell, sz)) in cells.iter().enumerate() {
                        let (c_idx, r_idx) = if major_col { (si, ci) } else { (ci, si) };
                        col_w[c_idx] = col_w[c_idx].max(sz.x);
                        row_h[r_idx] = row_h[r_idx].max(sz.y);
                        let (cmn, cmx) = read_sc(*cell);
                        col_min[c_idx] = col_min[c_idx].max(cmn[0]);
                        col_max[c_idx] = col_max[c_idx].min(cmx[0]);
                        row_min[r_idx] = row_min[r_idx].max(cmn[1]);
                        row_max[r_idx] = row_max[r_idx].min(cmx[1]);
                    }
                }
                let fill_x = if major_col { fill_rows } else { fill_cols };
                let fill_y = if major_col { fill_cols } else { fill_rows };
                if fill_x && n_cols > 0 {
                    let avail = (content.width() - pad_x * n_cols.saturating_sub(1) as f32).max(0.0);
                    layout_table_tracks(&mut col_w, &col_min, &col_max, avail);
                }
                if fill_y && n_rows > 0 {
                    let avail = (content.height() - pad_y * n_rows.saturating_sub(1) as f32).max(0.0);
                    layout_table_tracks(&mut row_h, &row_min, &row_max, avail);
                }
                // Second pass: cells with UIAspectRatioConstraint constrain opposite track size.
                let mut re_solve_x = false;
                let mut re_solve_y = false;
                for (si, (_, cells)) in strip_cells.iter().enumerate() {
                    for (ci, (cell, _)) in cells.iter().enumerate() {
                        if let Some(ar) = child_of_class(d, *cell, "UIAspectRatioConstraint") {
                            let ratio = num(d, ar, "AspectRatio", 1.0).max(1e-3);
                            let (c_idx, r_idx) = if major_col { (si, ci) } else { (ci, si) };
                            let dom = enum_u32(eff_prop(d, ar, "DominantAxis")).unwrap_or(0);
                            if dom == 1 {
                                let w = row_h[r_idx] * ratio;
                                if w > col_w[c_idx] + 1e-3 {
                                    col_w[c_idx] = w.clamp(col_min[c_idx], col_max[c_idx].max(col_min[c_idx]));
                                    re_solve_x = true;
                                }
                            } else {
                                let h = col_w[c_idx] / ratio;
                                if h > row_h[r_idx] + 1e-3 {
                                    row_h[r_idx] = h.clamp(row_min[r_idx], row_max[r_idx].max(row_min[r_idx]));
                                    re_solve_y = true;
                                }
                            }
                        }
                    }
                }
                if re_solve_x && fill_x && n_cols > 0 {
                    let avail = (content.width() - pad_x * n_cols.saturating_sub(1) as f32).max(0.0);
                    layout_table_tracks(&mut col_w, &col_min, &col_max, avail);
                }
                if re_solve_y && fill_y && n_rows > 0 {
                    let avail = (content.height() - pad_y * n_rows.saturating_sub(1) as f32).max(0.0);
                    layout_table_tracks(&mut row_h, &row_min, &row_max, avail);
                }
                let total_w = col_w.iter().sum::<f32>() + pad_x * col_w.len().saturating_sub(1) as f32;
                let total_h = row_h.iter().sum::<f32>() + pad_y * row_h.len().saturating_sub(1) as f32;
                let x0 = content.left()
                    + match halign {
                        0 => (content.width() - total_w) * 0.5,
                        2 => content.width() - total_w,
                        _ => 0.0,
                    };
                let y0 = content.top()
                    + match valign {
                        0 => (content.height() - total_h) * 0.5,
                        2 => content.height() - total_h,
                        _ => 0.0,
                    };
                let mut col_x = Vec::with_capacity(col_w.len());
                let mut cx = x0;
                for &w in &col_w {
                    col_x.push(cx);
                    cx += w + pad_x;
                }
                let mut row_y = Vec::with_capacity(row_h.len());
                let mut ry = y0;
                for &h in &row_h {
                    row_y.push(ry);
                    ry += h + pad_y;
                }
                for (si, (strip, cells)) in strip_cells.iter().enumerate() {
                    let strip_rect = if major_col {
                        Rect::from_min_size(Pos2::new(col_x[si], y0), egui::vec2(col_w[si], total_h))
                    } else {
                        Rect::from_min_size(Pos2::new(x0, row_y[si]), egui::vec2(total_w, row_h[si]))
                    };
                    placed.insert(*strip, strip_rect);
                    if self.replaying == 0 {
                        self.gui.memo.remove(strip);
                    }
                    for (ci, (cell, _)) in cells.iter().enumerate() {
                        let cell_rect = if major_col {
                            Rect::from_min_size(Pos2::new(col_x[si], row_y[ci]), egui::vec2(col_w[si], row_h[ci]))
                        } else {
                            Rect::from_min_size(Pos2::new(col_x[ci], row_y[si]), egui::vec2(col_w[ci], row_h[si]))
                        };
                        self.table_cells.insert(*cell, cell_rect);
                    }
                }
                let lay_box = GuiBox {
                    size: if n_strips > 0 { [total_w, total_h] } else { [0.0, 0.0] },
                    ..Default::default()
                };
                self.gui.layout.insert(lay, lay_box);
                self.boxes.push((lay, lay_box));
            } else if Some(lay) == page_layout {
                let pad = udim(d, lay, "Padding");
                let gap = pad[0]
                    * if vertical {
                        content.height()
                    } else {
                        content.width()
                    }
                    + pad[1] * scale;
                let circular = boolp(d, lay, "Circular", false);
                let n = order.len();
                let (slot_w, slot_h) = (content.width(), content.height());
                let slot_main = if vertical { slot_h } else { slot_w };
                let stride = slot_main + gap;
                let page_state = super::share().pages.get(&lay).copied();
                let (from_idx, to_idx, alpha, dir) = match page_state {
                    Some((from, to, a, dir)) if n > 0 => {
                        let ti = order.iter().position(|&r| r == to).unwrap_or(0);
                        let fi = order.iter().position(|&r| r == from).unwrap_or(ti);
                        if a < 1.0 && fi != ti {
                            self.gui.no_cache = Some("page sliding");
                        }
                        (fi, ti, a, dir)
                    }
                    _ => (0, 0, 1.0, 0),
                };
                let cur_pos = if from_idx == to_idx || alpha >= 1.0 {
                    to_idx as f32
                } else if circular && n > 0 {
                    let step = if dir > 0 {
                        ((to_idx + n - from_idx) % n) as i32
                    } else if dir < 0 {
                        -(((from_idx + n - to_idx) % n) as i32)
                    } else {
                        wrap_page_slot(to_idx, from_idx, n, 0)
                    };
                    from_idx as f32 + step as f32 * alpha
                } else {
                    from_idx as f32 + (to_idx as f32 - from_idx as f32) * alpha
                };
                for (i, k) in order.iter().enumerate() {
                    let slot_off = if circular && n > 0 {
                        if alpha >= 1.0 || from_idx == to_idx {
                            wrap_page_slot(i, to_idx, n, dir) as f32
                        } else {
                            let mut delta = (i as f32 - cur_pos).rem_euclid(n as f32);
                            if dir > 0 {
                                if delta > (n / 2) as f32 {
                                    delta -= n as f32;
                                }
                            } else if delta >= ((n + 1) / 2) as f32 {
                                delta -= n as f32;
                            }
                            delta
                        }
                    } else {
                        i as f32 - cur_pos
                    };
                    let s = self.layout_item_size(*k, content, scale, reading);
                    let (sx, sy) = if vertical {
                        (content.left(), content.top() + slot_off * stride)
                    } else {
                        (content.left() + slot_off * stride, content.top())
                    };
                    let ax = match halign {
                        0 => (slot_w - s.x) * 0.5,
                        2 => slot_w - s.x,
                        _ => 0.0,
                    };
                    let ay = match valign {
                        0 => (slot_h - s.y) * 0.5,
                        2 => slot_h - s.y,
                        _ => 0.0,
                    };
                    placed.insert(*k, Rect::from_min_size(Pos2::new(sx + ax, sy + ay), s));
                }
                let acs = if n == 0 {
                    [0.0, 0.0]
                } else {
                    let total_main = n as f32 * slot_main + (n - 1) as f32 * gap;
                    if vertical {
                        [slot_w, total_main]
                    } else {
                        [total_main, slot_h]
                    }
                };
                let lay_box = GuiBox { size: acs, ..Default::default() };
                self.gui.layout.insert(lay, lay_box);
                self.boxes.push((lay, lay_box));
            } else if let Some(b) = basis.filter(|_| Some(lay) == list_layout && simple_list(d, lay, &order)) {
                // A plain list (no flex, wrapping or line alignment, items of
                // their own Size) with the container's content carried in local
                // units: laid out there in float32 as a Roblox 0.747 client does
                // (RUR fixtures/layout-f32-lists.luau, -lists2; r-engine
                // gui/layout/pass.rs `list_layout`, the reference the
                // Anime-Vanguards r-interface project measured): the gap
                // f32(f32(Padding.Scale × main) + Offset), the content where the
                // last item ends walked item by item, the block centred at
                // f32(f32(main − content) × 0.5), an item at f32(start + cursor)
                // with the cursor f32(f32(cursor + size) + gap), and one line
                // aligned across in one step, f32(f32(cross − size) × 0.5).
                let pad = udim(d, lay, "Padding");
                let (main, cross) = if vertical { (b.y, b.x) } else { (b.x, b.y) };
                let gap = pad[0] * main + pad[1];
                let sizes: Vec<egui::Vec2> = order
                    .iter()
                    .map(|k| {
                        self.gui.walk_kids.push(*k);
                        self.own_size_signed(*k, Rect::from_min_size(Pos2::ZERO, b), 1.0, 0).max(egui::Vec2::ZERO)
                    })
                    .collect();
                let along = |s: egui::Vec2| if vertical { s.y } else { s.x };
                let across = |s: egui::Vec2| if vertical { s.x } else { s.y };
                let mut used = 0.0f32;
                let mut thick = 0.0f32;
                for (i, s) in sizes.iter().enumerate() {
                    if i > 0 {
                        used += gap;
                    }
                    used += along(*s);
                    thick = thick.max(across(*s));
                }
                let (main_align, cross_align) = if vertical { (valign, halign) } else { (halign, valign) };
                let start = match main_align {
                    0 => (main - used) * 0.5,
                    2 => main - used,
                    _ => 0.0,
                };
                let mut cursor = 0.0f32;
                for (k, s) in order.iter().zip(&sizes) {
                    let main_at = start + cursor;
                    let cross_at = match cross_align {
                        0 => (cross - across(*s)) * 0.5,
                        2 => cross - across(*s),
                        _ => 0.0,
                    };
                    let local = if vertical { egui::vec2(cross_at, main_at) } else { egui::vec2(main_at, cross_at) };
                    let size = *s * scale;
                    placed.insert(*k, Rect::from_min_size(Pos2::new(content.min.x + local.x * scale, content.min.y + local.y * scale), size));
                    self.gui.laid_sizes.insert(*k, size);
                    cursor = (cursor + along(*s)) + gap;
                }
                let acs = if order.is_empty() {
                    [0.0, 0.0]
                } else if vertical {
                    [thick * scale, used * scale]
                } else {
                    [used * scale, thick * scale]
                };
                let lay_box = GuiBox { size: acs, ..Default::default() };
                self.gui.layout.insert(lay, lay_box);
                self.boxes.push((lay, lay_box));
            } else {
                // (with the content's local size carried, `basis`, its extents
                // and the items' sizes come from it in float32, as for a grid)
                let (content_w, content_h) = basis.map_or((content.width(), content.height()), |b| (b.x * scale, b.y * scale));
                let pad = udim(d, lay, "Padding");
                let gap = pad[0]
                    * if vertical {
                        content_h
                    } else {
                        content_w
                    }
                    + pad[1] * scale;
                // The flex settings (list-flex-layouts): Wraps breaks the
                // list into lines at the fill axis' extent; HorizontalFlex /
                // VerticalFlex (UIFlexAlignment: None 0, Fill 1, SpaceAround
                // 2, SpaceBetween 3, SpaceEvenly 4) grow/shrink the items or
                // spread them along the fill axis, and spread the lines across
                // it; ItemLineAlignment (Automatic 0, Start 1, Center 2, End 3,
                // Stretch 4) sets the items within their line.
                let is_list = Some(lay) == list_layout;
                let wraps = is_list && boolp(d, lay, "Wraps", false);
                let hflex = if is_list { enum_u32(eff_prop(d, lay, "HorizontalFlex")).unwrap_or(0) } else { 0 };
                let vflex = if is_list { enum_u32(eff_prop(d, lay, "VerticalFlex")).unwrap_or(0) } else { 0 };
                let (main_flex, cross_flex) = if vertical { (vflex, hflex) } else { (hflex, vflex) };
                // Center 0, Left / Top 1, Right / Bottom 2 on each axis.
                let (main_align, cross_align) = if vertical { (valign, halign) } else { (halign, valign) };
                let line_align = match if is_list { enum_u32(eff_prop(d, lay, "ItemLineAlignment")).unwrap_or(0) } else { 0 } {
                    // Automatic: the alignment across the fill axis — and
                    // Fill across stretches the items to their line.
                    0 if cross_flex == 1 => 4,
                    0 => match cross_align {
                        0 => 2,
                        2 => 3,
                        _ => 1,
                    },
                    a => a,
                };
                let (room_main, room_cross) = if vertical {
                    (content_h, content_w)
                } else {
                    (content_w, content_h)
                };
                let mut sizes: Vec<egui::Vec2> = order
                    .iter()
                    .map(|k| match basis {
                        Some(b) if !reading
                            && enum_u32(eff_prop(d, *k, "AutomaticSize")).unwrap_or(0) == 0
                            && ["UISizeConstraint", "UIAspectRatioConstraint", "UIScale"].iter().all(|c| child_of_class(d, *k, c).is_none()) =>
                        {
                            self.own_size_signed(*k, Rect::from_min_size(Pos2::ZERO, b), 1.0, 0).max(egui::Vec2::ZERO) * scale
                        }
                        // (a text item keeps the size its AutomaticSize X
                        // container's measure gave it, `Sizer::list_item_in_room`)
                        _ => with_carry(self.layout_item_size(*k, content, scale, reading), self.gui.carries.get(k).copied().unwrap_or([None, None])),
                    })
                    .collect();
                struct FlexItemMeta {
                    gr: f32,
                    sr: f32,
                    ila: u32,
                    min_main: f32,
                    max_main: f32,
                    min_cross: f32,
                    max_cross: f32,
                    aspect: Option<(f32, u32, u32)>, // (ratio, aspect_type, dominant_axis)
                }
                let flex_items: Vec<FlexItemMeta> = order.iter().map(|k| {
                    self.gui.walk_kids.push(*k);
                    let (gr, sr, ila) = match child_of_class(d, *k, "UIFlexItem") {
                        Some(item) => {
                            self.gui.walk_reads.push((item, self.cur));
                            let (g, s) = flex_ratios(d, item);
                            let a = enum_u32(eff_prop(d, item, "ItemLineAlignment")).unwrap_or(0);
                            (g, s, a)
                        }
                        None => if main_flex == 1 { (1.0, 1.0, 0) } else { (0.0, 0.0, 0) },
                    };
                    let own_scale = child_of_class(d, *k, "UIScale")
                        .map(|s| num(d, s, "Scale", 1.0))
                        .unwrap_or(1.0);
                    let sc_factor = scale * own_scale;
                    let (mut mn_m, mut mx_m, mn_c, mx_c) = match child_of_class(d, *k, "UISizeConstraint") {
                        Some(sc) => {
                            self.gui.walk_reads.push((sc, self.cur));
                            let min_v = vec2(d, sc, "MinSize", [0.0, 0.0]);
                            let max_v = vec2(d, sc, "MaxSize", [f32::INFINITY, f32::INFINITY]);
                            if min_v[0] <= max_v[0] && min_v[1] <= max_v[1] {
                                let (am, ac) = if vertical { (1, 0) } else { (0, 1) };
                                (
                                    constraint_bound(min_v[am], sc_factor).max(0.0),
                                    constraint_bound(max_v[am], sc_factor),
                                    constraint_bound(min_v[ac], sc_factor).max(0.0),
                                    constraint_bound(max_v[ac], sc_factor),
                                )
                            } else {
                                (0.0, f32::INFINITY, 0.0, f32::INFINITY)
                            }
                        }
                        None => (0.0, f32::INFINITY, 0.0, f32::INFINITY),
                    };
                    let aspect = child_of_class(d, *k, "UIAspectRatioConstraint").map(|ar| {
                        self.gui.walk_reads.push((ar, self.cur));
                        let ratio = num(d, ar, "AspectRatio", 1.0).max(1e-3);
                        let at = enum_u32(eff_prop(d, ar, "AspectType")).unwrap_or(0);
                        let dom = enum_u32(eff_prop(d, ar, "DominantAxis")).unwrap_or(0);
                        // Couple cross constraints into main bounds when aspect ratio links axes.
                        let cross_to_main = |c: f32| if vertical { c / ratio } else { c * ratio };
                        if mn_c > 0.0 {
                            mn_m = mn_m.max(cross_to_main(mn_c));
                        }
                        if mx_c.is_finite() {
                            mx_m = mx_m.min(cross_to_main(mx_c)).max(mn_m);
                        }
                        (ratio, at, dom)
                    });
                    FlexItemMeta { gr, sr, ila, min_main: mn_m, max_main: mx_m, min_cross: mn_c, max_cross: mx_c, aspect }
                }).collect();
                let lines = list_lines(&sizes, vertical, wraps, room_main, gap);
                // First pass per line: flex items along the main axis (and update
                // cross sizes for aspect-ratio-constrained or AutomaticSize Y items
                // so line heights are exact).
                let mut line_main_sizes: Vec<Vec<f32>> = Vec::with_capacity(lines.len());
                let mut line_across_vec: Vec<f32> = Vec::with_capacity(lines.len());
                let mut line_min_cross: Vec<f32> = Vec::with_capacity(lines.len());
                let mut line_max_cross: Vec<f32> = Vec::with_capacity(lines.len());
                for line in &lines {
                    let idx = line.items.clone();
                    let line_len = idx.len();
                    let line_gaps = gap * line_len.saturating_sub(1) as f32;
                    let mut main_sizes: Vec<f32> = idx
                        .clone()
                        .map(|i| if vertical { sizes[i].y } else { sizes[i].x })
                        .collect();
                    let room = room_main - line.along;
                    let grow_sum: f32 = idx.clone().map(|i| flex_items[i].gr).sum();
                    let shrink_sum: f32 = idx.clone().map(|i| flex_items[i].sr).sum();
                    if room > 0.0 && grow_sum > 0.0 {
                        let mut frozen = vec![false; line_len];
                        for _ in 0..line_len {
                            let cur_sum: f32 = main_sizes.iter().sum();
                            let rem = room_main - line_gaps - cur_sum;
                            if rem <= 1e-4 {
                                break;
                            }
                            let gsum: f32 = (0..line_len)
                                .filter(|&j| !frozen[j])
                                .map(|j| flex_items[idx.start + j].gr)
                                .sum();
                            if gsum <= 0.0 {
                                break;
                            }
                            let mut any_clamped = false;
                            for j in 0..line_len {
                                if frozen[j] {
                                    continue;
                                }
                                let fi = &flex_items[idx.start + j];
                                if fi.gr > 0.0 {
                                    let want = main_sizes[j] + rem * fi.gr / gsum;
                                    if want > fi.max_main {
                                        main_sizes[j] = fi.max_main;
                                        frozen[j] = true;
                                        any_clamped = true;
                                    }
                                }
                            }
                            if !any_clamped {
                                for j in 0..line_len {
                                    if frozen[j] {
                                        continue;
                                    }
                                    let gr = flex_items[idx.start + j].gr;
                                    if gr > 0.0 {
                                        main_sizes[j] += rem * gr / gsum;
                                    }
                                }
                                break;
                            }
                        }
                    } else if room < 0.0 && shrink_sum > 0.0 {
                        let mut frozen = vec![false; line_len];
                        for _ in 0..line_len {
                            let cur_sum: f32 = main_sizes.iter().sum();
                            let overflow = cur_sum + line_gaps - room_main;
                            if overflow <= 1e-4 {
                                break;
                            }
                            let wsum: f32 = (0..line_len)
                                .filter(|&j| !frozen[j])
                                .map(|j| main_sizes[j] * flex_items[idx.start + j].sr)
                                .sum();
                            if wsum <= 0.0 {
                                break;
                            }
                            let mut any_clamped = false;
                            for j in 0..line_len {
                                if frozen[j] {
                                    continue;
                                }
                                let fi = &flex_items[idx.start + j];
                                let w = main_sizes[j] * fi.sr;
                                if w > 0.0 {
                                    let want = main_sizes[j] - overflow * w / wsum;
                                    if want < fi.min_main {
                                        main_sizes[j] = fi.min_main;
                                        frozen[j] = true;
                                        any_clamped = true;
                                    }
                                }
                            }
                            if !any_clamped {
                                for j in 0..line_len {
                                    if frozen[j] {
                                        continue;
                                    }
                                    let w = main_sizes[j] * flex_items[idx.start + j].sr;
                                    if w > 0.0 {
                                        main_sizes[j] -= overflow * w / wsum;
                                    }
                                }
                                break;
                            }
                        }
                    }
                    let mut across = 0.0f32;
                    let mut lmin = 0.0f32;
                    let mut lmax = 0.0f32;
                    for (j, i) in idx.clone().enumerate() {
                        let old_m = if vertical { sizes[i].y } else { sizes[i].x };
                        if vertical {
                            sizes[i].y = main_sizes[j];
                        } else {
                            sizes[i].x = main_sizes[j];
                        }
                        if (main_sizes[j] - old_m).abs() > 1e-3 {
                            // Clear any pre-flex `auto_bases` entry recorded at the item's
                            // unflexed width so its children lay out against the flexed box.
                            self.gui.auto_bases.remove(&order[i]);
                        }
                        if let Some((ratio, _, _)) = flex_items[i].aspect {
                            if (main_sizes[j] - old_m).abs() > 1e-3 {
                                let derived_c = if vertical {
                                    main_sizes[j] * ratio
                                } else {
                                    main_sizes[j] / ratio
                                }
                                .clamp(flex_items[i].min_cross, flex_items[i].max_cross);
                                if vertical {
                                    sizes[i].x = derived_c;
                                } else {
                                    sizes[i].y = derived_c;
                                }
                            }
                        } else if !vertical
                            && (main_sizes[j] - old_m).abs() > 1e-3
                            && enum_u32(eff_prop(d, order[i], "AutomaticSize")).unwrap_or(0) & 2 != 0
                        {
                            sizes[i].y = if reading {
                                Sizer::new(d, super::FaceText).height_at_width(order[i], main_sizes[j], content, scale, 0)
                            } else {
                                Sizer::new(d, &mut *self).height_at_width(order[i], main_sizes[j], content, scale, 0)
                            };
                        }
                        let item_c = if vertical { sizes[i].x } else { sizes[i].y };
                        across = across.max(item_c);
                        let item_la = match flex_items[i].ila {
                            0 => line_align,
                            a => a,
                        };
                        if item_la == 4 {
                            lmin = lmin.max(flex_items[i].min_cross);
                            lmax = lmax.max(flex_items[i].max_cross);
                        } else {
                            lmin = lmin.max(item_c);
                            lmax = lmax.max(f32::INFINITY);
                        }
                    }
                    line_main_sizes.push(main_sizes);
                    line_across_vec.push(across);
                    line_min_cross.push(lmin);
                    line_max_cross.push(if lmax > 0.0 { lmax.max(lmin) } else { f32::INFINITY });
                }
                // Across the fill axis: distribute lines (Fill grows AND shrinks respecting
                // per-line min/max constraints; Space* spreads; else cross_align).
                let n_lines_usize = lines.len();
                let n_lines = n_lines_usize as f32;
                let cross_gaps = gap * n_lines_usize.saturating_sub(1) as f32;
                let lines_sum: f32 = line_across_vec.iter().sum();
                let cross_total = lines_sum + cross_gaps;
                let cross_room = room_cross - cross_total;
                let cross_raw = room_cross - lines_sum;
                let (mut cross_at, cross_gap) = if cross_flex == 1 && n_lines_usize > 0 {
                    let avail_cross = (room_cross - cross_gaps).max(0.0);
                    if cross_room > 1e-4 {
                        // Iterative grow across lines respecting per-line max_cross.
                        let mut frozen = vec![false; n_lines_usize];
                        for _ in 0..n_lines_usize {
                            let cur: f32 = line_across_vec.iter().sum();
                            let rem = avail_cross - cur;
                            if rem <= 1e-4 {
                                break;
                            }
                            let active = frozen.iter().filter(|&&f| !f).count();
                            if active == 0 {
                                break;
                            }
                            let share = rem / active as f32;
                            let mut any_clamped = false;
                            for li in 0..n_lines_usize {
                                if frozen[li] {
                                    continue;
                                }
                                let want = line_across_vec[li] + share;
                                if want > line_max_cross[li] {
                                    line_across_vec[li] = line_max_cross[li];
                                    frozen[li] = true;
                                    any_clamped = true;
                                }
                            }
                            if !any_clamped {
                                for li in 0..n_lines_usize {
                                    if !frozen[li] {
                                        line_across_vec[li] += share;
                                    }
                                }
                                break;
                            }
                        }
                    } else if cross_room < -1e-4 {
                        // Iterative shrink across lines respecting per-line min_cross.
                        let mut frozen = vec![false; n_lines_usize];
                        for _ in 0..n_lines_usize {
                            let cur: f32 = line_across_vec.iter().sum();
                            let over = cur - avail_cross;
                            if over <= 1e-4 {
                                break;
                            }
                            let wsum: f32 = (0..n_lines_usize)
                                .filter(|&li| !frozen[li] && line_across_vec[li] > line_min_cross[li] + 1e-4)
                                .map(|li| line_across_vec[li])
                                .sum();
                            if wsum <= 0.0 {
                                break;
                            }
                            let mut any_clamped = false;
                            for li in 0..n_lines_usize {
                                if frozen[li] || line_across_vec[li] <= line_min_cross[li] + 1e-4 {
                                    continue;
                                }
                                let want = line_across_vec[li] - over * line_across_vec[li] / wsum;
                                if want < line_min_cross[li] {
                                    line_across_vec[li] = line_min_cross[li];
                                    frozen[li] = true;
                                    any_clamped = true;
                                }
                            }
                            if !any_clamped {
                                for li in 0..n_lines_usize {
                                    if !frozen[li] && line_across_vec[li] > line_min_cross[li] + 1e-4 {
                                        line_across_vec[li] -= over * line_across_vec[li] / wsum;
                                    }
                                }
                                break;
                            }
                        }
                    }
                    let final_cross_rem = room_cross - (line_across_vec.iter().sum::<f32>() + cross_gaps);
                    let start = if final_cross_rem > 1e-4 {
                        match cross_align {
                            0 => final_cross_rem * 0.5,
                            2 => final_cross_rem,
                            _ => 0.0,
                        }
                    } else {
                        0.0
                    };
                    (start, gap)
                } else {
                    match cross_flex {
                        2 if cross_room > 0.0 && n_lines > 0.0 => {
                            let each = cross_raw / n_lines;
                            if each >= gap { (each * 0.5, each) } else { (cross_room * 0.5, gap) }
                        }
                        2 => (cross_room * 0.5, gap),
                        3 if cross_room > 0.0 && n_lines_usize > 1 => (0.0, cross_raw / (n_lines - 1.0)),
                        3 => (0.0, gap),
                        4 if cross_room > 0.0 && n_lines > 0.0 => {
                            let each = cross_raw / (n_lines + 1.0);
                            if each >= gap { (each, each) } else { (cross_room * 0.5, gap) }
                        }
                        4 => (cross_room * 0.5, gap),
                        _ => (
                            match cross_align {
                                0 => cross_room * 0.5,
                                2 => cross_room,
                                _ => 0.0,
                            },
                            gap,
                        ),
                    }
                };
                let mut acs_main = 0.0f32;
                let mut acs_cross = 0.0f32;
                for (li, line) in lines.iter().enumerate() {
                    let line_across = line_across_vec[li];
                    if li > 0 {
                        acs_cross += gap;
                    }
                    acs_cross += line_across;
                    let idx = line.items.clone();
                    let line_len = idx.len();
                    let count = line_len as f32;
                    let line_gaps = gap * line_len.saturating_sub(1) as f32;
                    let main_sizes = &line_main_sizes[li];
                    let final_items_sum: f32 = main_sizes.iter().sum();
                    let final_along = final_items_sum + line_gaps;
                    acs_main = acs_main.max(final_along);
                    let final_room = room_main - final_along;
                    let raw_free = room_main - final_items_sum;
                    let (main_at, main_gap) = match main_flex {
                        1 => (
                            if final_room > 1e-4 {
                                match main_align {
                                    0 => final_room * 0.5,
                                    2 => final_room,
                                    _ => 0.0,
                                }
                            } else {
                                0.0
                            },
                            gap,
                        ),
                        2 if final_room > 0.0 && count > 0.0 => {
                            let each = raw_free / count;
                            if each >= gap { (each * 0.5, each) } else { (final_room * 0.5, gap) }
                        }
                        2 => (final_room * 0.5, gap),
                        3 if final_room > 0.0 && count > 1.0 => (0.0, raw_free / (count - 1.0)),
                        3 => (0.0, gap),
                        4 if final_room > 0.0 && count > 0.0 => {
                            let each = raw_free / (count + 1.0);
                            if each >= gap { (each, each) } else { (final_room * 0.5, gap) }
                        }
                        4 => (final_room * 0.5, gap),
                        _ => (
                            match main_align {
                                0 => final_room * 0.5,
                                2 => final_room,
                                _ => 0.0,
                            },
                            gap,
                        ),
                    };
                    let mut at = main_at;
                    for i in idx {
                        let s = sizes[i];
                        let (along, across) = if vertical { (s.y, s.x) } else { (s.x, s.y) };
                        let fi = &flex_items[i];
                        let item_la = match fi.ila {
                            0 => line_align,
                            a => a,
                        };
                        let (off, size) = match item_la {
                            4 => {
                                let stretched = line_across.clamp(fi.min_cross, fi.max_cross.max(fi.min_cross));
                                let o = if (line_across - stretched).abs() > 1e-4 {
                                    match cross_align {
                                        0 => (line_across - stretched) * 0.5,
                                        2 => line_across - stretched,
                                        _ => 0.0,
                                    }
                                } else {
                                    0.0
                                };
                                (o, stretched)
                            }
                            2 => ((line_across - across) * 0.5, across),
                            3 => (line_across - across, across),
                            _ => (0.0, across),
                        };
                        let r = if vertical {
                            Rect::from_min_size(
                                Pos2::new(content.left() + cross_at + off, content.top() + at),
                                egui::vec2(size, along),
                            )
                        } else {
                            Rect::from_min_size(
                                Pos2::new(content.left() + at, content.top() + cross_at + off),
                                egui::vec2(along, size),
                            )
                        };
                        placed.insert(order[i], r);
                        if !reading {
                            self.gui.laid_sizes.insert(order[i], if vertical { egui::vec2(size, along) } else { egui::vec2(along, size) });
                        }
                        at += along + main_gap;
                    }
                    cross_at += line_across + cross_gap;
                }
                let acs = if lines.is_empty() {
                    [0.0, 0.0]
                } else if vertical {
                    [acs_cross, acs_main]
                } else {
                    [acs_main, acs_cross]
                };
                let lay_box = GuiBox { size: acs, ..Default::default() };
                self.gui.layout.insert(lay, lay_box);
                self.boxes.push((lay, lay_box));
            }
        }
        }
        placed
    }

    fn layout_item_size(&mut self, r: Ref, parent: Rect, scale: f32, reading: bool) -> egui::Vec2 {
        if reading {
            Sizer::new(self.input.doc, super::FaceText).own_size(r, parent, scale, 0)
        } else {
            self.own_size(r, parent, scale, 0)
        }
    }

    /// egui font size per Roblox TextSize for a family: Roblox sizes a font so
    /// a line (ascent + descent) is TextSize tall; egui sizes by the em.
    fn em_per_size(&mut self, family: &FontFamily) -> f32 {
        if let Some(k) = self.gui.em_ratio.get(family) {
            return *k;
        }
        let fam = family.clone();
        let line = self
            .ctx
            .fonts_mut(|f| f.row_height(&FontId::new(100.0, fam)))
            / 100.0;
        let k = mech::GUI_FONT_EM_PER_TEXT_SIZE / line.max(0.5);
        self.gui.em_ratio.insert(family.clone(), k);
        k
    }

    /// The size of a text object's text, wrapped at `wrap` (AutomaticSize),
    /// its height the rows that fit in `clip` (`shown_rows`).
    fn measure_text(&mut self, r: Ref, wrap: f32, scale: f32, clip: f32) -> egui::Vec2 {
        let d = self.input.doc;
        let mut text = self
            .gui
            .cache_with
            .focus
            .as_ref()
            .filter(|f| f.r == r)
            .and_then(|f| f.pending_text.clone())
            .unwrap_or_else(|| text_prop(d, r, "Text"));
        let is_tb = d.class_of(r).is_some_and(|c| c == "TextBox");
        let is_placeholder = text.is_empty() && is_tb;
        if is_placeholder {
            text = text_prop(d, r, "PlaceholderText");
        }
        if !is_tb || is_placeholder {
            if let Some(loc) = crate::runtime::domains::players_chat::loc::auto_localize(d, r, &text) {
                text = loc;
            }
        }
        let rich = boolp(d, r, "RichText", false) && !(self.gui.focus == Some(r) && d.class_of(r).as_deref() == Some("TextBox"));
        let max_vis = num(d, r, "MaxVisibleGraphemes", -1.0) as i32;
        let font = font_of(d, r);
        let legacy_scale = legacy_text_scale(&font);
        let mut size = scaled_text_size(num(d, r, "TextSize", 14.0), scale);
        if let Some(c) = child_of_class(d, r, "UITextSizeConstraint") {
            let (lo, hi) = text_size_bounds(d, c);
            size = size.clamp(lo, hi);
        }
        let ppp = self.ctx.pixels_per_point();
        let size = safe_font_size(device_text_size(size, legacy_scale, ppp));
        if text.is_empty() {
            return egui::vec2(0.0, size);
        }
        let family = self.gui.family(self.ctx, self.input.store, &font);
        let lh = num(d, r, "LineHeight", 1.0);
        let clip = if rich || !boolp(d, r, "TextWrapped", false) { f32::INFINITY } else { clip };
        // A face still loading or added this frame (egui's default font stands
        // in for it until the next pass): measured as a script's read measures
        // it, so the first frame's AutomaticSize is the face's.
        let read_measure = |text: &str| {
            let plain = if !rich && !is_placeholder && max_vis >= 0 { textbox::limit_visible_graphemes(text, max_vis) } else { text };
            read_layout(plain, size, lh, scale, legacy_scale, wrap_width(wrap.max(1.0), rich, ppp), rich, &font).map(|(g, custom)| {
                let h = if custom && (lh - 1.0).abs() < 1e-4 {
                    text_bound(g.rect.height())
                } else {
                    text_bound(text_rows_height(shown_rows(g.rows.len(), size, lh, clip), size, lh))
                };
                egui::vec2(if is_placeholder { 0.0 } else { text_bound(g.rect.width()) }, h)
            })
        };
        if self.gui.face_pending {
            if let Some(v) = read_measure(&text) {
                return v;
            }
        }
        let k = self.em_per_size(&family);
        note_text_face(self.ctx, &font, &family, k);
        let mut job = LayoutJob::default();
        let mut has_custom_size = false;
        if rich {
            let mut runs = rich_runs(&text);
            if !is_placeholder && max_vis >= 0 {
                runs = truncate_runs_graphemes(runs, max_vis);
            }
            if runs.iter().all(|run| run.text.is_empty()) {
                return egui::vec2(0.0, size);
            }
            for run in &runs {
                if run.size.is_some() {
                    has_custom_size = true;
                }
                let mut rs = run.size.map(|s| device_text_size(s * scale * legacy_scale, 1.0, ppp)).unwrap_or(size);
                if run.smallcaps {
                    rs *= 0.78;
                }
                let rs = safe_font_size(rs);
                let rf = resolve_run_font(&font, run);
                let (fam, em) = if rf == font {
                    (family.clone(), k)
                } else {
                    let fam = self.gui.family(self.ctx, self.input.store, &rf);
                    if self.gui.face_pending {
                        if let Some(v) = read_measure(&text) {
                            return v;
                        }
                    }
                    let em = self.em_per_size(&fam);
                    note_text_face(self.ctx, &rf, &fam, em);
                    (fam, em)
                };
                let shaped = apply_font_ligatures(&fam, &run.text);
                let mut f = TextFormat::simple(FontId::new(safe_font_size(rs * em), fam), Color32::WHITE);
                f.studio_text_size = Some(rs);
                f.studio_advance = Some(text_advance());
                f.line_height = Some(rs * lh);
                job.append(shaped.as_ref(), 0.0, f);
            }
        } else {
            if !is_placeholder && max_vis >= 0 {
                text = textbox::limit_visible_graphemes(&text, max_vis).to_string();
            }
            let shaped = apply_font_ligatures(&family, &text);
            let mut f = TextFormat::simple(FontId::new(safe_font_size(size * k), family), Color32::WHITE);
            f.studio_text_size = Some(size);
            f.studio_advance = Some(text_advance());
            f.line_height = Some(size * lh);
            job.append(shaped.as_ref(), 0.0, f);
        }
        job.wrap.max_width = wrap_width(wrap.max(1.0), rich, ppp);
        job.keep_trailing_whitespace = true;
        job.round_output_to_gui = false;
        let g = self.gui.text_fit.layout_now(self.ctx, job);
        let h = if has_custom_size && (lh - 1.0).abs() < 1e-4 {
            text_bound(g.rect.height())
        } else {
            text_bound(text_rows_height(shown_rows(g.rows.len(), size, lh, clip), size, lh))
        };
        // PlaceholderText supplies line height for AutomaticSize.Y but does not
        // expand AutomaticSize.X past the TextBox's explicit container width.
        egui::vec2(if is_placeholder { 0.0 } else { text_bound(g.rect.width()) }, h)
    }

    fn content_size(&mut self, r: Ref, size: egui::Vec2, scale: f32, auto: u32, depth: usize) -> egui::Vec2 {
        let d = self.input.doc;
        Sizer::new(d, self).content_size(r, size, scale, auto, depth)
    }

    fn content_size_in(&mut self, r: Ref, size: egui::Vec2, scale: f32, auto: u32, depth: usize, room: f32) -> egui::Vec2 {
        let d = self.input.doc;
        Sizer::new(d, self).content_size_in(r, size, scale, auto, depth, egui::vec2(room, f32::INFINITY))
    }

    fn own_size(&mut self, r: Ref, parent: Rect, scale: f32, depth: usize) -> egui::Vec2 {
        let d = self.input.doc;
        Sizer::new(d, self).own_size(r, parent, scale, depth)
    }

    fn own_size_signed(&mut self, r: Ref, parent: Rect, scale: f32, depth: usize) -> egui::Vec2 {
        let d = self.input.doc;
        if let Some(n) = self.gui.node_of(d, r) {
            if n.auto_size == 0 && (n.mods & mod_mask::HAS_SIZE_MOD) == 0 {
                let (sw, sh) = match n.size_constraint {
                    1 => (parent.width(), parent.width()),
                    2 => (parent.height(), parent.height()),
                    _ => (parent.width(), parent.height()),
                };
                let mut size = egui::vec2(n.size[0] * sw + n.size[1] * scale, n.size[2] * sh + n.size[3] * scale);
                if n.scale_val != 1.0 {
                    size *= n.scale_val;
                }
                return size;
            }
        }
        Sizer::new(d, self).own_size_signed(r, parent, scale, depth)
    }
}

/// Measures a text object's text for AutomaticSize (`Walk::measure_text`
/// in the GUI walk, `FaceText` for a script's read between walks).
pub(super) trait AutoText {
    /// `clip`: the height the text is laid out in (its TextBounds.Y the
    /// rows that fit there, `shown_rows`).
    fn measure_text(&mut self, d: &Document, r: Ref, wrap: f32, scale: f32, clip: f32) -> egui::Vec2;
    /// `r`, an AutomaticSize object its children pushed past the size they
    /// measured it at, lays them out against that size (`base`; None: the
    /// size it is): kept for the walk's `object` (`Sizer::own_size_in_auto`).
    fn note_base(&mut self, _r: Ref, _base: Option<egui::Vec2>) {}
    /// The size (width, height; None: its own) a text child `r` keeps from
    /// its AutomaticSize X parent's measure (`Sizer::text_child_extent`,
    /// `Sizer::list_item_in_room`), for the walk's `object` and the layouts.
    fn note_carry(&mut self, _r: Ref, _carry: [Option<f32>; 2]) {}
    fn carried(&self, _r: Ref) -> [Option<f32>; 2] {
        [None, None]
    }
    fn node_of(&mut self, _r: Ref) -> Option<CachedGuiNode> {
        None
    }
}

/// `s` with the axes a carried size (`AutoText::carried`) keeps.
fn with_carry(mut s: egui::Vec2, carry: [Option<f32>; 2]) -> egui::Vec2 {
    if let Some(w) = carry[0] {
        s.x = w;
    }
    if let Some(h) = carry[1] {
        s.y = h;
    }
    s
}

impl AutoText for &mut Walk<'_, '_> {
    fn measure_text(&mut self, _: &Document, r: Ref, wrap: f32, scale: f32, clip: f32) -> egui::Vec2 {
        Walk::measure_text(self, r, wrap, scale, clip)
    }
    fn note_base(&mut self, r: Ref, base: Option<egui::Vec2>) {
        match base {
            Some(b) => self.gui.auto_bases.insert(r, b),
            None => self.gui.auto_bases.remove(&r),
        };
    }
    fn node_of(&mut self, r: Ref) -> Option<CachedGuiNode> {
        self.gui.node_of(self.input.doc, r)
    }
    fn note_carry(&mut self, r: Ref, carry: [Option<f32>; 2]) {
        self.gui.carries.insert(r, carry);
    }
    fn carried(&self, r: Ref) -> [Option<f32>; 2] {
        self.gui.carries.get(&r).copied().unwrap_or([None, None])
    }
}

type SizerMemoKey = (Ref, u32, u32, u32, u32, u32, u32);

/// The AutomaticSize / Size rules, shared by the GUI walk and by
/// AbsoluteSize reads of objects not laid out yet (`gui::auto_grow_now`).
pub(super) struct Sizer<'d, M> {
    pub d: &'d Document,
    pub m: M,
    /// Per-pass memo of `content_size_in` keyed on `(r, size.x, size.y, scale, auto, room)`
    /// so deeply nested AutomaticSize.XY relayouts stay linear instead of exponential.
    memo: rustc_hash::FxHashMap<SizerMemoKey, egui::Vec2>,
    /// Per-pass memo of `own_size_in_auto` below the top, keyed on
    /// `(r, parent width, parent height, scale, parent_auto, parent_room)`.
    own_memo: rustc_hash::FxHashMap<SizerMemoKey, egui::Vec2>,
}

impl<'d, M> Sizer<'d, M> {
    pub(super) fn new(d: &'d Document, m: M) -> Self {
        Self { d, m, memo: Default::default(), own_memo: Default::default() }
    }
}

impl<M: AutoText> Sizer<'_, M> {
    /// What an AutomaticSize object must hold: its text, or its children
    /// (laid out by a UIListLayout, or by their own positions), plus padding.
    pub(super) fn content_size(
        &mut self,
        r: Ref,
        size: egui::Vec2,
        scale: f32,
        auto: u32,
        depth: usize,
    ) -> egui::Vec2 {
        self.content_size_in(r, size, scale, auto, depth, egui::Vec2::INFINITY)
    }

    /// `content_size`, a TextWrapped text growing on X wrapping at
    /// `room.x` (the width its parent leaves it), what grows on Y taking at
    /// most `room.y` (the height it leaves it; infinite: unbounded).
    pub(super) fn content_size_in(
        &mut self,
        r: Ref,
        size: egui::Vec2,
        scale: f32,
        auto: u32,
        depth: usize,
        room: egui::Vec2,
    ) -> egui::Vec2 {
        let memo_key = (r, size.x.to_bits(), size.y.to_bits(), scale.to_bits(), auto, room.x.to_bits(), room.y.to_bits());
        if depth > 0 {
            if let Some(&cached) = self.memo.get(&memo_key) {
                return cached;
            }
        }
        let d = self.d;
        // UIPadding's Scale doesn't count toward an automatic size: measured
        // with its offsets alone (a Roblox 0.747 client, RUR
        // fixtures/layout-autolist-scalepad.luau: a 20 px AutomaticSize Y
        // frame with 0.2 scale top padding holding 30 and 20 px items 8 apart
        // is 58 tall; r-engine gui/layout/pass.rs `compute_size`'s
        // `padding_offsets`); the children laid out in the size it finds
        // place it against that size (`laid_out_extent`).
        let rnode = self.m.node_of(r);
        let inset = match rnode {
            Some(n) if n.border_px <= 0.0 || n.ui_corner.is_some() => 0.0,
            _ => border_inset(d, r, scale),
        };
        let pad_ref = rnode.map_or_else(|| child_of_class(d, r, "UIPadding"), |n| n.ui_padding);
        let pad = |name: &str| pad_ref.map_or(0.0, |p| udim(d, p, name)[1] * scale) + inset;
        let (pl, pr, pt, pb) = (pad("PaddingLeft"), pad("PaddingRight"), pad("PaddingTop"), pad("PaddingBottom"));
        let inner = Rect::from_min_size(
            Pos2::ZERO,
            egui::vec2((size.x - pl - pr).max(0.0), (size.y - pt - pb).max(0.0)),
        );
        let mut ext = egui::Vec2::ZERO;
        if d.class_of(r)
            .is_some_and(|c| matches!(c.as_str(), "TextLabel" | "TextButton" | "TextBox"))
        {
            // A wrapped text growing on X is laid out in the room its parent
            // leaves (at least its own box), then takes the text's width
            // (Studio: Argon's error message, an AutomaticSize XY TextWrapped
            // label in a ScrollingFrame, wraps in three lines in its 302 px
            // window, checks/plugins/ref/corpus/screens/argon-load-popup.jpg;
            // a Roblox 0.747 client, RUR fixtures/layout-autotext-matrix.luau:
            // a wrapped AutomaticSize X (0.5, 0) "Hi there" label in a 0 px
            // AutomaticSize X frame is 54 px wide, one line).
            let wrap = if !boolp(d, r, "TextWrapped", false) {
                f32::INFINITY
            } else if auto & 1 != 0 {
                // (the room in whole px, rounded up: an automatic label that
                // fills its column a fraction of a px short keeps its line,
                // as Studio's escape menu Help page "Equip/unequip tools",
                // 119 px in a 118.67 px column)
                (room.x - pl - pr).ceil().max(inner.width())
            } else {
                inner.width()
            };
            // (laid out in the height it may take: growing on Y the room its
            // parent leaves it, else its own box)
            let clip = if auto & 2 != 0 { (room.y - pt - pb).max(inner.height()) } else { inner.height() };
            ext = self.m.measure_text(d, r, wrap, scale, clip);
            // Wrapped and growing on both axes with less room than its box,
            // its height is the text's laid out in that room (its width,
            // TextBounds and drawn text keep the box): a Roblox 0.747 client,
            // a (0.5, 30) "Hi there" label in a 0 px AutomaticSize Y frame is
            // 30 wide and 100 tall, one glyph a line capped by the 100 px it
            // may grow into (RUR fixtures/layout-autotext-matrix.luau narrow_*;
            // r-engine `compute_size`, credit the Anime-Vanguards r-interface
            // project).
            let squeezed = (room.x - pl - pr).max(0.0);
            if auto == 3 && wrap.is_finite() && squeezed < wrap {
                let tight = self.m.measure_text(d, r, squeezed, scale, clip);
                ext.y = ext.y.max(tight.y);
            }
            // An automatic width a UISizeConstraint caps lays unwrapped,
            // truncated text out again at the cap and takes that text's width
            // (a Roblox 0.747 client, RUR fixtures/layout-autosize-
            // constraint2.luau lx_*_trunc, the rule the Anime-Vanguards
            // r-interface project measured: "333333" with 6 + 6 px of padding
            // under MaxSize 30 makes a label 25 wide, its TextBounds 13).
            if auto & 1 != 0 && !boolp(d, r, "TextWrapped", false) && enum_u32(eff_prop(d, r, "TextTruncate")).unwrap_or(0) != 0 {
                if let Some(c) = child_of_class(d, r, "UISizeConstraint") {
                    let (min, max) = (vec2(d, c, "MinSize", [0.0, 0.0]), vec2(d, c, "MaxSize", [f32::INFINITY, f32::INFINITY]));
                    let cap = constraint_bound(max[0], scale) - pl - pr;
                    if min[0] <= max[0] && cap >= 0.0 && ext.x > cap + 1e-3 {
                        if let Some([w, _]) = crate::gui::text_bounds_now(d, r, [cap, f32::INFINITY], scale) {
                            ext.x = w;
                        }
                    }
                }
            }
        }
        let mut kids: Vec<Ref> = Vec::new();
        if rnode.is_none_or(|n| (n.mods & mod_mask::HAS_GUI_CHILDREN) != 0) {
            if let Some(rinst) = d.dom.get_by_ref(r) {
                kids.reserve(rinst.children().len());
                for &c in rinst.children() {
                    if let Some(kn) = self.m.node_of(c) {
                        if kn.visible
                            && (kn.class != GuiClass::Other
                                && kn.class != GuiClass::Folder
                                && !matches!(
                                    kn.class,
                                    GuiClass::ScreenGui
                                        | GuiClass::SurfaceGui
                                        | GuiClass::BillboardGui
                                        | GuiClass::DockWidgetPluginGui
                                )
                                || d.class_of(c).is_some_and(|k| doc::is_a(&k, "GuiObject")))
                        {
                            kids.push(c);
                        }
                    } else if d.class_of(c).is_some_and(|k| doc::is_a(&k, "GuiObject")) && boolp(d, c, "Visible", true) {
                        kids.push(c);
                    }
                }
            }
        }
        // Growing on X, its children may take the room its parent leaves
        // it, not its width before growing: a wrapped label sized by Scale
        // in a frame of no width otherwise wrapped a character per line
        // (ExpChat's translation notice). With no bound on that room (the
        // frame measured for its natural size: a flex item before it
        // fills), they take their own: a game details page's title, in
        // an AutomaticSize XY row in a Fill column, wrapped a character per
        // line at the row's 0 width.
        let kid_room = egui::vec2(
            if auto & 1 != 0 {
                if room.x.is_finite() { (room.x - pl - pr).max(inner.width()) } else { f32::INFINITY }
            } else {
                inner.width()
            },
            // (likewise on Y: r-engine `compute_size`'s available height)
            if auto & 2 != 0 {
                if room.y.is_finite() { (room.y - pt - pb).max(inner.height()) } else { f32::INFINITY }
            } else {
                inner.height()
            },
        );
        let list_lay = rnode.map_or_else(|| child_of_class(d, r, "UIListLayout"), |n| n.ui_list_layout);
        if let Some(lay) = list_lay {
            let vertical = enum_u32(eff_prop(d, lay, "FillDirection")).unwrap_or(1) == 1;
            let p = udim(d, lay, "Padding");
            // Growing along the list with room to grow into, its scale
            // Padding resolves against its own Size there, the room less its
            // padding against its base size; else its content.
            let (axis, grows, own, room_main) = if vertical { (2, auto & 2 != 0, size.y, room.y) } else { (1, auto & 1 != 0, size.x, room.x) };
            let main_basis = if grows && room_main.is_finite() {
                let s = rnode.map_or_else(|| udim2(d, r, "Size"), |n| n.size);
                let (sc, off) = if axis == 2 { (s[2], s[3]) } else { (s[0], s[1]) };
                let base_pads = pad_ref.map_or(0.0, |pd| {
                    let (a, b) = if axis == 2 { ("PaddingTop", "PaddingBottom") } else { ("PaddingLeft", "PaddingRight") };
                    let (a, b) = (udim(d, pd, a), udim(d, pd, b));
                    a[0] * own + a[1] * scale + b[0] * own + b[1] * scale
                });
                (sc * (room_main - base_pads).max(0.0) + off * scale).max(0.0)
            } else if vertical {
                inner.height()
            } else {
                inner.width()
            };
            let gap = p[0] * main_basis + p[1] * scale;
            let mut kids = kids;
            let sort_order = enum_u32(eff_prop(d, lay, "SortOrder")).unwrap_or(2);
            sort_layout_order(d, lay, sort_order, &mut kids);
            // (growing with room to grow into, its items size against that
            // room, `list_item_in_room`)
            let in_room = (auto & 1 != 0 && kid_room.x.is_finite()) || (auto & 2 != 0 && kid_room.y.is_finite());
            let own_auto = enum_u32(eff_prop(d, r, "AutomaticSize")).unwrap_or(0);
            let is_flex = boolp(d, lay, "Wraps", false)
                || ["HorizontalFlex", "VerticalFlex", "ItemLineAlignment"]
                    .iter()
                    .any(|p| enum_u32(eff_prop(d, lay, p)).unwrap_or(0) != 0)
                || kids.iter().any(|k| child_of_class(d, *k, "UIFlexItem").is_some());
            let flex_room_axes = if is_flex { auto & own_auto } else { 0 };
            let mut sizes: Vec<egui::Vec2> = kids
                .iter()
                .map(|k| {
                    let s = if in_room {
                        self.list_item_in_room(*k, inner, kid_room, scale, auto, flex_room_axes, depth + 1)
                    } else {
                        self.auto_child_size(*k, inner, kid_room, scale, auto, depth + 1)
                    };
                    self.constraint_held(*k, s, scale, auto, depth + 1)
                })
                .collect();
            // A wrapping list breaks at the fill axis' extent — or at its
            // available room (`kid_room`) when the fill axis itself is growing.
            let main_auto = if vertical { auto & 2 != 0 } else { auto & 1 != 0 };
            let room = if vertical { inner.height() } else { inner.width() };
            let wraps = boolp(d, lay, "Wraps", false);
            let wrap_room = if main_auto {
                if vertical { kid_room.y } else { kid_room.x }
            } else {
                room
            };
            let mut lines = list_lines(&sizes, vertical, wraps, wrap_room, gap);
            // A horizontal list splits into lines first, then flexes each line
            // and pushes flexed widths down to AutomaticSize Y items before
            // computing line heights (regardless of Wraps).
            // An automatic row only shrinks overflowing lines (`canGrow = !main_auto`).
            if !vertical {
                let width = wrap_room;
                let fill = enum_u32(eff_prop(d, lay, "HorizontalFlex")) == Some(1);
                for line in &mut lines {
                    let used = line.along;
                    if !main_auto || (width.is_finite() && width > 0.0 && used > width) {
                        let range = line.items.clone();
                        self.flex_heights(&kids[range.clone()], &mut sizes[range.clone()], inner, width - used, fill, scale, depth + 1);
                        let n = range.len();
                        line.along = sizes[range.clone()].iter().map(|s| s.x).sum::<f32>() + gap * n.saturating_sub(1) as f32;
                        line.across = sizes[range].iter().map(|s| s.y).fold(0.0f32, f32::max);
                    }
                }
            }
            let along = lines.iter().map(|l| l.along).fold(0.0f32, f32::max);
            let across = lines.iter().map(|l| l.across).sum::<f32>() + gap * lines.len().saturating_sub(1) as f32;
            let e = if vertical {
                egui::vec2(across, along)
            } else {
                egui::vec2(along, across)
            };
            ext = ext.max(e);
        } else if let Some(lay) = rnode.map_or_else(|| child_of_class(d, r, "UIGridLayout"), |n| n.ui_grid_layout) {
            // A grid holds its cells (CellSize, not the children's Size), in
            // as many lines as the fill axis fits (as `children` places them).
            let vertical = enum_u32(eff_prop(d, lay, "FillDirection")).unwrap_or(1) == 1;
            let cell = udim2(d, lay, "CellSize");
            let cp = udim2(d, lay, "CellPadding");
            let (cw, ch) = apply_cell_constraints(
                d,
                lay,
                cell[0] * inner.width() + cell[1] * scale,
                cell[2] * inner.height() + cell[3] * scale,
                scale,
                inner.size(),
            );
            let px = cp[0] * inner.width() + cp[1] * scale;
            let py = cp[2] * inner.height() + cp[3] * scale;
            let n = kids.len();
            if n > 0 {
                let fits = |room: f32, c: f32, p: f32| -> usize {
                    if room.is_finite() && room > 0.0 {
                        (((room + p) / (c + p).max(1e-3) + 0.001).floor() as usize).max(1)
                    } else {
                        n
                    }
                };
                // The fill axis is the one AutomaticSize doesn't grow.
                let mut per_line = if vertical {
                    if auto & 2 != 0 { n } else { fits(inner.height(), ch, py) }
                } else if auto & 1 != 0 {
                    n
                } else {
                    fits(inner.width(), cw, px)
                };
                let max_cells = num(d, lay, "FillDirectionMaxCells", 0.0) as usize;
                if max_cells > 0 {
                    per_line = per_line.min(max_cells);
                }
                let sort_order = enum_u32(eff_prop(d, lay, "SortOrder")).unwrap_or(2);
                let mut ordered = kids;
                sort_layout_order(d, lay, sort_order, &mut ordered);
                let spans: Vec<(usize, usize)> = ordered
                    .iter()
                    .map(|&k| grid_item_span(d, k, cw, ch, px, py, scale, per_line, vertical))
                    .collect();
                let (cols, rows) = if spans.iter().any(|&(sx, sy)| sx > 1 || sy > 1) {
                    let (_, c, rr) = pack_grid_spans(&spans, per_line, vertical);
                    (c, rr)
                } else {
                    let lines = n.div_ceil(per_line);
                    if vertical {
                        (lines, per_line.min(n))
                    } else {
                        (per_line.min(n), lines)
                    }
                };
                ext = ext.max(egui::vec2(
                    cols as f32 * cw + cols.saturating_sub(1) as f32 * px,
                    rows as f32 * ch + rows.saturating_sub(1) as f32 * py,
                ));
            }
        } else if let Some(lay) = rnode.map_or_else(|| child_of_class(d, r, "UITableLayout"), |n| n.ui_table_layout) {
            let vertical = enum_u32(eff_prop(d, lay, "FillDirection")).unwrap_or(1) == 1;
            let major_col = (enum_u32(eff_prop(d, lay, "MajorAxis")).unwrap_or(0) == 1) ^ !vertical;
            let sort_order = enum_u32(eff_prop(d, lay, "SortOrder")).unwrap_or(2);
            let pad = udim2(d, lay, "Padding");
            let pad_x = pad[0] * inner.width() + pad[1] * scale;
            let pad_y = pad[2] * inner.height() + pad[3] * scale;
            let mut strips = kids;
            sort_layout_order(d, lay, sort_order, &mut strips);
            let mut max_minor = 0usize;
            let mut rows_cells: Vec<Vec<egui::Vec2>> = Vec::with_capacity(strips.len());
            for strip in &strips {
                let mut cells: Vec<Ref> = children(d, *strip)
                    .into_iter()
                    .filter(|c| {
                        d.class_of(*c).is_some_and(|k| doc::is_a(&k, "GuiObject"))
                            && boolp(d, *c, "Visible", true)
                    })
                    .collect();
                sort_layout_order(d, lay, sort_order, &mut cells);
                let szs: Vec<egui::Vec2> = cells
                    .iter()
                    .map(|c| self.auto_child_size(*c, inner, kid_room, scale, auto, depth + 1))
                    .collect();
                max_minor = max_minor.max(szs.len());
                rows_cells.push(szs);
            }
            let (col_w, row_h) = if major_col {
                let mut cw = vec![0.0f32; rows_cells.len()];
                let mut rh = vec![0.0f32; max_minor];
                for (si, cells) in rows_cells.iter().enumerate() {
                    for (ci, sz) in cells.iter().enumerate() {
                        cw[si] = cw[si].max(sz.x);
                        rh[ci] = rh[ci].max(sz.y);
                    }
                }
                (cw, rh)
            } else {
                let mut cw = vec![0.0f32; max_minor];
                let mut rh = vec![0.0f32; rows_cells.len()];
                for (si, cells) in rows_cells.iter().enumerate() {
                    for (ci, sz) in cells.iter().enumerate() {
                        cw[ci] = cw[ci].max(sz.x);
                        rh[si] = rh[si].max(sz.y);
                    }
                }
                (cw, rh)
            };
            if !rows_cells.is_empty() {
                ext = ext.max(egui::vec2(
                    col_w.iter().sum::<f32>() + pad_x * col_w.len().saturating_sub(1) as f32,
                    row_h.iter().sum::<f32>() + pad_y * row_h.len().saturating_sub(1) as f32,
                ));
            }
        } else {
            // While it is measured, its childless children size against its
            // own Size on a growing axis (the Scale part against the room it
            // may grow into, capped by a MaxSize, less its padding against its
            // base size; with no room, the offset alone), not against its
            // content before it grows. A Roblox 0.747 client, RUR
            // fixtures/layout-autosize-aspect6.luau: a (1, 1) frame in a 240 x
            // 60 frame growing on Y with 10 + 10 px of padding counts 60 tall,
            // not 40 (the rule the Anime-Vanguards r-interface project measured).
            let leaf_basis = {
                let own = udim2(d, r, "Size");
                // (only on the axes it grows on itself: deeper down, a holder
                // measured for its parent sizes them against its box)
                let grows = auto & enum_u32(eff_prop(d, r, "AutomaticSize")).unwrap_or(0);
                let cap = rnode
                    .map_or_else(|| child_of_class(d, r, "UISizeConstraint"), |n| n.ui_size_constraint)
                    .map(|c| vec2(d, c, "MaxSize", [f32::INFINITY; 2]));
                let pads = pad_ref.map_or([0.0; 2], |p| {
                    let side = |n: &str, along: f32| {
                        let u = udim(d, p, n);
                        u[0] * along + u[1] * scale
                    };
                    [side("PaddingLeft", size.x) + side("PaddingRight", size.x), side("PaddingTop", size.y) + side("PaddingBottom", size.y)]
                });
                let along = |grows: bool, part: [f32; 2], room: f32, cap: f32, pads: f32, content: f32| match (grows, room.is_finite()) {
                    (false, _) => content,
                    (true, true) => (part[0] * (room.min(cap) - pads).max(0.0) + part[1] * scale).max(0.0),
                    (true, false) => (part[1] * scale).max(0.0),
                };
                let cap = cap.map_or([f32::INFINITY; 2], |m| [constraint_bound(m[0], scale), constraint_bound(m[1], scale)]);
                Rect::from_min_size(Pos2::ZERO, egui::vec2(
                    along(grows & 1 != 0, [own[0], own[1]], room.x, cap[0], pads[0], inner.width()),
                    along(grows & 2 != 0, [own[2], own[3]], room.y, cap[1], pads[1], inner.height()),
                ))
            };
            for k in kids {
                let leaf = !children(d, k).into_iter().any(|c| d.class_of(c).is_some_and(|x| doc::is_a(&x, "GuiObject")));
                let mut s = self.auto_child_size(k, if leaf { leaf_basis } else { inner }, kid_room, scale, auto, depth + 1);
                // A plain frame holding children (not automatic itself) counts
                // on the axes the object grows on by what it holds, laid out
                // in its Size against the room to grow into (`held_extent`);
                // its box counts too where that Size has no Scale part. A Roblox
                // 0.747 client (RUR fixtures/layout-autonested-scalepos.luau,
                // the rule the Anime-Vanguards r-interface project measured): a
                // 40 x 20 frame holding a 100 x 90 one makes an automatic frame
                // 100 x 90; a (0.5, 0.5) one holding a (1, 1) one in 190 x 155 of
                // room counts 47.5 x 38.75.
                let grows = auto & enum_u32(eff_prop(d, r, "AutomaticSize")).unwrap_or(0);
                if !leaf && grows != 0 && depth < 24 && plain_holder(d, k) {
                    let deep = egui::vec2(
                        if grows & 1 != 0 && kid_room.x.is_finite() { kid_room.x } else { inner.width() },
                        if grows & 2 != 0 && kid_room.y.is_finite() { kid_room.y } else { inner.height() },
                    );
                    let boxed = self.own_size_in_auto(k, Rect::from_min_size(Pos2::ZERO, deep), scale, depth + 1, 0, deep).max(egui::Vec2::ZERO);
                    let held = self.held_extent(k, boxed, scale, grows, depth + 1);
                    let sz = udim2(d, k, "Size");
                    if grows & 1 != 0 {
                        s.x = if sz[0] != 0.0 { held.x } else { boxed.x.max(held.x) };
                    }
                    if grows & 2 != 0 {
                        s.y = if sz[2] != 0.0 { held.y } else { boxed.y.max(held.y) };
                    }
                }
                let p = udim2(d, k, "Position");
                let anchor = anchor_point(d, k);
                // (on an axis it grows on, a child's Position Scale counts
                // against an empty content box while it is measured: a 10 px
                // child at 0.5 in a Size (0, 20) frame with 6 + 6 px of
                // padding makes it 22 wide, not 26 — a Roblox 0.747 client,
                // RUR fixtures/layout-autosize-constraint3.luau p_*; r-engine
                // gui/layout/pass.rs `compute_size`, the Anime-Vanguards
                // r-interface project's rule)
                let at = egui::vec2(
                    if auto & 1 != 0 { 0.0 } else { p[0] * inner.width() } + p[1] * scale,
                    if auto & 2 != 0 { 0.0 } else { p[2] * inner.height() } + p[3] * scale,
                );
                if let Some((own, text, carry)) = self.text_child_extent(k, inner, kid_room, scale, auto) {
                    s.x = own;
                    if let Some(h) = carry {
                        s.y = h;
                    }
                    ext.x = ext.x.max(p[1] * scale + text);
                } else {
                    // (measured again on Y alone, it keeps the height the
                    // measure on X gave it)
                    s = with_carry(s, self.m.carried(k));
                }
                let s = self.constraint_held(k, s, scale, auto, depth + 1);
                ext = ext.max(at + egui::vec2(s.x * (1.0 - anchor[0]), s.y * (1.0 - anchor[1])));
            }
        }
        let out = egui::vec2(ext.x + pl + pr, ext.y + pt + pb);
        if depth > 0 {
            self.memo.insert(memo_key, out);
        }
        out
    }

    /// What a UISizeConstraint'd object `k` of size `s` counts for to an
    /// automatic parent on the axes it grows on (`axes`): when it holds
    /// something (children, or its text), what that comes to inside its
    /// padding, held within the constraint's bounds, with the padding's
    /// offsets put back on, where that is more than `s`. So a 30 px MaxSize
    /// object with 6 + 6 px of padding counts 42 holding a 40 px child, 36
    /// holding a 24 px one, and with MinSize 22, 34 holding a 4 px one,
    /// whatever its own Size. A Roblox 0.747 client (RUR
    /// fixtures/layout-autosize-constraint2.luau px_*, py_*, plist_*; the
    /// rule the Anime-Vanguards r-interface project measured).
    fn constraint_held(&mut self, k: Ref, s: egui::Vec2, scale: f32, axes: u32, depth: usize) -> egui::Vec2 {
        let d = self.d;
        if axes == 0 || depth >= 24 || child_of_class(d, k, "UIAspectRatioConstraint").is_some() {
            return s;
        }
        let Some(c) = child_of_class(d, k, "UISizeConstraint") else {
            return s;
        };
        let text = d.class_of(k).is_some_and(|x| matches!(x.as_str(), "TextLabel" | "TextButton" | "TextBox"));
        if !text && !children(d, k).into_iter().any(|g| d.class_of(g).is_some_and(|x| doc::is_a(&x, "GuiObject")) && boolp(d, g, "Visible", true)) {
            return s;
        }
        let (min, max) = (vec2(d, c, "MinSize", [0.0, 0.0]), vec2(d, c, "MaxSize", [f32::INFINITY, f32::INFINITY]));
        if !(min[0] <= max[0] && min[1] <= max[1]) {
            return s;
        }
        let lo = egui::vec2(constraint_bound(min[0], scale), constraint_bound(min[1], scale));
        let hi = egui::vec2(constraint_bound(max[0], scale), constraint_bound(max[1], scale));
        let pads = pad_offsets(d, k, scale);
        let held = (self.content_size_in(k, s, scale, axes, depth, s) - pads).clamp(lo, hi) + pads;
        egui::vec2(if axes & 1 != 0 { s.x.max(held.x) } else { s.x }, if axes & 2 != 0 { s.y.max(held.y) } else { s.y })
    }

    /// Where what `k` holds ends, from its corner, when it is `boxed` big:
    /// its children that hold children size against its content box (less
    /// its padding's offsets) and count by what they hold in turn, plain
    /// holders sized by Scale only by that; its childless children size
    /// against its own Size resolved against `boxed`; the padding's offsets
    /// count on both sides. A Roblox 0.747 client (RUR
    /// fixtures/layout-autonested-scalepos.luau, as the Anime-Vanguards
    /// r-interface project measured): (0.8, 0.8) frames three deep holding a
    /// (1, 1) frame count 0.8⁴ of the room; a 60 x 60 frame with 10 px of
    /// padding holding a (1, 1) frame counts 10 + 60 + 10.
    fn held_extent(&mut self, k: Ref, boxed: egui::Vec2, scale: f32, axes: u32, depth: usize) -> egui::Vec2 {
        let d = self.d;
        let pad = child_of_class(d, k, "UIPadding");
        let off = |name: &str| pad.map_or(0.0, |p| udim(d, p, name)[1] * scale);
        let inset = border_inset(d, k, scale);
        let (near, far) = (egui::vec2(off("PaddingLeft") + inset, off("PaddingTop") + inset), egui::vec2(off("PaddingRight") + inset, off("PaddingBottom") + inset));
        let content = (boxed - near - far).max(egui::Vec2::ZERO);
        let size = udim2(d, k, "Size");
        let resolved = egui::vec2(size[0] * boxed.x + size[1] * scale, size[2] * boxed.y + size[3] * scale).max(egui::Vec2::ZERO);
        let mut end: Option<egui::Vec2> = None;
        for c in children(d, k) {
            if !d.class_of(c).is_some_and(|x| doc::is_a(&x, "GuiObject")) || !boolp(d, c, "Visible", true) {
                continue;
            }
            let holds = children(d, c).into_iter().any(|g| d.class_of(g).is_some_and(|x| doc::is_a(&x, "GuiObject")));
            let basis = if holds { content } else { resolved };
            let s = self.own_size_in_auto(c, Rect::from_min_size(Pos2::ZERO, basis), scale, depth, 0, basis).max(egui::Vec2::ZERO);
            let p = udim2(d, c, "Position");
            let anchor = anchor_point(d, c);
            // Match direct-child AutomaticSize measurement: Position.Scale counts
            // as 0 along the ancestor's growing axes (`axes`), preventing centered
            // oversized descendants (e.g. drop-shadow images with Scale=1, +Offset
            // at Position=(0.5, +elev), Anchor=(0.5, 0.5)) from inflating the
            // AutomaticSize container every frame when a FrameFill mirrors it.
            let corner = near + egui::vec2(
                if axes & 1 != 0 { 0.0 } else { p[0] * content.x } + p[1] * scale - anchor[0] * s.x,
                if axes & 2 != 0 { 0.0 } else { p[2] * content.y } + p[3] * scale - anchor[1] * s.y,
            );
            let s = self.constraint_held(c, s, scale, 3, depth);
            let mut reach = corner + s;
            if holds && depth < 24 {
                if plain_holder(d, c) {
                    let inside = corner + self.held_extent(c, s, scale, axes, depth + 1);
                    let csize = udim2(d, c, "Size");
                    reach.x = if csize[0] != 0.0 { inside.x } else { reach.x.max(inside.x) };
                    reach.y = if csize[2] != 0.0 { inside.y } else { reach.y.max(inside.y) };
                } else if enum_u32(eff_prop(d, c, "AutomaticSize")).unwrap_or(0) == 0
                    && ["UIListLayout", "UIGridLayout", "UITableLayout"].iter().any(|l| child_of_class(d, c, l).is_some())
                    && d.class_of(c).as_deref() != Some("ScrollingFrame")
                {
                    // A non-automatic layout container sized by Scale on a growing
                    // axis reports its layout content extent rather than
                    // Scale * parentRoom.
                    let csize = udim2(d, c, "Size");
                    let gx = axes & 1 != 0 && csize[0] != 0.0;
                    let gy = axes & 2 != 0 && csize[2] != 0.0;
                    if gx || gy {
                        let c_axes = (gx as u32) | ((gy as u32) << 1);
                        let base = egui::vec2(
                            if gx { (csize[1] * scale).max(0.0) } else { s.x },
                            if gy { (csize[3] * scale).max(0.0) } else { s.y },
                        );
                        let ui_scale = child_of_class(d, c, "UIScale").map_or(1.0, |sc| num(d, sc, "Scale", 1.0));
                        let mut c_sz = self.content_size_in(c, base, scale, c_axes, depth + 1, content) * ui_scale;
                        if let Some(sc) = child_of_class(d, c, "UISizeConstraint") {
                            let min = vec2(d, sc, "MinSize", [0.0, 0.0]);
                            let max = vec2(d, sc, "MaxSize", [f32::INFINITY, f32::INFINITY]);
                            if min[0] <= max[0] && min[1] <= max[1] {
                                c_sz.x = c_sz.x.clamp(constraint_bound(min[0], scale * ui_scale), constraint_bound(max[0], scale * ui_scale));
                                c_sz.y = c_sz.y.clamp(constraint_bound(min[1], scale * ui_scale), constraint_bound(max[1], scale * ui_scale));
                            }
                        }
                        let c_sz = c_sz.max(base * ui_scale);
                        if gx {
                            reach.x = near.x + p[0] * content.x + p[1] * scale + c_sz.x * (1.0 - anchor[0]);
                        }
                        if gy {
                            reach.y = near.y + p[2] * content.y + p[3] * scale + c_sz.y * (1.0 - anchor[1]);
                        }
                    }
                }
            }
            end = Some(end.map_or(reach, |e| e.max(reach)));
        }
        end.map_or(egui::Vec2::ZERO, |e| e + far)
    }

    /// A UIListLayout item's size as its AutomaticSize container measures it
    /// with room to grow into (`room` on its growing axes): its Size against
    /// that room, not the container's size before growing; a text item with
    /// a scale width keeps what that measure gave it, a wrapped AutomaticSize
    /// Y one the height its text takes in that width, one growing on X its
    /// width. A Roblox 0.747 client (RUR fixtures/layout-autotext-matrix.luau,
    /// r-engine gui/layout/pass.rs `compute_size`'s flow items and carried
    /// sizes, credit the Anime-Vanguards r-interface project): a (0.5, 0)
    /// label in an AutomaticSize X list frame with 290 px to grow into makes
    /// it 145 wide and is 72.5 there; AutomaticSize X, it stays 145.
    ///
    /// - Non-flex, non-wrap lists (`flex_room_axes == 0`): leaf items resolve
    ///   Scale against `room`, while non-leaf containers (`holds`) report their
    ///   content extent on growing axes (`ReportTypeSelector`).
    /// - Flex or wrapping lists (`Wraps`, `HorizontalFlex`, `VerticalFlex`,
    ///   `ItemLineAlignment`, or a child `UIFlexItem`) that are themselves
    ///   `AutomaticSize` on an axis (`flex_room_axes & axis != 0`): the flex
    ///   auto-size pass resolves each child's `Size` against `room`
    ///   (`maxAutomaticSize`) and overrides only axes where the child itself
    ///   has `AutomaticSize`. This lets `size-0-full` columns and `size-full`
    ///   containers inside Roblox CoreGui's `TouchHelpPage` (`auto-y
    ///   flex-x-between row size-full-0`) span the full Help panel height
    ///   without recursing into nested `Scale * room` feedback loops.
    /// - An item with a FitWithinMaxSize `UIAspectRatioConstraint` takes the
    ///   largest box of its ratio in the room, whatever it holds: the axis the
    ///   list doesn't grow on bounds it, so it can't feed back. The escape
    ///   menu's player card (a size-full, 1:1 picture button over the names)
    ///   is 145 x 201 in Studio, its picture 145 x 145, not the 80 px its
    ///   avatar's label and padding would take.
    #[allow(clippy::too_many_arguments)]
    fn list_item_in_room(&mut self, k: Ref, inner: Rect, room: egui::Vec2, scale: f32, auto: u32, flex_room_axes: u32, depth: usize) -> egui::Vec2 {
        let d = self.d;
        let holds = children(d, k).into_iter().any(|c| d.class_of(c).is_some_and(|x| doc::is_a(&x, "GuiObject")));
        let fits_ratio = holds
            && auto != 3
            && child_of_class(d, k, "UIAspectRatioConstraint")
                .is_some_and(|c| enum_u32(eff_prop(d, c, "AspectType")).unwrap_or(0) == 0);
        let use_room_x = auto & 1 != 0 && room.x.is_finite() && (flex_room_axes & 1 != 0 || !holds || fits_ratio);
        let use_room_y = auto & 2 != 0 && room.y.is_finite() && (flex_room_axes & 2 != 0 || !holds || fits_ratio);
        let basis = egui::vec2(
            if use_room_x { room.x } else { inner.width() },
            if use_room_y { room.y } else { inner.height() },
        );
        let room_in = egui::vec2(
            if auto & 1 != 0 && room.x.is_finite() { room.x.max(inner.width()) } else { inner.width() },
            if auto & 2 != 0 && room.y.is_finite() { room.y.max(inner.height()) } else { inner.height() },
        );
        let mut s = self.own_size_in_auto(k, Rect::from_min_size(Pos2::ZERO, basis), scale, depth, 0, room_in).max(egui::Vec2::ZERO);
        if holds && auto != 0 && depth < 24 && d.class_of(k).as_deref() != Some("ScrollingFrame") && child_of_class(d, k, "UISizeConstraint").is_none() {
            let sz = udim2(d, k, "Size");
            let k_auto = enum_u32(eff_prop(d, k, "AutomaticSize")).unwrap_or(0);
            let gx = !use_room_x && auto & 1 != 0 && sz[0] != 0.0 && k_auto & 1 == 0;
            let gy = !use_room_y && auto & 2 != 0 && sz[2] != 0.0 && k_auto & 2 == 0;
            if gx || gy {
                let axes = (gx as u32) | ((gy as u32) << 1);
                let ui_scale = child_of_class(d, k, "UIScale").map_or(1.0, |sc| num(d, sc, "Scale", 1.0));
                let c = self.content_size_in(k, s, scale, axes, depth, room) * ui_scale;
                if gx {
                    s.x = s.x.max(c.x);
                }
                if gy {
                    s.y = s.y.max(c.y);
                }
            }
        }
        if auto & 1 == 0 || !room.x.is_finite() || !d.class_of(k).is_some_and(|c| matches!(c.as_str(), "TextLabel" | "TextButton" | "TextBox")) {
            // (measured again on Y alone, it keeps what the measure on X gave it)
            return with_carry(s, self.m.carried(k));
        }
        let size = udim2(d, k, "Size");
        if size[0] == 0.0 {
            return s;
        }
        match enum_u32(eff_prop(d, k, "AutomaticSize")).unwrap_or(0) {
            0 => {}
            // growing on Y alone, a wrapped one keeps the height its text
            // takes across the room's share of width, laid out in all the
            // height it may take
            2 => {
                if boolp(d, k, "TextWrapped", false) {
                    let across = (size[0] * room.x + size[1] * scale).max(0.0);
                    let own_h = size[2] * inner.height() + size[3] * scale;
                    let tall = if auto & 2 != 0 { basis.y } else { inner.height() }.max(own_h);
                    s.y = own_h.max(self.m.measure_text(d, k, across, scale, tall).y);
                    self.m.note_carry(k, [None, Some(s.y)]);
                }
            }
            // growing on X, the width it measured
            _ => self.m.note_carry(k, [Some(s.x), None]),
        }
        s
    }

    /// A text child sized by Scale on X (and not growing on X itself) of a
    /// plain container growing on X with room to grow into extends it by its
    /// text rather than by its box, as a Roblox 0.747 client measures (RUR
    /// fixtures/layout-autotext-matrix.luau, r-engine gui/layout/pass.rs
    /// `compute_size`'s text extent): the text laid out in its box resolved
    /// against that room, or, wrapped and not growing on Y alone, in its
    /// Size's offset (a (1, 0) label holding "Hi there" in a 0 px frame
    /// extends it by its widest glyph, 11 px), and unwrapped text at most its
    /// box (a (0.5, 0) label holding a 257 px line in 290 px of room extends
    /// it by 145). Returns the child's own width as the container first
    /// measures it (its Size against the container's), that text's width,
    /// and for an AutomaticSize Y child the height it keeps: its base height
    /// or that text's, whichever is taller, which it is laid out at whatever
    /// width it ends up (a (0.5, 0) "Hi there" label measured one line in
    /// 145 px stays 25 tall at 27 px wide, its text cut there; r-engine's
    /// carried heights).
    fn text_child_extent(&mut self, k: Ref, inner: Rect, room: egui::Vec2, scale: f32, auto: u32) -> Option<(f32, f32, Option<f32>)> {
        let d = self.d;
        if auto & 1 == 0 || !room.x.is_finite() || !d.class_of(k).is_some_and(|c| matches!(c.as_str(), "TextLabel" | "TextButton" | "TextBox")) {
            return None;
        }
        let sz = udim2(d, k, "Size");
        let kid_auto = enum_u32(eff_prop(d, k, "AutomaticSize")).unwrap_or(0);
        if sz[0] == 0.0 || kid_auto & 1 != 0 {
            return None;
        }
        let wrapped = boolp(d, k, "TextWrapped", false);
        let across = sz[0] * room.x + sz[1] * scale;
        let wrap = match (wrapped, kid_auto) {
            (false, _) => f32::INFINITY,
            (true, 2) => across.max(0.0),
            (true, _) => (sz[1] * scale).max(0.0),
        };
        // (its lines counted in its own height, or growing on Y, in all the
        // room below where it sits when that is taller)
        let own_h = sz[2] * inner.height() + sz[3] * scale;
        let tall = match kid_auto {
            2 => own_h.max(room.y - udim2(d, k, "Position")[3] * scale),
            _ => own_h,
        };
        let measured = self.m.measure_text(d, k, wrap, scale, tall);
        let text = if wrapped { measured.x } else { measured.x.min(across.max(0.0)) };
        let keep = (kid_auto == 2).then(|| own_h.max(measured.y));
        if keep.is_some() {
            self.m.note_carry(k, [None, keep]);
        }
        Some(((sz[0] * inner.width() + sz[1] * scale).max(0.0), text, keep))
    }

    /// A child's size as its AutomaticSize parent (growing on `auto`'s axes)
    /// measures it: a child sized by Scale on a growing axis would size
    /// itself from the size being worked out, so it counts with what it
    /// holds instead (its own content, the same way down), as Studio sizes
    /// Archimedes' window (an AutomaticSize Y button whose content sits in a
    /// `UDim2.new(1, 0, 1, -20)` frame: Studio shows the whole panel,
    /// checks/plugins/ref/corpus/screens/archimedes-click-main.jpg).
    pub(super) fn auto_child_size(&mut self, k: Ref, inner: Rect, room: egui::Vec2, scale: f32, auto: u32, depth: usize) -> egui::Vec2 {
        // A parent growing on X leaves its children the room it may grow
        // into, not its width before growing (and on Y its height).
        let room_in = egui::vec2(
            if auto & 1 != 0 { room.x.max(inner.width()) } else { inner.width() },
            if auto & 2 != 0 { room.y.max(inner.height()) } else { inner.height() },
        );
        let mut s = self.own_size_in_auto(k, inner, scale, depth, auto, room_in).max(egui::Vec2::ZERO);
        if depth >= 24 {
            return s;
        }
        let sz = udim2(self.d, k, "Size");
        let grows = |axis: u32, sc: f32| auto & axis != 0 && sc != 0.0;
        let (gx, gy) = (grows(1, sz[0]), grows(2, sz[2]));
        if gx || gy {
            let axes = (gx as u32) | ((gy as u32) << 1);
            let c = self.content_size_in(k, s, scale, axes, depth, room);
            if gx {
                s.x = s.x.max(c.x);
            }
            if gy {
                s.y = s.y.max(c.y);
            }
        }
        s
    }

    /// A horizontal row's items grown or shrunk by `room` (UIFlexItem's grow/shrink
    /// ratio, or every item when the layout's HorizontalFlex is Fill), and those
    /// growing on Y made as tall as their content is at the new width.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn flex_heights(
        &mut self,
        kids: &[Ref],
        sizes: &mut [egui::Vec2],
        parent: Rect,
        room: f32,
        fill: bool,
        scale: f32,
        depth: usize,
    ) {
        let d = self.d;
        if !room.is_finite() || room.abs() <= 1e-4 || kids.is_empty() || depth >= 24 {
            return;
        }
        let ratios: Vec<(f32, f32)> = kids
            .iter()
            .map(|k| match child_of_class(d, *k, "UIFlexItem") {
                Some(item) => flex_ratios(d, item),
                None => if fill { (1.0, 1.0) } else { (0.0, 0.0) },
            })
            .collect();
        let bounds = |k: Ref| -> (f32, f32) {
            if let Some(c) = child_of_class(d, k, "UISizeConstraint") {
                let mn = vec2(d, c, "MinSize", [0.0, 0.0]);
                let mx = vec2(d, c, "MaxSize", [f32::INFINITY, f32::INFINITY]);
                if mn[0] <= mx[0] && mn[1] <= mx[1] {
                    return (constraint_bound(mn[0], scale).max(0.0), constraint_bound(mx[0], scale));
                }
            }
            (0.0, f32::INFINITY)
        };
        if room > 0.0 {
            let sum: f32 = ratios.iter().map(|r| r.0).sum();
            if sum <= 0.0 {
                return;
            }
            for ((k, s), &(gr, _)) in kids.iter().zip(sizes.iter_mut()).zip(&ratios) {
                if gr > 0.0 {
                    let (mn, mx) = bounds(*k);
                    s.x = (s.x + room * gr / sum).clamp(mn, mx);
                    if enum_u32(eff_prop(d, *k, "AutomaticSize")).unwrap_or(0) & 2 != 0 {
                        s.y = self.height_at_width(*k, s.x, parent, scale, depth);
                    }
                }
            }
        } else {
            let wsum: f32 = sizes.iter().zip(&ratios).map(|(s, &(_, sr))| s.x * sr).sum();
            if wsum <= 0.0 {
                return;
            }
            for ((k, s), &(_, sr)) in kids.iter().zip(sizes.iter_mut()).zip(&ratios) {
                if sr > 0.0 {
                    let (mn, mx) = bounds(*k);
                    s.x = (s.x + room * (s.x * sr) / wsum).clamp(mn, mx);
                    if enum_u32(eff_prop(d, *k, "AutomaticSize")).unwrap_or(0) & 2 != 0 {
                        s.y = self.height_at_width(*k, s.x, parent, scale, depth);
                    }
                }
            }
        }
    }

    /// An AutomaticSize Y object's height when it is `width` wide.
    pub(super) fn height_at_width(&mut self, r: Ref, width: f32, parent: Rect, scale: f32, depth: usize) -> f32 {
        let d = self.d;
        let s = udim2(d, r, "Size");
        let base = s[2] * parent.height() + s[3] * scale;
        let c = self.content_size_in(r, egui::vec2(width, base), scale, 2, depth, egui::vec2(width, f32::INFINITY));
        let mut h = base.max(c.y);
        if let Some(sc) = child_of_class(d, r, "UISizeConstraint") {
            let min = vec2(d, sc, "MinSize", [0.0, 0.0]);
            let max = vec2(d, sc, "MaxSize", [f32::INFINITY, f32::INFINITY]);
            if min[0] <= max[0] && min[1] <= max[1] {
                h = h.clamp(constraint_bound(min[1], scale), constraint_bound(max[1], scale));
            }
        }
        let ui_scale = child_of_class(d, r, "UIScale").map_or(1.0, |sc| num(d, sc, "Scale", 1.0));
        h * ui_scale
    }

    /// A GuiObject's size from Size, AutomaticSize and its constraints (and UIScale).
    pub(super) fn own_size(&mut self, r: Ref, parent: Rect, scale: f32, depth: usize) -> egui::Vec2 {
        self.own_size_signed(r, parent, scale, depth).max(egui::Vec2::ZERO)
    }

    /// `own_size` before negative sizes are clamped: Studio reports those
    /// (AbsoluteSize -1, -1 for a Size of -1 px offset, the box placed with
    /// it; Emitter2D's jitter fix makes them for particles near their end).
    pub(super) fn own_size_signed(&mut self, r: Ref, parent: Rect, scale: f32, depth: usize) -> egui::Vec2 {
        // (what grows on Y in it may take the height below its position; in
        // an AutomaticCanvasSize Y canvas, any)
        let d = self.d;
        let canvas_y = d.dom.get_by_ref(r).map(|i| i.parent()).is_some_and(|p| {
            d.class_of(p).as_deref() == Some("ScrollingFrame") && enum_u32(eff_prop(d, p, "AutomaticCanvasSize")).unwrap_or(0) & 2 != 0
        });
        let room_h = if canvas_y { f32::INFINITY } else { parent.height() };
        self.own_size_in_auto(r, parent, scale, depth, 0, egui::vec2(parent.width(), room_h))
    }

    /// `parent_room`: the size the parent may be, for what grows in it.
    fn own_size_in_auto(&mut self, r: Ref, parent: Rect, scale: f32, depth: usize, parent_auto: u32, parent_room: egui::Vec2) -> egui::Vec2 {
        let cached_node = self.m.node_of(r);
        if let Some(n) = cached_node {
            if n.auto_size == 0 && (n.mods & mod_mask::HAS_SIZE_MOD) == 0 {
                let (sw, sh) = match n.size_constraint {
                    1 => (parent.width(), parent.width()),
                    2 => (parent.height(), parent.height()),
                    _ => (parent.width(), parent.height()),
                };
                let mut size = egui::vec2(n.size[0] * sw + n.size[1] * scale, n.size[2] * sh + n.size[3] * scale);
                if n.scale_val != 1.0 {
                    size *= n.scale_val;
                }
                return size;
            }
        }
        // (an AutomaticSize object is sized by its first measure and by where
        // its children end up: memoized below the top so a chain of them stays linear)
        let memo_key = (r, parent.width().to_bits(), parent.height().to_bits(), scale.to_bits(), parent_auto, parent_room.x.to_bits(), parent_room.y.to_bits());
        if depth > 0 {
            if let Some(&kept) = self.own_memo.get(&memo_key) {
                return kept;
            }
        }
        let d = self.d;
        let s = cached_node.map_or_else(|| udim2(d, r, "Size"), |n| n.size);
        // SizeConstraint (RelativeXY 0, RelativeXX 1, RelativeYY 2).
        let (sw, sh) = match cached_node.map(|n| n.size_constraint).or_else(|| enum_u32(eff_prop(d, r, "SizeConstraint"))) {
            Some(1) => (parent.width(), parent.width()),
            Some(2) => (parent.height(), parent.height()),
            _ => (parent.width(), parent.height()),
        };
        let mut size = egui::vec2(s[0] * sw + s[1] * scale, s[2] * sh + s[3] * scale);
        let sc_ref = cached_node.map_or_else(|| child_of_class(d, r, "UISizeConstraint"), |n| n.ui_size_constraint);
        let ar_ref = cached_node.map_or_else(|| child_of_class(d, r, "UIAspectRatioConstraint"), |n| n.ui_aspect_constraint);
        let apply_constraints = |size: &mut egui::Vec2| {
            if let Some(c) = sc_ref {
                let min = vec2(d, c, "MinSize", [0.0, 0.0]);
                let max = vec2(d, c, "MaxSize", [f32::INFINITY, f32::INFINITY]);
                if min[0] <= max[0] && min[1] <= max[1] {
                    size.x = size.x.clamp(constraint_bound(min[0], scale), constraint_bound(max[0], scale));
                    size.y = size.y.clamp(constraint_bound(min[1], scale), constraint_bound(max[1], scale));
                }
            }
            if let Some(c) = ar_ref {
                let ratio = num(d, c, "AspectRatio", 1.0).max(1e-3);
                let auto_gx = parent_auto & 1 != 0 && s[0] != 0.0;
                let auto_gy = parent_auto & 2 != 0 && s[2] != 0.0;
                let sx = if size.x < 0.0 { -1.0 } else { 1.0 };
                let sy = if size.y < 0.0 { -1.0 } else { 1.0 };
                let (mut ax, mut ay) = (size.x.abs(), size.y.abs());
                if enum_u32(eff_prop(d, c, "AspectType")) == Some(1) {
                    if enum_u32(eff_prop(d, c, "DominantAxis")) == Some(1) {
                        ax = ay * ratio;
                    } else {
                        ay = ax / ratio;
                    }
                    if parent.width() > 0.0 && parent_auto & 1 == 0 && ax > parent.width() {
                        ax = parent.width();
                        ay = ax / ratio;
                    }
                    if parent.height() > 0.0 && parent_auto & 2 == 0 && ay > parent.height() {
                        ay = parent.height();
                        ax = ay * ratio;
                    }
                } else if auto_gy && !auto_gx {
                    ay = ax / ratio;
                } else if auto_gx && !auto_gy {
                    ax = ay * ratio;
                } else if ax / ay.max(1e-3) > ratio {
                    ax = ay * ratio;
                } else {
                    ay = ax / ratio;
                }
                size.x = ax * sx;
                size.y = ay * sy;
            }
        };
        let unfitted = size;
        apply_constraints(&mut size);
        // AutomaticSize: None 0, X 1, Y 2, XY 3 (runs after UISizeConstraint/AspectRatio, matching Studio).
        let auto = enum_u32(eff_prop(d, r, "AutomaticSize")).unwrap_or(0);
        let mut base = None;
        if auto != 0 && depth < 24 {
            let px = udim2(d, r, "Position");
            let anchor = anchor_point(d, r);
            let pos_x = px[0] * parent.width() + px[1] * scale;
            let room = if anchor[0] > 0.5 {
                pos_x / anchor[0]
            } else {
                (parent_room.x - pos_x) / (1.0 - anchor[0]).max(1e-3)
            }
            .min(parent_room.x)
            .max(0.0);
            // (on Y the room below its position, drawn toward the room above
            // by its AnchorPoint, `room_to_grow`)
            let room_h = room_to_grow(parent_room.y, px[2] * parent.height() + px[3] * scale, anchor[1]).max(0.0);
            let (room, room_h) = match child_of_class(d, r, "UISizeConstraint") {
                Some(c) => {
                    let min = vec2(d, c, "MinSize", [0.0, 0.0]);
                    let max = vec2(d, c, "MaxSize", [f32::INFINITY, f32::INFINITY]);
                    if min[0] <= max[0] && min[1] <= max[1] {
                        (
                            if auto & 1 != 0 { room.min(constraint_bound(max[0], scale)) } else { room },
                            room_h.min(constraint_bound(max[1], scale)),
                        )
                    } else {
                        (room, room_h)
                    }
                }
                _ => (room, room_h),
            };
            // On an automatic axis a UISizeConstraint bounds the content
            // inside the padding's offsets; the object is then constrained as
            // any is (MaxSize caps it) and its children keep laying out in
            // the box its content asked for (a Roblox 0.747 client, RUR
            // fixtures/layout-autosize-constraint.luau: MinSize 22 with 6 + 6
            // px of padding makes a frame holding a 10 px child 34 wide;
            // r-engine gui/layout/pass.rs `compute_size`, credit the
            // Anime-Vanguards r-interface project). (An object with a
            // UIAspectRatioConstraint sizes by that rule instead: with MaxSize
            // 50 tall, one holding a 260 x 100 box is 150 x 100, RUR
            // fixtures/layout-autosize-aspect7.luau max_h50_b260x100.)
            let bounds = child_of_class(d, r, "UISizeConstraint").filter(|_| child_of_class(d, r, "UIAspectRatioConstraint").is_none()).and_then(|c| {
                let min = vec2(d, c, "MinSize", [0.0, 0.0]);
                let max = vec2(d, c, "MaxSize", [f32::INFINITY, f32::INFINITY]);
                (min[0] <= max[0] && min[1] <= max[1]).then(|| {
                    (
                        egui::vec2(constraint_bound(min[0], scale), constraint_bound(min[1], scale)),
                        egui::vec2(constraint_bound(max[0], scale), constraint_bound(max[1], scale)),
                    )
                })
            });
            let pad_offsets = pad_offsets(d, r, scale);
            // (the padding comes off, the rest is held within the bounds, the
            // padding goes back on)
            let bound_content = |held: egui::Vec2| {
                bounds.map_or(held, |(lo, hi)| (held - pad_offsets).clamp(lo, hi) + pad_offsets)
            };
            // A UIAspectRatioConstraint (FitWithinMaxSize) on an automatic
            // object that holds children takes the width from what they hold
            // fitted to the ratio, and the height from that width: the content
            // inside the padding, measured at the base Size, its height as far
            // as the ratio lets the content's width carry it, plus the top and
            // bottom padding on an automatic height, times the ratio; no less
            // than the fitted base width and, unless the width grows, no more
            // than the base width. Then the children lay out in that box and
            // push the growing axes further. A Roblox 0.747 client (RUR
            // fixtures/layout-autosize-aspect*.luau; the rule the
            // Anime-Vanguards r-interface project measured): a 240 x 60 frame
            // of ratio 3 growing on Y holding a (1, 1) frame and an 80 px box
            // is 240 x 80; with a 110 px box, 240 x 110.
            let fit_ratio = child_of_class(d, r, "UIAspectRatioConstraint")
                .filter(|a| enum_u32(eff_prop(d, *a, "AspectType")).unwrap_or(0) == 0)
                .map(|a| num(d, a, "AspectRatio", 1.0).max(1e-3))
                .filter(|_| children(d, r).into_iter().any(|k| d.class_of(k).is_some_and(|x| doc::is_a(&x, "GuiObject")) && boolp(d, k, "Visible", true)));
            let old_x = size.x;
            if let Some(ratio) = fit_ratio {
                let mut held = self.content_size_in(r, unfitted, scale, auto, depth, egui::vec2(room, room_h)) - pad_offsets;
                // (on an axis it doesn't grow on, a plain holder's children
                // count where they end, save those that hold children and are
                // sized by Scale there: they count by what they hold, measured
                // below them, not by the holder's own box; RUR
                // fixtures/layout-autosize-aspect5.luau halfleaf: 90 wide, the
                // fitted base, beside a 10 px bar)
                if auto != 3 && !["UIListLayout", "UIGridLayout"].iter().any(|c| child_of_class(d, r, c).is_some()) {
                    let inner = Rect::from_min_size(Pos2::ZERO, (unfitted - pad_offsets).max(egui::Vec2::ZERO));
                    let mut natural = egui::Vec2::ZERO;
                    for k in children(d, r) {
                        if !d.class_of(k).is_some_and(|c| doc::is_a(&c, "GuiObject")) || !boolp(d, k, "Visible", true) {
                            continue;
                        }
                        let s = self.own_size_in_auto(k, inner, scale, depth + 1, 0, inner.size()).max(egui::Vec2::ZERO);
                        let sz = udim2(d, k, "Size");
                        let holds = children(d, k).into_iter().any(|c| d.class_of(c).is_some_and(|x| doc::is_a(&x, "GuiObject")));
                        let p = udim2(d, k, "Position");
                        let anchor = anchor_point(d, k);
                        let end = egui::vec2(p[0] * inner.width() + p[1] * scale + s.x * (1.0 - anchor[0]), p[2] * inner.height() + p[3] * scale + s.y * (1.0 - anchor[1]));
                        if !(holds && sz[0] != 0.0) {
                            natural.x = natural.x.max(end.x);
                        }
                        if !(holds && sz[2] != 0.0) {
                            natural.y = natural.y.max(end.y);
                        }
                    }
                    if auto & 1 == 0 {
                        held.x = natural.x;
                    }
                    if auto & 2 == 0 {
                        held.y = natural.y;
                    }
                }
                let tall = held.y.min(held.x / ratio);
                let pads_y = if auto & 2 != 0 { pad_offsets.y } else { 0.0 };
                let mut wide = ratio * (tall + pads_y);
                if auto == 3 {
                    wide = wide.min(unfitted.x.max(ratio * tall + pad_offsets.x));
                }
                let fitted = size;
                let w = if auto & 1 != 0 { fitted.x.max(wide) } else { unfitted.x.min(fitted.x.max(wide)) };
                let h = if auto & 2 != 0 { w / ratio } else { (w / ratio).min(unfitted.y) };
                size = egui::vec2(w, h);
            } else {
                let c = bound_content(self.content_size_in(r, size, scale, auto, depth, egui::vec2(room, room_h)));
                if auto & 1 != 0 {
                    size.x = size.x.max(c.x);
                }
                if auto == 3 && size.x > old_x {
                    let c = bound_content(self.content_size_in(r, size, scale, 2, depth, egui::vec2(size.x, room_h)));
                    size.y = size.y.max(c.y);
                } else if auto & 2 != 0 {
                    size.y = size.y.max(c.y);
                }
            }
            // The children laid out in the size that measure found push the
            // object further where they end up past it, and keep laying out
            // against that size, not the one they push it to (a Roblox 0.747
            // client, RUR fixtures/layout-autotext-matrix.luau; r-engine
            // gui/layout/pass.rs `compute_size`'s second pass): a (0.5, 30)
            // label holding "Hi there" (54 px) measures a 0 px AutomaticSize X
            // frame 54 wide, is 0.5 × 54 + 30 = 57 wide there, and the frame
            // ends 57 wide with its label still 57.
            // A UISizeConstraint caps the size first; where the children end
            // up pushes it past a MaxSize too (a 40 px child of a frame capped
            // at 30 makes it 40: RUR fixtures/layout-autosize-constraint.luau).
            let measured = size;
            // (an aspect ratio sizes the object by its own rule unless it is
            // the holder rule above)
            let aspect_other = fit_ratio.is_none() && child_of_class(d, r, "UIAspectRatioConstraint").is_some();
            let laid = if aspect_other { egui::Vec2::ZERO } else { self.laid_out_extent(r, measured, scale, depth) };
            if let Some((lo, hi)) = bounds {
                if auto & 1 != 0 {
                    size.x = size.x.clamp(lo.x, hi.x);
                }
                if auto & 2 != 0 {
                    size.y = size.y.clamp(lo.y, hi.y);
                }
            }
            if auto & 1 != 0 {
                size.x = size.x.max(laid.x);
            }
            if auto & 2 != 0 {
                size.y = size.y.max(laid.y);
            }
            if size != measured {
                base = Some(measured);
            }
        }
        let ui_scale = child_of_class(d, r, "UIScale").map_or(1.0, |sc| num(d, sc, "Scale", 1.0));
        if depth == 0 {
            self.m.note_base(r, base.map(|b: egui::Vec2| b * ui_scale));
        }
        let out = size * ui_scale;
        if depth > 0 {
            self.own_memo.insert(memo_key, out);
        }
        out
    }

    /// Where a plain container's children (no UIListLayout, UIGridLayout,
    /// UITableLayout or UIPageLayout, and no UIAspectRatioConstraint, which
    /// sizes its object by its own rule) end up from its content's origin
    /// when it is `size`: their Size and Position against it less its
    /// padding, whose scale resolves against `size` within its
    /// UISizeConstraint, the padding itself not counted (a 40 px child of a
    /// frame capped at 30 with 0.1 scale padding makes it 40: RUR
    /// fixtures/layout-autosize-constraint.luau, r-engine
    /// `compute_size`, `place_child_resolved`).
    fn laid_out_extent(&mut self, r: Ref, size: egui::Vec2, scale: f32, depth: usize) -> egui::Vec2 {
        let d = self.d;
        let rnode = self.m.node_of(r);
        let (list, has_other_layout, sc_ref, pad_ref) = match rnode {
            Some(n) => (
                n.ui_list_layout,
                n.ui_grid_layout.is_some() || n.ui_table_layout.is_some() || n.ui_page_layout.is_some(),
                n.ui_size_constraint,
                n.ui_padding,
            ),
            None => (
                child_of_class(d, r, "UIListLayout"),
                ["UIGridLayout", "UITableLayout", "UIPageLayout"].iter().any(|c| child_of_class(d, r, c).is_some()),
                child_of_class(d, r, "UISizeConstraint"),
                child_of_class(d, r, "UIPadding"),
            ),
        };
        if has_other_layout
            || list.is_some_and(|l| {
                boolp(d, l, "Wraps", false) || ["HorizontalFlex", "VerticalFlex"].iter().any(|f| enum_u32(eff_prop(d, l, f)).unwrap_or(0) != 0)
            })
        {
            return egui::Vec2::ZERO;
        }
        let mut basis = size;
        if let Some(c) = sc_ref {
            let min = vec2(d, c, "MinSize", [0.0, 0.0]);
            let max = vec2(d, c, "MaxSize", [f32::INFINITY, f32::INFINITY]);
            if min[0] <= max[0] && min[1] <= max[1] {
                basis.x = basis.x.clamp(constraint_bound(min[0], scale), constraint_bound(max[0], scale));
                basis.y = basis.y.clamp(constraint_bound(min[1], scale), constraint_bound(max[1], scale));
            }
        }
        let pad = |name: &str, along: f32| pad_ref.map_or(0.0, |p| {
            let u = udim(d, p, name);
            u[0] * along + u[1] * scale
        });
        let (pl, pr, pt, pb) = (pad("PaddingLeft", basis.x), pad("PaddingRight", basis.x), pad("PaddingTop", basis.y), pad("PaddingBottom", basis.y));
        let inner = Rect::from_min_size(Pos2::ZERO, egui::vec2((size.x - pl - pr).max(0.0), (size.y - pt - pb).max(0.0)));
        let Some(rinst) = d.dom.get_by_ref(r) else { return egui::Vec2::ZERO };
        let mut ext = egui::Vec2::ZERO;
        if let Some(lay) = list {
            // A list is laid out in that size too, its scale Padding against
            // it: where its items end pushes the object further.
            let vertical = enum_u32(eff_prop(d, lay, "FillDirection")).unwrap_or(1) == 1;
            let p = udim(d, lay, "Padding");
            let gap = p[0] * if vertical { inner.height() } else { inner.width() } + p[1] * scale;
            let (mut along, mut across, mut count) = (0.0f32, 0.0f32, 0usize);
            for &k in rinst.children() {
                if !d.class_of(k).is_some_and(|c| doc::is_a(&c, "GuiObject")) {
                    continue;
                }
                let vis = self.m.node_of(k).map_or_else(|| boolp(d, k, "Visible", true), |n| n.visible);
                if !vis {
                    continue;
                }
                let s = with_carry(self.own_size_in_auto(k, inner, scale, depth + 1, 0, inner.size()).max(egui::Vec2::ZERO), self.m.carried(k));
                if count > 0 {
                    along += gap;
                }
                along += if vertical { s.y } else { s.x };
                across = across.max(if vertical { s.x } else { s.y });
                count += 1;
            }
            return if vertical { egui::vec2(across, along) } else { egui::vec2(along, across) };
        }
        for &k in rinst.children() {
            if !d.class_of(k).is_some_and(|c| doc::is_a(&c, "GuiObject")) {
                continue;
            }
            let kn = self.m.node_of(k);
            let vis = kn.map_or_else(|| boolp(d, k, "Visible", true), |n| n.visible);
            if !vis {
                continue;
            }
            let mut s = self.own_size_in_auto(k, inner, scale, depth + 1, 0, inner.size()).max(egui::Vec2::ZERO);
            s = with_carry(s, self.m.carried(k));
            let (p, anchor) = match kn {
                Some(n) => (n.pos, n.anchor),
                None => (udim2(d, k, "Position"), anchor_point(d, k)),
            };
            let at = egui::vec2(p[0] * inner.width() + p[1] * scale, p[2] * inner.height() + p[3] * scale);
            ext = ext.max(at + egui::vec2(s.x * (1.0 - anchor[0]), s.y * (1.0 - anchor[1])));
        }
        ext
    }
}

impl Walk<'_, '_> {
    #[inline]
    fn memo_origin(parent: Rect, laid: Option<Rect>) -> Pos2 {
        laid.map_or(parent.min, |l| l.min)
    }

    /// Translation-invariant memo key: depends on sizes, relative offsets,
    /// linear transform, style/scale/z, NOT on absolute canvas origin or clip.
    fn memo_key(&self, parent: Rect, laid: Option<Rect>, dn: &Down, canvas: Option<egui::Vec2>) -> [u32; 22] {
        let basis = canvas.unwrap_or(egui::vec2(-1.0, -1.0));
        let (has_laid, lw, lh, rel_px, rel_py) = match laid {
            Some(l) => (1.0f32, l.width(), l.height(), l.min.x - parent.min.x, l.min.y - parent.min.y),
            None => (0.0f32, 0.0, 0.0, 0.0, 0.0),
        };
        [
            parent.width(), parent.height(),
            has_laid, lw, lh, rel_px, rel_py,
            dn.aff.m[0], dn.aff.m[1], dn.aff.m[2], dn.aff.m[3],
            dn.alpha, dn.tint[0], dn.tint[1], dn.tint[2], dn.scale, dn.z as f32,
            self.global_z as u32 as f32, self.abs_offset[0], self.abs_offset[1],
            basis.x, basis.y,
        ]
        .map(f32::to_bits)
    }

    fn lens(&self) -> [usize; 6] {
        [
            self.items.len(),
            self.hits.len(),
            self.boxes.len(),
            self.gui.walk_reads.len(),
            self.gui.walk_kids.len(),
            self.gui.walk_vf_meta.len(),
        ]
    }

    /// Notes that the current memo skipped painting geometry in `bounds` due to
    /// the active clip rect so shifting `bounds` into view invalidates the memo.
    #[inline]
    pub(super) fn note_cull(&mut self, bounds: Rect) {
        if let Some(top) = self.rec.last_mut() {
            top.had_cull = true;
            top.cull_bounds = top.cull_bounds.union(bounds);
        }
    }

    /// Notes that the current memo baked an ancestor clip edge into an inner
    /// clip rect and therefore cannot be replayed at a shifted origin or clip.
    #[inline]
    fn note_exact_origin(&mut self) {
        if let Some(top) = self.rec.last_mut() {
            top.needs_exact_origin = true;
        }
    }

    /// Ends the innermost memo's current run of own pieces.
    fn close_own(&mut self) {
        let lens = self.lens();
        let Some(top) = self.rec.last_mut() else { return };
        if lens != top.start {
            let s = top.start;
            let items = self.items[s[0]..].to_vec();
            for it in &items {
                if it.rot_clips.is_some() {
                    top.needs_exact_origin = true;
                }
                let b = it.local_bounds;
                if !b.is_negative() {
                    let b = if it.aff.is_id() {
                        b
                    } else {
                        let c = [b.left_top(), b.right_top(), b.right_bottom(), b.left_bottom()]
                            .map(|p| it.aff.apply(p));
                        Rect::from_points(&c)
                    };
                    let b = if it.offset == egui::Vec2::ZERO { b } else { b.translate(it.offset) };
                    top.visual_bounds = top.visual_bounds.union(b.expand(2.0));
                }
            }
            top.segs.push(Seg::Own {
                items,
                hits: self.hits[s[1]..].to_vec(),
                boxes: self.boxes[s[2]..].to_vec(),
                reads: self.gui.walk_reads[s[3]..].to_vec(),
                kids: self.gui.walk_kids[s[4]..].to_vec(),
                vfs: self.gui.walk_vf_meta[s[5]..].to_vec(),
            });
        }
        top.start = lens;
    }

    /// Shifts a `Memo`'s `Seg::Own` items, hits, and boxes by `delta`, applying
    /// `live_clip` and skipping shapes/hits when the whole subtree is outside `live_clip`.
    fn replay_memo_shifted(
        &mut self,
        k: Ref,
        live_origin: Pos2,
        delta: egui::Vec2,
        live_clip: Rect,
        m: &Memo,
    ) {
        let exact = delta == egui::Vec2::ZERO && m.recorded_clip == live_clip;
        let visible_subtree = live_clip == Rect::EVERYTHING
            || (!m.local_visual_bounds.is_negative()
                && m.local_visual_bounds
                    .translate(m.origin.to_vec2() + delta)
                    .expand(mech::GUI_CULL_MARGIN)
                    .intersects(live_clip));
        let mut replay_culled_hit = false;
        let clip_unchanged = m.recorded_clip == live_clip;
        let outer_inner_clip = self.current_inner_clip();
        // Propagate subtree bounds & flags into enclosing `Rec` if one is recording.
        if let Some(top) = self.rec.last_mut() {
            let shift = m.origin.to_vec2() + delta;
            if !m.local_visual_bounds.is_negative() {
                let shifted_vis = m.local_visual_bounds.translate(shift);
                top.visual_bounds = top.visual_bounds.union(shifted_vis);
                if !visible_subtree {
                    top.had_cull = true;
                    top.cull_bounds = top.cull_bounds.union(shifted_vis);
                }
            }
            if m.had_cull {
                top.had_cull = true;
                if !m.local_cull_bounds.is_negative() {
                    top.cull_bounds = top.cull_bounds.union(m.local_cull_bounds.translate(shift));
                }
            }
            if m.needs_exact_origin {
                top.needs_exact_origin = true;
            }
        }
        self.replaying += 1;
        for s in &m.segs {
            match s {
                Seg::Own { items, hits, boxes, reads, kids, vfs } => {
                    if visible_subtree {
                        for it in items {
                            let new_clip = if exact {
                                it.clip
                            } else if it.inner_clip == Rect::EVERYTHING {
                                live_clip
                            } else {
                                it.inner_clip.translate(delta).intersect(live_clip)
                            };
                            if new_clip != Rect::EVERYTHING {
                                if !new_clip.is_positive() {
                                    continue;
                                }
                                let ib = it.local_bounds;
                                if !ib.is_negative() && it.aff.is_id() {
                                    if !ib
                                        .translate(it.offset + delta)
                                        .expand(mech::GUI_CULL_MARGIN)
                                        .intersects(new_clip)
                                    {
                                        continue;
                                    }
                                }
                            }
                            self.seq += 1;
                            let mut it = it.clone();
                            it.seq = self.seq;
                            it.offset += delta;
                            it.clip = new_clip;
                            it.inner_clip = if it.inner_clip == Rect::EVERYTHING {
                                outer_inner_clip
                            } else {
                                it.inner_clip.translate(delta).intersect(outer_inner_clip)
                            };
                            self.items.push(it);
                        }
                        for h in hits {
                            let mut h = h.clone();
                            if delta != egui::Vec2::ZERO {
                                h.rect = h.rect.translate(delta);
                                if !h.aff.is_id() {
                                    let mat = h.aff.m;
                                    h.aff.t[0] += delta.x - (mat[0] * delta.x + mat[1] * delta.y);
                                    h.aff.t[1] += delta.y - (mat[2] * delta.x + mat[3] * delta.y);
                                }
                            }
                            if !exact {
                                let new_clip = if h.inner_clip == Rect::EVERYTHING {
                                    live_clip
                                } else if h.r == k && h.clip == Some(m.recorded_clip) {
                                    live_clip
                                } else {
                                    h.inner_clip.translate(delta).intersect(live_clip)
                                };
                                h.clip = (new_clip != Rect::EVERYTHING).then_some(new_clip);
                            }
                            h.inner_clip = if h.inner_clip == Rect::EVERYTHING {
                                outer_inner_clip
                            } else {
                                h.inner_clip.translate(delta).intersect(outer_inner_clip)
                            };
                            if let Some(c) = h.clip {
                                if h.aff.is_id() && !h.rect.intersects(c) {
                                    replay_culled_hit = true;
                                    if let Some(top) = self.rec.last_mut() {
                                        top.had_cull = true;
                                        top.cull_bounds = top.cull_bounds.union(h.rect);
                                    }
                                    continue;
                                }
                            }
                            self.hits.push(h);
                        }
                        let _ = replay_culled_hit;
                    }
                    if !self.gui.walk_paint_only {
                        if delta == egui::Vec2::ZERO {
                            for (r, b) in boxes {
                                self.gui.layout.insert(*r, *b);
                                self.boxes.push((*r, *b));
                            }
                        } else {
                            for (r, b) in boxes {
                                let mut b = *b;
                                if *r == k {
                                    if let Some(bp) = m.own_box_pos {
                                        let abs_min = bp.abs_min(live_origin);
                                        let hx = b.size[0] * 0.5;
                                        let hy = b.size[1] * 0.5;
                                        b.pos = [
                                            (abs_min.x + hx) - hx + self.abs_offset[0],
                                            (abs_min.y + hy) - hy + self.abs_offset[1],
                                        ];
                                    } else {
                                        b.pos[0] += delta.x;
                                        b.pos[1] += delta.y;
                                    }
                                } else {
                                    b.pos[0] += delta.x;
                                    b.pos[1] += delta.y;
                                }
                                self.gui.layout.insert(*r, b);
                                self.boxes.push((*r, b));
                            }
                        }
                        self.gui.walk_reads.extend_from_slice(reads);
                        self.gui.walk_kids.extend_from_slice(kids);
                    }
                    for &(r, size, id) in vfs {
                        self.gui.walk_vfs.push(r);
                        self.gui.walk_vf_meta.push((r, size, id));
                        self.gui.vf_live.insert(r);
                        self.gui.vf_size.insert(r, size);
                        self.gui.vf_walked.insert(r, Some(id));
                    }
                }
                Seg::Child { r, parent, laid, dn, inner_clip, canvas } => {
                    let mut child_parent = *parent;
                    let mut child_laid = *laid;
                    let mut child_dn = *dn;
                    if delta != egui::Vec2::ZERO {
                        child_parent = child_parent.translate(delta);
                        if let Some(l) = &mut child_laid {
                            *l = l.translate(delta);
                        }
                        if !child_dn.aff.is_id() {
                            let mat = child_dn.aff.m;
                            child_dn.aff.t[0] += delta.x - (mat[0] * delta.x + mat[1] * delta.y);
                            child_dn.aff.t[1] += delta.y - (mat[2] * delta.x + mat[3] * delta.y);
                        }
                    }
                    if !clip_unchanged || delta != egui::Vec2::ZERO {
                        child_dn.clip = if *inner_clip == Rect::EVERYTHING {
                            live_clip
                        } else {
                            inner_clip.translate(delta).intersect(live_clip)
                        };
                    }
                    // Match cold walk's `clipped_empty`: when a `ClipsDescendants`
                    // container's inner clip intersects `live_clip` to empty, skip
                    // its children (and record `had_cull` on any enclosing `Rec`).
                    if *inner_clip != Rect::EVERYTHING && child_dn.aff.is_id() && !child_dn.clip.is_positive() {
                        if let Some(top) = self.rec.last_mut() {
                            top.had_cull = true;
                            top.cull_bounds = top.cull_bounds.union(inner_clip.translate(delta));
                        }
                        continue;
                    }
                    self.object_memo(*r, child_parent, child_laid, child_dn, *canvas);
                }
            }
        }
        self.replaying -= 1;
        self.gui.memo_hits += 1;
    }

    /// A child GuiObject: from its memo when it has a valid one, else walked
    /// (and its memo written, unless something it drew changes by itself).
    fn object_memo(&mut self, k: Ref, parent: Rect, laid: Option<Rect>, dn: Down, canvas: Option<egui::Vec2>) {
        if self.replaying == 0 {
            self.close_own();
            let inner_clip = self.current_inner_clip();
            if let Some(top) = self.rec.last_mut() {
                top.segs.push(Seg::Child { r: k, parent, laid, dn, inner_clip, canvas });
            }
        }
        let origin = Self::memo_origin(parent, laid);
        let key = self.memo_key(parent, laid, &dn, canvas);
        let hit_memo = (!self.gui.memo_off && self.gui.rot_clips.is_empty())
            .then(|| self.gui.memo.get(&k))
            .flatten()
            .filter(|m| {
                if m.key != key {
                    return false;
                }
                let delta = origin - m.origin;
                if m.needs_exact_origin && (delta != egui::Vec2::ZERO || m.recorded_clip != dn.clip) {
                    return false;
                }
                // For rotated ancestors, verify `dn.aff.t` matches pure translation by `delta`.
                if !dn.aff.is_id() {
                    let mat = dn.aff.m;
                    let exp_tx = m.recorded_aff_t[0] + delta.x - (mat[0] * delta.x + mat[1] * delta.y);
                    let exp_ty = m.recorded_aff_t[1] + delta.y - (mat[2] * delta.x + mat[3] * delta.y);
                    if (dn.aff.t[0] - exp_tx).abs() > 1e-4 || (dn.aff.t[1] - exp_ty).abs() > 1e-4 {
                        return false;
                    }
                }
                // If this memo skipped painting/children due to clip culling when recorded,
                // it can only be replayed while its culled bounds remain outside the live clip.
                if m.had_cull && (m.recorded_clip != dn.clip || delta != egui::Vec2::ZERO) {
                    if dn.clip == Rect::EVERYTHING
                        || m.local_cull_bounds.translate(origin.to_vec2()).intersects(dn.clip)
                    {
                        return false;
                    }
                }
                // Check if any `Seg::Child` clip flips between positive and empty vs recorded.
                if !m.segs.is_empty() && (m.recorded_clip != dn.clip || delta != egui::Vec2::ZERO) {
                    let clip_flipped = m.segs.iter().any(|s| match s {
                        Seg::Child { dn: cdn, inner_clip, .. } if *inner_clip != Rect::EVERYTHING && cdn.aff.is_id() => {
                            let was_pos = cdn.clip.is_positive();
                            let now_pos = inner_clip.translate(delta).intersect(dn.clip).is_positive();
                            !was_pos && now_pos
                        }
                        _ => false,
                    });
                    if clip_flipped {
                        return false;
                    }
                }
                // Also ensure if the memo was recorded partially-visible (so its children were
                // walked) and now `inner_clip.translate(delta).intersect(dn.clip)` becomes empty
                // (so a cold walk would take `clipped_empty` and skip child boxes), we still stay
                // consistent via `replay_memo_shifted` checking `clipped_empty` on each `Seg::Child`.
                m.segs.iter().all(|s| match s {
                    Seg::Own { vfs, .. } => vfs
                        .iter()
                        .all(|&(r, size, id)| self.gui.vf_tex.get(&r) == Some(&(id, size))),
                    Seg::Child { .. } => true,
                })
            })
            .cloned();
        if let Some(m) = hit_memo {
            let delta = origin - m.origin;
            self.replay_memo_shifted(k, origin, delta, dn.clip, &m);
        } else {
            let replaying = std::mem::replace(&mut self.replaying, 0);
            let lens = self.lens();
            self.rec.push(Rec {
                start: lens,
                clip_depth: self.clip_stack.len(),
                segs: Vec::new(),
                no_cache: self.gui.no_cache.take(),
                has_rot_clip: false,
                had_cull: false,
                needs_exact_origin: false,
                own_box_pos: None,
                visual_bounds: Rect::NOTHING,
                cull_bounds: Rect::NOTHING,
            });
            let cur = std::mem::replace(&mut self.cur, k);
            let waiting = std::mem::replace(&mut self.gui.walk_cur, Some(k));
            self.object(k, parent, laid, dn, canvas);
            self.gui.walk_cur = waiting;
            self.cur = cur;
            self.close_own();
            let rec = self.rec.pop().unwrap();
            if let Some(parent_rec) = self.rec.last_mut() {
                if !rec.visual_bounds.is_negative() {
                    parent_rec.visual_bounds = parent_rec.visual_bounds.union(rec.visual_bounds);
                }
                if rec.had_cull {
                    parent_rec.had_cull = true;
                    if !rec.cull_bounds.is_negative() {
                        parent_rec.cull_bounds = parent_rec.cull_bounds.union(rec.cull_bounds);
                    }
                }
                if rec.needs_exact_origin {
                    parent_rec.needs_exact_origin = true;
                }
            }
            if self.gui.no_cache.is_none() && self.gui.rot_clips.is_empty() && !rec.has_rot_clip {
                let inv_origin = -origin.to_vec2();
                let local_visual_bounds = if !rec.visual_bounds.is_negative() {
                    rec.visual_bounds.translate(inv_origin)
                } else {
                    Rect::NOTHING
                };
                let local_cull_bounds = if !rec.cull_bounds.is_negative() {
                    rec.cull_bounds.translate(inv_origin)
                } else {
                    Rect::NOTHING
                };
                self.gui.memo.insert(
                    k,
                    Arc::new(Memo {
                        key,
                        origin,
                        own_box_pos: rec.own_box_pos,
                        recorded_clip: dn.clip,
                        recorded_aff_t: dn.aff.t,
                        had_cull: rec.had_cull,
                        local_visual_bounds,
                        local_cull_bounds,
                        needs_exact_origin: rec.needs_exact_origin,
                        segs: rec.segs,
                    }),
                );
            } else {
                self.gui.memo.remove(&k);
            }
            self.gui.no_cache = rec.no_cache.or(self.gui.no_cache);
            self.replaying = replaying;
            self.gui.memo_walks += 1;
        }
        if self.replaying == 0 {
            let lens = self.lens();
            if let Some(top) = self.rec.last_mut() {
                top.start = lens;
            }
        }
    }

    fn object(&mut self, r: Ref, parent: Rect, laid: Option<Rect>, dn: Down, canvas: Option<egui::Vec2>) {
        fn is_ui_modifier(class: &str) -> bool {
            matches!(class, "Path2D" | "ParticleEmitter2D") || doc::is_a(class, "UIBase")
        }
        let d = self.input.doc;
        let Some(node) = self.gui.node_of(d, r) else {
            return;
        };
        if !node.visible {
            return;
        }
        let class = node.class;
        self.gui.walk_kids.push(r);
        // Keep a canvas child's unscaled basis independent of its screen
        // position. A Rect's max - min would lose precision far from zero.
        let local = canvas.or_else(|| {
            (class == GuiClass::ScrollingFrame && dn.scale > 0.0).then(|| parent.size() / dn.scale)
        }).filter(|_| laid.is_none() && dn.scale > 0.0
            && node.auto_size == 0
            && (node.mods & mod_mask::HAS_SIZE_MOD) == 0);
        // (its Size against that basis, before its own UIScale: placed and
        // sized through f32(parent scale × own scale) as a Roblox client
        // does, f32(unscaled × scale) and f32(f32(anchor × unscaled) × scale);
        // r-engine gui/layout/pass.rs `place_child_resolved`)
        let local_size = local.map(|basis| {
            let s = node.size;
            let (sw, sh) = match node.size_constraint {
                1 => (basis.x, basis.x),
                2 => (basis.y, basis.y),
                _ => (basis.x, basis.y),
            };
            egui::vec2(s[0] * sw + s[1], s[2] * sh + s[3])
        });
        let own_scale = node.scale_val;
        let total_scale = dn.scale * own_scale;
        // Normalize negative Size axes for painting and hit-testing (e.g.
        // Load Character Lite's Exit button uses Size = UDim2.new(0, -30, 0, 30))
        // while preserving signed `AbsoluteSize` / `AbsolutePosition` below.
        let (rect, abs_min, abs_size, own_box_pos) = match laid {
            // Layouts own both position and size (UIGridLayout overrides Size);
            // skip `own_size_signed` so we don't re-record stale unflexed `auto_bases`.
            Some(l) => (l, l.min, self.gui.laid_sizes.remove(&r).unwrap_or(l.size()), OwnBoxPos::Laid),
            None => {
                let mut signed = local_size.map_or_else(|| self.own_size_signed(r, parent, dn.scale, 0), |size| size * total_scale);
                // (a text child its AutomaticSize X parent measured keeps the height
                // that measure gave it, `Sizer::text_child_extent`)
                if let Some(&carry) = self.gui.carries.get(&r) {
                    signed = with_carry(signed, carry);
                }
                let p = node.pos;
                let anchor = node.anchor;
                let anchor_size = |a: f32, size: f32, local: Option<f32>| {
                    local.map_or(a * size, |s| (a * s) * total_scale)
                };
                let anchor_off = [
                    anchor_size(anchor[0], signed.x, local_size.map(|s| s.x)),
                    anchor_size(anchor[1], signed.y, local_size.map(|s| s.y)),
                ];
                let (at, bp) = if let Some(basis) = local {
                    let rel_at = egui::vec2(p[0] * basis.x + p[1], p[2] * basis.y + p[3]) * dn.scale;
                    (
                        parent.min + rel_at,
                        OwnBoxPos::Local { rel_at: [rel_at.x, rel_at.y], anchor_off },
                    )
                } else {
                    let p_scale = [p[0] * parent.width(), p[2] * parent.height()];
                    let p_off = [p[1] * dn.scale, p[3] * dn.scale];
                    (
                        Pos2::new(
                            parent.left() + p_scale[0] + p_off[0],
                            parent.top() + p_scale[1] + p_off[1],
                        ),
                        OwnBoxPos::Parent { p_scale, p_off, anchor_off },
                    )
                };
                let origin = Pos2::new(at.x - anchor_off[0], at.y - anchor_off[1]);
                (Rect::from_two_pos(origin, origin + signed), origin, signed, bp)
            }
        };
        if let Some(top) = self.rec.last_mut() {
            top.own_box_pos = dn.aff.is_id().then_some(own_box_pos);
        }
        // An object a UIListLayout / UIGridLayout places doesn't turn
        // [verified: Studio, AbsoluteRotation 0 for a Rotation 45 child of a
        // list or grid, 45 for its unlaid sibling; a game's overhead
        // streak icon stood tilted].
        let rot = if laid.is_some() { 0.0 } else { node.rotation };
        let mut me = dn;
        me.scale *= own_scale;
        if self.global_z {
            me.z = node.z_index;
        }
        if rot.abs() > 1e-3 {
            me.aff = Aff::rotate_about(rect.center(), rot).then(&dn.aff);
        }
        me.turn += rot;
        let is_canvas_group = class == GuiClass::CanvasGroup;
        let group_t = if is_canvas_group { num(d, r, "GroupTransparency", 0.0).clamp(0.0, 1.0) } else { 0.0 };
        let group_c = if is_canvas_group { color(d, r, "GroupColor3", [1.0, 1.0, 1.0]) } else { [1.0, 1.0, 1.0] };
        let outer_me = me;
        // Exact conservative visual outset including BorderSizePixel, UIStroke
        // thickness, and UIShadow blur+offset+spread so offscreen cards with
        // strokes/shadows are culled accurately instead of disabling culling.
        let mut cull_bounds = rect.expand(mech::GUI_CULL_MARGIN * me.scale);
        let border_px = node.border_px * me.scale;
        if border_px > 0.0 {
            cull_bounds = cull_bounds.expand(border_px);
        }
        let has_stroke = (node.mods & mod_mask::UI_STROKE) != 0;
        let has_shadow = (node.mods & mod_mask::UI_SHADOW) != 0;
        if has_stroke || has_shadow {
            let mut expand_mod = |c: Ref, k: &str| match k {
                "UIStroke" if has_stroke && boolp(d, c, "Enabled", true) => {
                    let per = if enum_u32(eff_prop(d, c, "StrokeSizingMode")).unwrap_or(0) == 1 {
                        rect.width().min(rect.height()).max(0.0)
                    } else {
                        me.scale
                    };
                    let th = num(d, c, "Thickness", 1.0) * per;
                    let ox = udim(d, c, "BorderOffset");
                    let extra = th * 2.0 + ox[0].abs() * rect.width().max(rect.height()) + ox[1].abs() * me.scale;
                    cull_bounds = cull_bounds.expand(extra.max(0.0));
                }
                "UIShadow" if has_shadow
                    && boolp(d, c, "Enabled", true)
                    && (!boolp(d, c, "Inset", false) || enum_u32(eff_prop(d, c, "Mode")) == Some(1)) =>
                {
                    let short = rect.width().min(rect.height()).max(0.0);
                    let br = udim(d, c, "BlurRadius");
                    let blur = (br[0] * short + br[1] * me.scale).clamp(0.0, 1000.0);
                    let o = udim2(d, c, "Offset");
                    let off = egui::vec2(o[0] * rect.width() + o[1] * me.scale, o[2] * rect.height() + o[3] * me.scale);
                    let sp = udim2(d, c, "Spread");
                    let half_sp = egui::vec2(
                        (sp[0] * rect.width() + sp[1] * me.scale) * 0.5,
                        (sp[2] * rect.height() + sp[3] * me.scale) * 0.5,
                    );
                    let reach = if enum_u32(eff_prop(d, c, "Mode")) == Some(1) {
                        3.0 * mech::GUI_TEXT_SHADOW_SIGMA
                    } else {
                        1.5
                    };
                    let sh_rect = rect.translate(off).expand2(half_sp).expand(reach * blur + 2.0 * me.scale);
                    cull_bounds = cull_bounds.union(sh_rect);
                }
                _ => {}
            };
            if let Some(inst) = d.dom.get_by_ref(r) {
                for &c in inst.children() {
                    if let Some(ci) = d.dom.get_by_ref(c) {
                        expand_mod(c, ci.class.as_str());
                    }
                }
            }
            crate::gui::with_style_modifiers(d, r, |mods| {
                for &c in mods {
                    if let Some(k) = crate::gui::modifier_class(d, c) {
                        expand_mod(c, k.as_str());
                    }
                }
            });
        }
        // Wholly outside its clip (and unturned): nothing of its own shows,
        // so its own drawing (background, image, text, border strokes, shadows)
        // is skipped cleanly.
        let culled = me.aff.is_id() && dn.clip != Rect::EVERYTHING && !cull_bounds.intersects(dn.clip);
        if culled {
            if let Some(top) = self.rec.last_mut() {
                top.had_cull = true;
                top.cull_bounds = top.cull_bounds.union(cull_bounds);
            }
        }
        // When `is_canvas_group` is culled, `offscreen_canvas` becomes `false`
        // (no compositing), whereas when unculled `offscreen_canvas` may be `true`
        // and records `needs_exact_origin`; `culled` already sets `had_cull` with
        // `cull_bounds`, so scrolling into view will re-walk it cleanly.
        // Record only UI modifiers (and nested modifiers such as a UIStroke's
        // UIGradient), not non-UI subtrees like a ViewportFrame's 3D WorldModel
        // or script/Folder children (handled by `children()`). Culled objects
        // skip painting and never sample UIGradient, so off-screen shimmers
        // do not re-walk the ScreenGui every frame.
        if (node.mods & mod_mask::HAS_ANY_MOD_CHILD) != 0 {
            if let Some(inst) = d.dom.get_by_ref(r) {
                for &c in inst.children() {
                    let Some(ci) = d.dom.get_by_ref(c) else { continue };
                    let k = ci.class.as_str();
                    if k == "Folder" || doc::is_a(k, "GuiObject") || !is_ui_modifier(k) {
                        continue;
                    }
                    if culled && k == "UIGradient" {
                        continue;
                    }
                    self.gui.walk_reads.push((c, r));
                    if matches!(k, "UIStroke" | "UIShadow" | "Path2D" | "UIGridLayout") {
                        self.gui.walk_kids.push(c);
                        for &x in ci.children() {
                            if d.dom.get_by_ref(x).is_some_and(|xi| is_ui_modifier(xi.class.as_str())) {
                                self.gui.walk_reads.push((x, r));
                            }
                        }
                    }
                }
            }
        }
        // Studio's box under turned ancestors: its centre turned with them,
        // the size unturned; AbsoluteRotation is every Rotation summed.
        // (a negative size is reported, and places the box, as in Studio)
        // (Studio places the box through its centre too: f32(f32(x + w/2) − w/2),
        // r-engine gui/layout/pass.rs `locate`)
        let centre = dn.aff.apply(abs_min + abs_size * 0.5);
        let mut gb = GuiBox {
            pos: [
                centre.x - abs_size.x * 0.5 + self.abs_offset[0],
                centre.y - abs_size.y * 0.5 + self.abs_offset[1],
            ],
            size: [abs_size.x, abs_size.y],
            rot: dn.turn + rot,
            ..Default::default()
        };

        let items_before = self.items.len();
        // Per-corner UICorner radii `[TL, TR, BR, BL]` in canvas pixels.
        let mut corner: Option<[f32; 4]> = node.ui_corner.map(|c| {
            let base = udim(d, c, "CornerRadius");
            let short = rect.width().min(rect.height());
            let keys = [
                rustudio_core::ukey!("TopLeftRadius"),
                rustudio_core::ukey!("TopRightRadius"),
                rustudio_core::ukey!("BottomRightRadius"),
                rustudio_core::ukey!("BottomLeftRadius"),
            ];
            std::array::from_fn(|i| {
                let u = crate::gui::with_eff_prop(d, c, keys[i], |v| match v {
                    Some(Variant::UDim(u)) => [u.scale, u.offset as f32],
                    _ => base,
                });
                (u[0] * short + u[1] * me.scale).max(0.0)
            })
        });
        let is_button = class.is_button();
        let frame_style = if class == GuiClass::Frame {
            crate::gui::with_eff_prop(d, r, rustudio_core::ukey!("Style"), |v| v.cloned().and_then(|v| enum_u32(Some(v)))).unwrap_or(0)
        } else {
            0
        };
        let button_style = if is_button {
            crate::gui::with_eff_prop(d, r, rustudio_core::ukey!("Style"), |v| v.cloned().and_then(|v| enum_u32(Some(v)))).unwrap_or(0)
        } else {
            0
        };
        if frame_style == 3 && corner.is_none() {
            corner = Some([8.0 * me.scale; 4]);
        }
        let corner_arr = corner.unwrap_or([0.0; 4]);
        let has_corner = corner_arr.iter().any(|&rad| rad >= 0.5);
        let gradient = node.ui_gradient;
        let has_tint = (group_c[0] - 1.0).abs() > 1e-3
            || (group_c[1] - 1.0).abs() > 1e-3
            || (group_c[2] - 1.0).abs() > 1e-3;
        // CanvasGroup offscreen compositing: composite background + children at
        // full opacity into a single buffer when GroupTransparency > 0,
        // GroupColor3 tints the group, UICorner clips children, or a UIGradient
        // tints/fades the group as a whole.
        let offscreen_canvas = is_canvas_group
            && !culled
            && rect.width() > 0.0
            && rect.height() > 0.0
            && (group_t > 1e-3 || has_tint || has_corner || gradient.is_some());
        if is_canvas_group && !offscreen_canvas {
            me.alpha *= 1.0 - group_t;
            me.tint = [me.tint[0] * group_c[0], me.tint[1] * group_c[1], me.tint[2] * group_c[2]];
        }
        // UIBlur: what's behind, blurred, under the object's own background.
        if !culled && (node.mods & mod_mask::UI_BLUR) != 0 {
            self.blur(r, rect, &me, corner_arr, gradient);
        }
        // UIShadow: outer drop shadows, behind the background.
        if !culled && has_shadow {
            let shadow_me = if offscreen_canvas {
                Down {
                    alpha: outer_me.alpha * (1.0 - group_t),
                    tint: [outer_me.tint[0] * group_c[0], outer_me.tint[1] * group_c[1], outer_me.tint[2] * group_c[2]],
                    ..outer_me
                }
            } else {
                me
            };
            self.shadow(r, rect, corner_arr, &shadow_me);
        }
        // Start recording offscreen CanvasGroup sub-items if needed, isolating
        // `self.items` and `self.rec` so child memos never invalidate outer `Rec` offsets.
        let cg_saved = offscreen_canvas.then(|| {
            (
                std::mem::take(&mut self.items),
                std::mem::take(&mut self.rec),
                std::mem::take(&mut self.clip_stack),
                self.gui.walk_reads.len(),
                self.gui.walk_kids.len(),
                std::mem::take(&mut self.gui.rot_clips),
                self.gui.rot_clips_arc.take(),
            )
        });
        let cg_hits_start = self.hits.len();
        let draw_me = if offscreen_canvas {
            Down {
                aff: Aff::ID,
                clip: rect,
                alpha: 1.0,
                tint: [1.0; 3],
                scale: me.scale,
                z: me.z,
                turn: 0.0,
            }
        } else {
            me
        };
        let mut bg_t = node.bg_trans;
        let has_drag_detector = (node.mods & mod_mask::UI_DRAG_DETECTOR) != 0;
        let btn_auto_color = is_button && !has_drag_detector && boolp(d, r, "AutoButtonColor", true);
        if is_button {
            let image_hover_reactive = class == GuiClass::ImageButton
                && (crate::gui::with_eff_str(d, r, rustudio_core::ukey!("HoverImage"), |s| !s.is_empty())
                    || crate::gui::with_eff_str(d, r, rustudio_core::ukey!("PressedImage"), |s| !s.is_empty()));
            if btn_auto_color || image_hover_reactive {
                self.gui.hover_visual.insert(r);
            } else {
                self.gui.hover_visual.remove(&r);
            }
        }
        let btn_pressed = is_button && self.gui.pressed.is_some_and(|(p, _)| p == r);
        let btn_hovered = is_button && self.gui.hovered.contains(&r);
        let mut bg = if !culled && bg_t < 1.0 {
            let mut c = color(d, r, "BackgroundColor3", [1.0, 1.0, 1.0]);
            if btn_auto_color && button_style == 0 {
                if btn_pressed {
                    let k = mech::GUI_BUTTON_PRESS_LIGHTEN;
                    c = [
                        c[0] + (1.0 - c[0]) * k,
                        c[1] + (1.0 - c[1]) * k,
                        c[2] + (1.0 - c[2]) * k,
                    ];
                } else if btn_hovered {
                    let k = mech::GUI_BUTTON_HOVER_DARKEN;
                    c = [c[0] * (1.0 - k), c[1] * (1.0 - k), c[2] * (1.0 - k)];
                }
            }
            c
        } else {
            [1.0, 1.0, 1.0]
        };
        let _ = &mut bg;
        // Frame.Style 1..=6 (ChatBlue, RobloxSquare, RobloxRound, ChatGreen, ChatRed, DropShadow):
        // 9-sliced textures replace BackgroundColor3 and BorderSizePixel.
        let chat_style = matches!(frame_style, 1 | 4 | 5);
        let drop_shadow_style = frame_style == 6;
        let has_frame_style = matches!(frame_style, 1..=6);
        if has_frame_style {
            if !culled {
                self.styled_frame(frame_style, rect, &draw_me);
            }
            bg_t = 1.0;
        }
        if matches!(button_style, 1..=5) && !has_drag_detector {
            if !culled {
                let auto_color = boolp(d, r, "AutoButtonColor", true);
                let btn_active = boolp(d, r, "Active", true);
                let btn_selected = boolp(d, r, "Selected", false);
                self.styled_button(
                    button_style,
                    rect,
                    btn_active,
                    btn_selected,
                    auto_color && btn_hovered,
                    auto_color && btn_pressed,
                    &draw_me,
                );
            }
            bg_t = 1.0;
        }
        // A ViewportFrame's background is inside its image (vf_render.rs).
        if class == GuiClass::ViewportFrame {
            bg_t = 1.0;
        }
        let text_class = class.is_text();
        // UIStrokes: a text object's first Contextual stroke outlines its text;
        // every other stroke borders the box (ZIndex ascending). Skip reading
        // stroke geometry when the object is clip-culled or has no UIStroke.
        let mut text_stroke = None;
        let mut border_strokes: Vec<BorderStroke> = Vec::new();
        if !culled && has_stroke {
            let mut visit_stroke = |s: Ref| {
                if crate::gui::modifier_class(d, s).is_none_or(|k| k != "UIStroke") || !boolp(d, s, "Enabled", true) {
                    return;
                }
                if text_class && enum_u32(eff_prop(d, s, "ApplyStrokeMode")).unwrap_or(0) == 0 {
                    text_stroke.get_or_insert(s);
                    return;
                }
                if let Some(b) = BorderStroke::read(d, s, rect, me.scale) {
                    border_strokes.push(b);
                }
            };
            if let Some(inst) = d.dom.get_by_ref(r) {
                for &s in inst.children() {
                    visit_stroke(s);
                }
            }
            crate::gui::with_style_modifiers(d, r, |mods| {
                for &s in mods {
                    visit_stroke(s);
                }
            });
            border_strokes.sort_by_key(|b| b.z);
        }
        let feather = 1.0 / self.ctx.pixels_per_point().max(1e-3);
        let border = border_px;
        // BorderMode: Outline 0, Middle 1, Inset 2.
        let border_mode = node.border_mode;
        let border_active = border > 0.0 && corner.is_none() && !has_frame_style && !matches!(button_style, 1..=5);
        let border_inset = if border_active {
            match border_mode {
                1 => border * 0.5,
                2 => border,
                _ => 0.0,
            }
        } else {
            0.0
        };
        if !culled && bg_t < 1.0 && rect.width() > 0.0 && rect.height() > 0.0 {
            let a = (1.0 - bg_t) * draw_me.alpha;
            let tint = draw_me.tint;
            let bg_has_corner = has_corner && !offscreen_canvas;
            let seam_overlap = if bg_has_corner || !draw_me.aff.is_id() {
                border_strokes
                    .iter()
                    .filter(|b| b.transparency <= 0.01 && (b.shift - b.th * 0.5).abs() < 0.01)
                    .map(|b| (0.5 * feather).min(b.th * 0.5))
                    .fold(0.0, f32::max)
            } else {
                0.0
            };
            let mut fill_rect = if seam_overlap > 0.0 { rect.expand(seam_overlap) } else { rect };
            let mut bg_me = draw_me;
            // SafeAreaCompatibility.FullscreenExtension.
            if draw_me.aff.is_id() && !has_corner && !offscreen_canvas {
                if let Some((safe_c, screen_c)) = self.fullscreen_ext {
                    if rect.min.x <= safe_c.min.x + 1.0
                        && rect.min.y <= safe_c.min.y + 1.0
                        && rect.max.x >= safe_c.max.x - 1.0
                        && rect.max.y >= safe_c.max.y - 1.0
                    {
                        fill_rect = fill_rect.union(screen_c);
                        bg_me.clip = draw_me.clip.union(screen_c);
                        self.note_exact_origin();
                    }
                }
            }
            let fill_r = if bg_has_corner {
                clamp_corner_radii(rect, corner_arr).map(|base| {
                    if base >= 0.5 { base + seam_overlap } else { 0.0 }
                })
            } else {
                [0.0; 4]
            };
            let fill_feather = if bg_has_corner || !draw_me.aff.is_id() { feather } else { 0.0 };
            let bg_grad = if offscreen_canvas { None } else { gradient };
            let mesh = match bg_grad {
                Some(g) => {
                    let gr = Grad::new(d, g, rect);
                    let f = |p: Pos2| {
                        let (c, t) = gr.at(p);
                        rgba(
                            [
                                bg[0] * c[0] * tint[0],
                                bg[1] * c[1] * tint[1],
                                bg[2] * c[2] * tint[2],
                            ],
                            a * (1.0 - t),
                        )
                    };
                    let shape = if bg_has_corner {
                        fill_rounded_aa_mesh_radii(
                            fill_rect,
                            fill_r,
                            fill_feather,
                            None,
                            egui::TextureId::default(),
                            &|_| Color32::WHITE,
                            true,
                        )
                    } else {
                        quad_mesh(
                            fill_rect,
                            Rect::from_min_max(egui::epaint::WHITE_UV, egui::epaint::WHITE_UV),
                            egui::TextureId::default(),
                            &|_| Color32::WHITE,
                            1,
                        )
                    };
                    gr.mesh(shape, &f)
                }
                None => {
                    let c = rgba([bg[0] * tint[0], bg[1] * tint[1], bg[2] * tint[2]], a);
                    fill_rounded_aa_mesh_radii(
                        fill_rect,
                        fill_r,
                        fill_feather,
                        None,
                        egui::TextureId::default(),
                        &|_| c,
                        false,
                    )
                }
            };
            self.push(Shape::Mesh(mesh.into()), &bg_me);
            // BorderSizePixel with BorderMode (Outline 0, Middle 1, Inset 2), tinted by me.tint.
            if border_active {
                let bc_raw = color(d, r, "BorderColor3", [0.0, 0.0, 0.0]);
                let bc = rgba([bc_raw[0] * tint[0], bc_raw[1] * tint[1], bc_raw[2] * tint[2]], a);
                let (inner_b, outer_b) = match border_mode {
                    1 => (collapse_inverted(rect.shrink(border * 0.5)), rect.expand(border * 0.5)),
                    2 => (collapse_inverted(rect.shrink(border)), rect),
                    _ => (rect, rect.expand(border)),
                };
                for s in [
                    Rect::from_min_max(outer_b.min, Pos2::new(outer_b.max.x, inner_b.min.y)),
                    Rect::from_min_max(Pos2::new(outer_b.min.x, inner_b.max.y), outer_b.max),
                    Rect::from_min_max(
                        Pos2::new(outer_b.min.x, inner_b.min.y),
                        Pos2::new(inner_b.min.x, inner_b.max.y),
                    ),
                    Rect::from_min_max(
                        Pos2::new(inner_b.max.x, inner_b.min.y),
                        Pos2::new(outer_b.max.x, inner_b.max.y),
                    ),
                ] {
                    if s.width() > 0.0 && s.height() > 0.0 {
                        self.push(
                            Shape::Mesh(
                                fill_mesh(
                                    &[
                                        s.left_top(),
                                        s.right_top(),
                                        s.right_bottom(),
                                        s.left_bottom(),
                                    ],
                                    &|_| bc,
                                )
                                .into(),
                            ),
                            &draw_me,
                        );
                    }
                }
            }
        }
        if !culled && class.is_image() {
            self.image(r, rect, &draw_me, gradient, corner, btn_hovered, btn_pressed);
        }
        // VideoFrame / VideoDisplay: the video's current frame (media domain).
        if !culled && class.is_video() {
            self.image(r, rect, &draw_me, gradient, corner, false, false);
        }
        if !culled && class == GuiClass::ViewportFrame {
            self.viewport_frame(r, rect, &draw_me, corner, gradient);
        }
        if text_class && !culled {
            let text_base = if border_inset > 0.0 { collapse_inverted(rect.shrink(border_inset)) } else { rect };
            let text_rect = if node.ui_padding.is_some() { padded(d, r, text_base, me.scale) } else { text_base };
            let fill_grad = gradient.map(|g| Grad::new(d, g, rect));
            let (tb, fits) = self.text(r, class, node, text_rect, &draw_me, text_stroke, fill_grad, rect);
            gb.text = tb;
            gb.text_fits = fits;
        }
        // UIShadow with Inset = true: inner shadows over background/content, clipped to rounded rect.
        if !culled && has_shadow {
            self.shadow_inset(r, rect, corner_arr, &draw_me);
        }
        // Border strokes go over the object's own content (image, text) and under its children.
        if !culled && !offscreen_canvas {
            for b in &border_strokes {
                self.border_stroke(b, rect, corner_arr, feather, &me);
            }
        }
        // ParticleEmitter2D children, over the object, under its children.
        if !culled && (node.mods & mod_mask::PARTICLE_EMITTER_2D) != 0 {
            self.particles(r, rect, &draw_me);
        }
        // GuiService.SelectedCoreObject / SelectedObject (keyboard / gamepad selection).
        if !culled && !offscreen_canvas {
            if let Some((sel, is_core)) = self.selected_object() {
                if sel == r {
                    self.draw_selection_cursor(r, is_core, rect, corner, feather, &me);
                }
            }
        }

        let interactable = node.interactable;
        let textbox = interactable && class == GuiClass::TextBox;
        let scrolling = class == GuiClass::ScrollingFrame;
        let scrolling_enabled = interactable && scrolling && boolp(d, r, "ScrollingEnabled", true);
        let page_layout = interactable
            .then(|| {
                node.ui_page_layout.and_then(|pl| {
                    let wheel = boolp(d, pl, "ScrollWheelInputEnabled", true);
                    let touch = boolp(d, pl, "TouchInputEnabled", true);
                    let vertical = enum_u32(eff_prop(d, pl, "FillDirection")).unwrap_or(0) == 1;
                    (wheel || touch).then_some((pl, wheel, touch, vertical))
                })
            })
            .flatten();
        let active = node.active;
        let draggable = interactable && active && node.draggable;

        let scroll_vpos = if scrolling { enum_u32(eff_prop(d, r, "VerticalScrollBarPosition")).unwrap_or(0) } else { 0 };
        let scroll_th = if scrolling {
            num(d, r, "ScrollBarThickness", 12.0) * me.scale
        } else {
            0.0
        };
        let hit_clipped_out = me.aff.is_id() && dn.clip != Rect::EVERYTHING && !rect.intersects(dn.clip);
        if hit_clipped_out && (!self.input.playing || interactable || active) {
            // Track clipped-out hit bounds in `cull_bounds` so scrolling a
            // partially-visible row's clipped child into view re-walks it
            // and restores its `LocalHit` (exact parity with a cold walk).
            if let Some(top) = self.rec.last_mut() {
                top.had_cull = true;
                top.cull_bounds = top.cull_bounds.union(rect);
            }
        }
        if (!self.input.playing || interactable || active) && !hit_clipped_out {
            let inner_clip = self.current_inner_clip();
            self.hits.push(LocalHit {
                z: me.z,
                r,
                rect,
                aff: me.aff,
                clip: (dn.clip != Rect::EVERYTHING).then_some(dn.clip),
                inner_clip,
                corner: clamp_corner_radii(rect, corner_arr),
                button: interactable && is_button,
                textbox,
                sink: if is_button || textbox {
                    interactable && active
                } else {
                    active
                },
                scrolling: scrolling_enabled,
                scroll_left: scroll_vpos == 1,
                scroll_thickness: scroll_th,
                page_layout,
                drag: draggable || (interactable && has_drag_detector),
                painted: self.items.len() > items_before || offscreen_canvas,
            });
        }
        if textbox {
            self.chat_pill_hit(d, r);
        }
        // Ensure `visual_bounds` covers `rect` even for transparent containers
        // with visible hits so `visible_subtree` never suppresses a scrolled hit.
        if let Some(top) = self.rec.last_mut() {
            if rect.is_positive() && (!self.input.playing || interactable || active) && !hit_clipped_out {
                top.visual_bounds = top.visual_bounds.union(rect);
            }
        }
        self.gui.layout.insert(r, gb);
        self.boxes.push((r, gb));

        // Fast leaf exit: no children, no layout, no Path2D, not a ScrollingFrame
        // or offscreen CanvasGroup -> skip padding, clip setup, and children_in.
        if !scrolling
            && !offscreen_canvas
            && (node.mods & (mod_mask::HAS_GUI_CHILDREN | mod_mask::HAS_LAYOUT | mod_mask::PATH2D)) == 0
            && self.table_cells.is_empty()
        {
            return;
        }

        // Children: inside the border inset + padding; clipped by ClipsDescendants (not when turned).
        // (an AutomaticSize object its children pushed further lays them out
        // against the size they measured it at, `Sizer::own_size_in_auto`)
        let base_rect = self.gui.auto_bases.get(&r).map_or(rect, |&b| Rect::from_min_size(rect.min, b));
        let child_base = if border_inset > 0.0 { collapse_inverted(base_rect.shrink(border_inset)) } else { base_rect };
        let mut content = if node.ui_padding.is_some() { padded(d, r, child_base, me.scale) } else { child_base };
        if chat_style {
            content = content.shrink(17.0 * me.scale);
        } else if drop_shadow_style {
            content = content.shrink(8.0 * me.scale);
        } else if matches!(button_style, 3..=5) {
            content = content.shrink2(egui::vec2(8.0 * me.scale, 4.0 * me.scale));
        } else if matches!(button_style, 1 | 2) {
            content = content.shrink(6.0 * me.scale);
        }
        let mut child_me = draw_me;
        let mut pushed_clip = false;
        let mut rot_clip_restore: Option<(usize, Option<Arc<[[f32; 3]]>>)> = None;
        let clips_children = node.clips || scrolling || is_canvas_group;
        if clips_children {
            let mut clip_box = rect;
            if !offscreen_canvas {
                if let Some((safe_c, screen_c)) = self.fullscreen_ext {
                    if rect.min.x <= safe_c.min.x + 1.0
                        && rect.min.y <= safe_c.min.y + 1.0
                        && rect.max.x >= safe_c.max.x - 1.0
                        && rect.max.y >= safe_c.max.y - 1.0
                    {
                        clip_box = clip_box.union(screen_c);
                    }
                }
            }
            if child_me.aff.is_id() {
                if !offscreen_canvas {
                    self.clip_stack.push(clip_box);
                    pushed_clip = true;
                }
                child_me.clip = child_me.clip.intersect(clip_box);
            } else {
                let prev_len = self.gui.rot_clips.len();
                let prev_arc = self.gui.rot_clips_arc.clone();
                let pts = [
                    child_me.aff.apply(clip_box.left_top()),
                    child_me.aff.apply(clip_box.right_top()),
                    child_me.aff.apply(clip_box.right_bottom()),
                    child_me.aff.apply(clip_box.left_bottom()),
                ];
                let center = Pos2::new(
                    (pts[0].x + pts[1].x + pts[2].x + pts[3].x) * 0.25,
                    (pts[0].y + pts[1].y + pts[2].y + pts[3].y) * 0.25,
                );
                for k in 0..4 {
                    let a = pts[k];
                    let b = pts[(k + 1) % 4];
                    let (mut nx, mut ny) = (-(b.y - a.y), b.x - a.x);
                    let len = (nx * nx + ny * ny).sqrt();
                    if len > 1e-6 {
                        nx /= len;
                        ny /= len;
                        let mut d = -(nx * a.x + ny * a.y);
                        if nx * center.x + ny * center.y + d < 0.0 {
                            nx = -nx;
                            ny = -ny;
                            d = -d;
                        }
                        self.gui.rot_clips.push([nx, ny, d]);
                    }
                }
                self.gui.rot_clips_arc = (!self.gui.rot_clips.is_empty()).then(|| Arc::from(self.gui.rot_clips.as_slice()));
                rot_clip_restore = Some((prev_len, prev_arc));
                // Do not memoize this container: replaying its `Seg::Child` entries
                // would skip pushing its rotated clip planes and draw children unclipped.
                if let Some(top) = self.rec.last_mut() {
                    top.has_rot_clip = true;
                }
            }
        }
        if scrolling {
            let parent_size = canvas.map_or_else(|| parent.size(), |v| v * dn.scale);
            let frame = egui::vec2(abs_size.x.abs(), abs_size.y.abs());
            let corner = (abs_min + abs_size * 0.5) - abs_size * 0.5;
            let acs = enum_u32(eff_prop(d, r, "AutomaticCanvasSize")).unwrap_or(0);
            let th = scroll_th;
            let vpos = scroll_vpos; // Right 0, Left 1
            let frame_bits = [frame.x.to_bits(), frame.y.to_bits()];
            let parent_bits = [parent_size.x.to_bits(), parent_size.y.to_bits()];
            let scale_bits = me.scale.to_bits();
            let cached_scroll = (!self.gui.memo_off && self.gui.rot_clips.is_empty())
                .then(|| {
                    self.gui.scroll_cache.get(&r).filter(|sc| {
                        sc.frame_size == frame_bits
                            && sc.parent_size == parent_bits
                            && sc.scale == scale_bits
                            && sc.acs == acs
                            && sc.global_z == self.global_z
                    })
                })
                .flatten()
                .map(|sc| {
                    (
                        sc.canvas,
                        sc.window,
                        sc.floor,
                        sc.bars,
                        sc.show_v,
                        sc.show_h,
                        sc.inset_v,
                        sc.inset_h,
                        sc.local_bar,
                        sc.sf_border,
                    )
                });
            let (canvas, window, floor, bars, show_v, show_h, inset_v, inset_h, local_bar, sf_border, had_scroll_hit) =
                if let Some((canvas, window, floor, bars, show_v, show_h, inset_v, inset_h, local_bar, sf_border)) =
                    cached_scroll
                {
                    (canvas, window, floor, bars, show_v, show_h, inset_v, inset_h, local_bar, sf_border, true)
                } else {
                    // CanvasSize.Scale multiplies the ScrollingFrame's parent content size.
                    let cs = match eff_prop(d, r, "CanvasSize") {
                        Some(Variant::UDim2(u)) => [u.x.scale, u.x.offset as f32, u.y.scale, u.y.offset as f32],
                        _ => [0.0, 0.0, 2.0, 0.0],
                    };
                    let [x, y] = crate::gui::canvas_size(cs, [parent_size.x, parent_size.y], me.scale);
                    let mut raw = egui::vec2(x, y);
                    let held = if acs != 0 {
                        self.content_size_in(r, rect.size(), me.scale, acs, 0, rect.width())
                    } else {
                        egui::Vec2::ZERO
                    };
                    if acs & 1 != 0 {
                        raw.x = raw.x.max(held.x);
                    }
                    if acs & 2 != 0 {
                        raw.y = raw.y.max(held.y);
                    }
                    // ScrollingFrame reserves ScrollBarThickness + BorderSizePixel (default 1 px).
                    let sf_border = num(d, r, "BorderSizePixel", 1.0).max(0.0);
                    let local_bar = if th > 0.0 { num(d, r, "ScrollBarThickness", 12.0) + sf_border } else { 0.0 };
                    let gutter = local_bar * me.scale;
                    // ScrollingDirection: X 1, Y 2, XY 4 (default).
                    let sd = enum_u32(eff_prop(d, r, "ScrollingDirection")).unwrap_or(4);
                    let can_x = sd != 2;
                    let can_y = sd != 1;
                    // Coupled scrollbar visibility: showing one bar shrinks the orthogonal window
                    // by `gutter`, which can push the other axis over its window too.
                    let mut show_v = can_y && raw.y > frame.y;
                    let mut show_h = can_x && raw.x > frame.x;
                    if show_v && !show_h && can_x && raw.x >= frame.x - gutter {
                        show_h = true;
                    }
                    if show_h && !show_v && can_y && raw.y >= frame.y - gutter {
                        show_v = true;
                    }
                    // ScrollBarInset: None 0, ScrollBar 1, Always 2.
                    let vi = enum_u32(eff_prop(d, r, "VerticalScrollBarInset")).unwrap_or(0);
                    let hi = enum_u32(eff_prop(d, r, "HorizontalScrollBarInset")).unwrap_or(0);
                    let inset_v = if vi == 2 || (vi == 1 && show_v) { gutter } else { 0.0 };
                    let inset_h = if hi == 2 || (hi == 1 && show_h) { gutter } else { 0.0 };
                    let held = if acs != 0 && (inset_v > 0.0 || inset_h > 0.0) {
                        let inset_sz = egui::vec2((rect.width() - inset_v).max(0.0), (rect.height() - inset_h).max(0.0));
                        self.content_size_in(r, inset_sz, me.scale, acs, 0, inset_sz.x)
                    } else {
                        held
                    };
                    let auto_x = if acs & 1 != 0 { held.x + if inset_v > 0.0 { th } else { 0.0 } } else { 0.0 };
                    let auto_y = if acs & 2 != 0 { held.y + if inset_h > 0.0 { th } else { 0.0 } } else { 0.0 };
                    if acs & 1 != 0 {
                        raw.x = raw.x.max(auto_x);
                    }
                    if acs & 2 != 0 {
                        raw.y = raw.y.max(auto_y);
                    }
                    let floor = egui::vec2(
                        (frame.x - inset_v).max(0.0).max(auto_x),
                        (frame.y - inset_h).max(0.0).max(auto_y),
                    );
                    let canvas = raw.max(floor);
                    let bars = egui::vec2(if show_v { gutter } else { 0.0 }, if show_h { gutter } else { 0.0 });
                    let window = frame - bars;
                    (canvas, window, floor, bars, show_v, show_h, inset_v, inset_h, local_bar, sf_border, false)
                };
            let gutter = local_bar * me.scale;
            let max_scroll = (canvas - window).max(egui::Vec2::ZERO);
            let cp = vec2(d, r, "CanvasPosition", [0.0, 0.0]);
            let cp = [cp[0].clamp(0.0, max_scroll.x), cp[1].clamp(0.0, max_scroll.y)];
            let fit = crate::gui::CanvasFit {
                basis: [parent_size.x, parent_size.y],
                floor: [floor.x, floor.y],
                scale: me.scale,
            };
            let (cx, wx) = crate::gui::scroll_extents(corner.x, frame.x, bars.x, canvas.x, inset_v > 0.0);
            let (cy, wy) = crate::gui::scroll_extents(corner.y, frame.y, bars.y, canvas.y, inset_h > 0.0);
            let reported_canvas = [cx, cy];
            let reported_window = [wx, wy];
            if let Some(b) = self.gui.layout.get_mut(&r) {
                b.canvas = Some(reported_canvas);
                b.window = Some(reported_window);
                b.canvas_fit = Some(fit);
            }
            if let Some((_, b)) = self.boxes.iter_mut().rev().find(|(k, _)| *k == r) {
                b.canvas = Some(reported_canvas);
                b.window = Some(reported_window);
                b.canvas_fit = Some(fit);
            }
            let left_shift = if vpos == 1 {
                if inset_v > 0.0 { inset_v } else if show_v { gutter } else { 0.0 }
            } else {
                0.0
            };
            let density = self.ctx.pixels_per_point();
            let (mut inner_canvas, child_basis) = if acs == 0 && !chat_style && me.scale > 0.0 {
                let pad = child_of_class(d, r, "UIPadding");
                let padding = |key| pad.map_or([0.0; 2], |p| udim(d, p, key));
                let local_frame = local_size.filter(|_| me.scale == dn.scale).unwrap_or_else(|| frame / me.scale);
                let bx = (inset_v > 0.0 && canvas.x == window.x).then_some(local_bar);
                let by = (inset_h > 0.0 && canvas.y == window.y).then_some(local_bar);
                let (dx, w) = crate::gui::canvas_axis(local_frame.x, canvas.x, bx, cp[0], me.scale, density,
                    padding("PaddingLeft"), padding("PaddingRight"));
                let (dy, h) = crate::gui::canvas_axis(local_frame.y, canvas.y, by, cp[1], me.scale, density,
                    padding("PaddingTop"), padding("PaddingBottom"));
                let origin = corner + egui::vec2(left_shift + dx, dy);
                let basis = egui::vec2(w, h);
                (Rect::from_min_size(origin, basis * me.scale), Some(basis))
            } else {
                let origin = Pos2::new(
                    rect.left() + left_shift - (cp[0] * density).round() / density,
                    rect.top() - (cp[1] * density).round() / density,
                );
                (padded(d, r, Rect::from_min_size(origin, canvas), me.scale), None)
            };
            if chat_style {
                inner_canvas = inner_canvas.shrink(17.0 * me.scale);
            }
            // On an AutomaticCanvasSize axis, children and layouts resolve Scale
            // against the ScrollingFrame's window/frame axis size rather than the
            // expanded canvas (matching Roblox's circular-dependency break).
            if acs & 1 != 0 {
                let auto_w = (rect.width() - inset_v).max(0.0);
                inner_canvas.max.x = inner_canvas.min.x + auto_w;
            }
            if acs & 2 != 0 {
                let auto_h = (rect.height() - inset_h).max(0.0);
                inner_canvas.max.y = inner_canvas.min.y + auto_h;
            }
            let inner_bits = [inner_canvas.width().to_bits(), inner_canvas.height().to_bits()];
            let basis_bits = child_basis.map(|b| [b.x.to_bits(), b.y.to_bits()]);
            let sc_hit = had_scroll_hit
                && self
                    .gui
                    .scroll_cache
                    .get(&r)
                    .is_some_and(|sc| sc.inner_size == inner_bits && sc.child_basis == basis_bits);
            if sc_hit {
                let sc = self.gui.scroll_cache.remove(&r).unwrap();
                let shift = inner_canvas.min.to_vec2();
                self.gui.walk_reads.extend_from_slice(&sc.reads);
                self.gui.walk_kids.extend_from_slice(&sc.kids);
                for &(lr, lb) in &sc.layout_boxes {
                    self.gui.layout.insert(lr, lb);
                    self.boxes.push((lr, lb));
                }
                for &(ar, ab) in &sc.auto_bases {
                    self.gui.auto_bases.insert(ar, ab);
                }
                for &(cr, cc) in &sc.carries {
                    self.gui.carries.insert(cr, cc);
                }
                for &k in &sc.sorted_kids {
                    let laid = sc.placed_local.get(&k).map(|&(local_rect, laid_sz)| {
                        if let Some(sz) = laid_sz {
                            self.gui.laid_sizes.insert(k, sz);
                        }
                        local_rect.translate(shift)
                    });
                    self.object_memo(k, inner_canvas, laid, child_me, child_basis);
                }
                if sc.has_paths2d {
                    self.paths2d(r, inner_canvas, &child_me);
                }
                self.gui.scroll_cache.insert(r, sc);
            } else {
                let (
                    sorted_kids,
                    placed_local,
                    layout_boxes,
                    reads,
                    kids,
                    auto_bases,
                    carries,
                    has_paths2d,
                ) = self.children_in_scroll(r, inner_canvas, child_me, child_basis);
                if !self.gui.memo_off && self.gui.rot_clips.is_empty() && self.gui.no_cache.is_none() {
                    self.gui.scroll_cache.insert(
                        r,
                        ScrollLayoutCache {
                            frame_size: frame_bits,
                            parent_size: parent_bits,
                            scale: scale_bits,
                            acs,
                            canvas,
                            window,
                            floor,
                            bars,
                            show_v,
                            show_h,
                            inset_v,
                            inset_h,
                            local_bar,
                            sf_border,
                            sorted_kids,
                            placed_local,
                            layout_boxes,
                            reads,
                            kids,
                            auto_bases,
                            carries,
                            has_paths2d,
                            inner_size: inner_bits,
                            child_basis: basis_bits,
                            global_z: self.global_z,
                        },
                    );
                }
            }
            let st = num(d, r, "ScrollBarImageTransparency", 0.0);
            let div_w = sf_border * me.scale;
            if div_w > 0.0 && bg_t < 1.0 {
                let bc = color(d, r, "BorderColor3", [0.106, 0.165, 0.208]);
                let bcol = rgba([bc[0] * child_me.tint[0], bc[1] * child_me.tint[1], bc[2] * child_me.tint[2]], (1.0 - bg_t) * child_me.alpha);
                if show_v && th > 0.0 {
                    let dx = if vpos == 1 { rect.left() + th } else { rect.right() - th - div_w };
                    let div = Rect::from_min_size(Pos2::new(dx, rect.top()), egui::vec2(div_w, rect.height()));
                    self.push(Shape::rect_filled(div, 0.0, bcol), &child_me);
                }
                if show_h && th > 0.0 {
                    let dy = rect.bottom() - th - div_w;
                    let div = Rect::from_min_size(Pos2::new(rect.left(), dy), egui::vec2(rect.width(), div_w));
                    self.push(Shape::rect_filled(div, 0.0, bcol), &child_me);
                }
            }
            if th > 0.0 && st < 1.0 {
                if show_v {
                    let bar_x = if vpos == 1 { rect.left() } else { rect.right() - th };
                    let track = Rect::from_min_size(Pos2::new(bar_x, rect.top()), egui::vec2(th, window.y));
                    self.scroll_bar(r, track, canvas.y, cp[1], th, st, &child_me, true);
                }
                if show_h {
                    let bar_x = rect.left() + if vpos == 1 && show_v { gutter } else { 0.0 };
                    let track = Rect::from_min_size(Pos2::new(bar_x, rect.bottom() - th), egui::vec2(window.x, th));
                    self.scroll_bar(r, track, canvas.x, cp[0], th, st, &child_me, false);
                }
            }
        } else {
            // Children size and place against the content's local size,
            // carried from the object's own, rather than the content rect's
            // max − min: subtracting a large screen origin loses bits. And
            // unturned, they start where the box was placed (through its
            // centre, as its AbsolutePosition) plus its padding through the
            // scale. As a Roblox 0.747 client does, in float32 (RUR
            // fixtures/layout-f32-grids.luau, -lists; r-engine
            // gui/layout/pass.rs `place_child_resolved`, `locate`).
            let local = (me.scale > 0.0 && border_inset <= 0.0 && !chat_style && !drop_shadow_style && !matches!(button_style, 1..=5))
                .then(|| {
                    let size = node.size;
                    let own = if me.scale != 1.0 && laid.is_none() && size[0] == 0.0 && size[2] == 0.0
                        && node.auto_size == 0
                        && (node.mods & mod_mask::HAS_SIZE_MOD) == 0
                    {
                        egui::vec2(size[1].abs(), size[3].abs())
                    } else if let (Some(ls), None) = (local_size, self.gui.auto_bases.get(&r)) {
                        // (its own Size resolved against its parent's carried basis)
                        egui::vec2(ls.x.abs(), ls.y.abs())
                    } else {
                        self.gui.auto_bases.get(&r).copied().unwrap_or(egui::vec2(abs_size.x.abs(), abs_size.y.abs())) / me.scale
                    };
                    if node.ui_padding.is_some() {
                        content_local(d, r, own)
                    } else {
                        Some((egui::Vec2::ZERO, own))
                    }
                })
                .flatten();
            let content = match local {
                Some((pad, size)) if dn.aff.is_id() && abs_size.x >= 0.0 && abs_size.y >= 0.0 => {
                    let corner = (abs_min + abs_size * 0.5) - abs_size * 0.5;
                    Rect::from_min_size(corner + pad * me.scale, size * me.scale)
                }
                _ => content,
            };
            // When this container clips its descendants (ClipsDescendants or CanvasGroup)
            // and its intersected clip rect is completely empty (offscreen), nothing inside
            // can ever paint or receive pointer hits — skip recursing into its subtree!
            let clipped_empty = clips_children && child_me.aff.is_id() && !child_me.clip.is_positive();
            if clipped_empty {
                if let Some(top) = self.rec.last_mut() {
                    top.had_cull = true;
                    top.cull_bounds = top.cull_bounds.union(rect);
                }
            } else {
                self.children_in(r, content, child_me, local.map(|(_, size)| size));
            }
        }
        if pushed_clip {
            self.clip_stack.pop();
        }
        if let Some((prev_len, prev_arc)) = rot_clip_restore {
            self.gui.rot_clips.truncate(prev_len);
            self.gui.rot_clips_arc = prev_arc;
        }
        if let Some((saved_items, saved_rec, saved_clip_stack, reads_from, kids_from, saved_rot_clips, saved_rot_arc)) = cg_saved {
            let sub_items = std::mem::replace(&mut self.items, saved_items);
            self.rec = saved_rec;
            self.clip_stack = saved_clip_stack;
            self.gui.rot_clips = saved_rot_clips;
            self.gui.rot_clips_arc = saved_rot_arc;
            let extra_reads: Vec<(Ref, Ref)> = self.gui.walk_reads[reads_from..]
                .iter()
                .map(|&(x, _)| (x, r))
                .chain(self.gui.walk_kids[kids_from..].iter().map(|&k| (k, r)))
                .collect();
            self.gui.walk_reads.extend(extra_reads);
            if !outer_me.aff.is_id() {
                for h in &mut self.hits[cg_hits_start..] {
                    if h.r != r {
                        h.aff = h.aff.then(&outer_me.aff);
                    }
                }
            }
            // Offscreen CanvasGroup children were recorded with `clip = rect` (local),
            // not `outer_me.clip`: intersect each child's clip with `outer_me.clip`
            // (so clipped children match non-CanvasGroup clipping) and mark
            // `needs_exact_origin` so shifted replays stay exact.
            self.note_exact_origin();
            for h in &mut self.hits[cg_hits_start..] {
                if h.r != r {
                    h.inner_clip = rect;
                }
            }
            self.composite_canvas_group(r, rect, corner_arr, group_c, group_t, gradient, sub_items, &outer_me);
            let stroke_me = Down {
                alpha: outer_me.alpha * (1.0 - group_t),
                tint: [outer_me.tint[0] * group_c[0], outer_me.tint[1] * group_c[1], outer_me.tint[2] * group_c[2]],
                ..outer_me
            };
            for b in &border_strokes {
                self.border_stroke(b, rect, corner_arr, feather, &stroke_me);
            }
            if let Some((sel, is_core)) = self.selected_object() {
                if sel == r {
                    self.draw_selection_cursor(r, is_core, rect, corner, feather, &stroke_me);
                }
            }
        }
    }

    /// A ScrollingFrame's vertical or horizontal thumb as Studio draws it.
    #[allow(clippy::too_many_arguments)]
    fn scroll_bar(&mut self, r: Ref, track: Rect, canvas_len: f32, cp: f32, th: f32, st: f32, me: &Down, vertical: bool) {
        let d = self.input.doc;
        let view = if vertical { track.height() } else { track.width() };
        if view <= 0.0 || canvas_len <= view {
            return;
        }
        let len = (view * view / canvas_len).max(2.0 * th + 1.0).min(view);
        let travel = (canvas_len - view).max(1e-3);
        let off = (cp / travel).clamp(0.0, 1.0) * (view - len);
        let bar = if vertical {
            Rect::from_min_size(Pos2::new(track.left(), track.top() + off), egui::vec2(th, len))
        } else {
            Rect::from_min_size(Pos2::new(track.left() + off, track.top()), egui::vec2(len, th))
        };
        let ic = color(d, r, "ScrollBarImageColor3", [1.0, 1.0, 1.0]);
        let tint = me.tint;
        let c = rgba([ic[0] * tint[0], ic[1] * tint[1], ic[2] * tint[2]], (1.0 - st) * me.alpha);
        let image = |prop: &str, dflt: &str| {
            let has = has_eff_prop(d, r, prop);
            if has { text_prop(d, r, prop) } else { dflt.to_string() }
        };
        let cap = th.min(len * 0.5);
        let parts = if vertical {
            [
                (image("TopImage", "rbxasset://textures/ui/Scroll/scroll-top.png"), Rect::from_min_size(bar.min, egui::vec2(th, cap))),
                (
                    image("MidImage", "rbxasset://textures/ui/Scroll/scroll-middle.png"),
                    Rect::from_min_max(Pos2::new(bar.left(), bar.top() + cap), Pos2::new(bar.right(), bar.bottom() - cap)),
                ),
                (
                    image("BottomImage", "rbxasset://textures/ui/Scroll/scroll-bottom.png"),
                    Rect::from_min_max(Pos2::new(bar.left(), bar.bottom() - cap), bar.max),
                ),
            ]
        } else {
            [
                (image("TopImage", "rbxasset://textures/ui/Scroll/scroll-top.png"), Rect::from_min_size(bar.min, egui::vec2(cap, th))),
                (
                    image("MidImage", "rbxasset://textures/ui/Scroll/scroll-middle.png"),
                    Rect::from_min_max(Pos2::new(bar.left() + cap, bar.top()), Pos2::new(bar.right() - cap, bar.bottom())),
                ),
                (
                    image("BottomImage", "rbxasset://textures/ui/Scroll/scroll-bottom.png"),
                    Rect::from_min_max(Pos2::new(bar.right() - cap, bar.top()), bar.max),
                ),
            ]
        };
        if parts.iter().all(|(id, _)| id.is_empty()) {
            return;
        }
        let mut drew = false;
        for (id, dst) in parts {
            if id.is_empty() || dst.width() <= 0.0 || dst.height() <= 0.0 {
                continue;
            }
            let Some((tex, _)) = self.gui.texture(self.ctx, self.input.store, self.input.doc_dir, &id) else {
                continue;
            };
            drew = true;
            // Studio's scroll-top/bottom.png are vertical half-capsules; horizontal
            // scrollbars rotate them 90 deg CCW so texture top (v=0) is left and
            // texture bottom (v=1) is right.
            let mesh = if vertical {
                let full = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
                quad_mesh(dst, full, tex, &|_| c, 1)
            } else {
                let mut m = Mesh::with_texture(tex);
                m.vertices.extend_from_slice(&[
                    Vertex { pos: dst.left_top(), uv: Pos2::new(1.0, 0.0), color: c },
                    Vertex { pos: dst.right_top(), uv: Pos2::new(1.0, 1.0), color: c },
                    Vertex { pos: dst.right_bottom(), uv: Pos2::new(0.0, 1.0), color: c },
                    Vertex { pos: dst.left_bottom(), uv: Pos2::new(0.0, 0.0), color: c },
                ]);
                m.indices.extend_from_slice(&[0, 1, 2, 0, 2, 3]);
                m
            };
            self.push(Shape::Mesh(mesh.into()), me);
        }
        if !drew {
            // No content folder: a plain bar.
            let pts = [bar.left_top(), bar.right_top(), bar.right_bottom(), bar.left_bottom()];
            self.push(Shape::Mesh(fill_mesh(&pts, &|_| c).into()), me);
        }
    }

    fn selected_object(&self) -> Option<(Ref, bool)> {
        if !super::share().selection_visible {
            return None;
        }
        let d = self.input.doc;
        let gs = d.find_child(d.dom.root_ref(), "GuiService")?;
        if let Some(Variant::Ref(r)) = d.prop(gs, "SelectedCoreObject") {
            if d.exists(r) {
                return Some((r, true));
            }
        }
        match d.prop(gs, "SelectedObject") {
            Some(Variant::Ref(r)) if d.exists(r) => Some((r, false)),
            _ => None,
        }
    }

    /// One Border UIStroke around `rect` (corner: per-corner UICorner radii).
    fn border_stroke(&mut self, b: &BorderStroke, rect: Rect, corner: [f32; 4], feather: f32, me: &Down) {
        let d = self.input.doc;
        let (inner, outer) = stroke_band_radii(rect, corner, b.th, b.shift, b.join, b.outside);
        let crisp = me.aff.is_id();
        let tint = me.tint;
        let col = [b.color[0] * tint[0], b.color[1] * tint[1], b.color[2] * tint[2]];
        let a = (1.0 - b.transparency) * me.alpha;
        let mesh = match child_of_class(d, b.stroke, "UIGradient") {
            Some(g) => {
                let gr = Grad::new(d, g, rect.expand(b.shift + b.th * 0.5));
                let f = |p: Pos2| {
                    let (c, t) = gr.at(p);
                    rgba([col[0] * c[0], col[1] * c[1], col[2] * c[2]], a * (1.0 - t))
                };
                gr.mesh(stroke_band_mesh(inner, outer, feather, crisp, Color32::WHITE), &f)
            }
            None => stroke_band_mesh(inner, outer, feather, crisp, rgba(col, a)),
        };
        self.push(Shape::Mesh(mesh.into()), me);
    }

    /// Draws the keyboard / gamepad selection cursor around `r`, honoring
    /// `GuiObject.SelectionImageObject`.
    fn draw_selection_cursor(
        &mut self,
        r: Ref,
        is_core: bool,
        rect: Rect,
        corner: Option<[f32; 4]>,
        feather: f32,
        me: &Down,
    ) {
        let d = self.input.doc;
        if let Some(Variant::Ref(img)) = d.prop(r, "SelectionImageObject") {
            if d.exists(img) {
                let stroke = child_of_class(d, img, "UIStroke")
                    .or_else(|| {
                        d.dom.get_by_ref(img)?.children().iter().copied().find_map(|c| {
                            if d.class_of(c).is_some_and(|k| doc::is_a(&k, "GuiObject"))
                                && boolp(d, c, "Visible", true)
                            {
                                child_of_class(d, c, "UIStroke")
                            } else {
                                None
                            }
                        })
                    })
                    .filter(|s| {
                        boolp(d, *s, "Enabled", true)
                            && num(d, *s, "Transparency", 0.0) < 1.0
                            && num(d, *s, "Thickness", 1.0) > 0.0
                    });
                if let Some(s) = stroke {
                    let th = num(d, s, "Thickness", 2.0) * me.scale;
                    let st = num(d, s, "Transparency", 0.0).clamp(0.0, 1.0);
                    let c = rgba(color(d, s, "Color", [1.0, 1.0, 1.0]), (1.0 - st) * me.alpha);
                    let expand = th;
                    let sel_rect = rect.expand(expand);
                    let sel_corner = corner.map(|rads| rads.map(|rad| if rad >= 0.5 { rad + expand } else { 0.0 }));
                    self.push(
                        Shape::Mesh(stroke_rounded_aa_mesh_radii(sel_rect, sel_corner, th, feather, &|_| c).into()),
                        me,
                    );
                    return;
                }
                let bg_vis = num(d, img, "BackgroundTransparency", 0.0) < 1.0;
                let img_vis = d
                    .class_of(img)
                    .is_some_and(|k| matches!(k.as_str(), "ImageLabel" | "ImageButton"))
                    && !text_prop(d, img, "Image").is_empty()
                    && num(d, img, "ImageTransparency", 0.0) < 1.0;
                let child_vis = d.dom.get_by_ref(img).is_some_and(|inst| {
                    inst.children().iter().any(|&c| {
                        d.class_of(c).is_some_and(|k| doc::is_a(&k, "GuiObject"))
                            && boolp(d, c, "Visible", true)
                    })
                });
                if !bg_vis && !img_vis && !child_vis {
                    return;
                }
            }
        }
        let (c, th, expand) = if is_core {
            (Color32::WHITE, 2.5 * me.scale, 2.5 * me.scale)
        } else {
            let [cr, cg, cb] = mech::GUI_SELECTION_RGB;
            (Color32::from_rgb(cr, cg, cb), 2.0, 2.0)
        };
        let sel_rect = rect.expand(expand);
        let sel_corner = corner.map(|rads| rads.map(|rad| if rad >= 0.5 { rad + expand } else { 0.0 }));
        self.push(
            Shape::Mesh(stroke_rounded_aa_mesh_radii(sel_rect, sel_corner, th, feather, &|_| c).into()),
            me,
        );
    }

    /// ImageLabel / ImageButton with HoverImage/PressedImage, ImageRect* (including
    /// negative flip), ResampleMode, ScaleType, UICorner, and UIGradient.
    #[allow(clippy::too_many_arguments)]
    fn image(
        &mut self,
        r: Ref,
        rect: Rect,
        me: &Down,
        gradient: Option<Ref>,
        corner: Option<[f32; 4]>,
        btn_hovered: bool,
        btn_pressed: bool,
    ) {
        let d = self.input.doc;
        let cls = d.class_of(r);
        let video = matches!(cls.as_deref(), Some("VideoFrame" | "VideoDisplay"));
        let id = if video {
            self.gui.no_cache = Some("video");
            crate::runtime::domains::media::video::surface_uri(r).unwrap_or_default()
        } else {
            let mut img_id = String::new();
            if cls.as_deref() == Some("ImageButton") {
                if btn_pressed {
                    img_id = text_prop(d, r, "PressedImage");
                }
                if img_id.is_empty() && btn_hovered {
                    img_id = text_prop(d, r, "HoverImage");
                }
            }
            if img_id.is_empty() {
                img_id = text_prop(d, r, "Image");
            }
            img_id
        };
        let it = num(d, r, if video { "VideoTransparency" } else { "ImageTransparency" }, 0.0);
        if id.is_empty() || it >= 1.0 {
            return;
        }
        let pixelated = !video && enum_u32(eff_prop(d, r, "ResampleMode")).unwrap_or(0) == 1;
        let tex_res = if pixelated {
            self.gui.texture_nearest(self.ctx, self.input.store, self.input.doc_dir, &id)
        } else {
            self.gui.texture(self.ctx, self.input.store, self.input.doc_dir, &id)
        };
        let Some((tex, [tw, th])) = tex_res else {
            return;
        };
        let ic = color(d, r, if video { "VideoColor3" } else { "ImageColor3" }, [1.0, 1.0, 1.0]);
        let (tw, th) = (tw as f32, th as f32);
        let off = vec2(d, r, if video { "VideoRectOffset" } else { "ImageRectOffset" }, [0.0, 0.0]);
        let sz = vec2(d, r, if video { "VideoRectSize" } else { "ImageRectSize" }, [0.0, 0.0]);
        // ImageRectSize supports negative axes for horizontal/vertical flipping;
        // clamp both endpoints into [0, tex_size] while preserving flip orientation.
        let (src_min, src_max) = if sz[0] != 0.0 || sz[1] != 0.0 {
            let x0 = off[0].clamp(0.0, tw);
            let y0 = off[1].clamp(0.0, th);
            let x1 = if sz[0] != 0.0 { (off[0] + sz[0]).clamp(0.0, tw) } else { tw };
            let y1 = if sz[1] != 0.0 { (off[1] + sz[1]).clamp(0.0, th) } else { th };
            (Pos2::new(x0, y0), Pos2::new(x1, y1))
        } else {
            (Pos2::ZERO, Pos2::new(tw, th))
        };
        let src_w = src_max.x - src_min.x;
        let src_h = src_max.y - src_min.y;
        if src_w.abs() < 1e-4 || src_h.abs() < 1e-4 {
            return;
        }
        let src_uv = Rect::from_min_max(
            Pos2::new(src_min.x / tw, src_min.y / th),
            Pos2::new(src_max.x / tw, src_max.y / th),
        );
        let uv_of = |x0: f32, y0: f32, x1: f32, y1: f32| {
            Rect::from_min_max(Pos2::new(x0 / tw, y0 / th), Pos2::new(x1 / tw, y1 / th))
        };
        let alpha = (1.0 - it) * me.alpha;
        let tint = me.tint;
        let grad = gradient.map(|g| Grad::new(d, g, rect));
        let paint = |p: Pos2| match &grad {
            Some(g) => {
                let (c, t) = g.at(p);
                rgba(
                    [
                        ic[0] * c[0] * tint[0],
                        ic[1] * c[1] * tint[1],
                        ic[2] * c[2] * tint[2],
                    ],
                    alpha * (1.0 - t),
                )
            }
            None => rgba([ic[0] * tint[0], ic[1] * tint[1], ic[2] * tint[2]], alpha),
        };
        let col = |p: Pos2| if grad.is_some() { Color32::WHITE } else { paint(p) };
        let mut meshes: Vec<Mesh> = Vec::new();
        // ScaleType: Stretch 0, Slice 1, Tile 2, Fit 3, Crop 4.
        // Native GPU mipmaps in egui-wgpu handle trilinear minification automatically.
        let scale_type = enum_u32(eff_prop(d, r, "ScaleType")).unwrap_or(0);
        let corner_arr = corner.unwrap_or([0.0; 4]);
        let has_corner = corner_arr.iter().any(|&rad| rad >= 0.5);
        let feather = 1.0 / self.ctx.pixels_per_point().max(1e-3);
        let quad = |dst: Rect, uv: Rect| {
            if has_corner {
                rounded_quad_mesh_radii(dst, uv, tex, &col, corner_arr, feather)
            } else {
                quad_mesh(dst, uv, tex, &col, 1)
            }
        };
        match scale_type {
            1 => {
                let abs_w = src_w.abs();
                let abs_h = src_h.abs();
                let sc = match eff_prop(d, r, "SliceCenter") {
                    Some(Variant::Rect(rc)) => Rect::from_min_max(
                        Pos2::new(rc.min.x, rc.min.y),
                        Pos2::new(rc.max.x, rc.max.y),
                    ),
                    _ => Rect::from_min_size(Pos2::ZERO, egui::vec2(abs_w, abs_h)),
                };
                let k = num(d, r, "SliceScale", 1.0) * me.scale;
                let fx = |v: f32| src_min.x + v * src_w.signum();
                let fy = |v: f32| src_min.y + v * src_h.signum();
                let xs = [fx(0.0), fx(sc.left()), fx(sc.right()), fx(abs_w)];
                let ys = [fy(0.0), fy(sc.top()), fy(sc.bottom()), fy(abs_h)];
                let fit = |a: f32, b: f32, room: f32| {
                    let (a, b) = (a.max(0.0), b.max(0.0));
                    let f = if a + b > room && a + b > 0.0 { room.max(0.0) / (a + b) } else { 1.0 };
                    (a * f, b * f)
                };
                let (dl, dr) = fit(sc.left() * k, (abs_w - sc.right()) * k, rect.width());
                let (dt, db) = fit(sc.top() * k, (abs_h - sc.bottom()) * k, rect.height());
                let dx = [rect.left(), rect.left() + dl, rect.right() - dr, rect.right()];
                let dy = [rect.top(), rect.top() + dt, rect.bottom() - db, rect.bottom()];
                for j in 0..3 {
                    for i in 0..3 {
                        let dst = Rect::from_min_max(Pos2::new(dx[i], dy[j]), Pos2::new(dx[i + 1], dy[j + 1]));
                        if dst.width() > 0.0 && dst.height() > 0.0 {
                            let mut m = quad_mesh(dst, uv_of(xs[i], ys[j], xs[i + 1], ys[j + 1]), tex, &col, 1);
                            if has_corner {
                                m = clip_mesh_rounded(m, rect, corner_arr);
                            }
                            if !m.indices.is_empty() {
                                meshes.push(m);
                            }
                        }
                    }
                }
            }
            2 => {
                let ts = udim2(d, r, "TileSize");
                let mut tsz = egui::vec2(
                    (ts[0] * rect.width() + ts[1] * me.scale).max(1.0),
                    (ts[2] * rect.height() + ts[3] * me.scale).max(1.0),
                );
                let mut nx = (rect.width() / tsz.x).ceil().max(1.0) as usize;
                let mut ny = (rect.height() / tsz.y).ceil().max(1.0) as usize;
                if nx.saturating_mul(ny) > 4096 {
                    let scale_up = ((nx as f32 * ny as f32) / 4096.0).sqrt();
                    tsz *= scale_up;
                    nx = (rect.width() / tsz.x).ceil().max(1.0) as usize;
                    ny = (rect.height() / tsz.y).ceil().max(1.0) as usize;
                }
                // Narrow tile index bounds to the active clip rect when unrotated
                // (recording `note_cull` so memos re-walk when clipped tiles scroll in).
                let (i0, i1, j0, j1) = if me.aff.is_id() && me.clip != Rect::EVERYTHING {
                    if !me.clip.contains_rect(rect) {
                        self.note_cull(rect);
                    }
                    let active = rect.intersect(me.clip);
                    if !active.is_positive() {
                        return;
                    }
                    let i0 = ((active.left() - rect.left()) / tsz.x).floor().max(0.0) as usize;
                    let i1 = ((active.right() - rect.left()) / tsz.x).ceil().clamp(0.0, nx as f32) as usize;
                    let j0 = ((active.top() - rect.top()) / tsz.y).floor().max(0.0) as usize;
                    let j1 = ((active.bottom() - rect.top()) / tsz.y).ceil().clamp(0.0, ny as f32) as usize;
                    (i0.min(nx), i1.min(nx), j0.min(ny), j1.min(ny))
                } else {
                    (0, nx, 0, ny)
                };
                let est = i1.saturating_sub(i0).saturating_mul(j1.saturating_sub(j0));
                let mut batched = Mesh::with_texture(tex);
                batched.vertices.reserve(est * 4);
                batched.indices.reserve(est * 6);
                let flat_col = if grad.is_some() { Color32::WHITE } else { paint(rect.min) };
                let inv_tw = 1.0 / tw;
                let inv_th = 1.0 / th;
                let inv_tx = 1.0 / tsz.x;
                let inv_ty = 1.0 / tsz.y;
                let rot_planes = &self.gui.rot_clips;
                let check_rot = !rot_planes.is_empty();
                let clamped_r = if has_corner { clamp_corner_radii(rect, corner_arr) } else { [0.0; 4] };
                let corner_boxes = if has_corner {
                    let (l, t, ri, b) = (rect.left(), rect.top(), rect.right(), rect.bottom());
                    [
                        Rect::from_min_max(Pos2::new(l, t), Pos2::new(l + clamped_r[0], t + clamped_r[0])),
                        Rect::from_min_max(Pos2::new(ri - clamped_r[1], t), Pos2::new(ri, t + clamped_r[1])),
                        Rect::from_min_max(Pos2::new(ri - clamped_r[2], b - clamped_r[2]), Pos2::new(ri, b)),
                        Rect::from_min_max(Pos2::new(l, b - clamped_r[3]), Pos2::new(l + clamped_r[3], b)),
                    ]
                } else {
                    [Rect::NOTHING; 4]
                };
                for j in j0..j1 {
                    let ty0 = rect.top() + j as f32 * tsz.y;
                    let vy0 = ty0.max(rect.top());
                    let vy1 = (ty0 + tsz.y).min(rect.bottom());
                    if vy1 <= vy0 {
                        continue;
                    }
                    let v0 = (src_min.y + (vy0 - ty0) * inv_ty * src_h) * inv_th;
                    let v1 = (src_min.y + (vy1 - ty0) * inv_ty * src_h) * inv_th;
                    for i in i0..i1 {
                        let tx0 = rect.left() + i as f32 * tsz.x;
                        let vx0 = tx0.max(rect.left());
                        let vx1 = (tx0 + tsz.x).min(rect.right());
                        if vx1 <= vx0 {
                            continue;
                        }
                        if check_rot {
                            let c0 = me.aff.apply(Pos2::new(vx0, vy0));
                            let c1 = me.aff.apply(Pos2::new(vx1, vy0));
                            let c2 = me.aff.apply(Pos2::new(vx1, vy1));
                            let c3 = me.aff.apply(Pos2::new(vx0, vy1));
                            let culled_tile = rot_planes.iter().any(|&[nx_p, ny_p, dp]| {
                                nx_p * c0.x + ny_p * c0.y + dp < -1e-3
                                    && nx_p * c1.x + ny_p * c1.y + dp < -1e-3
                                    && nx_p * c2.x + ny_p * c2.y + dp < -1e-3
                                    && nx_p * c3.x + ny_p * c3.y + dp < -1e-3
                            });
                            if culled_tile {
                                continue;
                            }
                        }
                        let u0 = (src_min.x + (vx0 - tx0) * inv_tx * src_w) * inv_tw;
                        let u1 = (src_min.x + (vx1 - tx0) * inv_tx * src_w) * inv_tw;
                        let vis = Rect::from_min_max(Pos2::new(vx0, vy0), Pos2::new(vx1, vy1));
                        let touches_corner = has_corner
                            && (0..4).any(|q| clamped_r[q] >= 0.5 && vis.intersects(corner_boxes[q]));
                        if touches_corner {
                            let m = clip_mesh_rounded(
                                quad_mesh(vis, Rect::from_min_max(Pos2::new(u0, v0), Pos2::new(u1, v1)), tex, &|_| flat_col, 1),
                                rect,
                                corner_arr,
                            );
                            if !m.indices.is_empty() {
                                let base = batched.vertices.len() as u32;
                                batched.vertices.extend_from_slice(&m.vertices);
                                batched.indices.extend(m.indices.iter().map(|&idx| base + idx));
                            }
                        } else {
                            let base = batched.vertices.len() as u32;
                            batched.vertices.extend_from_slice(&[
                                Vertex { pos: Pos2::new(vx0, vy0), uv: Pos2::new(u0, v0), color: flat_col },
                                Vertex { pos: Pos2::new(vx1, vy0), uv: Pos2::new(u1, v0), color: flat_col },
                                Vertex { pos: Pos2::new(vx0, vy1), uv: Pos2::new(u0, v1), color: flat_col },
                                Vertex { pos: Pos2::new(vx1, vy1), uv: Pos2::new(u1, v1), color: flat_col },
                            ]);
                            batched.indices.extend_from_slice(&[base, base + 1, base + 2, base + 1, base + 3, base + 2]);
                        }
                    }
                }
                if !batched.indices.is_empty() {
                    meshes.push(batched);
                }
            }
            3 => {
                let k = (rect.width() / src_w.abs()).min(rect.height() / src_h.abs());
                let dst = Rect::from_center_size(rect.center(), egui::vec2(src_w.abs(), src_h.abs()) * k);
                meshes.push(quad(dst, src_uv));
            }
            4 => {
                let k = (rect.width() / src_w.abs()).max(rect.height() / src_h.abs());
                let shown_w = (rect.width() / k) * src_w.signum();
                let shown_h = (rect.height() / k) * src_h.signum();
                let cx = (src_min.x + src_max.x) * 0.5;
                let cy = (src_min.y + src_max.y) * 0.5;
                meshes.push(quad(
                    rect,
                    uv_of(cx - shown_w * 0.5, cy - shown_h * 0.5, cx + shown_w * 0.5, cy + shown_h * 0.5),
                ));
            }
            _ => meshes.push(quad(rect, src_uv)),
        }
        for m in meshes {
            let m = match &grad {
                Some(g) => g.mesh(m, &paint),
                None => m,
            };
            self.push(Shape::Mesh(m.into()), me);
        }
    }

    /// An unwrapped plain line with TextTruncate AtEnd, cut as Roblox cuts
    /// it rather than by epaint's overflow character: the line laid out
    /// whole (`job`, built for the box), and if it is wider than the whole
    /// device px the box holds, the words `at_end_keep` keeps followed by "…"
    /// laid out as a section of its own, its pen at the kept text's whole-px
    /// width (RUR native/src/engine/text/layout.rs `TextEngine::ellipsis`, from
    /// tools/studio/layout-probe-ellipsis3.luau on a Roblox 0.746 client:
    /// round(kept pen) + the ellipsis advance). None while the layout waits
    /// for the frame's text budget; with the cut, the width it shows (the
    /// ellipsis' hinted advance is not the one epaint lays out).
    fn at_end_galley(&mut self, mut job: LayoutJob, box_width: f32, ppp: f32) -> Option<(Arc<egui::Galley>, Option<f32>)> {
        let ctx = self.ctx;
        job.wrap = egui::text::TextWrapping { max_width: f32::INFINITY, ..Default::default() };
        let whole = self.gui.text_fit.layout(ctx, job.clone())?;
        if job.sections.is_empty() || (whole.rect.width() * ppp).round() <= (box_width.max(0.0) * ppp).floor() {
            return Some((whole, None));
        }
        let format = job.sections[0].format.clone();
        let mut dots_job = job.clone();
        dots_job.text.clear();
        dots_job.sections.clear();
        dots_job.append("\u{2026}", 0.0, format.clone());
        let dots = self.gui.text_fit.layout(ctx, dots_job)?;
        let mut cut = job.clone();
        cut.text.clear();
        cut.sections.clear();
        // (a box narrower than the ellipsis shows nothing)
        let shown = at_end_cut(&whole, ellipsis_px(&format, dots.rect.width(), ppp), box_width, ppp);
        if let Some(c) = &shown {
            let bytes = job.text.char_indices().nth(c.keep).map_or(job.text.len(), |(b, _)| b);
            cut.append(&job.text[..bytes], 0.0, format.clone());
            cut.append("\u{2026}", c.lead, format);
        }
        Some((self.gui.text_fit.layout(ctx, cut)?, Some(shown.map_or(0.0, |c| c.width))))
    }

    /// Text with its font, size (TextScaled, UITextSizeConstraint), wrapping,
    /// truncation, alignment, rich text and outline. Returns `(TextBounds, TextFits)`.
    #[allow(clippy::too_many_arguments)]
    fn text(
        &mut self,
        r: Ref,
        class: GuiClass,
        node: CachedGuiNode,
        rect: Rect,
        me: &Down,
        ui_stroke: Option<Ref>,
        fill_grad: Option<Grad>,
        box_rect: Rect,
    ) -> (Option<[f32; 2]>, bool) {
        let d = self.input.doc;
        let _text = rustudio_core::bench::scope("gui_text");
        let edit = self.gui.cache_with.focus.as_ref().filter(|f| f.r == r);
        let text_col = color(d, r, "TextColor3", [0.0, 0.0, 0.0]);
        let mut col = text_col;
        let tt = num(d, r, "TextTransparency", 0.0);
        let focused = edit.is_some();
        let (tb_cur, tb_sel) = edit.map_or((-1, -1), |f| (f.cursor, f.selection));
        let blink_on = edit.is_some_and(|f| f.caret_visible);
        let preedit = edit.map_or("", |f| f.preedit.as_str());
        let is_textbox = class == GuiClass::TextBox;
        let has_preedit = !preedit.is_empty();
        let keep_raw = is_textbox || focused;
        let max_vis = num(d, r, "MaxVisibleGraphemes", -1.0) as i32;
        // Disable RichText while a TextBox is actively focused for editing.
        let rich = boolp(d, r, "RichText", false) && !(is_textbox && focused);
        let scaled = boolp(d, r, "TextScaled", false);
        let tsc = node.ui_text_size_constraint;
        let tsc_bounds = tsc.map(|c| text_size_bounds(d, c));
        let base_text_size = num(d, r, "TextSize", 14.0);
        let ppp = self.ctx.pixels_per_point();

        // Zero-alloc fast check for non-focused non-TextBox labels: borrow `Text`
        // directly from DOM/style storage and check empty or `CachedTextNode` hit
        // without allocating a `String`.
        let mut owned_text: Option<String> = None;
        let mut raw_text_for_tb: Option<String> = None;
        let mut is_placeholder = false;
        let mut fast_empty = false;
        let mut localized_text: Option<String> = None;
        if !keep_raw {
            crate::gui::with_eff_str(d, r, rustudio_core::ukey!("Text"), |raw| {
                if let Some(loc) = crate::runtime::domains::players_chat::loc::auto_localize(d, r, raw) {
                    fast_empty = loc.is_empty();
                    localized_text = Some(loc);
                } else {
                    fast_empty = raw.is_empty();
                }
            });
            if fast_empty {
                let font = font_of(d, r);
                let legacy_scale = legacy_text_scale(&font);
                let mut size = scaled_text_size(base_text_size, me.scale);
                if !scaled {
                    if let Some((lo, hi)) = tsc_bounds {
                        size = size.clamp(lo, hi);
                    }
                }
                size = safe_font_size(device_text_size(size, legacy_scale, ppp));
                return (Some([0.0, size]), size <= rect.height() + 0.5);
            }
        } else {
            let raw_text = edit
                .and_then(|f| f.pending_text.clone())
                .unwrap_or_else(|| text_prop(d, r, "Text"));
            is_placeholder = is_textbox && raw_text.is_empty() && !has_preedit;
            let mut t = if is_placeholder {
                col = color(d, r, "PlaceholderColor3", [0.5, 0.5, 0.5]);
                raw_text_for_tb = Some(raw_text);
                text_prop(d, r, "PlaceholderText")
            } else if has_preedit {
                let cur_b = if tb_cur < 1 { raw_text.len() } else { textbox::clamp_byte_pos(&raw_text, (tb_cur - 1) as usize) };
                let mut composed = String::with_capacity(raw_text.len() + preedit.len());
                composed.push_str(&raw_text[..cur_b]);
                composed.push_str(preedit);
                composed.push_str(&raw_text[cur_b..]);
                raw_text_for_tb = Some(raw_text);
                composed
            } else {
                raw_text_for_tb = Some(raw_text.clone());
                raw_text
            };
            if is_placeholder {
                if let Some(loc) = crate::runtime::domains::players_chat::loc::auto_localize(d, r, &t) {
                    t = loc;
                }
            }
            if t.is_empty() && !focused {
                let font = font_of(d, r);
                let legacy_scale = legacy_text_scale(&font);
                let mut size = scaled_text_size(base_text_size, me.scale);
                if !scaled {
                    if let Some((lo, hi)) = tsc_bounds {
                        size = size.clamp(lo, hi);
                    }
                }
                size = safe_font_size(device_text_size(size, legacy_scale, ppp));
                return (Some([0.0, size]), size <= rect.height() + 0.5);
            }
            owned_text = Some(t);
        }

        let font = font_of(d, r);
        let family = self.gui.family(self.ctx, self.input.store, &font);
        // (a face still loading or added this frame: egui's default font
        // draws in its place, and scripts measure the face itself, `pending`)
        let mut pending = self.gui.face_pending;
        let wrapped = boolp(d, r, "TextWrapped", false);
        let line_height = num(d, r, "LineHeight", 1.0);
        // TextTruncate: None 0, AtEnd 1, SplitWord 2.
        // The caret must be able to reach past a display-only ellipsis.
        let trunc_mode = if focused { 0 } else { enum_u32(eff_prop(d, r, "TextTruncate")).unwrap_or(0) };
        let truncate = trunc_mode != 0;
        // TextXAlignment: Left 0, Right 1, Center 2. TextYAlignment: Top 0, Center 1, Bottom 2.
        let xa = enum_u32(eff_prop(d, r, "TextXAlignment")).unwrap_or(2);
        let ya = enum_u32(eff_prop(d, r, "TextYAlignment")).unwrap_or(1);
        let tint = me.tint;
        let alpha = me.alpha;
        let ui_scale = me.scale;
        let em_per_size = self.em_per_size(&family);
        if !pending {
            note_text_face(self.ctx, &font, &family, em_per_size);
        }
        let legacy_scale = legacy_text_scale(&font);
        let node_flags = (u32::from(rich))
            | (u32::from(wrapped) << 1)
            | (u32::from(scaled) << 2)
            | (u32::from(is_placeholder) << 3)
            | (u32::from(self.screen.is_none()) << 4)
            | ((trunc_mode & 0x3) << 5)
            | ((xa & 0x3) << 7)
            | ((ya & 0x3) << 9);
        let ctx = self.ctx;
        // Plain-text (`!rich`) shaping and glyph layout do not depend on
        // colour, transparency, tint, or alpha: cache them with canonical
        // `Color32::WHITE` and apply the live fill colour at draw time so
        // colour/fade animations never miss the node or galley caches.
        let (key_col, key_tt, key_tint, key_alpha) = if rich {
            (col.map(f32::to_bits), tt.to_bits(), tint.map(f32::to_bits), alpha.to_bits())
        } else {
            ([0; 3], 0, [0; 3], 0)
        };
        let fill_color = rgba(
            [col[0] * tint[0], col[1] * tint[1], col[2] * tint[2]],
            (1.0 - tt) * alpha,
        );
        let eff_size_bits = if scaled {
            0u32
        } else {
            let mut s = scaled_text_size(base_text_size, ui_scale);
            if let Some((lo, hi)) = tsc_bounds {
                s = s.clamp(lo, hi);
            }
            safe_font_size(device_text_size(s, legacy_scale, ppp)).to_bits()
        };
        let key_ui_scale = if rich { ui_scale.to_bits() } else { 0u32 };
        let key_text_size = if scaled || rich { base_text_size.to_bits() } else { eff_size_bits };
        let key_tsc = if scaled { tsc_bounds.map(|(a, b)| (a.to_bits(), b.to_bits())) } else { None };
        let wrap_w = wrap_width(rect.width().max(1.0), rich && !scaled, ppp);
        let scaled_max_floor = if scaled {
            let m = match tsc_bounds {
                Some((_, hi)) => hi.min(100.0),
                None => (100.0 * ui_scale.max(1.0)).floor(),
            }
            .max(1.0);
            #[cfg(target_arch = "wasm32")]
            let m = if rustudio_core::rustudio_settings::mobile_ui() { m.min(64.0) } else { m };
            m.floor().max(1.0)
        } else {
            0.0
        };
        let (key_rect_w, key_rect_h) = if !scaled && !wrapped && !truncate {
            (0u32, 0u32)
        } else if !scaled && wrapped && !truncate {
            (wrap_w.to_bits(), 0u32)
        } else {
            (rect.width().to_bits(), rect.height().to_bits())
        };
        let can_node_cache = !focused && !has_preedit && !pending;
        let content_matches = |c: &CachedTextNode, s: &str| {
            c.text == s
                && c.family == family
                && c.font_weight == font.1
                && c.font_italic == font.2
                && c.legacy_scale == legacy_scale.to_bits()
                && c.max_vis == max_vis
                && c.rich == rich
                && c.is_placeholder == is_placeholder
        };
        let variant_matches = |v: &TextSizeVariant| {
            let core_ok = v.key.col == key_col
                && v.key.tt == key_tt
                && v.key.tint == key_tint
                && v.key.alpha == key_alpha
                && v.key.ui_scale == key_ui_scale
                && v.key.line_height == line_height.to_bits()
                && v.key.text_size == key_text_size
                && v.key.tsc_bounds == key_tsc
                && v.key.flags == node_flags
                && v.key.ppp == ppp.to_bits();
            if !core_ok {
                return false;
            }
            if !scaled && !wrapped && !truncate {
                true
            } else if !scaled && wrapped && !truncate {
                v.key.rect_w == key_rect_w
                    || (v.galley.rows.len() <= 1
                        && v.galley.intrinsic_size().x <= wrap_w
                        && v.galley.size().x + 1.0 <= wrap_w)
            } else if scaled && !rich && !truncate {
                (v.key.rect_w == key_rect_w
                    && v.key.rect_h == key_rect_h
                    && v.key.scaled_max_floor == scaled_max_floor.to_bits()
                    && v.fit_bracket.is_none_or(|fb| fb.max_size == scaled_max_floor))
                    || (v.galley.rows.len() <= 1
                        && v.fit_bracket.is_some_and(|fb| {
                            fb.matches(rect.size(), scaled_max_floor, ppp, v.galley.size().x)
                        }))
            } else {
                v.key.rect_w == key_rect_w
                    && v.key.rect_h == key_rect_h
                    && (v.fit_bracket.is_some()
                        || v.key.scaled_max_floor == scaled_max_floor.to_bits())
            }
        };
        // Check `CachedTextNode`: hit both content + size variant (O(1) across up
        // to 8 oscillating sizes), or reuse parsed `runs`/`run_fonts` on content hit.
        let mut content_hit: Option<(Arc<Vec<Run>>, Arc<Vec<(FontFamily, f32, bool, bool)>>)> = None;
        let mut variant_hit: Option<(
            usize,
            f32,
            bool,
            Option<f32>,
            Arc<Vec<Run>>,
            Arc<Vec<(FontFamily, f32, bool, bool)>>,
            Arc<egui::Galley>,
            Option<([u32; 2], Arc<egui::Galley>)>,
            Option<(GradGalleyKey, Arc<egui::Galley>)>,
            Option<([u32; 6], GradGalleyKey, Arc<egui::Galley>)>,
        )> = None;
        if can_node_cache {
            let mut probe_cache = |s: &str| {
                if let Some(cn) = self.gui.text_fit.nodes.get(&r).filter(|c| content_matches(c, s)) {
                    if let Some(vi) = cn.variants.iter().rposition(&variant_matches) {
                        let v = &cn.variants[vi];
                        variant_hit = Some((
                            vi,
                            v.size,
                            v.has_custom_size,
                            v.at_end_width,
                            cn.runs.clone(),
                            cn.run_fonts.clone(),
                            v.galley.clone(),
                            v.stroke_galley.clone(),
                            v.grad_galley.clone(),
                            v.stroke_grad_galley.clone(),
                        ));
                    } else {
                        content_hit = Some((cn.runs.clone(), cn.run_fonts.clone()));
                    }
                }
            };
            if let Some(t) = owned_text.as_deref().or(localized_text.as_deref()) {
                probe_cache(t);
            } else {
                crate::gui::with_eff_str(d, r, rustudio_core::ukey!("Text"), probe_cache);
            }
        }
        let mut matched_variant_idx: Option<usize> = None;
        let mut cached_stroke_galley: Option<([u32; 2], Arc<egui::Galley>)> = None;
        let mut cached_grad_galley: Option<(GradGalleyKey, Arc<egui::Galley>)> = None;
        let mut cached_stroke_grad_galley: Option<([u32; 6], GradGalleyKey, Arc<egui::Galley>)> = None;
        let (size, has_custom_size, at_end_width, runs, run_fonts, galley) = if let Some((
            vi,
            sz,
            custom_sz,
            ae_w,
            rs,
            rf,
            g,
            sg,
            gg,
            sgg,
        )) = variant_hit
        {
            matched_variant_idx = Some(vi);
            cached_stroke_galley = sg;
            cached_grad_galley = gg;
            cached_stroke_grad_galley = sgg;
            (sz, custom_sz, ae_w, rs, rf, g)
        } else {
            let reuse_content = content_hit.is_some();
            let (runs, run_fonts) = if let Some((rs, rf)) = content_hit {
                (rs, rf)
            } else {
                let text_storage = owned_text
                    .take()
                    .or_else(|| localized_text.take())
                    .unwrap_or_else(|| text_prop(d, r, "Text"));
                // Re-expose for later `focused` / `owned_text` if needed.
                owned_text = Some(text_storage);
                let text = owned_text.as_deref().unwrap();
                let mut runs = if rich {
                    let mut rlist = rich_runs(text);
                    if !is_placeholder && max_vis >= 0 {
                        rlist = truncate_runs_graphemes(rlist, max_vis);
                    }
                    rlist
                } else {
                    let vis = if !is_placeholder && max_vis >= 0 {
                        Cow::Borrowed(textbox::limit_visible_graphemes(text, max_vis))
                    } else {
                        Cow::Borrowed(text)
                    };
                    let lig = apply_font_ligatures(&family, &vis);
                    vec![Run {
                        text: lig.into_owned(),
                        italic: font.2,
                        ..Default::default()
                    }]
                };
                // Resolve per-run egui font family + em ratio (supports <font face/family/weight>, <b>, <i>).
                let base_is_italic_file = crate::gui::face_is_italic(&family);
                let mut run_fonts: Vec<(FontFamily, f32, bool, bool)> = Vec::with_capacity(runs.len());
                for run in &mut runs {
                    if rich {
                        let rf = resolve_run_font(&font, run);
                        let (fam, em, real_it, has_b) = if rf == font {
                            (family.clone(), em_per_size, base_is_italic_file, font.1 >= 600)
                        } else {
                            let fam = self.gui.family(self.ctx, self.input.store, &rf);
                            let em = self.em_per_size(&fam);
                            if self.gui.face_pending {
                                pending = true;
                            } else {
                                note_text_face(self.ctx, &rf, &fam, em);
                            }
                            let r_it = crate::gui::face_is_italic(&fam);
                            let h_b = rf.1 >= 600 && (font.1 >= 600 || fam != family);
                            (fam, em, r_it, h_b)
                        };
                        if let Cow::Owned(s) = apply_font_ligatures(&fam, &run.text) {
                            run.text = s;
                        }
                        run_fonts.push((fam, em, real_it, has_b));
                    } else {
                        run_fonts.push((family.clone(), em_per_size, base_is_italic_file, font.1 >= 600));
                    }
                }
                (Arc::new(runs), Arc::new(run_fonts))
            };
            let build = |size: f32, wrap: bool, truncate: bool| -> LayoutJob {
                let mut job = LayoutJob::default();
                for (run, (fam, em, real_italic, has_bold)) in runs.iter().zip(run_fonts.iter()) {
                    let mut rs = run.size.map(|s| device_text_size(s * ui_scale * legacy_scale, 1.0, ppp)).unwrap_or(size);
                    if run.smallcaps {
                        rs *= 0.78;
                    }
                    let rs = safe_font_size(rs);
                    let color = if rich {
                        let c = run.color.unwrap_or(col);
                        rgba(
                            [c[0] * tint[0], c[1] * tint[1], c[2] * tint[2]],
                            (1.0 - run.transparency.unwrap_or(tt)) * alpha,
                        )
                    } else {
                        Color32::WHITE
                    };
                    let mut f = TextFormat::simple(FontId::new(safe_font_size(rs * *em), fam.clone()), color);
                    f.studio_text_size = Some(rs);
                    f.studio_advance = Some(text_advance());
                    f.line_height = Some(rs * line_height);
                    f.italics = run.italic && !*real_italic;
                    if run.underline {
                        f.underline = Stroke::new((rs / 14.0).max(1.0), color);
                    }
                    if run.strike {
                        f.strikethrough = Stroke::new((rs / 14.0).max(1.0), color);
                    }
                    if let Some(mc) = run.mark_color {
                        let mtr = run.mark_transparency.unwrap_or(0.0).clamp(0.0, 1.0);
                        f.background = rgba(
                            [mc[0] * tint[0], mc[1] * tint[1], mc[2] * tint[2]],
                            (1.0 - mtr) * alpha,
                        );
                    }
                    if (run.bold || run.weight.is_some_and(|w| w >= 600)) && !*has_bold {
                        f.extra_letter_spacing = rs * 0.04;
                    }
                    job.append(&run.text, 0.0, f);
                }
                job.wrap.max_width = if truncate && !wrap {
                    (rect.width().max(1.0) + 0.5).round()
                } else if wrap || truncate {
                    wrap_width(rect.width().max(1.0), rich && !scaled, ppp)
                } else {
                    f32::INFINITY
                };
                if truncate {
                    if !wrap {
                        job.wrap.max_rows = 1;
                        job.wrap.break_anywhere = trunc_mode == 2;
                    } else {
                        let row_step = (size * line_height).max(1.0);
                        let max_rows = ((rect.height() + size * (line_height - 1.0) + 0.5) / row_step)
                            .floor()
                            .max(1.0) as usize;
                        job.wrap.max_rows = max_rows;
                        job.wrap.break_anywhere = trunc_mode == 2;
                    }
                    job.wrap.overflow_character = Some('…');
                }
                job.halign = match xa {
                    0 => egui::Align::LEFT,
                    1 => egui::Align::RIGHT,
                    _ => egui::Align::Center,
                };
                job.keep_trailing_whitespace = true;
                job.round_output_to_gui = false;
                job
            };
            let ctx = self.ctx;
            let mut size = scaled_text_size(base_text_size, me.scale);
            if !scaled {
                if let Some((lo, hi)) = tsc_bounds {
                    size = size.clamp(lo, hi);
                }
            }
            size = safe_font_size(device_text_size(size, legacy_scale, ppp));
            let empty_runs = runs.iter().all(|run| run.text.is_empty());
            if empty_runs && !focused {
                return (Some([0.0, size]), size <= rect.height() + 0.5);
            }
            let has_custom_size = rich && runs.iter().any(|r| r.size.is_some());
            let simple = !rich && !truncate && runs.len() == 1 && single_line_ascii(&runs[0].text);
            let has_newline = runs.iter().any(|run| run.text.contains('\n'));
            let mut fitted = Some(size);
            let mut fit_bracket: Option<FitBracket> = None;
            let mut truncate = truncate;
            if scaled {
                // Roblox TextScaled picks whole-number logical font sizes.
                let max = match tsc_bounds {
                    Some((_, hi)) => hi.min(100.0),
                    None => (100.0 * me.scale.max(1.0)).floor(),
                }
                .max(1.0);
                #[cfg(target_arch = "wasm32")]
                let max = if rustudio_core::rustudio_settings::mobile_ui() {
                    max.min(64.0)
                } else {
                    max
                };
                match self.gui.text_fit.size(ctx, rect.size(), max, simple, line_height, has_custom_size, |size, wrap| build(size, wrap, false)) {
                    Some((f, br)) => {
                        fitted = Some(f);
                        fit_bracket = br;
                    }
                    None => {
                        fitted = None;
                    }
                }
                if let Some(fitted) = fitted {
                    let least = tsc_bounds.map_or(fitted, |(lo, _)| fitted.max(lo)).floor().max(1.0);
                    // The size is picked from the whole text, so TextTruncate
                    // has nothing to cut unless a UITextSizeConstraint's
                    // MinTextSize keeps the text too big for its box. Without
                    // one, Studio 0.751 gives the same TextBounds whatever
                    // TextTruncate is.
                    truncate &= least > fitted;
                    size = device_text_size(least, 1.0, ppp);
                    #[cfg(target_arch = "wasm32")]
                    if rustudio_core::rustudio_settings::mobile_ui() {
                        size = if self.screen.is_none() {
                            if size > 32.0 {
                                (size * 0.25).floor() * 4.0
                            } else if size > 16.0 {
                                (size * 0.5).floor() * 2.0
                            } else {
                                size.floor()
                            }
                        } else if size > 24.0 {
                            (size * 0.5).floor() * 2.0
                        } else {
                            size.floor()
                        };
                    }
                }
            }
            size = safe_font_size(size);
            // (TruncateAtEnd's cut: the width it shows, `at_end_galley`)
            let mut at_end_width = None;
            let had_drawn = self.gui.text_fit.has_drawn(ctx, r);
            let mut galley = if fitted.is_none() {
                None
            } else {
                let _p = rustudio_core::bench::scope("gui_text_layout");
                if scaled && simple {
                    self.gui.text_fit.layout(ctx, build(size, false, truncate)).and_then(|single| {
                        if single.size().x + 1.0 <= rect.width().max(1.0) {
                            Some(single)
                        } else {
                            self.gui.text_fit.layout(ctx, build(size, true, truncate))
                        }
                    })
                } else if trunc_mode == 1 && !wrapped && !scaled && !rich && !has_newline {
                    self.at_end_galley(build(size, false, truncate), rect.width(), ppp).map(|(g, w)| {
                        at_end_width = w;
                        g
                    })
                } else {
                    self.gui.text_fit.layout(ctx, build(size, wrapped || scaled, truncate))
                }
            };
            let mut fresh_galley = galley.is_some();
            // A newly mounted ScreenGui label has no previous galley to hold
            // over; falling back to `None` would flash it blank for 1+ frames.
            // Lay it out immediately (marking `no_cache` if TextScaled fit is
            // still pending so next frame refines to the exact fitted size).
            if galley.is_none() && self.screen.is_some() && !had_drawn {
                let fallback_size = if fitted.is_none() {
                    let est = if scaled {
                        let max_fit = match tsc_bounds {
                            Some((_, hi)) => hi.min(100.0),
                            None => (100.0 * me.scale.max(1.0)).floor(),
                        }
                        .max(1.0);
                        let h = rect.height().floor().max(1.0);
                        let chars = runs.iter().map(|run| run.text.chars().count()).sum::<usize>().max(1);
                        let by_w = if !wrapped {
                            (rect.width() / (chars as f32 * 0.55)).floor().max(1.0)
                        } else {
                            h
                        };
                        let clamped = h.min(by_w).clamp(1.0, max_fit);
                        tsc_bounds.map_or(clamped, |(lo, hi)| clamped.clamp(lo, hi))
                    } else {
                        size.min(rect.height().floor().max(1.0))
                    };
                    safe_font_size(device_text_size(est, if scaled { 1.0 } else { legacy_scale }, ppp))
                } else {
                    size
                };
                size = fallback_size;
                let _p = rustudio_core::bench::scope("gui_text_layout");
                galley = Some(self.gui.text_fit.layout_now(ctx, build(fallback_size, wrapped || scaled, truncate)));
                if fitted.is_some() {
                    fresh_galley = true;
                }
            }
            if !fresh_galley {
                self.gui.no_cache = Some("text deferred");
            }
            let Some((drawn_size, galley)) = self.gui.text_fit.drawn(ctx, r, galley.map(|g| (size, g))) else {
                return (None, false);
            };
            size = drawn_size;
            if fresh_galley && !focused && !has_preedit && !pending {
                let vkey = TextVariantKey {
                    col: key_col,
                    tt: key_tt,
                    tint: key_tint,
                    alpha: key_alpha,
                    ui_scale: key_ui_scale,
                    rect_w: key_rect_w,
                    rect_h: key_rect_h,
                    line_height: line_height.to_bits(),
                    text_size: key_text_size,
                    scaled_max_floor: scaled_max_floor.to_bits(),
                    tsc_bounds: key_tsc,
                    flags: node_flags,
                    ppp: ppp.to_bits(),
                };
                let new_variant = TextSizeVariant {
                    key: vkey,
                    size,
                    has_custom_size,
                    at_end_width,
                    fit_bracket,
                    galley: galley.clone(),
                    stroke_galley: None,
                    grad_galley: None,
                    stroke_grad_galley: None,
                };
                if reuse_content {
                    if let Some(cn) = self.gui.text_fit.nodes.get_mut(&r) {
                        if cn.variants.len() >= TEXT_NODE_MAX_VARIANTS {
                            cn.variants.remove(0);
                        }
                        cn.variants.push(new_variant);
                        matched_variant_idx = Some(cn.variants.len() - 1);
                    }
                } else if let Some(text) = owned_text.as_deref() {
                    if text.len() <= TEXT_CACHE_MAX_LEN {
                        let text_len = text.len();
                        if self.gui.text_fit.node_text_bytes + text_len > TEXT_NODE_BYTES_BUDGET {
                            self.gui.text_fit.nodes.clear();
                            self.gui.text_fit.node_text_bytes = 0;
                        }
                        if let Some(prev) = self.gui.text_fit.nodes.remove(&r) {
                            self.gui.text_fit.node_text_bytes =
                                self.gui.text_fit.node_text_bytes.saturating_sub(prev.text.len());
                        }
                        self.gui.text_fit.node_text_bytes += text_len;
                        matched_variant_idx = Some(0);
                        self.gui.text_fit.nodes.insert(
                            r,
                            CachedTextNode {
                                text: text.to_string(),
                                family,
                                font_weight: font.1,
                                font_italic: font.2,
                                legacy_scale: legacy_scale.to_bits(),
                                max_vis,
                                rich,
                                is_placeholder,
                                runs: runs.clone(),
                                run_fonts: run_fonts.clone(),
                                variants: vec![new_variant],
                            },
                        );
                    }
                }
            }
            (size, has_custom_size, at_end_width, runs, run_fonts, galley)
        };
        let text_ref: &str = owned_text.as_deref().unwrap_or("");
        let gs = galley.size();
        let vis_h = if has_custom_size && (line_height - 1.0).abs() < 1e-4 {
            gs.y
        } else {
            text_rows_height(galley.rows.len(), size, line_height)
        };
        let x = match xa {
            0 => rect.left(),
            1 => rect.right(),
            _ => rect.center().x,
        };
        let y = match ya {
            0 => rect.top(),
            2 => rect.bottom() - vis_h,
            _ => rect.center().y - vis_h * 0.5,
        };
        let char_idx_for_byte = |b: i32| -> usize {
            if b < 1 || is_placeholder {
                return 0;
            }
            let clamped = textbox::clamp_byte_pos(text_ref, (b - 1) as usize);
            text_ref[..clamped].chars().count()
        };
        let caret_local_rect = if focused {
            if is_placeholder || text_ref.is_empty() {
                let cx = 0.0;
                Rect::from_min_max(Pos2::new(cx, 0.0), Pos2::new(cx, size * line_height))
            } else {
                let cc = egui::text::CCursor::new(char_idx_for_byte(tb_cur));
                galley.pos_from_cursor(cc)
            }
        } else {
            Rect::NOTHING
        };
        let mut scroll_x = 0.0f32;
        let mut scroll_y = 0.0f32;
        let mut text_down = *me;
        let mut pushed_tb_clip = false;
        if (is_textbox || focused) && !wrapped && !scaled && rect.width() > 0.0 {
            let view_w = rect.width();
            let content_w = galley.rect.width();
            if focused && !is_placeholder && content_w > view_w {
                let mut sx = self.gui.tb_scroll.get(&r).copied().unwrap_or(0.0);
                let caret_rel_x = (x + caret_local_rect.min.x) - rect.left();
                let margin = 2.0f32.min(view_w * 0.25);
                if caret_rel_x - sx > view_w - margin {
                    sx = caret_rel_x - (view_w - margin);
                } else if caret_rel_x - sx < 0.0 {
                    sx = caret_rel_x;
                }
                let bounds = text_scroll_bounds(
                    x + galley.rect.left() - rect.left(),
                    x + galley.rect.right() - rect.left(),
                    view_w - margin,
                );
                sx = sx.clamp(*bounds.start(), *bounds.end());
                self.gui.tb_scroll.insert(r, sx);
                scroll_x = sx;
            } else {
                self.gui.tb_scroll.remove(&r);
            }
            if me.aff.is_id() && (focused || scroll_x > 0.0 || content_w > view_w || boolp(d, r, "ClipsDescendants", false)) {
                if !pushed_tb_clip {
                    self.clip_stack.push(rect);
                    pushed_tb_clip = true;
                }
                text_down.clip = me.clip.intersect(rect);
            }
        }
        let multi_line = boolp(d, r, "MultiLine", false);
        if (is_textbox || focused) && (multi_line || wrapped) && !scaled && rect.height() > 0.0 {
            let view_h = rect.height();
            let content_h = vis_h.max(galley.rect.height());
            if focused && !is_placeholder && content_h > view_h {
                let mut sy = self.gui.tb_scroll_y.get(&r).copied().unwrap_or(0.0);
                let caret_top = (y + caret_local_rect.min.y) - rect.top();
                let caret_bot = (y + caret_local_rect.max.y) - rect.top();
                if caret_bot - sy > view_h {
                    sy = caret_bot - view_h;
                } else if caret_top - sy < 0.0 {
                    sy = caret_top;
                }
                let top = y - rect.top();
                let bounds = text_scroll_bounds(top, top + content_h, view_h);
                sy = sy.clamp(*bounds.start(), *bounds.end());
                self.gui.tb_scroll_y.insert(r, sy);
                scroll_y = sy;
            } else {
                self.gui.tb_scroll_y.remove(&r);
            }
            if me.aff.is_id() && (focused || scroll_y > 0.0 || content_h > view_h || boolp(d, r, "ClipsDescendants", false)) {
                if !pushed_tb_clip {
                    self.clip_stack.push(rect);
                    pushed_tb_clip = true;
                }
                text_down.clip = me.clip.intersect(rect);
            }
        }
        let pos = Pos2::new(x - scroll_x, y - scroll_y);
        if is_textbox || focused {
            self.gui.tb_layouts.insert(
                r,
                TextBoxLayout {
                    galley: galley.clone(),
                    text_origin: pos,
                    screen_origin: self.screen,
                    aff: me.aff,
                    is_placeholder,
                    text: raw_text_for_tb.unwrap_or_default(),
                },
            );
        }
        // Selection highlight (drawn BEHIND text, Roblox cornflower blue rgb(107, 161, 249)).
        if focused && !is_placeholder && tb_sel >= 1 && tb_cur >= 1 && tb_sel != tb_cur {
            let lo_b = textbox::clamp_byte_pos(text_ref, (tb_cur.min(tb_sel) - 1) as usize);
            let hi_b = textbox::clamp_byte_pos(text_ref, (tb_cur.max(tb_sel) - 1) as usize);
            if lo_b < hi_b {
                let lo_c = text_ref[..lo_b].chars().count();
                let hi_c = text_ref[..hi_b].chars().count();
                let lc_lo = galley.layout_from_cursor(egui::text::CCursor::new(lo_c));
                let lc_hi = galley.layout_from_cursor(egui::text::CCursor::new(hi_c));
                let sel_col = Color32::from_rgba_unmultiplied(
                    107,
                    161,
                    249,
                    (255.0 * me.alpha).round().clamp(0.0, 255.0) as u8,
                );
                for row_idx in lc_lo.row..=lc_hi.row.min(galley.rows.len().saturating_sub(1)) {
                    let row = &galley.rows[row_idx];
                    let x0 = if row_idx == lc_lo.row {
                        row.pos.x + row.x_offset(lc_lo.column)
                    } else {
                        row.rect().left()
                    };
                    let x1 = if row_idx == lc_hi.row {
                        row.pos.x + row.x_offset(lc_hi.column)
                    } else {
                        row.rect().right().max(row.rect().left() + size * 0.35)
                    };
                    if x1 > x0 {
                        let srect = Rect::from_min_max(
                            Pos2::new(pos.x + x0, pos.y + row.min_y()),
                            Pos2::new(pos.x + x1, pos.y + row.max_y()),
                        );
                        self.push(Shape::rect_filled(srect, 0.0, sel_col), &text_down);
                    }
                }
            }
        }
        // UIShadow with Mode = Text (1): drawn behind text strokes and fill.
        if (node.mods & mod_mask::UI_SHADOW) != 0 {
            let shadow_text_alpha = if rich { 1.0 } else { (1.0 - tt).clamp(0.0, 1.0) * alpha.clamp(0.0, 1.0) };
            self.text_shadows(r, box_rect, pos, &galley, &text_down, shadow_text_alpha);
        }
        // Contextual UIStroke, RichText <stroke>, or legacy TextStrokeTransparency.
        // Quantize contextual stroke radius to 0.25 device px so smooth `UIScale` /
        // `Thickness` animations reuse rasterized outline glyphs instead of thrashing
        // CPU stroking and the font atlas.
        let q_step = 4.0 * ppp.max(1.0);
        let quantize_radius = |rad: f32| -> f32 {
            if rad > 0.0 && rad.is_finite() {
                ((rad * q_step).round() / q_step).max(1.0 / q_step)
            } else {
                0.0
            }
        };
        let ui = ui_stroke.and_then(|s| {
            let st = num(d, s, "Transparency", 0.0);
            let raw_th = num(d, s, "Thickness", 1.0)
                * if enum_u32(eff_prop(d, s, "StrokeSizingMode")).unwrap_or(0) == 1 {
                    size.min(100.0 * me.scale)
                } else {
                    me.scale
                };
            let th = quantize_radius(raw_th);
            (th > 0.0 && st < 1.0).then_some((s, th, st))
        });
        let has_rich_stroke = rich
            && runs.iter().any(|run| {
                run.stroke_color.is_some()
                    || run.stroke_thickness.is_some_and(|t| t > 0.0)
                    || run.stroke_joins.is_some()
            });
        if ui.is_some() || has_rich_stroke {
            let (base_sc, base_th, base_st, base_join, stroke_grad) = if let Some((s, th, st)) = ui {
                let j = match StrokeJoin::from_enum(enum_u32(eff_prop(d, s, "LineJoinMode")).unwrap_or(0)) {
                    StrokeJoin::Round => OutlineJoin::Round,
                    StrokeJoin::Bevel => OutlineJoin::Bevel,
                    StrokeJoin::Miter => OutlineJoin::Miter,
                };
                let sc = color(d, s, "Color", [0.0, 0.0, 0.0]);
                (sc, th, st, j, child_of_class(d, s, "UIGradient"))
            } else {
                ([0.0, 0.0, 0.0], 0.0, 1.0, OutlineJoin::Round, None)
            };
            let uniform_plain_stroke = !rich && !has_rich_stroke;
            let plain_stroke_color = rgba(
                [base_sc[0] * tint[0], base_sc[1] * tint[1], base_sc[2] * tint[2]],
                (1.0 - base_st).clamp(0.0, 1.0) * alpha,
            );
            let stroke_key = [base_th.to_bits(), base_join as u32];
            let stroke_grad_key = [
                base_th.to_bits(),
                base_join as u32,
                base_sc[0].to_bits(),
                base_sc[1].to_bits(),
                base_sc[2].to_bits(),
                base_st.to_bits(),
            ];
            let prior_cached_stroke = cached_stroke_galley.take();
            let mut stroke_fresh = false;
            let ring_opt = if uniform_plain_stroke && base_th > 0.0 && base_st < 1.0 {
                if let Some((sk, sg)) = prior_cached_stroke.as_ref().filter(|(sk, _)| *sk == stroke_key) {
                    let _ = sk;
                    stroke_fresh = true;
                    let _ = self.gui.text_fit.drawn_stroke(ctx, r, Some(sg.clone()));
                    Some(sg.clone())
                } else {
                    let _p = rustudio_core::bench::scope("gui_text_stroke_layout");
                    let mut job = LayoutJob::default();
                    job.wrap = galley.job.wrap.clone();
                    job.halign = galley.job.halign;
                    job.keep_trailing_whitespace = galley.job.keep_trailing_whitespace;
                    job.round_output_to_gui = galley.job.round_output_to_gui;
                    for (run, (fam, em, real_italic, has_bold)) in runs.iter().zip(run_fonts.iter()) {
                        let rs = safe_font_size(size);
                        let mut f = TextFormat::simple(FontId::new(safe_font_size(rs * *em), fam.clone()), Color32::WHITE);
                        f.studio_text_size = Some(rs);
                        f.studio_advance = Some(text_advance());
                        f.line_height = Some(rs * line_height);
                        f.italics = run.italic && !*real_italic;
                        f.outline = Some(GlyphOutline { radius: base_th, join: base_join });
                        if (run.bold || run.weight.is_some_and(|w| w >= 600)) && !*has_bold {
                            f.extra_letter_spacing = rs * 0.04;
                        }
                        job.append(&run.text, 0.0, f);
                    }
                    // Newly mounted ScreenGui strokes must lay out immediately (just like fill
                    // text) so they never flash missing on frame 1; existing strokes hold over
                    // their previous outline galley when the per-frame budget is exhausted.
                    let laid = if self.screen.is_some() && !self.gui.text_fit.has_drawn_stroke(ctx, r) {
                        Some(self.gui.text_fit.layout_now(ctx, job))
                    } else {
                        self.gui.text_fit.layout(ctx, job)
                    };
                    if let Some(g) = laid {
                        stroke_fresh = true;
                        if let Some(vi) = matched_variant_idx {
                            if let Some(v) = self.gui.text_fit.nodes.get_mut(&r).and_then(|cn| cn.variants.get_mut(vi)) {
                                v.stroke_galley = Some((stroke_key, g.clone()));
                            }
                        }
                        self.gui.text_fit.drawn_stroke(ctx, r, Some(g))
                    } else {
                        prior_cached_stroke
                            .map(|(_, g)| g)
                            .filter(|g| g.pixels_per_point == ppp)
                            .or_else(|| self.gui.text_fit.drawn_stroke(ctx, r, None))
                    }
                }
            } else {
                let _p = rustudio_core::bench::scope("gui_text_stroke_layout");
                let mut job = LayoutJob::default();
                job.wrap = galley.job.wrap.clone();
                job.halign = galley.job.halign;
                job.keep_trailing_whitespace = galley.job.keep_trailing_whitespace;
                job.round_output_to_gui = galley.job.round_output_to_gui;
                for (run, (fam, em, real_italic, has_bold)) in runs.iter().zip(run_fonts.iter()) {
                    let mut rs = run.size.map(|s| s * ui_scale * legacy_scale).unwrap_or(size);
                    if run.smallcaps {
                        rs *= 0.78;
                    }
                    let rs = safe_font_size(rs);
                    let r_sc = run.stroke_color.unwrap_or(base_sc);
                    let r_sc = [r_sc[0] * tint[0], r_sc[1] * tint[1], r_sc[2] * tint[2]];
                    let has_tag = run.stroke_color.is_some()
                        || run.stroke_thickness.is_some()
                        || run.stroke_joins.is_some();
                    let r_th = quantize_radius(
                        run.stroke_thickness
                            .map(|t| t * me.scale)
                            .unwrap_or(if has_tag { 1.0 * me.scale } else { base_th }),
                    );
                    let r_join = run
                        .stroke_joins
                        .map(|j| match StrokeJoin::from_enum(j) {
                            StrokeJoin::Round => OutlineJoin::Round,
                            StrokeJoin::Bevel => OutlineJoin::Bevel,
                            StrokeJoin::Miter => OutlineJoin::Miter,
                        })
                        .unwrap_or(base_join);
                    let a = if run.transparency.is_some_and(|t| t >= 1.0) {
                        0.0
                    } else {
                        let st = run.stroke_transparency.unwrap_or(if has_tag { 0.0 } else { base_st });
                        (1.0 - st).clamp(0.0, 1.0)
                    };
                    let (color, outline) = if r_th > 0.0 && a > 0.0 {
                        let c = if uniform_plain_stroke { Color32::WHITE } else { rgba(r_sc, a * alpha) };
                        (c, Some(GlyphOutline { radius: r_th, join: r_join }))
                    } else {
                        (Color32::TRANSPARENT, None)
                    };
                    let mut f = TextFormat::simple(FontId::new(safe_font_size(rs * *em), fam.clone()), color);
                    f.studio_text_size = Some(rs);
                    f.studio_advance = Some(text_advance());
                    f.line_height = Some(rs * line_height);
                    f.italics = run.italic && !*real_italic;
                    f.outline = outline;
                    if (run.bold || run.weight.is_some_and(|w| w >= 600)) && !*has_bold {
                        f.extra_letter_spacing = rs * 0.04;
                    }
                    job.append(&run.text, 0.0, f);
                }
                let laid = if self.screen.is_some() && !self.gui.text_fit.has_drawn_stroke(ctx, r) {
                    Some(self.gui.text_fit.layout_now(ctx, job))
                } else {
                    self.gui.text_fit.layout(ctx, job)
                };
                if let Some(g) = laid {
                    stroke_fresh = true;
                    self.gui.text_fit.drawn_stroke(ctx, r, Some(g))
                } else {
                    self.gui.text_fit.drawn_stroke(ctx, r, None)
                }
            };
            if !stroke_fresh {
                self.gui.no_cache = Some("text deferred");
            }
            if let Some(ring) = ring_opt {
                if let Some(g) = stroke_grad {
                    let gl = Grad::new(d, g, box_rect);
                    let base_t = uniform_plain_stroke.then_some(plain_stroke_color);
                    let ring = if let Some((_, _, sg)) = cached_stroke_grad_galley
                        .as_ref()
                        .filter(|(sk, gk, _)| stroke_fresh && *sk == stroke_grad_key && gl.galley_key_matches(gk, pos, base_t))
                    {
                        sg.clone()
                    } else {
                        let colored = recolor_galley_grad(&ring, pos, &gl, base_t);
                        if stroke_fresh {
                            if let Some(vi) = matched_variant_idx {
                                if let Some(v) = self.gui.text_fit.nodes.get_mut(&r).and_then(|cn| cn.variants.get_mut(vi)) {
                                    v.stroke_grad_galley = Some((stroke_grad_key, gl.galley_key(pos, base_t), colored.clone()));
                                }
                            }
                        }
                        colored
                    };
                    self.push(Shape::Text(TextShape::new(pos, ring, Color32::TRANSPARENT)), &text_down);
                } else if uniform_plain_stroke {
                    let mut ts = TextShape::new(pos, ring, Color32::TRANSPARENT);
                    ts.override_text_color = Some(plain_stroke_color);
                    self.push(Shape::Text(ts), &text_down);
                } else {
                    self.push(Shape::Text(TextShape::new(pos, ring, Color32::TRANSPARENT)), &text_down);
                }
            }
        } else if tt < 1.0 && num(d, r, "TextStrokeTransparency", 1.0) < 1.0 {
            let stroke_t = num(d, r, "TextStrokeTransparency", 1.0);
            let sc = color(d, r, "TextStrokeColor3", [0.0, 0.0, 0.0]);
            // Legacy TextStroke renders 4 diagonal 1px passes behind the text
            // and scales with TextTransparency (hidden when TextTransparency >= 1).
            let c = rgba(
                [sc[0] * tint[0], sc[1] * tint[1], sc[2] * tint[2]],
                (1.0 - stroke_t).clamp(0.0, 1.0) * (1.0 - tt).clamp(0.0, 1.0) * me.alpha,
            );
            let skip_transparent = rich
                && runs
                    .iter()
                    .any(|r| r.transparency.is_some_and(|t| t >= 1.0) || r.stroke_transparency.is_some_and(|t| t >= 1.0));
            let has_color_glyphs = galley
                .rows
                .iter()
                .any(|pr| !pr.row.visuals.color_glyph_vertex_starts.is_empty());
            let tinted = if skip_transparent || has_color_glyphs {
                Some(recolor_galley(&galley, pos, Some(Color32::TRANSPARENT), |_, orig| {
                    if skip_transparent && orig.a() == 0 { Color32::TRANSPARENT } else { c }
                }))
            } else {
                None
            };
            const OFFSETS: [(f32, f32); 4] = [(-1.0, -1.0), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)];
            for (dx, dy) in OFFSETS {
                let at = pos + egui::vec2(dx, dy);
                let ts = match &tinted {
                    Some(g) => TextShape::new(at, g.clone(), c),
                    None => {
                        let mut ts = TextShape::new(at, galley.clone(), c);
                        ts.override_text_color = Some(c);
                        ts
                    }
                };
                self.push(Shape::Text(ts), &text_down);
            }
        }
        if let Some(gl) = &fill_grad {
            let base_t = (!rich).then_some(fill_color);
            let fill = if let Some((_, gg)) = cached_grad_galley
                .as_ref()
                .filter(|(gk, _)| gl.galley_key_matches(gk, pos, base_t))
            {
                gg.clone()
            } else {
                let colored = recolor_galley_grad(&galley, pos, gl, base_t);
                if let Some(vi) = matched_variant_idx {
                    if let Some(v) = self.gui.text_fit.nodes.get_mut(&r).and_then(|cn| cn.variants.get_mut(vi)) {
                        v.grad_galley = Some((gl.galley_key(pos, base_t), colored.clone()));
                    }
                }
                colored
            };
            self.push(Shape::Text(TextShape::new(pos, fill, fill_color)), &text_down);
        } else if !rich {
            let has_color_glyphs = galley
                .rows
                .iter()
                .any(|pr| !pr.row.visuals.color_glyph_vertex_starts.is_empty());
            if has_color_glyphs {
                let fill = recolor_galley(&galley, pos, None, |_, _| fill_color);
                self.push(Shape::Text(TextShape::new(pos, fill, fill_color)), &text_down);
            } else {
                let mut ts = TextShape::new(pos, galley.clone(), fill_color);
                ts.override_text_color = Some(fill_color);
                self.push(Shape::Text(ts), &text_down);
            }
        } else {
            self.push(Shape::Text(TextShape::new(pos, galley.clone(), fill_color)), &text_down);
        }
        // One physical pixel wide, in the TextBox's text colour.
        if blink_on {
            let ppp = self.ctx.pixels_per_point().max(1.0);
            let caret_w = 1.0 / ppp;
            let cx = ((pos.x + caret_local_rect.min.x) * ppp).round() / ppp;
            let (cy0, cy1) = if caret_local_rect.height() > 1.0 {
                (pos.y + caret_local_rect.min.y, pos.y + caret_local_rect.max.y)
            } else {
                (pos.y, pos.y + size * line_height)
            };
            let caret_rect = Rect::from_min_max(Pos2::new(cx, cy0), Pos2::new(cx + caret_w, cy1));
            self.push(
                Shape::rect_filled(caret_rect, 0.0, rgba(text_col, (1.0 - tt) * me.alpha)),
                &text_down,
            );
        }
        if pushed_tb_clip {
            self.clip_stack.pop();
        }
        let full_w = text_bound(at_end_width.unwrap_or(galley.rect.width()));
        // (TextFits compares the text as laid out; TextBounds reads it rounded up)
        let raw_h = if has_custom_size && (line_height - 1.0).abs() < 1e-4 {
            galley.rect.height()
        } else {
            text_rows_height(galley.rows.len(), size, line_height)
        };
        let full_h = text_bound(raw_h);
        let fits = full_w <= rect.width() + 0.5 && raw_h <= rect.height() + 0.5;
        let (tb_w, tb_h) = if wrapped && !scaled && galley.rows.len() > 1 && raw_h > rect.height() + 0.5 && !(rich && trunc_mode == 0) {
            // Studio's TextBounds on overflowing wrapped text measures only the
            // rows that fit vertically inside the box while TextFits is false;
            // its width spans every line, the ones below the box too, unless
            // the text is truncated (then only what shows). Rich text keeps
            // every line when not truncated. (A Roblox 0.747 client: a (0.5, 0)
            // "Hi there" label 5.5 px wide and 25 tall, one glyph a line below
            // an empty first line, reads 11 x 20; RUR fixtures/
            // layout-autotext-matrix.luau, the rule the Anime-Vanguards
            // r-interface project measured, native/src/engine/text/layout.rs.)
            let mut fit_rows = 0usize;
            for k in 1..=galley.rows.len() {
                if text_rows_height(k, size, line_height) <= rect.height() + 0.5 {
                    fit_rows = k;
                } else {
                    break;
                }
            }
            if fit_rows > 0 {
                let vis_w = if trunc_mode == 0 {
                    full_w
                } else {
                    text_bound(galley.rows[..fit_rows].iter().map(|pr| pr.rect().width()).fold(0.0f32, f32::max))
                };
                (vis_w, text_bound(text_rows_height(fit_rows, size, line_height)))
            } else {
                (full_w, full_h)
            }
        } else {
            (full_w, full_h)
        };
        // (drawn in a stand-in font: a TextBounds read measures the face, as
        // it would before the walk drew it, `gui::text_bounds_now`)
        (if pending { None } else { Some([tb_w, tb_h]) }, fits)
    }

    /// A ViewportFrame: the renderer draws its parts (vf_render.rs, through
    /// the world's own scene and part shader) into a texture, composited
    /// here as one image tinted by ImageColor3 / ImageTransparency. The
    /// walk only records the render size; the camera and lighting are read
    /// each frame (`Gui::vf_requests`), so a moving camera or part doesn't
    /// walk the GUI again.
    ///
    /// Studio 0.747 (checks/viewport-frame-render/studio): the background is
    /// part of the image (the parts replace it; BackgroundTransparency is
    /// its alpha), ImageColor3 tints and ImageTransparency fades the whole
    /// image; a ViewportFrame in a SurfaceGui / BillboardGui under
    /// Workspace draws nothing at all (one in PlayerGui / StarterGui with
    /// an Adornee does).
    fn viewport_frame(
        &mut self,
        r: Ref,
        rect: Rect,
        me: &Down,
        corner: Option<[f32; 4]>,
        gradient: Option<Ref>,
    ) {
        let d = self.input.doc;
        if d.workspace().is_some_and(|w| d.is_ancestor(w, r)) {
            return;
        }
        let it = num(d, r, "ImageTransparency", 0.0);
        let ic = color(d, r, "ImageColor3", [1.0, 1.0, 1.0]);
        let corner_arr = corner.unwrap_or([0.0; 4]);
        let has_corner = corner_arr.iter().any(|&rad| rad >= 0.5);
        let feather = 1.0 / self.ctx.pixels_per_point().max(1e-3);
        let grad = gradient.map(|g| Grad::new(d, g, rect));
        // Every frame renders, from its camera or else its own CameraCFrame
        // (gui.rs `vf_camera`); one holding nothing is its background alone,
        // drawn here without a render target.
        if d.dom.get_by_ref(r).is_none_or(|i| i.children().is_empty()) {
            let bt = num(d, r, "BackgroundTransparency", 0.0);
            let bg = color(d, r, "BackgroundColor3", [1.0, 1.0, 1.0]);
            if bt < 1.0 {
                let base_c = std::array::from_fn::<f32, 3, _>(|k| bg[k] * ic[k] * me.tint[k]);
                let alpha = (1.0 - bt) * (1.0 - it) * me.alpha;
                let paint = |p: Pos2| match &grad {
                    Some(g) => {
                        let (gc, gt) = g.at(p);
                        rgba([base_c[0] * gc[0], base_c[1] * gc[1], base_c[2] * gc[2]], alpha * (1.0 - gt))
                    }
                    None => rgba(base_c, alpha),
                };
                let m = if has_corner {
                    let shape = fill_rounded_aa_mesh_radii(
                        rect,
                        corner_arr,
                        feather,
                        None,
                        egui::TextureId::default(),
                        &|p| if grad.is_some() { Color32::WHITE } else { paint(p) },
                        grad.is_some(),
                    );
                    match &grad {
                        Some(g) => g.mesh(shape, &paint),
                        None => shape,
                    }
                } else {
                    let shape = quad_mesh(
                        rect,
                        Rect::from_min_max(egui::epaint::WHITE_UV, egui::epaint::WHITE_UV),
                        egui::TextureId::default(),
                        &|p| if grad.is_some() { Color32::WHITE } else { paint(p) },
                        1,
                    );
                    match &grad {
                        Some(g) => g.mesh(shape, &paint),
                        None => shape,
                    }
                };
                self.push(Shape::Mesh(m.into()), me);
            }
            return;
        }
        let size = [(rect.width() * self.ctx.pixels_per_point()).ceil().clamp(1.0, 4096.0) as u32,
                    (rect.height() * self.ctx.pixels_per_point()).ceil().clamp(1.0, 4096.0) as u32];
        self.gui.walk_vfs.push(r);
        self.gui.vf_live.insert(r);
        self.gui.vf_size.insert(r, size);
        let prev = self.gui.vf_tex.get(&r).copied();
        let exact = prev.filter(|t| t.1 == size).map(|t| t.0);
        self.gui.vf_walked.insert(r, exact);
        let Some((id, _)) = prev else {
            // (not drawn yet: walked again once rendered)
            self.gui.no_cache = Some("viewport frame target");
            return;
        };
        if exact.is_some() {
            self.gui.walk_vf_meta.push((r, size, id));
        } else {
            // Size changed this frame: keep displaying the previous texture
            // stretched to `rect` instead of blanking for a frame, and re-walk
            // once the new-size target is rendered.
            self.gui.no_cache = Some("viewport frame target");
        }
        let uv = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
        let base_c = std::array::from_fn::<f32, 3, _>(|k| ic[k] * me.tint[k]);
        let alpha = (1.0 - it) * me.alpha;
        let paint = |p: Pos2| match &grad {
            Some(g) => {
                let (gc, gt) = g.at(p);
                rgba([base_c[0] * gc[0], base_c[1] * gc[1], base_c[2] * gc[2]], alpha * (1.0 - gt))
            }
            None => rgba(base_c, alpha),
        };
        let shape = if has_corner {
            rounded_quad_mesh_radii(
                rect,
                uv,
                id,
                &|p| if grad.is_some() { Color32::WHITE } else { paint(p) },
                corner_arr,
                feather,
            )
        } else {
            quad_mesh(rect, uv, id, &|p| if grad.is_some() { Color32::WHITE } else { paint(p) }, 1)
        };
        let m = match &grad {
            Some(g) => g.mesh(shape, &paint),
            None => shape,
        };
        let mut inside = *me;
        if me.clip != Rect::EVERYTHING && !me.clip.contains_rect(rect) {
            self.note_exact_origin();
        }
        inside.clip = me.clip.intersect(rect);
        self.push(Shape::Mesh(m.into()), &inside);
    }
}

/// Resolves the `(family_uri, weight, italic)` font spec for a RichText `Run`
/// given the text object's base font, applying `<font face/family/weight>`,
/// `<b>`, and `<i>`.
fn resolve_run_font(base: &(String, u32, bool), run: &Run) -> (String, u32, bool) {
    let (mut fam, mut weight, mut italic) = if let Some(face) = &run.font_face {
        let trimmed = face.trim();
        if trimmed.contains("://") || trimmed.ends_with(".json") {
            (crate::font_enum::drawn_family(trimmed), base.1, base.2)
        } else {
            legacy_font(trimmed)
        }
    } else {
        base.clone()
    };
    if let Some(w) = run.weight {
        weight = w;
    } else if run.bold && weight < 600 {
        weight = 700;
    }
    if run.italic {
        italic = true;
    }
    if fam.is_empty() {
        fam = base.0.clone();
    }
    (fam, weight, italic)
}

/// UIFlexItem (grow, shrink) ratios:
/// None (0) -> (0, 0), Grow (1) -> (1, 0), Shrink (2) -> (0, 1),
/// Fill (3) -> (1, 1), Custom (4) -> (GrowRatio, ShrinkRatio).
fn flex_ratios(d: &Document, f: Ref) -> (f32, f32) {
    match enum_u32(eff_prop(d, f, "FlexMode")).unwrap_or(0) {
        1 => (1.0, 0.0),
        2 => (0.0, 1.0),
        3 => (1.0, 1.0),
        4 => (
            num(d, f, "GrowRatio", 0.0).max(0.0),
            num(d, f, "ShrinkRatio", 0.0).max(0.0),
        ),
        _ => (0.0, 0.0),
    }
}

/// The whole device px TextTruncate's ellipsis advances by after text laid
/// out in `format`, whose ellipsis alone lays out `dots` logical px wide: its
/// hinted advance (`gui::hinted_ellipsis_px`), else that width rounded.
pub(super) fn ellipsis_px(format: &egui::TextFormat, dots: f32, ppp: f32) -> f32 {
    format
        .studio_text_size
        .and_then(|ts| crate::gui::hinted_ellipsis_px(&format.font_id.family, ts, ppp))
        .unwrap_or_else(|| (dots * ppp).round())
}

/// TextTruncate AtEnd on an unwrapped plain line laid out whole as `whole`
/// (one row) in a box `box_width` logical px wide, beside an ellipsis that
/// advances `ellipsis` device px (`ellipsis_px`): None when the line fits the
/// whole device px the box holds (`floor(box px)`, as Roblox's plain text) or
/// the box is narrower than the ellipsis; else what it keeps (`at_end_keep`)
/// and the width shown: the kept text to its whole-px pen, then the ellipsis
/// as a pen of its own. The walk draws that cut (`Walk::at_end_galley`) and a
/// TextBounds read before drawing measures it (`gui::text_bounds_now`).
pub(super) fn at_end_cut(whole: &egui::Galley, ellipsis: f32, box_width: f32, ppp: f32) -> Option<AtEndCut> {
    let row = whole.rows.first()?;
    let limit = (box_width.max(0.0) * ppp).floor();
    // Whole-px pen positions (kerning included), so the kept text is as wide
    // as it is laid out alone ("Ab" in "Ab…").
    let x0 = row.glyphs.first().map_or(0.0, |g| g.pos.x);
    let pen = |g: &egui::epaint::text::Glyph| ((g.pos.x - x0 + g.advance_width) * ppp).round();
    let mut last = 0.0;
    let advances: Vec<f32> = row
        .glyphs
        .iter()
        .map(|g| {
            let p = pen(g);
            let a = p - last;
            last = p;
            a
        })
        .collect();
    let ellipsis = ellipsis.round();
    if last <= limit || limit < ellipsis {
        return None;
    }
    let spaces: Vec<bool> = row.glyphs.iter().map(|g| matches!(g.chr, ' ' | '\t' | '\u{3000}')).collect();
    let keep = at_end_keep(&advances, &spaces, limit, ellipsis);
    let exact = keep.checked_sub(1).map_or(0.0, |i| (row.glyphs[i].pos.x - x0 + row.glyphs[i].advance_width) * ppp);
    // (the kept text's own TextBounds: its pen rounded up to a whole px)
    let kept = (exact - 1e-3).ceil().max(0.0);
    Some(AtEndCut { keep, lead: (kept - exact) / ppp, width: (kept + ellipsis) / ppp })
}

/// What `at_end_cut` keeps of a line: `keep` characters, then the ellipsis
/// `lead` logical px after where they end (at their whole-px pen), `width`
/// logical px in all.
pub(super) struct AtEndCut {
    pub keep: usize,
    pub lead: f32,
    pub width: f32,
}

/// How many characters TextTruncate AtEnd keeps of an unwrapped line of
/// whole-px `advances` wider than `limit` device px, beside an ellipsis
/// `ellipsis` px wide. Measured by RUR on a Roblox 0.747 client
/// (native/src/engine/text/layout.rs, layout-probe-truncate4/-truncate5:
/// 1527/1536 values): the longest prefix of whole words that fits beside the
/// ellipsis, else the first word's longest character prefix; and the cut goes
/// inside the next word when the part of it that fits is wider than everything
/// kept before it ("A somewhat longer" at 54 px is "A so…", "so" 19 > "A " 15).
fn at_end_keep(advances: &[f32], spaces: &[bool], limit: f32, ellipsis: f32) -> usize {
    const EPS: f32 = 1e-3;
    let n = advances.len();
    let available = limit - ellipsis;
    let (mut width, mut word_end, mut first_word_end) = (0.0f32, 0usize, 0usize);
    for i in 0..n {
        width += advances[i];
        if spaces[i] {
            continue;
        }
        if i + 1 == n || spaces[i + 1] {
            if first_word_end == 0 {
                first_word_end = i + 1;
            }
            if width <= available + EPS {
                word_end = i + 1;
            }
        }
        if width > available + EPS && first_word_end > 0 {
            break;
        }
    }
    // The longest prefix of the first `count` characters that fits beside the ellipsis.
    let prefix = |count: usize| -> usize {
        let count = count.min(n);
        let mut widths = Vec::with_capacity(count);
        let mut w = 0.0f32;
        for a in &advances[..count] {
            w += a;
            widths.push(w);
        }
        (1..=count)
            .rev()
            .find(|&k| widths[k - 1] <= available + EPS && (k == count || widths[k] > ellipsis + EPS))
            .unwrap_or(0)
    };
    let mut keep = word_end;
    if keep > 0 {
        let cut = prefix(n);
        if cut > keep {
            let mut boundary = cut;
            while boundary > 0 && !spaces[boundary - 1] {
                boundary -= 1;
            }
            if boundary >= keep {
                let before: f32 = advances[..boundary].iter().sum();
                let part: f32 = advances[boundary..cut].iter().sum();
                if part > before + EPS {
                    keep = cut;
                }
            }
        }
    }
    if keep == 0 {
        keep = prefix(first_word_end.max(1));
    }
    keep
}

/// A line of a UIListLayout: which of the (sorted) items it holds, and
/// their extent along the fill axis (gaps included) and across it (the
/// largest).
pub(super) struct ListLine {
    pub items: std::ops::Range<usize>,
    pub along: f32,
    pub across: f32,
}

/// The lines of a UIListLayout over `sizes` (the items in layout order):
/// one, unless it `wraps` and they overflow `room` along the fill axis —
/// then each line takes the items that fit, at least one (UIListLayout.Wraps).
pub(super) fn list_lines(sizes: &[egui::Vec2], vertical: bool, wraps: bool, room: f32, gap: f32) -> Vec<ListLine> {
    let along = |s: &egui::Vec2| if vertical { s.y } else { s.x };
    let across = |s: &egui::Vec2| if vertical { s.x } else { s.y };
    let mut lines = Vec::new();
    let mut start = 0;
    let (mut a, mut c) = (0.0f32, 0.0f32);
    for (i, s) in sizes.iter().enumerate() {
        let add = along(s) + if i > start { gap } else { 0.0 };
        if wraps && i > start && a + add > room + 1e-3 {
            lines.push(ListLine { items: start..i, along: a, across: c });
            start = i;
            a = along(s);
            c = across(s);
        } else {
            a += add;
            c = c.max(across(s));
        }
    }
    if !sizes.is_empty() {
        lines.push(ListLine { items: start..sizes.len(), along: a, across: c });
    }
    lines
}

#[cfg(test)]
mod tests {
    #[test]
    fn textbox_scroll_reaches_both_ends_for_every_alignment() {
        let view = 50.0;
        let content = 130.0;
        for start in [0.0, -40.0, -80.0] {
            let end = start + content;
            let bounds = super::text_scroll_bounds(start, end, view);
            assert_eq!(start - bounds.start(), 0.0);
            assert_eq!(end - bounds.end(), view);
        }
    }

    #[test]
    fn font_sizes_are_valid_after_scaling() {
        for size in [0.0, f32::NAN, f32::INFINITY, f32::from_bits(1)] {
            assert_eq!(safe_font_size(size), mech::GUI_MIN_FONT_SIZE);
        }
        assert_eq!(safe_font_size(14.0), 14.0);
        assert_eq!(safe_font_size(device_text_size(f32::NAN, 1.0, 1.5)), mech::GUI_MIN_FONT_SIZE);
    }

    /// AtEnd keeps whole words beside the ellipsis, and cuts inside the next
    /// word only when the part that fits is wider than what is kept before
    /// it (RUR's measured examples: "A so…" since "so" is wider than "A ",
    /// "W…" while "so" is narrower than "W ").
    #[test]
    fn at_end_keeps_words_and_cuts_a_wider_part() {
        let text = |s: &str, adv: &[f32]| (adv.to_vec(), s.chars().map(|c| c == ' ').collect::<Vec<_>>());
        // "A somewhat": A 10, space 5, s 9, o 10, m 12 ...; ellipsis 16, box 54
        let (a, s) = text("A somewhat", &[10.0, 5.0, 9.0, 10.0, 12.0, 10.0, 9.0, 10.0, 8.0, 6.0]);
        assert_eq!(at_end_keep(&a, &s, 54.0, 16.0), 4);
        // "W somewhat": W 20, space 5: "so" (19) is narrower than "W " (25)
        let (a, s) = text("W somewhat", &[20.0, 5.0, 9.0, 10.0, 12.0, 10.0, 9.0, 10.0, 8.0, 6.0]);
        assert_eq!(at_end_keep(&a, &s, 64.0, 16.0), 1);
        // one long word: its longest character prefix beside the ellipsis
        let (a, s) = text("Supercal", &[10.0; 8]);
        assert_eq!(at_end_keep(&a, &s, 45.0, 10.0), 3);
    }

    use super::*;

    /// A GlyphOutline glyph is the glyph's outline stroked `radius` to each
    /// side: `radius` bigger all round, laid out at the same place.
    #[test]
    fn outlined_glyphs_are_the_glyph_grown_by_the_radius() {
        let ctx = egui::Context::default();
        let mut output = ctx.run_ui(egui::RawInput::default(), |_| {
            let job = |outline| {
                let mut job = LayoutJob::simple_singleline("Ao".into(), FontId::proportional(40.0), egui::Color32::WHITE);
                job.sections[0].format.outline = outline;
                job
            };
            let plain = ctx.fonts_mut(|f| f.layout_job(job(None)));
            let ring = ctx.fonts_mut(|f| f.layout_job(job(Some(GlyphOutline { radius: 3.0, join: OutlineJoin::Round }))));
            assert_eq!(plain.size(), ring.size(), "laid out alike");
            for (p, r) in plain.rows[0].row.glyphs.iter().zip(&ring.rows[0].row.glyphs) {
                assert_eq!(p.pos, r.pos);
                let grow = r.uv_rect.size - p.uv_rect.size;
                assert!((grow.x - 6.0).abs() <= 1.5 && (grow.y - 6.0).abs() <= 1.5, "{:?} grew {grow:?}", p.chr);
                let shift = r.uv_rect.offset - p.uv_rect.offset;
                assert!((shift.x + 3.0).abs() <= 1.0 && (shift.y + 3.0).abs() <= 1.0, "{:?} moved {shift:?}", p.chr);
            }
        });
        output.textures_delta.clear();
    }

    #[test]
    fn text_fit_matches_wrapped_probes() {
        let ctx = egui::Context::default();
        let mut output = ctx.run_ui(egui::RawInput::default(), |_| {
            let mut cache = TextFitCache::default();
            for text in ["Temple Guardian", "longwordwithoutbreaks", "é W", "title\nsecond line", "Lv. 100", "jjjj W"] {
                for width in [6.0, 39.4, 70.3, 70.8, 198.0] {
                    for height in [3.5, 11.3, 31.7, 49.0] {
                        for max in [20.0f32, 100.0] {
                            let build = |size: f32, wrap: bool| {
                                let mut job = LayoutJob::simple(
                                    text.into(), FontId::proportional(size), egui::Color32::WHITE,
                                    if wrap { width } else { f32::INFINITY },
                                );
                                job.sections[0].format.line_height = Some(size);
                                job.round_output_to_gui = false;
                                job
                            };
                            let mut lo = 1i32;
                            let mut hi = (max.floor().max(1.0) as i32) + 1;
                            while lo + 1 < hi {
                                let mid = (lo + hi) / 2;
                                let g = ctx.fonts_mut(|fonts| fonts.layout_job(build(mid as f32, true)));
                                let actual = g.size();
                                if !has_mid_word_break(&g) && actual.x <= wrap_width(width, false, 1.0) && actual.y <= height + 0.5 {
                                    lo = mid;
                                } else {
                                    hi = mid;
                                }
                            }
                            let fitted = cache.size(&ctx, egui::vec2(width, height), max, single_line_ascii(text), 1.0, false, build).map(|(s, _)| s);
                            assert_eq!(fitted, Some(lo as f32), "{text:?} {width}×{height} max {max}");
                        }
                    }
                }
            }
        });
        output.textures_delta.clear();
    }

    #[test]
    fn text_scaled_does_not_split_single_word_mid_word() {
        let ctx = egui::Context::default();
        let mut output = ctx.run_ui(egui::RawInput::default(), |_| {
            let mut cache = TextFitCache::default();
            for word in ["Random", "Spectate"] {
                let width = 70.0;
                let height = 180.0;
                let build = |size: f32, wrap: bool| {
                    let mut job = LayoutJob::simple(
                        word.into(), FontId::proportional(size), egui::Color32::WHITE,
                        if wrap { width } else { f32::INFINITY },
                    );
                    job.sections[0].format.line_height = Some(size);
                    job.round_output_to_gui = false;
                    job
                };
                let fitted = cache.size(&ctx, egui::vec2(width, height), 100.0, true, 1.0, false, build).unwrap().0;
                let g = ctx.fonts_mut(|fonts| fonts.layout_job(build(fitted, true)));
                assert_eq!(g.rows.len(), 1, "{word} at size {fitted} wrapped into {} rows", g.rows.len());
                assert!(!has_mid_word_break(&g), "{word} broke mid-word");
            }
        });
        output.textures_delta.clear();
    }

    #[test]
    fn text_scaled_single_line_is_not_shrunk_by_line_height() {
        let ctx = egui::Context::default();
        let mut output = ctx.run_ui(egui::RawInput::default(), |_| {
            let mut cache = TextFitCache::default();
            let width = 360.0;
            let height = 45.0;
            let line_height = 3.0;
            let build = |size: f32, wrap: bool| {
                let mut job = LayoutJob::simple(
                    "<0> Player, Level: 2".into(),
                    FontId::proportional(size),
                    egui::Color32::WHITE,
                    if wrap { width } else { f32::INFINITY },
                );
                job.sections[0].format.line_height = Some(size * line_height);
                job.round_output_to_gui = false;
                job
            };
            let fitted_lh3 = cache
                .size(&ctx, egui::vec2(width, height), 100.0, true, line_height, false, build)
                .unwrap()
                .0;
            let build_lh1 = |size: f32, wrap: bool| {
                let mut job = LayoutJob::simple(
                    "<0> Player, Level: 2".into(),
                    FontId::proportional(size),
                    egui::Color32::WHITE,
                    if wrap { width } else { f32::INFINITY },
                );
                job.sections[0].format.line_height = Some(size);
                job.round_output_to_gui = false;
                job
            };
            let fitted_lh1 = cache
                .size(&ctx, egui::vec2(width, height), 100.0, true, 1.0, false, build_lh1)
                .unwrap()
                .0;
            assert_eq!(
                fitted_lh3, fitted_lh1,
                "single-line TextScaled with LineHeight=3 must match LineHeight=1 (got {fitted_lh3} vs {fitted_lh1})"
            );
            assert!(fitted_lh3 >= 24.0, "expected full-box size, got {fitted_lh3}");
        });
        output.textures_delta.clear();
    }

    #[test]
    fn measure_only_probes_lay_out_like_painted_text() {
        let ctx = egui::Context::default();
        ctx.run_ui(egui::RawInput::default(), |_| {}).textures_delta.clear();
        let new = |measure: bool| {
            let mut f = ctx.fonts(|f| Fonts::new(f.options().clone(), probe_font_definitions(f.definitions().clone())));
            f.set_measure_only(measure);
            f
        };
        let (mut painted, mut measured) = (new(false), new(true));
        // (fallback faces: two CJK ideographs and an emoji, made at run time)
        let fallback: String = [0x6f22, 0x5b57, 0x20, 0x1f642].into_iter().filter_map(char::from_u32).collect();
        let mixed = format!("é W {fallback}");
        for text in ["CAUTION\nWET FLOOR", "U", "Temple Guardian", mixed.as_str(), "longwordwithoutbreaks", "jjjj W", "Lv. 100"] {
            for size in [1.0, 7.3, 13.77, 31.5, 64.01, 99.9] {
                for (wrap, rows, ppp) in [(f32::INFINITY, usize::MAX, 1.0), (57.0, usize::MAX, 1.25), (57.0, 1, 1.0), (140.0, 2, 2.0)] {
                    for italics in [false, true] {
                        let mut job = LayoutJob::simple(text.into(), FontId::proportional(size), Color32::WHITE, wrap);
                        job.sections[0].format.line_height = Some(size * 1.1);
                        job.sections[0].format.italics = italics;
                        job.sections[0].format.extra_letter_spacing = size * 0.04;
                        job.wrap.max_rows = rows;
                        job.wrap.overflow_character = (rows != usize::MAX).then_some('…');
                        job.round_output_to_gui = false;
                        let a = painted.with_pixels_per_point(ppp).layout_job(job.clone());
                        let b = measured.with_pixels_per_point(ppp).layout_job(job);
                        let what = format!("{text:?} {size} {wrap} {rows} {ppp}");
                        assert_eq!(a.size(), b.size(), "{what}");
                        assert_eq!(a.intrinsic_size(), b.intrinsic_size(), "{what}");
                        assert_eq!(a.rows.len(), b.rows.len(), "{what}");
                        for (ra, rb) in a.rows.iter().zip(&b.rows) {
                            assert_eq!(ra.pos, rb.pos, "{what}");
                            assert_eq!(ra.size, rb.size, "{what}");
                            let pa: Vec<_> = ra.glyphs.iter().map(|g| (g.chr, g.pos, g.advance_width)).collect();
                            let pb: Vec<_> = rb.glyphs.iter().map(|g| (g.chr, g.pos, g.advance_width)).collect();
                            assert_eq!(pa, pb, "{what}");
                        }
                    }
                }
            }
        }
        assert!(measured.font_atlas_fill_ratio() < painted.font_atlas_fill_ratio());
    }

    /// The fonts keep text shaped across wrap widths (vendored epaint's
    /// ShapedCache) and shape plans per face: laying the same text out again
    /// at other widths, sizes and pixel densities gives what fresh fonts do.
    #[test]
    fn text_laid_out_again_at_new_widths_matches_fresh_fonts() {
        let ctx = egui::Context::default();
        ctx.run_ui(egui::RawInput::default(), |_| {}).textures_delta.clear();
        let new = || ctx.fonts(|f| Fonts::new(f.options().clone(), probe_font_definitions(f.definitions().clone())));
        let mut warm = new();
        let fallback: String = [0x6f22, 0x5b57, 0x20, 0x1f642].into_iter().filter_map(char::from_u32).collect();
        let mixed = format!("é W {fallback}");
        for pass in 0..3 {
            for text in ["CAUTION\nWET FLOOR", "Temple Guardian Lv. 5", mixed.as_str(), "longwordwithoutbreaks", "a b c d e f g"] {
                for size in [7.3, 13.77, 31.5] {
                    for ppp in [1.0, 1.25] {
                        for wrap in [300.0, 57.0, 140.0, 33.0, f32::INFINITY, 58.0] {
                            let mut job = LayoutJob::simple(text.into(), FontId::proportional(size), Color32::WHITE, wrap);
                            job.sections[0].format.line_height = Some(size * 1.1);
                            job.halign = egui::Align::Center;
                            job.round_output_to_gui = false;
                            let a = warm.with_pixels_per_point(ppp).layout_job(job.clone());
                            let b = new().with_pixels_per_point(ppp).layout_job(job);
                            let what = format!("pass {pass} {text:?} {size} {wrap} {ppp}");
                            assert_eq!(a.size(), b.size(), "{what}");
                            assert_eq!(a.intrinsic_size(), b.intrinsic_size(), "{what}");
                            assert_eq!(a.rows.len(), b.rows.len(), "{what}");
                            for (ra, rb) in a.rows.iter().zip(&b.rows) {
                                assert_eq!((ra.pos, ra.size), (rb.pos, rb.size), "{what}");
                                let ga: Vec<_> = ra.glyphs.iter().map(|g| (g.chr, g.pos, g.advance_width, g.line_height, g.font_ascent)).collect();
                                let gb: Vec<_> = rb.glyphs.iter().map(|g| (g.chr, g.pos, g.advance_width, g.line_height, g.font_ascent)).collect();
                                assert_eq!(ga, gb, "{what}");
                            }
                        }
                    }
                }
            }
            // (the caches drop entries a while after their last use)
            warm.begin_pass(warm.options().clone());
        }
    }

    #[test]
    fn text_budget_defers_misses_and_resumes_next_frame() {
        let ctx = egui::Context::default();
        let mut cache = TextFitCache::default();
        let job = |text: &str| {
            LayoutJob::simple(text.into(), FontId::proportional(20.0), Color32::WHITE, 100.0)
        };
        let mut output = ctx.run_ui(egui::RawInput::default(), |_| {
            cache.begin_frame(&ctx, true);
            assert!(cache.layout(&ctx, job("cached")).is_some());
            cache.spent[0] = Duration::from_millis(4);
            assert!(cache.layout(&ctx, job("cached")).is_some());
            assert!(cache.layout(&ctx, job("world")).is_none());
            cache.begin_frame(&ctx, true);
            assert!(cache.layout(&ctx, job("world")).is_none());
            cache.set_screen(true);
            assert!(cache.layout(&ctx, job("HUD")).is_some());
            assert_eq!(cache.take_deferred(), 2);
        });
        output.textures_delta.clear();
        let mut output = ctx.run_ui(egui::RawInput::default(), |_| {
            cache.begin_frame(&ctx, true);
            cache.set_screen(false);
            assert!(cache.layout(&ctx, job("world")).is_some());
        });
        output.textures_delta.clear();
    }

    #[test]
    fn rotate_about_centre() {
        let a = Aff::rotate_about(Pos2::new(10.0, 10.0), 90.0);
        let p = a.apply(Pos2::new(20.0, 10.0));
        assert!(
            (p.x - 10.0).abs() < 1e-4 && (p.y - 20.0).abs() < 1e-4,
            "{p:?}"
        );
    }
}

#[cfg(test)]
mod layout_tests {
    use super::*;
    use rbx_dom_weak::{InstanceBuilder, types::{UDim, UDim2, Enum, Vector2}};

    #[test]
    fn list_fill_expands_a_single_visible_item() {
        let mut doc = Document::new_place();
        let root = doc.dom.root_ref();
        let parent = doc.dom.insert(root, InstanceBuilder::new("Frame"));
        doc.dom.insert(parent, InstanceBuilder::new("UIListLayout")
            .with_property("FillDirection", Enum::from_u32(0))
            .with_property("HorizontalAlignment", Enum::from_u32(2))
            .with_property("HorizontalFlex", Enum::from_u32(1))
            .with_property("Padding", UDim::new(0.0, 8)));
        let size = UDim2::new(UDim::new(0.5, 0), UDim::new(0.0, 28));
        let reply = doc.dom.insert(parent, InstanceBuilder::new("TextButton")
            .with_property("Size", size)
            .with_property("AnchorPoint", Vector2::new(0.5, 0.0)));
        doc.dom.insert(parent, InstanceBuilder::new("TextButton")
            .with_property("Size", size)
            .with_property("Visible", false));

        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let rect = Rect::from_min_size(Pos2::new(20.0, 0.0), egui::vec2(309.7, 30.0));
        let mut input = DrawIn { render_state: None, doc: &doc, cam: &cam, rect, store: &mut store, doc_dir: None, playing: false, fixed_step: true, roots: Default::default() };
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let mut walk = Walk { gui: &mut gui, ctx: ui.ctx(), input: &mut input, items: Vec::new(), hits: Vec::new(), seq: 0, boxes: Vec::new(), global_z: false, abs_offset: [0.0; 2], screen: None, fullscreen_ext: None, cur: Ref::none(), rec: Vec::new(), replaying: 0, clip_stack: Vec::new(), table_cells: HashMap::new() };
            walk.children(parent, rect, Down { aff: Aff::ID, clip: rect, alpha: 1.0, tint: [1.0; 3], scale: 1.0, z: 0, turn: 0.0 });
            let reply_box = &walk.boxes.iter().find(|(r, _)| *r == reply).unwrap().1;
            assert!((reply_box.size[0] - rect.width()).abs() < 0.01);
            assert!((reply_box.pos[0] - rect.left()).abs() < 0.01);
            assert!((reply_box.size[1] - 28.0).abs() < 0.01);
        });
        out.textures_delta.clear();
    }

    /// UIListLayout.Wraps: a horizontal list breaks into lines at its
    /// parent's width (five 40 px tiles, 5 px apart, in 100 px: two, two,
    /// one), the lines stacked by the same Padding; HorizontalFlex
    /// SpaceBetween spreads each line's items to its ends and
    /// ItemLineAlignment Stretch gives a short item its line's height. An
    /// AutomaticSize Y holder of such a list is as tall as its lines.
    #[test]
    fn list_wraps_and_flexes() {
        let mut doc = Document::new_place();
        let root = doc.dom.root_ref();
        let tile = |doc: &mut Document, parent: Ref, n: i32, h: i32| {
            doc.dom.insert(parent, InstanceBuilder::new("Frame").with_property("LayoutOrder", n)
                .with_property("Size", UDim2::new(UDim::new(0.0, 40), UDim::new(0.0, h))))
        };
        let wrap = doc.dom.insert(root, InstanceBuilder::new("Frame"));
        doc.dom.insert(wrap, InstanceBuilder::new("UIListLayout")
            .with_property("FillDirection", Enum::from_u32(0))
            .with_property("Padding", UDim::new(0.0, 5))
            .with_property("Wraps", true));
        let tiles: Vec<Ref> = (0..5).map(|n| tile(&mut doc, wrap, n, 20)).collect();
        let spread = doc.dom.insert(root, InstanceBuilder::new("Frame"));
        doc.dom.insert(spread, InstanceBuilder::new("UIListLayout")
            .with_property("FillDirection", Enum::from_u32(0))
            .with_property("Padding", UDim::new(0.0, 5))
            .with_property("Wraps", true)
            .with_property("HorizontalFlex", Enum::from_u32(3))
            .with_property("ItemLineAlignment", Enum::from_u32(4)));
        let a = tile(&mut doc, spread, 0, 20);
        let b = tile(&mut doc, spread, 1, 10);
        let c = tile(&mut doc, spread, 2, 20);
        let page = doc.dom.insert(root, InstanceBuilder::new("Frame"));
        let holder = doc.dom.insert(page, InstanceBuilder::new("Frame")
            .with_property("Size", UDim2::new(UDim::new(0.0, 100), UDim::new(0.0, 0)))
            .with_property("AutomaticSize", Enum::from_u32(2)));
        doc.dom.insert(holder, InstanceBuilder::new("UIListLayout")
            .with_property("FillDirection", Enum::from_u32(0))
            .with_property("Padding", UDim::new(0.0, 5))
            .with_property("Wraps", true));
        for n in 0..5 {
            tile(&mut doc, holder, n, 20);
        }
        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(100.0, 200.0));
        let mut input = DrawIn { render_state: None, doc: &doc, cam: &cam, rect, store: &mut store, doc_dir: None, playing: false, fixed_step: true, roots: Default::default() };
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let ctx = ui.ctx();
            let mut walk = Walk { gui: &mut gui, ctx, input: &mut input, items: Vec::new(), hits: Vec::new(), seq: 0, boxes: Vec::new(), global_z: false, abs_offset: [0.0; 2], screen: None, fullscreen_ext: None, cur: Ref::none(), rec: Vec::new(), replaying: 0, clip_stack: Vec::new(), table_cells: HashMap::new() };
            let dn = Down { aff: Aff::ID, clip: rect, alpha: 1.0, tint: [1.0; 3], scale: 1.0, z: 0, turn: 0.0 };
            walk.children(wrap, rect, dn);
            walk.children(spread, rect, dn);
            walk.children(page, rect, dn);
            let b_ = |r: Ref| walk.boxes.iter().find(|(k, _)| *k == r).unwrap().1.clone();
            let at: Vec<[f32; 2]> = tiles.iter().map(|t| b_(*t).pos).collect();
            assert_eq!(at, vec![[0.0, 0.0], [45.0, 0.0], [0.0, 25.0], [45.0, 25.0], [0.0, 50.0]], "wrapped lines");
            // SpaceBetween: a (0) and b (60) at the line's ends, 15 px of
            // room spread into the gap; c alone on the second line, at the
            // start. Stretch: b is 20 tall like its line.
            assert!((b_(a).pos[0] - 0.0).abs() < 0.01 && (b_(b).pos[0] - 60.0).abs() < 0.01, "{:?} {:?}", b_(a).pos, b_(b).pos);
            assert!((b_(c).pos[0] - 0.0).abs() < 0.01 && (b_(c).pos[1] - 25.0).abs() < 0.01, "{:?}", b_(c).pos);
            assert!((b_(b).size[1] - 20.0).abs() < 0.01, "stretched {:?}", b_(b).size);
            let h = b_(holder);
            assert!((h.size[0] - 100.0).abs() < 0.01 && (h.size[1] - 70.0).abs() < 0.01, "AutomaticSize Y holds the three lines: {:?}", h.size);
        });
        out.textures_delta.clear();
    }

    /// UIShadow: outer drop shadow uses ±1.5*BlurRadius (3σ) outlines sampling
    /// the 1D Gaussian CDF LUT texture, drawn under the box's background in its
    /// Color at 1 - Transparency.
    #[test]
    fn ui_shadow_under_the_box() {
        use rbx_dom_weak::types::Color3;
        let mut doc = Document::new_place();
        let root = doc.dom.root_ref();
        let page = doc.dom.insert(root, InstanceBuilder::new("Frame"));
        let frame = doc.dom.insert(page, InstanceBuilder::new("Frame")
            .with_property("Position", UDim2::new(UDim::new(0.0, 50), UDim::new(0.0, 50)))
            .with_property("Size", UDim2::new(UDim::new(0.0, 100), UDim::new(0.0, 50))));
        doc.dom.insert(frame, InstanceBuilder::new("UIShadow")
            .with_property("BlurRadius", UDim::new(0.0, 10))
            .with_property("Color", Color3::new(1.0, 0.0, 0.0))
            .with_property("Transparency", 0.5f32));
        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(200.0, 200.0));
        let mut input = DrawIn { render_state: None, doc: &doc, cam: &cam, rect, store: &mut store, doc_dir: None, playing: false, fixed_step: true, roots: Default::default() };
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let ctx = ui.ctx();
            let mut walk = Walk { gui: &mut gui, ctx, input: &mut input, items: Vec::new(), hits: Vec::new(), seq: 0, boxes: Vec::new(), global_z: false, abs_offset: [0.0; 2], screen: None, fullscreen_ext: None, cur: Ref::none(), rec: Vec::new(), replaying: 0, clip_stack: Vec::new(), table_cells: HashMap::new() };
            walk.children(page, rect, Down { aff: Aff::ID, clip: rect, alpha: 1.0, tint: [1.0; 3], scale: 1.0, z: 0, turn: 0.0 });
            let bounds = |it: &Item| it.shape.visual_bounding_rect();
            let shadow = walk.items.iter().find(|it| bounds(it).min.x < 40.0).expect("a shadow item");
            let b = bounds(shadow);
            // 1.5 * BlurRadius = 15 px outward from [50, 150] x [50, 100].
            assert!((b.min.x - 35.0).abs() < 0.5 && (b.max.x - 165.0).abs() < 0.5 && (b.min.y - 35.0).abs() < 0.5 && (b.max.y - 115.0).abs() < 0.5, "{b:?}");
            let bg = walk.items.iter().find(|it| (bounds(it).min.x - 50.0).abs() < 0.01 && (bounds(it).max.x - 150.0).abs() < 0.01).expect("the background");
            assert!(shadow.seq < bg.seq, "the shadow is under the box");
            let Shape::Mesh(m) = &shadow.shape else { panic!("a mesh") };
            assert_ne!(m.texture_id, egui::TextureId::default(), "uses 1D Gaussian LUT texture");
            assert!(m.vertices.iter().all(|v| v.color.g() == 0 && v.color.b() == 0), "red");
            let a = m.vertices.iter().map(|v| v.color.a()).max().unwrap();
            assert!((a as i32 - 128).abs() <= 2, "half transparent at the fullest: {a}");
            let u_min = m.vertices.iter().map(|v| v.uv.x).fold(f32::INFINITY, f32::min);
            let u_max = m.vertices.iter().map(|v| v.uv.x).fold(f32::NEG_INFINITY, f32::max);
            assert!(u_min < 0.01, "outer outline samples LUT 0: {u_min}");
            assert!(u_max > 0.99, "inner outline samples LUT 1: {u_max}");
        });
        out.textures_delta.clear();
    }

    /// UIShadow parity for large blur (`1.5 * BlurRadius > min_half`): both outer
    /// and inset shadows attenuate opacity smoothly, clamp inner outline to the
    /// center with mirrored LUT coordinates (`u_outer = 2/3`, `u_inset = 1/3`),
    /// and keep inset shadow clipped inside the host rect with smooth center.
    #[test]
    fn ui_shadow_large_blur_outer_and_inset_parity() {
        use rbx_dom_weak::types::Color3;
        let mut doc = Document::new_place();
        let root = doc.dom.root_ref();
        let page = doc.dom.insert(root, InstanceBuilder::new("Frame"));
        let outer_frame = doc.dom.insert(page, InstanceBuilder::new("Frame")
            .with_property("Position", UDim2::new(UDim::new(0.0, 200), UDim::new(0.0, 200)))
            .with_property("Size", UDim2::new(UDim::new(0.0, 100), UDim::new(0.0, 100))));
        doc.dom.insert(outer_frame, InstanceBuilder::new("UIShadow")
            .with_property("BlurRadius", UDim::new(0.0, 100))
            .with_property("Color", Color3::new(0.0, 0.0, 0.0))
            .with_property("Transparency", 0.5f32));
        let inset_frame = doc.dom.insert(page, InstanceBuilder::new("Frame")
            .with_property("Position", UDim2::new(UDim::new(0.0, 450), UDim::new(0.0, 200)))
            .with_property("Size", UDim2::new(UDim::new(0.0, 100), UDim::new(0.0, 100))));
        doc.dom.insert(inset_frame, InstanceBuilder::new("UIShadow")
            .with_property("BlurRadius", UDim::new(0.0, 100))
            .with_property("Color", Color3::new(0.0, 0.0, 0.0))
            .with_property("Transparency", 0.5f32)
            .with_property("Inset", true));

        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(700.0, 600.0));
        let mut input = DrawIn { render_state: None, doc: &doc, cam: &cam, rect, store: &mut store, doc_dir: None, playing: false, fixed_step: true, roots: Default::default() };
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let ctx = ui.ctx();
            let mut walk = Walk { gui: &mut gui, ctx, input: &mut input, items: Vec::new(), hits: Vec::new(), seq: 0, boxes: Vec::new(), global_z: false, abs_offset: [0.0; 2], screen: None, fullscreen_ext: None, cur: Ref::none(), rec: Vec::new(), replaying: 0, clip_stack: Vec::new(), table_cells: HashMap::new() };
            walk.children(page, rect, Down { aff: Aff::ID, clip: rect, alpha: 1.0, tint: [1.0; 3], scale: 1.0, z: 0, turn: 0.0 });
            let bounds = |it: &Item| it.shape.visual_bounding_rect();

            // Outer shadow expands by 1.5 * 100 = 150 px -> [50, 450] x [50, 450].
            let outer_sh = walk.items.iter().find(|it| (bounds(it).min.x - 50.0).abs() < 1.0).expect("outer shadow");
            let ob = bounds(outer_sh);
            assert!((ob.max.x - 450.0).abs() < 1.0 && (ob.min.y - 50.0).abs() < 1.0 && (ob.max.y - 450.0).abs() < 1.0, "{ob:?}");
            let Shape::Mesh(om) = &outer_sh.shape else { panic!("outer mesh") };
            // Attenuated alpha: 0.5 * erf(1/sqrt2) * erf(sqrt2) ≈ 0.3258 -> ~83/255.
            let oa = om.vertices.iter().map(|v| v.color.a()).max().unwrap();
            assert!((oa as i32 - 83).abs() <= 2, "attenuated outer alpha: {oa}");
            let ou_max = om.vertices.iter().map(|v| v.uv.x).fold(f32::NEG_INFINITY, f32::max);
            assert!((ou_max - (0.5 + (2.0 / 3.0) * 255.0) / 256.0).abs() < 0.01, "collapsed inner u=2/3: {ou_max}");

            // Inset shadow is clipped to [450, 550] x [200, 300] and drawn over bg.
            let inset_items: Vec<&Item> = walk.items.iter().filter(|it| (bounds(it).min.x - 450.0).abs() < 0.5 && (bounds(it).max.x - 550.0).abs() < 0.5).collect();
            assert!(inset_items.len() >= 2, "bg + inset shadow");
            let inset_sh = inset_items.last().unwrap();
            assert!(inset_sh.seq > inset_items[0].seq, "inset shadow over bg");
            let Shape::Mesh(im) = &inset_sh.shape else { panic!("inset mesh") };
            assert_eq!(im.texture_id, om.texture_id, "shares 1D Gaussian LUT texture");
            let ia = im.vertices.iter().map(|v| v.color.a()).max().unwrap();
            assert!((ia as i32 - 83).abs() <= 2, "attenuated inset alpha: {ia}");
            let iu_min = im.vertices.iter().map(|v| v.uv.x).fold(f32::INFINITY, f32::min);
            // Center of collapsed inset box has u = 1/3 (non-zero Gaussian shadow).
            assert!((iu_min - (0.5 + (1.0 / 3.0) * 255.0) / 256.0).abs() < 0.01, "inset center u=1/3: {iu_min}");
        });
        out.textures_delta.clear();
    }

    /// UIShadow edge cases: sharp `BlurRadius = 0`, `ShowBehindParent = false`
    /// knockout, and child `UIGradient` preserving LUT texture & UVs.
    #[test]
    fn ui_shadow_sharp_knockout_and_gradient() {
        use rbx_dom_weak::types::{Color3, ColorSequence, ColorSequenceKeypoint};
        let mut doc = Document::new_place();
        let root = doc.dom.root_ref();
        let page = doc.dom.insert(root, InstanceBuilder::new("Frame"));
        // 1. Sharp outer shadow (BlurRadius = 0) with Offset and ShowBehindParent = false.
        let f_sharp = doc.dom.insert(page, InstanceBuilder::new("Frame")
            .with_property("Position", UDim2::new(UDim::new(0.0, 20), UDim::new(0.0, 20)))
            .with_property("Size", UDim2::new(UDim::new(0.0, 60), UDim::new(0.0, 40))));
        doc.dom.insert(f_sharp, InstanceBuilder::new("UIShadow")
            .with_property("BlurRadius", UDim::new(0.0, 0))
            .with_property("Offset", UDim2::new(UDim::new(0.0, 10), UDim::new(0.0, 10)))
            .with_property("ShowBehindParent", false)
            .with_property("Color", Color3::new(0.0, 1.0, 0.0))
            .with_property("Transparency", 0.0f32));
        // 2. Blurred outer shadow with UIGradient child.
        let f_grad = doc.dom.insert(page, InstanceBuilder::new("Frame")
            .with_property("Position", UDim2::new(UDim::new(0.0, 140), UDim::new(0.0, 20)))
            .with_property("Size", UDim2::new(UDim::new(0.0, 80), UDim::new(0.0, 40))));
        let sh_grad = doc.dom.insert(f_grad, InstanceBuilder::new("UIShadow")
            .with_property("BlurRadius", UDim::new(0.0, 12))
            .with_property("Color", Color3::new(1.0, 1.0, 1.0))
            .with_property("Transparency", 0.0f32));
        doc.dom.insert(sh_grad, InstanceBuilder::new("UIGradient")
            .with_property("Color", ColorSequence {
                keypoints: vec![
                    ColorSequenceKeypoint::new(0.0, Color3::new(1.0, 0.0, 0.0)),
                    ColorSequenceKeypoint::new(1.0, Color3::new(0.0, 0.0, 1.0)),
                ],
            }));

        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(300.0, 200.0));
        let mut input = DrawIn { render_state: None, doc: &doc, cam: &cam, rect, store: &mut store, doc_dir: None, playing: false, fixed_step: true, roots: Default::default() };
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let ctx = ui.ctx();
            let mut walk = Walk { gui: &mut gui, ctx, input: &mut input, items: Vec::new(), hits: Vec::new(), seq: 0, boxes: Vec::new(), global_z: false, abs_offset: [0.0; 2], screen: None, fullscreen_ext: None, cur: Ref::none(), rec: Vec::new(), replaying: 0, clip_stack: Vec::new(), table_cells: HashMap::new() };
            walk.children(page, rect, Down { aff: Aff::ID, clip: rect, alpha: 1.0, tint: [1.0; 3], scale: 1.0, z: 0, turn: 0.0 });
            let bounds = |it: &Item| it.shape.visual_bounding_rect();

            // Sharp shadow knocked out behind [20, 80] x [20, 60] extends to [30, 90] x [30, 70].
            let sharp = walk.items.iter().find(|it| (bounds(it).max.x - 90.0).abs() < 0.5).expect("sharp shadow");
            let Shape::Mesh(sm) = &sharp.shape else { panic!("sharp mesh") };
            assert_eq!(sm.texture_id, egui::TextureId::default(), "sharp shadow needs no LUT texture");
            assert!(!sm.indices.is_empty(), "visible offset strip survives knockout");

            // Gradient shadow preserves LUT texture & UVs while tinting left red -> right blue.
            let gsh = walk.items.iter().find(|it| bounds(it).min.x > 115.0 && bounds(it).max.x > 235.0).expect("gradient shadow");
            let Shape::Mesh(gm) = &gsh.shape else { panic!("gradient mesh") };
            assert_ne!(gm.texture_id, egui::TextureId::default(), "gradient shadow keeps LUT texture");
            assert!(gm.vertices.iter().any(|v| v.color.r() > 200 && v.color.b() < 50), "red stop applied");
            assert!(gm.vertices.iter().any(|v| v.color.b() > 200 && v.color.r() < 50), "blue stop applied");
            let gu_min = gm.vertices.iter().map(|v| v.uv.x).fold(f32::INFINITY, f32::min);
            let gu_max = gm.vertices.iter().map(|v| v.uv.x).fold(f32::NEG_INFINITY, f32::max);
            assert!(gu_min < 0.01 && gu_max > 0.99, "gradient preserves LUT UV range: {gu_min}..{gu_max}");
        });
        out.textures_delta.clear();
    }

    /// UIShadow `Spread` is total box growth (`0.5 * spread` per side) and clamps
    /// `UICorner` radii (e.g. `UDim.new(1, 0)` circular badge) before expanding.
    /// Verifies both `Scale` and `Offset` `BlurRadius`/`Spread` + `Transparency`
    /// on outer and inset shadows.
    #[test]
    fn ui_shadow_spread_half_per_side_and_scale_offset() {
        use rbx_dom_weak::types::Color3;
        let mut doc = Document::new_place();
        let root = doc.dom.root_ref();
        let page = doc.dom.insert(root, InstanceBuilder::new("Frame"));

        // 1. Circular 40x40 badge (UICorner(1,0)) with Scale BlurRadius=0.3 (12 px) and
        //    Scale Spread=(0.5, 0.5) (20 px total -> +10 px/side -> 60x60 base, +18 px blur -> 96x96 outer).
        let badge = doc.dom.insert(page, InstanceBuilder::new("Frame")
            .with_property("Position", UDim2::new(UDim::new(0.0, 100), UDim::new(0.0, 100)))
            .with_property("Size", UDim2::new(UDim::new(0.0, 40), UDim::new(0.0, 40))));
        doc.dom.insert(badge, InstanceBuilder::new("UICorner")
            .with_property("CornerRadius", UDim::new(1.0, 0)));
        doc.dom.insert(badge, InstanceBuilder::new("UIShadow")
            .with_property("BlurRadius", UDim::new(0.3, 0))
            .with_property("Spread", UDim2::new(UDim::new(0.5, 0), UDim::new(0.5, 0)))
            .with_property("Color", Color3::new(1.0, 0.42, 0.43))
            .with_property("Transparency", 0.25f32));

        // 2. Sharp Offset Spread=(0, 20, 0, 10) on 100x60 frame -> 120x70 (+10x, +5y per side).
        let off_frame = doc.dom.insert(page, InstanceBuilder::new("Frame")
            .with_property("Position", UDim2::new(UDim::new(0.0, 300), UDim::new(0.0, 100)))
            .with_property("Size", UDim2::new(UDim::new(0.0, 100), UDim::new(0.0, 60))));
        doc.dom.insert(off_frame, InstanceBuilder::new("UIShadow")
            .with_property("BlurRadius", UDim::new(0.0, 0))
            .with_property("Spread", UDim2::new(UDim::new(0.0, 20), UDim::new(0.0, 10)))
            .with_property("Color", Color3::new(0.0, 0.0, 1.0))
            .with_property("Transparency", 0.5f32));

        // 3. Sharp Inset shadow with Offset Spread=(0, 20, 0, 20) on 100x100 frame:
        //    hole shrinks by 10 px per side (80x80) instead of 20 px per side (60x60).
        let inset_frame = doc.dom.insert(page, InstanceBuilder::new("Frame")
            .with_property("Position", UDim2::new(UDim::new(0.0, 500), UDim::new(0.0, 100)))
            .with_property("Size", UDim2::new(UDim::new(0.0, 100), UDim::new(0.0, 100))));
        doc.dom.insert(inset_frame, InstanceBuilder::new("UIShadow")
            .with_property("BlurRadius", UDim::new(0.0, 0))
            .with_property("Spread", UDim2::new(UDim::new(0.0, 20), UDim::new(0.0, 20)))
            .with_property("Inset", true)
            .with_property("Color", Color3::new(0.0, 0.0, 0.0))
            .with_property("Transparency", 0.0f32));

        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(700.0, 300.0));
        let mut input = DrawIn { render_state: None, doc: &doc, cam: &cam, rect, store: &mut store, doc_dir: None, playing: false, fixed_step: true, roots: Default::default() };
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let mut walk = Walk { gui: &mut gui, ctx: ui.ctx(), input: &mut input, items: Vec::new(), hits: Vec::new(), seq: 0, boxes: Vec::new(), global_z: false, abs_offset: [0.0; 2], screen: None, fullscreen_ext: None, cur: Ref::none(), rec: Vec::new(), replaying: 0, clip_stack: Vec::new(), table_cells: HashMap::new() };
            walk.children(page, rect, Down { aff: Aff::ID, clip: rect, alpha: 1.0, tint: [1.0; 3], scale: 1.0, z: 0, turn: 0.0 });
            let bounds = |it: &Item| it.shape.visual_bounding_rect();

            // 1. Badge shadow: center (120, 120), outer radius = 20 + 10 + 18 = 48 -> [72, 168] x [72, 168].
            let bsh = walk.items.iter().find(|it| (bounds(it).min.x - 72.0).abs() < 1.0).expect("badge shadow");
            let bb = bounds(bsh);
            assert!((bb.max.x - 168.0).abs() < 1.0 && (bb.min.y - 72.0).abs() < 1.0 && (bb.max.y - 168.0).abs() < 1.0, "expected 96x96 outer around badge, got {bb:?}");
            let Shape::Mesh(bm) = &bsh.shape else { panic!("badge shadow mesh") };
            let ba = bm.vertices.iter().map(|v| v.color.a()).max().unwrap();
            assert!((ba as i32 - 191).abs() <= 2, "Transparency=0.25 -> alpha ~191, got {ba}");
            // Inner circle radius = 30 - 18 = 12 (stays inside 20 px badge, NOT 22 px outside!).
            let center = Pos2::new(120.0, 120.0);
            let inner_r = bm.vertices.iter()
                .filter(|v| v.uv.x > 0.99 && (v.pos - center).length() > 1.0)
                .map(|v| (v.pos - center).length())
                .fold(0.0f32, f32::max);
            assert!((inner_r - 12.0).abs() < 0.5, "inner blur circle radius should be 12 px, got {inner_r}");

            // 2. Offset Spread shadow: [300-10, 400+10] x [100-5, 160+5] = [290, 410] x [95, 165].
            let osh = walk.items.iter().find(|it| (bounds(it).min.x - 290.0).abs() < 0.5).expect("offset spread shadow");
            let ob = bounds(osh);
            assert!((ob.max.x - 410.0).abs() < 0.5 && (ob.min.y - 95.0).abs() < 0.5 && (ob.max.y - 165.0).abs() < 0.5, "{ob:?}");
            let Shape::Mesh(om) = &osh.shape else { panic!("offset shadow mesh") };
            let oa = om.vertices.iter().map(|v| v.color.a()).max().unwrap();
            assert!((oa as i32 - 128).abs() <= 2, "Transparency=0.5 -> alpha ~128, got {oa}");

            // 3. Inset Spread shadow: border strip is 10 px thick (hole is [510, 590] x [110, 190]),
            //    so no inset mesh triangle covers the center (550, 150) or (515, 150).
            let inset_items: Vec<&Item> = walk.items.iter().filter(|it| (bounds(it).min.x - 500.0).abs() < 0.5 && (bounds(it).max.x - 600.0).abs() < 0.5).collect();
            let ish = inset_items.last().expect("inset shadow");
            let Shape::Mesh(im) = &ish.shape else { panic!("inset mesh") };
            let hole_inner_x = im.vertices.iter()
                .map(|v| v.pos.x)
                .filter(|&x| x > 501.0 && x < 550.0)
                .fold(f32::INFINITY, f32::min);
            assert!((hole_inner_x - 510.0).abs() < 0.5, "inset hole starts at x=510 (10 px border), got {hole_inner_x}");
        });
        out.textures_delta.clear();
    }

    /// UIStrokes on a TextLabel: the Border ones go round the box over the
    /// label's own text, ZIndex ascending, each as thick as it says; the
    /// Contextual one outlines the text under it, in its own transparency
    /// even with TextTransparency 1; a disabled one draws nothing.
    #[test]
    fn ui_strokes_on_a_text_label() {
        use rbx_dom_weak::types::Color3;
        let mut doc = Document::new_place();
        let root = doc.dom.root_ref();
        let page = doc.dom.insert(root, InstanceBuilder::new("Frame"));
        let label = doc.dom.insert(page, InstanceBuilder::new("TextLabel")
            .with_property("Text", "Hi")
            .with_property("TextTransparency", 1.0f32)
            .with_property("BackgroundTransparency", 1.0f32)
            .with_property("Position", UDim2::new(UDim::new(0.0, 50), UDim::new(0.0, 50)))
            .with_property("Size", UDim2::new(UDim::new(0.0, 100), UDim::new(0.0, 50))));
        let border = |th: f32, z: i32, enabled: bool| InstanceBuilder::new("UIStroke")
            .with_property("ApplyStrokeMode", Enum::from_u32(1))
            .with_property("Thickness", th)
            .with_property("ZIndex", z)
            .with_property("Enabled", enabled);
        doc.dom.insert(label, border(4.0, 2, true).with_property("Color", Color3::new(1.0, 0.0, 0.0)));
        doc.dom.insert(label, border(10.0, 1, true).with_property("Color", Color3::new(0.0, 0.0, 1.0)));
        doc.dom.insert(label, border(30.0, 0, false));
        doc.dom.insert(label, InstanceBuilder::new("UIStroke")
            .with_property("Thickness", 2.0f32)
            .with_property("Color", Color3::new(0.0, 1.0, 0.0)));
        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(200.0, 200.0));
        let mut input = DrawIn { render_state: None, doc: &doc, cam: &cam, rect, store: &mut store, doc_dir: None, playing: false, fixed_step: true, roots: Default::default() };
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let mut walk = Walk { gui: &mut gui, ctx: ui.ctx(), input: &mut input, items: Vec::new(), hits: Vec::new(), seq: 0, boxes: Vec::new(), global_z: false, abs_offset: [0.0; 2], screen: None, fullscreen_ext: None, cur: Ref::none(), rec: Vec::new(), replaying: 0, clip_stack: Vec::new(), table_cells: HashMap::new() };
            walk.children(page, rect, Down { aff: Aff::ID, clip: rect, alpha: 1.0, tint: [1.0; 3], scale: 1.0, z: 0, turn: 0.0 });
            let bounds = |it: &Item| it.shape.visual_bounding_rect();
            let ring = |out: f32| {
                walk.items.iter().find(|it| {
                    let b = bounds(it);
                    // (a round corner's feathered edge reaches half a pixel further)
                    matches!(it.shape, Shape::Mesh(_)) && (b.min.x - (50.0 - out)).abs() < 0.6 && (b.max.y - (100.0 + out)).abs() < 0.6
                })
            };
            let red = ring(4.0).expect("the 4 px stroke");
            let blue = ring(10.0).expect("the 10 px stroke");
            assert!(blue.seq < red.seq, "ZIndex 1 under ZIndex 2");
            assert!(walk.items.iter().all(|it| bounds(it).min.x > 30.0), "the disabled 30 px stroke draws nothing");
            let texts: Vec<&Item> = walk.items.iter().filter(|it| matches!(it.shape, Shape::Text(_))).collect();
            assert_eq!(texts.len(), 2, "the outline and the text");
            let Shape::Text(outline) = &texts[0].shape else { unreachable!() };
            let f = &outline.galley.job.sections[0].format;
            assert_eq!(f.outline.map(|o| o.radius), Some(2.0));
            assert_eq!(
                outline.override_text_color.unwrap_or(f.color),
                Color32::from_rgb(0, 255, 0),
                "opaque under transparent text"
            );
            assert!(texts[0].seq < texts[1].seq && texts[1].seq < blue.seq, "outline, text, then the border strokes");
        });
        out.textures_delta.clear();
    }

    #[test]
    fn grid_overrides_authored_tab_width() {
        let mut doc = Document::new_place();
        let root = doc.dom.root_ref();
        let parent = doc.dom.insert(root, InstanceBuilder::new("Frame"));
        let folder = doc.dom.insert(parent, InstanceBuilder::new("Folder"));
        let nested = doc.dom.insert(folder, InstanceBuilder::new("Folder"));
        let control = doc.dom.insert(nested, InstanceBuilder::new("TextButton").with_name("Travel").with_property("LayoutOrder", 100i32));
        let mut tabs = Vec::new();
        for name in ["Sound", "Titles"] {
            tabs.push(doc.dom.insert(parent, InstanceBuilder::new("Frame").with_name(name)
                .with_property("Size", UDim2::new(UDim::new(0.326, 0), UDim::new(1.0, 0)))));
        }
        doc.dom.insert(parent, InstanceBuilder::new("UIGridLayout")
            .with_property("CellSize", UDim2::new(UDim::new(0.49, 0), UDim::new(1.0, 0)))
            .with_property("CellPadding", UDim2::new(UDim::new(0.01, 0), UDim::new(0.0, 0)))
            .with_property("FillDirection", Enum::from_u32(1))
            .with_property("HorizontalAlignment", Enum::from_u32(0)));
        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(1000.0, 40.0));
        let mut input = DrawIn { render_state: None, doc: &doc, cam: &cam, rect, store: &mut store, doc_dir: None, playing: false, fixed_step: true, roots: Default::default() };
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let ctx = ui.ctx();
            let mut walk = Walk { gui: &mut gui, ctx, input: &mut input, items: Vec::new(), hits: Vec::new(), seq: 0, boxes: Vec::new(), global_z: false, abs_offset: [0.0; 2], screen: None, fullscreen_ext: None, cur: Ref::none(), rec: Vec::new(), replaying: 0, clip_stack: Vec::new(), table_cells: HashMap::new() };
            walk.children(parent, rect, Down { aff: Aff::ID, clip: rect, alpha: 1.0, tint: [1.0; 3], scale: 1.0, z: 0, turn: 0.0 });
            assert!(walk.boxes.iter().any(|(r, _)| *r == control), "nested Folder control was skipped");
            let boxes: Vec<_> = tabs.iter().map(|r| &walk.boxes.iter().find(|(k, _)| k == r).unwrap().1).collect();
            assert!((boxes[0].size[0] - 490.0).abs() < 0.01);
            assert!((boxes[1].pos[0] - boxes[0].pos[0] - 500.0).abs() < 0.01);
        });
        // (No renderer here: epaint asserts undelivered font-atlas updates.)
        out.textures_delta.clear();
    }

    /// UIFlexItem in a horizontal UIListLayout: a Grow child takes the room
    /// the others leave (Model Reflect's header: a 16 px button, a 28 px
    /// logo and a Size (0, 28) title that grows); Custom grows by GrowRatio.
    /// A wrapped AutomaticSize X label grows up to its parent's width and
    /// wraps there (Argon's error message).
    #[test]
    fn flex_grow_and_wrapped_automatic_x() {
        let mut doc = Document::new_place();
        let root = doc.dom.root_ref();
        let parent = doc.dom.insert(root, InstanceBuilder::new("Frame"));
        doc.dom.insert(parent, InstanceBuilder::new("UIListLayout").with_property("FillDirection", Enum::from_u32(0)));
        let fixed = doc.dom.insert(parent, InstanceBuilder::new("Frame").with_property("LayoutOrder", 0i32)
            .with_property("Size", UDim2::new(UDim::new(0.0, 40), UDim::new(0.0, 28))));
        let grow = doc.dom.insert(parent, InstanceBuilder::new("Frame").with_property("LayoutOrder", 1i32)
            .with_property("Size", UDim2::new(UDim::new(0.0, 0), UDim::new(0.0, 28))));
        doc.dom.insert(grow, InstanceBuilder::new("UIFlexItem").with_property("FlexMode", Enum::from_u32(1)));
        let custom = doc.dom.insert(parent, InstanceBuilder::new("Frame").with_property("LayoutOrder", 2i32)
            .with_property("Size", UDim2::new(UDim::new(0.0, 10), UDim::new(0.0, 28))));
        doc.dom.insert(custom, InstanceBuilder::new("UIFlexItem").with_property("FlexMode", Enum::from_u32(4)).with_property("GrowRatio", 3.0f32));
        let holder = doc.dom.insert(root, InstanceBuilder::new("Frame"));
        let label = doc.dom.insert(holder, InstanceBuilder::new("TextLabel")
            .with_property("Text", "word ".repeat(60))
            .with_property("TextWrapped", true)
            .with_property("AutomaticSize", Enum::from_u32(3)));
        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(250.0, 30.0));
        let mut input = DrawIn { render_state: None, doc: &doc, cam: &cam, rect, store: &mut store, doc_dir: None, playing: false, fixed_step: true, roots: Default::default() };
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let ctx = ui.ctx();
            let mut walk = Walk { gui: &mut gui, ctx, input: &mut input, items: Vec::new(), hits: Vec::new(), seq: 0, boxes: Vec::new(), global_z: false, abs_offset: [0.0; 2], screen: None, fullscreen_ext: None, cur: Ref::none(), rec: Vec::new(), replaying: 0, clip_stack: Vec::new(), table_cells: HashMap::new() };
            let dn = Down { aff: Aff::ID, clip: rect, alpha: 1.0, tint: [1.0; 3], scale: 1.0, z: 0, turn: 0.0 };
            walk.children(parent, rect, dn);
            // (with room below to grow into: what grows on Y stops at the
            // height its parent leaves it, `Sizer::own_size_in_auto`)
            walk.children(holder, Rect::from_min_size(Pos2::ZERO, egui::vec2(250.0, 300.0)), dn);
            let b = |r: Ref| walk.boxes.iter().find(|(k, _)| *k == r).unwrap().1.clone();
            // room 250 - 40 - 0 - 10 = 200: Grow 1 part (50), Custom 3 parts (150)
            assert!((b(fixed).size[0] - 40.0).abs() < 0.01);
            assert!((b(grow).size[0] - 50.0).abs() < 0.01 && (b(grow).pos[0] - 40.0).abs() < 0.01, "{:?}", b(grow).size);
            assert!((b(custom).size[0] - 160.0).abs() < 0.01 && (b(custom).pos[0] - 90.0).abs() < 0.01, "{:?}", b(custom).size);
            let l = b(label);
            assert!(l.size[0] <= 250.0 && l.size[0] > 200.0 && l.size[1] > 40.0, "wrapped at the parent's width: {:?}", l.size);
        });
        out.textures_delta.clear();
    }

    /// A TextScaled label whose new size misses the frame's text budget (a
    /// press's UIScale dip on a slow machine) draws its last text, not
    /// nothing, and is walked again next frame (a menu's tab buttons
    /// went blank on click).
    #[test]
    fn deferred_scaled_text_keeps_its_last_text() {
        let mut doc = Document::new_place();
        let root = doc.dom.root_ref();
        let holder = doc.dom.insert(root, InstanceBuilder::new("Frame"));
        let label = doc.dom.insert(holder, InstanceBuilder::new("TextLabel")
            .with_property("Text", "CODEX")
            .with_property("TextScaled", true)
            .with_property("Size", UDim2::new(UDim::new(1.0, 0), UDim::new(1.0, 0))));
        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let texts = |items: &[Item]| items.iter().filter(|i| i.by == label && matches!(i.shape, Shape::Text(_))).count();
        for (frame, scale) in [(0, 1.0), (1, 0.9)] {
            let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(120.0, 30.0) * scale);
            let mut input = DrawIn { render_state: None, doc: &doc, cam: &cam, rect, store: &mut store, doc_dir: None, playing: false, fixed_step: true, roots: Default::default() };
            let mut out = ctx.run_ui(Default::default(), |ui| {
                let ctx = ui.ctx();
                gui.text_fit.begin_frame(ctx, frame == 1);
                gui.no_cache = None;
                if frame == 1 {
                    // This frame's budget is already spent.
                    gui.text_fit.spent = [Duration::from_secs(1); 2];
                }
                let mut walk = Walk { gui: &mut gui, ctx, input: &mut input, items: Vec::new(), hits: Vec::new(), seq: 0, boxes: Vec::new(), global_z: false, abs_offset: [0.0; 2], screen: None, fullscreen_ext: None, cur: Ref::none(), rec: Vec::new(), replaying: 0, clip_stack: Vec::new(), table_cells: HashMap::new() };
                walk.children(holder, rect, Down { aff: Aff::ID, clip: rect, alpha: 1.0, tint: [1.0; 3], scale: 1.0, z: 0, turn: 0.0 });
                assert_eq!(texts(&walk.items), 1, "frame {frame}: the label's text is drawn");
                if frame == 1 {
                    assert_eq!(walk.gui.no_cache, Some("text deferred"));
                    assert_eq!(walk.gui.text_fit.take_deferred(), 1);
                }
            });
            out.textures_delta.clear();
        }
    }

    /// An AutomaticSize XY bubble of no size with a UISizeConstraint and two
    /// wrapped labels sized by Scale on X (ExpChat's translation notice):
    /// the labels wrap at MaxSize less the padding, and the bubble is as
    /// tall as they are at that width, not a character per line.
    #[test]
    fn automatic_xy_bubble_wraps_at_its_max_width() {
        let mut doc = Document::new_place();
        let root = doc.dom.root_ref();
        let holder = doc.dom.insert(root, InstanceBuilder::new("Frame"));
        let bubble = doc.dom.insert(holder, InstanceBuilder::new("Frame")
            .with_property("Size", UDim2::new(UDim::new(0.0, 0), UDim::new(0.0, 0)))
            .with_property("AutomaticSize", Enum::from_u32(3)));
        doc.dom.insert(bubble, InstanceBuilder::new("UIListLayout")
            .with_property("Padding", UDim::new(0.0, 10)));
        doc.dom.insert(bubble, InstanceBuilder::new("UISizeConstraint")
            .with_property("MaxSize", Vector2::new(300.0, 400.0)));
        doc.dom.insert(bubble, InstanceBuilder::new("UIPadding")
            .with_property("PaddingLeft", UDim::new(0.0, 10))
            .with_property("PaddingRight", UDim::new(0.0, 10))
            .with_property("PaddingTop", UDim::new(0.0, 10))
            .with_property("PaddingBottom", UDim::new(0.0, 10)));
        let label = |order: i32, text: &str| InstanceBuilder::new("TextLabel")
            .with_property("LayoutOrder", order)
            .with_property("Text", text.to_string())
            .with_property("TextSize", 16.0f32)
            .with_property("TextWrapped", true)
            .with_property("Size", UDim2::new(UDim::new(1.0, 0), UDim::new(0.0, 0)))
            .with_property("AutomaticSize", Enum::from_u32(2));
        let title = doc.dom.insert(bubble, label(0, "Chat translation is on for supported languages"));
        let body = doc.dom.insert(bubble, label(1, &"Messages you send and receive will be translated. ".repeat(2)));
        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(400.0, 800.0));
        let mut input = DrawIn { render_state: None, doc: &doc, cam: &cam, rect, store: &mut store, doc_dir: None, playing: false, fixed_step: true, roots: Default::default() };
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let ctx = ui.ctx();
            let mut walk = Walk { gui: &mut gui, ctx, input: &mut input, items: Vec::new(), hits: Vec::new(), seq: 0, boxes: Vec::new(), global_z: false, abs_offset: [0.0; 2], screen: None, fullscreen_ext: None, cur: Ref::none(), rec: Vec::new(), replaying: 0, clip_stack: Vec::new(), table_cells: HashMap::new() };
            walk.children(holder, rect, Down { aff: Aff::ID, clip: rect, alpha: 1.0, tint: [1.0; 3], scale: 1.0, z: 0, turn: 0.0 });
            let size = |r: Ref| walk.boxes.iter().find(|(k, _)| *k == r).unwrap().1.size;
            let (b, t, m) = (size(bubble), size(title), size(body));
            assert!(b[0] > 200.0 && b[0] <= 300.0, "the bubble grows to its MaxSize at most: {b:?}");
            assert!((t[0] - (b[0] - 20.0)).abs() < 0.5 && (m[0] - (b[0] - 20.0)).abs() < 0.5, "labels take its width: {t:?} {m:?}");
            assert!(t[1] < 80.0 && m[1] < 120.0, "wrapped at that width, not a character per line: {t:?} {m:?}");
            assert!((b[1] - (t[1] + m[1] + 10.0 + 20.0)).abs() < 0.5, "as tall as they are: {b:?} {t:?} {m:?}");
        });
        out.textures_delta.clear();
    }

    /// A wrapped AutomaticSize XY label in an AutomaticSize XY row of no
    /// size, in a column that fills a horizontal list (UIFlexItem Fill):
    /// the label is one line as wide as its text, not a character per line
    /// (a game details page's title).
    #[test]
    fn wrapped_label_in_auto_row_of_a_fill_column() {
        let mut doc = Document::new_place();
        let root = doc.dom.root_ref();
        let holder = doc.dom.insert(root, InstanceBuilder::new("Frame"));
        let item = doc.dom.insert(holder, InstanceBuilder::new("Frame")
            .with_property("Size", UDim2::new(UDim::new(1.0, 0), UDim::new(0.0, 0)))
            .with_property("AutomaticSize", Enum::from_u32(2)));
        doc.dom.insert(item, InstanceBuilder::new("UIListLayout").with_property("FillDirection", Enum::from_u32(0)));
        let auto_xy = |name: &str| InstanceBuilder::new("Frame").with_name(name)
            .with_property("Size", UDim2::new(UDim::new(0.0, 0), UDim::new(0.0, 0)))
            .with_property("AutomaticSize", Enum::from_u32(3));
        let column = doc.dom.insert(item, auto_xy("ContentColumn"));
        doc.dom.insert(column, InstanceBuilder::new("UIListLayout"));
        doc.dom.insert(column, InstanceBuilder::new("UIFlexItem").with_property("FlexMode", Enum::from_u32(3)));
        let row = doc.dom.insert(column, auto_xy("Row"));
        doc.dom.insert(row, InstanceBuilder::new("UIListLayout").with_property("FillDirection", Enum::from_u32(0)));
        let label = doc.dom.insert(row, InstanceBuilder::new("TextLabel")
            .with_property("Text", "A game with a title")
            .with_property("TextSize", 30.0f32)
            .with_property("TextWrapped", true)
            .with_property("AutomaticSize", Enum::from_u32(3)));
        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(900.0, 600.0));
        let mut input = DrawIn { render_state: None, doc: &doc, cam: &cam, rect, store: &mut store, doc_dir: None, playing: false, fixed_step: true, roots: Default::default() };
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let ctx = ui.ctx();
            let mut walk = Walk { gui: &mut gui, ctx, input: &mut input, items: Vec::new(), hits: Vec::new(), seq: 0, boxes: Vec::new(), global_z: false, abs_offset: [0.0; 2], screen: None, fullscreen_ext: None, cur: Ref::none(), rec: Vec::new(), replaying: 0, clip_stack: Vec::new(), table_cells: HashMap::new() };
            walk.children(holder, rect, Down { aff: Aff::ID, clip: rect, alpha: 1.0, tint: [1.0; 3], scale: 1.0, z: 0, turn: 0.0 });
            let size = |r: Ref| walk.boxes.iter().find(|(k, _)| *k == r).unwrap().1.size;
            let (c, l) = (size(column), size(label));
            assert!((c[0] - 900.0).abs() < 0.5, "the column fills the row: {c:?}");
            assert!(l[0] > 150.0 && l[1] < 50.0, "one line as wide as its text: {l:?}");
        });
        out.textures_delta.clear();
    }

    /// A label scrolled far out of its ScrollingFrame draws nothing, yet is
    /// laid out: its box (AbsolutePosition / AbsoluteSize) is where it is.
    #[test]
    fn fully_clipped_label_still_reports_its_box() {
        let mut doc = Document::new_place();
        let root = doc.dom.root_ref();
        let holder = doc.dom.insert(root, InstanceBuilder::new("Frame"));
        let scroll = doc.dom.insert(holder, InstanceBuilder::new("ScrollingFrame")
            .with_property("Size", UDim2::new(UDim::new(0.0, 100), UDim::new(0.0, 100)))
            .with_property("CanvasSize", UDim2::new(UDim::new(0.0, 0), UDim::new(0.0, 1000))));
        let label = doc.dom.insert(scroll, InstanceBuilder::new("TextLabel")
            .with_property("Text", "far down")
            .with_property("Position", UDim2::new(UDim::new(0.0, 0), UDim::new(0.0, 500)))
            .with_property("Size", UDim2::new(UDim::new(0.0, 80), UDim::new(0.0, 20))));
        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(900.0, 600.0));
        let mut input = DrawIn { render_state: None, doc: &doc, cam: &cam, rect, store: &mut store, doc_dir: None, playing: false, fixed_step: true, roots: Default::default() };
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let ctx = ui.ctx();
            let mut walk = Walk { gui: &mut gui, ctx, input: &mut input, items: Vec::new(), hits: Vec::new(), seq: 0, boxes: Vec::new(), global_z: false, abs_offset: [0.0; 2], screen: None, fullscreen_ext: None, cur: Ref::none(), rec: Vec::new(), replaying: 0, clip_stack: Vec::new(), table_cells: HashMap::new() };
            walk.children(holder, rect, Down { aff: Aff::ID, clip: rect, alpha: 1.0, tint: [1.0; 3], scale: 1.0, z: 0, turn: 0.0 });
            let b = walk.boxes.iter().find(|(k, _)| *k == label).expect("the label's box").1;
            assert!((b.pos[1] - 500.0).abs() < 0.5 && (b.size[0] - 80.0).abs() < 0.5, "{b:?}");
            assert!(walk.items.iter().all(|i| i.by != label), "drew the clipped label");
            assert!(walk.items.iter().any(|i| i.by == scroll), "the frame itself draws");
        });
        out.textures_delta.clear();
    }

    /// SizeConstraint RelativeYY / RelativeXX: both scales take the parent's
    /// height / width (DataStore Editor's check box: a 0.6-of-the-row square).
    #[test]
    fn size_constraint_relative_axes() {
        let mut doc = Document::new_place();
        let root = doc.dom.root_ref();
        let parent = doc.dom.insert(root, InstanceBuilder::new("Frame"));
        let yy = doc.dom.insert(parent, InstanceBuilder::new("Frame")
            .with_property("Size", UDim2::new(UDim::new(0.6, 0), UDim::new(1.0, 0)))
            .with_property("SizeConstraint", Enum::from_u32(2)));
        let xx = doc.dom.insert(parent, InstanceBuilder::new("Frame")
            .with_property("Size", UDim2::new(UDim::new(0.5, 0), UDim::new(0.25, 0)))
            .with_property("SizeConstraint", Enum::from_u32(1)));
        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(200.0, 30.0));
        let mut input = DrawIn { render_state: None, doc: &doc, cam: &cam, rect, store: &mut store, doc_dir: None, playing: false, fixed_step: true, roots: Default::default() };
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let ctx = ui.ctx();
            let mut walk = Walk { gui: &mut gui, ctx, input: &mut input, items: Vec::new(), hits: Vec::new(), seq: 0, boxes: Vec::new(), global_z: false, abs_offset: [0.0; 2], screen: None, fullscreen_ext: None, cur: Ref::none(), rec: Vec::new(), replaying: 0, clip_stack: Vec::new(), table_cells: HashMap::new() };
            walk.children(parent, rect, Down { aff: Aff::ID, clip: rect, alpha: 1.0, tint: [1.0; 3], scale: 1.0, z: 0, turn: 0.0 });
            let size = |r: Ref| walk.boxes.iter().find(|(k, _)| *k == r).unwrap().1.size;
            let a = size(yy);
            assert!((a[0] - 18.0).abs() < 0.01 && (a[1] - 30.0).abs() < 0.01, "RelativeYY {a:?}");
            let b = size(xx);
            assert!((b[0] - 100.0).abs() < 0.01 && (b[1] - 50.0).abs() < 0.01, "RelativeXX {b:?}");
        });
        out.textures_delta.clear();
    }

    /// A ScrollingFrame's recorded canvas can be worked out again for a new
    /// CanvasSize (a glide re-reads its range each frame, before the next
    /// layout): the same CanvasSize gives the laid-out canvas, padding
    /// included; a smaller one shrinks it, never below the content area;
    /// an AutomaticCanvasSize axis keeps what its children hold.
    #[test]
    fn scrolling_frame_canvas_for_new_canvas_size() {
        let mut doc = Document::new_place();
        let root = doc.dom.root_ref();
        let parent = doc.dom.insert(root, InstanceBuilder::new("Frame"));
        let sf = doc.dom.insert(parent, InstanceBuilder::new("ScrollingFrame")
            .with_property("Size", UDim2::new(UDim::new(0.0, 100), UDim::new(0.0, 100)))
            .with_property("CanvasSize", UDim2::new(UDim::new(0.0, 0), UDim::new(0.0, 400))));
        doc.dom.insert(sf, InstanceBuilder::new("UIPadding")
            .with_property("PaddingTop", UDim::new(0.0, 5))
            .with_property("PaddingBottom", UDim::new(0.0, 5)));
        let auto = doc.dom.insert(parent, InstanceBuilder::new("ScrollingFrame")
            .with_property("Size", UDim2::new(UDim::new(0.0, 100), UDim::new(0.0, 100)))
            .with_property("CanvasSize", UDim2::new(UDim::new(0.0, 0), UDim::new(0.0, 0)))
            .with_property("AutomaticCanvasSize", Enum::from_u32(2)));
        doc.dom.insert(auto, InstanceBuilder::new("Frame")
            .with_property("Size", UDim2::new(UDim::new(0.0, 50), UDim::new(0.0, 250))));
        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(300.0, 300.0));
        let mut input = DrawIn { render_state: None, doc: &doc, cam: &cam, rect, store: &mut store, doc_dir: None, playing: false, fixed_step: true, roots: Default::default() };
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let ctx = ui.ctx();
            let mut walk = Walk { gui: &mut gui, ctx, input: &mut input, items: Vec::new(), hits: Vec::new(), seq: 0, boxes: Vec::new(), global_z: false, abs_offset: [0.0; 2], screen: None, fullscreen_ext: None, cur: Ref::none(), rec: Vec::new(), replaying: 0, clip_stack: Vec::new(), table_cells: HashMap::new() };
            walk.children(parent, rect, Down { aff: Aff::ID, clip: rect, alpha: 1.0, tint: [1.0; 3], scale: 1.0, z: 0, turn: 0.0 });
            let b = walk.boxes.iter().find(|(k, _)| *k == sf).unwrap().1;
            let laid = b.canvas.unwrap();
            assert_eq!(b.canvas_for([0.0, 0.0, 0.0, 400.0]), Some(laid), "same CanvasSize");
            assert!((laid[1] - 400.0).abs() < 0.01, "UIPadding is inside the canvas: {laid:?}");
            let small = b.canvas_for([0.0, 0.0, 0.0, 160.0]).unwrap();
            assert!((small[1] - 160.0).abs() < 0.01, "shrunk: {small:?}");
            let tiny = b.canvas_for([0.0, 0.0, 0.0, 10.0]).unwrap();
            assert!((tiny[1] - 100.0).abs() < 0.01, "never below the frame: {tiny:?}");
            let a = walk.boxes.iter().find(|(k, _)| *k == auto).unwrap().1;
            let held = a.canvas_for([0.0, 0.0, 0.0, 0.0]).unwrap();
            assert!((held[1] - 250.0).abs() < 0.01 && Some(held) == a.canvas, "automatic Y holds its child: {held:?}");
        });
        out.textures_delta.clear();
    }

    #[test]
    fn table_layout_row_and_col_major_fill_empty() {
        let mut doc = Document::new_place();
        let root = doc.dom.root_ref();
        let make_table = |doc: &mut Document, major_axis: u32, fc: bool, fr: bool| {
            let tbl = doc.dom.insert(root, InstanceBuilder::new("Frame"));
            let lay = doc.dom.insert(tbl, InstanceBuilder::new("UITableLayout")
                .with_property("MajorAxis", Enum::from_u32(major_axis))
                .with_property("FillEmptySpaceColumns", fc)
                .with_property("FillEmptySpaceRows", fr)
                .with_property("Padding", UDim2::new(UDim::new(0.0, 4), UDim::new(0.0, 6)))
                .with_property("SortOrder", Enum::from_u32(2)));
            let r1 = doc.dom.insert(tbl, InstanceBuilder::new("Frame").with_property("LayoutOrder", 1i32));
            let c11 = doc.dom.insert(r1, InstanceBuilder::new("Frame").with_property("LayoutOrder", 1i32)
                .with_property("Size", UDim2::new(UDim::new(0.0, 50), UDim::new(0.0, 35))));
            let c12 = doc.dom.insert(r1, InstanceBuilder::new("Frame").with_property("LayoutOrder", 2i32)
                .with_property("Size", UDim2::new(UDim::new(0.0, 60), UDim::new(0.0, 20))));
            let r2 = doc.dom.insert(tbl, InstanceBuilder::new("Frame").with_property("LayoutOrder", 2i32));
            let c21 = doc.dom.insert(r2, InstanceBuilder::new("Frame").with_property("LayoutOrder", 1i32)
                .with_property("Size", UDim2::new(UDim::new(0.0, 30), UDim::new(0.0, 40))));
            (tbl, lay, r1, c11, c12, r2, c21)
        };
        let (t_row, l_row, _, rc11, rc12, _, rc21) = make_table(&mut doc, 0, true, false);
        let (t_col, l_col, _, cc11, _, cc2, cc21) = make_table(&mut doc, 1, false, true);
        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(220.0, 140.0));
        let mut input = DrawIn { render_state: None, doc: &doc, cam: &cam, rect, store: &mut store, doc_dir: None, playing: false, fixed_step: true, roots: Default::default() };
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let ctx = ui.ctx();
            let mut walk = Walk { gui: &mut gui, ctx, input: &mut input, items: Vec::new(), hits: Vec::new(), seq: 0, boxes: Vec::new(), global_z: false, abs_offset: [0.0; 2], screen: None, fullscreen_ext: None, cur: Ref::none(), rec: Vec::new(), replaying: 0, clip_stack: Vec::new(), table_cells: HashMap::new() };
            let dn = Down { aff: Aff::ID, clip: rect, alpha: 1.0, tint: [1.0; 3], scale: 1.0, z: 0, turn: 0.0 };
            walk.children(t_row, rect, dn);
            walk.children(t_col, rect, dn);
            let b = |r: Ref| walk.boxes.iter().find(|(k, _)| *k == r).unwrap().1;
            // RowMajor FC=true: avail_w = 220 - 4 = 216, col_w = [50, 60] scaled by 216/110.
            assert!((b(l_row).size[0] - 220.0).abs() < 0.01 && (b(l_row).size[1] - 81.0).abs() < 0.01);
            assert!((b(rc11).size[0] - 50.0 * 216.0 / 110.0).abs() < 0.02);
            assert!((b(rc12).size[0] - 60.0 * 216.0 / 110.0).abs() < 0.02);
            assert!((b(rc21).size[1] - 40.0).abs() < 0.01);
            // ColumnMajor FR=true scales the major (strip/column) axis: [60, 30] -> avail 216.
            assert!((b(l_col).size[0] - 220.0).abs() < 0.01);
            assert!((b(cc11).size[0] - 60.0 * 216.0 / 90.0).abs() < 0.02);
            assert!((b(cc2).size[0] - 30.0 * 216.0 / 90.0).abs() < 0.02);
            assert!((b(cc21).size[0] - 30.0 * 216.0 / 90.0).abs() < 0.02);
        });
        out.textures_delta.clear();
    }

    #[test]
    fn grid_start_corners_and_constraints() {
        let mut doc = Document::new_place();
        let root = doc.dom.root_ref();
        let parent = doc.dom.insert(root, InstanceBuilder::new("Frame"));
        let lay = doc.dom.insert(parent, InstanceBuilder::new("UIGridLayout")
            .with_property("CellSize", UDim2::new(UDim::new(0.4, 0), UDim::new(0.8, 0)))
            .with_property("CellPadding", UDim2::new(UDim::new(0.0, 5), UDim::new(0.0, 5)))
            .with_property("StartCorner", Enum::from_u32(3)) // BottomRight
            .with_property("SortOrder", Enum::from_u32(2)));
        doc.dom.insert(lay, InstanceBuilder::new("UIAspectRatioConstraint")
            .with_property("AspectRatio", 2.0f32)
            .with_property("AspectType", Enum::from_u32(0)));
        let i1 = doc.dom.insert(parent, InstanceBuilder::new("Frame").with_property("LayoutOrder", 1i32));
        let i2 = doc.dom.insert(parent, InstanceBuilder::new("Frame").with_property("LayoutOrder", 2i32));
        let i3 = doc.dom.insert(parent, InstanceBuilder::new("Frame").with_property("LayoutOrder", 3i32));
        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(200.0, 140.0));
        let mut input = DrawIn { render_state: None, doc: &doc, cam: &cam, rect, store: &mut store, doc_dir: None, playing: false, fixed_step: true, roots: Default::default() };
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let ctx = ui.ctx();
            let mut walk = Walk { gui: &mut gui, ctx, input: &mut input, items: Vec::new(), hits: Vec::new(), seq: 0, boxes: Vec::new(), global_z: false, abs_offset: [0.0; 2], screen: None, fullscreen_ext: None, cur: Ref::none(), rec: Vec::new(), replaying: 0, clip_stack: Vec::new(), table_cells: HashMap::new() };
            walk.children(parent, rect, Down { aff: Aff::ID, clip: rect, alpha: 1.0, tint: [1.0; 3], scale: 1.0, z: 0, turn: 0.0 });
            let b = |r: Ref| walk.boxes.iter().find(|(k, _)| *k == r).unwrap().1;
            // Cell 80x112 aspect-fit 2:1 -> 80x40; 2x2 grid; BottomRight puts i1 at (85,45), i2 at (0,45), i3 at (85,0).
            assert_eq!(b(lay).window, Some([80.0, 40.0]));
            assert_eq!(b(lay).canvas, Some([2.0, 2.0]));
            assert!((b(i1).pos[0] - 85.0).abs() < 0.01 && (b(i1).pos[1] - 45.0).abs() < 0.01);
            assert!((b(i2).pos[0] - 0.0).abs() < 0.01 && (b(i2).pos[1] - 45.0).abs() < 0.01);
            assert!((b(i3).pos[0] - 85.0).abs() < 0.01 && (b(i3).pos[1] - 0.0).abs() < 0.01);
        });
        out.textures_delta.clear();
    }

    #[test]
    fn constraints_order_and_padding_overflow() {
        let mut doc = Document::new_place();
        let root = doc.dom.root_ref();
        let page = doc.dom.insert(root, InstanceBuilder::new("Frame"));
        // MinSize > MaxSize ignored.
        let min_gt_max = doc.dom.insert(page, InstanceBuilder::new("Frame")
            .with_property("Size", UDim2::new(UDim::new(0.0, 100), UDim::new(0.0, 100))));
        doc.dom.insert(min_gt_max, InstanceBuilder::new("UISizeConstraint")
            .with_property("MinSize", Vector2::new(120.0, 90.0))
            .with_property("MaxSize", Vector2::new(60.0, 50.0)));
        // ScaleWithParentSize clamped to parent (200x120) preserving 0.5 ratio -> 60x120.
        let scale_ar = doc.dom.insert(page, InstanceBuilder::new("Frame")
            .with_property("Size", UDim2::new(UDim::new(0.0, 100), UDim::new(0.0, 100))));
        doc.dom.insert(scale_ar, InstanceBuilder::new("UIAspectRatioConstraint")
            .with_property("AspectRatio", 0.5f32)
            .with_property("AspectType", Enum::from_u32(1))
            .with_property("DominantAxis", Enum::from_u32(0)));
        // AutomaticSize runs before UISizeConstraint: child 150x80 is clamped to MaxSize 90x50.
        let auto_sc = doc.dom.insert(page, InstanceBuilder::new("Frame")
            .with_property("AutomaticSize", Enum::from_u32(3)));
        doc.dom.insert(auto_sc, InstanceBuilder::new("UISizeConstraint")
            .with_property("MinSize", Vector2::new(40.0, 30.0))
            .with_property("MaxSize", Vector2::new(90.0, 50.0)));
        doc.dom.insert(auto_sc, InstanceBuilder::new("Frame")
            .with_property("Size", UDim2::new(UDim::new(0.0, 150), UDim::new(0.0, 80))));
        // UIPadding overflow flips rect cleanly: 100x60 with L=70,R=70,T=40,B=40 -> pos(30,20) size(40,20).
        let pad_box = doc.dom.insert(page, InstanceBuilder::new("Frame")
            .with_property("Size", UDim2::new(UDim::new(0.0, 100), UDim::new(0.0, 60))));
        doc.dom.insert(pad_box, InstanceBuilder::new("UIPadding")
            .with_property("PaddingLeft", UDim::new(0.0, 70))
            .with_property("PaddingRight", UDim::new(0.0, 70))
            .with_property("PaddingTop", UDim::new(0.0, 40))
            .with_property("PaddingBottom", UDim::new(0.0, 40)));
        let inside = doc.dom.insert(pad_box, InstanceBuilder::new("Frame")
            .with_property("Size", UDim2::new(UDim::new(1.0, 0), UDim::new(1.0, 0))));
        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(200.0, 120.0));
        let mut input = DrawIn { render_state: None, doc: &doc, cam: &cam, rect, store: &mut store, doc_dir: None, playing: false, fixed_step: true, roots: Default::default() };
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let ctx = ui.ctx();
            let mut walk = Walk { gui: &mut gui, ctx, input: &mut input, items: Vec::new(), hits: Vec::new(), seq: 0, boxes: Vec::new(), global_z: false, abs_offset: [0.0; 2], screen: None, fullscreen_ext: None, cur: Ref::none(), rec: Vec::new(), replaying: 0, clip_stack: Vec::new(), table_cells: HashMap::new() };
            walk.children(page, rect, Down { aff: Aff::ID, clip: rect, alpha: 1.0, tint: [1.0; 3], scale: 1.0, z: 0, turn: 0.0 });
            let b = |r: Ref| walk.boxes.iter().find(|(k, _)| *k == r).unwrap().1;
            assert_eq!(b(min_gt_max).size, [100.0, 100.0]);
            assert!((b(scale_ar).size[0] - 60.0).abs() < 0.01 && (b(scale_ar).size[1] - 120.0).abs() < 0.01);
            assert_eq!(b(auto_sc).size, [150.0, 80.0]);
            assert_eq!(b(inside).pos, [30.0, 20.0]);
            assert_eq!(b(inside).size, [40.0, 20.0]);
        });
        out.textures_delta.clear();
    }

    /// A UIScale of 0 (a GUI tweened in from nothing) over a UISizeConstraint
    /// left at its infinite MaxSize: infinity × 0 is NaN, which `clamp`
    /// panicked on (issue #43). Everything under it is 0 × 0.
    #[test]
    fn size_constraint_under_zero_uiscale() {
        let mut doc = Document::new_place();
        let root = doc.dom.root_ref();
        let page = doc.dom.insert(root, InstanceBuilder::new("Frame"));
        let popup = doc.dom.insert(page, InstanceBuilder::new("Frame")
            .with_property("Size", UDim2::new(UDim::new(0.0, 100), UDim::new(0.0, 60))));
        doc.dom.insert(popup, InstanceBuilder::new("UIScale").with_property("Scale", 0.0f32));
        let inner = doc.dom.insert(popup, InstanceBuilder::new("Frame")
            .with_property("Size", UDim2::new(UDim::new(0.0, 80), UDim::new(0.0, 40))));
        doc.dom.insert(inner, InstanceBuilder::new("UISizeConstraint")
            .with_property("MinSize", Vector2::new(10.0, 10.0)));
        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(200.0, 120.0));
        let mut input = DrawIn { render_state: None, doc: &doc, cam: &cam, rect, store: &mut store, doc_dir: None, playing: false, fixed_step: true, roots: Default::default() };
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let ctx = ui.ctx();
            let mut walk = Walk { gui: &mut gui, ctx, input: &mut input, items: Vec::new(), hits: Vec::new(), seq: 0, boxes: Vec::new(), global_z: false, abs_offset: [0.0; 2], screen: None, fullscreen_ext: None, cur: Ref::none(), rec: Vec::new(), replaying: 0, clip_stack: Vec::new(), table_cells: HashMap::new() };
            walk.children(page, rect, Down { aff: Aff::ID, clip: rect, alpha: 1.0, tint: [1.0; 3], scale: 1.0, z: 0, turn: 0.0 });
            let b = |r: Ref| walk.boxes.iter().find(|(k, _)| *k == r).unwrap().1;
            assert_eq!(b(popup).size, [0.0, 0.0]);
            assert_eq!(b(inner).size, [0.0, 0.0]);
        });
        out.textures_delta.clear();
    }

    /// A UIScale below 0 or not a number, over a UISizeConstraint with a
    /// MaxSize: opening such a place closed rustudio.
    #[test]
    fn size_constraint_under_negative_uiscale() {
        for scale in [-1.0f32, -0.05, f32::NAN] {
            let mut doc = Document::new_place();
            let root = doc.dom.root_ref();
            let page = doc.dom.insert(root, InstanceBuilder::new("Frame"));
            let popup = doc.dom.insert(page, InstanceBuilder::new("Frame")
                .with_property("Size", UDim2::new(UDim::new(0.0, 100), UDim::new(0.0, 60))));
            doc.dom.insert(popup, InstanceBuilder::new("UIScale").with_property("Scale", scale));
            let inner = doc.dom.insert(popup, InstanceBuilder::new("Frame")
                .with_property("Size", UDim2::new(UDim::new(0.0, 80), UDim::new(0.0, 40))));
            doc.dom.insert(inner, InstanceBuilder::new("UISizeConstraint")
                .with_property("MinSize", Vector2::new(10.0, 10.0))
                .with_property("MaxSize", Vector2::new(50.0, 50.0)));
            let ctx = egui::Context::default();
            let mut gui = Gui::default();
            let cam = Camera::default();
            let mut store = AssetStore::default();
            let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(200.0, 120.0));
            let mut input = DrawIn { render_state: None, doc: &doc, cam: &cam, rect, store: &mut store, doc_dir: None, playing: false, fixed_step: true, roots: Default::default() };
            let mut out = ctx.run_ui(Default::default(), |ui| {
                let ctx = ui.ctx();
                let mut walk = Walk { gui: &mut gui, ctx, input: &mut input, items: Vec::new(), hits: Vec::new(), seq: 0, boxes: Vec::new(), global_z: false, abs_offset: [0.0; 2], screen: None, fullscreen_ext: None, cur: Ref::none(), rec: Vec::new(), replaying: 0, clip_stack: Vec::new(), table_cells: HashMap::new() };
                walk.children(page, rect, Down { aff: Aff::ID, clip: rect, alpha: 1.0, tint: [1.0; 3], scale: 1.0, z: 0, turn: 0.0 });
                let inner = walk.boxes.iter().find(|(k, _)| *k == inner).unwrap().1;
                // (80 × NaN stays NaN: that one only has to be drawn.)
                if !scale.is_nan() {
                    assert_eq!(inner.size, [0.0, 0.0], "Scale {scale}");
                }
            });
            out.textures_delta.clear();
        }
    }

    #[test]
    fn scrolling_frame_insets_gutter_and_direction() {
        let mut doc = Document::new_place();
        let root = doc.dom.root_ref();
        let parent = doc.dom.insert(root, InstanceBuilder::new("Frame"));
        let sf = doc.dom.insert(parent, InstanceBuilder::new("ScrollingFrame")
            .with_property("Size", UDim2::new(UDim::new(0.0, 180), UDim::new(0.0, 100)))
            .with_property("CanvasSize", UDim2::new(UDim::new(0.0, 0), UDim::new(0.0, 300)))
            .with_property("ScrollBarThickness", 16i32)
            .with_property("VerticalScrollBarInset", Enum::from_u32(2))
            .with_property("VerticalScrollBarPosition", Enum::from_u32(1)));
        let child = doc.dom.insert(sf, InstanceBuilder::new("Frame")
            .with_property("Size", UDim2::new(UDim::new(1.0, 0), UDim::new(0.5, 0))));
        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(200.0, 120.0));
        let mut input = DrawIn { render_state: None, doc: &doc, cam: &cam, rect, store: &mut store, doc_dir: None, playing: false, fixed_step: true, roots: Default::default() };
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let ctx = ui.ctx();
            let mut walk = Walk { gui: &mut gui, ctx, input: &mut input, items: Vec::new(), hits: Vec::new(), seq: 0, boxes: Vec::new(), global_z: false, abs_offset: [0.0; 2], screen: None, fullscreen_ext: None, cur: Ref::none(), rec: Vec::new(), replaying: 0, clip_stack: Vec::new(), table_cells: HashMap::new() };
            walk.children(parent, rect, Down { aff: Aff::ID, clip: rect, alpha: 1.0, tint: [1.0; 3], scale: 1.0, z: 0, turn: 0.0 });
            let b = |r: Ref| walk.boxes.iter().find(|(k, _)| *k == r).unwrap().1;
            // gutter = 16 + 1 = 17 -> acs = (163, 300), aws = (163, 100), child shifted right by 17.
            assert_eq!(b(sf).canvas, Some([163.0, 300.0]));
            assert_eq!(b(sf).window, Some([163.0, 100.0]));
            assert_eq!(b(child).pos, [17.0, 0.0]);
            assert_eq!(b(child).size, [163.0, 150.0]);
        });
        out.textures_delta.clear();
    }

    #[test]
    fn page_layout_slots_and_circular_wrap() {
        let mut doc = Document::new_place();
        let root = doc.dom.root_ref();
        let parent = doc.dom.insert(root, InstanceBuilder::new("Frame"));
        let lay = doc.dom.insert(parent, InstanceBuilder::new("UIPageLayout")
            .with_property("Padding", UDim::new(0.0, 10))
            .with_property("Circular", true)
            .with_property("SortOrder", Enum::from_u32(2)));
        let p: Vec<Ref> = (1..=4).map(|i| {
            doc.dom.insert(parent, InstanceBuilder::new("Frame")
                .with_property("LayoutOrder", i)
                .with_property("Size", UDim2::new(UDim::new(1.0, 0), UDim::new(1.0, 0))))
        }).collect();
        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(200.0, 120.0));
        let mut input = DrawIn { render_state: None, doc: &doc, cam: &cam, rect, store: &mut store, doc_dir: None, playing: false, fixed_step: true, roots: Default::default() };
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let ctx = ui.ctx();
            let mut walk = Walk { gui: &mut gui, ctx, input: &mut input, items: Vec::new(), hits: Vec::new(), seq: 0, boxes: Vec::new(), global_z: false, abs_offset: [0.0; 2], screen: None, fullscreen_ext: None, cur: Ref::none(), rec: Vec::new(), replaying: 0, clip_stack: Vec::new(), table_cells: HashMap::new() };
            walk.children(parent, rect, Down { aff: Aff::ID, clip: rect, alpha: 1.0, tint: [1.0; 3], scale: 1.0, z: 0, turn: 0.0 });
            let b = |r: Ref| walk.boxes.iter().find(|(k, _)| *k == r).unwrap().1;
            // Default Horizontal, stride = 210, acs = (4*200 + 3*10, 120) = (830, 120).
            // Circular initial (dir=0): slots [0, +1, -2, -1].
            assert_eq!(b(lay).size, [830.0, 120.0]);
            assert_eq!(b(p[0]).pos[0], 0.0);
            assert_eq!(b(p[1]).pos[0], 210.0);
            assert_eq!(b(p[2]).pos[0], -420.0);
            assert_eq!(b(p[3]).pos[0], -210.0);
        });
        out.textures_delta.clear();
    }

    #[test]
    fn list_flex_shrink_and_size_constraint_clamp() {
        let mut doc = Document::new_place();
        let root = doc.dom.root_ref();
        let parent = doc.dom.insert(root, InstanceBuilder::new("Frame"));
        doc.dom.insert(parent, InstanceBuilder::new("UIListLayout")
            .with_property("FillDirection", Enum::from_u32(0))
            .with_property("SortOrder", Enum::from_u32(2)));
        let a = doc.dom.insert(parent, InstanceBuilder::new("Frame").with_property("LayoutOrder", 1i32)
            .with_property("Size", UDim2::new(UDim::new(0.0, 100), UDim::new(0.0, 20))));
        doc.dom.insert(a, InstanceBuilder::new("UIFlexItem").with_property("FlexMode", Enum::from_u32(2)));
        doc.dom.insert(a, InstanceBuilder::new("UISizeConstraint")
            .with_property("MinSize", Vector2::new(80.0, 0.0))
            .with_property("MaxSize", Vector2::new(200.0, 200.0)));
        let b_ref = doc.dom.insert(parent, InstanceBuilder::new("Frame").with_property("LayoutOrder", 2i32)
            .with_property("Size", UDim2::new(UDim::new(0.0, 100), UDim::new(0.0, 20))));
        doc.dom.insert(b_ref, InstanceBuilder::new("UIFlexItem").with_property("FlexMode", Enum::from_u32(2)));
        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(140.0, 40.0));
        let mut input = DrawIn { render_state: None, doc: &doc, cam: &cam, rect, store: &mut store, doc_dir: None, playing: false, fixed_step: true, roots: Default::default() };
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let ctx = ui.ctx();
            let mut walk = Walk { gui: &mut gui, ctx, input: &mut input, items: Vec::new(), hits: Vec::new(), seq: 0, boxes: Vec::new(), global_z: false, abs_offset: [0.0; 2], screen: None, fullscreen_ext: None, cur: Ref::none(), rec: Vec::new(), replaying: 0, clip_stack: Vec::new(), table_cells: HashMap::new() };
            walk.children(parent, rect, Down { aff: Aff::ID, clip: rect, alpha: 1.0, tint: [1.0; 3], scale: 1.0, z: 0, turn: 0.0 });
            let bx = |r: Ref| walk.boxes.iter().find(|(k, _)| *k == r).unwrap().1;
            // Overflow = 60: `a` hits MinSize 80 (shrinks 20), `b` absorbs remaining 40 -> 60.
            assert!((bx(a).size[0] - 80.0).abs() < 0.01);
            assert!((bx(b_ref).size[0] - 60.0).abs() < 0.01);
        });
        out.textures_delta.clear();
    }

    #[test]
    fn hide_core_gui_hides_core_ui_while_keeping_player_gui() {
        use rbx_dom_weak::InstanceBuilder;
        use rbx_dom_weak::types::{UDim, UDim2};
        let mut doc = Document::new_place();
        let root = doc.dom.root_ref();
        let players = doc.find_child(root, "Players").unwrap_or_else(|| doc.dom.insert(root, InstanceBuilder::new("Players")));
        let lp = doc.dom.insert(players, InstanceBuilder::new("Player").with_name("Local"));
        doc.dom.get_by_ref_mut(players).unwrap().properties.insert("LocalPlayer".into(), Variant::Ref(lp));
        let pg = doc.dom.insert(lp, InstanceBuilder::new("PlayerGui").with_name("PlayerGui"));
        let game_sg = doc.dom.insert(pg, InstanceBuilder::new("ScreenGui").with_name("GameHud"));
        let game_frame = doc.dom.insert(
            game_sg,
            InstanceBuilder::new("Frame")
                .with_name("HudFrame")
                .with_property("Size", UDim2::new(UDim::new(0.0, 120), UDim::new(0.0, 40))),
        );
        let core = doc.find_child(root, "CoreGui").unwrap_or_else(|| doc.dom.insert(root, InstanceBuilder::new("CoreGui")));
        let topbar_sg = doc.dom.insert(core, InstanceBuilder::new("ScreenGui").with_name("TopBarApp"));
        let topbar_frame = doc.dom.insert(
            topbar_sg,
            InstanceBuilder::new("Frame")
                .with_name("TopBarFrame")
                .with_property("Size", UDim2::new(UDim::new(0.0, 96), UDim::new(0.0, 44))),
        );

        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 600.0));

        // Default: both PlayerGui and CoreGui are drawn.
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let painter = ui.painter_at(rect);
            gui.draw(ui.ctx(), &painter, DrawIn {
                render_state: None,
                doc: &doc,
                cam: &cam,
                rect,
                store: &mut store,
                doc_dir: None,
                playing: true,
                fixed_step: true,
                roots: Roots::View,
            });
        });
        out.textures_delta.clear();
        assert!(gui.layout.contains_key(&game_frame), "PlayerGui frame should be laid out");
        assert!(gui.layout.contains_key(&topbar_frame), "CoreGui frame should be laid out when shown");

        // Hidden: CoreGui is omitted and pruned from layout while PlayerGui remains.
        gui.hide_core_gui = true;
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let painter = ui.painter_at(rect);
            gui.draw(ui.ctx(), &painter, DrawIn {
                render_state: None,
                doc: &doc,
                cam: &cam,
                rect,
                store: &mut store,
                doc_dir: None,
                playing: true,
                fixed_step: true,
                roots: Roots::View,
            });
        });
        out.textures_delta.clear();
        assert!(gui.layout.contains_key(&game_frame), "PlayerGui frame should remain visible");
        assert!(!gui.layout.contains_key(&topbar_frame), "CoreGui frame should be hidden");

        // Toggled back on: CoreGui returns immediately.
        gui.hide_core_gui = false;
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let painter = ui.painter_at(rect);
            gui.draw(ui.ctx(), &painter, DrawIn {
                render_state: None,
                doc: &doc,
                cam: &cam,
                rect,
                store: &mut store,
                doc_dir: None,
                playing: true,
                fixed_step: true,
                roots: Roots::View,
            });
        });
        out.textures_delta.clear();
        assert!(gui.layout.contains_key(&game_frame));
        assert!(gui.layout.contains_key(&topbar_frame), "CoreGui frame should return when re-enabled");
    }

    /// A place with a local player's PlayerGui, and one frame of drawing it.
    fn player_gui_doc() -> (Document, Ref) {
        use rbx_dom_weak::InstanceBuilder;
        let mut doc = Document::new_place();
        let root = doc.dom.root_ref();
        let players = doc.find_child(root, "Players").unwrap_or_else(|| doc.dom.insert(root, InstanceBuilder::new("Players")));
        let lp = doc.dom.insert(players, InstanceBuilder::new("Player").with_name("Local"));
        doc.dom.get_by_ref_mut(players).unwrap().properties.insert("LocalPlayer".into(), Variant::Ref(lp));
        let pg = doc.dom.insert(lp, InstanceBuilder::new("PlayerGui").with_name("PlayerGui"));
        (doc, pg)
    }

    fn draw_once(gui: &mut Gui, doc: &Document) {
        let ctx = egui::Context::default();
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 600.0));
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let painter = ui.painter_at(rect);
            gui.draw(ui.ctx(), &painter, DrawIn {
                render_state: None,
                doc,
                cam: &cam,
                rect,
                store: &mut store,
                doc_dir: None,
                playing: true,
                fixed_step: true,
                roots: Roots::View,
            });
        });
        out.textures_delta.clear();
    }

    /// AnchorPoint places as if clamped to [0, 1]: a crosshair pip with
    /// AnchorPoint (2, 1) sits where (1, 1) puts it, as in a Roblox client.
    #[test]
    fn anchor_point_past_one_places_as_one() {
        use rbx_dom_weak::InstanceBuilder;
        use rbx_dom_weak::types::{UDim, UDim2, Vector2};
        let (mut doc, pg) = player_gui_doc();
        let sg = doc.dom.insert(pg, InstanceBuilder::new("ScreenGui"));
        let pip = doc.dom.insert(sg, InstanceBuilder::new("Frame")
            .with_property("Position", UDim2::new(UDim::new(0.0, 50), UDim::new(0.0, 100)))
            .with_property("Size", UDim2::new(UDim::new(0.0, 15), UDim::new(0.0, 2)))
            .with_property("AnchorPoint", Vector2::new(2.0, 1.0)));
        let mut gui = Gui::default();
        draw_once(&mut gui, &doc);
        let b = gui.layout.get(&pip).expect("pip laid out");
        assert!((b.pos[0] - 35.0).abs() < 0.01, "left edge {} (AnchorPoint X 2 as 1: 50 - 15)", b.pos[0]);
    }

    /// A UIListLayout's child doesn't turn by its Rotation; its unlaid
    /// sibling does (Studio: AbsoluteRotation 0 and 45).
    #[test]
    fn a_layout_child_does_not_turn() {
        use rbx_dom_weak::InstanceBuilder;
        use rbx_dom_weak::types::{UDim, UDim2};
        let (mut doc, pg) = player_gui_doc();
        let sg = doc.dom.insert(pg, InstanceBuilder::new("ScreenGui"));
        let row = doc.dom.insert(sg, InstanceBuilder::new("Frame")
            .with_property("Size", UDim2::new(UDim::new(0.0, 200), UDim::new(0.0, 50))));
        doc.dom.insert(row, InstanceBuilder::new("UIListLayout"));
        let size = UDim2::new(UDim::new(0.0, 20), UDim::new(0.0, 20));
        let laid = doc.dom.insert(row, InstanceBuilder::new("ImageLabel").with_property("Size", size).with_property("Rotation", 45.0f32));
        let free = doc.dom.insert(sg, InstanceBuilder::new("ImageLabel").with_property("Size", size).with_property("Rotation", 45.0f32));
        let mut gui = Gui::default();
        draw_once(&mut gui, &doc);
        assert_eq!(gui.layout.get(&laid).expect("laid").rot, 0.0);
        assert!((gui.layout.get(&free).expect("free").rot - 45.0).abs() < 1e-3);
    }

    /// ScreenGuis of one DisplayOrder: the one enabled last draws on top, even
    /// when it came into the PlayerGui first (a game's menu over its HUD).
    #[test]
    fn screen_gui_enabled_last_draws_on_top_of_its_display_order() {
        use rbx_dom_weak::InstanceBuilder;
        let (mut doc, pg) = player_gui_doc();
        let menu = doc.dom.insert(pg, InstanceBuilder::new("ScreenGui").with_name("Menu").with_property("Enabled", false));
        let hud = doc.dom.insert(pg, InstanceBuilder::new("ScreenGui").with_name("Hud"));
        let mut gui = Gui::default();
        draw_once(&mut gui, &doc);
        doc.dom.get_by_ref_mut(menu).unwrap().properties.insert("Enabled".into(), Variant::Bool(true));
        draw_once(&mut gui, &doc);
        let at = |r: Ref| gui.layout_roots.iter().position(|g| *g == r).expect("drawn");
        assert!(at(menu) > at(hud), "menu under the HUD: {:?}", gui.layout_roots);
    }

    #[test]
    fn canvas_group_clips_descendants_even_when_clips_descendants_is_false() {
        use rbx_dom_weak::InstanceBuilder;
        use rbx_dom_weak::types::{UDim, UDim2};
        let mut doc = Document::new_place();
        let root = doc.dom.root_ref();
        let sg_parent = doc.find_child(root, "StarterGui").unwrap();
        let screen = doc.dom.insert(sg_parent, InstanceBuilder::new("ScreenGui"));
        let cg = doc.dom.insert(
            screen,
            InstanceBuilder::new("CanvasGroup")
                .with_property("Position", UDim2::new(UDim::new(0.0, 20), UDim::new(0.0, 30)))
                .with_property("Size", UDim2::new(UDim::new(0.0, 100), UDim::new(0.0, 80)))
                .with_property("ClipsDescendants", false),
        );
        let overflow = doc.dom.insert(
            cg,
            InstanceBuilder::new("Frame")
                .with_property("Position", UDim2::new(UDim::new(0.0, 80), UDim::new(0.0, 50)))
                .with_property("Size", UDim2::new(UDim::new(0.0, 90), UDim::new(0.0, 70))),
        );
        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 600.0));
        let mut input = DrawIn { render_state: None, doc: &doc, cam: &cam, rect, store: &mut store, doc_dir: None, playing: false, fixed_step: true, roots: Default::default() };
        let mut child_clip = None;
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let mut walk = Walk { gui: &mut gui, ctx: ui.ctx(), input: &mut input, items: Vec::new(), hits: Vec::new(), seq: 0, boxes: Vec::new(), global_z: false, abs_offset: [0.0; 2], screen: None, fullscreen_ext: None, cur: Ref::none(), rec: Vec::new(), replaying: 0, clip_stack: Vec::new(), table_cells: HashMap::new() };
            walk.children(screen, rect, Down { clip: rect, aff: Aff::ID, scale: 1.0, z: 0, alpha: 1.0, tint: [1.0; 3], turn: 0.0 });
            child_clip = walk.hits.iter().find(|h| h.r == overflow).and_then(|h| h.clip);
        });
        out.textures_delta.clear();
        assert_eq!(
            child_clip,
            Some(Rect::from_min_size(Pos2::new(20.0, 30.0), egui::vec2(100.0, 80.0))),
            "CanvasGroup must clip descendants to its bounds even with ClipsDescendants=false",
        );
    }

    #[test]
    fn textbox_placeholder_does_not_expand_automatic_size_x() {
        use rbx_dom_weak::InstanceBuilder;
        use rbx_dom_weak::types::{Enum, UDim, UDim2};
        let mut doc = Document::new_place();
        let root = doc.dom.root_ref();
        let sg_parent = doc.find_child(root, "StarterGui").unwrap();
        let screen = doc.dom.insert(sg_parent, InstanceBuilder::new("ScreenGui"));
        let container = doc.dom.insert(
            screen,
            InstanceBuilder::new("Frame")
                .with_property("Size", UDim2::new(UDim::new(0.0, 74), UDim::new(0.0, 32))),
        );
        let tb = doc.dom.insert(
            container,
            InstanceBuilder::new("TextBox")
                .with_property("Size", UDim2::new(UDim::new(1.0, 0), UDim::new(1.0, 0)))
                .with_property("AutomaticSize", Enum::from_u32(3)) // XY
                .with_property("Text", "")
                .with_property("PlaceholderText", "Tap here to chat with everyone"),
        );
        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(400.0, 300.0));
        let mut input = DrawIn { render_state: None, doc: &doc, cam: &cam, rect, store: &mut store, doc_dir: None, playing: false, fixed_step: true, roots: Default::default() };
        let mut tb_w = 0.0;
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let mut walk = Walk { gui: &mut gui, ctx: ui.ctx(), input: &mut input, items: Vec::new(), hits: Vec::new(), seq: 0, boxes: Vec::new(), global_z: false, abs_offset: [0.0; 2], screen: None, fullscreen_ext: None, cur: Ref::none(), rec: Vec::new(), replaying: 0, clip_stack: Vec::new(), table_cells: HashMap::new() };
            walk.children(screen, rect, Down { clip: rect, aff: Aff::ID, scale: 1.0, z: 0, alpha: 1.0, tint: [1.0; 3], turn: 0.0 });
            tb_w = walk.boxes.iter().find(|(k, _)| *k == tb).unwrap().1.size[0];
        });
        out.textures_delta.clear();
        assert!(
            tb_w <= 74.5,
            "empty TextBox PlaceholderText must not widen AutomaticSize.X past its 74px container (got {tb_w})"
        );
    }

    #[test]
    fn drop_shadow_frame_and_negative_size_styled_button_match_studio() {
        use rbx_dom_weak::InstanceBuilder;
        use rbx_dom_weak::types::{Enum, UDim, UDim2};
        let mut doc = Document::new_place();
        let root = doc.dom.root_ref();
        let sg_parent = doc.find_child(root, "StarterGui").unwrap();
        let screen = doc.dom.insert(sg_parent, InstanceBuilder::new("ScreenGui"));
        let main = doc.dom.insert(
            screen,
            InstanceBuilder::new("Frame")
                .with_property("Position", UDim2::new(UDim::new(0.0, 100), UDim::new(0.0, 50)))
                .with_property("Size", UDim2::new(UDim::new(0.0, 200), UDim::new(0.0, 320)))
                .with_property("Style", Enum::from_u32(6)), // FrameStyle.DropShadow
        );
        let container = doc.dom.insert(
            main,
            InstanceBuilder::new("Frame")
                .with_property("Position", UDim2::new(UDim::new(0.0, 0), UDim::new(0.0, 30)))
                .with_property("Size", UDim2::new(UDim::new(1.0, 0), UDim::new(1.0, -30))),
        );
        let exit = doc.dom.insert(
            main,
            InstanceBuilder::new("TextButton")
                .with_property("Position", UDim2::new(UDim::new(1.0, 12), UDim::new(0.0, -12)))
                .with_property("Size", UDim2::new(UDim::new(0.0, -30), UDim::new(0.0, 30)))
                .with_property("Style", Enum::from_u32(3)) // ButtonStyle.RobloxRoundButton
                .with_property("Text", "X"),
        );
        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 600.0));
        let mut input = DrawIn { render_state: None, doc: &doc, cam: &cam, rect, store: &mut store, doc_dir: None, playing: false, fixed_step: true, roots: Default::default() };
        let mut container_box = GuiBox::default();
        let mut exit_box = GuiBox::default();
        let mut exit_hit_rect = Rect::NOTHING;
        let mut exit_painted = false;
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let mut walk = Walk { gui: &mut gui, ctx: ui.ctx(), input: &mut input, items: Vec::new(), hits: Vec::new(), seq: 0, boxes: Vec::new(), global_z: false, abs_offset: [0.0; 2], screen: None, fullscreen_ext: None, cur: Ref::none(), rec: Vec::new(), replaying: 0, clip_stack: Vec::new(), table_cells: HashMap::new() };
            walk.children(screen, rect, Down { clip: rect, aff: Aff::ID, scale: 1.0, z: 0, alpha: 1.0, tint: [1.0; 3], turn: 0.0 });
            container_box = walk.boxes.iter().find(|(k, _)| *k == container).unwrap().1;
            exit_box = walk.boxes.iter().find(|(k, _)| *k == exit).unwrap().1;
            let hit = walk.hits.iter().find(|h| h.r == exit).unwrap();
            exit_hit_rect = hit.rect;
            exit_painted = hit.painted;
        });
        out.textures_delta.clear();
        // DropShadow insets children by 8 px on all 4 sides: 200-16 = 184, 320-16-30 = 274.
        assert!((container_box.pos[0] - 108.0).abs() < 0.1, "container x={}", container_box.pos[0]);
        assert!((container_box.pos[1] - 88.0).abs() < 0.1, "container y={}", container_box.pos[1]);
        assert!((container_box.size[0] - 184.0).abs() < 0.1, "container w={}", container_box.size[0]);
        assert!((container_box.size[1] - 274.0).abs() < 0.1, "container h={}", container_box.size[1]);
        // Negative-width Exit button preserves signed AbsoluteSize (-30, 30) while painting & hit-testing a 30x30 box.
        assert!((exit_box.size[0] - (-30.0)).abs() < 0.1);
        assert!((exit_hit_rect.width() - 30.0).abs() < 0.1, "exit hit w={}", exit_hit_rect.width());
        assert!((exit_hit_rect.height() - 30.0).abs() < 0.1, "exit hit h={}", exit_hit_rect.height());
        assert!((exit_hit_rect.max.x - 304.0).abs() < 0.1, "exit right={}", exit_hit_rect.max.x);
        assert!(exit_painted, "styled negative-width Exit button must paint its background");
    }

    fn walk_boxes(doc: &Document, parent: Ref, size: [f32; 2]) -> GuiLayoutMap {
        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(size[0], size[1]));
        let mut input = DrawIn { render_state: None, doc, cam: &cam, rect, store: &mut store, doc_dir: None, playing: false, fixed_step: true, roots: Default::default() };
        let mut map = GuiLayoutMap::default();
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let mut walk = Walk { gui: &mut gui, ctx: ui.ctx(), input: &mut input, items: Vec::new(), hits: Vec::new(), seq: 0, boxes: Vec::new(), global_z: false, abs_offset: [0.0; 2], screen: None, fullscreen_ext: None, cur: Ref::none(), rec: Vec::new(), replaying: 0, clip_stack: Vec::new(), table_cells: HashMap::new() };
            walk.children(parent, rect, Down { clip: rect, aff: Aff::ID, scale: 1.0, z: 0, alpha: 1.0, tint: [1.0; 3], turn: 0.0 });
            for (r, b) in walk.boxes {
                map.insert(r, b);
            }
        });
        out.textures_delta.clear();
        map
    }

    #[test]
    fn scrolling_frame_keeps_local_size_and_reads_back_the_window_edges() {
        let mut doc = Document::new_place();
        let parent = doc.dom.insert(doc.dom.root_ref(), InstanceBuilder::new("Frame"));
        let holder = doc.dom.insert(parent, InstanceBuilder::new("Frame")
            .with_property("Position", UDim2::new(UDim::new(0.0, 2), UDim::new(0.0, 2)))
            .with_property("Size", UDim2::new(UDim::new(0.0, 200), UDim::new(0.0, 100))));
        doc.dom.insert(holder, InstanceBuilder::new("UIScale").with_property("Scale", 1.3f32));
        let sf = doc.dom.insert(holder, InstanceBuilder::new("ScrollingFrame")
            .with_property("Position", UDim2::new(UDim::new(0.05, 1), UDim::new(0.1, 0)))
            .with_property("Size", UDim2::new(UDim::new(0.37, 3), UDim::new(0.3, 1)))
            .with_property("CanvasSize", UDim2::new(UDim::new(1.7, 11), UDim::new(2.3, 7)))
            .with_property("ScrollBarThickness", 7i32).with_property("BorderSizePixel", 0i32));
        let boxes = walk_boxes(&doc, parent, [600.0, 300.0]);
        assert_eq!(boxes[&sf].size, [100.099998, 40.2999992]);
        assert_eq!(boxes[&sf].pos, [16.2999992, 15.0000019]);
        assert_eq!(boxes[&sf].window, Some([90.9999847, 31.2000027]));
    }

    #[test]
    fn scrolling_frame_rounds_position_but_truncates_scaled_canvas_offsets() {
        let mut doc = Document::new_place();
        let parent = doc.dom.insert(doc.dom.root_ref(), InstanceBuilder::new("Frame"));
        let frame = doc.dom.insert(parent, InstanceBuilder::new("ScrollingFrame")
            .with_property("Size", UDim2::new(UDim::new(0.0, 60), UDim::new(0.0, 40)))
            .with_property("CanvasSize", UDim2::new(UDim::new(0.0, 201), UDim::new(0.0, 203)))
            .with_property("CanvasPosition", rbx_dom_weak::types::Vector2::new(4.49, 6.5))
            .with_property("BorderSizePixel", 0i32)
            .with_property("ScrollBarThickness", 7i32));
        doc.dom.insert(frame, InstanceBuilder::new("UIScale").with_property("Scale", 0.5f32));
        let child = doc.dom.insert(frame, InstanceBuilder::new("Frame")
            .with_property("Size", UDim2::new(UDim::new(1.0, 0), UDim::new(1.0, 0))));
        let boxes = walk_boxes(&doc, parent, [200.0, 100.0]);
        assert_eq!(boxes[&frame].canvas, Some([100.0, 101.0]));
        assert_eq!(boxes[&frame].window, Some([26.5, 16.5]));
        assert_eq!(boxes[&child].pos, [-4.0, -7.0]);
        assert_eq!(boxes[&child].size, [100.0, 101.0]);
    }

    #[test]
    fn scrolling_frame_inverted_window_reports_distance_between_edges() {
        let mut doc = Document::new_place();
        let parent = doc.dom.insert(doc.dom.root_ref(), InstanceBuilder::new("Frame"));
        let frame = doc.dom.insert(parent, InstanceBuilder::new("ScrollingFrame")
            .with_property("Size", UDim2::new(UDim::new(0.0, 3), UDim::new(0.0, 20)))
            .with_property("CanvasSize", UDim2::new(UDim::new(0.0, 100), UDim::new(0.0, 200)))
            .with_property("BorderSizePixel", 1i32)
            .with_property("ScrollBarThickness", 7i32));
        let boxes = walk_boxes(&doc, parent, [200.0, 100.0]);
        assert_eq!(boxes[&frame].window, Some([5.0, 12.0]));
    }

    #[test]
    fn gradient_45deg_pixel_space_wide_rect() {
        let wide = Rect::from_min_size(Pos2::ZERO, egui::vec2(400.0, 50.0));
        let (center, dir, full_len) = grad_basis(wide, 45.0_f32.to_radians(), [0.0, 0.0]);
        let t_at = |p: Pos2| ((p - center).dot(dir) / full_len + 0.5).clamp(0.0, 1.0);
        // Along a 45° gradient in pixel space, moving (+10, -10) is perpendicular to the gradient axis (1, 1),
        // so both points must sample the exact same gradient t!
        let a = t_at(Pos2::new(200.0, 25.0));
        let b = t_at(Pos2::new(210.0, 15.0));
        assert!((a - b).abs() < 1e-4, "45° gradient must be constant along (1, -1) in pixel space: a={a} b={b}");
        let c = t_at(Pos2::new(210.0, 35.0));
        assert!(c > a + 0.01, "45° gradient must advance along (1, 1) in pixel space: a={a} c={c}");
    }

    #[test]
    fn uicorner_four_individual_radii_and_sdf() {
        let r = Rect::from_min_size(Pos2::ZERO, egui::vec2(100.0, 100.0));
        let radii = clamp_corner_radii(r, [40.0, 0.0, 20.0, 0.0]);
        assert_eq!(radii, [40.0, 0.0, 20.0, 0.0]);
        // Top-left is rounded (r=40): (2, 2) is outside.
        assert!(rounded_rect_sdf(r, radii, Pos2::new(2.0, 2.0)) > 0.0);
        // Top-right is sharp (r=0): (98, 2) is inside.
        assert!(rounded_rect_sdf(r, radii, Pos2::new(98.0, 2.0)) <= 0.0);
        // Bottom-right is rounded (r=20): (98, 98) is outside.
        assert!(rounded_rect_sdf(r, radii, Pos2::new(98.0, 98.0)) > 0.0);
        // Bottom-left is sharp (r=0): (2, 98) is inside.
        assert!(rounded_rect_sdf(r, radii, Pos2::new(2.0, 98.0)) <= 0.0);
    }

    #[test]
    fn border_mode_middle_and_inset_shrink_children() {
        let mut doc = Document::empty();
        let root = doc.dom.root_ref();
        let sg = doc.dom.insert(root, InstanceBuilder::new("ScreenGui"));
        let make = |doc: &mut Document, mode: u32| {
            let f = doc.dom.insert(
                sg,
                InstanceBuilder::new("Frame")
                    .with_property("Size", UDim2::new(UDim::new(0.0, 100), UDim::new(0.0, 100)))
                    .with_property("BorderSizePixel", 10i32)
                    .with_property("BorderMode", Enum::from_u32(mode)),
            );
            let c = doc.dom.insert(
                f,
                InstanceBuilder::new("Frame")
                    .with_property("Size", UDim2::new(UDim::new(1.0, 0), UDim::new(1.0, 0))),
            );
            c
        };
        let c_out = make(&mut doc, 0);
        let c_mid = make(&mut doc, 1);
        let c_in = make(&mut doc, 2);
        let boxes = walk_boxes(&doc, sg, [400.0, 400.0]);
        assert_eq!(boxes[&c_out].size, [100.0, 100.0]);
        assert_eq!(boxes[&c_mid].size, [90.0, 90.0]);
        assert_eq!(boxes[&c_mid].pos, [5.0, 5.0]);
        assert_eq!(boxes[&c_in].size, [80.0, 80.0]);
        assert_eq!(boxes[&c_in].pos, [10.0, 10.0]);
    }

    #[test]
    fn grid_layout_multi_cell_span_occupancy() {
        let mut doc = Document::empty();
        let root = doc.dom.root_ref();
        let sg = doc.dom.insert(root, InstanceBuilder::new("ScreenGui"));
        let box_f = doc.dom.insert(
            sg,
            InstanceBuilder::new("Frame")
                .with_property("Size", UDim2::new(UDim::new(0.0, 320), UDim::new(0.0, 320))),
        );
        let gl = doc.dom.insert(
            box_f,
            InstanceBuilder::new("UIGridLayout")
                .with_property("CellSize", UDim2::new(UDim::new(0.0, 100), UDim::new(0.0, 100)))
                .with_property("CellPadding", UDim2::new(UDim::new(0.0, 10), UDim::new(0.0, 10)))
                .with_property("SortOrder", Enum::from_u32(2)),
        );
        let big = doc.dom.insert(box_f, InstanceBuilder::new("Frame").with_property("LayoutOrder", 1i32));
        doc.dom.insert(
            big,
            InstanceBuilder::new("UISizeConstraint")
                .with_property("MinSize", Vector2::new(200.0, 200.0)),
        );
        let b = doc.dom.insert(box_f, InstanceBuilder::new("Frame").with_property("LayoutOrder", 2i32));
        let c = doc.dom.insert(box_f, InstanceBuilder::new("Frame").with_property("LayoutOrder", 3i32));
        let boxes = walk_boxes(&doc, sg, [400.0, 400.0]);
        assert_eq!(boxes[&big].pos, [0.0, 0.0]);
        assert_eq!(boxes[&big].size, [210.0, 210.0]);
        // Next two 1x1 cells must occupy col 2 row 0 and col 2 row 1 without overlapping the 2x2 cell!
        assert_eq!(boxes[&b].pos, [220.0, 0.0]);
        assert_eq!(boxes[&c].pos, [220.0, 110.0]);
        assert_eq!(boxes[&gl].size, [320.0, 210.0]);
    }

    #[test]
    fn list_layout_flex_fill_leftover_alignment_and_cross_shrink() {
        let mut doc = Document::empty();
        let root = doc.dom.root_ref();
        let sg = doc.dom.insert(root, InstanceBuilder::new("ScreenGui"));
        // 1. HorizontalFlex = Fill with MaxSize leaving leftover space -> Right alignment shifts items right.
        let bar = doc.dom.insert(
            sg,
            InstanceBuilder::new("Frame")
                .with_property("Size", UDim2::new(UDim::new(0.0, 300), UDim::new(0.0, 40))),
        );
        doc.dom.insert(
            bar,
            InstanceBuilder::new("UIListLayout")
                .with_property("FillDirection", Enum::from_u32(0))
                .with_property("HorizontalFlex", Enum::from_u32(1))
                .with_property("HorizontalAlignment", Enum::from_u32(2)), // Right
        );
        let item = doc.dom.insert(
            bar,
            InstanceBuilder::new("Frame")
                .with_property("Size", UDim2::new(UDim::new(0.0, 50), UDim::new(0.0, 40))),
        );
        doc.dom.insert(
            item,
            InstanceBuilder::new("UISizeConstraint")
                .with_property("MaxSize", Vector2::new(100.0, 40.0)),
        );
        let boxes = walk_boxes(&doc, sg, [400.0, 200.0]);
        assert_eq!(boxes[&item].size[0], 100.0);
        assert_eq!(boxes[&item].pos[0], 200.0, "leftover 200px must right-align item to x=200");
    }

    #[test]
    fn richtext_comments_mark_smallcaps_and_max_visible_graphemes() {
        let runs = rich_runs("Hi<!-- hidden --><mark color=\"#ff0000\">ok</mark><stroke color=\"#00ff88\" thickness=\"3\">Stroked</stroke><sc>ab</sc>!");
        let combined: String = runs.iter().map(|r| r.text.as_str()).collect();
        assert_eq!(combined, "HiokStrokedAB!");
        assert!(runs.iter().any(|r| r.text == "ok" && r.mark_color == Some([1.0, 0.0, 0.0])));
        assert!(runs.iter().any(|r| r.text == "Stroked" && r.stroke_thickness == Some(3.0) && r.stroke_color.is_some()));
        assert!(runs.iter().any(|r| r.text == "AB" && r.smallcaps));
        let trunc = truncate_runs_graphemes(runs, 4);
        let combined_t: String = trunc.iter().map(|r| r.text.as_str()).collect();
        assert_eq!(combined_t, "Hiok");
    }

    #[test]
    fn richtext_stroke_tag_emits_outlined_galley() {
        let (mut doc, pg) = player_gui_doc();
        let sg = doc.dom.insert(pg, InstanceBuilder::new("ScreenGui"));
        doc.dom.insert(
            sg,
            InstanceBuilder::new("TextLabel")
                .with_property("Size", UDim2::new(UDim::new(0.0, 400), UDim::new(0.0, 60)))
                .with_property("RichText", true)
                .with_property("TextSize", 22.0f32)
                .with_property("Text", r##"Visible | <stroke color="#00FF88" thickness="3">Stroked</stroke> | End"##),
        );
        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(400.0, 60.0));
        let mut input = DrawIn { render_state: None, doc: &doc, cam: &cam, rect, store: &mut store, doc_dir: None, playing: false, fixed_step: true, roots: Default::default() };
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let mut walk = Walk { gui: &mut gui, ctx: ui.ctx(), input: &mut input, items: Vec::new(), hits: Vec::new(), seq: 0, boxes: Vec::new(), global_z: false, abs_offset: [0.0; 2], screen: None, fullscreen_ext: None, cur: Ref::none(), rec: Vec::new(), replaying: 0, clip_stack: Vec::new(), table_cells: HashMap::new() };
            walk.children(sg, rect, Down { clip: rect, aff: Aff::ID, scale: 1.0, z: 0, alpha: 1.0, tint: [1.0; 3], turn: 0.0 });
            let text_shapes: Vec<_> = walk.items.iter().filter_map(|it| match &it.shape {
                Shape::Text(ts) => Some(ts),
                _ => None,
            }).collect();
            assert_eq!(text_shapes.len(), 2, "expected stroke galley + fill galley, got {}", text_shapes.len());
            let stroke_galley = &text_shapes[0].galley;
            let green_verts = stroke_galley.rows.iter().flat_map(|r| r.row.visuals.mesh.vertices.iter()).filter(|v| v.color.g() > 200 && v.color.r() < 20).count();
            assert!(green_verts > 0, "expected green outlined vertices on Stroked run, sections={:?}", stroke_galley.job.sections);
        });
        out.textures_delta.clear();
    }

    #[test]
    fn legacy_text_stroke_emits_four_diagonal_one_px_passes() {
        let (mut doc, pg) = player_gui_doc();
        let sg = doc.dom.insert(pg, InstanceBuilder::new("ScreenGui"));
        let holder = doc.dom.insert(
            sg,
            InstanceBuilder::new("Frame")
                .with_property("Size", UDim2::new(UDim::new(0.0, 200), UDim::new(0.0, 60))),
        );
        doc.dom.insert(holder, InstanceBuilder::new("UIScale").with_property("Scale", 2.0f32));
        doc.dom.insert(
            holder,
            InstanceBuilder::new("TextLabel")
                .with_property("Size", UDim2::new(UDim::new(1.0, 0), UDim::new(1.0, 0)))
                .with_property("TextSize", 20.0f32)
                .with_property("Text", "Prompt")
                .with_property("TextStrokeTransparency", 0.55f32),
        );
        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(500.0, 200.0));
        let mut input = DrawIn { render_state: None, doc: &doc, cam: &cam, rect, store: &mut store, doc_dir: None, playing: false, fixed_step: true, roots: Default::default() };
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let mut walk = Walk { gui: &mut gui, ctx: ui.ctx(), input: &mut input, items: Vec::new(), hits: Vec::new(), seq: 0, boxes: Vec::new(), global_z: false, abs_offset: [0.0; 2], screen: None, fullscreen_ext: None, cur: Ref::none(), rec: Vec::new(), replaying: 0, clip_stack: Vec::new(), table_cells: HashMap::new() };
            walk.children(sg, rect, Down { clip: rect, aff: Aff::ID, scale: 1.0, z: 0, alpha: 1.0, tint: [1.0; 3], turn: 0.0 });
            let text_shapes: Vec<_> = walk.items.iter().filter_map(|it| match &it.shape {
                Shape::Text(ts) => Some(ts),
                _ => None,
            }).collect();
            assert_eq!(text_shapes.len(), 5, "expected 4 legacy stroke passes + 1 fill pass, got {}", text_shapes.len());
            let fill_pos = text_shapes[4].pos;
            let offsets: Vec<(i32, i32)> = text_shapes[..4]
                .iter()
                .map(|ts| ((ts.pos.x - fill_pos.x).round() as i32, (ts.pos.y - fill_pos.y).round() as i32))
                .collect();
            assert_eq!(offsets, vec![(-1, -1), (1, -1), (-1, 1), (1, 1)]);
        });
        out.textures_delta.clear();
    }

    #[test]
    fn legacy_text_stroke_respects_text_transparency() {
        let render = |tt: f32, st: f32| -> Vec<(Color32, Option<Color32>)> {
            let (mut doc, pg) = player_gui_doc();
            let sg = doc.dom.insert(pg, InstanceBuilder::new("ScreenGui"));
            doc.dom.insert(
                sg,
                InstanceBuilder::new("TextLabel")
                    .with_property("Size", UDim2::new(UDim::new(0.0, 200), UDim::new(0.0, 60)))
                    .with_property("TextSize", 20.0f32)
                    .with_property("Text", "You killed")
                    .with_property("TextTransparency", tt)
                    .with_property("TextStrokeTransparency", st),
            );
            let ctx = egui::Context::default();
            let mut gui = Gui::default();
            let cam = Camera::default();
            let mut store = AssetStore::default();
            let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(500.0, 200.0));
            let mut input = DrawIn { render_state: None, doc: &doc, cam: &cam, rect, store: &mut store, doc_dir: None, playing: false, fixed_step: true, roots: Default::default() };
            let mut shapes = Vec::new();
            let mut out = ctx.run_ui(Default::default(), |ui| {
                let mut walk = Walk { gui: &mut gui, ctx: ui.ctx(), input: &mut input, items: Vec::new(), hits: Vec::new(), seq: 0, boxes: Vec::new(), global_z: false, abs_offset: [0.0; 2], screen: None, fullscreen_ext: None, cur: Ref::none(), rec: Vec::new(), replaying: 0, clip_stack: Vec::new(), table_cells: HashMap::new() };
                walk.children(sg, rect, Down { clip: rect, aff: Aff::ID, scale: 1.0, z: 0, alpha: 1.0, tint: [1.0; 3], turn: 0.0 });
                for it in &walk.items {
                    if let Shape::Text(ts) = &it.shape {
                        shapes.push((ts.fallback_color, ts.override_text_color));
                    }
                }
            });
            out.textures_delta.clear();
            shapes
        };

        // Fully transparent text hides legacy TextStroke even when TextStrokeTransparency = 0.
        let hidden = render(1.0, 0.0);
        assert_eq!(hidden.len(), 1, "expected no legacy stroke passes when TextTransparency = 1");
        assert_eq!(hidden[0].0.a(), 0);

        // Semi-transparent text scales legacy TextStroke alpha by (1 - TextTransparency).
        let faded = render(0.5, 0.0);
        assert_eq!(faded.len(), 5, "expected 4 legacy stroke passes + 1 fill pass");
        for (fallback, override_col) in &faded[..4] {
            let a = override_col.unwrap_or(*fallback).a();
            assert!((a as i32 - 128).abs() <= 1, "expected stroke alpha ~128, got {a}");
        }
    }

    #[test]
    fn canvas_group_offscreen_compositing_and_memo_replay() {
        let (mut doc, pg) = player_gui_doc();
        let sg = doc.dom.insert(pg, InstanceBuilder::new("ScreenGui"));
        let cg = doc.dom.insert(
            sg,
            InstanceBuilder::new("CanvasGroup")
                .with_property("Size", UDim2::new(UDim::new(0.0, 200), UDim::new(0.0, 120)))
                .with_property("GroupTransparency", 0.5f32),
        );
        doc.dom.insert(cg, InstanceBuilder::new("UICorner").with_property("CornerRadius", UDim::new(0.0, 16)));
        doc.dom.insert(
            cg,
            InstanceBuilder::new("Frame")
                .with_property("Position", UDim2::new(UDim::new(0.0, 10), UDim::new(0.0, 10)))
                .with_property("Size", UDim2::new(UDim::new(0.0, 100), UDim::new(0.0, 80))),
        );
        let mut gui = Gui::default();
        gui.sync_roots(&mut doc);
        // Frame 1: builds offscreen buffer and records memo without panicking.
        draw_once(&mut gui, &doc);
        assert!(gui.canvas_groups.contains_key(&cg));
        // Frame 2: replays cached memo cleanly.
        draw_once(&mut gui, &doc);
        assert!(gui.canvas_groups.contains_key(&cg));
    }

    #[test]
    fn opaque_untinted_canvas_group_uses_direct_rounded_clip_fast_path() {
        use rbx_dom_weak::types::Color3;
        let (mut doc, pg) = player_gui_doc();
        let sg = doc.dom.insert(pg, InstanceBuilder::new("ScreenGui"));
        let cg = doc.dom.insert(
            sg,
            InstanceBuilder::new("CanvasGroup")
                .with_property("Size", UDim2::new(UDim::new(0.0, 200), UDim::new(0.0, 120)))
                .with_property("BackgroundTransparency", 1.0f32)
                .with_property("GroupTransparency", 0.0f32)
                .with_property("GroupColor3", Color3::new(1.0, 1.0, 1.0)),
        );
        doc.dom.insert(cg, InstanceBuilder::new("UICorner").with_property("CornerRadius", UDim::new(0.0, 24)));
        let child = doc.dom.insert(
            cg,
            InstanceBuilder::new("Frame")
                .with_property("Position", UDim2::new(UDim::new(0.0, -20), UDim::new(0.0, -20)))
                .with_property("Size", UDim2::new(UDim::new(0.0, 240), UDim::new(0.0, 160)))
                .with_property("BackgroundColor3", Color3::new(0.2, 0.6, 0.9)),
        );
        doc.dom.insert(
            child,
            InstanceBuilder::new("UIShadow")
                .with_property("BlurRadius", UDim::new(0.0, 8))
                .with_property("Transparency", 0.5f32),
        );

        let mut gui = Gui::default();
        gui.sync_roots(&mut doc);
        let ctx = egui::Context::default();
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 600.0));
        let mut input = DrawIn {
            render_state: None,
            doc: &doc,
            cam: &cam,
            rect,
            store: &mut store,
            doc_dir: None,
            playing: false,
            fixed_step: true,
            roots: Default::default(),
        };
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let mut walk = Walk {
                gui: &mut gui,
                ctx: ui.ctx(),
                input: &mut input,
                items: Vec::new(),
                hits: Vec::new(),
                seq: 0,
                boxes: Vec::new(),
                global_z: false,
                abs_offset: [0.0; 2],
                screen: None,
                fullscreen_ext: None,
                cur: Ref::none(),
                rec: Vec::new(),
                replaying: 0,
                clip_stack: Vec::new(),
                table_cells: HashMap::new(),
            };
            walk.children(sg, rect, Down { aff: Aff::ID, clip: rect, alpha: 1.0, tint: [1.0; 3], scale: 1.0, z: 0, turn: 0.0 });
            // Opaque, untinted, non-gradient CanvasGroup must skip CPU offscreen rasterization.
            assert!(!walk.gui.canvas_groups.contains_key(&cg));
            assert!(!walk.items.is_empty());
            // Every emitted vertex must stay clipped within the rounded-corner bounds of `cg` (200x120).
            for it in &walk.items {
                if let Shape::Mesh(m) = &it.shape {
                    for v in &m.vertices {
                        assert!(
                            v.pos.x >= -0.5 && v.pos.x <= 200.5 && v.pos.y >= -0.5 && v.pos.y <= 120.5,
                            "vertex escaped CanvasGroup bounds: {:?}",
                            v.pos,
                        );
                        // Corner pixel (0, 0) must be clipped off by the 24px UICorner.
                        assert!(
                            v.pos.x + v.pos.y > 5.0,
                            "top-left corner was not clipped by UICorner: {:?}",
                            v.pos,
                        );
                    }
                }
            }
        });
        out.textures_delta.clear();

        // Setting GroupTransparency > 0 must fall back to offscreen compositing.
        let gt_key = rbx_dom_weak::ustr("GroupTransparency");
        doc.dom
            .get_by_ref_mut(cg)
            .unwrap()
            .properties
            .insert(gt_key, Variant::Float32(0.4));
        doc.mark_prop(cg, gt_key);
        gui.sync_roots(&mut doc);
        draw_once(&mut gui, &doc);
        assert!(gui.canvas_groups.contains_key(&cg));
    }

    #[test]
    fn canvas_group_with_viewport_frame_preserves_live_texture_silhouette_and_gradient() {
        use rbx_dom_weak::types::{Color3, NumberSequence, NumberSequenceKeypoint};
        let (mut doc, pg) = player_gui_doc();
        let sg = doc.dom.insert(pg, InstanceBuilder::new("ScreenGui"));
        let cg = doc.dom.insert(
            sg,
            InstanceBuilder::new("CanvasGroup")
                .with_property("Size", UDim2::new(UDim::new(0.0, 200), UDim::new(0.0, 200)))
                .with_property("BackgroundTransparency", 1.0f32)
                .with_property("GroupTransparency", 0.0f32),
        );
        doc.dom.insert(
            cg,
            InstanceBuilder::new("UIGradient")
                .with_property("Rotation", 90.0f32)
                .with_property(
                    "Transparency",
                    NumberSequence {
                        keypoints: vec![
                            NumberSequenceKeypoint::new(0.0, 0.0, 0.0),
                            NumberSequenceKeypoint::new(0.8, 0.0, 0.0),
                            NumberSequenceKeypoint::new(1.0, 1.0, 0.0),
                        ],
                    },
                ),
        );
        let vf = doc.dom.insert(
            cg,
            InstanceBuilder::new("ViewportFrame")
                .with_property("Size", UDim2::new(UDim::new(1.0, 0), UDim::new(1.0, 0)))
                .with_property("BackgroundTransparency", 1.0f32)
                .with_property("ImageColor3", Color3::new(0.0, 0.0, 0.0)),
        );
        doc.dom.insert(vf, InstanceBuilder::new("WorldModel"));

        let vf_tex_id = egui::TextureId::User(42);
        let mut gui = Gui::default();
        gui.sync_roots(&mut doc);
        gui.vf_tex.insert(vf, (vf_tex_id, [200, 200]));

        let ctx = egui::Context::default();
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 600.0));
        let mut input = DrawIn {
            render_state: None,
            doc: &doc,
            cam: &cam,
            rect,
            store: &mut store,
            doc_dir: None,
            playing: false,
            fixed_step: true,
            roots: Default::default(),
        };
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let mut walk = Walk {
                gui: &mut gui,
                ctx: ui.ctx(),
                input: &mut input,
                items: Vec::new(),
                hits: Vec::new(),
                seq: 0,
                boxes: Vec::new(),
                global_z: false,
                abs_offset: [0.0; 2],
                screen: None,
                fullscreen_ext: None,
                cur: Ref::none(),
                rec: Vec::new(),
                replaying: 0,
                clip_stack: Vec::new(),
                table_cells: HashMap::new(),
            };
            walk.children(sg, rect, Down { aff: Aff::ID, clip: rect, alpha: 1.0, tint: [1.0; 3], scale: 1.0, z: 0, turn: 0.0 });
            // Must NOT bake the GPU ViewportFrame into a CPU CanvasGroup texture (which turned it into a solid black box).
            assert!(!walk.gui.canvas_groups.contains_key(&cg));
            let vf_meshes: Vec<&Mesh> = walk
                .items
                .iter()
                .filter_map(|it| match &it.shape {
                    Shape::Mesh(m) if m.texture_id == vf_tex_id => Some(m.as_ref()),
                    _ => None,
                })
                .collect();
            assert_eq!(vf_meshes.len(), 1, "expected live ViewportFrame mesh to pass through with User texture id");
            let m = vf_meshes[0];
            assert!(!m.vertices.is_empty());
            // Black silhouette RGB must stay (0, 0, 0), never overwritten to white by the gradient.
            for v in &m.vertices {
                assert_eq!((v.color.r(), v.color.g(), v.color.b()), (0, 0, 0), "silhouette RGB corrupted: {:?}", v.color);
            }
            // Top of the portrait is opaque (alpha=255); bottom edge fades to transparent (alpha=0).
            let top_a = m.vertices.iter().filter(|v| v.pos.y < 1.0).map(|v| v.color.a()).max().unwrap();
            let bot_a = m.vertices.iter().filter(|v| v.pos.y > 199.0).map(|v| v.color.a()).max().unwrap();
            assert_eq!(top_a, 255, "top should be opaque");
            assert_eq!(bot_a, 0, "bottom edge should fade to transparent");
        });
        out.textures_delta.clear();
    }

    #[test]
    fn nested_canvas_group_preserves_inner_pixels() {
        use rbx_dom_weak::types::Color3;
        let (mut doc, pg) = player_gui_doc();
        let sg = doc.dom.insert(pg, InstanceBuilder::new("ScreenGui"));
        let outer = doc.dom.insert(
            sg,
            InstanceBuilder::new("CanvasGroup")
                .with_property("Size", UDim2::new(UDim::new(0.0, 120), UDim::new(0.0, 120)))
                .with_property("BackgroundTransparency", 1.0f32)
                .with_property("GroupTransparency", 0.5f32),
        );
        let inner = doc.dom.insert(
            outer,
            InstanceBuilder::new("CanvasGroup")
                .with_property("Size", UDim2::new(UDim::new(0.0, 60), UDim::new(0.0, 60)))
                .with_property("BackgroundTransparency", 1.0f32)
                .with_property("GroupTransparency", 0.5f32),
        );
        doc.dom.insert(
            inner,
            InstanceBuilder::new("Frame")
                .with_property("Size", UDim2::new(UDim::new(1.0, 0), UDim::new(1.0, 0)))
                .with_property("BackgroundColor3", Color3::new(1.0, 0.0, 0.0)),
        );
        let mut gui = Gui::default();
        gui.sync_roots(&mut doc);
        draw_once(&mut gui, &doc);
        assert!(gui.canvas_groups.contains_key(&inner));
        assert!(gui.canvas_groups.contains_key(&outer));
        let outer_id = gui.canvas_groups[&outer].id();
        let outer_img = gui.canvas_group_cpu.get(&outer_id).expect("outer CPU mirror");
        let px = outer_img.pixels[10 * outer_img.size[0] + 10];
        // Red frame at 50% inner GroupTransparency should remain red (g=0, b=0) with ~50% alpha, not white.
        assert!(px.r() > 100 && px.g() == 0 && px.b() == 0 && px.a() > 100 && px.a() < 150, "unexpected pixel: {px:?}");

        // Mutating the inner CanvasGroup's child in place reuses the inner TextureId;
        // the outer CanvasGroup must detect the inner content_hash change and re-composite.
        let child_frame = doc.dom.get_by_ref(inner).unwrap().children()[0];
        doc.dom
            .get_by_ref_mut(child_frame)
            .unwrap()
            .properties
            .insert(rbx_dom_weak::ustr("BackgroundColor3"), Variant::Color3(Color3::new(0.0, 0.0, 1.0)));
        doc.mark_prop(child_frame, rbx_dom_weak::ustr("BackgroundColor3"));
        gui.sync_roots(&mut doc);
        draw_once(&mut gui, &doc);
        let outer_id2 = gui.canvas_groups[&outer].id();
        let outer_img2 = gui.canvas_group_cpu.get(&outer_id2).expect("outer CPU mirror after update");
        let px2 = outer_img2.pixels[10 * outer_img2.size[0] + 10];
        assert!(
            px2.b() > 100 && px2.r() == 0 && px2.g() == 0 && px2.a() > 100 && px2.a() < 150,
            "outer CanvasGroup stayed frozen after inner mutation: {px2:?}"
        );
    }

    #[test]
    fn canvas_group_color_only_tinting_and_rotated_clips_descendants() {
        use rbx_dom_weak::types::Color3;
        let (mut doc, pg) = player_gui_doc();
        let sg = doc.dom.insert(pg, InstanceBuilder::new("ScreenGui"));
        // GroupColor3-only tinting (GroupTransparency=0, no UICorner, no UIGradient) must still composite offscreen.
        let cg = doc.dom.insert(
            sg,
            InstanceBuilder::new("CanvasGroup")
                .with_property("Size", UDim2::new(UDim::new(0.0, 120), UDim::new(0.0, 120)))
                .with_property("BackgroundTransparency", 1.0f32)
                .with_property("GroupTransparency", 0.0f32)
                .with_property("GroupColor3", Color3::new(0.5, 0.5, 0.5)),
        );
        // Rotated ClipsDescendants frame inside the CanvasGroup.
        let clip_frame = doc.dom.insert(
            cg,
            InstanceBuilder::new("Frame")
                .with_property("Position", UDim2::new(UDim::new(0.0, 30), UDim::new(0.0, 30)))
                .with_property("Size", UDim2::new(UDim::new(0.0, 40), UDim::new(0.0, 40)))
                .with_property("Rotation", 45.0f32)
                .with_property("ClipsDescendants", true)
                .with_property("BackgroundTransparency", 1.0f32),
        );
        doc.dom.insert(
            clip_frame,
            InstanceBuilder::new("Frame")
                .with_property("Position", UDim2::new(UDim::new(0.0, -40), UDim::new(0.0, -40)))
                .with_property("Size", UDim2::new(UDim::new(0.0, 120), UDim::new(0.0, 120)))
                .with_property("BackgroundColor3", Color3::new(1.0, 1.0, 1.0)),
        );
        let mut gui = Gui::default();
        gui.sync_roots(&mut doc);
        draw_once(&mut gui, &doc);
        assert!(gui.canvas_groups.contains_key(&cg), "GroupColor3-only CanvasGroup must composite offscreen");
        let id = gui.canvas_groups[&cg].id();
        let img = gui.canvas_group_cpu.get(&id).expect("CPU mirror");
        let w = img.size[0];
        // Center of the rotated 40x40 clip frame at (50, 50) is filled white.
        assert_eq!(img.pixels[50 * w + 50].a(), 255, "center inside rotated ClipsDescendants should be opaque");
        // Point at (5, 5) is inside the oversized child frame but outside the rotated clip frame -> must be clipped!
        assert_eq!(img.pixels[5 * w + 5].a(), 0, "outside rotated ClipsDescendants inside CanvasGroup must be clipped");
    }

    #[test]
    fn scrolling_frame_automatic_canvas_scale_uses_window_size() {
        let mut doc = Document::new_place();
        let root = doc.dom.root_ref();
        let holder = doc.dom.insert(
            root,
            InstanceBuilder::new("Frame")
                .with_property("Size", UDim2::new(UDim::new(0.0, 409), UDim::new(0.0, 284))),
        );
        let sf = doc.dom.insert(
            holder,
            InstanceBuilder::new("ScrollingFrame")
                .with_property("Size", UDim2::new(UDim::new(1.0, 0), UDim::new(0.911, 0)))
                .with_property("CanvasSize", UDim2::new(UDim::new(0.0, 0), UDim::new(1.0, 0)))
                .with_property("AutomaticCanvasSize", Enum::from_u32(2))
                .with_property("ScrollBarThickness", 0i32),
        );
        let grid = doc.dom.insert(
            sf,
            InstanceBuilder::new("UIGridLayout")
                .with_property("CellSize", UDim2::new(UDim::new(0.1649, 0), UDim::new(0.261, 0)))
                .with_property("CellPadding", UDim2::new(UDim::new(0.0, 0), UDim::new(0.0, 0)))
                .with_property("FillDirection", Enum::from_u32(0)),
        );
        let mut cells = Vec::new();
        for i in 0..54 {
            cells.push(doc.dom.insert(
                sf,
                InstanceBuilder::new("Frame").with_property("LayoutOrder", i),
            ));
        }
        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(409.0, 284.0));
        let mut input = DrawIn { render_state: None, doc: &doc, cam: &cam, rect, store: &mut store, doc_dir: None, playing: false, fixed_step: true, roots: Default::default() };
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let mut walk = Walk { gui: &mut gui, ctx: ui.ctx(), input: &mut input, items: Vec::new(), hits: Vec::new(), seq: 0, boxes: Vec::new(), global_z: false, abs_offset: [0.0; 2], screen: None, fullscreen_ext: None, cur: Ref::none(), rec: Vec::new(), replaying: 0, clip_stack: Vec::new(), table_cells: HashMap::new() };
            walk.children(holder, rect, Down { aff: Aff::ID, clip: rect, alpha: 1.0, tint: [1.0; 3], scale: 1.0, z: 0, turn: 0.0 });
            let sfb = walk.boxes.iter().find(|(k, _)| *k == sf).unwrap().1;
            let gb = walk.boxes.iter().find(|(k, _)| *k == grid).unwrap().1;
            let c1 = walk.boxes.iter().find(|(k, _)| *k == cells[0]).unwrap().1;
            let c7 = walk.boxes.iter().find(|(k, _)| *k == cells[6]).unwrap().1;
            assert!((sfb.canvas.unwrap()[1] - 607.74).abs() < 0.2, "canvas={:?}", sfb.canvas);
            assert!((gb.size[1] - 607.74).abs() < 0.2, "grid content={:?}", gb.size);
            assert!((c1.size[0] - 67.44).abs() < 0.1 && (c1.size[1] - 67.53).abs() < 0.1, "cell must be square, got {:?}", c1.size);
            assert!((c7.pos[1] - 67.53).abs() < 0.1, "row 2 y={:?}", c7.pos);
        });
        out.textures_delta.clear();
    }

    /// ChromeWindow / Songbird Music popup: an AutomaticSize XY wrapper with
    /// UISizeConstraint.MaxSize=(300, inf) holding a `size-full-0 auto-y`
    /// WindowFrame (`Size=(1,0,0,0)`). Matching Roblox's LayoutNode engine,
    /// WindowFrame resolves its Scale.X against the wrapper's maxAutomaticSize
    /// (300 px) and its children (CollapsibleTitleBar, Divider, Content) expand
    /// to 300 px rather than shrink-wrapping to ~185 px; TitleBar's `Shrink`
    /// flex item keeps ScrollingFrame at 300 px instead of overflowing to 340 px.
    #[test]
    fn music_window_auto_xy_expands_to_max_size_and_shrinks_title_bar() {
        let mut doc = Document::new_place();
        let root = doc.dom.root_ref();
        let wrapper = doc.dom.insert(
            root,
            InstanceBuilder::new("Frame")
                .with_property("Size", UDim2::new(UDim::new(0.0, 400), UDim::new(0.0, 80))),
        );
        let integration = doc.dom.insert(
            wrapper,
            InstanceBuilder::new("Frame")
                .with_property("Size", UDim2::new(UDim::new(0.0, 0), UDim::new(0.0, 0)))
                .with_property("AutomaticSize", Enum::from_u32(3)),
        );
        let chrome_outer = doc.dom.insert(
            integration,
            InstanceBuilder::new("ImageButton")
                .with_property("Size", UDim2::new(UDim::new(0.0, 0), UDim::new(0.0, 0)))
                .with_property("AutomaticSize", Enum::from_u32(3)),
        );
        doc.dom.insert(
            chrome_outer,
            InstanceBuilder::new("UISizeConstraint")
                .with_property("MinSize", Vector2::new(0.0, 0.0))
                .with_property("MaxSize", Vector2::new(300.0, f32::INFINITY)),
        );
        let win_frame = doc.dom.insert(
            chrome_outer,
            InstanceBuilder::new("Frame")
                .with_property("Size", UDim2::new(UDim::new(1.0, 0), UDim::new(0.0, 0)))
                .with_property("AutomaticSize", Enum::from_u32(2)),
        );
        doc.dom.insert(
            win_frame,
            InstanceBuilder::new("UIListLayout")
                .with_property("FillDirection", Enum::from_u32(1))
                .with_property("Padding", UDim::new(0.0, 2))
                .with_property("SortOrder", Enum::from_u32(2)),
        );
        // 1. CollapsibleTitleBar -> ScrollingFrame -> Container -> TitleBar
        let title_clip = doc.dom.insert(
            win_frame,
            InstanceBuilder::new("Frame")
                .with_property("LayoutOrder", 1i32)
                .with_property("Size", UDim2::new(UDim::new(1.0, 0), UDim::new(1.0, 0))),
        );
        doc.dom.insert(
            title_clip,
            InstanceBuilder::new("UISizeConstraint")
                .with_property("MinSize", Vector2::new(0.0, 0.0))
                .with_property("MaxSize", Vector2::new(f32::INFINITY, 40.0)),
        );
        let sf = doc.dom.insert(
            title_clip,
            InstanceBuilder::new("ScrollingFrame")
                .with_property("Size", UDim2::new(UDim::new(1.0, 0), UDim::new(0.0, 0)))
                .with_property("AutomaticSize", Enum::from_u32(3))
                .with_property("CanvasSize", UDim2::new(UDim::new(0.0, 0), UDim::new(0.0, 0)))
                .with_property("AutomaticCanvasSize", Enum::from_u32(3))
                .with_property("HorizontalScrollBarInset", Enum::from_u32(0)),
        );
        let container = doc.dom.insert(
            sf,
            InstanceBuilder::new("Frame")
                .with_property("Size", UDim2::new(UDim::new(1.0, 0), UDim::new(0.0, 0)))
                .with_property("AutomaticSize", Enum::from_u32(2)),
        );
        let title_bar = doc.dom.insert(
            container,
            InstanceBuilder::new("Frame")
                .with_property("Size", UDim2::new(UDim::new(1.0, 0), UDim::new(0.0, 0)))
                .with_property("AutomaticSize", Enum::from_u32(2)),
        );
        doc.dom.insert(
            title_bar,
            InstanceBuilder::new("UIListLayout")
                .with_property("FillDirection", Enum::from_u32(0))
                .with_property("HorizontalFlex", Enum::from_u32(3))
                .with_property("VerticalFlex", Enum::from_u32(3))
                .with_property("SortOrder", Enum::from_u32(2)),
        );
        let actions = doc.dom.insert(
            title_bar,
            InstanceBuilder::new("Frame")
                .with_property("LayoutOrder", 1i32)
                .with_property("Size", UDim2::new(UDim::new(0.0, 0), UDim::new(0.0, 0)))
                .with_property("AutomaticSize", Enum::from_u32(3)),
        );
        doc.dom.insert(
            actions,
            InstanceBuilder::new("Frame")
                .with_property("Size", UDim2::new(UDim::new(0.0, 40), UDim::new(0.0, 40))),
        );
        let center_title = doc.dom.insert(
            title_bar,
            InstanceBuilder::new("Frame")
                .with_property("LayoutOrder", 2i32)
                .with_property("Size", UDim2::new(UDim::new(1.0, 0), UDim::new(0.0, 0)))
                .with_property("AutomaticSize", Enum::from_u32(2)),
        );
        doc.dom.insert(
            center_title,
            InstanceBuilder::new("UIFlexItem").with_property("FlexMode", Enum::from_u32(2)),
        );
        let title_lbl = doc.dom.insert(
            center_title,
            InstanceBuilder::new("TextLabel")
                .with_property("Size", UDim2::new(UDim::new(1.0, 0), UDim::new(0.0, 0)))
                .with_property("Position", UDim2::new(UDim::new(0.0, -20), UDim::new(0.0, 0)))
                .with_property("Text", "Music"),
        );
        // 2. Divider
        let divider = doc.dom.insert(
            win_frame,
            InstanceBuilder::new("Frame")
                .with_property("LayoutOrder", 2i32)
                .with_property("Size", UDim2::new(UDim::new(1.0, 0), UDim::new(0.0, 1))),
        );
        // 3. Content
        let content = doc.dom.insert(
            win_frame,
            InstanceBuilder::new("Frame")
                .with_property("LayoutOrder", 3i32)
                .with_property("Size", UDim2::new(UDim::new(1.0, 0), UDim::new(0.0, 0)))
                .with_property("AutomaticSize", Enum::from_u32(2)),
        );
        doc.dom.insert(
            content,
            InstanceBuilder::new("UIPadding")
                .with_property("PaddingLeft", UDim::new(0.0, 8))
                .with_property("PaddingTop", UDim::new(0.0, 8))
                .with_property("PaddingBottom", UDim::new(0.0, 8)),
        );
        doc.dom.insert(
            content,
            InstanceBuilder::new("UIListLayout")
                .with_property("FillDirection", Enum::from_u32(0))
                .with_property("HorizontalFlex", Enum::from_u32(3))
                .with_property("SortOrder", Enum::from_u32(2)),
        );
        let body_outer = doc.dom.insert(
            content,
            InstanceBuilder::new("Frame")
                .with_property("LayoutOrder", 1i32)
                .with_property("Size", UDim2::new(UDim::new(1.0, 0), UDim::new(0.0, 0)))
                .with_property("AutomaticSize", Enum::from_u32(2)),
        );
        doc.dom.insert(
            body_outer,
            InstanceBuilder::new("UIFlexItem").with_property("FlexMode", Enum::from_u32(2)),
        );
        let body_inner = doc.dom.insert(
            body_outer,
            InstanceBuilder::new("Frame")
                .with_property("Size", UDim2::new(UDim::new(1.0, 0), UDim::new(0.0, 44)))
                .with_property("AutomaticSize", Enum::from_u32(1)),
        );
        doc.dom.insert(
            body_inner,
            InstanceBuilder::new("UIListLayout").with_property("FillDirection", Enum::from_u32(1)),
        );
        let row = doc.dom.insert(
            body_inner,
            InstanceBuilder::new("Frame")
                .with_property("Size", UDim2::new(UDim::new(0.0, 0), UDim::new(1.0, 0)))
                .with_property("AutomaticSize", Enum::from_u32(1)),
        );
        doc.dom.insert(
            row,
            InstanceBuilder::new("UIListLayout")
                .with_property("FillDirection", Enum::from_u32(0))
                .with_property("Padding", UDim::new(0.0, 12)),
        );
        doc.dom.insert(
            row,
            InstanceBuilder::new("Frame")
                .with_property("Size", UDim2::new(UDim::new(0.0, 36), UDim::new(0.0, 36))),
        );
        doc.dom.insert(
            row,
            InstanceBuilder::new("TextLabel")
                .with_property("Size", UDim2::new(UDim::new(0.0, 0), UDim::new(0.0, 0)))
                .with_property("AutomaticSize", Enum::from_u32(3))
                .with_property("Text", "No audio is playing")
                .with_property("TextSize", 16.0f32),
        );

        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(400.0, 80.0));
        let mut input = DrawIn { render_state: None, doc: &doc, cam: &cam, rect, store: &mut store, doc_dir: None, playing: false, fixed_step: true, roots: Default::default() };
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let mut walk = Walk { gui: &mut gui, ctx: ui.ctx(), input: &mut input, items: Vec::new(), hits: Vec::new(), seq: 0, boxes: Vec::new(), global_z: false, abs_offset: [0.0; 2], screen: None, fullscreen_ext: None, cur: Ref::none(), rec: Vec::new(), replaying: 0, clip_stack: Vec::new(), table_cells: HashMap::new() };
            walk.children(wrapper, rect, Down { aff: Aff::ID, clip: rect, alpha: 1.0, tint: [1.0; 3], scale: 1.0, z: 0, turn: 0.0 });
            let b = |r: Ref| walk.boxes.iter().find(|(k, _)| *k == r).unwrap().1;
            assert!((b(integration).size[0] - 300.0).abs() < 0.5, "integration={:?}", b(integration).size);
            assert!((b(chrome_outer).size[0] - 300.0).abs() < 0.5, "chrome_outer={:?}", b(chrome_outer).size);
            assert!((b(win_frame).size[0] - 300.0).abs() < 0.5, "win_frame={:?}", b(win_frame).size);
            assert!((b(divider).size[0] - 300.0).abs() < 0.5, "divider={:?}", b(divider).size);
            assert!((b(content).size[0] - 300.0).abs() < 0.5, "content={:?}", b(content).size);
            assert!((b(sf).size[0] - 300.0).abs() < 0.5, "sf={:?}", b(sf).size);
            assert!((b(center_title).size[0] - 260.0).abs() < 0.5, "center_title={:?}", b(center_title).size);
            // Title is centered at x=150 inside the 300 px popup: pos.x = 40 - 20 = 20, width = 260 -> center = 150.
            let tl = b(title_lbl);
            assert!((tl.pos[0] + tl.size[0] * 0.5 - 150.0).abs() < 0.5, "title_lbl={:?}", tl);
        });
        out.textures_delta.clear();
    }

    /// Report tab regression:
    /// 1. A non-leaf child with Scale.Y=1 in a horizontal AutomaticSize.Y list
    ///    reports its own content height rather than resolving Scale.Y against
    ///    parent room height (`ReportTypeSelector` -> `Container`).
    /// 2. A plain `Size=(1,0,1,0)` wrapper holding a `Size=(1,0,1,0)` UIListLayout
    ///    frame inside an AutomaticSize.Y container reports the inner list's
    ///    content height rather than `1.0 * parent_room.y` (`MenuItemsContainer`).
    #[test]
    fn report_tab_scale_cross_and_nested_list_do_not_inflate_auto_y() {
        for &parent_h in &[580.0f32, 2000.0f32] {
            let mut doc = Document::new_place();
            let root = doc.dom.root_ref();
            let page = doc.dom.insert(
                root,
                InstanceBuilder::new("Frame")
                    .with_property("Size", UDim2::new(UDim::new(0.0, 800), UDim::new(0.0, parent_h as i32))),
            );
            // 1. ReportTypeSelector: Horizontal UIListLayout, AutomaticSize=Y
            let rts = doc.dom.insert(
                page,
                InstanceBuilder::new("Frame")
                    .with_property("Size", UDim2::new(UDim::new(1.0, 0), UDim::new(0.0, 0)))
                    .with_property("AutomaticSize", Enum::from_u32(2)),
            );
            doc.dom.insert(
                rts,
                InstanceBuilder::new("UIListLayout")
                    .with_property("FillDirection", Enum::from_u32(0)),
            );
            doc.dom.insert(
                rts,
                InstanceBuilder::new("TextLabel")
                    .with_property("Size", UDim2::new(UDim::new(0.0, 412), UDim::new(0.0, 42)))
                    .with_property("Text", "Experience or Person?"),
            );
            let rts_container = doc.dom.insert(
                rts,
                InstanceBuilder::new("Frame")
                    .with_property("Size", UDim2::new(UDim::new(0.0, 320), UDim::new(1.0, 0))),
            );
            doc.dom.insert(
                rts_container,
                InstanceBuilder::new("UIListLayout")
                    .with_property("FillDirection", Enum::from_u32(0)),
            );
            doc.dom.insert(
                rts_container,
                InstanceBuilder::new("Frame")
                    .with_property("Size", UDim2::new(UDim::new(0.0, 256), UDim::new(0.0, 33))),
            );

            // 2. MenuItemsContainer (Auto=Y, plain) -> MenuItems1 (1,0,1,0 plain) -> MenuItems2 (1,0,1,0 Vertical UIListLayout)
            let mic = doc.dom.insert(
                page,
                InstanceBuilder::new("Frame")
                    .with_property("Size", UDim2::new(UDim::new(1.0, 0), UDim::new(0.0, 0)))
                    .with_property("AutomaticSize", Enum::from_u32(2)),
            );
            let mi1 = doc.dom.insert(
                mic,
                InstanceBuilder::new("Frame")
                    .with_property("Size", UDim2::new(UDim::new(1.0, 0), UDim::new(1.0, 0))),
            );
            let mi2 = doc.dom.insert(
                mi1,
                InstanceBuilder::new("Frame")
                    .with_property("Size", UDim2::new(UDim::new(1.0, 0), UDim::new(1.0, 0))),
            );
            doc.dom.insert(
                mi2,
                InstanceBuilder::new("UIListLayout")
                    .with_property("FillDirection", Enum::from_u32(1)),
            );
            for h in [50, 60, 74] {
                doc.dom.insert(
                    mi2,
                    InstanceBuilder::new("Frame")
                        .with_property("Size", UDim2::new(UDim::new(1.0, 0), UDim::new(0.0, h))),
                );
            }

            let ctx = egui::Context::default();
            let mut gui = Gui::default();
            let cam = Camera::default();
            let mut store = AssetStore::default();
            let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, parent_h));
            let mut input = DrawIn { render_state: None, doc: &doc, cam: &cam, rect, store: &mut store, doc_dir: None, playing: false, fixed_step: true, roots: Default::default() };
            let mut out = ctx.run_ui(Default::default(), |ui| {
                let mut walk = Walk { gui: &mut gui, ctx: ui.ctx(), input: &mut input, items: Vec::new(), hits: Vec::new(), seq: 0, boxes: Vec::new(), global_z: false, abs_offset: [0.0; 2], screen: None, fullscreen_ext: None, cur: Ref::none(), rec: Vec::new(), replaying: 0, clip_stack: Vec::new(), table_cells: HashMap::new() };
                walk.children(page, rect, Down { aff: Aff::ID, clip: rect, alpha: 1.0, tint: [1.0; 3], scale: 1.0, z: 0, turn: 0.0 });
                let b = |r: Ref| walk.boxes.iter().find(|(k, _)| *k == r).unwrap().1;
                assert!((b(rts).size[1] - 42.0).abs() < 0.5, "parent_h={parent_h} rts={:?}", b(rts).size);
                assert!((b(rts_container).size[1] - 42.0).abs() < 0.5, "parent_h={parent_h} rts_container={:?}", b(rts_container).size);
                assert!((b(mic).size[1] - 184.0).abs() < 0.5, "parent_h={parent_h} mic={:?}", b(mic).size);
                assert!((b(mi1).size[1] - 184.0).abs() < 0.5, "parent_h={parent_h} mi1={:?}", b(mi1).size);
                assert!((b(mi2).size[1] - 184.0).abs() < 0.5, "parent_h={parent_h} mi2={:?}", b(mi2).size);
            });
            out.textures_delta.clear();
        }
    }

    /// Help tab ControlActionRow regression: a horizontal `Wraps=true,
    /// HorizontalFlex=Fill, AutomaticSize=Y` row flexes its
    /// `Size=(0,0,0,0), AutomaticSize=Y` children per line and re-measures
    /// their AutomaticSize.Y height at their flexed widths instead of keeping
    /// 0-px character-wrapped heights (~200 px).
    #[test]
    fn wrapping_flex_fill_row_remeasures_auto_y_children_at_flexed_width() {
        let mut doc = Document::new_place();
        let root = doc.dom.root_ref();
        let col = doc.dom.insert(
            root,
            InstanceBuilder::new("Frame")
                .with_property("Size", UDim2::new(UDim::new(0.0, 261), UDim::new(0.0, 500))),
        );
        let row = doc.dom.insert(
            col,
            InstanceBuilder::new("Frame")
                .with_property("Size", UDim2::new(UDim::new(1.0, 0), UDim::new(0.0, 0)))
                .with_property("AutomaticSize", Enum::from_u32(2)),
        );
        doc.dom.insert(
            row,
            InstanceBuilder::new("UIPadding")
                .with_property("PaddingLeft", UDim::new(0.0, 8))
                .with_property("PaddingRight", UDim::new(0.0, 8))
                .with_property("PaddingTop", UDim::new(0.0, 8))
                .with_property("PaddingBottom", UDim::new(0.0, 8)),
        );
        doc.dom.insert(
            row,
            InstanceBuilder::new("UIListLayout")
                .with_property("FillDirection", Enum::from_u32(0))
                .with_property("Wraps", true)
                .with_property("HorizontalFlex", Enum::from_u32(1))
                .with_property("Padding", UDim::new(0.0, 8)),
        );
        let make_col = |doc: &mut Document, text: &str| {
            let c = doc.dom.insert(
                row,
                InstanceBuilder::new("Frame")
                    .with_property("Size", UDim2::new(UDim::new(0.0, 0), UDim::new(0.0, 0)))
                    .with_property("AutomaticSize", Enum::from_u32(2)),
            );
            doc.dom.insert(c, InstanceBuilder::new("UIListLayout").with_property("FillDirection", Enum::from_u32(1)));
            doc.dom.insert(
                c,
                InstanceBuilder::new("TextLabel")
                    .with_property("Size", UDim2::new(UDim::new(0.0, 0), UDim::new(0.0, 0)))
                    .with_property("AutomaticSize", Enum::from_u32(3))
                    .with_property("Font", Enum::from_u32(3))
                    .with_property("Text", text)
                    .with_property("TextSize", 14.0f32)
                    .with_property("TextWrapped", true),
            );
            c
        };
        let action_col = make_col(&mut doc, "Move forward");
        // InputLabelContainer holds a nested wrapping auto-xy row ("W" + "/Up arrow"):
        // must lay out against the flexed 118.5 px width, not a stale 0 px auto_bases.
        let input_col = doc.dom.insert(
            row,
            InstanceBuilder::new("Frame")
                .with_property("Size", UDim2::new(UDim::new(0.0, 0), UDim::new(0.0, 0)))
                .with_property("AutomaticSize", Enum::from_u32(2)),
        );
        doc.dom.insert(input_col, InstanceBuilder::new("UIListLayout").with_property("FillDirection", Enum::from_u32(1)));
        let input_label = doc.dom.insert(
            input_col,
            InstanceBuilder::new("Frame")
                .with_property("Size", UDim2::new(UDim::new(0.0, 0), UDim::new(0.0, 0)))
                .with_property("AutomaticSize", Enum::from_u32(3)),
        );
        doc.dom.insert(
            input_label,
            InstanceBuilder::new("UIListLayout")
                .with_property("FillDirection", Enum::from_u32(0))
                .with_property("Wraps", true),
        );
        for part in ["W", "/Up arrow"] {
            let wrap = doc.dom.insert(
                input_label,
                InstanceBuilder::new("Frame")
                    .with_property("Size", UDim2::new(UDim::new(0.0, 0), UDim::new(0.0, 0)))
                    .with_property("AutomaticSize", Enum::from_u32(3)),
            );
            doc.dom.insert(
                wrap,
                InstanceBuilder::new("TextLabel")
                    .with_property("Size", UDim2::new(UDim::new(0.0, 0), UDim::new(0.0, 0)))
                    .with_property("AutomaticSize", Enum::from_u32(3))
                    .with_property("Font", Enum::from_u32(3))
                    .with_property("Text", part)
                    .with_property("TextSize", 14.0f32)
                    .with_property("TextWrapped", true),
            );
        }

        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(261.0, 500.0));
        let mut input = DrawIn { render_state: None, doc: &doc, cam: &cam, rect, store: &mut store, doc_dir: None, playing: false, fixed_step: true, roots: Default::default() };
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let mut walk = Walk { gui: &mut gui, ctx: ui.ctx(), input: &mut input, items: Vec::new(), hits: Vec::new(), seq: 0, boxes: Vec::new(), global_z: false, abs_offset: [0.0; 2], screen: None, fullscreen_ext: None, cur: Ref::none(), rec: Vec::new(), replaying: 0, clip_stack: Vec::new(), table_cells: HashMap::new() };
            walk.children(col, rect, Down { aff: Aff::ID, clip: rect, alpha: 1.0, tint: [1.0; 3], scale: 1.0, z: 0, turn: 0.0 });
            let b = |r: Ref| walk.boxes.iter().find(|(k, _)| *k == r).unwrap().1;
            let (rb, ab, ib, ilb) = (b(row), b(action_col), b(input_col), b(input_label));
            // 261 - 16 padding - 8 gap = 237 -> 118.5 px each, single line tall (~15-18 px).
            assert!((ab.size[0] - 118.5).abs() < 1.0, "action_col={:?}", ab.size);
            assert!((ib.size[0] - 118.5).abs() < 1.0, "input_col={:?}", ib.size);
            assert!(ab.size[1] < 28.0 && ab.size[1] >= 14.0, "action_col should be single-line tall: {:?}", ab.size);
            assert!(ib.size[1] < 28.0 && ib.size[1] >= 14.0, "input_col should be single-line tall: {:?}", ib.size);
            assert!(ilb.size[0] > 40.0 && ilb.size[1] < 28.0, "input_label should stay single-line horizontal: {:?}", ilb.size);
            assert!(rb.size[1] < 45.0 && rb.size[1] >= 30.0, "row should be compact (~33 px): {:?}", rb.size);
        });
        out.textures_delta.clear();
    }

    /// Help tab KeyboardHelpPage regression: a vertical `Wraps=true,
    /// AutomaticSize=Y` list wraps into multiple columns at its available
    /// height, sorting children by `SortOrder` before wrapping.
    #[test]
    fn vertical_wrapping_auto_y_list_wraps_at_available_height_in_layout_order() {
        let mut doc = Document::new_place();
        let root = doc.dom.root_ref();
        let viewport = doc.dom.insert(
            root,
            InstanceBuilder::new("Frame")
                .with_property("Size", UDim2::new(UDim::new(0.0, 800), UDim::new(0.0, 580))),
        );
        let page = doc.dom.insert(
            viewport,
            InstanceBuilder::new("Frame")
                .with_property("Size", UDim2::new(UDim::new(1.0, 0), UDim::new(0.0, 0)))
                .with_property("AutomaticSize", Enum::from_u32(2)),
        );
        doc.dom.insert(
            page,
            InstanceBuilder::new("UIListLayout")
                .with_property("FillDirection", Enum::from_u32(1))
                .with_property("Wraps", true)
                .with_property("SortOrder", Enum::from_u32(2)),
        );
        // Inserted out of LayoutOrder (matches Help.Page DOM order: 1, 2, 5, 4, 3).
        let mut add_group = |lo: i32, h: i32| {
            doc.dom.insert(
                page,
                InstanceBuilder::new("Frame")
                    .with_property("LayoutOrder", lo)
                    .with_property("Size", UDim2::new(UDim::new(1.0 / 3.0, -1), UDim::new(0.0, h))),
            )
        };
        let g1 = add_group(1, 210);
        let g2 = add_group(2, 140);
        let g5 = add_group(5, 175);
        let g4 = add_group(4, 280);
        let g3 = add_group(3, 140);

        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 580.0));
        let mut input = DrawIn { render_state: None, doc: &doc, cam: &cam, rect, store: &mut store, doc_dir: None, playing: false, fixed_step: true, roots: Default::default() };
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let mut walk = Walk { gui: &mut gui, ctx: ui.ctx(), input: &mut input, items: Vec::new(), hits: Vec::new(), seq: 0, boxes: Vec::new(), global_z: false, abs_offset: [0.0; 2], screen: None, fullscreen_ext: None, cur: Ref::none(), rec: Vec::new(), replaying: 0, clip_stack: Vec::new(), table_cells: HashMap::new() };
            walk.children(viewport, rect, Down { aff: Aff::ID, clip: rect, alpha: 1.0, tint: [1.0; 3], scale: 1.0, z: 0, turn: 0.0 });
            let b = |r: Ref| walk.boxes.iter().find(|(k, _)| *k == r).unwrap().1;
            // Column 1: g1(210) + g2(140) + g3(140) = 490 <= 580; Column 2: g4(280) + g5(175) = 455 <= 580.
            assert!((b(page).size[1] - 490.0).abs() < 0.5, "page={:?}", b(page).size);
            assert!(b(g1).pos[0].abs() < 0.5 && b(g2).pos[0].abs() < 0.5 && b(g3).pos[0].abs() < 0.5, "col1 x: {:?} {:?} {:?}", b(g1).pos, b(g2).pos, b(g3).pos);
            let col2_x = 800.0 / 3.0 - 1.0;
            assert!((b(g4).pos[0] - col2_x).abs() < 1.0 && b(g4).pos[1].abs() < 0.5, "g4={:?}", b(g4).pos);
            assert!((b(g5).pos[0] - col2_x).abs() < 1.0 && (b(g5).pos[1] - 280.0).abs() < 0.5, "g5={:?}", b(g5).pos);
        });
        out.textures_delta.clear();
    }

    /// Context-menu dropdown shadow regression: an AutomaticSize.Y overlay holding
    /// a content `Holder` alongside a `ShadowHolder` (both the FrameFill ->
    /// DropShadow -> centered ShadowImage pattern and a direct Scale=1,+24
    /// sibling) must stabilize on frame 1 and stay bit-exact across 20 frames
    /// without expanding downward every frame.
    #[test]
    fn dropdown_shadow_overlay_stabilizes_across_20_frames() {
        use rbx_dom_weak::types::{Vector2, Variant};

        // 1. FrameFill + DropShadow + centered ShadowImage hierarchy (UI Labs Dropdown).
        let mut doc = Document::new_place();
        let root = doc.dom.root_ref();
        let screen = doc.dom.insert(
            root,
            InstanceBuilder::new("Frame")
                .with_property("Size", UDim2::new(UDim::new(0.0, 1280), UDim::new(0.0, 720))),
        );
        let overlay = doc.dom.insert(
            screen,
            InstanceBuilder::new("Frame")
                .with_property("Size", UDim2::new(UDim::new(0.0, 220), UDim::new(0.0, 0)))
                .with_property("AutomaticSize", Enum::from_u32(2)),
        );
        let holder = doc.dom.insert(
            overlay,
            InstanceBuilder::new("Frame")
                .with_property("Size", UDim2::new(UDim::new(1.0, 0), UDim::new(0.0, 0)))
                .with_property("AutomaticSize", Enum::from_u32(2)),
        );
        doc.dom.insert(
            holder,
            InstanceBuilder::new("UIListLayout")
                .with_property("FillDirection", Enum::from_u32(1))
                .with_property("Padding", UDim::new(0.0, 1)),
        );
        for _ in 0..4 {
            doc.dom.insert(
                holder,
                InstanceBuilder::new("Frame")
                    .with_property("Size", UDim2::new(UDim::new(1.0, 0), UDim::new(0.0, 24))),
            );
        }
        // 4 * 24 + 3 * 1 = 99 px
        let shadow_holder = doc.dom.insert(
            overlay,
            InstanceBuilder::new("Frame")
                .with_property("Size", UDim2::new(UDim::new(1.0, 0), UDim::new(0.0, 0))),
        );
        let drop_shadow = doc.dom.insert(
            shadow_holder,
            InstanceBuilder::new("Frame")
                .with_property("Size", UDim2::new(UDim::new(1.0, 0), UDim::new(1.0, 0))),
        );
        doc.dom.insert(
            drop_shadow,
            InstanceBuilder::new("ImageLabel")
                .with_property("AnchorPoint", Vector2::new(0.5, 0.5))
                .with_property("Position", UDim2::new(UDim::new(0.5, 3), UDim::new(0.5, 3)))
                .with_property("Size", UDim2::new(UDim::new(1.0, 6), UDim::new(1.0, 6))),
        );

        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(1280.0, 720.0));
        let mut first_h = None;
        for frame in 0..20 {
            let mut overlay_h = 0.0f32;
            {
                let mut input = DrawIn { render_state: None, doc: &doc, cam: &cam, rect, store: &mut store, doc_dir: None, playing: false, fixed_step: true, roots: Default::default() };
                let mut out = ctx.run_ui(Default::default(), |ui| {
                    let mut walk = Walk { gui: &mut gui, ctx: ui.ctx(), input: &mut input, items: Vec::new(), hits: Vec::new(), seq: 0, boxes: Vec::new(), global_z: false, abs_offset: [0.0; 2], screen: None, fullscreen_ext: None, cur: Ref::none(), rec: Vec::new(), replaying: 0, clip_stack: Vec::new(), table_cells: HashMap::new() };
                    walk.children(screen, rect, Down { aff: Aff::ID, clip: rect, alpha: 1.0, tint: [1.0; 3], scale: 1.0, z: 0, turn: 0.0 });
                    overlay_h = walk.boxes.iter().find(|(k, _)| *k == overlay).unwrap().1.size[1];
                });
                out.textures_delta.clear();
            }
            let expected = *first_h.get_or_insert(overlay_h);
            assert_eq!(overlay_h, 99.0, "frame {frame}: expected 99.0, got {overlay_h}");
            assert_eq!(overlay_h.to_bits(), expected.to_bits(), "frame {frame}: drifted from frame 0");
            // Simulate FrameFill's RenderStepped callback copying Overlay.AbsoluteSize.Y into ShadowHolder.Size.Y.Offset.
            doc.set_prop_live(
                shadow_holder,
                rbx_dom_weak::ustr("Size"),
                Variant::UDim2(UDim2::new(UDim::new(1.0, 0), UDim::new(0.0, overlay_h.round() as i32))),
            );
        }

        // 2. Direct Scale=1, Offset=+24 ShadowHolder sibling under AutomaticSize.Y Overlay.
        let overlay2 = doc.dom.insert(
            screen,
            InstanceBuilder::new("Frame")
                .with_property("Size", UDim2::new(UDim::new(0.0, 220), UDim::new(0.0, 0)))
                .with_property("AutomaticSize", Enum::from_u32(2)),
        );
        doc.dom.insert(
            overlay2,
            InstanceBuilder::new("Frame")
                .with_property("Size", UDim2::new(UDim::new(1.0, 0), UDim::new(0.0, 100))),
        );
        doc.dom.insert(
            overlay2,
            InstanceBuilder::new("Frame")
                .with_property("AnchorPoint", Vector2::new(0.5, 0.5))
                .with_property("Position", UDim2::new(UDim::new(0.5, 0), UDim::new(0.5, 0)))
                .with_property("Size", UDim2::new(UDim::new(1.0, 24), UDim::new(1.0, 24))),
        );
        let mut first_h2 = None;
        for frame in 0..20 {
            let mut h2 = 0.0f32;
            let mut input = DrawIn { render_state: None, doc: &doc, cam: &cam, rect, store: &mut store, doc_dir: None, playing: false, fixed_step: true, roots: Default::default() };
            let mut out = ctx.run_ui(Default::default(), |ui| {
                let mut walk = Walk { gui: &mut gui, ctx: ui.ctx(), input: &mut input, items: Vec::new(), hits: Vec::new(), seq: 0, boxes: Vec::new(), global_z: false, abs_offset: [0.0; 2], screen: None, fullscreen_ext: None, cur: Ref::none(), rec: Vec::new(), replaying: 0, clip_stack: Vec::new(), table_cells: HashMap::new() };
                walk.children(screen, rect, Down { aff: Aff::ID, clip: rect, alpha: 1.0, tint: [1.0; 3], scale: 1.0, z: 0, turn: 0.0 });
                h2 = walk.boxes.iter().find(|(k, _)| *k == overlay2).unwrap().1.size[1];
            });
            out.textures_delta.clear();
            let expected = *first_h2.get_or_insert(h2);
            assert_eq!(h2.to_bits(), expected.to_bits(), "direct sibling frame {frame}: drifted ({h2} != {expected})");
        }
    }

    /// A family egui doesn't know (its font loading, missing or failed) draws
    /// and measures in the default font instead of panicking in epaint, and
    /// the probe fonts are made again once the face is there.
    #[test]
    fn text_jobs_naming_an_unregistered_family_fall_back() {
        let name = "rbx:rbxasset://fonts/SourceSansPro-Regular.ttf";
        let family = FontFamily::Name(name.into());
        let ctx = egui::Context::default();
        ctx.run_ui(Default::default(), |_| {}).textures_delta.clear();
        let job = |family: FontFamily| LayoutJob::simple_singleline("Play".into(), FontId::new(20.0, family), Color32::WHITE);
        let mut fit = TextFitCache::default();
        let plain = fit.layout_now(&ctx, job(FontFamily::Proportional));
        assert_eq!(fit.layout_now(&ctx, job(family.clone())).rect, plain.rect);
        assert_eq!(fit.probe(&ctx, job(family.clone())).expect("unbudgeted").rect, plain.rect);

        let data = egui::FontDefinitions::default().font_data["Hack"].clone();
        ctx.add_font(egui::epaint::text::FontInsert::new(
            name,
            (*data).clone(),
            vec![egui::epaint::text::InsertFontFamily { family: family.clone(), priority: egui::epaint::text::FontPriority::Highest }],
        ));
        ctx.run_ui(Default::default(), |_| {}).textures_delta.clear();
        let real = fit.layout_now(&ctx, job(family.clone()));
        assert!((real.rect.width() - plain.rect.width()).abs() > 1.0, "the real face once it is bound");
        assert_eq!(fit.probe(&ctx, job(family)).expect("unbudgeted").rect.width(), real.rect.width());
    }

    #[test]
    fn cloud_italic_face_is_not_double_italicized_and_synthetic_italic_aligns_stroke() {
        // 1. Numeric cloud asset IDs marked italic via family metadata must report
        //    face_is_italic() == true so they do not receive synthetic oblique shear.
        let cloud_italic = FontFamily::Name("rbx:rbxassetid://11598119154".into());
        let cloud_upright = FontFamily::Name("rbx:rbxassetid://11598118540".into());
        crate::gui::note_face_italic("rbx:rbxassetid://11598119154", true);
        crate::gui::note_face_italic("rbx:rbxassetid://11598118540", false);
        assert!(crate::gui::face_is_italic(&cloud_italic));
        assert!(!crate::gui::face_is_italic(&cloud_upright));

        // 2. When synthetic oblique IS used (upright face + italics = true),
        //    fill and taller UIStroke outline quads must shear around the exact
        //    same baseline so their horizontal centers stay aligned.
        let ctx = egui::Context::default();
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let make_job = |outline: Option<GlyphOutline>| {
                let mut job = LayoutJob::default();
                let mut f = TextFormat::simple(FontId::proportional(48.0), Color32::WHITE);
                f.italics = true;
                f.outline = outline;
                job.append("H", 0.0, f);
                job.round_output_to_gui = false;
                job
            };
            let fill = ui.ctx().fonts_mut(|f| f.layout_job(make_job(None)));
            let stroke = ui.ctx().fonts_mut(|f| {
                f.layout_job(make_job(Some(GlyphOutline { radius: 6.0, join: OutlineJoin::Round })))
            });
            let fverts = &fill.rows[0].row.visuals.mesh.vertices;
            let sverts = &stroke.rows[0].row.visuals.mesh.vertices;
            assert!(fverts.len() >= 4 && sverts.len() >= 4);
            // Vertex 0/1 = top-left/top-right, Vertex 2/3 = bottom-left/bottom-right.
            let fill_top_cx = 0.5 * (fverts[0].pos.x + fverts[1].pos.x);
            let stroke_top_cx = 0.5 * (sverts[0].pos.x + sverts[1].pos.x);
            let fill_bot_cx = 0.5 * (fverts[2].pos.x + fverts[3].pos.x);
            let stroke_bot_cx = 0.5 * (sverts[2].pos.x + sverts[3].pos.x);
            // Baseline-centered shear moves top & bottom symmetrically around the
            // glyph midpoint, keeping the stroke quad centered over the fill quad.
            let fill_mid_cx = 0.5 * (fill_top_cx + fill_bot_cx);
            let stroke_mid_cx = 0.5 * (stroke_top_cx + stroke_bot_cx);
            assert!(
                (fill_mid_cx - stroke_mid_cx).abs() < 1.0,
                "stroke mid_cx={stroke_mid_cx} drifted from fill mid_cx={fill_mid_cx}"
            );
            // And the top-vs-bottom slant slope matches ~tan(12 deg) ≈ 0.2126 on both.
            let fill_slope = (fill_top_cx - fill_bot_cx) / (fverts[2].pos.y - fverts[0].pos.y).max(1.0);
            let stroke_slope = (stroke_top_cx - stroke_bot_cx) / (sverts[2].pos.y - sverts[0].pos.y).max(1.0);
            assert!((fill_slope - 0.21255656).abs() < 0.01, "fill_slope={fill_slope}");
            assert!((stroke_slope - 0.21255656).abs() < 0.01, "stroke_slope={stroke_slope}");
        });
        out.textures_delta.clear();
    }

    /// UIShadow Mode Text: the drawn glyphs' alpha beside a stem falls off as a
    /// blur that widens with BlurRadius, at one quad per glyph.
    #[test]
    fn text_shadow_is_a_blur_that_widens_with_blur_radius() {
        let mut doc = Document::new_place();
        let page = doc.dom.insert(doc.dom.root_ref(), InstanceBuilder::new("Frame"));
        for (i, blur) in [0, 1, 2, 4, 16].into_iter().enumerate() {
            let label = doc.dom.insert(page, InstanceBuilder::new("TextLabel")
                .with_property("Text", "I")
                .with_property("BackgroundTransparency", 1.0f32)
                .with_property("TextSize", 60.0f32)
                .with_property("Position", UDim2::new(UDim::new(0.0, 0), UDim::new(0.0, 100 * i as i32)))
                .with_property("Size", UDim2::new(UDim::new(0.0, 200), UDim::new(0.0, 100))));
            doc.dom.insert(label, InstanceBuilder::new("UIShadow")
                .with_property("Mode", Enum::from_u32(1))
                .with_property("BlurRadius", UDim::new(0.0, blur)));
        }
        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(200.0, 500.0));
        let mut input = DrawIn { render_state: None, doc: &doc, cam: &cam, rect, store: &mut store, doc_dir: None, playing: false, fixed_step: true, roots: Default::default() };
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let mut walk = Walk { gui: &mut gui, ctx: ui.ctx(), input: &mut input, items: Vec::new(), hits: Vec::new(), seq: 0, boxes: Vec::new(), global_z: false, abs_offset: [0.0; 2], screen: None, fullscreen_ext: None, cur: Ref::none(), rec: Vec::new(), replaying: 0, table_cells: HashMap::new(), clip_stack: Vec::new() };
            walk.children(page, rect, Down { aff: Aff::ID, clip: rect, alpha: 1.0, tint: [1.0; 3], scale: 1.0, z: 0, turn: 0.0 });
            let texts: Vec<&TextShape> = walk.items.iter().filter_map(|it| match &it.shape { Shape::Text(t) => Some(t), _ => None }).collect();
            assert_eq!(texts.len(), 10, "one shadow and one fill per label");
            let atlas = ui.ctx().fonts(|f| f.image());
            // Alpha `dx` px right of the stem's edge, halfway up the text.
            let alpha = |shadow: &TextShape, fill: &TextShape, dx: f32| -> f32 {
                let quad = |t: &TextShape| {
                    let pr = &t.galley.rows[0];
                    let v = &pr.row.visuals.mesh.vertices;
                    assert_eq!(v.len(), 4, "one quad per glyph");
                    let off = t.pos.to_vec2() + pr.pos.to_vec2();
                    (Rect::from_min_max(v[0].pos + off, v[3].pos + off), Rect::from_min_max(v[0].uv, v[3].uv))
                };
                let ((q, uv), (ink, _)) = (quad(shadow), quad(fill));
                let p = Pos2::new(ink.right() + dx, ink.center().y);
                if !q.contains(p) {
                    return 0.0;
                }
                // (bilinear, as the GPU samples)
                let u = uv.left() + (p.x - q.left()) / q.width() * uv.width() - 0.5;
                let v = uv.top() + (p.y - q.top()) / q.height() * uv.height() - 0.5;
                let texel = |x: f32, y: f32| atlas[(x as usize, y as usize)].a() as f32 / 255.0;
                let row = |y: f32| texel(u.floor(), y) * (1.0 - u.fract()) + texel(u.floor() + 1.0, y) * u.fract();
                row(v.floor()) * (1.0 - v.fract()) + row(v.floor() + 1.0) * v.fract()
            };
            // How far out the shadow stays above 2%.
            let reach: Vec<f32> = texts.chunks_exact(2)
                .map(|t| (0..200).map(|i| i as f32 * 0.5).take_while(|&dx| alpha(t[0], t[1], dx) > 0.02).last().unwrap_or(0.0))
                .collect();
            assert!(reach[0] <= 1.0, "BlurRadius 0 is the text itself: {reach:?}");
            for (w, least) in reach.windows(2).zip([1.0, 1.0, 2.0, 8.0]) {
                assert!(w[1] >= w[0] + least, "a wider BlurRadius reaches further: {reach:?}");
            }
            // No plateau and no outline: it only ever falls, gradually.
            let four: Vec<f32> = (0..12).map(|i| alpha(texts[6], texts[7], i as f32)).collect();
            assert!(four.windows(2).all(|w| w[1] <= w[0] + 0.005 && w[0] - w[1] < 0.12), "{four:?}");
        });
        out.textures_delta.clear();
    }

    /// Issue #266: Merriweather Bold Italic drew slanted twice. Its file is a
    /// cloud asset without "Italic" in its name, so an oblique was put on top
    /// of the real italic.
    #[test]
    fn merriweather_bold_italic_is_its_own_face_without_an_oblique() {
        // (the faces of Studio's Merriweather.json; any font file stands in)
        let bytes = egui::FontDefinitions::default().font_data["Hack"].font.to_vec();
        let pid = std::process::id();
        // (served from memory, but parsed as a cloud asset: `asset_ref`)
        let id = |n: u64| format!("rbxtemp://roblox.com/test-{pid}?id={n}");
        let face = |weight: u32, style: &str, n: u64| format!(r#"{{"name":"{weight}","weight":{weight},"style":"{style}","assetId":"{}"}}"#, id(n));
        let faces = [
            (400, "normal", 1), (400, "italic", 2), (700, "normal", 8075182406),
            (700, "italic", 8075183147), (900, "normal", 8075179098), (900, "italic", 8075181261),
        ];
        let family = format!("rbxtemp://rustudio/merriweather-{pid}.json");
        let json = faces.map(|(w, s, n)| face(w, s, n)).join(",");
        rustudio_core::assets::register_generated(&family, format!(r#"{{"faces":[{json}]}}"#).into_bytes());
        for (_, _, n) in faces {
            rustudio_core::assets::register_generated(&id(n), bytes.clone());
        }

        let mut doc = Document::new_place();
        let page = doc.dom.insert(doc.dom.root_ref(), InstanceBuilder::new("Frame"));
        doc.dom.insert(page, InstanceBuilder::new("TextLabel")
            .with_property("Text", "Shadow")
            .with_property("FontFace", rbx_dom_weak::types::Font::new(&family, rbx_dom_weak::types::FontWeight::Bold, rbx_dom_weak::types::FontStyle::Italic))
            .with_property("Size", UDim2::new(UDim::new(0.0, 200), UDim::new(0.0, 50))));
        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(200.0, 50.0));
        let mut drawn = None;
        for _ in 0..4 {
            let mut input = DrawIn { render_state: None, doc: &doc, cam: &cam, rect, store: &mut store, doc_dir: None, playing: false, fixed_step: true, roots: Default::default() };
            let mut out = ctx.run_ui(Default::default(), |ui| {
                let mut walk = Walk { gui: &mut gui, ctx: ui.ctx(), input: &mut input, items: Vec::new(), hits: Vec::new(), seq: 0, boxes: Vec::new(), global_z: false, abs_offset: [0.0; 2], screen: None, fullscreen_ext: None, cur: Ref::none(), rec: Vec::new(), replaying: 0, table_cells: HashMap::new(), clip_stack: Vec::new() };
                walk.children(page, rect, Down { aff: Aff::ID, clip: rect, alpha: 1.0, tint: [1.0; 3], scale: 1.0, z: 0, turn: 0.0 });
                drawn = walk.items.iter().find_map(|it| match &it.shape { Shape::Text(t) => Some(t.galley.job.sections[0].format.clone()), _ => None });
            });
            out.textures_delta.clear();
        }
        let format = drawn.expect("the label's text");
        assert_eq!(format.font_id.family, FontFamily::Name(format!("rbx:{}", id(8075183147)).into()));
        assert!(!format.italics, "the face is already italic");
        rustudio_core::assets::unregister_generated(&family);
        for (_, _, n) in faces {
            rustudio_core::assets::unregister_generated(&id(n));
        }
    }

    #[test]
    fn scaled_size_text_stroke_respects_ui_scale_above_100px() {
        let mut doc = Document::new_place();
        let root = doc.dom.root_ref();
        let page = doc.dom.insert(root, InstanceBuilder::new("Frame"));
        let scaled_holder = doc.dom.insert(
            page,
            InstanceBuilder::new("Frame")
                .with_property("Size", UDim2::new(UDim::new(0.0, 200), UDim::new(0.0, 100))),
        );
        doc.dom.insert(
            scaled_holder,
            InstanceBuilder::new("UIScale").with_property("Scale", 2.5f32),
        );
        let label = doc.dom.insert(
            scaled_holder,
            InstanceBuilder::new("TextLabel")
                .with_property("Text", "FIGHTERS")
                .with_property("Font", Enum::from_u32(3))
                .with_property("TextSize", 50.0f32)
                .with_property("Size", UDim2::new(UDim::new(1.0, 0), UDim::new(1.0, 0))),
        );
        doc.dom.insert(
            label,
            InstanceBuilder::new("UIStroke")
                .with_property("StrokeSizingMode", Enum::from_u32(1))
                .with_property("Thickness", 0.082f32),
        );

        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(600.0, 300.0));
        let mut input = DrawIn { render_state: None, doc: &doc, cam: &cam, rect, store: &mut store, doc_dir: None, playing: false, fixed_step: true, roots: Default::default() };
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let mut walk = Walk { gui: &mut gui, ctx: ui.ctx(), input: &mut input, items: Vec::new(), hits: Vec::new(), seq: 0, boxes: Vec::new(), global_z: false, abs_offset: [0.0; 2], screen: None, fullscreen_ext: None, cur: Ref::none(), rec: Vec::new(), replaying: 0, clip_stack: Vec::new(), table_cells: HashMap::new() };
            walk.children(page, rect, Down { aff: Aff::ID, clip: rect, alpha: 1.0, tint: [1.0; 3], scale: 1.0, z: 0, turn: 0.0 });
            let texts: Vec<&Item> = walk.items.iter().filter(|it| matches!(it.shape, Shape::Text(_))).collect();
            assert_eq!(texts.len(), 2, "expected stroke and fill galleys");
            let Shape::Text(outline) = &texts[0].shape else { unreachable!() };
            let radius = outline.galley.job.sections[0].format.outline.expect("outline").radius;
            // TextSize=50 * UIScale=2.5 = 125 px -> 0.082 * 125 = 10.25 px (not capped at 0.082 * 100 = 8.2).
            assert!((radius - 10.25).abs() < 0.05, "expected ~10.25 px stroke radius, got {radius}");
        });
        out.textures_delta.clear();
    }

    #[test]
    fn plain_text_color_and_alpha_changes_reuse_cached_galley() {
        let (mut doc, pg) = player_gui_doc();
        let sg = doc.dom.insert(pg, InstanceBuilder::new("ScreenGui"));
        let label = doc.dom.insert(
            sg,
            InstanceBuilder::new("TextLabel")
                .with_property("Size", UDim2::new(UDim::new(0.0, 200), UDim::new(0.0, 60)))
                .with_property("TextSize", 24.0f32)
                .with_property("Text", "100%")
                .with_property("TextColor3", rbx_dom_weak::types::Color3::new(1.0, 1.0, 1.0))
                .with_property("TextTransparency", 0.0f32),
        );
        let stroke = doc.dom.insert(
            label,
            InstanceBuilder::new("UIStroke")
                .with_property("Thickness", 2.0f32)
                .with_property("Color", rbx_dom_weak::types::Color3::new(0.0, 0.0, 0.0))
                .with_property("Transparency", 0.0f32),
        );

        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(500.0, 200.0));

        let mut run_pass = |doc: &Document, alpha: f32, tint: [f32; 3]| -> (Arc<egui::Galley>, Option<Color32>, Arc<egui::Galley>, Option<Color32>) {
            let mut input = DrawIn { render_state: None, doc, cam: &cam, rect, store: &mut store, doc_dir: None, playing: false, fixed_step: true, roots: Default::default() };
            let mut res = None;
            let mut out = ctx.run_ui(Default::default(), |ui| {
                let mut walk = Walk { gui: &mut gui, ctx: ui.ctx(), input: &mut input, items: Vec::new(), hits: Vec::new(), seq: 0, boxes: Vec::new(), global_z: false, abs_offset: [0.0; 2], screen: None, fullscreen_ext: None, cur: Ref::none(), rec: Vec::new(), replaying: 0, clip_stack: Vec::new(), table_cells: HashMap::new() };
                walk.children(sg, rect, Down { clip: rect, aff: Aff::ID, scale: 1.0, z: 0, alpha, tint, turn: 0.0 });
                let texts: Vec<&TextShape> = walk
                    .items
                    .iter()
                    .filter_map(|it| match &it.shape {
                        Shape::Text(ts) => Some(ts),
                        _ => None,
                    })
                    .collect();
                assert_eq!(texts.len(), 2, "expected stroke and fill text shapes");
                res = Some((
                    texts[0].galley.clone(),
                    texts[0].override_text_color,
                    texts[1].galley.clone(),
                    texts[1].override_text_color,
                ));
            });
            out.textures_delta.clear();
            res.unwrap()
        };

        // Warm up bundled font face registration on the fresh egui::Context.
        let _ = run_pass(&doc, 1.0, [1.0; 3]);
        let (stroke1, stroke_col1, fill1, fill_col1) = run_pass(&doc, 1.0, [1.0; 3]);
        // Animate TextColor3, TextTransparency, UIStroke Transparency, and parent GroupTransparency/tint.
        doc.dom.get_by_ref_mut(label).unwrap().properties.insert(
            rustudio_core::ukey!("TextColor3"),
            Variant::Color3(rbx_dom_weak::types::Color3::new(0.2, 0.8, 0.4)),
        );
        doc.dom.get_by_ref_mut(label).unwrap().properties.insert(
            rustudio_core::ukey!("TextTransparency"),
            Variant::Float32(0.5),
        );
        doc.dom.get_by_ref_mut(stroke).unwrap().properties.insert(
            rustudio_core::ukey!("Transparency"),
            Variant::Float32(0.25),
        );
        let (stroke2, stroke_col2, fill2, fill_col2) = run_pass(&doc, 0.5, [0.5, 1.0, 1.0]);

        assert!(Arc::ptr_eq(&fill1, &fill2), "plain-text fill galley must be reused across colour/alpha changes");
        assert!(Arc::ptr_eq(&stroke1, &stroke2), "plain-text UIStroke galley must be reused across colour/alpha changes");
        assert_ne!(fill_col1, fill_col2, "override_text_color must reflect updated fill colour/alpha");
        assert_ne!(stroke_col1, stroke_col2, "override_text_color must reflect updated stroke alpha");
    }

    #[test]
    fn text_scaled_picks_whole_number_size_under_fractional_ui_scale() {
        let (mut doc, pg) = player_gui_doc();
        let sg = doc.dom.insert(pg, InstanceBuilder::new("ScreenGui"));
        let holder = doc.dom.insert(
            sg,
            InstanceBuilder::new("Frame")
                .with_property("Size", UDim2::new(UDim::new(0.0, 400), UDim::new(0.0, 200))),
        );
        doc.dom.insert(holder, InstanceBuilder::new("UIScale").with_property("Scale", 1.37f32));
        doc.dom.insert(
            holder,
            InstanceBuilder::new("TextLabel")
                .with_property("Size", UDim2::new(UDim::new(1.0, 0), UDim::new(1.0, 0)))
                .with_property("TextScaled", true)
                .with_property("Text", "KO!"),
        );

        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 400.0));
        let mut input = DrawIn { render_state: None, doc: &doc, cam: &cam, rect, store: &mut store, doc_dir: None, playing: false, fixed_step: true, roots: Default::default() };
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let mut walk = Walk { gui: &mut gui, ctx: ui.ctx(), input: &mut input, items: Vec::new(), hits: Vec::new(), seq: 0, boxes: Vec::new(), global_z: false, abs_offset: [0.0; 2], screen: None, fullscreen_ext: None, cur: Ref::none(), rec: Vec::new(), replaying: 0, clip_stack: Vec::new(), table_cells: HashMap::new() };
            walk.children(sg, rect, Down { clip: rect, aff: Aff::ID, scale: 1.0, z: 0, alpha: 1.0, tint: [1.0; 3], turn: 0.0 });
            let ts = walk
                .items
                .iter()
                .find_map(|it| match &it.shape {
                    Shape::Text(ts) => Some(ts),
                    _ => None,
                })
                .expect("expected TextLabel galley");
            let sz = ts.galley.job.sections[0].format.studio_text_size.expect("studio_text_size");
            assert!(
                (sz - sz.round()).abs() < 1e-4,
                "TextScaled must pick a whole-number logical font size, got {sz}"
            );
        });
        out.textures_delta.clear();
    }

    /// As in Studio 0.751, TextScaled picks the same size whatever TextTruncate
    /// is. The text is cut only when a UITextSizeConstraint's MinTextSize keeps
    /// it too big for its box.
    #[test]
    fn text_scaled_fits_the_whole_text_before_truncating() {
        let (mut doc, pg) = player_gui_doc();
        let sg = doc.dom.insert(pg, InstanceBuilder::new("ScreenGui"));
        let rich = r#"AB <font size="8">one two three four five six seven</font>"#;
        let cases = [
            ("SAMPLE HEADING", (150, 30), false),
            ("SAMPLE HEADING", (80, 30), false),
            ("This is a longer sample sentence that has to wrap onto more than one line", (150, 60), false),
            ("one\ntwo two two two two\nthree", (120, 60), false),
            (rich, (60, 60), true),
        ];
        let mut label = |text: &str, (w, h): (i32, i32), rich: bool, truncate: u32, min: Option<i32>| {
            let l = doc.dom.insert(
                sg,
                InstanceBuilder::new("TextLabel")
                    .with_property("Size", UDim2::new(UDim::new(0.0, w), UDim::new(0.0, h)))
                    .with_property("TextScaled", true)
                    .with_property("TextWrapped", true)
                    .with_property("RichText", rich)
                    .with_property("TextTruncate", Variant::Enum(Enum::from_u32(truncate)))
                    .with_property("Text", text),
            );
            if let Some(min) = min {
                doc.dom.insert(l, InstanceBuilder::new("UITextSizeConstraint").with_property("MinTextSize", min));
            }
        };
        for (text, size, rich) in cases {
            for truncate in 0..3 {
                label(text, size, rich, truncate, None);
            }
        }
        for truncate in 0..3 {
            label("SAMPLE HEADING", (150, 30), false, truncate, Some(24));
        }

        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 400.0));
        let mut input = DrawIn { render_state: None, doc: &doc, cam: &cam, rect, store: &mut store, doc_dir: None, playing: false, fixed_step: true, roots: Default::default() };
        let mut drawn = Vec::new();
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let mut walk = Walk { gui: &mut gui, ctx: ui.ctx(), input: &mut input, items: Vec::new(), hits: Vec::new(), seq: 0, boxes: Vec::new(), global_z: false, abs_offset: [0.0; 2], screen: None, fullscreen_ext: None, cur: Ref::none(), rec: Vec::new(), replaying: 0, clip_stack: Vec::new(), table_cells: HashMap::new() };
            walk.children(sg, rect, Down { clip: rect, aff: Aff::ID, scale: 1.0, z: 0, alpha: 1.0, tint: [1.0; 3], turn: 0.0 });
            drawn = walk
                .items
                .iter()
                .filter_map(|it| match &it.shape {
                    Shape::Text(ts) => {
                        let size = ts.galley.job.sections[0].format.studio_text_size.expect("studio_text_size");
                        let shown: String = ts.galley.rows.iter().flat_map(|r| &r.row.glyphs).map(|g| g.chr).collect();
                        Some((size, ts.galley.rows.len(), shown))
                    }
                    _ => None,
                })
                .collect();
        });
        out.textures_delta.clear();
        assert_eq!(drawn.len(), cases.len() * 3 + 3);
        for (same, (text, size, _)) in drawn.chunks(3).zip(cases) {
            assert_eq!(same[0], same[1], "{text:?} in {size:?}: AtEnd differs from None");
            assert_eq!(same[0], same[2], "{text:?} in {size:?}: SplitWord differs from None");
            assert!(!same[0].2.contains('…'), "{text:?} in {size:?} was cut: {same:?}");
        }
        let held = &drawn[cases.len() * 3..];
        assert!(held.iter().all(|(size, ..)| *size == 24.0), "MinTextSize 24 sets the size: {held:?}");
        assert!(!held[0].2.contains('…') && held[1].2.ends_with('…') && held[2].2.ends_with('…'), "only AtEnd and SplitWord add an ellipsis: {held:?}");
    }

    #[test]
    fn rotated_clips_descendants_memo_replay_preserves_child_clipping() {
        let (mut doc, pg) = player_gui_doc();
        let sg = doc.dom.insert(pg, InstanceBuilder::new("ScreenGui"));
        let clipper = doc.dom.insert(
            sg,
            InstanceBuilder::new("Frame")
                .with_property("Position", UDim2::new(UDim::new(0.0, 200), UDim::new(0.0, 200)))
                .with_property("Size", UDim2::new(UDim::new(0.0, 100), UDim::new(0.0, 100)))
                .with_property("Rotation", 45.0f32)
                .with_property("ClipsDescendants", true)
                .with_property("BackgroundTransparency", 1.0f32),
        );
        // Wide child extending far past the 100x100 rotated clipper.
        let _child = doc.dom.insert(
            clipper,
            InstanceBuilder::new("Frame")
                .with_property("Position", UDim2::new(UDim::new(0.0, -200), UDim::new(0.0, 20)))
                .with_property("Size", UDim2::new(UDim::new(0.0, 500), UDim::new(0.0, 40)))
                .with_property("BackgroundColor3", rbx_dom_weak::types::Color3::new(1.0, 0.0, 0.0)),
        );
        let sibling = doc.dom.insert(
            sg,
            InstanceBuilder::new("Frame")
                .with_property("Position", UDim2::new(UDim::new(0.0, 10), UDim::new(0.0, 10)))
                .with_property("Size", UDim2::new(UDim::new(0.0, 20), UDim::new(0.0, 20)))
                .with_property("BackgroundColor3", rbx_dom_weak::types::Color3::new(0.0, 1.0, 0.0)),
        );

        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 600.0));

        let mut draw_red_x_bounds = |doc: &mut Document| -> (f32, f32) {
            gui.sync_roots(doc);
            let mut min_x = f32::INFINITY;
            let mut max_x = f32::NEG_INFINITY;
            let mut out = ctx.run_ui(Default::default(), |ui| {
                let painter = ui.painter_at(rect);
                gui.draw(
                    ui.ctx(),
                    &painter,
                    DrawIn {
                        render_state: None,
                        doc,
                        cam: &cam,
                        rect,
                        store: &mut store,
                        doc_dir: None,
                        playing: true,
                        fixed_step: true,
                        roots: Roots::View,
                    },
                );
            });
            for s in &out.shapes {
                if let Shape::Mesh(m) = &s.shape {
                    for v in &m.vertices {
                        if v.color.r() > 200 && v.color.g() < 20 {
                            min_x = min_x.min(v.pos.x);
                            max_x = max_x.max(v.pos.x);
                        }
                    }
                }
            }
            out.textures_delta.clear();
            (min_x, max_x)
        };

        // Frame 1: populate ScreenGui cache & memos. Rotated 100x100 square centered at (250, 250)
        // has half-diagonal ~70.71, so clipped red vertices must lie within [178, 322].
        let (min1, max1) = draw_red_x_bounds(&mut doc);
        assert!(min1 >= 178.0 && max1 <= 322.0, "frame 1 clipped bounds out of range: [{min1}, {max1}]");

        // Frame 2: add an unrelated child under sibling so ScreenGui re-walks and would hit
        // any memo for `clipper`. Child clipping must remain identical (no unclipped flicker).
        let added = doc.dom.insert(
            sibling,
            InstanceBuilder::new("Frame")
                .with_property("Size", UDim2::new(UDim::new(0.0, 10), UDim::new(0.0, 10))),
        );
        doc.mark_tree(added);
        let (min2, max2) = draw_red_x_bounds(&mut doc);
        assert!(
            min2 >= 178.0 && max2 <= 322.0 && (min2 - min1).abs() < 0.5 && (max2 - max1).abs() < 0.5,
            "frame 2 lost rotated ClipsDescendants clip on memo replay: [{min2}, {max2}] vs [{min1}, {max1}]"
        );
    }

    #[test]
    fn cross_root_reparent_invalidates_both_screen_gui_caches() {
        let (mut doc, pg) = player_gui_doc();
        let g1 = doc.dom.insert(pg, InstanceBuilder::new("ScreenGui").with_name("G1"));
        let g2 = doc.dom.insert(pg, InstanceBuilder::new("ScreenGui").with_name("G2"));
        let panel = doc.dom.insert(
            g1,
            InstanceBuilder::new("Frame")
                .with_property("Position", UDim2::new(UDim::new(0.0, 40), UDim::new(0.0, 40)))
                .with_property("Size", UDim2::new(UDim::new(0.0, 80), UDim::new(0.0, 80)))
                .with_property("BackgroundColor3", rbx_dom_weak::types::Color3::new(0.0, 0.0, 1.0)),
        );

        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(400.0, 300.0));

        let mut draw_blue_count = |doc: &mut Document| -> usize {
            gui.sync_roots(doc);
            let mut count = 0usize;
            let mut out = ctx.run_ui(Default::default(), |ui| {
                let painter = ui.painter_at(rect);
                gui.draw(
                    ui.ctx(),
                    &painter,
                    DrawIn {
                        render_state: None,
                        doc,
                        cam: &cam,
                        rect,
                        store: &mut store,
                        doc_dir: None,
                        playing: true,
                        fixed_step: true,
                        roots: Roots::View,
                    },
                );
            });
            for s in &out.shapes {
                if let Shape::Mesh(m) = &s.shape {
                    if m.vertices.iter().any(|v| v.color.b() > 200 && v.color.r() < 20) {
                        count += 1;
                    }
                }
            }
            out.textures_delta.clear();
            count
        };

        // Frame 1: both G1 and G2 populate their root caches.
        assert_eq!(draw_blue_count(&mut doc), 1, "frame 1 must draw blue frame in G1");
        // Reparent `panel` from G1 into cached empty G2.
        doc.dom.transfer_within(panel, g2);
        doc.mark_tree(panel);
        // Frame 2: both G1 and G2 must invalidate so `panel` draws immediately in G2 (not blank).
        assert_eq!(draw_blue_count(&mut doc), 1, "frame 2 must draw blue frame immediately after cross-root reparent");
    }

    #[test]
    fn viewport_frame_resize_keeps_previous_texture_instead_of_blank_frame() {
        let (mut doc, pg) = player_gui_doc();
        let sg = doc.dom.insert(pg, InstanceBuilder::new("ScreenGui"));
        let vf = doc.dom.insert(
            sg,
            InstanceBuilder::new("ViewportFrame")
                .with_property("Position", UDim2::new(UDim::new(0.0, 20), UDim::new(0.0, 20)))
                .with_property("Size", UDim2::new(UDim::new(0.0, 100), UDim::new(0.0, 100)))
                .with_property("BackgroundTransparency", 1.0f32),
        );
        doc.dom.insert(vf, InstanceBuilder::new("Part"));

        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(400.0, 300.0));
        let old_tex = egui::TextureId::User(101);
        let new_tex = egui::TextureId::User(102);

        let mut draw_vf_tex = |gui: &mut Gui, doc: &mut Document| -> Option<(egui::TextureId, f32)> {
            gui.sync_roots(doc);
            let mut found = None;
            let mut out = ctx.run_ui(Default::default(), |ui| {
                let painter = ui.painter_at(rect);
                gui.draw(
                    ui.ctx(),
                    &painter,
                    DrawIn {
                        render_state: None,
                        doc,
                        cam: &cam,
                        rect,
                        store: &mut store,
                        doc_dir: None,
                        playing: true,
                        fixed_step: true,
                        roots: Roots::View,
                    },
                );
            });
            for s in &out.shapes {
                if let Shape::Mesh(m) = &s.shape {
                    if matches!(m.texture_id, egui::TextureId::User(_)) {
                        let w = m.vertices.iter().map(|v| v.pos.x).fold(f32::NEG_INFINITY, f32::max)
                            - m.vertices.iter().map(|v| v.pos.x).fold(f32::INFINITY, f32::min);
                        found = Some((m.texture_id, w));
                    }
                }
            }
            out.textures_delta.clear();
            found
        };

        // Frame 1: VF has no texture yet (`has_unrendered_vfs() == true`).
        assert_eq!(draw_vf_tex(&mut gui, &mut doc), None);
        assert!(gui.has_unrendered_vfs());
        gui.set_vf_textures(|r| (r == vf).then_some((old_tex, [100, 100])));
        assert!(!gui.has_unrendered_vfs());
        let (t1, w1) = draw_vf_tex(&mut gui, &mut doc).expect("frame 1b must draw old_tex");
        assert_eq!(t1, old_tex);
        assert!((w1 - 100.0).abs() < 0.5);

        // Frame 2: resize VF to 150x100 while vf_tex still holds old_tex@[100,100].
        // Must NOT blank: must keep drawing old_tex stretched to 150px wide!
        doc.dom.get_by_ref_mut(vf).unwrap().properties.insert(
            rustudio_core::ukey!("Size"),
            Variant::UDim2(UDim2::new(UDim::new(0.0, 150), UDim::new(0.0, 100))),
        );
        doc.mark_prop(vf, rustudio_core::ukey!("Size"));
        let (t2, w2) = draw_vf_tex(&mut gui, &mut doc).expect("frame 2 resize must NOT blank ViewportFrame");
        assert_eq!(t2, old_tex);
        assert!((w2 - 150.0).abs() < 0.5, "stretched quad width must match new rect 150px, got {w2}");

        // Frame 3: renderer delivers new_tex@[150,100]; VF seamlessly switches to new_tex.
        gui.set_vf_textures(|r| (r == vf).then_some((new_tex, [150, 100])));
        let (t3, w3) = draw_vf_tex(&mut gui, &mut doc).expect("frame 3 must draw new_tex");
        assert_eq!(t3, new_tex);
        assert!((w3 - 150.0).abs() < 0.5);
    }

    #[test]
    fn newly_added_screen_text_label_does_not_flash_blank_when_text_budget_exhausted() {
        let (mut doc, pg) = player_gui_doc();
        let sg = doc.dom.insert(pg, InstanceBuilder::new("ScreenGui"));
        let label = doc.dom.insert(
            sg,
            InstanceBuilder::new("TextLabel")
                .with_property("Size", UDim2::new(UDim::new(0.0, 200), UDim::new(0.0, 40)))
                .with_property("TextSize", 20.0f32)
                .with_property("Text", "NEW ITEM"),
        );

        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(500.0, 200.0));
        let mut input = DrawIn {
            render_state: None,
            doc: &doc,
            cam: &cam,
            rect,
            store: &mut store,
            doc_dir: None,
            playing: true,
            fixed_step: false,
            roots: Roots::View,
        };
        let mut out = ctx.run_ui(Default::default(), |ui| {
            // Exhaust the 2 ms screen text budget before walking the newly added label.
            gui.text_fit.begin_frame(ui.ctx(), true);
            gui.text_fit.set_screen(true);
            gui.text_fit.spent[1] = Duration::from_millis(10);
            let mut walk = Walk {
                gui: &mut gui,
                ctx: ui.ctx(),
                input: &mut input,
                items: Vec::new(),
                hits: Vec::new(),
                seq: 0,
                boxes: Vec::new(),
                global_z: false,
                abs_offset: [0.0; 2],
                screen: Some(Pos2::ZERO),
                fullscreen_ext: None,
                cur: Ref::none(),
                rec: Vec::new(),
                replaying: 0,
                clip_stack: Vec::new(),
                table_cells: HashMap::new(),
            };
            walk.children(sg, rect, Down { aff: Aff::ID, clip: rect, alpha: 1.0, tint: [1.0; 3], scale: 1.0, z: 0, turn: 0.0 });
            let has_text = walk.items.iter().any(|it| it.by == label && matches!(it.shape, Shape::Text(_)));
            assert!(has_text, "newly added ScreenGui TextLabel must not flash blank when text budget is exhausted");
        });
        out.textures_delta.clear();
    }

    #[test]
    fn contextual_uistroke_never_drops_on_budget_exhaustion_and_holds_over_on_resize() {
        let (mut doc, pg) = player_gui_doc();
        let sg = doc.dom.insert(pg, InstanceBuilder::new("ScreenGui"));
        let label = doc.dom.insert(
            sg,
            InstanceBuilder::new("TextLabel")
                .with_property("Size", UDim2::new(UDim::new(0.0, 260), UDim::new(0.0, 64)))
                .with_property("TextScaled", true)
                .with_property("Text", "FIGHT!"),
        );
        let stroke = doc.dom.insert(
            label,
            InstanceBuilder::new("UIStroke")
                .with_property("Thickness", 0.082f32)
                .with_property("StrokeSizingMode", Variant::Enum(rbx_dom_weak::types::Enum::from_u32(1))),
        );

        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(500.0, 200.0));

        // 1. Newly mounted ScreenGui label with contextual UIStroke under exhausted 2 ms budget:
        //    BOTH fill text AND contextual UIStroke must emit (2 Text shapes), never flashing stroke-less.
        {
            let mut input = DrawIn {
                render_state: None,
                doc: &doc,
                cam: &cam,
                rect,
                store: &mut store,
                doc_dir: None,
                playing: true,
                fixed_step: false,
                roots: Roots::View,
            };
            let mut out = ctx.run_ui(Default::default(), |ui| {
                gui.text_fit.begin_frame(ui.ctx(), true);
                gui.text_fit.set_screen(true);
                gui.text_fit.spent[1] = Duration::from_millis(10);
                let mut walk = Walk {
                    gui: &mut gui,
                    ctx: ui.ctx(),
                    input: &mut input,
                    items: Vec::new(),
                    hits: Vec::new(),
                    seq: 0,
                    boxes: Vec::new(),
                    global_z: false,
                    abs_offset: [0.0; 2],
                    screen: Some(Pos2::ZERO),
                    fullscreen_ext: None,
                    cur: Ref::none(),
                    rec: Vec::new(),
                    replaying: 0,
                    clip_stack: Vec::new(),
                    table_cells: HashMap::new(),
                };
                walk.children(sg, rect, Down { aff: Aff::ID, clip: rect, alpha: 1.0, tint: [1.0; 3], scale: 1.0, z: 0, turn: 0.0 });
                let text_shapes: Vec<&egui::epaint::TextShape> = walk
                    .items
                    .iter()
                    .filter(|it| it.by == label)
                    .filter_map(|it| match &it.shape {
                        Shape::Text(ts) => Some(ts),
                        _ => None,
                    })
                    .collect();
                assert_eq!(text_shapes.len(), 2, "newly mounted label must emit both contextual UIStroke and fill text");
                // Fallback TextScaled size must not collapse to 14 px on a 64 px tall box.
                let fill_sz = text_shapes[1].galley.job.sections[0].format.studio_text_size.unwrap_or(0.0);
                assert!(fill_sz > 20.0, "TextScaled fallback size should track box height, got {fill_sz}");
            });
            out.textures_delta.clear();
        }

        // 2. Warm unbudgeted frame to settle exact fitted size (~50+ px), then mutate Size +
        //    UIStroke.Thickness under an exhausted budget: held-over size & stroke must stay present
        //    and keep the settled vertical alignment (no snap to 14 px).
        let settled_y = {
            let mut input = DrawIn {
                render_state: None,
                doc: &doc,
                cam: &cam,
                rect,
                store: &mut store,
                doc_dir: None,
                playing: true,
                fixed_step: true,
                roots: Roots::View,
            };
            let mut y = 0.0f32;
            let mut out = ctx.run_ui(Default::default(), |ui| {
                gui.text_fit.begin_frame(ui.ctx(), false);
                gui.text_fit.set_screen(true);
                let mut walk = Walk {
                    gui: &mut gui,
                    ctx: ui.ctx(),
                    input: &mut input,
                    items: Vec::new(),
                    hits: Vec::new(),
                    seq: 0,
                    boxes: Vec::new(),
                    global_z: false,
                    abs_offset: [0.0; 2],
                    screen: Some(Pos2::ZERO),
                    fullscreen_ext: None,
                    cur: Ref::none(),
                    rec: Vec::new(),
                    replaying: 0,
                    clip_stack: Vec::new(),
                    table_cells: HashMap::new(),
                };
                walk.children(sg, rect, Down { aff: Aff::ID, clip: rect, alpha: 1.0, tint: [1.0; 3], scale: 1.0, z: 0, turn: 0.0 });
                let text_shapes: Vec<&egui::epaint::TextShape> = walk
                    .items
                    .iter()
                    .filter(|it| it.by == label)
                    .filter_map(|it| match &it.shape {
                        Shape::Text(ts) => Some(ts),
                        _ => None,
                    })
                    .collect();
                assert_eq!(text_shapes.len(), 2);
                y = text_shapes[1].pos.y;
            });
            out.textures_delta.clear();
            y
        };

        doc.set_prop_live(label, rbx_dom_weak::ustr("Size"), Variant::UDim2(UDim2::new(UDim::new(0.0, 270), UDim::new(0.0, 64))));
        doc.set_prop_live(stroke, rbx_dom_weak::ustr("Thickness"), Variant::Float32(0.12));
        {
            let mut input = DrawIn {
                render_state: None,
                doc: &doc,
                cam: &cam,
                rect,
                store: &mut store,
                doc_dir: None,
                playing: true,
                fixed_step: false,
                roots: Roots::View,
            };
            let mut out = ctx.run_ui(Default::default(), |ui| {
                gui.text_fit.begin_frame(ui.ctx(), true);
                gui.text_fit.set_screen(true);
                gui.text_fit.spent[1] = Duration::from_millis(10);
                let mut walk = Walk {
                    gui: &mut gui,
                    ctx: ui.ctx(),
                    input: &mut input,
                    items: Vec::new(),
                    hits: Vec::new(),
                    seq: 0,
                    boxes: Vec::new(),
                    global_z: false,
                    abs_offset: [0.0; 2],
                    screen: Some(Pos2::ZERO),
                    fullscreen_ext: None,
                    cur: Ref::none(),
                    rec: Vec::new(),
                    replaying: 0,
                    clip_stack: Vec::new(),
                    table_cells: HashMap::new(),
                };
                walk.children(sg, rect, Down { aff: Aff::ID, clip: rect, alpha: 1.0, tint: [1.0; 3], scale: 1.0, z: 0, turn: 0.0 });
                let text_shapes: Vec<&egui::epaint::TextShape> = walk
                    .items
                    .iter()
                    .filter(|it| it.by == label)
                    .filter_map(|it| match &it.shape {
                        Shape::Text(ts) => Some(ts),
                        _ => None,
                    })
                    .collect();
                assert_eq!(text_shapes.len(), 2, "contextual UIStroke must hold over instead of vanishing on budget exhaustion");
                assert!(
                    (text_shapes[1].pos.y - settled_y).abs() < 1.0,
                    "deferred TextScaled must keep held-over vertical position ({} vs {})",
                    text_shapes[1].pos.y,
                    settled_y,
                );
            });
            out.textures_delta.clear();
        }
    }

    #[test]
    fn batched_scale_type_tile_emits_single_mesh_with_exact_tile_count() {
        let (mut doc, pg) = player_gui_doc();
        let sg = doc.dom.insert(pg, InstanceBuilder::new("ScreenGui"));
        let outer = doc.dom.insert(
            sg,
            InstanceBuilder::new("Frame")
                .with_property("Size", UDim2::new(UDim::new(0.0, 400), UDim::new(0.0, 400)))
                .with_property("Rotation", 15.0f32)
                .with_property("ClipsDescendants", true)
                .with_property("BackgroundTransparency", 1.0f32),
        );
        let img = doc.dom.insert(
            outer,
            InstanceBuilder::new("ImageLabel")
                .with_property("Size", UDim2::new(UDim::new(0.0, 800), UDim::new(0.0, 800)))
                .with_property("BackgroundTransparency", 1.0f32)
                .with_property("Image", "rbxassetid://tile-test")
                .with_property("ScaleType", Variant::Enum(rbx_dom_weak::types::Enum::from_u32(2)))
                .with_property("TileSize", UDim2::new(UDim::new(0.0, 20), UDim::new(0.0, 20))),
        );
        let _grad = doc.dom.insert(
            img,
            InstanceBuilder::new("UIGradient")
                .with_property("Rotation", -25.0f32)
                .with_property(
                    "Transparency",
                    Variant::NumberSequence(rbx_dom_weak::types::NumberSequence {
                        keypoints: vec![
                            rbx_dom_weak::types::NumberSequenceKeypoint { time: 0.0, value: 1.0, envelope: 0.0 },
                            rbx_dom_weak::types::NumberSequenceKeypoint { time: 0.5, value: 0.2, envelope: 0.0 },
                            rbx_dom_weak::types::NumberSequenceKeypoint { time: 1.0, value: 0.9, envelope: 0.0 },
                        ],
                    }),
                ),
        );

        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        let tex = ctx.load_texture("tile-test", egui::ColorImage::filled([8, 8], Color32::WHITE), egui::TextureOptions::LINEAR);
        gui.images.insert(
            "rbxassetid://tile-test".to_string(),
            Img::Ready { handle: tex, size: [8, 8], base_bytes: 256, mip_bytes: 0, last_used: 0 },
        );
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(1280.0, 720.0));
        let mut input = DrawIn {
            render_state: None,
            doc: &doc,
            cam: &cam,
            rect,
            store: &mut store,
            doc_dir: None,
            playing: true,
            fixed_step: true,
            roots: Roots::View,
        };
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let mut walk = Walk {
                gui: &mut gui,
                ctx: ui.ctx(),
                input: &mut input,
                items: Vec::new(),
                hits: Vec::new(),
                seq: 0,
                boxes: Vec::new(),
                global_z: false,
                abs_offset: [0.0; 2],
                screen: Some(Pos2::ZERO),
                fullscreen_ext: None,
                cur: Ref::none(),
                rec: Vec::new(),
                replaying: 0,
                clip_stack: Vec::new(),
                table_cells: HashMap::new(),
            };
            walk.children(sg, rect, Down { aff: Aff::ID, clip: rect, alpha: 1.0, tint: [1.0; 3], scale: 1.0, z: 0, turn: 0.0 });
            let img_items: Vec<&Item> = walk.items.iter().filter(|it| it.by == img).collect();
            assert_eq!(img_items.len(), 1, "ScaleType::Tile must emit 1 batched Mesh item, not 1600");
            if let Shape::Mesh(m) = &img_items[0].shape {
                let tris = m.indices.len() / 3;
                assert!(tris > 100 && tris < 3200, "rotated clip should cull off-clip tiles while keeping visible ones (tris={tris})");
            } else {
                panic!("expected Shape::Mesh");
            }
        });
        out.textures_delta.clear();
    }

    #[test]
    fn striped_16_stop_text_gradient_preserves_sharp_cuts_and_caches_across_translation() {
        let (mut doc, pg) = player_gui_doc();
        let sg = doc.dom.insert(pg, InstanceBuilder::new("ScreenGui"));
        let label = doc.dom.insert(
            sg,
            InstanceBuilder::new("TextLabel")
                .with_property("Size", UDim2::new(UDim::new(0.0, 320), UDim::new(0.0, 64)))
                .with_property("Position", UDim2::new(UDim::new(0.0, 20), UDim::new(0.0, 20)))
                .with_property("TextSize", 48.0f32)
                .with_property("Text", "THUNDER GOD"),
        );
        // 4 stripes = 16 sharp NumberSequence keypoints (TitleBackground.Stripes(4)).
        let mut pts = Vec::new();
        for i in 0..4 {
            let start = i as f32 / 4.0;
            let w = 0.25f32;
            pts.push(rbx_dom_weak::types::NumberSequenceKeypoint { time: start, value: 0.0, envelope: 0.0 });
            pts.push(rbx_dom_weak::types::NumberSequenceKeypoint { time: start + w * 0.55, value: 0.0, envelope: 0.0 });
            pts.push(rbx_dom_weak::types::NumberSequenceKeypoint { time: start + w * 0.56, value: 1.0, envelope: 0.0 });
            if i < 3 {
                pts.push(rbx_dom_weak::types::NumberSequenceKeypoint { time: start + w * 0.99, value: 1.0, envelope: 0.0 });
            }
        }
        pts.push(rbx_dom_weak::types::NumberSequenceKeypoint { time: 1.0, value: 1.0, envelope: 0.0 });
        let _grad = doc.dom.insert(
            label,
            InstanceBuilder::new("UIGradient")
                .with_property("Rotation", 90.0f32)
                .with_property("Transparency", Variant::NumberSequence(rbx_dom_weak::types::NumberSequence { keypoints: pts })),
        );

        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 400.0));
        let draw_galley = |gui: &mut Gui, doc: &Document, store: &mut AssetStore| -> Arc<egui::Galley> {
            let mut input = DrawIn {
                render_state: None,
                doc,
                cam: &cam,
                rect,
                store,
                doc_dir: None,
                playing: true,
                fixed_step: true,
                roots: Roots::View,
            };
            let mut res = None;
            let mut out = ctx.run_ui(Default::default(), |ui| {
                gui.text_fit.begin_frame(ui.ctx(), false);
                let mut walk = Walk {
                    gui,
                    ctx: ui.ctx(),
                    input: &mut input,
                    items: Vec::new(),
                    hits: Vec::new(),
                    seq: 0,
                    boxes: Vec::new(),
                    global_z: false,
                    abs_offset: [0.0; 2],
                    screen: Some(Pos2::ZERO),
                    fullscreen_ext: None,
                    cur: Ref::none(),
                    rec: Vec::new(),
                    replaying: 0,
                    clip_stack: Vec::new(),
                    table_cells: HashMap::new(),
                };
                walk.children(sg, rect, Down { aff: Aff::ID, clip: rect, alpha: 1.0, tint: [1.0; 3], scale: 1.0, z: 0, turn: 0.0 });
                res = walk.items.iter().find_map(|it| match &it.shape {
                    Shape::Text(ts) if it.by == label => Some(ts.galley.clone()),
                    _ => None,
                });
            });
            out.textures_delta.clear();
            res.expect("text galley")
        };

        // Warm one frame first so any lazy default font face finishes loading (`pending == false`).
        let _ = draw_galley(&mut gui, &doc, &mut store);
        gui.memo.clear();
        let g1 = draw_galley(&mut gui, &doc, &mut store);
        let verts1: usize = g1.rows.iter().map(|r| r.row.visuals.mesh.vertices.len()).sum();
        assert!(verts1 > 40, "16-stop striped gradient must slice glyph triangles (verts={verts1})");
        // Translate the label (dropping node_cache so `Walk::object` reads the new Position):
        // `grad_galley` cache on `CachedTextNode` must still return the exact same Arc<Galley>.
        doc.set_prop_live(label, rbx_dom_weak::ustr("Position"), Variant::UDim2(UDim2::new(UDim::new(0.0, 125), UDim::new(0.0, 20))));
        gui.node_cache.remove(&label);
        gui.memo.clear();
        let g2 = draw_galley(&mut gui, &doc, &mut store);
        assert!(
            Arc::ptr_eq(&g1, &g2),
            "translating a gradient-tinted label must reuse cached Arc<Galley> (nodes={})",
            gui.text_fit.nodes.len(),
        );
    }

    /// The escape menu's player card (People tab): a 145 px wide AutomaticSize
    /// Y column of a size-full, 1:1 picture button (a header bar, and the
    /// avatar's label with 12 px of padding around it) over 56 px of names.
    /// Measured in Roblox: the card is 145 x 201 and the picture 121 x 121, 12
    /// px in. (The button counted by what it holds was 80 px, the picture 56.)
    #[test]
    fn escape_menu_player_card_picture_fills_the_card() {
        // (the cell the grid gives it may be taller than the card)
        for cell_h in [201, 206, 400] {
            let mut doc = Document::new_place();
            let root = doc.dom.root_ref();
            let px = |w: i32, h: i32| UDim2::new(UDim::new(0.0, w), UDim::new(0.0, h));
            let full = UDim2::new(UDim::new(1.0, 0), UDim::new(1.0, 0));
            let wide = |h: i32| UDim2::new(UDim::new(1.0, 0), UDim::new(0.0, h));
            let grow_y = Enum::from_u32(2);
            let frame = |size: UDim2| InstanceBuilder::new("Frame").with_property("Size", size);
            let pad = |v: i32| {
                let v = UDim::new(0.0, v);
                InstanceBuilder::new("UIPadding")
                    .with_property("PaddingTop", v)
                    .with_property("PaddingBottom", v)
                    .with_property("PaddingLeft", v)
                    .with_property("PaddingRight", v)
            };
            let cell = doc.dom.insert(root, frame(px(145, cell_h)));
            let item = doc.dom.insert(cell, frame(px(145, 0)).with_property("AutomaticSize", grow_y));
            let card = doc.dom.insert(item, frame(wide(0)).with_property("AutomaticSize", grow_y));
            doc.dom.insert(card, InstanceBuilder::new("UIListLayout").with_property("SortOrder", Enum::from_u32(2)));
            let button = doc.dom.insert(card, InstanceBuilder::new("ImageButton").with_property("Size", full));
            doc.dom.insert(button, InstanceBuilder::new("UIAspectRatioConstraint").with_property("AspectRatio", 1.0f32));
            let bar = doc.dom.insert(button, frame(wide(0)).with_property("AutomaticSize", grow_y));
            doc.dom.insert(bar, pad(8));
            let holder = doc.dom.insert(button, frame(full));
            doc.dom.insert(holder, pad(12));
            let picture = doc.dom.insert(holder, InstanceBuilder::new("ImageLabel").with_property("Size", full));
            let names = doc.dom.insert(card, frame(wide(56)).with_property("LayoutOrder", 1i32));

            let ctx = egui::Context::default();
            let mut gui = Gui::default();
            let cam = Camera::default();
            let mut store = AssetStore::default();
            let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 600.0));
            let mut input = DrawIn { render_state: None, doc: &doc, cam: &cam, rect, store: &mut store, doc_dir: None, playing: false, fixed_step: true, roots: Default::default() };
            let mut out = ctx.run_ui(Default::default(), |ui| {
                let mut walk = Walk { gui: &mut gui, ctx: ui.ctx(), input: &mut input, items: Vec::new(), hits: Vec::new(), seq: 0, boxes: Vec::new(), global_z: false, abs_offset: [0.0; 2], screen: None, fullscreen_ext: None, cur: Ref::none(), rec: Vec::new(), replaying: 0, table_cells: HashMap::new(), clip_stack: Vec::new() };
                walk.children(root, rect, Down { aff: Aff::ID, clip: rect, alpha: 1.0, tint: [1.0; 3], scale: 1.0, z: 0, turn: 0.0 });
                let b = |r: Ref| {
                    let b = walk.boxes.iter().find(|(k, _)| *k == r).unwrap().1;
                    (b.pos, b.size)
                };
                assert_eq!(b(card), ([0.0, 0.0], [145.0, 201.0]), "card in {cell_h} px");
                assert_eq!(b(button), ([0.0, 0.0], [145.0, 145.0]), "button in {cell_h} px");
                assert_eq!(b(picture), ([12.0, 12.0], [121.0, 121.0]), "picture in {cell_h} px");
                assert_eq!(b(names), ([0.0, 145.0], [145.0, 56.0]), "names in {cell_h} px");
            });
            out.textures_delta.clear();
        }
    }

    /// Touch Help tab regression: a nested `UIListLayout` container sized with
    /// `Size.Y.Scale = 1` (`size-0-full` / `size-full`) inside an
    /// `AutomaticSize.Y` page must measure its held content rather than
    /// `Scale * room.y`. Otherwise `PageView.CanvasSize.Y = Page.AbsoluteSize.Y`
    /// grows every frame by the ancestor padding + sibling rows, sending the
    /// bottom controls flying off-screen.
    #[test]
    fn touch_help_nested_vertical_scale_container_does_not_inflate_auto_y() {
        let mut heights = Vec::new();
        for &parent_h in &[320.0f32, 800.0f32, 2000.0f32] {
            let mut doc = Document::new_place();
            let root = doc.dom.root_ref();
            let inner_frame = doc.dom.insert(
                root,
                InstanceBuilder::new("Frame")
                    .with_property("Size", UDim2::new(UDim::new(0.0, 625), UDim::new(0.0, parent_h as i32))),
            );
            doc.dom.insert(
                inner_frame,
                InstanceBuilder::new("UIPadding")
                    .with_property("PaddingTop", UDim::new(0.0, 5)),
            );
            let help_page = doc.dom.insert(
                inner_frame,
                InstanceBuilder::new("Frame")
                    .with_property("Size", UDim2::new(UDim::new(1.0, 0), UDim::new(0.0, 0)))
                    .with_property("AutomaticSize", Enum::from_u32(2)),
            );
            let inner = doc.dom.insert(
                help_page,
                InstanceBuilder::new("Frame")
                    .with_property("Size", UDim2::new(UDim::new(1.0, 0), UDim::new(1.0, 0))),
            );
            doc.dom.insert(
                inner,
                InstanceBuilder::new("UIPadding")
                    .with_property("PaddingTop", UDim::new(0.0, 12))
                    .with_property("PaddingBottom", UDim::new(0.0, 12)),
            );
            doc.dom.insert(
                inner,
                InstanceBuilder::new("UIListLayout")
                    .with_property("FillDirection", Enum::from_u32(1))
                    .with_property("VerticalFlex", Enum::from_u32(1)),
            );
            let top_row = doc.dom.insert(
                inner,
                InstanceBuilder::new("Frame")
                    .with_property("Size", UDim2::new(UDim::new(1.0, 0), UDim::new(0.0, 0)))
                    .with_property("AutomaticSize", Enum::from_u32(2)),
            );
            doc.dom.insert(
                top_row,
                InstanceBuilder::new("UIListLayout")
                    .with_property("FillDirection", Enum::from_u32(0)),
            );
            let mid_col = doc.dom.insert(
                top_row,
                InstanceBuilder::new("Frame")
                    .with_property("Size", UDim2::new(UDim::new(0.0, 0), UDim::new(1.0, 0)))
                    .with_property("AutomaticSize", Enum::from_u32(1)),
            );
            doc.dom.insert(
                mid_col,
                InstanceBuilder::new("UIListLayout")
                    .with_property("FillDirection", Enum::from_u32(1))
                    .with_property("VerticalFlex", Enum::from_u32(1)),
            );
            let top_mid = doc.dom.insert(
                mid_col,
                InstanceBuilder::new("Frame")
                    .with_property("Size", UDim2::new(UDim::new(0.0, 0), UDim::new(1.0, 0)))
                    .with_property("AutomaticSize", Enum::from_u32(1)),
            );
            doc.dom.insert(
                top_mid,
                InstanceBuilder::new("UIListLayout")
                    .with_property("FillDirection", Enum::from_u32(1)),
            );
            doc.dom.insert(
                top_mid,
                InstanceBuilder::new("Frame")
                    .with_property("Size", UDim2::new(UDim::new(0.0, 90), UDim::new(0.0, 80))),
            );
            let bottom_row = doc.dom.insert(
                inner,
                InstanceBuilder::new("Frame")
                    .with_property("Size", UDim2::new(UDim::new(1.0, 0), UDim::new(0.0, 0)))
                    .with_property("AutomaticSize", Enum::from_u32(2)),
            );
            doc.dom.insert(
                bottom_row,
                InstanceBuilder::new("UIPadding")
                    .with_property("PaddingTop", UDim::new(0.0, 24)),
            );
            doc.dom.insert(
                bottom_row,
                InstanceBuilder::new("Frame")
                    .with_property("Size", UDim2::new(UDim::new(0.0, 120), UDim::new(0.0, 25))),
            );

            let ctx = egui::Context::default();
            let mut gui = Gui::default();
            let cam = Camera::default();
            let mut store = AssetStore::default();
            let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(625.0, parent_h));
            let mut input = DrawIn { render_state: None, doc: &doc, cam: &cam, rect, store: &mut store, doc_dir: None, playing: false, fixed_step: true, roots: Default::default() };
            let mut out = ctx.run_ui(Default::default(), |ui| {
                let mut walk = Walk { gui: &mut gui, ctx: ui.ctx(), input: &mut input, items: Vec::new(), hits: Vec::new(), seq: 0, boxes: Vec::new(), global_z: false, abs_offset: [0.0; 2], screen: None, fullscreen_ext: None, cur: Ref::none(), rec: Vec::new(), replaying: 0, table_cells: HashMap::new(), clip_stack: Vec::new() };
                walk.children(inner_frame, rect, Down { aff: Aff::ID, clip: rect, alpha: 1.0, tint: [1.0; 3], scale: 1.0, z: 0, turn: 0.0 });
                let h = walk.boxes.iter().find(|(k, _)| *k == help_page).unwrap().1.size[1];
                heights.push(h);
            });
            out.textures_delta.clear();
        }
        assert!(
            (heights[0] - heights[1]).abs() < 0.5 && (heights[0] - heights[2]).abs() < 0.5,
            "Help page height must not depend on parent/canvas height: {heights:?}"
        );
        assert!(
            heights[0] < 200.0,
            "Help page height should match content (~153 px), not parent_h: {heights:?}"
        );
    }

    /// Touch Help tab (landscape + portrait): `pageComponent` is a Foundation
    /// `auto-y flex-x-between row size-full-0` (`AutomaticSize.Y`, Horizontal
    /// `UIListLayout` with `HorizontalFlex = SpaceBetween`) inside
    /// `HelpPage.Page` (`AutomaticSize.Y`) -> `TouchHelpPage` root `View`
    /// (`Size = (1, 0, 1, 0)` when `FFlagTouchHelpPageResponsiveUnits` is on,
    /// or `(1, 0, 0, vp_y - offset)` when off).
    ///
    /// Flex/wrap `AutomaticSize` lists resolve non-auto child Scale axes against
    /// `maxAutomaticSize`, so `leftColumn`/`middleColumn`/`rightColumn`
    /// (`size-0-full`, `auto-x`) fill the full Help panel height, pushing
    /// `Move`, `Equip/unequip tools`, and `Jump` to the bottom while keeping
    /// `PageView.CanvasSize.Y = HelpPage.Page.AbsoluteSize.Y` stable across frames.
    #[test]
    fn touch_help_landscape_and_portrait_fill_height_without_feedback_loop() {
        // 1. Landscape TouchHelpPage (exact CorePackages TouchHelpPage hierarchy).
        for &responsive_units in &[true, false] {
            let mut doc = Document::new_place();
            let root = doc.dom.root_ref();
            let page_view = doc.dom.insert(
                root,
                InstanceBuilder::new("ScrollingFrame")
                    .with_property("Size", UDim2::new(UDim::new(0.0, 625), UDim::new(0.0, 300)))
                    .with_property("CanvasSize", UDim2::new(UDim::new(1.0, 0), UDim::new(1.0, 0)))
                    .with_property("ScrollBarThickness", 0i32),
            );
            let inner_frame = doc.dom.insert(
                page_view,
                InstanceBuilder::new("Frame")
                    .with_property("Size", UDim2::new(UDim::new(1.0, 0), UDim::new(1.0, 0))),
            );
            doc.dom.insert(
                inner_frame,
                InstanceBuilder::new("UIPadding")
                    .with_property("PaddingTop", UDim::new(0.0, 5)),
            );
            let help_page = doc.dom.insert(
                inner_frame,
                InstanceBuilder::new("Frame")
                    .with_property("Size", UDim2::new(UDim::new(1.0, 0), UDim::new(0.0, 0)))
                    .with_property("AutomaticSize", Enum::from_u32(2)),
            );
            let touch_root = doc.dom.insert(
                help_page,
                InstanceBuilder::new("Frame")
                    .with_property(
                        "Size",
                        if responsive_units {
                            UDim2::new(UDim::new(1.0, 0), UDim::new(1.0, 0))
                        } else {
                            UDim2::new(UDim::new(1.0, 0), UDim::new(0.0, 240))
                        },
                    )
                    .with_property("ClipsDescendants", true),
            );
            let page_comp = doc.dom.insert(
                touch_root,
                InstanceBuilder::new("Frame")
                    .with_property("Size", UDim2::new(UDim::new(1.0, 0), UDim::new(0.0, 0)))
                    .with_property("AutomaticSize", Enum::from_u32(2)),
            );
            doc.dom.insert(
                page_comp,
                InstanceBuilder::new("UIPadding")
                    .with_property("PaddingLeft", UDim::new(0.0, 24))
                    .with_property("PaddingRight", UDim::new(0.0, 24))
                    .with_property("PaddingTop", UDim::new(0.0, 12))
                    .with_property("PaddingBottom", UDim::new(0.0, 12)),
            );
            doc.dom.insert(
                page_comp,
                InstanceBuilder::new("UIListLayout")
                    .with_property("FillDirection", Enum::from_u32(0))
                    .with_property("HorizontalFlex", Enum::from_u32(3))
                    .with_property("SortOrder", Enum::from_u32(2)),
            );
            let left_col = doc.dom.insert(
                page_comp,
                InstanceBuilder::new("Frame")
                    .with_property("Size", UDim2::new(UDim::new(0.0, 0), UDim::new(1.0, 0)))
                    .with_property("AutomaticSize", Enum::from_u32(1))
                    .with_property("LayoutOrder", 1i32),
            );
            doc.dom.insert(
                left_col,
                InstanceBuilder::new("UIListLayout")
                    .with_property("FillDirection", Enum::from_u32(1))
                    .with_property("VerticalFlex", Enum::from_u32(3))
                    .with_property("SortOrder", Enum::from_u32(2)),
            );
            let zoom = doc.dom.insert(
                left_col,
                InstanceBuilder::new("Frame")
                    .with_property("Size", UDim2::new(UDim::new(0.0, 90), UDim::new(0.0, 65)))
                    .with_property("LayoutOrder", 1i32),
            );
            let move_act = doc.dom.insert(
                left_col,
                InstanceBuilder::new("Frame")
                    .with_property("Size", UDim2::new(UDim::new(0.0, 90), UDim::new(0.0, 65)))
                    .with_property("LayoutOrder", 2i32),
            );
            let mid_col = doc.dom.insert(
                page_comp,
                InstanceBuilder::new("Frame")
                    .with_property("Size", UDim2::new(UDim::new(0.0, 0), UDim::new(1.0, 0)))
                    .with_property("AutomaticSize", Enum::from_u32(1))
                    .with_property("LayoutOrder", 2i32),
            );
            doc.dom.insert(
                mid_col,
                InstanceBuilder::new("UIListLayout")
                    .with_property("FillDirection", Enum::from_u32(1))
                    .with_property("VerticalFlex", Enum::from_u32(1))
                    .with_property("SortOrder", Enum::from_u32(2)),
            );
            let top_mid = doc.dom.insert(
                mid_col,
                InstanceBuilder::new("Frame")
                    .with_property("Size", UDim2::new(UDim::new(0.0, 0), UDim::new(1.0, 0)))
                    .with_property("AutomaticSize", Enum::from_u32(1))
                    .with_property("LayoutOrder", 1i32),
            );
            doc.dom.insert(
                top_mid,
                InstanceBuilder::new("UIListLayout")
                    .with_property("FillDirection", Enum::from_u32(1))
                    .with_property("VerticalAlignment", Enum::from_u32(0)),
            );
            let use_tool = doc.dom.insert(
                top_mid,
                InstanceBuilder::new("Frame")
                    .with_property("Size", UDim2::new(UDim::new(0.0, 80), UDim::new(0.0, 65))),
            );
            let bot_mid = doc.dom.insert(
                mid_col,
                InstanceBuilder::new("Frame")
                    .with_property("Size", UDim2::new(UDim::new(0.0, 0), UDim::new(0.0, 0)))
                    .with_property("AutomaticSize", Enum::from_u32(3))
                    .with_property("LayoutOrder", 2i32),
            );
            let equip = doc.dom.insert(
                bot_mid,
                InstanceBuilder::new("Frame")
                    .with_property("Size", UDim2::new(UDim::new(0.0, 120), UDim::new(0.0, 25))),
            );
            let right_col = doc.dom.insert(
                page_comp,
                InstanceBuilder::new("Frame")
                    .with_property("Size", UDim2::new(UDim::new(0.0, 0), UDim::new(1.0, 0)))
                    .with_property("AutomaticSize", Enum::from_u32(1))
                    .with_property("LayoutOrder", 3i32),
            );
            doc.dom.insert(
                right_col,
                InstanceBuilder::new("UIListLayout")
                    .with_property("FillDirection", Enum::from_u32(1))
                    .with_property("VerticalFlex", Enum::from_u32(3))
                    .with_property("SortOrder", Enum::from_u32(2)),
            );
            doc.dom.insert(
                right_col,
                InstanceBuilder::new("Frame")
                    .with_property("Size", UDim2::new(UDim::new(0.0, 90), UDim::new(0.0, 65)))
                    .with_property("LayoutOrder", 1i32),
            );
            let jump = doc.dom.insert(
                right_col,
                InstanceBuilder::new("Frame")
                    .with_property("Size", UDim2::new(UDim::new(0.0, 90), UDim::new(0.0, 65)))
                    .with_property("LayoutOrder", 2i32),
            );

            let ctx = egui::Context::default();
            let mut gui = Gui::default();
            let cam = Camera::default();
            let mut store = AssetStore::default();
            let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(625.0, 300.0));
            let expected_h = if responsive_units { 295.0f32 } else { 240.0f32 };
            // Simulate 5 frames of SettingsHub syncing CanvasSize = HelpPage.AbsoluteSize.Y.
            for frame in 0..5 {
                let mut page_h = 0.0f32;
                let mut input = DrawIn { render_state: None, doc: &doc, cam: &cam, rect, store: &mut store, doc_dir: None, playing: false, fixed_step: true, roots: Default::default() };
                let mut out = ctx.run_ui(Default::default(), |ui| {
                    let mut walk = Walk { gui: &mut gui, ctx: ui.ctx(), input: &mut input, items: Vec::new(), hits: Vec::new(), seq: 0, boxes: Vec::new(), global_z: false, abs_offset: [0.0; 2], screen: None, fullscreen_ext: None, cur: Ref::none(), rec: Vec::new(), replaying: 0, table_cells: HashMap::new(), clip_stack: Vec::new() };
                    walk.children(root, rect, Down { aff: Aff::ID, clip: rect, alpha: 1.0, tint: [1.0; 3], scale: 1.0, z: 0, turn: 0.0 });
                    let b = |r: Ref| walk.boxes.iter().find(|(k, _)| *k == r).unwrap().1;
                    page_h = b(help_page).size[1];
                    assert!(
                        (page_h - expected_h).abs() < 1.0,
                        "responsive={responsive_units} frame={frame}: help_page.h={page_h}, expected {expected_h}"
                    );
                    assert!(
                        (b(page_comp).size[1] - expected_h).abs() < 1.0,
                        "responsive={responsive_units} frame={frame}: page_comp.h={:?}, expected {expected_h}",
                        b(page_comp).size
                    );
                    assert!(
                        (b(left_col).size[1] - (expected_h - 24.0)).abs() < 1.0,
                        "left_col should fill padded height: {:?}",
                        b(left_col).size
                    );
                    // Zoom at top, Move & Jump pushed to bottom by SpaceBetween, Use tool centered, Equip at bottom.
                    let top_y = 5.0 + 12.0;
                    let bot_y = 5.0 + expected_h - 12.0;
                    assert!((b(zoom).pos[1] - top_y).abs() < 1.0, "zoom={:?}", b(zoom).pos);
                    assert!((b(move_act).pos[1] + 65.0 - bot_y).abs() < 1.0, "move={:?} bot_y={bot_y}", b(move_act).pos);
                    assert!((b(jump).pos[1] + 65.0 - bot_y).abs() < 1.0, "jump={:?} bot_y={bot_y}", b(jump).pos);
                    assert!(b(use_tool).pos[1] > top_y + 30.0, "use_tool should be vertically centered: {:?}", b(use_tool).pos);
                    assert!((b(equip).pos[1] + 25.0 - bot_y).abs() < 5.0, "equip should sit near bottom: {:?} bot_y={bot_y}", b(equip).pos);
                });
                out.textures_delta.clear();
                // Mirror SettingsHub.lua:2976: PageView.CanvasSize = UDim2.new(0, 0, 0, pageSize.Y).
                doc.dom
                    .get_by_ref_mut(page_view)
                    .unwrap()
                    .properties
                    .insert("CanvasSize".into(), Variant::UDim2(UDim2::new(UDim::new(0.0, 0), UDim::new(0.0, page_h.round() as i32))));
            }
        }

        // 2. Portrait TouchHelpPage: pageComponent (HorizontalFlex=SpaceBetween)
        //    -> Inner (size-full, VerticalFlex=Fill, padding-y-large) -> TopRow + BottomRow.
        let mut doc = Document::new_place();
        let root = doc.dom.root_ref();
        let page_view = doc.dom.insert(
            root,
            InstanceBuilder::new("ScrollingFrame")
                .with_property("Size", UDim2::new(UDim::new(0.0, 360), UDim::new(0.0, 600)))
                .with_property("CanvasSize", UDim2::new(UDim::new(1.0, 0), UDim::new(1.0, 0)))
                .with_property("ScrollBarThickness", 0i32),
        );
        let inner_frame = doc.dom.insert(
            page_view,
            InstanceBuilder::new("Frame")
                .with_property("Size", UDim2::new(UDim::new(1.0, 0), UDim::new(1.0, 0))),
        );
        doc.dom.insert(
            inner_frame,
            InstanceBuilder::new("UIPadding").with_property("PaddingTop", UDim::new(0.0, 5)),
        );
        let help_page = doc.dom.insert(
            inner_frame,
            InstanceBuilder::new("Frame")
                .with_property("Size", UDim2::new(UDim::new(1.0, 0), UDim::new(0.0, 0)))
                .with_property("AutomaticSize", Enum::from_u32(2)),
        );
        let touch_root = doc.dom.insert(
            help_page,
            InstanceBuilder::new("Frame")
                .with_property("Size", UDim2::new(UDim::new(1.0, 0), UDim::new(1.0, 0)))
                .with_property("ClipsDescendants", true),
        );
        let page_comp = doc.dom.insert(
            touch_root,
            InstanceBuilder::new("Frame")
                .with_property("Size", UDim2::new(UDim::new(1.0, 0), UDim::new(0.0, 0)))
                .with_property("AutomaticSize", Enum::from_u32(2)),
        );
        doc.dom.insert(
            page_comp,
            InstanceBuilder::new("UIListLayout")
                .with_property("FillDirection", Enum::from_u32(0))
                .with_property("HorizontalFlex", Enum::from_u32(3)),
        );
        let inner = doc.dom.insert(
            page_comp,
            InstanceBuilder::new("Frame")
                .with_property("Size", UDim2::new(UDim::new(1.0, 0), UDim::new(1.0, 0))),
        );
        doc.dom.insert(
            inner,
            InstanceBuilder::new("UIPadding")
                .with_property("PaddingTop", UDim::new(0.0, 12))
                .with_property("PaddingBottom", UDim::new(0.0, 12)),
        );
        doc.dom.insert(
            inner,
            InstanceBuilder::new("UIListLayout")
                .with_property("FillDirection", Enum::from_u32(1))
                .with_property("VerticalFlex", Enum::from_u32(1))
                .with_property("SortOrder", Enum::from_u32(2)),
        );
        let top_row = doc.dom.insert(
            inner,
            InstanceBuilder::new("Frame")
                .with_property("Size", UDim2::new(UDim::new(1.0, 0), UDim::new(0.0, 0)))
                .with_property("AutomaticSize", Enum::from_u32(2))
                .with_property("LayoutOrder", 1i32),
        );
        let cols = doc.dom.insert(
            top_row,
            InstanceBuilder::new("Frame")
                .with_property("Size", UDim2::new(UDim::new(1.0, 0), UDim::new(0.0, 0)))
                .with_property("AutomaticSize", Enum::from_u32(2)),
        );
        doc.dom.insert(
            cols,
            InstanceBuilder::new("UIListLayout")
                .with_property("FillDirection", Enum::from_u32(0))
                .with_property("HorizontalFlex", Enum::from_u32(3)),
        );
        let lcol = doc.dom.insert(
            cols,
            InstanceBuilder::new("Frame")
                .with_property("Size", UDim2::new(UDim::new(0.0, 0), UDim::new(1.0, 0)))
                .with_property("AutomaticSize", Enum::from_u32(1)),
        );
        doc.dom.insert(
            lcol,
            InstanceBuilder::new("UIListLayout")
                .with_property("FillDirection", Enum::from_u32(1))
                .with_property("VerticalFlex", Enum::from_u32(3)),
        );
        doc.dom.insert(lcol, InstanceBuilder::new("Frame").with_property("Size", UDim2::new(UDim::new(0.0, 90), UDim::new(0.0, 65))));
        doc.dom.insert(lcol, InstanceBuilder::new("Frame").with_property("Size", UDim2::new(UDim::new(0.0, 90), UDim::new(0.0, 65))));
        let bot_row = doc.dom.insert(
            inner,
            InstanceBuilder::new("Frame")
                .with_property("Size", UDim2::new(UDim::new(1.0, 0), UDim::new(0.0, 0)))
                .with_property("AutomaticSize", Enum::from_u32(2))
                .with_property("LayoutOrder", 2i32),
        );
        doc.dom.insert(bot_row, InstanceBuilder::new("UIPadding").with_property("PaddingTop", UDim::new(0.0, 24)));
        doc.dom.insert(bot_row, InstanceBuilder::new("Frame").with_property("Size", UDim2::new(UDim::new(0.0, 120), UDim::new(0.0, 25))));

        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        let cam = Camera::default();
        let mut store = AssetStore::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(360.0, 600.0));
        for frame in 0..5 {
            let mut page_h = 0.0f32;
            let mut input = DrawIn { render_state: None, doc: &doc, cam: &cam, rect, store: &mut store, doc_dir: None, playing: false, fixed_step: true, roots: Default::default() };
            let mut out = ctx.run_ui(Default::default(), |ui| {
                let mut walk = Walk { gui: &mut gui, ctx: ui.ctx(), input: &mut input, items: Vec::new(), hits: Vec::new(), seq: 0, boxes: Vec::new(), global_z: false, abs_offset: [0.0; 2], screen: None, fullscreen_ext: None, cur: Ref::none(), rec: Vec::new(), replaying: 0, table_cells: HashMap::new(), clip_stack: Vec::new() };
                walk.children(root, rect, Down { aff: Aff::ID, clip: rect, alpha: 1.0, tint: [1.0; 3], scale: 1.0, z: 0, turn: 0.0 });
                let b = |r: Ref| walk.boxes.iter().find(|(k, _)| *k == r).unwrap().1;
                page_h = b(help_page).size[1];
                assert!(
                    (page_h - 595.0).abs() < 1.0,
                    "portrait frame={frame}: help_page.h={page_h}, expected 595.0"
                );
            });
            out.textures_delta.clear();
            doc.dom
                .get_by_ref_mut(page_view)
                .unwrap()
                .properties
                .insert("CanvasSize".into(), Variant::UDim2(UDim2::new(UDim::new(0.0, 0), UDim::new(0.0, page_h.round() as i32))));
        }
    }

}
