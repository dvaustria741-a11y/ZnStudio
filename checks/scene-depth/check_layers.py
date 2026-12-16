"""Check layers.luau captures against Studio 0.750 Play visibility.

Usage from app/:
    python3 checks/scene-depth/check_layers.py target/release/rustudio /tmp/layers
    python3 checks/scene-depth/check_layers.py /tmp/layers/layers-2s.png

The render order is water, glass tint, glass and ordinary transparency.
Studio Play confirms nearest-surface selection within a single
tilted part. The static queue order alone cannot establish fragment visibility.
"""
from pathlib import Path
import sys

from PIL import Image

from check import PLACE, capture, sample


def check_layers(image):
    if image.size == (1920, 1080):
        # Studio Play screenshot with the camera clear of the character.
        image = image.crop((3, 156, 1739, 1008))
    failed = []

    def expect(x, z, red, desc):
        rgb = sample(image, 45, x/40, z/40, radius=5)
        r, g, b = rgb
        ok = (r > 95 and r > b + 55) if red else (b > r + 18 and r < 95)
        if not ok:
            failed.append(f"{desc} at {x}, {z}: {rgb}")

    for z, surface in ((-10, "glass"), (10, "water")):
        expect(-20, z, False, surface + " control")
        for x, material in ((-10, "glass"), (10, "plastic")):
            expect(x, z, False, material + " behind " + surface)
            expect(x+10, z, True, material + " in front of " + surface)

    expect(-20, 0, False, "blue glass control")
    expect(-10, 0, True, "red glass control")
    for x, label in ((0, "glass"), (10, "plastic"), (20, "glass reversed order")):
        expect(x-1.6, 0, False, label + " tilted behind")
        expect(x+1.6, 0, True, label + " tilted in front")
    if failed:
        sys.exit("Incorrect layered visibility\n" + "\n".join(failed))
    print("Layered visibility passed")


if __name__ == "__main__":
    if len(sys.argv) == 2:
        check_layers(Image.open(sys.argv[1]).convert("RGB"))
    else:
        binary, out = (Path(arg).resolve() for arg in sys.argv[1:])
        out.mkdir(exist_ok=True, parents=True)
        (out / "probe.rbxlx").write_text(PLACE)
        check_layers(capture(binary, out, "layers"))
