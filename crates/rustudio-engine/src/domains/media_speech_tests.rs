use super::*;
use crate::speech::tests::{Signed, spoken};
use rustudio_account::mock::{Handler, MockReply, MockServer};
use rustudio_core::speech::{Answer, Place};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

/// A session of a client alone, running `code`.
struct Game(Runtime);

impl Game {
    fn new(code: &str) -> Game {
        let rt = Runtime::new().unwrap();
        let mut w = World::new(Document::new_place(), RunMode::Run);
        w.side = Side::Client;
        rt.enter(w);
        rt.bind_globals().unwrap();
        crate::runtime::domains::media::tests_set_streams(&rt.lua, true);
        rt.lua.load(code).set_name("=t").exec().unwrap();
        Game(rt)
    }

    /// Steps until Output has the line `done`.
    fn until_done(self) -> Vec<String> {
        let end = Instant::now() + Duration::from_secs(10);
        while Instant::now() < end && !self.said("done") {
            self.0.step(1.0 / 60.0);
            std::thread::sleep(Duration::from_millis(1));
        }
        self.lines()
    }

    fn said(&self, line: &str) -> bool {
        world(&self.0.lua).unwrap().output.iter().any(|(_, l)| l.contains(line))
    }

    fn lines(self) -> Vec<String> {
        self.0.leave().output.into_iter().map(|(_, l)| l.split("  —").next().unwrap_or("").to_string()).collect()
    }

    fn eval(&self, code: &str) -> String {
        self.0.lua.load(code).eval::<mlua::Value>().unwrap().to_string().unwrap()
    }
}

fn server(f: impl Fn(&rustudio_account::mock::MockRequest) -> MockReply + Send + Sync + 'static) -> MockServer {
    MockServer::start(Arc::new(f) as Handler).unwrap()
}

/// `tts` wired to an AudioAnalyzer, `an`.
const VOICE: &str = r#"
    tts = Instance.new("AudioTextToSpeech", workspace)
    an = Instance.new("AudioAnalyzer", workspace)
    local w = Instance.new("Wire")
    w.SourceInstance, w.TargetInstance, w.Parent = tts, an, workspace
    tts.Text = "Hello"
"#;

fn voice(code: &str) -> String {
    format!("{VOICE}\ntask.spawn(function() {code} print('done') end)")
}

#[test]
fn play_loads_the_speech_and_the_graph_carries_it() {
    let server = server(|_| spoken());
    let _signed = Signed::at(Some(&server));
    let out = Game::new(&voice(
        r#"
        local ended, looped = 0, 0
        tts.Ended:Connect(function() ended += 1 end)
        tts.Looped:Connect(function() looped += 1 end)
        tts.Volume = 0.5
        tts:Play()
        print("asked", tts.IsPlaying, tts.IsLoaded, tts.TimeLength)
        while not tts.IsLoaded do task.wait() end
        for _ = 1, 5 do task.wait() end
        print("heard", an.PeakLevel, tts.TimeLength, tts.TimePosition > 0)
        print("wave", #tts:GetWaveformAsync(NumberRange.new(0, 0.5), 16))
        tts:Pause()
        local at = tts.TimePosition
        task.wait() task.wait()
        print("paused", tts.IsPlaying, tts.TimePosition == at, an.PeakLevel)
        tts:Play()
        tts.Ended:Wait() task.wait()
        print("ended", ended, tts.IsPlaying, tts.TimePosition)
        tts.Looping = true
        tts:Play()
        tts.Looped:Wait() task.wait()
        print("looped", looped, tts.IsPlaying)
        tts:Unload()
        print("unloaded", tts.IsLoaded, tts.TimeLength)
        print("again", tts:LoadAsync(), tts.IsLoaded)
        "#,
    ))
    .until_done();
    for line in [
        "asked true false 0",
        "heard 0.25 0.5 true",
        "wave 16",
        "paused false true 0",
        "ended 1 false 0",
        "looped 1 true",
        "unloaded false 0",
        "again Enum.AssetFetchStatus.Success true",
        "done",
    ] {
        assert!(out.iter().any(|l| l == line), "{line}: {out:?}");
    }
    assert_eq!(server.requests().len(), 1, "one text is asked for once");
}

#[test]
fn a_failure_is_told_and_not_repeated() {
    let server = server(|_| MockReply::json(200, r#"{"errorCode":"FilteredText"}"#));
    let _signed = Signed::at(Some(&server));
    let out = Game::new(&voice(
        r#"print(tts:LoadAsync()) tts:Play() for _ = 1, 20 do task.wait() end print(tts:LoadAsync(), tts.IsLoaded)"#,
    ))
    .until_done();
    assert!(out.iter().any(|l| l == "Failed to load text to speech: the text filter refused it: error FilteredText"), "{out:?}");
    assert!(out.iter().any(|l| l == "Enum.AssetFetchStatus.Failure false"), "{out:?}");
    assert_eq!(server.requests().len(), 1);
}

#[test]
fn signed_out_sends_nothing() {
    let _signed = Signed::at(None);
    let out = Game::new(&voice("print(tts:LoadAsync()) tts:Play() print(tts.IsPlaying)")).until_done();
    assert!(out.iter().any(|l| l == "Enum.AssetFetchStatus.Failure"), "{out:?}");
    assert!(out.iter().any(|l| l.contains("sign in to Roblox")), "{out:?}");
    assert!(out.iter().any(|l| l == "true"), "{out:?}");
}

#[test]
fn after_a_429_requests_pause() {
    let server = server(|_| MockReply::json(429, "{}").with_header("retry-after", "20"));
    let _signed = Signed::at(Some(&server));
    let out = Game::new(&voice(
        r#"for i = 1, 10 do tts.Text = "line " .. i print(tts:LoadAsync()) end"#,
    ))
    .until_done();
    assert_eq!(out.iter().filter(|l| *l == "Enum.AssetFetchStatus.Failure").count(), 10, "{out:?}");
    assert!(out.iter().any(|l| l.contains("paused for 20 s")), "{out:?}");
    assert_eq!(server.requests().len(), 1);
}

#[test]
fn a_new_one_has_roblox_defaults() {
    let out = Game::new("local t = Instance.new('AudioTextToSpeech') print(t.Volume, t.PlaybackSpeed, t.Speed, t.Pitch, t.AutoLocalize, t.Looping, `[{t.VoiceId}]`)").lines();
    assert_eq!(out, ["1 1 1 0 true false []"]);
}

/// The text of a request.
fn text(r: &rustudio_account::mock::MockRequest) -> String {
    serde_json::from_slice::<serde_json::Value>(&r.body).unwrap()["text"].as_str().unwrap_or_default().to_string()
}

#[test]
fn text_changed_during_a_load_wins() {
    let server = server(|r| {
        std::thread::sleep(Duration::from_millis(if text(r) == "Hello" { 200 } else { 20 }));
        if text(r) == "Hello" { MockReply::json(200, r#"{"errorCode":"TooLong"}"#) } else { spoken() }
    });
    let _signed = Signed::at(Some(&server));
    let out = Game::new(&voice(
        r#"
        local first
        task.spawn(function() first = tts:LoadAsync() end)
        tts:Play()
        tts.Text = "Bye"
        while not tts.IsLoaded do task.wait() end
        while not first do task.wait() end
        local t = os.clock()
        while os.clock() - t < 0.4 do task.wait() end
        print("bye", first, tts.TimeLength)
        "#,
    ))
    .until_done();
    assert!(out.iter().any(|l| l == "bye Enum.AssetFetchStatus.Failure 0.5"), "{out:?}");
    assert!(!out.iter().any(|l| l.contains("Failed to load")), "the old text's answer was heard: {out:?}");
    assert_eq!(server.requests().len(), 2);
}

#[test]
fn unload_during_a_load_leaves_it_unloaded() {
    let server = server(|_| {
        std::thread::sleep(Duration::from_millis(50));
        spoken()
    });
    let _signed = Signed::at(Some(&server));
    let out = Game::new(&voice(
        r#"
        local status
        task.spawn(function() status = tts:LoadAsync() end)
        tts:Play()
        tts:Unload()
        local t = os.clock()
        while os.clock() - t < 0.3 do task.wait() end
        print("unloaded", status, tts.IsLoaded, an.PeakLevel)
        "#,
    ))
    .until_done();
    assert!(out.iter().any(|l| l == "unloaded Enum.AssetFetchStatus.Failure false 0"), "{out:?}");
    assert_eq!(server.requests().len(), 1);
}

// --------------------------------------------------------- speech to text

/// An AudioSpeechToText, `stt`, that hears `say(seconds)`: a voice-like
/// tone, then silence that ends the recording.
const EAR: &str = r#"
    stt = Instance.new("AudioSpeechToText", workspace)
    local wr = Instance.new("AudioStreamWriter", workspace)
    local w = Instance.new("Wire")
    w.SourceInstance, w.TargetInstance, w.Parent = wr, stt, workspace
    stt.Enabled = true
    local b, t = buffer.create(800 * 4), 0
    local function put(level)
        for i = 0, 799 do
            t += 1
            buffer.writef32(b, i * 4, level * math.sin(t / 48000 * 2 * math.pi * 200))
        end
        wr:Write({ b })
        task.wait()
    end
    function say(seconds)
        for _ = 1, seconds * 60 do put(0.3) end
        local heard = stt.VoiceDetected
        for _ = 1, 90 do put(0) end
        return heard, stt.VoiceDetected
    end
"#;

fn ear(code: &str) -> String {
    format!("{EAR}\ntask.spawn(function() {code} print('done') end)")
}

fn unsaved() -> Place {
    Place { key: None, name: "Castle".into() }
}

#[test]
fn nothing_is_heard_or_sent_before_the_person_allows_it() {
    let server = server(|_| MockReply::json(200, r#"{"text":"secret"}"#));
    let _signed = Signed::at(Some(&server));
    gate::set_place(unsaved());
    let game = Game::new(&ear("print('heard', say(1))"));
    let end = Instant::now() + Duration::from_secs(10);
    while Instant::now() < end && !game.said("done") {
        game.0.step(1.0 / 60.0);
    }
    assert_eq!(gate::question(), Some(unsaved()));
    assert!(game.said("heard false false"));
    gate::answer(&unsaved(), Answer::Never);
    for _ in 0..30 {
        game.0.step(1.0 / 60.0);
    }
    assert_eq!(gate::question(), None);
    assert_eq!(game.eval("return stt.Text"), "");
    let out = game.lines();
    assert_eq!(out.iter().filter(|l| l.contains("you did not allow it")).count(), 1, "{out:?}");
    std::thread::sleep(Duration::from_millis(50));
    assert!(server.requests().is_empty());
}

#[test]
fn recordings_are_sent_in_order_and_their_texts_joined() {
    let n = AtomicUsize::new(0);
    let server = server(move |_| {
        let first = n.fetch_add(1, Ordering::SeqCst) == 0;
        std::thread::sleep(Duration::from_millis(if first { 300 } else { 0 }));
        MockReply::json(200, if first { r#"{"text":"open "}"# } else { r#"{"text":"sesame"}"# })
    });
    let _signed = Signed::at(Some(&server));
    gate::set_place(unsaved());
    gate::answer(&unsaved(), Answer::Allow);
    let out = Game::new(&ear(
        r#"
        print("first", say(1))
        print("second", say(0.6))
        while not stt.Text:find("sesame") do task.wait() end
        print("text", stt.Text)
        "#,
    ))
    .until_done();
    for line in ["first true false", "second true false", "text open sesame", "done"] {
        assert!(out.iter().any(|l| l == line), "{line}: {out:?}");
    }
    let sent = server.requests();
    assert_eq!(sent.len(), 2);
    use base64::Engine;
    let body: serde_json::Value = serde_json::from_slice(&sent[0].body).unwrap();
    let file = base64::engine::general_purpose::STANDARD.decode(body["audio"].as_str().unwrap()).unwrap();
    let seconds = crate::opus::from_ogg(&file).unwrap()[0].len() as f32 / 48_000.0;
    // the second of speech and what is kept around it, not the long silence
    assert!((1.0..1.8).contains(&seconds), "{seconds} s sent");
}

#[test]
fn a_refusal_reads_as_in_studio() {
    let server = server(|_| MockReply::json(200, r#"{"errorCode":2}"#));
    let _signed = Signed::at(Some(&server));
    gate::set_place(unsaved());
    gate::answer(&unsaved(), Answer::Allow);
    let game = Game::new(&ear("say(1)"));
    let end = Instant::now() + Duration::from_secs(10);
    while Instant::now() < end && !game.said("SpeechToText") {
        game.0.step(1.0 / 60.0);
        std::thread::sleep(Duration::from_millis(1));
    }
    let out = game.lines();
    assert!(out.iter().any(|l| l == "SpeechToText : request failed InvalidUser"), "{out:?}");
}

#[test]
fn a_long_speech_is_cut_and_short_noises_are_dropped() {
    let mut ear = Ear::default();
    let mut out = VecDeque::new();
    let tone = |s: f32| (0..(s * 48_000.0) as usize).map(|i| 0.3 * (i as f32 * 0.026).sin()).collect::<Vec<_>>();
    let silence = vec![0.0; 96_000];
    ear.hear(&tone(0.2), &mut out);
    ear.hear(&silence, &mut out);
    assert!(out.is_empty(), "a click");
    let hiss: Vec<f32> = (0..96_000).map(|i| if i % 2 == 0 { 0.2 } else { -0.2 }).collect();
    ear.hear(&hiss, &mut out);
    assert!(!ear.recording(), "a hiss");
    ear.hear(&silence, &mut out);
    ear.hear(&tone(12.0), &mut out);
    ear.hear(&silence, &mut out);
    assert_eq!(out.len(), 2);
    assert_eq!(out[0].len(), (mech::TRANSCRIBE_MAX_CLIP_S * 48_000.0) as usize);
    assert!(!ear.recording());
}

#[test]
fn text_keeps_its_last_characters() {
    assert_eq!(joined("", "hi"), "hi");
    assert_eq!(joined("hi", "there"), "hi there");
    let long = joined(&"é".repeat(mech::TRANSCRIBE_TEXT_MAX_CHARS), "end");
    assert_eq!(long.chars().count(), mech::TRANSCRIBE_TEXT_MAX_CHARS);
    assert!(long.ends_with("é end"));
}

/// Microphone -> AudioDeviceInput -> AudioSpeechToText needs both permissions,
/// never asks both at once, and opens/sends nothing when either is refused.
#[test]
fn microphone_to_speech_to_text_needs_both_permissions() {
    use crate::microphone::{Device, Microphone, Ring};
    use rbx_dom_weak::InstanceBuilder;
    use rustudio_core::rustudio_settings::Permission;
    use std::sync::Mutex;
    use std::sync::atomic::AtomicBool;

    let server = server(|_| MockReply::json(200, r#"{"text":"hello from mic"}"#));
    let _signed = Signed::at(Some(&server));

    let make = |perm: Permission| {
        let opens = Arc::new(AtomicUsize::new(0));
        let speaking = Arc::new(AtomicBool::new(false));
        let permission = Arc::new(Mutex::new(perm));
        let (o, sp, p) = (Arc::clone(&opens), Arc::clone(&speaking), Arc::clone(&permission));
        let mic = Microphone::new(
            move |ring: Arc<Ring>| {
                o.fetch_add(1, Ordering::SeqCst);
                let sp = Arc::clone(&sp);
                let (start, mut made) = (Instant::now(), 0usize);
                Ok(Device {
                    rate: 48_000,
                    is_lost: Box::new(move || {
                        let due = (start.elapsed().as_secs_f64() * 48_000.0) as usize;
                        let talk = sp.load(Ordering::Relaxed);
                        ring.push((made..due).map(|i| {
                            if talk {
                                0.3 * (i as f32 / 48_000.0 * std::f32::consts::TAU * 200.0).sin()
                            } else {
                                0.0
                            }
                        }));
                        made = due;
                        false
                    }),
                    stream: Box::new(()),
                })
            },
            move || *p.lock().unwrap(),
        );
        mic.arm();

        let rt = Runtime::new().unwrap();
        let mut d = Document::new_place();
        d.ensure_services();
        let players = d.find_child(d.dom.root_ref(), "Players").unwrap();
        let me = d.dom.insert(players, InstanceBuilder::new("Player").with_name("Me").with_property("UserId", 7i64));
        d.dom.get_by_ref_mut(players).unwrap().properties.insert(ustr("LocalPlayer"), Variant::Ref(me));
        let mut w = World::new(d, RunMode::Play);
        w.side = Side::Client;
        rt.enter(w);
        rt.bind_globals().unwrap();
        crate::runtime::domains::media::voice::use_microphone(&rt.lua, &mic);
        rt.lua
            .load(
                r#"
                local me = game:GetService("Players").LocalPlayer
                local input = Instance.new("AudioDeviceInput")
                input.Player = me
                input.Parent = me
                stt = Instance.new("AudioSpeechToText", workspace)
                stt.Enabled = true
                local wire = Instance.new("Wire")
                wire.SourceInstance, wire.TargetInstance, wire.Parent = input, stt, workspace
                "#,
            )
            .set_name("=mic_stt")
            .exec()
            .unwrap();
        (Game(rt), mic, opens, speaking, permission)
    };

    // 1. Speech-to-text refused while microphone is allowed: mic never opens, nothing sent.
    gate::set_place(unsaved());
    gate::answer(&unsaved(), Answer::Never);
    {
        let (game, mic, opens, speaking, _) = make(Permission::Allowed);
        speaking.store(true, Ordering::Relaxed);
        for _ in 0..20 {
            game.0.step(1.0 / 60.0);
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(opens.load(Ordering::SeqCst), 0, "mic must not open when STT is refused");
        assert!(!mic.status().is_open);
        assert!(server.requests().is_empty());
    }

    // 2. Speech-to-text allowed while microphone is refused: mic never opens, nothing sent.
    gate::set_place(unsaved());
    gate::answer(&unsaved(), Answer::Allow);
    {
        let (game, mic, opens, speaking, _) = make(Permission::Denied);
        speaking.store(true, Ordering::Relaxed);
        for _ in 0..20 {
            game.0.step(1.0 / 60.0);
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(opens.load(Ordering::SeqCst), 0, "mic must not open when denied");
        assert!(!mic.status().is_open);
        assert!(server.requests().is_empty());
    }

    // 3. Both start Ask: asked one at a time, then audio flows to the service once both allow.
    gate::set_place(unsaved());
    let (game, mic, opens, speaking, permission) = make(Permission::Ask);
    for _ in 0..5 {
        game.0.step(1.0 / 60.0);
    }
    assert_eq!(gate::question(), Some(unsaved()), "STT asks first");
    assert!(!mic.status().is_asking, "both dialogs must not open at once");
    assert_eq!(opens.load(Ordering::SeqCst), 0);

    gate::answer(&unsaved(), Answer::Allow);
    for _ in 0..5 {
        game.0.step(1.0 / 60.0);
    }
    assert_eq!(gate::question(), None);
    assert!(mic.status().is_asking, "mic asks once STT is allowed");
    assert_eq!(opens.load(Ordering::SeqCst), 0);

    *permission.lock().unwrap() = Permission::Allowed;
    speaking.store(true, Ordering::Relaxed);
    let end = Instant::now() + Duration::from_secs(4);
    let mut detected = false;
    while Instant::now() < end {
        game.0.step(1.0 / 60.0);
        std::thread::sleep(Duration::from_millis(16));
        if game.eval("return stt.VoiceDetected") == "true" {
            detected = true;
            break;
        }
    }
    assert!(detected, "VoiceDetected should trigger from fake microphone");
    // Speak a little longer than TRANSCRIBE_MIN_CLIP_S, then go silent to end the clip.
    for _ in 0..45 {
        game.0.step(1.0 / 60.0);
        std::thread::sleep(Duration::from_millis(16));
    }
    speaking.store(false, Ordering::Relaxed);
    let end = Instant::now() + Duration::from_secs(6);
    while Instant::now() < end && game.eval("return stt.Text").is_empty() {
        game.0.step(1.0 / 60.0);
        std::thread::sleep(Duration::from_millis(16));
    }
    assert_eq!(opens.load(Ordering::SeqCst), 1);
    assert_eq!(game.eval("return stt.Text"), "hello from mic");
    assert_eq!(server.requests().len(), 1);
}

#[test]
fn nan_pitch_and_speed_from_document_are_sanitized() {
    use rbx_dom_weak::types::Variant;
    use rbx_dom_weak::InstanceBuilder;
    use rustudio_core::doc::Document;
    let mut doc = Document::new_place();
    let root = doc.dom.root_ref();
    let tts = doc.dom.insert(
        root,
        InstanceBuilder::new("AudioTextToSpeech")
            .with_property("Text", "hello")
            .with_property("Pitch", Variant::Float32(f32::NAN))
            .with_property("Speed", Variant::Float32(f32::NAN)),
    );
    let a = super::wanted(&doc, tts);
    let b = super::wanted(&doc, tts);
    assert_eq!(a, b);
    assert_eq!(a.pitch, 0.0);
    assert_eq!(a.speed, 1.0);
}
