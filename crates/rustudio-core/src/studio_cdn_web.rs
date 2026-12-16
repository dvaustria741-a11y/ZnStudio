//! Direct browser-side Roblox Studio CDN loader (`setup.rbxcdn.com`) for
//! static `wasm32` hosts (e.g. GitHub Pages) that do not host pre-packed
//! `studio-*.pack.gz` bundles.
//!
//! Both `clientsettingscdn.roblox.com` and `setup.rbxcdn.com` return
//! `Access-Control-Allow-Origin: *` and support HTTP `Range` requests
//! (`206 Partial Content` + `Access-Control-Allow-Headers: range`), allowing
//! the browser to fetch Studio's public zips directly from Roblox's CDN and
//! persist them in the browser Cache API (`rustudio-studio-cdn-v1`) so repeat
//! visits load offline from local disk cache with zero Roblox assets hosted on
//! the static site.

use std::cell::RefCell;
use std::io::Read as _;

use wasm_bindgen::JsCast as _;
use wasm_bindgen_futures::JsFuture;

const STUDIO_VERSION_URL: &str =
    "https://clientsettingscdn.roblox.com/v2/client-version/WindowsStudio64";
const STUDIO_CDN: &str = "https://setup.rbxcdn.com";
const CLASSIC_OOF_PKG: &str = "version-58ed123c874e44c1-content-sounds.zip";
const CACHE_NAME: &str = "rustudio-studio-cdn-v1";

thread_local! {
    static CACHED_VERSION: RefCell<Option<String>> = const { RefCell::new(None) };
}

async fn open_cache() -> Option<web_sys::Cache> {
    let win = web_sys::window()?;
    let caches = win.caches().ok()?;
    let val = JsFuture::from(caches.open(CACHE_NAME)).await.ok()?;
    val.dyn_into::<web_sys::Cache>().ok()
}

async fn cache_get_bytes(key_url: &str) -> Option<Vec<u8>> {
    let cache = open_cache().await?;
    let matched = JsFuture::from(cache.match_with_str(key_url)).await.ok()?;
    if matched.is_undefined() || matched.is_null() {
        return None;
    }
    let resp: web_sys::Response = matched.dyn_into().ok()?;
    if !resp.ok() {
        return None;
    }
    let ab = JsFuture::from(resp.array_buffer().ok()?).await.ok()?;
    Some(js_sys::Uint8Array::new(&ab).to_vec())
}

async fn cache_put_bytes(key_url: &str, bytes: &[u8]) {
    let Some(cache) = open_cache().await else {
        return;
    };
    let arr = js_sys::Uint8Array::from(bytes);
    let Ok(resp) = web_sys::Response::new_with_opt_buffer_source(Some(&arr)) else {
        return;
    };
    let _ = JsFuture::from(cache.put_with_str(key_url, &resp)).await;
}

fn proxy_fallback_url(url: &str) -> Option<String> {
    let rest = url.strip_prefix("https://")?;
    let (host, path) = rest.split_once('/')?;
    if host.ends_with(".rbxcdn.com") || host.ends_with(".roblox.com") {
        Some(format!("./__rbx/{host}/{path}"))
    } else {
        None
    }
}

async fn fetch_cors_once(
    url: &str,
    range: Option<(u64, u64)>,
) -> Result<(Vec<u8>, Option<u64>), String> {
    let win = web_sys::window().ok_or_else(|| "no browser window".to_string())?;
    let init = web_sys::RequestInit::new();
    init.set_method("GET");
    init.set_mode(web_sys::RequestMode::Cors);
    if let Some((start, end)) = range {
        let headers = web_sys::Headers::new().map_err(|e| format!("Headers::new: {e:?}"))?;
        headers
            .set("Range", &format!("bytes={start}-{end}"))
            .map_err(|e| format!("set Range: {e:?}"))?;
        init.set_headers(&headers);
    }
    let req = web_sys::Request::new_with_str_and_init(url, &init)
        .map_err(|e| format!("Request({url}): {e:?}"))?;
    let resp_val = JsFuture::from(win.fetch_with_request(&req))
        .await
        .map_err(|e| format!("fetch {url}: {e:?}"))?;
    let resp: web_sys::Response = resp_val
        .dyn_into()
        .map_err(|_| format!("fetch {url}: response cast failed"))?;
    if !resp.ok() {
        return Err(format!("fetch {url}: HTTP {}", resp.status()));
    }
    let total_len = resp
        .headers()
        .get("content-range")
        .ok()
        .flatten()
        .and_then(|v| v.rsplit('/').next()?.trim().parse::<u64>().ok())
        .or_else(|| {
            resp.headers()
                .get("content-length")
                .ok()
                .flatten()
                .and_then(|v| v.trim().parse::<u64>().ok())
        });
    let ab_promise = resp
        .array_buffer()
        .map_err(|e| format!("fetch {url}: array_buffer: {e:?}"))?;
    let ab = JsFuture::from(ab_promise)
        .await
        .map_err(|e| format!("fetch {url}: body: {e:?}"))?;
    Ok((js_sys::Uint8Array::new(&ab).to_vec(), total_len))
}

async fn fetch_cors(url: &str, range: Option<(u64, u64)>) -> Result<(Vec<u8>, Option<u64>), String> {
    match fetch_cors_once(url, range).await {
        Ok(res) => Ok(res),
        Err(first_err) => {
            if let Some(proxied) = proxy_fallback_url(url) {
                if let Ok(res) = fetch_cors_once(&proxied, range).await {
                    return Ok(res);
                }
            }
            Err(first_err)
        }
    }
}

async fn fetch_head_length_once(url: &str) -> Result<u64, String> {
    let win = web_sys::window().ok_or_else(|| "no browser window".to_string())?;
    let init = web_sys::RequestInit::new();
    init.set_method("HEAD");
    init.set_mode(web_sys::RequestMode::Cors);
    let req = web_sys::Request::new_with_str_and_init(url, &init)
        .map_err(|e| format!("HEAD {url}: {e:?}"))?;
    let resp_val = JsFuture::from(win.fetch_with_request(&req))
        .await
        .map_err(|e| format!("HEAD {url}: {e:?}"))?;
    let resp: web_sys::Response = resp_val
        .dyn_into()
        .map_err(|_| format!("HEAD {url}: response cast failed"))?;
    if !resp.ok() {
        return Err(format!("HEAD {url}: HTTP {}", resp.status()));
    }
    resp.headers()
        .get("content-length")
        .ok()
        .flatten()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .ok_or_else(|| format!("HEAD {url}: missing Content-Length"))
}

async fn fetch_head_length(url: &str) -> Result<u64, String> {
    match fetch_head_length_once(url).await {
        Ok(len) => Ok(len),
        Err(first_err) => {
            if let Some(proxied) = proxy_fallback_url(url) {
                if let Ok(len) = fetch_head_length_once(&proxied).await {
                    return Ok(len);
                }
            }
            Err(first_err)
        }
    }
}

fn extract_one_from_zip_bytes(zip_bytes: &[u8], target_file: &str) -> Result<Vec<u8>, String> {
    let tail_start = zip_bytes.len().saturating_sub(65557);
    let tail = &zip_bytes[tail_start..];
    let eocd = tail
        .windows(4)
        .rposition(|w| w == b"PK\x05\x06")
        .ok_or_else(|| "ZIP EOCD not found".to_string())?;
    if eocd + 22 > tail.len() {
        return Err("truncated ZIP EOCD".to_string());
    }
    let cd_size = u32::from_le_bytes(tail[eocd + 12..eocd + 16].try_into().unwrap()) as usize;
    let cd_off = u32::from_le_bytes(tail[eocd + 16..eocd + 20].try_into().unwrap()) as usize;
    if cd_off + cd_size > zip_bytes.len() {
        return Err("ZIP central directory out of bounds".to_string());
    }
    let cd = &zip_bytes[cd_off..cd_off + cd_size];
    let wanted = target_file.to_ascii_lowercase();
    let wanted_suffix = format!("/{wanted}");
    let mut pos = 0usize;
    while pos + 46 <= cd.len() {
        if &cd[pos..pos + 4] != b"PK\x01\x02" {
            break;
        }
        let method = u16::from_le_bytes(cd[pos + 10..pos + 12].try_into().unwrap());
        let comp_size = u32::from_le_bytes(cd[pos + 20..pos + 24].try_into().unwrap()) as usize;
        let uncomp_size = u32::from_le_bytes(cd[pos + 24..pos + 28].try_into().unwrap()) as usize;
        let name_len = u16::from_le_bytes(cd[pos + 28..pos + 30].try_into().unwrap()) as usize;
        let extra_len = u16::from_le_bytes(cd[pos + 30..pos + 32].try_into().unwrap()) as usize;
        let comment_len = u16::from_le_bytes(cd[pos + 32..pos + 34].try_into().unwrap()) as usize;
        let local_off = u32::from_le_bytes(cd[pos + 42..pos + 46].try_into().unwrap()) as usize;

        let name_end = pos + 46 + name_len;
        if name_end > cd.len() {
            break;
        }
        let name = String::from_utf8_lossy(&cd[pos + 46..name_end])
            .replace('\\', "/")
            .to_ascii_lowercase();
        pos = name_end + extra_len + comment_len;

        if name == wanted || name.ends_with(&wanted_suffix) {
            if local_off + 30 > zip_bytes.len() {
                return Err("short local file header".to_string());
            }
            let l_name = u16::from_le_bytes(zip_bytes[local_off + 26..local_off + 28].try_into().unwrap()) as usize;
            let l_extra = u16::from_le_bytes(zip_bytes[local_off + 28..local_off + 30].try_into().unwrap()) as usize;
            let data_start = local_off + 30 + l_name + l_extra;
            if data_start + comp_size > zip_bytes.len() {
                return Err("ZIP entry data out of bounds".to_string());
            }
            let raw = &zip_bytes[data_start..data_start + comp_size];
            return match method {
                0 => Ok(raw.to_vec()),
                8 => {
                    let mut buf = Vec::with_capacity(uncomp_size.min(64 * 1024 * 1024));
                    let mut dec = flate2::read::DeflateDecoder::new(raw);
                    dec.read_to_end(&mut buf)
                        .map_err(|e| format!("inflate {target_file}: {e}"))?;
                    Ok(buf)
                }
                other => Err(format!("unsupported ZIP method {other}")),
            };
        }
    }
    Err(format!("{target_file} not found in zip"))
}

/// Fetches `uuhhh.mp3` from the tiny 344 KB classic sounds archive in a single
/// simple GET (no Range / OPTIONS preflights) with CacheStorage persistence.
async fn fetch_classic_oof_from_cdn() -> Result<Vec<u8>, String> {
    let oof_url = format!("{STUDIO_CDN}/{CLASSIC_OOF_PKG}");
    let oof_key = format!("{STUDIO_CDN}/__extracted/classic-oof/uuhhh.mp3");
    if let Some(hit) = cache_get_bytes(&oof_key).await {
        return Ok(hit);
    }
    let (zip_bytes, _) = fetch_cors(&oof_url, None).await?;
    let out = extract_one_from_zip_bytes(&zip_bytes, "uuhhh.mp3")?;
    cache_put_bytes(&oof_key, &out).await;
    Ok(out)
}

async fn fetch_cached_zip(url: &str) -> Result<Vec<u8>, String> {
    if let Some(hit) = cache_get_bytes(url).await {
        return Ok(hit);
    }
    let (bytes, _) = fetch_cors(url, None).await?;
    cache_put_bytes(url, &bytes).await;
    Ok(bytes)
}

/// Extracts multiple files from a single remote ZIP archive using HTTP Range
/// requests, fetching the EOCD and Central Directory at most once for all
/// uncached targets.
async fn fetch_many_from_remote_zip(
    url: &str,
    targets: &[(&str, String)],
) -> Vec<Result<Vec<u8>, String>> {
    let mut results: Vec<Option<Result<Vec<u8>, String>>> = vec![None; targets.len()];
    let mut missing: Vec<usize> = Vec::new();
    for (i, &(_, ref cache_key)) in targets.iter().enumerate() {
        if let Some(hit) = cache_get_bytes(cache_key).await {
            results[i] = Some(Ok(hit));
        } else {
            missing.push(i);
        }
    }
    if missing.is_empty() {
        return results.into_iter().map(|r| r.unwrap()).collect();
    }

    let cd = match async {
        let total = fetch_head_length(url).await?;
        let tail_size = total.min(65557);
        let (tail, _) = fetch_cors(url, Some((total - tail_size, total - 1))).await?;
        let eocd = tail
            .windows(4)
            .rposition(|w| w == b"PK\x05\x06")
            .ok_or_else(|| format!("{url}: ZIP EOCD not found"))?;
        if eocd + 22 > tail.len() {
            return Err(format!("{url}: truncated ZIP EOCD"));
        }
        let cd_size = u32::from_le_bytes(tail[eocd + 12..eocd + 16].try_into().unwrap()) as u64;
        let cd_off = u32::from_le_bytes(tail[eocd + 16..eocd + 20].try_into().unwrap()) as u64;
        let (cd, _) = fetch_cors(url, Some((cd_off, cd_off + cd_size - 1))).await?;
        Ok::<Vec<u8>, String>(cd)
    }
    .await
    {
        Ok(cd) => cd,
        Err(e) => {
            for i in missing {
                results[i] = Some(Err(e.clone()));
            }
            return results.into_iter().map(|r| r.unwrap()).collect();
        }
    };

    struct EntryLoc {
        method: u16,
        comp_size: u64,
        uncomp_size: usize,
        local_off: u64,
    }
    let mut entries: Vec<(String, EntryLoc)> = Vec::new();
    let mut pos = 0usize;
    while pos + 46 <= cd.len() {
        if &cd[pos..pos + 4] != b"PK\x01\x02" {
            break;
        }
        let method = u16::from_le_bytes(cd[pos + 10..pos + 12].try_into().unwrap());
        let comp_size = u32::from_le_bytes(cd[pos + 20..pos + 24].try_into().unwrap()) as u64;
        let uncomp_size = u32::from_le_bytes(cd[pos + 24..pos + 28].try_into().unwrap()) as usize;
        let name_len = u16::from_le_bytes(cd[pos + 28..pos + 30].try_into().unwrap()) as usize;
        let extra_len = u16::from_le_bytes(cd[pos + 30..pos + 32].try_into().unwrap()) as usize;
        let comment_len = u16::from_le_bytes(cd[pos + 32..pos + 34].try_into().unwrap()) as usize;
        let local_off = u32::from_le_bytes(cd[pos + 42..pos + 46].try_into().unwrap()) as u64;
        let name_end = pos + 46 + name_len;
        if name_end > cd.len() {
            break;
        }
        let name = String::from_utf8_lossy(&cd[pos + 46..name_end])
            .replace('\\', "/")
            .to_ascii_lowercase();
        pos = name_end + extra_len + comment_len;
        entries.push((
            name,
            EntryLoc {
                method,
                comp_size,
                uncomp_size,
                local_off,
            },
        ));
    }

    for i in missing {
        let (target_file, ref cache_key) = targets[i];
        let wanted = target_file.to_ascii_lowercase();
        let wanted_suffix = format!("/{wanted}");
        let found = entries
            .iter()
            .find(|(name, _)| *name == wanted || name.ends_with(&wanted_suffix))
            .map(|(_, loc)| loc);
        let Some(loc) = found else {
            results[i] = Some(Err(format!("{url}: {target_file} not found")));
            continue;
        };
        let res = async {
            let (lfh, _) = fetch_cors(url, Some((loc.local_off, loc.local_off + 29))).await?;
            if lfh.len() < 30 {
                return Err(format!("{url}: short local file header"));
            }
            let l_name = u16::from_le_bytes(lfh[26..28].try_into().unwrap()) as u64;
            let l_extra = u16::from_le_bytes(lfh[28..30].try_into().unwrap()) as u64;
            let data_start = loc.local_off + 30 + l_name + l_extra;
            let (raw, _) = fetch_cors(url, Some((data_start, data_start + loc.comp_size - 1))).await?;
            let out = match loc.method {
                0 => raw,
                8 => {
                    let mut buf = Vec::with_capacity(loc.uncomp_size.min(64 * 1024 * 1024));
                    let mut dec = flate2::read::DeflateDecoder::new(&raw[..]);
                    dec.read_to_end(&mut buf)
                        .map_err(|e| format!("{url}: inflate {target_file}: {e}"))?;
                    buf
                }
                other => return Err(format!("{url}: unsupported ZIP method {other}")),
            };
            cache_put_bytes(cache_key, &out).await;
            Ok(out)
        }
        .await;
        results[i] = Some(res);
    }

    results.into_iter().map(|r| r.unwrap()).collect()
}

/// Extracts a single file from a remote ZIP archive using HTTP Range requests,
/// caching the extracted payload in CacheStorage for instant repeat loads.
async fn fetch_one_from_remote_zip(url: &str, target_file: &str, cache_key: &str) -> Result<Vec<u8>, String> {
    let mut res = fetch_many_from_remote_zip(url, &[(target_file, cache_key.to_string())]).await;
    res.pop().unwrap_or_else(|| Err(format!("{url}: {target_file} missing")))
}

/// Resolves and memoizes the current public WindowsStudio64 upload version.
pub async fn studio_version() -> Result<String, String> {
    if let Some(v) = CACHED_VERSION.with(|c| c.borrow().clone()) {
        return Ok(v);
    }
    let (bytes, _) = fetch_cors(STUDIO_VERSION_URL, None).await?;
    let val: serde_json::Value =
        serde_json::from_slice(&bytes).map_err(|e| format!("Studio version JSON: {e}"))?;
    let ver = val
        .get("clientVersionUpload")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "missing clientVersionUpload".to_string())?;
    if !ver.starts_with("version-")
        || !ver["version-".len()..].bytes().all(|b| b.is_ascii_alphanumeric())
    {
        return Err(format!("unexpected Studio version: {ver}"));
    }
    let ver = ver.to_string();
    CACHED_VERSION.with(|c| *c.borrow_mut() = Some(ver.clone()));
    Ok(ver)
}

async fn install_cdn_zip(
    ver: &str,
    pkg: &str,
    mount_prefix: &str,
    filter: impl Fn(&str) -> bool,
) -> Result<usize, String> {
    let url = format!("{STUDIO_CDN}/{ver}-{pkg}");
    let zip_bytes = fetch_cached_zip(&url).await?;
    super::install_zip_entries(&zip_bytes, mount_prefix, filter)
}

/// Returns `true` for the default `PlayerScripts` tree needed by Play mode
/// (`PlayerScriptsLoader`, `PlayerModule`, `CameraModule`, `ControlModule`,
/// `RbxCharacterSounds`, and IAS `PlayerScripts.rbxp`). Kept in Stage 1 boot
/// so mobile/console browsers that skip `load_extra_from_cdn` still get full
/// character controls, camera attachment, and `TouchGui`.
fn is_boot_player_script(raw_name: &str) -> bool {
    let low = raw_name.trim_start_matches('/').to_ascii_lowercase();
    low.starts_with("playerscripts/")
        && !low.starts_with("playerscripts/starterplayerscripts_old/")
        && !low.ends_with(".spec.lua")
}

/// Returns `true` for the tiny Play/Touch UI and avatar textures needed at
/// boot (matching `scripts/build-web-bundle.py` Stage 1) so `TouchGui`
/// thumbstick/jump sprites and avatar faces render when `studio-extra` is
/// skipped.
fn is_boot_play_texture(raw_name: &str) -> bool {
    let low = raw_name.trim_start_matches('/').to_ascii_lowercase();
    matches!(
        low.as_str(),
        "spawnlocation.png"
            | "face.png"
            | "particles/sparkles_main.dds"
            | "mouselockedcursor.png"
            | "cursors/crossmouseicon.png"
            | "ui/touchcontrolssheet.png"
            | "ui/input/touchcontrolssheetv2.png"
            | "ui/input/jumpbuttonpressed.png"
            | "ui/input/jumpbuttonpressed@2x.png"
            | "ui/input/jumpbuttonregular.png"
            | "ui/input/jumpbuttonregular@2x.png"
            | "ui/dpadsheet.png"
            | "ui/traildot.png"
            | "ui/waypoint.png"
    )
}

/// Stage 1 (boot essentials): fonts, skyboxes, studs/BRDF LUT, terrain,
/// ViewSelector cube, avatar rigs, PlayerScripts, Play/Touch UI textures,
/// sounds, and `ReflectionMetadata.xml`.
pub async fn load_boot_from_cdn() -> Result<usize, String> {
    let ver = studio_version().await?;
    let mut total = 0usize;

    let refl_url = format!("{STUDIO_CDN}/{ver}-RobloxStudio.zip");
    let refl_key = format!("{STUDIO_CDN}/__extracted/{ver}/ReflectionMetadata.xml");
    match fetch_one_from_remote_zip(&refl_url, "ReflectionMetadata.xml", &refl_key).await {
        Ok(bytes) => {
            super::insert_studio_file("ReflectionMetadata.xml", bytes)?;
            total += 1;
        }
        Err(e) => log::warn!("CDN ReflectionMetadata.xml fetch failed: {e}"),
    }

    const BOOT_PKGS: &[(&str, &str)] = &[
        ("content-fonts.zip", "content/fonts"),
        ("content-textures3.zip", "PlatformContent/pc/textures"),
        ("content-terrain.zip", "PlatformContent/pc/terrain"),
        ("studiocontent-models.zip", "StudioContent/models"),
        ("content-avatar.zip", "content/avatar"),
        ("content-sounds.zip", "content/sounds"),
        ("content-sky.zip", "content/sky"),
    ];
    for &(pkg, mount) in BOOT_PKGS {
        match install_cdn_zip(&ver, pkg, mount, |_| true).await {
            Ok(n) => total += n,
            Err(e) => log::warn!("CDN boot package {pkg} failed: {e}"),
        }
    }
    for (pkg, mount, filter) in [
        (
            "extracontent-scripts.zip",
            "ExtraContent/scripts",
            is_boot_player_script as fn(&str) -> bool,
        ),
        (
            "content-textures2.zip",
            "content/textures",
            is_boot_play_texture as fn(&str) -> bool,
        ),
    ] {
        match install_cdn_zip(&ver, pkg, mount, filter).await {
            Ok(n) => total += n,
            Err(e) => log::warn!("CDN boot package {pkg} failed: {e}"),
        }
    }
    Ok(total)
}

/// Stage 2 (background): remaining Studio textures, SVG icons, PlayerScripts,
/// models/configs, and classic death sound (`uuhhh.mp3`).
pub async fn load_extra_from_cdn() -> Result<usize, String> {
    let ver = studio_version().await?;
    let mut total = 0usize;

    const EXTRA_PKGS: &[(&str, &str)] = &[
        ("content-textures2.zip", "content/textures"),
        ("studiocontent-textures.zip", "StudioContent/textures"),
        ("content-studio_svg_textures.zip", "content/studio_svg_textures"),
        ("extracontent-scripts.zip", "ExtraContent/scripts"),
        ("extracontent-textures.zip", "ExtraContent/textures"),
        ("content-models.zip", "content/models"),
        ("content-configs.zip", "content/configs"),
        ("content-platform-fonts.zip", "PlatformContent/pc/fonts"),
    ];
    for &(pkg, mount) in EXTRA_PKGS {
        match install_cdn_zip(&ver, pkg, mount, |_| true).await {
            Ok(n) => total += n,
            Err(e) => log::warn!("CDN extra package {pkg} failed: {e}"),
        }
    }

    if let Ok(bytes) = fetch_classic_oof_from_cdn().await {
        let _ = super::insert_studio_file("classic-sounds/uuhhh.mp3", bytes);
        total += 1;
    }
    Ok(total)
}

/// Stage 3a (CoreGui UI sprites & BuilderIcons fonts).
pub async fn load_coreui_from_cdn() -> Result<usize, String> {
    let ver = studio_version().await?;
    install_cdn_zip(
        &ver,
        "extracontent-luapackages.zip",
        "ExtraContent/LuaPackages",
        |name| {
            let low = name.to_ascii_lowercase();
            low.ends_with(".png")
                || low.ends_with(".ttf")
                || low.ends_with(".otf")
                || low.ends_with(".dds")
                || low.ends_with(".webp")
                || low.ends_with("buildericons.json")
        },
    )
    .await
}

/// On-demand sounds pack (for mobile browsers that skipped `studio-extra.pack.gz`,
/// or local bundles built without `content/sounds`).
pub async fn load_sounds_from_cdn() -> Result<usize, String> {
    let ver = studio_version().await?;
    let mut total = 0usize;
    match install_cdn_zip(&ver, "content-sounds.zip", "content/sounds", |_| true).await {
        Ok(n) => total += n,
        Err(e) => log::warn!("CDN sounds package content-sounds.zip failed: {e}"),
    }
    if let Ok(bytes) = fetch_classic_oof_from_cdn().await {
        let _ = super::insert_studio_file("classic-sounds/uuhhh.mp3", bytes);
        total += 1;
    }
    Ok(total)
}

/// On-demand Studio SVG textures pack (for local bundles built without
/// `content/studio_svg_textures`, or mobile browsers that skipped `studio-extra.pack.gz`).
pub async fn load_svg_textures_from_cdn() -> Result<usize, String> {
    let ver = studio_version().await?;
    install_cdn_zip(
        &ver,
        "content-studio_svg_textures.zip",
        "content/studio_svg_textures",
        |_| true,
    )
    .await
}

/// Stage 3b (`DataModelPatch.rbxm` + sibling CoreScript models extracted via
/// HTTP Range from `extracontent-models.zip` in a single Central Directory pass).
pub async fn load_core_patch_from_cdn() -> Result<Vec<u8>, String> {
    let ver = studio_version().await?;
    let url = format!("{STUDIO_CDN}/{ver}-extracontent-models.zip");
    let specs: [(&str, Option<&str>); 4] = [
        (
            "AvatarContextMenu/AvatarContextArrow.rbxm",
            Some("ExtraContent/models/AvatarContextMenu/AvatarContextArrow.rbxm"),
        ),
        (
            "AccessoryAdjustment/Ring.rbxm",
            Some("ExtraContent/models/AccessoryAdjustment/Ring.rbxm"),
        ),
        (
            "ServerCoreScripts.rbxm",
            Some("ExtraContent/models/ServerCoreScripts.rbxm"),
        ),
        ("DataModelPatch.rbxm", None),
    ];
    let targets: Vec<(&str, String)> = specs
        .iter()
        .map(|&(target, _)| (target, format!("{STUDIO_CDN}/__extracted/{ver}/{target}")))
        .collect();
    let results = fetch_many_from_remote_zip(&url, &targets).await;
    let mut patch_res = Err(format!("{url}: DataModelPatch.rbxm missing"));
    for ((_, vfs_path), res) in specs.iter().zip(results.into_iter()) {
        if let Some(vfs) = vfs_path {
            if let Ok(bytes) = res {
                let _ = super::insert_studio_file(vfs, bytes);
            }
        } else {
            patch_res = res;
        }
    }
    patch_res
}
