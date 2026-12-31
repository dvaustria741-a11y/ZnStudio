use super::*;
use crate::app::{Harness, RustudioApp};
use rbx_dom_weak::InstanceBuilder;

/// Serializes tests that drive `DevicePlay`, which installs/clears the
/// process-global `assets::DEVICE_LOCAL_FETCH` hook.
static DEVICE_FETCH_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn until(mut f: impl FnMut() -> bool) {
    let start = Instant::now();
    let limit = if std::env::var_os("RUSTUDIO_TEST_DEVICE_PLACE").is_some() {
        180
    } else {
        15
    };
    while !f() {
        assert!(start.elapsed() < Duration::from_secs(limit), "timed out");
        std::thread::sleep(Duration::from_millis(4));
    }
}

#[test]
fn phone_test_is_last_in_test_menu() {
    use crate::studio_ui::{M, TEST};
    assert!(matches!(TEST.last(), Some(M::I(_, _, "test_phone"))));
}

#[test]
fn approval_and_replays_use_latest_edit() {
    let _lock = DEVICE_FETCH_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let ctx = egui::Context::default();
    let editor = || RustudioApp::new_in(&ctx, None, None, None, Harness::test_empty(), false);
    let mut host = editor();
    let mut guest = editor();
    let h = &mut *host.ed;
    let g = &mut *guest.ed;
    h.start.visible = false;
    g.show_start_page();
    let host_id = h.game.doc.id;
    let guest_id = g.game.doc.id;
    let listener = Listener::bind(([127, 0, 0, 1], 0).into()).unwrap();
    let pc = Computer {
        name: "test".into(),
        addr: listener.addr(),
        addrs: vec![],
        lobby: listener.invite(),
    };
    h.device_play.doc = host_id;
    h.device_play.place = "Device test.rbxl".into();
    h.device_play.set(Phase::Advertising(listener, None));
    g.device_play.doc = guest_id;
    g.device_play.from_start = true;
    g.device_play.connect(pc).unwrap();
    let tick = |h: &mut Editor, g: &mut Editor| {
        for ed in [h, g] {
            ed.game.frame_no += 1;
            ed.tick_device_play(&ctx, 1. / 60.);
            assert!(ed.device_play.note.is_empty(), "{}", ed.device_play.note);
        }
    };
    until(|| {
        tick(h, g);
        matches!(h.device_play.phase, Phase::Verify(_))
            && matches!(g.device_play.phase, Phase::Verify(_))
    });
    assert_eq!(
        h.device_play.link.as_ref().unwrap().pairing_code(),
        g.device_play.link.as_ref().unwrap().pairing_code()
    );
    assert!(!h.game.is_playing());
    assert!(g.device_play.device_cards().is_empty());
    assert!(g.device_play.place.is_empty());
    for name in ["First edit", "Second edit", "Third edit"] {
        let ws = h.game.doc.workspace().unwrap();
        h.game
            .doc
            .insert(ws, InstanceBuilder::new("Folder").with_name(name));
        if name == "First edit" {
            h.device_play.approve(&h.game).unwrap();
            assert!(!h.device_play.open);
            // No GPU in this harness. Stand in for the captured viewport.
            h.device_play.artwork_job = Some(artwork::CaptureJob::Viewport(worker(|| {
                artwork::encode_rgb(352, 224, &vec![85; 352 * 224 * 3])
            })));
        } else {
            if name == "Third edit" {
                // Tapping both buttons must still launch just once.
                h.device_play.replay_on_device().unwrap();
            }
            g.device_play.play().unwrap();
        }
        until(|| {
            tick(h, g);
            g.game.is_playing()
        });
        assert!(!g.start.visible);
        assert!(!g.device_play.open);
        until(|| {
            tick(h, g);
            g.device_play.artwork.is_some()
        });
        for _ in 0..12 {
            tick(h, g)
        }
        assert!(g
            .game
            .doc
            .find_named(g.game.doc.workspace().unwrap(), name)
            .is_some());
        if name == "First edit" {
            g.stop_play()
        } else {
            h.request_stop()
        }
        until(|| {
            tick(h, g);
            !g.game.is_playing() && !h.game.is_playing()
        });
        assert!(matches!(g.device_play.phase, Phase::Paired));
        assert!(matches!(h.device_play.phase, Phase::Paired));
        assert_eq!(h.game.doc.id, host_id);
        assert_eq!(g.game.doc.id, guest_id);
        assert!(g.start.visible);
        let cards = g.device_play.device_cards();
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0].texture.unwrap().1, egui::vec2(352., 224.));
        assert_eq!(cards[0].title, "test");
        assert_eq!(cards[0].subtitle, "Device test");
        assert!(h.device_play.device_cards().is_empty());
        assert!(!h.device_play.open && !g.device_play.open);
    }
}

#[test]
#[ignore = "requires multicast on a live network interface"]
fn discovers_advertised_editor() {
    let listener = Listener::bind(([0, 0, 0, 0], 0).into()).unwrap();
    let _host = Discovery::advertise(&listener).unwrap();
    let mut browser = Discovery::browse().unwrap();
    until(|| {
        let found = browser
            .list()
            .unwrap()
            .into_iter()
            .filter(|pc| pc.lobby == listener.invite() && pc.addr.port() == listener.addr().port())
            .count();
        assert!(found <= 1);
        found == 1
    });
}

#[test]
fn no_play_before_approval() {
    let mut state = DevicePlay::default();
    state.set(Phase::Verify("123456".into()));
    let mut game = Game::new(None);
    assert!(state
        .receive(
            &mut game,
            &egui::Context::default(),
            serde_json::to_vec(&Msg::Play).unwrap()
        )
        .is_err());
    let mut art_frame = vec![ARTWORK_FRAME_TAG];
    art_frame.extend_from_slice(&artwork::encode_rgb(256, 256, &vec![0; 256 * 256 * 3]).unwrap());
    assert!(state
        .receive(&mut game, &egui::Context::default(), art_frame)
        .is_err());
    assert!(state.artwork.is_none());
    assert!(artwork::decode(&[1, 2, 3]).is_none());
    assert!(!state.running());
}

#[test]
fn large_assets_manifest_chunks_within_control_frame_limit() {
    let entries: Vec<media::Entry> = (0..media::MAX_COUNT)
        .map(|i| {
            let prefix = format!("rbxasset://project/assets/item_{i:05}_");
            let pad = "a".repeat(1024 - prefix.len());
            media::Entry {
                id: format!("{prefix}{pad}"),
                hash: blake3::hash(&i.to_le_bytes()).to_hex().to_string(),
                size: 16,
            }
        })
        .collect();
    let frames = chunk_assets(entries);
    assert!(frames.len() > 1);
    for frame in &frames {
        let encoded = serde_json::to_vec(frame).unwrap();
        assert!(
            encoded.len() <= GUEST_CONTROL_FRAME_LIMIT,
            "chunk frame {} exceeds guest control limit {}",
            encoded.len(),
            GUEST_CONTROL_FRAME_LIMIT
        );
    }
    let mut guest = DevicePlay::default();
    guest.peer = Some(([127, 0, 0, 1], 9999).into());
    guest.set(Phase::Waiting);
    let mut game = Game::new(None);
    let ctx = egui::Context::default();
    for frame in &frames[..frames.len() - 1] {
        guest
            .receive(&mut game, &ctx, serde_json::to_vec(frame).unwrap())
            .unwrap();
    }
    assert_eq!(guest.pending_assets.len(), media::MAX_COUNT - match frames.last() {
        Some(Msg::Assets(v)) => v.len(),
        _ => 0,
    });
}

#[test]
fn verifies_media_and_reuses_only_matching_content() {
    use rbx_types::Content;
    use rustudio_core::{assets, doc::Document};
    let mut doc = Document::new_place();
    let bytes = b"test device mesh".to_vec();
    let uri = format!(
        "rbxtemp://rustudio/import/{}/device.mesh",
        blake3::hash(&bytes)
    );
    assets::register_generated(&uri, bytes.clone());
    let ws = doc.workspace().unwrap();
    doc.insert(
        ws,
        InstanceBuilder::new("MeshPart").with_property("MeshContent", Content::from_uri(&uri)),
    );
    let mut guest = media::Downloads::default();
    let pack = media::pack(doc.save_snapshot_async()).unwrap();
    guest.begin(pack.entries.clone()).unwrap();
    let hashes = guest.next();
    assert_eq!(hashes.len(), 1);
    let bad = zstd::bulk::compress(&vec![42; bytes.len()], 1).unwrap();
    assert!(guest.receive(bad).is_err());
    guest.receive(pack.encode(&hashes).unwrap()).unwrap();
    assert!(guest.content().unwrap()(&uri).unwrap().as_ref() == &bytes);
    guest.begin(pack.entries).unwrap();
    assert!(guest.next().is_empty());
    guest.begin(vec![]).unwrap();
    assert!(guest.cache.is_empty());
    rustudio_core::assets::unregister_generated(&uri);
}

#[test]
fn peer_hello_sets_identity_and_place_title_syncs() {
    let _lock = DEVICE_FETCH_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let ctx = egui::Context::default();
    let editor = || RustudioApp::new_in(&ctx, None, None, None, Harness::test_empty(), false);
    let mut host = editor();
    let mut guest = editor();
    let h = &mut *host.ed;
    let g = &mut *guest.ed;
    h.start.visible = false;
    g.show_start_page();
    let listener = Listener::bind(([127, 0, 0, 1], 0).into()).unwrap();
    let pc = Computer {
        name: "Rustudio - TestHost (12345)".into(),
        addr: listener.addr(),
        addrs: vec![Ipv4Addr::LOCALHOST],
        lobby: listener.invite(),
    };
    h.device_play.doc = h.game.doc.id;
    h.device_play.place = "InitialPlace.rbxl".into();
    h.device_play.last_doc_title = h.game.doc.title.clone();
    h.device_play.set(Phase::Advertising(listener, None));
    g.device_play.doc = g.game.doc.id;
    g.device_play.from_start = true;
    g.device_play.connect(pc).unwrap();
    let tick = |h: &mut Editor, g: &mut Editor| {
        for ed in [h, g] {
            ed.game.frame_no += 1;
            ed.tick_device_play(&ctx, 1. / 60.);
            assert!(ed.device_play.note.is_empty(), "{}", ed.device_play.note);
        }
    };
    until(|| {
        tick(h, g);
        matches!(h.device_play.phase, Phase::Verify(_))
            && matches!(g.device_play.phase, Phase::Verify(_))
            && !h.device_play.peer_name.is_empty()
    });
    assert_eq!(h.device_play.peer_kind, DeviceKind::Desktop);
    h.device_play.approve(&h.game).unwrap();
    until(|| {
        tick(h, g);
        g.game.is_playing()
    });
    g.stop_play();
    until(|| {
        tick(h, g);
        matches!(h.device_play.phase, Phase::Paired) && matches!(g.device_play.phase, Phase::Paired)
    });
    // Renaming the place on the host updates the paired card subtitle on the guest.
    h.game.doc.title = "RenamedAdventure.rbxl".into();
    until(|| {
        tick(h, g);
        g.device_play.place == "RenamedAdventure.rbxl"
    });
    let cards = g.device_play.device_cards();
    assert_eq!(cards.len(), 1);
    assert_eq!(cards[0].subtitle, "RenamedAdventure");
}

#[test]
fn cancel_during_sync_preserves_pairing() {
    let _lock = DEVICE_FETCH_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let ctx = egui::Context::default();
    let editor = || RustudioApp::new_in(&ctx, None, None, None, Harness::test_empty(), false);
    let mut host = editor();
    let mut guest = editor();
    let h = &mut *host.ed;
    let g = &mut *guest.ed;
    h.start.visible = false;
    g.show_start_page();
    let listener = Listener::bind(([127, 0, 0, 1], 0).into()).unwrap();
    let pc = Computer {
        name: "test".into(),
        addr: listener.addr(),
        addrs: vec![],
        lobby: listener.invite(),
    };
    h.device_play.doc = h.game.doc.id;
    h.device_play.place = "CancelTest.rbxl".into();
    h.device_play.set(Phase::Advertising(listener, None));
    g.device_play.doc = g.game.doc.id;
    g.device_play.from_start = true;
    g.device_play.connect(pc).unwrap();
    let tick = |h: &mut Editor, g: &mut Editor| {
        for ed in [h, g] {
            ed.game.frame_no += 1;
            ed.tick_device_play(&ctx, 1. / 60.);
            assert!(ed.device_play.note.is_empty(), "{}", ed.device_play.note);
        }
    };
    until(|| {
        tick(h, g);
        matches!(h.device_play.phase, Phase::Verify(_))
            && matches!(g.device_play.phase, Phase::Verify(_))
    });
    h.device_play.approve(&h.game).unwrap();
    until(|| {
        tick(h, g);
        g.game.is_playing()
    });
    g.stop_play();
    until(|| {
        tick(h, g);
        matches!(h.device_play.phase, Phase::Paired) && matches!(g.device_play.phase, Phase::Paired)
    });
    // Start a replay and immediately cancel it on the guest. Both sides must remain Paired.
    g.device_play.play().unwrap();
    g.device_play.end(true, true);
    for _ in 0..16 {
        tick(h, g);
    }
    assert!(matches!(h.device_play.phase, Phase::Paired));
    assert!(matches!(g.device_play.phase, Phase::Paired));
    // And a subsequent replay still succeeds cleanly!
    g.device_play.play().unwrap();
    until(|| {
        tick(h, g);
        g.game.is_playing()
    });
}

#[test]
fn artwork_frame_interleaves_safely_during_receiving() {
    let mut guest = DevicePlay::default();
    guest.peer = Some(([127, 0, 0, 1], 9999).into());
    guest.ever_paired = true;
    guest.set(Phase::Receiving);
    let mut game = Game::new(None);
    let ctx = egui::Context::default();
    let mut art_frame = vec![ARTWORK_FRAME_TAG];
    art_frame.extend_from_slice(&artwork::encode_rgb(256, 256, &vec![42; 256 * 256 * 3]).unwrap());
    guest.receive(&mut game, &ctx, art_frame).unwrap();
    assert!(guest.artwork.is_some());
    assert!(matches!(guest.phase, Phase::Receiving));
}

#[test]
fn connect_any_falls_back_to_reachable_address() {
    let listener = Listener::bind(([127, 0, 0, 1], 0).into()).unwrap();
    let dead: SocketAddr = ([127, 0, 0, 1], 1).into();
    let link = discovery::connect_any(vec![dead, listener.addr()], listener.invite()).unwrap();
    assert_eq!(link.remote_address(), listener.addr());
}

#[test]
fn format_bytes_formats_all_scales() {
    assert_eq!(ui::format_bytes(512), "512 B");
    assert_eq!(ui::format_bytes(4_096), "4.0 KB");
    assert_eq!(ui::format_bytes(256 * 1024), "256 KB");
    assert_eq!(ui::format_bytes(15 * 1024 * 1024), "15.0 MB");
    assert_eq!(ui::format_bytes(2 * 1024 * 1024 * 1024), "2.00 GB");
}

#[test]
fn take_for_saving_preserves_cache_across_cancelled_worker() {
    let raw = b"cached-asset-bytes";
    let entries = vec![media::Entry {
        id: "rbxasset://models/project/mesh.mesh".into(),
        hash: blake3::hash(raw).to_hex().to_string(),
        size: raw.len(),
    }];
    let payload = zstd::bulk::compress(raw, 1).unwrap();

    let mut downloads = media::Downloads::default();
    downloads.begin(entries.clone()).unwrap();
    assert_eq!(downloads.next().len(), 1);
    downloads.receive(payload).unwrap();
    assert_eq!(downloads.done_files, 1);

    // Simulating a cancel while a second batch worker owns the taken Downloads:
    // dropping the worker copy must keep the cached temp dir and hashes intact.
    let worker_copy = downloads.take_for_saving();
    drop(worker_copy);
    downloads.begin(entries).unwrap();
    assert_eq!(downloads.cached_files, 1);
    assert!(downloads.next().is_empty());
}

#[test]
fn paired_tolerates_late_sync_messages_and_strips_bidi() {
    let bidi = format!(
        "My{}PC{}",
        char::from_u32(0x202E).unwrap(),
        char::from_u32(0x202D).unwrap()
    );
    assert_eq!(discovery::sanitize_peer_name(&bidi, "Device"), "MyPC");

    let mut game = Game::new(None);
    let ctx = egui::Context::default();
    let mut guest = DevicePlay::default();
    guest.peer = Some(([127, 0, 0, 1], 9999).into());
    guest.ever_paired = true;
    guest.set(Phase::Paired);
    for msg in [
        Msg::Preparing(12),
        Msg::AssetsPart(vec![]),
        Msg::Assets(vec![]),
        Msg::Join(9999, "invite".into()),
    ] {
        guest
            .receive(&mut game, &ctx, serde_json::to_vec(&msg).unwrap())
            .unwrap();
        assert!(matches!(guest.phase, Phase::Paired));
    }

    let mut host = DevicePlay::default();
    host.ever_paired = true;
    host.set(Phase::Paired);
    for msg in [
        Msg::Batch(vec!["deadbeef".into()]),
        Msg::Ready,
        Msg::ReadyAt(9999, "invite".into()),
    ] {
        host.receive(&mut game, &ctx, serde_json::to_vec(&msg).unwrap())
            .unwrap();
        assert!(matches!(host.phase, Phase::Paired));
    }
}

#[test]
fn local_content_streams_on_demand_and_enforces_confinement() {
    let _lock = DEVICE_FETCH_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    use rustudio_core::assets::{self, Fetch};

    let root = tempfile::tempdir().unwrap();
    let place_dir = root.path().join("place");
    std::fs::create_dir_all(place_dir.join("meshes")).unwrap();
    std::fs::create_dir_all(place_dir.join("textures")).unwrap();
    std::fs::create_dir_all(place_dir.join("sounds")).unwrap();
    std::fs::write(place_dir.join(assets::LOCAL_CONTENT_MARKER), b"opt-in").unwrap();
    let mesh_bytes = b"v 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\n".to_vec();
    let tex_bytes = b"\x89PNG\r\n\x1a\nfake-png-payload".to_vec();
    let sound_bytes = b"RIFF0000WAVEfmt-fake".to_vec();
    std::fs::write(place_dir.join("meshes/castle.obj"), &mesh_bytes).unwrap();
    std::fs::write(place_dir.join("textures/brick.png"), &tex_bytes).unwrap();
    std::fs::write(place_dir.join("sounds/theme.wav"), &sound_bytes).unwrap();
    // Outside-folder file must never be reachable over Device Play.
    std::fs::write(root.path().join("secret.txt"), b"top-secret").unwrap();
    let place_path = place_dir.join("Castle.rbxlx");
    std::fs::write(&place_path, b"").unwrap();

    let ctx = egui::Context::default();
    let editor = || RustudioApp::new_in(&ctx, None, None, None, Harness::test_empty(), false);
    let mut host = editor();
    let mut guest = editor();
    let h = &mut *host.ed;
    let g = &mut *guest.ed;
    h.start.visible = false;
    h.game.doc.path = Some(place_path);
    g.show_start_page();
    let listener = Listener::bind(([127, 0, 0, 1], 0).into()).unwrap();
    let pc = Computer {
        name: "Host".into(),
        addr: listener.addr(),
        addrs: vec![],
        lobby: listener.invite(),
    };
    h.device_play.doc = h.game.doc.id;
    h.device_play.place = "Castle.rbxlx".into();
    h.device_play.set(Phase::Advertising(listener, None));
    g.device_play.doc = g.game.doc.id;
    g.device_play.from_start = true;
    g.device_play.connect(pc).unwrap();
    let tick = |h: &mut Editor, g: &mut Editor| {
        for ed in [h, g] {
            ed.game.frame_no += 1;
            ed.tick_device_play(&ctx, 1. / 60.);
            assert!(ed.device_play.note.is_empty(), "{}", ed.device_play.note);
        }
    };
    until(|| {
        tick(h, g);
        matches!(h.device_play.phase, Phase::Verify(_))
            && matches!(g.device_play.phase, Phase::Verify(_))
    });
    h.device_play.approve(&h.game).unwrap();
    until(|| {
        tick(h, g);
        g.game.is_playing()
    });
    assert!(g.device_play.host_local_content);
    assert!(g.device_play.host_instances > 0);
    assert!(assets::place_content_allowed("meshes/castle.obj", true));

    // Request all three local assets + traversal/missing probes.
    assert!(matches!(
        assets::device_local_fetch("meshes/castle.obj"),
        Some(Fetch::Pending)
    ));
    assert!(matches!(
        assets::device_local_fetch("textures/brick.png"),
        Some(Fetch::Pending)
    ));
    assert!(matches!(
        assets::device_local_fetch("sounds/theme.wav"),
        Some(Fetch::Pending)
    ));
    assert!(matches!(
        assets::device_local_fetch("../secret.txt"),
        Some(Fetch::Pending)
    ));
    assert!(matches!(
        assets::device_local_fetch("meshes/missing.obj"),
        Some(Fetch::Pending)
    ));

    until(|| {
        tick(h, g);
        matches!(assets::device_local_fetch("meshes/castle.obj"), Some(Fetch::Ready(_)))
            && matches!(assets::device_local_fetch("textures/brick.png"), Some(Fetch::Ready(_)))
            && matches!(assets::device_local_fetch("sounds/theme.wav"), Some(Fetch::Ready(_)))
            && matches!(assets::device_local_fetch("../secret.txt"), Some(Fetch::Unavailable(_)))
            && matches!(assets::device_local_fetch("meshes/missing.obj"), Some(Fetch::Unavailable(_)))
    });
    match assets::device_local_fetch("meshes/castle.obj") {
        Some(Fetch::Ready(b)) => assert_eq!(b.as_slice(), mesh_bytes.as_slice()),
        _ => panic!("expected mesh bytes"),
    }
    match assets::device_local_fetch("textures/brick.png") {
        Some(Fetch::Ready(b)) => assert_eq!(b.as_slice(), tex_bytes.as_slice()),
        _ => panic!("expected texture bytes"),
    }
    match assets::device_local_fetch("sounds/theme.wav") {
        Some(Fetch::Ready(b)) => assert_eq!(b.as_slice(), sound_bytes.as_slice()),
        _ => panic!("expected sound bytes"),
    }
    let stats = g.device_play.local_stream.as_ref().unwrap().stats();
    assert_eq!(stats.fetched_files, 3);

    // Stop and replay: previously streamed local assets stay cached on disk.
    g.stop_play();
    until(|| {
        tick(h, g);
        matches!(h.device_play.phase, Phase::Paired) && matches!(g.device_play.phase, Phase::Paired)
    });
    assert!(!assets::has_device_local_fetch());
    g.device_play.play().unwrap();
    until(|| {
        tick(h, g);
        g.game.is_playing()
    });
    match assets::device_local_fetch("meshes/castle.obj") {
        Some(Fetch::Ready(b)) => assert_eq!(b.as_slice(), mesh_bytes.as_slice()),
        _ => panic!("expected instant cached mesh on replay"),
    }
}

#[test]
fn local_stream_priority_orders_audio_and_textures_ahead_of_meshes() {
    use rustudio_core::assets::{self, Fetch};

    let tmp = tempfile::tempdir().unwrap();
    let cache = media::LocalStreamCache::new_in(tmp.path().to_path_buf(), 16 * 1024 * 1024, None)
        .unwrap();
    let fetch = cache.activate();

    // Queue heavy background meshes first, then character, UI texture, and sound.
    for i in 0..14 {
        let id = format!("lit/chunk_{i}.obj");
        assert!(matches!(
            fetch(&id, assets::classify_local_priority(&id)),
            Fetch::Pending
        ));
    }
    assert!(matches!(
        fetch("characters/harry.obj", assets::classify_local_priority("characters/harry.obj")),
        Fetch::Pending
    ));
    assert!(matches!(
        fetch("textures/hud.png", assets::classify_local_priority("textures/hud.png")),
        Fetch::Pending
    ));
    assert!(matches!(
        fetch("sounds/spell.wav", assets::classify_local_priority("sounds/spell.wav")),
        Fetch::Pending
    ));
    // Promote one queued background mesh to urgent (simulating a blocking read).
    assert!(matches!(
        fetch("lit/chunk_13.obj", assets::LOCAL_PRIO_URGENT),
        Fetch::Pending
    ));

    let r0 = cache.next_request().unwrap();
    assert_eq!(r0.id, "sounds/spell.wav");
    assert_eq!(r0.priority, assets::LOCAL_PRIO_URGENT);

    let r1 = cache.next_request().unwrap();
    assert_eq!(r1.id, "lit/chunk_13.obj");
    assert_eq!(r1.priority, assets::LOCAL_PRIO_URGENT);

    let r2 = cache.next_request().unwrap();
    assert_eq!(r2.id, "textures/hud.png");
    assert_eq!(r2.priority, assets::LOCAL_PRIO_HIGH);

    let r3 = cache.next_request().unwrap();
    assert_eq!(r3.id, "characters/harry.obj");
    assert_eq!(r3.priority, assets::LOCAL_PRIO_NORMAL);

    // Fill up to LOW_PRIO_MAX_IN_FLIGHT (12) with background meshes.
    for _ in 4..media::LocalStreamCache::LOW_PRIO_MAX_IN_FLIGHT {
        let req = cache.next_request().unwrap();
        assert!(req.id.starts_with("lit/chunk_"));
        assert_eq!(req.priority, assets::LOCAL_PRIO_BACKGROUND);
    }
    // Further background meshes wait so reserved slots stay free for audio/UI.
    assert!(cache.next_request().is_none());

    // A newly requested sound dispatches immediately into a reserved slot!
    assert!(matches!(
        fetch("sounds/hit.wav", assets::LOCAL_PRIO_URGENT),
        Fetch::Pending
    ));
    let urgent = cache.next_request().unwrap();
    assert_eq!(urgent.id, "sounds/hit.wav");
    assert_eq!(urgent.priority, assets::LOCAL_PRIO_URGENT);
}

#[test]
fn persistent_cache_reuses_unchanged_and_retransfers_edited_files() {
    use rustudio_core::assets::{self, Fetch};

    let host_root = tempfile::tempdir().unwrap();
    let place_dir = host_root.path().canonicalize().unwrap();
    std::fs::create_dir_all(place_dir.join("meshes")).unwrap();
    std::fs::create_dir_all(place_dir.join("sounds")).unwrap();
    let mesh_v1 = b"v 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\n".to_vec();
    let mesh_v2 = b"v 0 0 0\nv 2 0 0\nv 0 2 0\nf 1 2 3\n".to_vec();
    let sound_v1 = b"RIFF0000WAVEfmt-persisted-sound".to_vec();
    std::fs::write(place_dir.join("meshes/castle.obj"), &mesh_v1).unwrap();
    std::fs::write(place_dir.join("sounds/theme.wav"), &sound_v1).unwrap();

    let cache_dir = tempfile::tempdir().unwrap();
    let server = media::LocalAssetServer::start(place_dir.clone(), ASSET_STREAM_FRAME_TAG);

    // Session 1: stream both files into persistent cache, then tear down completely.
    {
        let cache = media::LocalStreamCache::new_in(
            cache_dir.path().to_path_buf(),
            16 * 1024 * 1024,
            None,
        )
        .unwrap();
        let fetch = cache.activate();
        assert!(matches!(fetch("meshes/castle.obj", 3), Fetch::Pending));
        assert!(matches!(fetch("sounds/theme.wav", 0), Fetch::Pending));
        while let Some(req) = cache.next_request() {
            assert!(req.known_hash.is_none());
            assert!(server.enqueue(req.seq, req.id, req.known_hash, req.priority));
        }
        until(|| {
            while let Some(reply) = server.try_recv() {
                match reply {
                    media::StreamReply::Data(frame) => cache.receive_frame(&frame[1..]).unwrap(),
                    media::StreamReply::NotModified(seq) => cache.receive_not_modified(seq),
                    media::StreamReply::Missing(seq, r) => cache.receive_missing(seq, r),
                }
            }
            matches!(fetch("meshes/castle.obj", 3), Fetch::Ready(_))
                && matches!(fetch("sounds/theme.wav", 0), Fetch::Ready(_))
        });
        assert_eq!(cache.stats().fetched_files, 2);
        assert_eq!(cache.stats().cache_hits, 0);
        cache.deactivate();
    }

    // Edit castle.obj on host while leaving theme.wav untouched.
    std::fs::write(place_dir.join("meshes/castle.obj"), &mesh_v2).unwrap();

    // Session 2 (brand-new LocalStreamCache pointing at the same persistent dir):
    // - theme.wav validates with known_hash -> AssetNotModified (0 bytes transferred!)
    // - castle.obj detects hash mismatch -> transfers fresh v2 bytes!
    {
        let cache = media::LocalStreamCache::new_in(
            cache_dir.path().to_path_buf(),
            16 * 1024 * 1024,
            None,
        )
        .unwrap();
        let fetch = cache.activate();
        assert!(matches!(fetch("meshes/castle.obj", 3), Fetch::Pending));
        assert!(matches!(fetch("sounds/theme.wav", 0), Fetch::Pending));
        let mut saw_known_hashes = 0usize;
        while let Some(req) = cache.next_request() {
            assert!(req.known_hash.is_some());
            saw_known_hashes += 1;
            assert!(server.enqueue(req.seq, req.id, req.known_hash, req.priority));
        }
        assert_eq!(saw_known_hashes, 2);
        until(|| {
            while let Some(reply) = server.try_recv() {
                match reply {
                    media::StreamReply::Data(frame) => cache.receive_frame(&frame[1..]).unwrap(),
                    media::StreamReply::NotModified(seq) => cache.receive_not_modified(seq),
                    media::StreamReply::Missing(seq, r) => cache.receive_missing(seq, r),
                }
            }
            matches!(fetch("meshes/castle.obj", 3), Fetch::Ready(_))
                && matches!(fetch("sounds/theme.wav", 0), Fetch::Ready(_))
        });
        match fetch("sounds/theme.wav", 0) {
            Fetch::Ready(b) => assert_eq!(b.as_slice(), sound_v1.as_slice()),
            _ => panic!("expected cached sound"),
        }
        match fetch("meshes/castle.obj", 3) {
            Fetch::Ready(b) => assert_eq!(b.as_slice(), mesh_v2.as_slice()),
            _ => panic!("expected refreshed v2 mesh"),
        }
        let st = cache.stats();
        assert_eq!(st.cache_hits, 1);
        assert_eq!(st.bytes_saved, sound_v1.len() as u64);
        assert_eq!(st.fetched_files, 1);
        assert_eq!(st.fetched_bytes, mesh_v2.len() as u64);
    }
}

#[test]
fn persistent_cache_lru_evicts_oldest_blobs() {
    use std::time::{Duration, SystemTime};

    let tmp = tempfile::tempdir().unwrap();
    let blobs = tmp.path().join("blobs");
    std::fs::create_dir_all(&blobs).unwrap();

    let now = SystemTime::now();
    let write_with_age = |name: &str, size: usize, age_secs: u64| {
        let path = blobs.join(name);
        std::fs::write(&path, vec![0xAB; size]).unwrap();
        let f = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        f.set_modified(now - Duration::from_secs(age_secs)).unwrap();
    };
    write_with_age("oldest", 400, 300);
    write_with_age("middle", 400, 200);
    write_with_age("newest", 400, 10);

    // Total is 1200 bytes > 1000 cap; target is 900 -> only "oldest" should be evicted.
    media::prune_lru(&blobs, 1000);
    assert!(!blobs.join("oldest").exists());
    assert!(blobs.join("middle").exists());
    assert!(blobs.join("newest").exists());
}

/// Run the real host and phone state machines in separate network namespaces.
/// All multicast and firewall simulation stay inside the disposable test LAN.
#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires Linux user/network namespaces, iproute2 and nft"]
fn editor_dials_device_behind_firewall() {
    let Ok(role) = std::env::var("RUSTUDIO_TEST_LAN_ROLE") else {
        let status = std::process::Command::new("unshare")
            .args([
                "-Urn",
                "bash",
                "-euc",
                include_str!("firewall-test.sh"),
                "test",
            ])
            .arg(std::env::current_exe().unwrap())
            .env("RUSTUDIO_NO_AUDIO", "1")
            .env("PULSE_SERVER", "unix:/dev/null")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    };
    let ctx = egui::Context::default();
    let mut app = RustudioApp::new_in(&ctx, None, None, None, Harness::test_empty(), false);
    let ed = &mut *app.ed;
    let wait = |ed: &mut Editor, check: fn(&Editor) -> bool| {
        until(|| {
            ed.game.frame_no += 1;
            ed.tick_device_play(&ctx, 1. / 60.);
            assert!(
                ed.device_play.note.is_empty(),
                "{role} {}",
                ed.device_play.note
            );
            check(ed)
        })
    };
    if role == "host" {
        ed.start.visible = false;
        if let Some(place) = std::env::var_os("RUSTUDIO_TEST_DEVICE_PLACE") {
            ed.game.doc = rustudio_core::doc::Document::open(std::path::Path::new(&place)).unwrap();
        }
        assert!(ed.action_state("test_phone").0);
        ed.ui_action(&ctx, "test_phone");
        assert!(!ed.action_state("test_phone").0);
        wait(ed, |e| matches!(e.device_play.phase, Phase::Verify(_)));
        assert!(ed.device_play.reverse);
        for name in ["One", "Two"] {
            let ws = ed.game.doc.workspace().unwrap();
            ed.game
                .doc
                .insert(ws, InstanceBuilder::new("Folder").with_name(name));
            if name == "One" {
                ed.device_play.approve(&ed.game).unwrap();
            } else {
                ed.device_play.replay_on_device().unwrap();
            }
            wait(ed, |e| e.game.is_playing());
            wait(ed, |e| e.device_play.paired());
        }
    } else {
        ed.show_start_page();
        ed.device_play.browse(&ed.game);
        until(|| {
            let Some(pc) = ed
                .device_play
                .discovery
                .as_mut()
                .unwrap()
                .list()
                .unwrap()
                .pop()
            else {
                return false;
            };
            ed.device_play.connect(pc).unwrap();
            true
        });
        for name in ["One", "Two"] {
            wait(ed, |e| e.game.is_playing());
            assert!(!ed.start.visible && !ed.device_play.open);
            eprintln!(
                "Joined {} with {} bytes of verified media",
                ed.game.doc.title, ed.device_play.downloads.done
            );
            assert!(ed
                .game
                .doc
                .find_named(ed.game.doc.workspace().unwrap(), name)
                .is_some());
            ed.stop_play();
            assert!(ed.start.visible);
        }
    }
}
