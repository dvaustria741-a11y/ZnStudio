//! `AssetService:CreateAssetAsync` and `AssetService:CreateAssetVersionAsync`
//! in Edit mode, backed by `rustudio_account::CloudApi::upload_asset_ex`.
//!
//! Outside Edit mode (Play / Run), preserves Studio's exact refusal
//! (`CreateAssetAsync can only be used in the Edit datamodel`).

use super::*;
#[cfg(not(target_arch = "wasm32"))]
use rustudio_account::cloud::AssetUploadRequest;
#[cfg(not(target_arch = "wasm32"))]
use rustudio_account::{AccountConfig, Client, CloudApi, Endpoints, Session};
use rustudio_core::assets::AssetRef;
use std::sync::{
    atomic::{AtomicU64, Ordering},
    mpsc::{self, Receiver, TryRecvError},
    Mutex,
};

static NEXT: AtomicU64 = AtomicU64::new(1);

#[derive(Default)]
struct CreateJobs {
    pending: HashMap<u64, Receiver<CreateOutcome>>,
}

enum CreateOutcome {
    Ok(u64),
    Err { result: &'static str, message: String },
}

enum UploadPayload {
    Bytes(Vec<u8>),
    ImagePng(rustudio_core::texture::Rgba),
    /// An AudioTextToSpeech's speech, generated if it isn't yet.
    Speech(crate::speech::Speech, i64),
}

struct UploadSpec {
    asset_type: &'static str,
    filename: &'static str,
    mime: &'static str,
    display_name: String,
    description: String,
    group_id: Option<u64>,
    asset_id: Option<u64>,
    expected_price: Option<u64>,
    is_package: bool,
    payload: UploadPayload,
}

#[cfg(test)]
static TEST_CLOUD: Mutex<Option<(Session, Endpoints)>> = Mutex::new(None);

#[cfg(not(target_arch = "wasm32"))]
fn open_cloud_api() -> Result<CloudApi, (&'static str, String)> {
    #[cfg(test)]
    if let Some((session, ep)) = TEST_CLOUD
        .lock()
        .ok()
        .and_then(|g| g.as_ref().map(|(s, ep)| (s.downloader(), ep.clone())))
    {
        return Ok(CloudApi::new(session, ep, None));
    }
    if let Some(shared) = rustudio_core::assets::session_client() {
        if let Ok(guard) = shared.lock() {
            if let Some(client) = guard.as_ref() {
                return Ok(CloudApi::new(
                    client.session.downloader(),
                    Endpoints::default(),
                    None,
                ));
            }
        }
    }
    if std::env::var_os("RUSTUDIO_NO_SESSION").is_some() {
        return Err((
            "PermissionDenied",
            "CreateAssetAsync requires a signed-in Roblox account".into(),
        ));
    }
    let config = AccountConfig::load().map_err(|e| ("PermissionDenied", e.0))?;
    match Client::open(config) {
        Ok(client) => Ok(CloudApi::new(
            client.session.downloader(),
            Endpoints::default(),
            None,
        )),
        Err(why) => Err(("PermissionDenied", why.describe())),
    }
}

fn parse_asset_type(val: &Value) -> mlua::Result<&'static str> {
    if let Some(e) = opt_ud::<LEnumItem>(val) {
        if e.enum_type != "AssetType" {
            return Err(rt_err(format!(
                "Unable to cast value to AssetType (got Enum.{}.{})",
                e.enum_type, e.name
            )));
        }
        return match e.name.as_str() {
            "Image" => Ok("Image"),
            "Mesh" => Ok("Mesh"),
            "Model" => Ok("Model"),
            "Decal" => Ok("Decal"),
            "Animation" => Ok("Animation"),
            "Plugin" => Ok("Plugin"),
            "Audio" => Ok("Audio"),
            other => Err(rt_err(format!(
                "AssetService:CreateAssetAsync does not support Enum.AssetType.{other}"
            ))),
        };
    }
    Err(rt_err("Unable to cast value to Enum.AssetType"))
}

fn positive_u64(val: &Value) -> Option<u64> {
    match val {
        Value::Integer(n) if *n > 0 => Some(*n as u64),
        Value::Number(n) if n.is_finite() && *n >= 1.0 && n.fract() == 0.0 => Some(*n as u64),
        _ => None,
    }
}

fn nonneg_u64(val: &Value) -> Option<u64> {
    match val {
        Value::Integer(n) if *n >= 0 => Some(*n as u64),
        Value::Number(n) if n.is_finite() && *n >= 0.0 && n.fract() == 0.0 => Some(*n as u64),
        _ => None,
    }
}

fn parse_request_params(
    params: &Value,
    default_name: &str,
) -> mlua::Result<(String, String, Option<u64>, Option<u64>, bool)> {
    let mut name = if default_name.is_empty() {
        "Asset".to_string()
    } else {
        default_name.to_string()
    };
    let mut description = "Created with AssetService:CreateAssetAsync".to_string();
    let mut is_group = false;
    let mut creator_id: Option<u64> = None;
    let mut expected_price: Option<u64> = None;
    let mut is_package = true;

    if let Value::Table(t) = params {
        if let Ok(Value::String(s)) = t.get::<Value>("Name") {
            let s = s.to_string_lossy();
            if !s.is_empty() {
                name = s;
            }
        }
        if let Ok(Value::String(s)) = t.get::<Value>("Description") {
            description = s.to_string_lossy();
        }
        if let Ok(ct) = t.get::<Value>("CreatorType") {
            if let Some(e) = opt_ud::<LEnumItem>(&ct) {
                if e.enum_type == "AssetCreatorType" && (e.name == "Group" || e.value == 1) {
                    is_group = true;
                }
            } else if let Value::String(s) = ct {
                if s.to_string_lossy().eq_ignore_ascii_case("Group") {
                    is_group = true;
                }
            }
        }
        if let Ok(cid) = t.get::<Value>("CreatorId") {
            creator_id = positive_u64(&cid);
        }
        if let Ok(price) = t.get::<Value>("ExpectedPrice") {
            expected_price = nonneg_u64(&price);
        }
        match t.get::<Value>("IsPackage") {
            Ok(Value::Boolean(b)) => is_package = b,
            Ok(Value::Nil) | Err(_) => {}
            Ok(_) => return Err(rt_err("option 'IsPackage' expects a boolean")),
        }
    }
    let group_id = if is_group { creator_id } else { None };
    Ok((name, description, group_id, expected_price, is_package))
}

fn encode_png(rgba: rustudio_core::texture::Rgba) -> Result<Vec<u8>, String> {
    let img = image::RgbaImage::from_raw(rgba.width, rgba.height, rgba.pixels)
        .ok_or_else(|| "Invalid EditableImage dimensions".to_string())?;
    let mut out = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(img)
        .write_to(&mut out, image::ImageFormat::Png)
        .map_err(|e| format!("PNG encode failed: {e}"))?;
    Ok(out.into_inner())
}

fn classify_error(msg: &str) -> &'static str {
    let lower = msg.to_ascii_lowercase();
    if lower.contains("signed out")
        || lower.contains("sign in to")
        || lower.contains("http 401")
        || lower.contains("http 403")
        || lower.contains("permission")
        || lower.contains("unauthorized")
        || lower.contains("forbidden")
        || lower.contains("no session")
    {
        "PermissionDenied"
    } else {
        "UploadFailed"
    }
}

fn is_image_type_rejected(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    lower.contains("http 400")
        && (lower.contains("assettype")
            || lower.contains("asset type")
            || lower.contains("invalid_argument")
            || lower.contains("invalid argument"))
}

fn cache_uploaded_bytes(asset_id: u64, bytes: &[u8]) {
    let path = rustudio_core::assets::cache_path(AssetRef {
        id: asset_id,
        version: None,
    });
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if std::fs::write(&path, bytes).is_ok() {
        rustudio_core::assets::forget_refusals();
        rustudio_core::assets::content_track(&format!("rbxassetid://{asset_id}"), 2);
    }
}

/// The file name and type of an audio file.
fn audio_kind(file: &[u8]) -> (&'static str, &'static str) {
    match file {
        [b'O', b'g', b'g', b'S', ..] => ("asset.ogg", "audio/ogg"),
        [b'R', b'I', b'F', b'F', ..] => ("asset.wav", "audio/wav"),
        [b'f', b'L', b'a', b'C', ..] => ("asset.flac", "audio/flac"),
        _ => ("asset.mp3", "audio/mpeg"),
    }
}

fn execute_upload(mut spec: UploadSpec) -> CreateOutcome {
    let bytes = match spec.payload {
        UploadPayload::Bytes(b) => b,
        UploadPayload::Speech(speech, universe) => {
            let speech = crate::speech::speak(speech, universe);
            let deadline = std::time::Instant::now()
                + std::time::Duration::from_secs_f32(rustudio_core::mech::SPEECH_TIMEOUT_S + 10.0);
            let spoken = loop {
                match speech.get() {
                    Some(answer) => break answer,
                    None if std::time::Instant::now() >= deadline => {
                        break Err("timed out waiting for text to speech".into());
                    }
                    None => std::thread::sleep(std::time::Duration::from_millis(20)),
                }
            };
            match spoken {
                Ok(spoken) => {
                    (spec.filename, spec.mime) = audio_kind(&spoken.file);
                    spoken.file.clone()
                }
                Err(why) => {
                    return CreateOutcome::Err {
                        result: classify_error(&why),
                        message: format!("Failed to load text to speech: {why}"),
                    };
                }
            }
        }
        UploadPayload::ImagePng(rgba) => match encode_png(rgba) {
            Ok(b) => b,
            Err(message) => {
                return CreateOutcome::Err {
                    result: "UploadFailed",
                    message,
                };
            }
        },
    };
    #[cfg(target_arch = "wasm32")]
    {
        let _ = &bytes;
        return CreateOutcome::Err {
            result: "PermissionDenied",
            message: "CreateAssetAsync is not supported on web".into(),
        };
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
    let api = match open_cloud_api() {
        Ok(api) => api,
        Err((result, message)) => return CreateOutcome::Err { result, message },
    };

    let req = AssetUploadRequest {
        asset_type: spec.asset_type,
        display_name: &spec.display_name,
        description: &spec.description,
        group_id: spec.group_id,
        asset_id: spec.asset_id,
        expected_price: spec.expected_price,
        filename: spec.filename,
        mime: spec.mime,
        bytes: &bytes,
        resolve_image_id: spec.asset_type == "Decal" && spec.asset_id.is_none(),
    };

    let additional_params: &[(&str, &str)] =
        if spec.asset_type == "Model" && spec.asset_id.is_none() && !spec.is_package {
            &[("PublishAsPackage", "false")]
        } else {
            &[]
        };

    let uploaded = match api.upload_asset_ex_with_params(&req, additional_params) {
        Ok(u) => u,
        Err(first_err)
            if spec.asset_type == "Image"
                && spec.asset_id.is_none()
                && is_image_type_rejected(&first_err.0) =>
        {
            // Older/user-auth endpoints that only accept Decal for PNG uploads:
            // retry as Decal and resolve the underlying Image asset ID.
            let fallback = AssetUploadRequest {
                asset_type: "Decal",
                resolve_image_id: true,
                ..req
            };
            match api.upload_asset_ex(&fallback) {
                Ok(u) => u,
                Err(e) => {
                    return CreateOutcome::Err {
                        result: classify_error(&e.0),
                        message: e.0,
                    };
                }
            }
        }
        Err(e) => {
            return CreateOutcome::Err {
                result: classify_error(&e.0),
                message: e.0,
            };
        }
    };

    let final_asset_id = if spec.asset_type == "Image" {
        uploaded.image_asset_id.unwrap_or(uploaded.asset_id)
    } else {
        uploaded.asset_id
    };

    // Write uploaded bytes to the local asset cache immediately so follow-up
    // calls like CreateMeshPartAsync(Content.fromAssetId(id)) work without
    // waiting on CDN propagation.
    if spec.asset_type == "Mesh"
        || spec.asset_type == "Image"
        || matches!(spec.asset_type, "Model" | "Plugin" | "Animation")
    {
        cache_uploaded_bytes(final_asset_id, &bytes);
    }

    let returned_id = if spec.asset_id.is_some() {
        uploaded.revision_id.unwrap_or(final_asset_id)
    } else {
        final_asset_id
    };
    CreateOutcome::Ok(returned_id)
    }
}

fn begin_upload(
    lua: &Lua,
    object: Value,
    asset_type: Value,
    asset_id: Option<u64>,
    params: Value,
) -> mlua::Result<u64> {
    let r = opt_inst(&object).ok_or_else(|| rt_err("Unable to cast value to Object"))?;
    let api_type = parse_asset_type(&asset_type)?;
    let (class, default_name) = {
        let w = world(lua)?;
        let inst = w
            .d()
            .dom
            .get_by_ref(r)
            .ok_or_else(|| rt_err("Object no longer exists"))?;
        (inst.class.to_string(), inst.name.clone())
    };
    let (display_name, description, group_id, expected_price, is_package) =
        parse_request_params(&params, &default_name)?;

    let (filename, mime, payload) = match api_type {
        "Mesh" => {
            if class != "EditableMesh" {
                return Err(rt_err(format!(
                    "CreateAssetAsync with Enum.AssetType.Mesh requires an EditableMesh (got {class})"
                )));
            }
            let bytes = crate::runtime::editable::serialize_mesh_bytes(r).map_err(rt_err)?;
            ("asset.mesh", "model/x-file-mesh-data", UploadPayload::Bytes(bytes))
        }
        "Image" => {
            if class != "EditableImage" {
                return Err(rt_err(format!(
                    "CreateAssetAsync with Enum.AssetType.Image requires an EditableImage (got {class})"
                )));
            }
            let rgba = crate::runtime::editable::image_rgba(r).map_err(rt_err)?;
            ("asset.png", "image/png", UploadPayload::ImagePng(rgba))
        }
        "Decal" => {
            if class == "EditableImage" {
                let rgba = crate::runtime::editable::image_rgba(r).map_err(rt_err)?;
                ("asset.png", "image/png", UploadPayload::ImagePng(rgba))
            } else {
                let bytes = world(lua)?.d().encode(&[r], false).map_err(rt_err)?;
                ("asset.rbxm", "model/x-rbxm", UploadPayload::Bytes(bytes))
            }
        }
        "Audio" => {
            if class != "AudioTextToSpeech" {
                return Err(rt_err(format!(
                    "CreateAssetAsync with Enum.AssetType.Audio requires an AudioTextToSpeech (got {class})"
                )));
            }
            let (speech, universe) = crate::runtime::domains::media::speech_request(lua, r)?;
            ("asset.ogg", "audio/ogg", UploadPayload::Speech(speech, universe))
        }
        "Model" | "Plugin" | "Animation" => {
            if class == "EditableMesh" || class == "EditableImage" {
                return Err(rt_err(format!(
                    "CreateAssetAsync with Enum.AssetType.{api_type} does not accept {class}"
                )));
            }
            let bytes = world(lua)?.d().encode(&[r], false).map_err(rt_err)?;
            ("asset.rbxm", "model/x-rbxm", UploadPayload::Bytes(bytes))
        }
        _ => unreachable!(),
    };

    let spec = UploadSpec {
        asset_type: api_type,
        filename,
        mime,
        display_name,
        description,
        group_id,
        asset_id,
        expected_price,
        is_package,
        payload,
    };

    let token = NEXT.fetch_add(1, Ordering::Relaxed);
    let (tx, rx) = mpsc::channel();
    lua.app_data_mut::<CreateJobs>()
        .unwrap()
        .pending
        .insert(token, rx);
    std::thread::spawn(move || {
        let _ = tx.send(execute_upload(spec));
    });
    Ok(token)
}

pub fn install(lua: &Lua) -> mlua::Result<()> {
    lua.set_app_data(CreateJobs::default());
    lua.globals().set(
        "__ac_is_edit",
        lua.create_function(|lua, ()| Ok(world(lua)?.mode == RunMode::Edit))?,
    )?;
    lua.globals().set(
        "__ac_create_begin",
        lua.create_function(
            |lua, (object, asset_type, asset_id, params): (Value, Value, Value, Value)| {
                let target_id = match asset_id {
                    Value::Nil => None,
                    v => match positive_u64(&v) {
                        Some(id) => Some(id),
                        None => {
                            return Ok((
                                None,
                                Some("Unable to cast assetId to positive integer".to_string()),
                            ));
                        }
                    },
                };
                match begin_upload(lua, object, asset_type, target_id, params) {
                    Ok(token) => Ok((Some(token), None)),
                    Err(e) => Ok((None, Some(crate::runtime::describe_error(&e)))),
                }
            },
        )?,
    )?;
    lua.globals().set(
        "__ac_create_poll",
        lua.create_function(|lua, token: u64| {
            let outcome = {
                let mut jobs = lua.app_data_mut::<CreateJobs>().unwrap();
                let Some(rx) = jobs.pending.get(&token) else {
                    return Ok((
                        true,
                        Value::Nil,
                        Value::String(lua.create_string("Unknown asset upload request")?),
                    ));
                };
                match rx.try_recv() {
                    Err(TryRecvError::Empty) => return Ok((false, Value::Nil, Value::Nil)),
                    Err(_) => {
                        jobs.pending.remove(&token);
                        CreateOutcome::Err {
                            result: "UploadFailed",
                            message: "Asset upload worker disconnected".into(),
                        }
                    }
                    Ok(o) => {
                        jobs.pending.remove(&token);
                        o
                    }
                }
            };
            match outcome {
                CreateOutcome::Ok(id) => {
                    let res = Value::UserData(lua.create_userdata(
                        LEnumItem::from_name("CreateAssetResult", "Success").unwrap(),
                    )?);
                    Ok((true, res, crate::lua_int(id as i64)))
                }
                CreateOutcome::Err { result, message } => {
                    let res = Value::UserData(lua.create_userdata(
                        LEnumItem::from_name("CreateAssetResult", result)
                            .unwrap_or_else(|| LEnumItem::from_name("CreateAssetResult", "Unknown").unwrap()),
                    )?);
                    Ok((true, res, Value::String(lua.create_string(&message)?)))
                }
            }
        })?,
    )?;

    lua.load(
        r#"
local M = __rs_lua_methods
local prevCreate = M.CreateAssetAsync
local prevCreateVersion = M.CreateAssetVersionAsync

local function runCreate(object, assetType, assetId, requestParameters)
    if not __ac_is_edit() then
        task.wait()
        error('CreateAssetAsync can only be used in the Edit datamodel', 0)
    end
    if object == nil then error('Argument 1 missing or nil', 2) end
    if assetType == nil then error('Argument 2 missing or nil', 2) end
    if requestParameters ~= nil and type(requestParameters) ~= 'table' then
        error('Unable to cast value to Dictionary', 2)
    end
    task.wait()
    local token, err = __ac_create_begin(object, assetType, assetId, requestParameters)
    if err then error(err, 0) end
    while true do
        local done, result, value = __ac_create_poll(token)
        if done then return result, value end
        task.wait()
    end
end

M.CreateAssetAsync = function(self, object, assetType, requestParameters)
    if typeof(self) ~= 'Instance' or not self:IsA('AssetService') then
        if prevCreate then return prevCreate(self, object, assetType, requestParameters) end
        error('CreateAssetAsync is not a valid member of ' .. tostring(self), 2)
    end
    return runCreate(object, assetType, nil, requestParameters)
end

M.CreateAssetVersionAsync = function(self, object, assetType, assetId, requestParameters)
    if typeof(self) ~= 'Instance' or not self:IsA('AssetService') then
        if prevCreateVersion then return prevCreateVersion(self, object, assetType, assetId, requestParameters) end
        error('CreateAssetVersionAsync is not a valid member of ' .. tostring(self), 2)
    end
    if __ac_is_edit() and assetId == nil then
        error('Argument 3 missing or nil', 2)
    end
    return runCreate(object, assetType, assetId, requestParameters)
end
"#,
    )
    .set_name("=rustudio.assets_cloud.create")
    .exec()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbx_dom_weak::InstanceBuilder;
    use rustudio_account::mock::{MockReply, MockServer};
    use rustudio_account::{Cookie, Profile};
    use rustudio_core::doc::Document;
    use std::sync::atomic::AtomicBool;

    static TEST_SERIAL: Mutex<()> = Mutex::new(());

    struct MockCloudGuard<'a> {
        _lock: std::sync::MutexGuard<'a, ()>,
    }

    impl<'a> MockCloudGuard<'a> {
        fn set(server: Option<&MockServer>) -> Self {
            let lock = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
            let mut slot = TEST_CLOUD.lock().unwrap_or_else(|e| e.into_inner());
            *slot = server.map(|s| {
                let session = Session::unchecked(
                    Cookie::new("mock-session-not-a-real-cookie").unwrap(),
                    Profile {
                        id: 42,
                        name: "tester".into(),
                        display_name: "tester".into(),
                    },
                );
                (session, Endpoints::mock(&s.base))
            });
            Self { _lock: lock }
        }
    }

    impl Drop for MockCloudGuard<'_> {
        fn drop(&mut self) {
            if let Ok(mut slot) = TEST_CLOUD.lock() {
                *slot = None;
            }
        }
    }

    fn run_lua_script(mode: RunMode, src: &str) -> Vec<(rustudio_core::log::Level, String)> {
        let mut d = Document::new_place();
        let parent = d.find_child(d.dom.root_ref(), "ServerScriptService").unwrap();
        let script = d.dom.insert(
            parent,
            InstanceBuilder::new("Script").with_property("Source", src.to_string()),
        );
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(d, mode));
        rt.bind_globals().unwrap();
        let done = Arc::new(AtomicBool::new(false));
        let flag = done.clone();
        rt.lua
            .globals()
            .set(
                "__create_test_done",
                rt.lua
                    .create_function(move |_, ()| {
                        flag.store(true, Ordering::SeqCst);
                        Ok(())
                    })
                    .unwrap(),
            )
            .unwrap();
        rt.run_script(script);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
        while !done.load(Ordering::SeqCst) && std::time::Instant::now() < deadline {
            rt.step(1.0 / 60.0);
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        rt.leave().output
    }

    #[test]
    fn play_mode_refuses_create_asset_async() {
        let output = run_lua_script(
            RunMode::Run,
            r#"
local AS = game:GetService('AssetService')
local em = AS:CreateEditableMesh()
local ok1, err1 = pcall(function() return AS:CreateAssetAsync(em, Enum.AssetType.Mesh) end)
assert(not ok1 and err1 == 'CreateAssetAsync can only be used in the Edit datamodel', tostring(err1))
local ok2, err2 = pcall(function() return AS:CreateAssetVersionAsync(em, Enum.AssetType.Mesh, 123) end)
assert(not ok2 and err2 == 'CreateAssetAsync can only be used in the Edit datamodel', tostring(err2))
print('play-gate-ok')
__create_test_done()
"#,
        );
        assert!(
            output.iter().any(|(_, s)| s.contains("play-gate-ok")),
            "{output:?}"
        );
    }

    #[test]
    fn text_to_speech_uploads_as_audio() {
        let server = MockServer::start(Arc::new(|r| match r.path.as_str() {
            "/apis/text-to-speech-service/v1/generate-audio" => crate::speech::tests::spoken(),
            "/apis/assets/user-auth/v1/assets" => {
                MockReply::json(200, r#"{"done":true,"response":{"assetId":"99000201","revisionId":"1"}}"#)
            }
            _ => MockReply::json(404, "{}"),
        }))
        .unwrap();
        let _signed = crate::speech::tests::Signed::at(Some(&server));
        let _guard = MockCloudGuard::set(Some(&server));
        let output = run_lua_script(
            RunMode::Edit,
            r#"
local AS = game:GetService('AssetService')
local tts = Instance.new('AudioTextToSpeech')
tts.Text = 'Hello'
local result, id = AS:CreateAssetAsync(tts, Enum.AssetType.Audio, { Name = 'Greeting' })
print('made', result, id)
print('other', pcall(function() return AS:CreateAssetAsync(Instance.new('Sound'), Enum.AssetType.Audio) end))
__create_test_done()
"#,
        );
        assert!(output.iter().any(|(_, s)| s.contains("made Enum.CreateAssetResult.Success 99000201")), "{output:?}");
        assert!(output.iter().any(|(_, s)| s.contains("other false") && s.contains("requires an AudioTextToSpeech")), "{output:?}");
        let sent = server.requests();
        assert_eq!(sent.len(), 2);
        let upload = String::from_utf8_lossy(&sent[1].body);
        assert!(upload.contains(r#""assetType":"Audio""#) && upload.contains("audio/wav") && upload.contains("Greeting"));
    }

    #[test]
    fn edit_mode_uploads_editable_mesh_image_model_and_version_and_caches_for_meshpart() {
        let requests: Arc<Mutex<Vec<(String, String, String)>>> = Arc::new(Mutex::new(Vec::new()));
        let reqs_ref = requests.clone();
        let server = MockServer::start(Arc::new(move |r| {
            let body_str = String::from_utf8_lossy(&r.body).into_owned();
            if r.method == "POST" && r.path == "/apis/assets/user-auth/v1/assets" {
                if r.header("x-csrf-token") != Some("test-csrf") {
                    return MockReply::json(403, "{}").with_header("x-csrf-token", "test-csrf");
                }
                reqs_ref
                    .lock()
                    .unwrap()
                    .push((r.method.clone(), r.path.clone(), body_str.clone()));
                if body_str.contains(r#""assetType":"Mesh""#) {
                    return MockReply::json(
                        200,
                        r#"{"done":true,"response":{"assetId":"99000101","revisionId":"1"}}"#,
                    );
                }
                if body_str.contains(r#""assetType":"Image""#) {
                    return MockReply::json(
                        200,
                        r#"{"done":true,"response":{"assetId":"99000102","revisionId":"1"}}"#,
                    );
                }
                if body_str.contains(r#""assetType":"Model""#) {
                    return MockReply::json(
                        200,
                        r#"{"done":true,"response":{"assetId":"99000103","revisionId":"1"}}"#,
                    );
                }
            }
            if r.method == "PATCH" && r.path == "/apis/assets/user-auth/v1/assets/99000103" {
                if r.header("x-csrf-token") != Some("test-csrf") {
                    return MockReply::json(403, "{}").with_header("x-csrf-token", "test-csrf");
                }
                reqs_ref
                    .lock()
                    .unwrap()
                    .push((r.method.clone(), r.path.clone(), body_str));
                return MockReply::json(
                    200,
                    r#"{"done":true,"response":{"assetId":"99000103","revisionId":"2"}}"#,
                );
            }
            MockReply::json(404, "{}")
        }))
        .unwrap();

        let _guard = MockCloudGuard::set(Some(&server));
        let output = run_lua_script(
            RunMode::Edit,
            r#"
local AS = game:GetService('AssetService')

-- 1. Upload EditableMesh -> immediately CreateMeshPartAsync from returned assetId
local em = AS:CreateEditableMesh()
local v1 = em:AddVertex(Vector3.new(0, 0, 0))
local v2 = em:AddVertex(Vector3.new(2, 0, 0))
local v3 = em:AddVertex(Vector3.new(0, 3, 0))
local v4 = em:AddVertex(Vector3.new(0, 0, 4))
em:AddTriangle(v1, v2, v3)
em:AddTriangle(v1, v2, v4)
em:AddTriangle(v2, v3, v4)
em:AddTriangle(v3, v1, v4)

local resM, idM = AS:CreateAssetAsync(em, Enum.AssetType.Mesh, {
    Name = 'TestMesh_Torso',
    Description = 'Test mesh',
})
assert(resM == Enum.CreateAssetResult.Success and idM == 99000101, tostring(resM) .. ':' .. tostring(idM))

local mp = AS:CreateMeshPartAsync(Content.fromAssetId(idM), { CollisionFidelity = Enum.CollisionFidelity.Box })
assert(mp:IsA('MeshPart') and mp.MeshId == 'rbxassetid://99000101', mp.MeshId)
assert(math.abs(mp.Size.X - 2) < 0.05 and math.abs(mp.Size.Y - 3) < 0.05 and math.abs(mp.Size.Z - 4) < 0.05, tostring(mp.Size))

-- 2. Upload EditableImage as Enum.AssetType.Image
local ei = AS:CreateEditableImage({ Size = Vector2.new(4, 4) })
ei:DrawRectangle(Vector2.zero, Vector2.new(4, 4), Color3.new(1, 0.5, 0), 0, Enum.ImageCombineType.Overwrite)
local resI, idI = AS:CreateAssetAsync(ei, Enum.AssetType.Image, { Name = 'TestSkin' })
assert(resI == Enum.CreateAssetResult.Success and idI == 99000102, tostring(resI) .. ':' .. tostring(idI))

-- 3. Upload Model + update via CreateAssetVersionAsync (with group creator)
local model = Instance.new('Model')
model.Name = 'TestModel'
Instance.new('Part', model)
local resMod, idMod = AS:CreateAssetAsync(model, Enum.AssetType.Model, {
    Name = 'TestModel',
    CreatorType = Enum.AssetCreatorType.Group,
    CreatorId = 777,
})
assert(resMod == Enum.CreateAssetResult.Success and idMod == 99000103, tostring(resMod) .. ':' .. tostring(idMod))

local resVer, verNum = AS:CreateAssetVersionAsync(model, Enum.AssetType.Model, idMod, {
    Description = 'v2',
})
assert(resVer == Enum.CreateAssetResult.Success and verNum == 2, tostring(resVer) .. ':' .. tostring(verNum))

print('create-asset-edit-ok')
__create_test_done()
"#,
        );
        assert!(
            output.iter().any(|(_, s)| s.contains("create-asset-edit-ok")),
            "{output:?}"
        );

        let recorded = requests.lock().unwrap();
        assert_eq!(recorded.len(), 4, "expected 4 upload requests");
        assert!(recorded[0].2.contains("version 2.00"), "mesh upload must send binary .mesh");
        assert!(recorded[0].2.contains("model/x-file-mesh-data"));
        assert!(recorded[1].2.contains("image/png"), "image upload must send PNG");
        assert!(recorded[2].2.contains("model/x-rbxm"), "model upload must send .rbxm");
        assert!(recorded[2].2.contains(r#""groupId":"777""#), "group creator must be forwarded");
        assert_eq!(recorded[3].0, "PATCH");
        assert_eq!(recorded[3].1, "/apis/assets/user-auth/v1/assets/99000103");
    }

    #[test]
    fn edit_mode_maps_permission_denied_and_upload_failed() {
        let server = MockServer::start(Arc::new(|r| {
            if r.header("x-csrf-token") != Some("csrf") {
                return MockReply::json(403, "{}").with_header("x-csrf-token", "csrf");
            }
            if String::from_utf8_lossy(&r.body).contains("DenyMe") {
                MockReply::json(403, r#"{"message":"Permission denied"}"#)
            } else {
                MockReply::json(500, r#"{"message":"Internal server error"}"#)
            }
        }))
        .unwrap();

        let _guard = MockCloudGuard::set(Some(&server));
        let output = run_lua_script(
            RunMode::Edit,
            r#"
local AS = game:GetService('AssetService')
local ei = AS:CreateEditableImage({ Size = Vector2.new(2, 2) })
local r1, m1 = AS:CreateAssetAsync(ei, Enum.AssetType.Image, { Name = 'DenyMe' })
assert(r1 == Enum.CreateAssetResult.PermissionDenied and type(m1) == 'string', tostring(r1) .. ':' .. tostring(m1))
local r2, m2 = AS:CreateAssetAsync(ei, Enum.AssetType.Image, { Name = 'FailMe' })
assert(r2 == Enum.CreateAssetResult.UploadFailed and type(m2) == 'string', tostring(r2) .. ':' .. tostring(m2))
print('create-asset-errors-ok')
__create_test_done()
"#,
        );
        assert!(
            output.iter().any(|(_, s)| s.contains("create-asset-errors-ok")),
            "{output:?}"
        );
    }
}
