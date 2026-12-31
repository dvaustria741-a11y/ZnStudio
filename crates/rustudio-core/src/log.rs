//! Output lines, file teeing, and the always-on local debug ring buffer.
//!
//! The ring buffer stays strictly in memory (zero network traffic) until the
//! user explicitly copies, saves, or sends a debug report via
//! `Help → Send Debug Report…`. Every entry and exported report is scrubbed of
//! credentials (`.ROBLOSECURITY`, `Bearer` tokens, `Cookie` / `Authorization` /
//! `X-CSRF-TOKEN` headers, and URL userinfo).

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Info,
    Warn,
    Error,
    /// Studio's `MessageSystem` (purple, bold): save / publish / system notices.
    System,
}

pub struct LogLine {
    pub at: String,
    pub level: Level,
    pub text: String,
}

/// `RUSTUDIO_LOG_TEE=FILE`: every Output line is also appended to FILE as it
/// is logged (the Output keeps only its newest lines; per-frame traces such
/// as need them all).
pub fn tee_log(text: &str) {
    use std::io::Write;
    static TEE: OnceLock<Option<Mutex<std::io::BufWriter<std::fs::File>>>> = OnceLock::new();
    let tee = TEE.get_or_init(|| {
        let path = std::env::var_os("RUSTUDIO_LOG_TEE")?;
        let f = std::fs::OpenOptions::new().create(true).append(true).open(path).ok()?;
        Some(Mutex::new(std::io::BufWriter::new(f)))
    });
    if let Some(f) = tee {
        if let Ok(mut f) = f.lock() {
            let _ = writeln!(f, "{text}");
            // Whole lines reach the file even if the run is killed.
            let _ = f.flush();
        }
    }
}

#[cfg(target_arch = "wasm32")]
static PLAY_LOG_MIRROR_COUNT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Resets the per-Play-session cap for mirroring `[Server]`/`[Client]` errors
/// and warnings to the browser console / remote debug log on `wasm32`.
pub fn reset_play_log_mirror() {
    #[cfg(target_arch = "wasm32")]
    PLAY_LOG_MIRROR_COUNT.store(0, Ordering::Relaxed);
}

/// Mirrors Play script errors and warnings to `log` on `wasm32` (capped per
/// session) since `eprintln!` is a no-op on `wasm32-unknown-unknown`.
pub fn mirror_play_log(level: Level, text: &str) {
    #[cfg(target_arch = "wasm32")]
    if text.starts_with("[Server] ") || text.starts_with("[Client] ") {
        let n = PLAY_LOG_MIRROR_COUNT.fetch_add(1, Ordering::Relaxed);
        if n < 60 {
            match level {
                Level::Error => log::error!(target: "rustudio::play", "{text}"),
                Level::Warn => log::warn!(target: "rustudio::play", "{text}"),
                _ => {}
            }
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    let _ = (level, text);
}

// ------------------------------------------------------------------ secret scrubbing

const MAX_TAG_LEN: usize = 20;
/// Maximum number of lines retained in the always-on local debug ring buffer.
pub const DEBUG_RING_CAPACITY: usize = 600;
/// Maximum byte length of a single debug ring entry after scrubbing.
pub const MAX_ENTRY_LEN: usize = 1400;

fn is_token_delim(b: u8) -> bool {
    b.is_ascii_whitespace() || matches!(b, b';' | b'"' | b'\'' | b'&' | b',' | b')' | b']' | b'}' | b'>')
}

fn find_ascii_case_insensitive(haystack: &str, needle_lower: &str, from: usize) -> Option<usize> {
    let hb = haystack.as_bytes();
    let nb = needle_lower.as_bytes();
    if nb.is_empty() || from + nb.len() > hb.len() {
        return None;
    }
    for i in from..=(hb.len() - nb.len()) {
        if hb[i..i + nb.len()]
            .iter()
            .zip(nb.iter())
            .all(|(a, b)| a.to_ascii_lowercase() == *b)
        {
            return Some(i);
        }
    }
    None
}

fn replace_token_after(input: &str, needle_lower: &str, keep_prefix: bool, replacement: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut pos = 0;
    let bytes = input.as_bytes();
    while let Some(idx) = find_ascii_case_insensitive(input, needle_lower, pos) {
        out.push_str(&input[pos..idx]);
        let after = idx + needle_lower.len();
        if keep_prefix {
            out.push_str(&input[idx..after]);
        }
        // Skip optional horizontal whitespace between prefix and secret token.
        let mut tok_start = after;
        while tok_start < bytes.len() && matches!(bytes[tok_start], b' ' | b'\t') {
            if keep_prefix {
                out.push(bytes[tok_start] as char);
            }
            tok_start += 1;
        }
        let mut tok_end = tok_start;
        while tok_end < bytes.len() && !is_token_delim(bytes[tok_end]) {
            tok_end += 1;
        }
        out.push_str(replacement);
        pos = tok_end;
    }
    out.push_str(&input[pos..]);
    out
}

fn redact_header_value_to_eol(input: &str, header_lower: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut pos = 0;
    let bytes = input.as_bytes();
    while let Some(idx) = find_ascii_case_insensitive(input, header_lower, pos) {
        // Ensure we are not matching the middle of a longer identifier (e.g. `mycookie:`).
        if idx > 0 {
            let prev = bytes[idx - 1];
            if prev.is_ascii_alphanumeric() || prev == b'_' || prev == b'-' {
                out.push_str(&input[pos..idx + 1]);
                pos = idx + 1;
                continue;
            }
        }
        let after = idx + header_lower.len();
        out.push_str(&input[pos..after]);
        // Skip spaces after colon, then redact until CR/LF.
        let mut end = after;
        while end < bytes.len() && !matches!(bytes[end], b'\r' | b'\n') {
            end += 1;
        }
        out.push_str(" [REDACTED]");
        pos = end;
    }
    out.push_str(&input[pos..]);
    out
}

fn redact_url_userinfo(input: &str) -> String {
    if !input.contains("://") {
        return input.to_string();
    }
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(sep) = rest.find("://") {
        let after_sep = sep + 3;
        let url_end = rest[after_sep..]
            .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>' | ')' | ']' | '}'))
            .map(|i| after_sep + i)
            .unwrap_or(rest.len());
        out.push_str(&rest[..after_sep]);
        let body = &rest[after_sep..url_end];
        let authority_end = body.find(['/', '?', '#']).unwrap_or(body.len());
        let authority = &body[..authority_end];
        if let Some(at) = authority.rfind('@') {
            out.push_str("[REDACTED]@");
            out.push_str(&body[at + 1..]);
        } else {
            out.push_str(body);
        }
        rest = &rest[url_end..];
    }
    out.push_str(rest);
    out
}

/// Scrubs credentials and sensitive headers from a log line or report payload.
pub fn scrub_secrets(input: &str) -> String {
    let s = replace_token_after(input, ".roblosecurity=", true, "[REDACTED]");
    let s = replace_token_after(&s, "_|warning:-do-not-share-this", false, "[REDACTED_ROBLOSECURITY]");
    let s = redact_header_value_to_eol(&s, "authorization:");
    let s = redact_header_value_to_eol(&s, "set-cookie:");
    let s = redact_header_value_to_eol(&s, "cookie:");
    let s = redact_header_value_to_eol(&s, "x-csrf-token:");
    let s = replace_token_after(&s, "bearer ", true, "[REDACTED]");
    // Older builds included the complete relay endpoint in registration logs.
    let s = replace_token_after(&s, "/__mcp/", true, "REDACTED");
    redact_url_userinfo(&s)
}

// ------------------------------------------------------------------ report ID & tag

/// Sanitizes an optional user tag (e.g., Discord handle) to `[A-Za-z0-9_-]` (<= 20 chars).
pub fn sanitize_tag(raw: &str) -> String {
    raw.trim()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .take(MAX_TAG_LEN)
        .collect()
}

/// Generates a short report/session ID: `<tag>-<4hex>` when `tag` has valid chars, else `<4hex>`.
pub fn generate_report_id(tag: &str) -> String {
    static SEQ: AtomicU64 = AtomicU64::new(1);
    let nanos = crate::time::SystemTime::now()
        .duration_since(crate::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id() as u64;
    // Mix via SplitMix64 finalizer so consecutive calls never collide.
    let mut x = nanos ^ seq.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ pid.wrapping_shl(16);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^= x >> 31;
    let hex = format!("{:04x}", (x & 0xffff) as u16);
    let clean = sanitize_tag(tag);
    if clean.is_empty() {
        hex
    } else {
        format!("{clean}-{hex}")
    }
}

// ------------------------------------------------------------------ debug ring buffer

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BootMeta {
    pub version: String,
    pub platform: String,
    pub gpu: String,
}

impl Default for BootMeta {
    fn default() -> Self {
        Self {
            version: env!("CARGO_PKG_VERSION").to_string(),
            platform: format!("{}/{}", std::env::consts::OS, std::env::consts::ARCH),
            gpu: "unknown".to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DebugEntry {
    pub ts: String,
    pub level: &'static str,
    pub text: String,
}

#[derive(Debug)]
pub struct DebugRing {
    entries: VecDeque<DebugEntry>,
    capacity: usize,
    meta: BootMeta,
    boot_recorded: bool,
}

impl Default for DebugRing {
    fn default() -> Self {
        Self::with_capacity(DEBUG_RING_CAPACITY)
    }
}

fn utc_iso_now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn clean_single_line(text: &str) -> String {
    let scrubbed = scrub_secrets(text);
    let collapsed = scrubbed
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if collapsed.len() <= MAX_ENTRY_LEN {
        collapsed
    } else {
        let mut end = MAX_ENTRY_LEN;
        while end > 0 && !collapsed.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}…", &collapsed[..end])
    }
}

impl DebugRing {
    pub fn with_capacity(capacity: usize) -> Self {
        let cap = capacity.max(1);
        Self {
            entries: VecDeque::with_capacity(cap.min(1024)),
            capacity: cap,
            meta: BootMeta::default(),
            boot_recorded: false,
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn meta(&self) -> &BootMeta {
        &self.meta
    }

    pub fn entries(&self) -> &VecDeque<DebugEntry> {
        &self.entries
    }

    pub fn set_boot(&mut self, version: &str, git_sha: Option<&str>, os: &str, arch: &str) {
        self.meta.version = match git_sha.filter(|s| !s.trim().is_empty()) {
            Some(sha) => format!("{version} ({sha})"),
            None => version.to_string(),
        };
        self.meta.platform = format!("{os}/{arch}");
        if !self.boot_recorded {
            self.boot_recorded = true;
            let msg = format!(
                "platform={} version={}",
                self.meta.platform, self.meta.version
            );
            self.push("boot", &msg);
        }
    }

    pub fn set_gpu(&mut self, name: &str, backend: &str, driver: &str, driver_info: &str) {
        let mut gpu = format!("{} ({})", name.trim(), backend.trim());
        let drv = driver.trim();
        let info = driver_info.trim();
        if !drv.is_empty() || !info.is_empty() {
            gpu.push_str(&format!(" driver={drv}"));
            if !info.is_empty() {
                gpu.push_str(&format!(" {info}"));
            }
        }
        let clean_gpu = clean_single_line(&gpu);
        if self.meta.gpu != clean_gpu {
            self.meta.gpu = clean_gpu.clone();
            self.push("gpu", &clean_gpu);
        }
    }

    pub fn push(&mut self, level: &'static str, text: &str) {
        let clean = clean_single_line(text);
        if clean.is_empty() {
            return;
        }
        self.entries.push_back(DebugEntry {
            ts: utc_iso_now(),
            level,
            text: clean,
        });
        while self.entries.len() > self.capacity {
            self.entries.pop_front();
        }
    }

    /// Formats a scrubbed multi-line report using the shared `[sid] [level]` line
    /// format accepted by `POST /__debug_log`.
    pub fn format_report(
        &self,
        sid: &str,
        note: Option<&str>,
        extra_sections: &[(&str, &str)],
    ) -> String {
        let sid = if sid.trim().is_empty() { "local" } else { sid.trim() };
        let mut lines = Vec::with_capacity(self.entries.len() + 16);
        lines.push(format!(
            "[{sid}] [boot] platform={} version={} gpu={} sid={sid}",
            clean_single_line(&self.meta.platform),
            clean_single_line(&self.meta.version),
            clean_single_line(&self.meta.gpu),
        ));
        if let Some(n) = note {
            let clean = clean_single_line(n);
            if !clean.is_empty() {
                lines.push(format!("[{sid}] [note] {clean}"));
            }
        }
        for e in &self.entries {
            lines.push(format!("[{sid}] [{}] {} {}", e.level, e.ts, e.text));
        }
        for (section, body) in extra_sections {
            for raw in body.lines() {
                let clean = clean_single_line(raw);
                if !clean.is_empty() {
                    lines.push(format!("[{sid}] [{section}] {clean}"));
                }
            }
        }
        scrub_secrets(&lines.join("\n"))
    }
}

/// Splits a formatted report along line boundaries so each batch fits within
/// `max_bytes` and `max_lines` for `POST /__debug_log`.
pub fn chunk_report_payload(report: &str, max_bytes: usize, max_lines: usize) -> Vec<String> {
    let max_bytes = max_bytes.max(256);
    let max_lines = max_lines.max(1);
    let mut batches = Vec::new();
    let mut cur = String::new();
    let mut cur_lines = 0usize;

    for raw_line in report.lines() {
        let line = if raw_line.len() > max_bytes {
            let mut end = max_bytes;
            while end > 0 && !raw_line.is_char_boundary(end) {
                end -= 1;
            }
            &raw_line[..end]
        } else {
            raw_line
        };
        let extra = if cur.is_empty() { line.len() } else { line.len() + 1 };
        if !cur.is_empty() && (cur.len() + extra > max_bytes || cur_lines >= max_lines) {
            batches.push(std::mem::take(&mut cur));
            cur_lines = 0;
        }
        if !cur.is_empty() {
            cur.push('\n');
        }
        cur.push_str(line);
        cur_lines += 1;
    }
    if !cur.is_empty() {
        batches.push(cur);
    }
    batches
}

static DEBUG_RING: OnceLock<Mutex<DebugRing>> = OnceLock::new();

fn ring() -> &'static Mutex<DebugRing> {
    DEBUG_RING.get_or_init(|| Mutex::new(DebugRing::default()))
}

pub fn record_boot(version: &str, git_sha: Option<&str>, os: &str, arch: &str) {
    if let Ok(mut g) = ring().lock() {
        g.set_boot(version, git_sha, os, arch);
    }
}

pub fn set_gpu_info(name: &str, backend: &str, driver: &str, driver_info: &str) {
    if let Ok(mut g) = ring().lock() {
        g.set_gpu(name, backend, driver, driver_info);
    }
    #[cfg(any(target_os = "android", target_os = "ios"))]
    {
        crate::android_telemetry::push(
            "gpu",
            &format!("name={name} backend={backend} driver={driver} info={driver_info}"),
        );
        crate::android_telemetry::flush_now();
    }
}

/// Always records a scrubbed diagnostic entry in the local ring buffer.
pub fn record_debug(level: &'static str, text: &str) {
    if let Ok(mut g) = ring().lock() {
        g.push(level, text);
    }
    #[cfg(any(target_os = "android", target_os = "ios"))]
    crate::android_telemetry::push(level, text);
}

/// Records an extra verbose diagnostic line only when the opt-in `debug_logging`
/// setting is enabled.
pub fn record_verbose(level: &'static str, text: &str) {
    if crate::rustudio_settings::debug_logging() {
        record_debug(level, text);
    }
}

/// Records an Output panel line in the local ring buffer:
/// warnings, errors, and system notices are always kept; info lines are kept
/// when `debug_logging` is enabled.
pub fn record_output(level: Level, text: &str) {
    match level {
        Level::Warn => record_debug("warn", text),
        Level::Error => record_debug("error", text),
        Level::System => record_debug("system", text),
        Level::Info => record_verbose("info", text),
    }
}

pub fn debug_entry_count() -> usize {
    ring().lock().map(|g| g.len()).unwrap_or(0)
}

pub fn boot_meta() -> BootMeta {
    ring().lock().map(|g| g.meta().clone()).unwrap_or_default()
}

pub fn debug_snapshot(sid: &str, note: Option<&str>, extra_sections: &[(&str, &str)]) -> String {
    ring()
        .lock()
        .map(|g| g.format_report(sid, note, extra_sections))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrub_relay_urls_in_legacy_reports() {
        let input = "relay registered (url=https://web.rustudio.org/__mcp/old-session) /__mcp/second?query=secret /__mcp_ws";
        let safe = scrub_secrets(input);
        assert_eq!(safe, "relay registered (url=https://web.rustudio.org/__mcp/REDACTED) /__mcp/REDACTED /__mcp_ws");
        assert_eq!(scrub_secrets(&safe), safe);
    }

    #[test]
    fn scrub_secrets_redacts_cookies_tokens_headers_and_userinfo() {
        assert_eq!(
            scrub_secrets("Cookie: .ROBLOSECURITY=super_secret_cookie; path=/"),
            "Cookie: [REDACTED]"
        );
        assert_eq!(
            scrub_secrets("got .ROBLOSECURITY=abc123XYZ in request"),
            "got .ROBLOSECURITY=[REDACTED] in request"
        );
        assert_eq!(
            scrub_secrets("token _|WARNING:-DO-NOT-SHARE-THIS.--Sharing-this-will-allow-someone-to-log-in_ABC123 end"),
            "token [REDACTED_ROBLOSECURITY] end"
        );
        assert_eq!(
            scrub_secrets("Authorization: Bearer eyJhbGciOiJIUzI1NiJ9.secret"),
            "Authorization: [REDACTED]"
        );
        assert_eq!(
            scrub_secrets("failed with Bearer my_secret_token_999"),
            "failed with Bearer [REDACTED]"
        );
        assert_eq!(
            scrub_secrets("X-CSRF-TOKEN: tok12345\nnext line"),
            "X-CSRF-TOKEN: [REDACTED]\nnext line"
        );
        assert_eq!(
            scrub_secrets("Set-Cookie: session=xyz; HttpOnly"),
            "Set-Cookie: [REDACTED]"
        );
        assert_eq!(
            scrub_secrets("GET https://alice:hunter2@cdn.example.com/file.bin"),
            "GET https://[REDACTED]@cdn.example.com/file.bin"
        );
        assert_eq!(
            scrub_secrets("normal log rbxassetid://12345 ok"),
            "normal log rbxassetid://12345 ok"
        );
    }

    #[test]
    fn ring_buffer_bounds_capacity_and_formats_header_and_sections() {
        let mut r = DebugRing::with_capacity(3);
        r.set_boot("0.8.0", Some("deadbeef"), "linux", "x86_64");
        r.set_gpu("TestGPU", "Vulkan", "mesa", "24.1");
        r.push("warn", "first warning");
        r.push("error", "second error with .ROBLOSECURITY=topsecret");
        r.push("system", "third system notice");

        assert_eq!(r.len(), 3);
        // Boot + GPU evicted once 3 newer entries arrived; header still carries boot/GPU metadata!
        let report = r.format_report(
            "nat-a3f1",
            Some("crashed after pressing Play"),
            &[("crash", "panic in thread 'main'\nBearer secret_tok")],
        );
        let lines: Vec<&str> = report.lines().collect();
        assert!(
            lines[0].starts_with("[nat-a3f1] [boot] platform=linux/x86_64 version=0.8.0 (deadbeef) gpu=TestGPU (Vulkan) driver=mesa 24.1 sid=nat-a3f1"),
            "unexpected header: {}",
            lines[0]
        );
        assert_eq!(lines[1], "[nat-a3f1] [note] crashed after pressing Play");
        assert!(report.contains("first warning"));
        assert!(report.contains(".ROBLOSECURITY=[REDACTED]"));
        assert!(!report.contains("topsecret"));
        assert!(report.contains("[nat-a3f1] [crash] panic in thread 'main'"));
        assert!(report.contains("[nat-a3f1] [crash] Bearer [REDACTED]"));
        assert!(!report.contains("secret_tok"));
    }

    #[test]
    fn sanitize_tag_and_generate_report_id_format() {
        assert_eq!(sanitize_tag("  nat_12-3!@#$%  "), "nat_12-3");
        assert_eq!(sanitize_tag("abcdefghijklmnopqrstuvwxyz"), "abcdefghijklmnopqrst");

        let with_tag = generate_report_id("nat");
        assert!(with_tag.starts_with("nat-"), "got {with_tag}");
        let suffix = &with_tag["nat-".len()..];
        assert_eq!(suffix.len(), 4);
        assert!(suffix.chars().all(|c| c.is_ascii_hexdigit()));

        let bare = generate_report_id("   !!!   ");
        assert_eq!(bare.len(), 4);
        assert!(bare.chars().all(|c| c.is_ascii_hexdigit()));

        // Consecutive IDs differ.
        assert_ne!(generate_report_id("x"), generate_report_id("x"));
    }

    #[test]
    fn chunk_report_payload_respects_byte_and_line_limits() {
        let mut lines = Vec::new();
        for i in 0..10 {
            lines.push(format!("[id] [info] line {i:02} {}", "a".repeat(80)));
        }
        let report = lines.join("\n");
        let batches = chunk_report_payload(&report, 300, 3);
        assert!(batches.len() >= 4, "expected >=4 batches, got {}", batches.len());
        for b in &batches {
            assert!(b.len() <= 300, "batch exceeded byte limit: {}", b.len());
            assert!(b.lines().count() <= 3, "batch exceeded line limit");
        }
        assert_eq!(batches.join("\n"), report);
    }
}
