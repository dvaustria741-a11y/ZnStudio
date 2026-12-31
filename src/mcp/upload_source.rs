//! What `upload_asset` / `upload_assets` take as a file: a path on this
//! device, a `data:` URI, or an https URL rustudio downloads. A URL comes
//! from an agent, so it must not reach what only this device can: every
//! address is checked where the connection resolves it, redirects included.

use std::io::Read;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::PathBuf;

use rustudio_account::cloud::UploadedAsset;
use rustudio_account::session::Session;
use rustudio_core::asset_import;
use ureq::unversioned::resolver::{DefaultResolver, ResolvedSocketAddrs, Resolver};
use ureq::unversioned::transport::{DefaultConnector, NextTimeout};

use crate::asset_manager::api::{classify_import_bytes, classify_import_file, upload_import_item_ex};
use crate::asset_manager::ImportItem;

/// The most bytes a `data:` URI or a download may hold. In base64 it stays
/// under the 32 MiB the web relay takes in one message (scripts/mcp-relay.mjs).
const MAX_BYTES: usize = 20 << 20;

const UNREADABLE: &str = "Paths are read on the device rustudio runs on, with rustudio's own permissions; if it can't reach the file, pass its content as a data: URI (data:image/png;base64,...)";

fn unsupported(what: &str) -> String {
    format!("Unsupported file format for {what} (supported: png, jpg, jpeg, bmp, tga, mp3, ogg, wav, flac, rbxm, rbxmx, fbx, obj, gltf, glb)")
}

/// The item a `file` argument names. A URL is downloaded at its upload.
pub(super) fn item(file: &str) -> Result<ImportItem, String> {
    if file.starts_with("data:") {
        return data_item(file);
    }
    if file.starts_with("https://") {
        let name = url_file_name(file);
        let mut item = classify_import_bytes(name, Vec::new()).ok_or_else(|| unsupported(file))?;
        if item.mime == "application/zip" {
            return Err(unsupported(file));
        }
        item.path = PathBuf::from(file);
        item.bytes = None;
        return Ok(item);
    }
    if file.starts_with("http://") {
        return Err(format!("{file}: only https URLs are downloaded"));
    }
    let path = PathBuf::from(file);
    if !path.is_absolute() {
        return Err(format!("{file:?} must be an absolute path, a data: URI or an https URL (rustudio's working folder isn't the agent's)"));
    }
    match std::fs::metadata(&path) {
        Ok(m) if !m.is_file() => return Err(format!("{file} isn't a file")),
        Ok(_) => std::fs::File::open(&path).map(|_| ()),
        Err(e) => Err(e),
    }
    .map_err(|e| format!("{file}: {e}. {UNREADABLE}"))?;
    classify_import_file(&path).ok_or_else(|| unsupported(file))
}

/// The error for a `dir` that can't be listed.
pub(super) fn check_dir(dir: &std::path::Path) -> Result<(), String> {
    std::fs::read_dir(dir).map(|_| ()).map_err(|e| format!("{}: {e}. {UNREADABLE}, in \"files\"", dir.display()))
}

fn data_item(uri: &str) -> Result<ImportItem, String> {
    let (head, payload) = uri.split_once(',').ok_or("a data: URI needs a comma before its content")?;
    let mime = head["data:".len()..].split(';').next().unwrap_or("").to_ascii_lowercase();
    let too_big = || format!("The data: URI is over the {} MiB limit", MAX_BYTES >> 20);
    // (before decoding it; line breaks don't count)
    if payload.bytes().filter(|b| !b.is_ascii_whitespace()).count() > MAX_BYTES.div_ceil(3) * 4 {
        return Err(too_big());
    }
    let bytes = asset_import::decode_data_uri(uri).ok_or("The data: URI must be base64 (data:image/png;base64,...)")?;
    if bytes.len() > MAX_BYTES {
        return Err(too_big());
    }
    if bytes.is_empty() {
        return Err("The data: URI is empty".into());
    }
    let ext = match mime.as_str() {
        "image/png" => "png",
        "image/jpeg" | "image/jpg" => "jpg",
        "image/bmp" => "bmp",
        "image/tga" | "image/x-tga" => "tga",
        "audio/mpeg" | "audio/mp3" => "mp3",
        "audio/ogg" => "ogg",
        "audio/wav" | "audio/x-wav" => "wav",
        "audio/flac" => "flac",
        "model/gltf-binary" => "glb",
        "model/gltf+json" => "gltf",
        "model/obj" => "obj",
        "model/fbx" => "fbx",
        // No type, or one that says nothing: what the content starts with.
        _ if rustudio_core::fbx::is_fbx(&bytes) => "fbx",
        _ => asset_import::detect_asset_extension(&bytes).unwrap_or(""),
    };
    classify_import_bytes(&format!("Asset.{ext}"), bytes).ok_or_else(|| unsupported(&format!("a data: URI of type {mime:?}")))
}

/// The last segment of a URL's path.
fn url_file_name(url: &str) -> &str {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    path.splitn(4, '/').nth(3).and_then(|p| p.rsplit('/').next()).unwrap_or("")
}

/// Uploads `item`, downloading it first when it is a URL.
pub(super) fn upload(
    session: &Session,
    item: &ImportItem,
    group_id: Option<u64>,
    asset_id: Option<u64>,
    expected_price: Option<u64>,
    resolve_image_id: bool,
) -> Result<UploadedAsset, String> {
    let fetched;
    let item = match item.path.to_str().filter(|p| p.starts_with("https://")) {
        Some(url) => {
            let bytes = download(&agent(is_public, true), url)?;
            fetched = ImportItem { path: PathBuf::from(url_file_name(url)), bytes: Some(bytes), ..item.clone() };
            &fetched
        }
        None => item,
    };
    upload_import_item_ex(session, item, group_id, asset_id, expected_price, resolve_image_id)
}

/// Whether `ip` is on the public internet: not this device, its network, or
/// a range IANA keeps for special purposes.
fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, c, _] = v4.octets();
            !(matches!(a, 0 | 10 | 127 | 224..=255)
                || (a == 100 && b & 0xc0 == 64)
                || (a == 169 && b == 254)
                || (a == 172 && b & 0xf0 == 16)
                || (a == 192 && (b == 168 || (b == 0 && matches!(c, 0 | 2)) || (b == 88 && c == 99)))
                || (a == 198 && (b & 0xfe == 18 || (b == 51 && c == 100)))
                || (a == 203 && b == 0 && c == 113))
        }
        IpAddr::V6(v6) => {
            let s = v6.segments();
            // NAT64, as mobile networks without IPv4 give for a v4 host.
            if s[..6] == [0x64, 0xff9b, 0, 0, 0, 0] {
                return is_public(IpAddr::V4(embedded_v4(v6)));
            }
            // Global unicast, less Teredo and the other 2001::/23 protocols,
            // documentation and 6to4 (both can carry a private v4 address).
            s[0] & 0xe000 == 0x2000
                && !(s[0] == 0x2001 && (s[1] < 0x200 || s[1] == 0xdb8))
                && s[0] != 0x2002
                && !(s[0] == 0x3fff && s[1] < 0x1000)
        }
    }
}

fn embedded_v4(v6: Ipv6Addr) -> Ipv4Addr {
    let o = v6.octets();
    Ipv4Addr::new(o[12], o[13], o[14], o[15])
}

/// Looks a host up, and refuses it when any address isn't `allowed`. The
/// connection is made to the addresses checked here, so a second DNS answer
/// can't swap them.
#[derive(Debug)]
struct Checked {
    dns: DefaultResolver,
    allowed: fn(IpAddr) -> bool,
}

impl Resolver for Checked {
    fn resolve(&self, uri: &ureq::http::Uri, config: &ureq::config::Config, timeout: NextTimeout) -> Result<ResolvedSocketAddrs, ureq::Error> {
        let found = self.dns.resolve(uri, config, timeout)?;
        match found.iter().find(|a| !(self.allowed)(a.ip())) {
            Some(a) => Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                format!("{} is at {}, a private or local address: rustudio doesn't download from those for an agent", uri.host().unwrap_or("the host"), a.ip()),
            )
            .into()),
            None => Ok(found),
        }
    }
}

fn agent(allowed: fn(IpAddr) -> bool, https_only: bool) -> ureq::Agent {
    let config = ureq::Agent::config_builder()
        .https_only(https_only)
        .max_redirects(5)
        // (a proxy would look the host up itself, unchecked)
        .proxy(None)
        .timeout_global(Some(std::time::Duration::from_secs(60)))
        .build();
    ureq::Agent::with_parts(config, DefaultConnector::default(), Checked { dns: DefaultResolver::default(), allowed })
}

fn download(agent: &ureq::Agent, url: &str) -> Result<Vec<u8>, String> {
    let resp = agent.get(url).call().map_err(|e| format!("{url}: {e}"))?;
    let mut bytes = Vec::new();
    // (counted after any decompression)
    resp.into_body()
        .into_reader()
        .take(MAX_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("{url}: {e}"))?;
    if bytes.len() > MAX_BYTES {
        return Err(format!("{url} is over the {} MiB limit", MAX_BYTES >> 20));
    }
    if bytes.is_empty() {
        return Err(format!("{url} is empty"));
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn data_uris_become_items_of_their_type() {
        let png = item("data:image/png;base64,iVBORw0KGgo=").unwrap();
        assert_eq!((png.asset_type, png.mime, png.display_name.as_str()), ("Decal", "image/png", "Asset"));
        assert_eq!(png.bytes.as_deref(), Some(&b"\x89PNG\r\n\x1a\n"[..]));
        // No useful type: the content says.
        assert_eq!(item("data:application/octet-stream;base64,iVBORw0KGgo=").unwrap().mime, "image/png");
        for (uri, says) in [
            ("data:image/png,plain", "must be base64"),
            ("data:image/png;base64,***", "must be base64"),
            ("data:image/png;base64,", "empty"),
            ("data:image/png;base64", "comma"),
            ("data:text/plain;base64,aGVsbG8=", "Unsupported file format"),
        ] {
            let e = item(uri).unwrap_err();
            assert!(e.contains(says), "{uri}: {e}");
        }
        let over = format!("data:image/png;base64,{}", "A".repeat((MAX_BYTES + 3).div_ceil(3) * 4));
        assert!(item(&over).unwrap_err().contains("over the 20 MiB limit"));
    }

    #[test]
    fn an_unreadable_path_says_where_paths_are_read() {
        let missing_dir = std::env::temp_dir().join("rustudio-nowhere-missing-dir");
        for path in [
            missing_dir.join("gem.png"),
            missing_dir.join("else").join("pack.glb"),
        ] {
            let e = item(&path.to_string_lossy()).unwrap_err();
            assert!(e.contains("on the device rustudio runs on") && e.contains("data: URI"), "{e}");
        }
        assert!(check_dir(&missing_dir).unwrap_err().contains("on the device rustudio runs on"));
        assert!(item("gem.png").unwrap_err().contains("absolute path"));
    }

    #[test]
    fn urls_are_https_and_named_by_their_path() {
        let i = item("https://example.com/a/gem.png?sig=1/2.exe#x").unwrap();
        assert_eq!((i.display_name.as_str(), i.mime), ("gem", "image/png"));
        assert!(item("http://example.com/gem.png").unwrap_err().contains("only https"));
        assert!(item("https://example.com/archive.zip").unwrap_err().contains("Unsupported file format"));
        assert!(item("https://example.png").is_err());
        assert!(item("https://example.com/gem").is_err());
    }

    #[test]
    fn only_public_addresses_are_public() {
        for ip in ["8.8.8.8", "100.128.0.1", "172.32.0.1", "192.0.1.1", "2606:4700::1111", "64:ff9b::808:808"] {
            assert!(is_public(ip.parse().unwrap()), "{ip}");
        }
        for ip in [
            "0.0.0.0", "10.1.2.3", "100.64.0.1", "127.0.0.1", "169.254.169.254", "172.16.0.1", "172.31.255.255", "192.168.1.1", "198.18.0.1", "224.0.0.1",
            "255.255.255.255", "::", "::1", "::ffff:127.0.0.1", "::ffff:8.8.8.8", "fe80::1", "fc00::1", "fd12::1", "ff02::1", "2001::1", "2001:db8::1",
            "2002:7f00:1::", "64:ff9b::7f00:1", "64:ff9b::a00:1",
        ] {
            assert!(!is_public(ip.parse().unwrap()), "{ip}");
        }
    }

    /// Answers one request with `response` on 127.0.0.1; its port.
    fn serve(response: String) -> u16 {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            if let Ok((mut s, _)) = listener.accept() {
                let _ = s.read(&mut [0; 4096]);
                let _ = s.write_all(response.as_bytes());
            }
        });
        port
    }

    #[test]
    fn local_hosts_are_refused_by_name_by_address_and_after_a_redirect() {
        let public = agent(is_public, true);
        for url in ["https://127.0.0.1:9/a.png", "https://localhost:9/a.png", "https://[::1]:9/a.png"] {
            let e = download(&public, url).unwrap_err();
            assert!(e.contains("private or local address"), "{url}: {e}");
        }
        // Decimal IPv4 (`2130706433` == 127.0.0.1) resolves to loopback on Unix
        // `getaddrinfo`, where `Checked` must refuse it; on Windows, Winsock
        // refuses to resolve it at all, so `download` still fails before connect.
        let decimal_url = "https://2130706433:9/a.png";
        let e = download(&public, decimal_url).unwrap_err();
        if std::net::ToSocketAddrs::to_socket_addrs(&("2130706433", 9)).is_ok() {
            assert!(e.contains("private or local address"), "{decimal_url}: {e}");
        }
        assert!(download(&public, "http://example.com/a.png").is_err(), "https only");

        // One loopback address stands for a public host, another for a private one.
        fn first(ip: IpAddr) -> bool {
            ip == IpAddr::V4(Ipv4Addr::LOCALHOST)
        }
        let agent = agent(first, false);
        let port = serve("HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\npng".into());
        assert_eq!(download(&agent, &format!("http://127.0.0.1:{port}/a.png")).unwrap(), b"png");
        let port = serve("HTTP/1.1 302 Found\r\nLocation: http://127.0.0.2:9/a.png\r\nContent-Length: 0\r\n\r\n".into());
        let e = download(&agent, &format!("http://127.0.0.1:{port}/a.png")).unwrap_err();
        assert!(e.contains("127.0.0.2") && e.contains("private or local address"), "{e}");
        let port = serve("HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n".into());
        assert!(download(&agent, &format!("http://127.0.0.1:{port}/a.png")).unwrap_err().contains("404"));
    }
}
