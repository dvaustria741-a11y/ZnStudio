//! Shared diagnostics for authenticated and anonymous asset-delivery responses.
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeliveryReason {
    Authentication,
    Permission,
    Archived,
    Moderated,
    NotFound,
    Pending,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeliveryRefusal {
    pub status: u16,
    pub code: Option<i64>,
    pub reason: DeliveryReason,
}

impl DeliveryRefusal {
    pub fn from_response(status: u16, v: &Value) -> Option<Self> {
        let error = v.pointer("/errors/0");
        if error.is_none() && (200..300).contains(&status) {
            return None;
        }
        let code = error.and_then(|e| e.get("code")).and_then(Value::as_i64);
        let message = error
            .and_then(|e| e.get("message"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_ascii_lowercase();
        // Server text is a fallback diagnostic; it does not establish rights to grant.
        let reason = if message.contains("archived") {
            DeliveryReason::Archived
        } else if message.contains("moderat") {
            DeliveryReason::Moderated
        } else if message.contains("not found") || message.contains("deleted") || status == 404 {
            DeliveryReason::NotFound
        } else if message.contains("authentication required") || status == 401 {
            DeliveryReason::Authentication
        } else if message.contains("pending") || message.contains("processing") {
            DeliveryReason::Pending
        } else if message.contains("permission")
            || message.contains("not authorized")
            || message.contains("access denied")
            || status == 403
        {
            DeliveryReason::Permission
        } else {
            DeliveryReason::Unknown
        };
        Some(Self {
            status,
            code,
            reason,
        })
    }

    pub fn diagnostic(&self, asset_id: u64, version: Option<u64>, stage: &str) -> String {
        let why = match self.reason {
            DeliveryReason::Authentication => "Authentication required",
            DeliveryReason::Permission => "Asset permission denied",
            DeliveryReason::Archived => "Requested asset is archived",
            DeliveryReason::Moderated => "Asset is moderated",
            DeliveryReason::NotFound => "Asset not found or deleted",
            DeliveryReason::Pending => "Asset processing pending",
            DeliveryReason::Unknown => "Unclassified asset delivery refusal",
        };
        format!(
            "asset {asset_id}{}: {stage}: {why} (HTTP {}{})",
            version.map(|v| format!(" version {v}")).unwrap_or_default(),
            self.status,
            self.code.map(|n| format!(", code {n}")).unwrap_or_default()
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn classify_descriptor_refusals_without_echoing_secrets() {
        for (message, reason) in [
            ("Requested asset is archived", DeliveryReason::Archived),
            (
                "Authentication required to access Asset",
                DeliveryReason::Authentication,
            ),
            ("Asset permission denied", DeliveryReason::Permission),
            ("Asset moderated", DeliveryReason::Moderated),
            ("Asset not found", DeliveryReason::NotFound),
            ("Asset pending", DeliveryReason::Pending),
            ("unrecognized https://secret", DeliveryReason::Unknown),
        ] {
            let v = serde_json::json!({"errors":[{"code":11,"message":message}]});
            let r = DeliveryRefusal::from_response(200, &v).unwrap();
            assert_eq!(r.reason, reason);
            assert_eq!(r.code, Some(11));
            assert!(!r
                .diagnostic(1, Some(2), "authenticated asset delivery")
                .contains("https://"));
        }
    }
}

/// Both senders assign decimal request indices. Never use array position
/// for a malformed, missing or duplicate ID. An unordered response could
/// otherwise populate the wrong asset's cache entry.
pub(crate) fn ordered_entries(count: usize, entries: &[Value]) -> Option<Vec<Option<&Value>>> {
    let mut result = vec![None; count];
    for entry in entries {
        let key = entry.get("requestId")?.as_str()?;
        let i: usize = key.parse().ok()?;
        if result.get_mut(i)?.replace(entry).is_some() {
            return None;
        }
    }
    Some(result)
}
