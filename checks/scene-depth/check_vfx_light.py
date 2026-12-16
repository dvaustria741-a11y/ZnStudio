"""Compare a vfx-light.luau capture with Studio Play at quality 21.

Pass a 1736 x 852 game capture or the corresponding 1920 x 1080 Studio
window. The eight stationary particles per column vary in subpixel phase.
"""
import math
import sys

from PIL import Image, ImageStat


def check(path):
    image = Image.open(path).convert("RGB")
    if image.size == (1920, 1080):
        image = image.crop((3, 156, 1739, 1008))
    if image.size != (1736, 852):
        raise ValueError(f"Unexpected capture dimensions {image.size}")
    scale = 852 / (80 * math.tan(math.pi / 8))
    # Studio 0.750.0.7502041. Ignore dithering in the black background.
    # At Size .04 even the reference is down to two pixels over level four.
    for index, expected in enumerate((879, 6774, 34496, 145727, 600281, 2223297)):
        x = round(868 + (index - 2) * 8 * scale)
        counts = image.crop((x - 91, 40, x + 91, 360)).getchannel("R").histogram()
        signal = sum(i * count for i, count in enumerate(counts) if i > 4)
        print(f"Size {0.08 * 2 ** index:g} integrated red {signal} (Studio {expected})")
        if abs(signal - expected) > expected * (0.25 if index < 2 else 0.10):
            raise ValueError("Unexpected sparkle intensity")

    for name, z, reference in (("Beam", 4, (209, 199, 165, 93, 15)),
                                ("Trail", 10, (212, 203, 169, 95, 15))):
        y = round(426 + z * scale)
        for i in range(-4, 5):
            x = round(868 + 4 * i * scale)
            rgb = ImageStat.Stat(image.crop((x - 1, y - 1, x + 2, y + 2))).median
            print(name, i * 4, rgb)
            if abs(rgb[0] - reference[abs(i)]) > 12:
                raise ValueError(f"Unexpected {name} light falloff at {i * 4} studs")
            if i == 0 and not (88 <= rgb[1] <= 126 and 19 <= rgb[2] <= 48):
                raise ValueError(f"Unexpected {name} light tint")


if __name__ == "__main__":
    check(sys.argv[1])
