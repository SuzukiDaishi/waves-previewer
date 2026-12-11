//! A video's sound, out of the video: extracted to an audio file, or copied
//! into a virtual row to edit.
//!
//! The video itself stays read-only (`media_kind`): there is no video encoder
//! to write it back. What can leave is its audio track, which decodes like any
//! other audio. Extraction writes new files next to the source (or into the
//! export folder) and never touches the source; the copy keeps the trim chain
//! back to the video, so its editor still shows the picture.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::Arc;

use super::loading_ops::{poll_job, JobPoll};
use super::types::{ConflictPolicy, ToastSeverity};

/// A running extraction.
pub(super) struct VideoAudioExtractJob {
    pub rx: Receiver<VideoAudioExtractResult>,
    pub total: usize,
    pub done: Arc<AtomicUsize>,
    pub cancel: Arc<AtomicBool>,
}

pub(super) struct VideoAudioExtractResult {
    pub written: Vec<PathBuf>,
    /// `(source, why)`.
    pub failed: Vec<(PathBuf, String)>,
    pub cancelled: bool,
}

/// One file to extract, everything the worker needs decided on the UI side.
struct ExtractTask {
    src: PathBuf,
    dst_dir: PathBuf,
    ext: String,
    conflict: ConflictPolicy,
    /// The speakers the track's channels feed, for a WAV of 3+ channels.
    layout: Option<crate::audio_channels::Layout>,
}

/// `<dir>/<stem>.<ext>`, or the next free `<stem> (n).<ext>` under the
/// Rename policy; `None` to skip. Never the source itself: `ext` is an audio
/// extension and the source a video.
fn extract_destination(task: &ExtractTask) -> Option<PathBuf> {
    let stem = task
        .src
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("audio");
    let stem = crate::app::helpers::sanitize_filename_component(stem);
    let first = task.dst_dir.join(format!("{stem}.{}", task.ext));
    if !first.exists() {
        return Some(first);
    }
    match task.conflict {
        ConflictPolicy::Overwrite => Some(first),
        ConflictPolicy::Skip => None,
        ConflictPolicy::Rename => (1..10_000)
            .map(|n| task.dst_dir.join(format!("{stem} ({n}).{}", task.ext)))
            .find(|candidate| !candidate.exists()),
    }
}

/// Decode `task.src`'s audio and write it to its destination, with the
/// markers and loop the video's sidecars hold. Blocking; worker only.
fn extract_one(task: &ExtractTask) -> Result<Option<PathBuf>, String> {
    let Some(dst) = extract_destination(task) else {
        return Ok(None);
    };
    let (channels, file_sr) =
        crate::audio_io::decode_audio_multi(&task.src).map_err(|err| format!("{err:#}"))?;
    if channels.is_empty() || channels[0].is_empty() {
        return Err("the video has no audio to extract".to_string());
    }
    let bits = crate::audio_io::read_audio_info(&task.src)
        .ok()
        .map(|info| info.bits_per_sample)
        .unwrap_or(0);
    let depth = match bits {
        1..=16 => crate::wave::WavBitDepth::Pcm16,
        17..=24 => crate::wave::WavBitDepth::Pcm24,
        // Lossy audio (AAC, AC-3) has no bit depth of its own; float keeps
        // every bit the decoder produced.
        _ => crate::wave::WavBitDepth::Float32,
    };
    // Written under a hidden name and renamed into place, so a half-written
    // file never appears under the name the user will look for. The encoder
    // picks its format from the extension, which the temporary name keeps.
    let tmp = dst.with_file_name(format!(
        ".{}.extract-{}.{}",
        dst.file_stem().and_then(|s| s.to_str()).unwrap_or("audio"),
        std::process::id(),
        task.ext
    ));
    crate::app::watch::note_self_write(&tmp);
    crate::app::watch::note_self_write(&dst);
    if let Err(err) =
        crate::wave::export_channels_audio_with_depth(&channels, file_sr, &tmp, Some(depth))
    {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("{err:#}"));
    }
    if task.ext == "wav" && channels.len() > 2 {
        let mask = task
            .layout
            .as_ref()
            .and_then(|layout| crate::audio_channels::mask_for_layout(layout))
            .unwrap_or(0);
        let _ = crate::wave::write_wav_channel_mask(&tmp, channels.len(), mask);
    }
    std::fs::rename(&tmp, &dst).map_err(|err| {
        let _ = std::fs::remove_file(&tmp);
        format!("{}: {err}", dst.display())
    })?;
    // The video's markers live in its sidecars; carry them to the new file,
    // where they can be native.
    let markers = crate::markers::read_markers(&task.src, file_sr, file_sr).unwrap_or_default();
    if !markers.is_empty() {
        let _ = crate::markers::write_markers(&dst, file_sr, file_sr, &markers);
    }
    if let Some(region) = crate::loop_markers::read_loop_markers(&task.src) {
        let _ = crate::loop_markers::write_loop_markers(&dst, Some(region));
    }
    Ok(Some(dst))
}

impl super::WavesPreviewer {
    /// Whether `path` is a video whose audio can be taken out of it: a
    /// listed video file with a track the app can decode.
    pub(super) fn video_audio_extractable(&self, path: &Path) -> bool {
        if !crate::media_kind::is_video_path(path) || self.is_virtual_path(path) {
            return false;
        }
        let content = self.source_content(path);
        let meta = self.meta_for_path(path);
        crate::media_kind::source_allows_audio_extract_for(
            path,
            content,
            meta.is_some_and(|m| m.audio_track_absent || m.audio_track_unsupported),
        )
    }

    /// Write the audio of every extractable video in `paths` to `<stem>.<ext>`
    /// beside it, or into the export folder when one is set. On a worker; the
    /// new files join the list when it ends.
    pub(super) fn spawn_extract_video_audio(&mut self, paths: Vec<PathBuf>, ext: &str) {
        if self.video_audio_extract.is_some() {
            self.push_toast(
                ToastSeverity::Info,
                "An audio extraction is already running.".to_string(),
            );
            return;
        }
        let ext = ext.trim().trim_start_matches('.').to_ascii_lowercase();
        if !crate::audio_io::is_encodable_extension(&ext)
            || crate::wave::export_format_unavailable_reason(&ext).is_some()
        {
            return;
        }
        crate::wave::set_codec_export_options(self.export_cfg.codec);
        let dest_folder = self.export_cfg.dest_folder.clone();
        let conflict = self.export_cfg.conflict;
        let mut tasks = Vec::new();
        for src in paths {
            if !self.video_audio_extractable(&src) {
                continue;
            }
            let Some(dst_dir) = dest_folder
                .clone()
                .or_else(|| src.parent().map(Path::to_path_buf))
            else {
                continue;
            };
            let layout = self
                .meta_for_path(&src)
                .map(|meta| meta.channels as usize)
                .filter(|channels| *channels > 2)
                .and_then(|channels| self.channel_layout_for(&src, channels));
            tasks.push(ExtractTask {
                src,
                dst_dir,
                ext: ext.clone(),
                conflict,
                layout,
            });
        }
        if tasks.is_empty() {
            self.push_toast(
                ToastSeverity::Warning,
                "Nothing to extract: the selection has no video with audio this build can read."
                    .to_string(),
            );
            return;
        }
        let total = tasks.len();
        let done = Arc::new(AtomicUsize::new(0));
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = std::sync::mpsc::channel();
        let worker_done = done.clone();
        let worker_cancel = cancel.clone();
        let spawned = std::thread::Builder::new()
            .name("neowaves-extract-audio".to_string())
            .spawn(move || {
                crate::app::threading::lower_current_thread_priority();
                let mut result = VideoAudioExtractResult {
                    written: Vec::new(),
                    failed: Vec::new(),
                    cancelled: false,
                };
                for task in &tasks {
                    if worker_cancel.load(Ordering::Relaxed) {
                        result.cancelled = true;
                        break;
                    }
                    let _ = std::fs::create_dir_all(&task.dst_dir);
                    match extract_one(task) {
                        Ok(Some(dst)) => result.written.push(dst),
                        Ok(None) => {}
                        Err(why) => result.failed.push((task.src.clone(), why)),
                    }
                    worker_done.fetch_add(1, Ordering::Relaxed);
                    crate::ui_wake::wake_ui();
                }
                let _ = tx.send(result);
                crate::ui_wake::wake_ui();
            });
        if spawned.is_err() {
            self.push_toast(
                ToastSeverity::Error,
                "Could not start the audio extraction.".to_string(),
            );
            return;
        }
        self.debug_log(format!("extract audio: {total} video(s) to .{ext}"));
        self.video_audio_extract = Some(VideoAudioExtractJob {
            rx,
            total,
            done,
            cancel,
        });
    }

    pub(super) fn cancel_extract_video_audio(&mut self) {
        if let Some(job) = &self.video_audio_extract {
            job.cancel.store(true, Ordering::Relaxed);
        }
    }

    /// `(done, total)` of a running extraction, for the status bar.
    pub(super) fn extract_video_audio_progress(&self) -> Option<(usize, usize)> {
        self.video_audio_extract
            .as_ref()
            .map(|job| (job.done.load(Ordering::Relaxed), job.total))
    }

    pub(super) fn drain_extract_video_audio(&mut self) {
        let Some(job) = &self.video_audio_extract else {
            return;
        };
        let result = match poll_job(&job.rx) {
            JobPoll::Waiting => return,
            JobPoll::Ready(result) => result,
            JobPoll::Gone => {
                self.video_audio_extract = None;
                self.push_toast(
                    ToastSeverity::Error,
                    "Audio extraction stopped without finishing — check the output folder."
                        .to_string(),
                );
                self.debug_log("extract audio: worker stopped without a result".to_string());
                return;
            }
        };
        self.video_audio_extract = None;
        for (src, why) in &result.failed {
            self.debug_log(format!("extract audio failed: {}: {why}", src.display()));
        }
        let written = result.written.len();
        let message = match (written, result.failed.len(), result.cancelled) {
            (_, _, true) => format!("Audio extraction cancelled after {written} file(s)."),
            (n, 0, false) => format!("Extracted the audio of {n} video(s)."),
            (n, f, false) => format!("Extracted {n} file(s); {f} failed — see the debug log."),
        };
        let severity = if result.failed.is_empty() {
            ToastSeverity::Info
        } else {
            ToastSeverity::Warning
        };
        self.push_toast(severity, message);
        if !result.written.is_empty() {
            self.start_explicit_file_load(
                result.written,
                false,
                Some(super::types::PendingListLoadTargetKind::Select),
                true,
            );
        }
    }

    /// Open `path` in the editor and, once its audio is decoded, copy it into
    /// a new virtual row (`add_tab_audio_as_virtual`).
    pub(super) fn request_video_audio_copy(&mut self, path: &Path) {
        if !self.video_audio_extractable(path) {
            return;
        }
        self.open_or_activate_tab(path);
        self.pending_video_audio_copy = Some(path.to_path_buf());
    }

    /// Per frame: finish a pending copy once its tab has the whole track.
    pub(super) fn tick_pending_video_audio_copy(&mut self) {
        let Some(path) = self.pending_video_audio_copy.clone() else {
            return;
        };
        let Some(tab_idx) = self.tabs.iter().position(|tab| tab.path == path) else {
            // The tab was closed before its audio arrived.
            self.pending_video_audio_copy = None;
            return;
        };
        let tab = &self.tabs[tab_idx];
        if tab.loading {
            return;
        }
        self.pending_video_audio_copy = None;
        if tab.audio_track_absent || tab.audio_track_unsupported || tab.samples_len == 0 {
            self.push_toast(
                ToastSeverity::Warning,
                "This video has no audio this build can read.".to_string(),
            );
            return;
        }
        if self.add_tab_audio_as_virtual(tab_idx).is_some() {
            self.push_toast(
                ToastSeverity::Info,
                "Copied the video's audio to a new item. Edit it; the video stays as it is."
                    .to_string(),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "neowaves_extract_{tag}_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn fixture(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("test_samples")
            .join("video")
            .join(name)
    }

    #[test]
    fn a_videos_audio_extracts_to_a_wav_with_its_speakers() {
        let dir = temp_dir("lpcm");
        let src = fixture("m2ts_lpcm_51.m2ts");
        let task = ExtractTask {
            src: src.clone(),
            dst_dir: dir.clone(),
            ext: "wav".to_string(),
            conflict: ConflictPolicy::Rename,
            layout: crate::audio_channels::standard_layout_vec(6),
        };
        let dst = extract_one(&task).expect("extract").expect("written");
        assert_eq!(dst, dir.join("m2ts_lpcm_51.wav"));
        let (want, want_sr) = crate::audio_io::decode_audio_multi(&src).unwrap();
        let (got, got_sr) = crate::audio_io::decode_audio_multi(&dst).unwrap();
        assert_eq!(got_sr, want_sr);
        assert_eq!(got.len(), 6);
        assert_eq!(got[0].len(), want[0].len());
        // 24-bit LPCM round-trips through a 24-bit WAV exactly.
        for (g, w) in got.iter().zip(want.iter()) {
            let worst = g
                .iter()
                .zip(w.iter())
                .map(|(a, b)| (a - b).abs())
                .fold(0.0f32, f32::max);
            assert!(worst < 1e-6, "channel differs by {worst}");
        }
        let info = crate::audio_io::read_audio_info(&dst).unwrap();
        assert_eq!(info.channel_mask, Some(0x3F), "5.1 keeps its speakers");
        // No half-written temporary is left behind.
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().starts_with('.'))
            .collect();
        assert!(leftovers.is_empty());
        // A second extraction is renamed, never written over the first.
        let again = extract_one(&task).expect("extract").expect("written");
        assert_eq!(again, dir.join("m2ts_lpcm_51 (1).wav"));
        let skip = ExtractTask {
            conflict: ConflictPolicy::Skip,
            ..task
        };
        assert_eq!(extract_one(&skip).unwrap(), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_video_with_no_audio_reports_why() {
        let dir = temp_dir("noaudio");
        let task = ExtractTask {
            src: fixture("video_no_audio_6s_30fps.mp4"),
            dst_dir: dir.clone(),
            ext: "wav".to_string(),
            conflict: ConflictPolicy::Rename,
            layout: None,
        };
        assert!(extract_one(&task).is_err());
        assert!(!dir.join("video_no_audio_6s_30fps.wav").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
