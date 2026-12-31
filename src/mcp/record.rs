//! `record_view`: the 3D view over time, answered as one contact sheet (and
//! saved as a GIF or numbered PNGs). The UI thread only asks the GPU for a
//! copy of a frame when one is due; a worker thread waits for it, scales it
//! down and makes the files. The web has no threads: it scales on its own.

#[cfg(target_arch = "wasm32")]
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, TryRecvError};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

use image::{imageops, Rgba, RgbaImage};
use rustudio_core::time::{Duration, Instant};
use serde_json::{json, Value as J};

use super::exec::{base64, num, path_arg};
use super::server::ToolResult;
use super::{Op, Step};
use crate::app::Editor;

/// The sheet fits in a square of this many pixels: its width on a landscape
/// view, and about what an agent's image reader takes without scaling again.
const SHEET: u32 = 1600;
/// Between two pictures of the sheet.
const GAP: u32 = 4;
const GAP_COLOR: Rgba<u8> = Rgba([128, 128, 128, 255]);
/// The longest side of a saved picture, so 48 of them stay under 125 MB.
const SAVED: u32 = 800;
/// Copies asked from the GPU and not yet scaled: at most this many full-size
/// pictures are in memory.
const IN_FLIGHT: usize = 4;
/// A view that draws nothing (a hidden window, another tab in front) ends the
/// recording this long after its last picture was due.
const GIVE_UP_S: f64 = 5.0;
/// Without a new picture for this long while the editor runs, the answer says
/// so. An estimate: far over the slowest view's 24 pictures a second.
const UNDRAWN_S: f64 = 1.0;
/// How long the view may take to load, and to draw at all, before the first
/// picture (as `screenshot`).
const LOAD_S: u64 = if cfg!(target_arch = "wasm32") { 12 } else { 20 };
const NOT_DRAWN: &str = "the window was hidden or minimised, or another tab was in front of the 3D view";

/// A frame's pixels on their way back from the GPU.
type Readback = Receiver<Result<(u32, u32, Vec<u8>), String>>;

/// When each picture is due: the first at once, the last at the end.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Plan {
    seconds: f64,
    frames: usize,
}

impl Plan {
    fn from_args(a: &J) -> Plan {
        Plan {
            seconds: num(a, "seconds").unwrap_or(2.0).clamp(0.1, 20.0),
            frames: num(a, "frames").unwrap_or(12.0).round().clamp(1.0, 48.0) as usize,
        }
    }

    fn due(&self, i: usize) -> f64 {
        if self.frames < 2 {
            return 0.0;
        }
        self.seconds * i as f64 / (self.frames - 1) as f64
    }

    /// The picture to wait for after taking one at `t` while `next` was
    /// waited for. The ones whose time has passed meanwhile are left out: a
    /// slow machine gives fewer pictures, not a burst of late ones.
    fn after(&self, next: usize, t: f64) -> usize {
        (next + 1..self.frames).find(|&i| self.due(i) > t).unwrap_or(self.frames)
    }
}

/// Which picture is on the view: whose (None: the main view), a number that
/// changes when it is drawn again, and its size.
type Stamp = (Option<u64>, u64, [u32; 2]);

/// Tells the pictures really drawn from the editor's ticks: a hidden window
/// still runs Play and MCP, over the last picture it drew.
struct Drawn {
    last: Option<Stamp>,
    /// Pictures drawn since the call.
    count: u32,
    /// When the last one was seen, and the longest wait for one, in seconds.
    at: f64,
    longest: f64,
}

impl Drawn {
    fn new(last: Option<Stamp>) -> Drawn {
        Drawn { last, count: 0, at: 0.0, longest: 0.0 }
    }

    /// One tick at `now`; `stamp` is None when the view isn't drawn.
    fn tick(&mut self, stamp: Option<Stamp>, now: f64) {
        if stamp.is_some() && stamp != self.last {
            self.last = stamp;
            self.count += 1;
            self.at = now;
        } else {
            // (only here: a slow frame has no tick before its picture)
            self.longest = self.longest.max(now - self.at);
        }
    }
}

/// Where the pictures are saved too.
#[derive(Clone, Debug, PartialEq)]
enum Save {
    Gif(PathBuf),
    Folder(PathBuf),
}

impl Save {
    fn from_args(a: &J) -> Result<Option<Save>, String> {
        if a.get("path").is_none_or(J::is_null) {
            return Ok(None);
        }
        let p = path_arg(a, "path")?;
        match p.extension() {
            None => Ok(Some(Save::Folder(p))),
            Some(e) if e.eq_ignore_ascii_case("gif") => Ok(Some(Save::Gif(p))),
            Some(_) => Err("\"path\" must end in .gif, or have no extension for a folder of PNGs".into()),
        }
    }

    /// Refuses what couldn't be saved, before recording rather than after.
    fn prepare(&self, frames: usize) -> Result<(), String> {
        match self {
            Save::Gif(p) => match p.parent() {
                Some(d) if !d.is_dir() => Err(format!("{} is not a folder", d.display())),
                _ => Ok(()),
            },
            Save::Folder(d) => {
                if let Some(p) = (0..frames).map(|i| picture_path(d, i)).find(|p| p.exists()) {
                    return Err(format!("{} already exists; use a fresh folder", p.display()));
                }
                std::fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))
            }
        }
    }
}

fn picture_path(dir: &Path, i: usize) -> PathBuf {
    dir.join(format!("{i:04}.png"))
}

/// `w`x`h` scaled down (never up) to fit in `max_w`x`max_h`.
fn fit(w: u32, h: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    let k = (max_w as f64 / w as f64).min(max_h as f64 / h as f64).min(1.0);
    (((w as f64 * k).round() as u32).max(1), ((h as f64 * k).round() as u32).max(1))
}

/// The sheet's grid: the fewest columns (the biggest pictures) with which
/// `frames` pictures of a `w`x`h` view fit in SHEET x SHEET.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Layout {
    columns: u32,
    cell: (u32, u32),
}

impl Layout {
    fn new(frames: usize, w: u32, h: u32) -> Layout {
        let n = frames.max(1) as u32;
        let at = |columns: u32| {
            let cell_w = (SHEET - GAP * (columns - 1)) / columns;
            Layout { columns, cell: fit(w, h, cell_w, SHEET) }
        };
        (1..=n).map(at).find(|l| l.size(frames).1 <= SHEET).unwrap_or_else(|| at(n))
    }

    fn rows(&self, frames: usize) -> u32 {
        (frames as u32).div_ceil(self.columns)
    }

    fn size(&self, frames: usize) -> (u32, u32) {
        let side = |n: u32, len: u32| n * len + n.saturating_sub(1) * GAP;
        (side(self.columns.min(frames as u32), self.cell.0), side(self.rows(frames), self.cell.1))
    }

    /// The top left corner of picture `i`.
    fn origin(&self, i: usize) -> (u32, u32) {
        let i = i as u32;
        (i % self.columns * (self.cell.0 + GAP), i / self.columns * (self.cell.1 + GAP))
    }
}

/// How long each picture of the GIF stays, in hundredths of a second (the
/// format's unit): from the measured times, the rounding not adding up, and
/// the last one as long as the one before. Viewers play less than 2 as 10.
fn gif_delays(times: &[f64]) -> Vec<u32> {
    let cs: Vec<i64> = times.iter().map(|t| (t * 100.0).round() as i64).collect();
    let mut out: Vec<u32> = cs.windows(2).map(|w| (w[1] - w[0]).max(2) as u32).collect();
    out.push(out.last().copied().unwrap_or(100));
    out
}

/// The scaled pictures, and what is made of them.
struct Album {
    frames: usize,
    save: Option<Save>,
    layout: Option<Layout>,
    view: (u32, u32),
    /// The size pictures are kept at: a sheet cell, or more when saved.
    kept: (u32, u32),
    shots: Vec<(f64, RgbaImage)>,
    error: Option<String>,
}

impl Album {
    fn new(frames: usize, save: Option<Save>) -> Album {
        Album { frames, save, layout: None, view: (0, 0), kept: (0, 0), shots: Vec::new(), error: None }
    }

    fn add(&mut self, t: f64, pixels: Result<(u32, u32, Vec<u8>), String>) {
        let (w, h, mut rgba) = match pixels {
            Ok(p) => p,
            Err(e) => {
                self.error.get_or_insert(e);
                return;
            }
        };
        for px in rgba.chunks_exact_mut(4) {
            px[3] = 255;
        }
        let Some(img) = RgbaImage::from_raw(w, h, rgba) else {
            self.error.get_or_insert("The view's pixels didn't make an image".into());
            return;
        };
        if self.layout.is_none() {
            let layout = Layout::new(self.frames, w, h);
            self.layout = Some(layout);
            self.view = (w, h);
            self.kept = layout.cell;
            if self.save.is_some() {
                self.kept = layout.cell.max(fit(w, h, SAVED, SAVED));
            }
        }
        self.shots.push((t, scaled(&img, self.kept)));
    }

    /// The answer; `about` holds what the editor knows (mode, side in view).
    fn finish(self, mut about: J) -> ToolResult {
        let Some(layout) = self.layout else {
            return ToolResult::error(self.error.unwrap_or_else(|| "The 3D view drew no frame to record".into()));
        };
        let n = self.shots.len();
        let (sw, sh) = layout.size(n);
        let mut sheet = RgbaImage::from_pixel(sw, sh, GAP_COLOR);
        for (i, (_, img)) in self.shots.iter().enumerate() {
            let (x, y) = layout.origin(i);
            imageops::replace(&mut sheet, &scaled(img, layout.cell), x as i64, y as i64);
        }
        let mut png = std::io::Cursor::new(Vec::new());
        if let Err(e) = sheet.write_to(&mut png, image::ImageFormat::Png) {
            return ToolResult::error(format!("PNG: {e}"));
        }
        about["times_s"] = self.shots.iter().map(|(t, _)| (t * 1000.0).round() / 1000.0).collect();
        about["frame_size"] = json!([layout.cell.0, layout.cell.1]);
        about["view_size"] = json!([self.view.0, self.view.1]);
        about["columns"] = json!(layout.columns.min(n as u32));
        about["rows"] = json!(layout.rows(n));
        about["frames_asked"] = json!(self.frames);
        about["frames_taken"] = json!(n);
        if n < self.frames && about.get("note").is_none() {
            about["note"] = json!(format!("The machine couldn't keep up: {n} of {} frames taken; times_s says when", self.frames));
        }
        if let Some(e) = self.error {
            about["read_error"] = json!(e);
        }
        if let Some(save) = &self.save {
            match write_files(save, &self.shots) {
                Ok(()) => {
                    let (Save::Gif(p) | Save::Folder(p)) = save;
                    about["saved"] = json!(p.display().to_string());
                    about["saved_size"] = json!([self.kept.0, self.kept.1]);
                }
                Err(e) => about["save_error"] = json!(e),
            }
        }
        ToolResult {
            content: vec![
                json!({ "type": "image", "data": base64(png.get_ref()), "mimeType": "image/png" }),
                json!({ "type": "text", "text": about.to_string() }),
            ],
            is_error: false,
        }
    }
}

/// `img` at exactly `size`: a view resized while recording is fitted in,
/// centred on black.
fn scaled(img: &RgbaImage, size: (u32, u32)) -> RgbaImage {
    if img.dimensions() == size {
        return img.clone();
    }
    let (mut w, mut h) = fit(img.width(), img.height(), size.0, size.1);
    if w + 1 >= size.0 && h + 1 >= size.1 {
        // The same shape: `size` was rounded to whole pixels.
        (w, h) = size;
    }
    let small = imageops::thumbnail(img, w, h);
    if (w, h) == size {
        return small;
    }
    let mut out = RgbaImage::from_pixel(size.0, size.1, Rgba([0, 0, 0, 255]));
    imageops::replace(&mut out, &small, ((size.0 - w) / 2) as i64, ((size.1 - h) / 2) as i64);
    out
}

fn write_files(save: &Save, shots: &[(f64, RgbaImage)]) -> Result<(), String> {
    match save {
        Save::Folder(dir) => shots.iter().enumerate().try_for_each(|(i, (_, img))| {
            let p = picture_path(dir, i);
            img.save(&p).map_err(|e| format!("{}: {e}", p.display()))
        }),
        Save::Gif(p) => {
            use image::codecs::gif::{GifEncoder, Repeat};
            let failed = |e: image::ImageError| format!("{}: {e}", p.display());
            let mut bytes = Vec::new();
            // (speed 10 of 1..30: the encoder's own recommended middle)
            let mut gif = GifEncoder::new_with_speed(&mut bytes, 10);
            gif.set_repeat(Repeat::Infinite).map_err(failed)?;
            let times: Vec<f64> = shots.iter().map(|(t, _)| *t).collect();
            for ((_, img), cs) in shots.iter().zip(gif_delays(&times)) {
                let delay = image::Delay::from_numer_denom_ms(cs * 10, 1);
                gif.encode_frame(image::Frame::from_parts(img.clone(), 0, 0, delay)).map_err(failed)?;
            }
            drop(gif);
            std::fs::write(p, bytes).map_err(|e| format!("{}: {e}", p.display()))
        }
    }
}

/// Copies on their way to the album, on a worker thread.
#[cfg(not(target_arch = "wasm32"))]
struct Worker {
    /// None once everything was handed over.
    jobs: Option<std::sync::mpsc::Sender<Job>>,
    in_flight: Arc<AtomicUsize>,
    answer: Receiver<ToolResult>,
}

#[cfg(not(target_arch = "wasm32"))]
enum Job {
    Frame(f64, Readback),
    /// Without it (the call was given up), nothing is made or saved.
    End(J),
}

#[cfg(not(target_arch = "wasm32"))]
impl Worker {
    fn start(mut album: Album) -> Result<Worker, String> {
        let (jobs, rx) = std::sync::mpsc::channel();
        let (tx, answer) = std::sync::mpsc::channel();
        let in_flight = Arc::new(AtomicUsize::new(0));
        let left = in_flight.clone();
        std::thread::Builder::new()
            .name("rustudio-record".into())
            .spawn(move || {
                for job in rx {
                    match job {
                        Job::Frame(t, readback) => {
                            album.add(t, readback.recv().unwrap_or_else(|_| Err("GPU readback cancelled".into())));
                            left.fetch_sub(1, Ordering::AcqRel);
                        }
                        Job::End(about) => {
                            let _ = tx.send(album.finish(about));
                            return;
                        }
                    }
                }
            })
            .map_err(|e| format!("The recording thread didn't start: {e}"))?;
        Ok(Worker { jobs: Some(jobs), in_flight, answer })
    }

    fn in_flight(&self) -> usize {
        self.in_flight.load(Ordering::Acquire)
    }

    fn frame(&mut self, t: f64, readback: Readback) {
        if let Some(jobs) = &self.jobs {
            self.in_flight.fetch_add(1, Ordering::AcqRel);
            let _ = jobs.send(Job::Frame(t, readback));
        }
    }

    fn end(&mut self, about: J) {
        if let Some(jobs) = self.jobs.take() {
            let _ = jobs.send(Job::End(about));
        }
    }

    fn poll(&mut self) -> Option<ToolResult> {
        match self.answer.try_recv() {
            Ok(r) => Some(r),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(ToolResult::error("The recording thread stopped")),
        }
    }
}

/// The same on the web, one picture a tick on the only thread.
#[cfg(target_arch = "wasm32")]
struct Worker {
    album: Option<Album>,
    waiting: VecDeque<(f64, Readback)>,
    about: Option<J>,
}

#[cfg(target_arch = "wasm32")]
impl Worker {
    fn start(album: Album) -> Result<Worker, String> {
        Ok(Worker { album: Some(album), waiting: VecDeque::new(), about: None })
    }

    fn in_flight(&self) -> usize {
        self.waiting.len()
    }

    fn frame(&mut self, t: f64, readback: Readback) {
        self.waiting.push_back((t, readback));
    }

    fn end(&mut self, about: J) {
        self.about = Some(about);
    }

    fn poll(&mut self) -> Option<ToolResult> {
        if let Some((t, readback)) = self.waiting.front() {
            let pixels = match readback.try_recv() {
                Ok(p) => p,
                Err(TryRecvError::Empty) => return None,
                Err(TryRecvError::Disconnected) => Err("GPU readback cancelled".into()),
            };
            self.album.as_mut()?.add(*t, pixels);
            self.waiting.pop_front();
            return None;
        }
        let about = self.about.take()?;
        Some(self.album.take()?.finish(about))
    }
}

/// A recording under way.
pub(crate) struct Recording {
    plan: Plan,
    worker: Worker,
    asked: Instant,
    drawn: Drawn,
    /// `Drawn::count` at the last copy.
    copied: u32,
    /// When the first picture was taken, and the mode then.
    started: Option<(Instant, J)>,
    settled: bool,
    next: usize,
    ended: bool,
}

impl Editor {
    pub(super) fn mcp_record_view(&mut self, a: &J) -> Result<Step, String> {
        let plan = Plan::from_args(a);
        let save = Save::from_args(a)?;
        if let Some(save) = &save {
            if cfg!(target_arch = "wasm32") {
                return Err("\"path\" is not available on the web".into());
            }
            save.prepare(plan.frames)?;
        }
        let worker = Worker::start(Album::new(plan.frames, save))?;
        let rec = Recording {
            plan,
            worker,
            asked: Instant::now(),
            drawn: Drawn::new(self.mcp_record_stamp()),
            copied: 0,
            started: None,
            settled: false,
            next: 0,
            ended: false,
        };
        // (the load wait, the recording, and the files)
        Ok(Step::Wait(Op::Record(Box::new(rec)), Duration::from_secs_f64(plan.seconds + 50.0)))
    }

    fn mcp_record_mode(&self) -> J {
        let client = self.mcp_front_client();
        let view = if client.is_some() { "client" } else { self.mcp_view().unwrap_or("edit") };
        let mut mode = json!({ "mode": self.mcp_mode(), "view": view });
        if let Some(c) = client.filter(|_| self.game.play.as_ref().is_some_and(|p| p.client_count > 1)) {
            mode["client"] = json!(c.name);
        }
        mode
    }

    /// The picture on the view in front, None when it isn't drawn.
    /// (`frame_no` alone won't do: a hidden window's ticks count in it.)
    fn mcp_record_stamp(&self) -> Option<Stamp> {
        match self.mcp_front_client() {
            Some(c) => Some((Some(c.client_id), c.painted_frames as u64, c.last_paint_size)),
            None => self.hud.viewport_drawn.then_some((None, self.game.frame_no, [0; 2])),
        }
    }

    /// Asks for a copy of the view in front, as last drawn.
    fn mcp_record_readback(&mut self) -> Option<Readback> {
        // (the frame's commands are submitted before the copy)
        rustudio_render::render_thread::wait();
        self.mcp_read_view(|r, rs| r.read_frame_async(rs))
    }

    pub(super) fn mcp_poll_record(&mut self, ctx: &egui::Context, rec: &mut Recording) -> Option<ToolResult> {
        // Never submit GPU readback commands while iOS or Android is
        // suspended with no surface.
        if self.app_suspended {
            return None;
        }
        ctx.request_repaint();
        // The copies asked before come back while the device is polled.
        if let Some(rs) = self.game.render_state.as_ref() {
            let _ = rs.device.poll(egui_wgpu::wgpu::PollType::Poll);
        }
        if let Some(r) = rec.worker.poll() {
            return Some(r);
        }
        if rec.ended {
            return None;
        }
        rec.drawn.tick(self.mcp_record_stamp(), rec.asked.elapsed().as_secs_f64());
        if rec.started.is_none() {
            let waiting = rec.asked.elapsed() < Duration::from_secs(LOAD_S);
            // As screenshot: two frames drawn after the call, then the load.
            if rec.drawn.count < 2 {
                return (!waiting).then(|| ToolResult::error(format!("The 3D view drew nothing to record: {NOT_DRAWN}")));
            }
            rec.settled = self.mcp_view_ready();
            if !rec.settled && waiting {
                return None;
            }
        }
        let t = rec.started.as_ref().map_or(0.0, |(at, _)| at.elapsed().as_secs_f64());
        let due = t >= rec.plan.due(rec.next) && rec.drawn.count != rec.copied && rec.worker.in_flight() < IN_FLIGHT;
        if due {
            let Some(readback) = self.mcp_record_readback() else {
                return Some(ToolResult::error("No rendered 3D view to record (open a place so the 3D view is visible)."));
            };
            if rec.started.is_none() {
                rec.started = Some((Instant::now(), self.mcp_record_mode()));
                rec.drawn.longest = 0.0;
            }
            rec.worker.frame(t, readback);
            rec.copied = rec.drawn.count;
            rec.next = rec.plan.after(rec.next, t);
        }
        if rec.next >= rec.plan.frames || t > rec.plan.seconds + GIVE_UP_S {
            let (_, mut about) = rec.started.clone()?;
            let now = self.mcp_record_mode();
            if about != now {
                about["at_the_end"] = now;
            }
            if !rec.settled {
                about["not_loaded"] = json!("recorded before everything in sight had loaded");
            }
            if rec.drawn.longest > UNDRAWN_S {
                about["note"] = json!(format!(
                    "The 3D view drew nothing for {:.1} s ({NOT_DRAWN}): what moved then isn't in the frames; times_s says when each was taken",
                    rec.drawn.longest
                ));
            }
            rec.worker.end(about);
            rec.ended = true;
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The times pictures are taken at when the window draws every `step` s.
    fn taken(plan: Plan, step: f64) -> Vec<f64> {
        let (mut out, mut next, mut t) = (Vec::new(), 0, 0.0);
        while next < plan.frames {
            if t >= plan.due(next) {
                out.push(t);
                next = plan.after(next, t);
            }
            t += step;
        }
        out
    }

    #[test]
    fn pictures_are_evenly_spaced_from_the_start_to_the_end() {
        let plan = Plan { seconds: 2.0, frames: 5 };
        assert_eq!((0..5).map(|i| plan.due(i)).collect::<Vec<_>>(), [0.0, 0.5, 1.0, 1.5, 2.0]);
        assert_eq!(taken(plan, 0.125), [0.0, 0.5, 1.0, 1.5, 2.0]);
        assert_eq!(taken(Plan { seconds: 2.0, frames: 1 }, 0.1), [0.0]);
    }

    #[test]
    fn a_slow_machine_skips_pictures_and_still_takes_the_last() {
        // A frame every 0.75 s: 0.5 is taken late, 1.0 waits for 1.5, and
        // what is due at 2.0 comes with the first frame after it.
        let plan = Plan { seconds: 2.0, frames: 5 };
        assert_eq!(taken(plan, 0.75), [0.0, 0.75, 1.5, 2.25]);
        // One long stall: one picture after it, not one for each missed.
        assert_eq!(plan.after(1, 1.75), 4);
        assert_eq!(taken(plan, 10.0), [0.0, 10.0]);
    }

    #[test]
    fn a_hidden_window_draws_no_new_picture() {
        let mut d = Drawn::new(Some((None, 7, [0; 2])));
        d.tick(Some((None, 7, [0; 2])), 0.0);
        assert_eq!(d.count, 0, "the picture from before the call");
        d.tick(Some((None, 8, [0; 2])), 0.1);
        d.tick(Some((None, 8, [0; 2])), 0.2);
        assert_eq!(d.count, 1);
        // Hidden for 3 s: ticks, no picture.
        for i in 0..=30 {
            d.tick(None, 0.2 + i as f64 * 0.1);
        }
        assert_eq!(d.count, 1);
        assert!(d.longest > UNDRAWN_S, "{}", d.longest);
        // A slow frame isn't a hidden window: its picture is the next tick.
        let mut slow = Drawn::new(None);
        slow.tick(Some((None, 1, [0; 2])), 4.0);
        slow.tick(Some((None, 2, [0; 2])), 8.0);
        assert_eq!((slow.count, slow.longest), (2, 0.0));
    }

    #[test]
    fn hidden_ticks_do_not_count_as_pictures() {
        let ctx = egui::Context::default();
        let mut app = crate::app::RustudioApp::new_in(&ctx, None, None, None, crate::app::Harness::test_empty(), false);
        let ed = &mut app.ed;
        // As a drawn frame, then as `hidden_tick`, leave them.
        (ed.game.frame_no, ed.hud.viewport_drawn) = (5, true);
        let Step::Wait(mut op, _) = ed.mcp_call(&ctx, "record_view", &json!({})) else { panic!("expected a recording") };
        ed.hud.viewport_drawn = false;
        for _ in 0..5 {
            ed.game.frame_no += 1;
            assert!(ed.mcp_poll(&mut op, &ctx).is_none());
        }
        let Op::Record(rec) = &op else { panic!("expected a recording") };
        assert_eq!(rec.drawn.count, 0);
        // Shown again.
        ed.game.frame_no += 1;
        ed.hud.viewport_drawn = true;
        assert!(ed.mcp_poll(&mut op, &ctx).is_none());
        let Op::Record(rec) = &op else { panic!("expected a recording") };
        assert_eq!(rec.drawn.count, 1);
    }

    #[test]
    fn arguments_have_defaults_and_limits() {
        assert_eq!(Plan::from_args(&json!({})), Plan { seconds: 2.0, frames: 12 });
        assert_eq!(Plan::from_args(&json!({ "seconds": 500, "frames": 500 })), Plan { seconds: 20.0, frames: 48 });
        assert_eq!(Plan::from_args(&json!({ "seconds": -1, "frames": 0 })), Plan { seconds: 0.1, frames: 1 });

        assert_eq!(Save::from_args(&json!({ "path": null })), Ok(None));
        assert!(Save::from_args(&json!({ "path": "out.gif" })).is_err(), "relative");
        let dir = std::env::temp_dir();
        let arg = |name: &str| Save::from_args(&json!({ "path": dir.join(name).to_str().unwrap() }));
        assert_eq!(arg("a.GIF"), Ok(Some(Save::Gif(dir.join("a.GIF")))));
        assert_eq!(arg("shots"), Ok(Some(Save::Folder(dir.join("shots")))));
        assert!(arg("a.mp4").is_err());
    }

    #[test]
    fn the_sheet_fits_and_its_pictures_do_not_overlap() {
        assert_eq!(Layout::new(12, 1920, 1080), Layout { columns: 3, cell: (530, 298) });
        assert_eq!(Layout::new(1, 1920, 1080), Layout { columns: 1, cell: (1600, 900) });
        // A small view isn't enlarged.
        assert_eq!(Layout::new(1, 320, 200).cell, (320, 200));
        for frames in 1..=48 {
            for (w, h) in [(1920, 1080), (863, 675), (400, 900), (3840, 1000), (60, 40)] {
                let l = Layout::new(frames, w, h);
                let (sw, sh) = l.size(frames);
                assert!(sw <= SHEET && sh <= SHEET, "{frames} of {w}x{h}: {sw}x{sh}");
                assert!(l.columns * l.rows(frames) >= frames as u32);
                let (x, y) = l.origin(frames - 1);
                assert!(x + l.cell.0 <= sw && y + l.cell.1 <= sh);
            }
        }
        let l = Layout { columns: 3, cell: (100, 50) };
        assert_eq!((l.origin(2), l.origin(3)), ((208, 0), (0, 54)));
        // Fewer pictures than planned: only the rows they fill.
        assert_eq!((l.rows(4), l.size(4), l.size(2)), (2, (308, 104), (204, 50)));
    }

    #[test]
    fn the_gif_keeps_the_measured_delays() {
        assert_eq!(gif_delays(&[0.0, 0.333, 0.667, 1.0]), [33, 34, 33, 33]);
        assert_eq!(gif_delays(&[0.0, 0.004, 0.5]), [2, 50, 50]);
        assert_eq!(gif_delays(&[0.0]), [100]);
    }

    #[test]
    fn rounding_a_picture_leaves_no_black_edge() {
        let img = RgbaImage::from_pixel(963, 613, Rgba([255; 4]));
        let cell = Layout::new(12, 963, 613).cell;
        assert_eq!(cell, (530, 337));
        assert!(scaled(&img, cell).pixels().all(|p| p.0 == [255; 4]));
    }

    #[test]
    fn an_album_makes_the_sheet_and_the_files() {
        let dir = std::env::temp_dir().join(format!("rustudio-record-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let save = Save::Folder(dir.clone());
        save.prepare(3).unwrap();
        let mut album = Album::new(3, Some(save.clone()));
        let solid = |w: u32, h: u32, c: [u8; 3]| Ok((w, h, [c[0], c[1], c[2], 0].repeat((w * h) as usize)));
        album.add(0.0, solid(80, 40, [255, 0, 0]));
        // The view was resized between the two.
        album.add(0.5, solid(40, 40, [0, 255, 0]));
        let gif = dir.join("a.gif");
        write_files(&Save::Gif(gif.clone()), &album.shots).unwrap();
        let r = album.finish(json!({ "mode": "edit" }));
        assert!(!r.is_error);
        let about: J = serde_json::from_str(r.content[1]["text"].as_str().unwrap()).unwrap();
        assert_eq!(about["times_s"], json!([0.0, 0.5]));
        assert_eq!((&about["columns"], &about["rows"]), (&json!(1), &json!(2)));
        assert_eq!((&about["frames_asked"], &about["frames_taken"]), (&json!(3), &json!(2)));
        assert!(about["note"].is_string());
        let second = image::open(picture_path(&dir, 1)).unwrap().to_rgba8();
        assert_eq!(second.dimensions(), (80, 40));
        assert_eq!((second.get_pixel(2, 20).0, second.get_pixel(40, 20).0), ([0, 0, 0, 255], [0, 255, 0, 255]));
        assert_eq!(&std::fs::read(&gif).unwrap()[..6], b"GIF89a");
        assert!(save.prepare(3).is_err(), "earlier pictures aren't replaced");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
