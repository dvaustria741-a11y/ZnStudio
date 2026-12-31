#!/usr/bin/env python3
"""Publish complete, signed stable GitHub releases to Rustudio's Android updater."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile
import urllib.request

REPO = "rustudio-org/rustudio"
API = f"https://api.github.com/repos/{REPO}/releases/latest"
BASE = f"https://github.com/{REPO}/releases"
ABIS = ("arm64-v8a", "armeabi-v7a", "x86_64")
# Certificate shared by official 0.11.2 and 0.11.4 builds.
CERT = "b57be044e8ff3f51b75f3a8c55bc77224c4d5af4dde2cd99211ae076829ff6af"


def version(value):
    if not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", value):
        raise ValueError(f"Expected stable version, got {value!r}")
    return tuple(map(int, value.split(".")))


def fetch(url):
    req = urllib.request.Request(url, headers={"User-Agent": "rustudio-android-feed"})
    return urllib.request.urlopen(req, timeout=60)


def assets(release, number):
    result = {}
    for abi in ABIS:
        name = f"rustudio-{number}-{abi}.apk"
        url = f"{BASE}/download/v{number}/{name}"
        matches = [a for a in release["assets"] if a["name"] == name]
        if len(matches) != 1:
            raise ValueError(f"Expected exactly one {name}")
        asset = matches[0]
        if (asset["state"] != "uploaded" or asset["browser_download_url"] != url
                or not re.fullmatch("sha256:[0-9a-f]{64}", asset.get("digest") or "")
                or not 0 < asset["size"] <= 512 * 1024 * 1024):
            raise ValueError(f"Incomplete or unexpected release asset {name}")
        result[abi] = dict(name=name, url=url, sha256=asset["digest"][7:], size=asset["size"])
    return result


def verify_apk(abi, asset, number):
    with tempfile.TemporaryDirectory() as directory:
        path = Path(directory) / asset["name"]
        digest = hashlib.sha256()
        with fetch(asset["url"]) as response, path.open("wb") as out:
            while chunk := response.read(1024 * 1024):
                if out.tell() + len(chunk) > asset["size"]:
                    raise ValueError(f"Oversize APK for {abi}")
                digest.update(chunk)
                out.write(chunk)
        if path.stat().st_size != asset["size"] or digest.hexdigest() != asset["sha256"]:
            raise ValueError(f"Invalid download for {abi}")
        signatures = subprocess.check_output(
            ["apksigner", "verify", "--print-certs", path], text=True
        )
        if re.findall(r"^Signer #\d+ certificate SHA-256 digest: (\S+)$", signatures, re.M) != [CERT]:
            raise ValueError(f"Unexpected signer for {abi}")
        info = subprocess.check_output(["aapt", "dump", "badging", path], text=True)
        package = re.match(r"package: name='([^']+)' versionCode='(\d+)' versionName='([^']+)'", info)
        if (not package or package[1] != "io.github.rippelz.rustudio"
                or package[3] != number or f"native-code: '{abi}'" not in info.splitlines()):
            raise ValueError(f"Unexpected package, version or architecture for {abi}")
        return int(package[2])


def sync(path, release):
    original = path.read_bytes()
    current = json.loads(original)
    tag = release["tag_name"]
    if release["draft"] or release["prerelease"] or not tag.startswith("v"):
        raise ValueError(f"Not a published stable release: {tag}")
    number = tag[1:]
    if version(number) <= version(current["version"]):
        print(f"Keeping {current['version']} (GitHub latest {tag})")
        return

    apks = assets(release, number)
    codes = {verify_apk(abi, asset, number) for abi, asset in apks.items()}
    if len(codes) != 1 or min(codes) <= current["version_code"]:
        raise ValueError(f"Inconsistent or outdated version codes: {codes}")

    body = (release.get("body") or "").strip()
    first_line = body.splitlines()[0] if body else ""
    notes = first_line.strip("# \t\r").replace("**", "")
    if not notes or len(notes) > 300:
        notes = f"Rustudio {number} is available for Android."
    updated = dict(version=number, version_code=codes.pop(), published_at=release["published_at"],
                   notes=notes, page=f"{BASE}/tag/{tag}", apks=apks)
    with tempfile.NamedTemporaryFile(dir=path.parent, prefix=".feed-", delete=False) as tmp:
        staged = Path(tmp.name)
    try:
        staged.write_text(json.dumps(updated, indent=2) + "\n")
        staged.chmod(0o644)
        if path.read_bytes() != original:
            raise RuntimeError("Manifest changed during verification, retry next run")
        os.replace(staged, path)
    finally:
        staged.unlink(missing_ok=True)
    print(f"Published {tag} for {', '.join(apks)}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("manifest", type=Path)
    args = parser.parse_args()
    with fetch(API) as stream:
        latest = json.load(stream)
    sync(args.manifest, latest)
