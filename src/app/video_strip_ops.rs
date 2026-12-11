//! The filmstrip: small pictures of a video laid along a timeline -- under
//! the editor's waveform, and inside a video clip on a Multi Edits track.
//!
//! One service for the whole app, keyed by the source file, so two tabs on
//! one video (or a tab and a timeline clip) share every tile. The drawing
//! code asks for the tiles it needs this frame (`want`) and paints whatever
//! the cache holds; `tick_video_strips` then sends what is missing to one
//! decode worker per source, newest request wins, and `drain_video_strips`
//! uploads finished tiles under the frame budget.
//!
//! A tile shows the picture at its left edge -- or, when a keyframe is no
//! further back than the tile is wide, that keyframe: one decoded picture
//! instead of a run from the keyframe, which on a long-GOP camera file is the
//! difference between a strip that fills at once and one that crawls.
//!
//! Tiles sit on a grid whose spacing doubles from one frame upward (one
//! frame, two, four ...), so scrolling and most zoom steps reuse what is
//! already cached instead of asking for a fresh set of slightly different
//! times.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::app::WavesPreviewer;

/// The editor's strip height, in points: a picture you can recognise a shot
/// by, without taking room the waveform needs.
pub(crate) const VIDEO_STRIP_H: f32 = 40.0;

/// The narrowest and widest a tile is drawn, in points, whatever the source's
/// shape: a 9:16 phone clip would otherwise give tiles too thin to read and a
/// 2.39:1 scope one tiles that cover a whole bar.
const MIN_TILE_W: f32 = 24.0;
const MAX_TILE_W: f32 = 160.0;

/// More tiles than this in one view means the grid is wrong (a zero span from
/// a degenerate zoom); stop rather than ask for thousands.
const MAX_TILES_PER_VIEW: usize = 256;

/// A source nobody has drawn for this long gives its worker (and its open
/// decoder) back.
const IDLE_WORKER_SECS: u64 = 30;

/// A tile: when it starts on the grid, at what pixel height.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct TileKey {
    pub micros: i64,
    pub h_px: u32,
}

#[derive(Clone, Copy, Debug)]
struct TileRequest {
    key: TileKey,
    secs: f64,
    /// How far back a keyframe may be and still stand in for `secs`.
    settle_secs: f64,
}

enum StripMsg {
    Tile {
        path: PathBuf,
        key: TileKey,
        image: Option<Arc<egui::ColorImage>>,
    },
    Failed {
        path: PathBuf,
        reason: String,
    },
}

struct StripWorker {
    tx: Sender<Vec<TileRequest>>,
    generation: Arc<AtomicU64>,
    shutdown: Arc<AtomicBool>,
    handle: std::thread::JoinHandle<()>,
    last_wanted: Instant,
    /// The keys the last request asked for, in order.
    sent: Vec<TileKey>,
}

impl Drop for StripWorker {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Relaxed);
    }
}

struct CachedTile {
    /// `None`: the decoder had no picture there (past the end, a damaged
    /// sample). Remembered so the strip does not ask again every frame.
    texture: Option<egui::TextureHandle>,
    last_used: u64,
}

pub(crate) struct VideoStripService {
    tx: Sender<StripMsg>,
    rx: Receiver<StripMsg>,
    workers: HashMap<PathBuf, StripWorker>,
    cache: HashMap<(PathBuf, TileKey), CachedTile>,
    inflight: HashSet<(PathBuf, TileKey)>,
    failed: HashMap<PathBuf, String>,
    /// What the drawing code asked for this frame, per source.
    wanted: HashMap<PathBuf, Vec<TileRequest>>,
    /// Frames counted for the cache's least-recently-used order.
    clock: u64,
}

impl Default for VideoStripService {
    fn default() -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            tx,
            rx,
            workers: HashMap::new(),
            cache: HashMap::new(),
            inflight: HashSet::new(),
            failed: HashMap::new(),
            wanted: HashMap::new(),
            clock: 0,
        }
    }
}

/// The spacing of the tile grid for a tile `tile_w_secs` wide: the frame
/// time doubled until it is at least that.
pub(crate) fn tile_span_secs(tile_w_secs: f64, frame_secs: f64) -> f64 {
    let frame_secs = if frame_secs.is_finite() && frame_secs > 0.0 {
        frame_secs
    } else {
        1.0 / 30.0
    };
    if !tile_w_secs.is_finite() || tile_w_secs <= frame_secs {
        return frame_secs;
    }
    let doublings = (tile_w_secs / frame_secs).log2().ceil().clamp(0.0, 40.0);
    frame_secs * doublings.exp2()
}

/// What one strip on screen shows.
pub(crate) struct StripView<'a> {
    pub path: &'a Path,
    /// Source time at `rect.left()`.
    pub start_secs: f64,
    pub secs_per_pt: f64,
    /// The picture's width over its height.
    pub aspect: f32,
    pub frame_secs: f64,
    pub duration_secs: f64,
}

impl VideoStripService {
    /// Paint the strip into `rect`, note the tiles it lacks, and take a click.
    /// Returns the source time under a click, if there was one.
    pub(crate) fn draw(
        &mut self,
        ui: &mut egui::Ui,
        rect: egui::Rect,
        view: &StripView<'_>,
        id: impl std::hash::Hash,
    ) -> Option<f64> {
        let response = ui.interact(rect, egui::Id::new(id), egui::Sense::click());
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 3.0, egui::Color32::from_rgb(12, 13, 16));
        let clicked = response
            .interact_pointer_pos()
            .filter(|_| response.clicked())
            .map(|pos| view.start_secs + f64::from(pos.x - rect.left()) * view.secs_per_pt);
        if let Some(reason) = self.failed.get(view.path) {
            painter.text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                "no filmstrip",
                egui::FontId::proportional(10.0),
                egui::Color32::from_rgb(150, 130, 110),
            );
            response.on_hover_text(reason.clone());
            return clicked;
        }
        self.paint(
            &painter,
            rect.shrink2(egui::vec2(0.0, 2.0)),
            view,
            ui.ctx().pixels_per_point(),
            egui::Color32::WHITE,
        );
        response
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text("Click to move the playhead here");
        clicked
    }

    /// Paint tiles into `rect` (clipped by `painter`) with `tint`, and note
    /// the ones missing. Takes no input: a Multi Edits clip under it owns the
    /// pointer.
    pub(crate) fn paint(
        &mut self,
        painter: &egui::Painter,
        rect: egui::Rect,
        view: &StripView<'_>,
        pixels_per_point: f32,
        tint: egui::Color32,
    ) {
        if self.failed.contains_key(view.path)
            || !(view.secs_per_pt.is_finite() && view.secs_per_pt > 0.0)
            || rect.width() < 1.0
        {
            return;
        }
        let painter = painter.with_clip_rect(painter.clip_rect().intersect(rect));
        let h_pt = rect.height().max(1.0);
        let h_px = ((h_pt * pixels_per_point).round() as u32).max(8);
        let aspect = if view.aspect.is_finite() && view.aspect > 0.0 {
            view.aspect
        } else {
            16.0 / 9.0
        };
        let tile_w_pt = (h_pt * aspect).clamp(MIN_TILE_W, MAX_TILE_W);
        let span = tile_span_secs(f64::from(tile_w_pt) * view.secs_per_pt, view.frame_secs);
        let end_secs = view.start_secs + f64::from(rect.width()) * view.secs_per_pt;
        let end_secs = if view.duration_secs > 0.0 {
            end_secs.min(view.duration_secs)
        } else {
            end_secs
        };
        let first = (view.start_secs.max(0.0) / span).floor() as i64;
        let last = (end_secs / span).ceil() as i64;
        self.clock = self.clock.wrapping_add(1);
        let clock = self.clock;
        let mut requests = Vec::new();
        for k in first..last.min(first + MAX_TILES_PER_VIEW as i64) {
            let secs = k as f64 * span;
            if view.duration_secs > 0.0 && secs >= view.duration_secs {
                break;
            }
            let x0 = rect.left() + ((secs - view.start_secs) / view.secs_per_pt) as f32;
            let x1 = rect.left() + ((secs + span - view.start_secs) / view.secs_per_pt) as f32;
            let tile = egui::Rect::from_min_max(
                egui::pos2(x0, rect.top()),
                egui::pos2(x1.min(rect.right()), rect.bottom()),
            );
            let key = TileKey {
                micros: (secs * 1.0e6).round() as i64,
                h_px,
            };
            let cache_key = (view.path.to_path_buf(), key);
            match self.cache.get_mut(&cache_key) {
                Some(cached) => {
                    cached.last_used = clock;
                    if let Some(texture) = &cached.texture {
                        paint_cover(&painter, texture, tile, aspect, tint);
                    }
                }
                None => {
                    painter.rect_filled(
                        tile.shrink(0.5),
                        0.0,
                        egui::Color32::from_rgb(22, 24, 30)
                            .gamma_multiply(f32::from(tint.a()) / 255.0),
                    );
                    requests.push(TileRequest {
                        key,
                        secs,
                        settle_secs: span,
                    });
                }
            }
            // A hairline between tiles reads as film frames, not a smear.
            painter.vline(
                x0,
                rect.y_range(),
                egui::Stroke::new(1.0_f32, egui::Color32::from_black_alpha(160)),
            );
        }
        // Noted even when nothing is missing: still wanted, so the worker
        // (and its open decoder) stays.
        self.wanted
            .entry(view.path.to_path_buf())
            .or_default()
            .extend(requests);
    }

    /// Send each source's missing tiles to its worker, start workers that are
    /// needed, retire idle ones and drop the oldest tiles over the cap.
    fn tick(&mut self, cache_cap: usize, forward_walk: usize) {
        let now = Instant::now();
        let wanted = std::mem::take(&mut self.wanted);
        for (path, requests) in wanted {
            if self.failed.contains_key(&path) {
                continue;
            }
            let worker = self
                .workers
                .entry(path.clone())
                .or_insert_with(|| spawn_strip_worker(path.clone(), self.tx.clone(), forward_walk));
            worker.last_wanted = now;
            let missing: Vec<TileRequest> = requests
                .into_iter()
                .filter(|r| !self.cache.contains_key(&(path.clone(), r.key)))
                .collect();
            let keys: Vec<TileKey> = missing.iter().map(|r| r.key).collect();
            if keys.is_empty() || keys == worker.sent {
                continue;
            }
            // A new view: whatever the worker is still doing for the old one
            // is not worth finishing.
            worker.generation.fetch_add(1, Ordering::Relaxed);
            self.inflight.retain(|(p, _)| p != &path);
            for key in &keys {
                self.inflight.insert((path.clone(), *key));
            }
            worker.sent = keys;
            if worker.tx.send(missing).is_err() {
                self.inflight.retain(|(p, _)| p != &path);
            }
        }
        // A worker that died (panicked) never answers its tiles: say so once
        // and stop asking, rather than showing placeholders for ever.
        let dead: Vec<PathBuf> = self
            .workers
            .iter()
            .filter(|(_, w)| w.handle.is_finished())
            .map(|(p, _)| p.clone())
            .collect();
        for path in dead {
            self.workers.remove(&path);
            self.inflight.retain(|(p, _)| p != &path);
            self.failed
                .entry(path)
                .or_insert_with(|| "the filmstrip decoder stopped".to_string());
        }
        self.workers.retain(|_, w| {
            now.duration_since(w.last_wanted) < Duration::from_secs(IDLE_WORKER_SECS)
        });
        if self.cache.len() > cache_cap {
            let mut ages: Vec<(u64, (PathBuf, TileKey))> = self
                .cache
                .iter()
                .map(|(k, v)| (v.last_used, k.clone()))
                .collect();
            ages.sort_unstable_by_key(|(age, _)| *age);
            let excess = self.cache.len() - cache_cap;
            for (_, key) in ages.into_iter().take(excess) {
                self.cache.remove(&key);
            }
        }
    }

    /// Upload up to `limit` finished tiles. Returns whether any arrived.
    fn drain(&mut self, ctx: &egui::Context, limit: usize) -> bool {
        let mut any = false;
        for _ in 0..limit.max(1) {
            let Ok(msg) = self.rx.try_recv() else {
                break;
            };
            any = true;
            match msg {
                StripMsg::Tile { path, key, image } => {
                    // A tile from a superseded view is still a correct
                    // picture of that time: keep it, it may be scrolled back to.
                    self.inflight.remove(&(path.clone(), key));
                    let texture = image.map(|image| {
                        ctx.load_texture(
                            format!("video_strip_{}_{}_{}", path.display(), key.micros, key.h_px),
                            (*image).clone(),
                            egui::TextureOptions::LINEAR,
                        )
                    });
                    self.cache.insert(
                        (path, key),
                        CachedTile {
                            texture,
                            last_used: self.clock,
                        },
                    );
                }
                StripMsg::Failed { path, reason } => {
                    self.inflight.retain(|(p, _)| p != &path);
                    self.workers.remove(&path);
                    self.failed.insert(path, reason);
                }
            }
        }
        any
    }

    pub(crate) fn has_failed(&self, path: &Path) -> bool {
        self.failed.contains_key(path)
    }

    #[cfg(feature = "kittest")]
    pub(crate) fn cached_pictures(&self, path: &Path) -> usize {
        self.cache
            .iter()
            .filter(|((p, _), tile)| p == path && tile.texture.is_some())
            .count()
    }
}

/// Fill `tile` with `texture`, cropping top and bottom so the picture keeps
/// its shape however wide the tile is.
fn paint_cover(
    painter: &egui::Painter,
    texture: &egui::TextureHandle,
    tile: egui::Rect,
    aspect: f32,
    tint: egui::Color32,
) {
    let w = tile.width().max(1.0);
    let h = tile.height().max(1.0);
    let image_w_at_h = h * aspect;
    let uv = if w > image_w_at_h {
        // Wider than the picture: show its middle band.
        let shown = (image_w_at_h / w).clamp(0.05, 1.0);
        let top = (1.0 - shown) * 0.5;
        egui::Rect::from_min_max(egui::pos2(0.0, top), egui::pos2(1.0, top + shown))
    } else {
        // Narrower (the last tile, cut by the strip's edge): its left part.
        let shown = (w / image_w_at_h).clamp(0.05, 1.0);
        egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(shown, 1.0))
    };
    painter.image(texture.id(), tile, uv, tint);
}

fn spawn_strip_worker(path: PathBuf, out: Sender<StripMsg>, forward_walk: usize) -> StripWorker {
    let (tx, rx) = mpsc::channel::<Vec<TileRequest>>();
    let generation = Arc::new(AtomicU64::new(0));
    let shutdown = Arc::new(AtomicBool::new(false));
    let worker_generation = generation.clone();
    let worker_shutdown = shutdown.clone();
    let handle = std::thread::Builder::new()
        .name("neowaves-video-strip".into())
        .spawn(move || {
            strip_worker_main(
                path,
                rx,
                out,
                worker_generation,
                worker_shutdown,
                forward_walk,
            )
        })
        .expect("spawn filmstrip worker");
    StripWorker {
        tx,
        generation,
        shutdown,
        handle,
        last_wanted: Instant::now(),
        sent: Vec::new(),
    }
}

fn strip_worker_main(
    path: PathBuf,
    rx: Receiver<Vec<TileRequest>>,
    out: Sender<StripMsg>,
    generation: Arc<AtomicU64>,
    shutdown: Arc<AtomicBool>,
    forward_walk: usize,
) {
    let mut decoder: Option<Box<dyn crate::video::VideoDecoder>> = None;
    while let Ok(mut batch) = rx.recv() {
        // Only the newest view matters.
        while let Ok(newer) = rx.try_recv() {
            batch = newer;
        }
        if shutdown.load(Ordering::Relaxed) {
            return;
        }
        let my_generation = generation.load(Ordering::Relaxed);
        if decoder.is_none() {
            match crate::video::open_video_decoder(&path) {
                Ok(opened) => decoder = Some(opened),
                Err(err) => {
                    let _ = out.send(StripMsg::Failed {
                        path,
                        reason: err.to_string(),
                    });
                    crate::ui_wake::wake_ui();
                    return;
                }
            }
        }
        let Some(dec) = decoder.as_mut() else {
            return;
        };
        for request in batch {
            if shutdown.load(Ordering::Relaxed) {
                return;
            }
            if generation.load(Ordering::Relaxed) != my_generation {
                break;
            }
            let target = match dec.keyframe_at_or_before(request.secs) {
                Some(key) if request.secs - key <= request.settle_secs => key,
                _ => request.secs,
            };
            let box_px = (request.key.h_px.saturating_mul(3), request.key.h_px);
            let image = dec
                .seek(target, forward_walk)
                .ok()
                .and_then(|()| dec.next_frame(box_px, &shutdown).ok().flatten())
                .map(|frame| frame.image);
            if out
                .send(StripMsg::Tile {
                    path: path.clone(),
                    key: request.key,
                    image,
                })
                .is_err()
            {
                return;
            }
            crate::ui_wake::wake_ui();
        }
    }
}

impl WavesPreviewer {
    /// Whether the editor shows a filmstrip under a video's waveform: the
    /// user's choice, else on everywhere but the Low tier.
    pub(crate) fn video_strip_enabled(&self) -> bool {
        self.video_strip_pref
            .unwrap_or_else(|| self.perf.video_strip_default_on())
    }

    pub(crate) fn set_video_strip_enabled(&mut self, on: bool) {
        self.video_strip_pref = Some(on);
        self.save_prefs();
    }

    /// After drawing: send what the strips lacked.
    pub(super) fn tick_video_strips(&mut self) {
        let cap = self.perf.video_strip_cache_tiles();
        let walk = self.perf.video_forward_walk_frames();
        self.video_strip.tick(cap, walk);
    }

    /// Upload finished tiles, a few a frame.
    pub(super) fn drain_video_strips(&mut self, ctx: &egui::Context) {
        let limit = self.perf.texture_uploads_per_frame();
        if self.video_strip.drain(ctx, limit) {
            ctx.request_repaint();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_grid_doubles_from_one_frame() {
        let frame = 1.0 / 25.0;
        assert_eq!(tile_span_secs(0.01, frame), frame);
        assert_eq!(tile_span_secs(frame, frame), frame);
        assert!((tile_span_secs(frame * 1.5, frame) - frame * 2.0).abs() < 1.0e-12);
        assert!((tile_span_secs(frame * 5.0, frame) - frame * 8.0).abs() < 1.0e-12);
        // Never narrower than asked, never twice as wide.
        for w in [0.07, 0.3, 1.0, 13.0, 600.0] {
            let span = tile_span_secs(w, frame);
            assert!(span >= w && span < w * 2.0 + frame, "{w} -> {span}");
        }
        // A degenerate rate falls back rather than looping.
        assert!(tile_span_secs(1.0, 0.0) >= 1.0);
        assert_eq!(tile_span_secs(f64::NAN, frame), frame);
    }
}
