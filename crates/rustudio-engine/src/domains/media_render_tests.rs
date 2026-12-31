//! The graph rendered to samples: what the AudioDeviceOutputs play.
use std::cell::RefCell;

use super::*;
use crate::runtime::{RunMode, Runtime, Side, World};

thread_local! {
    static HEARD: RefCell<Buf> = const { RefCell::new(Vec::new()) };
}

/// `render`'s sum for the speakers, before it goes to the device.
pub(super) fn hear(block: &Buf) {
    HEARD.with_borrow_mut(|h| {
        h.resize_with(block.len(), Vec::new);
        for (all, c) in h.iter_mut().zip(block) {
            all.extend_from_slice(c);
        }
    });
}

/// 800 frames a step.
const DT: f64 = 1.0 / 60.0;

const SETUP: &str = r#"
    function node(class, props, parent)
        local n = Instance.new(class)
        for k, v in props or {} do n[k] = v end
        n.Parent = parent or workspace
        return n
    end
    function wire(a, b, pin)
        local w = Instance.new("Wire")
        w.SourceInstance, w.TargetInstance = a, b
        if pin then w.TargetName = pin end
        w.Parent = b
        return w
    end
    function at(x, y, z)
        return node("Part", { Anchored = true, CFrame = CFrame.new(x, y, z) })
    end
"#;

fn session(mode: RunMode, side: Side, code: &str) -> Runtime {
    HEARD.take();
    let rt = Runtime::new().unwrap();
    let mut w = World::new(Document::new_place(), mode);
    w.side = side;
    rt.enter(w);
    rt.bind_globals().unwrap();
    run(&rt, SETUP);
    run(&rt, code);
    rt
}

fn client(code: &str) -> Runtime {
    session(RunMode::Play, Side::Client, code)
}

fn run(rt: &Runtime, code: &str) {
    rt.lua.load(code).set_name("=t").exec().unwrap();
}

/// What `frames` steps play.
pub(super) fn listen(rt: &Runtime, frames: usize) -> Buf {
    HEARD.take();
    for _ in 0..frames {
        rt.step(DT);
    }
    HEARD.take()
}

fn rms(c: &[f32]) -> f32 {
    (c.iter().map(|s| s * s).sum::<f32>() / c.len().max(1) as f32).sqrt()
}

/// PositionType of an emitter and a listener is kept and signals, each change
/// says in Output that it isn't enabled, and the parent's place still counts.
#[test]
fn position_type_is_kept_but_moves_nothing() {
    tests_store_tone("rbxassetid://9900014001", 5.0);
    let rt = client(
        r#"
        ear = node("AudioListener", {}, at(0, 0, 0))
        out = node("AudioDeviceOutput")
        wire(ear, out)
        em = node("AudioEmitter", {}, at(0, 0, -8))
        p = node("AudioPlayer", { Asset = "rbxassetid://9900014001", Looping = true })
        wire(p, em)
        p:Play()
        signals = 0
        for _, n in { em, ear } do
            n:GetPropertyChangedSignal("PositionType"):Connect(function() signals += 1 end)
        end
        "#,
    );
    let loud = |code: &str| {
        run(&rt, code);
        listen(&rt, 3);
        listen(&rt, 3).first().map_or(0.0, |c| rms(c))
    };
    let said = |class: &str| {
        let text = format!("{class}.PositionType is not enabled yet.");
        world(&rt.lua).unwrap().output.iter().filter(|(l, t)| *l == Level::Error && t.contains(&text)).count()
    };
    let before = loud("");
    let after = loud(
        r#"
        em.PositionInstance, ear.PositionInstance = at(0, 0, -80), at(0, 0, 80)
        em.PositionType = Enum.EmitterPositionType.Instance
        em.PositionType = Enum.EmitterPositionType.Instance
        ear.PositionType = Enum.ListenerPositionType.Instance
        "#,
    );
    assert!(before > 0.05 && (after / before - 1.0).abs() < 1e-3, "{before} {after}");
    assert_eq!((said("AudioEmitter"), said("AudioListener")), (1, 1), "once a change");
    run(&rt, "assert(em.PositionType == Enum.EmitterPositionType.Instance and signals == 2, signals)");
    assert_eq!(loud("em.PositionType = Enum.EmitterPositionType.Parent em.Parent = node('Folder')"), 0.0, "a Folder has no position");
    assert_eq!(said("AudioEmitter"), 2);
}

/// A sound shorter than DelayTime still gets every echo, and once the delay
/// line is empty the effect ends.
#[test]
fn echoes_of_a_short_sound_play_out() {
    tests_store_tone("rbxassetid://9900014002", 0.05);
    let rt = client(
        r#"
        out = node("AudioDeviceOutput")
        echo = node("AudioEcho", { DelayTime = 0.3, Feedback = 0.1 })
        p = node("AudioPlayer", { Asset = "rbxassetid://9900014002" })
        wire(p, echo)
        wire(echo, out)
        p:Play()
        "#,
    );
    // Until the first block, then 1.5 s from it.
    let mut heard = Vec::new();
    for _ in 0..100 {
        heard.extend(listen(&rt, 1).into_iter().next().unwrap_or_default());
    }
    let from = heard.iter().position(|s| s.abs() > 0.01).unwrap();
    let burst = |secs: f64| rms(&heard[from + (secs * 48000.0) as usize..][..2000]);
    let dry = burst(0.0);
    assert!(dry > 0.2);
    assert!(burst(0.15) < 1e-6, "a gap before the echo");
    assert!((burst(0.3) / dry - 1.0).abs() < 0.05, "the first echo at full level");
    assert!((burst(0.6) / dry - 0.1).abs() < 0.02, "the second fed back");
    // 0.1^6 of it is silence: nothing runs after 2.1 s.
    listen(&rt, 60);
    assert!(listen(&rt, 1).is_empty(), "the tail has ended");
    let m = media(&rt.lua).unwrap();
    assert!(m.carried[0].fx_tail.is_empty() && m.carried[0].fx.is_empty(), "an idle echo keeps no delay line");
}

/// AudioWindSynthesizer keeps its properties but makes no sound and says
/// nothing, which matches Studio's observed behaviour.
#[test]
fn a_wind_synthesizer_is_silent() {
    let rt = client(
        r#"
        workspace.GlobalWind = Vector3.new(40, 0, 0)
        out = node("AudioDeviceOutput")
        wind = node("AudioWindSynthesizer", { Enabled = true, Volume = 1, Profile = Enum.WindSoundProfile.Whistle })
        wind.PositionType, wind.PositionInstance = Enum.AudioPositionType.Instance, at(0, 50, 0)
        assert(wire(wind, out).Connected and wind.Profile == Enum.WindSoundProfile.Whistle)
        "#,
    );
    assert!(listen(&rt, 30).iter().all(|c| rms(c) == 0.0));
    assert!(world(&rt.lua).unwrap().output.is_empty());
}

/// Stop(atTime) ends the sound on that very frame of the block it falls in,
/// and IsPlaying turns false once the time has passed.
#[test]
fn stop_at_a_time_ends_on_its_frame() {
    tests_store_tone("rbxassetid://9900014003", 5.0);
    let rt = client("");
    // (the mixer's clock: this test's own, a frame of 800 at a time)
    run(
        &rt,
        r#"
        now = 100
        out = node("AudioDeviceOutput")
        p = node("AudioPlayer", { Asset = "rbxassetid://9900014003" })
        wire(p, out)
        "#,
    );
    let os: Table = rt.lua.globals().get("os").unwrap();
    let mine = rt.lua.create_table().unwrap();
    for pair in os.pairs::<Value, Value>() {
        let (k, v) = pair.unwrap();
        mine.raw_set(k, v).unwrap();
    }
    mine.raw_set("clock", rt.lua.load("return now").into_function().unwrap()).unwrap();
    rt.lua.globals().raw_set("os", mine).unwrap();
    let step = |frames: usize| -> Vec<f32> {
        let mut all = Vec::new();
        for _ in 0..frames {
            all.extend(listen(&rt, 1).into_iter().next().unwrap_or_else(|| vec![0.0; 800]));
            run(&rt, "now += 1 / 60");
        }
        all
    };
    step(3);
    run(&rt, "p:Play()");
    step(2);
    // 2,000 frames from the next one: the middle of the third block.
    run(&rt, "p:Stop(now - 4294967296 + 2000 / 48000)");
    let heard = step(3);
    assert!(rt.lua.load("return p.IsPlaying").eval::<bool>().unwrap(), "until its time has passed");
    let last = heard.iter().rposition(|s| s.abs() > 1e-6).unwrap() + 1;
    assert!((1998..=2000).contains(&last), "the last frame heard is {last}");
    step(1);
    let (on, at): (bool, f64) = rt.lua.load("return p.IsPlaying, p.TimePosition").eval().unwrap();
    assert!(!on && (at - (2.0 / 60.0 + 2000.0 / 48000.0)).abs() < 1e-4, "{on} {at}");
}

/// GetWaveformAsync waits for the asset it is asked about, and gives up on
/// one that can't load.
#[test]
fn a_waveform_waits_for_its_asset() {
    let rt = client(
        r#"
        got = {}
        local function ask(name, id)
            local p = node("AudioPlayer", { AutoLoad = false, Asset = id })
            task.spawn(function() got[name] = p:GetWaveformAsync(NumberRange.new(0, 1), 100) end)
        end
        ask("sound", "rbxasset://sounds/action_swim.mp3")
        ask("none", "rbxasset://sounds/there_is_no_such_sound.mp3")
        "#,
    );
    let len = |name: &str| rt.lua.load(format!("return got.{name} and #got.{name} or -1")).eval::<i32>().unwrap();
    assert_eq!(len("sound"), -1);
    for _ in 0..200 {
        rt.step(DT);
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    assert_eq!((len("sound"), len("none")), (100, 0));
}

/// A surround device gets the graph's own channels, a stereo one the fold.
#[test]
fn a_surround_device_plays_every_channel() {
    let rt = client(
        r#"
        out = node("AudioDeviceOutput")
        writer = node("AudioStreamWriter")
        mixer = node("AudioChannelMixer", { Layout = Enum.AudioChannelLayout.Surround_5_1 })
        wire(writer, mixer, "SurroundLeft")
        wire(mixer, out)
        b = buffer.create(256 * 4)
        for i = 0, 255 do buffer.writef32(b, i * 4, 0.5) end
        "#,
    );
    tests_set_streams(&rt.lua, true);
    let mut levels = |channels| {
        crate::audio::TEST_CHANNELS.set(channels);
        run(&rt, "writer:Write({ b })");
        let heard = listen(&rt, 1);
        crate::audio::TEST_CHANNELS.set(None);
        heard.iter().map(|c| c[100]).collect::<Vec<f32>>()
    };
    assert_eq!(levels(Some(6)), [0.0, 0.0, 0.0, 0.0, 0.5, 0.0]);
    assert_eq!(levels(None), [0.5, 0.0]);
}

/// In Edit mode a plugin's graph sounds, and the place's own audio doesn't,
/// not even when the plugin's wakes the graph up.
#[test]
fn edit_mode_plays_what_plugins_made() {
    use rbx_dom_weak::InstanceBuilder;
    tests_store_tone("rbxassetid://9900014004", 5.0);
    HEARD.take();
    let rt = Runtime::new().unwrap();
    let mut doc = Document::new_place();
    let ws = doc.workspace().unwrap();
    let mut add = |class: &str, props: Vec<(&str, Variant)>| {
        let b = props.into_iter().fold(InstanceBuilder::new(class), |b, (k, v)| b.with_property(k, v));
        doc.dom.insert(ws, b)
    };
    let asset = || Variant::String("rbxassetid://9900014004".into());
    let theirs = add("AudioPlayer", vec![("Asset", asset()), ("AutoPlay", Variant::Bool(true))]);
    let out = add("AudioDeviceOutput", vec![]);
    add("Wire", vec![("SourceInstance", Variant::Ref(theirs)), ("TargetInstance", Variant::Ref(out))]);
    let mut w = World::new(doc, RunMode::Edit);
    w.side = Side::Server;
    rt.enter(w);
    rt.bind_globals().unwrap();
    run(&rt, SETUP);
    let loud = |code: &str| {
        run(&rt, code);
        listen(&rt, 20);
        listen(&rt, 3).first().map_or(0.0, |c| rms(c))
    };
    assert_eq!(loud("assert(workspace.AudioPlayer.IsReady ~= nil)"), 0.0, "read by a plugin");
    let make = r#"
        mine = node("AudioPlayer", { Asset = "rbxassetid://9900014004", Name = "Mine" })
        speakers = node("AudioDeviceOutput")
        fader = node("AudioFader", { Volume = 0.5 })
        wire(mine, fader)
        wire(fader, speakers)
    "#;
    assert_eq!(loud(make), 0.0, "made, not played");
    let on = loud("mine:Play()");
    // (0.5 tone, 0.5 fader, mono to stereo)
    assert!((on - 0.5 * 0.5 * 0.5).abs() < 0.01, "only the plugin's: {on}");
    assert_eq!(loud("mine:Destroy() speakers:Destroy() fader:Destroy()"), 0.0);
}

/// A Clone of a playing AudioPlayer, alone or inside of something, is silent
/// until it is played.
#[test]
fn a_clone_of_a_playing_player_is_silent() {
    tests_store_tone("rbxassetid://9900014006", 5.0);
    let rt = client(
        r#"
        out = node("AudioDeviceOutput")
        box = node("Folder")
        p = node("AudioPlayer", { Asset = "rbxassetid://9900014006", Looping = true }, box)
        p:Play()
        "#,
    );
    listen(&rt, 2);
    run(&rt, "copies = { p:Clone(), box:Clone() } p:Stop() for _, c in copies do c.Parent = workspace end");
    run(&rt, "for _, c in { copies[1], copies[2].AudioPlayer } do assert(not c.IsPlaying) wire(c, out) end");
    assert_eq!(listen(&rt, 3).first().map_or(0.0, |c| rms(c)), 0.0);
}

/// A listener and an emitter 20 studs ahead of it, simulated, and `code`.
fn simulated(code: &str) -> Runtime {
    // (in the middle of the 2 to 6 kHz the walls were measured in)
    let tone = |i: usize| 0.5 * (std::f32::consts::TAU * 3300.0 * i as f32 / 48000.0).sin();
    pcm_store("rbxassetid://9900014005", Arc::new(Pcm { rate: 48000, chans: vec![(0..48000 * 5).map(tone).collect()] }));
    client(&format!(
        r#"
        local floor = workspace:FindFirstChild("Baseplate")
        if floor then floor:Destroy() end
        ss = game:GetService("SoundService")
        ss.AcousticSimulationEnabled = true
        ear = node("AudioListener", {{}}, at(0, 50, 0))
        out = node("AudioDeviceOutput")
        wire(ear, out)
        em = node("AudioEmitter", {{}}, at(0, 50, -20))
        p = node("AudioPlayer", {{ Asset = "rbxassetid://9900014005", Looping = true }})
        wire(p, em)
        function wall(size, material)
            local w = node("Part", {{ Anchored = true, Size = size, Position = Vector3.new(0, 50, -10) }})
            w.Material = material or Enum.Material.Plastic
            return w
        end
        {code}
        p:Play()
        "#
    ))
}

/// The two speakers' levels once the paths have settled.
fn settled(rt: &Runtime) -> [f32; 2] {
    listen(rt, 60);
    let heard = listen(rt, 3);
    [rms(&heard[0]), rms(&heard[1])]
}

#[test]
fn walls_muffle_a_simulated_emitter() {
    let open = settled(&simulated(""))[0];
    let level = |code: &str| settled(&simulated(code))[0] / open;
    let big = "Vector3.new(400, 400, 1)";
    // Every switch that turns it off, and a wall sound doesn't meet.
    for off in [
        "w.AudioCanCollide = false",
        "ss.AcousticSimulationEnabled = false",
        "em.AcousticSimulationEnabled = false",
        "ear.SimulationFidelity = Enum.AudioSimulationFidelity.None",
    ] {
        let heard = level(&format!("w = wall({big}, Enum.Material.Concrete) {off}"));
        assert!((heard - 1.0).abs() < 1e-3, "{off}: {heard}");
    }
    // The switches of its parts change nothing.
    let plain = level(&format!("wall({big}, Enum.Material.Concrete)"));
    let switched = level(&format!(
        r#"wall({big}, Enum.Material.Concrete)
        for _, k in {{ "OcclusionEnabled", "DiffractionEnabled", "ReverbEnabled" }} do
            ss[k], ear[k], em[k] = false, Enum.SimulationMode.Disabled, Enum.SimulationMode.Disabled
        end"#
    ));
    assert!(plain < 0.45 && (switched / plain - 1.0).abs() < 1e-3, "{plain} {switched}");
    // CanQuery and CanCollide are other matters.
    let ghost = level(&format!("w = wall({big}, Enum.Material.Concrete) w.CanCollide = false w.CanQuery = false w.CanTouch = false"));
    assert!(ghost < 0.45, "{ghost}");
}

/// What walls take off at 2 to 6 kHz, in dB, as measured in Studio 0.751.
#[test]
fn walls_take_what_studio_measured() {
    let in_db = |x: f32| 20.0 * x.log10();
    let level = |code: &str| {
        let [l, r] = settled(&simulated(code));
        ((l * l + r * r).sqrt(), in_db(r / l))
    };
    let open = level("").0;
    let concrete = |size: &str, x: f32, z: f32| format!("wall(Vector3.new({size}), Enum.Material.Concrete).Position = Vector3.new({x}, 50, {z}) ");
    let cases = [
        ("a wall", concrete("400, 400, 1", 0.0, -10.0), 14.2),
        ("a thick wall", concrete("400, 400, 4", 0.0, -10.0), 34.2),
        ("two walls", concrete("400, 400, 1", 0.0, -13.0) + &concrete("400, 400, 1", 0.0, -7.0), 24.4),
        ("around a small wall", concrete("30, 16, 2", 0.0, -10.0), 2.8),
    ];
    for (name, code, want) in cases {
        let loss = -in_db(level(&code).0 / open);
        assert!((loss - want).abs() < 1.5, "{name}: {loss} dB, Studio {want}");
    }
    // Its right edge a stud from the straight line: heard from there, 2.8 dB
    // louder on the right.
    let (near, right) = level(&concrete("30, 16, 2", -14.0, -10.0));
    let loss = -in_db(near / open);
    assert!((loss - 0.5).abs() < 1.0 && (right - 2.8).abs() < 1.6, "{loss} dB, right {right} dB louder");
}

#[test]
fn sound_comes_around_an_edge() {
    // A wall from far left to 2 studs right of the straight line.
    let half = "local w = wall(Vector3.new(400, 400, 1), Enum.Material.Concrete) w.Position = Vector3.new(-198, 50, -10)";
    let bent = settled(&simulated(half));
    let blocked = settled(&simulated("wall(Vector3.new(400, 400, 1), Enum.Material.Concrete)"));
    assert!(bent[0] + bent[1] > 1.3 * (blocked[0] + blocked[1]), "{bent:?} {blocked:?}");
    assert!(bent[1] > bent[0] * 1.05, "from the open side: {bent:?}");
    assert!((blocked[1] / blocked[0] - 1.0).abs() < 0.02, "straight through: {blocked:?}");
}

/// How loud steady noise is heard (dB), and how fast it falls once it stopped
/// (dB a second).
fn rings(code: &str) -> (f32, f32) {
    let mut seed = 1u32;
    let noise = |_| {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        (seed >> 8) as f32 / (1u32 << 23) as f32 * 0.3 - 0.3
    };
    let chans = vec![(0..48000 * 5).map(noise).collect()];
    let rt = simulated(code);
    pcm_store("rbxassetid://9900014007", Arc::new(Pcm { rate: 48000, chans }));
    run(&rt, r#"p.Asset = "rbxassetid://9900014007" p:Play()"#);
    listen(&rt, 120);
    let level = |frames: usize| listen(&rt, frames).first().map_or(-200.0, |c| 20.0 * rms(c).max(1e-10).log10());
    let loud = level(60);
    run(&rt, "p:Stop()");
    listen(&rt, 6);
    let first = level(6);
    listen(&rt, 6);
    (loud, (first - level(6)) / 0.2)
}

/// Rooms of 40 x 24 x 40 studs, heard from 10 studs, against Studio 0.751: how
/// much louder than the open air, and seconds to fall 60 dB. Of a wall only its
/// material counts, and only with CanCollide on.
#[test]
fn rooms_ring_as_measured() {
    const NEAR: &str = "em.Parent.Position = Vector3.new(0, 50, -10)";
    let room = |material: &str, more: &str| {
        format!(
            r#"{NEAR}
            local size = Vector3.new(48, 32, 48)
            for _, side in {{ Vector3.xAxis, Vector3.yAxis, Vector3.zAxis }} do
                for _, sign in {{ -1, 1 }} do
                    local w = node("Part", {{ Anchored = true, Material = Enum.Material.{material},
                        Size = size - side * (size:Dot(side) - 4),
                        Position = Vector3.new(0, 50, -5) + side * sign * (size:Dot(side) / 2 - 2) }})
                    {more}
                end
            end"#
        )
    };
    let air = rings(NEAR).0;
    let custom = "w.CustomPhysicalProperties = PhysicalProperties.new(1, 0.3, 0.5)";
    for (material, more, louder, seconds) in [("Concrete", custom, 1.2, 2.6), ("Wood", "", 0.9, 0.8)] {
        let (loud, falls) = rings(&room(material, more));
        assert!((loud - air - louder).abs() < 0.6, "{material}: {} dB louder", loud - air);
        assert!((60.0 / falls / seconds - 1.0).abs() < 0.3, "{material}: {} s", 60.0 / falls);
    }
    let ghost = rings(&room("Concrete", "w.CanCollide = false")).0;
    assert!((ghost - air).abs() < 0.1, "no room: {}", ghost - air);
}

/// Every listener's paths are traced and kept fresh, also when there are more
/// rooms than a frame's rays can look at.
#[test]
fn many_listeners_are_all_traced() {
    let rt = simulated("wall(Vector3.new(40, 40, 1)) for i = 1, 5 do ear:Clone().Parent = at(i * 4, 50, 0) end");
    for _ in 0..60 {
        rt.step(DT);
        let cast = ext::SOUND_RAYS.replace(0);
        assert!(cast <= rustudio_core::mech::ACOUSTIC_RAYS_PER_FRAME, "{cast}");
    }
    let now = world(&rt.lua).unwrap().time;
    let ages = media(&rt.lua).unwrap().acoustics.ages(now);
    assert_eq!(ages.len(), 6);
    assert!(ages.iter().all(|a| *a < 0.5), "{ages:?}");
}

/// AudioCompressor's level is the mean square added up over the channels, so
/// a tone in stereo is 3 dB more to it (levels measured in Studio 0.751).
#[test]
fn a_compressor_follows_the_power_of_all_channels() {
    let top = 10f32.powf(-30.0 / 20.0) * std::f32::consts::SQRT_2;
    let tone: Vec<f32> = (0..48000 * 5).map(|i| top * (std::f32::consts::TAU * 440.0 * i as f32 / 48000.0).sin()).collect();
    let level = |chans: Vec<Vec<f32>>| {
        pcm_store("rbxassetid://9900014008", Arc::new(Pcm { rate: 48000, chans }));
        let rt = client(
            r#"
            fx = node("AudioCompressor", { Threshold = -40, Ratio = 4 })
            an = node("AudioAnalyzer")
            p = node("AudioPlayer", { Asset = "rbxassetid://9900014008", Looping = true })
            wire(p, fx)
            wire(fx, an)
            p:Play()
            "#,
        );
        listen(&rt, 90);
        20.0 * rt.lua.load("return an.RmsLevel").eval::<f32>().unwrap().log10()
    };
    for (n, want) in [(1, -40.5), (2, -39.7)] {
        let got = level(vec![tone.clone(); n]);
        assert!((got - want).abs() < 0.3, "{n} channels: {got} dB, Studio {want}");
    }
}

/// How AudioCompressor takes hold and lets go: a Sidechain at -30 dB over
/// Threshold -40, Ratio 10, Attack 0.5, Release 1 (measured in Studio 0.751).
#[test]
fn a_compressor_moves_as_measured() {
    struct Of;
    impl dsp::Params for Of {
        fn f(&self, k: &str) -> f32 {
            match k {
                "Threshold" => -40.0,
                "Ratio" => 10.0,
                "Attack" => 0.5,
                "Release" => 1.0,
                _ => 0.0,
            }
        }
        fn b(&self, _: &str) -> bool {
            false
        }
        fn range(&self, _: &str) -> (f32, f32) {
            (0.0, 0.0)
        }
        fn e(&self, _: &str) -> u32 {
            0
        }
    }
    let top = 10f32.powf(-30.0 / 20.0) * std::f32::consts::SQRT_2;
    let mut fx = dsp::Fx::new("AudioCompressor").unwrap();
    // How much quieter each 0.1 s is.
    let mut lost = |side: f32| {
        let tone = (0..4800).map(|i| side * top * (std::f32::consts::TAU * 440.0 * i as f32 / 48000.0).sin()).collect();
        let mut x: Buf = vec![vec![1.0; 4800]; 2];
        fx.process(&Of, &mut x, Some(&vec![tone]));
        -20.0 * rms(&x[0]).log10()
    };
    let on: Vec<f32> = (0..16).map(|_| lost(1.0)).collect();
    let off: Vec<f32> = (0..12).map(|_| lost(0.0)).collect();
    for (got, want) in [(on[1], 1.7), (on[2], 5.4), (on[4], 7.9), (on[9], 9.7), (off[3], 9.0), (off[7], 6.0), (off[11], 2.5)] {
        assert!((got - want).abs() < 1.0, "{got} dB, Studio {want}: {on:?} {off:?}");
    }
}

/// AudioStreamWriter's Space and Write and AudioStreamReader's Read and Peek
/// are refused until Roblox switches them on, whatever the arguments; the rest
/// of both works either way.
#[test]
fn stream_writers_and_readers_wait_for_their_flag() {
    let rt = client(
        r#"
        writer = node("AudioStreamWriter", { WindowSize = Enum.AudioWindowSize.Small })
        reader = node("AudioStreamReader", { WindowSize = Enum.AudioWindowSize.Small })
        fader = node("AudioFader")
        assert(wire(writer, fader).Connected and writer:GetOutputPins()[1] == "Output")
        assert(#writer:GetConnectedWires("Output") == 1 and writer.WindowSize == Enum.AudioWindowSize.Small)
        assert(wire(writer, reader).Connected and reader:GetInputPins()[1] == "Input")
        assert(#reader:GetConnectedWires("Input") == 1 and reader.WindowSize == Enum.AudioWindowSize.Small)
        assert(reader.SampleRate == 48000)
        b = buffer.create(400)
        buffer.writef32(b, 0, 0.5)
        function refused(method, node, ...)
            local ok, why = pcall(method, node, ...)
            return not ok and why == node.ClassName .. " is not enabled"
        end
        "#,
    );
    let off = r#"
        assert(refused(writer.Space, writer) and refused(writer.Write, writer, { b }) and refused(writer.Write, writer))
        for _, method in { reader.Read, reader.Peek } do
            assert(refused(method, reader, { b }) and refused(method, reader, { b, b }) and refused(method, reader))
        end
    "#;
    run(&rt, off);
    tests_set_streams(&rt.lua, true);
    run(&rt, "assert(writer:Space() == 256 and writer:Write({ b }) == 100 and writer:Space() == 156)");
    listen(&rt, 3);
    run(
        &rt,
        r#"
        local got = buffer.create(400)
        assert(reader:Peek({ got }) == 100 and buffer.readf32(got, 0) == 0.5)
        assert(reader:Read({ got }) == 100 and reader:Read({ got }) == 0)
        "#,
    );
    tests_set_streams(&rt.lua, false);
    run(&rt, off);
}

/// Limits, defaults and errors as in Studio 0.751.
#[test]
fn numbers_and_errors_are_studios() {
    let rt = client(
        r#"
        local f = node("AudioFader", { Volume = 12 })
        assert(f.Volume == 10)
        f.Volume = 0/0
        assert(f.Volume == 10)
        local p = node("AudioPlayer", { Volume = 2 })
        p.Volume = 0/0
        assert(p.Volume == 2)
        assert(Instance.new("AudioRecorder").Layout == Enum.AudioChannelLayout.Stereo)
        assert(Instance.new("AudioStreamWriter").WindowSize == Enum.AudioWindowSize.Medium)
        local early = Instance.new("Wire")
        early.SourceInstance, early.TargetInstance = node("AudioDeviceOutput", { Name = "Early" }), f
        early.Parent = workspace
        assert(not early.Connected)
        local late = node("Wire")
        late.TargetInstance, late.SourceInstance = f, node("AudioDeviceOutput", { Name = "Late" })
        task.spawn(function()
            local lone = Instance.new("AudioPlayer")
            print(pcall(lone.GetWaveformAsync, lone, NumberRange.new(0, 1), 8))
        end)
        node("AudioPlayer", { Asset = "rbxasset://sounds/there_is_no_such_sound.mp3" })
        "#,
    );
    listen(&rt, 20);
    let w = world(&rt.lua).unwrap();
    let said = |text: &str| w.output.iter().filter(|(_, l)| l.contains(text)).count();
    assert_eq!(said("\"Early\""), 0, "{:?}", w.output);
    assert_eq!(said("Invalid Wire Connection: \"Late\" has no output pins."), 1, "{:?}", w.output);
    assert_eq!(said("GetWaveformAsync cannot be called on AudioPlayers that are not in a DataModel"), 1, "{:?}", w.output);
    let missing = "there_is_no_such_sound.mp3: Temp read failed.";
    assert!(w.output.iter().any(|(l, t)| *l == Level::Error && t.contains(missing)), "{:?}", w.output);
}

/// However many emitters are simulated, a frame casts only its share of
/// rays, and none when the simulation is off.
#[test]
fn simulated_emitters_share_the_frames_rays() {
    let rt = simulated("wall(Vector3.new(40, 40, 1)) for i = 1, 60 do em:Clone().Parent = at(i, 50, -20) end");
    for _ in 0..80 {
        rt.step(DT);
        let cast = ext::SOUND_RAYS.replace(0);
        assert!((1..=rustudio_core::mech::ACOUSTIC_RAYS_PER_FRAME).contains(&cast), "{cast}");
    }
    assert!(media(&rt.lua).unwrap().acoustics.is_all_traced(), "each got its turn");
    run(&rt, "ss.AcousticSimulationEnabled = false");
    rt.step(DT);
    ext::SOUND_RAYS.set(0);
    rt.step(DT);
    assert_eq!(ext::SOUND_RAYS.get(), 0);
}

/// A place without AcousticSimulationEnabled saved has it off (existing places
/// stay as before), and SoundService:GetAudioInstances returns live Audio*
/// instances for CoreScripts.
#[test]
fn new_place_acoustics_are_off_and_get_audio_instances_lists_audio() {
    let rt = client(
        r#"
        local ss = game:GetService("SoundService")
        assert(ss.AcousticSimulationEnabled == false, "off by default")
        em = node("AudioEmitter", {}, at(0, 50, -20))
        ear = node("AudioListener", {}, at(0, 50, 0))
        out = node("AudioDeviceOutput")
        wire(ear, out)
        "#,
    );
    ext::SOUND_RAYS.set(0);
    rt.step(DT);
    assert_eq!(ext::SOUND_RAYS.replace(0), 0, "no acoustic rays by default");
    // Game scripts cannot call GetAudioInstances (RobloxScriptSecurity); CoreScripts can.
    let denied: bool = rt.lua.load("return pcall(function() return game:GetService('SoundService'):GetAudioInstances() end)").eval().unwrap();
    assert!(!denied, "RobloxScriptSecurity must deny game scripts");
    let count: usize = crate::runtime::security::with_main_identity(&rt.lua, crate::runtime::security::CORE, || {
        rt.lua.load("return #game:GetService('SoundService'):GetAudioInstances()").eval()
    })
    .unwrap();
    assert_eq!(count, 3, "AudioEmitter, AudioListener, AudioDeviceOutput");
}
