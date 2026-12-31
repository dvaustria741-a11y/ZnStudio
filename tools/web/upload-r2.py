#!/usr/bin/env python3
"""Upload Rustudio Web static assets (dist/ and/or studio-packs/) to Cloudflare R2.

Authentication uses CLOUDFLARE_API_TOKEN (or CLOUDFLARE_R2_TOKEN) if set,
otherwise reads/refreshes Wrangler's local OAuth token from
~/.config/.wrangler/config/default.toml. The account ID is taken from
--account-id, CLOUDFLARE_ACCOUNT_ID, or auto-discovered via /client/v4/accounts.

Previous content-hashed bundles are kept intact so open browser tabs are never
broken during deployments.
"""

import argparse
import concurrent.futures
import json
import os
import tomllib
import urllib.parse
import urllib.request
from datetime import datetime, timedelta, timezone
from pathlib import Path

DEFAULT_BUCKET = "rustudio-web-static"
WRANGLER_CLIENT_ID = "54d11594-84e4-41aa-b438-e81b8fa78ee7"

MIME = {
    ".wasm": "application/wasm",
    ".js": "application/javascript; charset=utf-8",
    ".mjs": "application/javascript; charset=utf-8",
    ".css": "text/css; charset=utf-8",
    ".png": "image/png",
    ".jpg": "image/jpeg",
    ".jpeg": "image/jpeg",
    ".webp": "image/webp",
    ".svg": "image/svg+xml",
    ".json": "application/json",
    ".webmanifest": "application/manifest+json; charset=utf-8",
    ".gz": "application/octet-stream",
    ".rbxm": "application/octet-stream",
    ".rbxl": "application/octet-stream",
    ".bin": "application/octet-stream",
}


def get_token() -> str:
    for env_name in ("CLOUDFLARE_API_TOKEN", "CLOUDFLARE_R2_TOKEN"):
        env_tok = os.environ.get(env_name, "").strip()
        if env_tok:
            return env_tok

    cfg_path = Path.home() / ".config" / ".wrangler" / "config" / "default.toml"
    if not cfg_path.exists():
        raise SystemExit(
            f"error: set CLOUDFLARE_API_TOKEN / CLOUDFLARE_R2_TOKEN or log in with wrangler ({cfg_path} missing)"
        )
    with cfg_path.open("rb") as f:
        cfg = tomllib.load(f)

    token = cfg.get("oauth_token", "")
    exp_str = cfg.get("expiration_time", "")
    needs_refresh = True
    if token and exp_str:
        try:
            exp = datetime.fromisoformat(exp_str.replace("Z", "+00:00"))
            needs_refresh = exp <= datetime.now(timezone.utc) + timedelta(minutes=5)
        except ValueError:
            needs_refresh = True

    if not needs_refresh:
        return token

    rt = cfg.get("refresh_token")
    if not rt:
        return token

    form = urllib.parse.urlencode({
        "grant_type": "refresh_token",
        "refresh_token": rt,
        "client_id": WRANGLER_CLIENT_ID,
    }).encode()
    req = urllib.request.Request(
        "https://dash.cloudflare.com/oauth2/token",
        data=form,
        headers={
            "Content-Type": "application/x-www-form-urlencoded",
            "User-Agent": "wrangler/4.0.0",
        },
    )
    with urllib.request.urlopen(req, timeout=20) as resp:
        r = json.loads(resp.read().decode())

    token = r["access_token"]
    new_exp = (
        datetime.now(timezone.utc) + timedelta(seconds=int(r.get("expires_in", 3600)))
    ).strftime("%Y-%m-%dT%H:%M:%S.%f")[:-3] + "Z"
    new_rt = r.get("refresh_token", rt)
    lines = []
    for k, v in cfg.items():
        if k == "oauth_token":
            v = token
        elif k == "refresh_token":
            v = new_rt
        elif k == "expiration_time":
            v = new_exp
        lines.append(f"{k} = {json.dumps(v)}" if isinstance(v, list) else f'{k} = "{v}"')
    cfg_path.write_text("\n".join(lines) + "\n")
    os.chmod(cfg_path, 0o600)
    return token


def resolve_account_id(explicit: str, token: str) -> str:
    if explicit:
        return explicit.strip()
    req = urllib.request.Request(
        "https://api.cloudflare.com/client/v4/accounts",
        headers={"Authorization": f"Bearer {token}", "User-Agent": "wrangler/4.0.0"},
    )
    try:
        with urllib.request.urlopen(req, timeout=20) as resp:
            data = json.loads(resp.read().decode())
    except Exception as exc:
        raise SystemExit(
            f"error: CLOUDFLARE_ACCOUNT_ID not set and /accounts lookup failed ({exc}); pass --account-id or set CLOUDFLARE_ACCOUNT_ID"
        ) from exc
    accts = data.get("result") or []
    if len(accts) == 1:
        return accts[0]["id"]
    if not accts:
        raise SystemExit("error: no Cloudflare accounts found; pass --account-id or set CLOUDFLARE_ACCOUNT_ID")
    raise SystemExit("error: multiple Cloudflare accounts found; pass --account-id or set CLOUDFLARE_ACCOUNT_ID")


def list_existing_keys(account_id: str, bucket: str, token: str) -> dict[str, int]:
    existing: dict[str, int] = {}
    cursor = None
    while True:
        qs = "per_page=1000"
        if cursor:
            qs += f"&cursor={urllib.parse.quote(cursor)}"
        url = f"https://api.cloudflare.com/client/v4/accounts/{account_id}/r2/buckets/{bucket}/objects?{qs}"
        req = urllib.request.Request(
            url, headers={"Authorization": f"Bearer {token}", "User-Agent": "wrangler/4.0.0"}
        )
        with urllib.request.urlopen(req, timeout=30) as resp:
            data = json.loads(resp.read().decode())
        for obj in data.get("result") or []:
            existing[obj["key"]] = int(obj.get("size", 0))
        info = data.get("result_info") or {}
        if info.get("is_truncated") and info.get("cursor"):
            cursor = info["cursor"]
        else:
            break
    return existing


def content_type_for(key: str) -> str:
    base = key
    if base.endswith(".br"):
        base = base[:-3]
    elif base.endswith(".gz") and not base.endswith(".pack.gz"):
        base = base[:-3]
    ext = Path(base).suffix.lower()
    return MIME.get(ext, "application/octet-stream")


def upload_one(account_id: str, bucket: str, token: str, key: str, path: Path) -> tuple[str, int]:
    encoded_key = urllib.parse.quote(key, safe="/")
    url = f"https://api.cloudflare.com/client/v4/accounts/{account_id}/r2/buckets/{bucket}/objects/{encoded_key}"
    data = path.read_bytes()
    headers = {
        "Authorization": f"Bearer {token}",
        "User-Agent": "wrangler/4.0.0",
        "Content-Type": content_type_for(key),
    }
    for attempt in range(3):
        try:
            req = urllib.request.Request(url, data=data, headers=headers, method="PUT")
            with urllib.request.urlopen(req, timeout=180) as resp:
                if resp.status // 100 != 2:
                    raise RuntimeError(f"HTTP {resp.status}")
            return key, len(data)
        except Exception as exc:
            if attempt == 2:
                raise RuntimeError(f"upload {key} failed: {exc}") from exc
    return key, len(data)


def collect_files(dist_dir: Path | None, packs_dir: Path | None) -> list[tuple[str, Path]]:
    items: list[tuple[str, Path]] = []
    if dist_dir:
        for p in sorted(dist_dir.iterdir()):
            if not p.is_file():
                continue
            name = p.name
            # index.html stays on origin so the VPS controls the active release atomically.
            if name.startswith("index.html") or name.startswith(".") or name.endswith(".tar.gz"):
                continue
            items.append((name, p))
    if packs_dir:
        for root, _, files in os.walk(packs_dir):
            for name in sorted(files):
                if name.startswith("."):
                    continue
                p = Path(root) / name
                rel = p.relative_to(packs_dir).as_posix()
                if not (
                    rel.startswith("rbx-assets/")
                    or (rel.startswith("studio-") and rel.endswith(".pack.gz") and "/" not in rel)
                    or rel == "DataModelPatch.rbxm"
                ):
                    continue
                items.append((rel, p))
    return items


def main() -> None:
    ap = argparse.ArgumentParser(description="Upload Rustudio Web static assets to Cloudflare R2")
    ap.add_argument("--dist", type=Path, help="Path to dist/ directory")
    ap.add_argument("--packs", type=Path, help="Path to studio-packs/ directory")
    ap.add_argument("--bucket", default=os.environ.get("R2_BUCKET", DEFAULT_BUCKET))
    ap.add_argument("--account-id", default=os.environ.get("CLOUDFLARE_ACCOUNT_ID", ""))
    ap.add_argument("--skip-existing", action="store_true", help="Skip keys already in R2 with matching size")
    ap.add_argument("--workers", type=int, default=8, help="Concurrent upload threads")
    args = ap.parse_args()

    if not args.dist and not args.packs:
        ap.error("provide --dist and/or --packs")

    token = get_token()
    account_id = resolve_account_id(args.account_id, token)
    items = collect_files(args.dist, args.packs)
    if args.skip_existing:
        existing = list_existing_keys(account_id, args.bucket, token)
        before = len(items)
        items = [(k, p) for k, p in items if existing.get(k) != p.stat().st_size]
        skipped = before - len(items)
        if skipped:
            print(f"Skipping {skipped} unchanged objects already in R2")

    if not items:
        print("Nothing to upload.")
        return

    total_bytes = sum(p.stat().st_size for _, p in items)
    print(f"Uploading {len(items)} files ({total_bytes / (1024 * 1024):.1f} MiB) to r2://{args.bucket} ...")
    done_count = 0
    done_bytes = 0
    with concurrent.futures.ThreadPoolExecutor(max_workers=args.workers) as pool:
        futs = [pool.submit(upload_one, account_id, args.bucket, token, k, p) for k, p in items]
        for fut in concurrent.futures.as_completed(futs):
            k, sz = fut.result()
            done_count += 1
            done_bytes += sz
            if sz >= 1024 * 1024 or done_count == len(items) or done_count % 100 == 0:
                print(f"  [{done_count}/{len(items)}] {k} ({sz / (1024 * 1024):.2f} MiB)")
    print(f"Done: uploaded {done_count} files ({done_bytes / (1024 * 1024):.1f} MiB).")


if __name__ == "__main__":
    main()
