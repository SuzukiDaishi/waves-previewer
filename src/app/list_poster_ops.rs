//! The larger picture a video row shows when the pointer rests on its Art
//! cell.
//!
//! The list thumbnail is 40 px -- enough to tell clips apart, not enough to
//! see what is in one. Hovering asks for a [`LIST_HOVER_POSTER_PX`] first
//! frame, decoded on a worker thread (opening a decoder reads the file, which
//! the UI thread must never do). One decode runs at a time; a hover that
//! moves on while it runs is served next. Results stay in a small cache of
//! textures, so going back to a row already seen costs nothing.

use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;

use super::loading_ops::{poll_job, JobPoll};

/// Long edge of the hover picture, in pixels.
pub(super) const LIST_HOVER_POSTER_PX: u32 = 240;

/// Hover pictures kept as textures. At 240 px that is well under 10 MB.
const LIST_HOVER_POSTER_CACHE: usize = 24;

#[derive(Default)]
pub(super) struct HoverPosterState {
    /// Most recent last.
    cache: VecDeque<(PathBuf, egui::TextureHandle)>,
    /// Paths with no picture to show (no video track, no decoder for it).
    failed: HashSet<PathBuf>,
    inflight: Option<(PathBuf, Receiver<Option<egui::ColorImage>>)>,
    /// The path the pointer is on now, served once the running decode ends.
    wanted: Option<PathBuf>,
}

/// What the Art cell's tooltip can show for a row.
pub(super) enum HoverPoster {
    Ready(egui::TextureHandle),
    Loading,
    Unavailable,
}

impl super::WavesPreviewer {
    /// Whether hover pictures are worth decoding on this machine: the same
    /// gate as the list's video thumbnails, which are off on the Low tier and
    /// on a software renderer.
    fn list_hover_posters_enabled(&self) -> bool {
        self.perf.video_poster_concurrency() > 0
    }

    /// The hover picture for `path`, asking for it if it is not there yet.
    /// Called while the cell is hovered, so it must cost a lookup.
    pub(super) fn list_hover_poster(&mut self, path: &Path) -> HoverPoster {
        if !self.list_hover_posters_enabled() || self.is_virtual_path(path) {
            return HoverPoster::Unavailable;
        }
        let state = &mut self.list_hover_poster;
        if let Some(pos) = state.cache.iter().position(|(p, _)| p == path) {
            let entry = state.cache.remove(pos).expect("position is in range");
            let texture = entry.1.clone();
            state.cache.push_back(entry);
            return HoverPoster::Ready(texture);
        }
        if state.failed.contains(path) {
            return HoverPoster::Unavailable;
        }
        if state.inflight.as_ref().map(|(p, _)| p.as_path()) != Some(path) {
            state.wanted = Some(path.to_path_buf());
        }
        HoverPoster::Loading
    }

    fn spawn_list_hover_poster(&mut self, path: PathBuf) {
        let (tx, rx) = std::sync::mpsc::channel();
        let job_path = path.clone();
        let spawned = std::thread::Builder::new()
            .name("neowaves-hover-poster".to_string())
            .spawn(move || {
                crate::app::threading::lower_current_thread_priority();
                let image = crate::video::decode_poster_frame(&job_path, LIST_HOVER_POSTER_PX)
                    .map(|frame| (*frame.image).clone());
                let _ = tx.send(image);
                crate::ui_wake::wake_ui();
            });
        if spawned.is_ok() {
            self.list_hover_poster.inflight = Some((path, rx));
        } else {
            self.list_hover_poster.failed.insert(path);
        }
    }

    /// Per frame: take a finished picture, start the next one wanted.
    pub(super) fn drain_list_hover_poster(&mut self, ctx: &egui::Context) {
        if let Some((path, rx)) = self.list_hover_poster.inflight.as_ref() {
            let finished = match poll_job(rx) {
                JobPoll::Waiting => None,
                JobPoll::Ready(image) => Some((path.clone(), image)),
                // The worker died without an answer: say so once, by not
                // asking again for this path.
                JobPoll::Gone => Some((path.clone(), None)),
            };
            let Some((path, image)) = finished else {
                return;
            };
            self.list_hover_poster.inflight = None;
            match image {
                Some(image) => {
                    let texture = ctx.load_texture(
                        format!("list-hover-poster:{}", path.display()),
                        image,
                        egui::TextureOptions::LINEAR,
                    );
                    let state = &mut self.list_hover_poster;
                    state.cache.push_back((path, texture));
                    while state.cache.len() > LIST_HOVER_POSTER_CACHE {
                        state.cache.pop_front();
                    }
                }
                None => {
                    self.list_hover_poster.failed.insert(path);
                }
            }
        }
        if let Some(path) = self.list_hover_poster.wanted.take() {
            self.spawn_list_hover_poster(path);
        }
    }
}
