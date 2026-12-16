#!/usr/bin/env python3
"""Visual regression & before/after test suite for Roblox UI elements in Rustudio.

Generates 6 self-contained `.rbxlx` test places covering:
  1. gradients_corners_borders: UIGradient (pixel-space rotation on square & wide
     rects), UICorner (individual per-corner radii), GuiObject.BorderMode
     (Outline/Middle/Inset + child insets), UIShadow (Inset, Text, knockout, UIGradient).
  2. layouts_grid_list_table: UIListLayout Flex Fill leftover alignment, cross-axis
     Fill shrink/grow, Stretch + MaxSize, UIGridLayout multi-cell spanning & exact-fit
     floor epsilon, UITableLayout FillEmptySpace + constraints + FillDirection +
     AspectRatio pass, AutomaticSize + UISizeConstraint clamping, UIPadding overflow,
     SortOrder.Custom.
  3. images_buttons_canvas: negative ImageRectSize sprite flipping, Slice/Tile +
     UICorner, ResampleMode Pixelated vs Default, CanvasGroup offscreen transparency
     compositing + UICorner clipping, ButtonStyle RobloxButtonDefault/RobloxButton,
     FrameStyle RobloxSquare/RobloxRound.
  4. text_richtext_truncate: MaxVisibleGraphemes with RichText, RichText <comment>,
     <mark>, <font face/weight>, <stroke color/thickness>, <smallcaps>, wrapped
     multi-line TextTruncate AtEnd vs SplitWord, TextScaled under UIScale < 1.
  5. scrolling_path2d: ScrollingFrame BorderSizePixel gutter (0 vs 6), coupled X/Y
     scrollbar visibility, Path2D open/closed Bezier & polyline rendering.
  6. world_guis_3d: SurfaceGui Curved (HorizontalCurvature), SurfaceGui MaxDistance
     closest-point-on-face test, BillboardGui rotated ExtentsOffset & Model center.

Usage:
  python3 tools/ui_visual_suite.py --capture before --out /path/to/dir
  python3 tools/ui_visual_suite.py --capture after  --out /path/to/dir
  python3 tools/ui_visual_suite.py --compare        --out /path/to/dir
"""
import argparse
import os
import subprocess
import sys
from xml.sax.saxutils import escape

try:
    from PIL import Image, ImageChops, ImageDraw
except ImportError:
    Image = None


SCENES = [
    "01_gradients_corners_borders",
    "02_layouts_grid_list_table",
    "03_images_buttons_canvas",
    "04_text_richtext_truncate",
    "05_scrolling_path2d",
    "06_world_guis_3d",
]


def wrap_place(luau_source: str, world_items: str = "") -> str:
    return f'''<roblox version="4">
<Item class="Workspace" referent="1"><Properties><string name="Name">Workspace</string></Properties>
<Item class="Part" referent="2"><Properties><string name="Name">Baseplate</string><bool name="Anchored">true</bool>
<CoordinateFrame name="CFrame"><X>0</X><Y>-2</Y><Z>0</Z><R00>1</R00><R01>0</R01><R02>0</R02><R10>0</R10><R11>1</R11><R12>0</R12><R20>0</R20><R21>0</R21><R22>1</R22></CoordinateFrame>
<Vector3 name="size"><X>200</X><Y>2</Y><Z>200</Z></Vector3>
<Color3uint8 name="Color3uint8">4281545523</Color3uint8></Properties></Item>
<Item class="SpawnLocation" referent="3"><Properties><string name="Name">Spawn</string><bool name="Anchored">true</bool>
<CoordinateFrame name="CFrame"><X>0</X><Y>0.5</Y><Z>80</Z><R00>1</R00><R01>0</R01><R02>0</R02><R10>0</R10><R11>1</R11><R12>0</R12><R20>0</R20><R21>0</R21><R22>1</R22></CoordinateFrame>
<Vector3 name="size"><X>6</X><Y>1</Y><Z>6</Z></Vector3></Properties></Item>
{world_items}
</Item>
<Item class="Lighting" referent="4"><Properties><string name="Name">Lighting</string><float name="ClockTime">14</float><token name="Technology">4</token></Properties></Item>
<Item class="StarterPlayer" referent="5"><Properties><string name="Name">StarterPlayer</string></Properties>
<Item class="StarterPlayerScripts" referent="6"><Properties><string name="Name">StarterPlayerScripts</string></Properties>
<Item class="LocalScript" referent="7"><Properties><string name="Name">BuildUI</string>
<ProtectedString name="Source">{escape(luau_source)}</ProtectedString></Properties></Item>
</Item></Item>
<Item class="Players" referent="8"><Properties><string name="Name">Players</string></Properties></Item>
</roblox>
'''


HEADER_LUAU = '''
pcall(function()
    game:GetService("StarterGui"):SetCoreGuiEnabled(Enum.CoreGuiType.All, false)
end)
local Players = game:GetService("Players")
local pg = Players.LocalPlayer:WaitForChild("PlayerGui")
local sg = Instance.new("ScreenGui")
sg.Name = "VisualTest"
sg.IgnoreGuiInset = true
sg.ResetOnSpawn = false
sg.DisplayOrder = 100
sg.Parent = pg

local bg = Instance.new("Frame")
bg.Size = UDim2.fromScale(1, 1)
bg.BackgroundColor3 = Color3.fromRGB(22, 24, 30)
bg.BorderSizePixel = 0
bg.Parent = sg

local function title(text, x, y, w)
    local l = Instance.new("TextLabel")
    l.Position = UDim2.fromOffset(x, y)
    l.Size = UDim2.fromOffset(w or 260, 20)
    l.BackgroundTransparency = 1
    l.Text = text
    l.TextColor3 = Color3.fromRGB(210, 220, 235)
    l.TextSize = 14
    l.Font = Enum.Font.SourceSansBold
    l.TextXAlignment = Enum.TextXAlignment.Left
    l.Parent = bg
    return l
end
'''


SCENE_1 = HEADER_LUAU + '''
title("1A. UIGradient 45 deg (Wide 280x70 & Square 90x90, hard 50% step)", 16, 12, 520)
local hardStep = ColorSequence.new({
    ColorSequenceKeypoint.new(0.0, Color3.fromRGB(235, 65, 65)),
    ColorSequenceKeypoint.new(0.495, Color3.fromRGB(235, 65, 65)),
    ColorSequenceKeypoint.new(0.505, Color3.fromRGB(60, 145, 250)),
    ColorSequenceKeypoint.new(1.0, Color3.fromRGB(60, 145, 250)),
})
local smoothGrad = ColorSequence.new({
    ColorSequenceKeypoint.new(0.0, Color3.fromRGB(255, 80, 60)),
    ColorSequenceKeypoint.new(0.5, Color3.fromRGB(255, 220, 50)),
    ColorSequenceKeypoint.new(1.0, Color3.fromRGB(40, 190, 255)),
})
for i, cfg in ipairs({
    {x = 16,  y = 38, w = 260, h = 70, rot = 45,  cs = hardStep},
    {x = 292, y = 38, w = 260, h = 70, rot = 45,  cs = smoothGrad},
    {x = 568, y = 38, w = 90,  h = 90, rot = 45,  cs = smoothGrad},
    {x = 674, y = 38, w = 260, h = 70, rot = 135, cs = hardStep},
}) do
    local f = Instance.new("Frame")
    f.Position = UDim2.fromOffset(cfg.x, cfg.y)
    f.Size = UDim2.fromOffset(cfg.w, cfg.h)
    f.BackgroundColor3 = Color3.new(1, 1, 1)
    f.BorderSizePixel = 0
    f.Parent = bg
    local g = Instance.new("UIGradient")
    g.Rotation = cfg.rot
    g.Color = cfg.cs
    g.Parent = f
end

title("1B. BorderMode: Outline vs Middle vs Inset (BorderSizePixel=10, white child 1x1)", 16, 146, 620)
for i, mode in ipairs({Enum.BorderMode.Outline, Enum.BorderMode.Middle, Enum.BorderMode.Inset}) do
    local f = Instance.new("Frame")
    f.Position = UDim2.fromOffset(16 + (i - 1) * 190, 174)
    f.Size = UDim2.fromOffset(150, 76)
    f.BackgroundColor3 = Color3.fromRGB(45, 65, 110)
    f.BorderColor3 = Color3.fromRGB(255, 175, 45)
    f.BorderSizePixel = 10
    f.BorderMode = mode
    f.Parent = bg
    local inner = Instance.new("Frame")
    inner.Size = UDim2.fromScale(1, 1)
    inner.BackgroundColor3 = Color3.fromRGB(90, 210, 150)
    inner.BackgroundTransparency = 0.25
    inner.BorderSizePixel = 0
    inner.Parent = f
    local lbl = Instance.new("TextLabel")
    lbl.Size = UDim2.fromScale(1, 1)
    lbl.BackgroundTransparency = 1
    lbl.Text = mode.Name
    lbl.TextColor3 = Color3.new(1, 1, 1)
    lbl.TextSize = 15
    lbl.Font = Enum.Font.SourceSansBold
    lbl.Parent = inner
end

title("1C. Individual UICorner radii (TL=28, TR=4, BR=28, BL=0)", 600, 146, 360)
local cr = Instance.new("Frame")
cr.Position = UDim2.fromOffset(600, 174)
cr.Size = UDim2.fromOffset(220, 80)
cr.BackgroundColor3 = Color3.fromRGB(145, 95, 240)
cr.BorderSizePixel = 0
cr.Parent = bg
local uc = Instance.new("UICorner")
pcall(function()
    uc.CornerRadius = UDim.new(0, 0)
    uc.TopLeftRadius = UDim.new(0, 28)
    uc.TopRightRadius = UDim.new(0, 4)
    uc.BottomRightRadius = UDim.new(0, 28)
    uc.BottomLeftRadius = UDim.new(0, 0)
end)
uc.Parent = cr

title("1D. UIShadow: Inset, Text mode, Knockout+Offset, and UIGradient child", 16, 280, 620)
local shInset = Instance.new("Frame")
shInset.Position = UDim2.fromOffset(20, 312)
shInset.Size = UDim2.fromOffset(170, 80)
shInset.BackgroundColor3 = Color3.fromRGB(220, 230, 245)
shInset.BorderSizePixel = 0
shInset.Parent = bg
local c1 = Instance.new("UICorner") c1.CornerRadius = UDim.new(0, 12) c1.Parent = shInset
local s1 = Instance.new("UIShadow")
pcall(function()
    s1.Inset = true
    s1.BlurRadius = UDim.new(0, 14)
    s1.Offset = UDim2.fromOffset(4, 4)
    s1.Color = Color3.fromRGB(20, 30, 60)
    s1.Transparency = 0.25
end)
s1.Parent = shInset

local shText = Instance.new("TextLabel")
shText.Position = UDim2.fromOffset(220, 312)
shText.Size = UDim2.fromOffset(210, 80)
shText.BackgroundTransparency = 1
shText.Text = "TEXT SHADOW"
shText.TextColor3 = Color3.fromRGB(255, 240, 120)
shText.TextSize = 28
shText.Font = Enum.Font.SourceSansBold
shText.Parent = bg
local s2 = Instance.new("UIShadow")
pcall(function()
    s2.Mode = Enum.UIShadowMode.Text
    s2.Offset = UDim2.fromOffset(4, 5)
    s2.BlurRadius = UDim.new(0, 4)
    s2.Color = Color3.fromRGB(220, 30, 90)
    s2.Transparency = 0.1
end)
s2.Parent = shText

local shKo = Instance.new("Frame")
shKo.Position = UDim2.fromOffset(460, 312)
shKo.Size = UDim2.fromOffset(160, 80)
shKo.BackgroundColor3 = Color3.fromRGB(60, 180, 230)
shKo.BackgroundTransparency = 0.65
shKo.BorderSizePixel = 0
shKo.Parent = bg
local c3 = Instance.new("UICorner") c3.CornerRadius = UDim.new(0, 14) c3.Parent = shKo
local s3 = Instance.new("UIShadow")
pcall(function()
    s3.ShowBehindParent = false
    s3.Offset = UDim2.fromOffset(14, 14)
    s3.BlurRadius = UDim.new(0, 10)
    s3.Color = Color3.fromRGB(255, 90, 40)
    s3.Transparency = 0.15
end)
s3.Parent = shKo

local shGrad = Instance.new("Frame")
shGrad.Position = UDim2.fromOffset(660, 312)
shGrad.Size = UDim2.fromOffset(180, 80)
shGrad.BackgroundColor3 = Color3.fromRGB(36, 40, 52)
shGrad.BorderSizePixel = 0
shGrad.Parent = bg
local c4 = Instance.new("UICorner") c4.CornerRadius = UDim.new(0, 14) c4.Parent = shGrad
local s4 = Instance.new("UIShadow")
pcall(function()
    s4.BlurRadius = UDim.new(0, 22)
    s4.Spread = UDim2.fromOffset(6, 6)
    s4.Color = Color3.new(1, 1, 1)
    s4.Transparency = 0.0
end)
s4.Parent = shGrad
local sg4 = Instance.new("UIGradient")
sg4.Color = smoothGrad
sg4.Parent = s4
'''


SCENE_2 = HEADER_LUAU + '''
title("2A. Flex Fill + MaxSize capped + Right Align (leftover space aligns right)", 16, 12, 460)
local f1 = Instance.new("Frame")
f1.Position = UDim2.fromOffset(16, 36)
f1.Size = UDim2.fromOffset(420, 46)
f1.BackgroundColor3 = Color3.fromRGB(38, 42, 54)
f1.BorderSizePixel = 0
f1.Parent = bg
local l1 = Instance.new("UIListLayout")
l1.FillDirection = Enum.FillDirection.Horizontal
l1.HorizontalAlignment = Enum.HorizontalAlignment.Right
l1.HorizontalFlex = Enum.UIFlexAlignment.Fill
l1.Padding = UDim.new(0, 8)
l1.Parent = f1
for i = 1, 3 do
    local b = Instance.new("Frame")
    b.Size = UDim2.fromOffset(60, 36)
    b.BackgroundColor3 = Color3.fromHSV(i * 0.22, 0.7, 0.9)
    b.BorderSizePixel = 0
    b.Parent = f1
    local sc = Instance.new("UISizeConstraint")
    sc.MaxSize = Vector2.new(90, 40)
    sc.Parent = b
end

title("2B. Wrapped Flex Cross-Fill shrink + Stretch clamped by MaxSize", 460, 12, 460)
local f2 = Instance.new("Frame")
f2.Position = UDim2.fromOffset(460, 36)
f2.Size = UDim2.fromOffset(220, 90)
f2.BackgroundColor3 = Color3.fromRGB(38, 42, 54)
f2.BorderSizePixel = 0
f2.Parent = bg
local l2 = Instance.new("UIListLayout")
l2.FillDirection = Enum.FillDirection.Horizontal
l2.Wraps = true
l2.VerticalFlex = Enum.UIFlexAlignment.Fill
l2.ItemLineAlignment = Enum.ItemLineAlignment.Stretch
l2.VerticalAlignment = Enum.VerticalAlignment.Bottom
l2.Padding = UDim.new(0, 6)
l2.Parent = f2
for i = 1, 4 do
    local b = Instance.new("Frame")
    b.Size = UDim2.fromOffset(96, 65)
    b.BackgroundColor3 = Color3.fromHSV(0.5 + i * 0.1, 0.65, 0.9)
    b.BorderSizePixel = 0
    b.Parent = f2
    if i == 2 then
        local sc = Instance.new("UISizeConstraint")
        sc.MaxSize = Vector2.new(100, 20)
        sc.Parent = b
    end
end

title("2C. UIGridLayout 2x2 Span + Exact 3-col", 16, 140, 280)
local gframe = Instance.new("Frame")
gframe.Position = UDim2.fromOffset(16, 164)
gframe.Size = UDim2.fromOffset(260, 170)
gframe.BackgroundColor3 = Color3.fromRGB(38, 42, 54)
gframe.BorderSizePixel = 0
gframe.Parent = bg
local gl = Instance.new("UIGridLayout")
gl.FillDirection = Enum.FillDirection.Horizontal
gl.CellSize = UDim2.fromOffset(80, 46)
gl.CellPadding = UDim2.fromOffset(10, 10)
gl.SortOrder = Enum.SortOrder.LayoutOrder
gl.Parent = gframe
for i = 1, 5 do
    local c = Instance.new("TextLabel")
    c.LayoutOrder = i
    c.Text = i == 1 and "SPAN 2x2" or tostring(i)
    c.TextColor3 = Color3.new(1, 1, 1)
    c.BackgroundColor3 = Color3.fromHSV(i * 0.17, 0.7, 0.85)
    c.BorderSizePixel = 0
    c.Parent = gframe
    if i == 1 then
        local sc = Instance.new("UISizeConstraint")
        sc.MinSize = Vector2.new(150, 90)
        sc.Parent = c
    end
end

title("2D. UITableLayout FillEmptySpace + UISizeConstraint + AspectRatio", 310, 140, 500)
local tf = Instance.new("Frame")
tf.Position = UDim2.fromOffset(310, 164)
tf.Size = UDim2.fromOffset(340, 140)
tf.BackgroundColor3 = Color3.fromRGB(38, 42, 54)
tf.BorderSizePixel = 0
tf.Parent = bg
local tl = Instance.new("UITableLayout")
tl.FillEmptySpaceColumns = true
tl.FillEmptySpaceRows = true
tl.Padding = UDim2.fromOffset(6, 6)
tl.SortOrder = Enum.SortOrder.LayoutOrder
tl.Parent = tf
for r = 1, 2 do
    local row = Instance.new("Frame")
    row.LayoutOrder = r
    row.BackgroundTransparency = 1
    row.Parent = tf
    for col = 1, 3 do
        local cell = Instance.new("TextLabel")
        cell.LayoutOrder = col
        cell.Size = UDim2.fromOffset(60, 40)
        cell.Text = r .. "," .. col
        cell.TextColor3 = Color3.new(1, 1, 1)
        cell.BackgroundColor3 = Color3.fromHSV((r * 3 + col) * 0.13, 0.6, 0.85)
        cell.BorderSizePixel = 0
        cell.Parent = row
        if col == 1 then
            local sc = Instance.new("UISizeConstraint")
            sc.MaxSize = Vector2.new(70, 200)
            sc.Parent = cell
        end
    end
end

title("2E. AutomaticSize + MaxSize (clamped at 160px) & UIPadding overflow", 16, 354, 520)
local autoBox = Instance.new("Frame")
autoBox.Position = UDim2.fromOffset(16, 380)
autoBox.Size = UDim2.fromOffset(40, 40)
autoBox.AutomaticSize = Enum.AutomaticSize.XY
autoBox.BackgroundColor3 = Color3.fromRGB(220, 90, 70)
autoBox.BorderSizePixel = 0
autoBox.Parent = bg
local autoSc = Instance.new("UISizeConstraint")
autoSc.MaxSize = Vector2.new(160, 60)
autoSc.Parent = autoBox
local wideChild = Instance.new("Frame")
wideChild.Size = UDim2.fromOffset(300, 90)
wideChild.BackgroundColor3 = Color3.fromRGB(80, 180, 240)
wideChild.BackgroundTransparency = 0.5
wideChild.BorderSizePixel = 0
wideChild.Parent = autoBox

local padBox = Instance.new("Frame")
padBox.Position = UDim2.fromOffset(360, 380)
padBox.Size = UDim2.fromOffset(100, 60)
padBox.BackgroundColor3 = Color3.fromRGB(60, 66, 82)
padBox.BorderSizePixel = 0
padBox.Parent = bg
local pad = Instance.new("UIPadding")
pad.PaddingLeft = UDim.new(0, 70)
pad.PaddingRight = UDim.new(0, 70)
pad.Parent = padBox
local padChild = Instance.new("Frame")
padChild.Size = UDim2.fromScale(1, 1)
padChild.BackgroundColor3 = Color3.fromRGB(255, 60, 60)
padChild.BorderSizePixel = 0
padChild.Parent = padBox

title("2F. SortOrder.Custom (reverse numeric: 3, 2, 1)", 500, 354, 340)
local csBox = Instance.new("Frame")
csBox.Position = UDim2.fromOffset(500, 380)
csBox.Size = UDim2.fromOffset(260, 50)
csBox.BackgroundColor3 = Color3.fromRGB(38, 42, 54)
csBox.BorderSizePixel = 0
csBox.Parent = bg
local csLay = Instance.new("UIListLayout")
csLay.FillDirection = Enum.FillDirection.Horizontal
csLay.Padding = UDim.new(0, 8)
csLay.SortOrder = Enum.SortOrder.Custom
csLay:SetCustomSortFunction(function(a, b) return a.Name > b.Name end)
csLay.Parent = csBox
for i = 1, 3 do
    local t = Instance.new("TextLabel")
    t.Name = tostring(i)
    t.Size = UDim2.fromOffset(70, 44)
    t.Text = "#" .. i
    t.TextColor3 = Color3.new(1, 1, 1)
    t.TextSize = 20
    t.BackgroundColor3 = Color3.fromHSV(i * 0.25, 0.7, 0.85)
    t.BorderSizePixel = 0
    t.Parent = csBox
end
'''


SCENE_3 = HEADER_LUAU + '''
title("3A. Negative ImageRectSize flip (Normal vs H-Flip vs V-Flip)", 16, 12, 480)
local tex = "rbxasset://textures/ui/SearchIcon.png"
for i, cfg in ipairs({
    {lbl = "Normal", off = Vector2.new(0, 0),   sz = Vector2.new(0, 0)},
    {lbl = "Flip X", off = Vector2.new(32, 0),  sz = Vector2.new(-32, 32)},
    {lbl = "Flip Y", off = Vector2.new(0, 32),  sz = Vector2.new(32, -32)},
}) do
    local holder = Instance.new("Frame")
    holder.Position = UDim2.fromOffset(16 + (i - 1) * 110, 38)
    holder.Size = UDim2.fromOffset(90, 90)
    holder.BackgroundColor3 = Color3.fromRGB(45, 50, 64)
    holder.BorderSizePixel = 0
    holder.Parent = bg
    local im = Instance.new("ImageLabel")
    im.Size = UDim2.fromScale(1, 1)
    im.BackgroundTransparency = 1
    im.Image = tex
    im.ImageRectOffset = cfg.off
    im.ImageRectSize = cfg.sz
    im.Parent = holder
end

title("3B. ScaleType Slice & Tile with UICorner (r=24) + Pixelated ResampleMode", 360, 12, 520)
local sl = Instance.new("ImageLabel")
sl.Position = UDim2.fromOffset(360, 38)
sl.Size = UDim2.fromOffset(140, 90)
sl.BackgroundTransparency = 1
sl.Image = "rbxasset://textures/ui/dialog_blue.png"
sl.ScaleType = Enum.ScaleType.Slice
sl.SliceCenter = Rect.new(10, 10, 30, 30)
sl.Parent = bg
local slc = Instance.new("UICorner") slc.CornerRadius = UDim.new(0, 28) slc.Parent = sl

local tl = Instance.new("ImageLabel")
tl.Position = UDim2.fromOffset(516, 38)
tl.Size = UDim2.fromOffset(140, 90)
tl.BackgroundTransparency = 1
tl.Image = "rbxasset://textures/ui/icon_star-16.png"
tl.ScaleType = Enum.ScaleType.Tile
tl.TileSize = UDim2.fromOffset(22, 22)
tl.Parent = bg
local tlc = Instance.new("UICorner") tlc.CornerRadius = UDim.new(0, 28) tlc.Parent = tl

local px = Instance.new("ImageLabel")
px.Position = UDim2.fromOffset(672, 38)
px.Size = UDim2.fromOffset(90, 90)
px.BackgroundColor3 = Color3.fromRGB(40, 44, 54)
px.Image = "rbxasset://textures/ui/icon_star-16.png"
px.ResampleMode = Enum.ResamplerMode.Pixelated
px.Parent = bg

local lin = Instance.new("ImageLabel")
lin.Position = UDim2.fromOffset(772, 38)
lin.Size = UDim2.fromOffset(90, 90)
lin.BackgroundColor3 = Color3.fromRGB(40, 44, 54)
lin.Image = "rbxasset://textures/ui/icon_star-16.png"
lin.ResampleMode = Enum.ResamplerMode.Default
lin.Parent = bg

title("3C. CanvasGroup GroupTransparency=0.5 (overlapping shapes must NOT double-blend) + UICorner clip", 16, 150, 740)
local cg = Instance.new("CanvasGroup")
cg.Position = UDim2.fromOffset(16, 178)
cg.Size = UDim2.fromOffset(260, 130)
cg.BackgroundColor3 = Color3.fromRGB(50, 56, 72)
cg.GroupTransparency = 0.5
cg.BorderSizePixel = 0
cg.Parent = bg
local cgc = Instance.new("UICorner") cgc.CornerRadius = UDim.new(0, 32) cgc.Parent = cg
local r1 = Instance.new("Frame")
r1.Position = UDim2.fromOffset(-10, -10)
r1.Size = UDim2.fromOffset(150, 110)
r1.BackgroundColor3 = Color3.fromRGB(235, 65, 65)
r1.BorderSizePixel = 0
r1.Parent = cg
local r2 = Instance.new("Frame")
r2.Position = UDim2.fromOffset(90, 30)
r2.Size = UDim2.fromOffset(150, 110)
r2.BackgroundColor3 = Color3.fromRGB(55, 195, 120)
r2.BorderSizePixel = 0
r2.Parent = cg

title("3D. ButtonStyle (RobloxButtonDefault=Red, RobloxButton=Grey) & FrameStyle (RobloxSquare/Round)", 16, 330, 740)
for i, st in ipairs({
    {cls = "TextButton", style = Enum.ButtonStyle.RobloxButtonDefault, txt = "Default (Red)"},
    {cls = "TextButton", style = Enum.ButtonStyle.RobloxButton, txt = "RobloxButton"},
    {cls = "Frame", style = Enum.FrameStyle.RobloxSquare, txt = "Square"},
    {cls = "Frame", style = Enum.FrameStyle.RobloxRound, txt = "Round"},
}) do
    local o = Instance.new(st.cls)
    o.Position = UDim2.fromOffset(16 + (i - 1) * 190, 360)
    o.Size = UDim2.fromOffset(170, 64)
    o.Style = st.style
    if st.cls == "TextButton" then
        o.Text = st.txt
        o.TextColor3 = Color3.new(1, 1, 1)
        o.TextSize = 16
    end
    o.Parent = bg
end
'''


SCENE_4 = HEADER_LUAU + '''
title("4A. RichText + MaxVisibleGraphemes=8 (must not break tags!)", 16, 12, 520)
local r1 = Instance.new("TextLabel")
r1.Position = UDim2.fromOffset(16, 38)
r1.Size = UDim2.fromOffset(420, 44)
r1.BackgroundColor3 = Color3.fromRGB(38, 42, 54)
r1.BorderSizePixel = 0
r1.RichText = true
r1.MaxVisibleGraphemes = 8
r1.TextSize = 24
r1.TextColor3 = Color3.new(1, 1, 1)
r1.Text = '<font color="#FF5555"><b>Hello</b></font> <font color="#55DDFF"><i>World!</i></font>'
r1.Parent = bg

title("4B. RichText tags: <!-- comment -->, <mark>, <font face/weight>, <stroke>, <smallcaps>", 16, 100, 680)
local r2 = Instance.new("TextLabel")
r2.Position = UDim2.fromOffset(16, 126)
r2.Size = UDim2.fromOffset(780, 90)
r2.BackgroundColor3 = Color3.fromRGB(38, 42, 54)
r2.BorderSizePixel = 0
r2.RichText = true
r2.TextWrapped = true
r2.TextSize = 22
r2.TextColor3 = Color3.new(1, 1, 1)
r2.Text = 'Visible <!-- HIDDEN_COMMENT --> | <mark color="#FFEE33" transparency="0.25"><font color="#111111">Marked</font></mark> | <font face="Oswald" weight="Heavy">Oswald</font> | <stroke color="#00FF88" thickness="3">Stroked</stroke> | <smallcaps>Small Caps</smallcaps>'
r2.Parent = bg

title("4C. Multi-line Wrapped TextTruncate: AtEnd vs SplitWord in fixed 220x54 box", 16, 236, 620)
local longText = "Alpha Beta Gamma DeltaSuperLongWordWithoutSpaces Epsilon Zeta Eta Theta"
for i, mode in ipairs({Enum.TextTruncate.AtEnd, Enum.TextTruncate.SplitWord}) do
    local t = Instance.new("TextLabel")
    t.Position = UDim2.fromOffset(16 + (i - 1) * 260, 264)
    t.Size = UDim2.fromOffset(220, 54)
    t.BackgroundColor3 = Color3.fromRGB(45, 50, 66)
    t.BorderSizePixel = 0
    t.TextWrapped = true
    t.TextTruncate = mode
    t.TextSize = 18
    t.TextColor3 = Color3.new(1, 1, 1)
    t.TextXAlignment = Enum.TextXAlignment.Left
    t.TextYAlignment = Enum.TextYAlignment.Top
    t.Text = longText
    t.Parent = bg
end

title("4D. TextScaled under UIScale=0.5 with UITextSizeConstraint MaxTextSize=40", 16, 344, 560)
local scHolder = Instance.new("Frame")
scHolder.Position = UDim2.fromOffset(16, 372)
scHolder.Size = UDim2.fromOffset(300, 120)
scHolder.BackgroundColor3 = Color3.fromRGB(38, 42, 54)
scHolder.BorderSizePixel = 0
scHolder.Parent = bg
local uis = Instance.new("UIScale") uis.Scale = 0.5 uis.Parent = scHolder
local tsLbl = Instance.new("TextLabel")
tsLbl.Size = UDim2.fromScale(1, 1)
tsLbl.BackgroundColor3 = Color3.fromRGB(55, 85, 130)
tsLbl.BorderSizePixel = 0
tsLbl.Text = "SCALED"
tsLbl.TextScaled = true
tsLbl.TextColor3 = Color3.new(1, 1, 1)
tsLbl.Parent = scHolder
local tsc = Instance.new("UITextSizeConstraint") tsc.MaxTextSize = 40 tsc.Parent = tsLbl
'''


SCENE_5 = HEADER_LUAU + '''
title("5A. ScrollingFrame Gutter: BorderSizePixel=0 vs BorderSizePixel=6 (white fill=1x1)", 16, 12, 620)
for i, bsp in ipairs({0, 6}) do
    local sf = Instance.new("ScrollingFrame")
    sf.Position = UDim2.fromOffset(16 + (i - 1) * 220, 40)
    sf.Size = UDim2.fromOffset(180, 140)
    sf.CanvasSize = UDim2.fromOffset(0, 320)
    sf.ScrollBarThickness = 12
    sf.BorderSizePixel = bsp
    sf.BorderColor3 = Color3.fromRGB(255, 180, 50)
    sf.BackgroundColor3 = Color3.fromRGB(40, 46, 60)
    sf.VerticalScrollBarInset = Enum.ScrollBarInset.ScrollBar
    sf.Parent = bg
    local inner = Instance.new("Frame")
    inner.Size = UDim2.new(1, 0, 0, 280)
    inner.BackgroundColor3 = Color3.fromRGB(75, 170, 230)
    inner.BorderSizePixel = 0
    inner.Parent = sf
end

title("5B. ScrollingFrame Coupled X/Y Visibility (canvas.x=172 inside 180px triggers H-bar when V-bar shows)", 460, 12, 460)
local sfC = Instance.new("ScrollingFrame")
sfC.Position = UDim2.fromOffset(460, 40)
sfC.Size = UDim2.fromOffset(180, 140)
sfC.CanvasSize = UDim2.fromOffset(172, 300)
sfC.ScrollBarThickness = 12
sfC.BorderSizePixel = 0
sfC.BackgroundColor3 = Color3.fromRGB(40, 46, 60)
sfC.Parent = bg
local cInner = Instance.new("Frame")
cInner.Size = UDim2.fromOffset(172, 280)
cInner.BackgroundColor3 = Color3.fromRGB(140, 100, 230)
cInner.BorderSizePixel = 0
cInner.Parent = sfC

title("5C. Path2D Vector Curves (Cubic wave, Closed Bezier loop, Polyline)", 16, 206, 620)
local pbox = Instance.new("Frame")
pbox.Position = UDim2.fromOffset(16, 234)
pbox.Size = UDim2.fromOffset(780, 200)
pbox.BackgroundColor3 = Color3.fromRGB(32, 36, 46)
pbox.BorderSizePixel = 0
pbox.Parent = bg

local p1 = Instance.new("Path2D")
p1.Color3 = Color3.fromRGB(80, 220, 255)
p1.Thickness = 6
p1.Parent = pbox
p1:SetControlPoints({
    Path2DControlPoint.new(UDim2.fromOffset(30, 140), UDim2.new(), UDim2.fromOffset(60, -110)),
    Path2DControlPoint.new(UDim2.fromOffset(210, 60), UDim2.fromOffset(-60, 110), UDim2.fromOffset(60, -110)),
    Path2DControlPoint.new(UDim2.fromOffset(380, 140), UDim2.fromOffset(-60, 110), UDim2.new()),
})

local p2 = Instance.new("Path2D")
p2.Color3 = Color3.fromRGB(255, 110, 150)
p2.Thickness = 5
p2.Closed = true
p2.Parent = pbox
p2:SetControlPoints({
    Path2DControlPoint.new(UDim2.fromOffset(520, 35), UDim2.fromOffset(-50, 0), UDim2.fromOffset(50, 0)),
    Path2DControlPoint.new(UDim2.fromOffset(600, 100), UDim2.fromOffset(0, -45), UDim2.fromOffset(0, 45)),
    Path2DControlPoint.new(UDim2.fromOffset(520, 165), UDim2.fromOffset(50, 0), UDim2.fromOffset(-50, 0)),
    Path2DControlPoint.new(UDim2.fromOffset(440, 100), UDim2.fromOffset(0, 45), UDim2.fromOffset(0, -45)),
})

local p3 = Instance.new("Path2D")
p3.Color3 = Color3.fromRGB(255, 220, 70)
p3.Thickness = 4
p3.Parent = pbox
p3:SetControlPoints({
    Path2DControlPoint.new(UDim2.fromOffset(650, 160)),
    Path2DControlPoint.new(UDim2.fromOffset(700, 40)),
    Path2DControlPoint.new(UDim2.fromOffset(750, 160)),
})
'''


SCENE_6 = '''
local cam = workspace.CurrentCamera
game:GetService("RunService").RenderStepped:Connect(function()
    cam.CameraType = Enum.CameraType.Scriptable
    cam.FieldOfView = 70
    cam.CFrame = CFrame.lookAt(Vector3.new(-10, 5, 14), Vector3.new(0, 5, 0))
end)

-- 1. Wide SurfaceGui (width 36) with MaxDistance=16: center is ~17.5 studs away (>16),
--    left edge is ~14 studs away (<16) -> must be VISIBLE via distanceFromCubeFace!
local wall = Instance.new("Part")
wall.Anchored = true
wall.Size = Vector3.new(36, 4, 1)
wall.CFrame = CFrame.new(8, 2.5, 0)
wall.Color = Color3.fromRGB(50, 55, 65)
wall.Parent = workspace
local sg1 = Instance.new("SurfaceGui")
sg1.Face = Enum.NormalId.Back
sg1.MaxDistance = 16
sg1.LightInfluence = 0
sg1.Parent = wall
local l1 = Instance.new("TextLabel")
l1.Size = UDim2.fromScale(1, 1)
l1.BackgroundColor3 = Color3.fromRGB(40, 180, 110)
l1.Text = "FACE MAXDISTANCE VISIBLE"
l1.TextScaled = true
l1.TextColor3 = Color3.new(1, 1, 1)
l1.Parent = sg1

-- 2. Curved SurfaceGui
local curvePart = Instance.new("Part")
curvePart.Anchored = true
curvePart.Size = Vector3.new(12, 4, 1)
curvePart.CFrame = CFrame.new(-4, 8, 0)
curvePart.Transparency = 1
curvePart.Parent = workspace
local sg2 = Instance.new("SurfaceGui")
sg2.Face = Enum.NormalId.Back
sg2.LightInfluence = 0
pcall(function()
    sg2.Shape = Enum.SurfaceGuiShape.CurvedHorizontally
    sg2.HorizontalCurvature = 60
end)
sg2.Parent = curvePart
local l2 = Instance.new("TextLabel")
l2.Size = UDim2.fromScale(1, 1)
l2.BackgroundColor3 = Color3.fromRGB(60, 130, 240)
l2.Text = "CURVED SURFACE GUI"
l2.TextScaled = true
l2.TextColor3 = Color3.new(1, 1, 1)
l2.Parent = sg2

-- 3. BillboardGui on a Model with uneven part cluster (bbox center vs mean) + ExtentsOffset
local m = Instance.new("Model")
m.Parent = workspace
for _, pos in ipairs({Vector3.new(6, 7, 0), Vector3.new(6.2, 7, 0), Vector3.new(6.4, 7, 0), Vector3.new(12, 7, 0)}) do
    local p = Instance.new("Part")
    p.Anchored = true
    p.Size = Vector3.new(1, 1, 1)
    p.CFrame = CFrame.new(pos)
    p.Color = Color3.fromRGB(230, 160, 60)
    p.Parent = m
end
local bb = Instance.new("BillboardGui")
bb.Adornee = m
bb.Size = UDim2.fromOffset(140, 36)
bb.ExtentsOffset = Vector3.new(0, 1.5, 0)
bb.AlwaysOnTop = true
bb.Parent = m
local bl = Instance.new("TextLabel")
bl.Size = UDim2.fromScale(1, 1)
bl.BackgroundColor3 = Color3.fromRGB(210, 70, 130)
bl.Text = "MODEL BBOX CENTER"
bl.TextScaled = true
bl.TextColor3 = Color3.new(1, 1, 1)
bl.Parent = bb
'''


SCENE_SOURCES = {
    "01_gradients_corners_borders": SCENE_1,
    "02_layouts_grid_list_table": SCENE_2,
    "03_images_buttons_canvas": SCENE_3,
    "04_text_richtext_truncate": SCENE_4,
    "05_scrolling_path2d": SCENE_5,
    "06_world_guis_3d": SCENE_6,
}


def generate_places(out_dir: str) -> None:
    places_dir = os.path.join(out_dir, "places")
    os.makedirs(places_dir, exist_ok=True)
    for name in SCENES:
        path = os.path.join(places_dir, f"{name}.rbxlx")
        with open(path, "w") as f:
            f.write(wrap_place(SCENE_SOURCES[name]))
    print(f"Generated {len(SCENES)} places in {places_dir}")


def capture_phase(phase: str, out_dir: str, binary: str) -> None:
    generate_places(out_dir)
    phase_dir = os.path.join(out_dir, phase)
    os.makedirs(phase_dir, exist_ok=True)
    places_dir = os.path.join(out_dir, "places")
    for name in SCENES:
        place = os.path.join(places_dir, f"{name}.rbxlx")
        shot_base = os.path.join(phase_dir, f"{name}.png")
        cmd = [
            binary,
            place,
            "--headless",
            "--play-only",
            "--fixed-dt",
            "1/60",
            "--window",
            "960x540",
            "--shots",
            "1.0",
            "--screenshot",
            shot_base,
        ]
        print(f"[{phase}] capturing {name}...")
        res = subprocess.run(cmd, capture_output=True, text=True, timeout=60)
        view_png = os.path.join(phase_dir, f"{name}-1s.png")
        final_png = os.path.join(phase_dir, f"{name}.png")
        if os.path.exists(view_png):
            os.replace(view_png, final_png)
            # Clean up auxiliary json/log files
            for suffix in ("-1s.cursor.json", "-1s.frames.json", ".log"):
                aux = os.path.join(phase_dir, f"{name}{suffix}")
                if os.path.exists(aux):
                    os.remove(aux)
            print(f"  -> {final_png}")
        else:
            print(f"  FAILED ({res.returncode}): {res.stderr[-400:]}")
            sys.exit(1)


def compare_phases(out_dir: str) -> None:
    if Image is None:
        print("Pillow (PIL) required for --compare")
        sys.exit(1)
    comp_dir = os.path.join(out_dir, "compare")
    os.makedirs(comp_dir, exist_ok=True)
    for name in SCENES:
        a = Image.open(os.path.join(out_dir, "before", f"{name}.png")).convert("RGB")
        b = Image.open(os.path.join(out_dir, "after", f"{name}.png")).convert("RGB")
        w = max(a.width, b.width)
        h = max(a.height, b.height)
        # Compute pixel difference percentage on common overlap
        cw, ch = min(a.width, b.width), min(a.height, b.height)
        diff = ImageChops.difference(a.crop((0, 0, cw, ch)), b.crop((0, 0, cw, ch)))
        pixels = diff.get_flattened_data() if hasattr(diff, "get_flattened_data") else diff.getdata()
        changed = sum(1 for px in pixels if px[0] + px[1] + px[2] > 12)
        pct = 100.0 * changed / max(1, cw * ch)
        out = Image.new("RGB", (w * 2 + 12, h + 28), (28, 30, 36))
        out.paste(a, (0, 28))
        out.paste(b, (w + 12, 28))
        draw = ImageDraw.Draw(out)
        draw.text((8, 6), f"BEFORE  ({name})", fill=(255, 160, 140))
        draw.text((w + 20, 6), f"AFTER  ({pct:.1f}% pixels changed)", fill=(130, 245, 165))
        dst = os.path.join(comp_dir, f"{name}.png")
        out.save(dst)
        print(f"  {name}: {pct:.2f}% changed -> {dst}")


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--capture", choices=["before", "after"])
    ap.add_argument("--compare", action="store_true")
    ap.add_argument("--out", required=True)
    ap.add_argument(
        "--bin",
        default=os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "target", "release", "rustudio"),
    )
    args = ap.parse_args()
    if args.capture:
        capture_phase(args.capture, args.out, args.bin)
    if args.compare:
        compare_phases(args.out)


if __name__ == "__main__":
    main()
