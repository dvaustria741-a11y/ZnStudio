#!/usr/bin/env python3
"""Build fast two-stage Roblox Studio asset bundles for Rustudio Web.

Produces:
  1. web/studio-boot.pack.gz  (~3-4 MB) — frame-1 essentials fetched in parallel
     with the WASM binary: ReflectionMetadata, 3D ViewSelector cube, default
     skybox (sky512 & indoor512), studs, brdfLUT, wangIndex, BuilderSans +
     BuilderMono + SourceSansPro fonts, SpawnLocation/face/cursor textures, and
     the built-in Baseplate/Sky/Sun/Moon rbxassetid files.
  2. web/studio-extra.pack.gz (~25 MB) — streamed silently in the background
     AFTER the editor is already open & interactive: all remaining Studio fonts,
     water animated normals, volumetric clouds, R15/R6 avatar rigs & animation
     scripts, PlayerScripts, sounds (+ classic Oof), UI/particle textures, and
     200+ cached legacy/animation rbxassetid files.
  3. web/rbx-assets/<id>.bin  — on-demand 512x512 Roblox PBR material packs
     (Y2022_4K, Y2022, PRE_2022), fetched lazily per material when used.
"""

from __future__ import annotations

import argparse
import gzip
import io
import json
import pathlib
import re
import shutil
import struct
import subprocess
import sys
import urllib.request
import zipfile
import zlib

try:
    from PIL import Image
except ImportError:
    Image = None

ROOT = pathlib.Path(__file__).resolve().parent.parent
STUDIO = pathlib.Path.home() / ".local/share/rustudio/studio"
CLASSIC_OOF = pathlib.Path.home() / ".local/share/rustudio/classic-sounds/uuhhh.mp3"
CACHE = pathlib.Path.home() / ".cache/rustudio/assets"
CASTLE_RBXL = pathlib.Path.home() / ".cache/rustudio/templates/203810088/v63.rbxl"
OUT_DIR = ROOT / "web"
OUT_BOOT = OUT_DIR / "studio-boot.pack.gz"
OUT_EXTRA = OUT_DIR / "studio-extra.pack.gz"
OUT_RBX = OUT_DIR / "rbx-assets"
MAT_SIZE = 512

STUDIO_VERSION_URL = "https://clientsettingscdn.roblox.com/v2/client-version/WindowsStudio64"
STUDIO_CDN = "https://setup.rbxcdn.com"
STUDIO_MARKER = ".rustudio-studio-version"
STUDIO_PACKAGES = [
    ("content-avatar.zip", "content/avatar"),
    ("content-configs.zip", "content/configs"),
    ("content-fonts.zip", "content/fonts"),
    ("content-models.zip", "content/models"),
    ("content-sky.zip", "content/sky"),
    ("content-sounds.zip", "content/sounds"),
    ("content-textures2.zip", "content/textures"),
    ("content-textures3.zip", "PlatformContent/pc/textures"),
    ("content-terrain.zip", "PlatformContent/pc/terrain"),
    ("content-platform-fonts.zip", "PlatformContent/pc/fonts"),
    ("content-studio_svg_textures.zip", "content/studio_svg_textures"),
    ("studiocontent-textures.zip", "StudioContent/textures"),
    ("studiocontent-models.zip", "StudioContent/models"),
    ("extracontent-scripts.zip", "ExtraContent/scripts"),
    ("extracontent-models.zip", "ExtraContent/models"),
    ("extracontent-textures.zip", "ExtraContent/textures"),
]
LUA_PKG_EXTS = (".png", ".ttf", ".otf", ".dds", ".webp")
CLASSIC_OOF_PKG = "version-58ed123c874e44c1-content-sounds.zip"


def _http_get(url: str, byte_range: tuple[int, int] | None = None) -> bytes:
    headers = {"User-Agent": "rustudio-web/1.0"}
    if byte_range is not None:
        headers["Range"] = f"bytes={byte_range[0]}-{byte_range[1]}"
    req = urllib.request.Request(url, headers=headers)
    with urllib.request.urlopen(req, timeout=180) as resp:
        return resp.read()


def _http_content_length(url: str) -> int:
    req = urllib.request.Request(url, method="HEAD", headers={"User-Agent": "rustudio-web/1.0"})
    with urllib.request.urlopen(req, timeout=60) as resp:
        return int(resp.headers["Content-Length"])


def _safe_extract_file(root: pathlib.Path, rel_name: str, data: bytes) -> None:
    parts = [p for p in re.split(r"[\\/]+", rel_name) if p not in ("", ".")]
    if not parts or any(p == ".." or ":" in p for p in parts):
        return
    dest = root.joinpath(*parts)
    dest.parent.mkdir(parents=True, exist_ok=True)
    dest.write_bytes(data)


def _fetch_one_from_remote_zip(url: str, target_file: str) -> bytes:
    """Fetch a single entry from a large remote ZIP via HTTP Range requests."""
    total = _http_content_length(url)
    tail_size = min(total, 65557)
    tail = _http_get(url, (total - tail_size, total - 1))
    eocd = tail.rfind(b"PK\x05\x06")
    if eocd < 0:
        raise RuntimeError(f"{url}: ZIP EOCD not found")
    cd_size, cd_off = struct.unpack_from("<II", tail, eocd + 12)
    cd = _http_get(url, (cd_off, cd_off + cd_size - 1))

    pos = 0
    wanted = target_file.lower()
    while pos + 46 <= len(cd):
        if cd[pos : pos + 4] != b"PK\x01\x02":
            break
        comp_method = struct.unpack_from("<H", cd, pos + 10)[0]
        comp_size = struct.unpack_from("<I", cd, pos + 20)[0]
        name_len, extra_len, comment_len = struct.unpack_from("<HHH", cd, pos + 28)
        local_off = struct.unpack_from("<I", cd, pos + 42)[0]
        name = cd[pos + 46 : pos + 46 + name_len].decode("utf-8", "replace").replace("\\", "/")
        pos += 46 + name_len + extra_len + comment_len
        if name.lower() == wanted or name.lower().endswith("/" + wanted):
            lfh = _http_get(url, (local_off, local_off + 29))
            l_name, l_extra = struct.unpack_from("<HH", lfh, 26)
            data_start = local_off + 30 + l_name + l_extra
            raw = _http_get(url, (data_start, data_start + comp_size - 1))
            if comp_method == 0:
                return raw
            if comp_method == 8:
                return zlib.decompress(raw, -15)
            raise RuntimeError(f"{url}: unsupported ZIP compression {comp_method} for {name}")
    raise RuntimeError(f"{url}: {target_file} not found in ZIP")


def fetch_studio_content(dest: pathlib.Path, classic_oof_path: pathlib.Path) -> None:
    """Download Roblox Studio built-in content directly from Roblox's public CDN."""
    meta = json.loads(_http_get(STUDIO_VERSION_URL).decode("utf-8"))
    version = meta.get("clientVersionUpload", "")
    if not re.fullmatch(r"version-[0-9a-zA-Z]+", version):
        raise RuntimeError(f"Unexpected Studio version response: {meta}")
    marker = dest / STUDIO_MARKER
    if marker.is_file() and marker.read_text().strip().startswith(version):
        print(f"Studio content {version} already present in {dest}")
        return

    print(f"Fetching Roblox Studio {meta.get('version', '?')} ({version}) into {dest}…")
    partial = dest.parent / f".studio-partial-{version}"
    if partial.exists():
        shutil.rmtree(partial)
    partial.mkdir(parents=True, exist_ok=True)

    try:
        for pkg, sub in STUDIO_PACKAGES:
            url = f"{STUDIO_CDN}/{version}-{pkg}"
            print(f"  downloading {pkg}…", flush=True)
            data = _http_get(url)
            target_root = partial / sub
            with zipfile.ZipFile(io.BytesIO(data)) as zf:
                for info in zf.infolist():
                    if info.is_dir():
                        continue
                    _safe_extract_file(target_root, info.filename, zf.read(info))

        # LuaPackages UI sprites & BuilderIcons fonts
        lp_url = f"{STUDIO_CDN}/{version}-extracontent-luapackages.zip"
        print("  downloading extracontent-luapackages.zip (UI assets)…", flush=True)
        with zipfile.ZipFile(io.BytesIO(_http_get(lp_url))) as zf:
            lp_root = partial / "ExtraContent/LuaPackages"
            for info in zf.infolist():
                if info.is_dir():
                    continue
                low = info.filename.lower()
                if low.endswith(LUA_PKG_EXTS) or low.endswith("buildericons.json"):
                    _safe_extract_file(lp_root, info.filename, zf.read(info))

        # ReflectionMetadata.xml via Range request out of RobloxStudio.zip
        print("  fetching ReflectionMetadata.xml…", flush=True)
        refl = _fetch_one_from_remote_zip(f"{STUDIO_CDN}/{version}-RobloxStudio.zip", "ReflectionMetadata.xml")
        (partial / "ReflectionMetadata.xml").write_bytes(refl)

        (partial / STUDIO_MARKER).write_text(f"{version} fetch-1\n")
    except Exception:
        shutil.rmtree(partial, ignore_errors=True)
        raise

    if dest.exists():
        shutil.rmtree(dest)
    partial.rename(dest)
    print(f"Installed Studio content {version} into {dest}")

    if not classic_oof_path.is_file():
        try:
            oof = _fetch_one_from_remote_zip(f"{STUDIO_CDN}/{CLASSIC_OOF_PKG}", "uuhhh.mp3")
            classic_oof_path.parent.mkdir(parents=True, exist_ok=True)
            classic_oof_path.write_bytes(oof)
        except Exception as exc:
            print(f"WARN: could not fetch classic death sound: {exc}", file=sys.stderr)


def collect_split_studio_files() -> tuple[dict[str, bytes], dict[str, bytes]]:
    boot: dict[str, bytes] = {}
    extra: dict[str, bytes] = {}

    def add_file(target: dict[str, bytes], rel: str, path: pathlib.Path) -> None:
        if not path.is_file():
            return
        norm = rel.replace("\\", "/").lstrip("/")
        if norm not in boot:
            target[norm] = path.read_bytes()

    def add_tree(target: dict[str, bytes], rel_root: str) -> None:
        base = STUDIO / rel_root
        if not base.exists():
            print(f"WARN: missing {base}", file=sys.stderr)
            return
        for f in sorted(base.rglob("*")):
            if not f.is_file():
                continue
            rel = f.relative_to(STUDIO).as_posix()
            if rel not in boot:
                target[rel] = f.read_bytes()

    # ---------- STAGE 1: FRAME-1 BOOT ESSENTIALS (~3-4 MB gz) ----------
    add_file(boot, "ReflectionMetadata.xml", STUDIO / "ReflectionMetadata.xml")
    add_tree(boot, "StudioContent/models/ViewSelector")
    add_tree(boot, "StudioContent/textures/ViewSelector")

    # Skybox (sky512 & indoor512), studs, brdfLUT, wangIndex, plastic
    for rel in (
        "PlatformContent/pc/textures/brdfLUT.dds",
        "PlatformContent/pc/textures/studs.dds",
        "PlatformContent/pc/textures/wangIndex.dds",
    ):
        add_file(boot, rel, STUDIO / rel)
    add_tree(boot, "PlatformContent/pc/textures/sky")
    add_tree(boot, "PlatformContent/pc/textures/plastic")
    add_tree(boot, "PlatformContent/pc/terrain")

    # Core UI fonts (BuilderSans, BuilderMono, SourceSansPro + families/*.json)
    add_tree(boot, "content/fonts/families")
    fonts_dir = STUDIO / "content/fonts"
    if fonts_dir.is_dir():
        for f in sorted(fonts_dir.iterdir()):
            if f.is_file() and f.name.startswith(
                ("BuilderSans-Regular", "BuilderSans-Medium", "BuilderSans-Bold",
                 "BuilderMono-Regular", "BuilderMono-Bold", "SourceSansPro-")
            ):
                add_file(boot, f.relative_to(STUDIO).as_posix(), f)

    # Core frame-1 & Play-mode touch/avatar textures
    for rel in (
        "content/textures/SpawnLocation.png",
        "content/textures/face.png",
        "content/textures/particles/sparkles_main.dds",
        "content/textures/MouseLockedCursor.png",
        "content/textures/Cursors/CrossMouseIcon.png",
        "content/textures/ui/TouchControlsSheet.png",
        "content/textures/ui/Input/TouchControlsSheetV2.png",
        "content/textures/ui/Input/JumpButtonPressed.png",
        "content/textures/ui/Input/JumpButtonRegular.png",
        "content/textures/ui/DPadSheet.png",
        "content/textures/ui/traildot.png",
        "content/textures/ui/waypoint.png",
    ):
        add_file(boot, rel, STUDIO / rel)

    # Real Roblox R15/R6 character rigs, animations, CoreScript local models & PlayerModule
    # Included in boot so mobile web (which skips the 40 MB extra pack) still gets
    # the authentic Roblox character, Animate/Health scripts, AvatarContextMenu, and PlayerModule!
    add_tree(boot, "content/avatar")
    add_tree(boot, "ExtraContent/scripts/PlayerScripts")
    add_tree(boot, "ExtraContent/models/AvatarContextMenu")
    add_tree(boot, "ExtraContent/models/AccessoryAdjustment")

    # Builtin Baseplate + Sky + Sun + Moon + default R15/R6 avatar animation rbxassetid files
    boot_rbx_ids: set[int] = {
        6372755229,  # Baseplate texture
        6444320592,  # Moon
        6444884337,  # Skybox Bk/Ft/Lf/Rt
        6444884785,  # Skybox Dn
        6412503613,  # Skybox Up
        6196665106,  # Sun
    }
    avatar_dir = STUDIO / "content/avatar"
    if avatar_dir.is_dir():
        for f in avatar_dir.rglob("*"):
            if f.is_file() and f.stat().st_size < 2_000_000:
                txt = f.read_bytes().decode("latin1", "ignore")
                for m in re.finditer(r"(?:rbxassetid://|[?&]id=)(\d{5,15})", txt, re.I):
                    boot_rbx_ids.add(int(m.group(1)))
    for aid in sorted(boot_rbx_ids):
        p = CACHE / f"{aid}_vlatest.bin"
        if p.is_file() and p.stat().st_size <= 2_500_000:
            boot[f"rbx/{aid}.bin"] = p.read_bytes()

    # Startup template: Roblox Studio's Castle template
    if CASTLE_RBXL.is_file():
        boot["templates/castle.rbxl"] = CASTLE_RBXL.read_bytes()

    # ---------- STAGE 2: BACKGROUND EXTRA STUDIO ASSETS ----------
    add_tree(extra, "StudioContent")
    add_tree(extra, "PlatformContent/pc/textures")
    add_tree(extra, "content/sky")
    add_tree(extra, "content/avatar")
    add_tree(extra, "content/sounds")
    if CLASSIC_OOF.is_file():
        add_file(extra, "classic-sounds/uuhhh.mp3", CLASSIC_OOF)
    add_tree(extra, "content/models")
    add_tree(extra, "content/configs")
    add_tree(extra, "content/fonts")
    add_tree(extra, "content/textures")
    add_tree(extra, "content/studio_svg_textures")
    add_tree(extra, "ExtraContent/textures")
    add_tree(extra, "ExtraContent/scripts/PlayerScripts")

    # Default R15/R6 avatar animations + legacy-content rbxassetids
    extra_ids: set[int] = set()
    avatar_dir = STUDIO / "content/avatar"
    if avatar_dir.is_dir():
        for f in avatar_dir.rglob("*"):
            if f.is_file() and f.stat().st_size < 2_000_000:
                txt = f.read_bytes().decode("latin1", "ignore")
                for m in re.finditer(r"(?:rbxassetid://|[?&]id=)(\d{5,15})", txt, re.I):
                    extra_ids.add(int(m.group(1)))
    legacy_tsv = ROOT / "assets/legacy-content.tsv"
    if legacy_tsv.is_file():
        for line in legacy_tsv.read_text().splitlines():
            if line.startswith("#") or "\t" not in line:
                continue
            _, aid = line.split("\t", 1)
            aid = aid.strip()
            if aid.isdigit():
                extra_ids.add(int(aid))

    for aid in sorted(extra_ids):
        key = f"rbx/{aid}.bin"
        if key in boot:
            continue
        p = CACHE / f"{aid}_vlatest.bin"
        if p.is_file() and p.stat().st_size <= 2_500_000:
            extra[key] = p.read_bytes()

    return boot, extra


def write_pack(out_path: pathlib.Path, entries: dict[str, bytes]) -> None:
    buf = io.BytesIO()
    buf.write(b"RSWP")
    buf.write(struct.pack("<I", len(entries)))
    for rel, data in sorted(entries.items()):
        path_bytes = rel.encode("utf-8")
        buf.write(struct.pack("<H", len(path_bytes)))
        buf.write(path_bytes)
        buf.write(struct.pack("<I", len(data)))
        buf.write(data)
    raw = buf.getvalue()
    out_path.parent.mkdir(parents=True, exist_ok=True)
    with gzip.open(out_path, "wb", compresslevel=6) as gz:
        gz.write(raw)
    gz_size = out_path.stat().st_size
    print(f"Wrote {out_path.name}: {len(entries)} files, raw {len(raw)/1e6:.2f} MB -> gz {gz_size/1e6:.2f} MB")


def resize_texture_bytes(data: bytes, keep_alpha: bool) -> bytes:
    if Image is None:
        return data
    try:
        img = Image.open(io.BytesIO(data))
        w, h = img.size
        if w > MAT_SIZE or h > MAT_SIZE:
            img = img.resize((MAT_SIZE, MAT_SIZE), Image.Resampling.LANCZOS)
        out = io.BytesIO()
        has_alpha = img.mode in ("RGBA", "LA") or (img.mode == "P" and "transparency" in img.info)
        if keep_alpha and has_alpha:
            img.convert("RGBA").save(out, format="PNG", optimize=True)
        elif img.mode == "L":
            img.save(out, format="PNG", optimize=True)
        else:
            img.convert("RGB").save(out, format="JPEG", quality=88, optimize=True)
        res = out.getvalue()
        return res if len(res) < len(data) else data
    except Exception:
        return data


def build_material_packs() -> None:
    matpack_path = ROOT / "crates/rustudio-render/src/matpack.rs"
    if not matpack_path.is_file():
        return
    if OUT_RBX.is_dir() and len(list(OUT_RBX.glob("*.bin"))) >= 400 and "--rebuild-materials" not in sys.argv:
        print(f"Skipping {OUT_RBX.name} (already built; pass --rebuild-materials to regenerate)")
        return
    matpack_rs = matpack_path.read_text()
    pack_ids: set[int] = set()
    for m in re.finditer(r"\be\(\d+,\s*(\d+),\s*(\d+),", matpack_rs):
        for g in (1, 2):
            v = int(m.group(g))
            if v > 0:
                pack_ids.add(v)

    OUT_RBX.mkdir(parents=True, exist_ok=True)
    sub_textures: dict[int, bool] = {}
    xml_count = 0
    for pid in sorted(pack_ids):
        p = CACHE / f"{pid}_vlatest.bin"
        if not p.is_file():
            continue
        data = p.read_bytes()
        (OUT_RBX / f"{pid}.bin").write_bytes(data)
        xml_count += 1
        txt = data[:4096].decode("latin1", "ignore")
        for tag in ("color", "normal", "roughness", "metalness", "height", "emissive"):
            for m in re.finditer(rf"<{tag}>(\d+)</{tag}>", txt):
                sid = int(m.group(1))
                sub_textures[sid] = sub_textures.get(sid, False) or (tag == "color")

    tex_count = 0
    total_raw = 0
    total_out = 0
    for sid, keep_alpha in sorted(sub_textures.items()):
        p = CACHE / f"{sid}_vlatest.bin"
        if not p.is_file():
            continue
        raw = p.read_bytes()
        total_raw += len(raw)
        opt = resize_texture_bytes(raw, keep_alpha)
        (OUT_RBX / f"{sid}.bin").write_bytes(opt)
        total_out += len(opt)
        tex_count += 1

    print(
        f"Wrote {OUT_RBX}: {xml_count} material pack XMLs + {tex_count} textures "
        f"(raw {total_raw/1e6:.2f} MB -> web 512px {total_out/1e6:.2f} MB)"
    )


def lz4_block_decompress(src: bytes) -> bytes:
    out = bytearray()
    i = 0
    n = len(src)
    while i < n:
        tok = src[i]
        i += 1
        lit = tok >> 4
        if lit == 15:
            while i < n:
                b = src[i]
                i += 1
                lit += b
                if b != 255:
                    break
        out.extend(src[i : i + lit])
        i += lit
        if i >= n:
            break
        off = src[i] | (src[i + 1] << 8)
        i += 2
        mlen = (tok & 15) + 4
        if (tok & 15) == 15:
            while i < n:
                b = src[i]
                i += 1
                mlen += b
                if b != 255:
                    break
        start = len(out) - off
        for k in range(mlen):
            out.append(out[start + k])
    return bytes(out)


def _scan_asset_ids_in_chunk(chunk: bytes, ids: set[int]) -> None:
    # In binary rbxm/rbxl chunks, every string is prefixed with a 4-byte LE u32
    # length; if the next string's length is 48..57 (ASCII '0'-'9', e.g. 56 = '8'
    # for `https://assetdelivery.roblox.com/v1/asset/?id=<10 digits>`), a naive
    # regex gobbles that length byte. Match from the string start (`rbxassetid://`
    # or `http(s)://`) and honor the 4-byte LE length prefix whenever present.
    for m in re.finditer(rb"(?:rbxassetid://|https?://[^\x00\s\"'<>]{1,96}[?&]id=)(\d{5,15})", chunk, re.I):
        start = m.start()
        if start >= 4:
            slen = struct.unpack_from("<I", chunk, start - 4)[0]
            if 10 <= slen <= 160 and start + slen <= len(chunk):
                s = chunk[start : start + slen]
                m2 = re.search(rb"(?:rbxassetid://|[?&]id=)(\d+)", s, re.I)
                if m2:
                    ids.add(int(m2.group(1)))
                    continue
        raw_digits = m.group(1)
        # Fallback if a trailing digit is the low byte of a LE u32 (`<digit>\x00\x00\x00`).
        if chunk[m.end() : m.end() + 3] == b"\x00\x00\x00" and len(raw_digits) > 5:
            raw_digits = raw_digits[:-1]
        ids.add(int(raw_digits))


def extract_rbxl_asset_ids(data: bytes) -> list[int]:
    ids: set[int] = set()
    if data.startswith(b"<roblox!\x89\xff\r\n\x1a\n"):
        off = 32
        while off + 16 <= len(data):
            tag = data[off : off + 4]
            clen, ulen, _ = struct.unpack_from("<III", data, off + 4)
            off += 16
            if tag == b"END\x00":
                break
            if clen == 0:
                chunk = data[off : off + ulen]
                off += ulen
            else:
                comp = data[off : off + clen]
                off += clen
                if comp.startswith(b"\x28\xb5\x2f\xfd"):
                    chunk = subprocess.check_output(["zstd", "-dc"], input=comp)
                else:
                    chunk = lz4_block_decompress(comp)
            _scan_asset_ids_in_chunk(chunk, ids)
    else:
        for m in re.finditer(rb"(?:rbxassetid://|[?&]id=)(\d{5,15})", data, re.I):
            ids.add(int(m.group(1)))
    return sorted(ids)


def bundle_template_assets() -> None:
    if not CASTLE_RBXL.is_file():
        return
    OUT_RBX.mkdir(parents=True, exist_ok=True)
    data = CASTLE_RBXL.read_bytes()
    ids = extract_rbxl_asset_ids(data)
    count = 0
    total_raw = 0
    total_out = 0
    for aid in ids:
        p = CACHE / f"{aid}_vlatest.bin"
        if not p.is_file():
            continue
        raw = p.read_bytes()
        total_raw += len(raw)
        out_bytes = raw
        # Optimize large opaque skybox/decal PNGs to 1024px JPEG q=90 for fast load;
        # keep alpha PNGs, meshes, and rbxm files untouched.
        if raw.startswith(b"\x89PNG\r\n\x1a\n") and len(raw) > 300_000:
            try:
                img = Image.open(io.BytesIO(raw))
                has_alpha = img.mode in ("RGBA", "LA") and img.getextrema()[-1][0] < 255
                if not has_alpha:
                    if max(img.size) > 1024:
                        img.thumbnail((1024, 1024), Image.Resampling.LANCZOS)
                    buf = io.BytesIO()
                    img.convert("RGB").save(buf, format="JPEG", quality=90, optimize=True)
                    cand = buf.getvalue()
                    if len(cand) < len(raw):
                        out_bytes = cand
            except Exception:
                pass
        (OUT_RBX / f"{aid}.bin").write_bytes(out_bytes)
        total_out += len(out_bytes)
        count += 1
    print(f"Bundled {count} Castle template assets into {OUT_RBX.name} (raw {total_raw/1e6:.2f} MB -> web {total_out/1e6:.2f} MB)")


def bundle_avatar_assets() -> None:
    avatar_dir = STUDIO / "content/avatar"
    if not avatar_dir.is_dir():
        return
    OUT_RBX.mkdir(parents=True, exist_ok=True)
    ids: set[int] = set()
    for p in avatar_dir.rglob("*"):
        if p.is_file() and p.suffix.lower() in (".rbxm", ".rbxmx"):
            ids.update(extract_rbxl_asset_ids(p.read_bytes()))
    count = 0
    total = 0
    for aid in sorted(ids):
        src = CACHE / f"{aid}_vlatest.bin"
        if not src.is_file():
            continue
        raw = src.read_bytes()
        (OUT_RBX / f"{aid}.bin").write_bytes(raw)
        total += len(raw)
        count += 1
    print(f"Bundled {count} R15/R6 avatar mesh & animation assets into {OUT_RBX.name} ({total/1e6:.2f} MB)")


def bundle_core_scripts() -> None:
    """Bundle CoreGui UI sprites, FoundationImages, BuilderIcons, and copy DataModelPatch.rbxm."""
    import shutil

    core_entries: dict[str, bytes] = {}
    for rel_root in (
        "ExtraContent/textures/ui",
        "ExtraContent/LuaPackages/Packages/_Index/FoundationImages/FoundationImages/SpriteSheets",
        "ExtraContent/LuaPackages/Packages/_Index/BuilderIcons/BuilderIcons/Font",
        "content/textures/ui/TopBar",
        "content/textures/ui/Chat",
        "content/textures/ui/PlayerList",
        "content/textures/ui/InGameMenu",
        "content/textures/ui/Settings",
        "content/textures/ui/Emotes",
        "content/textures/ui/Menu",
        "content/textures/ui/MenuBar",
        "content/textures/ui/common",
        "content/textures/ui/InspectMenu",
        "content/textures/ui/Controls",
        "content/textures/ui/Backpack",
        "content/textures/ui/Scroll",
        "content/textures/ui/Input",
        "content/textures/ui/VoiceChat",
        "content/textures/ui/Moments",
        "content/textures/ui/ErrorPrompt",
        "content/textures/ui/ScreenshotHud",
    ):
        base = STUDIO / rel_root
        if not base.exists():
            continue
        for f in sorted(base.rglob("*")):
            if f.is_file():
                core_entries[f.relative_to(STUDIO).as_posix()] = f.read_bytes()
    for rel_file in (
        "ExtraContent/LuaPackages/Packages/_Index/BuilderIcons/BuilderIcons/BuilderIcons.json",
        "content/fonts/families/BuilderExtended.json",
        "content/fonts/BuilderExtended-Regular.otf",
        "content/fonts/BuilderExtended-SemiBold.otf",
        "content/fonts/BuilderExtended-Bold.otf",
    ):
        fp = STUDIO / rel_file
        if fp.is_file():
            core_entries[rel_file] = fp.read_bytes()
    write_pack(OUT_DIR / "studio-coreui.pack.gz", core_entries)

    patch_src = STUDIO / "ExtraContent/models/DataModelPatch/DataModelPatch.rbxm"
    patch_dst = OUT_DIR / "DataModelPatch.rbxm"
    if patch_src.is_file():
        patch_dst.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(patch_src, patch_dst)
        print(f"Copied {patch_dst.name} ({patch_dst.stat().st_size/1e6:.2f} MB)")
    else:
        print(f"WARN: missing {patch_src}", file=sys.stderr)


def main() -> None:
    global STUDIO, OUT_DIR, OUT_BOOT, OUT_EXTRA, OUT_RBX

    ap = argparse.ArgumentParser(description="Build Rustudio Web Studio asset packs.")
    ap.add_argument(
        "--fetch",
        action="store_true",
        help="Download Roblox Studio built-in content from setup.rbxcdn.com if missing.",
    )
    ap.add_argument(
        "--studio-dir",
        type=pathlib.Path,
        default=STUDIO,
        help="Path to downloaded/installed Roblox Studio content root.",
    )
    ap.add_argument(
        "--out-dir",
        type=pathlib.Path,
        default=None,
        help="Output directory for studio-*.pack.gz, DataModelPatch.rbxm, and rbx-assets/ "
        "(defaults to ./studio-packs with --fetch, or ./web otherwise).",
    )
    ap.add_argument(
        "--rebuild-materials",
        action="store_true",
        help="Regenerate rbx-assets/ PBR material packs even if already present.",
    )
    args = ap.parse_args()

    STUDIO = args.studio_dir.expanduser().resolve()
    OUT_DIR = (args.out_dir or (ROOT / ("studio-packs" if args.fetch else "web"))).expanduser().resolve()
    OUT_BOOT = OUT_DIR / "studio-boot.pack.gz"
    OUT_EXTRA = OUT_DIR / "studio-extra.pack.gz"
    OUT_RBX = OUT_DIR / "rbx-assets"

    if args.fetch:
        fetch_studio_content(STUDIO, CLASSIC_OOF)

    if not STUDIO.is_dir():
        sys.exit(f"Studio content dir not found: {STUDIO} (pass --fetch to download from Roblox's CDN)")

    boot, extra = collect_split_studio_files()
    write_pack(OUT_BOOT, boot)
    write_pack(OUT_EXTRA, extra)
    bundle_core_scripts()
    build_material_packs()
    bundle_template_assets()
    bundle_avatar_assets()


if __name__ == "__main__":
    main()
