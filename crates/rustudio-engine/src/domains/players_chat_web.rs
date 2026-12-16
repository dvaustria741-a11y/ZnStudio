#![cfg_attr(target_arch = "wasm32", allow(dead_code, unused_imports, unused_variables))]
//! Roblox web lookups for Player / Players, through the signed-in login
//! session (the `.ROBLOSECURITY` session, never an API key), on worker
//! threads so the calling script yields (players_chat.luau polls). Only
//! reads: groups, friends, users. Endpoints are the ones Studio's engine
//! names (Studio strings: `/v1/users/%s/friends/online`,
//! `/v1/users/%s/friends/statuses`, `/v1/usernames/users`, `v1/users/%lld`,
//! the groups roles list), on their public hosts.

use std::collections::HashMap;
use std::sync::Mutex;

use serde_json::Value as J;

pub enum Poll {
    Ready(J),
    Pending,
    Failed(String),
}

#[cfg(not(target_arch = "wasm32"))]
type Job = Box<dyn FnOnce(&rustudio_account::Client) -> Result<J, String> + Send>;
#[cfg(not(target_arch = "wasm32"))]
type PublicJob = Box<dyn FnOnce(Option<&rustudio_account::Client>) -> Result<J, String> + Send>;
#[cfg(target_arch = "wasm32")]
type Job = std::pin::Pin<Box<dyn std::future::Future<Output = Result<J, String>> + 'static>>;
#[cfg(target_arch = "wasm32")]
type PublicJob = Job;

static STATE: Mutex<Option<HashMap<String, Option<Result<J, String>>>>> = Mutex::new(None);

fn status_text(code: u16) -> String {
    let reason = match code {
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        _ => "Error",
    };
    format!("HTTP {code} ({reason})")
}

/// Days since 1970-01-01 for an ISO-8601 date ("2015-03-19T01:02:03.4Z").
fn days_of(iso: &str) -> Option<i64> {
    let d = iso.get(..10)?;
    let mut it = d.split('-');
    let (y, m, dd): (i64, i64, i64) = (it.next()?.parse().ok()?, it.next()?.parse().ok()?, it.next()?.parse().ok()?);
    // (Howard Hinnant's days_from_civil.)
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + dd - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some(era * 146097 + doe - 719468)
}

/// Starts `job` once per `key` (answers are kept for the process, as
/// Studio caches them) and reports where it is.
pub fn poll(key: &str, job: Job) -> Poll {
    let mut g = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let map = g.get_or_insert_with(HashMap::new);
    match map.get(key) {
        Some(Some(Ok(v))) => return Poll::Ready(v.clone()),
        // A failure is reported once; the next call asks again.
        Some(Some(Err(e))) => {
            let e = e.clone();
            map.remove(key);
            return Poll::Failed(e);
        }
        Some(None) => return Poll::Pending,
        None => {}
    }
    map.insert(key.to_string(), None);
    let key = key.to_string();
    drop(g);
    #[cfg(target_arch = "wasm32")]
    {
        wasm_bindgen_futures::spawn_local(async move {
            let r = job.await;
            let mut g = STATE.lock().unwrap_or_else(|e| e.into_inner());
            let map = g.get_or_insert_with(HashMap::new);
            map.insert(key, Some(r));
        });
        Poll::Pending
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        crate::runtime::domains::spawn_io(move || {
            let r = (|| {
                if !rustudio_core::assets::wait_for_session(std::time::Duration::from_secs(20)) {
                    return Err("HTTP 401 (Unauthorized)".to_string());
                }
                let shared = rustudio_core::assets::session_client().ok_or("HTTP 401 (Unauthorized)")?;
                let guard = shared.lock().map_err(|_| "account busy".to_string())?;
                let c = guard.as_ref().ok_or("HTTP 401 (Unauthorized)")?;
                job(c)
            })();
            let mut g = STATE.lock().unwrap_or_else(|e| e.into_inner());
            let map = g.get_or_insert_with(HashMap::new);
            map.insert(key, Some(r));
        });
        Poll::Pending
    }
}

/// Like [`poll`], for public Roblox APIs (`users.roblox.com`) that work both
/// signed-in and anonymously (avoids a 20s wait + HTTP 401 when signed out).
pub fn poll_public(key: &str, job: PublicJob) -> Poll {
    let mut g = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let map = g.get_or_insert_with(HashMap::new);
    match map.get(key) {
        Some(Some(Ok(v))) => return Poll::Ready(v.clone()),
        Some(Some(Err(e))) => {
            let e = e.clone();
            map.remove(key);
            return Poll::Failed(e);
        }
        Some(None) => return Poll::Pending,
        None => {}
    }
    map.insert(key.to_string(), None);
    let key = key.to_string();
    drop(g);
    #[cfg(target_arch = "wasm32")]
    {
        wasm_bindgen_futures::spawn_local(async move {
            let r = job.await;
            let mut g = STATE.lock().unwrap_or_else(|e| e.into_inner());
            let map = g.get_or_insert_with(HashMap::new);
            map.insert(key, Some(r));
        });
        Poll::Pending
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        crate::runtime::domains::spawn_io(move || {
            let r = match rustudio_core::assets::session_client() {
                Some(shared) => match shared.lock() {
                    Ok(guard) => job(guard.as_ref()),
                    Err(_) => job(None),
                },
                None => job(None),
            };
            let mut g = STATE.lock().unwrap_or_else(|e| e.into_inner());
            let map = g.get_or_insert_with(HashMap::new);
            map.insert(key, Some(r));
        });
        Poll::Pending
    }
}

#[cfg(target_arch = "wasm32")]
mod wasm_jobs {
    use super::*;

    fn session_cookie() -> Option<String> {
        rustudio_core::assets::session_client()
            .and_then(|c| c.lock().ok().and_then(|g| g.as_ref().map(|cl| cl.session.downloader().cookie_value())))
    }

    async fn get_json(url: &str, require_auth: bool) -> Result<J, String> {
        let cookie = session_cookie();
        if require_auth && cookie.is_none() {
            return Err("HTTP 401 (Unauthorized)".to_string());
        }
        let resp = rustudio_account::web::web_http::rbx_fetch(
            "GET",
            url,
            cookie.as_deref(),
            None,
            None,
            None,
        )
        .await
        .map_err(|e| e.to_string())?;
        if resp.status != 200 {
            return Err(status_text(resp.status));
        }
        serde_json::from_slice(&resp.bytes).map_err(|_| "Invalid response received".to_string())
    }

    async fn post_json(url: &str, body: &J, require_auth: bool) -> Result<J, String> {
        let cookie = session_cookie();
        if require_auth && cookie.is_none() {
            return Err("HTTP 401 (Unauthorized)".to_string());
        }
        let bytes = serde_json::to_vec(body).map_err(|e| e.to_string())?;
        let mut resp = rustudio_account::web::web_http::rbx_fetch(
            "POST",
            url,
            cookie.as_deref(),
            None,
            Some("application/json"),
            Some(&bytes),
        )
        .await
        .map_err(|e| e.to_string())?;
        if resp.status == 403 {
            if let Some(csrf) = resp.csrf.clone() {
                resp = rustudio_account::web::web_http::rbx_fetch(
                    "POST",
                    url,
                    cookie.as_deref(),
                    Some(&csrf),
                    Some("application/json"),
                    Some(&bytes),
                )
                .await
                .map_err(|e| e.to_string())?;
            }
        }
        if resp.status != 200 {
            return Err(status_text(resp.status));
        }
        serde_json::from_slice(&resp.bytes).map_err(|_| "Invalid response received".to_string())
    }

    pub fn groups(uid: i64) -> Job {
        Box::pin(async move {
            // Local Studio test players (Server & Clients: Player1=-1, Player2=-2, ...)
            // have no Roblox web account; return empty group membership rather than
            // hitting groups.roblox.com and failing with HTTP 400.
            if uid <= 0 {
                return Ok(J::Array(Vec::new()));
            }
            let v = get_json(&format!("https://groups.roblox.com/v2/users/{uid}/groups/roles"), false).await?;
            let rows = v["data"].as_array().cloned().unwrap_or_default();
            Ok(J::Array(
                rows.iter()
                    .map(|r| {
                        serde_json::json!({
                            "id": r["group"]["id"],
                            "rank": r["role"]["rank"],
                            "role": r["role"]["name"],
                        })
                    })
                    .collect(),
            ))
        })
    }

    pub fn friend_status(uid: i64, other: i64) -> Job {
        Box::pin(async move {
            if uid <= 0 || other <= 0 {
                return Ok(J::Bool(false));
            }
            let v = get_json(
                &format!("https://friends.roblox.com/v1/users/{uid}/friends/statuses?userIds={other}"),
                false,
            )
            .await?;
            let friends = v["data"]
                .as_array()
                .and_then(|a| a.iter().find(|r| r["id"].as_i64() == Some(other)))
                .is_some_and(|r| r["status"].as_str() == Some("Friends"));
            Ok(J::Bool(friends))
        })
    }

    pub fn friends_online(uid: i64) -> Job {
        Box::pin(async move {
            if uid <= 0 {
                return Ok(J::Array(Vec::new()));
            }
            let v = get_json(
                &format!("https://friends.roblox.com/v1/users/{uid}/friends/online?origin=getFriendsOnline"),
                true,
            )
            .await?;
            let rows = v["data"].as_array().cloned().unwrap_or_default();
            let mut out = Vec::new();
            for r in rows {
                let p = &r["userPresence"];
                let loc = match p["UserPresenceType"].as_str().unwrap_or("") {
                    "InGame" => 4,
                    "InStudio" => 3,
                    _ => 2,
                };
                let mut e = serde_json::json!({
                    "VisitorId": r["id"],
                    "UserName": r["name"],
                    "DisplayName": r["displayName"],
                    "LastOnline": p["lastOnline"].as_str().unwrap_or(""),
                    "IsOnline": true,
                    "LastLocation": p["lastLocation"].as_str().unwrap_or(""),
                    "LocationType": loc,
                });
                if let Some(pl) = p["placeId"].as_i64() {
                    e["PlaceId"] = pl.into();
                }
                if let Some(g) = p["gameInstanceId"].as_str() {
                    e["GameId"] = g.into();
                }
                out.push(e);
            }
            Ok(J::Array(out))
        })
    }

    pub fn friends(uid: i64) -> Job {
        Box::pin(async move {
            if uid <= 0 {
                return Ok(J::Array(Vec::new()));
            }
            let mut ids: Vec<i64> = Vec::new();
            let mut cursor = String::new();
            for _ in 0..40 {
                let url = format!(
                    "https://friends.roblox.com/v1/users/{uid}/friends/find?limit=50{}",
                    if cursor.is_empty() { String::new() } else { format!("&cursor={cursor}") }
                );
                let v = get_json(&url, false)
                    .await
                    .map_err(|e| format!("FriendPages: Request Failed because {e}"))?;
                for r in v["PageItems"].as_array().into_iter().flatten() {
                    if let Some(id) = r["id"].as_i64() {
                        ids.push(id);
                    }
                }
                match v["NextCursor"].as_str() {
                    Some(n) if !n.is_empty() => cursor = n.to_string(),
                    _ => break,
                }
            }
            let mut names: HashMap<i64, (String, String)> = HashMap::new();
            for chunk in ids.chunks(100) {
                let v = post_json(
                    "https://users.roblox.com/v1/users",
                    &serde_json::json!({ "userIds": chunk, "excludeBannedUsers": false }),
                    false,
                )
                .await
                .map_err(|e| format!("FriendPages: Request Failed because {e}"))?;
                for r in v["data"].as_array().into_iter().flatten() {
                    if let Some(id) = r["id"].as_i64() {
                        names.insert(
                            id,
                            (
                                r["name"].as_str().unwrap_or("").to_string(),
                                r["displayName"].as_str().unwrap_or("").to_string(),
                            ),
                        );
                    }
                }
            }
            let online: Vec<i64> = get_json(&format!("https://friends.roblox.com/v1/users/{uid}/friends/online"), true)
                .await
                .ok()
                .and_then(|v| v["data"].as_array().cloned())
                .unwrap_or_default()
                .iter()
                .filter_map(|r| r["id"].as_i64())
                .collect();
            Ok(J::Array(
                ids.iter()
                    .map(|id| {
                        let (n, d) = names.get(id).cloned().unwrap_or_default();
                        serde_json::json!({ "Id": id, "Username": n, "DisplayName": d, "IsOnline": online.contains(id) })
                    })
                    .collect(),
            ))
        })
    }

    pub fn user_id_from_name(name: String) -> Job {
        Box::pin(async move {
            let v = post_json(
                "https://users.roblox.com/v1/usernames/users",
                &serde_json::json!({ "usernames": [name], "excludeBannedUsers": false }),
                false,
            )
            .await?;
            v["data"]
                .as_array()
                .and_then(|a| a.first())
                .and_then(|r| r["id"].as_i64())
                .map(J::from)
                .ok_or_else(|| "Unknown user".to_string())
        })
    }

    pub fn name_from_user_id(id: i64) -> Job {
        Box::pin(async move {
            let cookie = session_cookie();
            let resp = rustudio_account::web::web_http::rbx_fetch(
                "GET",
                &format!("https://users.roblox.com/v1/users/{id}"),
                cookie.as_deref(),
                None,
                None,
                None,
            )
            .await
            .map_err(|e| e.to_string())?;
            if resp.status == 404 || resp.status == 400 {
                return Err("Unknown user".into());
            }
            if resp.status != 200 {
                return Err(status_text(resp.status));
            }
            let v: J = serde_json::from_slice(&resp.bytes).map_err(|_| "Invalid response received".to_string())?;
            v["name"]
                .as_str()
                .map(|s| J::String(s.to_string()))
                .ok_or_else(|| "Unknown user".to_string())
        })
    }

    pub fn identity(uid: i64) -> Job {
        Box::pin(async move {
            let u = get_json(&format!("https://users.roblox.com/v1/users/{uid}"), false).await?;
            let now_days = rustudio_core::time::SystemTime::now()
                .duration_since(rustudio_core::time::UNIX_EPOCH)
                .map(|d| d.as_secs() as i64 / 86400)
                .unwrap_or(0);
            let age = u["created"].as_str().and_then(days_of).map(|d| (now_days - d).max(0)).unwrap_or(0);
            let premium = get_json(
                &format!("https://premiumfeatures.roblox.com/v1/users/{uid}/validate-membership"),
                true,
            )
            .await
            .ok()
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
            Ok(serde_json::json!({
                "AccountAge": age,
                "HasVerifiedBadge": u["hasVerifiedBadge"].as_bool().unwrap_or(false),
                "Premium": premium,
            }))
        })
    }
}
#[cfg(target_arch = "wasm32")]
pub use wasm_jobs::*;

#[cfg(not(target_arch = "wasm32"))]
mod native_jobs {
use super::*;

pub fn get_json(c: &rustudio_account::Client, url: &str) -> Result<J, String> {
    let (status, body) = c.session.get(url).map_err(|e| e.to_string())?;
    if status != 200 {
        return Err(status_text(status));
    }
    serde_json::from_str(&body).map_err(|_| "Invalid response received".to_string())
}

pub fn post_json(c: &rustudio_account::Client, url: &str, body: &J) -> Result<J, String> {
    let bytes = serde_json::to_vec(body).map_err(|e| e.to_string())?;
    let (status, text) = c
        .session
        .post_csrf(url, "application/json", &bytes)
        .map_err(|e| e.to_string())?;
    if status != 200 {
        return Err(status_text(status));
    }
    serde_json::from_str(&text).map_err(|_| "Invalid response received".to_string())
}

/// The user's groups: [{ id, rank, role }].
pub fn groups(uid: i64) -> Job {
    Box::new(move |c| {
        // Local Studio test players (Server & Clients: Player1=-1, Player2=-2, ...)
        // have no Roblox web account; return empty group membership rather than
        // hitting groups.roblox.com and failing with HTTP 400.
        if uid <= 0 {
            return Ok(J::Array(Vec::new()));
        }
        let v = get_json(c, &format!("https://groups.roblox.com/v2/users/{uid}/groups/roles"))?;
        let rows = v["data"].as_array().cloned().unwrap_or_default();
        Ok(J::Array(
            rows.iter()
                .map(|r| {
                    serde_json::json!({
                        "id": r["group"]["id"],
                        "rank": r["role"]["rank"],
                        "role": r["role"]["name"],
                    })
                })
                .collect(),
        ))
    })
}

/// Whether `uid` and `other` are friends (friends/statuses).
pub fn friend_status(uid: i64, other: i64) -> Job {
    Box::new(move |c| {
        if uid <= 0 || other <= 0 {
            return Ok(J::Bool(false));
        }
        let v = get_json(
            c,
            &format!("https://friends.roblox.com/v1/users/{uid}/friends/statuses?userIds={other}"),
        )?;
        let friends = v["data"]
            .as_array()
            .and_then(|a| a.iter().find(|r| r["id"].as_i64() == Some(other)))
            .is_some_and(|r| r["status"].as_str() == Some("Friends"));
        Ok(J::Bool(friends))
    })
}

/// Player:GetFriendsOnline's records, as the engine builds them from
/// `/v1/users/%s/friends/online` (VisitorId, UserName, DisplayName,
/// LastOnline, IsOnline, LastLocation, PlaceId, GameId, LocationType).
pub fn friends_online(uid: i64) -> Job {
    Box::new(move |c| {
        if uid <= 0 {
            return Ok(J::Array(Vec::new()));
        }
        let v = get_json(
            c,
            &format!("https://friends.roblox.com/v1/users/{uid}/friends/online?origin=getFriendsOnline"),
        )?;
        let rows = v["data"].as_array().cloned().unwrap_or_default();
        let mut out = Vec::new();
        for r in rows {
            let p = &r["userPresence"];
            // Enum UserLocationType: 0 MobileWebsite, 1 MobileInGame,
            // 2 Webpage, 3 Studio, 4 InGame, 5 XBoxApp, 6 TeamCreate.
            let loc = match p["UserPresenceType"].as_str().unwrap_or("") {
                "InGame" => 4,
                "InStudio" => 3,
                _ => 2,
            };
            let mut e = serde_json::json!({
                "VisitorId": r["id"],
                "UserName": r["name"],
                "DisplayName": r["displayName"],
                "LastOnline": p["lastOnline"].as_str().unwrap_or(""),
                "IsOnline": true,
                "LastLocation": p["lastLocation"].as_str().unwrap_or(""),
                "LocationType": loc,
            });
            if let Some(pl) = p["placeId"].as_i64() {
                e["PlaceId"] = pl.into();
            }
            if let Some(g) = p["gameInstanceId"].as_str() {
                e["GameId"] = g.into();
            }
            out.push(e);
        }
        Ok(J::Array(out))
    })
}

/// Every friend of `uid`: [{ Id, Username, DisplayName, IsOnline }]
/// (FriendPages' records), from friends/find (ids, by cursor), the users
/// lookup for names and friends/online for IsOnline.
pub fn friends(uid: i64) -> Job {
    Box::new(move |c| {
        if uid <= 0 {
            return Ok(J::Array(Vec::new()));
        }
        let mut ids: Vec<i64> = Vec::new();
        let mut cursor = String::new();
        for _ in 0..40 {
            let url = format!(
                "https://friends.roblox.com/v1/users/{uid}/friends/find?limit=50{}",
                if cursor.is_empty() { String::new() } else { format!("&cursor={cursor}") }
            );
            let v = get_json(c, &url).map_err(|e| format!("FriendPages: Request Failed because {e}"))?;
            for r in v["PageItems"].as_array().into_iter().flatten() {
                if let Some(id) = r["id"].as_i64() {
                    ids.push(id);
                }
            }
            match v["NextCursor"].as_str() {
                Some(n) if !n.is_empty() => cursor = n.to_string(),
                _ => break,
            }
        }
        let mut names: HashMap<i64, (String, String)> = HashMap::new();
        for chunk in ids.chunks(100) {
            let v = post_json(
                c,
                "https://users.roblox.com/v1/users",
                &serde_json::json!({ "userIds": chunk, "excludeBannedUsers": false }),
            )
            .map_err(|e| format!("FriendPages: Request Failed because {e}"))?;
            for r in v["data"].as_array().into_iter().flatten() {
                if let Some(id) = r["id"].as_i64() {
                    names.insert(
                        id,
                        (
                            r["name"].as_str().unwrap_or("").to_string(),
                            r["displayName"].as_str().unwrap_or("").to_string(),
                        ),
                    );
                }
            }
        }
        let online: Vec<i64> = get_json(
            c,
            &format!("https://friends.roblox.com/v1/users/{uid}/friends/online"),
        )
        .ok()
        .and_then(|v| v["data"].as_array().cloned())
        .unwrap_or_default()
        .iter()
        .filter_map(|r| r["id"].as_i64())
        .collect();
        Ok(J::Array(
            ids.iter()
                .map(|id| {
                    let (n, d) = names.get(id).cloned().unwrap_or_default();
                    serde_json::json!({ "Id": id, "Username": n, "DisplayName": d, "IsOnline": online.contains(id) })
                })
                .collect(),
        ))
    })
}

/// A user's id from their name (POST users.roblox.com/v1/usernames/users).
pub fn user_id_from_name(name: String) -> PublicJob {
    Box::new(move |c| {
        let payload = serde_json::json!({ "usernames": [name], "excludeBannedUsers": false });
        let url = "https://users.roblox.com/v1/usernames/users";
        let v = if let Some(c) = c {
            post_json(c, url, &payload)?
        } else {
            let mut resp = rustudio_account::api::agent()
                .post(url)
                .header("Content-Type", "application/json")
                .send(serde_json::to_vec(&payload).map_err(|e| e.to_string())?)
                .map_err(|e| e.to_string())?;
            let status = resp.status().as_u16();
            if status != 200 {
                return Err(status_text(status));
            }
            let text = resp.body_mut().read_to_string().map_err(|e| e.to_string())?;
            serde_json::from_str(&text).map_err(|_| "Invalid response received".to_string())?
        };
        v["data"]
            .as_array()
            .and_then(|a| a.first())
            .and_then(|r| r["id"].as_i64())
            .map(J::from)
            .ok_or_else(|| "Unknown user".to_string())
    })
}

/// A user's name from their id (users.roblox.com/v1/users/{id}).
pub fn name_from_user_id(id: i64) -> PublicJob {
    Box::new(move |c| {
        let url = format!("https://users.roblox.com/v1/users/{id}");
        let (status, body) = if let Some(c) = c {
            c.session.get(&url).map_err(|e| e.to_string())?
        } else {
            let mut resp = rustudio_account::api::agent()
                .get(&url)
                .call()
                .map_err(|e| e.to_string())?;
            let status = resp.status().as_u16();
            let text = resp.body_mut().read_to_string().unwrap_or_default();
            (status, text)
        };
        if status == 404 || status == 400 {
            return Err("Unknown user".into());
        }
        if status != 200 {
            return Err(status_text(status));
        }
        let v: J = serde_json::from_str(&body).map_err(|_| "Invalid response received".to_string())?;
        v["name"]
            .as_str()
            .map(|s| J::String(s.to_string()))
            .ok_or_else(|| "Unknown user".to_string())
    })
}

/// The signed-in account's Player fields a signed-in Studio Play gives the
/// local player: AccountAge (whole days since `created`), HasVerifiedBadge
/// (users.roblox.com/v1/users/{id}) and MembershipType (Premium from
/// premiumfeatures' validate-membership, the check Studio's engine names
/// `/v1/users/%lld/validate-membership`).
pub fn identity(uid: i64) -> Job {
    Box::new(move |c| {
        let u = get_json(c, &format!("https://users.roblox.com/v1/users/{uid}"))?;
        let now_days = rustudio_core::time::SystemTime::now()
            .duration_since(rustudio_core::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64 / 86400)
            .unwrap_or(0);
        let age = u["created"].as_str().and_then(days_of).map(|d| (now_days - d).max(0)).unwrap_or(0);
        let premium = get_json(c, &format!("https://premiumfeatures.roblox.com/v1/users/{uid}/validate-membership"))
            .ok()
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        Ok(serde_json::json!({
            "AccountAge": age,
            "HasVerifiedBadge": u["hasVerifiedBadge"].as_bool().unwrap_or(false),
            "Premium": premium,
        }))
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn civil_days() {
        assert_eq!(super::days_of("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(super::days_of("2000-03-01T00:00:00.000Z"), Some(11017));
        assert_eq!(super::days_of("2026-11-08T12:00:00Z"), Some(20765));
    }
}
}
#[cfg(not(target_arch = "wasm32"))]
pub use native_jobs::*;
