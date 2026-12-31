# Sky reflections

Compared with Windows Studio 0.751.0.7511605, in Play, at noon with
`GeographicLatitude` 0 and `EnvironmentDiffuseScale` 1.

## What Studio does

- Parts and terrain reflect the sky in both LightingStyles, with or without
  `PrioritizeLightingQuality`. Only their shadows differ. This was checked for
  14 part materials and 12 terrain materials in the open, and for 8 of the part
  materials in a closed room.
- The strength follows `EnvironmentSpecularScale` (checked at 0, 0.25, 0.5 and
  1).
- Reflections fade linearly with distance and are gone at the distance below.
  The quality level and `PrioritizeLightingQuality` set that distance.
- Where the table has a distance, close-up parts use the same material shader
  as at level 21. Where it has none, Studio uses a cheaper one.
- ViewportFrames use the same detailed material shader at level 21, with or
  without `PrioritizeLightingQuality`. They don't reflect the sky.
- Indoors, Studio blends to a cube captured from the room. After a mode change
  it needs about a second to settle, so read it after that.

| Level | Without PrioritizeLightingQuality | With it |
| ---: | ---: | ---: |
| 1 to 5 | none | none |
| 6 | none | 35 |
| 7 | none | 72 |
| 8 | none | 121 |
| 9 | 15 | 177 |
| 10 | 31 | 244 |
| 11 | 57 | 319 |
| 12 | 98 | 402 |
| 13 | 158 | 498 |
| 14 | 238 | 606 |
| 15 | 350 | 708 |
| 16 | 499 | 818 |
| 17 | 688 | 936 |
| 18 | 916 | 1070 |
| 19 to 21 | 1200 | 1200 |

Distances are in studs. The 1200 is the value rustudio already used at every
level, and the others were measured relative to it.

## Reproducing it

Pin the quality level, start Play and run
[sky-reflections.luau](sky-reflections.luau) on the client. Capture the view with
`SCALE` at 0 and 1. The difference at each part is its reflection. To get the
fade, compare that with level 21 at several values of `SCALE`.

In rustudio, set `RUSTUDIO_PERF_QUALITY=automatic` and
`RUSTUDIO_AUTO_QUALITY_LEVEL` to the level, and run the script at 12 seconds or
later (`--luau client sky-reflections.luau@12`).

## Results

Brightness a black part gains from the sky, as the sum of its RGB values:

| Depth in studs | 10 | 100 | 270 | 400 | 560 | 750 | 950 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Studio, level 21 | 68 | 46 | 44 | 50 | 31 | 19 | 12 |
| rustudio, level 21 | 67 | 46 | 44 | 50 | 32 | 19 | 12 |
| Studio, level 17 without PrioritizeLightingQuality | 67 | 43 | 35 | 31 | 0 | 0 | 0 |
| rustudio, level 17 without PrioritizeLightingQuality | 67 | 43 | 35 | 32 | 12 | 0 | 0 |

Shaded side of a mid-gray SmoothPlastic part, without PrioritizeLightingQuality
and with `EnvironmentSpecularScale` 0. It shows the sky's diffuse light alone.

| Level | Studio | rustudio |
| ---: | --- | --- |
| 7, 10 and 14 | 84 130 157 | 85 130 154 |

## Remaining differences

- rustudio draws no sky reflections on most parts and terrain below level 15,
  where it uses its cheaper shading.
- At some levels Studio drops a part's reflection a little before the end of the
  fade. rustudio fades it all the way, which is the 12 at 560 studs above.
- Under a roof with open sides, rustudio's reflections are brighter than
  Studio's, with or without `PrioritizeLightingQuality`.
- At levels 6 and below, some rustudio parts miss the sky's diffuse light.
