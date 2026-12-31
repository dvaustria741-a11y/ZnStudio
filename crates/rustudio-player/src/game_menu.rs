//! The in-game menu (Esc while playing): Roblox's SettingsHub, drawn with
//! the CoreScripts' own layout and theme values (Studio's
//! ExtraContent/scripts/CoreScripts/Modules/Settings: SettingsHub.lua,
//! SettingsPageFactory.lua, Utility.lua, Theme.lua, Pages/*, and UIBlox's
//! DarkTheme / Colors). Open, it frees a locked cursor (SettingsHub pushes
//! OverrideMouseIconBehavior.ForceShow and a Modal button) and keeps the
//! game's input (RbxSettingsHubStopCharacter sinks movement), while
//! UserInputService.MouseBehavior keeps whatever the game set.

use egui::{Color32, CornerRadius, FontFamily, FontId, Pos2, Rect, Sense, Stroke, Vec2};

use super::*;
use rustudio_engine::runtime::ext::{reset_button, ResetButton};

/// The hub's tabs, in SettingsHub's AddPage order, and its confirmation
/// pages (ResetCharacter / LeaveGame).
#[derive(Default, Clone, Copy, PartialEq, Eq, Debug)]
pub enum MenuPage {
    #[default]
    People,
    Settings,
    Captures,
    Report,
    Help,
    ConfirmReset,
    ConfirmLeave,
}

const TABS: [(MenuPage, &str, &str); 5] = [
    (MenuPage::People, "People", "users"),
    (MenuPage::Settings, "Settings", "settings"),
    (MenuPage::Captures, "Captures", "camera"),
    (MenuPage::Report, "Report", "flag"),
    (MenuPage::Help, "Help", "help-circle"),
];

/// The client's UserGameSettings the Settings page shows.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct MenuSettings {
    pub(crate) sensitivity: f64,
    pub(crate) volume: f64,
    pub(crate) inverted: bool,
}

/// The client's UserGameSettings (library.luau's table; MouseSensitivity,
/// MasterVolume, CameraYInverted), from its Lua state between frames.
pub(crate) fn user_game_settings(lua: &mlua::Lua) -> Option<MenuSettings> {
    let t: mlua::Table = lua.named_registry_value("rs_user_game_settings").ok()?;
    let num = |name: &str| match t.raw_get::<mlua::Value>(name).ok()? {
        mlua::Value::Number(n) => Some(n),
        mlua::Value::Integer(n) => Some(n as f64),
        _ => None,
    };
    Some(MenuSettings {
        sensitivity: num("MouseSensitivity")?,
        volume: num("MasterVolume").unwrap_or(1.0),
        inverted: matches!(t.raw_get::<mlua::Value>("CameraYInverted"), Ok(mlua::Value::Boolean(true))),
    })
}

/// The menu's own state for a play session.
#[derive(Default)]
pub struct MenuState {
    pub page: MenuPage,
    /// The tab a confirmation page was opened from (Esc / Don't goes back:
    /// SettingsHub's MenuStack).
    back: Option<MenuPage>,
    /// When it last opened or closed (egui time), for the shield tween.
    pub(crate) changed_at: Option<f64>,
    /// Scroll of the page view, per tab.
    scroll: [f32; 5],
    /// Where each button was drawn last frame (self-test clicks them).
    pub rects: HashMap<&'static str, Rect>,
    /// Client Luau to run next tick (UserGameSettings changes).
    pub lua: Vec<String>,
    /// The Volume slider's level before the first change (MasterVolume × 10).
    volume: Option<u32>,
    /// What the Settings page last asked for, shown until this egui time:
    /// the client applies it on its next tick and, on the gameplay worker,
    /// publishes it a frame or two later. Without this the slider and the
    /// Camera Inverted selector snapped back for those frames (and on the
    /// worker, where the main thread has no client, never caught up: the
    /// selector showed Off whatever was set, so each tap set On again).
    shown: Option<(MenuSettings, f64)>,
    /// The view has let go of the cursor for this opening of the menu
    /// (viewport.rs: free_cursor_for_menu); false again once it closes.
    pub cursor_freed: bool,
}

// ---------------------------------------------------------------- theme
// Theme.lua + UIBlox DarkTheme / Colors.
/// Overlay: Black at 0.5 transparency (DarkenBackground).
const DARKEN_ALPHA: f32 = 0.5;
/// MenuContainer → BackgroundUIContrast: Black, transparency 0.3.
const CONTAINER_ALPHA: f32 = 0.7;
/// Theme.MenuContainerCornerRadius / DefaultCornerRadius.
const CONTAINER_RADIUS: f32 = 10.0;
const RADIUS: f32 = 8.0;
/// Theme.HubPadding (desktop): left/right 20, bottom 14, top 0.
const PAD_X: f32 = 20.0;
const PAD_BOTTOM: f32 = 14.0;
/// HubBar 800 × 60 (desktop), BottomButtonFrame 80 tall.
const HUB_W: f32 = 800.0;
const BAR_H: f32 = 60.0;
const BOTTOM_H: f32 = 80.0;
/// addBottomBarButtonOld: 260 × LargeButtonHeight 48, 12 apart.
const BUTTON: Vec2 = Vec2::new(260.0, 48.0);
const BUTTON_GAP: f32 = 12.0;
/// IGM_ButtonHover (56, 57, 59).
const HOVER: Color32 = Color32::from_rgb(56, 57, 59);
/// SecondaryDefault / SecondaryContent: White at 0.3 transparency.
const SECONDARY_A: f32 = 0.7;
/// Divider: White at 0.8 transparency.
const DIVIDER_A: f32 = 0.2;
/// Colors.Slate (BackgroundDefault: player rows), Flint (BackgroundUIDefault).
const SLATE: Color32 = Color32::from_rgb(35, 37, 39);
const FLINT: Color32 = Color32::from_rgb(57, 59, 61);
/// IGM_Selected (217, 217, 217): slider steps up to the value.
const SELECTED: Color32 = Color32::from_rgb(217, 217, 217);
/// Utility.lua's ARROW_COLOR / ARROW_COLOR_HOVER.
const ARROW: Color32 = Color32::from_rgb(204, 204, 204);
/// nominalSizeFactor: Roblox → Builder Sans text sizes.
const NOMINAL: f32 = 0.794;
/// SettingsHub's shield tween: up from 36 px below the screen in 0.5 s
/// (Quart InOut), down in 0.4 s (Quad In); the darkening fades with it.
const OPEN_S: f64 = 0.5;
const CLOSE_S: f64 = 0.4;

const ESC_ICON: &str = "rbxasset://textures/ui/Settings/Help/EscapeIcon.png";
const LEAVE_ICON: &str = "rbxasset://textures/ui/Settings/Help/LeaveIcon.png";
const RESET_ICON: &str = "rbxasset://textures/ui/Settings/Help/ResetIcon.png";
const LESS: &str = "rbxasset://textures/ui/Settings/Slider/Less.png";
const MORE: &str = "rbxasset://textures/ui/Settings/Slider/More.png";
const LEFT: &str = "rbxasset://textures/ui/Settings/Slider/Left.png";
const RIGHT: &str = "rbxasset://textures/ui/Settings/Slider/Right.png";

#[derive(Clone, Copy)]
enum Weight {
    Regular,
    Medium,
    Bold,
}

/// Builder Sans at Roblox TextSize `px` (a line is `px` tall, as gui_walk sizes it).
fn font(ctx: &egui::Context, px: f32, w: Weight) -> FontId {
    let fam = match w {
        Weight::Regular => FontFamily::Proportional,
        Weight::Medium => FontFamily::Name("medium".into()),
        Weight::Bold => FontFamily::Name("bold".into()),
    };
    let line = ctx.fonts_mut(|f| f.row_height(&FontId::new(100.0, fam.clone()))) / 100.0;
    FontId::new(px * mech::GUI_FONT_EM_PER_TEXT_SIZE / line.max(0.5), fam)
}

fn white(a: f32) -> Color32 {
    Color32::from_rgba_unmultiplied(255, 255, 255, (a.clamp(0.0, 1.0) * 255.0) as u8)
}

fn quart_in_out(t: f32) -> f32 {
    if t < 0.5 {
        8.0 * t.powi(4)
    } else {
        1.0 - (-2.0 * t + 2.0).powi(4) / 2.0
    }
}

/// GameSettings.lua's Camera Sensitivity slider ↔ MouseSensitivity: the
/// curve through (0, 0.2), (5, 1), (10, 4).
fn sensitivity_to_step(s: f64) -> u32 {
    if s <= 0.2 {
        return 0;
    }
    let x = if s <= 1.0 { (s - 0.2) / 0.16 + 0.5 } else { (s + 2.0) / 0.6 + 0.5 };
    (x.floor() as i64).clamp(0, 10) as u32
}

fn step_to_sensitivity(x: u32) -> f64 {
    let x = x as f64;
    let y = if x <= 5.0 { 0.16 * x + 0.2 } else { 0.6 * x - 2.0 };
    y.max(0.2)
}

/// What a frame of the menu asked for.
#[derive(Default)]
struct Asked {
    page: Option<MenuPage>,
    close: bool,
    reset: bool,
    leave: bool,
    sensitivity: Option<u32>,
    volume: Option<u32>,
    inverted: Option<bool>,
    /// The settings the page showed (what a change starts from).
    settings: Option<MenuSettings>,
    fullscreen: Option<bool>,
    inspect_user: Option<i64>,
}

impl Game {
    /// The Device Simulator's Android back button: Roblox's in-game menu
    /// opens or closes (GuiService.MenuOpened fires), with no key event
    /// (measured in Studio). With Roblox's CoreScripts it is their
    /// SettingsHub.
    pub fn android_back(&mut self) {
        let core_scripts = self.play.as_ref().is_some_and(|s| s.game.core_scripts_active);
        if !core_scripts {
            self.toggle_game_menu();
            return;
        }
        let _ = self.run_luau_as(
            rustudio_engine::runtime::Side::Client,
            r#"local hub = require(game:GetService("CoreGui").RobloxGui.Modules.Settings.SettingsHub)
hub:ToggleVisibility()"#,
            rustudio_engine::runtime::security::CORE,
        );
    }

    /// Esc during Play opens (and closes) the in-game menu, as in Roblox; a
    /// focused TextBox or the chat box take Esc first. On a confirmation
    /// page Esc goes back to the tab it came from (SettingsHub:PopMenu).
    pub fn toggle_game_menu(&mut self) {
        if self.gui.focus.is_some() {
            return;
        }
        // Esc closes the inspect menu first (its back arrow does too).
        {
            let mut sh = rustudio_engine::gui::share();
            if sh.inspect.is_some() {
                sh.inspect = None;
                sh.inspect_closed = true;
                return;
            }
        }
        let now = self.menu_clock();
        if let Some(s) = self.play.as_mut().filter(|s| s.mode == RunMode::Play && !s.game.chat_open) {
            let g = &mut s.game;
            if g.menu_open {
                if let Some(back) = g.menu.back.take() {
                    g.menu.page = back;
                    return;
                }
            }
            g.menu_open = !g.menu_open;
            g.menu_events.push(g.menu_open);
            g.menu.changed_at = Some(now);
            if g.menu_open {
                // SettingsHub opens on its first tab (People).
                g.menu.page = MenuPage::People;
                g.menu.back = None;
            }
        }
    }

    /// Takes a reset confirmed in the menu and does what the client's scripts
    /// made of it (SetCore ResetButtonCallback). True when the character
    /// should die. False when they turned the reset off, or when their
    /// BindableEvent fired instead, with or without a character (as in
    /// ResetCharacter.lua). A guest asks its own scripts before it sends a
    /// reset, so its proxy on the server isn't asked. (With `server_front`.)
    pub(crate) fn take_menu_reset(&mut self) -> bool {
        let Some(s) = self.play.as_mut() else { return false };
        if !std::mem::take(&mut s.game.reset_request) {
            return false;
        }
        if s.network_proxy() {
            return true;
        }
        let reset = self.with_side(Side::Client, |rt, _, _| {
            let reset = reset_button(&rt.lua);
            if let ResetButton::Fire(event) = reset {
                rt.fire(event, "Event", vec![]);
            }
            reset
        });
        reset.unwrap_or_default() == ResetButton::Kill
    }

    /// Whether a script turned the menu's reset off. If its question is up,
    /// the menu goes back to the tab it came from (ResetCharacter.lua's
    /// SetResetCallback).
    fn menu_reset_off(&mut self) -> bool {
        let off = match self.active_client_view() {
            Some(view) => view.reset_off,
            None => self.with_play_side(Side::Client, |rt, _, _| reset_button(&rt.lua)) == Some(ResetButton::Off),
        };
        if let Some(g) = self.play.as_mut().map(|s| &mut s.game) {
            if off && g.menu_open && g.menu.page == MenuPage::ConfirmReset {
                g.menu.page = g.menu.back.take().unwrap_or_default();
            }
        }
        off
    }

    /// Keys while the menu is open: R and L open Reset Character / Leave
    /// (the bottom bar's hotkeys, bound only while it shows). True when the
    /// menu has the keyboard: the game hears none of these keys.
    pub fn game_menu_keys(&mut self, taps: &[egui::Key]) -> bool {
        let now = self.menu_clock();
        if !self.play.as_ref().is_some_and(|s| s.game.menu_open) {
            return false;
        }
        let reset_off = self.menu_reset_off();
        let Some(g) = self.play.as_mut().map(|s| &mut s.game) else { return false };
        let on_tab = g.menu.back.is_none();
        for k in taps {
            match k {
                egui::Key::R if on_tab && !reset_off => {
                    g.menu.back = Some(g.menu.page);
                    g.menu.page = MenuPage::ConfirmReset;
                }
                egui::Key::L if on_tab => {
                    g.menu.back = Some(g.menu.page);
                    g.menu.page = MenuPage::ConfirmLeave;
                }
                egui::Key::Enter if g.menu.page == MenuPage::ConfirmReset => {
                    g.menu_open = false;
                    g.menu_events.push(false);
                    g.menu.changed_at = Some(now);
                    g.menu.back = None;
                    g.reset_request = true;
                }
                egui::Key::Enter if g.menu.page == MenuPage::ConfirmLeave => {
                    g.menu_open = false;
                    g.menu_events.push(false);
                    g.menu.changed_at = Some(now);
                    g.menu.back = None;
                    g.leave_request = true;
                }
                _ => {}
            }
        }
        true
    }

    /// FILE.cursor.json beside a harness shot: the menu and the cursor grab
    /// (what the pause-menu captures check).
    pub fn write_cursor_state(&self, shot: &std::path::Path) {
        let s = self.play.as_ref();
        let body = serde_json::json!({
            "menu_open": s.is_some_and(|s| s.game.menu_open),
            "page": s.map(|s| format!("{:?}", s.game.menu.page)),
            "mouse_behavior": s.map(|s| s.mouse_behavior),
            "grabbed": self.game_grab.is_some(),
            "cursor_hidden": self.game_cursor_hidden,
            "cursor_log": self.cursor_log,
        });
        let _ = std::fs::write(shot.with_extension("cursor.json"), body.to_string());
    }

    /// GuiService's inspect menu (InspectPlayerFromUserId / …FromHumanoid-
    /// Description), laid out as Studio's InspectAndBuy WideView measured in
    /// an offline Studio (862 × 677 view): a dark rounded panel 31 px in from the
    /// sides, 92 px from the top and 35 from the bottom; a back arrow at
    /// (28, 28) in it; a 608 px column centred with "<name>'s Avatar" (bold
    /// 20) 208 px down, the Robux total under it, "Buy items" (120 × 40) on
    /// the right; then a 100 px row per item, 16 px apart (placeholder rows
    /// while loading). Buying is not wired: it never spends Robux here.
    pub(crate) fn inspect_menu(&mut self, ui: &mut egui::Ui, rect: Rect) {
        let Some(view) = rustudio_engine::gui::share().inspect.clone() else { return };
        let ctx = ui.ctx().clone();
        let painter = ui.painter_at(rect);
        let panel = Rect::from_min_max(
            Pos2::new(rect.left() + 31.0, rect.top() + 92.0),
            Pos2::new(rect.right() - 31.0, rect.bottom() - 35.0),
        );
        painter.rect_filled(panel, CornerRadius::same(8), Color32::from_rgba_unmultiplied(17, 18, 21, 217));
        // Back arrow.
        let a = Pos2::new(panel.left() + 28.0, panel.top() + 28.0);
        painter.line_segment([a + Vec2::new(4.0, -7.0), a + Vec2::new(-3.0, 0.0)], Stroke::new(2.0, white(1.0)));
        painter.line_segment([a + Vec2::new(-3.0, 0.0), a + Vec2::new(4.0, 7.0)], Stroke::new(2.0, white(1.0)));
        let back = Rect::from_center_size(a, Vec2::splat(32.0));
        let resp = ui.interact(back, ui.id().with("inspect_back"), Sense::click());
        if resp.clicked() {
            let mut sh = rustudio_engine::gui::share();
            sh.inspect = None;
            sh.inspect_closed = true;
            return;
        }
        // Wheel scrolls the list.
        let hovered = ctx.input(|i| i.pointer.hover_pos()).is_some_and(|p| panel.contains(p));
        let wheel = if hovered { ctx.input(|i| i.smooth_scroll_delta.y) } else { 0.0 };
        let x0 = panel.center().x - 304.0;
        let rows = view.items.len().max(if view.loading { 3 } else { 0 });
        let content_h = 257.0 + rows as f32 * 116.0;
        let max_scroll = (content_h - panel.height()).max(0.0);
        let scroll = (view.scroll - wheel).clamp(0.0, max_scroll);
        if scroll != view.scroll {
            if let Some(v) = rustudio_engine::gui::share().inspect.as_mut() {
                v.scroll = scroll;
            }
        }
        let clip = painter.with_clip_rect(panel.shrink(4.0));
        let top = panel.top() - scroll;
        clip.text(
            Pos2::new(x0, top + 208.0),
            egui::Align2::LEFT_CENTER,
            &view.title,
            font(&ctx, 20.0, Weight::Bold),
            white(1.0),
        );
        clip.text(
            Pos2::new(x0 + 2.0, top + 231.0),
            egui::Align2::LEFT_CENTER,
            format!("{} Robux", view.robux),
            font(&ctx, 16.0, Weight::Regular),
            white(0.85),
        );
        let buy = Rect::from_min_size(Pos2::new(x0 + 488.0, top + 199.0), Vec2::new(120.0, 40.0));
        clip.rect_filled(buy, CornerRadius::same(8), Color32::from_rgb(44, 64, 140));
        clip.text(buy.center(), egui::Align2::CENTER_CENTER, "Buy items", font(&ctx, 14.0, Weight::Medium), white(0.7));
        for i in 0..rows {
            let r = Rect::from_min_size(Pos2::new(x0, top + 257.0 + i as f32 * 116.0), Vec2::new(608.0, 100.0));
            clip.rect_filled(r, CornerRadius::ZERO, white(0.08));
            if let Some((name, price)) = view.items.get(i) {
                clip.text(
                    Pos2::new(r.left() + 16.0, r.center().y - 10.0),
                    egui::Align2::LEFT_CENTER,
                    name,
                    font(&ctx, 16.0, Weight::Medium),
                    white(1.0),
                );
                let p = match price {
                    Some(p) => format!("{p} Robux"),
                    None => "Off sale".to_string(),
                };
                clip.text(
                    Pos2::new(r.left() + 16.0, r.center().y + 12.0),
                    egui::Align2::LEFT_CENTER,
                    p,
                    font(&ctx, 14.0, Weight::Regular),
                    white(0.7),
                );
            }
        }
    }

    fn menu_clock(&self) -> f64 {
        self.play.as_ref().map(|s| s.time).unwrap_or(0.0)
    }

    /// The menu over the game view, sliding in and out.
    pub(crate) fn game_menu(&mut self, ui: &mut egui::Ui, rect: Rect) {
        self.inspect_menu(ui, rect);
        let now = self.menu_clock();
        let Some((open, changed)) = self
            .play
            .as_ref()
            .map(|s| (s.game.menu_open, s.game.menu.changed_at))
        else {
            return;
        };
        let since = changed.map(|t| (now - t).max(0.0)).unwrap_or(f64::MAX);
        if !open && since >= CLOSE_S {
            return;
        }
        let ctx = ui.ctx().clone();
        // How far in it is: 0 hidden (below the screen), 1 in place.
        let k = if open {
            quart_in_out((since / OPEN_S).min(1.0) as f32)
        } else {
            let t = (since / CLOSE_S).min(1.0) as f32;
            1.0 - t * t
        };
        let dark = if open {
            let t = (since / OPEN_S).min(1.0) as f32;
            1.0 - (1.0 - t) * (1.0 - t)
        } else {
            let t = (since / CLOSE_S).min(1.0) as f32;
            (1.0 - t).powi(4)
        };
        if since < OPEN_S.max(CLOSE_S) {
            ctx.request_repaint();
        }
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 0.0, Color32::from_black_alpha((DARKEN_ALPHA * dark * 255.0) as u8));
        let dy = (1.0 - k) * (rect.height() + 36.0);

        let reset_off = self.menu_reset_off();
        let page = self.play.as_ref().map(|s| s.game.menu.page).unwrap_or_default();
        let confirm = matches!(page, MenuPage::ConfirmReset | MenuPage::ConfirmLeave);
        // SettingsHub's sizes: the page view is as tall as the screen allows
        // (margins + bars), adapting cleanly to compact mobile viewports.
        let compact_h = rect.height() < 420.0;
        let bar_h = if compact_h { 46.0 } else { BAR_H };
        let bottom_h = if compact_h { 56.0 } else { BOTTOM_H };
        let pad_bottom = if compact_h { 8.0 } else { PAD_BOTTOM };
        let pad_x = PAD_X.min((rect.width() * 0.04).max(8.0));
        let hub_w = HUB_W.min((rect.width() - 2.0 * pad_x - 16.0).max(160.0));
        let buffer = (0.05 * rect.height()).min(if compact_h { 8.0 } else { 28.0 });
        let page_h = (rect.height() - 2.0 * buffer - bar_h - bottom_h - pad_bottom).clamp(80.0, 600.0);
        let size = if confirm {
            // The confirmation page: its question (200 tall) and two 200×50 buttons.
            let confirm_h = (250.0 + pad_bottom + 20.0).min((rect.height() - 16.0).max(160.0));
            Vec2::new(hub_w + 2.0 * pad_x, confirm_h)
        } else {
            Vec2::new(hub_w + 2.0 * pad_x, bar_h + page_h + bottom_h + pad_bottom)
        };
        // Centred, 10 px low on roomy screens (Theme.MenuContainerPosition),
        // clamped inside `rect` when settled so mobile viewports never clip it.
        let y_nudge = if compact_h { 0.0 } else { 10.0 };
        let mut center_y = rect.center().y + y_nudge + dy;
        if dy <= 0.5 {
            let half_h = size.y * 0.5;
            let min_cy = rect.min.y + half_h + 4.0;
            let max_cy = rect.max.y - half_h - 4.0;
            if min_cy <= max_cy {
                center_y = center_y.clamp(min_cy, max_cy);
            } else {
                center_y = rect.center().y;
            }
        }
        let container = Rect::from_center_size(Pos2::new(rect.center().x, center_y), size);
        painter.rect_filled(
            container,
            CornerRadius::same(CONTAINER_RADIUS as u8),
            Color32::from_black_alpha((CONTAINER_ALPHA * 255.0) as u8),
        );
        // The menu takes the mouse over the whole view (its Modal shield):
        // nothing under it is hovered or clicked.
        let shield = ui.interact(rect, ui.id().with("game_menu_shield"), Sense::click());
        let _ = shield;
        let inner = Rect::from_min_max(
            container.min + Vec2::new(pad_x, 0.0),
            container.max - Vec2::new(pad_x, pad_bottom),
        );
        let mut asked = Asked::default();
        let mut rects: HashMap<&'static str, Rect> = HashMap::new();
        let interactive = open && k > 0.5;
        // (the self-test sweeps the pointer over these)
        rects.insert("container", container);
        if confirm {
            self.menu_confirm(ui, &painter, inner, page, interactive, &mut asked, &mut rects);
        } else {
            // HubBar: five tabs, 1/5 wide each, a divider underneath.
            let bar = Rect::from_min_size(inner.min, Vec2::new(inner.width(), bar_h));
            self.menu_tabs(ui, &painter, bar, page, interactive, &mut asked);
            let view = Rect::from_min_size(
                Pos2::new(inner.min.x, bar.max.y + 1.0),
                Vec2::new(inner.width(), (page_h - 1.0).max(1.0)),
            );
            rects.insert("page", view);
            self.menu_page(ui, &painter, view, page, interactive, &mut asked, &mut rects);
            let bottom = Rect::from_min_size(
                Pos2::new(inner.min.x, view.max.y),
                Vec2::new(inner.width(), bottom_h),
            );
            self.menu_bottom(ui, &painter, bottom, interactive, reset_off, &mut asked, &mut rects);
        }
        self.menu_apply(&ctx, asked, rects);
    }

    fn menu_apply(&mut self, ctx: &egui::Context, asked: Asked, rects: HashMap<&'static str, Rect>) {
        let now = self.menu_clock();
        if let Some(on) = asked.fullscreen {
            if on != self.fullscreen {
                self.fullscreen = on;
                ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(on));
            }
        }
        let keep = self.keep_game_settings;
        let Some(s) = self.play.as_mut() else { return };
        let g = &mut s.game;
        g.menu.rects = rects;
        if let Some(p) = asked.page {
            match p {
                MenuPage::ConfirmReset | MenuPage::ConfirmLeave => {
                    g.menu.back = Some(g.menu.page);
                }
                _ => g.menu.back = None,
            }
            g.menu.page = p;
        }
        if keep && (asked.sensitivity.is_some() || asked.volume.is_some() || asked.inverted.is_some()) {
            rustudio_core::game_settings::update(|saved| {
                if let Some(x) = asked.sensitivity {
                    saved.sensitivity = Some(step_to_sensitivity(x));
                }
                if let Some(v) = asked.volume {
                    saved.volume = Some(v as f32 / 10.0);
                }
                if let Some(on) = asked.inverted {
                    saved.inverted = Some(on);
                }
            });
        }
        if asked.sensitivity.is_some() || asked.volume.is_some() || asked.inverted.is_some() {
            if let Some(mut shown) = asked.settings {
                if let Some(x) = asked.sensitivity {
                    shown.sensitivity = step_to_sensitivity(x);
                }
                if let Some(v) = asked.volume {
                    shown.volume = v as f64 / 10.0;
                }
                if let Some(on) = asked.inverted {
                    shown.inverted = on;
                }
                g.menu.shown = Some((shown, ctx.input(|i| i.time) + 1.0));
            }
        }
        if let Some(x) = asked.sensitivity {
            g.menu.lua.push(format!(
                "UserSettings():GetService(\"UserGameSettings\").MouseSensitivity = {}",
                step_to_sensitivity(x)
            ));
        }
        if let Some(v) = asked.volume {
            let changed = v != (rustudio_engine::audio::master_volume() * 10.0 + 0.5).floor() as u32;
            g.menu.volume = Some(v);
            let f = v as f32 / 10.0;
            g.menu.lua.push(format!(
                "UserSettings():GetService(\"UserGameSettings\").MasterVolume = {f}"
            ));
            match g.audio.as_mut() {
                Some(a) => a.set_master(f),
                None => rustudio_engine::audio::set_master_global(f),
            }
            // GameSettings.lua: each ValueChanged plays VolumeChangeSound
            // (rbxasset://sounds/uuhhh.mp3) from the start at Volume = level / 10.
            if changed {
                if let Some(b) = rustudio_core::assets::read_local_bytes("rbxasset://sounds/uuhhh.mp3", None) {
                    let a = g.audio.get_or_insert_with(rustudio_engine::audio::Audio::new);
                    let _ = a.play(u64::MAX, b, f, 1.0, false, 0.0, Default::default());
                }
            }
        }
        if let Some(on) = asked.inverted {
            g.menu.lua.push(format!(
                "UserSettings():GetService(\"UserGameSettings\").CameraYInverted = {on}"
            ));
        }
        if let Some(uid) = asked.inspect_user {
            g.menu_open = false;
            g.menu_events.push(false);
            g.menu.changed_at = Some(now);
            g.menu.back = None;
            g.menu.lua.push(format!(
                "game:GetService(\"GuiService\"):InspectPlayerFromUserId({uid})"
            ));
        }
        if asked.close || asked.reset || asked.leave {
            g.menu_open = false;
            g.menu_events.push(false);
            g.menu.changed_at = Some(now);
            g.menu.back = None;
            g.reset_request |= asked.reset;
            g.leave_request |= asked.leave;
        }
    }

    /// A Utility:MakeStyledButton: clear, a 1 px White 0.3 stroke, 8 px
    /// corners, IGM_ButtonHover under the pointer. A disabled one is fainter
    /// and ignores the pointer.
    #[allow(clippy::too_many_arguments)]
    fn menu_button(
        &mut self,
        ui: &mut egui::Ui,
        painter: &egui::Painter,
        r: Rect,
        id: &'static str,
        label: &str,
        hint: Option<&str>,
        text_px: f32,
        off: bool,
        interactive: bool,
        rects: &mut HashMap<&'static str, Rect>,
    ) -> bool {
        let interactive = interactive && !off;
        let tint = white(if off { SECONDARY_A * mech::MENU_DISABLED_ALPHA } else { SECONDARY_A });
        let ctx = ui.ctx().clone();
        let resp = ui.interact(r, ui.id().with(("game_menu", id)), Sense::click());
        rects.insert(id, r);
        let hovered = interactive && resp.hovered();
        if hovered {
            painter.rect_filled(r, CornerRadius::same(RADIUS as u8), HOVER);
        }
        painter.rect_stroke(
            r,
            CornerRadius::same(RADIUS as u8),
            Stroke::new(1.0, tint),
            egui::StrokeKind::Inside,
        );
        let mut text_rect = r;
        if let Some(icon) = hint {
            // The key hint: 33 × 33, 2.5% in from the left, tinted like the text.
            let pad = r.width() * 0.025;
            let ir = Rect::from_min_size(
                Pos2::new(r.min.x + pad, r.center().y - 16.5),
                Vec2::splat(33.0),
            );
            if let Some((tex, _)) = self.gui.texture(&ctx, &mut self.assets, None, icon) {
                painter.image(
                    tex,
                    ir,
                    Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                    tint,
                );
            }
            text_rect.min.x = ir.max.x;
            text_rect.max.x -= pad;
        }
        let text_painter = painter.with_clip_rect(text_rect.shrink2(Vec2::new(4.0, 0.0)));
        text_painter.text(
            text_rect.center(),
            egui::Align2::CENTER_CENTER,
            label,
            font(&ctx, text_px, Weight::Medium),
            tint,
        );
        interactive && resp.clicked()
    }

    fn menu_tabs(
        &mut self,
        ui: &mut egui::Ui,
        painter: &egui::Painter,
        bar: Rect,
        page: MenuPage,
        interactive: bool,
        asked: &mut Asked,
    ) {
        let ctx = ui.ctx().clone();
        let w = bar.width() / TABS.len() as f32;
        let stacked = w < 110.0 && bar.height() >= 44.0;
        let compact = w < 130.0 || bar.height() < 52.0;
        let title = font(
            &ctx,
            if stacked {
                12.0
            } else if compact {
                15.0 * NOMINAL
            } else {
                24.0 * NOMINAL
            },
            Weight::Medium,
        );
        let icon_s = if stacked {
            16.0
        } else if compact {
            18.0
        } else {
            24.0
        };
        let gap = if compact { 6.0 } else { 10.0 };
        for (n, (p, name, icon)) in TABS.iter().enumerate() {
            let r = Rect::from_min_size(bar.min + Vec2::new(w * n as f32, 0.0), Vec2::new(w, bar.height()));
            let resp = ui.interact(r, ui.id().with(("game_menu_tab", n)), Sense::click());
            if interactive && resp.clicked() && *p != page {
                asked.page = Some(*p);
            }
            let on = *p == page;
            // Unselected tabs are at half transparency; the open one has a
            // 2 px white bar along the bottom (TabSelection).
            let c = white(if on { 1.0 } else { 0.5 });
            let tp = painter.with_clip_rect(r.shrink2(Vec2::new(2.0, 0.0)));
            let galley = tp.layout_no_wrap(name.to_string(), title.clone(), c);
            if stacked {
                let total_h = icon_s + 2.0 + galley.size().y;
                let y0 = r.center().y - total_h * 0.5;
                rustudio_engine::ti::paint(
                    &tp,
                    Rect::from_min_size(Pos2::new(r.center().x - icon_s * 0.5, y0), Vec2::splat(icon_s)),
                    icon,
                    c,
                );
                tp.galley(
                    Pos2::new(r.center().x - galley.size().x * 0.5, y0 + icon_s + 2.0),
                    galley,
                    c,
                );
            } else {
                let total = icon_s + gap + galley.size().x;
                let x0 = (r.center().x - total / 2.0).max(r.min.x + 4.0);
                rustudio_engine::ti::paint(
                    &tp,
                    Rect::from_min_size(Pos2::new(x0, r.center().y - icon_s / 2.0), Vec2::splat(icon_s)),
                    icon,
                    c,
                );
                tp.galley(
                    Pos2::new(x0 + icon_s + gap, r.center().y - galley.size().y / 2.0 - 1.0),
                    galley,
                    c,
                );
            }
            if on {
                painter.rect_filled(
                    Rect::from_min_size(
                        Pos2::new(r.min.x + 3.0, r.max.y - 2.0),
                        Vec2::new((r.width() - 6.0).max(0.0), 2.0),
                    ),
                    0.0,
                    Color32::WHITE,
                );
            }
        }
        painter.rect_filled(
            Rect::from_min_size(Pos2::new(bar.min.x, bar.max.y - 1.0), Vec2::new(bar.width(), 1.0)),
            0.0,
            white(DIVIDER_A),
        );
    }

    /// BottomButtonFrame: Reset Character (R), Leave (L), Resume (Esc).
    #[allow(clippy::too_many_arguments)]
    fn menu_bottom(
        &mut self,
        ui: &mut egui::Ui,
        painter: &egui::Painter,
        bottom: Rect,
        interactive: bool,
        reset_off: bool,
        asked: &mut Asked,
        rects: &mut HashMap<&'static str, Rect>,
    ) {
        let gap = if bottom.width() < 420.0 { 8.0 } else { BUTTON_GAP };
        let bw = BUTTON.x.min((bottom.width() - 2.0 * gap) / 3.0);
        let bh = BUTTON.y.min((bottom.height() - 12.0).max(34.0));
        let total = 3.0 * bw + 2.0 * gap;
        let mut x = bottom.center().x - total / 2.0;
        let y = bottom.center().y - bh / 2.0;
        let show_hints = bw >= 170.0 && !rustudio_core::rustudio_settings::touch_device();
        // (addBottomBarButtonOld's text is Size24 under a Button-font
        // UITextSizeConstraint: 22 × 0.794.)
        let px = if bw < 140.0 { 14.0 } else { 22.0 * NOMINAL };
        for (id, label, icon) in [
            ("reset", if bw < 130.0 { "Reset" } else { "Reset Character" }, RESET_ICON),
            ("leave", "Leave", LEAVE_ICON),
            ("resume", "Resume", ESC_ICON),
        ] {
            let r = Rect::from_min_size(Pos2::new(x, y), Vec2::new(bw, bh));
            let hint = show_hints.then_some(icon);
            let off = id == "reset" && reset_off;
            if self.menu_button(ui, painter, r, id, label, hint, px, off, interactive, rects) {
                match id {
                    "reset" => asked.page = Some(MenuPage::ConfirmReset),
                    "leave" => asked.page = Some(MenuPage::ConfirmLeave),
                    _ => asked.close = true,
                }
            }
            x += bw + gap;
        }
    }

    /// ResetCharacter.lua / LeaveGame.lua: the question in Bold 28 over a
    /// 200 px band, then two 200 × 50 buttons 20 apart.
    #[allow(clippy::too_many_arguments)]
    fn menu_confirm(
        &mut self,
        ui: &mut egui::Ui,
        painter: &egui::Painter,
        inner: Rect,
        page: MenuPage,
        interactive: bool,
        asked: &mut Asked,
        rects: &mut HashMap<&'static str, Rect>,
    ) {
        let ctx = ui.ctx().clone();
        let (question, yes, no) = if page == MenuPage::ConfirmReset {
            ("Are you sure you want to reset your character?", "Reset", "Don't Reset")
        } else {
            ("Are you sure you want to leave the experience?", "Leave", "Don't Leave")
        };
        let band = Rect::from_min_size(inner.min + Vec2::new(0.0, 10.0), Vec2::new(inner.width(), 200.0));
        let galley = painter.layout(
            question.to_string(),
            font(&ctx, 28.0, Weight::Bold),
            Color32::WHITE,
            band.width() - 40.0,
        );
        painter.galley(band.center() - galley.size() / 2.0, galley, Color32::WHITE);
        let y = band.max.y;
        let x = inner.center().x - 210.0;
        let a = Rect::from_min_size(Pos2::new(x, y), Vec2::new(200.0, 50.0));
        let b = Rect::from_min_size(Pos2::new(x + 220.0, y), Vec2::new(200.0, 50.0));
        let px = 22.0 * NOMINAL;
        if self.menu_button(ui, painter, a, "confirm", yes, None, px, false, interactive, rects) {
            if page == MenuPage::ConfirmReset {
                asked.reset = true;
            } else {
                asked.leave = true;
            }
        }
        if self.menu_button(ui, painter, b, "cancel", no, None, px, false, interactive, rects) {
            let back = self
                .play
                .as_ref()
                .and_then(|s| s.game.menu.back)
                .unwrap_or_default();
            asked.page = Some(back);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn menu_page(
        &mut self,
        ui: &mut egui::Ui,
        painter: &egui::Painter,
        view: Rect,
        page: MenuPage,
        interactive: bool,
        asked: &mut Asked,
        rects: &mut HashMap<&'static str, Rect>,
    ) {
        let ctx = ui.ctx().clone();
        let tab = TABS.iter().position(|t| t.0 == page).unwrap_or(0);
        let scroll = self.play.as_ref().map(|s| s.game.menu.scroll[tab]).unwrap_or(0.0);
        let p = painter.with_clip_rect(view);
        // (5 px top padding: PageViewInnerFrame's UIPadding)
        let top = view.min + Vec2::new(0.0, 5.0 - scroll);
        let height = match page {
            MenuPage::People => self.menu_people(ui, &p, top, view.width(), interactive, asked),
            MenuPage::Settings => self.menu_settings(ui, &p, view, top, interactive, asked),
            MenuPage::Captures => {
                let c = Pos2::new(view.center().x, top.y + 120.0);
                rustudio_engine::ti::paint(&p, Rect::from_center_size(c, Vec2::splat(48.0)), "photo", white(0.5));
                p.text(
                    c + Vec2::new(0.0, 48.0),
                    egui::Align2::CENTER_CENTER,
                    "No captures yet",
                    font(&ctx, 18.0, Weight::Medium),
                    Color32::WHITE,
                );
                p.text(
                    c + Vec2::new(0.0, 76.0),
                    egui::Align2::CENTER_CENTER,
                    "Screenshots you take in this experience show up here.",
                    font(&ctx, 16.0 * NOMINAL, Weight::Regular),
                    white(0.7),
                );
                240.0
            }
            MenuPage::Report => self.menu_report(ui, &p, view, top, interactive, rects),
            MenuPage::Help => self.menu_help(&ctx, &p, view, top, rects),
            _ => 0.0,
        };
        // Wheel and touch-drag scroll the page view (PageView, a ScrollingFrame).
        if interactive {
            let over = ctx.input(|i| i.pointer.latest_pos()).is_some_and(|q| view.contains(q));
            let wheel: f32 = if over {
                ctx.input(|i| {
                    i.raw
                        .events
                        .iter()
                        .filter_map(|e| match e {
                            egui::Event::MouseWheel { unit, delta, .. } => Some(match unit {
                                egui::MouseWheelUnit::Line => delta.y * 40.0,
                                egui::MouseWheelUnit::Point => delta.y,
                                egui::MouseWheelUnit::Page => delta.y * view.height(),
                            }),
                            _ => None,
                        })
                        .sum()
                })
            } else {
                0.0
            };
            let drag_y = if page != MenuPage::Settings {
                let drag_resp = ui.interact(view, ui.id().with(("game_menu_scroll", tab)), Sense::drag());
                if drag_resp.dragged() { drag_resp.drag_delta().y } else { 0.0 }
            } else {
                0.0
            };
            let max = (height + 10.0 - view.height()).max(0.0);
            if let Some(s) = self.play.as_mut() {
                let v = &mut s.game.menu.scroll[tab];
                *v = (*v - wheel - drag_y).clamp(0.0, max);
            }
            if max > 0.0 {
                // DefaultScrollBarThickness 1.
                let frac = view.height() / (height + 10.0);
                let h = view.height() * frac;
                let y = view.min.y + (view.height() - h) * (scroll / max).clamp(0.0, 1.0);
                painter.rect_filled(
                    Rect::from_min_size(Pos2::new(view.max.x - 1.0, y), Vec2::new(1.0, h)),
                    0.0,
                    white(0.5),
                );
            }
        }
    }

    /// Players.lua: a 62 px row per player, 80 apart (Slate, 8 px corners),
    /// headshot 36 at 12,12, display name over @name from x = 60, plus an
    /// Examine button on the right to open the Avatar Inspect menu.
    fn menu_people(
        &self,
        ui: &mut egui::Ui,
        p: &egui::Painter,
        top: Pos2,
        w: f32,
        interactive: bool,
        asked: &mut Asked,
    ) -> f32 {
        let ctx = ui.ctx().clone();
        let players: Vec<(i64, String, String)> = self
            .play
            .as_ref()
            .and_then(|s| {
                let d = if s.showing == Side::Client { Some(&self.doc) } else { s.other_doc.as_ref() }?;
                let ps = d.find_child(d.dom.root_ref(), "Players")?;
                Some(
                    d.dom
                        .get_by_ref(ps)?
                        .children()
                        .iter()
                        .filter_map(|c| d.dom.get_by_ref(*c))
                        .filter(|i| i.class == "Player")
                        .map(|i| {
                            let uid = match i.properties.get(&rbx_dom_weak::ustr("UserId")) {
                                Some(Variant::Int64(n)) => *n,
                                Some(Variant::Int32(n)) => *n as i64,
                                _ => 0,
                            };
                            let display = match i.properties.get(&rbx_dom_weak::ustr("DisplayName")) {
                                Some(Variant::String(t)) if !t.is_empty() => t.clone(),
                                _ => i.name.clone(),
                            };
                            (uid, display, i.name.clone())
                        })
                        .collect(),
                )
            })
            .unwrap_or_default();
        let name_f = font(&ctx, 18.0, Weight::Medium);
        let user_f = font(&ctx, 14.0, Weight::Regular);
        let btn_f = font(&ctx, 14.0, Weight::Medium);
        let mut inspect_uid: Option<i64> = None;
        for (n, (uid, display, user)) in players.iter().enumerate() {
            let r = Rect::from_min_size(top + Vec2::new(0.0, 80.0 * n as f32), Vec2::new(w, 62.0));
            p.rect_filled(r, CornerRadius::same(RADIUS as u8), SLATE);
            let head = Rect::from_min_size(r.min + Vec2::new(12.0, 12.0), Vec2::splat(36.0));
            p.circle_filled(head.center(), 18.0, FLINT);
            p.text(
                head.center(),
                egui::Align2::CENTER_CENTER,
                display.chars().next().map(|c| c.to_uppercase().to_string()).unwrap_or_default(),
                font(&ctx, 18.0, Weight::Bold),
                Color32::WHITE,
            );
            p.text(
                Pos2::new(r.min.x + 60.0, r.center().y - 10.0),
                egui::Align2::LEFT_CENTER,
                display,
                name_f.clone(),
                Color32::WHITE,
            );
            p.text(
                Pos2::new(r.min.x + 60.0, r.center().y + 12.0),
                egui::Align2::LEFT_CENTER,
                format!("@{user}"),
                user_f.clone(),
                Color32::from_rgb(162, 162, 162),
            );
            if *uid != 0 && w >= 240.0 {
                let btn = Rect::from_min_size(
                    Pos2::new(r.max.x - 108.0, r.center().y - 16.0),
                    Vec2::new(96.0, 32.0),
                );
                let resp = if interactive {
                    Some(ui.interact(btn, egui::Id::new(("menu_people_inspect", n)), egui::Sense::click()))
                } else {
                    None
                };
                let hovered = resp.as_ref().is_some_and(|r| r.hovered());
                p.rect_filled(btn, CornerRadius::same(6), if hovered { white(0.22) } else { white(0.12) });
                p.text(btn.center(), egui::Align2::CENTER_CENTER, "Examine", btn_f.clone(), Color32::WHITE);
                if resp.is_some_and(|r| r.clicked()) {
                    inspect_uid = Some(*uid);
                }
            }
        }
        if let Some(uid) = inspect_uid {
            asked.inspect_user = Some(uid);
        }
        if players.is_empty() {
            p.text(
                top + Vec2::new(w / 2.0, 40.0),
                egui::Align2::CENTER_CENTER,
                "No one else is here",
                name_f,
                white(0.7),
            );
            return 80.0;
        }
        80.0 * players.len() as f32
    }

    /// GameSettings.lua rows (Utility AddNewRow, 50 tall): the label on the
    /// left 40%, the control on the right 60%.
    fn menu_settings(
        &mut self,
        ui: &mut egui::Ui,
        p: &egui::Painter,
        view: Rect,
        top: Pos2,
        interactive: bool,
        asked: &mut Asked,
    ) -> f32 {
        let ctx = ui.ctx().clone();
        // The client's values: from its Lua state when it runs on this
        // thread, else as the gameplay worker published them with the
        // frame (PlayView.settings); a change just asked for shows at once.
        let now = ctx.input(|i| i.time);
        let live = self
            .play_side_lua(Side::Client)
            .and_then(user_game_settings)
            .or_else(|| self.active_client_view()?.settings)
            .unwrap_or(MenuSettings {
                sensitivity: 0.52,
                volume: rustudio_engine::audio::master_volume() as f64,
                inverted: false,
            });
        let settings = match self.play.as_ref().and_then(|s| s.game.menu.shown) {
            Some((asked, until)) if now < until => asked,
            _ => live,
        };
        asked.settings = Some(settings);
        let MenuSettings { sensitivity: sens, volume: vol, inverted } = settings;
        let full = self.fullscreen;
        let label_f = font(&ctx, 16.0 * NOMINAL, Weight::Medium);
        let w = view.width();
        let row = |n: usize| Rect::from_min_size(top + Vec2::new(0.0, 50.0 * n as f32), Vec2::new(w, 50.0));
        let mut n = 0;
        let label = |p: &egui::Painter, n: usize, text: &str| {
            let r = row(n);
            p.text(
                Pos2::new(r.min.x + 10.0, r.center().y),
                egui::Align2::LEFT_CENTER,
                text,
                label_f.clone(),
                Color32::WHITE,
            );
            r
        };
        // Camera Sensitivity: 10 steps and the value box (60 wide, 20 apart).
        let r = label(p, n, "Camera Sensitivity");
        let step = sensitivity_to_step(sens);
        let slider = Rect::from_min_max(
            Pos2::new(r.max.x - 0.6 * w, r.min.y + 3.0),
            Pos2::new(r.max.x - 80.0, r.max.y - 3.0),
        );
        if let Some(x) = self.menu_slider(ui, p, slider, "sens", step, interactive) {
            asked.sensitivity = Some(x);
        }
        let tb = Rect::from_min_size(
            Pos2::new(slider.max.x + 10.0, r.center().y - 0.4 * 50.0),
            Vec2::new(60.0, 0.8 * 50.0),
        );
        p.rect_filled(tb, CornerRadius::same(RADIUS as u8), Color32::from_gray(51));
        p.text(
            tb.center(),
            egui::Align2::CENTER_CENTER,
            format!("{:.2}", sens),
            font(&ctx, 18.0 * NOMINAL, Weight::Regular),
            Color32::WHITE,
        );
        n += 1;
        // Volume: MasterVolume × 10 on 10 steps.
        let r = label(p, n, "Volume");
        let level = (vol * 10.0 + 0.5).floor().clamp(0.0, 10.0) as u32;
        let slider = Rect::from_min_max(Pos2::new(r.max.x - 0.6 * w, r.min.y), r.max);
        if let Some(x) = self.menu_slider(ui, p, slider, "vol", level, interactive) {
            asked.volume = Some(x);
        }
        n += 1;
        let r = label(p, n, "Camera Inverted");
        if let Some(i) = self.menu_selector(ui, p, r, w, "inv", &["Off", "On"], inverted as usize, interactive) {
            asked.inverted = Some(i == 1);
        }
        n += 1;
        let r = label(p, n, "Fullscreen");
        if let Some(i) = self.menu_selector(ui, p, r, w, "full", &["On", "Off"], if full { 0 } else { 1 }, interactive) {
            asked.fullscreen = Some(i == 0);
        }
        n += 1;
        50.0 * n as f32
    }

    /// Utility CreateNewSlider: Less / More arrows (32 wide) round `steps`
    /// bars 24 tall and 4 apart, IGM_Selected up to the value, Flint after;
    /// the end bars rounded. Returns a new value when clicked.
    fn menu_slider(
        &mut self,
        ui: &mut egui::Ui,
        p: &egui::Painter,
        r: Rect,
        id: &'static str,
        value: u32,
        interactive: bool,
    ) -> Option<u32> {
        const STEPS: u32 = 10;
        let ctx = ui.ctx().clone();
        let arrow_w = 32.0; // Theme.SelectorArrowButtonWidth
        let less = Rect::from_min_size(Pos2::new(r.min.x, r.min.y), Vec2::new(arrow_w, r.height()));
        let more = Rect::from_min_size(Pos2::new(r.max.x - arrow_w, r.min.y), Vec2::new(arrow_w, r.height()));
        let steps = Rect::from_center_size(r.center(), Vec2::new(r.width() - 100.0, r.height()));
        let mut out = None;
        for (ar, img, dir) in [(less, LESS, -1i32), (more, MORE, 1)] {
            let resp = ui.interact(ar, ui.id().with(("game_menu_slider", id, dir)), Sense::click());
            let c = if interactive && resp.hovered() { Color32::WHITE } else { ARROW };
            if let Some((tex, _)) = self.gui.texture(&ctx, &mut self.assets, None, img) {
                p.image(
                    tex,
                    Rect::from_center_size(ar.center(), Vec2::splat(30.0)),
                    Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                    c,
                );
            }
            if interactive && resp.clicked() {
                out = Some((value as i32 + dir).clamp(0, STEPS as i32) as u32);
            }
        }
        let sw = steps.width() / STEPS as f32;
        let resp = ui.interact(steps, ui.id().with(("game_menu_steps", id)), Sense::click_and_drag());
        if interactive && (resp.clicked() || resp.dragged()) {
            if let Some(q) = resp.interact_pointer_pos() {
                let i = ((q.x - steps.min.x) / sw).floor() as i32 + 1;
                out = Some(i.clamp(1, STEPS as i32) as u32);
            }
        }
        let shown = out.unwrap_or(value);
        for i in 1..=STEPS {
            let b = Rect::from_min_size(
                Pos2::new(steps.min.x + (i - 1) as f32 * sw + 2.0, steps.center().y - 12.0),
                Vec2::new(sw - 4.0, 24.0),
            );
            let c = if i <= shown { SELECTED } else { FLINT };
            let cr = match i {
                1 => CornerRadius { nw: RADIUS as u8, sw: RADIUS as u8, ne: 0, se: 0 },
                STEPS => CornerRadius { nw: 0, sw: 0, ne: RADIUS as u8, se: RADIUS as u8 },
                _ => CornerRadius::ZERO,
            };
            p.rect_filled(b, cr, c);
        }
        out
    }

    /// Utility CreateSelector: the value between Left / Right arrows (18 × 30,
    /// in 32-wide buttons); clicking cycles it.
    #[allow(clippy::too_many_arguments)]
    fn menu_selector(
        &mut self,
        ui: &mut egui::Ui,
        p: &egui::Painter,
        row: Rect,
        w: f32,
        id: &'static str,
        values: &[&str],
        index: usize,
        interactive: bool,
    ) -> Option<usize> {
        let ctx = ui.ctx().clone();
        let r = Rect::from_min_max(Pos2::new(row.max.x - 0.6 * w, row.min.y), row.max);
        let n = values.len();
        let mut out = None;
        let body = ui.interact(r, ui.id().with(("game_menu_sel", id)), Sense::click());
        for (dx, img, dir) in [(0.0, LEFT, n - 1), (r.width() - 32.0, RIGHT, 1)] {
            let ar = Rect::from_min_size(Pos2::new(r.min.x + dx, r.min.y), Vec2::new(32.0, r.height()));
            let resp = ui.interact(ar, ui.id().with(("game_menu_sel_arrow", id, dir)), Sense::click());
            let c = if interactive && resp.hovered() { Color32::WHITE } else { ARROW };
            if let Some((tex, _)) = self.gui.texture(&ctx, &mut self.assets, None, img) {
                p.image(
                    tex,
                    Rect::from_center_size(ar.center(), Vec2::new(18.0, 30.0)),
                    Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                    c,
                );
            }
            if interactive && resp.clicked() {
                out = Some((index + dir) % n);
            }
        }
        if out.is_none() && interactive && body.clicked() {
            out = Some((index + 1) % n);
        }
        p.text(
            r.center(),
            egui::Align2::CENTER_CENTER,
            values[out.unwrap_or(index).min(n - 1)],
            font(&ctx, 22.0 * NOMINAL, Weight::Regular),
            Color32::WHITE,
        );
        out
    }

    /// ReportAbuseMenuContainerPage: what to report, then Submit (a test
    /// session sends nothing).
    fn menu_report(
        &mut self,
        ui: &mut egui::Ui,
        p: &egui::Painter,
        view: Rect,
        top: Pos2,
        interactive: bool,
        rects: &mut HashMap<&'static str, Rect>,
    ) -> f32 {
        let ctx = ui.ctx().clone();
        let w = view.width();
        let label_f = font(&ctx, 16.0 * NOMINAL, Weight::Medium);
        let rows = [
            ("Game or Player?", "Experience"),
            ("Which Player?", "Choose One"),
            ("Type Of Abuse", "Choose One"),
            ("Short Description (Optional)", ""),
        ];
        for (n, (name, value)) in rows.iter().enumerate() {
            let r = Rect::from_min_size(top + Vec2::new(0.0, 50.0 * n as f32), Vec2::new(w, 50.0));
            p.text(
                Pos2::new(r.min.x + 10.0, r.center().y),
                egui::Align2::LEFT_CENTER,
                *name,
                label_f.clone(),
                Color32::WHITE,
            );
            // DropDownFrame: ControlInputBackground (Slate), Divider stroke.
            let d = Rect::from_min_size(
                Pos2::new(r.max.x - 0.6 * w, r.center().y - 20.0),
                Vec2::new(0.6 * w, 40.0),
            );
            p.rect_filled(d, CornerRadius::same(RADIUS as u8), SLATE);
            p.rect_stroke(
                d,
                CornerRadius::same(RADIUS as u8),
                Stroke::new(1.0, white(DIVIDER_A)),
                egui::StrokeKind::Inside,
            );
            let dim = n == 1;
            p.text(
                Pos2::new(d.min.x + 12.0, d.center().y),
                egui::Align2::LEFT_CENTER,
                *value,
                font(&ctx, 22.0 * NOMINAL, Weight::Regular),
                white(if dim { 0.5 } else { 1.0 }),
            );
            if n < 3 {
                rustudio_engine::ti::paint(
                    p,
                    Rect::from_center_size(Pos2::new(d.max.x - 20.0, d.center().y), Vec2::splat(18.0)),
                    "chevron-down",
                    white(0.7),
                );
            }
        }
        let y = top.y + 50.0 * rows.len() as f32 + 20.0;
        let r = Rect::from_min_size(Pos2::new(view.center().x - 100.0, y), Vec2::new(200.0, 48.0));
        self.menu_button(ui, p, r, "submit", "Submit", None, 22.0 * NOMINAL, false, interactive, rects);
        y + 48.0 - top.y
    }

    /// Help.lua: responsive touch controls cards on touch devices (`Zoom in/out`,
    /// `Rotate camera`, `Use tool`, `Move`, `Jump`, `Equip/Unequip Tools`), or
    /// keyboard action/key columns (1–3 columns depending on available width),
    /// with every icon and label strictly clipped inside its row and `view`.
    fn menu_help(
        &self,
        ctx: &egui::Context,
        p: &egui::Painter,
        view: Rect,
        top: Pos2,
        rects: &mut HashMap<&'static str, Rect>,
    ) -> f32 {
        let w = view.width().max(1.0);
        if rustudio_core::rustudio_settings::touch_device() {
            return self.menu_help_touch(ctx, p, view, top, w, rects);
        }
        let groups: [(&str, &[(&str, &str)]); 5] = [
            (
                "Character Movement",
                &[
                    ("Move Forward", "W/Up Arrow"),
                    ("Move Backward", "S/Down Arrow"),
                    ("Move Left", "A/Left Arrow"),
                    ("Move Right", "D/Right Arrow"),
                    ("Jump", "Space"),
                ],
            ),
            (
                "Accessories",
                &[
                    ("Equip Tools", "1,2,3..."),
                    ("Unequip Tools", "1,2,3..."),
                    ("Drop Tool", "Backspace"),
                    ("Use Tool", "Left Mouse Button"),
                ],
            ),
            (
                "Misc",
                &[
                    ("UI Selection Toggle", "\\"),
                    ("Screenshot", "Alt + 1"),
                    ("Record Video", "F12"),
                    ("Dev Console", "F9"),
                    ("Mouselock", "Shift"),
                    ("Graphics Level", "F10"),
                    ("Fullscreen", "F11"),
                    ("Perf. Stats", "Ctrl + Shift + F7"),
                ],
            ),
            (
                "Camera Movement",
                &[
                    ("Rotate", "Right Mouse Button"),
                    ("Zoom In/Out", "Mouse Wheel"),
                    ("Zoom In", "I"),
                    ("Zoom Out", "O"),
                ],
            ),
            ("Menu Items", &[("Roblox Menu", "Esc"), ("Backpack", "~"), ("Playerlist", "Tab"), ("Chat", "/")]),
        ];
        let cols: usize = if w >= 620.0 {
            3
        } else if w >= 380.0 {
            2
        } else {
            1
        };
        let gap = 10.0; // PC_TABLE_SPACING
        let col_w = ((w - gap * (cols.saturating_sub(1) as f32)) / cols as f32).max(120.0);
        let title_f = font(ctx, 14.0, Weight::Medium);
        let text_f = font(ctx, 14.0, Weight::Regular);
        let mut bottom: f32 = 0.0;
        let mut col_y = [0.0f32; 3];
        for (n, (title, rows)) in groups.iter().enumerate() {
            let col = if cols == 3 {
                n % 3
            } else {
                (0..cols)
                    .min_by(|&a, &b| col_y[a].partial_cmp(&col_y[b]).unwrap_or(std::cmp::Ordering::Equal))
                    .unwrap_or(0)
            };
            let y = if col_y[col] <= 0.0 {
                0.0
            } else if cols == 3 {
                col_y[col] + 50.0
            } else {
                col_y[col] + 20.0
            };
            let x = top.x + col as f32 * (col_w + gap);
            let hdr_clip = view.intersect(Rect::from_min_size(Pos2::new(x, top.y + y), Vec2::new(col_w, 30.0)));
            if hdr_clip.is_positive() {
                p.with_clip_rect(hdr_clip).text(
                    Pos2::new(x + 10.0, top.y + y + 15.0),
                    egui::Align2::LEFT_CENTER,
                    *title,
                    title_f.clone(),
                    Color32::WHITE,
                );
            }
            let mut ry = top.y + y + 30.0;
            for (action, keys) in rows.iter() {
                let r = Rect::from_min_size(Pos2::new(x, ry), Vec2::new(col_w, 42.0));
                if r.max.y >= view.min.y && r.min.y <= view.max.y {
                    p.rect_filled(r, CornerRadius::same(3), FLINT);
                    let mid = r.min.x + col_w * 0.5;
                    let left_clip = view.intersect(Rect::from_min_max(
                        Pos2::new(r.min.x + 8.0, r.min.y),
                        Pos2::new((mid - 6.0).max(r.min.x + 8.0), r.max.y),
                    ));
                    if left_clip.is_positive() {
                        p.with_clip_rect(left_clip).text(
                            Pos2::new(r.min.x + 10.0, r.center().y),
                            egui::Align2::LEFT_CENTER,
                            *action,
                            title_f.clone(),
                            Color32::WHITE,
                        );
                    }
                    let right_clip = view.intersect(Rect::from_min_max(
                        Pos2::new(mid - 4.0, r.min.y),
                        Pos2::new((r.max.x - 6.0).max(mid - 4.0), r.max.y),
                    ));
                    if right_clip.is_positive() {
                        p.with_clip_rect(right_clip).text(
                            Pos2::new(mid - 2.0, r.center().y),
                            egui::Align2::LEFT_CENTER,
                            *keys,
                            text_f.clone(),
                            Color32::WHITE,
                        );
                    }
                }
                ry += 44.0;
            }
            col_y[col] = ry - top.y;
            bottom = bottom.max(ry - top.y);
        }
        bottom
    }

    fn menu_help_touch(
        &self,
        ctx: &egui::Context,
        p: &egui::Painter,
        view: Rect,
        top: Pos2,
        w: f32,
        rects: &mut HashMap<&'static str, Rect>,
    ) -> f32 {
        const ITEMS: [(&str, &str, &str, &str); 6] = [
            ("help.zoom", "zoom-in", "Zoom in/out", "Pinch with two fingers"),
            ("help.rotate", "rotate", "Rotate camera", "Drag on screen"),
            ("help.tool", "hand-click", "Use tool", "Tap screen"),
            ("help.move", "arrows-move", "Move", "Drag thumbstick"),
            ("help.jump", "arrow-up", "Jump", "Tap jump button"),
            ("help.equip", "backpack", "Equip/Unequip Tools", "Tap hotbar slot"),
        ];
        let cols: usize = if w >= 420.0 { 2 } else { 1 };
        let gap = 10.0;
        let card_w = ((w - gap * (cols.saturating_sub(1) as f32)) / cols as f32).max(120.0);
        let card_h = 62.0;
        let title_f = font(ctx, 15.0, Weight::Medium);
        let sub_f = font(ctx, 12.5, Weight::Regular);
        let mut bottom: f32 = 0.0;

        for (i, (key, icon, title, desc)) in ITEMS.iter().enumerate() {
            let col = i % cols;
            let row = i / cols;
            let x = top.x + col as f32 * (card_w + gap);
            let y = top.y + 4.0 + row as f32 * (card_h + gap);
            let card = Rect::from_min_size(Pos2::new(x, y), Vec2::new(card_w, card_h));
            rects.insert(*key, card);
            let card_clip = view.intersect(card);
            if card_clip.is_positive() {
                let cp = p.with_clip_rect(card_clip);
                cp.rect_filled(card, CornerRadius::same(6), FLINT);
                let badge = Rect::from_min_size(
                    Pos2::new(card.min.x + 11.0, card.center().y - 19.0),
                    Vec2::splat(38.0),
                );
                cp.rect_filled(badge, CornerRadius::same(8), SLATE);
                rustudio_engine::ti::paint(
                    &cp,
                    Rect::from_center_size(badge.center(), Vec2::splat(22.0)),
                    icon,
                    Color32::WHITE,
                );
                let text_left = badge.max.x + 12.0;
                let text_clip = card_clip.intersect(Rect::from_min_max(
                    Pos2::new(text_left, card.min.y),
                    Pos2::new((card.max.x - 10.0).max(text_left), card.max.y),
                ));
                if text_clip.is_positive() {
                    let tp = p.with_clip_rect(text_clip);
                    tp.text(
                        Pos2::new(text_left, card.center().y - 9.0),
                        egui::Align2::LEFT_CENTER,
                        *title,
                        title_f.clone(),
                        Color32::WHITE,
                    );
                    tp.text(
                        Pos2::new(text_left, card.center().y + 10.0),
                        egui::Align2::LEFT_CENTER,
                        *desc,
                        sub_f.clone(),
                        white(SECONDARY_A),
                    );
                }
            }
            bottom = bottom.max(card.max.y - top.y + 4.0);
        }
        bottom
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open_menu_on_help(game: &mut Game) {
        game.start_play(RunMode::Play, &mut (), false, None);
        if let Some(s) = game.play.as_mut() {
            s.game.core_scripts_active = false;
            s.game.menu_open = true;
            s.game.menu.page = MenuPage::Help;
            s.game.menu.changed_at = Some(-10.0);
        }
    }

    #[test]
    fn help_tab_touch_layout_stays_within_bounds_and_scrolls_cleanly() {
        let _touch = rustudio_core::rustudio_settings::override_ui_mode_for_thread(Some(true), Some(true));
        let ctx = egui::Context::default();
        ctx.set_fonts(rustudio_engine::ti::build_font_definitions(&Default::default()));
        let mut game = Game::new(None);
        open_menu_on_help(&mut game);

        for (w, h) in [(390.0_f32, 720.0_f32), (720.0_f32, 340.0_f32)] {
            let rect = Rect::from_min_size(Pos2::ZERO, Vec2::new(w, h));
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(rect),
                    ..Default::default()
                },
                |ui| {
                    game.game_menu(ui, rect);
                },
            );
            out.textures_delta.clear();

            let rects = &game.play.as_ref().unwrap().game.menu.rects;
            let container = *rects.get("container").expect("container rect recorded");
            let page = *rects.get("page").expect("page rect recorded");
            assert!(
                container.min.x >= rect.min.x - 0.5
                    && container.max.x <= rect.max.x + 0.5
                    && container.min.y >= rect.min.y - 0.5
                    && container.max.y <= rect.max.y + 0.5,
                "menu container {container:?} must fit inside viewport {rect:?}"
            );

            let card_keys = [
                "help.zoom",
                "help.rotate",
                "help.tool",
                "help.move",
                "help.jump",
                "help.equip",
            ];
            let cards: Vec<(&str, Rect)> = card_keys
                .iter()
                .map(|k| (*k, *rects.get(k).unwrap_or_else(|| panic!("missing {k}"))))
                .collect();
            for (k, r) in &cards {
                assert!(
                    r.min.x >= page.min.x - 0.5 && r.max.x <= page.max.x + 0.5,
                    "touch help card {k} ({r:?}) must stay horizontally within page bounds ({page:?})"
                );
                assert!(r.width() >= 100.0 && r.height() >= 48.0, "card {k} too small: {r:?}");
            }
            for i in 0..cards.len() {
                for j in (i + 1)..cards.len() {
                    let inter = cards[i].1.intersect(cards[j].1);
                    assert!(
                        !inter.is_positive(),
                        "touch help cards {} and {} must not overlap ({:?} vs {:?})",
                        cards[i].0,
                        cards[j].0,
                        cards[i].1,
                        cards[j].1
                    );
                }
            }
        }

        // Scroll in compact landscape and verify cards shift upward while staying horizontally bounded.
        let rect = Rect::from_min_size(Pos2::ZERO, Vec2::new(720.0, 340.0));
        let y_before = game.play.as_ref().unwrap().game.menu.rects["help.zoom"].min.y;
        game.play.as_mut().unwrap().game.menu.scroll[4] = 40.0;
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(rect),
                ..Default::default()
            },
            |ui| {
                game.game_menu(ui, rect);
            },
        );
        out.textures_delta.clear();
        let rects = &game.play.as_ref().unwrap().game.menu.rects;
        let page = rects["page"];
        let zoom_after = rects["help.zoom"];
        assert!(
            (zoom_after.min.y - (y_before - 40.0)).abs() < 1.0,
            "scrolled Help card should move up by scroll offset ({y_before} -> {})",
            zoom_after.min.y
        );
        assert!(zoom_after.min.x >= page.min.x - 0.5 && zoom_after.max.x <= page.max.x + 0.5);
    }

    #[test]
    fn help_tab_keyboard_layout_fits_narrow_and_wide_viewports() {
        let _desktop = rustudio_core::rustudio_settings::override_ui_mode_for_thread(Some(false), Some(false));
        let ctx = egui::Context::default();
        ctx.set_fonts(rustudio_engine::ti::build_font_definitions(&Default::default()));
        let mut game = Game::new(None);
        open_menu_on_help(&mut game);

        for (w, h) in [(340.0_f32, 600.0_f32), (900.0_f32, 700.0_f32)] {
            let rect = Rect::from_min_size(Pos2::ZERO, Vec2::new(w, h));
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(rect),
                    ..Default::default()
                },
                |ui| {
                    game.game_menu(ui, rect);
                },
            );
            out.textures_delta.clear();
            let container = game.play.as_ref().unwrap().game.menu.rects["container"];
            assert!(
                container.min.x >= rect.min.x - 0.5
                    && container.max.x <= rect.max.x + 0.5
                    && container.min.y >= rect.min.y - 0.5
                    && container.max.y <= rect.max.y + 0.5,
                "keyboard Help container {container:?} must fit inside {rect:?}"
            );
        }
    }

    /// Esc, R, Enter with each SetCore ResetButtonCallback, as measured in
    /// Studio 0.751. With false, R does nothing. A BindableEvent fires and the
    /// character lives, and it fires with no character too. With true, the
    /// character dies.
    #[test]
    fn a_solo_reset_does_what_the_games_scripts_set() {
        let ctx = egui::Context::default();
        let mut game = Game::new(None);
        game.fixed_dt = Some(1.0 / 60.0);
        open_menu_on_help(&mut game);
        let spawned = (0..60).find(|_| {
            game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
            game.play_has_character()
        });
        assert!(spawned.is_some(), "no character");
        let reset = |game: &mut Game, code: &str| {
            assert_eq!(game.run_luau(Side::Client, code), None);
            let g = &mut game.play.as_mut().unwrap().game;
            g.menu_open = true;
            g.menu.page = MenuPage::People;
            g.menu.back = None;
            game.game_menu_keys(&[egui::Key::R]);
            let asked = game.play.as_ref().unwrap().game.menu.page == MenuPage::ConfirmReset;
            game.game_menu_keys(&[egui::Key::Enter]);
            for _ in 0..5 {
                game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
            }
            let fired = (0..9).find(|n| game.run_luau(Side::Client, &format!("assert(_G.resets == {n})")).is_none());
            (asked, fired, game.play_has_character())
        };
        let event = "_G.resets = 0
            _G.event = Instance.new('BindableEvent')
            _G.event.Event:Connect(function() _G.resets += 1 end)
            game.StarterGui:SetCore('ResetButtonCallback', _G.event)";
        let set = |value: &str| format!("game.StarterGui:SetCore('ResetButtonCallback', {value})");
        assert_eq!(reset(&mut game, event), (true, Some(1), true));
        assert_eq!(reset(&mut game, &set("false")), (false, Some(1), true));
        assert_eq!(reset(&mut game, &set("_G.event")), (true, Some(2), true));
        assert_eq!(reset(&mut game, &set("true")), (true, Some(2), false));

        let no_character = "local player = game.Players:GetPlayers()[1]
            player.Character:Destroy()
            player.Character = nil";
        assert_eq!(game.run_luau(Side::Server, no_character), None);
        for _ in 0..5 {
            game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
        }
        assert_eq!(game.run_luau(Side::Client, "assert(not game.Players.LocalPlayer.Character)"), None);
        assert!(game.play.as_ref().unwrap().character.is_none());
        assert_eq!(reset(&mut game, &set("_G.event")), (true, Some(3), false));
    }

    #[test]
    fn enter_confirms_reset_and_leave_in_native_game_menu() {
        let mut game = Game::new(None);
        open_menu_on_help(&mut game);
        {
            let g = &mut game.play.as_mut().unwrap().game;
            g.menu.page = MenuPage::People;
            g.menu.back = None;
        }
        assert!(game.game_menu_keys(&[egui::Key::R]));
        assert_eq!(game.play.as_ref().unwrap().game.menu.page, MenuPage::ConfirmReset);
        assert!(game.game_menu_keys(&[egui::Key::Enter]));
        {
            let g = &game.play.as_ref().unwrap().game;
            assert!(!g.menu_open, "Enter on ConfirmReset should close menu");
            assert!(g.reset_request, "Enter on ConfirmReset should request character reset");
        }

        {
            let g = &mut game.play.as_mut().unwrap().game;
            g.menu_open = true;
            g.menu.page = MenuPage::People;
            g.menu.back = None;
            g.reset_request = false;
            g.leave_request = false;
        }
        assert!(game.game_menu_keys(&[egui::Key::L]));
        assert_eq!(game.play.as_ref().unwrap().game.menu.page, MenuPage::ConfirmLeave);
        assert!(game.game_menu_keys(&[egui::Key::Enter]));
        {
            let g = &game.play.as_ref().unwrap().game;
            assert!(!g.menu_open, "Enter on ConfirmLeave should close menu");
            assert!(g.leave_request, "Enter on ConfirmLeave should request leave");
        }
    }
}
