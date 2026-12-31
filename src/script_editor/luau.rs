//! Keep Luau's arenas on one worker. An edit drops the pending request and
//! its source, so queued work for obsolete buffer versions can be skipped.
use std::sync::{mpsc, Arc, Weak};
use std::time::Duration;

use rustudio_core::{api, mech};
use rustudio_luau_analysis::{Definition, DefinitionKind, Frontend, Item};

/// Per-module Luau type-checker time budget (decoupled from the 220 ms typing debounce).
const CHECK_TIMEOUT_MS: u64 = 1000;

/// Core Roblox DataTypes registered as opaque `ExternType` entries instead of `any` aliases.
const ROBLOX_DATATYPES: &[&str] = &[
    "Vector3",
    "CFrame",
    "Color3",
    "UDim2",
    "UDim",
    "BrickColor",
    "Vector2",
    "Rect",
    "ColorSequence",
    "NumberSequence",
    "NumberRange",
    "Ray",
    "Region3",
    "Enum",
    "EnumItem",
    "RBXScriptSignal",
    "RBXScriptConnection",
    "TweenInfo",
    "RaycastParams",
    "RaycastResult",
    "OverlapParams",
];

fn frontend() -> Option<Frontend> {
    use DefinitionKind::*;
    rustudio_engine::runtime::luau_flags();
    let mut defs = Vec::new();
    for &name in super::analysis::LUAU_ROBLOX_GLOBALS {
        let ty = match name {
            "game" | "Game" => "DataModel",
            "workspace" | "Workspace" => "Workspace",
            "plugin" => "Plugin",
            "script" => "LuaSourceContainer",
            _ => "any",
        };
        defs.push(Definition::new(Global, name, "", ty));
        if name.as_bytes()[0].is_ascii_uppercase() && !ROBLOX_DATATYPES.contains(&name) {
            defs.push(Definition::new(Alias, name, "", "any"));
        }
    }
    for &name in ROBLOX_DATATYPES {
        defs.push(Definition::new(Class, name, "", ""));
    }
    for (owner, kind, name, ty) in [
        ("RBXScriptSignal", Method, "Connect", "RBXScriptConnection"),
        ("RBXScriptSignal", Method, "Once", "RBXScriptConnection"),
        ("RBXScriptSignal", Method, "ConnectParallel", "RBXScriptConnection"),
        ("RBXScriptSignal", Method, "Wait", "any"),
        ("RBXScriptConnection", Method, "Disconnect", "any"),
        ("RBXScriptConnection", Property, "Connected", "bool"),
    ] {
        defs.push(Definition::new(kind, name, owner, ty));
    }
    defs.push(Definition::new(Alias, "Enums", "", "any"));
    if let Some(db) = api::get() {
        for (class, info) in &db.classes {
            defs.push(Definition::new(
                Class,
                class,
                "",
                info.superclass.as_deref().unwrap_or(""),
            ));
            for (name, member) in &info.members {
                let (kind, ty) = match member.kind {
                    api::Kind::Function => {
                        // Instance-returning lookups are specialized by the live
                        // resolver (GetService, FindFirstChild, Clone, etc.).
                        let ty = match member.return_type.as_ref() {
                            Some((category, ty))
                                if category == "Primitive"
                                    || (category == "Class" && ty != "Instance")
                                    || (category == "DataType"
                                        && ROBLOX_DATATYPES.contains(&ty.as_str())) =>
                            {
                                ty.as_str()
                            }
                            _ => "any",
                        };
                        (Method, ty)
                    }
                    api::Kind::Property => {
                        let ty = match member.value_type.as_ref() {
                            Some((category, ty))
                                if category == "Primitive"
                                    || category == "Class"
                                    || (category == "DataType"
                                        && ROBLOX_DATATYPES.contains(&ty.as_str())) =>
                            {
                                ty.as_str()
                            }
                            _ => "any",
                        };
                        (Property, ty)
                    }
                    api::Kind::Event => (Property, "RBXScriptSignal"),
                    api::Kind::Callback => (Property, "any"),
                };
                defs.push(Definition::new(kind, name, class, ty));
            }
        }
    }
    Frontend::new(&defs, Duration::from_millis(CHECK_TIMEOUT_MS))
}

struct Job {
    source: Weak<str>,
    cursor: Option<usize>,
    reply: mpsc::Sender<Vec<Item>>,
    ctx: Option<egui::Context>,
}

/// Owned by the editor's tabs. Dropping the sender lets the worker finish
/// any current query and free its arenas without blocking the UI.
pub(super) struct Worker {
    pub enabled: bool,
    sender: Option<mpsc::Sender<Job>>,
}

impl Default for Worker {
    fn default() -> Self {
        Self {
            enabled: rustudio_core::rustudio_settings::luau_analysis(),
            sender: None,
        }
    }
}

fn run(rx: mpsc::Receiver<Job>) {
    let mut engine = None;
    for job in rx {
        let Job {
            source,
            cursor,
            reply,
            ctx,
        } = job;
        let Some(source) = source.upgrade() else {
            continue;
        };
        if engine.is_none() {
            engine = frontend();
        }
        let Some(checker) = &mut engine else {
            log::error!("Could not initialize Luau Analysis");
            continue;
        };
        if let Some(result) = checker.query(&source, cursor) {
            let _ = reply.send(result);
        } else {
            // Keep the Frontend (and its registered builtins/Roblox types) alive;
            // bridge.cpp already cleared only the failed module.
            log::debug!("Luau analysis unavailable for this edit");
        }
        drop(reply);
        if let Some(ctx) = ctx {
            ctx.request_repaint();
        }
    }
    drop(engine);
    rustudio_core::heap::trim();
}

impl Worker {
    pub fn release(&mut self) {
        self.sender = None;
    }

    pub fn start(
        &mut self,
        src: &str,
        cursor: Option<usize>,
        ctx: Option<egui::Context>,
    ) -> Option<Pending> {
        if !self.enabled {
            return None;
        }
        if self.sender.is_none() {
            let (tx, rx) = mpsc::channel();
            std::thread::Builder::new()
                .name("Luau analysis".into())
                .stack_size(mech::SCRIPT_ANALYSIS_STACK)
                .spawn(move || run(rx))
                .ok()?;
            self.sender = Some(tx);
        }
        let source = Arc::<str>::from(src);
        let (tx, reply) = mpsc::channel();
        let job = Job {
            source: Arc::downgrade(&source),
            cursor,
            reply: tx,
            ctx,
        };
        if self.sender.as_ref()?.send(job).is_err() {
            self.sender = None;
            return None;
        }
        Some(Pending { source, reply })
    }
}

#[derive(Debug)]
pub(super) struct Pending {
    pub source: Arc<str>,
    reply: mpsc::Receiver<Vec<Item>>,
}

impl Pending {
    pub fn wait(self) -> Option<Vec<Item>> {
        self.reply.recv().ok()
    }

    pub fn poll(slot: &mut Option<Self>, source: &str) -> Option<Vec<Item>> {
        let pending = slot.take()?;
        if pending.source.as_ref() != source {
            return None;
        }
        match pending.reply.try_recv() {
            Ok(items) => Some(items),
            Err(mpsc::TryRecvError::Empty) => {
                *slot = Some(pending);
                None
            }
            Err(mpsc::TryRecvError::Disconnected) => None,
        }
    }
}
