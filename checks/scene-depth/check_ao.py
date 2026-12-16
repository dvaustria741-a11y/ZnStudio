"""Check ambient occlusion against Studio 0.750 Play, Soft, quality 21.

From app/ with Python 3 and Pillow:
    python3 checks/scene-depth/check_ao.py target/release/rustudio /tmp/ao
    python3 checks/scene-depth/check_ao.py /tmp/ao/ao-2s.png

The setup in ao.luau disables direct lighting and cast shadows. Measure
the loss of brightness relative to the neutral background to isolate AO
from small differences in the baseline tone curve.
"""
import math
from pathlib import Path
from statistics import median
import sys

from PIL import Image, ImageStat

from check import PLACE, capture


def check_ao(image):
    if image.size == (1920, 1080):
        # Studio Play with the character hidden and the camera locked.
        image = image.crop((3, 156, 1739, 1008))
    if image.size != (1736, 852):
        sys.exit(f"Unexpected AO viewport size {image.size}")
    gray = image.convert("L")
    neutral = ImageStat.Stat(gray).median[0]
    focal = gray.height / (2 * math.tan(math.radians(45 / 2)))

    def darkening(x, z):
        # Project a floor point onto the camera looking from (0,15,26)
        # towards (0,2,0). Sample a strip immediately in front of the edge,
        # avoiding both the silhouette and the corners of each block.
        depth = (15 + 2 * (26 - z)) / math.sqrt(5)
        down = (2 * 15 - (26 - z)) / math.sqrt(5)
        u = round(gray.width / 2 + focal * x / depth)
        v = round(gray.height / 2 + focal * down / depth)
        strip = gray.crop((u - 28, v, u + 28, v + 8))
        return neutral - median(strip.tobytes())

    # Studio 0.750.0.7502041, gaps of 0, 0.15, 0.5, 1.5 and 4 studs.
    # The long foreground step also tests contact at a different depth.
    # Allow five luma levels for dithering, sampling and MSAA differences.
    values = [darkening(x, 2.5) for x in (-16, -8, 0, 8, 16)]
    values.append(darkening(0, 7.5))
    reference = [20, 22, 10, 0, 2, 25]
    print(f"AO darkening (five blocks, foreground step) {values}, Studio {reference}")
    if any(abs(v - r) > 5 for v, r in zip(values, reference)):
        sys.exit("Ambient occlusion falls outside Studio contact-shadow tolerances")


if __name__ == "__main__":
    if len(sys.argv) == 2:
        with Image.open(sys.argv[1]) as image:
            check_ao(image)
    elif len(sys.argv) == 3:
        binary, out = (Path(arg).resolve() for arg in sys.argv[1:])
        out.mkdir(exist_ok=True, parents=True)
        (out / "probe.rbxlx").write_text(PLACE)
        check_ao(capture(binary, out, "ao"))
    else:
        sys.exit(__doc__)
