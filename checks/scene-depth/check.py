"""Run with Python 3 and Pillow, e.g. python3 checks/scene-depth/check.py target/release/rustudio /tmp/depth.

Uses the installed Studio sky and particle textures. Place settings match the
Studio 0.750 Play probes. The separate renderer test clouds_depth_test_matches_studio_composite
bypasses distance culling to exercise the shader beyond the normal draw limit.
"""
import math
import os
from pathlib import Path
import subprocess
import sys

from PIL import Image, ImageStat

HERE = Path(__file__).resolve().parent
PLACE = """<roblox version="4">
<Item class="Workspace"><Properties><string name="Name">Workspace</string></Properties>
<Item class="Terrain"><Properties><string name="Name">Terrain</string></Properties></Item></Item>
<Item class="Lighting"><Properties><string name="Name">Lighting</string>
<token name="Technology">3</token><token name="LightingStyle">1</token>
<bool name="PrioritizeLightingQuality">true</bool><bool name="GlobalShadows">true</bool>
<float name="Brightness">2</float><float name="GeographicLatitude">41.7333</float>
<string name="TimeOfDay">14:00:00</string>
<Color3 name="Ambient"><R>0.5</R><G>0.5</G><B>0.5</B></Color3>
<Color3 name="OutdoorAmbient"><R>0.5</R><G>0.5</G><B>0.5</B></Color3>
<float name="EnvironmentDiffuseScale">0</float><float name="EnvironmentSpecularScale">0</float>
</Properties></Item>
<Item class="MaterialService"><Properties><bool name="Use2022MaterialsXml">true</bool></Properties></Item>
<Item class="Players"><Properties><bool name="CharacterAutoLoads">false</bool></Properties></Item>
</roblox>"""


def capture(binary, out, name):
    script = out / f"probe-{name}.luau"
    if name in ("layers", "ao"):
        source = (HERE / f"{name}.luau").read_text()
    elif name in ("clouds", "clouds-off", "distance"):
        source = f'local mode = "{name}"\n' + (HERE / "clouds.luau").read_text()
    else:
        source = f'local surface = "{name}"\n' + (HERE / "effects.luau").read_text()
    script.write_text(source)
    screenshot = out / f"{name}-2s.png"
    screenshot.unlink(missing_ok=True)
    env = dict(os.environ, RUSTUDIO_NO_AUDIO="1", RUSTUDIO_CORE_SCRIPTS="0",
               RUSTUDIO_PERF_QUALITY="manual", RUSTUDIO_PERF_DETAIL="high",
               RUSTUDIO_CULL_OFF="", RUSTUDIO_CLOUDS_TIME="1")
    env.pop("RUSTUDIO_CULL_OFF_FILE", None)
    env.pop("RUSTUDIO_CAPTURE_WATER_TIME", None)
    if name == "ao":
        env["RUSTUDIO_PERF_SSAO"] = "on"
        env.pop("RUSTUDIO_TERRAIN_CAPTURE_NO_AO", None)
        env.pop("RUSTUDIO_TERRAIN_CAPTURE_ID", None)
    if name == "water-still":
        # The Studio control has speed zero before Play, before any travel.
        env["RUSTUDIO_CAPTURE_WATER_TIME"] = "0"
    subprocess.run([binary, out / "probe.rbxlx", "--play-only", "--headless", "--window", "1736x852", "--from-play",
                    "--luau", "client", f"{script}@0.25", "--shots", "2",
                    "--screenshot", out / f"{name}.png", "--log", out / f"{name}.log"],
                   env=env, check=True, timeout=90)
    return Image.open(screenshot).convert("RGB")


def sample(image, fov, x, y=0, radius=3):
    # Offsets are ratios of world displacement to camera depth.
    scale = image.height / (2 * math.tan(math.radians(fov / 2)))
    u, v = round(image.width / 2 + x * scale), round(image.height / 2 + y * scale)
    return ImageStat.Stat(image.crop((u-radius, v-radius, u+radius+1, v+radius+1))).median


def check(name, image):
    if name == "distance":
        # Last visible at 99,970 and first absent at 100,030 in Studio Play.
        plates = [sample(image, 1, (i - 5.5) * .002) for i in range(12)]
        print(name, plates)
        return (all(r > 195 and max(g, b) < 40 for r, g, b in plates[:7])
                and all(b > g > r and b - r > 60 for r, g, b in plates[7:]))

    if name in ("clouds", "clouds-off"):
        # Studio 0.750 at level 21 draws only the 18k plate, even without
        # clouds. All other plates are beyond the 100k draw limit.
        plates = [sample(image, 1, i * .004) for i in (-1.5, -.5, .5, 1.5)]
        print(name, plates)
        red, *sky = plates
        return 199 <= red[0] <= 212 and max(red[1:]) < 40 and all(
            b > g > r and b - r > 60 for r, g, b in sky)

    def layered(effect, behind, front):
        print(name, effect, behind, front)
        if front[0] < 180 or max(front[1:]) > 60:
            return False
        r, g, b = behind
        if name == "panel":
            # Red effects are visible through translucent Plastic.
            return 65 < r < 155 and b > r + 45 and g < 65
        # The glass and water passes refract opaque geometry, then depth
        # reject every effect fragment behind the surface, including a beam
        # whose other end lies in front. Purple leakage fails these checks.
        if name == "glass":
            return r < 60 and b > r + 20
        return r < g and b > r + 60

    # A specular glint can fill a 7px patch. The narrowest submerged
    # strip is 44px wide, so the larger median stays inside the strip.
    radius = 15 if name in ("water", "water-still") else 3
    results = [layered(effect, sample(image, 45, -x/40, radius=radius), sample(image, 45, x/40))
               for effect, x in [("beam", 15), ("particles", 10), ("trail", 5)]]
    if name in ("water", "water-still", "glass"):
        # One angled beam straddles the refractive surface.
        results.append(layered("crossing", sample(image, 45, 0, -.13, radius), sample(image, 45, 0, .13)))
    else:
        # Both ends sort together by the beam midpoint, biased toward the camera.
        results.append(all(sample(image, 45, 0, y)[0] > 180 for y in (-.13, .13)))
    return all(results)


if __name__ == "__main__":
    binary, out = (Path(arg).resolve() for arg in sys.argv[1:])
    out.mkdir(exist_ok=True, parents=True)
    (out / "probe.rbxlx").write_text(PLACE)
    images = {n: capture(binary, out, n) for n in ("panel", "water", "water-still", "glass", "clouds", "clouds-off", "distance")}
    failed = [n for n, image in images.items() if not check(n, image)]
    # Verify that the sky changes even when the target count stays fixed.
    if sample(images["clouds"], 1, 0)[0] - sample(images["clouds-off"], 1, 0)[0] < 5:
        failed.append("cloud contribution")
    if failed:
        sys.exit("Depth checks failed for " + ", ".join(failed))
