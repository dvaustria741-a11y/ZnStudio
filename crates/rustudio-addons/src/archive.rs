//! Pure-Rust `.rsaddon` ZIP archive reader (Desktop & Web, zero extra dependencies).
//!
//! Supports Stored (method 0) and Deflate (method 8) ZIP entries using `flate2`,
//! validates all entry paths against traversal (`..`) and absolute prefixes, and
//! unwraps a single top-level wrapper folder when `addon.toml` sits inside it.

use std::collections::BTreeMap;
use std::io::Read;

use flate2::read::DeflateDecoder;

use crate::manifest::validate_relative_path;

const SIG_EOCD: u32 = 0x0605_4b50;
const SIG_CEN: u32 = 0x0201_4b50;
const SIG_LOC: u32 = 0x0403_4b50;

const MAX_ENTRIES: usize = 2048;
const MAX_TOTAL_BYTES: usize = 64 * 1024 * 1024;
const MAX_SINGLE_FILE_BYTES: usize = 32 * 1024 * 1024;

fn read_u16(b: &[u8], off: usize) -> Result<u16, String> {
    let slice = b
        .get(off..off + 2)
        .ok_or_else(|| "unexpected EOF in ZIP archive".to_string())?;
    Ok(u16::from_le_bytes([slice[0], slice[1]]))
}

fn read_u32(b: &[u8], off: usize) -> Result<u32, String> {
    let slice = b
        .get(off..off + 4)
        .ok_or_else(|| "unexpected EOF in ZIP archive".to_string())?;
    Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

/// Extracts all files from a `.rsaddon` / `.zip` archive into a normalized
/// map of relative paths (`/`-separated) -> file bytes.
pub fn extract_rsaddon_zip(bytes: &[u8]) -> Result<BTreeMap<String, Vec<u8>>, String> {
    if bytes.len() < 22 {
        return Err("archive is too small to be a valid ZIP / .rsaddon file".into());
    }

    // Locate End of Central Directory (EOCD) scanning backwards up to 64 KiB + 22 bytes.
    let min_pos = bytes.len().saturating_sub(22 + 65_535);
    let mut eocd_off = None;
    for pos in (min_pos..=bytes.len() - 22).rev() {
        if read_u32(bytes, pos)? == SIG_EOCD {
            let comment_len = read_u16(bytes, pos + 20)? as usize;
            if pos + 22 + comment_len == bytes.len() {
                eocd_off = Some(pos);
                break;
            }
        }
    }
    let eocd_off = eocd_off.ok_or_else(|| "invalid ZIP archive: missing EOCD record".to_string())?;

    let entry_count = read_u16(bytes, eocd_off + 10)? as usize;
    let cd_size = read_u32(bytes, eocd_off + 12)? as usize;
    let cd_offset = read_u32(bytes, eocd_off + 16)? as usize;

    if entry_count > MAX_ENTRIES {
        return Err(format!(
            "archive contains too many entries ({entry_count} > {MAX_ENTRIES})"
        ));
    }
    let cd_end = cd_offset
        .checked_add(cd_size)
        .ok_or_else(|| "invalid central directory bounds".to_string())?;
    if cd_end > bytes.len() {
        return Err("ZIP central directory extends past end of file".into());
    }

    let mut raw_files: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let mut total_uncompressed: usize = 0;
    let mut pos = cd_offset;

    for _ in 0..entry_count {
        if pos + 46 > cd_end {
            return Err("truncated ZIP central directory header".into());
        }
        if read_u32(bytes, pos)? != SIG_CEN {
            return Err("invalid ZIP central directory signature".into());
        }
        let method = read_u16(bytes, pos + 10)?;
        let comp_size = read_u32(bytes, pos + 20)? as usize;
        let uncomp_size = read_u32(bytes, pos + 24)? as usize;
        let name_len = read_u16(bytes, pos + 28)? as usize;
        let extra_len = read_u16(bytes, pos + 30)? as usize;
        let comment_len = read_u16(bytes, pos + 32)? as usize;
        let local_off = read_u32(bytes, pos + 42)? as usize;

        let name_start = pos + 46;
        let name_end = name_start + name_len;
        if name_end > cd_end {
            return Err("truncated ZIP entry filename".into());
        }
        let raw_name = std::str::from_utf8(&bytes[name_start..name_end])
            .map_err(|_| "ZIP entry filename is not valid UTF-8".to_string())?;
        pos = name_end
            .checked_add(extra_len)
            .and_then(|v| v.checked_add(comment_len))
            .ok_or_else(|| "ZIP central directory header overflow".to_string())?;

        let norm_name = raw_name.replace('\\', "/");
        if norm_name.ends_with('/') {
            continue; // directory entry
        }
        // Ignore macOS AppleDouble / metadata noise if present.
        if norm_name.starts_with("__MACOSX/") || norm_name.ends_with("/.DS_Store") || norm_name == ".DS_Store" {
            continue;
        }
        validate_relative_path("archive", &norm_name)?;

        if uncomp_size > MAX_SINGLE_FILE_BYTES {
            return Err(format!(
                "archive entry {norm_name:?} exceeds maximum file size ({MAX_SINGLE_FILE_BYTES} bytes)"
            ));
        }
        total_uncompressed = total_uncompressed
            .checked_add(uncomp_size)
            .ok_or_else(|| "archive size overflow".to_string())?;
        if total_uncompressed > MAX_TOTAL_BYTES {
            return Err(format!(
                "archive uncompressed size exceeds {MAX_TOTAL_BYTES} byte limit"
            ));
        }

        // Read local file header to find exact payload offset.
        if local_off + 30 > bytes.len() || read_u32(bytes, local_off)? != SIG_LOC {
            return Err(format!("invalid local file header for {norm_name:?}"));
        }
        let loc_name_len = read_u16(bytes, local_off + 26)? as usize;
        let loc_extra_len = read_u16(bytes, local_off + 28)? as usize;
        let data_start = local_off
            .checked_add(30)
            .and_then(|v| v.checked_add(loc_name_len))
            .and_then(|v| v.checked_add(loc_extra_len))
            .ok_or_else(|| "ZIP local header overflow".to_string())?;
        let data_end = data_start
            .checked_add(comp_size)
            .ok_or_else(|| "ZIP payload overflow".to_string())?;
        if data_end > bytes.len() {
            return Err(format!("truncated payload for {norm_name:?}"));
        }
        let payload = &bytes[data_start..data_end];

        let data = match method {
            0 => payload.to_vec(),
            8 => {
                let mut decoder = DeflateDecoder::new(payload).take((MAX_SINGLE_FILE_BYTES + 1) as u64);
                let mut out = Vec::with_capacity(uncomp_size.min(1024 * 1024));
                decoder
                    .read_to_end(&mut out)
                    .map_err(|e| format!("failed to inflate {norm_name:?}: {e}"))?;
                if out.len() > MAX_SINGLE_FILE_BYTES {
                    return Err(format!(
                        "inflated entry {norm_name:?} exceeds size limit"
                    ));
                }
                out
            }
            other => {
                return Err(format!(
                    "unsupported ZIP compression method {other} for {norm_name:?} (expected Stored or Deflate)"
                ));
            }
        };
        raw_files.insert(norm_name, data);
    }

    // If `addon.toml` is not at the root, check whether every file lives inside
    // one top-level directory `<root>/addon.toml` and strip that prefix cleanly.
    if !raw_files.contains_key("addon.toml") {
        let common_root = raw_files
            .keys()
            .next()
            .and_then(|k| k.split_once('/').map(|(dir, _)| dir.to_string()));
        if let Some(root) = common_root {
            let prefix = format!("{root}/");
            if raw_files.keys().all(|k| k.starts_with(&prefix))
                && raw_files.contains_key(&format!("{prefix}addon.toml"))
            {
                let stripped: BTreeMap<String, Vec<u8>> = raw_files
                    .into_iter()
                    .filter_map(|(k, v)| k.strip_prefix(&prefix).map(|rest| (rest.to_string(), v)))
                    .collect();
                return Ok(stripped);
            }
        }
    }

    Ok(raw_files)
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::write::DeflateEncoder;
    use flate2::Compression;
    use std::io::Write;

    /// Minimal ZIP writer for unit tests (supports Stored = 0 and Deflate = 8).
    fn build_test_zip(entries: &[(&str, &[u8], u16)]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut central = Vec::new();
        for &(name, data, method) in entries {
            let local_off = out.len() as u32;
            let comp = if method == 8 {
                let mut enc = DeflateEncoder::new(Vec::new(), Compression::default());
                enc.write_all(data).unwrap();
                enc.finish().unwrap()
            } else {
                data.to_vec()
            };
            // Local file header
            out.extend_from_slice(&SIG_LOC.to_le_bytes());
            out.extend_from_slice(&20u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&method.to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes()); // time/date
            out.extend_from_slice(&0u32.to_le_bytes()); // crc
            out.extend_from_slice(&(comp.len() as u32).to_le_bytes());
            out.extend_from_slice(&(data.len() as u32).to_le_bytes());
            out.extend_from_slice(&(name.len() as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(name.as_bytes());
            out.extend_from_slice(&comp);

            // Central directory header
            central.extend_from_slice(&SIG_CEN.to_le_bytes());
            central.extend_from_slice(&20u16.to_le_bytes());
            central.extend_from_slice(&20u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&method.to_le_bytes());
            central.extend_from_slice(&0u32.to_le_bytes());
            central.extend_from_slice(&0u32.to_le_bytes());
            central.extend_from_slice(&(comp.len() as u32).to_le_bytes());
            central.extend_from_slice(&(data.len() as u32).to_le_bytes());
            central.extend_from_slice(&(name.len() as u16).to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u32.to_le_bytes());
            central.extend_from_slice(&local_off.to_le_bytes());
            central.extend_from_slice(name.as_bytes());
        }
        let cd_off = out.len() as u32;
        let cd_len = central.len() as u32;
        out.extend_from_slice(&central);

        // EOCD
        out.extend_from_slice(&SIG_EOCD.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&cd_len.to_le_bytes());
        out.extend_from_slice(&cd_off.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    #[test]
    fn extracts_stored_and_deflate_and_strips_wrapper_dir() {
        let zip = build_test_zip(&[
            ("my-addon/addon.toml", b"schema = 1\nid = \"a.b\"\n", 0),
            (
                "my-addon/themes/ui.toml",
                b"name = \"Test\"\nappearance = \"dark\"\n",
                8,
            ),
        ]);
        let files = extract_rsaddon_zip(&zip).unwrap();
        assert_eq!(
            files.get("addon.toml").map(Vec::as_slice),
            Some(&b"schema = 1\nid = \"a.b\"\n"[..])
        );
        assert_eq!(
            files.get("themes/ui.toml").map(Vec::as_slice),
            Some(&b"name = \"Test\"\nappearance = \"dark\"\n"[..])
        );
    }

    #[test]
    fn rejects_zip_slip_paths() {
        let zip = build_test_zip(&[("../evil.txt", b"nope", 0)]);
        assert!(extract_rsaddon_zip(&zip).is_err());
    }
}
