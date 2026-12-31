bl_info = {
    "name": "ZenStudio Bridge",
    "author": "ZenStudio",
    "version": (1, 1, 0),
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
        env = {"bpy": bpy, "__name__": "__main__"}
        exec(compile(tree, "<ai>", "exec"), env)
        if last is not None:
            result = eval(compile(ast.Expression(last.value), "<ai>", "eval"), env)
    text = out.getvalue()
    return {"result": {"stdout": text[-20000:], "result": None if result is None else repr(result)[:20000]}}


def _capture(args):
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
            temp_cam = None
            sc.render.engine = "BLENDER_WORKBENCH"
            try:
                view = args.get("view") or "current"
                if sc.camera is None or view not in ("current", "camera"):
                    temp_cam = _temp_camera(sc, view)
                    sc.camera = temp_cam
                bpy.ops.render.render()
            finally:
                sc.render.engine, sc.camera = engine, cam_before
                if temp_cam is not None:
                    cam_data = temp_cam.data
                    bpy.data.objects.remove(temp_cam, do_unlink=True)
                    bpy.data.cameras.remove(cam_data)
            label = "workbench, " + view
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


def pack_scene(pos, nrm, col, seen, truncated):
    """Triangle soup for ZenStudio's viewer, zlib-compressed. `pos` (3n,3) float, `nrm` (3n,3) unit
    vectors, `col` (n,3) 0-1 sRGB. Layout: b"ZSM1", u32 tris, u32 tris in the scene, u32 flags (1 = cut),
    then float32 positions, int8 normals (x127) and uint8 colours."""
    n = int(len(col))
    head = b"ZSM1" + struct.pack("<III", n, int(seen), 1 if truncated else 0)
    body = (np.ascontiguousarray(pos, dtype="<f4").tobytes()
            + np.clip(np.rint(nrm * 127.0), -127, 127).astype(np.int8).tobytes()
            + np.clip(np.rint(col * 255.0), 0, 255).astype(np.uint8).tobytes())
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


def _scene_arrays(limit=SCENE_TRIS):
    """Everything visible in the viewport as world-space triangles: (pos, nrm, col, seen, cut)."""
    dg = bpy.context.evaluated_depsgraph_get()
    P, N, C = [], [], []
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
            P.append(p)
            N.append(nn)
            C.append(col)
            total += n
        finally:
            ob.to_mesh_clear()
    if not P:
        z = np.zeros((0, 3), np.float32)
        return z, z, z, 0, False
    return np.concatenate(P), np.concatenate(N), np.concatenate(C), seen, cut


def _queue_scene():
    pos, nrm, col, seen, cut = _scene_arrays()
    raw = pack_scene(pos, nrm, col, seen, cut)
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
    return {"tris": int(len(col)), "seen": int(seen), "cut": bool(cut), "bytes": len(raw)}


def _scene_mesh_cmd(_args):
    return {"result": _queue_scene()}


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
    temps = []
    try:
        for o in objs:
            ev = o.evaluated_get(dg) if apply_mods else o
            me = bpy.data.meshes.new_from_object(ev, depsgraph=dg) if apply_mods else o.data.copy()
            me.transform(o.matrix_world)
            t = bpy.data.objects.new(o.name + "_zs", me)
            coll.objects.link(t)
            temps.append(t)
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
        for t in temps:
            me = t.data if t.name in bpy.data.objects else None
            if t.name in bpy.data.objects:
                bpy.data.objects.remove(t, do_unlink=True)
            if me and me.users == 0:
                bpy.data.meshes.remove(me)
        for o in list(bpy.data.objects):
            if o.name.endswith("_zs") and o.users == 0:
                bpy.data.objects.remove(o)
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
