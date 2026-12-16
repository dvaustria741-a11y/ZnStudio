"""Runs the ZenStudio Blender bridge with Blender as a Python module (no UI, no desktop), e.g. on a
GitHub Actions runner or Google Colab, so a phone is enough:

    pip install bpy
    python headless_runner.py --endpoint URL --token TOKEN --minutes 120
    python headless_runner.py --selftest        # builds a cube, exports it and renders a frame
"""
import argparse
import os
import sys
import threading
import time
import types

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import bpy  # noqa: E402

import zenstudio_bridge as z  # noqa: E402

ap = argparse.ArgumentParser()
ap.add_argument("--endpoint", default="")
ap.add_argument("--token", default="")
ap.add_argument("--minutes", type=float, default=120)
ap.add_argument("--selftest", action="store_true")
a = ap.parse_args()

z.HEADLESS_PREFS = types.SimpleNamespace(live_view=True, allow_execute=True)
bpy.ops.wm.read_factory_settings(use_empty=True)
try:
    bpy.ops.preferences.addon_enable(module="io_scene_gltf2")
except Exception as e:  # the exporter is bundled; report but go on
    print("glTF add-on:", e)

if a.selftest:
    bpy.ops.mesh.primitive_cube_add(size=2, location=(0, 0, 1))
    bpy.context.active_object.name = "TestCube"
    out = z._exec({"code": "import bpy\nlen(bpy.data.objects)"})
    assert out["result"]["result"] == "1", out
    sc = z._scene_info({})["result"]
    assert sc["object_count"] == 1, sc
    ex = z._export({"objects": ["TestCube"], "name": "cube"})
    assert "error" not in ex, ex
    assert ex["file"][1][:4] == b"glTF" and abs(ex["result"]["size"][1] - 2) < 1e-4, ex["result"]
    cap = z._capture({"width": 320, "view": "perspective"})
    assert len(cap["data"]) > 1000, cap["label"]
    print("SELFTEST OK", ex["result"], cap["label"], len(cap["data"]))
    sys.exit(0)

if not a.endpoint:
    sys.exit("--endpoint is required")
stop = threading.Event()
z._state["stop"] = stop
t = threading.Thread(target=z._worker, args=(a.endpoint.strip(), a.token.strip()), daemon=True)
z._state["thread"] = t
t.start()
end, last = time.time() + a.minutes * 60, None
print("Blender bridge running for %d minutes" % a.minutes, flush=True)
while time.time() < end:
    z._pump()  # Blender's timers don't run in module mode, so drive them here
    if z._state["status"] != last:
        last = z._state["status"]
        print(time.strftime("%H:%M:%S"), last, flush=True)
        if last not in ("Connected", "Connecting...", "Disconnected"):
            print("::warning title=Blender bridge::%s" % last, flush=True)
        elif last == "Connected":
            print("::notice title=Blender bridge::Connected", flush=True)
    time.sleep(0.1)
stop.set()
