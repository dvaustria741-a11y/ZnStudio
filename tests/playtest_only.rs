//! `rustudio --playtest-only place.rbxl`: one window straight into Play, with
//! nothing of the editor. What it refuses, and (with no window) that Studio's
//! shortcuts belong to the game and Leave ends the run.

use std::path::PathBuf;

const PLACE: &str = r#"<roblox version="4">
<Item class="Workspace" referent="1"><Properties><string name="Name">Workspace</string></Properties>
<Item class="Part" referent="2"><Properties><string name="Name">Marker</string><bool name="Anchored">true</bool></Properties></Item></Item>
<Item class="ServerScriptService" referent="3"><Properties><string name="Name">ServerScriptService</string></Properties>
<Item class="Script" referent="4"><Properties><string name="Name">Server</string><ProtectedString name="Source"><![CDATA[
print("[server] started")
game:BindToClose(function()
	task.wait(0.3)
	print("[server] closed, marker", workspace:FindFirstChild("Marker") ~= nil)
end)
]]></ProtectedString></Properties></Item></Item>
<Item class="StarterPlayer" referent="5"><Properties><string name="Name">StarterPlayer</string></Properties>
<Item class="StarterPlayerScripts" referent="6"><Properties><string name="Name">StarterPlayerScripts</string></Properties>
<Item class="LocalScript" referent="7"><Properties><string name="Name">Keys</string><ProtectedString name="Source"><![CDATA[
game:GetService("UserInputService").InputBegan:Connect(function(input)
	print("[key] " .. input.KeyCode.Name)
end)
]]></ProtectedString></Properties></Item></Item></Item>
</roblox>"#;

/// A directory of its own for one test: the place, and the run's home.
struct Run {
    dir: PathBuf,
}

impl Run {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("rustudio-playtest-only-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("place.rbxlx"), PLACE).unwrap();
        Self { dir }
    }

    fn file(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }

    /// Exit code and stderr of `rustudio --playtest-only <args>`.
    fn rustudio(&self, args: &[&str]) -> (Option<i32>, String) {
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_rustudio"))
            .arg("--playtest-only")
            .args(args)
            .current_dir(&self.dir)
            .env("HOME", &self.dir)
            .env("XDG_CONFIG_HOME", self.file("config"))
            .env("XDG_DATA_HOME", self.file("data"))
            .env("XDG_CACHE_HOME", self.file("cache"))
            .env("XDG_STATE_HOME", self.file("state"))
            // (the built-in menu's keys, whether or not Studio's scripts are here)
            .env("RUSTUDIO_CORE_SCRIPTS", "0")
            .env("RUSTUDIO_NO_SESSION", "1")
            .env("RUSTUDIO_NO_STUDIO_FETCH", "1")
            // (never a compositor of its own, --self-test included)
            .env("RUSTUDIO_HEADLESS_CHILD", "1")
            .output()
            .expect("run rustudio");
        (out.status.code(), String::from_utf8_lossy(&out.stderr).into_owned())
    }

    /// Plays the place with no window; the --result JSON and Output's lines.
    fn play(&self, args: &[&str]) -> (serde_json::Value, Vec<String>) {
        let mut all = vec!["place.rbxlx", "--no-render", "--from-play", "--result", "result.json"];
        all.extend_from_slice(args);
        let (code, err) = self.rustudio(&all);
        assert_eq!(code, Some(0), "stderr: {err}");
        let text = std::fs::read_to_string(self.file("result.json")).expect("the run's result");
        let result: serde_json::Value = serde_json::from_str(&text).unwrap();
        let lines = result["output"].as_array().unwrap().iter().map(|l| l["text"].as_str().unwrap().to_owned()).collect();
        assert_eq!(std::fs::read_to_string(self.file("place.rbxlx")).unwrap(), PLACE, "the place file is only read");
        (result, lines)
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn count(lines: &[String], text: &str) -> usize {
    lines.iter().filter(|l| l.contains(text)).count()
}

#[test]
fn a_place_it_cannot_play_is_an_error() {
    let run = Run::new("bad-place");
    std::fs::write(run.file("broken.rbxl"), b"not a roblox place").unwrap();
    std::fs::write(run.file("notes.txt"), b"").unwrap();
    std::fs::create_dir(run.file("folder.rbxl")).unwrap();
    let cases: [(&[&str], &str); 5] = [
        (&[], "no place file given"),
        (&["missing.rbxl"], "no such place file: missing.rbxl"),
        (&["folder.rbxl"], "no such place file: folder.rbxl"),
        (&["notes.txt"], "not a place file (.rbxl or .rbxlx): notes.txt"),
        (&["broken.rbxl", "--no-render"], "could not open broken.rbxl"),
    ];
    for (args, message) in cases {
        let (code, err) = run.rustudio(args);
        assert_eq!(code, Some(2), "{args:?}: {err}");
        assert!(err.contains(message), "{args:?}: {err}");
    }
}

#[test]
fn flags_for_another_mode_or_the_editor_are_an_error() {
    let run = Run::new("clash");
    let cases: [&[&str]; 14] = [
        &["--self-test", "out.json"],
        &["--bench", "out.json"],
        &["--ui-shots", "out"],
        &["--demo"],
        &["--play-multi", "2"],
        &["--clients", "2"],
        &["--team-create", "1", "2"],
        &["--device", "iphone_14"],
        &["--action", "tool_move@1"],
        &["--plugin", "tool.lua"],
        &["--stats", "place.rbxlx"],
        &["--build", "place.rbxlx", "."],
        &["--list-plugins"],
        &["--play-connect", "localhost:1"],
    ];
    for flags in cases {
        let (code, err) = run.rustudio(&[&["place.rbxlx"], flags].concat());
        assert_eq!(code, Some(2), "{flags:?}: {err}");
        assert!(err.contains(&format!("not with {}", flags[0])), "{flags:?}: {err}");
    }
}

#[test]
fn studio_shortcuts_go_to_the_game_and_do_nothing_else() {
    let run = Run::new("shortcuts");
    let keys = [
        ("F5", "F5"),
        ("shift+F5", "F5"),
        ("F6", "F6"),
        ("F8", "F8"),
        ("ctrl+S", "S"),
        ("ctrl+Z", "Z"),
        ("ctrl+Y", "Y"),
        ("ctrl+N", "N"),
        ("ctrl+O", "O"),
        ("ctrl+W", "W"),
        ("ctrl+D", "D"),
        ("ctrl+G", "G"),
        ("ctrl+Q", "Q"),
        ("Delete", "Delete"),
    ];
    let timed: Vec<String> = keys.iter().enumerate().map(|(i, (key, _))| format!("{key}@{}", 2.0 + 0.2 * i as f32)).collect();
    let mut args = vec!["--seconds", "6"];
    for key in &timed {
        args.extend(["--key", key]);
    }
    let (result, lines) = run.play(&args);
    let heard: Vec<&str> = lines.iter().filter_map(|l| l.split_once("[key] ")?.1.split_whitespace().next()).collect();
    assert_eq!(heard, keys.map(|(_, name)| name), "{lines:#?}");
    // One session, still running when the time was up.
    assert_eq!(result["ended"], "seconds");
    assert_eq!(count(&lines, "[server] started"), 1, "{lines:#?}");
    assert_eq!(count(&lines, "[server] closed"), 0, "{lines:#?}");
}

#[test]
fn leave_in_the_menu_closes_the_server_and_ends_the_run() {
    let run = Run::new("leave");
    let (result, lines) = run.play(&["--show-core-ui", "--key", "Escape@2", "--key", "L@2.6", "--key", "Enter@3.2"]);
    assert_eq!(result["ended"], "playtest-end");
    assert_eq!(count(&lines, "[server] closed, marker true"), 1, "{lines:#?}");
}

#[test]
fn playtest_output_must_not_overwrite_the_input() {
    let run = Run::new("same-output");
    std::fs::hard_link(run.file("place.rbxlx"), run.file("alias.log")).unwrap();
    std::fs::hard_link(run.file("place.rbxlx"), run.file("shot-1s.cursor.json")).unwrap();
    let cases: [&[&str]; 4] = [
        &["--result", "./place.rbxlx"],
        &["--log", "alias.log"],
        &["--screenshot", "place.rbxlx"],
        &["--screenshot", "shot.png", "--shots", "1"],
    ];
    for flags in cases {
        let args = [&["place.rbxlx", "--no-render", "--from-play", "--seconds", "0.5"][..], flags].concat();
        let (code, err) = run.rustudio(&args);
        assert_eq!(std::fs::read_to_string(run.file("place.rbxlx")).unwrap(), PLACE);
        assert_eq!(code, Some(2), "{flags:?}: {err}");
        assert!(err.contains("would overwrite"), "{flags:?}: {err}");
    }
}
