//! A single, session-only card image. The host reads the 3D render target,
//! never the editor window. Neither a file path nor a remote URL crosses the link.
#[cfg(not(any(target_os = "android", target_os = "ios")))]
use super::*;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
use image::codecs::png::{CompressionType, FilterType as PngFilter, PngEncoder};
#[cfg(not(any(target_os = "android", target_os = "ios")))]
use image::imageops::{resize, FilterType};
#[cfg(not(any(target_os = "android", target_os = "ios")))]
use image::{ExtendedColorType, ImageEncoder};
use std::io::Cursor;

const ICON: [usize; 2] = [256, 256];
const PREVIEW: [usize; 2] = [352, 224];
pub(super) const MAX_ENCODED_BYTES: usize = 512 * 1024;

#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub(super) enum CaptureJob {
    Icon(Job<Option<Vec<u8>>>),
    Viewport(Job<Vec<u8>>),
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub(super) fn encode_rgb(w: u32, h: u32, rgb: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let encoder = PngEncoder::new_with_quality(&mut out, CompressionType::Fast, PngFilter::Adaptive);
    encoder
        .write_image(rgb, w, h, ExtendedColorType::Rgb8)
        .map_err(|e| e.to_string())?;
    if out.len() > MAX_ENCODED_BYTES {
        return Err("Artwork exceeds size limit".into());
    }
    Ok(out)
}

// Fixed dimensions verified from PNG headers before pixel decoding prevent
// oversized allocations or unexpected aspect ratios from untrusted peers.
pub(super) fn decode(png: &[u8]) -> Option<egui::ColorImage> {
    if png.is_empty() || png.len() > MAX_ENCODED_BYTES {
        return None;
    }
    let (w, h) = image::ImageReader::with_format(Cursor::new(png), image::ImageFormat::Png)
        .into_dimensions()
        .ok()?;
    let size = [w as usize, h as usize];
    if ![ICON, PREVIEW].contains(&size) {
        return None;
    }
    let img = image::load_from_memory_with_format(png, image::ImageFormat::Png)
        .ok()?
        .into_rgb8();
    if img.width() != w || img.height() != h {
        return None;
    }
    Some(egui::ColorImage::from_rgb(size, img.as_raw()))
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub(super) fn capture(game: &Game) -> Option<CaptureJob> {
    if let Some(id) = game
        .doc
        .cloud
        .as_ref()
        .map(|origin| origin.universe_id)
        .filter(|id| *id != 0)
    {
        // Avoid stalling the GPU with a frame readback while a cloud icon may succeed.
        return Some(CaptureJob::Icon(worker(move || {
            let endpoint = rustudio_account::Endpoints::default().thumbnails;
            for (found, png) in crate::start_page::templates::fetch_icons(&endpoint, &[id]) {
                if found != id {
                    continue;
                }
                if let Ok(image) = image::load_from_memory(&png) {
                    let rgb = image
                        .resize_exact(ICON[0] as u32, ICON[1] as u32, FilterType::Triangle)
                        .into_rgb8();
                    return encode_rgb(ICON[0] as u32, ICON[1] as u32, rgb.as_raw()).map(Some);
                }
            }
            Ok(None)
        })));
    }
    capture_viewport(game)
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub(super) fn capture_viewport(game: &Game) -> Option<CaptureJob> {
    let frame = game
        .renderer
        .as_ref()
        .zip(game.render_state.as_ref())
        .and_then(|(renderer, state)| renderer.read_frame_async(state))?;
    Some(CaptureJob::Viewport(worker(move || {
        let (w, h, rgba) = frame
            .recv_timeout(Duration::from_secs(3))
            .map_err(|e| e.to_string())??;
        let image = crate::start_page::template_prefs::preview_image(w, h, rgba)?
            .ok_or("No place preview")?;
        let rgb = resize(
            &image,
            PREVIEW[0] as u32,
            PREVIEW[1] as u32,
            FilterType::Triangle,
        );
        encode_rgb(PREVIEW[0] as u32, PREVIEW[1] as u32, rgb.as_raw())
    })))
}
