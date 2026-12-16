//! Local cards share their labels, preview cache and actions across layouts.
use std::path::{Path, PathBuf};

use egui::{RichText, Vec2};
use rustudio_core::doc::{DocKind, Document};
use rustudio_engine::theme;

use super::{artwork_badge, card, custom_thumb, grid, Do, Editor, Instant, PreviewTarget, StartPage};

fn preview_path(file: &Path) -> PathBuf {
    let key = blake3::hash(file.as_os_str().as_encoded_bytes());
    rustudio_core::paths::cache()
        .join("rustudio/recent-previews")
        .join(format!("{key}.png"))
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn save_preview(file: &Path, w: u32, h: u32, rgba: Vec<u8>) -> Result<Option<PathBuf>, String> {
    let Some(img) = super::template_prefs::preview_image(w, h, rgba)? else {
        return Ok(None);
    };
    let path = preview_path(file);
    let mut bytes = std::io::Cursor::new(Vec::new());
    img.write_to(&mut bytes, image::ImageFormat::Png)
        .map_err(|e| e.to_string())?;
    crate::autosave::atomic_write_file(&path, bytes.get_ref())?;
    Ok(Some(path))
}

impl StartPage {
    pub(crate) fn forget_file_preview(&mut self, file: &Path) {
        let path = preview_path(file);
        self.local_thumbs.remove(&path);
        let _ = std::fs::remove_file(path);
    }
}

pub(super) struct FileCard {
    pub name: String,
    pub sub: String,
    pub badge: String,
    exists: bool,
    is_dir: bool,
}

impl FileCard {
    fn new(file: &Path) -> Self {
        let metadata = file.metadata().ok();
        let exists = metadata.is_some();
        let is_dir = metadata.is_some_and(|m| m.is_dir());
        let name = file
            .file_name()
            .unwrap_or(file.as_os_str())
            .to_string_lossy()
            .into_owned();
        let badge = if is_dir {
            "DIR".into()
        } else {
            file.extension()
                .and_then(|ext| ext.to_str())
                .filter(|ext| !ext.is_empty())
                .unwrap_or("file")
                .to_uppercase()
                .chars()
                .take(5)
                .collect()
        };
        let parent = file.parent().unwrap_or(Path::new(""));
        let folder = parent.file_name().unwrap_or(parent.as_os_str()).to_string_lossy();
        let sub = match (exists, folder.is_empty()) {
            (true, false) => folder.into_owned(),
            (true, true) => ".".into(),
            (false, false) => format!("Missing · {folder}"),
            (false, true) => "Missing".into(),
        };
        Self {
            name,
            sub,
            badge,
            exists,
            is_dir,
        }
    }
}

impl Editor {
    pub(super) fn recent_file_card(
        &mut self,
        ui: &mut egui::Ui,
        file: &Path,
        todo: &mut Vec<Do>,
        draw: impl FnOnce(&mut egui::Ui, &FileCard, Option<(egui::TextureId, Vec2)>) -> egui::Response,
    ) {
        let item = FileCard::new(file);
        let tex = if item.exists && !item.is_dir && matches!(Document::kind_for(file), Some((DocKind::Place, _))) {
            self.local_thumb_sized(ui.ctx(), &preview_path(file))
        } else {
            None
        };
        let opacity = ui.opacity();
        if !item.exists {
            ui.multiply_opacity(0.55);
        }
        let resp = draw(ui, &item, tex);
        ui.set_opacity(opacity);
        let resp = resp.on_hover_text(file.display().to_string());
        let mut open = item.exists && resp.clicked();
        resp.context_menu(|ui| {
            if ui.add_enabled(item.exists, egui::Button::new("Open")).clicked() {
                open = true;
                ui.close();
            }
            if ui.button("Copy path").clicked() {
                todo.push(Do::Copy(file.display().to_string()));
                ui.close();
            }
            ui.separator();
            if ui.button("Remove from Recent").clicked() {
                todo.push(Do::ForgetFile(file.to_owned()));
                ui.close();
            }
        });
        if open {
            if item.is_dir {
                self.open_folder(file.to_owned(), true);
            } else {
                todo.push(Do::OpenFile(Some(file.to_owned())));
            }
        }
    }

    pub(crate) fn queue_file_preview(&mut self, file: &Path) {
        if self.game.doc.kind == DocKind::Place
            && self.game.doc.path.as_deref() == Some(file)
            && self.harness.plain()
            && std::env::var_os("RUSTUDIO_NO_RECENT").is_none()
            && self.ui.recent.iter().any(|p| p == file)
        {
            self.start.preview_capture =
                Some((PreviewTarget::Recent(file.to_owned()), self.game.doc.id, Instant::now()));
        }
    }

    pub(super) fn matching_files(&self) -> Vec<PathBuf> {
        self.ui
            .recent
            .iter()
            .filter(|p| self.matches(&p.display().to_string()))
            .cloned()
            .collect()
    }

    pub(super) fn start_files(&mut self, ui: &mut egui::Ui, files: &[PathBuf], todo: &mut Vec<Do>) {
        if files.is_empty() {
            ui.label(RichText::new("Files and folders you open show up here.").color(theme::text_dim()));
            return;
        }
        let shown = self.capped(ui, "files", files.len());
        grid(ui, shown, |ui, i, cs| {
            self.recent_file_card(ui, &files[i], todo, |ui, item, tex| {
                card(ui, cs, &item.name, &item.sub, |p, r| {
                    custom_thumb(p, r, tex.map(|(id, _)| id), true, &item.name);
                    artwork_badge(p, r, &item.badge);
                })
            });
        });
        self.show_all_button(ui, "files", files.len(), shown, todo);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_name_in_different_folders_has_distinct_subtitles_and_previews() {
        let root = std::env::temp_dir().join(format!("rustudio-recent-{}", std::process::id()));
        let a = root.join("Alpha/Scene.rbxlx");
        let b = root.join("Beta/Scene.rbxlx");
        for file in [&a, &b] {
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, []).unwrap();
        }
        let first = FileCard::new(&a);
        let second = FileCard::new(&b);
        assert_eq!(first.name, second.name);
        assert_eq!(first.badge, "RBXLX");
        assert_eq!(first.sub, "Alpha");
        assert_eq!(second.sub, "Beta");
        assert_ne!(preview_path(&a), preview_path(&b));
        assert_eq!(FileCard::new(a.parent().unwrap()).badge, "DIR");
        std::fs::remove_dir_all(root).unwrap();
        let missing = FileCard::new(&a);
        assert!(!missing.exists);
        assert_eq!(missing.sub, "Missing · Alpha");
    }

    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn pending_preview_follows_the_open_document_through_page_dismissal() {
        use crate::app::{Harness, RustudioApp};

        let ctx = egui::Context::default();
        let mut app = RustudioApp::new_in(&ctx, None, None, None, Harness::test_empty(), false);
        let ed = &mut app.ed;
        ed.show_start_page();
        let file = PathBuf::from("Alpha/Scene.rbxl");
        ed.game.doc.path = Some(file.clone());
        ed.start.preview_capture = Some((PreviewTarget::Recent(file), ed.game.doc.id, Instant::now()));
        ed.start_preview_tick(&ctx);
        assert!(ed.start.preview_capture.is_some());
        ed.start.visible = false;
        ed.game.doc.path = Some("Beta/Scene.rbxl".into());
        ed.start_preview_tick(&ctx);
        assert!(ed.start.preview_capture.is_none());
    }

    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn a_blank_refresh_preserves_the_last_good_preview() {
        let file = std::env::temp_dir().join(format!("rustudio-preview-{}.rbxl", std::process::id()));
        let (w, h) = (528, 336);
        let pixels = (0..w * h)
            .flat_map(|i| [if i % 2 == 0 { 0 } else { 255 }, 0, 0, 255])
            .collect();
        let saved = save_preview(&file, w, h, pixels).unwrap().unwrap();
        assert_eq!(saved, preview_path(&file));
        assert!(save_preview(&file, w, h, vec![128; (w * h * 4) as usize])
            .unwrap()
            .is_none());
        assert_eq!(image::image_dimensions(&saved).unwrap(), (w, h));
        std::fs::remove_file(saved).unwrap();
    }
}
