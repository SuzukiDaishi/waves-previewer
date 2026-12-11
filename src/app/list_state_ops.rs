use std::path::{Path, PathBuf};

use super::types::{
    ColumnId, FileMeta, ListColumnConfig, ListViewProfile, MediaId, MediaItem, MediaSource,
    SampleValueKind, SelectionIds, SortDir, SortKey, Transcript, TranscriptDocument,
};
use super::WavesPreviewer;

/// Everything the menus need to know about the selection, gathered in one
/// pass.
///
/// A menu closure runs every frame it is open, and every question it asks --
/// is anything selected, do they all share a status, can they all be
/// converted, does any of them have unsaved edits -- is a pass over the
/// selection. Asked one at a time, per frame, over a select-all of a large
/// folder, that is a right-click that freezes the application. They are asked
/// together instead, and cached (`selection_menu_summary`) for as long as a
/// menu can be open without the selection changing under it.
#[derive(Clone, Default)]
pub(crate) struct SelectionMenuSummary {
    /// Selected rows that still resolve to an item.
    pub count: usize,
    /// Rows that are not virtual, counted no further than 2 -- every question
    /// asked of it is "one" or "more than one".
    pub real_capped: usize,
    /// Rows that can be renamed, counted no further than 2.
    pub renameable_capped: usize,
    /// The first renameable row's path, for the single-row rename entries.
    pub first_renameable: Option<PathBuf>,
    /// Any row carrying unsaved edits.
    pub has_edits: bool,
    /// Every row is a real WAV file that can be rewritten in place.
    pub can_convert_bits: bool,
    /// Every row is something this app can write back out at all.
    pub can_convert_format: bool,
    /// Rows the transcript job could run on.
    pub transcript_targets: usize,
    /// Video rows whose audio can be taken out (`video_audio_extractable`).
    pub extractable_video: usize,
    /// The first of them, for "Edit Audio as New Item", which works on one.
    pub first_extractable_video: Option<PathBuf>,
    /// The status every row carries, when they all carry the same one.
    pub shared_status: Option<String>,
    /// Per tag definition, in palette order: whether every row already has it.
    pub tags_on: Vec<bool>,
}

/// Verdict for the QA list columns. `Pass` renders an empty cell — only
/// problems are worth the reader's attention.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum QaStatus {
    /// Full-decode metadata hasn't landed yet, or was measured with a setting
    /// that has since changed.
    Unknown,
    Pass,
    Fail(String),
}

impl QaStatus {
    /// Sort weight: NG above OK above not-yet-known.
    pub(super) fn sort_rank(&self) -> Option<f64> {
        match self {
            QaStatus::Unknown => None,
            QaStatus::Pass => Some(0.0),
            QaStatus::Fail(_) => Some(1.0),
        }
    }
}

impl WavesPreviewer {
    pub(super) fn is_dotfile_path(path: &Path) -> bool {
        path.file_name()
            .and_then(|s| s.to_str())
            .map(|s| s.starts_with('.'))
            .unwrap_or(false)
    }

    pub(super) fn is_internal_temp_cache_path(path: &Path) -> bool {
        super::temp_audio_ops::is_neowaves_internal_temp_path(path)
    }

    pub(super) fn is_decode_failed_path(&self, path: &Path) -> bool {
        self.meta_for_path(path)
            .and_then(|m| m.decode_error.as_ref())
            .is_some()
    }

    /// Whether the list should treat `path` as a real file.
    ///
    /// Never stats: on a network share one `stat` against an unresponsive
    /// server blocks for the SMB timeout, and one of those on the UI thread
    /// is a hung window. The answer comes from `path_status`, whose worker
    /// takes the syscall; a path not probed yet reads as present so the list
    /// does not flash grey while a share is being walked.
    pub(super) fn path_is_file_cached(&mut self, path: &Path) -> bool {
        self.path_status.status(path).treat_as_present()
    }

    /// Drop a single cached existence entry (call after deleting/renaming a file).
    pub(super) fn invalidate_fs_exists_cache_for_path(&mut self, path: &Path) {
        self.path_status.invalidate(path);
    }

    pub(super) fn item_for_id(&self, id: MediaId) -> Option<&MediaItem> {
        self.item_index
            .get(&id)
            .and_then(|&idx| self.items.get(idx))
    }

    pub(super) fn item_for_id_mut(&mut self, id: MediaId) -> Option<&mut MediaItem> {
        let idx = *self.item_index.get(&id)?;
        self.items.get_mut(idx)
    }

    pub(super) fn item_for_row(&self, row_idx: usize) -> Option<&MediaItem> {
        let id = *self.files.get(row_idx)?;
        self.item_for_id(id)
    }

    pub(super) fn item_for_path(&self, path: &Path) -> Option<&MediaItem> {
        let id = self.path_index.get(path)?;
        self.item_for_id(id)
    }

    pub(super) fn item_for_path_mut(&mut self, path: &Path) -> Option<&mut MediaItem> {
        let id = self.path_index.get(path)?;
        self.item_for_id_mut(id)
    }

    /// The columns of the list view being drawn: the List workspace's, or
    /// the Multi Edits pane's while that pane draws.
    pub(super) fn active_list_columns(&self) -> ListColumnConfig {
        match self.list_view_profile {
            ListViewProfile::Main => self.list_columns,
            ListViewProfile::MultiEditPane => self.multi_edit_list_columns,
        }
    }

    pub(super) fn active_list_col_widths(&self) -> &std::collections::BTreeMap<String, f32> {
        match self.list_view_profile {
            ListViewProfile::Main => &self.list_col_widths,
            ListViewProfile::MultiEditPane => &self.multi_edit_list_col_widths,
        }
    }

    pub(super) fn active_list_col_widths_mut(
        &mut self,
    ) -> &mut std::collections::BTreeMap<String, f32> {
        match self.list_view_profile {
            ListViewProfile::Main => &mut self.list_col_widths,
            ListViewProfile::MultiEditPane => &mut self.multi_edit_list_col_widths,
        }
    }

    /// Whether a list view is on screen and may take the list's keys: the
    /// List workspace, or the Multi Edits pane while it draws.
    pub(super) fn list_surface_live(&self) -> bool {
        self.is_list_workspace_active() || self.list_view_profile == ListViewProfile::MultiEditPane
    }

    pub(super) fn is_virtual_path(&self, path: &Path) -> bool {
        self.item_for_path(path)
            .map(|item| matches!(item.source, MediaSource::Virtual | MediaSource::External))
            .unwrap_or(false)
    }

    pub(super) fn is_external_path(&self, path: &Path) -> bool {
        self.item_for_path(path)
            .map(|item| item.source == MediaSource::External)
            .unwrap_or(false)
    }

    pub(super) fn effective_display_meta_for_path(&self, path: &Path) -> Option<&FileMeta> {
        self.edited_cache
            .get(path)
            .and_then(|cached| cached.display_meta.as_ref())
            .or_else(|| {
                self.item_for_path(path)
                    .and_then(|item| item.meta.as_deref())
            })
    }

    pub(super) fn meta_for_path(&self, path: &Path) -> Option<&FileMeta> {
        self.effective_display_meta_for_path(path)
    }

    /// What the list knows of `path`'s content, for `media_kind`'s
    /// content-aware predicates. A lookup, never a read.
    pub(super) fn source_content(&self, path: &Path) -> crate::media_kind::SourceContent {
        crate::media_kind::SourceContent {
            object_audio: self
                .meta_for_path(path)
                .is_some_and(|meta| meta.object_audio.is_some()),
        }
    }

    /// Whether the Length column renders `h:mm:ss` for every row. See
    /// `list_max_duration_secs` for why this only ever latches on.
    pub(super) fn list_length_uses_hours(&self) -> bool {
        self.list_max_duration_secs.round() >= 3600.0
    }

    /// Edge Zero: does the file start and end on (near) silence? The epsilon
    /// is applied here rather than at decode time so changing it in Settings
    /// re-evaluates every row without a re-decode.
    pub(super) fn qa_edge_zero_for_path(&self, path: &Path) -> QaStatus {
        let Some(edge) = self.meta_for_path(path).and_then(|m| m.edge_abs) else {
            return QaStatus::Unknown;
        };
        let eps = self.zero_cross_epsilon.max(0.0);
        let head_bad = edge.first_abs > eps;
        let tail_bad = edge.last_abs > eps;
        if !head_bad && !tail_bad {
            return QaStatus::Pass;
        }
        let mut parts = Vec::new();
        if head_bad {
            parts.push(format!("first sample {:.5}", edge.first_abs));
        }
        if tail_bad {
            parts.push(format!("last sample {:.5}", edge.last_abs));
        }
        QaStatus::Fail(format!(
            "{} (tolerance {:.5}) — may click on playback",
            parts.join(", "),
            eps
        ))
    }

    /// Over 0 dBFS. Includes the pending gain so this agrees with the Peak
    /// column right next to it, and reports unknown rather than guessing off
    /// the header pass's short-prefix estimate.
    pub(super) fn qa_over_peak_for_path(&self, path: &Path) -> QaStatus {
        let Some((peak_db, estimate)) = self
            .meta_for_path(path)
            .map(|m| (m.peak_db, m.peak_db_estimate))
        else {
            return QaStatus::Unknown;
        };
        let Some(peak_db) = peak_db.filter(|v| !v.is_nan()) else {
            return QaStatus::Unknown;
        };
        if estimate {
            return QaStatus::Unknown;
        }
        let gain_db = self.pending_gain_db_for_path(path);
        let adjusted = peak_db + gain_db;
        if !(adjusted > 0.0) {
            return QaStatus::Pass;
        }
        let mut msg = format!("Peak {adjusted:+.2} dBFS exceeds 0 dBFS");
        if gain_db.abs() > 0.0001 {
            msg.push_str(&format!(" (includes pending gain {gain_db:+.1} dB)"));
        }
        QaStatus::Fail(msg)
    }

    /// Blank Pad. A measurement taken at a threshold other than the current
    /// setting counts as unknown, which is what makes the row re-queue itself.
    pub(super) fn qa_blank_pad_for_path(&self, path: &Path) -> QaStatus {
        let Some(scan) = self
            .meta_for_path(path)
            .and_then(|m| m.blank_pad)
            .filter(|s| s.threshold_dbfs == self.blank_threshold_dbfs)
        else {
            return QaStatus::Unknown;
        };
        let threshold = scan.threshold_dbfs;
        if scan.all_silent {
            return QaStatus::Fail(format!("Entire file is below {threshold:.1} dBFS"));
        }
        let min_ms = self.blank_min_ms.max(0.0);
        let head_bad = scan.lead_ms >= min_ms && scan.lead_ms > 0.0;
        let tail_bad = scan.tail_ms >= min_ms && scan.tail_ms > 0.0;
        if !head_bad && !tail_bad {
            return QaStatus::Pass;
        }
        let mut parts = Vec::new();
        if head_bad {
            parts.push(format!("leading {:.0} ms", scan.lead_ms));
        }
        if tail_bad {
            parts.push(format!("trailing {:.0} ms", scan.tail_ms));
        }
        QaStatus::Fail(format!(
            "{} below {:.1} dBFS (limit {:.0} ms)",
            parts.join(", "),
            threshold,
            min_ms
        ))
    }

    pub(super) fn qa_status_for_column(&self, col: ColumnId, path: &Path) -> QaStatus {
        match col {
            ColumnId::EdgeZero => self.qa_edge_zero_for_path(path),
            ColumnId::OverPeak => self.qa_over_peak_for_path(path),
            ColumnId::BlankPad => self.qa_blank_pad_for_path(path),
            _ => QaStatus::Unknown,
        }
    }

    /// The rate the file's audio is at now (`file_sr`), from the most
    /// trustworthy source that knows it. A pending conversion
    /// (`sample_rate_override`) is deliberately not one of them: decoding and
    /// playback need the rate the samples have, not the one they will get on
    /// save -- that is `resolve_effective_sample_rate`.
    ///
    /// Never touches the filesystem: a probe result counts only once
    /// `sample_rate_for_path` has cached it. With nothing known, the file is
    /// assumed to be at the output device's rate -- and the result says so,
    /// so the UI can show that it is a guess.
    pub(super) fn resolve_file_sample_rate(
        &self,
        path: &Path,
    ) -> crate::sample_rate::ResolvedSampleRate {
        use crate::sample_rate::SampleRateOrigin as O;
        let item = self.item_for_path(path);
        crate::sample_rate::resolve_first(
            [
                (self.meta_for_path(path).map(|m| m.sample_rate), O::File),
                (
                    item.and_then(|i| i.virtual_state.as_ref())
                        .map(|v| v.sample_rate),
                    O::Virtual,
                ),
                // The descriptor of the audio the row plays: set from the
                // header (or the virtual state) when the row was built.
                (item.map(|i| i.audio_asset.sample_rate), O::File),
                (self.sample_rate_probe_cache.get(path).copied(), O::Probed),
            ],
            self.audio.shared.out_sample_rate,
        )
    }

    /// The rate the file has once pending edits are saved: the conversion
    /// target if one is set, else `resolve_file_sample_rate`. What the list
    /// shows and what an export writes.
    pub(super) fn resolve_effective_sample_rate(
        &self,
        path: &Path,
    ) -> crate::sample_rate::ResolvedSampleRate {
        match self.sample_rate_override.get(path).copied().filter(|v| *v > 0) {
            Some(hz) => crate::sample_rate::ResolvedSampleRate::new(
                hz,
                crate::sample_rate::SampleRateOrigin::Override,
            ),
            None => self.resolve_file_sample_rate(path),
        }
    }

    /// The effective rate when something actually reported it; `None` when
    /// it would only be assumed.
    pub(super) fn effective_sample_rate_for_path(&self, path: &Path) -> Option<u32> {
        Some(self.resolve_effective_sample_rate(path))
            .filter(|r| !r.is_assumed())
            .map(|r| r.hz)
    }

    pub(super) fn effective_bits_for_path(&self, path: &Path) -> Option<u16> {
        self.bit_depth_override
            .get(path)
            .copied()
            .map(|v| v.bits_per_sample())
            .or_else(|| self.meta_for_path(path).map(|m| m.bits_per_sample))
            .filter(|v| *v > 0)
    }

    pub(super) fn effective_bits_label_for_path(&self, path: &Path) -> Option<String> {
        let override_depth = self.bit_depth_override.get(path).copied();
        let bits = override_depth
            .map(|v| v.bits_per_sample())
            .or_else(|| self.meta_for_path(path).map(|m| m.bits_per_sample))
            .filter(|v| *v > 0)?;
        let kind = if let Some(depth) = override_depth {
            match depth {
                crate::wave::WavBitDepth::Float32 => SampleValueKind::Float,
                crate::wave::WavBitDepth::Pcm16 | crate::wave::WavBitDepth::Pcm24 => {
                    SampleValueKind::Int
                }
            }
        } else {
            self.meta_for_path(path)
                .map(|m| m.sample_value_kind)
                .unwrap_or(SampleValueKind::Unknown)
        };
        if bits == 32 {
            let label = match kind {
                SampleValueKind::Float => "32f",
                SampleValueKind::Int => "32i",
                SampleValueKind::Unknown => "32",
            };
            return Some(label.to_string());
        }
        Some(bits.to_string())
    }

    pub(super) fn effective_format_override_for_path(&self, path: &Path) -> Option<&str> {
        self.format_override.get(path).map(|v| v.as_str())
    }

    pub(super) fn display_name_for_path_with_format_override(
        path: &Path,
        format_override: Option<&str>,
    ) -> String {
        let mut base = PathBuf::from(Self::display_name_for_path(path));
        if let Some(ext) = format_override {
            let ext = ext.trim().trim_start_matches('.');
            if !ext.is_empty() {
                base.set_extension(ext);
            }
        }
        base.file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("(invalid)")
            .to_string()
    }

    pub(super) fn refresh_display_name_for_path(&mut self, path: &Path) {
        let format_override = self.effective_format_override_for_path(path);
        let display = Self::display_name_for_path_with_format_override(path, format_override);
        if let Some(item) = self.item_for_path_mut(path) {
            item.display_name = display.clone();
        }
        for tab in self.tabs.iter_mut() {
            if tab.path.as_path() == path {
                tab.display_name = display.clone();
            }
        }
    }

    pub(super) fn set_meta_for_path(&mut self, path: &Path, meta: FileMeta) -> bool {
        let bpm_hint = meta.bpm.filter(|v| v.is_finite() && *v > 0.0);
        let sr_hint = (meta.sample_rate > 0).then_some(meta.sample_rate);
        let audio_track_absent = meta.audio_track_absent;
        let audio_track_unsupported = meta.audio_track_unsupported;
        let unsupported_audio_codec = meta.unsupported_audio_codec;
        let silent_video_timeline = audio_track_absent || audio_track_unsupported;
        let silent_frames = meta
            .duration_secs
            .filter(|secs| secs.is_finite() && *secs > 0.0)
            .map(|secs| {
                (secs * self.audio.shared.out_sample_rate.max(1) as f32)
                    .round()
                    .max(1.0) as usize
            })
            .unwrap_or(0);
        // Single choke point for both the header and full metadata stages, so
        // the Length format latch updates in O(1) instead of a per-frame scan.
        if let Some(d) = meta.duration_secs.filter(|v| v.is_finite() && *v > 0.0) {
            self.list_max_duration_secs = self.list_max_duration_secs.max(d);
        }
        let updated = if let Some(item) = self.item_for_path_mut(path) {
            let mut meta = meta;
            // The picture's summary comes from the header stage only; a full
            // decode reports the audio and must not wipe it.
            if meta.video.is_none() {
                meta.video = item.meta.as_ref().and_then(|old| old.video.clone());
            }
            item.meta = Some(Box::new(meta));
            if let Some(sr) = sr_hint {
                self.sample_rate_probe_cache.insert(path.to_path_buf(), sr);
            }
            if let Some(bpm) = bpm_hint {
                for tab in self.tabs.iter_mut() {
                    if tab.path == path && !tab.bpm_user_set {
                        tab.bpm_value = bpm;
                    }
                }
            }
            true
        } else {
            false
        };
        if updated {
            self.remove_list_art_texture(path);
        }
        if silent_video_timeline {
            let out_sr = self.audio.shared.out_sample_rate.max(1);
            for tab in self.tabs.iter_mut().filter(|tab| tab.path == path) {
                tab.audio_track_absent = audio_track_absent;
                tab.audio_track_unsupported = audio_track_unsupported;
                tab.unsupported_audio_codec = unsupported_audio_codec;
                tab.loading = false;
                tab.paged_asset = false;
                tab.buffer_sample_rate = out_sr;
                tab.samples_len = silent_frames;
                tab.samples_len_visual = silent_frames;
                tab.ch_samples.clear();
                tab.ch_samples_arc = std::sync::Arc::new(Vec::new());
                tab.loading_waveform_minmax.clear();
                Self::invalidate_editor_viewport_cache(tab);
            }
            if self
                .editor_decode_state
                .as_ref()
                .is_some_and(|state| state.path == path)
            {
                self.cancel_editor_decode();
            }
        }
        updated
    }

    pub(super) fn clear_meta_for_path(&mut self, path: &Path) {
        if let Some(item) = self.item_for_path_mut(path) {
            item.meta = None;
        }
        self.sample_rate_probe_cache.remove(path);
        self.remove_list_art_texture(path);
    }

    pub(super) fn transcript_for_path(&self, path: &Path) -> Option<&Transcript> {
        self.item_for_path(path)
            .and_then(|item| item.transcript.as_deref())
    }

    pub(super) fn set_transcript_for_path(
        &mut self,
        path: &Path,
        transcript: Option<Transcript>,
    ) -> bool {
        let has_transcript = transcript.is_some();
        let document = self.item_for_path(path).and_then(|item| {
            transcript.as_ref().map(|value| {
                std::sync::Arc::new(crate::app::types::TranscriptDocument::from_transcript(
                    value,
                    item.transcript_language.clone(),
                    item.audio_asset.id,
                    item.audio_asset.revision,
                ))
            })
        });
        if let Some(item) = self.item_for_path_mut(path) {
            item.transcript = transcript.map(std::sync::Arc::new);
            item.transcript_document = document;
            if item.transcript.is_none() {
                item.transcript_language = None;
            }
        } else {
            return false;
        }
        if has_transcript && !self.list_columns.transcript {
            self.list_columns.transcript = true;
        }
        true
    }

    #[cfg_attr(not(feature = "kittest"), allow(dead_code))]
    pub(super) fn transcript_language_for_path(&self, path: &Path) -> Option<&str> {
        self.item_for_path(path)
            .and_then(|item| item.transcript_language.as_deref())
    }

    pub(super) fn set_transcript_language_for_path(
        &mut self,
        path: &Path,
        language: Option<String>,
    ) -> bool {
        let normalized = language
            .map(|v| v.trim().to_ascii_lowercase())
            .filter(|v| !v.is_empty());
        let has_language = normalized.is_some();
        if let Some(item) = self.item_for_path_mut(path) {
            item.transcript_language = normalized.clone();
            if let Some(document) = item.transcript_document.as_mut() {
                std::sync::Arc::make_mut(document).language = normalized;
            }
        } else {
            return false;
        }
        if has_language && !self.list_columns.transcript_language {
            self.list_columns.transcript_language = true;
        }
        true
    }

    pub(super) fn advance_asset_revision_for_path(&mut self, path: &Path) {
        if let Some(item) = self.item_for_path_mut(path) {
            item.audio_asset.revision = item.audio_asset.revision.next();
            if let Some(document) = item.transcript_document.as_mut() {
                std::sync::Arc::make_mut(document).asset_revision = item.audio_asset.revision;
            }
        }
    }

    pub(super) fn mutate_transcript_document_for_path<F>(&mut self, path: &Path, mutate: F)
    where
        F: FnOnce(&mut TranscriptDocument),
    {
        if let Some(item) = self.item_for_path_mut(path) {
            if let Some(document) = item.transcript_document.as_mut() {
                let document = std::sync::Arc::make_mut(document);
                mutate(document);
                item.transcript = Some(std::sync::Arc::new(document.transcript()));
                item.transcript_language = document.language.clone();
            }
        }
    }

    pub(super) fn clear_transcript_for_path(&mut self, path: &Path) {
        if let Some(item) = self.item_for_path_mut(path) {
            item.transcript = None;
            item.transcript_document = None;
            item.transcript_language = None;
        }
    }

    pub(super) fn display_name_for_path(path: &Path) -> String {
        path.file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("(invalid)")
            .to_string()
    }

    pub(super) fn display_folder_for_path(path: &Path) -> String {
        path.parent()
            .and_then(|p| p.to_str())
            .unwrap_or("")
            .to_string()
    }

    /// The selection by identity, so it can survive the rows moving.
    ///
    /// `selected`, `selected_multi` and `select_anchor` are row numbers into
    /// `files`. Anything that reorders or re-filters `files` must take this
    /// before and hand it to `restore_selection_ids` after -- otherwise the
    /// highlight stays on the same row *number* and lands on another file.
    pub(super) fn capture_selection_ids(&self) -> SelectionIds {
        let id_at = |row: usize| self.files.get(row).copied();
        SelectionIds {
            primary: self.selected.and_then(id_at),
            multi: self.selected_multi.iter().filter_map(|&row| id_at(row)).collect(),
            anchor: self.select_anchor.and_then(id_at),
        }
    }

    /// Puts the selection back on the same files in the current `files`.
    /// One pass over `files`, whatever the size of the selection. Files that
    /// are no longer listed (filtered out, removed) simply drop out of it.
    pub(super) fn restore_selection_ids(&mut self, snap: &SelectionIds) {
        self.selected = None;
        self.selected_multi.clear();
        self.select_anchor = None;
        if !snap.is_empty() {
            for (row, id) in self.files.iter().enumerate() {
                if snap.primary == Some(*id) {
                    self.selected = Some(row);
                }
                if snap.anchor == Some(*id) {
                    self.select_anchor = Some(row);
                }
                if snap.multi.contains(id) {
                    self.selected_multi.insert(row);
                }
            }
        }
        // The same invariants `restore_list_selection_snapshot` keeps: a lone
        // primary is also the set, and a non-empty set has a primary.
        match self.selected {
            Some(sel) if self.selected_multi.is_empty() => {
                self.selected_multi.insert(sel);
            }
            Some(_) => {}
            None => self.selected = self.selected_multi.iter().next().copied(),
        }
        self.invalidate_selection_summary();
    }

    pub(super) fn rebuild_item_indexes(&mut self) {
        self.item_index.clear();
        self.path_index.clear();
        for (idx, item) in self.items.iter().enumerate() {
            self.item_index.insert(item.id, idx);
            self.path_index.insert(item.path.clone(), item.id);
        }
    }

    pub(super) fn path_for_row(&self, row_idx: usize) -> Option<&PathBuf> {
        let id = *self.files.get(row_idx)?;
        self.item_for_id(id).map(|item| &item.path)
    }

    pub(super) fn row_for_path(&self, path: &Path) -> Option<usize> {
        let id = self.path_index.get(path)?;
        self.files.iter().position(|&i| i == id)
    }

    pub(super) fn selected_path_buf(&self) -> Option<PathBuf> {
        self.selected.and_then(|i| self.path_for_row(i).cloned())
    }

    pub(super) fn selected_paths(&self) -> Vec<PathBuf> {
        #[cfg(feature = "kittest")]
        crate::app::kittest_ops::note_selected_paths_built();
        let mut rows: Vec<usize> = self.selected_multi.iter().copied().collect();
        if rows.is_empty() {
            if let Some(sel) = self.selected {
                rows.push(sel);
            } else if let Some(idx) = self.active_tab {
                if let Some(tab) = self.tabs.get(idx) {
                    return vec![tab.path.clone()];
                }
            }
        }
        rows.sort_unstable();
        rows.into_iter()
            .filter_map(|row| self.path_for_row(row).cloned())
            .collect()
    }

    /// Select every visible row (multi-selection over the filtered list).
    pub(super) fn list_select_all(&mut self) {
        self.selected_multi.clear();
        for row in 0..self.files.len() {
            self.selected_multi.insert(row);
        }
        if self.selected.is_none() && !self.files.is_empty() {
            self.selected = Some(0);
        }
        self.select_anchor = self.selected;
    }

    /// Drop the multi-selection (the focused row stays).
    pub(super) fn list_clear_selection(&mut self) {
        self.selected_multi.clear();
        self.select_anchor = None;
    }

    /// How many of the selection's paths satisfy `keep`, counting no further
    /// than `limit`.
    ///
    /// Menus ask about the selection, not for it: is there one, does it have
    /// two rows, is exactly one of them renameable. They ask once per frame
    /// for as long as they are open, and `selected_paths` answers by cloning
    /// every selected path and sorting them -- on a select-all over a large
    /// folder, the whole list, sixty times a second, to decide whether a
    /// button is grey. Counting with a ceiling answers all of those in
    /// constant time whatever the selection's size. The source of paths is
    /// the same one `selected_paths` walks, so the answers agree.
    fn count_selection(&self, limit: usize, keep: impl Fn(&Self, &Path) -> bool) -> usize {
        let mut count = 0usize;
        if !self.selected_multi.is_empty() {
            for &row in &self.selected_multi {
                let Some(path) = self.path_for_row(row) else {
                    continue;
                };
                if keep(self, path) {
                    count += 1;
                    if count >= limit {
                        break;
                    }
                }
            }
            return count;
        }
        if let Some(sel) = self.selected {
            if let Some(path) = self.path_for_row(sel) {
                if keep(self, path) {
                    count += 1;
                }
            }
            return count;
        }
        if let Some(tab) = self.active_tab.and_then(|idx| self.tabs.get(idx)) {
            if keep(self, &tab.path) {
                count += 1;
            }
        }
        count
    }

    /// Whether the next list-wide action would have at least `n` rows to work
    /// on. Costs `n`, not the selection.
    pub(super) fn selection_has_at_least(&self, n: usize) -> bool {
        n == 0 || self.count_selection(n, |_, _| true) >= n
    }

    /// What the menus need to know about the selection, recomputed at most
    /// every `SELECTION_SUMMARY_TTL`.
    ///
    /// The cache is what makes this affordable: a menu asks every frame it is
    /// open, and the answer costs a pass over a selection that can be the
    /// whole list. Nothing can change the selection while a menu is up, so a
    /// cached answer is the same answer -- and anything inside a menu that
    /// *does* change it calls `invalidate_selection_summary`.
    pub(crate) fn selection_menu_summary(&mut self) -> SelectionMenuSummary {
        const SELECTION_SUMMARY_TTL: std::time::Duration = std::time::Duration::from_millis(250);
        if let Some((computed_at, summary)) = &self.selection_summary_cache {
            if computed_at.elapsed() < SELECTION_SUMMARY_TTL {
                return summary.clone();
            }
        }
        let summary = self.compute_selection_menu_summary();
        self.selection_summary_cache = Some((std::time::Instant::now(), summary.clone()));
        summary
    }

    /// Drop the cached summary, for the edits that make it wrong before it
    /// expires -- a menu that just set a status must not go on showing the
    /// old one.
    pub(crate) fn invalidate_selection_summary(&mut self) {
        self.selection_summary_cache = None;
    }

    fn compute_selection_menu_summary(&mut self) -> SelectionMenuSummary {
        #[cfg(feature = "kittest")]
        crate::app::kittest_ops::note_selection_summary_computed();
        // One collect per refresh, not per frame -- which is the whole point:
        // what used to happen here happened sixty times a second.
        let paths = self.selected_paths();
        let tag_ids: Vec<std::sync::Arc<str>> = self
            .tag_palette
            .defs
            .iter()
            .map(|def| def.id.clone())
            .collect();
        if paths.is_empty() {
            // "Every row satisfies it" is vacuously true over nothing, which
            // would enable every one of these actions on an empty selection.
            return SelectionMenuSummary {
                tags_on: vec![false; tag_ids.len()],
                ..SelectionMenuSummary::default()
            };
        }
        let mut summary = SelectionMenuSummary {
            can_convert_bits: true,
            can_convert_format: true,
            tags_on: vec![true; tag_ids.len()],
            ..SelectionMenuSummary::default()
        };
        let mut shared_status: Option<std::sync::Arc<str>> = None;
        let mut status_mixed = false;
        for path in &paths {
            let path = path.as_path();
            let Some((source, status_id, tags_present)) = self.item_for_path(path).map(|item| {
                (
                    item.source,
                    item.status_id.clone(),
                    tag_ids
                        .iter()
                        .map(|id| item.has_tag(id))
                        .collect::<Vec<bool>>(),
                )
            }) else {
                continue;
            };
            summary.count += 1;
            if !matches!(source, MediaSource::Virtual | MediaSource::External) {
                summary.real_capped = (summary.real_capped + 1).min(2);
            }
            if source != MediaSource::External {
                summary.renameable_capped = (summary.renameable_capped + 1).min(2);
                if summary.first_renameable.is_none() {
                    summary.first_renameable = Some(path.to_path_buf());
                }
            }
            if !summary.has_edits && self.has_edits_for_path(path) {
                summary.has_edits = true;
            }
            // No `exists()` anywhere here: this walks the whole selection, and
            // a stat per file would be one blocking syscall per file on a
            // share. The background service already took them.
            let on_disk = source == MediaSource::File && self.path_is_file_cached(path);
            if on_disk && crate::audio_io::is_supported_audio_path(path) {
                summary.transcript_targets += 1;
            }
            let is_wav = path
                .extension()
                .and_then(|s| s.to_str())
                .is_some_and(|s| s.eq_ignore_ascii_case("wav"));
            let exportable =
                crate::media_kind::source_allows_export_for(path, self.source_content(path));
            if !(is_wav && on_disk && exportable) {
                summary.can_convert_bits = false;
            }
            if !exportable {
                summary.can_convert_format = false;
            }
            if !exportable && self.video_audio_extractable(path) {
                summary.extractable_video += 1;
                if summary.first_extractable_video.is_none() {
                    summary.first_extractable_video = Some(path.to_path_buf());
                }
            }
            if !status_mixed {
                match (&shared_status, status_id.as_ref()) {
                    (_, None) => status_mixed = true,
                    (None, Some(current)) => shared_status = Some(current.clone()),
                    (Some(existing), Some(current)) if **existing != **current => {
                        status_mixed = true;
                    }
                    _ => {}
                }
            }
            for (idx, present) in tags_present.iter().enumerate() {
                if !present {
                    summary.tags_on[idx] = false;
                }
            }
        }
        if summary.count == 0 {
            return SelectionMenuSummary {
                tags_on: vec![false; tag_ids.len()],
                ..SelectionMenuSummary::default()
            };
        }
        if !status_mixed {
            summary.shared_status = shared_status.map(|id| id.to_string());
        }
        summary
    }

    /// The selection's rows the transcript job can actually run on: real
    /// audio files the background service has already seen on disk.
    ///
    /// Built by the click, never by the menu's enabled state -- that reads
    /// `SelectionMenuSummary::transcript_targets`, counted in the same pass
    /// as everything else the menu asks.
    pub(super) fn transcript_targets_in_selection(&mut self) -> Vec<PathBuf> {
        let paths = self.selected_paths();
        paths
            .into_iter()
            .filter(|path| {
                self.item_for_path(path)
                    .is_some_and(|item| item.source == MediaSource::File)
                    && crate::audio_io::is_supported_audio_path(path)
                    && self.path_is_file_cached(path)
            })
            .collect()
    }

    /// The first path a list-wide action would touch, in the order
    /// `selected_paths` yields, without building the rest.
    pub(super) fn first_selected_path(&self) -> Option<PathBuf> {
        if !self.selected_multi.is_empty() {
            return self
                .selected_multi
                .iter()
                .find_map(|&row| self.path_for_row(row).cloned());
        }
        if let Some(sel) = self.selected {
            return self.path_for_row(sel).cloned();
        }
        self.active_tab
            .and_then(|idx| self.tabs.get(idx))
            .map(|tab| tab.path.clone())
    }

    pub(super) fn selected_real_paths(&self) -> Vec<PathBuf> {
        self.selected_paths()
            .into_iter()
            .filter(|p| !self.is_virtual_path(p))
            .collect()
    }

    pub(super) fn selected_renameable_paths(&self) -> Vec<PathBuf> {
        self.selected_paths()
            .into_iter()
            .filter(|p| !self.is_external_path(p))
            .collect()
    }

    pub(super) fn selected_item_ids(&self) -> Vec<MediaId> {
        let mut rows: Vec<usize> = self.selected_multi.iter().copied().collect();
        if rows.is_empty() {
            if let Some(sel) = self.selected {
                rows.push(sel);
            } else if let Some(idx) = self.active_tab {
                if let Some(tab) = self.tabs.get(idx) {
                    if let Some(id) = self.path_index.get(&tab.path) {
                        return vec![id];
                    }
                }
            }
        }
        rows.sort_unstable();
        rows.into_iter()
            .filter_map(|row| self.files.get(row).copied())
            .collect()
    }

    /// The name a session stores a column key under: the built-in name, a
    /// metadata column's serialized key, or `external:<column>` for a column
    /// of the external sheet.
    pub(super) fn sort_key_name(&self, key: SortKey) -> String {
        match key {
            SortKey::Metadata(index) => self
                .metadata_list_columns
                .get(index)
                .map(|column| column.key.serialized_name())
                .unwrap_or_else(|| "File".to_string()),
            SortKey::External(index) => self
                .external_visible_columns
                .get(index)
                .map(|name| format!("external:{name}"))
                .unwrap_or_else(|| "External".to_string()),
            key => key.builtin_name().unwrap_or("File").to_string(),
        }
    }

    /// Inverse of `sort_key_name` against the columns that exist now; `None`
    /// for a column that is gone.
    pub(super) fn sort_key_from_name(&self, name: &str) -> Option<SortKey> {
        if let Some(key) = SortKey::from_builtin_name(name) {
            return Some(key);
        }
        if let Some(column) = name.strip_prefix("external:") {
            return self
                .external_visible_columns
                .iter()
                .position(|c| c == column)
                .map(SortKey::External);
        }
        if name.starts_with("normalized:") || name.starts_with("raw:") {
            return self
                .metadata_list_columns
                .iter()
                .position(|column| column.key.serialized_name() == name)
                .map(SortKey::Metadata);
        }
        None
    }

    pub(super) fn ensure_sort_key_visible(&mut self) {
        let cols = self.list_columns;
        let external_visible = cols.external && !self.external_visible_columns.is_empty();
        let key_visible = match self.sort_key {
            SortKey::File => cols.file,
            SortKey::Folder => cols.folder,
            SortKey::Transcript => cols.transcript,
            SortKey::Type => cols.type_badge,
            SortKey::Length => cols.length,
            SortKey::Channels => cols.channels,
            SortKey::SampleRate => cols.sample_rate,
            SortKey::Bits => cols.bits,
            SortKey::BitRate => cols.bit_rate,
            SortKey::Level => cols.peak,
            SortKey::Lufs => cols.lufs,
            SortKey::TruePeak => cols.dbtp,
            SortKey::LufsShort => cols.lufs_s,
            SortKey::LufsMomentary => cols.lufs_m,
            SortKey::Bpm => cols.bpm,
            SortKey::SilenceLead => cols.silence_lead,
            SortKey::SilenceTail => cols.silence_tail,
            SortKey::EdgeZero => cols.edge_zero,
            SortKey::OverPeak => cols.over_peak,
            SortKey::BlankPad => cols.blank_pad,
            SortKey::CreatedAt => cols.created_at,
            SortKey::ModifiedAt => cols.modified_at,
            SortKey::VideoResolution => cols.video_resolution,
            SortKey::FrameRate => cols.frame_rate,
            SortKey::VideoCodec => cols.video_codec,
            SortKey::Comments => cols.comments,
            SortKey::Status => cols.status,
            SortKey::Tags => cols.tags,
            SortKey::Note => cols.note,
            SortKey::Gain => cols.gain,
            SortKey::TranscriptLanguage => cols.transcript_language,
            SortKey::External(idx) => external_visible && idx < self.external_visible_columns.len(),
            SortKey::Metadata(index) => self
                .metadata_list_columns
                .get(index)
                .is_some_and(|column| column.visible),
        };
        if key_visible {
            return;
        }
        let fallback = if cols.file {
            SortKey::File
        } else if cols.folder {
            SortKey::Folder
        } else if cols.transcript {
            SortKey::Transcript
        } else if cols.type_badge {
            SortKey::Type
        } else if external_visible {
            SortKey::External(0)
        } else if cols.length {
            SortKey::Length
        } else if cols.channels {
            SortKey::Channels
        } else if cols.sample_rate {
            SortKey::SampleRate
        } else if cols.bits {
            SortKey::Bits
        } else if cols.bit_rate {
            SortKey::BitRate
        } else if cols.peak {
            SortKey::Level
        } else if cols.lufs {
            SortKey::Lufs
        } else if cols.dbtp {
            SortKey::TruePeak
        } else if cols.lufs_s {
            SortKey::LufsShort
        } else if cols.lufs_m {
            SortKey::LufsMomentary
        } else if cols.bpm {
            SortKey::Bpm
        } else if cols.created_at {
            SortKey::CreatedAt
        } else if cols.modified_at {
            SortKey::ModifiedAt
        } else if cols.edge_zero {
            SortKey::EdgeZero
        } else if cols.over_peak {
            SortKey::OverPeak
        } else if cols.blank_pad {
            SortKey::BlankPad
        } else {
            SortKey::File
        };
        self.sort_key = fallback;
        self.sort_dir = SortDir::None;
    }

    pub(super) fn request_list_autoplay(&mut self) {
        if !self.auto_play_list_nav {
            if let Some(state) = &mut self.processing {
                state.autoplay_when_ready = false;
            }
            return;
        }
        let Some(path) = self.selected_path_buf() else {
            if let Some(state) = &mut self.processing {
                state.autoplay_when_ready = false;
            }
            return;
        };
        if let Some(state) = &mut self.processing {
            if state.path == path {
                // Defer playback until heavy processing (pitch/time) finishes.
                state.autoplay_when_ready = true;
                return;
            }
            state.autoplay_when_ready = false;
        }
        if self.list_preview_rx.is_some() {
            // Keep autoplay intent while async preview is still loading.
            self.list_play_pending = true;
            self.debug.autoplay_pending_count = self.debug.autoplay_pending_count.saturating_add(1);
            return;
        }
        if self.list_preview_pending_path.is_some() {
            self.list_play_pending = true;
            self.debug.autoplay_pending_count = self.debug.autoplay_pending_count.saturating_add(1);
            return;
        }
        self.audio.play();
        self.debug_mark_list_play_start(&path);
    }

    pub(super) fn current_active_path(&self) -> Option<&PathBuf> {
        if let Some(i) = self.active_tab {
            return self.tabs.get(i).map(|t| &t.path);
        }
        if let Some(i) = self.selected {
            return self.path_for_row(i);
        }
        None
    }
}
