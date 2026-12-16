//! Per-asset results from the batch permission endpoint. Studio 0.750
//! reads successAssetIds and the individual errors (checks/parity/pr-asset-grants.md).
use crate::{Error, Result};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GrantStatus {
    Confirmed,
    PublicAccessVerified,
    Rejected(String),
    Unknown(String),
    NotAttempted,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrantReport {
    pub universe_id: u64,
    pub results: BTreeMap<u64, GrantStatus>,
}

impl GrantReport {
    pub(crate) fn new(universe_id: u64, ids: &[u64]) -> Result<Self> {
        if !ids.is_empty() && (universe_id == 0 || ids.contains(&0)) {
            return Err(Error::new(
                "Asset grants require nonzero universe and asset IDs",
            ));
        }
        Ok(Self {
            universe_id,
            results: ids
                .iter()
                .map(|&id| (id, GrantStatus::NotAttempted))
                .collect(),
        })
    }

    pub(crate) fn ids(&self) -> Vec<u64> {
        self.results.keys().copied().collect()
    }

    pub fn confirmed_ids(&self) -> Vec<u64> {
        self.results
            .iter()
            .filter_map(|(&id, status)| (*status == GrantStatus::Confirmed).then_some(id))
            .collect()
    }

    pub fn usable_ids(&self) -> Vec<u64> {
        self.results
            .iter()
            .filter_map(|(&id, status)| {
                matches!(
                    status,
                    GrantStatus::Confirmed | GrantStatus::PublicAccessVerified
                )
                .then_some(id)
            })
            .collect()
    }

    pub(crate) fn public_candidates(&self) -> Vec<u64> {
        self.results.iter().filter_map(|(&id, status)| matches!(status, GrantStatus::Rejected(code) if code == "PublicAssetCannotBeGrantedTo").then_some(id)).collect()
    }

    pub fn require_all(&self) -> Result<()> {
        if self.results.values().all(|s| {
            matches!(
                s,
                GrantStatus::Confirmed | GrantStatus::PublicAccessVerified
            )
        }) {
            return Ok(());
        }
        let details = self
            .results
            .iter()
            .map(|(id, status)| format!("{id}: {status:?}"))
            .collect::<Vec<_>>()
            .join(", ");
        Err(Error::new(format!(
            "Asset permissions for universe {} not fully confirmed: {details}",
            self.universe_id
        )))
    }

    pub(crate) fn apply_batch(&mut self, ids: &[u64], reply: Result<(u16, String)>) -> bool {
        let result = match reply {
            Ok((200, text)) => parse_response(ids, &text),
            Ok((status, _)) => Err(format!("HTTP {status}; grant not confirmed")),
            Err(_) => Err("Transport failed; grant outcome unknown".into()),
        };
        match result {
            Ok(results) => {
                let complete = !results
                    .values()
                    .any(|s| matches!(s, GrantStatus::Unknown(_)));
                self.results.extend(results);
                complete
            }
            Err(reason) => {
                for &id in ids {
                    self.results
                        .insert(id, GrantStatus::Unknown(reason.clone()));
                }
                false
            }
        }
    }
}

pub(crate) fn cancelled(cancel: Option<&AtomicBool>) -> bool {
    cancel.is_some_and(|c| c.load(Ordering::Acquire))
}

pub(crate) fn payload(universe_id: u64, ids: &[u64]) -> String {
    json!({"subjectType":"Universe", "subjectId":universe_id.to_string(), "action":"Use",
        "requests":ids.iter().map(|id| json!({"assetId": id})).collect::<Vec<_>>()})
    .to_string()
}

fn parse_response(
    ids: &[u64],
    text: &str,
) -> std::result::Result<BTreeMap<u64, GrantStatus>, String> {
    let invalid = || "Invalid or contradictory asset grant response".to_owned();
    let v: Value = serde_json::from_str(text).map_err(|_| invalid())?;
    let obj = v.as_object().ok_or_else(invalid)?;
    let array = |key: &str| -> std::result::Result<&[Value], String> {
        match obj.get(key) {
            None | Some(Value::Null) => Ok(&[]),
            Some(Value::Array(a)) => Ok(a.as_slice()),
            _ => Err(invalid()),
        }
    };
    let requested: BTreeSet<_> = ids.iter().copied().collect();
    let mut results = BTreeMap::new();
    for item in array("successAssetIds")? {
        let id = item
            .as_u64()
            .filter(|id| requested.contains(id))
            .ok_or_else(invalid)?;
        if results.insert(id, GrantStatus::Confirmed).is_some() {
            return Err(invalid());
        }
    }
    for item in array("errors")? {
        let id = item
            .get("assetId")
            .and_then(Value::as_u64)
            .filter(|id| requested.contains(id))
            .ok_or_else(invalid)?;
        let code = item
            .get("code")
            .and_then(Value::as_str)
            .ok_or_else(invalid)?;
        // Only known public codes are copied to logs; never echo arbitrary response data.
        let code = match code {
            "UnknownError"
            | "InvalidRequest"
            | "AssetNotFound"
            | "CannotManageAsset"
            | "PublicAssetCannotBeGrantedTo"
            | "CannotManageSubject"
            | "SubjectNotFound"
            | "AssetTypeNotEnabled"
            | "PermissionLimitReached"
            | "DependenciesLimitReached" => code,
            _ => "UnrecognizedErrorCode",
        };
        let status = if matches!(code, "UnknownError" | "UnrecognizedErrorCode") {
            GrantStatus::Unknown(code.to_owned())
        } else {
            GrantStatus::Rejected(code.to_owned())
        };
        if results.insert(id, status).is_some() {
            return Err(invalid());
        }
    }
    for &id in ids {
        results
            .entry(id)
            .or_insert_with(|| GrantStatus::Unknown("Missing from response".into()));
    }
    Ok(results)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn partial_and_omitted_grants() {
        let mut r = GrantReport::new(42, &[101, 202, 303]).unwrap();
        assert!(!r.apply_batch(&[101,202,303], Ok((200, r#"{"successAssetIds":[101],"errors":[{"assetId":202,"code":"CannotManageAsset"}]}"#.into()))));
        assert_eq!(r.confirmed_ids(), vec![101]);
        assert_eq!(
            r.results[&202],
            GrantStatus::Rejected("CannotManageAsset".into())
        );
        assert!(matches!(&r.results[&303], GrantStatus::Unknown(_)));
        assert!(r.require_all().is_err());
    }
    #[test]
    fn malformed_grants_never_confirm() {
        for body in [
            "{}",
            "",
            "not json",
            r#"{"successAssetIds":[999]}"#,
            r#"{"successAssetIds":[101,101]}"#,
            r#"{"successAssetIds":[101],"errors":[{"assetId":101,"code":"CannotManageAsset"}]}"#,
        ] {
            let mut r = GrantReport::new(42, &[101]).unwrap();
            assert!(!r.apply_batch(&[101], Ok((200, body.into()))));
            assert!(r.confirmed_ids().is_empty());
            assert!(r.require_all().is_err());
        }
        assert!(GrantReport::new(0, &[1]).is_err());
        assert!(GrantReport::new(42, &[0]).is_err());
    }
}
