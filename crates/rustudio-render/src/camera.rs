//! Editor camera: fly (WASD + right-drag look) and orbit (around a focus point).

use egui::{Pos2, Rect};
use glam::{DVec3, Mat3, Mat4, Vec3};

use rustudio_core::math::Ray;
use rustudio_core::mech;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CameraMode {
    Fly,
    Orbit,
}

/// Studio Settings > Camera, as the editor passes them in (the settings
/// store lives above the renderer). Defaults are Studio's (mech::CAMERA_*).
#[derive(Debug, Clone, Copy)]
pub struct CameraPrefs {
    /// Camera Speed: fly studs/s (mech::FLY_SPEED at 1.5).
    pub fly_speed: f32,
    /// Camera Shift Speed: the wheel's studs per notch with Shift, and the
    /// fly speed factor with Shift.
    pub shift_speed: f32,
    /// Camera Mouse Wheel Speed: studs per wheel notch.
    pub scroll_speed: f32,
    /// Camera Zoom to Mouse Position.
    pub zoom_to_mouse: bool,
    /// Camera Pan Speed (a factor, default 1).
    pub pan_speed: f32,
    /// Viewport mouse look sensitivity multiplier (default 1).
    pub look_sensitivity: f32,
    /// Invert vertical mouse look in the editor viewport (default false).
    pub invert_y: bool,
}

impl Default for CameraPrefs {
    fn default() -> Self {
        CameraPrefs {
            fly_speed: mech::FLY_SPEED,
            shift_speed: mech::FLY_SHIFT_FACTOR,
            scroll_speed: mech::WHEEL_STEP,
            zoom_to_mouse: mech::WHEEL_ZOOM_TO_MOUSE,
            pan_speed: 1.0,
            look_sensitivity: 1.0,
            invert_y: false,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Camera {
    pub pos: Vec3,
    pub yaw: f32,
    pub pitch: f32,
    pub fov_deg: f32,
    /// `Enum.FieldOfViewMode` (0 = Vertical, 1 = Diagonal, 2 = MaxAxis).
    pub fov_mode: u32,
    /// The point orbit mode circles and zoom aims at.
    pub focus: Vec3,
    pub mode: CameraMode,
    /// A game's Camera.CFrame rotation (Play), roll included; used only
    /// while it still looks where yaw / pitch do, so anything that turns
    /// the camera by yaw / pitch drops it. Without it a view straight
    /// down came out turned 180° (pitch −π/2 has cos < 0 in f32).
    pub basis: Option<Mat3>,
    /// A game Camera's orthographic projection (ProjectionType Orthographic):
    /// OrthographicSize and OrthographicMode (0 Vertical, 1 Horizontal,
    /// 2 Diagonal, 3 MaxAxis), and ViewStretch (Studio with
    /// SupportOrthoCameraApi on: checks/parity/world.md).
    pub ortho: Option<(f32, u32)>,
    pub stretch: f32,
    pub view_transition: Option<(glam::Quat, glam::Quat, f32, f32)>,
    /// Optional NDC principal-point shift (`(0, 0)` = viewport center).
    /// Used by floating Split View panels so the camera stays centered on the
    /// unobstructed half of the full-bleed viewport while picking, gizmos, and
    /// GPU rendering remain pixel-perfectly aligned.
    pub ndc_offset: glam::Vec2,
    /// Double-precision backing store for `pos` and `focus` so small deltas
    /// (Shift-fly, 1px pan, slow scroll) never stall below `f32` half-ULP far
    /// from the origin. Automatically resyncs if external code mutates `pos`
    /// or `focus` directly.
    #[doc(hidden)]
    pub pos_d: DVec3,
    #[doc(hidden)]
    pub focus_d: DVec3,
}

impl Default for Camera {
    fn default() -> Self {
        let pos = Vec3::from(mech::START_CAMERA_POS);
        let pitch = mech::START_CAMERA_PITCH_DEG.to_radians();
        let mut c = Camera {
            pos,
            yaw: 0.0,
            pitch,
            fov_deg: mech::FOV_DEG,
            fov_mode: 0,
            focus: Vec3::ZERO,
            mode: CameraMode::Fly,
            basis: None,
            ortho: None,
            stretch: 1.0,
            view_transition: None,
            ndc_offset: glam::Vec2::ZERO,
            pos_d: pos.as_dvec3(),
            focus_d: DVec3::ZERO,
        };
        let focus_d = c.pos_d + c.forward().as_dvec3() * pos.length() as f64;
        c.set_focus_d(focus_d);
        c
    }
}

impl Camera {
    #[inline]
    fn vec3_bits(v: Vec3) -> [u32; 3] {
        [v.x.to_bits(), v.y.to_bits(), v.z.to_bits()]
    }

    #[inline]
    pub fn pos_d(&self) -> DVec3 {
        if Self::vec3_bits(self.pos_d.as_vec3()) == Self::vec3_bits(self.pos) {
            self.pos_d
        } else {
            self.pos.as_dvec3()
        }
    }

    #[inline]
    pub fn focus_d(&self) -> DVec3 {
        if Self::vec3_bits(self.focus_d.as_vec3()) == Self::vec3_bits(self.focus) {
            self.focus_d
        } else {
            self.focus.as_dvec3()
        }
    }

    #[inline]
    fn sync_d(&mut self) {
        if Self::vec3_bits(self.pos_d.as_vec3()) != Self::vec3_bits(self.pos) {
            self.pos_d = self.pos.as_dvec3();
        }
        if Self::vec3_bits(self.focus_d.as_vec3()) != Self::vec3_bits(self.focus) {
            self.focus_d = self.focus.as_dvec3();
        }
    }

    #[inline]
    fn set_pos_d(&mut self, p: DVec3) {
        self.pos_d = p;
        self.pos = p.as_vec3();
    }

    #[inline]
    fn set_focus_d(&mut self, f: DVec3) {
        self.focus_d = f;
        self.focus = f.as_vec3();
    }

    /// Snap around the current focus without changing the orbit distance or lens.
    pub fn select_view(&mut self, direction: Vec3) {
        self.sync_d();
        self.view_transition = None;
        let distance = self.pos_d.distance(self.focus_d).max(0.1);
        let back = direction.normalize();
        let up = if back.y.abs() > 0.99 { -Vec3::Z } else { Vec3::Y };
        let right = up.cross(back).normalize();
        self.set_pos_d(self.focus_d + back.as_dvec3() * distance);
        self.set_rotation(Mat3::from_cols(right, back.cross(right), back));
    }

    pub fn animate_view(&mut self, direction: Vec3) {
        self.sync_d();
        let start = glam::Quat::from_mat3(&Mat3::from_cols(self.right(), self.up(), -self.forward()));
        let mut target = self.clone();
        target.select_view(direction);
        let end = glam::Quat::from_mat3(&target.basis.unwrap());
        self.view_transition = Some((start, end, 0.0, self.pos_d.distance(self.focus_d) as f32));
    }

    pub fn advance_view(&mut self, dt: f32) -> bool {
        let Some((start,end,time,distance)) = self.view_transition else {return false};
        self.sync_d();
        let time = (time + dt / 0.2).min(1.0);
        let t = time*time*(3.0-2.0*time);
        let rot = Mat3::from_quat(start.slerp(end,t));
        self.set_rotation(rot);
        self.set_pos_d(self.focus_d + rot.z_axis.as_dvec3() * distance as f64);
        self.view_transition = (time < 1.0).then_some((start,end,time,distance));
        true
    }

    fn forward_yp(&self) -> Vec3 {
        Vec3::new(
            -self.yaw.sin() * self.pitch.cos(),
            self.pitch.sin(),
            -self.yaw.cos() * self.pitch.cos(),
        )
    }

    /// The game camera's rotation while it still agrees with yaw / pitch.
    fn game_basis(&self) -> Option<Mat3> {
        self.basis
            .filter(|b| (-b.z_axis - self.forward_yp()).length() < 1e-3)
    }

    /// Sets the view from a rotation (Camera.CFrame in Play), keeping yaw /
    /// pitch in step for everything that reads them.
    pub fn set_rotation(&mut self, rot: Mat3) {
        let look = -rot.z_axis;
        self.pitch = look.y.clamp(-1.0, 1.0).asin();
        self.yaw = (-look.x).atan2(-look.z);
        self.basis = Some(rot);
    }

    pub fn forward(&self) -> Vec3 {
        match self.game_basis() {
            Some(b) => -b.z_axis,
            None => self.forward_yp(),
        }
    }

    pub fn right(&self) -> Vec3 {
        match self.game_basis() {
            Some(b) => b.x_axis,
            None => self.forward().cross(Vec3::Y).normalize_or(Vec3::X),
        }
    }

    pub fn up(&self) -> Vec3 {
        self.right().cross(self.forward())
    }

    pub fn view(&self) -> Mat4 {
        self.view_at(self.pos)
    }

    /// Rotation-only view matrix (camera at the origin): pair with
    /// camera-relative coordinates (`world - cam.pos`) to avoid catastrophic
    /// `f32` cancellation far from the world origin.
    pub fn view_rel(&self) -> Mat4 {
        self.view_at(Vec3::ZERO)
    }

    fn view_at(&self, pos: Vec3) -> Mat4 {
        match self.game_basis() {
            Some(b) => Mat4::look_to_rh(pos, -b.z_axis, b.y_axis),
            None => Mat4::look_to_rh(pos, self.forward(), Vec3::Y),
        }
    }

    /// The inverse of `view_proj` with the camera at the origin, inverted in
    /// f64: what the shader rebuilds view directions from (the sky, ray_dir).
    /// The camera's translation inside an f32 inverse costs the sky its
    /// direction far from the origin: 0.3° of wobble at 1000 studs, 6° at
    /// 20000, so the skybox jittered as the camera moved.
    pub fn inv_view_proj_rel(&self, rect: Rect) -> Mat4 {
        let proj = self.proj(rect.width() / rect.height().max(1.0));
        (proj.as_dmat4() * self.view_at(Vec3::ZERO).as_dmat4())
            .inverse()
            .as_mat4()
    }

    /// Half the orthographic view's width and height (studs), see
    /// [`ortho_half_extents`].
    pub(crate) fn ortho_half(&self, aspect: f32) -> Option<(f32, f32)> {
        let (size, mode) = self.ortho?;
        Some(ortho_half_extents(size, mode, aspect, self.stretch))
    }

    fn apply_ndc_offset(&self, proj: Mat4) -> Mat4 {
        if self.ndc_offset == glam::Vec2::ZERO {
            proj
        } else {
            Mat4::from_translation(Vec3::new(self.ndc_offset.x, self.ndc_offset.y, 0.0)) * proj
        }
    }

    /// Effective vertical field of view in radians.
    ///
    /// Matches Roblox: `Camera.FieldOfView` (`self.fov_deg`) is always the
    /// vertical field of view in degrees regardless of `FieldOfViewMode`;
    /// `DiagonalFieldOfView` and `MaxAxisFieldOfView` are derived views that
    /// convert into and out of `FieldOfView` via [`diagonal_fov_deg`],
    /// [`vertical_rad_from_diagonal_deg`], [`max_axis_fov_deg`], and
    /// [`vertical_rad_from_max_axis_deg`].
    pub fn vertical_fov_rad(&self, _aspect: f32) -> f32 {
        sanitize_fov_deg(self.fov_deg).to_radians()
    }

    pub fn proj(&self, aspect: f32) -> Mat4 {
        let aspect = aspect.max(0.01);
        let base = if let Some((w, h)) = self.ortho_half(aspect) {
            // The near plane is the camera's own (nothing behind it draws).
            Mat4::orthographic_rh(-w, w, -h, h, 0.0, mech::FAR)
        } else {
            Mat4::perspective_rh(
                self.vertical_fov_rad(aspect),
                aspect,
                mech::NEAR,
                mech::FAR,
            )
        };
        self.apply_ndc_offset(base)
    }

    pub fn proj_reverse_z(&self, aspect: f32) -> Mat4 {
        let aspect = aspect.max(0.01);
        let base = if let Some((w, h)) = self.ortho_half(aspect) {
            // Reverse-Z: the camera plane at 1, FAR at 0.
            Mat4::orthographic_rh(-w, w, -h, h, mech::FAR, 0.0)
        } else {
            Mat4::perspective_infinite_reverse_rh(self.vertical_fov_rad(aspect), aspect, mech::NEAR)
        };
        self.apply_ndc_offset(base)
    }

    pub fn view_proj(&self, rect: Rect) -> Mat4 {
        self.proj(rect.width() / rect.height().max(1.0)) * self.view()
    }

    /// Camera-relative `proj * view_at(ZERO)` (for frustum culling, picking,
    /// outlines, and gizmo projection without world-origin cancellation).
    pub fn view_proj_rel(&self, rect: Rect) -> Mat4 {
        let aspect = (rect.width() / rect.height().max(1.0)).max(0.01);
        (self.proj(aspect).as_dmat4() * self.view_rel().as_dmat4()).as_mat4()
    }

    /// What the GPU draws with: reverse-Z (near = 1, infinitely far = 0),
    /// which keeps depth precise far away and stops distant flicker.
    pub fn view_proj_reverse_z(&self, rect: Rect) -> Mat4 {
        let aspect = (rect.width() / rect.height().max(1.0)).max(0.01);
        self.proj_reverse_z(aspect) * self.view()
    }

    /// Camera-relative reverse-Z view-projection (`proj_reverse_z * view_at(ZERO)`):
    /// vertices subtract `cam_pos` before multiplying, keeping clip coordinates
    /// exact even at 1,000,000+ studs from the world origin.
    pub fn view_proj_reverse_z_rel(&self, rect: Rect) -> Mat4 {
        let aspect = (rect.width() / rect.height().max(1.0)).max(0.01);
        (self.proj_reverse_z(aspect).as_dmat4() * self.view_rel().as_dmat4()).as_mat4()
    }

    pub fn focus_distance(&self) -> f32 {
        (self.focus_d() - self.pos_d()).length().max(1.0) as f32
    }

    /// Mouse look (fly) or orbit around the focus point. Dragging right turns
    /// the view right; dragging down tilts it down (or up when `invert_y`).
    pub fn rotate(&mut self, dx: f32, dy: f32, prefs: &CameraPrefs) {
        self.sync_d();
        let d = mech::LOOK_DEG_PER_PX.to_radians() * prefs.look_sensitivity.max(0.0);
        let y_sign = if prefs.invert_y { -1.0 } else { 1.0 };
        let dist = (self.focus_d - self.pos_d).length().max(1.0);
        // forward = (-sin yaw, _, -cos yaw): turning right (toward +right) needs yaw to decrease.
        let raw_yaw = self.yaw - dx * d;
        self.yaw = (raw_yaw + std::f32::consts::PI).rem_euclid(std::f32::consts::TAU) - std::f32::consts::PI;
        self.pitch = (self.pitch - dy * y_sign * d).clamp(-1.55, 1.55);
        let fwd = self.forward().as_dvec3();
        match self.mode {
            CameraMode::Fly => self.set_focus_d(self.pos_d + fwd * dist),
            CameraMode::Orbit => self.set_pos_d(self.focus_d - fwd * dist),
        }
    }

    /// Snaps camera yaw and/or pitch onto the next `step_deg` multiple in the
    /// requested direction (`yaw_dir`: +1 right / -1 left; `pitch_dir`: +1 down
    /// / -1 up, respecting `prefs.invert_y`) without scaling by mouse
    /// sensitivity or translating `pos` in Fly mode.
    pub fn snap_rotate(&mut self, yaw_dir: i8, pitch_dir: i8, step_deg: f32, prefs: &CameraPrefs) {
        if (yaw_dir == 0 && pitch_dir == 0) || !step_deg.is_finite() || step_deg <= 0.0 {
            return;
        }
        fn next_snapped_rad(rad: f32, dir: i8, step_deg: f32) -> f32 {
            let deg = rad.to_degrees();
            let eps = (step_deg * 1e-3).max(1e-3);
            let snapped_deg = if dir > 0 {
                ((deg + eps) / step_deg).floor() * step_deg + step_deg
            } else {
                ((deg - eps) / step_deg).ceil() * step_deg - step_deg
            };
            snapped_deg.to_radians()
        }
        self.sync_d();
        self.basis = None;
        let dist = (self.focus_d - self.pos_d).length().max(1.0);
        if yaw_dir != 0 {
            // Turning right (+1) decreases yaw; turning left (-1) increases yaw.
            let raw_yaw = next_snapped_rad(self.yaw, -yaw_dir, step_deg);
            self.yaw = (raw_yaw + std::f32::consts::PI).rem_euclid(std::f32::consts::TAU)
                - std::f32::consts::PI;
        }
        if pitch_dir != 0 {
            // Tilting down (+1) decreases pitch (unless invert_y flips it).
            let pitch_sign = if prefs.invert_y { pitch_dir } else { -pitch_dir };
            self.pitch = next_snapped_rad(self.pitch, pitch_sign, step_deg).clamp(-1.55, 1.55);
        }
        let fwd = self.forward().as_dvec3();
        match self.mode {
            CameraMode::Fly => self.set_focus_d(self.pos_d + fwd * dist),
            CameraMode::Orbit => self.set_pos_d(self.focus_d - fwd * dist),
        }
    }

    pub fn orbit(&mut self, dx: f32, dy: f32, prefs: &CameraPrefs) {
        let mode = self.mode;
        self.mode = CameraMode::Orbit;
        self.rotate(dx, dy, prefs);
        self.mode = mode;
    }

    /// Pinch/distance zoom around `self.focus`: scales distance to the pivot
    /// without pushing `self.focus` past the target.
    pub fn orbit_zoom(&mut self, zoom_factor: f32) {
        if !zoom_factor.is_finite() || zoom_factor <= 0.0 {
            return;
        }
        if let Some((size, _)) = &mut self.ortho {
            *size = (*size / zoom_factor.clamp(0.25, 4.0)).clamp(0.05, 100_000.0);
            return;
        }
        self.sync_d();
        let dist = (self.focus_d - self.pos_d).length().max(1.0);
        let next = (dist / (zoom_factor.clamp(0.25, 4.0) as f64)).clamp(0.6, 300.0);
        self.set_pos_d(self.focus_d - self.forward().as_dvec3() * next);
    }

    pub fn pan(&mut self, dx: f32, dy: f32, prefs: &CameraPrefs) {
        self.sync_d();
        // Studio Settings > Camera > Pan Speed scales it (default 1).
        let scale = if let Some((size, _)) = self.ortho {
            (size as f64).max(0.5)
        } else {
            (self.focus_d - self.pos_d).length().max(1.0)
        };
        let k = scale * mech::PAN_FRACTION_PER_PX as f64 * prefs.pan_speed as f64;
        let delta = -self.right().as_dvec3() * (dx as f64 * k) + self.up().as_dvec3() * (dy as f64 * k);
        self.set_pos_d(self.pos_d + delta);
        self.set_focus_d(self.focus_d + delta);
    }

    /// Wheel zoom while in Orbit mode: adjusts distance to `self.focus`
    /// without moving `self.focus` off the framed target.
    pub fn orbit_wheel(&mut self, notches: f32, shift: bool, prefs: &CameraPrefs) {
        if !notches.is_finite() || notches == 0.0 {
            return;
        }
        if let Some((size, _)) = &mut self.ortho {
            let step = if shift { 0.25 } else { 1.0 };
            *size = (*size * 0.88_f32.powf(notches * step)).clamp(0.05, 100_000.0);
            return;
        }
        self.sync_d();
        let speed = if shift { prefs.shift_speed } else { prefs.scroll_speed } as f64;
        let dist = (self.focus_d - self.pos_d).length().max(0.5);
        let next = if notches > 0.0 {
            let step = (speed * notches as f64).min(dist * 0.5);
            (dist - step).max(0.5)
        } else {
            let step = (speed * (-notches) as f64).min(dist * 0.75 + 2.0);
            (dist + step).min(100_000.0)
        };
        self.set_pos_d(self.focus_d - self.forward().as_dvec3() * next);
    }

    /// Wheel zoom, Studio's rule:
    /// each notch moves the camera and its focus point together by
    /// "Camera Mouse Wheel Speed" (15) studs, or "Camera Shift Speed" (0.2)
    /// with Shift held, along the cursor ray when "Zoom to Mouse Position"
    /// is on, else straight ahead. No slow-down near what's under the cursor:
    /// the camera can pass through it. The view direction stays.
    /// In orthographic projection, wheel zoom scales `OrthographicSize` instead.
    pub fn zoom_toward(&mut self, dir: Vec3, notches: f32, shift: bool, prefs: &CameraPrefs) {
        if !notches.is_finite() || notches == 0.0 {
            return;
        }
        if let Some((size, _)) = &mut self.ortho {
            let step = if shift { 0.25 } else { 1.0 };
            *size = (*size * 0.88_f32.powf(notches * step)).clamp(0.05, 100_000.0);
            return;
        }
        self.sync_d();
        // Studio Settings > Camera: Scroll Speed, Shift Speed, Scroll
        // Towards Cursor Position (src/studio_settings.rs, passed in).
        let speed = if shift { prefs.shift_speed } else { prefs.scroll_speed } as f64;
        let dir = if prefs.zoom_to_mouse {
            dir
        } else {
            self.forward()
        };
        let delta = dir.as_dvec3() * (speed * notches as f64);
        self.set_pos_d(self.pos_d + delta);
        self.set_focus_d(self.focus_d + delta);
    }

    /// WASD/QE movement in camera space; `dir` is (right, up, forward);
    /// `boost` is the acceleration multiplier from holding the keys.
    pub fn fly(&mut self, dir: Vec3, dt: f32, slow: bool, boost: f32, prefs: &CameraPrefs) {
        if dir == Vec3::ZERO {
            return;
        }
        self.sync_d();
        // Studio Settings > Camera > Camera Speed / Shift Speed (passed in).
        let speed = prefs.fly_speed as f64 * boost as f64 * if slow { prefs.shift_speed as f64 } else { 1.0 };
        // Studio (Studio, then Studio): the key vector (A/D x, Q/E
        // y, W/S z) is normalised, then multiplied by all three columns of
        // the camera's rotation (, the look column
        // negated by the sign mask): Q / E go along the
        // camera's own up axis, not the world's.
        let key = dir.normalize_or_zero().as_dvec3();
        let delta = (self.right().as_dvec3() * key.x
            + self.up().as_dvec3() * key.y
            + self.forward().as_dvec3() * key.z)
            * (speed * dt as f64);
        self.set_pos_d(self.pos_d + delta);
        self.set_focus_d(self.focus_d + delta);
    }

    /// Frames a bounding sphere.
    pub fn frame(&mut self, center: Vec3, radius: f32) {
        let r = if radius.is_finite() { radius.max(1.0) } else { 1.0 };
        if let Some((size, _)) = &mut self.ortho {
            *size = (r * 2.4).clamp(0.5, 100_000.0);
            // Keep large orthographic selections inside `(0, mech::FAR)` instead
            // of pushing the framed center past `mech::FAR` when `r > 2000`.
            let max_dist = (mech::FAR * 0.9 - r).max(mech::FAR * 0.5);
            let dist = (r * 4.0).min(max_dist) as f64;
            let c = center.as_dvec3();
            self.set_focus_d(c);
            self.set_pos_d(c - self.forward().as_dvec3() * dist);
            return;
        }
        let dist = (r * mech::FOCUS_DISTANCE_FACTOR) as f64
            / ((self.vertical_fov_rad(1.0) as f64) * 0.5).tan();
        let c = center.as_dvec3();
        self.set_focus_d(c);
        self.set_pos_d(c - self.forward().as_dvec3() * dist);
    }

    /// Analytical pick ray in camera-basis coordinates — zero 4x4 matrix
    /// inverse and completely immune to world-origin cancellation at any distance.
    pub fn ray(&self, rect: Rect, p: Pos2) -> Ray {
        let w_px = rect.width().max(1.0) as f64;
        let h_px = rect.height().max(1.0) as f64;
        let nx = ((p.x - rect.min.x) as f64 / w_px * 2.0 - 1.0) - self.ndc_offset.x as f64;
        let ny = (1.0 - (p.y - rect.min.y) as f64 / h_px * 2.0) - self.ndc_offset.y as f64;
        let aspect = (w_px / h_px).max(0.01);
        let fwd = self.forward().as_dvec3();
        let right = self.right().as_dvec3();
        let up = self.up().as_dvec3();
        if let Some((ow, oh)) = self.ortho_half(aspect as f32) {
            // Parallel rays from the camera plane.
            let origin = self.pos_d() + right * (nx * ow as f64) + up * (ny * oh as f64);
            return Ray {
                origin: origin.as_vec3(),
                dir: self.forward(),
            };
        }
        let tan_half = ((self.vertical_fov_rad(aspect as f32) as f64) * 0.5).tan();
        let dir = (fwd + right * (nx * tan_half * aspect) + up * (ny * tan_half))
            .normalize_or(fwd)
            .as_vec3();
        Ray {
            origin: self.pos,
            dir,
        }
    }

    /// Projects a camera-relative offset (`world - cam.pos`) to screen pixels
    /// without world-origin `f32` cancellation.
    pub fn project_rel(&self, rect: Rect, rel: Vec3) -> Option<Pos2> {
        let clip = self.view_proj_rel(rect) * rel.extend(1.0);
        if clip.w <= 1e-4 {
            return None;
        }
        let ndc = clip.truncate() / clip.w;
        Some(Pos2::new(
            rect.min.x + (ndc.x + 1.0) * 0.5 * rect.width(),
            rect.min.y + (1.0 - ndc.y) * 0.5 * rect.height(),
        ))
    }

    pub fn project(&self, rect: Rect, world: Vec3) -> Option<Pos2> {
        let rel = (world.as_dvec3() - self.pos_d()).as_vec3();
        self.project_rel(rect, rel)
    }

    /// World units per screen pixel at a point (to keep gizmos a fixed size).
    pub fn world_per_px(&self, rect: Rect, at: Vec3) -> f32 {
        if let Some((_, h)) = self.ortho_half(rect.width() / rect.height().max(1.0)) {
            return 2.0 * h / rect.height().max(1.0);
        }
        let dist = ((at.as_dvec3() - self.pos_d()).dot(self.forward().as_dvec3())).max(0.1) as f32;
        let aspect = (rect.width() / rect.height().max(1.0)).max(0.01);
        2.0 * dist * (self.vertical_fov_rad(aspect) * 0.5).tan() / rect.height().max(1.0)
    }
}

/// Sanitizes a vertical `Camera.FieldOfView` value in degrees, guarding
/// `NaN`/non-finite inputs and clamping to Roblox's `[1.0, 120.0]` range.
#[inline]
pub fn sanitize_fov_deg(deg: f32) -> f32 {
    if deg.is_finite() {
        deg.clamp(1.0, 120.0)
    } else {
        70.0
    }
}

/// Computes `Camera.DiagonalFieldOfView` (degrees) from a vertical field of
/// view in radians and viewport aspect (`width / height`), using Studio's
/// `tan(d/2) = tan²(h/2) + tan²(v/2)` formula.
#[inline]
pub fn diagonal_fov_deg(vertical_rad: f32, aspect: f32) -> f32 {
    let a = if aspect.is_finite() { aspect.max(0.01) } else { 1.0 };
    let v = if vertical_rad.is_finite() {
        vertical_rad.clamp(1.0_f32.to_radians(), 120.0_f32.to_radians())
    } else {
        70.0_f32.to_radians()
    };
    let t = (v * 0.5).tan();
    (t * t * (1.0 + a * a)).atan() * 2.0 * (180.0 / std::f32::consts::PI)
}

/// Converts `Camera.DiagonalFieldOfView` (degrees) back to a vertical field of
/// view in radians for viewport aspect (`width / height`).
#[inline]
pub fn vertical_rad_from_diagonal_deg(diag_deg: f32, aspect: f32) -> f32 {
    let a = if aspect.is_finite() { aspect.max(0.01) } else { 1.0 };
    let d = if diag_deg.is_finite() {
        diag_deg.clamp(0.0, 179.999)
    } else {
        70.0
    };
    let x = (d * (std::f32::consts::PI / 180.0) * 0.5).tan();
    (x / (1.0 + a * a)).max(0.0).sqrt().atan() * 2.0
}

/// Computes `Camera.MaxAxisFieldOfView` (degrees) from a vertical field of
/// view in radians and viewport aspect (`width / height`).
#[inline]
pub fn max_axis_fov_deg(vertical_rad: f32, aspect: f32) -> f32 {
    let a = if aspect.is_finite() { aspect.max(0.01) } else { 1.0 };
    let v = if vertical_rad.is_finite() {
        vertical_rad.clamp(1.0_f32.to_radians(), 120.0_f32.to_radians())
    } else {
        70.0_f32.to_radians()
    };
    let t = (v * 0.5).tan();
    (t * a.max(1.0)).atan() * 2.0 * (180.0 / std::f32::consts::PI)
}

/// Converts `Camera.MaxAxisFieldOfView` (degrees) back to a vertical field of
/// view in radians for viewport aspect (`width / height`).
#[inline]
pub fn vertical_rad_from_max_axis_deg(max_deg: f32, aspect: f32) -> f32 {
    let a = if aspect.is_finite() { aspect.max(0.01) } else { 1.0 };
    let m = if max_deg.is_finite() {
        max_deg.clamp(0.0, 179.999)
    } else {
        70.0
    };
    let x = (m * (std::f32::consts::PI / 180.0) * 0.5).tan();
    let t = if a > 1.0 { x / a } else { x };
    t.atan() * 2.0
}

/// Half an orthographic view's width and height (studs): Studio sizes the
/// height (Vertical), width (Horizontal), diagonal or larger side (MaxAxis)
/// by OrthographicSize; ViewStretch widens it. `mode` is OrthographicMode's
/// api-dump value (0 Vertical, 1 Horizontal, 2 Diagonal, 3 MaxAxis); the
/// engine's Camera:WorldToViewportPoint / ViewportPointToRay use it too.
pub fn ortho_half_extents(size: f32, mode: u32, aspect: f32, stretch: f32) -> (f32, f32) {
    let a = if aspect.is_finite() { aspect.max(0.01) } else { 1.0 };
    let size = if size.is_finite() && size > 0.0 {
        size.clamp(0.001, 100_000.0)
    } else {
        35.0
    };
    let stretch = if stretch.is_finite() && stretch > 0.0 {
        stretch.max(1e-3)
    } else {
        1.0
    };
    let s = size * 0.5;
    let h = match mode {
        1 => s / a,
        2 => s / (1.0 + a * a).sqrt(),
        3 if a >= 1.0 => s / a,
        _ => s,
    };
    (h * a * stretch, h)
}

#[cfg(test)]
mod view_selector_tests {
    use super::*;
    #[test]
    fn all_six_views_preserve_focus_distance_and_have_finite_projection() {
        let mut cam = Camera::default();
        cam.focus = Vec3::new(12.0, 8.0, -4.0);
        let focus = cam.focus;
        let distance = cam.pos.distance(focus);
        for direction in [Vec3::X, -Vec3::X, Vec3::Y, -Vec3::Y, Vec3::Z, -Vec3::Z] {
            cam.select_view(direction);
            assert!((cam.forward() + direction).length() < 1e-5);
            assert!((cam.pos.distance(focus) - distance).abs() < 1e-4);
            assert_eq!(cam.focus, focus);
            assert!(cam.view().is_finite());
            assert!(cam.view().transform_point3(focus).truncate().length() < 1e-4);
        }
    }

    #[test]
    fn rotate_and_orbit_respect_sensitivity_and_invert_y() {
        let mut base = Camera::default();
        base.yaw = 0.0;
        base.pitch = 0.0;
        let mut scaled = base.clone();
        let mut inverted = base.clone();

        base.rotate(100.0, 40.0, &CameraPrefs::default());
        scaled.rotate(
            100.0,
            40.0,
            &CameraPrefs { look_sensitivity: 0.25, ..CameraPrefs::default() },
        );
        inverted.rotate(
            100.0,
            40.0,
            &CameraPrefs { look_sensitivity: 0.5, invert_y: true, ..CameraPrefs::default() },
        );

        assert!((scaled.yaw - base.yaw * 0.25).abs() < 1e-5);
        assert!((scaled.pitch - base.pitch * 0.25).abs() < 1e-5);
        assert!((inverted.yaw - base.yaw * 0.5).abs() < 1e-5);
        assert!((inverted.pitch + base.pitch * 0.5).abs() < 1e-5);

        let mut orb = Camera::default();
        orb.yaw = 0.0;
        orb.pitch = 0.0;
        let focus = orb.focus;
        orb.orbit(
            80.0,
            20.0,
            &CameraPrefs { look_sensitivity: 0.1, invert_y: true, ..CameraPrefs::default() },
        );
        assert_eq!(orb.focus, focus);
        assert!((orb.yaw + (80.0 * 0.1 * mech::LOOK_DEG_PER_PX).to_radians()).abs() < 1e-5);
        assert!((orb.pitch - (20.0 * 0.1 * mech::LOOK_DEG_PER_PX).to_radians()).abs() < 1e-5);
    }

    #[test]
    fn far_from_origin_ray_project_fly_and_pan_stay_precise() {
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(1920.0, 1080.0));
        let prefs = CameraPrefs::default();
        for dist in [100_000.0_f32, 1_000_000.0_f32] {
            let mut cam = Camera::default();
            cam.pos = Vec3::new(dist, 50.0, -dist);
            cam.focus = cam.pos + Vec3::new(0.0, 0.0, -20.0);
            cam.yaw = 0.0;
            cam.pitch = 0.0;
            cam.sync_d();

            // Projecting a point 20 studs in front of the camera round-trips through ray().
            let target = cam.pos + Vec3::new(3.5, -2.25, -20.0);
            let px = cam.project(rect, target).expect("projected");
            let ray = cam.ray(rect, px);
            let expected_dir = (target - cam.pos).normalize();
            let dir_err = (ray.dir - expected_dir).length();
            assert!(dir_err < 1e-5, "ray direction error at {dist} studs: {dir_err}");

            // Slow Shift-fly (0.01s * 15% of 60 studs/s = 0.09 studs/frame -> 0.018 at 1/300s)
            // must not stall in f32 rounding over 600 frames.
            let start = cam.pos_d();
            let mut sub_cam = cam.clone();
            let dt = 1.0 / 600.0; // tiny step ~0.015 studs/frame (sub-ULP in f32 at 1M studs!)
            for _ in 0..600 {
                sub_cam.fly(Vec3::new(0.0, 0.0, 1.0), dt, true, 1.0, &prefs);
            }
            let expected_travel = (prefs.fly_speed * prefs.shift_speed) as f64;
            let actual_travel = (sub_cam.pos_d() - start).length();
            assert!(
                (actual_travel - expected_travel).abs() < 1e-3,
                "Shift-fly stalled at {dist} studs: moved {actual_travel}, want {expected_travel}"
            );
        }
    }

    #[test]
    fn orbit_wheel_preserves_focus_and_clamps_distance() {
        let prefs = CameraPrefs::default();
        let mut cam = Camera::default();
        let center = Vec3::new(10.0, 4.0, -6.0);
        cam.frame(center, 2.0);
        cam.mode = CameraMode::Orbit;
        let initial_dist = cam.focus_distance();
        cam.orbit_wheel(1.0, false, &prefs);
        assert!((cam.focus - center).length() < 1e-4);
        assert!(cam.focus_distance() < initial_dist && cam.focus_distance() >= 0.5);
        for _ in 0..20 {
            cam.orbit_wheel(2.0, false, &prefs);
        }
        assert!((cam.focus - center).length() < 1e-4);
        assert!(cam.focus_distance() >= 0.5 - 1e-4);
        let near = cam.focus_distance();
        cam.orbit_wheel(-1.0, false, &prefs);
        assert!((cam.focus - center).length() < 1e-4);
        assert!(cam.focus_distance() > near);
    }

    #[test]
    fn snap_rotate_snaps_exact_degrees_and_ignores_sensitivity() {
        let prefs = CameraPrefs {
            look_sensitivity: 0.2,
            invert_y: false,
            ..CameraPrefs::default()
        };
        let mut cam = Camera::default();
        cam.yaw = 0.0;
        cam.pitch = (-25.0_f32).to_radians();
        cam.sync_d();
        let start_pos = cam.pos;

        // Turning right snaps 0° -> -15° -> -30° regardless of mouse sensitivity.
        cam.snap_rotate(1, 0, 15.0, &prefs);
        assert_eq!(cam.pos, start_pos);
        assert!((cam.yaw.to_degrees() + 15.0).abs() < 1e-3, "got {}", cam.yaw.to_degrees());
        cam.snap_rotate(1, 0, 15.0, &prefs);
        assert!((cam.yaw.to_degrees() + 30.0).abs() < 1e-3, "got {}", cam.yaw.to_degrees());

        // Turning left snaps -30° -> -15° -> 0°.
        cam.snap_rotate(-1, 0, 15.0, &prefs);
        assert!((cam.yaw.to_degrees() + 15.0).abs() < 1e-3, "got {}", cam.yaw.to_degrees());
        cam.snap_rotate(-1, 0, 15.0, &prefs);
        assert!(cam.yaw.to_degrees().abs() < 1e-3, "got {}", cam.yaw.to_degrees());

        // Pitching up from -25° snaps cleanly onto the 15° grid: -15° -> 0° -> +15°.
        cam.snap_rotate(0, -1, 15.0, &prefs);
        assert!((cam.pitch.to_degrees() + 15.0).abs() < 1e-3, "got {}", cam.pitch.to_degrees());
        cam.snap_rotate(0, -1, 15.0, &prefs);
        assert!(cam.pitch.to_degrees().abs() < 1e-3, "got {}", cam.pitch.to_degrees());
        cam.snap_rotate(0, -1, 15.0, &prefs);
        assert!((cam.pitch.to_degrees() - 15.0).abs() < 1e-3, "got {}", cam.pitch.to_degrees());

        // invert_y flips vertical snap direction.
        let inv = CameraPrefs { invert_y: true, ..prefs };
        cam.snap_rotate(0, -1, 15.0, &inv);
        assert!(cam.pitch.to_degrees().abs() < 1e-3, "got {}", cam.pitch.to_degrees());
    }

    #[test]
    fn fov_modes_never_double_convert_and_round_trip_derived_fovs() {
        let aspect = 16.0 / 9.0;
        let mut cam = Camera::default();
        cam.fov_deg = 70.0;
        let expected_vrad = 70.0_f32.to_radians();

        // FieldOfView is always vertical across all FieldOfViewMode values.
        for mode in [0u32, 1, 2] {
            cam.fov_mode = mode;
            assert!((cam.vertical_fov_rad(aspect) - expected_vrad).abs() < 1e-6);
        }

        // DiagonalFieldOfView and MaxAxisFieldOfView round-trip cleanly into FieldOfView.
        let diag = diagonal_fov_deg(expected_vrad, aspect);
        let back_from_diag = vertical_rad_from_diagonal_deg(diag, aspect);
        assert!((back_from_diag - expected_vrad).abs() < 1e-4, "diag={diag}, back={back_from_diag}");

        let max_ax = max_axis_fov_deg(expected_vrad, aspect);
        let back_from_max = vertical_rad_from_max_axis_deg(max_ax, aspect);
        assert!((back_from_max - expected_vrad).abs() < 1e-4, "max={max_ax}, back={back_from_max}");

        // NaN / non-positive guards on FOV and orthographic extents.
        cam.fov_deg = f32::NAN;
        assert!((cam.vertical_fov_rad(aspect) - 70.0_f32.to_radians()).abs() < 1e-6);
        cam.fov_deg = -15.0;
        assert!((cam.vertical_fov_rad(aspect) - 1.0_f32.to_radians()).abs() < 1e-6);
        let (ow, oh) = ortho_half_extents(f32::NAN, 0, f32::NAN, -2.0);
        assert!(ow.is_finite() && oh.is_finite() && ow > 0.0 && oh > 0.0);
    }

    #[test]
    fn ortho_frame_clamps_distance_inside_far_plane_for_large_selections() {
        let mut cam = Camera::default();
        cam.ortho = Some((35.0, 0));
        let center = Vec3::new(0.0, 100.0, 0.0);
        cam.frame(center, 3000.0);
        let dist = cam.pos.distance(center);
        assert!(
            dist < mech::FAR && dist + 3000.0 <= mech::FAR,
            "large ortho frame distance must stay inside FAR: dist={dist}, FAR={}",
            mech::FAR
        );
        assert!(cam.proj(16.0 / 9.0).is_finite());

        // Huge selection (r > FAR/2) still keeps center strictly inside (0, FAR).
        cam.frame(center, 8000.0);
        let dist_huge = cam.pos.distance(center);
        assert!(dist_huge > 0.0 && dist_huge < mech::FAR, "huge ortho dist={dist_huge}");

        // NaN radius must not corrupt camera pose.
        cam.frame(center, f32::NAN);
        assert!(cam.pos.is_finite() && cam.focus.is_finite());
    }
}
