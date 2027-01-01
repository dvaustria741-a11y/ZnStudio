# Blender in ZenStudio (rustudio)

An AI connected to the rustudio MCP endpoint can drive a Blender, build models and VFX meshes
there, and send them straight into the **open place**. Use it for things that are hard to make
from parts in Studio. The AI only touches Blender when the person turns it on and asks.

```
AI client ──MCP (one endpoint URL)──▶ rustudio (phone / tablet / desktop)
                                         ▲   │ live scene shown in the fullscreen Blender viewer
 Blender add-on (a computer) ──same URL──┘   └─ blender_import: upload GLB + make MeshPart in the open place
```

Blender cannot run on a phone, so it runs on a PC or server. The add-on connects **outward** to the same
MCP URL (it is just another MCP client), so there is no port forwarding and it works through the mobile
relay the same way as on the desktop server.

## Phone only (no computer)

Blender runs headless in GitHub's cloud and connects to your MCP URL:

1. rustudio: MCP > Permissions > turn on **Blender**, plus **Edit the place** and **Open and save places**.
2. GitHub (mobile browser or app): repo > Actions > **Blender Cloud** > Run workflow. Paste the endpoint URL and
   token from MCP > Connect, choose minutes (max 340), Run. Use "selftest" to just check Blender works there.
3. About a minute later the MCP > **Blender** tab shows Connected. Press the **Blender** button in the top bar for the viewer. Ask the AI for models.

The cloud Blender has no screen, so views are software (Workbench) renders and the scene lives only for that run
(models you import are uploaded to Roblox and placed, so they stay). The endpoint must be reachable from the
internet (the mobile relay URL is).

## Set up with a computer

1. rustudio: MCP > Permissions > turn on **Blender (3D models and VFX)**. It is off by default.
   Importing also needs **Edit the place** and **Open and save places**, and a signed-in Roblox account
   (the mesh is uploaded with it).
2. Blender: Edit > Preferences > Add-ons > Install... > `blender_addon/zenstudio_bridge.py`, enable it.
3. In Blender's 3D View sidebar (N) > **ZenStudio**: paste the endpoint URL and token from rustudio's
   MCP > Connect tab, press **Connect**. Over the mobile relay, use the relay URL and token the app shows.
4. MCP > **Blender** tab in rustudio shows the connection; the **Blender** button in the top bar (visible while the Blender tool group is on) opens the viewer.

## Tools (group `blender`)

| Tool | What it does |
|---|---|
| `blender_status` | Connected? Blender version, open file, frame age |
| `blender_execute` | Run Python (`bpy`) in Blender, returns stdout + last expression |
| `blender_scene` | Objects, dimensions, triangles, materials, selection |
| `blender_view` | JPEG of the viewport (view, shading, framing options) |
| `blender_export` | Export objects to a `.glb` on the rustudio device |
| `blender_import` | Export, upload to Roblox and create an anchored MeshPart in the open place |
| `blender_place_mesh` | Same upload and MeshPart step for an existing model file (Edit group) |

`blender_import` joins copies of the objects into one mesh centred on the origin (the scene is left
untouched), exports GLB (Y up), uploads it, and creates a MeshPart in `Workspace` (or `parent`) at
`position` (default: 25 studs in front of the editor camera), `Anchored`, sized from the bounding box
times `scale` (default 1 stud per Blender unit; pass `size` to set it).

## Texturing (for AI clients)

`blender_execute` preloads a helper called `zs` (and `np`). `zs.help()` prints the cheat sheet.

```python
img = zs.fetch("https://example.com/brick.png")          # or zs.image_from_b64(b64, "name")
zs.unwrap(["Wall"], method="smart")                       # smart | cube | sphere | cylinder | angle | lightmap
zs.material("Brick", image=img, scale=(3, 3), roughness=0.8, assign="Wall")
zs.procedural("Rust", "noise", colors=((.2,.1,.05),(.6,.3,.1)), assign="Barrel")
zs.bake(["Wall", "Barrel"], maps=("color", "normal"), size=1024)   # one texture per mesh
```

Check with `blender_view(shading="material")` (image textures), `shading="rendered"` (Cycles) or
`blender_view(image="Wall_color")` / `zs.uv_layout("Wall")` for the flat image. Roblox takes one
texture per mesh, so bake before `blender_import`; the GLB carries the baked image and the MeshPart gets
it as its TextureID. Works in headless cloud Blender too (no GPU needed). The fullscreen viewer shows
image textures live (UVs plus each material's Base Color image, shrunk to 512 px, up to 16 images; the
Mapping scale/offset that `zs.material` adds is honoured). Procedural materials show as their flat colour
until baked. "Render shot" gives the full Blender material look.

## The fullscreen viewer

The **Blender** button in the top bar (left of MCP; on phones: the menu) opens a fullscreen, movable 3D view of
the Blender scene standing on a baseplate with a grid and X/Y axes, like Roblox Studio.

- The add-on sends the scene's triangles (with smooth normals and material colours) whenever it changes, so the
  view is drawn here and the camera follows your finger with no round trip to Blender. It works with the cloud
  Blender too (no screen or GPU needed).
- **Move:** drag to orbit, two fingers to pan, pinch to zoom, double-tap to frame the scene. On touch screens a
  joystick flies the camera and two buttons go up and down; with a keyboard use W A S D Q E, scroll to zoom,
  right/middle or Shift+drag to pan.
- **Views** gives Front/Back/Left/Right/Top/Bottom; **Persp/Ortho** switches the projection.
- **Render shot** asks Blender for its own 1920 px render of its current view and shows it fullscreen (**3D view**
  returns). **Refresh** pulls the scene again.
- Scenes over 150,000 triangles are cut and the bottom label says how many were left out. Materials show their
  Principled base colour, or the viewport colour; textures are not drawn here.

## Limits

- Placement is in **edit mode** of the open place (stop Play first). Team Create places also need the
  live group on, like any edit.
- The default position is in front of the editor camera, not a player's character.
- Meshes are static. Skinned or animated Blender content, and particle effects, are not converted;
  for particles, build textures/flipbooks in Blender and use a ParticleEmitter in the place.
- `blender_execute` runs arbitrary Python on the Blender computer. The group is off by default, the
  add-on has an "Allow Python from AI" switch, and "Confirmation Prompt" in rustudio applies.
- Uploads go through your Roblox account and may be moderated or cost nothing but quota; check results.
