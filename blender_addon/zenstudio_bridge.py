bl_info = {
    "name": "ZenStudio Bridge",
    "author": "ZenStudio",
    "version": (1, 3, 0),
    "blender": (3, 6, 0),
    "location": "3D View > Sidebar > ZenStudio",
    "description": "Lets an AI connected to your ZenStudio (rustudio) MCP endpoint build in Blender, shows the "
                   "scene live in ZenStudio's fullscreen 3D viewer, and sends finished models into the open place.",
    "category": "Import-Export",
}

# Blender runs on a computer; ZenStudio (the phone/tablet/desktop app) is the MCP server. This add-on is
# just another MCP client of the SAME endpoint URL: it long-polls `blender_bridge_poll` for commands and
# answers with `blender_bridge_result` / `_chunk` / `_frame`. Nothing listens on this computer, so no
# port forwarding is needed. The "Blender" tool group must be on in ZenStudio (top bar > MCP > Permissions).

import ast
import base64
import contextlib
import io
import json
import os
import queue
import struct
import tempfile
import threading
import time
import traceback
import urllib.error
import urllib.request
import zlib

import bpy
import numpy as np
from bpy.props import BoolProperty, StringProperty
from mathutils import Matrix, Vector

CHUNK = 384 * 1024          # raw bytes per file chunk
FRAME_EVERY = 0.8           # seconds between live scene pushes at most
SCENE_TRIS = 150000         # triangles per live push (a bigger scene is cut and says so)
PART = 160 * 1024           # base64 characters per scene part

_state = {
    "thread": None, "stop": threading.Event(), "status": "Disconnected", "last": "",
    "jobs": queue.Queue(), "dirty": True, "last_frame": 0.0, "scenes": queue.Queue(maxsize=1),
    "busy": False, "sid": 0,
}


# ----------------------------------------------------------------------------------------- preferences
class ZSPrefs(bpy.types.AddonPreferences):
    bl_idname = __name__
    endpoint: StringProperty(name="Endpoint URL", description="The MCP endpoint URL shown in ZenStudio (Connect tab)", default="")
    token: StringProperty(name="Token", description="The MCP token from ZenStudio (leave empty if none)", default="", subtype="PASSWORD")
    allow_execute: BoolProperty(name="Allow Python from AI", description="Let the AI run Python in this Blender", default=True)
    live_view: BoolProperty(name="Live view", description="Send the scene geometry so ZenStudio can show a movable 3D view of what is being built", default=True)

    def draw(self, context):
        col = self.layout.column()
        col.prop(self, "endpoint")
        col.prop(self, "token")
        col.prop(self, "allow_execute")
        col.prop(self, "live_view")


HEADLESS_PREFS = None  # set by blender_addon/headless_runner.py (Blender as a module, no UI)


def prefs():
    if HEADLESS_PREFS is not None:
        return HEADLESS_PREFS
    return bpy.context.preferences.addons[__name__].preferences


# ----------------------------------------------------------------------------------------- MCP client
class Gone(Exception):
    pass


def _post(url, token, body, session=None, timeout=60):
    headers = {"Content-Type": "application/json", "Accept": "application/json, text/event-stream",
               # Cloudflare-fronted relays reject urllib's default agent with 403
               "User-Agent": "ZenStudio-Blender/1.0 (+https://github.com/dvaustria741-a11y/ZnStudio)"}
    if token:
        headers["Authorization"] = "Bearer " + token
    if session:
        headers["Mcp-Session-Id"] = session
    req = urllib.request.Request(url, data=json.dumps(body).encode(), headers=headers, method="POST")
    try:
        with urllib.request.urlopen(req, timeout=timeout) as r:
            raw = r.read().decode("utf-8", "replace")
            sid = r.headers.get("Mcp-Session-Id")
            ctype = r.headers.get("Content-Type", "")
    except urllib.error.HTTPError as e:
        body_text = ""
        try:
            body_text = e.read().decode("utf-8", "replace")[:160].replace("\n", " ")
        except Exception:
            pass
        if e.code == 401:
            raise Gone("401: wrong token, or the ZenStudio app is not online on this relay URL")
        if e.code in (403, 429):
            raise Gone("%d: blocked/limited by the relay: %s" % (e.code, body_text))
        raise RuntimeError("HTTP %d: %s" % (e.code, body_text))
    if not raw.strip():
        return None, sid
    if "event-stream" in ctype:
        data = [l[5:].strip() for l in raw.splitlines() if l.startswith("data:")]
        raw = data[-1] if data else "{}"
    return json.loads(raw), sid


class Client:
    def __init__(self, url, token):
        self.url, self.token, self.session, self.n = url, token, None, 0
        self._lock = threading.Lock()

    def start(self):
        res, self.session = _post(self.url, self.token, {
            "jsonrpc": "2.0", "id": self._id(), "method": "initialize",
            "params": {"protocolVersion": "2025-03-26", "capabilities": {},
                       "clientInfo": {"name": "ZenStudio Blender add-on", "version": "1.0"}}}, None)
        _post(self.url, self.token, {"jsonrpc": "2.0", "method": "notifications/initialized"}, self.session)

    def _id(self):
        with self._lock:
            self.n += 1
            return self.n

    def call(self, name, args, timeout=60):
        res, _ = _post(self.url, self.token, {
            "jsonrpc": "2.0", "id": self._id(), "method": "tools/call",
            "params": {"name": name, "arguments": args}}, self.session, timeout)
        if res is None:
            raise RuntimeError("empty reply")
        if "error" in res:
            raise RuntimeError(res["error"].get("message", "MCP error"))
        r = res["result"]
        text = next((c.get("text", "") for c in r.get("content", []) if c.get("type") == "text"), "")
        if r.get("isError"):
            raise RuntimeError(text or "tool error")
        return text


def _info():
    return {"version": bpy.app.version_string, "file": bpy.data.filepath or "", "scene": bpy.context.scene.name if bpy.context.scene else ""}


def _worker(url, token):
    stop = _state["stop"]
    backoff = 2
    while not stop.is_set():
        try:
            _state["status"] = "Connecting..."
            c = Client(url, token)
            c.start()
            _state["status"] = "Connected"
            backoff = 2
            link_up = threading.Event()
            threading.Thread(target=_pusher, args=(c, stop, link_up), daemon=True).start()
            _state["dirty"] = True
            while not stop.is_set():
                text = c.call("blender_bridge_poll", {"info": _info()}, timeout=45)
                cmd = (json.loads(text) if text else {}).get("cmd")
                if cmd:
                    _run_command(c, cmd)
        except Gone as e:
            _state["status"] = str(e)
            _end_link()
            stop.wait(45)  # the relay rate-limits failed logins
        except Exception as e:  # network, group off, relay restart...
            msg = str(e)
            _state["status"] = ("ZenStudio: " + msg[:120]) if "tool group is off" in msg else "Retrying: " + msg[:100]
            _end_link()
            stop.wait(backoff)
            backoff = min(backoff * 2, 20)
    _state["status"] = "Disconnected"


def _run_command(c, cmd):
    cid, op, args = cmd["id"], cmd["op"], cmd.get("args") or {}
    _state["last"] = op
    job = {"op": op, "args": args, "done": threading.Event(), "out": None}
    _state["jobs"].put(job)
    if not job["done"].wait(170):
        c.call("blender_bridge_result", {"id": cid, "ok": False, "error": "Blender took too long (is a dialog open?)"})
        return
    out = job["out"]
    if out.get("error"):
        c.call("blender_bridge_result", {"id": cid, "ok": False, "error": out["error"]})
        return
    result, file = out["result"], out.get("file")
    if file:
        name, data = file
        for i in range(0, max(len(data), 1), CHUNK):
            piece = data[i:i + CHUNK]
            c.call("blender_bridge_chunk", {"id": cid, "name": name, "data": base64.b64encode(piece).decode(),
                                             "last": i + CHUNK >= len(data)}, timeout=120)
    if "data" in result and op == "capture":
        pass  # the image is in the result itself
    c.call("blender_bridge_result", {"id": cid, "ok": True, "result": result}, timeout=60)


_link = {"up": None}


def _end_link():
    """Stops the pusher thread of the connection that just ended."""
    ev = _link.get("up")
    if ev is not None:
        ev.set()
    _state["tex_sent"] = set()  # a new link starts with a viewer that has no textures


def _pusher(c, stop, link_up):
    """Sends queued scene pushes on its own thread: the command thread sits in a 20 s long-poll."""
    _link["up"] = link_up
    while not stop.is_set() and not link_up.is_set():
        try:
            msgs = _state["scenes"].get(timeout=0.4)
        except queue.Empty:
            continue
        try:
            for m in msgs:
                c.call("blender_bridge_scene", m, timeout=60)
        except Gone:
            return
        except Exception:
            _state["dirty"] = True  # try again with fresh geometry



# ----------------------------------------------------------------------------------------- texturing helper
_MESH_TYPES = {"MESH", "CURVE", "SURFACE", "FONT", "META"}
_PROC_NODES = {"TEX_NOISE", "TEX_VORONOI", "TEX_BRICK", "TEX_CHECKER", "TEX_WAVE", "TEX_MUSGRAVE", "TEX_MAGIC",
               "TEX_GRADIENT", "TEX_WHITE_NOISE"}

ZS_HELP = """zs: texturing helpers (preloaded in blender_execute). Units: metres, Z up. Everything returns the
Blender data it made, so you can keep using it.

IMAGES
  zs.fetch(url_or_path, name=None)        -> Image   download http(s) (<=64 MB) or load a file; packed into the .blend
  zs.image_from_b64(b64, name, ext="png") -> Image   an image you generated yourself
  zs.new_image(name, w=1024, h=1024, color=(.8,.8,.8,1), alpha=False) -> Image
  zs.save(image, path=None) -> path       writes a PNG/JPG (default: temp folder)
  zs.textures() -> list                   every image: name, size, users, source
MATERIALS
  zs.material(name, color=(r,g,b)|None, image=None, normal=None, roughness=0.5|None, metallic=0.0|None,
              rough_map=None, metal_map=None, emission=None, emission_strength=1.0, alpha_map=None,
              scale=(1,1), offset=(0,0), uv_map=None, assign=None, double_sided=True) -> Material
      image/normal/rough_map/metal_map/alpha_map take an Image, an image name, a path or an http(s) URL.
      `scale` tiles the texture. `assign` takes an object name/object or a list.
  zs.procedural(name, kind, colors=((.1,.1,.1),(.9,.9,.9)), scale=5.0, detail=8.0, bump=0.0, assign=None) -> Material
      kind: checker | bricks | noise | voronoi | wood | marble. Procedural nodes are NOT exported to Roblox:
      run zs.bake(...) afterwards.
  zs.assign(objects, material, slot=None)  -> number of objects   (slot=None: replaces all slots)
UVS
  zs.unwrap(objects=None, method="smart", margin=0.02, angle=66)   smart | cube | sphere | cylinder | angle | lightmap
  zs.uv_layout(obj, size=1024) -> image name   draw the UV layout; look at it with blender_view(image=name)
BAKING (procedural / many materials -> ONE texture per mesh, which is what Roblox imports)
  zs.bake(objects=None, maps=("color",), size=1024, samples=16, margin=16, unwrap="auto", apply=True)
      -> {object name: {"color": Image, "normal": Image, ...}}
      maps: color | normal | roughness | emit | ao. unwrap="auto" unwraps only meshes without UVs.
      apply=True replaces the object's materials with one simple material using the baked images.

WORKFLOW: build mesh -> zs.unwrap -> zs.material / zs.procedural -> blender_view(shading="material" or "rendered")
-> zs.bake -> blender_view(image="<name>_color") to check the texture -> blender_import.
"""


class _ZS:
    help_text = ZS_HELP

    def help(self):
        print(ZS_HELP)
        return ZS_HELP

    # ---- helpers
    def _objs(self, objects):
        if objects is None:
            objs = list(bpy.context.selected_objects) or [o for o in bpy.context.scene.objects if o.type in _MESH_TYPES]
        elif isinstance(objects, (str, bpy.types.Object)):
            objs = [objects]
        else:
            objs = list(objects)
        out = []
        for o in objs:
            ob = bpy.data.objects[o] if isinstance(o, str) else o
            if ob.type in _MESH_TYPES:
                out.append(ob)
        return out

    def _tmpdir(self):
        d = os.path.join(tempfile.gettempdir(), "zs_tex")
        os.makedirs(d, exist_ok=True)
        return d

    def _img(self, src, name=None):
        """An Image from an Image, a datablock name, a file path or an http(s) URL."""
        if src is None:
            return None
        if isinstance(src, bpy.types.Image):
            return src
        if isinstance(src, str):
            if src in bpy.data.images:
                return bpy.data.images[src]
            return self.fetch(src, name)
        raise TypeError("Expected an Image, an image name, a path or a URL, got %r" % (src,))

    def _set_cs(self, img, non_color):
        try:
            img.colorspace_settings.name = "Non-Color" if non_color else "sRGB"
        except Exception:
            pass

    # ---- images
    def fetch(self, src, name=None):
        path = src
        if src.lower().startswith(("http://", "https://")):
            import hashlib
            ext = os.path.splitext(src.split("?")[0])[1].lower()
            ext = ext if ext in (".png", ".jpg", ".jpeg", ".webp", ".exr", ".hdr", ".tga", ".bmp", ".tif", ".tiff") else ".png"
            path = os.path.join(self._tmpdir(), hashlib.sha1(src.encode()).hexdigest()[:16] + ext)
            if not os.path.exists(path):
                req = urllib.request.Request(src, headers={"User-Agent": "ZenStudio-Blender/1.1"})
                with urllib.request.urlopen(req, timeout=60) as r, open(path + ".part", "wb") as f:
                    total = 0
                    while True:
                        chunk = r.read(1 << 16)
                        if not chunk:
                            break
                        total += len(chunk)
                        if total > 64 << 20:
                            f.close()
                            os.remove(path + ".part")
                            raise ValueError("Image is bigger than 64 MB")
                        f.write(chunk)
                os.replace(path + ".part", path)
        elif not os.path.exists(path):
            raise FileNotFoundError("No image file at %s" % path)
        img = bpy.data.images.load(path, check_existing=True)
        if name:
            img.name = name
        try:
            img.pack()
        except Exception:
            pass
        return img

    def image_from_b64(self, b64, name, ext="png"):
        path = os.path.join(self._tmpdir(), "".join(c if c.isalnum() or c in "-_" else "_" for c in name) + "." + ext.lstrip("."))
        with open(path, "wb") as f:
            f.write(base64.b64decode(b64))
        img = bpy.data.images.load(path, check_existing=False)
        img.name = name
        img.pack()
        return img

    def new_image(self, name, w=1024, h=1024, color=(0.8, 0.8, 0.8, 1.0), alpha=False):
        c = tuple(color) + (1.0,) * (4 - len(color))
        img = bpy.data.images.new(name, int(w), int(h), alpha=alpha)
        img.generated_color = c
        return img

    def save(self, image, path=None):
        img = self._img(image)
        if path is None:
            path = os.path.join(self._tmpdir(), "".join(ch if ch.isalnum() or ch in "-_" else "_" for ch in img.name) + ".png")
        sc = bpy.context.scene
        keep = sc.view_settings.view_transform
        try:
            sc.view_settings.view_transform = "Standard"
            img.save_render(path, scene=sc)
        finally:
            sc.view_settings.view_transform = keep
        return path

    def textures(self):
        out = []
        for im in bpy.data.images:
            if im.name in ("Render Result", "Viewer Node"):
                continue
            out.append({"name": im.name, "size": [im.size[0], im.size[1]], "users": im.users,
                        "source": im.source, "file": im.filepath or None, "packed": bool(im.packed_file),
                        "colorspace": im.colorspace_settings.name})
        return out

    # ---- materials
    def _principled(self, nt):
        for n in nt.nodes:
            if n.type == "BSDF_PRINCIPLED":
                return n
        return None

    def material(self, name, color=None, image=None, normal=None, roughness=0.5, metallic=0.0, rough_map=None,
                 metal_map=None, emission=None, emission_strength=1.0, alpha_map=None, scale=(1, 1), offset=(0, 0),
                 uv_map=None, assign=None, double_sided=True):
        mat = bpy.data.materials.get(name) or bpy.data.materials.new(name)
        mat.use_nodes = True
        nt = mat.node_tree
        nt.nodes.clear()
        out = nt.nodes.new("ShaderNodeOutputMaterial")
        out.location = (600, 0)
        bsdf = nt.nodes.new("ShaderNodeBsdfPrincipled")
        bsdf.location = (300, 0)
        nt.links.new(bsdf.outputs["BSDF"], out.inputs["Surface"])
        if color is not None:
            c = tuple(color) + (1.0,) * (4 - len(color))
            bsdf.inputs["Base Color"].default_value = c
            mat.diffuse_color = c
        if roughness is not None:
            bsdf.inputs["Roughness"].default_value = float(roughness)
        if metallic is not None:
            bsdf.inputs["Metallic"].default_value = float(metallic)
        tc = nt.nodes.new("ShaderNodeTexCoord")
        tc.location = (-900, 0)
        src = tc.outputs["UV"]
        if uv_map:
            um = nt.nodes.new("ShaderNodeUVMap")
            um.uv_map = uv_map
            um.location = (-900, -160)
            src = um.outputs["UV"]
        coord = src
        if tuple(scale) != (1, 1) or tuple(offset) != (0, 0):
            mp = nt.nodes.new("ShaderNodeMapping")
            mp.location = (-700, 0)
            mp.inputs["Scale"].default_value = (scale[0], scale[1], 1.0)
            mp.inputs["Location"].default_value = (offset[0], offset[1], 0.0)
            nt.links.new(src, mp.inputs["Vector"])
            coord = mp.outputs["Vector"]
        y = [300]

        def tex(img_src, non_color):
            im = self._img(img_src)
            self._set_cs(im, non_color)
            n = nt.nodes.new("ShaderNodeTexImage")
            n.image = im
            n.location = (-450, y[0])
            y[0] -= 300
            nt.links.new(coord, n.inputs["Vector"])
            return n

        if image is not None:
            n = tex(image, False)
            nt.links.new(n.outputs["Color"], bsdf.inputs["Base Color"])
            nt.nodes.active = n  # Workbench "texture" shading shows the active image node
        if normal is not None:
            n = tex(normal, True)
            nm = nt.nodes.new("ShaderNodeNormalMap")
            nm.location = (0, -300)
            nt.links.new(n.outputs["Color"], nm.inputs["Color"])
            nt.links.new(nm.outputs["Normal"], bsdf.inputs["Normal"])
        if rough_map is not None:
            n = tex(rough_map, True)
            nt.links.new(n.outputs["Color"], bsdf.inputs["Roughness"])
        if metal_map is not None:
            n = tex(metal_map, True)
            nt.links.new(n.outputs["Color"], bsdf.inputs["Metallic"])
        if alpha_map is not None:
            n = tex(alpha_map, True)
            nt.links.new(n.outputs["Color"], bsdf.inputs["Alpha"])
            try:
                mat.blend_method = "BLEND"
            except Exception:
                pass
        if emission is not None:
            e = bsdf.inputs.get("Emission Color") or bsdf.inputs.get("Emission")
            if isinstance(emission, (tuple, list)):
                e.default_value = tuple(emission) + (1.0,) * (4 - len(emission))
            else:
                n = tex(emission, False)
                nt.links.new(n.outputs["Color"], e)
            bsdf.inputs["Emission Strength"].default_value = float(emission_strength)
        try:
            mat.use_backface_culling = not double_sided
        except Exception:
            pass
        if assign is not None:
            self.assign(assign, mat)
        return mat

    def procedural(self, name, kind, colors=((0.08, 0.08, 0.08), (0.9, 0.9, 0.9)), scale=5.0, detail=8.0, bump=0.0,
                   assign=None):
        kind = kind.lower()
        mat = self.material(name, color=colors[0], roughness=0.6)
        nt = mat.node_tree
        bsdf = self._principled(nt)
        tc = next(n for n in nt.nodes if n.type == "TEX_COORD")
        c0 = tuple(colors[0]) + (1.0,) * (4 - len(colors[0]))
        c1 = tuple(colors[1]) + (1.0,) * (4 - len(colors[1]))
        mp = nt.nodes.new("ShaderNodeMapping")
        mp.location = (-700, 0)
        nt.links.new(tc.outputs["UV"] if kind not in ("wood", "marble") else tc.outputs["Object"], mp.inputs["Vector"])
        fac = None
        color_out = None
        if kind == "checker":
            n = nt.nodes.new("ShaderNodeTexChecker")
            n.inputs["Scale"].default_value = scale
            n.inputs["Color1"].default_value = c0
            n.inputs["Color2"].default_value = c1
            nt.links.new(mp.outputs["Vector"], n.inputs["Vector"])
            color_out, fac = n.outputs["Color"], n.outputs["Fac"]
        elif kind == "bricks":
            n = nt.nodes.new("ShaderNodeTexBrick")
            n.inputs["Scale"].default_value = scale
            n.inputs["Color1"].default_value = c1
            n.inputs["Color2"].default_value = tuple(x * 0.8 for x in c1[:3]) + (1.0,)
            n.inputs["Mortar"].default_value = c0
            nt.links.new(mp.outputs["Vector"], n.inputs["Vector"])
            color_out, fac = n.outputs["Color"], n.outputs["Fac"]
        elif kind in ("noise", "voronoi", "wood", "marble"):
            if kind == "voronoi":
                n = nt.nodes.new("ShaderNodeTexVoronoi")
                n.inputs["Scale"].default_value = scale
                nt.links.new(mp.outputs["Vector"], n.inputs["Vector"])
                f = n.outputs["Distance"]
            elif kind == "noise":
                n = nt.nodes.new("ShaderNodeTexNoise")
                n.inputs["Scale"].default_value = scale
                n.inputs["Detail"].default_value = detail
                nt.links.new(mp.outputs["Vector"], n.inputs["Vector"])
                f = n.outputs["Fac"]
            else:  # wood / marble: waves distorted by noise
                n = nt.nodes.new("ShaderNodeTexWave")
                n.wave_type = "BANDS" if kind == "marble" else "RINGS"
                n.inputs["Scale"].default_value = scale
                n.inputs["Distortion"].default_value = 6.0 if kind == "marble" else 3.0
                n.inputs["Detail"].default_value = min(detail, 8.0)
                nt.links.new(mp.outputs["Vector"], n.inputs["Vector"])
                f = n.outputs["Fac"]
            ramp = nt.nodes.new("ShaderNodeValToRGB")
            ramp.location = (-300, 0)
            ramp.color_ramp.elements[0].color = c0
            ramp.color_ramp.elements[1].color = c1
            nt.links.new(f, ramp.inputs["Fac"])
            color_out, fac = ramp.outputs["Color"], f
        else:
            raise ValueError("kind must be checker, bricks, noise, voronoi, wood or marble")
        nt.links.new(color_out, bsdf.inputs["Base Color"])
        if bump:
            b = nt.nodes.new("ShaderNodeBump")
            b.inputs["Strength"].default_value = float(bump)
            nt.links.new(fac, b.inputs["Height"])
            nt.links.new(b.outputs["Normal"], bsdf.inputs["Normal"])
        if assign is not None:
            self.assign(assign, mat)
        return mat

    def assign(self, objects, material, slot=None):
        mat = bpy.data.materials[material] if isinstance(material, str) else material
        n = 0
        for ob in self._objs(objects):
            if ob.type == "META":
                continue
            data = ob.data
            if slot is None:
                data.materials.clear()
                data.materials.append(mat)
            else:
                while len(data.materials) <= slot:
                    data.materials.append(None)
                data.materials[slot] = mat
            n += 1
        return n

    # ---- UVs
    def _only(self, ob):
        for o in bpy.context.view_layer.objects:
            o.select_set(False)
        ob.select_set(True)
        bpy.context.view_layer.objects.active = ob

    def unwrap(self, objects=None, method="smart", margin=0.02, angle=66.0):
        import math
        done = []
        for ob in self._objs(objects):
            if ob.type != "MESH":
                continue
            self._only(ob)
            if bpy.context.object.mode != "OBJECT":
                bpy.ops.object.mode_set(mode="OBJECT")
            bpy.ops.object.mode_set(mode="EDIT")
            try:
                bpy.ops.mesh.select_all(action="SELECT")
                if method == "smart":
                    bpy.ops.uv.smart_project(angle_limit=math.radians(angle), island_margin=margin)
                elif method == "cube":
                    bpy.ops.uv.cube_project(cube_size=1.0)
                elif method == "sphere":
                    bpy.ops.uv.sphere_project()
                elif method == "cylinder":
                    bpy.ops.uv.cylinder_project()
                elif method == "angle":
                    bpy.ops.uv.unwrap(method="ANGLE_BASED", margin=margin)
                elif method == "lightmap":
                    bpy.ops.uv.lightmap_pack(PREF_MARGIN_DIV=max(margin, 0.01))
                else:
                    raise ValueError("method must be smart, cube, sphere, cylinder, angle or lightmap")
            finally:
                bpy.ops.object.mode_set(mode="OBJECT")
            done.append(ob.name)
        return done

    def uv_layout(self, obj, size=1024):
        """Draws the UV edges (no GPU needed, works in headless Blender)."""
        ob = self._objs(obj)[0]
        if ob.type != "MESH":
            raise ValueError("uv_layout needs a mesh")
        if not ob.data.uv_layers:
            self.unwrap(ob)
        me, n = ob.data, int(size)
        uv = np.empty(len(me.loops) * 2, dtype=np.float32)
        me.uv_layers.active.uv.foreach_get("vector", uv)
        uv = uv.reshape(-1, 2)
        buf = np.zeros((n, n, 4), dtype=np.float32)
        buf[..., :3] = 0.08
        buf[..., 3] = 1.0
        for k in range(0, n + 1, n // 8):  # light 1/8 grid
            j = min(k, n - 1)
            buf[j, :, :3] = 0.16
            buf[:, j, :3] = 0.16
        for poly in me.polygons:
            ids = list(poly.loop_indices)
            for i in range(len(ids)):
                p0, p1 = uv[ids[i]], uv[ids[(i + 1) % len(ids)]]
                steps = int(max(abs(p1[0] - p0[0]), abs(p1[1] - p0[1])) * n) + 2
                t = np.linspace(0.0, 1.0, steps)
                x = np.clip(((p0[0] + (p1[0] - p0[0]) * t) * (n - 1)).astype(int), 0, n - 1)
                y = np.clip(((p0[1] + (p1[1] - p0[1]) * t) * (n - 1)).astype(int), 0, n - 1)
                buf[y, x, :3] = (0.35, 0.85, 1.0)
        name = "UV_" + ob.name
        old = bpy.data.images.get(name)
        if old is not None:
            bpy.data.images.remove(old)
        img = bpy.data.images.new(name, n, n, alpha=False)
        img.pixels.foreach_set(buf.ravel())
        img.pack()
        return img.name

    # ---- baking
    def bake(self, objects=None, maps=("color",), size=1024, samples=16, margin=16, unwrap="auto", apply=True):
        sc = bpy.context.scene
        kinds = {"color": ("DIFFUSE", {"COLOR"}, False), "normal": ("NORMAL", set(), True),
                 "roughness": ("ROUGHNESS", set(), True), "emit": ("EMIT", set(), False), "ao": ("AO", set(), True)}
        for m in maps:
            if m not in kinds:
                raise ValueError("maps may contain color, normal, roughness, emit, ao")
        saved_engine = sc.render.engine
        results = {}
        try:
            sc.render.engine = "CYCLES"
            try:
                sc.cycles.device = "CPU"
            except Exception:
                pass
            sc.cycles.samples = int(samples)
            for ob in self._objs(objects):
                if ob.type != "MESH":
                    continue
                if unwrap is True or (unwrap == "auto" and not ob.data.uv_layers):
                    self.unwrap(ob)
                if not ob.data.materials:
                    ob.data.materials.append(bpy.data.materials.new(ob.name + "_mat"))
                for i, sl in enumerate(ob.material_slots):
                    if sl.material is None:
                        ob.data.materials[i] = bpy.data.materials.new(ob.name + "_mat")
                made = {}
                for m in maps:
                    btype, passes, non_color = kinds[m]
                    img = bpy.data.images.new("%s_%s" % (ob.name, m), int(size), int(size), alpha=False)
                    self._set_cs(img, non_color)
                    temps = []
                    for sl in ob.material_slots:
                        nt = sl.material.node_tree if sl.material and sl.material.use_nodes else None
                        if nt is None:
                            sl.material.use_nodes = True
                            nt = sl.material.node_tree
                        n = nt.nodes.new("ShaderNodeTexImage")
                        n.image = img
                        nt.nodes.active = n
                        temps.append((nt, n))
                    self._only(ob)
                    try:
                        kw = dict(type=btype, margin=int(margin), use_clear=True)
                        if passes:
                            kw["pass_filter"] = passes
                        if btype == "NORMAL":
                            kw["normal_space"] = "TANGENT"
                        bpy.ops.object.bake(**kw)
                    finally:
                        for nt, n in temps:
                            nt.nodes.remove(n)
                    img.pack()
                    made[m] = img
                results[ob.name] = made
                if apply:
                    mat = self.material(ob.name + "_baked", color=None, image=made.get("color"), normal=made.get("normal"),
                                        rough_map=made.get("roughness"), roughness=None if "roughness" in made else 0.6,
                                        metallic=0.0, emission=made.get("emit"))
                    ob.data.materials.clear()
                    ob.data.materials.append(mat)
        finally:
            sc.render.engine = saved_engine
        return results


zs = _ZS()

# ----------------------------------------------------------------------------------------- main-thread work
def _pump():
    """Runs on Blender's main thread every 0.1 s: executes queued commands, schedules live frames."""
    try:
        job = _state["jobs"].get_nowait()
    except queue.Empty:
        job = None
    if job:
        _state["busy"] = True
        try:
            fn = HANDLERS.get(job["op"])
            if not fn:
                raise RuntimeError("Unknown Blender command " + job["op"])
            job["out"] = fn(job["args"])
        except Exception:
            job["out"] = {"error": traceback.format_exc(limit=6)}
        finally:
            _state["busy"] = False
            _state["dirty"] = True
            job["done"].set()
    elif (_state["thread"] and prefs().live_view and _state["dirty"] and not _state["busy"]
          and time.time() - _state["last_frame"] > FRAME_EVERY and _state["scenes"].empty()):
        _state["dirty"] = False
        _state["last_frame"] = time.time()
        try:
            _queue_scene()
        except Exception:
            pass
    return 0.1


def _mark_dirty(*_):
    _state["dirty"] = True


def _view3d():
    for win in bpy.context.window_manager.windows:
        for area in win.screen.areas:
            if area.type == "VIEW_3D":
                region = next((r for r in area.regions if r.type == "WINDOW"), None)
                if region:
                    return win, area, region, area.spaces.active
    return None


def _scene_info(_args):
    sc = bpy.context.scene
    objs = []
    for o in sc.objects:
        d = {"name": o.name, "type": o.type, "location": [round(v, 4) for v in o.location],
             "dimensions": [round(v, 4) for v in o.dimensions], "visible": o.visible_get(),
             "materials": [s.material.name for s in getattr(o, "material_slots", []) if s.material]}
        if o.type == "MESH":
            d["triangles"] = sum(len(p.vertices) - 2 for p in o.data.polygons)
        objs.append(d)
    return {"result": {"file": bpy.data.filepath, "scene": sc.name, "unit_scale": sc.unit_settings.scale_length,
                       "frame": [sc.frame_start, sc.frame_end, sc.frame_current],
                       "selected": [o.name for o in bpy.context.selected_objects],
                       "active": bpy.context.view_layer.objects.active.name if bpy.context.view_layer.objects.active else None,
                       "objects": objs[:500], "object_count": len(objs)}}


def _exec(args):
    if not prefs().allow_execute:
        return {"error": "Python from the AI is turned off in the add-on (Preferences > ZenStudio Bridge)."}
    code = args["code"]
    out = io.StringIO()
    result = None
    with contextlib.redirect_stdout(out), contextlib.redirect_stderr(out):
        tree = ast.parse(code)
        last = tree.body.pop() if tree.body and isinstance(tree.body[-1], ast.Expr) else None
        env = {"bpy": bpy, "zs": zs, "np": np, "__name__": "__main__"}
        exec(compile(tree, "<ai>", "exec"), env)
        if last is not None:
            result = eval(compile(ast.Expression(last.value), "<ai>", "eval"), env)
    text = out.getvalue()
    return {"result": {"stdout": text[-20000:], "result": None if result is None else repr(result)[:20000]}}


def _show_image(args):
    """blender_view(image="Name"): returns a Blender image datablock (a baked texture, a UV layout) as JPEG."""
    img = bpy.data.images.get(args["image"])
    if img is None:
        return {"error": "No image called %r. Images: %s" % (args["image"], ", ".join(i.name for i in bpy.data.images))}
    sc = bpy.context.scene
    path = os.path.join(tempfile.gettempdir(), "zenstudio_image.jpg")
    keep = (sc.render.image_settings.file_format, sc.render.image_settings.quality, sc.view_settings.view_transform)
    try:
        sc.render.image_settings.file_format, sc.render.image_settings.quality = "JPEG", 90
        sc.view_settings.view_transform = "Standard"
        img.save_render(path, scene=sc)
    finally:
        sc.render.image_settings.file_format, sc.render.image_settings.quality, sc.view_settings.view_transform = keep
    with open(path, "rb") as f:
        data = f.read()
    return {"data": base64.b64encode(data).decode(), "width": img.size[0], "height": img.size[1], "label": "image " + img.name}


def _capture(args):
    if args.get("image"):
        return _show_image(args)
    width = max(160, min(int(args.get("width") or 1280), 2560))
    height = max(90, min(int(args.get("height") or width * 9 // 16), 1600))
    sc = bpy.context.scene
    v3 = None if bpy.app.background else _view3d()  # no OpenGL context in background/cloud Blender
    path = os.path.join(tempfile.gettempdir(), "zenstudio_view.jpg")
    r = sc.render
    saved = (r.resolution_x, r.resolution_y, r.resolution_percentage, r.image_settings.file_format,
             r.image_settings.quality, r.image_settings.color_mode)
    label = ""
    try:
        r.resolution_x, r.resolution_y, r.resolution_percentage = width, height, 100
        r.image_settings.file_format, r.image_settings.quality, r.image_settings.color_mode = "JPEG", 92, "RGB"
        if v3:
            win, area, region, space = v3
            rv3d = space.region_3d
            keep = (rv3d.view_perspective, rv3d.view_location.copy(), rv3d.view_rotation.copy(), rv3d.view_distance,
                    space.shading.type)
            with bpy.context.temp_override(window=win, area=area, region=region):
                view = args.get("view") or "current"
                if view in ("front", "back", "left", "right", "top", "bottom"):
                    bpy.ops.view3d.view_axis(type=view.upper())
                elif view == "camera":
                    bpy.ops.view3d.view_camera()
                elif view == "perspective":
                    rv3d.view_perspective = "PERSP"
                if args.get("shading") in ("solid", "material", "rendered"):
                    space.shading.type = args["shading"].upper()
                if args.get("frame") == "selected" and bpy.context.selected_objects:
                    bpy.ops.view3d.view_selected()
                elif args.get("frame") == "all" or (view not in ("current", "camera") and args.get("frame") != "selected"):
                    bpy.ops.view3d.view_all()
                bpy.ops.render.opengl(view_context=True)
                label = "%s, %s" % (view, space.shading.type.title())
                if view != "current" or args.get("shading") or args.get("frame"):
                    rv3d.view_perspective, rv3d.view_location, rv3d.view_rotation, rv3d.view_distance = keep[:4]
                    space.shading.type = keep[4]
        else:  # no UI (cloud / background Blender): Workbench render from a temporary camera
            engine, cam_before = sc.render.engine, sc.camera
            temp_cam = temp_light = None
            shading = args.get("shading") or "solid"
            if shading == "rendered":
                sc.render.engine = "CYCLES"
                keep_samples = sc.cycles.samples
                sc.cycles.samples = 24
                if not any(o.type == "LIGHT" for o in sc.objects):  # an unlit scene would render black
                    ld = bpy.data.lights.new("zs_tmp_sun", "SUN")
                    ld.energy = 3.0
                    sun = bpy.data.objects.new("zs_tmp_sun", ld)
                    sc.collection.objects.link(sun)
                    sun.rotation_euler = (0.9, 0.2, 0.6)
                    temp_light = sun
                try:
                    sc.cycles.device = "CPU"
                except Exception:
                    pass
            else:
                sc.render.engine = "BLENDER_WORKBENCH"
                keep_samples = None
                sh = sc.display.shading
                keep_sh = (sh.light, sh.color_type)
                sh.light = "STUDIO"
                sh.color_type = "TEXTURE" if shading == "material" else "MATERIAL"
            try:
                view = args.get("view") or "current"
                if sc.camera is None or view not in ("current", "camera"):
                    temp_cam = _temp_camera(sc, view)
                    sc.camera = temp_cam
                bpy.ops.render.render()
            finally:
                sc.render.engine, sc.camera = engine, cam_before
                if temp_light is not None:
                    ld = temp_light.data
                    bpy.data.objects.remove(temp_light, do_unlink=True)
                    bpy.data.lights.remove(ld)
                if keep_samples is not None:
                    sc.cycles.samples = keep_samples
                else:
                    sh.light, sh.color_type = keep_sh
                if temp_cam is not None:
                    cam_data = temp_cam.data
                    bpy.data.objects.remove(temp_cam, do_unlink=True)
                    bpy.data.cameras.remove(cam_data)
            label = "%s, %s" % ("cycles" if shading == "rendered" else "workbench " + shading, view)
        img = bpy.data.images["Render Result"]
        img.save_render(path)
    finally:
        (r.resolution_x, r.resolution_y, r.resolution_percentage, r.image_settings.file_format,
         r.image_settings.quality, r.image_settings.color_mode) = saved
    with open(path, "rb") as f:
        data = f.read()
    return {"data": base64.b64encode(data).decode(), "width": width, "height": height, "label": label}


# ----------------------------------------------------------------------------------------- live scene
_MESHY = {"MESH", "CURVE", "SURFACE", "FONT", "META"}


def pack_scene(pos, nrm, col, seen, truncated, uv=None, tid=None, texs=None):
    """Triangle soup for ZenStudio's viewer, zlib-compressed. `pos` (3n,3) float, `nrm` (3n,3) unit
    vectors, `col` (n,3) 0-1 sRGB. Layout: b"ZSM1", u32 tris, u32 tris in the scene, u32 flags (1 = cut),
    then float32 positions, int8 normals (x127) and uint8 colours.
    Textured scenes set flag bit 1 and append: u32 texture count; per texture u64 id, u16 w, u16 h and
    w*h*3 sRGB bytes (bottom row first; w = 0 means "you already have this id"); then one u8 texture
    index per triangle (255 = none) and float32 u,v per vertex (3n pairs)."""
    n = int(len(col))
    textured = texs is not None and uv is not None and tid is not None and len(texs) > 0
    head = b"ZSM1" + struct.pack("<III", n, int(seen), (1 if truncated else 0) | (2 if textured else 0))
    body = (np.ascontiguousarray(pos, dtype="<f4").tobytes()
            + np.clip(np.rint(nrm * 127.0), -127, 127).astype(np.int8).tobytes()
            + np.clip(np.rint(col * 255.0), 0, 255).astype(np.uint8).tobytes())
    if textured:
        ext = [struct.pack("<I", len(texs))]
        for tex_id, w, h, rgb in texs:
            if rgb is None:
                ext.append(struct.pack("<QHH", tex_id, 0, 0))
            else:
                ext.append(struct.pack("<QHH", tex_id, w, h) + rgb)
        ext.append(np.asarray(tid, dtype=np.uint8).tobytes())
        ext.append(np.ascontiguousarray(uv, dtype="<f4").tobytes())
        body += b"".join(ext)
    return zlib.compress(head + body, 4)


def _srgb(c):
    return np.power(np.clip(np.asarray(c, dtype=np.float32), 0.0, 1.0), 1.0 / 2.2)


def _mat_rgb(mat, cache):
    if mat is None:
        return None
    key = mat.name
    if key in cache:
        return cache[key]
    c = None
    try:
        if mat.use_nodes and mat.node_tree:
            for node in mat.node_tree.nodes:
                if node.type == "BSDF_PRINCIPLED":
                    sock = node.inputs.get("Base Color")
                    if sock is not None and not sock.is_linked:
                        c = tuple(sock.default_value[:3])
                    break
    except Exception:
        c = None
    if c is None:
        c = tuple(mat.diffuse_color[:3])
    cache[key] = c
    return c


TEX_MAX = 512      # longest side sent to the viewer
TEX_SLOTS = 16     # textures per scene
_texcache = {}     # image key -> (id, w, h, rgb bytes, mean rgb 0-1 sRGB)


def _image_rgb(img):
    """(id, w, h, rgb bytes bottom-row-first, mean colour) for an image, shrunk to TEX_MAX; None if unreadable."""
    try:
        w0, h0 = img.size
        if w0 == 0 or h0 == 0:
            return None
        key = img.name
        stamp = (w0, h0, img.source, img.filepath, img.is_dirty, len(img.packed_file.data) if img.packed_file else 0,
                 img.colorspace_settings.name)
        hit = _texcache.get(key)
        if hit and hit[0] == stamp:
            return hit[1]
        px = np.empty(w0 * h0 * 4, np.float32)
        img.pixels.foreach_get(px)
        px = px.reshape(h0, w0, 4)[..., :3]
        step = max(1, int(np.ceil(max(w0, h0) / TEX_MAX)))
        if step > 1:  # box filter
            h1, w1 = h0 // step, w0 // step
            px = px[:h1 * step, :w1 * step].reshape(h1, step, w1, step, 3).mean(axis=(1, 3))
        px = np.clip(px, 0.0, 1.0)
        if img.is_float or img.colorspace_settings.name.lower().startswith("linear"):
            px = np.power(px, 1.0 / 2.2)
        rgb8 = np.clip(np.rint(px * 255.0), 0, 255).astype(np.uint8)
        h, w = rgb8.shape[:2]
        data = rgb8.tobytes()
        import zlib as _z
        tid = (_z.crc32(data) | (_z.crc32(key.encode()) << 32)) & 0xFFFFFFFFFFFFFFFF
        out = (tid, w, h, data, tuple(float(x) for x in px.reshape(-1, 3).mean(axis=0)))
        _texcache[key] = (stamp, out)
        return out
    except Exception:
        return None


def _mat_texture(mat):
    """(Image, (su, sv), (ou, ov)) feeding a material's Base Color straight from an image, or None."""
    try:
        if mat is None or not mat.use_nodes or not mat.node_tree:
            return None
        bsdf = next((n for n in mat.node_tree.nodes if n.type == "BSDF_PRINCIPLED"), None)
        sock = bsdf.inputs.get("Base Color") if bsdf else None
        if sock is None or not sock.is_linked:
            return None
        node = sock.links[0].from_node
        if node.type != "TEX_IMAGE" or node.image is None:
            return None
        scale, off = (1.0, 1.0), (0.0, 0.0)
        vec = node.inputs.get("Vector")
        if vec is not None and vec.is_linked and vec.links[0].from_node.type == "MAPPING":
            mp = vec.links[0].from_node
            if mp.vector_type in ("POINT", "TEXTURE") and not mp.inputs["Scale"].is_linked and not mp.inputs["Location"].is_linked:
                sv, lv = mp.inputs["Scale"].default_value, mp.inputs["Location"].default_value
                scale, off = (float(sv[0]), float(sv[1])), (float(lv[0]), float(lv[1]))
        return node.image, scale, off
    except Exception:
        return None



def _scene_arrays(limit=SCENE_TRIS):
    """Everything visible in the viewport as world-space triangles: (pos, nrm, col, seen, cut, uv, tid, texs).
    `texs` is a list of (id, w, h, rgb) for the images that the triangles' `tid` indices point at."""
    dg = bpy.context.evaluated_depsgraph_get()
    P, N, C, UV, TID = [], [], [], [], []
    tex_list, tex_index = [], {}   # [(id, w, h, rgb, mean)], image name -> slot
    total = seen = 0
    cut = False
    cache = {}
    for inst in dg.object_instances:
        ob = inst.object
        if ob.type not in _MESHY or not getattr(inst, "show_self", True):
            continue
        try:
            me = ob.to_mesh()
        except Exception:
            continue
        if me is None:
            continue
        try:
            me.calc_loop_triangles()
            n = len(me.loop_triangles)
            if n == 0:
                continue
            seen += n
            if total + n > limit:
                cut = True
                continue
            nv, nl = len(me.vertices), len(me.loops)
            co = np.empty(nv * 3, np.float32)
            me.vertices.foreach_get("co", co)
            co = co.reshape(-1, 3)
            tl = np.empty(n * 3, np.int32)
            me.loop_triangles.foreach_get("loops", tl)
            lv = np.empty(nl, np.int32)
            me.loops.foreach_get("vertex_index", lv)
            p = co[lv[tl]]
            try:
                if not hasattr(me, "corner_normals"):
                    me.calc_normals_split()
                nn = np.empty(n * 9, np.float32)
                me.loop_triangles.foreach_get("split_normals", nn)
                nn = nn.reshape(-1, 3)
            except Exception:
                a, b, c2 = p[0::3], p[1::3], p[2::3]
                fn = np.cross(b - a, c2 - a)
                nn = np.repeat(fn, 3, axis=0)
            m = np.array(inst.matrix_world, dtype=np.float32)
            rot = m[:3, :3]
            p = p @ rot.T + m[:3, 3]
            try:
                nn = nn @ np.linalg.inv(rot)
            except np.linalg.LinAlgError:
                nn = nn @ rot.T
            ln = np.linalg.norm(nn, axis=1, keepdims=True)
            nn = nn / np.maximum(ln, 1e-8)
            mi = np.empty(n, np.int32)
            me.loop_triangles.foreach_get("material_index", mi)
            slots = [_mat_rgb(sl.material, cache) for sl in ob.material_slots]
            base = (0.8, 0.8, 0.8)
            lut = np.array([(c or base) for c in slots] + [base], dtype=np.float32)
            col = _srgb(lut[np.clip(mi, 0, len(lut) - 1)] if len(slots) else np.tile(np.array(base, np.float32), (n, 1)))
            # image textures: a slot -> (texture index, uv scale, uv offset)
            uvn = np.zeros((n * 3, 2), np.float32)
            tid = np.full(n, 255, np.uint8)
            uvl = me.uv_layers.active
            if uvl is not None and len(slots):
                slot_tex = []
                for sl in ob.material_slots:
                    mt = _mat_texture(sl.material)
                    k = None
                    if mt is not None:
                        img, sc_, of_ = mt
                        if img.name not in tex_index and len(tex_list) < TEX_SLOTS:
                            got = _image_rgb(img)
                            if got is not None:
                                tex_index[img.name] = len(tex_list)
                                tex_list.append(got)
                        if img.name in tex_index:
                            k = (tex_index[img.name], sc_, of_)
                    slot_tex.append(k)
                if any(slot_tex):
                    try:
                        uvall = np.empty(nl * 2, np.float32)
                        uvl.uv.foreach_get("vector", uvall)
                    except Exception:
                        uvall = np.empty(nl * 2, np.float32)
                        uvl.data.foreach_get("uv", uvall)
                    uvall = uvall.reshape(-1, 2)
                    uvn = uvall[tl]
                    mi3 = np.repeat(np.clip(mi, 0, max(len(slot_tex) - 1, 0)), 3)
                    for si, k in enumerate(slot_tex):
                        if k is None:
                            continue
                        tris_sel = np.clip(mi, 0, len(slot_tex) - 1) == si
                        tid[tris_sel] = k[0]
                        vsel = mi3 == si
                        uvn[vsel] = uvn[vsel] * np.array(k[1], np.float32) + np.array(k[2], np.float32)
                        mean = np.array(tex_list[k[0]][4], np.float32)
                        col[tris_sel] = mean
            P.append(p)
            N.append(nn)
            C.append(col)
            UV.append(uvn)
            TID.append(tid)
            total += n
        finally:
            ob.to_mesh_clear()
    if not P:
        z = np.zeros((0, 3), np.float32)
        return z, z, z, 0, False, None, None, []
    texs = [(t[0], t[1], t[2], t[3]) for t in tex_list]
    return (np.concatenate(P), np.concatenate(N), np.concatenate(C), seen, cut,
            np.concatenate(UV) if tex_list else None, np.concatenate(TID) if tex_list else None, texs)


def _queue_scene(full=False):
    """`full` resends every texture image; otherwise the ones the viewer already has go as bare ids."""
    pos, nrm, col, seen, cut, uv, tid, texs = _scene_arrays()
    if full:
        _state["tex_sent"] = set()
    sent = _state.setdefault("tex_sent", set())
    slim = [(i, w, h, (rgb if i not in sent else None)) for (i, w, h, rgb) in texs]
    raw = pack_scene(pos, nrm, col, seen, cut, uv, tid, slim)
    sent_now = {i for (i, *_r) in texs}
    b64 = base64.b64encode(raw).decode()
    parts = [b64[i:i + PART] for i in range(0, max(len(b64), 1), PART)]
    _state["sid"] += 1
    label = "%d triangles" % len(col) + (" of %d" % seen if cut else "")
    msgs = [{"sid": _state["sid"], "part": i, "parts": len(parts), "data": d, "label": label}
            for i, d in enumerate(parts)]
    try:
        _state["scenes"].get_nowait()
    except queue.Empty:
        pass
    _state["scenes"].put_nowait(msgs)
    _state["tex_sent"] = sent_now
    return {"textures": len(texs), "tris": int(len(col)), "seen": int(seen), "cut": bool(cut), "bytes": len(raw)}


def _scene_mesh_cmd(args):
    return {"result": _queue_scene(bool(args.get("full")))}


_DIRS = {"front": (0, -1, 0), "back": (0, 1, 0), "left": (-1, 0, 0), "right": (1, 0, 0), "top": (0, 0, 1),
         "bottom": (0, 0, -1)}


def _temp_camera(sc, view):
    """A camera that frames every visible mesh-like object (used when there is no 3D view)."""
    pts = []
    for o in sc.objects:
        if o.type in {"MESH", "CURVE", "SURFACE", "FONT", "META"} and o.visible_get():
            pts += [o.matrix_world @ Vector(c) for c in o.bound_box]
    if pts:
        lo = Vector((min(p.x for p in pts), min(p.y for p in pts), min(p.z for p in pts)))
        hi = Vector((max(p.x for p in pts), max(p.y for p in pts), max(p.z for p in pts)))
    else:
        lo, hi = Vector((-1, -1, -1)), Vector((1, 1, 1))
    centre, radius = (lo + hi) / 2, max((hi - lo).length / 2, 0.5)
    d = Vector(_DIRS.get(view, (1, -1, 0.7))).normalized()
    cam = bpy.data.cameras.new("zs_cam")
    cam.clip_end = 10000
    obj = bpy.data.objects.new("zs_cam", cam)
    sc.collection.objects.link(obj)
    obj.location = centre + d * radius * 3.0
    up = "Y" if abs(d.z) < 0.99 else "Z"
    obj.rotation_euler = (centre - obj.location).to_track_quat("-Z", up).to_euler()
    return obj


def _capture_cmd(args):
    return {"result": _capture(args)}


def _export(args):
    """Joins copies of the objects into one mesh centred on the origin and exports it as GLB.
    The scene is left untouched. Returns the bounding-box size in glTF axes (x, y up, z)."""
    names = args.get("objects") or []
    objs = [bpy.data.objects[n] for n in names] if names else list(bpy.context.selected_objects)
    if not objs:
        objs = [o for o in bpy.context.scene.objects if o.type in {"MESH", "CURVE", "SURFACE", "FONT", "META"} and o.visible_get()]
    # children come along
    seen, stack = {}, list(objs)
    while stack:
        o = stack.pop()
        if o.name not in seen:
            seen[o.name] = o
            stack.extend(o.children)
    objs = [o for o in seen.values() if o.type in {"MESH", "CURVE", "SURFACE", "FONT", "META"}]
    if not objs:
        return {"error": "No mesh objects to export. Name them in `objects`, select them, or make some first."}
    dg = bpy.context.evaluated_depsgraph_get()
    apply_mods = args.get("apply_modifiers", True)
    coll = bpy.context.scene.collection
    temps, temp_names = [], []
    try:
        for o in objs:
            ev = o.evaluated_get(dg) if apply_mods else o
            me = bpy.data.meshes.new_from_object(ev, depsgraph=dg) if apply_mods else o.data.copy()
            me.transform(o.matrix_world)
            t = bpy.data.objects.new(o.name + "_zs", me)
            coll.objects.link(t)
            temps.append(t)
            temp_names.append(t.name)
        # apply the transform first, then join, so every part keeps its world position
        for o in bpy.context.view_layer.objects:
            o.select_set(False)
        for t in temps:
            t.select_set(True)
        bpy.context.view_layer.objects.active = temps[0]
        if len(temps) > 1:
            bpy.ops.object.join()
        obj = bpy.context.view_layer.objects.active
        corners = [Vector(c) for c in obj.bound_box]
        lo = Vector((min(c.x for c in corners), min(c.y for c in corners), min(c.z for c in corners)))
        hi = Vector((max(c.x for c in corners), max(c.y for c in corners), max(c.z for c in corners)))
        centre = (lo + hi) / 2
        obj.data.transform(Matrix.Translation(-centre))
        size_b = hi - lo
        name = "".join(ch if ch.isalnum() or ch in "-_" else "_" for ch in (args.get("name") or objs[0].name))[:48] or "export"
        path = os.path.join(tempfile.gettempdir(), name + ".glb")
        for o in bpy.context.view_layer.objects:
            o.select_set(False)
        obj.select_set(True)
        bpy.ops.export_scene.gltf(filepath=path, export_format="GLB", use_selection=True, export_apply=False, export_yup=True)
        with open(path, "rb") as f:
            data = f.read()
        tris = sum(len(p.vertices) - 2 for p in obj.data.polygons)
    finally:
        for nm in temp_names:  # join() frees all but one temp object, so go by name
            t = bpy.data.objects.get(nm)
            if t is not None:
                me = t.data
                bpy.data.objects.remove(t, do_unlink=True)
                if me is not None and me.users == 0:
                    bpy.data.meshes.remove(me)
    return {"result": {"name": name, "objects": [o.name for o in objs], "size": [size_b.x, size_b.z, size_b.y],
                       "triangles": tris, "bytes": len(data)}, "file": (name + ".glb", data)}


HANDLERS = {"exec": _exec, "scene": _scene_info, "capture": _capture_cmd, "export_glb": _export,
            "scene_mesh": _scene_mesh_cmd}


# ----------------------------------------------------------------------------------------- UI
class ZS_OT_connect(bpy.types.Operator):
    bl_idname = "zenstudio.connect"
    bl_label = "Connect"

    def execute(self, context):
        p = prefs()
        if not p.endpoint.strip():
            self.report({"ERROR"}, "Paste the MCP endpoint URL from ZenStudio first")
            return {"CANCELLED"}
        _disconnect()
        _state["stop"] = threading.Event()
        t = threading.Thread(target=_worker, args=(p.endpoint.strip(), p.token.strip()), daemon=True)
        _state["thread"] = t
        t.start()
        return {"FINISHED"}


class ZS_OT_disconnect(bpy.types.Operator):
    bl_idname = "zenstudio.disconnect"
    bl_label = "Disconnect"

    def execute(self, context):
        _disconnect()
        return {"FINISHED"}


def _disconnect():
    _state["stop"].set()
    _state["thread"] = None
    _state["status"] = "Disconnected"


class ZS_PT_panel(bpy.types.Panel):
    bl_label = "ZenStudio"
    bl_idname = "ZS_PT_panel"
    bl_space_type = "VIEW_3D"
    bl_region_type = "UI"
    bl_category = "ZenStudio"

    def draw(self, context):
        p = prefs()
        col = self.layout.column()
        col.prop(p, "endpoint", text="URL")
        col.prop(p, "token", text="Token")
        row = col.row()
        if _state["thread"]:
            row.operator("zenstudio.disconnect", icon="UNLINKED")
        else:
            row.operator("zenstudio.connect", icon="LINKED")
        col.label(text=_state["status"])
        if _state["last"]:
            col.label(text="Last AI command: " + _state["last"])
        col.prop(p, "live_view")
        col.prop(p, "allow_execute")
        col.label(text="The AI uses Blender only when you ask.")


CLASSES = (ZSPrefs, ZS_OT_connect, ZS_OT_disconnect, ZS_PT_panel)


def register():
    for c in CLASSES:
        bpy.utils.register_class(c)
    bpy.app.timers.register(_pump, persistent=True)
    bpy.app.handlers.depsgraph_update_post.append(_mark_dirty)


def unregister():
    _disconnect()
    if _mark_dirty in bpy.app.handlers.depsgraph_update_post:
        bpy.app.handlers.depsgraph_update_post.remove(_mark_dirty)
    if bpy.app.timers.is_registered(_pump):
        bpy.app.timers.unregister(_pump)
    for c in reversed(CLASSES):
        bpy.utils.unregister_class(c)


if __name__ == "__main__":
    register()
