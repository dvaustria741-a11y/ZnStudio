//! Opt-in live Team Create stress test for bulk creates, rapid property/attribute
//! churn, reparent/delete/recreate cycles, and client-side non-creatable guards.
//!
//! All mutations are strictly isolated inside `ServerStorage.rustudio_stress_probe`,
//! which is cleaned up at the end unless `--keep` is passed. Only run against a
//! scratch Team Create place you own or are authorized to test on.
//!
//! Usage:
//!   cargo run --release -p rustudio-net --example tc_stress_sync -- UNIVERSE PLACE [ACCOUNT_ID] [--count N] [--keep]

use rustudio_net::live::{LiveEvent, LiveSession};
use rustudio_net::model::LiveModel;
use rustudio_net::replicator::PropValue as P;
use std::time::{Duration, Instant};

const PROBE_ROOT: &str = "rustudio_stress_probe";

struct Config {
    universe: u64,
    place: u64,
    account: Option<u64>,
    count: usize,
    keep: bool,
}

fn parse_args() -> Result<Config, String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 2 {
        return Err(
            "usage: tc_stress_sync UNIVERSE PLACE [ACCOUNT_ID] [--count N] [--keep]".into(),
        );
    }
    let universe: u64 = args[0].parse().map_err(|_| format!("invalid UNIVERSE: {}", args[0]))?;
    let place: u64 = args[1].parse().map_err(|_| format!("invalid PLACE: {}", args[1]))?;
    let mut account = None;
    let mut count = 300usize;
    let mut keep = false;
    let mut i = 2;
    while i < args.len() {
        match args[i].as_str() {
            "--keep" => keep = true,
            "--count" => {
                i += 1;
                let v = args.get(i).ok_or("--count requires a number")?;
                count = v.parse().map_err(|_| format!("invalid --count: {v}"))?;
                if count < 20 {
                    return Err("--count must be at least 20".into());
                }
            }
            s if account.is_none() && s.chars().all(|c| c.is_ascii_digit()) => {
                account = Some(s.parse().map_err(|_| format!("invalid ACCOUNT_ID: {s}"))?);
            }
            other => return Err(format!("unknown argument: {other}")),
        }
        i += 1;
    }
    Ok(Config { universe, place, account, count, keep })
}

struct Live {
    session: LiveSession,
    model: LiveModel,
    edit_failures: Vec<(u64, String)>,
    notices: Vec<String>,
}

fn join_with_retry(universe: u64, place: u64, account: Option<u64>, initial_wait: Duration) -> Result<Live, String> {
    let mut last = String::new();
    for attempt in 0..3 {
        let wait = if attempt == 0 { initial_wait } else { Duration::from_secs(15) };
        if !wait.is_zero() {
            std::thread::sleep(wait);
        }
        match join_once(universe, place, account) {
            Ok(live) => return Ok(live),
            Err(e) if e.contains("1099511628033") || e.contains("bad hash") => {
                eprintln!("  join attempt {} refused (0x101), retrying...", attempt + 1);
                last = e;
            }
            Err(e) => return Err(e),
        }
    }
    Err(last)
}

fn join_once(universe: u64, place: u64, account: Option<u64>) -> Result<Live, String> {
    let session = LiveSession::connect_as(universe, place, account).map_err(|e| e.to_string())?;
    let mut model = LiveModel::new();
    let until = Instant::now() + Duration::from_secs(240);
    loop {
        if Instant::now() > until {
            return Err("join timed out".into());
        }
        match session.events.recv_timeout(Duration::from_secs(1)) {
            Ok(LiveEvent::Batch(ops)) => {
                for op in ops {
                    model.apply(op);
                }
            }
            Ok(LiveEvent::Ready) => {
                return Ok(Live {
                    session,
                    model,
                    edit_failures: Vec::new(),
                    notices: Vec::new(),
                });
            }
            Ok(LiveEvent::Error(e) | LiveEvent::Disconnected(e)) => return Err(e),
            Ok(LiveEvent::Waiting(n, m)) => eprintln!("  waiting ({n}): {m}"),
            _ => {}
        }
    }
}

impl Live {
    fn child(&self, parent: u64, class: &str, name: &str) -> Option<u64> {
        let dom = self.model.dom();
        let p = if parent == 0 { dom.root_ref() } else { self.model.reference(parent)? };
        dom.get_by_ref(p)?
            .children()
            .iter()
            .filter_map(|c| dom.get_by_ref(*c))
            .find(|i| i.class.as_str() == class && i.name == name)
            .and_then(|i| self.model.server_id(i.referent()))
    }

    fn server_storage(&self) -> Result<u64, String> {
        self.child(0, "ServerStorage", "ServerStorage")
            .ok_or_else(|| "ServerStorage not found in place".into())
    }

    fn create(&self, class: &str, parent: u64, props: Vec<(String, P)>) -> Result<u64, String> {
        let id = self.session.allocate_id().map_err(|e| e.to_string())?;
        self.session.send_create(id, class.into(), parent, props).map_err(|e| e.to_string())?;
        Ok(id)
    }

    /// Pumps incoming events while waiting for the outgoing queue to drain,
    /// returning the peak observed `pending_bytes()`.
    fn drain_and_watch(&mut self, settle: Duration) -> Result<usize, String> {
        let mut peak_bytes = self.session.pending_bytes();
        let deadline = Instant::now() + Duration::from_secs(180);
        let mut drained_at: Option<Instant> = None;
        loop {
            peak_bytes = peak_bytes.max(self.session.pending_bytes());
            if self.session.pending_edits() == 0 {
                let since = *drained_at.get_or_insert_with(Instant::now);
                if since.elapsed() >= settle {
                    return Ok(peak_bytes);
                }
            } else {
                drained_at = None;
            }
            if Instant::now() > deadline {
                return Err(format!(
                    "timed out waiting for outgoing queue to drain ({} edits / {} B left)",
                    self.session.pending_edits(),
                    self.session.pending_bytes()
                ));
            }
            match self.session.events.recv_timeout(Duration::from_millis(50)) {
                Ok(LiveEvent::Batch(ops)) => {
                    for op in ops {
                        self.model.apply(op);
                    }
                }
                Ok(LiveEvent::Error(e) | LiveEvent::Disconnected(e)) => return Err(e),
                Ok(LiveEvent::EditFailed { id, error }) => {
                    self.edit_failures.push((id, error));
                }
                Ok(LiveEvent::EditRejected(msg)) => {
                    self.edit_failures.push((0, msg));
                }
                Ok(LiveEvent::PropertySkipped { name, reason, .. }) => {
                    eprintln!("  property skipped: {name}: {reason}");
                }
                Ok(LiveEvent::Notice(msg)) => {
                    eprintln!("  notice: {msg}");
                    self.notices.push(msg);
                }
                _ => {}
            }
        }
    }

    fn count_descendants(&self, root_id: u64) -> usize {
        let Some(r) = self.model.reference(root_id) else {
            return 0;
        };
        let dom = self.model.dom();
        let mut stack = vec![r];
        let mut n = 0usize;
        while let Some(cur) = stack.pop() {
            if let Some(inst) = dom.get_by_ref(cur) {
                for &c in inst.children() {
                    n += 1;
                    stack.push(c);
                }
            }
        }
        n
    }
}

struct StderrLog;
impl log::Log for StderrLog {
    fn enabled(&self, m: &log::Metadata) -> bool {
        m.target().starts_with("rustudio_net")
            && (m.level() <= log::Level::Info || std::env::var("RUSTUDIO_STRESS_DEBUG").is_ok())
    }
    fn log(&self, r: &log::Record) {
        if self.enabled(r.metadata()) {
            eprintln!("[{} {}] {}", r.level(), r.target(), r.args());
        }
    }
    fn flush(&self) {}
}

fn named(name: impl Into<String>) -> (String, P) {
    ("Name".into(), P::String(name.into()))
}

fn main() {
    let _ = log::set_logger(&StderrLog);
    log::set_max_level(log::LevelFilter::Debug);
    let cfg = match parse_args() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(2);
        }
    };

    println!(
        "=== tc_stress_sync: universe={} place={} count={} ===",
        cfg.universe, cfg.place, cfg.count
    );

    let mut live = join_with_retry(cfg.universe, cfg.place, cfg.account, Duration::ZERO)
        .unwrap_or_else(|e| panic!("initial join failed: {e}"));
    println!("connected: {} initial instances", live.model.instance_count());

    let storage = live.server_storage().expect("ServerStorage");
    if let Some(stale) = live.child(storage, "Folder", PROBE_ROOT) {
        println!("cleaning stale {PROBE_ROOT} ({stale:#x})...");
        live.session.send_delete(stale).expect("delete stale probe");
        live.drain_and_watch(Duration::from_secs(2)).expect("drain stale delete");
    }

    // Stage 1: Bulk create with nested service-named Folders + varied script payloads + attributes.
    let t0 = Instant::now();
    let root = live.create("Folder", storage, vec![named(PROBE_ROOT)]).expect("create probe root");
    let packages = live.create("Folder", root, vec![named("Packages")]).expect("create Packages folder");
    let move_dst = live.create("Folder", root, vec![named("Moved")]).expect("create Moved folder");
    let large_prefix = "-- team create stress payload\n".repeat(200); // ~6 KiB

    let mut script_ids = Vec::with_capacity(cfg.count);
    let groups = 10usize;
    let mut group_folders = Vec::with_capacity(groups);
    for g in 0..groups {
        let gname = if g == 0 { "Packages".to_string() } else { format!("Group{g:02}") };
        let gid = live.create("Folder", packages, vec![named(gname)]).expect("create group folder");
        group_folders.push(gid);
    }

    for i in 0..cfg.count {
        let parent = group_folders[i % groups];
        let body = if i < 20 {
            format!("{large_prefix}return {i}\n")
        } else {
            format!("-- item {i}\nreturn {i}\n")
        };
        let sid = live
            .create(
                "ModuleScript",
                parent,
                vec![named(format!("Mod{i:04}")), ("Source".into(), P::String(body))],
            )
            .expect("create ModuleScript");
        if i % 10 == 0 {
            // Exercise unversioned attribute replication (`0x00` flag).
            let attrs = rbx_types::Attributes::from_iter([
                ("StressIndex".to_string(), rbx_types::Variant::Float64(i as f64)),
                ("StressTag".to_string(), rbx_types::Variant::String(format!("tag-{i}"))),
            ]);
            let mut raw = Vec::new();
            attrs.to_writer(&mut raw).expect("encode attributes");
            live.session
                .send_property(sid, "ModuleScript".into(), "AttributesSerialize".into(), P::BinaryString(raw))
                .expect("send attributes");
        }
        script_ids.push(sid);
    }
    let peak1 = live.drain_and_watch(Duration::from_secs(3)).expect("Stage 1 bulk create failed");
    println!(
        "Stage 1 OK: created {} scripts + {} folders in {:.2}s (peak pending {} B, edit_failures={})",
        script_ids.len(),
        groups + 3,
        t0.elapsed().as_secs_f64(),
        peak1,
        live.edit_failures.len()
    );
    assert!(
        live.edit_failures.is_empty(),
        "unexpected edit failures in Stage 1: {:?}",
        live.edit_failures
    );

    // Stage 2: Rapid property churn on 50 scripts.
    let t1 = Instant::now();
    let churn_n = 50.min(script_ids.len());
    for (idx, &sid) in script_ids.iter().take(churn_n).enumerate() {
        for rev in 1..=3 {
            live.session
                .send_property(
                    sid,
                    "ModuleScript".into(),
                    "Source".into(),
                    P::String(format!("-- churn rev {rev}\nreturn {}\n", idx * 10 + rev)),
                )
                .expect("send Source churn");
        }
    }
    let peak2 = live.drain_and_watch(Duration::from_secs(3)).expect("Stage 2 churn failed");
    println!(
        "Stage 2 OK: {} rapid Source updates in {:.2}s (peak pending {} B)",
        churn_n * 3,
        t1.elapsed().as_secs_f64(),
        peak2
    );
    assert!(
        live.edit_failures.is_empty(),
        "unexpected edit failures in Stage 2: {:?}",
        live.edit_failures
    );

    // Stage 3: Reparent 10 scripts + delete & recreate 10 scripts.
    let t2 = Instant::now();
    for &sid in script_ids.iter().take(10) {
        live.session.send_reparent(sid, move_dst).expect("reparent");
    }
    let mut recreated = 0usize;
    for (offset, &sid) in script_ids.iter().skip(10).take(10).enumerate() {
        live.session.send_delete(sid).expect("delete");
        live.create(
            "ModuleScript",
            move_dst,
            vec![
                named(format!("Recreated{offset:02}")),
                ("Source".into(), P::String(format!("return 'recreated-{offset}'\n"))),
            ],
        )
        .expect("recreate");
        recreated += 1;
    }
    let _ = live.drain_and_watch(Duration::from_secs(3)).expect("Stage 3 reparent/delete failed");
    println!(
        "Stage 3 OK: reparented 10 + deleted/recreated {recreated} in {:.2}s",
        t2.elapsed().as_secs_f64()
    );

    // Stage 4: Negative guard test — attempt to create non-creatable `Packages` service;
    // client must block it locally and keep the live connection healthy (no 0x104!).
    let bad_id = live.create("Packages", root, vec![named("ShouldBeBlocked")]).expect("enqueue blocked create");
    let _ = live
        .drain_and_watch(Duration::from_secs(3))
        .expect("Stage 4 failed: server disconnected on blocked non-creatable create!");
    assert!(
        live.edit_failures.iter().any(|(id, _)| *id == bad_id),
        "expected client-side EditFailed for blocked Packages create, got {:?}",
        live.edit_failures
    );
    println!("Stage 4 OK: client locally blocked non-creatable `Packages` create; connection stayed healthy");

    // Stage 5: Reconnect verification + cleanup.
    let expected_descendants = groups + 2 + cfg.count; // Packages + Moved + groups + scripts (10 deleted, 10 recreated)
    drop(live);
    println!("reconnecting fresh session to verify server state...");
    let mut verify = join_with_retry(cfg.universe, cfg.place, cfg.account, Duration::from_secs(8))
        .unwrap_or_else(|e| panic!("reconnect verification join failed: {e}"));
    let storage2 = verify.server_storage().expect("ServerStorage on reconnect");
    let root2 = verify
        .child(storage2, "Folder", PROBE_ROOT)
        .expect("probe root missing after reconnect!");
    let observed = verify.count_descendants(root2);
    println!("Stage 5 OK: reconnect verified {observed} descendants under {PROBE_ROOT} (expected {expected_descendants})");
    assert_eq!(observed, expected_descendants, "server descendant count mismatch after reconnect");

    if !cfg.keep {
        println!("cleaning up {PROBE_ROOT}...");
        verify.session.send_delete(root2).expect("cleanup delete");
        verify.drain_and_watch(Duration::from_secs(3)).expect("cleanup drain");
        println!("cleanup complete.");
    }
    println!("=== ALL 5 STAGES PASSED ===");
}
