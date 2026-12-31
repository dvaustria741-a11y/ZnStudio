//! Modular [`NativePlugin`] host adapter for **Clip Editor Plus** built directly on top
//! of Rustudio's stock [`AnimationEditorPlugin`].
//!
//! All core Studio UI, 3D gizmos, local/world transforms, snapping, IK, FACS,
//! AnimSaves, Publish, FBX/RBXM, and auto-recovery come directly from
//! `AnimationEditorPlugin`, enhanced with Clip Editor Plus's Eclipse & mobile extensions!

use std::any::Any;
use std::path::PathBuf;

use egui::{Ui, UiBuilder, Vec2};
use rustudio_core::doc::Document;
use rustudio_render::render::LineVertex;

use crate::anim_editor::host::AnimationEditorPlugin;
use crate::anim_editor::ops as ace_ops;
use crate::anim_editor::state::{ActiveDialog, EditorMode, PlayState};
use crate::anim_editor::ui_curve_editor::fit_curve_view;
use crate::bee_animate::extras::{
    add_selected_prop, append_onion_and_path_lines, draw_camera_fx_overlays, draw_motion_path_dots,
    evaluate_camera_fx, step_animated_props,
};
use crate::bee_animate::ui::{
    show_extension_bar, show_extension_windows, show_mini_bar, BeeExtrasState, CollapseMode,
};
use crate::plugin_host::native::{
    NativeHostCtx, NativePlugin, NativePluginEntry, NativePluginMeta, NativePluginRequest,
    NativeViewportCtx, NativeWidgetSpec,
};

/// Stable plugin id under [`crate::plugin_host::PluginHost`].
pub const PLUGIN_ID: &str = "rustudio_BeeAnimate";
/// Shell capability / ribbon action id owned by Clip Editor Plus.
pub const CAPABILITY: &str = "bee_animate";

pub const META: NativePluginMeta = NativePluginMeta {
    id: PLUGIN_ID,
    display_name: "Clip Editor+",
    description: "Enhanced Animation Clip Editor with Eclipse & mobile-friendly tools (collapsible mini-timeline, touch bar, easing presets, body-map, onion skin, motion paths, retiming, physics bake & linked event scripts)",
    builtin_tool: None,
    capability: Some(CAPABILITY),
    widget: Some(NativeWidgetSpec {
        id: "BeeAnimate",
        title: "Clip Editor+",
        placement_key: Some("bee_animate"),
        dock_state: "Bottom",
        float_size: [920.0, 340.0],
    }),
    has_bottom_bar: false,
};

pub fn plugin_entry() -> NativePluginEntry {
    NativePluginEntry {
        meta: META,
        factory: Box::new(|| Box::new(BeeAnimatePlugin::default())),
    }
}

#[derive(Default)]
pub struct BeeAnimatePlugin {
    /// Embedded stock Studio Animation Clip Editor — provides 100% of the real UI,
    /// viewport gizmos, transforms, snap, IK, FACS, serialization, and publish!
    pub inner: AnimationEditorPlugin,
    /// Clip Editor Plus-specific extensions (mini-timeline, touch bar, onion skin, motion paths,
    /// body-map, props, camera FX, physics bake, poses).
    pub extras: BeeExtrasState,
    pub project: super::project::Project,
    pub ghost_id: Option<rbx_dom_weak::types::Ref>,
    pub monitor: Option<egui::TextureId>,
    pub(crate) mobile_view: Option<egui::Rect>,
    pub(crate) mobile_split: bool,
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) recovery: super::recovery::Recovery,
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) project_file: Option<PathBuf>,
    pub(super) suspended: Option<(u64, Vec<u8>, i32)>,
    pub(super) last_rig_root: Option<rbx_dom_weak::types::Ref>,
    pub(super) last_rig_rev: Option<(u64, u64)>,
    pub(super) last_rig_sig: Vec<(rbx_dom_weak::types::Ref, rbx_dom_weak::types::Ref, rbx_dom_weak::types::Ref, String)>,
}

impl BeeAnimatePlugin {
    fn sync_active_rig_structure(&mut self, ctx: &mut NativeHostCtx<'_>) {
        let Some(rig_ref) = self.inner.state.rig_cache.root_ref else {
            self.last_rig_root = None;
            self.last_rig_rev = None;
            self.last_rig_sig.clear();
            return;
        };
        let rev = (ctx.doc.tree_revision, ctx.doc.revision);
        let same_rig = self.last_rig_root == Some(rig_ref);
        if same_rig && self.last_rig_rev == Some(rev) {
            return;
        }
        self.last_rig_root = Some(rig_ref);
        self.last_rig_rev = Some(rev);
        let sig: Vec<_> = super::rig_setup::list_rig_motors(ctx.doc, rig_ref)
            .into_iter()
            .map(|e| (e.motor_ref, e.part0_ref, e.part1_ref, e.part1_name))
            .collect();
        if same_rig && self.last_rig_sig != sig {
            self.inner.refresh_rig_in_place(ctx.doc, None);
            self.step_all(ctx.doc, Some(ctx.cam));
        }
        self.last_rig_sig = sig;
    }

    pub(crate) fn restore_suspended(&mut self, ctx: &mut NativeHostCtx<'_>) {
        #[cfg(not(target_arch = "wasm32"))]
        if ctx.interactive && !ctx.is_playing {
            self.begin_recovery(ctx.doc);
        }
        if let Some((id, data, t)) = self.suspended.take() {
            if ctx.doc.id == id {
                match self.decode(ctx.doc, &data) {
                    Ok(()) => {
                        self.inner.state.playback.playhead = t;
                        self.step_all(ctx.doc, Some(ctx.cam));
                    }
                    Err(e) => self.project.message = e,
                }
            }
        }
    }

    fn sync_modules(&mut self, ctx: &mut NativeHostCtx<'_>, open: bool) {
        for (index, editor) in std::iter::once(&mut self.inner)
            .chain(self.project.actors.iter_mut().map(|a| &mut a.editor)).enumerate() {
            match super::live::sync(ctx.doc, &mut editor.state, open && index == 0) {
                Ok(Some(r)) => ctx.requests.push(NativePluginRequest::OpenScript(r)),
                Ok(None) => {}
                Err(e) => self.project.message = e,
            }
        }
    }

    pub(crate) fn dispatch_previews(&mut self, ctx: &mut NativeHostCtx<'_>) {
        use crate::anim_editor::state::PlayState;
        let state = &mut self.inner.state;
        let Some(p) = state.event_preview.as_mut() else {
            return;
        };
        if !self.project.playing && state.playback.play_state == PlayState::Pause {
            p.pause();
        }
        let spans = std::mem::take(&mut p.spans);
        let mut effects = std::mem::take(&mut p.test);
        let test = p.test_script.take();
        if ctx.is_playing {
            return;
        }
        let mut scripts = Vec::new();
        if let Some(mut test) = test {
            if let Some((r, source)) = p.link.preview(&test.name,Some(&test.source)) {
                test.module = Some(r);
                test.source = source;
            }
            scripts.push(test);
        }
        for span in spans {
            for editor in
                std::iter::once(&self.inner).chain(self.project.actors.iter().map(|a| &a.editor))
            {
                if let (Some(clip), Some(preview)) =
                    (&editor.state.animation_data, &editor.state.event_preview)
                {
                    span.collect(&clip.events, &preview.settings, &mut effects);
                    let Some(rig) = editor.state.rig_cache.root_ref else {
                        continue;
                    };
                    if !preview.settings.scripts.is_empty() && scripts.len() < 64 {
                        span.visit(&clip.events, &preview.settings, |name, parameter, tick| {
                            if let Some(fragment) =
                                preview.settings.scripts.get(name).filter(|f| f.enabled)
                            {
                                let (module, source) = preview.link.preview(name,None)
                                    .map_or_else(|| (None,fragment.source.clone()), |(r,s)| (Some(r),s));
                                scripts.push(crate::anim_editor::event_preview::Invocation {
                                    module,
                                    rig,
                                    source,
                                    name: name.into(),
                                    parameter: parameter.into(),
                                    tick,
                                    fps: editor.state.frame_rate,
                                    reverse: span.reverse,
                                    scrub: span.scrub,
                                    testing: false,
                                });
                            }
                            scripts.len() < 64
                        });
                    }
                }
            }
        }
        ctx.requests.extend(
            scripts
                .into_iter()
                .map(NativePluginRequest::AnimationFragment),
        );
        let mut sounds = vec![];
        for effect in effects.into_iter().take(64) {
            match ctx.doc.class_of(effect.target).as_deref() {
                Some("Sound") if effect.count == 0 => sounds.push(effect.target),
                Some("ParticleEmitter") if effect.count > 0 => {
                    rustudio_render::effects::emit(
                        ctx.doc.id,
                        effect.target,
                        effect.count.min(1000),
                    );
                }
                _ => {
                    self.project.message =
                        "Missing event preview target. Rebind it in Animation Events.".into()
                }
            }
        }
        if !sounds.is_empty() {
            ctx.requests
                .push(NativePluginRequest::PreviewSounds(sounds));
        }
    }

    fn restore_view(&mut self, c: &mut rustudio_render::camera::Camera) {
        if let Some(before) = self.project.camera_before.take() {
            before.apply(c)
        }
    }
    pub(crate) fn suspend(
        &mut self,
        doc: &mut Document,
        cam: &mut rustudio_render::camera::Camera,
    ) {
        #[cfg(not(target_arch = "wasm32"))]
        self.snapshot(doc, true);
        self.restore_view(cam);
        if self.inner.state.active
            || !self.project.tracks.is_empty()
            || !self.extras.camera_fx.keys.is_empty()
            || !self.extras.camera_fx.shakes.is_empty()
            || !self.extras.camera_fx.impacts.is_empty()
        {
            if let Ok(data) = self.encode(doc) {
                self.suspended = Some((doc.id, data, self.inner.state.playback.playhead));
            }
        }
        self.release(doc);
        self.inner.state.last_synced_selection.clear();
    }
    pub fn release(&mut self, doc: &mut Document) {
        self.clear_scene(doc);
        self.inner.release(doc);
    }

    pub fn step_all(
        &mut self,
        doc: &mut Document,
        cam: Option<&mut rustudio_render::camera::Camera>,
    ) {
        self.inner.step_rig(doc);
        let t = self.inner.state.playback.playhead;
        for actor in &mut self.project.actors {
            actor.editor.state.playback.playhead = t;
            actor.editor.step_rig(doc);
            step_animated_props(doc, &actor.editor.state, &actor.props);
        }
        for tr in &self.project.tracks {
            tr.apply(doc, t);
        }
        step_animated_props(doc, &self.inner.state, &self.extras.props);
        if self.extras.camera_fx.enabled
            && self.extras.camera_fx.lock_viewport
            && !self.extras.camera_fx.keys.is_empty()
        {
            if let (Some(c), Some(ec)) = (
                cam,
                evaluate_camera_fx(
                    &self.extras.camera_fx,
                    self.inner.state.playback.playhead,
                    self.inner.state.frame_rate,
                ),
            ) {
                self.project
                    .camera_before
                    .get_or_insert_with(|| super::extras::CameraKey::capture(c));
                c.pos = ec.pos;
                c.yaw = ec.yaw;
                c.pitch = ec.pitch;
                c.fov_deg = ec.fov_deg;
            }
        }
    }

    /// Advances playback without rendering the editor drawer (e.g. while Mobile
    /// Studio's eye toggle hides the HUD for clean animation showcase viewing).
    /// Returns `true` when playback advanced or remains active and needs another frame.
    pub(crate) fn advance_headless_playback(
        &mut self,
        ctx: &mut NativeHostCtx<'_>,
        dt: f32,
    ) -> bool {
        if ctx.is_playing {
            return false;
        }
        self.inner
            .state
            .event_preview
            .get_or_insert_with(Default::default)
            .prepare(ctx.doc, false);

        let (stepped, playing) = self.advance_without_timeline(dt);
        if stepped {
            self.step_all(ctx.doc, Some(ctx.cam));
        }
        self.dispatch_previews(ctx);
        stepped || playing
    }

    // Both hidden playback and the tools panel use the same clocks. Their
    // callers apply the pose and dispatch events once, after any manual seek.
    fn advance_without_timeline(&mut self, dt: f32) -> (bool, bool) {
        if self.project.playing {
            let prev = self.inner.state.playback.playhead;
            let from = prev.clamp(0, self.end_tick());
            if let Some(next) = self.step_scene_playback(from, dt) {
                self.inner.state.playback.playhead = next;
                return (next != prev, self.project.playing);
            }
            return (false, false);
        }
        if self.project.overview || self.inner.state.animation_data.is_none() {
            return (false, false);
        }
        let stepped = if self.extras.collapse_mode == CollapseMode::MiniBar {
            crate::anim_editor::playback::step_playback(&mut self.inner.state, dt)
        } else if self.inner.state.rig_cache.root_ref.is_some() {
            crate::anim_editor::ui_main::advance_playback(&mut self.inner.state, dt)
        } else {
            return (false, false);
        };
        (stepped, self.inner.state.playback.play_state != PlayState::Pause)
    }
}

impl NativePlugin for BeeAnimatePlugin {
    fn meta(&self) -> NativePluginMeta {
        META
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }

    fn on_load(&mut self) {
        self.inner.on_load();
    }

    fn on_unload(&mut self, ctx: &mut NativeHostCtx<'_>) {
        #[cfg(not(target_arch = "wasm32"))]
        self.snapshot(ctx.doc, true);
        self.restore_view(ctx.cam);
        self.clear_scene(ctx.doc);
        self.inner.on_unload(ctx);
    }

    fn on_place_changed(&mut self, ctx: &mut NativeHostCtx<'_>) {
        self.restore_view(ctx.cam);
        self.clear_scene(ctx.doc);
        self.suspended = None;
        #[cfg(not(target_arch = "wasm32"))]
        { self.recovery = Default::default(); }
        self.inner.on_place_changed(ctx);
    }

    fn on_widget_open(&mut self, ctx: &mut NativeHostCtx<'_>) {
        self.inner.on_widget_open(ctx);
    }

    fn on_widget_close(&mut self, ctx: &mut NativeHostCtx<'_>) {
        self.suspend(ctx.doc, ctx.cam);
    }

    fn tick(&mut self, ctx: &mut NativeHostCtx<'_>, widget_open: bool) {
        if widget_open && !ctx.is_playing {
            self.restore_suspended(ctx);
            self.sync_actors(ctx);
            self.sync_active_rig_structure(ctx);
        }
        self.inner.tick(ctx, widget_open);
        if widget_open && !ctx.is_playing {
            self.sync_modules(ctx, false);
            #[cfg(not(target_arch = "wasm32"))]
            self.snapshot(ctx.doc, false);
            let now = rustudio_core::time::SystemTime::now()
                .duration_since(rustudio_core::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs_f64();
            for a in &mut self.project.actors {
                a.editor.maybe_periodic_autosave(ctx.doc, false, now);
            }
        }
    }

    fn render_widget(&mut self, ui: &mut Ui, ctx: &mut NativeHostCtx<'_>) {
        if ctx.is_playing {
            ui.label("Stop Play to edit the scene.");
            return;
        }
        self.inner.state.viewport_dragger.pivot_mode.get_or_insert_default();
        if self.project.confirm_load.is_some() {
            crate::anim_editor::shortcuts::block(ui.ctx());
        }
        let editing = matches!(self.inner.state.active_dialog, ActiveDialog::EditEvents(_));
        self.inner
            .state
            .event_preview
            .get_or_insert_with(Default::default)
            .prepare(ctx.doc, editing);
        // Multi-touch Pinch-to-Zoom on the timeline / curve canvas!
        let avail_rect = ui.available_rect_before_wrap();
        let clipped_rect = avail_rect.intersect(ui.clip_rect());
        let panel_rect = if clipped_rect.width() > 20.0 && clipped_rect.height() > 20.0 {
            clipped_rect
        } else {
            avail_rect
        };
        let mobile = rustudio_core::rustudio_settings::mobile_ui();
        ui.allocate_rect(panel_rect, egui::Sense::hover());
        if ui
            .ctx()
            .pointer_hover_pos()
            .is_some_and(|p| panel_rect.contains(p))
        {
            let zd = ui.ctx().input(|i| i.zoom_delta());
            if (zd - 1.0).abs() > 0.005 {
                let next_zoom = (self.inner.state.curve_editor.view.horizontal_zoom
                    + (zd - 1.0) * 0.45)
                    .clamp(0.0, 0.98);
                self.inner.state.curve_editor.view.horizontal_zoom = next_zoom;
            }
        }

        // Seamless Curves without one-way "Promote to Curves" modal lock-in!
        if matches!(
            self.inner.state.active_dialog,
            ActiveDialog::PromoteToCurves
        ) {
            self.inner.state.active_dialog = ActiveDialog::None;
            ace_ops::promote_to_curves(&mut self.inner.state);
            self.inner.state.editor_mode = EditorMode::Curves;
            fit_curve_view(&mut self.inner.state);
            self.step_all(ctx.doc, Some(ctx.cam));
        }

        // Collapsible Mini-Timeline Mode: leaves rig legs & gizmos 100% open!
        if self.extras.collapse_mode == CollapseMode::MiniBar
            && self.inner.state.animation_data.is_some()
        {
            let dt = ui.input(|i| i.stable_dt.min(0.1));
            let was_project_playing = self.project.playing;
            let stepped = if was_project_playing {
                let prev = self.inner.state.playback.playhead;
                let from = prev.clamp(0, self.end_tick());
                if let Some(next) = self.step_scene_playback(from, dt) {
                    self.inner.state.playback.playhead = next;
                    if self.project.playing {
                        ui.ctx().request_repaint();
                    }
                    next != prev
                } else {
                    false
                }
            } else {
                crate::anim_editor::playback::step_playback(&mut self.inner.state, dt)
            };
            if stepped {
                self.step_all(ctx.doc, Some(ctx.cam));
                ui.ctx().request_repaint();
            }
            let playhead_after_step = self.inner.state.playback.playhead;
            let act = ui
                .scope_builder(UiBuilder::new().max_rect(panel_rect), |ui| {
                    ui.set_clip_rect(panel_rect);
                    show_mini_bar(ui, &mut self.inner.state, &mut self.extras)
                })
                .inner;
            let key_step = crate::anim_editor::shortcuts::panel(ui, panel_rect, &mut self.inner.state);
            if was_project_playing
                && (act.needs_rig_step
                    || key_step
                    || self.inner.state.playback.play_state != PlayState::Pause
                    || self.inner.state.playback.playhead != playhead_after_step)
            {
                self.project.playing = false;
                if self.inner.state.playback.play_state != PlayState::Pause
                    && self.inner.state.playback.playhead == playhead_after_step
                {
                    self.inner.state.playback.set_play_state(PlayState::Pause);
                }
            }
            if act.needs_rig_step || key_step {
                self.step_all(ctx.doc, Some(ctx.cam));
            }
            self.dispatch_previews(ctx);
            return;
        }

        let playhead_before = self.inner.state.playback.playhead;
        let mut main_rect = panel_rect;
        let mut dock_act = super::ui::BeeExtrasAction::default();
        if !mobile && self.extras.inspector_open {
            // Desktop: optional movable floating window.
            let mut open = true;
            egui::Window::new("Clip Editor+ Tools")
                .frame(crate::anim_editor::surfaces::window(ui.ctx()))
                .id(egui::Id::new("bee_tools"))
                .collapsible(false)
                .open(&mut open)
                .default_pos(egui::pos2(
                    (if self.extras.pro_tab == super::ui::ProToolTab::PropsCamera {
                        ui.ctx().content_rect().right()
                    } else {
                        panel_rect.right()
                    } - 364.).max(8.),
                    (panel_rect.top() - 480.).max(118.),
                ))
                .default_size([356., 468.])
                .min_size([309., 185.])
                .constrain_to(ui.ctx().content_rect().shrink(6.))
                .show(ui.ctx(), |ui| dock_act = self.inspector(ui, ctx));
            self.extras.inspector_open = open;
        }
        if dock_act.framed_path {
            // Show in 3D has already positioned the editor camera, even if
            // the user was previously looking through the animated camera.
            // Restore the editor's pre-lock FOV and scale framing distance so
            // custom animated key FOVs are not stranded on the editor camera.
            if let Some(prev) = self.project.camera_before.take() {
                let locked_fov = ctx.cam.fov_deg;
                if (locked_fov - prev.fov_deg).abs() > 1e-3 {
                    let old_tan = (locked_fov.to_radians() * 0.5).tan().max(1e-3);
                    let new_tan = (prev.fov_deg.to_radians() * 0.5).tan().max(1e-3);
                    ctx.cam.fov_deg = prev.fov_deg;
                    ctx.cam.pos = ctx.cam.focus + (ctx.cam.pos - ctx.cam.focus) * (old_tan / new_tan);
                }
            }
        }
        if dock_act.framed_path || dock_act.pause_path {
            self.project.playing = false;
            self.inner.state.playback.set_play_state(PlayState::Pause);
        }
        if !self.extras.camera_fx.lock_viewport
            || !self.extras.camera_fx.enabled
            || self.extras.camera_fx.keys.is_empty()
        {
            self.restore_view(ctx.cam);
        }
        if self.project.confirm_load.is_some() {
            egui::Window::new("Open project?")
                .frame(crate::anim_editor::surfaces::window(ui.ctx()))
                .collapsible(false)
                .resizable(false)
                .show(ui.ctx(), |ui| {
                    crate::anim_editor::surfaces::style(ui);
                    ui.label("Replace the current timeline and unsaved scene tracks?");
                    ui.horizontal(|ui| {
                        if ui.button("Cancel").clicked() {
                            self.project.confirm_load = None;
                        }
                        if self.project.confirm_load.is_some()
                            && ui.button("Open project").clicked()
                        {
                            let bytes = self.project.confirm_load.take().unwrap();
                            #[cfg(not(target_arch = "wasm32"))]
                            self.snapshot(ctx.doc, true);
                            self.restore_view(ctx.cam);
                            let loaded = self.decode(ctx.doc, &bytes);
                            #[cfg(not(target_arch = "wasm32"))]
                            if loaded.is_ok() {
                                self.recovery.resume();
                                self.snapshot(ctx.doc, true);
                            }
                            match loaded {
                                Ok(()) if self.project.message.is_empty() => {
                                    self.project.message = "Project loaded".into();
                                }
                                Ok(()) => {}
                                Err(e) => self.project.message = e,
                            }
                            self.extras.collapse_mode = CollapseMode::Standard;
                            dock_act.needs_rig_step = true;
                        }
                    });
                });
        }
        let mut bar_act = super::ui::BeeExtrasAction::default();
        if main_rect.width() > 40. && main_rect.height() > 20. {
            let mut bar = main_rect;
            let bar_height = if mobile { 38. } else if bar.width() < 600. { 32. } else { 30. };
            bar.min.y = (bar.max.y - bar_height).max(bar.min.y);
            main_rect.max.y = bar.top();
            if self.project.overview {
                ui.scope_builder(UiBuilder::new().max_rect(main_rect.shrink(3.)), |ui| {
                    ui.set_clip_rect(main_rect);
                    self.scene_ui(ui, ctx);
                });
            } else {
                let was_project_playing = self.project.playing;
                if was_project_playing {
                    let from = self.inner.state.playback.playhead.clamp(0, self.end_tick());
                    if let Some(next) = self.step_scene_playback(from, ui.input(|i| i.stable_dt)) {
                        self.inner.state.playback.playhead = next;
                        if self.project.playing {
                            ui.ctx().request_repaint();
                        }
                    }
                }
                let playhead_after_scene = self.inner.state.playback.playhead;
                let showed_rig_prompt = if self.inner.state.rig_cache.root_ref.is_none() {
                    ui.scope_builder(UiBuilder::new().max_rect(main_rect), |ui| {
                        ui.set_clip_rect(main_rect);
                        self.show_start_screen_rig_prompt(ui, ctx)
                    })
                    .inner
                } else {
                    false
                };
                if !showed_rig_prompt {
                    ui.scope_builder(UiBuilder::new().max_rect(main_rect), |ui| {
                        ui.set_clip_rect(main_rect);
                        self.inner.render_widget(ui, ctx);
                        if super::extras::draw_camera_fx_timeline_markers(
                            ui,
                            &mut self.inner.state,
                            &self.extras.camera_fx,
                        ) {
                            self.project.clock = self.inner.state.playback.playhead as f64;
                            dock_act.needs_rig_step = true;
                        }
                    });
                }
                if was_project_playing
                    && (self.inner.state.playback.play_state != PlayState::Pause
                        || self.inner.state.playback.playhead != playhead_after_scene)
                {
                    self.project.playing = false;
                    if self.inner.state.playback.play_state != PlayState::Pause
                        && self.inner.state.playback.playhead == playhead_after_scene
                    {
                        self.inner.state.playback.set_play_state(PlayState::Pause);
                    }
                }
                if !mobile && self.inner.state.animation_data.is_some() {
                    bar_act = ui
                        .scope_builder(UiBuilder::new().max_rect(bar), |ui| {
                            ui.set_clip_rect(bar);
                            show_extension_bar(ui, &mut self.inner.state, &mut self.extras)
                        })
                        .inner;
                    bar.max.x =
                        bar.left() + super::ui::footer_width(&self.inner.state, bar.width());
                }
            }
            if mobile {
                ui.scope_builder(UiBuilder::new().max_rect(bar), |ui| {
                    ui.set_clip_rect(bar);
                    self.mobile_action_bar(ui, ctx, &mut dock_act);
                });
            } else {
                ui.scope_builder(
                    UiBuilder::new().max_rect(bar.shrink2(Vec2::new(4., 0.))),
                    |ui| {
                        ui.set_clip_rect(bar);
                        self.footer(ui, ctx, &mut dock_act);
                    },
                );
            }
        }
        // If user clicked Curves inside stock Clip Editor, auto-promote without modal wall
        if matches!(
            self.inner.state.active_dialog,
            ActiveDialog::PromoteToCurves
        ) {
            self.inner.state.active_dialog = ActiveDialog::None;
            ace_ops::promote_to_curves(&mut self.inner.state);
            self.inner.state.editor_mode = EditorMode::Curves;
            fit_curve_view(&mut self.inner.state);
            self.step_all(ctx.doc, Some(ctx.cam));
        }

        let win_act = if rustudio_core::rustudio_settings::mobile_ui() {
            super::ui::BeeExtrasAction::default()
        } else {
            show_extension_windows(ui.ctx(), &mut self.inner.state, &mut self.extras, ctx.doc, ctx.cam)
        };

        if dock_act.add_selected_prop {
            if let Some(name) = add_selected_prop(ctx.doc, &mut self.extras.props) {
                self.extras.export_status = Some(format!("Added prop '{name}'"));
            }
        }
        if dock_act.open_module || win_act.open_module || self.inner.state.event_preview.as_ref().is_some_and(|p| p.link.committed) {
            self.sync_modules(ctx, dock_act.open_module || win_act.open_module);
        }

        if (self.extras.camera_fx.enabled
            && self.extras.camera_fx.lock_viewport
            && !self.extras.camera_fx.keys.is_empty())
            || dock_act.needs_rig_step
            || bar_act.needs_rig_step
            || win_act.needs_rig_step
            || self.inner.state.playback.playhead != playhead_before
        {
            self.step_all(ctx.doc, Some(ctx.cam));
        }
        self.dispatch_previews(ctx);
    }

    fn owns_viewport(&self, widget_open: bool, is_playing: bool) -> bool {
        self.inner.owns_viewport(widget_open, is_playing)
    }

    fn suppress_selection_outline(&self, widget_open: bool, is_playing: bool) -> bool {
        self.inner
            .suppress_selection_outline(widget_open, is_playing)
    }

    fn append_viewport_lines(
        &self,
        doc: &Document,
        widget_open: bool,
        is_playing: bool,
        lines: &mut Vec<LineVertex>,
    ) {
        self.inner
            .append_viewport_lines(doc, widget_open, is_playing, lines);
        if self.owns_viewport(widget_open, is_playing) {
            append_onion_and_path_lines(
                &self.inner.state,
                &self.extras.onion_skin,
                &self.extras.motion_paths,
                doc,
                lines,
            );
        }
    }

    fn render_viewport(&mut self, vctx: &mut NativeViewportCtx<'_>, widget_open: bool) -> bool {
        if !self.owns_viewport(widget_open, vctx.is_playing) {
            return self.inner.render_viewport(vctx, widget_open);
        }
        self.inner.state.viewport_dragger.pivot_mode.get_or_insert_default();
        // Draw Clip Editor Plus's 3D Motion Path spacing dots & Camera PiP / Impact overlays
        draw_motion_path_dots(
            vctx.painter,
            vctx.rect,
            vctx.cam,
            vctx.doc,
            &self.inner.state,
            &self.extras.motion_paths,
        );
        let mobile = rustudio_core::rustudio_settings::mobile_ui();
        let has_clip = self.inner.state.animation_data.is_some();
        let joint_modal = mobile
            && has_clip
            && (self.extras.show_bodymap_window || self.extras.show_precision_dial);
        let camera_tools = ((mobile
            && self.extras.mobile_strip == super::ui::MobileStrip::Camera)
            || (!mobile
                && self.extras.inspector_open
                && self.extras.pro_tab == super::ui::ProToolTab::PropsCamera
                && self.extras.collapse_mode != CollapseMode::MiniBar))
            && !joint_modal
            && self.project.confirm_load.is_none();
        let mobile_view = self.mobile_view.filter(|_| mobile);
        let monitor_bounds = super::extras::monitor_rect(vctx.rect, camera_tools, mobile_view);
        let editing_path = self.project.path_editor.viewport(
            vctx,
            &mut self.extras.camera_fx,
            self.inner.state.playback.playhead,
            camera_tools,
            self.project.playing || self.inner.state.playback.play_state != PlayState::Pause,
            mobile_view.unwrap_or(vctx.rect),
            monitor_bounds,
        );
        if editing_path {
            self.project.playing = false;
            self.inner.state.playback.set_play_state(PlayState::Pause);
        }
        draw_camera_fx_overlays(
            vctx.painter,
            vctx.rect,
            monitor_bounds,
            &self.inner.state,
            &self.extras.camera_fx,
            self.monitor,
        );
        if self.project.overview || self.project.confirm_load.is_some() {
            crate::anim_editor::shortcuts::block(vctx.ctx);
        }
        // Delegate 100% of gizmos, picking, rotation, local/world move & snap directly to stock Clip Editor!
        let consumed = editing_path || self.inner.render_viewport(vctx, widget_open);
        step_animated_props(vctx.doc, &self.inner.state, &self.extras.props);
        consumed
    }

    fn on_file_dialog(&mut self, tag: &str, path: PathBuf, ctx: &mut NativeHostCtx<'_>) {
        match tag {
            super::project::EXPORT => {
                let path = if path.extension().is_none() {
                    path.with_extension("luau")
                } else {
                    path
                };
                self.project.message = self
                    .module_source(ctx.doc)
                    .and_then(|b| super::project::write(&path, b.as_bytes()))
                    .map(|_| "Project exported".into())
                    .unwrap_or_else(|e| e);
            }
            super::project::SAVE => {
                let path = if path.extension().is_none() {
                    path.with_extension("bee")
                } else {
                    path
                };
                self.project.message = self
                    .encode(ctx.doc)
                    .and_then(|b| super::project::write(&path, &b))
                    .map(|_| "Project saved".into())
                    .unwrap_or_else(|e| e);
            }
            super::project::OPEN => match std::fs::read(path) {
                Ok(b) => self.project.confirm_load = Some(b),
                Err(e) => self.project.message = e.to_string(),
            },
            _ => {
                self.project.overview = false;
                self.inner.on_file_dialog(tag, path, ctx);
            }
        }
    }

    fn on_file_dialog_bytes(
        &mut self,
        tag: &str,
        name: String,
        bytes: Vec<u8>,
        ctx: &mut NativeHostCtx<'_>,
    ) {
        if tag == super::project::OPEN {
            self.project.confirm_load = Some(bytes)
        } else {
            self.project.overview = false;
            self.inner.on_file_dialog_bytes(tag, name, bytes, ctx);
        }
    }
}
