use egui::{EventFilter, Id, Key, Modifiers, RichText, TextEdit, Ui};
use rustudio_engine::theme;
use rbx_dom_weak::types::{Ref, Variant};
#[cfg(not(target_arch = "wasm32"))]
use std::path::PathBuf;

#[cfg(any(target_os = "ios", target_os = "android"))]
use rustudio_core::ios_dialog as rfd;

#[derive(Default)]
pub(super) struct Prompt {
    input: String,
    help: bool,
    invalid: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Command {
    Write { all: bool, close: bool },
    SaveAs,
    Close { all: bool },
    Next,
    Previous,
    Undo,
    Redo,
    Find,
    Replace,
    NoHighlight,
    Format,
    Line(usize),
}

fn parse(input: &str) -> Option<Command> {
    use Command::*;
    Some(match input {
        "w" | "write" => Write { all: false, close: false },
        "wa" | "wall" => Write { all: true, close: false },
        "sav" | "saveas" => SaveAs,
        "q" | "q!" | "quit" | "quit!" | "close" | "bd" | "bdelete" => Close { all: false },
        "qa" | "qa!" | "qall" | "qall!" => Close { all: true },
        "wq" | "x" | "exit" => Write { all: false, close: true },
        "wqa" | "wqall" | "xa" | "xall" => Write { all: true, close: true },
        "bn" | "bnext" | "tabn" | "tabnext" => Next,
        "bp" | "bprev" | "bprevious" | "tabp" | "tabprevious" => Previous,
        "u" | "undo" => Undo,
        "red" | "redo" => Redo,
        "find" => Find,
        "replace" => Replace,
        "noh" | "nohlsearch" => NoHighlight,
        "format" => Format,
        "$" => Line(usize::MAX),
        n if n.bytes().all(|b| b.is_ascii_digit()) => Line(n.parse().ok()?),
        _ => return None,
    })
}

impl Prompt {
    pub(super) fn height(&self) -> f32 {
        if self.help { 110.0 } else { 28.0 }
    }

    pub(super) fn open(ctx: &egui::Context, editor: Id) -> Self {
        let id = editor.with("vim_command");
        TextEdit::store_state(ctx, id, Default::default());
        ctx.memory_mut(|m| m.request_focus(id));
        Self::default()
    }

    pub(super) fn show(ui: &mut Ui, editor: Id, prompt: &mut Option<Self>) -> Option<Command> {
        let state = prompt.as_mut()?;
        let id = editor.with("vim_command");
        if !ui.memory(|m| m.has_focus(id)) {
            // egui can drop focus on Escape before the new field's event filter takes effect.
            if ui.memory(|m| m.focused().is_none()) && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
                ui.memory_mut(|m| m.request_focus(editor));
            }
            ui.ctx().request_repaint();
            *prompt = None;
            return None;
        }
        let cancel = ui.input_mut(|i| {
            i.consume_key(Modifiers::NONE, Key::Escape)
                || i.consume_key(Modifiers::CTRL, Key::OpenBracket)
                || (state.input.is_empty() && i.consume_key(Modifiers::NONE, Key::Backspace))
        });
        let submit = ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter));
        if state.help {
            ui.add_space(4.0);
            for line in [
                ":w  Apply to open place    :wa  Apply all scripts    :wq / :x  Apply and close    :saveas  Export script file",
                ":q / :q!  Close script, keep edits in place    :qa  Close all scripts    :wqa  Apply and close all scripts",
                ":bn / :bp  Next / previous script    :42  Go to line    :$  Last line    :u / :redo  Undo / redo",
                ":find  Find    :replace  Find and replace    :noh  Hide search    :format  Format script",
            ] {
                ui.add(egui::Label::new(RichText::new(line).size(12.0)).truncate());
            }
        }
        ui.horizontal_centered(|ui| {
            ui.label(RichText::new(":").monospace().strong().color(theme::select()));
            let width = (ui.available_width() * 0.4).clamp(60.0, 280.0);
            let response = ui.add(TextEdit::singleline(&mut state.input)
                .id(id)
                .font(egui::TextStyle::Monospace)
                .frame(egui::Frame::NONE)
                .desired_width(width)
                .event_filter(EventFilter { escape: true, horizontal_arrows: true, vertical_arrows: true, tab: true }));
            if response.changed() {
                state.invalid = false;
            }
            let hint = if state.invalid { "Unknown command. Try :help" } else { "Enter to run    Esc to cancel    :help" };
            ui.add(egui::Label::new(RichText::new(hint).size(11.5).color(if state.invalid {
                theme::error()
            } else {
                theme::text_dim()
            })).truncate());
        });
        if !cancel && !submit {
            return None;
        }
        ui.ctx().request_repaint();
        let input = state.input.trim();
        let action = if cancel || input.is_empty() {
            None
        } else if matches!(input, "h" | "help") {
            state.input.clear();
            state.help = true;
            return None;
        } else if let Some(command) = parse(input) {
            Some(command)
        } else {
            state.invalid = true;
            return None;
        };
        *prompt = None;
        ui.memory_mut(|m| m.request_focus(editor));
        action
    }
}

impl crate::app::Editor {
    pub(super) fn export_script_as(&mut self, script: Ref) {
        if self.refuse_during_play("write a script") {
            return;
        }
        let name = crate::mesh_export::sanitized_base_name(&self.script_title(script));
        let filename = format!("{name}.luau");
        #[cfg(target_arch = "wasm32")]
        {
            let Some(instance) = self.game.doc.dom.get_by_ref(script) else {
                self.warn("Script no longer exists; export canceled.");
                return;
            };
            let source = match instance.properties.get(&rbx_dom_weak::ustr("Source")) {
                Some(Variant::String(text)) => text.as_str(),
                None => "",
                _ => {
                    self.warn("Cannot export a non-text script.");
                    return;
                }
            };
            crate::file_dialog::download_bytes(&filename, source.as_bytes());
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            use crate::file_dialog::{Kind, Purpose};
            let dialog = rfd::AsyncFileDialog::new()
                .set_title("Export Script As")
                .add_filter("Luau script", &["luau", "lua"])
                .set_file_name(filename);
            let purpose = Purpose::SaveScript { document: self.game.doc.id, script };
            if !self.dialogs.start(purpose, dialog, Kind::SaveFile) {
                self.warn("Could not open the script export dialog.");
            }
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn export_script_to(&mut self, script: Ref, mut file: PathBuf) {
        if self.refuse_during_play("write a script") {
            return;
        }
        let Some(instance) = self.game.doc.dom.get_by_ref(script) else {
            self.warn("Script no longer exists; export canceled.");
            return;
        };
        let source = match instance.properties.get(&rbx_dom_weak::ustr("Source")) {
            Some(Variant::String(text)) => text.as_str(),
            None => "",
            _ => {
                self.warn("Cannot export a non-text script.");
                return;
            }
        };
        match file.extension().and_then(|s| s.to_str()) {
            None => {
                file.set_extension("luau");
                if file.exists() {
                    self.warn(format!("{} already exists. Choose it explicitly to overwrite.", file.display()));
                    return;
                }
            }
            Some(ext) if ext.eq_ignore_ascii_case("lua") || ext.eq_ignore_ascii_case("luau") => {}
            _ => {
                self.warn("Choose a .luau or .lua file.");
                return;
            }
        }
        match crate::mesh_export::write_atomic(&file, source.as_bytes()) {
            Ok(()) => self.system(format!("Exported {}", file.display())),
            Err(e) => self.error(format!("Script export failed: {e}")),
        }
    }
}
