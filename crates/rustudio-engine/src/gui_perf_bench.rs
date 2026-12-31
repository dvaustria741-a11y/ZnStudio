//! Deterministic headless micro-benchmarks for the UI stack (parenting/styling,
//! long `ScrollingFrame` scrolling, dense hover/input, cold layout+draw, and
//! cache-vs-cold parity verification).
//!
//! Run with:
//! ```sh
//! cargo test --release -p rustudio-engine --lib gui_perf_bench -- --ignored --nocapture
//! ```


use egui::{Pos2, Rect};
use rbx_dom_weak::types::{Color3, Enum, Ref, Tags, UDim, UDim2, Variant, Vector2};
use rbx_dom_weak::{ustr, InstanceBuilder};
use rustudio_core::assets::AssetStore;
use rustudio_core::doc::Document;
use rustudio_core::time::Instant;
use rustudio_render::camera::Camera;
use rustudio_render::snapshot::{SnapshotReceiver, SnapshotSource};

use crate::gui::{self, DrawIn, Gui, GuiEvent, GuiLayoutMap, Roots};
use crate::runtime::domains::gui_input;
use crate::runtime::{RunMode, Runtime, Side, World};

/// Creates a Client play `Runtime` with `Players.LocalPlayer.PlayerGui` ready.
fn client_runtime() -> (Runtime, Ref) {
    let mut doc = Document::new_place();
    let root = doc.dom.root_ref();
    let players = doc
        .find_child(root, "Players")
        .unwrap_or_else(|| doc.insert(root, InstanceBuilder::new("Players").with_name("Players")));
    let lp = doc.insert(players, InstanceBuilder::new("Player").with_name("BenchPlayer"));
    let pg = doc.insert(lp, InstanceBuilder::new("PlayerGui").with_name("PlayerGui"));
    doc.set_prop_live(players, ustr("LocalPlayer"), Variant::Ref(lp));
    let mut world = World::new(doc, RunMode::Play);
    world.side = Side::Client;
    world.input.view_size = [1280.0, 720.0];
    let rt = Runtime::new().expect("runtime");
    rt.enter(world);
    rt.bind_globals().expect("bind globals");
    (rt, pg)
}

/// Creates a standalone `Document` with `Players.LocalPlayer.PlayerGui` ready.
fn play_doc_with_player_gui() -> (Document, Ref) {
    let mut doc = Document::new_place();
    let root = doc.dom.root_ref();
    let players = doc
        .find_child(root, "Players")
        .unwrap_or_else(|| doc.insert(root, InstanceBuilder::new("Players").with_name("Players")));
    let lp = doc.insert(players, InstanceBuilder::new("Player").with_name("BenchPlayer"));
    let pg = doc.insert(lp, InstanceBuilder::new("PlayerGui").with_name("PlayerGui"));
    doc.set_prop_live(players, ustr("LocalPlayer"), Variant::Ref(lp));
    (doc, pg)
}

fn draw_frame(
    ctx: &egui::Context,
    gui: &mut Gui,
    doc: &mut Document,
    cam: &Camera,
    store: &mut AssetStore,
    rect: Rect,
    pointer: Option<Pos2>,
    run_input: bool,
) {
    gui.sync_roots(doc);
    let mut raw = egui::RawInput::default();
    raw.screen_rect = Some(rect);
    if let Some(p) = pointer {
        raw.events.push(egui::Event::PointerMoved(p));
    }
    let mut out = ctx.run_ui(raw, |ui| {
        let resp = ui.allocate_rect(rect, egui::Sense::hover());
        let painter = ui.painter_at(rect);
        gui.draw(
            ui.ctx(),
            &painter,
            DrawIn {
                render_state: None,
                doc,
                cam,
                rect,
                store,
                doc_dir: None,
                playing: true,
                fixed_step: true,
                roots: Roots::View,
            },
        );
        if run_input {
            let _ = gui.input(ui.ctx(), &resp, rect);
        }
    });
    out.textures_delta.clear();
}

/// Populates a `ScrollingFrame` with `row_count` rich UI rows (strokes, shadows,
/// corners, long text descriptions, buttons, and periodic `CanvasGroup`s).
fn build_scroll_scene(doc: &mut Document, pg: Ref, row_count: usize, with_canvas_groups: bool) -> (Ref, Ref, Vec<Ref>) {
    let sg = doc.insert(pg, InstanceBuilder::new("ScreenGui").with_name("ShopGui"));
    let sf = doc.insert(
        sg,
        InstanceBuilder::new("ScrollingFrame")
            .with_name("ItemList")
            .with_property("Position", Variant::UDim2(UDim2::new(UDim::new(0.0, 40), UDim::new(0.0, 60))))
            .with_property("Size", Variant::UDim2(UDim2::new(UDim::new(0.0, 600), UDim::new(0.0, 500))))
            .with_property("CanvasSize", Variant::UDim2(UDim2::new(UDim::new(0.0, 0), UDim::new(0.0, 0))))
            .with_property("AutomaticCanvasSize", Variant::Enum(Enum::from_u32(2))) // Y
            .with_property("ScrollBarThickness", Variant::Int32(8))
            .with_property("TopImage", Variant::String(String::new()))
            .with_property("MidImage", Variant::String(String::new()))
            .with_property("BottomImage", Variant::String(String::new()))
            .with_property("BackgroundColor3", Variant::Color3(Color3::new(0.12, 0.13, 0.16))),
    );
    doc.insert(
        sf,
        InstanceBuilder::new("UIListLayout")
            .with_property("Padding", Variant::UDim(UDim::new(0.0, 6)))
            .with_property("SortOrder", Variant::Enum(Enum::from_u32(2))),
    );
    doc.insert(
        sf,
        InstanceBuilder::new("UIPadding")
            .with_property("PaddingTop", Variant::UDim(UDim::new(0.0, 8)))
            .with_property("PaddingBottom", Variant::UDim(UDim::new(0.0, 8)))
            .with_property("PaddingLeft", Variant::UDim(UDim::new(0.0, 8)))
            .with_property("PaddingRight", Variant::UDim(UDim::new(0.0, 8))),
    );

    let long_desc = "A finely crafted item description that exceeds 256 bytes so it exercises the long-text layout path in shop cards and settings help panels. Repeated clause for length: crafted with precision, balanced stats, rarity tier legendary, equipped on activation with full visual polish and layout fidelity.";
    let mut rows = Vec::with_capacity(row_count);
    for i in 0..row_count {
        let use_cg = with_canvas_groups && i % 25 == 0;
        let row_cls = if use_cg { "CanvasGroup" } else { "Frame" };
        let mut rb = InstanceBuilder::new(row_cls)
            .with_name(format!("Row{i:04}"))
            .with_property("LayoutOrder", Variant::Int32(i as i32))
            .with_property("Size", Variant::UDim2(UDim2::new(UDim::new(1.0, 0), UDim::new(0.0, 48))))
            .with_property("BackgroundColor3", Variant::Color3(Color3::new(0.18, 0.20, 0.24)));
        if use_cg {
            rb = rb.with_property("GroupTransparency", Variant::Float32(0.05));
        }
        let row = doc.insert(sf, rb);
        doc.insert(row, InstanceBuilder::new("UICorner").with_property("CornerRadius", Variant::UDim(UDim::new(0.0, 6))));
        doc.insert(
            row,
            InstanceBuilder::new("UIStroke")
                .with_property("Thickness", Variant::Float32(1.5))
                .with_property("Color", Variant::Color3(Color3::new(0.32, 0.35, 0.42))),
        );
        if i % 4 == 0 {
            doc.insert(
                row,
                InstanceBuilder::new("UIShadow")
                    .with_property("Enabled", Variant::Bool(true))
                    .with_property("BlurRadius", Variant::UDim(UDim::new(0.0, 6)))
                    .with_property("Transparency", Variant::Float32(0.65))
                    .with_property("Offset", Variant::UDim2(UDim2::new(UDim::new(0.0, 0), UDim::new(0.0, 2)))),
            );
        }
        doc.insert(
            row,
            InstanceBuilder::new("ImageLabel")
                .with_name("Icon")
                .with_property("Position", Variant::UDim2(UDim2::new(UDim::new(0.0, 8), UDim::new(0.0, 8))))
                .with_property("Size", Variant::UDim2(UDim2::new(UDim::new(0.0, 32), UDim::new(0.0, 32))))
                .with_property("BackgroundColor3", Variant::Color3(Color3::new(0.25, 0.45, 0.8))),
        );
        doc.insert(
            row,
            InstanceBuilder::new("TextLabel")
                .with_name("Title")
                .with_property("Position", Variant::UDim2(UDim2::new(UDim::new(0.0, 48), UDim::new(0.0, 4))))
                .with_property("Size", Variant::UDim2(UDim2::new(UDim::new(0.55, 0), UDim::new(0.0, 20))))
                .with_property("BackgroundTransparency", Variant::Float32(1.0))
                .with_property("Text", Variant::String(format!("Shop Item #{i}")))
                .with_property("TextSize", Variant::Float32(15.0))
                .with_property("TextColor3", Variant::Color3(Color3::new(0.95, 0.95, 0.98))),
        );
        let desc_text = if i % 5 == 0 {
            long_desc.to_string()
        } else {
            format!("Tier {} upgrade — +{}% speed", i % 5 + 1, (i % 10) * 5 + 5)
        };
        doc.insert(
            row,
            InstanceBuilder::new("TextLabel")
                .with_name("Desc")
                .with_property("Position", Variant::UDim2(UDim2::new(UDim::new(0.0, 48), UDim::new(0.0, 24))))
                .with_property("Size", Variant::UDim2(UDim2::new(UDim::new(0.60, 0), UDim::new(0.0, 20))))
                .with_property("BackgroundTransparency", Variant::Float32(1.0))
                .with_property("Text", Variant::String(desc_text))
                .with_property("TextSize", Variant::Float32(12.0))
                .with_property("TextTruncate", Variant::Enum(Enum::from_u32(1)))
                .with_property("TextColor3", Variant::Color3(Color3::new(0.7, 0.74, 0.8))),
        );
        doc.insert(
            row,
            InstanceBuilder::new("TextButton")
                .with_name("BuyBtn")
                .with_property("Position", Variant::UDim2(UDim2::new(UDim::new(1.0, -92), UDim::new(0.0, 8))))
                .with_property("Size", Variant::UDim2(UDim2::new(UDim::new(0.0, 84), UDim::new(0.0, 32))))
                .with_property("BackgroundColor3", Variant::Color3(Color3::new(0.18, 0.62, 0.34)))
                .with_property("AutoButtonColor", Variant::Bool(true))
                .with_property("Text", Variant::String(format!("{}G", (i + 1) * 10)))
                .with_property("TextSize", Variant::Float32(14.0))
                .with_property("TextColor3", Variant::Color3(Color3::new(1.0, 1.0, 1.0))),
        );
        rows.push(row);
    }
    (sg, sf, rows)
}

#[test]
#[ignore]
fn bench_parenting_1000_styled_rows() {
    let (rt, _pg) = client_runtime();
    // Set up ScreenGui + ScrollingFrame + StyleSheet (15 rules including :hover) + StyleLink.
    let setup = r#"
        local lp = game:GetService("Players").LocalPlayer
        local pg = lp:WaitForChild("PlayerGui")
        local sg = Instance.new("ScreenGui")
        sg.Name = "StyledListGui"
        sg.Parent = pg

        local sheet = Instance.new("StyleSheet")
        sheet.Name = "ShopSheet"
        sheet.Parent = sg
        local selectors = {
            { ".Card", "BackgroundColor3", Color3.fromRGB(36, 40, 52) },
            { ".Card:hover", "BackgroundColor3", Color3.fromRGB(54, 60, 78) },
            { ".Card > TextLabel", "TextColor3", Color3.fromRGB(235, 240, 250) },
            { ".Card > #Title", "TextSize", 16 },
            { ".Card > #Desc", "TextSize", 12 },
            { ".Card::UICorner", "CornerRadius", UDim.new(0, 8) },
            { ".Card::UIStroke", "Thickness", 1.5 },
            { ".Card > ImageLabel", "BackgroundTransparency", 0.2 },
            { ".Featured", "BackgroundColor3", Color3.fromRGB(60, 48, 28) },
            { ".Featured > #Title", "TextColor3", Color3.fromRGB(255, 220, 120) },
            { "TextButton", "TextSize", 14 },
            { "TextButton:hover", "BackgroundColor3", Color3.fromRGB(70, 175, 100) },
            { "TextButton:press", "BackgroundColor3", Color3.fromRGB(45, 130, 70) },
            { "Frame", "BorderSizePixel", 0 },
            { "ScrollingFrame", "ScrollBarThickness", 8 },
        }
        for i, spec in selectors do
            local rule = Instance.new("StyleRule")
            rule.Name = "R" .. i
            rule.Selector = spec[1]
            rule.Priority = i
            rule:SetProperty(spec[2], spec[3])
            rule.Parent = sheet
        end
        local link = Instance.new("StyleLink")
        link.StyleSheet = sheet
        link.Parent = sg

        local sf = Instance.new("ScrollingFrame")
        sf.Name = "List"
        sf.Size = UDim2.fromOffset(600, 500)
        sf.Parent = sg
        local lay = Instance.new("UIListLayout")
        lay.Padding = UDim.new(0, 4)
        lay.Parent = sf

        _G.__bench_sf = sf
        _G.__bench_sg = sg
        _G.__bench_sheet = sheet
    "#;
    rt.lua.load(setup).exec().expect("setup");
    gui_input::restyle(&rt.lua);

    // Prime SnapshotSource + mirror Document so subsequent captures are Deltas.
    let cam = Camera::default();
    let mut snap_src = SnapshotSource::default();
    let mut snap_rx = SnapshotReceiver::default();
    let mut mirror = Document::empty();
    {
        let mut w = rt.world_mut().expect("world");
        let s = snap_src.capture(w.dm(), &cam);
        let _ = s.apply(&mut snap_rx, &mut mirror, &mut Camera::default()).expect("initial apply");
    }

    let mount_lua = r#"
        local sf = _G.__bench_sf
        for i = 1, 1000 do
            local card = Instance.new("Frame")
            card.Name = "Card" .. i
            card.LayoutOrder = i
            card.Size = UDim2.new(1, 0, 0, 48)
            card:AddTag("Card")
            if i % 10 == 0 then card:AddTag("Featured") end

            local c = Instance.new("UICorner")
            c.CornerRadius = UDim.new(0, 6)
            c.Parent = card
            local st = Instance.new("UIStroke")
            st.Thickness = 1
            st.Parent = card
            local img = Instance.new("ImageLabel")
            img.Name = "Icon"
            img.Size = UDim2.fromOffset(32, 32)
            img.Parent = card
            local t1 = Instance.new("TextLabel")
            t1.Name = "Title"
            t1.Text = "Row " .. i
            t1.Size = UDim2.fromOffset(200, 20)
            t1.Parent = card
            local t2 = Instance.new("TextLabel")
            t2.Name = "Desc"
            t2.Text = "Description for item " .. i
            t2.Size = UDim2.fromOffset(260, 18)
            t2.Parent = card

            card.Parent = sf
        end
    "#;

    let t_total = Instant::now();
    let t0 = Instant::now();
    rt.lua.load(mount_lua).exec().expect("mount 1000 rows");
    let parent_ms = t0.elapsed().as_secs_f64() * 1e3;

    let t1 = Instant::now();
    gui_input::restyle(&rt.lua);
    gui_input::flush_style_signals(&rt.lua);
    let restyle_ms = t1.elapsed().as_secs_f64() * 1e3;

    let t2 = Instant::now();
    {
        let mut w = rt.world_mut().expect("world");
        let delta = snap_src.capture(w.dm(), &cam);
        let mut cam_m = Camera::default();
        let _ = delta.apply(&mut snap_rx, &mut mirror, &mut cam_m).expect("delta apply");
    }
    let snapshot_ms = t2.elapsed().as_secs_f64() * 1e3;

    // Destroy & repeat open/close (unparenting/destroying 1000 rows + restyle + snapshot).
    let t3 = Instant::now();
    rt.lua
        .load(
            r#"
            local sf = _G.__bench_sf
            for _, ch in sf:GetChildren() do
                if ch:IsA("GuiObject") then ch:Destroy() end
            end
            "#,
        )
        .exec()
        .expect("destroy 1000 rows");
    let destroy_lua_ms = t3.elapsed().as_secs_f64() * 1e3;
    let t3b = Instant::now();
    gui_input::restyle(&rt.lua);
    gui_input::flush_style_signals(&rt.lua);
    let destroy_restyle_ms = t3b.elapsed().as_secs_f64() * 1e3;
    let t3c = Instant::now();
    {
        let mut w = rt.world_mut().expect("world");
        let delta = snap_src.capture(w.dm(), &cam);
        let mut cam_m = Camera::default();
        let _ = delta.apply(&mut snap_rx, &mut mirror, &mut cam_m).expect("destroy delta apply");
    }
    let destroy_snap_ms = t3c.elapsed().as_secs_f64() * 1e3;
    let destroy_ms = t3.elapsed().as_secs_f64() * 1e3;
    let total_ms = t_total.elapsed().as_secs_f64() * 1e3;

    eprintln!(
        "[bench] bench_parenting_1000_styled_rows: parent={parent_ms:.2}ms restyle={restyle_ms:.2}ms snapshot={snapshot_ms:.2}ms destroy+restyle+snap={destroy_ms:.2}ms (lua={destroy_lua_ms:.2}ms restyle={destroy_restyle_ms:.2}ms snap={destroy_snap_ms:.2}ms) total={total_ms:.2}ms"
    );
    if std::env::var_os("RUSTUDIO_BENCH_BREAKDOWN").is_some() {
        let mut totals = rustudio_core::bench::totals();
        totals.sort_by(|a, b| b.1.total_cmp(&a.1));
        for (name, ms) in totals.into_iter().take(20) {
            eprintln!("  [section] {name}: {ms:.2}ms");
        }
    }
}

#[test]
#[ignore]
fn bench_scroll_500_rows_60_frames() {
    let (mut doc, pg) = play_doc_with_player_gui();
    let (_sg, sf, _rows) = build_scroll_scene(&mut doc, pg, 500, true);
    let ctx = egui::Context::default();
    let mut gui = Gui::default();
    let cam = Camera::default();
    let mut store = AssetStore::default();
    let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(1280.0, 720.0));

    // Warmup 2 frames so initial caches & text galleys are populated.
    draw_frame(&ctx, &mut gui, &mut doc, &cam, &mut store, rect, None, false);
    draw_frame(&ctx, &mut gui, &mut doc, &cam, &mut store, rect, None, false);

    let frames = 60usize;
    let mut layout_clones = 0usize;
    let t0 = Instant::now();
    for f in 0..frames {
        let y = (f as f32 + 1.0) * 12.0;
        doc.set_prop_live(sf, ustr("CanvasPosition"), Variant::Vector2(Vector2::new(0.0, y)));
        draw_frame(&ctx, &mut gui, &mut doc, &cam, &mut store, rect, None, false);
        if gui.take_layout_change() {
            let _cloned = gui.layout.clone();
            layout_clones += 1;
        }
    }
    let total_ms = t0.elapsed().as_secs_f64() * 1e3;
    let us_per_frame = (total_ms * 1e3) / frames as f64;
    eprintln!(
        "[bench] bench_scroll_500_rows_60_frames: total={total_ms:.2}ms avg={us_per_frame:.1}us/frame layout_clones={layout_clones} drawn_shapes={}",
        gui.drawn
    );
}

#[test]
#[ignore]
fn bench_hover_sweep_200_styled_buttons() {
    let (rt, _pg) = client_runtime();
    let setup = r#"
        local lp = game:GetService("Players").LocalPlayer
        local pg = lp:WaitForChild("PlayerGui")

        -- ScreenGui 1: 200 styled buttons in a grid + non-reactive overlay wrappers
        local story = Instance.new("ScreenGui")
        story.Name = "StoryGui"
        story.Parent = pg
        local sheet = Instance.new("StyleSheet")
        sheet.Parent = story
        local r1 = Instance.new("StyleRule")
        r1.Selector = ".Btn"
        r1:SetProperty("BackgroundColor3", Color3.fromRGB(48, 52, 64))
        r1.Parent = sheet
        local r2 = Instance.new("StyleRule")
        r2.Selector = ".Btn:hover"
        r2:SetProperty("BackgroundColor3", Color3.fromRGB(90, 120, 210))
        r2.Parent = sheet
        local link = Instance.new("StyleLink")
        link.StyleSheet = sheet
        link.Parent = story

        local grid_holder = Instance.new("Frame")
        grid_holder.Name = "GridHolder"
        grid_holder.Position = UDim2.fromOffset(20, 60)
        grid_holder.Size = UDim2.fromOffset(800, 600)
        grid_holder.BackgroundTransparency = 1
        grid_holder.Parent = story
        local grid = Instance.new("UIGridLayout")
        grid.CellSize = UDim2.fromOffset(72, 26)
        grid.CellPadding = UDim2.fromOffset(6, 4)
        grid.Parent = grid_holder

        local listen_hits = 0
        for i = 1, 200 do
            local wrap = Instance.new("Frame")
            wrap.Name = "Wrap" .. i
            wrap.BackgroundTransparency = 1
            wrap.Parent = grid_holder
            local btn = Instance.new("TextButton")
            btn.Name = "Btn" .. i
            btn.Size = UDim2.fromScale(1, 1)
            btn.Text = "B" .. i
            btn.AutoButtonColor = false
            btn:AddTag("Btn")
            btn.Parent = wrap
            if i % 10 == 0 then
                btn.MouseEnter:Connect(function() listen_hits += 1 end)
            end
        end

        -- Non-reactive plain frames on the right side (no hover visual, no :hover rule)
        local plain = Instance.new("Frame")
        plain.Name = "PlainPanel"
        plain.Position = UDim2.fromOffset(840, 60)
        plain.Size = UDim2.fromOffset(400, 600)
        plain.BackgroundColor3 = Color3.fromRGB(28, 30, 36)
        plain.Parent = story
        for i = 1, 100 do
            local f = Instance.new("Frame")
            f.Name = "Plain" .. i
            f.Position = UDim2.fromOffset(8 + ((i - 1) % 4) * 96, 8 + math.floor((i - 1) / 4) * 22)
            f.Size = UDim2.fromOffset(90, 18)
            f.BackgroundColor3 = Color3.fromRGB(40, 44, 52)
            f.Parent = plain
            local lbl = Instance.new("TextLabel")
            lbl.Name = "L"
            lbl.Size = UDim2.fromScale(1, 1)
            lbl.BackgroundTransparency = 1
            lbl.Text = "P" .. i
            lbl.Parent = f
        end

        -- ScreenGui 2: 300 unrelated static HUD nodes
        local hud = Instance.new("ScreenGui")
        hud.Name = "StaticHudGui"
        hud.Parent = pg
        for i = 1, 150 do
            local f = Instance.new("Frame")
            f.Name = "Hud" .. i
            f.Position = UDim2.fromOffset((i % 15) * 80, 670 + math.floor(i / 15) * 4)
            f.Size = UDim2.fromOffset(70, 16)
            f.BackgroundColor3 = Color3.fromRGB(30, 34, 42)
            f.Parent = hud
            local t = Instance.new("TextLabel")
            t.Size = UDim2.fromScale(1, 1)
            t.Text = "H" .. i
            t.Parent = f
        end
    "#;
    rt.lua.load(setup).exec().expect("hover setup");
    gui_input::restyle(&rt.lua);
    gui_input::flush_style_signals(&rt.lua);

    let ctx = egui::Context::default();
    let mut gui = Gui::default();
    let cam = Camera::default();
    let mut store = AssetStore::default();
    let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(1280.0, 720.0));

    // Warmup 2 frames.
    for _ in 0..2 {
        let mut w = rt.world_mut().expect("world");
        draw_frame(&ctx, &mut gui, w.dm(), &cam, &mut store, rect, Some(Pos2::new(5.0, 5.0)), true);
        gui.events.clear();
    }

    // Build 60 sweep points: 30 across styled buttons, 30 across non-reactive plain frames.
    let mut points = Vec::with_capacity(60);
    for i in 0..30 {
        let col = (i % 10) as f32;
        let row = (i / 10) as f32;
        points.push(Pos2::new(20.0 + col * 78.0 + 36.0, 60.0 + row * 30.0 + 13.0));
    }
    for i in 0..30 {
        let col = (i % 4) as f32;
        let row = (i / 4) as f32;
        points.push(Pos2::new(848.0 + col * 96.0 + 45.0, 68.0 + row * 22.0 + 9.0));
    }

    let t0 = Instant::now();
    let mut plain_us = 0.0f64;
    let mut styled_us = 0.0f64;
    for (idx, p) in points.iter().enumerate() {
        let tf = Instant::now();
        {
            let mut w = rt.world_mut().expect("world");
            draw_frame(&ctx, &mut gui, w.dm(), &cam, &mut store, rect, Some(*p), true);
        }
        let events = std::mem::take(&mut gui.events);
        for ev in events {
            match ev {
                GuiEvent::GuiStateChanged(r) => {
                    gui_input::check_gui_state(&rt.lua, r);
                }
                GuiEvent::Fire(r, name, _args) => {
                    if let Some(mut w) = rt.world_mut() {
                        if w.listening.contains(&r) {
                            w.fire(r, name, vec![]);
                        }
                    }
                }
                _ => {}
            }
        }
        gui_input::restyle(&rt.lua);
        gui_input::flush_style_signals(&rt.lua);
        let dt_us = tf.elapsed().as_secs_f64() * 1e6;
        if idx < 30 {
            styled_us += dt_us;
        } else {
            plain_us += dt_us;
        }
    }
    let total_ms = t0.elapsed().as_secs_f64() * 1e3;
    eprintln!(
        "[bench] bench_hover_sweep_200_styled_buttons: total={total_ms:.2}ms styled_avg={:.1}us/frame plain_avg={:.1}us/frame",
        styled_us / 30.0,
        plain_us / 30.0
    );
}

#[test]
#[ignore]
fn bench_cold_layout_and_draw_1000_nodes() {
    let (mut doc, pg) = play_doc_with_player_gui();
    let (_sg, _sf, _rows) = build_scroll_scene(&mut doc, pg, 200, false);

    // Unclipped HUD with AutomaticSize, TextScaled, RichText, UIStroke, UIShadow.
    let hud = doc.insert(pg, InstanceBuilder::new("ScreenGui").with_name("HudGui"));
    for i in 0..50 {
        let card = doc.insert(
            hud,
            InstanceBuilder::new("Frame")
                .with_name(format!("HudCard{i}"))
                .with_property("Position", Variant::UDim2(UDim2::new(UDim::new(0.0, 680 + (i % 5) * 110), UDim::new(0.0, 60 + (i / 5) * 58))))
                .with_property("Size", Variant::UDim2(UDim2::new(UDim::new(0.0, 100), UDim::new(0.0, 48))))
                .with_property("AutomaticSize", Variant::Enum(Enum::from_u32(2)))
                .with_property("BackgroundColor3", Variant::Color3(Color3::new(0.16, 0.18, 0.22))),
        );
        doc.insert(card, InstanceBuilder::new("UIStroke").with_property("Thickness", Variant::Float32(1.0)));
        if i % 3 == 0 {
            doc.insert(
                card,
                InstanceBuilder::new("UIShadow")
                    .with_property("Enabled", Variant::Bool(true))
                    .with_property("BlurRadius", Variant::UDim(UDim::new(0.0, 4)))
                    .with_property("Transparency", Variant::Float32(0.5)),
            );
        }
        doc.insert(
            card,
            InstanceBuilder::new("TextLabel")
                .with_name("Lbl")
                .with_property("Size", Variant::UDim2(UDim2::new(UDim::new(1.0, 0), UDim::new(0.0, 24))))
                .with_property("RichText", Variant::Bool(i % 2 == 0))
                .with_property("TextScaled", Variant::Bool(i % 4 == 0))
                .with_property(
                    "Text",
                    Variant::String(if i % 2 == 0 {
                        format!("<b>HUD</b> <font color=\"#80c0ff\">#{i}</font>")
                    } else {
                        format!("Stat #{i}")
                    }),
                )
                .with_property("TextSize", Variant::Float32(14.0)),
        );
    }

    let ctx = egui::Context::default();
    let cam = Camera::default();
    let mut store = AssetStore::default();
    let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(1280.0, 720.0));

    // Prime fonts once so we measure layout+draw rather than one-time font boot.
    let mut warm = Gui::default();
    draw_frame(&ctx, &mut warm, &mut doc, &cam, &mut store, rect, None, false);

    let before_sections: rustc_hash::FxHashMap<&'static str, f64> =
        rustudio_core::bench::totals().into_iter().collect();
    let runs = 5usize;
    let t0 = Instant::now();
    let mut last_boxes = 0usize;
    for _ in 0..runs {
        let mut cold = Gui::default();
        draw_frame(&ctx, &mut cold, &mut doc, &cam, &mut store, rect, None, false);
        last_boxes = cold.layout.len();
    }
    let total_ms = t0.elapsed().as_secs_f64() * 1e3;
    let ms_per_run = total_ms / runs as f64;
    eprintln!(
        "[bench] bench_cold_layout_and_draw_1000_nodes: avg={ms_per_run:.2}ms/cold_draw ({runs} runs) layout_boxes={last_boxes}"
    );
    if std::env::var_os("RUSTUDIO_BENCH_DETAIL").is_some() {
        let mut deltas: Vec<(&'static str, f64)> = rustudio_core::bench::totals()
            .into_iter()
            .map(|(k, v)| (k, (v - before_sections.get(k).copied().unwrap_or(0.0)) / runs as f64))
            .filter(|(_, v)| *v >= 0.05)
            .collect();
        deltas.sort_by(|a, b| b.1.total_cmp(&a.1));
        for (k, v) in deltas {
            eprintln!("  [detail] {k}: {v:.2}ms/run");
        }
    }
}

fn assert_layout_parity(label: &str, warm: &GuiLayoutMap, cold: &GuiLayoutMap) {
    assert_eq!(
        warm.len(),
        cold.len(),
        "{label}: layout box count mismatch warm={} cold={}",
        warm.len(),
        cold.len()
    );
    for (r, cb) in cold {
        let wb = warm.get(r).unwrap_or_else(|| panic!("{label}: missing ref {r:?} in warm layout"));
        for k in 0..2 {
            assert!(
                (wb.pos[k] - cb.pos[k]).abs() <= 1e-3,
                "{label}: pos[{k}] mismatch for {r:?}: warm={:?} cold={:?}",
                wb.pos,
                cb.pos
            );
            assert!(
                (wb.size[k] - cb.size[k]).abs() <= 1e-3,
                "{label}: size[{k}] mismatch for {r:?}: warm={:?} cold={:?}",
                wb.size,
                cb.size
            );
        }
        assert!(
            (wb.rot - cb.rot).abs() <= 1e-3,
            "{label}: rot mismatch for {r:?}: warm={} cold={}",
            wb.rot,
            cb.rot
        );
        assert_eq!(wb.canvas, cb.canvas, "{label}: canvas mismatch for {r:?}");
        assert_eq!(wb.window, cb.window, "{label}: window mismatch for {r:?}");
    }
}

fn draw_and_collect_shapes(
    ctx: &egui::Context,
    gui: &mut Gui,
    doc: &mut Document,
    cam: &Camera,
    store: &mut AssetStore,
    rect: Rect,
    pointer: Option<Pos2>,
    run_input: bool,
) -> (usize, usize) {
    gui.sync_roots(doc);
    let mut raw = egui::RawInput::default();
    raw.screen_rect = Some(rect);
    if let Some(p) = pointer {
        raw.events.push(egui::Event::PointerMoved(p));
    }
    let mut tris = 0usize;
    let mut verts = 0usize;
    let mut out = ctx.run_ui(raw, |ui| {
        let resp = ui.allocate_rect(rect, egui::Sense::hover());
        let painter = ui.painter_at(rect);
        gui.draw(
            ui.ctx(),
            &painter,
            DrawIn {
                render_state: None,
                doc,
                cam,
                rect,
                store,
                doc_dir: None,
                playing: true,
                fixed_step: true,
                roots: Roots::View,
            },
        );
        if run_input {
            let _ = gui.input(ui.ctx(), &resp, rect);
        }
    });
    for shape in &out.shapes {
        if let egui::Shape::Mesh(m) = &shape.shape {
            tris += m.indices.len() / 3;
            verts += m.vertices.len();
        }
    }
    out.textures_delta.clear();
    (tris, verts)
}

#[test]
#[ignore]
fn bench_parity_verify_cache_vs_cold() {
    let (mut doc, pg) = play_doc_with_player_gui();
    let (_sg, sf, mut rows) = build_scroll_scene(&mut doc, pg, 60, false);
    let ctx = egui::Context::default();
    let mut warm = Gui::default();
    let cam = Camera::default();
    let mut store = AssetStore::default();
    let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(1280.0, 720.0));

    // Prime warm once so initial lazy font atlas allocation is settled.
    draw_frame(&ctx, &mut warm, &mut doc, &cam, &mut store, rect, None, false);

    // Compare warm cached draw vs a fresh cold `Gui` on a matching `egui::Context`
    // (two passes so initial lazy textures/atlases are settled on the cold context too).
    let verify_step = |label: &str, warm: &mut Gui, doc: &mut Document, store: &mut AssetStore, pt: Option<Pos2>| {
        let (w_tris, w_verts) = draw_and_collect_shapes(&ctx, warm, doc, &cam, store, rect, pt, pt.is_some());
        let (w_tris, w_verts) = if pt.is_some() {
            draw_and_collect_shapes(&ctx, warm, doc, &cam, store, rect, pt, false)
        } else {
            (w_tris, w_verts)
        };
        let cold_ctx = egui::Context::default();
        let mut cold = Gui::default();
        let _ = draw_and_collect_shapes(&cold_ctx, &mut cold, doc, &cam, store, rect, pt, pt.is_some());
        let (c_tris, c_verts) = draw_and_collect_shapes(&cold_ctx, &mut cold, doc, &cam, store, rect, pt, false);
        assert_layout_parity(label, &warm.layout, &cold.layout);
        assert_eq!(w_tris, c_tris, "{label}: triangle count mismatch (warm={w_tris} cold={c_tris})");
        assert_eq!(w_verts, c_verts, "{label}: vertex count mismatch (warm={w_verts} cold={c_verts})");
    };

    // 1. Scroll transitions: frame 0, 15, 30.
    for step in 0..=30 {
        let y = (step as f32) * 15.0;
        doc.set_prop_live(sf, ustr("CanvasPosition"), Variant::Vector2(Vector2::new(0.0, y)));
        if matches!(step, 0 | 15 | 30) {
            verify_step(&format!("scroll_step_{step}"), &mut warm, &mut doc, &mut store, None);
        } else {
            draw_frame(&ctx, &mut warm, &mut doc, &cam, &mut store, rect, None, false);
        }
    }

    // 2. Hover transitions: enter button, move across plain frame, leave button.
    for (tag, pt) in [
        ("hover_enter_btn", Pos2::new(580.0, 90.0)),
        ("hover_plain_row", Pos2::new(150.0, 90.0)),
        ("hover_leave", Pos2::new(5.0, 5.0)),
    ] {
        verify_step(tag, &mut warm, &mut doc, &mut store, Some(pt));
    }

    // 3. Parenting transitions: add 20 rows, then remove 10 rows.
    for i in 60..80 {
        let row = doc.insert(
            sf,
            InstanceBuilder::new("Frame")
                .with_name(format!("AddedRow{i}"))
                .with_property("LayoutOrder", Variant::Int32(i))
                .with_property("Size", Variant::UDim2(UDim2::new(UDim::new(1.0, 0), UDim::new(0.0, 48))))
                .with_property("BackgroundColor3", Variant::Color3(Color3::new(0.2, 0.25, 0.3))),
        );
        rows.push(row);
    }
    verify_step("after_add_20", &mut warm, &mut doc, &mut store, None);

    let to_remove: Vec<Ref> = rows.drain(0..10).collect();
    doc.remove(&to_remove);
    verify_step("after_remove_10", &mut warm, &mut doc, &mut store, None);

    // 4. Styled property delta parity check via GuiShare.
    let target_row = rows[0];
    let doc_id = doc.id;
    let mut tags = Tags::new();
    tags.push("ParityStyled");
    doc.set_prop_live(target_row, ustr("Tags"), Variant::Tags(tags));
    gui::update_styled_props(
        doc_id,
        &[(target_row, ustr("BackgroundColor3"), Variant::Color3(Color3::new(0.9, 0.2, 0.2)))],
        &[],
        Vec::new(),
    );
    verify_step("after_styled_prop", &mut warm, &mut doc, &mut store, None);
    gui::clear_styled_doc(doc_id);
    eprintln!("[bench] bench_parity_verify_cache_vs_cold: PASS (0 diffs across scroll, hover, parenting, style)");
}

#[test]
fn scroll_nested_clips_and_rotated_cards_preserve_memo_and_parity() {
    let (mut doc, pg) = play_doc_with_player_gui();
    let sg = doc.insert(pg, InstanceBuilder::new("ScreenGui").with_name("NestedScrollGui"));
    let sf = doc.insert(
        sg,
        InstanceBuilder::new("ScrollingFrame")
            .with_name("List")
            .with_property("Size", Variant::UDim2(UDim2::new(UDim::new(0.0, 500), UDim::new(0.0, 300))))
            .with_property("Position", Variant::UDim2(UDim2::new(UDim::new(0.0, 40), UDim::new(0.0, 40))))
            .with_property("CanvasSize", Variant::UDim2(UDim2::new(UDim::new(0.0, 0), UDim::new(0.0, 2000))))
            .with_property("TopImage", Variant::String(String::new()))
            .with_property("MidImage", Variant::String(String::new()))
            .with_property("BottomImage", Variant::String(String::new()))
            .with_property("ClipsDescendants", Variant::Bool(true)),
    );
    doc.insert(
        sf,
        InstanceBuilder::new("UIListLayout")
            .with_property("Padding", Variant::UDim(UDim::new(0.0, 8))),
    );
    for i in 0..25 {
        let card = doc.insert(
            sf,
            InstanceBuilder::new("Frame")
                .with_name(format!("Card{i}"))
                .with_property("LayoutOrder", Variant::Int32(i))
                .with_property("Size", Variant::UDim2(UDim2::new(UDim::new(1.0, -16), UDim::new(0.0, 60))))
                .with_property("ClipsDescendants", Variant::Bool(true))
                .with_property("BackgroundColor3", Variant::Color3(Color3::new(0.18, 0.2, 0.26))),
        );
        doc.insert(
            card,
            InstanceBuilder::new("Frame")
                .with_name("InnerClipped")
                .with_property("Position", Variant::UDim2(UDim2::new(UDim::new(0.0, 10), UDim::new(0.0, 10))))
                .with_property("Size", Variant::UDim2(UDim2::new(UDim::new(0.0, 120), UDim::new(0.0, 40))))
                .with_property("BackgroundColor3", Variant::Color3(Color3::new(0.3, 0.5, 0.8))),
        );
        doc.insert(
            card,
            InstanceBuilder::new("Frame")
                .with_name("TiltedBadge")
                .with_property("Position", Variant::UDim2(UDim2::new(UDim::new(0.0, 180), UDim::new(0.0, 12))))
                .with_property("Size", Variant::UDim2(UDim2::new(UDim::new(0.0, 44), UDim::new(0.0, 36))))
                .with_property("Rotation", Variant::Float32(12.0))
                .with_property("BackgroundColor3", Variant::Color3(Color3::new(0.9, 0.6, 0.2))),
        );
    }

    let ctx = egui::Context::default();
    let mut warm = Gui::default();
    let cam = Camera::default();
    let mut store = AssetStore::default();
    let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(1280.0, 720.0));

    // Prime warm cache at y = 0.
    draw_frame(&ctx, &mut warm, &mut doc, &cam, &mut store, rect, None, false);

    // Scroll through partial-clip edges and verify exact layout + triangle/vertex parity against cold walk.
    for step in 1..=12 {
        let y = (step as f32) * 19.0;
        doc.set_prop_live(sf, ustr("CanvasPosition"), Variant::Vector2(Vector2::new(0.0, y)));
        let (w_tris, w_verts) = draw_and_collect_shapes(&ctx, &mut warm, &mut doc, &cam, &mut store, rect, None, false);
        if matches!(step, 1 | 4 | 8 | 12) {
            let cold_ctx = egui::Context::default();
            let mut cold = Gui::default();
            let (c_tris, c_verts) = draw_and_collect_shapes(&cold_ctx, &mut cold, &mut doc, &cam, &mut store, rect, None, false);
            assert_layout_parity(&format!("nested_scroll_{step}"), &warm.layout, &cold.layout);
            assert_eq!(w_tris, c_tris, "nested_scroll_{step}: triangle count mismatch");
            assert_eq!(w_verts, c_verts, "nested_scroll_{step}: vertex count mismatch");
        }
    }
}
