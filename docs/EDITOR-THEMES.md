# Editor finishes and command artwork

A desktop add-on can supply a UI theme, syntax theme, font pack and icon pack in one
`.rsaddon`. These extensions use data files and require no runtime permissions.
The examples below use a light theme called Citrus. Older builds that only
support palettes ignore the surface finishes and command artwork.

## Try it

Choose **File → Manage Addons → Import .rsaddon…**, select the enabled add-on,
then choose **Apply full theme**. The button appears for packages with one UI
theme and at most one choice in each other appearance category, with at least
one companion contribution. It leaves absent categories and keymaps alone.
Choose individual components under **Appearance**.

Open **File → Customize Theme → UI Theme → Surface finishes** to preview
colors, add or remove stops, change direction, restore default surfaces or
change the frame and template crop. Changing the number of colors redistributes
the stops evenly. Customizing a theme bundled with other assets creates a
separate theme so the original fonts and art survive. The existing icon and
font choices remain separate.

## UI theme file

Add optional sections to the existing UI TOML. No special ID is required.

```toml
id = "example.citrus"
name = "Citrus"
appearance = "light"

[chrome]
native_frame = false
cover_thumbnails = true
popup_shadow = { offset = [1, 3], blur = 9, spread = 1, color = "#00000055" }

[chrome.surfaces.ribbon]
horizontal = true
colors = ["#fed38f", "#d6ead9", "#81c9bd"]
stops = [0.0, 0.4, 1.0]
rim = "#ffffffa0"
bottom = "#52736a"

[chrome.surfaces.selection]
colors = ["#fff0ba"]
border = "#b56b04"
radius = 2
```

| Surface | Where it paints |
| --- | --- |
| `menu`, `rail`, `ribbon`, `status` | Menu bar, test or account strip, ribbon body, status bar |
| `caption`, `band` | Active ribbon and dock tabs, Properties section headers |
| `field`, `control` | Explorer, Properties, Output and welcome search fields, Explorer options and welcome buttons |
| `selection`, `hover`, `pressed` | Selected tools, highlighted menu rows and interactive controls. Hover and pressed fall back to selection |
| `welcome`, `nav`, `card`, `card_hover` | Start screen background, sidebar, template cards. Card hover falls back to card |
| `gutter` | Menu icon column |

Unspecified surfaces use the existing widget drawing. Colors accept RGB or
RGBA hex in short or long form. Supply one solid color or up to 16 colors
for a gradient. Optional stops must increase strictly from 0.0 to 1.0,
one per color. A brush can have a top `rim`, a `bottom` line, a `border`,
and a `radius` in points for that border and solid fills. Gradient meshes
are rectangular. The painter clips them to the target control.

Optional `trails` add up to eight feathered curves. Each has `color`, a
vertical `shift` from −1 to 1, a `slope` from −2 to 2 and a positive half-width
`width` up to 1. Values are fractions of the surface height. Use the alpha
channel to control intensity.

Additional colors in `[chrome]` are `window_border`, `control_border`,
`hover_border`, `open_border`, `open_fill`, `card_rim` and `card_divider`.
The system title bar option applies on Linux and Windows. Under Hyprland,
Rustudio keeps its integrated window controls even when a theme requests
a native frame. This leaves the saved preference intact for KDE. The existing
`RUSTUDIO_NATIVE_TITLEBAR` environment override still forces native controls.
Your desktop provides any actual translucent outer frame.

## Icon pack file

Add quoted keys under the existing icon pack's `[ui]` table. Image paths are
relative to the package root. A dot inside the quotes is part of the key.

```toml
id = "example.citrus"
name = "Citrus tools"
[ui]
"ribbon.tool_move" = { image = "icons/move.png", glyph = "arrows-move", color = "#ad3b08" }
"tool.transform" = { image = "icons/transform.png" }
"strip.player-play-filled" = { glyph = "player-play-filled", color = "#287034" }
"menu.new" = { glyph = "file-plus", color = "#12552a" }
```

- `ribbon.<action>` uses the command passed to the ribbon in `src/studio_ribbon.rs`.
  An explicit override takes priority over runtime Studio artwork.
- `tool.<icon>` uses the fallback icon name for a tool lacking a resolved
  action image. `strip.<icon>` addresses the test strip.
- `menu.<action>` uses the third argument of `I(...)` in `src/studio_ui.rs`.
  A check mark takes priority when a command is checked.

Full-color images retain their colors and dim when disabled. A missing or
undecodable bitmap falls back to its glyph and optional tint, then to the
normal Studio, plugin or editor drawing. Changes use the existing icon pack
revision and cache. A Studio class atlas remains a separate runtime resource.

## Packaging and testing

Zip the contents with `addon.toml` at the root using stored or Deflate entries.
Keep the same ID to upgrade a package. For an isolated preview set both
`RUSTUDIO_ADDONS_DIR` and `RUSTUDIO_SETTINGS_FILE` and use `--with-addons`.
Check a second theme ID, a menu, the start page, and `--no-addons`. Use a
compositor screenshot to check native decorations.
